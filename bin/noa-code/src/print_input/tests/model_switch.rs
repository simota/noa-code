use super::*;

#[tokio::test]
async fn switching_models_survives_cancellation_of_an_idle_input_wait() {
    let input = br#"{"type":"control_request","request_id":"selection","request":{"subtype":"set_model","model":"tenant/fixture"}}
"#;
    let mut stream = Stream::spawn(&input[..], false, false).unwrap();
    let mut output = Vec::new();
    let started = tokio::sync::Notify::new();
    {
        let mut idle = std::pin::pin!(stream.next_turn(&mut output, async |request| {
            assert_eq!(request["model"], "tenant/fixture");
            started.notify_one();
            std::future::pending().await
        }));
        tokio::select! {
            _ = &mut idle => panic!("validation is still pending"),
            _ = started.notified() => {},
        }
    }
    assert!(output.is_empty());
    assert!(
        stream
            .next_turn(&mut output, async |request| {
                assert_eq!(request["model"], "tenant/fixture");
                SessionResponse::Model(Ok("tenant/fixture".into()))
            })
            .await
            .unwrap()
            .is_none()
    );
    let response: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(response["response"]["request_id"], "selection");
    assert_eq!(response["response"]["response"]["model"], "tenant/fixture");
}

#[tokio::test]
async fn confirming_a_model_does_not_pause_the_running_turn() {
    let input = br#"{"type":"control_request","request_id":"selection","request":{"subtype":"set_model","model":"tenant/fixture"}}
"#;
    let mut stream = Stream::spawn(&input[..], false, false).unwrap();
    let mut output = Vec::new();
    let confirming = tokio::sync::Notify::new();
    let finished = tokio::sync::Notify::new();
    let turn = async {
        confirming.notified().await;
        finished.notify_one();
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        stream.while_running(
            turn,
            &Interrupt::default(),
            &mut output,
            None,
            false,
            async |_| {
                confirming.notify_one();
                finished.notified().await;
                SessionResponse::Model(Ok("tenant/fixture".into()))
            },
        ),
    )
    .await
    .unwrap();
    let response: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(response["response"]["request_id"], "selection");
    assert_eq!(response["response"]["response"]["model"], "tenant/fixture");
}
