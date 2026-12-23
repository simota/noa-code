use super::Telemetry;

impl Telemetry {
    pub(super) fn propagate_traceparent_for_base(&self, base_url: Option<&str>) -> bool {
        let Some(inner) = &self.inner else {
            return false;
        };
        if !inner.config.tracing_enabled {
            return false;
        }
        if inner.config.propagate_traceparent {
            return true;
        }
        match base_url {
            None => true,
            Some(url) => reqwest::Url::parse(url).is_ok_and(|parsed| {
                parsed
                    .host_str()
                    .is_some_and(|host| host.trim_end_matches('.') == "api.anthropic.com")
            }),
        }
    }

    pub(crate) fn active_subprocess_trace(
        &self,
        base_url: Option<&str>,
    ) -> Option<noa_code_tools::hooks::PropagatedTrace> {
        if !self.propagate_traceparent_for_base(base_url) {
            return None;
        }
        let inner = self.inner.as_ref()?;
        let guard = inner.active_trace.read().expect("active trace");
        let context = guard
            .tool_span
            .as_ref()
            .or_else(|| guard.interaction.as_ref().map(|i| &i.context))
            .or(inner.config.inbound_trace.as_ref())?;
        Some(noa_code_tools::hooks::PropagatedTrace {
            traceparent: context.traceparent(),
            tracestate: context.tracestate.clone(),
        })
    }
}
