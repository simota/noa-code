use std::sync::atomic::Ordering;
use std::time::Instant;

use super::clock::now_unix_nano;
use super::otlp::{KeyValue, SpanData};
use super::trace::{TraceContext, random_uuid_v4};
use super::truncate::truncate_utf16;
use super::{ActiveInteraction, Telemetry};

impl Telemetry {
    pub(crate) fn begin_interaction(
        &self,
        prompt: &str,
        message_uuid: Option<&str>,
        command_name: Option<&str>,
        command_source: Option<&str>,
    ) {
        let Some(inner) = &self.inner else {
            return;
        };
        let prompt_id = random_uuid_v4();
        let (context, parent_span_id, parent_source) = match &inner.config.inbound_trace {
            Some(inbound) => (inbound.child(), Some(inbound.span_id.clone()), "env"),
            None => (TraceContext::new_root(), None, "none"),
        };
        let sequence = inner.interaction_sequence.fetch_add(1, Ordering::Relaxed) + 1;
        {
            let mut active = inner.active_trace.write().expect("active trace");
            active.prompt_id = Some(prompt_id);
            active.interaction = Some(ActiveInteraction {
                context,
                parent_span_id,
                parent_source,
                started_at: Instant::now(),
                start_unix_nano: now_unix_nano(),
                prompt: prompt.to_owned(),
                sequence,
            });
            active.tool_span = None;
        }
        let mut attrs = vec![KeyValue::int(
            "prompt_length",
            prompt.chars().count() as i64,
        )];
        if inner.config.log_user_prompts {
            let (bounded, _, _) = truncate_utf16(prompt, inner.config.content_max_length);
            attrs.push(KeyValue::str("prompt", bounded.clone()));
            attrs.push(KeyValue::str("prompt_text", bounded));
        }
        if let Some(uuid) = message_uuid {
            attrs.push(KeyValue::str("message.uuid", uuid));
        }
        if let Some(cmd) = command_name {
            let source = command_source.unwrap_or("builtin");
            let emitted = if source == "builtin" || inner.config.log_tool_details {
                cmd
            } else if source == "mcp" {
                "mcp"
            } else {
                "custom"
            };
            attrs.push(KeyValue::str("command_name", emitted));
            attrs.push(KeyValue::str("command_source", source));
        }
        inner.push_log_event("user_prompt", attrs);
    }

    pub(crate) fn end_interaction(&self) {
        let Some(inner) = &self.inner else {
            return;
        };
        let interaction = {
            let mut active = inner.active_trace.write().expect("active trace");
            active.tool_span = None;
            active.interaction.take()
        };
        let Some(interaction) = interaction else {
            return;
        };
        let elapsed_ms = interaction.started_at.elapsed().as_millis() as i64;
        inner.record_active_time_inner("cli", interaction.started_at.elapsed().as_secs_f64());
        if !inner.config.tracing_enabled || inner.config.traces_exporters.is_empty() {
            return;
        }
        let mut attrs = inner.standard_attributes(true);
        attrs.push(KeyValue::str("span.type", "claude_code.interaction"));
        let prompt_value = if inner.config.log_user_prompts {
            truncate_utf16(&interaction.prompt, inner.config.content_max_length).0
        } else {
            "<REDACTED>".to_owned()
        };
        attrs.push(KeyValue::str("user_prompt", prompt_value.clone()));
        attrs.push(KeyValue::int(
            "user_prompt_length",
            interaction.prompt.chars().count() as i64,
        ));
        attrs.push(KeyValue::int(
            "interaction.sequence",
            interaction.sequence as i64,
        ));
        attrs.push(KeyValue::str("parent.source", interaction.parent_source));
        attrs.push(KeyValue::int("interaction.duration_ms", elapsed_ms));
        if inner.config.detailed_beta_tracing && inner.config.log_user_prompts {
            attrs.push(KeyValue::str("new_context", prompt_value));
        }
        inner.push_span(SpanData {
            trace_id: interaction.context.trace_id,
            span_id: interaction.context.span_id,
            parent_span_id: interaction.parent_span_id,
            name: "claude_code.interaction".into(),
            start_time_unix_nano: interaction.start_unix_nano,
            end_time_unix_nano: now_unix_nano(),
            attributes: attrs,
            events: Vec::new(),
            links: Vec::new(),
            status_error: None,
        });
    }

    pub(crate) fn enter_tool_span(&self) -> Option<TraceContext> {
        let inner = self.inner.as_ref()?;
        if !inner.config.tracing_enabled {
            return None;
        }
        let mut active = inner.active_trace.write().expect("active trace");
        let parent = active
            .interaction
            .as_ref()
            .map(|i| i.context.clone())
            .or_else(|| inner.config.inbound_trace.clone())
            .unwrap_or_else(TraceContext::new_root);
        let child = parent.child();
        active.tool_span = Some(child.clone());
        Some(child)
    }

    pub(crate) fn clear_tool_span(&self) {
        if let Some(inner) = &self.inner {
            inner.active_trace.write().expect("active trace").tool_span = None;
        }
    }
}
