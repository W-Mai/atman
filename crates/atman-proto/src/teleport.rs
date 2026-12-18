//! Wire contracts for Compute Teleport (`workspace.teleport_probe` and `workspace.teleport_exec`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TeleportFileManifestEntry {
    pub rel_path: String,
    pub blake3: String,
    pub size: u64,
    #[serde(default)]
    pub executable: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TeleportProbeRequest {
    pub project_slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_repo_hint: Option<String>,
    pub manifest: Vec<TeleportFileManifestEntry>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TeleportProbeResponse {
    pub missing_hashes: Vec<String>,
    pub cached_count: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TeleportBlobUpload {
    pub blake3: String,
    pub content_b64: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TeleportArtifactDto {
    pub rel_path: String,
    pub size: u64,
    pub content_b64: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TeleportExecRequest {
    pub request_id: Uuid,
    pub project_slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reuse_cache_key: Option<String>,
    pub manifest: Vec<TeleportFileManifestEntry>,
    #[serde(default)]
    pub blobs: Vec<TeleportBlobUpload>,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd_rel: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub pull_artifacts: Vec<String>,
    pub timeout_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TeleportExecResponse {
    pub request_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub stdout: String,
    pub stderr: String,
    pub workspace_dir: String,
    pub cache_dir: String,
    #[serde(default)]
    pub artifacts: Vec<TeleportArtifactDto>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifact_warnings: Vec<String>,
    pub reused_receipt: bool,
}
