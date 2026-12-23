use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use super::{
    ChannelListener, Connector, FRAME_LIMIT, IncomingMessages, IoFuture, ListSubscription,
    MessageTooLarge, ReconnectMode, ResponseLimit, RoutedTransport, ServerNotifications, Transport,
    channels, invalid, probe_modern_protocol, stdio_process,
};

#[derive(Deserialize)]
pub struct StdioConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(skip)]
    pub allowlist_env: bool,
}

impl StdioConfig {
    pub fn in_directory(self, cwd: PathBuf) -> impl Connector {
        self.in_directory_with_channel(cwd, None)
    }

    pub fn in_directory_with_channel(
        self,
        cwd: PathBuf,
        channel: Option<ChannelListener>,
    ) -> impl Connector {
        self.in_directory_with_session(cwd, channel, None)
    }

    pub fn in_directory_with_session(
        self,
        cwd: PathBuf,
        channel: Option<ChannelListener>,
        session_id: Option<String>,
    ) -> impl Connector {
        StdioConnector {
            config: self,
            cwd,
            channel,
            session_id,
        }
    }
}

struct StdioConnector {
    config: StdioConfig,
    cwd: PathBuf,
    channel: Option<ChannelListener>,
    session_id: Option<String>,
}

impl Connector for StdioConnector {
    fn channel_listener(&self) -> Option<ChannelListener> {
        self.channel.clone()
    }

    fn modern_protocol_probe(&self) -> bool {
        probe_modern_protocol()
    }

    fn reconnect_mode(&self) -> ReconnectMode {
        ReconnectMode::Stdio
    }

    fn task_identity(&self) -> Option<u64> {
        let mut identity = DefaultHasher::new();
        (
            "stdio",
            &self.cwd,
            &self.config.command,
            &self.config.args,
            &self.config.env,
            self.config.allowlist_env,
            self.config
                .env
                .get("PATH")
                .map(std::ffi::OsString::from)
                .or_else(|| std::env::var_os("PATH")),
        )
            .hash(&mut identity);
        Some(identity.finish())
    }

    fn open(&self) -> IoFuture<'_, Box<dyn Transport>> {
        Box::pin(async {
            Ok(Box::new(
                StdioTransport::spawn(&self.config, &self.cwd, self.session_id.as_deref()).await?,
            ) as Box<dyn Transport>)
        })
    }
}

struct StdioTransport {
    process: Arc<stdio_process::Process>,
    input: Arc<Mutex<StdioWriter>>,
    output: StdioOutput,
    response_limit: Arc<AtomicUsize>,
    lifetime: Arc<()>,
}

struct StdioWriter {
    input: ChildStdin,
    write_buffer: Vec<u8>,
    write_offset: usize,
}

enum StdioOutput {
    Direct(Option<BufReader<ChildStdout>>),
    Background(IncomingMessages),
}

fn safe_stdio_env_key(key: &str) -> bool {
    key.starts_with("LC_")
        || matches!(
            key,
            "PATH"
                | "HOME"
                | "USER"
                | "LOGNAME"
                | "SHELL"
                | "TERM"
                | "COLORTERM"
                | "NO_COLOR"
                | "LANG"
                | "LANGUAGE"
                | "TZ"
                | "TMPDIR"
                | "TMP"
                | "TEMP"
                | "XDG_CONFIG_HOME"
                | "XDG_DATA_HOME"
                | "XDG_CACHE_HOME"
                | "XDG_STATE_HOME"
                | "XDG_RUNTIME_DIR"
                | "SSL_CERT_FILE"
                | "SSL_CERT_DIR"
                | "NODE_EXTRA_CA_CERTS"
                | "HTTP_PROXY"
                | "HTTPS_PROXY"
                | "NO_PROXY"
                | "http_proxy"
                | "https_proxy"
                | "no_proxy"
                | "ALL_PROXY"
                | "all_proxy"
                | "DISPLAY"
                | "WAYLAND_DISPLAY"
                | "DBUS_SESSION_BUS_ADDRESS"
                | "SSH_AUTH_SOCK"
        )
}

impl StdioTransport {
    async fn spawn(config: &StdioConfig, cwd: &Path, session_id: Option<&str>) -> io::Result<Self> {
        let mut command = if let Some(prefix) = crate::subprocess::effective_shell_prefix() {
            let line = crate::subprocess::shell_command_line(&config.command, &config.args);
            let mut command = Command::new("/bin/sh");
            command
                .arg("-c")
                .arg(crate::subprocess::wrap_shell_command(&prefix, &line));
            command
        } else {
            let mut command = Command::new(&config.command);
            command.args(&config.args);
            command
        };
        command.current_dir(cwd);
        if config.allowlist_env {
            command.env_clear();
            for (key, value) in std::env::vars_os() {
                if key.to_str().is_some_and(safe_stdio_env_key) {
                    command.env(key, value);
                }
            }
        } else {
            if crate::subprocess::effective_subprocess_env_scrub() {
                crate::subprocess::apply_env_scrub(&mut command);
            }
            command
                .env_remove("CLAUDE_CODE_CHILD_SESSION")
                .env_remove("ANTHROPIC_API_KEY")
                .env_remove("CLAUDE_CODE_SESSION_ACCESS_TOKEN")
                .env_remove("AWS_BEARER_TOKEN_BEDROCK")
                .env_remove("ANTHROPIC_AWS_API_KEY")
                .env_remove("ANTHROPIC_IDENTITY_TOKEN")
                .env_remove("ANTHROPIC_IDENTITY_TOKEN_FILE")
                .env_remove("OPENAI_API_KEY")
                .env_remove("TYPESAFE_API_KEY")
                .env_remove("BASH_ENV")
                .env_remove("ENV");
        }
        crate::hooks::strip_otel_env(&mut command);
        command
            .env("CLAUDE_PROJECT_DIR", cwd)
            .env("CLAUDECODE", "1");
        if let Some(session_id) = session_id.filter(|id| !id.is_empty()) {
            command.env("CLAUDE_CODE_SESSION_ID", session_id);
        }
        command
            .envs(&config.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (process, input, output) = stdio_process::Process::spawn(command).await?;
        Ok(Self {
            process,
            input: Arc::new(Mutex::new(StdioWriter {
                input,
                write_buffer: Vec::new(),
                write_offset: 0,
            })),
            output: StdioOutput::Direct(Some(BufReader::new(output))),
            response_limit: Arc::new(AtomicUsize::new(FRAME_LIMIT)),
            lifetime: Arc::default(),
        })
    }
    async fn read(
        output: &mut BufReader<ChildStdout>,
        response_limit: &AtomicUsize,
    ) -> io::Result<Value> {
        let mut frame = Vec::new();
        loop {
            let available = output.fill_buf().await?;
            if available.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "MCP server closed stdout",
                ));
            }
            let newline = available.iter().position(|&byte| byte == b'\n');
            let count = newline.map_or(available.len(), |offset| offset + 1);
            let limit = response_limit.load(AtomicOrdering::Acquire);
            if frame.len() + count > limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    MessageTooLarge(if limit == FRAME_LIMIT {
                        "MCP message exceeds 2 MiB"
                    } else {
                        "MCP skill resource exceeds its response size limit"
                    }),
                ));
            }
            frame.extend_from_slice(&available[..count]);
            output.consume(count);
            if newline.is_some() {
                return serde_json::from_slice(&frame)
                    .map_err(|_| invalid("invalid JSON on MCP stdout"));
            }
        }
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        self.process.stop_in_background();
    }
}

impl StdioWriter {
    async fn send(&mut self, value: Value) -> io::Result<()> {
        if self.write_offset != 0 {
            self.finish_write().await?;
        }
        self.write_buffer = serde_json::to_vec(&value)?;
        self.write_buffer.push(b'\n');
        self.finish_write().await
    }

    async fn finish_write(&mut self) -> io::Result<()> {
        while self.write_offset < self.write_buffer.len() {
            let written = self
                .input
                .write(&self.write_buffer[self.write_offset..])
                .await?;
            if written == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            self.write_offset += written;
        }
        self.write_buffer.clear();
        self.write_offset = 0;
        Ok(())
    }
}

impl Transport for StdioTransport {
    fn send(&mut self, value: Value) -> IoFuture<'_, ()> {
        Box::pin(async move { self.input.lock().await.send(value).await })
    }

    fn fork(&self) -> Option<Box<dyn Transport>> {
        let StdioOutput::Background(output) = &self.output else {
            return None;
        };
        let input = self.input.clone();
        Some(Box::new(RoutedTransport::new(
            output.responses(),
            move |value| {
                let input = input.clone();
                Box::pin(async move { input.lock().await.send(value).await })
            },
        )))
    }

    fn receive(&mut self) -> IoFuture<'_, Value> {
        match &mut self.output {
            StdioOutput::Direct(output) => Box::pin(Self::read(
                output.as_mut().expect("MCP stdout"),
                &self.response_limit,
            )),
            StdioOutput::Background(output) => Box::pin(output.receive()),
        }
    }

    fn raise_response_limit(&self, bytes: usize) -> Option<ResponseLimit> {
        Some(ResponseLimit {
            active: self.response_limit.clone(),
            previous: self.response_limit.fetch_max(bytes, AtomicOrdering::AcqRel),
        })
    }

    fn can_receive_while_responding(&self) -> bool {
        matches!(self.output, StdioOutput::Background(_))
    }

    fn subscribe_lists(&mut self, subscription: ListSubscription) -> IoFuture<'_, ()> {
        let StdioOutput::Background(output) = &self.output else {
            unreachable!("MCP notifications are set before discovery");
        };
        let message = subscription.request().clone();
        *output.subscription.lock().expect("MCP list subscription") = Some(subscription);
        self.send(message)
    }

    fn set_notifications(&mut self, notifications: ServerNotifications) {
        let StdioOutput::Direct(output) = &mut self.output else {
            return;
        };
        let output = output.take().expect("MCP stdout");
        let writer = self.input.clone();
        let _ = notifications.channel_sender.set(channels::PermissionSink {
            send: Arc::new(move |message| {
                let writer = writer.clone();
                Box::pin(async move { writer.lock().await.send(message).await })
            }),
            lifetime: Arc::downgrade(&self.lifetime),
            disconnected: notifications.disconnected.clone(),
        });
        let input = self.input.clone();
        self.output = StdioOutput::Background(IncomingMessages::spawn(
            (output, self.response_limit.clone()),
            |(output, response_limit)| Box::pin(Self::read(output, response_limit)),
            notifications,
            move |reply| {
                let input = input.clone();
                Box::pin(async move { input.lock().await.send(reply).await })
            },
        ));
    }
}
