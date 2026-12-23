use std::future::Future;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use noa_code_tools::hooks::{CommandCapture, HookOutputError};
use serde_json::{Value, json};

use crate::sdk_hooks::{SESSION_START, SETUP};

pub(crate) struct HookLifecycle {
    base: Value,
    capture: Arc<CommandCapture>,
    emit_start: bool,
    emit_response: bool,
    started: bool,
    finished: bool,
}

impl HookLifecycle {
    pub(super) fn new(
        session_id: &str,
        event: &str,
        input: &Value,
        background: bool,
    ) -> Option<Self> {
        let suffix = match event {
            SESSION_START => input["source"].as_str(),
            SETUP => input["trigger"].as_str(),
            "SubagentStart" | "SubagentStop" => input["agent_type"].as_str(),
            _ => input["tool_name"].as_str(),
        };
        let name = suffix
            .filter(|suffix| !suffix.is_empty())
            .map_or_else(|| event.to_owned(), |suffix| format!("{event}:{suffix}"));
        let hook_id = match crate::managed_sessions::random_session_id() {
            Ok(id) => id,
            Err(error) => {
                eprintln!("Cannot identify hook event: {error}");
                return None;
            }
        };
        let emit_start = !matches!(
            event,
            "Notification" | "SessionEnd" | "PreCompact" | "PostCompact"
        );
        Some(Self {
            base: json!({
                "type":"system", "hook_id":hook_id, "hook_name":name,
                "hook_event":event, "session_id":session_id,
            }),
            capture: Arc::default(),
            emit_start,
            emit_response: emit_start || background,
            started: false,
            finished: false,
        })
    }

    fn emit(
        &self,
        subtype: &str,
        streams: Option<(&str, &str)>,
        status: Option<(&str, Option<i32>)>,
        diagnostic: Option<&HookOutputError>,
    ) {
        let mut event = self.base.clone();
        event["subtype"] = json!(subtype);
        if let Some((stdout, stderr)) = streams {
            if let Some(error @ HookOutputError::UnexpectedEvent(_)) = diagnostic {
                let error = format!("Failed to run: {error}. Full stdout: {stdout}");
                event["stdout"] = json!("");
                event["stderr"] = json!(&error);
                event["output"] = json!(error);
            } else {
                event["stdout"] = json!(stdout);
                event["output"] = json!(format!("{stdout}{stderr}"));
                event["stderr"] =
                    diagnostic.map_or_else(|| json!(stderr), |error| json!(error.to_string()));
            }
        }
        if let Some((outcome, code)) = status {
            event["outcome"] = json!(outcome);
            if let Some(code) = code {
                event["exit_code"] = json!(code);
            }
        }
        let id = self.base["session_id"].as_str().expect("hook session id");
        let written = crate::print_output::identify_event(id, &mut event)
            .and_then(|()| crate::print_output::write_line(&mut io::stdout().lock(), &event));
        if let Err(error) = written {
            eprintln!("Cannot write hook event: {error}");
        }
    }

    pub(crate) async fn run<T>(
        mut self,
        work: impl Future<Output = Option<io::Result<T>>>,
    ) -> Option<io::Result<T>> {
        let capture = self.capture.clone();
        let work = capture.observe(Box::pin(work));
        tokio::pin!(work);
        let early = tokio::select! {
            biased;
            () = capture.wait_started() => None,
            result = &mut work => Some(result),
        };
        let Some(started_at) = capture.started_at() else {
            return early.expect("hook finished without a command");
        };
        self.begin();
        let interval = Duration::from_secs(1);
        let mut ticks = tokio::time::interval_at(started_at + interval, interval);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut reported = (String::new(), String::new());
        let result = if let Some(result) = early {
            result
        } else {
            loop {
                tokio::select! {
                    biased;
                    result = &mut work => break result,
                    _ = ticks.tick() => {
                        let streams = self.capture.text();
                        if reported != streams {
                            self.emit("hook_progress", Some((&streams.0, &streams.1)), None, None);
                            reported = streams;
                        }
                    }
                }
            }
        };
        let status = capture.status();
        let code = status.and_then(|status| status.code());
        let diagnostic = result
            .as_ref()
            .and_then(|result| result.as_ref().err())
            .and_then(io::Error::get_ref)
            .and_then(|error| error.downcast_ref::<HookOutputError>());
        let (outcome, code) = match &result {
            Some(Ok(_)) if code == Some(0) => ("success", code),
            Some(Ok(_)) => ("error", code),
            Some(Err(error)) if error.kind() == io::ErrorKind::TimedOut => ("cancelled", Some(1)),
            Some(Err(_)) if matches!(diagnostic, Some(HookOutputError::UnexpectedEvent(_))) => {
                ("error", Some(1))
            }
            Some(Err(_)) => ("error", code.or(Some(1))),
            None => ("cancelled", Some(1)),
        };
        self.finish(outcome, code, diagnostic);
        result
    }

    fn begin(&mut self) {
        if !self.started && self.emit_start {
            self.emit("hook_started", None, None, None);
        }
        self.started = true;
    }

    fn finish(&mut self, outcome: &str, code: Option<i32>, diagnostic: Option<&HookOutputError>) {
        self.finished = true;
        if self.emit_response {
            let (stdout, stderr) = self.capture.text();
            self.emit(
                "hook_response",
                Some((&stdout, &stderr)),
                Some((outcome, code)),
                diagnostic,
            );
        }
    }
}

impl Drop for HookLifecycle {
    fn drop(&mut self) {
        if !self.finished && self.capture.started_at().is_some() {
            self.begin();
            self.finish("cancelled", Some(1), None);
        }
    }
}
