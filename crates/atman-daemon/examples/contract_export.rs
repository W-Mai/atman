//! Export compiled daemon schemas and client method metadata as JSON.

use std::collections::BTreeMap;
use std::io::{self, Write};

use atman_daemon::openapi::AtmanOpenApi;
use atman_proto::{
    capabilities::{CapabilitiesResponse, PROTOCOL_REVISION, SCHEMA_REVISION},
    methods::Method,
};
use atman_runtime::trust::{EscalationPolicy, Theme, TrustMode};
use serde_json::json;
use utoipa::OpenApi;

/// Browser display data is generated from the same theme entries used by the native composer.
fn trust_themes() -> serde_json::Value {
    json!(Theme::all().map(|theme| {
        let modes = TrustMode::all().map(|mode| {
            let display = theme.display(mode);
            json!({"mode": mode, "name": display.name, "icon": display.emoji,
                "color": display.color, "description": display.description})
        });
        let escalations = [EscalationPolicy::Deny, EscalationPolicy::Ask, EscalationPolicy::Allow]
            .map(|policy| {
                let display = theme.escalation_display(policy);
                json!({"policy": policy, "name": display.name, "icon": display.emoji, "color": display.color})
            });
        json!({"theme": theme, "modes": modes, "escalations": escalations})
    }))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let capabilities = CapabilitiesResponse {
        protocol_revision: PROTOCOL_REVISION,
        schema_revision: SCHEMA_REVISION,
        host_generation: uuid::Uuid::nil().to_string(),
        methods: Method::ALL
            .iter()
            .map(|method| (method.name().to_owned(), method.capability()))
            .collect(),
    };
    let operations = Method::ALL
        .iter()
        .map(|method| (method.name(), method.client_operation()))
        .collect::<BTreeMap<_, _>>();
    let export = serde_json::json!({
        "openapi": AtmanOpenApi::openapi(),
        "capabilities": capabilities,
        "operations": operations,
        "trust_themes": trust_themes(),
    });
    let mut output = io::stdout().lock();
    serde_json::to_writer_pretty(&mut output, &export)?;
    writeln!(output)?;
    Ok(())
}
