//! Chunks of the files the media tools saved in a Flow's `media` folder, which is the storage
//! directory of the execution context that made them. Reading never opens an execution owner. The name is the only part of the path the caller chooses, and it must be one
//! the tools make: 32 lowercase hex digits, a dot and a known extension.
use super::*;
use atman_proto::media::*;
use base64::Engine;
use std::io::{Read, Seek, SeekFrom};

/// File extensions the tools write, with their MIME types.
const TYPES: [(&str, &str); 12] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("mp3", "audio/mpeg"),
    ("wav", "audio/wav"),
    ("ogg", "audio/ogg"),
    ("aac", "audio/aac"),
    ("flac", "audio/flac"),
    ("mp4", "video/mp4"),
    ("webm", "video/webm"),
    ("mov", "video/quicktime"),
];

/// The MIME type of a name the tools could have made, else `None`.
pub(super) fn mime_of(name: &str) -> Option<&'static str> {
    let (stem, extension) = name.rsplit_once('.')?;
    let hex = stem.len() == 32 && stem.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !hex {
        return None;
    }
    TYPES
        .iter()
        .find(|(known, _)| *known == extension)
        .map(|(_, mime)| *mime)
}

/// Up to `length` bytes of the file from `offset`, and the size of the whole file.
fn read_chunk(path: &std::path::Path, offset: u64, length: usize) -> Result<(u64, Vec<u8>)> {
    // A link could point anywhere, so only a plain file in the folder is read.
    let meta = std::fs::symlink_metadata(path).context("Media file is unavailable")?;
    anyhow::ensure!(meta.is_file(), "Media file is unavailable");
    let mut file = std::fs::File::open(path).context("Media file is unavailable")?;
    let size = file.metadata()?.len();
    file.seek(SeekFrom::Start(offset.min(size)))?;
    let mut bytes = Vec::new();
    file.take(length as u64).read_to_end(&mut bytes)?;
    Ok((size, bytes))
}

pub(super) fn validate(request: &ReadFlowMedia) -> Result<(), JsonRpcError> {
    if mime_of(&request.name).is_none() {
        return Err(JsonRpcError::invalid_params("Invalid media file name"));
    }
    if request.length > MEDIA_CHUNK_BYTES {
        return Err(JsonRpcError::invalid_params("Media chunk is too large"));
    }
    Ok(())
}

pub(super) async fn read(state: &DaemonState, request: ReadFlowMedia) -> Result<Value> {
    let mime = mime_of(&request.name).context("Invalid media file name")?;
    let flow = core_address(request.flow.clone());
    // The Flow must be one of this daemon's. This inspects the journal and opens no owner.
    overview::catalog(state)
        .inspect_flow(&flow, |_| Ok(()))
        .await?;
    let path = atman_runtime::flow_store::RuntimeStore::session_directory(
        state.data_dir(),
        flow.session_id.0,
    )
    .join("flows")
    .join(request.flow.instance_id.to_string())
    .join("media")
    .join(&request.name);
    let length = match request.length {
        0 => MEDIA_CHUNK_BYTES,
        length => length,
    } as usize;
    let offset = request.offset;
    let (size, bytes) =
        tokio::task::spawn_blocking(move || read_chunk(&path, offset, length)).await??;
    Ok(serde_json::to_value(FlowMediaChunk {
        flow: request.flow,
        name: request.name,
        mime: mime.into(),
        size,
        offset: offset.min(size),
        eof: offset.min(size) + bytes.len() as u64 >= size,
        data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
    })?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_names_the_tools_make_are_readable() {
        let hex = "0123456789abcdef0123456789abcdef";
        assert_eq!(mime_of(&format!("{hex}.png")), Some("image/png"));
        assert_eq!(mime_of(&format!("{hex}.mp4")), Some("video/mp4"));
        for bad in [
            format!("{hex}.exe"),
            format!("{hex}.PNG"),
            format!("{}.png", &hex[1..]),
            format!("../{hex}.png"),
            format!("{hex}/../x.png"),
            format!("{}.png", hex.to_uppercase()),
            "usage.json".to_string(),
            ".part-1".to_string(),
            String::new(),
        ] {
            assert_eq!(mime_of(&bad), None, "{bad}");
        }
    }

    #[test]
    fn chunks_cover_the_file_and_a_link_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.bin");
        std::fs::write(&path, b"0123456789").unwrap();
        assert_eq!(read_chunk(&path, 0, 4).unwrap(), (10, b"0123".to_vec()));
        assert_eq!(read_chunk(&path, 8, 4).unwrap(), (10, b"89".to_vec()));
        assert_eq!(read_chunk(&path, 99, 4).unwrap(), (10, Vec::new()));
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(read_chunk(&link, 0, 4).is_err());
        }
        assert!(read_chunk(&dir.path().join("none"), 0, 4).is_err());
    }
}
