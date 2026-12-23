use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use noa_code_core::instruction_markdown::{InstructionAttachment, InstructionLoad};
use noa_code_core::{
    Block, Message, ModelClient, ModelError, Role, StopReason, TokenUsage, Tool, ToolContext,
    ToolSpec,
};

use crate::{
    ContextCompaction, Failure, FallbackChain, INTERRUPTED_TURN_CONTEXT, MessageLog, Observer,
    RequestModels, Retry, SystemPromptUpdate, TurnEvent, TurnSchedule, TurnStep, compaction,
    relocated_system_contexts,
};

mod history;
mod run;
mod tools;
pub use history::{BUDGET_LIMIT_REACHED, QueuedInput, has_compaction_summary, response_text};
pub(crate) use history::{UNKNOWN_TOOL_OUTCOME, append_hook_context, record};
use history::{append_with_start_hooks, context_exceeded_text, recover_tool_batch};

pub struct Agent {
    pub client: Box<dyn ModelClient>,
    pub fallback: Option<FallbackChain>,
    pub tools: Vec<Box<dyn Tool>>,
    pub system: String,
    pub system_update: Arc<RwLock<SystemPromptUpdate>>,
    pub file_instructions: Option<Arc<FileInstructionLookup>>,
    pub cx: ToolContext,
    pub additional_directories: Vec<PathBuf>,
    pub max_turns: usize,
    pub retry: Retry,
}

pub type FileInstructionLookup = dyn Fn(&Path) -> Vec<FileInstruction> + Send + Sync;
pub type InstructionObserver = dyn Fn(InstructionLoad) + Send + Sync;

pub struct FileInstruction {
    pub text: String,
    load: InstructionLoad,
    observer: Arc<InstructionObserver>,
}

impl FileInstruction {
    pub fn observe(attachment: InstructionAttachment, observer: Arc<InstructionObserver>) -> Self {
        Self {
            text: attachment.text,
            load: attachment.load,
            observer,
        }
    }

    pub fn deliver(self) -> String {
        (self.observer)(self.load);
        self.text
    }
}

pub fn has_file_instruction(messages: &[Message], guide: &str) -> bool {
    messages
        .iter()
        .rev()
        .take_while(|message| !has_compaction_summary(message))
        .filter(|message| message.role == Role::User)
        .flat_map(|message| &message.blocks)
        .any(|block| match block {
            Block::ModelContext(context) => context == guide,
            Block::ToolResult { content, .. } => content.contains(guide),
            _ => false,
        })
}

pub struct AgentTurn<'a> {
    pub(crate) agent: &'a Agent,
    pub(crate) primary_model: Option<String>,
    pub(crate) request_models: Option<Arc<RequestModels>>,
    pub(crate) selected: usize,
    pub(crate) refused_to: Option<usize>,
    pub(crate) latest_usage: Option<TokenUsage>,
}

pub(crate) struct TurnTools<'a> {
    pub(crate) available: Vec<&'a dyn Tool>,
    pub(crate) specs: Vec<ToolSpec>,
}

impl<'a> TurnTools<'a> {
    pub(crate) fn new(candidates: &[&'a dyn Tool], abbreviate: bool) -> Self {
        let available: Vec<_> = candidates
            .iter()
            .copied()
            .filter(|tool| tool.available())
            .collect();
        let specs = available
            .iter()
            .map(|tool| {
                let mut spec = tool.spec();
                if abbreviate
                    && !matches!(
                        spec.name.as_str(),
                        "Agent" | "Skill" | "ToolSearch" | "project_context" | "bash"
                    )
                {
                    spec.description = abbreviate_tool_description(&spec.description);
                }
                spec
            })
            .collect();
        Self { available, specs }
    }
}

pub fn abbreviate_tool_description(description: &str) -> String {
    let trimmed = description.trim();
    let first_line = trimmed.lines().next().unwrap_or(trimmed).trim();
    if let Some((sentence, _)) = first_line.split_once(". ") {
        format!("{sentence}.")
    } else {
        first_line.to_owned()
    }
}

pub struct ForkParent {
    pub client: Arc<dyn ModelClient>,
    pub model: Option<String>,
    pub tools: Vec<Arc<dyn Tool>>,
    pub system: String,
    pub messages: Vec<Message>,
    pub compaction: Option<ContextCompaction>,
}

impl AgentTurn<'_> {
    fn fork_parent(
        &self,
        messages: &[Message],
        compaction: Option<&ContextCompaction>,
        tools: &[&dyn Tool],
    ) -> Option<ForkParent> {
        Some(ForkParent {
            client: self.active_client().shared_client()?,
            model: self.active_model().map(str::to_owned),
            tools: tools
                .iter()
                .map(|tool| tool.shared_tool())
                .collect::<Option<_>>()?,
            system: self.agent.system_prompt().into_owned(),
            messages: messages.to_vec(),
            compaction: compaction.cloned(),
        })
    }
}

#[derive(Debug, PartialEq)]
pub struct Outcome {
    pub stop: StopReason,
    pub final_text: String,
    pub messages: Vec<Message>,
}

impl Outcome {
    pub fn budget_exceeded(messages: Vec<Message>) -> Self {
        Self {
            stop: StopReason::Other(BUDGET_LIMIT_REACHED.into()),
            final_text: BUDGET_LIMIT_REACHED.into(),
            messages,
        }
    }
    pub fn interrupted(messages: Vec<Message>) -> Self {
        Self {
            stop: StopReason::Interrupted,
            final_text: "Turn interrupted. Submit a new prompt to continue.".into(),
            messages,
        }
    }

    pub fn context_exceeded(messages: Vec<Message>, cause: &str) -> Self {
        Self {
            stop: StopReason::ContextExceeded,
            final_text: context_exceeded_text(cause),
            messages,
        }
    }

    pub fn failed(messages: Vec<Message>, failure: &Failure) -> Self {
        Self {
            stop: StopReason::Failed(failure.to_string()),
            final_text: format!(
                "Model request failed: {failure}. The conversation so far is kept; send a new prompt or resume the saved session to continue."
            ),
            messages,
        }
    }
}

impl Agent {
    pub fn response_language_instruction(&self) -> Option<String> {
        self.system_update
            .read()
            .expect("system prompt update")
            .response_language_instruction()
    }

    pub fn system_prompt(&self) -> Cow<'_, str> {
        self.system_update
            .read()
            .expect("system prompt update")
            .apply(&self.system)
    }

    pub(crate) fn missing_dynamic_context(&self, messages: &[Message]) -> Option<String> {
        let context = self
            .system_update
            .read()
            .expect("system prompt update")
            .dynamic_context(&self.system)?;
        let from = messages
            .iter()
            .rposition(has_compaction_summary)
            .map_or(0, |index| index + 1);
        (relocated_system_contexts(&messages[from..]).next_back() != Some(context.as_str()))
            .then_some(context)
    }

    pub fn turn(&self) -> AgentTurn<'_> {
        AgentTurn {
            agent: self,
            primary_model: None,
            request_models: None,
            selected: 0,
            refused_to: None,
            latest_usage: None,
        }
    }

    pub fn keep_stopped_prompt(
        &self,
        blocks: Vec<Block>,
        messages: &mut Vec<Message>,
        previous_stop: Option<&StopReason>,
        observer: &mut dyn Observer,
        log: &mut dyn MessageLog,
    ) -> Result<StopReason, ModelError> {
        let after = log.context_compaction().map_or(0, ContextCompaction::after);
        let mut log = Some(log);
        recover_tool_batch(messages, after, previous_stop, observer, &mut log)?;
        let stop = if previous_stop == Some(&StopReason::ContextExceeded) {
            StopReason::ContextExceeded
        } else {
            StopReason::EndTurn
        };
        self.append_prompt(
            (blocks, None),
            messages,
            previous_stop,
            Some(&stop),
            observer,
            &mut log,
        )?;
        Ok(stop)
    }

    fn append_prompt(
        &self,
        (mut blocks, git_snapshot): (Vec<Block>, Option<String>),
        messages: &mut Vec<Message>,
        previous_stop: Option<&StopReason>,
        stop: Option<&StopReason>,
        observer: &mut dyn Observer,
        log: &mut Option<&mut dyn MessageLog>,
    ) -> Result<(), ModelError> {
        let mut prefix = if messages.is_empty() {
            let mut environment = format!(
                "<environment>\nworking directory: {}\n",
                self.cx.cwd.display()
            );
            for directory in &self.additional_directories {
                environment.push_str(&format!("additional working directory: {directory:?}\n"));
            }
            environment.push_str("</environment>\n\n");
            environment
        } else {
            String::new()
        };
        if previous_stop == Some(&StopReason::Interrupted) {
            prefix.push_str(INTERRUPTED_TURN_CONTEXT);
            prefix.push_str("\n\n");
        }
        if !prefix.is_empty() {
            if let Some(Block::Text(text)) = blocks.first_mut() {
                text.insert_str(0, &prefix);
            } else {
                blocks.insert(0, Block::Text(prefix.trim_end().to_owned()));
            }
        }
        let context = observer.take_model_context_with_log(log.as_deref());
        blocks.splice(
            0..0,
            self.missing_dynamic_context(messages)
                .into_iter()
                .chain(git_snapshot.map(compaction::git_status_context))
                .chain(context.text)
                .map(Block::ModelContext),
        );
        append_with_start_hooks(
            messages,
            log,
            Message {
                role: Role::User,
                blocks,
            },
            stop,
            context.start_hook_outputs,
        )?;
        observer.on_user_input(messages.last().expect("recorded user input"));
        Ok(())
    }

    pub async fn run(
        &self,
        task: &str,
        observer: &mut dyn Observer,
    ) -> Result<Outcome, ModelError> {
        self.run_from(Some(task), Vec::new(), None, observer, None)
            .await
    }

    pub async fn run_from(
        &self,
        task: Option<&str>,
        messages: Vec<Message>,
        previous_stop: Option<StopReason>,
        observer: &mut dyn Observer,
        log: Option<&mut dyn MessageLog>,
    ) -> Result<Outcome, ModelError> {
        let task = task.map(|text| vec![Block::Text(text.to_owned())]);
        Box::pin(
            self.turn()
                .run_from_blocks(task, messages, previous_stop, observer, log),
        )
        .await
    }
}

async fn advance_turn(
    observer: &mut dyn Observer,
    local: &mut TurnSchedule,
    event: TurnEvent,
) -> Result<TurnStep, ModelError> {
    match observer.turn_driver() {
        Some(driver) => driver.advance(event).await,
        None => local.advance(event),
    }
}

fn unexpected_turn_step() -> ModelError {
    ModelError::Protocol("Unexpected agent turn step.".into())
}
