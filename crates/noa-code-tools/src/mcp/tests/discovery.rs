use super::reconnect::SessionTransport;
use super::*;

struct FirstOpenFailure {
    mode: ReconnectMode,
    attempts: Arc<AtomicUsize>,
    error: io::ErrorKind,
    helper: bool,
}

struct DiscoveryFixture {
    state: Arc<std::sync::Mutex<DiscoveryRequests>>,
    mode: ReconnectMode,
}

#[derive(Default)]
struct DiscoveryRequests {
    methods: Vec<String>,
    failures: BTreeMap<String, Vec<io::Error>>,
    tool_annotations: std::collections::VecDeque<Value>,
    tool_arguments: Vec<Value>,
}

struct DiscoveryTransport {
    state: Arc<std::sync::Mutex<DiscoveryRequests>>,
    in_place: bool,
    request: Value,
}

impl Connector for DiscoveryFixture {
    fn reconnect_mode(&self) -> ReconnectMode {
        self.mode
    }

    fn retries_unanswered_tool_calls(&self) -> bool {
        self.mode == ReconnectMode::Http
    }

    fn open(&self) -> IoFuture<'_, Box<dyn Transport>> {
        let transport = DiscoveryTransport {
            state: self.state.clone(),
            in_place: self.mode == ReconnectMode::Http,
            request: Value::Null,
        };
        Box::pin(async { Ok(Box::new(transport) as Box<dyn Transport>) })
    }
}

impl Transport for DiscoveryTransport {
    fn retry_discovery_in_place(&self, _: &io::Error) -> bool {
        self.in_place
    }

    fn send(&mut self, message: Value) -> IoFuture<'_, ()> {
        self.request = message;
        Box::pin(async { Ok(()) })
    }

    fn receive(&mut self) -> IoFuture<'_, Value> {
        Box::pin(async {
            let method = self.request["method"].as_str().unwrap();
            let mut state = self.state.lock().unwrap();
            state.methods.push(method.into());
            if method == "tools/call" {
                state
                    .tool_arguments
                    .push(self.request["params"]["arguments"].clone());
            }
            if let Some(failures) = state.failures.get_mut(method)
                && !failures.is_empty()
            {
                return Err(failures.remove(0));
            }
            let result = match method {
                "initialize" => json!({
                    "protocolVersion": PROTOCOLS[0],
                    "capabilities":{"tools":{},"prompts":{},"resources":{}}
                }),
                "tools/list" => {
                    let annotations = state.tool_annotations.pop_front();
                    json!({"tools":[{"name":"lookup","inputSchema":{"type":"object"},"annotations":annotations}]})
                }
                "tools/call" => json!({"content":[{"type":"text","text":"found"}]}),
                "prompts/list" => json!({"prompts":[{"name":"review"}]}),
                "resources/list" => {
                    json!({"resources":[{"name":"report","uri":"fixture:report"}]})
                }
                _ => unreachable!(),
            };
            Ok(json!({"jsonrpc":"2.0","id":self.request["id"],"result":result}))
        })
    }
}

#[tokio::test]
async fn unanswered_remote_calls_repeat_once_only_when_the_current_tool_allows_it() {
    let lost = || io::Error::new(io::ErrorKind::UnexpectedEof, "missing response");
    let idempotent = json!({"idempotentHint":true});
    let read_only = json!({"readOnlyHint":true});
    let cases = [
        (
            "idempotent",
            ReconnectMode::Http,
            &idempotent,
            &idempotent,
            vec![lost()],
            2,
            2,
            true,
            true,
        ),
        (
            "read-only",
            ReconnectMode::Http,
            &read_only,
            &read_only,
            vec![lost()],
            2,
            2,
            true,
            true,
        ),
        (
            "unmarked",
            ReconnectMode::Http,
            &Value::Null,
            &Value::Null,
            vec![lost()],
            1,
            1,
            false,
            true,
        ),
        (
            "ill-typed",
            ReconnectMode::Http,
            &json!({"idempotentHint":"true","readOnlyHint":1}),
            &Value::Null,
            vec![lost()],
            1,
            1,
            false,
            true,
        ),
        (
            "revoked",
            ReconnectMode::Http,
            &idempotent,
            &Value::Null,
            vec![lost()],
            2,
            1,
            false,
            true,
        ),
        (
            "lost twice",
            ReconnectMode::Http,
            &idempotent,
            &idempotent,
            vec![lost(), lost()],
            2,
            2,
            false,
            true,
        ),
        (
            "websocket",
            ReconnectMode::WebSocket,
            &idempotent,
            &idempotent,
            vec![lost()],
            1,
            1,
            false,
            false,
        ),
    ];
    for (case, mode, initial, refreshed, failures, connections, attempts, succeeds, uncertain) in
        cases
    {
        let state = Arc::new(std::sync::Mutex::new(DiscoveryRequests {
            tool_annotations: [initial.clone(), refreshed.clone()].into(),
            failures: BTreeMap::from([("tools/call".into(), failures)]),
            ..Default::default()
        }));
        let fixture = DiscoveryFixture {
            state: state.clone(),
            mode,
        };
        let discovered = Discovered::open("fixture", Box::new(fixture), None)
            .await
            .unwrap();
        let control = discovered.connection_control();
        let tools = discovered.into_tools(&Arc::default(), PermissionMode::Full, |_| false);
        let arguments = json!({"id":"record"});
        let output = tools[0]
            .run(
                arguments.clone(),
                &ToolContext {
                    cwd: PathBuf::from("/"),
                },
            )
            .await;
        assert_eq!(!output.is_error, succeeds, "{case}: {}", output.content);
        assert_eq!(
            output.content.contains("The tool may have run"),
            uncertain && !succeeds,
            "{case}: {}",
            output.content
        );
        if case == "revoked" {
            assert!(!tools[0].available());
            assert!(control.0.online());
        }
        control.disconnect();
        let state = state.lock().unwrap();
        assert_eq!(
            state
                .methods
                .iter()
                .filter(|method| *method == "initialize")
                .count(),
            connections,
            "{case}"
        );
        assert_eq!(
            state
                .methods
                .iter()
                .filter(|method| *method == "tools/list")
                .count(),
            connections,
            "{case}"
        );
        assert_eq!(state.tool_arguments, vec![arguments; attempts], "{case}");
    }
}

#[tokio::test]
async fn transient_discovery_errors_retry_each_inventory_without_restarting_http() {
    let unavailable = || io::Error::new(io::ErrorKind::ConnectionAborted, HttpStatusError(503));
    let state = Arc::new(std::sync::Mutex::new(DiscoveryRequests {
        methods: Vec::new(),
        failures: BTreeMap::from([
            ("tools/list".into(), (0..3).map(|_| unavailable()).collect()),
            ("prompts/list".into(), vec![unavailable()]),
            ("resources/list".into(), vec![unavailable()]),
        ]),
        ..Default::default()
    }));
    let connector = DiscoveryFixture {
        state: state.clone(),
        mode: ReconnectMode::Http,
    };
    let discovered = Discovered::open("fixture", Box::new(connector), None)
        .await
        .unwrap();
    assert_eq!(discovered.tools.len(), 1);
    let control = discovered.connection_control();
    assert_eq!(
        control.prompts(&PermissionRules::default())[0].name,
        "review"
    );
    assert_eq!(
        control.resources().unwrap().entries().unwrap()[0]["name"],
        "report"
    );
    assert_eq!(
        state.lock().unwrap().methods,
        [
            "initialize",
            "tools/list",
            "tools/list",
            "tools/list",
            "tools/list",
            "prompts/list",
            "prompts/list",
            "resources/list",
            "resources/list"
        ]
    );
}

#[tokio::test]
async fn discovery_does_not_retry_client_errors_authentication_or_request_timeouts() {
    for error in [
        io::Error::new(io::ErrorKind::ConnectionAborted, HttpStatusError(429)),
        io::Error::new(io::ErrorKind::NotConnected, ExpiredHttpSession),
        io::Error::new(io::ErrorKind::TimedOut, "discovery request timed out"),
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            AuthenticationError {
                http_status: 401,
                action: AuthenticationAction::Authenticate,
                scope: None,
            },
        ),
    ] {
        let kind = error.kind();
        let state = Arc::new(std::sync::Mutex::new(DiscoveryRequests {
            methods: Vec::new(),
            failures: BTreeMap::from([("tools/list".into(), vec![error])]),
            ..Default::default()
        }));
        let connector = DiscoveryFixture {
            state: state.clone(),
            mode: ReconnectMode::Http,
        };
        let result = Discovered::open("fixture", Box::new(connector), None).await;
        assert_eq!(result.err().unwrap().kind(), kind);
        assert_eq!(state.lock().unwrap().methods, ["initialize", "tools/list"]);
    }
}

#[tokio::test]
async fn discovery_reopens_a_dropped_websocket_and_stops_after_three_retries() {
    let state = Arc::new(std::sync::Mutex::new(DiscoveryRequests {
        methods: Vec::new(),
        failures: BTreeMap::from([(
            "tools/list".into(),
            (0..4)
                .map(|_| io::Error::new(io::ErrorKind::UnexpectedEof, "socket closed"))
                .collect(),
        )]),
        ..Default::default()
    }));
    let connector = DiscoveryFixture {
        state: state.clone(),
        mode: ReconnectMode::WebSocket,
    };
    let result = Discovered::open("fixture", Box::new(connector), None).await;
    assert_eq!(result.err().unwrap().kind(), io::ErrorKind::UnexpectedEof);
    assert_eq!(
        state.lock().unwrap().methods,
        [
            "initialize",
            "tools/list",
            "initialize",
            "tools/list",
            "initialize",
            "tools/list",
            "initialize",
            "tools/list"
        ]
    );
}

impl Connector for FirstOpenFailure {
    fn reconnect_mode(&self) -> ReconnectMode {
        self.mode
    }

    fn can_refresh_initial_authentication(&self) -> bool {
        self.helper
    }

    fn open(&self) -> IoFuture<'_, Box<dyn Transport>> {
        Box::pin(async {
            if self.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(if self.error == io::ErrorKind::PermissionDenied {
                    io::Error::new(
                        self.error,
                        AuthenticationError {
                            http_status: 401,
                            action: if self.helper {
                                AuthenticationAction::HelperRejected
                            } else {
                                AuthenticationAction::Authenticate
                            },
                            scope: None,
                        },
                    )
                } else {
                    io::Error::new(self.error, "fixture connection failed")
                });
            }
            Ok(Box::new(SessionTransport {
                first: false,
                calls: Arc::default(),
                expires_before_dispatch: false,
                requires_interaction: Value::Null,
                latest: Value::Null,
            }) as Box<dyn Transport>)
        })
    }
}

#[tokio::test]
async fn only_transient_http_and_refreshable_credentials_retry_first_contact() {
    for (mode, error, helper, expected) in [
        (
            ReconnectMode::Http,
            io::ErrorKind::ConnectionRefused,
            false,
            2,
        ),
        (
            ReconnectMode::Http,
            io::ErrorKind::PermissionDenied,
            true,
            2,
        ),
        (
            ReconnectMode::Http,
            io::ErrorKind::PermissionDenied,
            false,
            1,
        ),
        (ReconnectMode::Http, io::ErrorKind::InvalidData, false, 1),
        (
            ReconnectMode::WebSocket,
            io::ErrorKind::ConnectionRefused,
            false,
            1,
        ),
        (
            ReconnectMode::Manual,
            io::ErrorKind::ConnectionRefused,
            false,
            1,
        ),
    ] {
        let attempts = Arc::new(AtomicUsize::new(0));
        let discovery = Discovered::open(
            "fixture",
            Box::new(FirstOpenFailure {
                mode,
                attempts: attempts.clone(),
                error,
                helper,
            }),
            None,
        )
        .await;
        assert_eq!(discovery.is_ok(), expected == 2);
        assert_eq!(attempts.load(Ordering::SeqCst), expected);
    }
}
