use super::*;

fn paced_stream(
    pause: Duration,
    chunks: Vec<&'static str>,
) -> impl futures_util::Stream<Item = Result<&'static [u8], reqwest::Error>> {
    futures_util::stream::unfold(chunks.into_iter(), move |mut chunks| async move {
        tokio::time::sleep(pause).await;
        let chunk = chunks.next()?;
        Some((Ok(chunk.as_bytes()), chunks))
    })
}

fn stream_clock(event_idle: u64, byte_idle: u64, first_byte: u64) -> timeouts::StreamClock {
    timeouts::StreamClock::new(
        Timeouts {
            headers: None,
            non_streaming: Duration::from_secs(1),
            first_byte: Some(Duration::from_millis(first_byte)),
            byte_idle: Some(Duration::from_millis(byte_idle)),
            event_idle: Some(Duration::from_millis(event_idle)),
            body_idle: None,
        },
        tokio::time::Instant::now(),
    )
}

#[tokio::test]
async fn the_event_watchdog_stalls_a_stream_that_only_sends_pings() {
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into());
    let pings = vec!["event: ping\ndata: {\"type\":\"ping\"}\n\n"; 40];
    let error = client
        .read_model_stream(
            paced_stream(Duration::from_millis(10), pings.clone()),
            CustomHeaders::default(),
            None,
            stream_clock(100, 5_000, 5_000),
            &mut |_| {},
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ModelError::Transport(detail) if detail.contains("only keep-alive pings")),
        "{error}"
    );
    assert!(error.is_transient());
}

#[tokio::test]
async fn the_byte_watchdog_and_first_byte_deadline_stall_a_silent_stream() {
    let client = AnthropicClient::new("fixture".into(), DEFAULT_BASE_URL.into());
    let first = client
        .read_model_stream(
            paced_stream(
                Duration::from_millis(500),
                vec!["event: ping\ndata: {\"type\":\"ping\"}\n\n"],
            ),
            CustomHeaders::default(),
            None,
            stream_clock(5_000, 5_000, 50),
            &mut |_| {},
        )
        .await
        .unwrap_err();
    assert!(
        first.to_string().contains("before the first byte"),
        "{first}"
    );
    let later = client
        .read_model_stream(
            futures_util::stream::iter([Ok::<_, reqwest::Error>(
                &b"event: ping\ndata: {\"type\":\"ping\"}\n\n"[..],
            )])
            .chain(paced_stream(Duration::from_millis(500), vec![""])),
            CustomHeaders::default(),
            None,
            stream_clock(5_000, 50, 5_000),
            &mut |_| {},
        )
        .await
        .unwrap_err();
    assert!(
        later.to_string().contains("no data from the API for 0.05s"),
        "{later}"
    );
}
