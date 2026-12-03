use crate::{
    ControlSender, TuiControl,
    control::ControlTicket,
    host_registration::{HostRegistration, HostRegistrationChange},
};

use super::{FormAnswer, FormKind, FormModal, FormQuestion, FormSubmission};

pub(super) struct RegistrationForm {
    entry: Option<HostRegistration>,
    remove: bool,
    pending: Option<ControlTicket>,
}

impl FormModal {
    pub(crate) fn open_host_registration(
        &mut self,
        entry: Option<HostRegistration>,
        remove: bool,
    ) -> Result<(), String> {
        if self.open {
            return Err("Finish or close the current form first".into());
        }
        let text = |id: &str, prompt: String, placeholder: &str| FormQuestion {
            id: id.into(),
            kind: FormKind::Text {
                prompt,
                placeholder: Some(placeholder.into()),
                multiline: false,
            },
        };
        let mut questions = Vec::new();
        if remove {
            let alias = &entry.as_ref().ok_or("Host registration has changed")?.alias;
            questions.push(FormQuestion {
                id: "remove".into(),
                kind: FormKind::Confirm {
                    prompt: format!("Remove {alias} from this computer's Host list?"),
                },
            });
        } else {
            if entry.is_none() {
                questions.push(text("alias", "Host alias".into(), "build"));
            }
            let prompt = entry.as_ref().map_or_else(
                || "Endpoint".into(),
                |host| format!("Endpoint for {}", host.alias),
            );
            questions.push(text("endpoint", prompt, "https://build.example.com/"));
            questions.push(text(
                "token_env",
                "Operator token environment variable name".into(),
                "ATMAN_BUILD_TOKEN",
            ));
        }
        self.attach_content(uuid::Uuid::now_v7().to_string(), questions);
        if let Some(entry) = &entry
            && !remove
        {
            self.draft_answers[0] = Some(FormAnswer::TextEntered {
                text: entry.endpoint.clone(),
            });
            self.draft_answers[1] = Some(FormAnswer::TextEntered {
                text: entry.token_env.clone(),
            });
            self.reset_question_state();
        }
        self.host_registration = Some(RegistrationForm {
            entry,
            remove,
            pending: None,
        });
        Ok(())
    }

    pub(super) fn dispatch_host_registration(
        &mut self,
        submission: FormSubmission,
        tx: Option<&ControlSender>,
    ) {
        let Some(form) = self.host_registration.as_mut() else {
            return;
        };
        let FormSubmission::Submitted { answers } = submission else {
            self.close();
            return;
        };
        let change = if form.remove {
            match (form.entry.clone(), answers.as_slice()) {
                (Some(entry), [FormAnswer::Confirmed { value: true }]) => {
                    HostRegistrationChange::Remove(entry)
                }
                _ => {
                    self.close();
                    return;
                }
            }
        } else {
            let entry = match (form.entry.as_ref(), answers.as_slice()) {
                (
                    None,
                    [
                        FormAnswer::TextEntered { text: alias },
                        FormAnswer::TextEntered { text: endpoint },
                        FormAnswer::TextEntered { text: token_env },
                    ],
                ) => HostRegistration {
                    alias: alias.trim().to_owned(),
                    endpoint: endpoint.trim().to_owned(),
                    token_env: token_env.trim().to_owned(),
                },
                (
                    Some(entry),
                    [
                        FormAnswer::TextEntered { text: endpoint },
                        FormAnswer::TextEntered { text: token_env },
                    ],
                ) => HostRegistration {
                    alias: entry.alias.clone(),
                    endpoint: endpoint.trim().to_owned(),
                    token_env: token_env.trim().to_owned(),
                },
                _ => {
                    self.pending_submission = None;
                    self.error = Some("Complete the Host fields".into());
                    return;
                }
            };
            HostRegistrationChange::Save {
                expected: form.entry.clone(),
                entry,
            }
        };
        form.pending = tx.and_then(|tx| {
            tx.send_tracked(TuiControl::SaveHostRegistration(Box::new(change)))
                .ok()
                .flatten()
        });
        if form.pending.is_none() {
            self.pending_submission = None;
            self.error = Some("Host registration is unavailable".into());
        }
    }

    pub(crate) fn host_registration_result(
        &mut self,
        ticket: Option<&ControlTicket>,
        error: Option<&str>,
    ) {
        let Some(form) = &mut self.host_registration else {
            return;
        };
        if !form
            .pending
            .as_ref()
            .is_some_and(|pending| Some(pending) == ticket)
        {
            return;
        }
        if let Some(error) = error {
            form.pending = None;
            self.pending_submission = None;
            self.error = Some(error.to_owned());
        } else {
            self.close();
        }
    }
}
