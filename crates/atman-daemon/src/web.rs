//! Static same-origin browser assets. Credentials are supplied to the existing API by the client.

use axum::{Router, http::header, response::IntoResponse, routing::get};

macro_rules! web_policy {
    ($extra:literal) => {
        concat!(
            "default-src 'none'; script-src 'self'; style-src 'self'; style-src-attr 'unsafe-inline'; font-src 'self'; connect-src 'self'; img-src 'self' blob:; frame-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'; object-src 'none'",
            $extra
        )
    };
}
const POLICY: &str = web_policy!("");
const PAIRED_POLICY: &str = web_policy!("; manifest-src 'self'; worker-src 'self'");
const INDEX: &str = include_str!("../assets/web/index.html");

fn asset(content_type: &'static str, body: impl IntoResponse) -> impl IntoResponse {
    protected_asset(content_type, POLICY, body)
}

fn protected_asset(
    content_type: &'static str,
    policy: &'static str,
    body: impl IntoResponse,
) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_SECURITY_POLICY, policy),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        body,
    )
}

pub(crate) fn router() -> Router {
    assets().route(
        "/",
        get(|| async { asset("text/html; charset=utf-8", INDEX) }),
    )
}

pub(crate) fn paired_router<S: Clone + Send + Sync + 'static>() -> Router<S> {
    assets()
        .route(
            "/",
            get(|| async {
                protected_asset(
                    "text/html; charset=utf-8",
                    PAIRED_POLICY,
                    INDEX
                        .replace("id=\"app\"", "id=\"app\" data-auth=\"paired\"")
                        .replace(
                            "</head>",
                            "  <link rel=\"manifest\" href=\"./manifest.webmanifest\">\n  </head>",
                        ),
                )
            }),
        )
        .route(
            "/manifest.webmanifest",
            get(|| async {
                asset(
                    "application/manifest+json",
                    include_str!("../assets/web/manifest.webmanifest"),
                )
            }),
        )
        .route(
            "/notification-worker.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../assets/web/notification-worker.js"),
                )
            }),
        )
}

fn assets<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route(
            "/assets/atman.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../assets/web/atman.js"),
                )
            }),
        )
        .route(
            "/assets/atman.css",
            get(|| async {
                asset(
                    "text/css; charset=utf-8",
                    include_str!("../assets/web/atman.css"),
                )
            }),
        )
        .route(
            "/assets/diagram.html",
            get(|| async {
                protected_asset("text/html; charset=utf-8",
                    "sandbox allow-scripts; default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'",
                    r#"<!doctype html><html><head><meta charset="utf-8"><title>Diagram renderer</title><script defer src="./mermaid.js"></script><script defer src="./diagram.js"></script></head><body></body></html>"#)
            }),
        )
        .route("/assets/mermaid.js", get(|| async {
            asset("text/javascript; charset=utf-8", include_str!("preview_mermaid.min.js"))
        }))
        .route("/assets/diagram.js", get(|| async {
            asset("text/javascript; charset=utf-8", include_str!("web_diagram.js"))
        }))
        .route(
            "/assets/preview-sandbox.html",
            get(|| async {
                protected_asset(
                    "text/html; charset=utf-8",
                    "sandbox allow-scripts; default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; font-src data:; connect-src 'none'; frame-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'self'",
                    r#"<!doctype html><html><head><meta charset="utf-8"><title>HTML preview</title><script defer src="./preview-sandbox.js"></script></head><body></body></html>"#,
                )
            }),
        )
        .route("/assets/preview-sandbox.js", get(|| async {
            asset("text/javascript; charset=utf-8", include_str!("web_preview_sandbox.js"))
        }))
        .route(
            "/assets/katex.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../assets/web/katex.js"),
                )
            }),
        )
        .route(
            "/assets/ATMAN-LOGO.png",
            get(|| async {
                asset(
                    "image/png",
                    include_bytes!("../assets/web/ATMAN-LOGO.png").as_slice(),
                )
            }),
        )
        .merge(katex_fonts())
}

macro_rules! katex_font_routes {
    ($($file:literal),+ $(,)?) => {
        fn katex_fonts<S: Clone + Send + Sync + 'static>() -> Router<S> {
            Router::new()
                $(.route(
                    concat!("/assets/", $file),
                    get(|| async {
                        asset(
                            "font/woff2",
                            include_bytes!(concat!("../assets/web/", $file)).as_slice(),
                        )
                    }),
                ))+
        }
    };
}

katex_font_routes!(
    "KaTeX_AMS-Regular.woff2",
    "KaTeX_Caligraphic-Bold.woff2",
    "KaTeX_Caligraphic-Regular.woff2",
    "KaTeX_Fraktur-Bold.woff2",
    "KaTeX_Fraktur-Regular.woff2",
    "KaTeX_Main-Bold.woff2",
    "KaTeX_Main-BoldItalic.woff2",
    "KaTeX_Main-Italic.woff2",
    "KaTeX_Main-Regular.woff2",
    "KaTeX_Math-BoldItalic.woff2",
    "KaTeX_Math-Italic.woff2",
    "KaTeX_SansSerif-Bold.woff2",
    "KaTeX_SansSerif-Italic.woff2",
    "KaTeX_SansSerif-Regular.woff2",
    "KaTeX_Script-Regular.woff2",
    "KaTeX_Size1-Regular.woff2",
    "KaTeX_Size2-Regular.woff2",
    "KaTeX_Size3-Regular.woff2",
    "KaTeX_Size4-Regular.woff2",
    "KaTeX_Typewriter-Regular.woff2",
);

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    #[tokio::test]
    async fn web_csp_permits_inline_style_attrs_for_katex_while_locking_scripts_and_serving_fonts()
    {
        assert!(POLICY.contains("style-src 'self'; style-src-attr 'unsafe-inline'"));
        assert!(POLICY.contains("script-src 'self'"));
        assert!(PAIRED_POLICY.contains("style-src 'self'; style-src-attr 'unsafe-inline'"));

        let app = router();
        let js = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/assets/katex.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(js.status(), StatusCode::OK);

        let font = app
            .oneshot(
                Request::builder()
                    .uri("/assets/KaTeX_Main-Regular.woff2")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(font.status(), StatusCode::OK);
        assert_eq!(
            font.headers().get(header::CONTENT_TYPE).unwrap(),
            "font/woff2"
        );
    }

    #[tokio::test]
    async fn preview_sandbox_assets_ship_with_isolated_sandbox_csp() {
        let app = router();
        let html = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/assets/preview-sandbox.html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(html.status(), StatusCode::OK);
        let csp = html
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(csp.contains("sandbox allow-scripts"));
        assert!(csp.contains("connect-src 'none'"));
        assert!(csp.contains("frame-ancestors 'self'"));

        let js = app
            .oneshot(
                Request::builder()
                    .uri("/assets/preview-sandbox.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(js.status(), StatusCode::OK);
    }
}
