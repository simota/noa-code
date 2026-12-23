use super::reconnect::SessionFixture;
use super::reconnect::SessionTransport;
use super::*;

struct AuthenticationFixture {
    openings: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    failures: usize,
}

impl Connector for AuthenticationFixture {
    fn open(&self) -> IoFuture<'_, Box<dyn Transport>> {
        let attempt = self.openings.fetch_add(1, Ordering::SeqCst);
        let transport = AuthenticationTransport {
            reject: attempt < self.failures,
            transport: SessionTransport {
                first: false,
                calls: self.calls.clone(),
                expires_before_dispatch: false,
                requires_interaction: Value::Null,
                latest: Value::Null,
            },
        };
        Box::pin(async { Ok(Box::new(transport) as Box<dyn Transport>) })
    }
}

struct AuthenticationTransport {
    reject: bool,
    transport: SessionTransport,
}

impl Transport for AuthenticationTransport {
    fn send(&mut self, message: Value) -> IoFuture<'_, ()> {
        if self.reject && message["method"] == "tools/call" {
            self.transport.calls.fetch_add(1, Ordering::SeqCst);
            return Box::pin(async {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    AuthenticationError {
                        http_status: 403,
                        action: AuthenticationAction::RefreshHelper,
                        scope: None,
                    },
                ))
            });
        }
        self.transport.send(message)
    }

    fn receive(&mut self) -> IoFuture<'_, Value> {
        self.transport.receive()
    }
}

#[tokio::test]
async fn helper_authentication_refreshes_and_retries_a_call_once() {
    for failures in [1, 2] {
        let openings = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let discovery = Discovered::open(
            "fixture",
            Box::new(AuthenticationFixture {
                openings: openings.clone(),
                calls: calls.clone(),
                failures,
            }),
            None,
        )
        .await
        .unwrap();
        let control = discovery.connection_control();
        let tools = discovery.into_tools(&Arc::default(), PermissionMode::Full, |_| false);
        let cx = ToolContext {
            cwd: PathBuf::from("/"),
        };
        assert!(!control.needs_authentication());
        let result = tools[0].run(json!({}), &cx).await;
        assert_eq!(result.is_error, failures == 2);
        assert_eq!(openings.load(Ordering::SeqCst), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(control.needs_authentication(), failures == 2);
        let recovered = tools[0].run(json!({}), &cx).await;
        assert!(!recovered.is_error);
        assert_eq!(openings.load(Ordering::SeqCst), 1 + failures);
        assert!(!control.needs_authentication());
    }
}

#[tokio::test]
async fn mcp_requires_user_interaction_routes_to_confirmation_instead_of_auto_review() {
    use crate::{ClaudePermissionMode, PermissionPhase};

    let rules = PermissionRules::default();
    rules.set_mode(Some(ClaudePermissionMode::Auto)).unwrap();
    let rules = Arc::new(rules);
    for (requires_interaction, expected) in [
        (json!(true), PermissionPhase::Initial),
        (json!("true"), PermissionPhase::AutoReview),
        (json!(false), PermissionPhase::AutoReview),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let fixture = SessionFixture {
            sessions: Arc::default(),
            calls: calls.clone(),
            expires_before_dispatch: false,
            requires_interaction,
        };
        let tools = Discovered::open("fixture", Box::new(fixture), None)
            .await
            .unwrap()
            .into_tools(&rules, PermissionMode::WorkspaceWrite, |_| false);
        let output = crate::with_permission_prompt(
            move |_, _, phase| {
                assert!(phase == expected);
                Box::pin(async { Err("fixture does not authorize the call".into()) })
            },
            tools[0].run(
                json!({}),
                &ToolContext {
                    cwd: PathBuf::from("/"),
                },
            ),
        )
        .await;
        assert_eq!(output.content, "fixture does not authorize the call");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}
