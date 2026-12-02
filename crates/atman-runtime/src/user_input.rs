mod command;
pub mod controls;
mod conversation;
mod image_paths;
pub mod preference_authority;
pub mod preferences;
mod submission;

pub use crate::flow_runtime::redirect::RedirectRejection;
pub use command::{
    CommandArguments, ResolvedCommand, decode_flow_argument, resolve_command, resolve_slash_command,
};
pub use conversation::{PreparedConversationEntry, prepare_conversation_entry};
pub use image_paths::image_path_token;
pub(crate) use image_paths::inline_image_paths;
pub use submission::{
    CourseCorrectionRejection, HumanInputAuthorization, HumanInputRequest, HumanInputService,
    image_path_base, import_user_image,
};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuoteSnapshot {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserInputPresentation {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<QuoteSnapshot>,
    /// Byte offsets in the authored prompt, indexed by the attached image order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_offsets: Vec<Option<usize>>,
}

impl UserInputPresentation {
    pub fn replace_prompt(&mut self, prompt: String) {
        if self.prompt != prompt {
            self.image_offsets.clear();
            self.prompt = prompt;
        }
    }

    pub fn model_text(&self) -> String {
        let Some(quote) = &self.quote else {
            return self.prompt.clone();
        };
        let quoted = quote
            .text
            .lines()
            .map(|line| {
                if line.is_empty() {
                    ">".to_owned()
                } else {
                    format!("> {line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!("{quoted}\n\n{}", self.prompt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_only_and_multiline_model_text() {
        let presentation = UserInputPresentation {
            image_offsets: Vec::new(),
            prompt: String::new(),
            quote: Some(QuoteSnapshot {
                text: "one\n\ntwo".into(),
            }),
        };
        assert_eq!(presentation.model_text(), "> one\n>\n> two\n\n");
    }
}
