use std::ops::ControlFlow;

use noa_code_core::{Block, Message, ModelError, StopReason, Tool};

use super::super::AgentTurn;
use crate::{Interrupt, Observer, is_deferred};

pub(super) struct DeferredResume {
    pub(super) skip: bool,
    pub(super) resume: bool,
    pub(super) dropped_tool: Option<Block>,
    pub(super) restored_tool: Option<Box<dyn Tool>>,
}

pub(super) enum DeferredStop {
    Interrupted,
    Unavailable(String),
}

impl AgentTurn<'_> {
    pub(super) async fn resume_deferred(
        &self,
        messages: &[Message],
        previous_stop: Option<&StopReason>,
        resume_requested: bool,
        observer: &mut dyn Observer,
        interrupt: Option<&Interrupt>,
    ) -> Result<ControlFlow<DeferredStop, DeferredResume>, ModelError> {
        let agent = self.agent;
        let deferred = previous_stop.is_some_and(is_deferred);
        let skip_deferred = deferred && observer.skip_deferred_tool_resume();
        let mut resume_deferred = deferred && resume_requested && !skip_deferred;
        let mut dropped_tool = None;
        let mut restored_tool = None;
        if deferred && !skip_deferred {
            let call = messages
                .last()
                .and_then(|message| {
                    message
                        .blocks
                        .iter()
                        .find(|block| matches!(block, Block::ToolCall { .. }))
                })
                .ok_or_else(|| {
                    ModelError::Protocol("saved deferred batch has no tool call".into())
                })?;
            let Block::ToolCall { name, .. } = call else {
                unreachable!("checked tool call")
            };
            let available = agent
                .tools
                .iter()
                .chain(&observer.request_tools())
                .any(|tool| tool.available() && tool.spec().name == *name);
            if !available
                && resume_deferred
                && let Some(resolve) = observer.resolve_missing_tool(name, true)
            {
                restored_tool = if let Some(interrupt) = interrupt {
                    interrupt.until(resolve).await.flatten()
                } else {
                    resolve.await
                };
            }
            if resume_deferred && interrupt.is_some_and(Interrupt::requested) {
                return Ok(ControlFlow::Break(DeferredStop::Interrupted));
            }
            if !available && restored_tool.is_none() {
                if !observer.drop_unavailable_deferred_tool() {
                    return Ok(ControlFlow::Break(DeferredStop::Unavailable(name.clone())));
                }
                dropped_tool = Some(call.clone());
                resume_deferred = false;
            }
        }
        Ok(ControlFlow::Continue(DeferredResume {
            skip: skip_deferred,
            resume: resume_deferred,
            dropped_tool,
            restored_tool,
        }))
    }
}
