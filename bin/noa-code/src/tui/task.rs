use super::editor::QueuedDraft;
use noa_code_agent::{HANDOFF_END, HANDOFF_START, INTERRUPTED_TURN_CONTEXT};
use noa_code_core::Block;
use noa_code_tools::{ForkedSkill, SkillContent};
use skills::skill_attachment;
use std::io;

mod builtin_prompts;
mod skills;

pub(super) const SKILL_MARKER: &str = "\n\n<selected_skill name=\"";
pub(crate) const FORKED_SKILL_RESULT: &str = "\n\n<forked_skill_result";

pub(crate) fn expanded_skill_names(text: &str) -> impl Iterator<Item = &str> {
    let inline = text.split(SKILL_MARKER).skip(1).filter_map(|block| {
        let (name, body) = block.split_once("\">\n")?;
        body.contains("\n</selected_skill>").then_some(name)
    });
    let forks = text.split(FORKED_SKILL_RESULT).skip(1).filter_map(|block| {
        let (name, rest) = block.strip_prefix(" name=\"")?.split_once('"')?;
        rest.starts_with(" status=\"ok\">").then_some(name)
    });
    inline.chain(forks)
}
const HOOK_MARKER: &str = "\n\n<hook_context event=\"DirectoryAdded\">\n";
pub(crate) const REVIEW_MARKER: &str = "\n\n<review_findings source=\"independent reviewer\">\n";

pub(crate) fn visible_task(task: &str) -> &str {
    let task = task
        .strip_prefix(INTERRUPTED_TURN_CONTEXT)
        .map_or(task, str::trim_start);
    let task = task
        .strip_prefix(HANDOFF_START)
        .and_then(|brief| brief.split_once(HANDOFF_END))
        .map_or(task, |(_, task)| task);
    let end = [
        SKILL_MARKER,
        REVIEW_MARKER,
        HOOK_MARKER,
        FORKED_SKILL_RESULT,
    ]
    .iter()
    .filter_map(|marker| task.find(marker))
    .min()
    .unwrap_or(task.len());
    &task[..end]
}

pub(super) fn ultrathink_keyword(text: &str) -> bool {
    let text = text.trim_start();
    if text.starts_with(['/', '!']) {
        return false;
    }
    let mut delimiters = Vec::new();
    let mut code_ticks = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        let previous = text[..index].chars().next_back();
        let boundary = |ch: char| ch.is_whitespace() || ",:;!?。、，：；！？".contains(ch);
        if code_ticks == 0 && ch == '\\' {
            chars.next();
            continue;
        }
        if ch == '`'
            && !delimiters
                .last()
                .is_some_and(|end| "'\"”’」』".contains(*end))
        {
            let mut ticks = 1;
            while chars.next_if(|&(_, next)| next == '`').is_some() {
                ticks += 1;
            }
            if code_ticks == 0 {
                code_ticks = ticks;
            } else if code_ticks == ticks {
                code_ticks = 0;
            }
            continue;
        }
        if code_ticks != 0 {
            continue;
        }
        match delimiters.last().copied() {
            Some(end) if ch == end => {
                delimiters.pop();
                continue;
            }
            Some('"' | '\'' | '”' | '’' | '」' | '』') => continue,
            _ => {}
        }
        let end = match ch {
            '(' => Some(')'),
            '[' => Some(']'),
            '{' => Some('}'),
            '（' => Some('）'),
            '［' => Some('］'),
            '【' => Some('】'),
            '"' => Some(ch),
            '\'' if previous.is_none_or(boundary) => Some(ch),
            '“' => Some('”'),
            '‘' => Some('’'),
            '「' => Some('」'),
            '『' => Some('』'),
            _ => None,
        };
        if let Some(end) = end {
            delimiters.push(end);
        }
        if delimiters.is_empty()
            && previous.is_none_or(boundary)
            && let Some(word) = text.get(index..index + "ultrathink".len())
            && word.eq_ignore_ascii_case("ultrathink")
        {
            let rest = &text[index + word.len()..];
            let end = rest.strip_prefix('.').unwrap_or(rest);
            if end.chars().next().is_none_or(boundary) {
                return true;
            }
        }
    }
    false
}

pub(crate) struct Task {
    pub(crate) text: String,
    pub(crate) bound_command: Option<crate::print_input::BoundCommand>,
    pub(super) terminal_input: bool,
    pub(super) user_prompt: bool,
    pub(super) input_blocks: Vec<Block>,
    pub(super) skills: Vec<InvokedSkill>,
    pub(super) selected_skill: Option<String>,
    pub(crate) forked_skill: Option<Box<ForkedSkill>>,
    pub(crate) findings: Option<String>,
    hook_context: String,
    submit_context: Option<Box<SubmitContext>>,
    peer_mentions: Option<Box<crate::peer_messaging::Mentions>>,
    pub(crate) prompt_diff: Option<Box<crate::review::PromptDiff>>,
    pub(crate) clipboard: Option<Box<crate::print_input::ClipboardInput>>,
    hook_prompt_id: Option<Box<str>>,
    pub(crate) scheduled: Option<Box<crate::scheduled_tasks::Fired>>,
}

#[derive(Default)]
struct SubmitContext {
    pub(super) messages: Vec<String>,
    pub(super) ide_selection: crate::ide::PromptSelection,
}

pub(super) struct InvokedSkill {
    pub(super) name: String,
    pub(super) arguments: String,
    pub(super) content: SkillContent,
}

pub(crate) struct SkillShellFailure {
    pub(crate) name: String,
    pub(crate) arguments: String,
    pub(crate) report: String,
}

impl Task {
    pub(crate) fn new(text: String) -> Self {
        Self {
            text,
            bound_command: None,
            terminal_input: false,
            user_prompt: false,
            input_blocks: Vec::new(),
            skills: Vec::new(),
            selected_skill: None,
            forked_skill: None,
            findings: None,
            hook_context: String::new(),
            submit_context: None,
            peer_mentions: None,
            prompt_diff: None,
            clipboard: None,
            hook_prompt_id: None,
            scheduled: None,
        }
    }

    pub(crate) fn hook_prompt_id(&mut self) -> io::Result<&str> {
        if self.hook_prompt_id.is_none() {
            self.hook_prompt_id =
                Some(crate::managed_sessions::random_session_id()?.into_boxed_str());
        }
        Ok(self.hook_prompt_id.as_deref().expect("hook prompt ID"))
    }

    pub(crate) fn is_user_prompt(&self) -> bool {
        self.user_prompt
    }

    pub(crate) fn from_channel(blocks: Vec<Block>) -> Self {
        Self::new("MCP channel event".into()).with_input_blocks(blocks)
    }

    pub(crate) fn is_channel(&self) -> bool {
        !self.user_prompt
            && self.input_blocks.iter().any(|block| {
                let Block::ModelContext(context) = block else {
                    return false;
                };
                context.starts_with("<channel source=\"")
                    || context.starts_with(crate::peer_messaging::MESSAGE_PREFIX)
                    || context.starts_with(crate::peer_messaging::DELIVERY_FAILURE_PREFIX)
            })
    }

    pub(crate) fn scheduled(fired: crate::scheduled_tasks::Fired) -> Self {
        Self {
            text: fired.prompt.clone(),
            scheduled: Some(Box::new(fired)),
            ..Self::new(String::new())
        }
    }

    pub(crate) fn from_terminal(text: String) -> Self {
        Self {
            terminal_input: true,
            ..Self::from_user(text)
        }
    }

    pub(crate) fn from_terminal_draft(draft: QueuedDraft) -> Self {
        let blocks = draft.input_blocks();
        let mut task = Self::from_terminal(draft.text.clone()).with_input_blocks(blocks);
        task.set_ide_selection(draft.ide_selection.clone());
        task.clipboard = Some(Box::new(crate::print_input::ClipboardInput::local(draft)));
        task
    }

    pub(crate) fn from_user(text: String) -> Self {
        Self {
            user_prompt: true,
            ..Self::new(text)
        }
    }

    pub(crate) fn ultrathink(&self) -> bool {
        self.user_prompt && ultrathink_keyword(&self.text)
            || self.skills.iter().any(|skill| {
                matches!(&skill.content, SkillContent::Inline { body, .. } if ultrathink_keyword(body))
            })
    }

    pub(crate) fn terminal_ultrathink(&self) -> bool {
        self.terminal_input && ultrathink_keyword(&self.text)
    }

    pub(crate) fn typed_plugin_install(&self) -> bool {
        self.terminal_input
            && self
                .clipboard
                .as_ref()
                .is_none_or(|input| input.draft.typed_plugin_install_prefix())
    }

    pub(crate) fn attach_ultrathink(&mut self) {
        self.add_submit_context(vec![
            "The user requested ultrathink for this turn. Reason carefully about the task and verify your conclusions."
                .into(),
        ]);
    }

    pub(crate) fn shell_command(&self) -> Option<&str> {
        (self.terminal_input && !self.has_attachments())
            .then(|| crate::shell_mode::command(&self.text))
            .flatten()
    }

    pub(crate) fn with_input_blocks(mut self, blocks: Vec<Block>) -> Self {
        self.input_blocks = blocks;
        self
    }

    pub(crate) fn has_attachments(&self) -> bool {
        !self.input_blocks.is_empty()
    }

    pub(crate) fn use_mcp_prompt(&mut self, blocks: Vec<Block>) {
        self.input_blocks = blocks;
        self.discard_skill_expansions();
    }

    pub(crate) fn attach_resources(&mut self, blocks: Vec<Block>) {
        if blocks.is_empty() {
            return;
        }
        if self.input_blocks.is_empty() {
            self.input_blocks.push(Block::Text(self.text.clone()));
        }
        self.input_blocks.extend(blocks);
    }

    pub(crate) fn resolve_peer_mentions(&mut self, peers: &crate::peer_messaging::Session) {
        if self.is_user_prompt() && self.shell_command().is_none() {
            self.peer_mentions = peers.mentions(&self.text).map(Box::new);
        }
    }

    pub(crate) fn attachment_text(&self) -> &str {
        self.peer_mentions
            .as_ref()
            .map_or(&self.text, |mentions| &mentions.attachment_text)
    }

    pub(crate) fn routing_text(&self) -> std::borrow::Cow<'_, str> {
        if self.input_blocks.is_empty() {
            return self.text.as_str().into();
        }
        let text = self
            .input_blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        if text.is_empty() {
            self.text.as_str().into()
        } else {
            text.into()
        }
    }

    pub(crate) fn add_hook_context(&mut self, messages: impl IntoIterator<Item = String>) {
        for message in messages {
            self.hook_context.push_str(HOOK_MARKER);
            self.hook_context.push_str(&message);
            self.hook_context.push_str("\n</hook_context>");
        }
    }

    pub(crate) fn add_submit_context(&mut self, messages: Vec<String>) {
        if !messages.is_empty() {
            self.submit_context
                .get_or_insert_with(Default::default)
                .messages
                .extend(messages);
        }
    }

    pub(crate) fn ide_selection(&self) -> crate::ide::PromptSelection {
        self.submit_context
            .as_ref()
            .map(|context| context.ide_selection.clone())
            .unwrap_or_default()
    }

    pub(crate) fn set_ide_selection(&mut self, selection: crate::ide::PromptSelection) {
        if self.submit_context.is_some()
            || !matches!(selection, crate::ide::PromptSelection::Current)
        {
            self.submit_context
                .get_or_insert_with(Default::default)
                .ide_selection = selection;
        }
    }

    pub(crate) fn into_stream_prompt(
        self,
    ) -> (String, Vec<Block>, Option<crate::print_input::BoundCommand>) {
        (self.text, self.input_blocks, self.bound_command)
    }

    pub(crate) fn prompt(&self, handoff: Option<&str>) -> Vec<Block> {
        let mut suffix = String::new();
        for skill in &self.skills {
            if let SkillContent::Inline { body, .. } = &skill.content {
                suffix.push_str(&skill_attachment(&skill.name, body));
            }
        }
        if let Some(findings) = &self.findings {
            suffix.push_str(REVIEW_MARKER);
            suffix.push_str(findings);
            suffix.push_str("\n</review_findings>");
        }
        suffix.push_str(&self.hook_context);
        let mut blocks = if self.input_blocks.is_empty() {
            vec![Block::Text(format!(
                "{}{}{suffix}",
                handoff.unwrap_or_default(),
                self.text
            ))]
        } else {
            let mut blocks = self.input_blocks.clone();
            if let Some(handoff) = handoff {
                blocks.insert(0, Block::Text(handoff.to_owned()));
            }
            if !suffix.is_empty() {
                blocks.push(Block::Text(suffix));
            }
            blocks
        };
        if let Some(context) = &self.submit_context {
            blocks.extend(context.messages.iter().cloned().map(Block::ModelContext));
        }
        if let Some(mentions) = &self.peer_mentions {
            blocks.push(Block::ModelContext(mentions.context.clone()));
        }
        blocks
    }

    pub(crate) fn is_instruction_audit(&self) -> bool {
        self.skills.iter().any(|skill| {
            skill.name == "doctor"
                && matches!(&skill.content, SkillContent::Inline { body, .. } if body == crate::doctor::AUDIT_PROMPT)
        })
    }
}
