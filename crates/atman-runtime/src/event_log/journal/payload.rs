//! Stream the escaped payload in the v1 writer's JSONL envelope. Publication
//! still requires verification of the entire original payload and record digest.

use std::io::{BufRead, BufReader};

use super::*;

pub(super) const STREAM_FRAME_BYTES: usize = 16 * 1024 * 1024;
const DIGEST_BYTES: usize = 64;
const PAYLOAD_FIELD: &[u8] = b"\",\"payload\":\"";
const DIGEST_FIELD: &[u8] = b",\"digest\":\"";

pub(super) fn read_canonical<T: DeserializeOwned>(
    source: impl BufRead,
    journal_id: Uuid,
    sequence: u64,
    expected_previous: Option<&str>,
    expected_digest: Option<&str>,
) -> io::Result<Option<CommittedBatch<T>>> {
    let projected = project_canonical(
        source,
        journal_id,
        sequence,
        expected_previous,
        expected_digest,
        |payload| {
            let facts: Vec<T> = serde_json::from_reader(payload).map_err(invalid)?;
            if facts.is_empty() {
                return Err(invalid("empty journal batch"));
            }
            Ok(facts)
        },
    )?;
    Ok(projected.map(|(receipt, facts)| CommittedBatch { receipt, facts }))
}

pub(super) fn project_canonical<T>(
    mut source: impl BufRead,
    journal_id: Uuid,
    sequence: u64,
    expected_previous: Option<&str>,
    expected_digest: Option<&str>,
    project: impl FnOnce(&mut dyn BufRead) -> io::Result<T>,
) -> io::Result<Option<(CommitReceipt, T)>> {
    let prefix = format!("{{\"sequence\":{sequence},\"previous\":\"");
    let mut header = [0; 128];
    let previous_end = prefix.len() + DIGEST_BYTES;
    let header_len = previous_end + PAYLOAD_FIELD.len();
    source.read_exact(&mut header[..header_len])?;
    let previous = &header[prefix.len()..previous_end];
    if &header[..prefix.len()] != prefix.as_bytes()
        || &header[previous_end..header_len] != PAYLOAD_FIELD
        || !previous.iter().all(u8::is_ascii_hexdigit)
    {
        // Existing journals may use an equivalent non-writer field ordering.
        return Ok(None);
    }
    if expected_previous.is_some_and(|expected| expected.as_bytes() != previous) {
        return Err(invalid("journal batch integrity check failed"));
    }

    let mut hash = Sha256::new();
    hash.update(sequence.to_be_bytes());
    hash.update(previous);
    let mut payload = HashingPayload {
        text: JsonString::new(source),
        hash,
    };
    let result = project(&mut BufReader::new(&mut payload))?;
    // A projection is allowed to keep only a prefix. Verification must still
    // consume the remainder before the projected value can leave this function.
    io::copy(&mut payload, &mut io::sink())?;

    // Read one byte beyond the canonical trailer so extra bytes cannot be
    // mistaken for an admitted record boundary.
    let mut trailer = Vec::new();
    payload
        .text
        .source
        .take((DIGEST_FIELD.len() + DIGEST_BYTES + 5) as u64)
        .read_to_end(&mut trailer)?;
    let Some(digest) = trailer.strip_prefix(DIGEST_FIELD).and_then(|tail| {
        tail.strip_suffix(b"\"}\n")
            .or_else(|| tail.strip_suffix(b"\"}\r\n"))
    }) else {
        return Ok(None);
    };
    let actual = format!("{:x}", payload.hash.finalize());
    if digest != actual.as_bytes()
        || expected_digest.is_some_and(|expected| expected.as_bytes() != digest)
    {
        return Err(invalid("journal batch integrity check failed"));
    }
    Ok(Some((
        CommitReceipt {
            journal_id,
            sequence,
            digest: actual,
        },
        result,
    )))
}

struct HashingPayload<R> {
    text: JsonString<R>,
    hash: Sha256,
}

impl<R: BufRead> Read for HashingPayload<R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let count = self.text.read(output)?;
        self.hash.update(&output[..count]);
        Ok(count)
    }
}

/// Decode the contents after an opening quote, consuming the closing quote.
pub(crate) struct JsonString<R> {
    source: R,
    escaped: [u8; 4],
    pending: std::ops::Range<usize>,
    utf8: Utf8,
    closed: bool,
}

impl<R> JsonString<R> {
    pub(crate) fn new(source: R) -> Self {
        Self {
            source,
            escaped: [0; 4],
            pending: 0..0,
            utf8: Utf8::default(),
            closed: false,
        }
    }
}

impl<R: BufRead> Read for JsonString<R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() || self.closed {
            return Ok(0);
        }
        let count = if !self.pending.is_empty() {
            let count = output.len().min(self.pending.len());
            let end = self.pending.start + count;
            output[..count].copy_from_slice(&self.escaped[self.pending.start..end]);
            self.pending.start = end;
            count
        } else {
            let input = self.source.fill_buf()?;
            let bytes = &input[..input.len().min(output.len())];
            let plain = bytes
                .iter()
                .position(|byte| *byte < 0x20 || matches!(*byte, b'"' | b'\\'))
                .unwrap_or(bytes.len());
            if plain > 0 {
                output[..plain].copy_from_slice(&bytes[..plain]);
                self.source.consume(plain);
                plain
            } else {
                match bytes.first() {
                    Some(b'"') => {
                        self.source.consume(1);
                        self.closed = true;
                        if self.utf8.length != 0 {
                            return Err(invalid("incomplete UTF-8 in journal payload"));
                        }
                        return Ok(0);
                    }
                    Some(b'\\') => {
                        self.source.consume(1);
                        let value = escape(&mut self.source)?;
                        self.pending = 0..value.encode_utf8(&mut self.escaped).len();
                        return self.read(output);
                    }
                    Some(_) => return Err(invalid("unescaped control byte in journal payload")),
                    None => return Err(io::ErrorKind::UnexpectedEof.into()),
                }
            }
        };
        self.utf8.check(&output[..count])?;
        Ok(count)
    }
}

fn escape(source: &mut impl Read) -> io::Result<char> {
    let mut code = [0];
    source.read_exact(&mut code)?;
    Ok(match code[0] {
        byte @ (b'"' | b'\\' | b'/') => char::from(byte),
        b'b' => '\u{0008}',
        b'f' => '\u{000c}',
        b'n' => '\n',
        b'r' => '\r',
        b't' => '\t',
        b'u' => {
            let first = hex_escape(source)?;
            let value = if (0xd800..=0xdbff).contains(&first) {
                let mut prefix = [0; 2];
                source.read_exact(&mut prefix)?;
                if &prefix != b"\\u" {
                    return Err(invalid("invalid JSON surrogate pair"));
                }
                let second = hex_escape(source)?;
                if !(0xdc00..=0xdfff).contains(&second) {
                    return Err(invalid("invalid JSON surrogate pair"));
                }
                0x10000 + ((first - 0xd800) << 10) + second - 0xdc00
            } else {
                first
            };
            char::from_u32(value).ok_or_else(|| invalid("invalid JSON unicode escape"))?
        }
        _ => return Err(invalid("invalid JSON escape")),
    })
}

fn hex_escape(source: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    source.read_exact(&mut bytes)?;
    bytes.into_iter().try_fold(0, |value, byte| {
        char::from(byte)
            .to_digit(16)
            .map(|digit| (value << 4) | digit)
            .ok_or_else(|| invalid("invalid JSON unicode escape"))
    })
}

#[derive(Default)]
struct Utf8 {
    partial: [u8; 4],
    length: usize,
}

impl Utf8 {
    fn check(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        if self.length != 0 {
            let width = self.partial[0].leading_ones() as usize;
            let take = bytes.len().min(width - self.length);
            self.partial[self.length..self.length + take].copy_from_slice(&bytes[..take]);
            self.length += take;
            if self.length < width {
                return Ok(());
            }
            std::str::from_utf8(&self.partial[..width]).map_err(invalid)?;
            self.length = 0;
            bytes = &bytes[take..];
        }
        if let Err(error) = std::str::from_utf8(bytes) {
            if error.error_len().is_some() {
                return Err(invalid(error));
            }
            let suffix = &bytes[error.valid_up_to()..];
            self.partial[..suffix.len()].copy_from_slice(suffix);
            self.length = suffix.len();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_the_original_digest_through_split_escapes_and_unicode() {
        let id = Uuid::new_v4();
        let previous = "34".repeat(32);
        let facts = vec!["\r\nquoted \"🦀\" and \\ / 文 \u{0008}".to_owned()];
        let payload = serde_json::to_string(&facts).unwrap();
        let digest = batch_digest(2, &previous, &payload);
        let record = Record {
            sequence: 2,
            previous: previous.clone(),
            payload,
            digest: digest.clone(),
        };
        let line = json_line(&record).unwrap();
        let line = String::from_utf8(line)
            .unwrap()
            .replace("🦀", "\\ud83e\\udd80");
        let streamed = |line: &str, expected: &str| {
            read_canonical::<String>(
                BufReader::with_capacity(1, line.as_bytes()),
                id,
                2,
                Some(&previous),
                Some(expected),
            )
        };
        let batch = streamed(&line, &digest).unwrap().unwrap();
        assert_eq!(batch.facts, facts);
        assert_eq!(batch.receipt.digest, digest);
        assert!(streamed(&line, &previous).is_err());
        assert!(streamed(&line.replace("quoted", "Quoted"), &digest).is_err());
        assert!(streamed(&line.replace("\\udd80", "\\u1234"), &digest).is_err());
        assert!(streamed(line.trim_end(), &digest).unwrap().is_none());

        let corrupted = line.replace("quoted", "Quoted");
        let partial = project_canonical(
            BufReader::with_capacity(1, corrupted.as_bytes()),
            id,
            2,
            Some(&previous),
            Some(&digest),
            |prefix| {
                let mut start = [0; 1];
                prefix.read_exact(&mut start)?;
                assert_eq!(start, [b'[']);
                Ok(start)
            },
        );
        assert!(partial.is_err());
    }
}
