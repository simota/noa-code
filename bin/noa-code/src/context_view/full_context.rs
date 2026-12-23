use std::time::Duration;

use noa_code_anthropic::ThinkingConfig;
use noa_code_core::{Block, Message, ModelClient, Request, Role, ToolSpec};
use serde_json::Value;

use super::capacity::Counts;
use super::{Snapshot, Window, mcp_server};
use crate::providers::{Api, Backend, ClientCompaction};

pub(crate) struct FullContext {
    pub(super) snapshot: Snapshot,
    pub(super) window: Window,
    pub(super) api: Option<Api>,
    pub(super) thinking: ThinkingConfig,
}

impl FullContext {
    pub(crate) fn fallback(&self) -> Value {
        self.snapshot.report(&self.window, true, None)
    }

    pub(crate) async fn finish(self) -> Value {
        let api = self.api.or_else(|| Backend::Anthropic.api().ok());
        let counted = if let Some(api) = api {
            let client = Backend::Anthropic.compacting_client(
                api,
                self.window.0.clone(),
                "auto".into(),
                ClientCompaction::Off,
                self.thinking,
                (noa_code_anthropic::CacheTtl::default(), None),
            );
            tokio::time::timeout(
                Duration::from_secs(10),
                self.snapshot.count(client.as_ref()),
            )
            .await
            .ok()
            .flatten()
        } else {
            None
        };
        self.snapshot.report(&self.window, true, counted)
    }
}

impl Snapshot {
    async fn count(&self, client: &dyn ModelClient) -> Option<Counts> {
        let anchor = [Message {
            role: Role::User,
            blocks: vec![Block::Text("x".into())],
        }];
        let prompt = self
            .system_without_memory
            .as_deref()
            .unwrap_or(&self.system);
        let builtin_tools = self
            .tools
            .iter()
            .filter(|tool| mcp_server(&tool.name).is_none())
            .cloned()
            .collect::<Vec<_>>();
        let (base, prompt, system, builtin, tools, full) = tokio::try_join!(
            count(client, true, "", &[], &anchor),
            count(client, !prompt.trim().is_empty(), prompt, &[], &anchor),
            count(
                client,
                self.system_without_memory.is_some(),
                &self.system,
                &[],
                &anchor
            ),
            count(
                client,
                !builtin_tools.is_empty(),
                &self.system,
                &builtin_tools,
                &anchor
            ),
            count(
                client,
                builtin_tools.len() < self.tools.len(),
                &self.system,
                &self.tools,
                &anchor
            ),
            count(
                client,
                !self.history.is_empty(),
                &self.system,
                &self.tools,
                &self.history
            ),
        )
        .ok()?;
        let base = base.expect("unconditional baseline count");
        let prompt = prompt.unwrap_or(base);
        let system = system.unwrap_or(prompt);
        let builtin = builtin.unwrap_or(system);
        let tools = tools.unwrap_or(builtin);
        Some(Counts {
            prompt: prompt.checked_sub(base)?,
            memory: system.checked_sub(prompt)?,
            system_tools: builtin.checked_sub(system)?,
            mcp_tools: tools.checked_sub(builtin)?,
            messages: full.map_or(0, |full| full.saturating_sub(tools - base)),
        })
    }
}

async fn count(
    client: &dyn ModelClient,
    enabled: bool,
    system: &str,
    tools: &[ToolSpec],
    messages: &[Message],
) -> Result<Option<u64>, ()> {
    if !enabled {
        return Ok(None);
    }
    client
        .count_input_tokens(&Request {
            system,
            tools,
            messages,
        })
        .await
        .ok()
        .flatten()
        .map(Some)
        .ok_or(())
}
