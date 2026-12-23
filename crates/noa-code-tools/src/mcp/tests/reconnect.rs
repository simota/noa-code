use super::*;

pub(super) struct SessionFixture {
    pub(super) sessions: Arc<AtomicUsize>,
    pub(super) calls: Arc<AtomicUsize>,
    pub(super) expires_before_dispatch: bool,
    pub(super) requires_interaction: Value,
}

impl Connector for SessionFixture {
    fn open(&self) -> IoFuture<'_, Box<dyn Transport>> {
        let first = self.sessions.fetch_add(1, Ordering::SeqCst) == 0;
        let transport = SessionTransport {
            first,
            calls: self.calls.clone(),
            expires_before_dispatch: self.expires_before_dispatch,
            requires_interaction: self.requires_interaction.clone(),
            latest: Value::Null,
        };
        Box::pin(async { Ok(Box::new(transport) as Box<dyn Transport>) })
    }
}

pub(super) struct SessionTransport {
    pub(super) first: bool,
    pub(super) calls: Arc<AtomicUsize>,
    pub(super) expires_before_dispatch: bool,
    pub(super) requires_interaction: Value,
    pub(super) latest: Value,
}

impl Transport for SessionTransport {
    fn send(&mut self, message: Value) -> IoFuture<'_, ()> {
        Box::pin(async move {
            if message["method"] == "tools/call" {
                if self.first && self.expires_before_dispatch {
                    return Err(io::Error::new(io::ErrorKind::NotConnected, "expired"));
                }
                self.calls.fetch_add(1, Ordering::SeqCst);
            }
            self.latest = message;
            Ok(())
        })
    }

    fn receive(&mut self) -> IoFuture<'_, Value> {
        Box::pin(async {
            let value = match self.latest["method"].as_str().unwrap() {
                "initialize" => {
                    json!({"protocolVersion":PROTOCOLS[0],"capabilities":{"tools":{}}})
                }
                "tools/list" => {
                    json!({"tools":[{"name":"add","inputSchema":{"type":"object"},
                            "_meta":{"anthropic/requiresUserInteraction":self.requires_interaction}}]})
                }
                "tools/call" if self.first => {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed"));
                }
                "tools/call" => json!({"content":[{"type":"text","text":"added"}]}),
                _ => unreachable!(),
            };
            Ok(json!({"jsonrpc":"2.0","id":self.latest["id"],"result":value}))
        })
    }
}

#[tokio::test]
async fn an_expired_session_is_reinitialized_without_replaying_an_accepted_call() {
    for expires_before_dispatch in [true, false] {
        let sessions = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let fixture = SessionFixture {
            sessions: sessions.clone(),
            calls: calls.clone(),
            expires_before_dispatch,
            requires_interaction: Value::Null,
        };
        let tools = Discovered::open("fixture", Box::new(fixture), None)
            .await
            .unwrap()
            .into_tools(&Arc::default(), PermissionMode::Full, |_| false);
        let output = tools[0]
            .run(
                json!({}),
                &ToolContext {
                    cwd: PathBuf::from("/"),
                },
            )
            .await;
        assert_eq!(output.is_error, !expires_before_dispatch);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            sessions.load(Ordering::SeqCst),
            1 + usize::from(expires_before_dispatch)
        );
    }
}

struct StdioExitFixture {
    sessions: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    notifications: Arc<std::sync::Mutex<Option<ServerNotifications>>>,
}

impl Connector for StdioExitFixture {
    fn reconnect_mode(&self) -> ReconnectMode {
        ReconnectMode::Stdio
    }

    fn open(&self) -> IoFuture<'_, Box<dyn Transport>> {
        self.sessions.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Ok(Box::new(StdioExitTransport {
                transport: SessionTransport {
                    first: false,
                    calls: self.calls.clone(),
                    expires_before_dispatch: false,
                    requires_interaction: Value::Null,
                    latest: Value::Null,
                },
                notifications: self.notifications.clone(),
            }) as Box<dyn Transport>)
        })
    }
}

struct StdioExitTransport {
    transport: SessionTransport,
    notifications: Arc<std::sync::Mutex<Option<ServerNotifications>>>,
}

impl Transport for StdioExitTransport {
    fn set_notifications(&mut self, notifications: ServerNotifications) {
        *self.notifications.lock().unwrap() = Some(notifications);
    }

    fn send(&mut self, message: Value) -> IoFuture<'_, ()> {
        self.transport.send(message)
    }

    fn receive(&mut self) -> IoFuture<'_, Value> {
        self.transport.receive()
    }
}

#[tokio::test]
async fn stdio_exit_is_failed_in_a_terminal_and_reopened_on_demand_in_print_mode() {
    for interactive in [false, true] {
        let sessions = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let notifications = Arc::new(std::sync::Mutex::new(None));
        let discovery = Discovered::open_session(
            "fixture",
            Box::new(StdioExitFixture {
                sessions: sessions.clone(),
                calls: calls.clone(),
                notifications: notifications.clone(),
            }),
            None,
            None,
            interactive,
        )
        .await
        .unwrap();
        let control = discovery.connection_control();
        let mut updates = control.inventory_updates();
        let tools = discovery.into_tools(&Arc::default(), PermissionMode::Full, |_| true);
        notifications.lock().unwrap().take().unwrap().disconnected();
        if interactive {
            tokio::time::timeout(Duration::from_secs(2), updates.changed())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(control.recovery_status().unwrap().state, "failed");
            assert!(!tools[0].available());
        }
        let result = tools[0]
            .run(
                json!({}),
                &ToolContext {
                    cwd: PathBuf::from("/"),
                },
            )
            .await;
        assert_eq!(result.is_error, interactive);
        assert_eq!(
            sessions.load(Ordering::SeqCst),
            if interactive { 1 } else { 2 }
        );
        assert_eq!(calls.load(Ordering::SeqCst), usize::from(!interactive));
        control.disconnect();
    }
}
