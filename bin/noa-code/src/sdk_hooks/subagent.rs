use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use noa_code_agent::{ContextCompaction, Interrupt, has_compaction_summary};
use noa_code_core::{Block, Message};
use serde_json::{Map, Value, json};

use super::SUBAGENT_START;
use super::output::{event, hook_context};
use super::tool_dispatch::ToolHookAnswer;
use super::tool_hooks::ToolHooks;
use crate::auto_permission::Classifier;
use crate::managed_sessions::random_session_id;

pub(super) fn new_subagent_context(
    notes: Vec<String>,
    history: &[Message],
    compaction: Option<&ContextCompaction>,
) -> Vec<Block> {
    if notes.is_empty() {
        return Vec::new();
    }
    let history = compaction.map_or_else(
        || std::borrow::Cow::Borrowed(history),
        |compaction| compaction.project(history, None),
    );
    let after = history
        .iter()
        .rposition(has_compaction_summary)
        .map_or(0, |index| index + 1);
    let mut retained: BTreeSet<_> = history[after..]
        .iter()
        .flat_map(|message| &message.blocks)
        .filter_map(|block| match block {
            Block::ModelContext(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    notes
        .iter()
        .filter(|text| retained.insert(text.as_str()))
        .cloned()
        .map(Block::ModelContext)
        .collect()
}

impl ToolHooks {
    pub(crate) fn for_subagent(
        mut self,
        id: Option<&str>,
        kind: &str,
        cwd: &Path,
        transcript: Option<&Path>,
        plan: bool,
        profile_hooks: Map<String, Value>,
    ) -> io::Result<Self> {
        self.directories =
            self.directories
                .for_subagent_hooks(&self.session.cwd, cwd, profile_hooks);
        self.agent_id = Some(id.map_or_else(random_session_id, |id| Ok(id.to_owned()))?);
        self.session.agent_type = Some(kind.into());
        self.session.cwd = cwd.to_owned();
        self.session.auto_classifier = self
            .session
            .auto_classifier
            .as_ref()
            .map(Classifier::for_subagent);
        let transcript = transcript.map(Path::to_owned).unwrap_or_default();
        self.parent_transcript = Some(std::mem::replace(
            &mut self.session.transcript_path,
            transcript,
        ));
        self.plan = plan;
        Ok(self)
    }

    pub(crate) async fn subagent_start(
        &self,
        history: &[Message],
        compaction: Option<&ContextCompaction>,
        interrupt: Option<&Interrupt>,
    ) -> Vec<Block> {
        let kind = self.session.agent_type.as_deref().expect("subagent type");
        let callbacks: Vec<_> = self
            .hooks
            .subagent_start
            .iter()
            .filter(|callback| callback.matches(kind))
            .collect();
        if callbacks.is_empty()
            && self
                .directories
                .turn_hooks(SUBAGENT_START, kind)
                .next()
                .is_none()
        {
            return Vec::new();
        }
        let mut input = self.base_input(SUBAGENT_START);
        if let Some(path) = &self.parent_transcript {
            input["transcript_path"] = json!(path.to_string_lossy());
        }
        let mut notes = Vec::new();
        let answers = self
            .invoke_turn_hooks(
                SUBAGENT_START,
                kind,
                callbacks.into_iter(),
                &input,
                interrupt,
            )
            .await;
        for answer in answers {
            match answer {
                ToolHookAnswer::Output(output, _) if output["async"] != true => {
                    if let Some(message) = output["systemMessage"]
                        .as_str()
                        .filter(|text| !text.trim().is_empty())
                    {
                        self.emit_notice(event(
                            "notice",
                            format!("{SUBAGENT_START} says: {message}"),
                        ));
                    }
                    if let Some(context) = output["hookSpecificOutput"]["additionalContext"]
                        .as_str()
                        .filter(|text| !text.trim().is_empty())
                    {
                        notes.push(hook_context("SubagentStart hook context", context));
                    }
                }
                ToolHookAnswer::Warning { notice, .. } => self.emit_notice(notice),
                ToolHookAnswer::Output(_, _) => (),
            }
        }
        new_subagent_context(notes, history, compaction)
    }
}
