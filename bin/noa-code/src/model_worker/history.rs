use noa_code_core::Block;

use super::*;

#[derive(Default)]
pub(super) struct History {
    messages: Vec<Message>,
}

impl History {
    pub(super) fn prepare(&mut self, messages: &[Message]) -> Value {
        let keep = self
            .messages
            .iter()
            .zip(messages)
            .take_while(|(previous, next)| same_message(previous, next))
            .count();
        let delta = json!({
            "base": self.messages.len(),
            "keep": keep,
            "messages": messages[keep..].iter().map(encode_message).collect::<Vec<_>>(),
        });
        self.messages.truncate(keep);
        self.messages.extend_from_slice(&messages[keep..]);
        delta
    }

    pub(super) fn receive(&mut self, mut delta: Value) -> io::Result<()> {
        if delta["base"].as_u64() != Some(self.messages.len() as u64) {
            return Err(invalid_frame());
        }
        let keep = delta["keep"]
            .as_u64()
            .and_then(|count| usize::try_from(count).ok())
            .filter(|&count| count <= self.messages.len())
            .ok_or_else(invalid_frame)?;
        let suffix = array(take(&mut delta, "messages"))?
            .into_iter()
            .map(decode_message)
            .collect::<io::Result<Vec<_>>>()?;
        self.messages.truncate(keep);
        self.messages.extend(suffix);
        Ok(())
    }

    pub(super) fn messages(&self) -> &[Message] {
        &self.messages
    }
}

fn same_message(previous: &Message, next: &Message) -> bool {
    previous.role == next.role
        && previous.blocks.len() == next.blocks.len()
        && previous
            .blocks
            .iter()
            .zip(&next.blocks)
            .all(|(previous, next)| match (previous, next) {
                (
                    Block::ToolCall { id, name, input },
                    Block::ToolCall {
                        id: next_id,
                        name: next_name,
                        input: next_input,
                    },
                ) => id == next_id && name == next_name && same_json(input, next_input),
                (
                    Block::Opaque { provider, raw },
                    Block::Opaque {
                        provider: next_provider,
                        raw: next_raw,
                    },
                ) => provider == next_provider && same_json(raw, next_raw),
                (
                    Block::AdvisorCall { raw, model },
                    Block::AdvisorCall {
                        raw: next_raw,
                        model: next_model,
                    },
                ) => model == next_model && same_json(raw, next_raw),
                _ => previous == next,
            })
}

fn same_json(previous: &Value, next: &Value) -> bool {
    match (previous, next) {
        (Value::Number(previous), Value::Number(next)) => previous.to_string() == next.to_string(),
        (Value::Array(previous), Value::Array(next)) => {
            previous.len() == next.len()
                && previous
                    .iter()
                    .zip(next)
                    .all(|(previous, next)| same_json(previous, next))
        }
        (Value::Object(previous), Value::Object(next)) => {
            previous.len() == next.len()
                && previous
                    .iter()
                    .zip(next)
                    .all(|((key, previous), (next_key, next))| {
                        key == next_key && same_json(previous, next)
                    })
        }
        _ => previous == next,
    }
}
