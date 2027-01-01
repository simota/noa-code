use super::Transcript;
use super::advisor::advisor_summary;
use super::edit_reviews::RejectedEdits;
use super::notices::Notices;
use super::section::{COLLAPSED_REPLY_LINES, Kind, Section};
use crate::sessions;
use crate::tui::issue_links;
use crate::wall_clock::TimeFormat;
use noa_code_agent::{GoalEvaluation, ReplyMetadata, TaskInput};
use noa_code_core::{Block, FileLineChanges, Message, Provider, Role};
use std::sync::Arc;

impl Transcript {
    pub(crate) fn from_saved(saved: &noa_code_agent::SavedSession) -> Self {
        let mut transcript = Self::from_messages(
            &saved.messages,
            &saved.task_inputs,
            &saved.context.replies,
            &saved.context.goal_evaluations,
            &saved.context.peer_idle_notices,
            Default::default(),
        )
        .with_issue_host(issue_links::Host::for_directory(&saved.config.cwd));
        transcript.line_changes = saved.context.turn_line_changes;
        transcript
    }

    pub(in crate::tui) fn with_issue_host(mut self, host: Option<issue_links::Host>) -> Self {
        self.presentation.issue_host = host;
        self
    }

    pub(in crate::tui) fn with_pr_url_template(mut self, template: Option<Arc<str>>) -> Self {
        self.presentation.pr_url_template = template;
        self
    }

    pub(in crate::tui) fn with_max_prose_width(mut self, width: Option<usize>) -> Self {
        self.presentation.max_prose_width = width;
        self
    }

    pub(in crate::tui) fn with_time_format(mut self, format: TimeFormat) -> Self {
        self.presentation.time_format = format;
        self
    }

    pub(crate) fn from_state(state: &sessions::ConversationState) -> Self {
        let mut transcript = Self::with_notices(
            &state.history.0,
            state.journal.task_inputs(),
            &state.journal.context().replies,
            &state.journal.context().goal_evaluations,
            &state.journal.context().peer_idle_notices,
            state.rejected_edits.clone(),
            &state.notices,
        );
        transcript.line_changes = state.journal.context().turn_line_changes;
        transcript
    }

    pub(super) fn from_messages(
        messages: &[Message],
        inputs: &[Option<TaskInput>],
        replies: &[ReplyMetadata],
        goals: &[(usize, GoalEvaluation)],
        notices: &[(usize, String)],
        rejected_edits: RejectedEdits,
    ) -> Self {
        Self::with_notices(
            messages,
            inputs,
            replies,
            goals,
            notices,
            rejected_edits,
            &Notices::default(),
        )
    }

    pub(super) fn with_notices(
        messages: &[Message],
        inputs: &[Option<TaskInput>],
        replies: &[ReplyMetadata],
        goals: &[(usize, GoalEvaluation)],
        notices: &[(usize, String)],
        rejected_edits: RejectedEdits,
        outcomes: &Notices,
    ) -> Self {
        let mut transcript = Self {
            rejected_edits,
            notices: outcomes.clone(),
            ..Self::default()
        };
        let mut outcomes = outcomes.settled(messages.len()).into_iter().peekable();
        let mut replies = replies.iter();
        let mut goals = goals.iter().peekable();
        let mut notices = notices.iter().peekable();
        for (index, (message, input)) in sessions::with_task_inputs(messages, inputs).enumerate() {
            while let Some((_, outcome)) = outcomes.next_if(|(after, _)| *after <= index) {
                transcript.sections.push(outcome);
            }
            while let Some((_, notice)) = notices.next_if(|(after, _)| *after <= index) {
                transcript.peer_idle_notice(notice);
            }
            let metadata = (message.role == Role::Assistant)
                .then(|| replies.next())
                .flatten();
            transcript.append(
                message,
                input.map(|input| (input.text.as_str(), input.findings.as_deref())),
                metadata,
            );
            while let Some((_, evaluation)) = goals.next_if(|(after, _)| *after <= index + 1) {
                transcript.goal_evaluation(evaluation);
            }
        }
        for (_, notice) in notices {
            transcript.peer_idle_notice(notice);
        }
        transcript
            .sections
            .extend(outcomes.map(|(_, outcome)| outcome));
        transcript
    }

    pub(super) fn peer_idle_notice(&mut self, notice: &str) {
        self.push(Kind::Attachment, "Peer", notice);
        self.visible_messages += 1;
    }

    pub(super) fn goal_evaluation(&mut self, evaluation: &GoalEvaluation) {
        self.push(
            Kind::Attachment,
            crate::goal::evaluation_title(evaluation.verdict),
            &format!("{}\n{}", evaluation.condition, evaluation.reason),
        );
    }

    pub(super) fn append(
        &mut self,
        message: &Message,
        input: Option<(&str, Option<&str>)>,
        metadata: Option<&ReplyMetadata>,
    ) {
        let before = self.sections.len();
        let shell = crate::shell_mode::recorded_command(message);
        if let Some((task, findings)) = input {
            self.push(
                if shell.is_some() {
                    Kind::ShellPrompt
                } else {
                    Kind::Prompt
                },
                "You",
                task,
            );
            if let Some(findings) = findings {
                self.push(Kind::Attachment, "Review findings", findings);
            }
        } else if let Some(command) = shell {
            self.push(
                Kind::ShellPrompt,
                "You",
                &format!("! {}", noa_code_core::markup::unescape(command)),
            );
        }
        if message.role == Role::Assistant {
            self.partial.clear();
        }
        let mut reply_blocks = if message.role == Role::Assistant {
            issue_links::reply_blocks(message.blocks.iter().filter_map(|block| match block {
                Block::Text(text) => Some(text.as_str()),
                _ => None,
            }))
        } else {
            Vec::new()
        }
        .into_iter();
        let reply = reply_label(metadata);
        for (index, block) in message.blocks.iter().enumerate() {
            if shell.is_some() && index == 0 {
                continue;
            }
            if message.role == Role::User
                && let Block::Text(text) = block
                && let Some((stdout, stderr)) = crate::shell_mode::output_blocks(text)
            {
                let output = noa_code_core::markup::unescape(&format!("{stdout}{stderr}"));
                self.push(Kind::Attachment, "Shell output", &output);
                if shell.is_some() {
                    self.register_disclosure(before, self.sections.len() - 1);
                }
                continue;
            }
            match (message.role, block) {
                (Role::User, Block::Text(text)) if input.is_none() => self.push_user_text(text),
                (Role::Assistant, Block::Text(text)) => {
                    let block = reply_blocks.next().expect("assistant text block");
                    if !text.trim().is_empty() {
                        let index = self.sections.len();
                        let long = block.text.trim_end().lines().count() > COLLAPSED_REPLY_LINES;
                        self.sections.push(Section {
                            title: reply.clone(),
                            body: block.text,
                            kind: Kind::Reply,
                            issues: block.issues,
                            timestamp: None,
                            disclosure: long.then_some(index),
                            compact_tool: None,
                        });
                    }
                }
                (Role::User, Block::Image(image)) => {
                    self.push(Kind::Attachment, "Image attachment", image.media_type())
                }
                (Role::User, Block::Pdf(pdf)) => {
                    self.push(Kind::Attachment, "PDF attachment", &pdf.filename)
                }
                (Role::User, Block::ModelContext(context)) => self.push_model_context(context),
                (_, Block::ToolCall { id, name, input }) => {
                    self.push_tool_call(message.role, (id.as_str(), name.as_str(), input), &reply);
                }
                (
                    _,
                    Block::ToolResult {
                        call_id,
                        content,
                        parts,
                        is_error,
                    },
                ) => self.push_tool_result(index, call_id, content, parts, *is_error),
                (
                    Role::Assistant,
                    Block::Opaque {
                        provider: Provider::Anthropic,
                        raw,
                    },
                ) if raw["type"] == "advisor_tool_result" => {
                    if let Some(outcome) = noa_code_anthropic::advisor_result(raw) {
                        let (title, text) = advisor_summary(outcome);
                        self.push(Kind::Advisor, &title, text.unwrap_or_default());
                    }
                }
                (
                    Role::Assistant,
                    Block::Opaque {
                        provider: Provider::Anthropic,
                        raw,
                    },
                ) if raw["type"] == "thinking" || raw["type"] == "redacted_thinking" => {
                    self.push_thinking(raw, &reply);
                }
                (
                    Role::Assistant,
                    Block::Opaque {
                        provider: Provider::OpenAi,
                        raw,
                    },
                ) if raw["type"] == "reasoning" => self.push_reasoning_summary(raw, &reply),
                (_, Block::Opaque { raw, .. }) if raw["type"] == "compaction" => {
                    self.push(
                        Kind::Attachment,
                        "Context",
                        "The provider compacted earlier messages.",
                    );
                }
                _ => {}
            }
        }
        if message.role == Role::Assistant && self.sections.len() != before {
            self.finish_reply(before, metadata);
        }
        self.visible_messages += usize::from(self.sections.len() != before);
        self.message_index += 1;
    }

    pub(super) fn push(&mut self, kind: Kind, title: &str, body: &str) {
        if kind.is_prompt() {
            self.prompt_sections.push(self.sections.len());
            self.final_reply = None;
            self.line_changes = FileLineChanges::default();
        }
        self.sections.push(Section::new(kind, title, body));
    }

    pub(super) fn push_agent_message(&mut self, heading: &str, body: &str) {
        self.push_collapsible_message(Kind::AgentMessage, heading, body);
    }

    pub(super) fn push_collapsible_message(&mut self, kind: Kind, heading: &str, body: &str) {
        let index = self.sections.len();
        self.push(kind, heading, body);
        if !self.sections[index].body.trim().is_empty() {
            self.sections[index].disclosure = Some(index);
        }
    }

    pub(super) fn register_disclosure(&mut self, first: usize, result: usize) {
        if [first, result].into_iter().any(|index| {
            let section = &self.sections[index];
            section.disclosure.is_some()
                || sessions::shorten(&section.body).trim_end() != section.body.trim_end()
        }) {
            self.sections[first].disclosure = Some(first);
            self.sections[result].disclosure = Some(first);
        }
    }
}

fn reply_label(metadata: Option<&ReplyMetadata>) -> String {
    metadata
        .and_then(|metadata| metadata.model.as_deref())
        .map_or_else(
            || "Assistant".to_owned(),
            |model| format!("Assistant · {model}"),
        )
}
