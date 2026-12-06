//! Read a file that `image.generate`, `audio.generate` or `video.generate` saved in the Session's
//! media folder, one chunk at a time. Operator tokens only: no paired-device scope reaches it.
use crate::flows::FlowAddress;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The largest chunk one request returns, in bytes.
pub const MEDIA_CHUNK_BYTES: u32 = 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadFlowMedia {
    pub flow: FlowAddress,
    /// The file name from the tool result: 32 lowercase hex digits, a dot and a known extension.
    #[schema(max_length = 40)]
    pub name: String,
    pub offset: u64,
    /// At most one MiB. Zero asks for the most the daemon returns.
    pub length: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct FlowMediaChunk {
    pub flow: FlowAddress,
    pub name: String,
    /// From the file extension: only image, audio and video types are ever named.
    pub mime: String,
    /// The whole file, in bytes.
    pub size: u64,
    pub offset: u64,
    /// Base64 of the bytes from `offset`.
    pub data_base64: String,
    /// The chunk reaches the end of the file.
    pub eof: bool,
}
