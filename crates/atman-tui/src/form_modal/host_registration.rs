use crate::{
    ControlSender, TuiControl,
    control::ControlTicket,
    host_registration::{HostRegistration, HostRegistrationChange},
};

use super::{FormAnswer, FormKind, FormModal, FormQuestion, FormSubmission};

pub(super) struct RegistrationForm {
    entry: Option<HostRegistration>,
    import_candidates: Option<Vec<atman_runtime::ssh_config::ScannedSshHostEntry>>,
    remove: bool,
    pending: Option<ControlTicket>,
}

impl RegistrationForm {
    pub(super) fn is_remove(&self) -> bool {
        self.remove
    }

    pub(super) fn title(&self) -> &'static str {
        if self.remove {
            " Remove Host "
        } else if self.import_candidates.is_some() {
            " Import SSH Hosts "
        } else if self.entry.is_some() {
            " Edit Host "
        } else {
            " Add Host "
        }
    }
}

fn validate_registration(entry: &HostRegistration) -> Result<(), String> {
    if entry.alias.is_empty()
        || entry.alias.eq_ignore_ascii_case("local")
        || entry.alias.len() > 64
        || !entry
            .alias
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err(
            "Alias must be 1–64 letters, digits, '-' or '_' (and cannot be 'local')".into(),
        );
    }
    let trimmed = entry.endpoint.trim();
    let is_ssh = trimmed.starts_with("ssh://");
    if is_ssh {
        atman_runtime::ssh_tunnel::SshEndpoint::parse(trimmed)
            .map_err(|error| error.to_string())?;
    } else if !(trimmed.starts_with("https://")
        || trimmed.starts_with("http://127.0.0.1")
        || trimmed.starts_with("http://localhost")
        || trimmed.starts_with("http://[::1]"))
    {
        return Err("Endpoint requires https://, ssh://, or loopback http://".into());
    }
    if !(is_ssh && entry.token_env.is_empty())
        && (!entry
            .token_env
            .bytes()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
            || !entry
                .token_env
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_'))
    {
        return Err(
            "Token env var must be a valid variable name (e.g. ATMAN_BUILD_TOKEN; optional for ssh://)"
                .into(),
        );
    }
    Ok(())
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
                questions.push(text(
                    "alias",
                    "Host alias (letters, digits, - or _)".into(),
                    "build",
                ));
            }
            let prompt = entry.as_ref().map_or_else(
                || "Endpoint (https://..., ssh://..., or loopback http://...)".into(),
                |host| {
                    format!(
                        "Endpoint for {} (https://..., ssh://..., or loopback http://...)",
                        host.alias
                    )
                },
            );
            questions.push(text(
                "endpoint",
                prompt,
                "ssh://gpu-box or https://build.example.com/",
            ));
            questions.push(text(
                "token_env",
                "Operator token env var (optional for ssh://; auto-fetched over SSH)".into(),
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
            import_candidates: None,
            remove,
            pending: None,
        });
        Ok(())
    }

    pub(crate) fn open_ssh_host_import(
        &mut self,
        candidates: Vec<atman_runtime::ssh_config::ScannedSshHostEntry>,
    ) -> Result<(), String> {
        if self.open {
            return Err("Finish or close the current form first".into());
        }
        let options: Vec<String> = candidates
            .iter()
            .map(|entry| {
                let target = atman_runtime::ssh_config::SshConfigHost {
                    alias: entry.alias.clone(),
                    hostname: entry.hostname.clone(),
                    user: entry.user.clone(),
                    port: entry.port,
                    proxy_jump: entry.proxy_jump.clone(),
                    source: entry.source.clone(),
                }
                .display_target();
                if entry.suggested_alias != entry.alias {
                    format!("{} -> {} ({target})", entry.alias, entry.suggested_alias)
                } else {
                    format!("{} ({target})", entry.alias)
                }
            })
            .collect();
        self.attach_content(
            uuid::Uuid::now_v7().to_string(),
            vec![FormQuestion {
                id: "ssh_hosts".into(),
                kind: FormKind::MultiSelect {
                    prompt: "Select SSH hosts from ~/.ssh/config to import (ssh:// auto-tunnel)"
                        .into(),
                    options,
                    min: Some(1),
                    max: None,
                },
            }],
        );
        self.host_registration = Some(RegistrationForm {
            entry: None,
            import_candidates: Some(candidates),
            remove: false,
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
        } else if let Some(candidates) = &form.import_candidates {
            match answers.as_slice() {
                [FormAnswer::MultiSelected { indices, .. }] if !indices.is_empty() => {
                    let entries = indices
                        .iter()
                        .filter_map(|&idx| candidates.get(idx))
                        .map(|entry| HostRegistration {
                            alias: entry.suggested_alias.clone(),
                            endpoint: entry.endpoint.clone(),
                            token_env: String::new(),
                        })
                        .collect();
                    HostRegistrationChange::ImportMany(entries)
                }
                _ => {
                    self.pending_submission = None;
                    self.error = Some("Select at least one SSH host".into());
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
            if let Err(message) = validate_registration(&entry) {
                self.pending_submission = None;
                self.error = Some(message);
                return;
            }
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
