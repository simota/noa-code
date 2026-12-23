use std::borrow::Cow;

use futures_util::stream::{FuturesUnordered, StreamExt};
use noa_code_core::{Block, Message, Tool, ToolSpec};

use super::ToolCall;
use crate::{EndConversation, Interrupt, Observer, ToolInvocation, ToolPreparation};

pub(super) fn tool_calls<'a>(
    message: &'a Message,
    specs: &[ToolSpec],
    tools: &[&'a dyn Tool],
) -> Vec<ToolCall<'a>> {
    message
        .blocks
        .iter()
        .filter_map(|block| {
            let Block::ToolCall { id, name, input } = block else {
                return None;
            };
            let tool = specs
                .iter()
                .zip(tools)
                .find(|(spec, _)| spec.name == *name)
                .map(|(_, tool)| *tool);
            Some(ToolCall {
                id,
                name,
                input: Cow::Borrowed(input),
                tool,
                preparation: ToolPreparation::default(),
            })
        })
        .collect()
}

pub(super) async fn resolve_missing_tools(
    calls: &[ToolCall<'_>],
    observer: &mut dyn Observer,
    resuming: bool,
    interrupt: Option<&Interrupt>,
) -> Vec<(usize, Box<dyn Tool>)> {
    let mut resolving: FuturesUnordered<_> = calls
        .iter()
        .enumerate()
        .filter(|(_, call)| call.tool.is_none())
        .filter_map(|(index, call)| {
            let resolve = observer.resolve_missing_tool(call.name, resuming)?;
            Some(async move {
                let tool = if let Some(interrupt) = interrupt {
                    interrupt.until(resolve).await.flatten()
                } else {
                    resolve.await
                };
                (index, tool)
            })
        })
        .collect();
    let mut resolved = Vec::new();
    while let Some((index, tool)) = resolving.next().await {
        if let Some(tool) = tool {
            resolved.push((index, tool));
        }
    }
    drop(resolving);
    resolved
}

pub(super) async fn prepare_calls(
    calls: &mut [ToolCall<'_>],
    observer: &mut dyn Observer,
    interrupt: Option<&Interrupt>,
    batch_size: usize,
) {
    let Some(interceptor) = observer.tool_interceptor() else {
        return;
    };
    let mut preparing: FuturesUnordered<_> = calls
        .iter()
        .enumerate()
        .filter_map(|(index, call)| {
            if call.name == EndConversation::NAME {
                return None;
            }
            let tool = call.tool.filter(|tool| tool.available())?;
            Some(async move {
                let spec = tool.spec();
                let request = ToolInvocation {
                    id: call.id,
                    spec: &spec,
                    input: &call.input,
                    batch_size,
                };
                (index, interceptor.prepare(request, interrupt).await)
            })
        })
        .collect();
    let mut prepared = Vec::new();
    while let Some(result) = preparing.next().await {
        prepared.push(result);
    }
    drop(preparing);
    prepared.sort_unstable_by_key(|(index, _)| *index);
    for (index, mut preparation) in prepared {
        if let Some(input) = preparation.input.take() {
            calls[index].input = Cow::Owned(input);
        }
        for notice in preparation.notices.drain(..) {
            observer.on_tool_notice(notice);
        }
        calls[index].preparation = preparation;
    }
}
