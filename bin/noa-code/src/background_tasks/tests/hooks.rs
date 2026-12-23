use super::*;
use noa_code_agent::StartHookOutputs;

#[tokio::test]
async fn rewake_hook_delivers_once_and_a_session_reset_cancels_pending_hooks() {
    let tasks = Tasks::default();
    tasks.bind_hook_session(Some("first"));
    tasks.run_async_hook("first", "PostToolUse".into(), true, None, async {
        Ok(Some(AsyncHookResult::Rewake("<output>".into())))
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tasks.wait_for_activity(None),
    )
    .await
    .unwrap();
    assert!(tasks.can_wake(None));
    assert!(tasks.can_wake(Some(&noa_code_core::StopReason::EndTurn)));
    let reminders = tasks.take_hook_reminders();
    assert_eq!(reminders.len(), 1);
    assert!(reminders[0].contains("&lt;output&gt;"));
    assert!(!tasks.can_wake(None));

    let (started, running) = tokio::sync::oneshot::channel();
    let (complete, output) = tokio::sync::oneshot::channel();
    tasks.run_async_hook("first", "PostToolUse".into(), true, None, async move {
        started.send(()).unwrap();
        output.await.unwrap();
        Ok(Some(AsyncHookResult::Rewake("stale result".into())))
    });
    running.await.unwrap();
    assert!(tasks.has_rewake_work());
    tokio::time::timeout(std::time::Duration::from_secs(3), tasks.reset())
        .await
        .unwrap();
    assert!(complete.send(()).is_err());
    assert!(!tasks.has_rewake_work());
    assert!(tasks.take_hook_reminders().is_empty());
    tasks.bind_hook_session(Some("second"));
    tasks.run_async_hook("first", "PostToolUse".into(), true, None, async {
        panic!("stale hook ran")
    });
    assert!(!tasks.has_rewake_work());
}

#[tokio::test]
async fn async_hook_context_waits_for_a_different_prompt_without_waking() {
    let tasks = Tasks::default();
    tasks.bind_hook_session(Some("session"));
    tasks.run_async_hook("session", "UserPromptSubmit".into(), false, None, async {
        Ok(Some(AsyncHookResult::Context(AsyncHookContext {
            event: "UserPromptSubmit".into(),
            prompt_id: Some("source".into()),
            start_command: None,
            text: HookText {
                additional: Some("async fixture context".into()),
                system: Some("async fixture system".into()),
            },
        })))
    });
    tasks.wait_until(|data| data.async_hooks.is_empty()).await;
    assert!(!tasks.can_wake(None));
    assert!(!tasks.can_wake(Some(&noa_code_core::StopReason::EndTurn)));
    assert!(!tasks.wait_for_report().await);
    assert!(!tasks.has_rewake_work());
    assert!(tasks.take_hook_reminders().is_empty());
    assert!(tasks.take_async_hook_context(Some("source")).is_empty());
    let context = tasks.take_async_hook_context(Some("next"));
    assert_eq!(context.len(), 1);
    assert_eq!(
        context[0].text.additional.as_deref(),
        Some("async fixture context")
    );
    assert_eq!(
        context[0].text.system.as_deref(),
        Some("async fixture system")
    );
    assert!(tasks.take_async_hook_context(Some("later")).is_empty());
}

#[tokio::test]
async fn async_session_start_context_deduplicates_only_the_last_delivered_text() {
    let output = |command, text: &str| AsyncHookContext {
        event: "SessionStart".into(),
        prompt_id: None,
        start_command: Some(command),
        text: HookText {
            additional: Some(text.to_owned()),
            system: None,
        },
    };
    let mut delivered = StartHookOutputs::new();
    let mut context = Vec::new();
    output(1, "original").append(&mut delivered, &mut context);
    output(1, "original").append(&mut delivered, &mut context);
    assert_eq!(context.len(), 1);
    output(2, "original").append(&mut delivered, &mut context);
    output(1, "updated").append(&mut delivered, &mut context);
    output(1, "original").append(&mut delivered, &mut context);
    assert_eq!(context.len(), 4);
    delivered.clear();
    output(1, "original").append(&mut delivered, &mut context);
    assert_eq!(context.len(), 5);
}
