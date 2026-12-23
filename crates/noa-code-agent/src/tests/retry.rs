use std::time::Duration;

use noa_code_core::{Block, ModelError, StopReason};
use serde_json::json;

use super::support::{Retries, call, flaky, overloaded, reply};
use crate::*;

#[tokio::test]
async fn transient_failures_are_retried_without_appending_partial_responses() {
    let (agent, seen) = flaky(vec![
        overloaded(),
        reply(
            vec![call("a", "echo", json!({"say": "once"}))],
            StopReason::ToolUse,
        ),
        Err(ModelError::Http {
            status: 529,
            body: String::new(),
            retry_after: Some(Duration::from_secs(9)),
        }),
        Err(ModelError::Transport("connection reset".into())),
        reply(vec![Block::Text("done".into())], StopReason::EndTurn),
    ]);
    let mut observer = Retries::default();
    let outcome = agent.run("task", &mut observer).await.unwrap();

    assert_eq!(outcome.stop, StopReason::EndTurn);
    assert_eq!(outcome.final_text, "done");
    assert_eq!(outcome.messages.len(), 4);
    assert_eq!(
        observer.retries,
        [
            (2, Duration::from_secs(2), Retry::ATTEMPTS),
            (2, Duration::from_secs(9), Retry::ATTEMPTS),
            (3, Duration::from_secs(4), Retry::ATTEMPTS),
        ]
    );
    assert_eq!(
        observer
            .log
            .0
            .iter()
            .filter(|entry| entry.starts_with("result:"))
            .collect::<Vec<_>>(),
        ["result:echo:once:false"]
    );
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 5);
    assert_eq!(seen[0], seen[1]);
    assert_eq!(seen[2], seen[3]);
    assert_eq!(seen[3], seen[4]);
    assert_eq!(seen[2][..seen[1].len()], seen[1][..]);
    assert_eq!(seen[4][..], outcome.messages[..3]);
}

#[tokio::test]
async fn permanent_failures_are_not_retried_and_keep_the_conversation() {
    let (agent, seen) = flaky(vec![Err(ModelError::Http {
        status: 400,
        body: "bad".into(),
        retry_after: None,
    })]);
    let mut observer = Retries::default();
    let outcome = agent.run("task", &mut observer).await.unwrap();
    assert!(matches!(&outcome.stop, StopReason::Failed(m) if m == "HTTP 400: bad"));
    assert!(outcome.final_text.contains("HTTP 400: bad"));
    assert!(observer.retries.is_empty());
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(outcome.messages.len(), 1);
}

#[tokio::test]
async fn exhausted_retries_keep_history_so_the_next_prompt_continues_it() {
    let mut results: Vec<_> = (0..Retry::ATTEMPTS).map(|_| overloaded()).collect();
    results.push(reply(vec![Block::Text("back".into())], StopReason::EndTurn));
    let (agent, seen) = flaky(results);
    let mut observer = Retries::default();
    let failed = agent.run("first task", &mut observer).await.unwrap();
    assert!(
        matches!(&failed.stop, StopReason::Failed(m) if m == "service unavailable: overloaded_error: busy (after 11 attempts)")
    );
    assert_eq!(observer.retries.len(), Retry::ATTEMPTS as usize - 1);
    assert_eq!(failed.messages.len(), 1);

    let outcome = agent
        .run_from(
            Some("try again"),
            failed.messages.clone(),
            Some(failed.stop),
            &mut observer,
            None,
        )
        .await
        .unwrap();
    assert_eq!(outcome.stop, StopReason::EndTurn);
    assert_eq!(outcome.messages[0], failed.messages[0]);
    assert_eq!(
        outcome.messages[1].blocks,
        [Block::Text("try again".into())]
    );
    assert_eq!(seen.lock().unwrap().len(), Retry::ATTEMPTS as usize + 1);
}

fn retry_from(pairs: &[(&str, &str)]) -> Retry {
    Retry::new(|_| Box::pin(async {})).configured(|name| {
        pairs
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    })
}

fn http_error(status: u16, retry_after: Option<u64>) -> ModelError {
    ModelError::Http {
        status,
        body: String::new(),
        retry_after: retry_after.map(Duration::from_secs),
    }
}

#[test]
fn max_retries_sets_the_attempts_and_is_capped_without_the_watchdog() {
    assert_eq!(Retry::ATTEMPTS, 11);
    assert_eq!(retry_from(&[]).attempts, 11);
    assert_eq!(retry_from(&[(RETRY_WATCHDOG_ENV, "1")]).attempts, 301);
    assert_eq!(retry_from(&[(MAX_RETRIES_ENV, "0")]).attempts, 1);
    assert_eq!(retry_from(&[(MAX_RETRIES_ENV, "1e1")]).attempts, 11);
    assert_eq!(retry_from(&[(MAX_RETRIES_ENV, "40")]).attempts, 16);
    assert_eq!(
        retry_from(&[(MAX_RETRIES_ENV, "40"), (RETRY_WATCHDOG_ENV, "1")]).attempts,
        41
    );
    assert_eq!(retry_from(&[(MAX_RETRIES_ENV, "x")]).attempts, 11);
    assert_eq!(
        retry_from(&[(MAX_RETRIES_ENV, "x"), (RETRY_WATCHDOG_ENV, "1")]).attempts,
        301
    );
}

#[test]
fn overloaded_backoff_doubles_from_the_base_up_to_the_ceiling() {
    let retry = retry_from(&[
        (OVERLOADED_BASE_DELAY_ENV, "1000"),
        (OVERLOADED_MAX_DELAY_ENV, "40000"),
    ]);
    let overloaded = http_error(529, None);
    let delays: Vec<_> = (1..=8)
        .map(|attempt| retry.delay(&overloaded, attempt))
        .collect();
    assert_eq!(
        delays,
        [1, 2, 4, 8, 16, 32, 40, 40].map(Duration::from_secs)
    );
    assert_eq!(
        retry.delay(&http_error(529, Some(3)), 1),
        Duration::from_secs(3)
    );
    assert_eq!(
        retry.delay(&http_error(500, None), 1),
        Duration::from_secs(2)
    );
    let defaults = retry_from(&[(OVERLOADED_MAX_DELAY_ENV, "32000")]);
    assert_eq!(defaults.delay(&overloaded, 1), Duration::from_millis(500));
    for ignored in [
        (OVERLOADED_BASE_DELAY_ENV, "499"),
        (OVERLOADED_BASE_DELAY_ENV, "5e2"),
        (OVERLOADED_MAX_DELAY_ENV, "300001"),
    ] {
        assert_eq!(
            retry_from(&[ignored]).overloaded_backoff,
            None,
            "{ignored:?}"
        );
    }
    let watched = retry_from(&[
        (OVERLOADED_BASE_DELAY_ENV, "1000"),
        (RETRY_WATCHDOG_ENV, "1"),
    ]);
    assert_eq!(watched.delay(&overloaded, 1), Duration::from_secs(2));
}

#[tokio::test]
async fn the_retry_watchdog_keeps_retrying_capacity_errors_past_the_limit() {
    let mut results: Vec<_> = (0..6).map(|_| Err(http_error(529, None))).collect();
    results.push(reply(vec![Block::Text("back".into())], StopReason::EndTurn));
    let (mut agent, seen) = flaky(results);
    agent.retry = retry_from(&[(MAX_RETRIES_ENV, "1"), (RETRY_WATCHDOG_ENV, "true")]);
    let mut observer = Retries::default();
    let outcome = agent.run("task", &mut observer).await.unwrap();
    assert_eq!(outcome.final_text, "back");
    assert_eq!(seen.lock().unwrap().len(), 7);

    let (mut agent, seen) = flaky(vec![
        Err(http_error(429, None)),
        Err(ModelError::Http {
            status: 429,
            body: r#"{"error":{"details":{"error_code":"enforced_spend_limit_reached"}}}"#.into(),
            retry_after: None,
        }),
    ]);
    agent.retry = retry_from(&[(MAX_RETRIES_ENV, "0"), (RETRY_WATCHDOG_ENV, "1")]);
    let failed = agent.run("task", &mut Retries::default()).await.unwrap();
    assert!(matches!(failed.stop, StopReason::Failed(_)));
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn the_retry_watchdog_ends_a_request_once_its_wait_is_spent() {
    let results: Vec<_> = (0..10).map(|_| Err(http_error(529, None))).collect();
    let (mut agent, seen) = flaky(results);
    agent.retry = retry_from(&[
        (RETRY_WATCHDOG_ENV, "1"),
        (RETRY_WATCHDOG_MAX_WAIT_ENV, "5000"),
    ]);
    let mut observer = Retries::default();
    let failed = agent.run("task", &mut observer).await.unwrap();
    assert!(matches!(failed.stop, StopReason::Failed(_)));
    assert_eq!(
        observer
            .retries
            .iter()
            .map(|(_, delay, _)| delay.as_secs())
            .collect::<Vec<_>>(),
        [2, 4]
    );
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn an_interrupt_releases_a_retry_wait() {
    let (mut agent, seen) = flaky(vec![overloaded()]);
    agent.retry = Retry::new(|_| Box::pin(std::future::pending()));
    let mut observer = Retries {
        interrupt: Some(Interrupt::default()),
        ..Retries::default()
    };
    let outcome = tokio::time::timeout(Duration::from_secs(5), agent.run("task", &mut observer))
        .await
        .expect("the retry wait must end on interrupt")
        .unwrap();
    assert_eq!(outcome.stop, StopReason::Interrupted);
    assert_eq!(seen.lock().unwrap().len(), 1);
}
