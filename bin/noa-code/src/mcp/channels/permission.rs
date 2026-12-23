use std::future::pending;
use std::io;

use noa_code_tools::mcp::{ChannelRelay, PermissionFields};
use serde_json::Value;

tokio::task_local! {
    static PROMPT: Prompt;
}

struct Prompt {
    relay: ChannelRelay,
    name: String,
    input: Value,
}

pub(crate) fn with_prompt<T>(
    relay: ChannelRelay,
    name: &str,
    input: &Value,
    ask: impl FnOnce() -> T,
) -> T {
    if relay.available() {
        PROMPT.sync_scope(
            Prompt {
                relay,
                name: name.into(),
                input: input.clone(),
            },
            ask,
        )
    } else {
        ask()
    }
}

pub(crate) fn terminal_reply(
    rich: bool,
    options: crate::tui::approval_choices::PromptOptions,
) -> Option<io::Result<Option<String>>> {
    PROMPT
        .try_with(|prompt| {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
            tokio::select! {
                biased;
                local = crate::tui::read_terminal_approval(rich, options) => local,
                remote = prompt.verdict() => Ok(Some(if remote { "yes" } else { "no" }.to_owned())),
            }
        })
            })
        })
        .ok()
}

impl Prompt {
    async fn verdict(&self) -> bool {
        for _ in 0..4 {
            let Ok(random) = crate::managed_sessions::random_session_id() else {
                break;
            };
            let mut number =
                u32::from_str_radix(&random[..8], 16).expect("session identifier prefix");
            let letters = b"abcdefghijkmnopqrstuvwxyz";
            let request_id: String = (0..5)
                .map(|_| {
                    let letter = letters[number as usize % letters.len()];
                    number /= letters.len() as u32;
                    char::from(letter)
                })
                .collect();
            if let Some(request) = self
                .relay
                .open(request_id, PermissionFields::new(&self.name, &self.input))
            {
                if let Some(verdict) = request.verdict().await {
                    return verdict;
                }
                break;
            }
        }
        pending().await
    }
}
