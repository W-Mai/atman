use std::path::PathBuf;

use atman_runtime::preview_store::{PreviewStore, PreviewStoreError, PreviewStoreErrorKind};
use axum::Router;
use axum::extract::{DefaultBodyLimit, Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};

type ApiError = (StatusCode, String);
type ApiResult = Result<axum::Json<Value>, ApiError>;

#[derive(Clone)]
struct PreviewState {
    store: PreviewStore,
    port: u16,
}

#[derive(Deserialize)]
struct RegisterProject {
    abs_path: String,
    hint_slug: Option<String>,
}

#[derive(Deserialize)]
struct RegisterTopic {
    id: String,
    title: String,
}

pub async fn serve(port: u16) -> anyhow::Result<()> {
    let data_dir = atman_runtime::storage::data_dir()?;
    let store = PreviewStore::from_data_dir(data_dir);
    std::fs::create_dir_all(store.preview_root())?;
    let state = PreviewState { store, port };
    let router = router(state);
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
    println!("[atman] preview listening on http://127.0.0.1:{port}");
    axum::serve(listener, router).await?;
    Ok(())
}

fn router(state: PreviewState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/p/{pid}/t/{topic}", get(index))
        .route("/preview.css", get(styles))
        .route("/preview_diagram.css", get(diagram_styles))
        .route("/preview.js", get(script))
        .route("/mermaid.min.js", get(mermaid_script))
        .route("/api/health", get(health))
        .route("/api/projects", get(list_projects).post(register_project))
        .route(
            "/api/projects/{pid}/topics",
            get(list_topics).post(register_topic),
        )
        .route("/api/projects/{pid}/topics/{topic}", get(read_topic))
        .route(
            "/api/projects/{pid}/topics/{topic}/blocks/{block}/html",
            get(read_html_block),
        )
        .route(
            "/api/projects/{pid}/topics/{topic}/blocks",
            post(push_block),
        )
        .layer(DefaultBodyLimit::max(1_200_000))
        .with_state(state)
}

async fn index() -> impl IntoResponse {
    (
        [(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-src 'self' about:; object-src 'none'; base-uri 'none'",
        )],
        Html(include_str!("preview_ui.html")),
    )
}

async fn styles() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("preview_ui.css"),
    )
}

async fn diagram_styles() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("preview_ui_diagram.css"),
    )
}

async fn script() -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        include_str!("preview_ui.js"),
    )
}

async fn mermaid_script() -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        include_str!("preview_mermaid.min.js"),
    )
}

async fn health() -> axum::Json<Value> {
    axum::Json(json!({"status":"ok","server":"atman"}))
}

async fn list_projects(State(state): State<PreviewState>) -> ApiResult {
    let projects = state.store.list_projects().map_err(store_err)?;
    Ok(axum::Json(json!(
        projects
            .iter()
            .map(|project| json!({
                "id": project.id,
                "name": project.name,
                "url": format!("http://127.0.0.1:{}/?project={}", state.port, project.id),
            }))
            .collect::<Vec<_>>()
    )))
}

async fn register_project(
    State(state): State<PreviewState>,
    headers: HeaderMap,
    axum::Json(request): axum::Json<RegisterProject>,
) -> ApiResult {
    check_write(&headers, state.port)?;
    let project = state
        .store
        .register_project(
            PathBuf::from(&request.abs_path).as_path(),
            request.hint_slug.as_deref(),
        )
        .map_err(store_err)?;
    Ok(axum::Json(json!({"id": project.id})))
}

async fn list_topics(
    State(state): State<PreviewState>,
    UrlPath(pid): UrlPath<String>,
) -> ApiResult {
    let topics = state.store.list_topics(&pid).map_err(store_err)?;
    Ok(axum::Json(json!(
        topics
            .iter()
            .map(|topic| json!({
                "id": topic.id,
                "title": topic.title,
                "updated_at": topic.updated_at,
                "block_count": topic.block_count,
            }))
            .collect::<Vec<_>>()
    )))
}

async fn register_topic(
    State(state): State<PreviewState>,
    UrlPath(pid): UrlPath<String>,
    headers: HeaderMap,
    axum::Json(request): axum::Json<RegisterTopic>,
) -> ApiResult {
    check_write(&headers, state.port)?;
    let topic = state
        .store
        .register_topic(&pid, &request.id, &request.title)
        .map_err(store_err)?;
    Ok(axum::Json(
        json!({"id": topic.id, "url": topic_url(&state, &pid, &topic.id)}),
    ))
}

async fn read_topic(
    State(state): State<PreviewState>,
    UrlPath((pid, topic)): UrlPath<(String, String)>,
) -> ApiResult {
    let Some(topic) = state.store.read_topic(&pid, &topic).map_err(store_err)? else {
        return Err((StatusCode::NOT_FOUND, "topic not found".into()));
    };
    let blocks = topic
        .blocks
        .iter()
        .map(|block| {
            let mut value = json!(block);
            if block.kind == "markdown" {
                value["rendered_html"] = Value::String(render_markdown(
                    block.payload["content"].as_str().unwrap_or(""),
                ));
            }
            value
        })
        .collect::<Vec<_>>();
    Ok(axum::Json(json!({
        "id": topic.id,
        "title": topic.title,
        "created_at": topic.created_at,
        "updated_at": topic.updated_at,
        "blocks": blocks,
    })))
}

async fn read_html_block(
    State(state): State<PreviewState>,
    UrlPath((pid, topic_id, block_id)): UrlPath<(String, String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    let Some((_, block)) = state
        .store
        .read_block(&pid, &topic_id, &block_id)
        .map_err(store_err)?
    else {
        return Err((StatusCode::NOT_FOUND, "HTML block not found".into()));
    };
    if block.kind != "html" {
        return Err((StatusCode::NOT_FOUND, "HTML block not found".into()));
    }
    let Some(fragment) = block.payload["fragment"].as_str() else {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "HTML block is missing its fragment".into(),
        ));
    };
    Ok((
        [
            (
                header::CONTENT_SECURITY_POLICY,
                "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; font-src data:; connect-src 'none'; frame-src 'none'; form-action 'none'; base-uri 'none'",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        Html(fragment.to_owned()),
    ))
}

async fn push_block(
    State(state): State<PreviewState>,
    UrlPath((pid, topic_id)): UrlPath<(String, String)>,
    headers: HeaderMap,
    axum::Json(payload): axum::Json<Value>,
) -> ApiResult {
    check_write(&headers, state.port)?;
    let (block, position) = state
        .store
        .push_block(&pid, &topic_id, payload)
        .map_err(store_err)?;
    Ok(axum::Json(json!({
        "id": block.id,
        "position": position,
        "rendered_html_preview_url": format!("{}#{}", topic_url(&state, &pid, &topic_id), block.id),
    })))
}

fn render_markdown(source: &str) -> String {
    use pulldown_cmark::{Event, Options, Parser, html};
    let events = Parser::new_ext(source, Options::all()).map(|event| match event {
        Event::Html(raw) | Event::InlineHtml(raw) => Event::Text(raw),
        other => other,
    });
    let mut rendered = String::new();
    html::push_html(&mut rendered, events);
    rendered
}

fn topic_url(state: &PreviewState, pid: &str, topic: &str) -> String {
    format!("http://127.0.0.1:{}/p/{pid}/t/{topic}", state.port)
}

fn store_err(error: PreviewStoreError) -> ApiError {
    let status = match error.kind {
        PreviewStoreErrorKind::Invalid => StatusCode::BAD_REQUEST,
        PreviewStoreErrorKind::NotFound => StatusCode::NOT_FOUND,
        PreviewStoreErrorKind::Conflict => StatusCode::CONFLICT,
        PreviewStoreErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, error.message)
}

fn check_write(headers: &HeaderMap, port: u16) -> Result<(), ApiError> {
    if !headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("application/json"))
    {
        return Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "application/json required".into(),
        ));
    }
    if let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        && origin != format!("http://127.0.0.1:{port}")
        && origin != format!("http://localhost:{port}")
    {
        return Err((
            StatusCode::FORBIDDEN,
            "cross-origin writes are not allowed".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_runtime::preview_store::PreviewProjectRecord;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt;

    fn test_state(root: &std::path::Path) -> PreviewState {
        let store = PreviewStore::with_roots(root.join("registry"), Some(root.to_path_buf()));
        let project = PreviewProjectRecord {
            id: "demo-12345678".into(),
            name: "demo".into(),
            path: root.to_path_buf(),
            scope: root.join("scope"),
        };
        atman_runtime::preview_store::write_json(&store.projects_file(), &vec![project]).unwrap();
        PreviewState { store, port: 65097 }
    }

    async fn request(app: Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let response = app
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 2_000_000).await.unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, body)
    }

    #[tokio::test]
    async fn topic_and_block_round_trip() {
        let root = tempfile::tempdir().unwrap();
        let state = test_state(root.path());
        let app = router(state.clone());
        let (status, _) = request(
            app.clone(),
            "POST",
            "/api/projects/demo-12345678/topics",
            json!({"id":"review","title":"Code review"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, block) = request(
            app.clone(),
            "POST",
            "/api/projects/demo-12345678/topics/review/blocks",
            json!({"kind":"markdown","content":"# Ready\n<script>alert(1)</script>"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            block["rendered_html_preview_url"]
                .as_str()
                .unwrap()
                .contains("/p/demo-12345678/t/review#blk_")
        );
        let (status, topic) = request(
            app,
            "GET",
            "/api/projects/demo-12345678/topics/review",
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(topic["blocks"][0]["kind"], "markdown");
        let html = topic["blocks"][0]["rendered_html"].as_str().unwrap();
        assert!(html.contains("<h1>Ready</h1>"));
        assert!(!html.contains("<script>"));
        assert!(state.store.projects_file().exists());
        assert!(
            root.path()
                .join("scope/preview/topics/review.json")
                .exists()
        );
    }

    #[tokio::test]
    async fn html_blocks_run_scripts_only_in_an_opaque_sandbox() {
        let root = tempfile::tempdir().unwrap();
        let state = test_state(root.path());
        let topic = atman_runtime::preview_store::PreviewTopicRecord {
            id: "prototype".into(),
            title: "Prototype".into(),
            created_at: "now".into(),
            updated_at: "now".into(),
            blocks: vec![atman_runtime::preview_store::PreviewBlockRecord {
                id: "blk_demo".into(),
                created_at: "now".into(),
                kind: "html".into(),
                payload: json!({"kind":"html","fragment":"<script>document.body.dataset.ready = 'yes'</script>"}),
            }],
        };
        atman_runtime::preview_store::write_json(
            &atman_runtime::preview_store::topic_path(
                &state.store.find_project("demo-12345678").unwrap(),
                "prototype",
            ),
            &topic,
        )
        .unwrap();
        let response = router(state.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/projects/demo-12345678/topics/prototype/blocks/blk_demo/html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let policy = response.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert!(policy.contains("sandbox allow-scripts"));
        assert!(!policy.contains("allow-same-origin"));
        assert!(policy.contains("connect-src 'none'"));
        let body = to_bytes(response.into_body(), 1_000_000).await.unwrap();
        assert_eq!(body, "<script>document.body.dataset.ready = 'yes'</script>");

        let (status, _) = request(
            router(state),
            "GET",
            "/api/projects/demo-12345678/topics/prototype/blocks/missing/html",
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn rejects_path_ids_and_cross_origin_writes() {
        let root = tempfile::tempdir().unwrap();
        let state = test_state(root.path());
        let (status, _) = request(
            router(state.clone()),
            "POST",
            "/api/projects/demo-12345678/topics",
            json!({"id":"..","title":"escape"}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let response = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/projects/demo-12345678/topics")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::ORIGIN, "https://example.com")
                    .body(Body::from(r#"{"id":"review","title":"Review"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn project_registration_uses_path_identity_across_display_names() {
        let root = tempfile::tempdir().unwrap();
        let store = PreviewStore::from_data_dir(root.path());
        let first = store.register_project(root.path(), Some("First")).unwrap();
        let second = store.register_project(root.path(), Some("Second")).unwrap();
        assert_eq!(second.id, first.id);
        let projects = store.list_projects().unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name, "Second");
    }
}
