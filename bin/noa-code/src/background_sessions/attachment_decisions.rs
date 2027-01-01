use std::io;

use noa_code_tools::AskUserQuestion;
use serde_json::{Value, json};

use super::attachment::Attachment;
use super::peek::{permission_description, question_answer};
use super::reply_delivery::{changed_question, prompt_frame};
use super::{ATTACHED_PERMISSION, RUN_COMMAND_BINDING};
use crate::{managed_sessions, tui};

pub(super) fn approval_prompt(request: &Value) -> String {
    let mut description = permission_description(request);
    if request["tool_name"] != AskUserQuestion::NAME {
        description.push_str(" [y/n]");
    }
    description
}

pub(crate) fn approval_request(request: &Value) -> bool {
    matches!(
        request["subtype"].as_str(),
        Some("can_use_tool" | crate::peer_messaging::ATTACHED_REVIEW)
    )
}

fn changed_permission() -> io::Error {
    io::Error::other("The pending permission changed. Review it before answering.")
}

impl Attachment {
    pub(crate) fn submit_permission(
        &mut self,
        displayed: &str,
        allowed: bool,
        comment: Option<&str>,
    ) -> io::Result<()> {
        let _operation = self.job.operation()?;
        if !self.job.active()? {
            return Err(io::Error::other("This session has stopped."));
        }
        self.read_answers()?;
        let frame = self
            .pending
            .front()
            .filter(|frame| frame["request_id"] == displayed)
            .ok_or_else(changed_permission)?;
        let response =
            self.attached_permission_response(displayed, &frame["request"], allowed, comment)?;
        self.send_decision(displayed.to_owned(), response)
    }

    fn attached_permission_response(
        &self,
        id: &str,
        request: &Value,
        allowed: bool,
        comment: Option<&str>,
    ) -> io::Result<Value> {
        if request[ATTACHED_PERMISSION] != true {
            return Err(changed_permission());
        }
        self.check_displayed_approval(id, request)?;
        Ok(json!({
            "behavior": if allowed { "allow" } else { "deny" },
            "message": "Denied in attached terminal.",
            (ATTACHED_PERMISSION): {"comment":comment},
        }))
    }

    fn check_displayed_approval(&self, id: &str, request: &Value) -> io::Result<()> {
        if self
            .job
            .find_pending_approval(|pending| pending == id)?
            .is_some_and(|(_, published)| published == *request)
        {
            Ok(())
        } else {
            Err(changed_permission())
        }
    }

    pub(crate) fn pending_question(&self) -> Option<(&str, &Value)> {
        let frame = self.pending.front()?;
        let request = &frame["request"];
        if request["tool_name"] != AskUserQuestion::NAME {
            return None;
        }
        Some((frame["request_id"].as_str().expect("approval ID"), request))
    }

    pub(crate) fn submit_question(
        &mut self,
        displayed: &str,
        answer: Option<Value>,
    ) -> io::Result<()> {
        let _operation = self.job.operation()?;
        if !self.job.active()? {
            return Err(io::Error::other("This session has stopped."));
        }
        self.read_answers()?;
        let (id, request) = self
            .pending_question()
            .filter(|(id, _)| *id == displayed)
            .ok_or_else(changed_question)?;
        let original = &request["input"];
        let Some((id, published)) = self.job.find_pending_approval(|pending| pending == id)? else {
            return Err(changed_question());
        };
        if published["tool_name"] != AskUserQuestion::NAME || published["input"] != *original {
            return Err(changed_question());
        }
        let response = match answer {
            Some(answer) => {
                let answer =
                    AskUserQuestion::accepted_answer(original, answer).map_err(io::Error::other)?;
                json!({"behavior":"allow","updatedInput":answer})
            }
            None => json!({"behavior":"deny","message":"The user dismissed the question."}),
        };
        self.send_decision(id, response)
    }

    fn send_decision(&mut self, id: String, response: Value) -> io::Result<()> {
        self.job.answer(&id, response)?;
        self.answered.insert(id);
        self.pending.pop_front();
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn submit(
        &mut self,
        prompt: &str,
        displayed: Option<&str>,
        send_now: bool,
        command_binding: bool,
        diff: Option<&crate::review::PromptDiff>,
    ) -> io::Result<()> {
        self.submit_content(prompt, displayed, send_now, command_binding, diff, None)
    }

    pub(crate) fn submit_content(
        &mut self,
        prompt: &str,
        displayed: Option<&str>,
        send_now: bool,
        command_binding: bool,
        diff: Option<&crate::review::PromptDiff>,
        clipboard: Option<&tui::QueuedDraft>,
    ) -> io::Result<()> {
        let _operation = self.job.operation()?;
        if !self.job.active()? {
            return Err(io::Error::other("This session has stopped."));
        }
        self.read_answers()?;
        let pending = self.pending.front();
        let id = pending.and_then(|value| value["request_id"].as_str());
        if displayed != id
            || command_binding && (id.is_some() || self.job.pending_approval()?.is_some())
        {
            return Err(io::Error::other(
                "The pending request changed. Review it before sending.",
            ));
        }
        if let Some((request, id)) = pending.zip(id) {
            let response = if request["request"]["tool_name"] == AskUserQuestion::NAME {
                question_answer(&request["request"]["input"], prompt)?
            } else {
                let allowed = match prompt.trim() {
                    reply if tui::typed_yes(reply) => true,
                    reply if tui::typed_no(reply) => false,
                    _ => return Err(io::Error::other("Enter y or n for the permission request.")),
                };
                let request = &request["request"];
                if request[ATTACHED_PERMISSION] == true {
                    self.attached_permission_response(id, request, allowed, None)?
                } else {
                    if request["subtype"] == crate::peer_messaging::ATTACHED_REVIEW {
                        self.check_displayed_approval(id, request)?;
                    }
                    json!({"behavior":if allowed {"allow"} else {"deny"},"message":"Denied in attached terminal."})
                }
            };
            self.send_decision(id.to_owned(), response)?;
        } else if command_binding {
            self.job.send(&json!({
                "type":"control_request", "request_id":managed_sessions::random_session_id()?,
                "request":{"subtype":RUN_COMMAND_BINDING,"command":prompt},
            }))?;
        } else if send_now && prompt.is_empty() {
            self.job.send(&json!({
                "type":"control_request", "request_id":managed_sessions::random_session_id()?,
                "request":{"subtype":"interrupt","noa_queued_only":true},
            }))?;
        } else if send_now || diff.is_some() || clipboard.is_some() {
            let mut frame = prompt_frame(prompt, clipboard);
            if send_now {
                frame["noa_send_now"] = true.into();
            }
            if let Some(diff) = diff {
                frame["noa_diff"] = diff.value();
            }
            self.job.send(&frame)?;
        } else {
            self.job.send_prompt(prompt)?;
        }
        Ok(())
    }
}
