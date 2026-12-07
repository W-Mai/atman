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
    Number(#[serde(serialize_with = "whole_as_integer")] f64),
    Text(String),
    List(Vec<String>),
}

/// The largest whole number a JSON number holds exactly, plus one.
const EXACT_LIMIT: f64 = 9_007_199_254_740_992.0;

/// A whole number goes out as a JSON integer (`4`, not `4.0`), so that a client built before the
/// number kinds were merged still decodes the counts it knows as `u64`.
fn whole_as_integer<S: serde::Serializer>(number: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    if number.fract() == 0.0 && number.abs() < EXACT_LIMIT {
        serializer.serialize_i64(*number as i64)
    } else {
        serializer.serialize_f64(*number)
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_whole_number_goes_out_as_an_integer_and_a_fraction_as_a_fraction() {
        let text = |number| serde_json::to_string(&MediaValue::Number(number)).unwrap();
        assert_eq!(text(4.0), "4");
        assert_eq!(text(0.0), "0");
        assert_eq!(text(-3.0), "-3");
        assert_eq!(text(5000.0), "5000");
        assert_eq!(text(9_007_199_254_740_991.0), "9007199254740991");
        assert_eq!(text(1.25), "1.25");
        assert_eq!(text(-0.5), "-0.5");
        // Beyond what an integer holds exactly the number stays a float.
        assert!(text(9_007_199_254_740_992.0).contains(['.', 'e', 'E']));
        assert!(text(1e300).contains(['.', 'e', 'E']));
        // A client built before the change reads the count as `u64`.
        let value: serde_json::Value = serde_json::from_str(&text(4.0)).unwrap();
        assert_eq!(value.as_u64(), Some(4));
        // And the new reader takes both spellings back.
        for body in ["4", "4.0"] {
            assert_eq!(
                serde_json::from_str::<MediaValue>(body).unwrap(),
                MediaValue::Number(4.0)
            );
        }
    }
}
