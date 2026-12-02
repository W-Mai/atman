//! Read-only display projection of one fully verified large journal batch.

use std::{
    collections::HashSet,
    fs::File,
    io::{BufRead, BufWriter, Read},
    sync::Mutex,
};

use super::*;
use crate::{
    event_log::journal::JsonString,
    message::display_text::{self, DisplayText, FileSpan},
};

pub(super) const MAX_FRAME_BYTES: usize = 256 * 1024 * 1024;
const MAX_STAGED_BYTES: usize = 1024 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 4 * 1024 * 1024;
const TEXT_THRESHOLD: usize = 64 * 1024;
static STAGED_BYTES: Mutex<usize> = Mutex::new(0);

pub(super) struct Record {
    pub(super) facts: Vec<FlowFact>,
    file: Arc<File>,
    spans: HashMap<String, FileSpan>,
    metadata_bytes: usize,
    reservation: Reservation,
}

impl Record {
    pub(super) fn project(
        frame_bytes: usize,
        input: &mut dyn BufRead,
        control: &SourceCaptureControl,
    ) -> io::Result<Self> {
        let reservation = Reservation::new(frame_bytes)?;
        let mut output = Metadata {
            bytes: Vec::new(),
            frame_bytes,
        };
        let mut file = BufWriter::new(tempfile::tempfile()?);
        let namespace = format!("@atman:display:{}:", Uuid::new_v4());
        let mut spans = HashMap::new();
        let mut position = 0;
        loop {
            cancelled(control)?;
            let bytes = input.fill_buf()?;
            if bytes.is_empty() {
                break;
            }
            let end = bytes.iter().position(|&byte| byte == b'"');
            let plain = end.unwrap_or(bytes.len());
            output.write_all(&bytes[..plain])?;
            input.consume(plain + usize::from(end.is_some()));
            if end.is_none() {
                continue;
            }

            let mut decoded = JsonString::new(&mut *input);
            let mut prefix = Vec::new();
            Read::by_ref(&mut decoded)
                .take((TEXT_THRESHOLD + 1) as u64)
                .read_to_end(&mut prefix)?;
            if prefix.len() <= TEXT_THRESHOLD {
                let text = std::str::from_utf8(&prefix).map_err(invalid)?;
                if text.starts_with(&namespace) {
                    return Err(invalid(
                        "large display projection identity conflicts with source text",
                    ));
                }
                serde_json::to_writer(&mut output, text)
                    .map_err(|error| output.encode_error(error))?;
                continue;
            }

            let start = position;
            position += prefix.len() as u64;
            file.write_all(&prefix)?;
            let mut chunk = [0; 32 * 1024];
            loop {
                cancelled(control)?;
                let count = decoded.read(&mut chunk)?;
                if count == 0 {
                    break;
                }
                file.write_all(&chunk[..count])?;
                position += count as u64;
            }
            let marker = format!("{namespace}{}", spans.len());
            serde_json::to_writer(&mut output, &marker)
                .map_err(|error| output.encode_error(error))?;
            spans.insert(
                marker,
                FileSpan {
                    start,
                    len: (position - start) as usize,
                },
            );
        }

        let facts: Vec<FlowFact> = serde_json::from_slice(&output.bytes).map_err(invalid)?;
        FlowFact::validate_batch(&facts)?;
        // Authenticate every replacement against a typed display part. A large
        // field in a receipt, context policy, attachment, or opaque protocol
        // value cannot become a different fact or a readable display range.
        let mut seen = HashSet::new();
        for fact in &facts {
            for message in fact.shared_messages() {
                for part in display_text::parts(message) {
                    if spans.contains_key(part.text)
                        && (message.role == MessageRole::System || !seen.insert(part.text))
                    {
                        return Err(unsupported(frame_bytes));
                    }
                }
            }
        }
        if spans.is_empty() || seen.len() != spans.len() {
            return Err(unsupported(frame_bytes));
        }
        Ok(Self {
            facts,
            file: Arc::new(file.into_inner().map_err(io::Error::other)?),
            spans,
            metadata_bytes: output.bytes.len(),
            reservation,
        })
    }

    pub(super) fn text(&self, message: &Message) -> DisplayText {
        DisplayText::capture_with(message, |text| {
            self.spans.get(text).map(|span| (self.file.clone(), *span))
        })
    }

    pub(super) fn body_bytes(&self, message: &Message) -> usize {
        display_text::parts(message)
            .filter_map(|part| self.spans.get(part.text))
            .map(|span| span.len)
            .sum()
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.metadata_bytes.saturating_mul(4)
    }

    pub(super) fn staged_bytes(&self) -> usize {
        self.reservation.0
    }
}

struct Metadata {
    bytes: Vec<u8>,
    frame_bytes: usize,
}

impl Metadata {
    fn encode_error(&self, error: serde_json::Error) -> io::Error {
        if error.is_io() {
            unsupported(self.frame_bytes)
        } else {
            invalid(error)
        }
    }
}

impl Write for Metadata {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.bytes.len().saturating_add(bytes.len()) > MAX_METADATA_BYTES {
            return Err(unsupported(self.frame_bytes));
        }
        self.bytes.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn unsupported(frame_bytes: usize) -> io::Error {
    io::Error::other(ConversationCapacity {
        kind: ConversationCapacityKind::SourceRecord,
        required_at_least: frame_bytes,
        allowed: RecentConversationLimits::MAX_SOURCE_RECORD_BYTES,
        restart_required: false,
    })
}

struct Reservation(usize);

impl Reservation {
    fn new(bytes: usize) -> io::Result<Self> {
        let mut used = STAGED_BYTES.lock().unwrap();
        let required = used.saturating_add(bytes);
        if required > MAX_STAGED_BYTES {
            return Err(io::Error::other(ConversationCapacity {
                kind: ConversationCapacityKind::ScanBytes,
                required_at_least: required,
                allowed: MAX_STAGED_BYTES,
                restart_required: true,
            }));
        }
        *used = required;
        Ok(Self(bytes))
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        *STAGED_BYTES.lock().unwrap() -= self.0;
    }
}
