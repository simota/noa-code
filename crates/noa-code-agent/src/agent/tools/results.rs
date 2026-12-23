use std::collections::HashSet;

use noa_code_core::{
    Message, PlanUpdate, Role, TOOL_RESULT_MAX_CHARS, ToolDisposition, ToolOutput, ToolResultPart,
};

use super::super::{Agent, has_file_instruction};
use super::{FinishedTool, ToolBatchResult, ToolCall};
use crate::{
    BatchToolCall, ClassifierContexts, EndConversation, Observer, PermissionComment,
    ToolInterceptor,
};

impl Agent {
    pub(super) fn result_with_instructions(
        &self,
        mut finished: FinishedTool,
        call: &ToolCall<'_>,
        interceptor: Option<&dyn ToolInterceptor>,
        messages: &[Message],
        included: &mut HashSet<String>,
    ) -> (FinishedTool, Option<ToolOutput>) {
        let comments = call
            .preparation
            .permission_comments
            .iter()
            .chain(&finished.permission_comments);
        for comment in comments.clone() {
            if let PermissionComment::Denied(reason) = comment {
                finished
                    .output
                    .content
                    .push_str("\n\nUser denied this action: ");
                finished.output.content.push_str(reason);
            }
        }
        if matches!(finished.output.disposition, ToolDisposition::Rejected)
            && let Some(notice) = interceptor.and_then(|interceptor| {
                interceptor.rejection_notice(
                    call.id,
                    call.name,
                    &call.input,
                    &finished.output.content,
                )
            })
        {
            finished.feedback.notices.push(notice);
        }
        let result_limit = call.tool.map_or(TOOL_RESULT_MAX_CHARS, |tool| {
            tool.result_char_limit(&finished.output)
        });
        let original = finished.feedback.replacement.take().map(|replacement| {
            let original = finished.output.clone();
            finished.output.content = replacement;
            finished.output.parts = Box::default();
            original
        });
        let output = &mut finished.output;
        if let Some(diagnostics) = &output.diagnostics {
            output.content.push_str(&format!(
                "\n\n<diagnostics>\n{}\n{}\n</diagnostics>",
                diagnostics.summary, diagnostics.details,
            ));
        }
        for (tag, messages) in [
            ("pre_tool_use_context", call.preparation.context.as_slice()),
            (
                "post_tool_use_context",
                finished.feedback.context.as_slice(),
            ),
        ] {
            for message in messages {
                output
                    .content
                    .push_str(&format!("\n\n<{tag}>\n{message}\n</{tag}>"));
            }
        }
        let mut attachments = String::new();
        let mut count = 0;
        if let Some((lookup, path)) = self
            .file_instructions
            .as_ref()
            .zip(finished.path.as_deref())
        {
            for rule in lookup(path) {
                let length = rule.text.chars().count();
                if count + length <= TOOL_RESULT_MAX_CHARS / 2
                    && !included.contains(&rule.text)
                    && !has_file_instruction(messages, &rule.text)
                {
                    count += length;
                    let rule = rule.deliver();
                    attachments.push_str(&rule);
                    included.insert(rule);
                }
            }
        }
        finished.output = finished.output.bounded(result_limit.saturating_sub(count));
        finished.output.content.push_str(&attachments);
        for comment in comments {
            if let PermissionComment::Approved(comment) = comment {
                let mut parts = std::mem::take(&mut finished.output.parts).into_vec();
                parts.push(ToolResultPart::Text(format!(
                    "User comment on approval: {comment}"
                )));
                finished.output.parts = parts.into_boxed_slice();
            }
        }
        (finished, original)
    }
}

pub(super) fn batch_result(
    calls: Vec<ToolCall<'_>>,
    outputs: Vec<(usize, FinishedTool, Option<ToolOutput>)>,
    observer: &mut dyn Observer,
    result_message: usize,
) -> ToolBatchResult {
    let mut answer = None;
    let mut approved_plan = None;
    let mut stop_after = None;
    let mut conversation_ended = false;
    let wants_batch = observer
        .tool_interceptor()
        .is_some_and(ToolInterceptor::has_batch_hook);
    let mut batch_calls = Vec::new();
    let mut classifier_contexts = ClassifierContexts::default();
    let blocks = calls
        .into_iter()
        .zip(outputs)
        .map(|(call, (index, finished, original))| {
            let FinishedTool {
                mut output,
                feedback,
                updated_input,
                ..
            } = finished;
            if let Some(note) = feedback.classifier_context {
                classifier_contexts.insert((result_message, index), note);
            }
            for notice in feedback.notices {
                observer.on_tool_notice(notice);
            }
            observer.on_tool_result_with_id(
                call.id,
                call.name,
                original.as_ref().unwrap_or(&output),
            );
            if stop_after.is_none()
                && (matches!(output.disposition, ToolDisposition::Completed(_))
                    || call.preparation.rejection.is_some())
            {
                stop_after = call.preparation.stop_after.or(feedback.stop_after);
            }
            if !output.is_error {
                conversation_ended |= call.name == EndConversation::NAME;
                if let Some(PlanUpdate::Reset(plan)) =
                    output.plan_update.take().map(|update| *update)
                {
                    approved_plan = Some(*plan);
                }
                if let Some(value) = call.tool.and_then(|tool| tool.final_answer(&call.input)) {
                    answer = Some(value);
                }
            }
            if wants_batch {
                batch_calls.push(BatchToolCall {
                    id: call.id.to_owned(),
                    name: call.name.to_owned(),
                    input: updated_input.unwrap_or_else(|| call.input.into_owned()),
                });
            }
            output.into_block(call.id.to_owned())
        })
        .collect();
    ToolBatchResult {
        calls: batch_calls,
        message: Message {
            role: Role::User,
            blocks,
        },
        answer,
        approved_plan,
        stop_after,
        conversation_ended,
        classifier_contexts,
    }
}
