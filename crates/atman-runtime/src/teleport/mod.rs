//! Compute Teleport (Shared Foundation C + Capability #4): content-addressed dirty workspace
//! snapshotting, secret-guarded delta transfer, isolated ephemeral remote workspace execution,
//! persistent build cache reuse, disconnect-resilient execution receipts, and TTL cleanup.

pub mod server;
pub mod snapshot;

pub use server::{
    MAX_PULL_ARTIFACT_TOTAL_BYTES, TeleportArtifactPayload, TeleportBlobPayload,
    TeleportExecOutcome, TeleportExecSpec, TeleportProbeOutcome, execute_teleport,
    execute_teleport_with_operation, probe_teleport_blobs,
};
pub use snapshot::{
    MAX_TELEPORT_WORKSPACE_BYTES, TeleportFileEntry, WorkspaceSnapshot, build_workspace_snapshot,
    is_sensitive_teleport_path, pack_missing_blobs,
};
