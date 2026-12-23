use super::*;
use crate::mcp::notifications::ListKind;
use crate::mcp::progress::ToolProgress;
use crate::mcp::requests::can_repeat_request;
use crate::mcp::requests::lost_tool_reply;

#[test]
fn list_subscriptions_apply_only_acknowledged_updates_for_the_current_request() {
    use SubscriptionMessage::*;

    let versions = watch::Sender::new(InventoryVersions::default());
    let notifications = ServerNotifications {
        elicitation: None,
        channel: Arc::default(),
        channel_sender: Arc::default(),
        roots: None,
        list_changes: versions.clone(),
        list_changed: Arc::default(),
        disconnected: Arc::default(),
        progress: Arc::default(),
    };
    let mut subscription = ListSubscription::new(
        42,
        ListKind::Tools.bit() | ListKind::Prompts.bit(),
        notifications,
        json!({}),
    );
    assert_eq!(
        subscription.request()["params"]["notifications"],
        json!({"toolsListChanged":true,"promptsListChanged":true})
    );
    let notification = |method: &str, id: Value, filter: Value| {
        json!({"jsonrpc":"2.0","method":method,"params":{
            "notifications":filter,"_meta":{"io.modelcontextprotocol/subscriptionId":id}
        }})
    };
    let ack = |id| {
        notification(
            "notifications/subscriptions/acknowledged",
            id,
            json!({"promptsListChanged":true,"resourcesListChanged":true}),
        )
    };
    let prompts = |id| notification("notifications/prompts/list_changed", id, Value::Null);
    let update = prompts(json!(42));
    assert_eq!(subscription.route(&update), Notification);
    assert_eq!(subscription.route(&ack(json!(21))), Unrelated);
    assert_eq!(versions.borrow().0, [0, 0, 0]);
    assert_eq!(subscription.route(&ack(json!(42))), Acknowledged);
    assert_eq!(versions.borrow().0, [0, 1, 0]);
    for method in [
        "notifications/tools/list_changed",
        "notifications/resources/list_changed",
    ] {
        assert_eq!(
            subscription.route(&notification(method, json!(42), Value::Null)),
            Notification
        );
    }
    assert_eq!(subscription.route(&update), Notification);
    assert_eq!(versions.borrow().0, [0, 2, 0]);
    assert_eq!(
        subscription.route(&json!({"jsonrpc":"2.0","id":42,"result":{"resultType":"complete"}})),
        Closed
    );
    assert_eq!(subscription.route(&update), Notification);
    assert_eq!(versions.borrow().0, [0, 2, 0]);
    subscription.reopen("listen-42-1".into());
    assert_eq!(subscription.route(&update), Unrelated);
    assert_eq!(subscription.route(&ack(json!("listen-42-1"))), Acknowledged);
    assert_eq!(versions.borrow().0, [0, 3, 0]);
}

#[test]
fn mcp_idle_timeout_uses_transport_defaults_and_the_per_server_floor() {
    for (mode, default) in [
        (ReconnectMode::Stdio, Some(Duration::from_secs(30 * 60))),
        (ReconnectMode::Http, Some(Duration::from_secs(5 * 60))),
        (ReconnectMode::WebSocket, Some(Duration::from_secs(5 * 60))),
        (ReconnectMode::Manual, None),
    ] {
        assert_eq!(tool_idle_timeout(mode, None, None), default);
        assert_eq!(tool_idle_timeout(mode, Some(5_000), Some(0)), None);
    }
    assert_eq!(
        tool_idle_timeout(ReconnectMode::Http, Some(8_000), Some(5_000)),
        Some(Duration::from_secs(8))
    );
    assert_eq!(
        tool_idle_timeout(ReconnectMode::Stdio, Some(500), Some(100)),
        Some(Duration::from_millis(100))
    );
}

#[tokio::test]
async fn a_pending_elicitation_pauses_the_tool_idle_deadline() {
    let notifications = ServerNotifications {
        elicitation: None,
        channel: Arc::default(),
        channel_sender: Arc::default(),
        roots: None,
        list_changes: watch::Sender::new(InventoryVersions::default()),
        list_changed: Arc::default(),
        disconnected: Arc::default(),
        progress: Arc::default(),
    };
    let mut progress = ToolProgress::start(&notifications.progress, 23, None);
    let pause = notifications.pause_progress(23).unwrap();
    let wait = progress.wait(
        Some(Duration::ZERO),
        std::future::pending::<io::Result<()>>(),
    );
    tokio::pin!(wait);
    std::future::poll_fn(|cx| {
        assert!(wait.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    drop(pause);
    let error = wait.await.unwrap_err();
    assert!(aborted_tool_call(&error).is_some());
}

#[test]
fn a_transport_loss_cannot_replay_an_unconfirmed_http_or_websocket_request() {
    let lost = io::Error::new(io::ErrorKind::NotConnected, "fixture transport ended");
    assert!(!can_repeat_request(&lost, ReconnectMode::Http));
    assert!(!can_repeat_request(&lost, ReconnectMode::WebSocket));
    assert!(lost_tool_reply(&lost));
    let expired = io::Error::new(io::ErrorKind::NotConnected, ExpiredHttpSession);
    assert!(can_repeat_request(&expired, ReconnectMode::Http));
    assert!(!lost_tool_reply(&expired));
    let expired_after_stream = io::Error::new(io::ErrorKind::ConnectionAborted, ExpiredHttpSession);
    assert!(lost_tool_reply(&expired_after_stream));
    let status = io::Error::new(io::ErrorKind::ConnectionAborted, HttpStatusError(503));
    assert!(!lost_tool_reply(&status));
    assert!(!lost_tool_reply(&io::Error::from(io::ErrorKind::TimedOut)));
}

#[test]
fn execution_errors_keep_the_server_response_origin() {
    let output = output::ResultLimits::current(None).tool(
        json!({
            "isError": true,
            "content": [{"type":"text", "text":"invalid fixture argument"}]
        }),
        false,
    );
    assert!(output.is_error);
    assert_eq!(output.content, "invalid fixture argument");
    assert_eq!(
        &*output.parts,
        &[noa_code_core::ToolResultPart::McpServerError]
    );
    let unavailable = CallFailure::Transport(io::Error::other("closed")).into_output();
    assert!(unavailable.is_error && unavailable.parts.is_empty());
    let rejected = RpcError::Other(-32602).tool_failure().into_output();
    assert!(rejected.is_error && rejected.parts.is_empty());
}
