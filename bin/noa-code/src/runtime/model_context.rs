use super::*;

impl Terminal {
    pub(super) fn collect_model_context(
        &mut self,
        journal: Option<&dyn MessageLog>,
    ) -> ModelContext {
        let mut text = std::mem::take(&mut self.session_start_context);
        let start_hook_outputs = if text.is_empty() && self.async_hook_context.is_empty() {
            None
        } else {
            let saved = journal.and_then(MessageLog::start_hook_outputs);
            let mut delivered = saved
                .filter(|_| text.is_empty())
                .cloned()
                .unwrap_or_default();
            for context in self.async_hook_context.drain(..) {
                context.append(&mut delivered, &mut text);
            }
            let changed = saved.map_or(!delivered.is_empty(), |saved| saved != &delivered);
            changed.then(|| Arc::new(delivered))
        };
        text.extend(self.take_background_model_context());
        text.extend(self.goal.take_wakeup());
        let omitted = self.mcp.as_ref().map_or_else(String::new, |connections| {
            connections.omitted_tool_context(|name| {
                noa_code_tools::skill_permits_tool(name)
                    && self
                        .agent_tools
                        .as_ref()
                        .is_none_or(|selection| selection.permits(name))
            })
        });
        if omitted != self.mcp_omissions_context {
            self.mcp_omissions_context = omitted;
            if !self.mcp_omissions_context.is_empty() {
                text.push(self.mcp_omissions_context.clone());
            }
        }
        ModelContext {
            text,
            start_hook_outputs,
        }
    }

    pub(super) fn collect_request_context<'a>(
        &'a mut self,
        after: usize,
        log: Option<&'a mut dyn MessageLog>,
    ) -> futures_util::future::BoxFuture<'a, io::Result<Vec<String>>> {
        Box::pin(async move {
            let mut context = Vec::new();
            if let Some(hooks) = &self.model_switch_hooks {
                let output = hooks
                    .directories
                    .take_post_model_switch(crate::model_switch_hooks::POST_WAIT)
                    .await
                    .unwrap_or_default();
                let messages = hooks.directories.take_model_switch_messages();
                for message in messages.into_iter().chain(output.messages) {
                    self.on_tool_notice(
                        serde_json::json!({"type":"system","subtype":"notice","content":message}),
                    );
                }
                context = output.context;
            }
            let peer_limit =
                std::mem::replace(&mut self.peer_batch_remaining, peer_messaging::MAX_ACCEPTED);
            if !active_interrupt().is_some_and(|interrupt| interrupt.requested())
                && !self.turn_pause.as_ref().is_some_and(Interrupt::requested)
            {
                let mut blocks = self.review_peer_messages(true, peer_limit).await;
                if let Some(peers) = self.mcp.as_ref().and_then(|mcp| mcp.peers.as_deref()) {
                    blocks.extend(peers.take(peer_limit - blocks.len()));
                    let (idle, notices) = peers.take_peer_notices();
                    blocks.extend(idle);
                    self.show_peer_notices(notices, after, log)?;
                }
                context.extend(blocks.into_iter().filter_map(|block| match block {
                    Block::ModelContext(text) => Some(text),
                    _ => None,
                }));
            }
            Ok(context)
        })
    }
}
