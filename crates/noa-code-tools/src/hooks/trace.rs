use std::future::Future;

tokio::task_local! {
    static TRACE_CONTEXT: Option<PropagatedTrace>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropagatedTrace {
    pub traceparent: String,
    pub tracestate: Option<String>,
}

pub async fn with_trace_context<T>(
    trace: Option<PropagatedTrace>,
    work: impl Future<Output = T>,
) -> T {
    TRACE_CONTEXT.scope(trace, work).await
}

pub fn active_trace_context() -> Option<PropagatedTrace> {
    TRACE_CONTEXT.try_with(Clone::clone).ok().flatten()
}

pub fn strip_otel_env(command: &mut tokio::process::Command) {
    for (key, _) in std::env::vars_os() {
        if key.to_str().is_some_and(|name| name.starts_with("OTEL_")) {
            command.env_remove(key);
        }
    }
}

pub fn apply_trace_context(command: &mut tokio::process::Command) {
    if let Some(trace) = active_trace_context() {
        command.env("TRACEPARENT", &trace.traceparent);
        if let Some(state) = &trace.tracestate {
            command.env("TRACESTATE", state);
        }
    }
}
