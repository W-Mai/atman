//! The `[media.*]` settings of image, audio and video generation. Operator tokens only. A stored
//! plain `api_key` never enters a response: a section only says whether one is set.
use crate::flows::FlowAddress;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use utoipa::ToSchema;

#[derive(
    Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Image,
    Audio,
    Video,
}

/// A flag, a number, a text or a list of texts, as the field asks. A number is one JSON number
/// whatever its kind: a count, a signed step or a fraction. The host reads a whole number as a
/// count or a step and the rest as a fraction.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, ToSchema)]
#[serde(untagged)]
pub enum MediaValue {
    Bool(bool),
    Number(f64),
    Text(String),
    List(Vec<String>),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaFieldType {
    Text,
    /// A whole number of zero or more.
    Number,
    /// Several texts. A form may take them comma separated.
    List,
    /// One of `choices`.
    Choice,
    /// A whole number that may be negative.
    Int,
    /// A number with a fraction.
    Float,
    /// On or off. Empty means the service decides.
    Bool,
    /// `key=value` lines, sent as a list of those lines. A value is text, a number, true or
    /// false, or a list in brackets. Text needs no quotes unless it looks like one of those.
    Map,
}

/// One setting a section accepts. Every client builds its form from these.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, ToSchema)]
pub struct MediaField {
    pub key: String,
    pub label: String,
    pub group: String,
    pub field_type: MediaFieldType,
    pub choices: Vec<String>,
    pub required: bool,
    /// What the tool uses when the setting is empty.
    pub default: Option<String>,
    /// The smallest value of a number field. A page checks it before it sends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    /// The largest value of a number field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    pub help: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, ToSchema)]
pub struct MediaSectionView {
    pub kind: MediaKind,
    pub fields: Vec<MediaField>,
    /// The section is present in config.toml.
    pub configured: bool,
    pub values: BTreeMap<String, MediaValue>,
    /// A plain `api_key` is stored in the section. Its value is never sent.
    pub has_api_key: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, ToSchema)]
pub struct MediaCatalog {
    pub scope: String,
    pub revision: String,
    /// Why media generation is off now, or keys a save repairs. Never quotes a value.
    pub problems: Vec<String>,
    /// OpenAI-compatible providers a section may name.
    pub providers: Vec<String>,
    pub sections: Vec<MediaSectionView>,
    /// The video example of the documentation, to start a section from.
    pub video_example: BTreeMap<String, MediaValue>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum MediaChange {
    /// Replace the section with these values. Empty values are left out of the file.
    Save {
        kind: MediaKind,
        values: BTreeMap<String, MediaValue>,
        /// Remove a stored plain `api_key`. Without it a stored key is kept.
        #[serde(default)]
        clear_api_key: bool,
    },
    Remove {
        kind: MediaKind,
    },
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MediaSettingsQuery {
    pub flow: FlowAddress,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct MediaSettingsPage {
    pub flow: FlowAddress,
    #[serde(flatten)]
    pub catalog: MediaCatalog,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MediaSettingsEdit {
    pub flow: FlowAddress,
    pub scope: String,
    pub revision: String,
    pub change: MediaChange,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct MediaSettingsReceipt {
    pub flow: FlowAddress,
    pub scope: String,
    pub kind: MediaKind,
    /// Why the saved tool would not start in the daemon's environment. The save has happened.
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EditHostMediaRequest {
    pub scope: String,
    pub revision: String,
    pub change: MediaChange,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct HostMediaReceipt {
    pub scope: String,
    pub kind: MediaKind,
    /// Why the saved tool would not start in the daemon's environment. The save has happened.
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl MediaChange {
    pub fn kind(&self) -> MediaKind {
        match self {
            Self::Save { kind, .. } | Self::Remove { kind } => *kind,
        }
    }
}
