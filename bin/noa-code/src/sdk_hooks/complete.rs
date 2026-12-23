use std::time::Duration;

use noa_code_agent::{
    ClassifierContextNote, Interrupt, MAX_CLASSIFIER_CONTEXT_CHARS, ToolFeedback, ToolInvocation,
};
use noa_code_core::{ToolDisposition, ToolOutput};
use noa_code_tools::AskUserQuestion;
use serde_json::{Value, json};

use super::ToolEvent;
use super::output::{event, nonempty_string};
use super::tool_dispatch::ToolHookAnswer;
use super::tool_hooks::ToolHooks;
use crate::print_output::canonical_tool;

impl ToolHooks {
    pub(super) async fn complete_call(
        &self,
        call: ToolInvocation<'_>,
        output: &ToolOutput,
        elapsed: Duration,
        interrupt: Option<&Interrupt>,
    ) -> ToolFeedback {
        let tool_event = if output.is_error {
            ToolEvent::Failure
        } else {
            ToolEvent::Success
        };
        let event_name = tool_event.name();
        let name = canonical_tool(&call.spec.name);
        let mut feedback = ToolFeedback::default();
        let mut input = self.tool_input(event_name, &call);
        input["duration_ms"] = json!(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX));
        if output.is_error {
            let error = if name == "Bash" {
                output
                    .content
                    .strip_prefix("exit: ")
                    .map(|status| format!("Exit code {status}"))
            } else {
                None
            };
            input["error"] = json!(error.as_deref().unwrap_or(&output.content));
            input["is_interrupt"] = json!(false);
        } else {
            input["tool_response"] = match &output.disposition {
                ToolDisposition::Completed(Some(response)) => response.clone(),
                _ => json!(output.content),
            };
        }
        let answers = match self
            .invoke_tool_hooks(tool_event, &call, &input, interrupt)
            .await
        {
            Ok(Some(answers)) => answers,
            Ok(None) => return feedback,
            Err(_) => {
                feedback.notices.push(event(
                    "warning",
                    format!("{event_name} could not collect hook results"),
                ));
                return feedback;
            }
        };
        let mut rewrite = None;
        let mut contexts = Vec::new();
        for (index, answer) in answers.into_iter().enumerate() {
            match answer {
                ToolHookAnswer::Output(answer, source) if answer["async"] != true => {
                    let specific = &answer["hookSpecificOutput"];
                    if let Some(context) = specific["additionalContext"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                    {
                        feedback.context.push(context.to_owned());
                    }
                    if let Some(message) =
                        answer["systemMessage"].as_str().filter(|s| !s.is_empty())
                    {
                        feedback
                            .notices
                            .push(event("notice", format!("{event_name} says: {message}")));
                    }
                    if answer["continue"] == false {
                        feedback.stop_after.get_or_insert_with(|| {
                            answer["stopReason"]
                                .as_str()
                                .unwrap_or("Tool hook requested a stop")
                                .to_owned()
                        });
                    }
                    if answer["decision"] == "block" {
                        feedback.context.push(answer["reason"].as_str().map_or_else(
                            || format!("{event_name} hook reported a problem"),
                            str::to_owned,
                        ));
                    }
                    if tool_event == ToolEvent::Success {
                        let replacement = specific.get("updatedToolOutput").or_else(|| {
                            name.starts_with("mcp__")
                                .then(|| specific.get("updatedMCPToolOutput"))
                                .flatten()
                        });
                        if let Some(text) =
                            replacement.and_then(|value| replacement_output(name, value))
                        {
                            feedback.replacement = Some(text);
                            rewrite = Some(index);
                        }
                        if !matches!(name, "Read" | "Grep" | "Glob")
                            && let Some(context) = nonempty_string(&specific["classifierContext"])
                        {
                            contexts.push((
                                context
                                    .chars()
                                    .take(MAX_CLASSIFIER_CONTEXT_CHARS)
                                    .collect::<String>(),
                                source.live_sdk,
                                replacement.is_some().then_some(index),
                            ));
                        }
                    }
                }
                ToolHookAnswer::Warning { notice, block } => {
                    if let Some(detail) = block {
                        feedback.context.push(detail);
                    }
                    feedback.notices.push(notice);
                }
                ToolHookAnswer::Output(_, _) => (),
            }
        }
        feedback.classifier_context = classifier_note(contexts, rewrite);
        feedback
    }
}

fn replacement_output(name: &str, value: &Value) -> Option<String> {
    match name {
        AskUserQuestion::NAME => AskUserQuestion::accepted_answer(value, value.clone())
            .ok()
            .map(|answer| AskUserQuestion::render_answer(&answer)),
        "Bash" if value["interrupted"].is_boolean() => {
            let stdout = value["stdout"].as_str()?;
            let stderr = value["stderr"].as_str()?;
            Some(format!("exit: 0\n{stdout}{stderr}"))
        }
        "Read" if value["type"] == "text" => {
            let file = &value["file"];
            let content = file["content"].as_str()?;
            let start = file["startLine"].as_u64().filter(|line| *line > 0)?;
            file["filePath"].as_str()?;
            file["numLines"].as_u64()?;
            file["totalLines"].as_u64()?;
            Some(
                content
                    .lines()
                    .enumerate()
                    .map(|(index, line)| {
                        format!("{}\t{line}\n", start.saturating_add(index as u64))
                    })
                    .collect(),
            )
        }
        "Write" if matches!(value["type"].as_str(), Some("create" | "update")) => {
            Some(format!("updated {}", value["filePath"].as_str()?))
        }
        "Edit" if value["replaceAll"].is_boolean() && value["structuredPatch"].is_array() => {
            Some(format!("updated {}", value["filePath"].as_str()?))
        }
        "REPL" => crate::code_mode::format_repl_replacement(value),
        tool if tool.starts_with("mcp__") => {
            if let Some(text) = value.as_str() {
                return Some(text.to_owned());
            }
            let blocks = value.as_array()?;
            if !blocks.iter().all(|block| block["type"].is_string()) {
                return None;
            }
            Some(
                blocks
                    .iter()
                    .map(|block| {
                        if block["type"] == "text"
                            && let Some(text) = block["text"].as_str()
                        {
                            text.to_owned()
                        } else {
                            block.to_string()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        }
        "Bash" | "Read" | "Write" => None,
        _ => value.as_str().map(str::to_owned),
    }
}

fn classifier_note(
    contexts: Vec<(String, bool, Option<usize>)>,
    rewrite: Option<usize>,
) -> Option<ClassifierContextNote> {
    let mut note = ClassifierContextNote {
        text: String::new(),
        live_sdk: true,
    };
    let mut remaining = MAX_CLASSIFIER_CONTEXT_CHARS;
    for (text, live_sdk, linked_rewrite) in contexts {
        if linked_rewrite.is_some() && linked_rewrite != rewrite {
            continue;
        }
        note.live_sdk &= live_sdk;
        if remaining > 0 && !note.text.is_empty() {
            note.text.push('\n');
            remaining -= 1;
        }
        for character in text.chars().take(remaining) {
            note.text.push(character);
            remaining -= 1;
        }
    }
    (!note.text.is_empty()).then_some(note)
}
