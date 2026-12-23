use std::collections::VecDeque;

use noa_code_core::{ModelError, StopReason};

#[derive(Clone, Debug, PartialEq)]
pub enum TurnEvent {
    Start { max_rounds: usize, resuming: bool },
    Model(StopReason),
    PrepareTools(Vec<bool>),
    DispatchTools { serial: bool },
    DispatchToolGroups(Vec<usize>),
    ToolGroupComplete,
    Tools { final_answer: bool },
    StopHook { blocked: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub enum TurnStep {
    Request { resuming: bool },
    RunTools,
    PrepareTools { exclusive: Option<usize> },
    RunTool(usize),
    RunToolsTogether,
    RunToolGroup { start: usize, end: usize },
    ToolsDispatched,
    CheckStop { active: bool, consecutive: usize },
    Finished,
    Limit,
    Stop(StopReason),
}

#[async_trait::async_trait]
pub trait TurnDriver: Send {
    async fn advance(&mut self, event: TurnEvent) -> Result<TurnStep, ModelError>;
}

#[derive(Clone)]
pub struct TurnSchedule {
    step: TurnStep,
    remaining: usize,
    tool_count: usize,
    groups: VecDeque<usize>,
    hook_active: bool,
    consecutive: usize,
}

impl Default for TurnSchedule {
    fn default() -> Self {
        Self {
            step: TurnStep::Finished,
            remaining: 0,
            tool_count: 0,
            groups: VecDeque::new(),
            hook_active: false,
            consecutive: 0,
        }
    }
}

impl TurnSchedule {
    pub fn advance(&mut self, event: TurnEvent) -> Result<TurnStep, ModelError> {
        self.step = match (&self.step, event) {
            (
                _,
                TurnEvent::Start {
                    max_rounds,
                    resuming,
                },
            ) => {
                *self = Self::default();
                self.remaining = max_rounds.saturating_add(usize::from(resuming));
                self.request(resuming)
            }
            (TurnStep::Request { .. }, TurnEvent::Model(StopReason::Continue)) => {
                self.request(false)
            }
            (TurnStep::Request { .. }, TurnEvent::Model(StopReason::ToolUse)) => {
                self.consecutive = 0;
                TurnStep::RunTools
            }
            (TurnStep::RunTools, TurnEvent::PrepareTools(exclusive)) => {
                self.tool_count = exclusive.len();
                TurnStep::PrepareTools {
                    exclusive: if self.tool_count > 1 {
                        exclusive.into_iter().position(|alone| alone)
                    } else {
                        None
                    },
                }
            }
            (TurnStep::PrepareTools { exclusive }, TurnEvent::DispatchTools { serial }) => {
                if self.tool_count > 0 && (exclusive.is_some() || serial) {
                    TurnStep::RunTool(0)
                } else {
                    TurnStep::RunToolsTogether
                }
            }
            (TurnStep::PrepareTools { exclusive: None }, TurnEvent::DispatchToolGroups(groups))
                if !groups.contains(&0)
                    && groups
                        .iter()
                        .try_fold(0usize, |total, size| total.checked_add(*size))
                        == Some(self.tool_count) =>
            {
                self.groups = groups.into();
                self.next_tool_group(0)
            }
            (TurnStep::RunTool(index), TurnEvent::ToolGroupComplete) => {
                self.next_tool_group(index + 1)
            }
            (TurnStep::RunToolGroup { end, .. }, TurnEvent::ToolGroupComplete) => {
                self.next_tool_group(*end)
            }
            (TurnStep::RunToolsTogether, TurnEvent::ToolGroupComplete) => TurnStep::ToolsDispatched,
            (TurnStep::Request { .. }, TurnEvent::Model(StopReason::EndTurn))
            | (TurnStep::ToolsDispatched, TurnEvent::Tools { final_answer: true }) => {
                self.check_stop()
            }
            (TurnStep::Request { .. }, TurnEvent::Model(stop)) => TurnStep::Stop(stop),
            (
                TurnStep::ToolsDispatched,
                TurnEvent::Tools {
                    final_answer: false,
                },
            ) => self.request(false),
            (TurnStep::CheckStop { .. }, TurnEvent::StopHook { blocked: true }) => {
                self.hook_active = true;
                self.consecutive += 1;
                self.request(false)
            }
            (TurnStep::CheckStop { .. }, TurnEvent::StopHook { blocked: false }) => {
                TurnStep::Finished
            }
            _ => return Err(ModelError::Protocol("Unexpected agent turn event.".into())),
        };
        Ok(self.step.clone())
    }

    fn next_tool_group(&mut self, start: usize) -> TurnStep {
        if start == self.tool_count {
            return TurnStep::ToolsDispatched;
        }
        match self.groups.pop_front() {
            Some(size) if size > 1 => TurnStep::RunToolGroup {
                start,
                end: start + size,
            },
            _ => TurnStep::RunTool(start),
        }
    }

    fn request(&mut self, resuming: bool) -> TurnStep {
        if self.remaining == 0 {
            return TurnStep::Limit;
        }
        self.remaining -= 1;
        TurnStep::Request { resuming }
    }

    fn check_stop(&self) -> TurnStep {
        TurnStep::CheckStop {
            active: self.hook_active,
            consecutive: self.consecutive,
        }
    }
}
