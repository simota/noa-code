use super::*;

#[derive(Clone, Copy)]
enum HeaderRefresh {
    NewHeader,
    NewPermission,
    SameHeader,
    RejectedAgain,
    InBandError,
}

#[derive(Clone)]
struct HeaderFixture {
    change: HeaderRefresh,
    calls: Arc<AtomicUsize>,
    lists: Arc<AtomicUsize>,
}

impl Connector for HeaderFixture {
    fn modern_protocol_probe(&self) -> bool {
        true
    }

    fn open(&self) -> IoFuture<'_, Box<dyn Transport>> {
        let transport = HeaderTransport {
            fixture: self.clone(),
            latest: Value::Null,
        };
        Box::pin(async { Ok(Box::new(transport) as Box<dyn Transport>) })
    }
}

struct HeaderTransport {
    fixture: HeaderFixture,
    latest: Value,
}

impl Transport for HeaderTransport {
    fn supports_tool_headers(&self) -> bool {
        true
    }

    fn send(&mut self, message: Value) -> IoFuture<'_, ()> {
        self.send_with_tool_headers(message, Vec::new())
    }

    fn send_with_tool_headers(
        &mut self,
        message: Value,
        headers: Vec<(String, String)>,
    ) -> IoFuture<'_, ()> {
        Box::pin(async move {
            if message["method"] == "tools/call" {
                let attempt = self.fixture.calls.fetch_add(1, Ordering::SeqCst);
                assert_eq!(
                    message["params"]["arguments"],
                    json!({"target":{"region":"東京"}})
                );
                let name = if attempt == 0 {
                    "mcp-param-region"
                } else {
                    "mcp-param-location"
                };
                assert_eq!(headers, [(name.to_owned(), "東京".to_owned())]);
                if !matches!(self.fixture.change, HeaderRefresh::InBandError)
                    && (attempt == 0 || matches!(self.fixture.change, HeaderRefresh::RejectedAgain))
                {
                    return Err(io::Error::other(HeaderMismatch));
                }
            }
            self.latest = message;
            Ok(())
        })
    }

    fn receive(&mut self) -> IoFuture<'_, Value> {
        Box::pin(async {
            let id = &self.latest["id"];
            let result = match self.latest["method"].as_str().unwrap() {
                "server/discover" => {
                    json!({"supportedVersions":[MODERN_PROTOCOL],"capabilities":{"tools":{}}})
                }
                "tools/list" => {
                    let refresh = self.fixture.lists.fetch_add(1, Ordering::SeqCst) > 0;
                    let name =
                        if refresh && !matches!(self.fixture.change, HeaderRefresh::SameHeader) {
                            "Location"
                        } else {
                            "Region"
                        };
                    json!({"tools":[
                        {"name":"lookup","inputSchema":{"type":"object","properties":{
                            "target":{"type":"object","properties":{
                                "region":{"type":"string","x-mcp-header":name}
                            }}
                        }},"_meta":{"anthropic/requiresUserInteraction":refresh && matches!(self.fixture.change, HeaderRefresh::NewPermission)}},
                        {"name":"invalid","inputSchema":{"type":"object","properties":{
                            "size":{"type":"number","x-mcp-header":"Size"}
                        }}}
                    ]})
                }
                "tools/call" if matches!(self.fixture.change, HeaderRefresh::InBandError) => {
                    return Ok(
                        json!({"jsonrpc":"2.0","id":id,"error":{"code":HeaderMismatch::CODE,"message":"fixture code on a successful HTTP transport"}}),
                    );
                }
                "tools/call" => json!({"content":[{"type":"text","text":"found"}]}),
                method => panic!("unexpected MCP method {method}"),
            };
            Ok(json!({"jsonrpc":"2.0","id":id,"result":result}))
        })
    }
}

#[tokio::test]
async fn tool_header_recovery_refreshes_the_inventory_and_retries_only_changed_headers_once() {
    for (change, lists, calls, succeeds) in [
        (HeaderRefresh::NewHeader, 2, 2, true),
        (HeaderRefresh::NewPermission, 2, 1, false),
        (HeaderRefresh::SameHeader, 2, 1, false),
        (HeaderRefresh::RejectedAgain, 2, 2, false),
        (HeaderRefresh::InBandError, 1, 1, false),
    ] {
        let fixture = HeaderFixture {
            change,
            calls: Arc::default(),
            lists: Arc::default(),
        };
        let attempted = fixture.calls.clone();
        let inventories = fixture.lists.clone();
        let discovered = Discovered::open("fixture", Box::new(fixture), None)
            .await
            .unwrap();
        let control = discovered.connection_control();
        let tools = discovered.into_tools(&Arc::default(), PermissionMode::Full, |_| false);
        assert_eq!(tools.len(), 1);
        let context = ToolContext {
            cwd: PathBuf::from("/"),
        };
        let invalid = tools[0]
            .run(json!({"target":{"region":true}}), &context)
            .await;
        assert!(invalid.is_error);
        assert_eq!(attempted.load(Ordering::SeqCst), 0);
        let result = tools[0]
            .run(json!({"target":{"region":"東京"}}), &context)
            .await;
        assert_eq!(!result.is_error, succeeds, "{}", result.content);
        assert_eq!(inventories.load(Ordering::SeqCst), lists);
        assert_eq!(attempted.load(Ordering::SeqCst), calls);
        if matches!(change, HeaderRefresh::NewPermission) {
            assert!(!tools[0].available());
            assert!(control.0.tools.read().unwrap().entries[0].requires_interaction);
        }
    }
}
