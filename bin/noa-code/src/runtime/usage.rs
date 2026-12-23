use super::*;

pub(crate) fn file_read_room(window: u32, anthropic: bool, usage: &TokenUsage) -> Option<usize> {
    let used = context_view::total_input(usage, anthropic)?
        .saturating_add(usage.output_tokens.unwrap_or_default());
    Some(u64::from(window).saturating_sub(used.saturating_add(3_000)) as usize)
}

pub(crate) fn usage_extensions<'a>(
    request: &Request<'_>,
    servers: &std::collections::BTreeSet<String>,
    skill_catalog: Option<&noa_code_tools::ContextFiles>,
    connections: impl IntoIterator<Item = &'a crate::mcp::Connections>,
    (subagent, loaded_skills): (Option<&str>, &[String]),
) -> noa_code_agent::RequestExtensions {
    let mut attribution = noa_code_agent::RequestExtensions {
        subagent: subagent.map(str::to_owned),
        scheduled_run: agent_profiles::SESSION_USAGE
            .try_with(|recorder| recorder.as_ref()?.scheduled_run().map(str::to_owned))
            .ok()
            .flatten(),
        ..Default::default()
    };
    let mut skills = std::collections::BTreeSet::new();
    skills.extend(loaded_skills.iter().map(String::as_str));
    let current_turn = request
        .messages
        .iter()
        .rposition(Message::has_user_input)
        .unwrap_or(0);
    let latest_reply = request
        .messages
        .iter()
        .rposition(|message| message.role == noa_code_core::Role::Assistant)
        .unwrap_or(current_turn);
    let start = current_turn.min(latest_reply);
    let mut skill_calls = std::collections::BTreeMap::new();
    for (index, message) in request.messages.iter().enumerate().skip(start) {
        for block in &message.blocks {
            match (message.role, block) {
                (noa_code_core::Role::User, Block::Text(text)) if index >= current_turn => {
                    skills.extend(tui::expanded_skill_names(text));
                }
                (noa_code_core::Role::Assistant, Block::ToolCall { id, name, input }) => {
                    if let Some(skill) = crate::doctor::model_skill_call(name, input) {
                        skill_calls.insert(id, skill);
                    }
                }
                (
                    noa_code_core::Role::User,
                    Block::ToolResult {
                        call_id, is_error, ..
                    },
                ) => {
                    if let Some(skill) = skill_calls.remove(call_id).filter(|_| !is_error) {
                        skills.insert(skill);
                    }
                }
                _ => {}
            }
        }
    }
    for skill in skills
        .into_iter()
        .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
    {
        if let Some(plugin) = skill_catalog.and_then(|catalog| catalog.skill_plugin(skill)) {
            attribution.plugins.insert(plugin);
        }
        attribution.skills.insert(skill.to_owned());
    }
    if let Some((plugin, _)) = subagent.and_then(|name| name.split_once(':')) {
        attribution.plugins.insert(plugin.to_owned());
    }
    let connections: Vec<_> = connections.into_iter().collect();
    for server in servers {
        if let Some(plugin) = connections
            .iter()
            .find_map(|mcp| mcp.plugin_for_server(server))
        {
            attribution.plugins.insert(plugin);
        }
    }
    attribution
}

impl Terminal {
    pub(super) fn observe_usage(&mut self, usage: &TokenUsage) {
        if let Some(diagnostics) = &self.model_diagnostics {
            diagnostics.log(crate::model_diagnostics::LogLevel::Debug, "api", || {
                format!(
                    "Model response received with {} input tokens and {} output tokens",
                    usage.input_tokens.unwrap_or_default(),
                    usage.output_tokens.unwrap_or_default()
                )
            });
        }
        if let Some(hooks) = &self.model_switch_hooks {
            hooks.record_usage(Some(usage.clone()));
        }
        if let Some((window, anthropic)) = self.file_read_window {
            self.file_read_state
                .set_read_context_tokens(file_read_room(window, anthropic, usage));
        }
        if let Some(request) = &mut self.idle_request {
            request.tokens = IdleRequest::cached_tokens(usage);
        }
        if let Some(context) = &self.live_context {
            context.write().expect("live context").usage(usage.clone());
        }
        if let Some(output) = &mut self.structured_output {
            output.usage(usage);
        }
        self.latest_usage = (*usage != TokenUsage::default()).then(|| usage.clone());
        if self.usage && self.latest_usage.is_some() {
            if self.rich || tui::screen_reader::enabled() {
                self.end_response();
            }
            let mut report = serde_json::json!({
                "input_tokens": usage.input_tokens,
                "cache_read_input_tokens": usage.cache_read_input_tokens,
                "cache_write_input_tokens": usage.cache_write_input_tokens,
                "output_tokens": usage.output_tokens,
            });
            if let Some(geo) = usage.inference_geo {
                report["inference_geo"] = serde_json::json!(geo.as_str());
            }
            eprintln!("usage: {report}");
        }
    }
}
