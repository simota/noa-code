use crate::support::cli::noa_code_command;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::time::Duration;

pub(crate) struct PrintStream {
    pub(crate) child: std::process::Child,
    pub(crate) events: std::sync::mpsc::Receiver<Value>,
    pub(crate) reader: std::thread::JoinHandle<()>,
}

impl PrintStream {
    pub(crate) fn start(workspace: &Workspace, server: &FakeAnthropic) -> Self {
        Self::start_with(workspace, server, &[])
    }

    pub(crate) fn start_with(
        workspace: &Workspace,
        server: &FakeAnthropic,
        flags: &[&str],
    ) -> Self {
        let child = noa_code_command(Some(server), None)
            .env("XDG_CONFIG_HOME", &workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .current_dir(&workspace.0)
            .args([
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--replay-user-messages",
            ])
            .args(flags)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Self::attach(child)
    }

    pub(crate) fn attach(mut child: std::process::Child) -> Self {
        let output = child.stdout.take().unwrap();
        let (send, events) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let event = serde_json::from_str(&line.unwrap()).unwrap();
                if send.send(event).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            events,
            reader,
        }
    }

    pub(crate) fn offline(workspace: &Workspace, flags: &[&str]) -> Self {
        Self::offline_with_env(workspace, flags, &[])
    }

    pub(crate) fn offline_with_env(
        workspace: &Workspace,
        flags: &[&str],
        env: &[(&str, &str)],
    ) -> Self {
        let child = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .envs(env.iter().copied())
            .args([
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
            ])
            .args(flags)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Self::attach(child)
    }

    pub(crate) fn control(&mut self, id: &str, request: Value) -> Value {
        self.send(json!({"type":"control_request","request_id":id,"request":request}));
        let event = self.until("control_response");
        assert_eq!(event["response"]["request_id"], id);
        event["response"].clone()
    }

    pub(crate) fn send(&mut self, frame: Value) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{frame}").unwrap();
    }

    pub(crate) fn event(&self) -> Value {
        self.events.recv_timeout(Duration::from_secs(10)).unwrap()
    }

    pub(crate) fn until(&self, kind: &str) -> Value {
        loop {
            let event = self.event();
            if event["type"] == kind {
                return event;
            }
        }
    }

    pub(crate) fn finish(mut self) {
        drop(self.child.stdin.take());
        assert!(self.child.wait().unwrap().success());
        self.reader.join().unwrap();
    }
}

pub(crate) fn stream_user(uuid: &str, content: Value) -> Value {
    json!({
        "type": "user",
        "uuid": uuid,
        "session_id": "default",
        "parent_tool_use_id": null,
        "message": { "role": "user", "content": content },
    })
}
