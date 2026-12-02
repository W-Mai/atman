//! Bounded, self-contained authored audio. Retained messages and forks own the encoded bytes.

use std::{fmt, sync::Arc};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

use crate::error::RuntimeError;

pub const MAX_PROMPT_AUDIO_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioFormat {
    Wav,
    Mp3,
}

impl AudioFormat {
    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Wav => "audio/wav",
            Self::Mp3 => "audio/mpeg",
        }
    }

    fn matches(self, bytes: &[u8]) -> bool {
        match self {
            Self::Wav => {
                bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WAVE"
            }
            Self::Mp3 => {
                bytes.len() >= 4
                    && (bytes.starts_with(b"ID3")
                        || (bytes[0] == 0xff && bytes[1] & 0xe0 == 0xe0 && bytes[1] & 0x06 != 0))
            }
        }
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "AudioWire")]
pub struct AudioSource {
    format: AudioFormat,
    data: Arc<str>,
}

#[derive(Deserialize)]
struct AudioWire {
    format: AudioFormat,
    data: String,
}

impl TryFrom<AudioWire> for AudioSource {
    type Error = RuntimeError;

    fn try_from(value: AudioWire) -> Result<Self, Self::Error> {
        Self::validated(value.format, value.data)
    }
}

impl fmt::Debug for AudioSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioSource")
            .field("format", &self.format)
            .field("bytes", &self.bytes())
            .finish()
    }
}

impl AudioSource {
    pub fn new(mime_type: &str, data: String) -> Result<Self, RuntimeError> {
        let format = match mime_type {
            "audio/wav" | "audio/wave" | "audio/x-wav" => AudioFormat::Wav,
            "audio/mpeg" | "audio/mp3" => AudioFormat::Mp3,
            _ => return Err(attachment("audio input requires WAV or MP3")),
        };
        Self::validated(format, data)
    }

    fn validated(format: AudioFormat, data: String) -> Result<Self, RuntimeError> {
        if data.len() > MAX_PROMPT_AUDIO_BYTES.div_ceil(3) * 4 {
            return Err(attachment("audio exceeds the prompt size limit"));
        }
        let bytes = STANDARD
            .decode(&data)
            .map_err(|_| attachment("invalid audio base64"))?;
        if bytes.len() > MAX_PROMPT_AUDIO_BYTES {
            return Err(attachment("audio exceeds the prompt size limit"));
        }
        if !format.matches(&bytes) {
            return Err(attachment("audio bytes do not match the declared format"));
        }
        Ok(Self {
            format,
            data: data.into(),
        })
    }

    pub fn format(&self) -> AudioFormat {
        self.format
    }

    pub fn data(&self) -> &str {
        &self.data
    }

    pub fn bytes(&self) -> usize {
        self.data.len() / 4 * 3 - (self.data.len() - self.data.trim_end_matches('=').len())
    }
}

pub(crate) fn attachment(reason: impl Into<String>) -> RuntimeError {
    RuntimeError::AttachmentError {
        reason: reason.into(),
    }
}

pub(crate) fn validate_route(
    model: &crate::model_registry::ModelCallConfig,
    provider: Option<&dyn crate::provider::Provider>,
) -> Result<(), RuntimeError> {
    if provider.is_some_and(crate::provider::Provider::supports_audio_input)
        && model
            .info
            .capabilities
            .input_modalities
            .contains(&crate::provider::InputModality::Audio)
    {
        return Ok(());
    }
    Err(attachment(format!(
        "model `{}` and its provider API must support audio input",
        model.info.name
    )))
}
