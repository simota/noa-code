use noa_code_agent::TaskInput;
use noa_code_core::{Block, Message, Role, StopReason};

use super::command;
use crate::runtime::History;

pub(crate) fn recorded_commands(messages: &[Message], inputs: &[Option<TaskInput>]) -> Vec<String> {
    crate::sessions::with_task_inputs(messages, inputs)
        .filter_map(|(message, input)| {
            let command = command(&input?.text)?;
            let input = recorded_command(message)?;
            (unescape(input) == command).then(|| command.to_owned())
        })
        .collect()
}

pub(crate) fn recorded_command(message: &Message) -> Option<&str> {
    let [Block::Text(input), Block::Text(output)] = message.blocks.as_slice() else {
        return None;
    };
    if message.role != Role::User {
        return None;
    }
    output_blocks(output)?;
    input
        .strip_prefix("<bash-input>")?
        .strip_suffix("</bash-input>")
}

pub(crate) fn awaiting_response((messages, stop): &History) -> bool {
    *stop == Some(StopReason::Continue) && messages.last().and_then(recorded_command).is_some()
}

pub(super) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(crate) fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

pub(crate) fn output_blocks(text: &str) -> Option<(&str, &str)> {
    text.strip_prefix("<bash-stdout>")?
        .strip_suffix("</bash-stderr>")?
        .split_once("</bash-stdout><bash-stderr>")
}
