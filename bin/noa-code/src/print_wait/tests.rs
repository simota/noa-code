use std::time::Duration;

use noa_code_core::StopReason;
use noa_code_core::ToolOutput;

use super::*;
use crate::runtime::Terminal;
use crate::{background_tasks, managed_sessions, sessions};

#[tokio::test]
async fn elapsed_ceiling_ends_the_wait_for_a_subagent_before_it_finishes() {
    let mut terminal = Terminal::new(false, false, true, None);
    let mut state = sessions::ConversationState::new(None);
    state.history.1 = Some(StopReason::EndTurn);
    let id = managed_sessions::random_session_id().unwrap();
    let task = terminal.background.launch(
        background_tasks::Spawn {
            id: id.clone(),
            description: "Test worker".into(),
            name: None,
            agent_type: "test".into(),
            ancestors: Vec::new(),
            depth: 1,
            limit: Some(1),
            transcript: None,
            skill: None,
        },
        |job| {
            Box::pin(async move {
                job.interrupt.until(std::future::pending::<()>()).await;
                ToolOutput::error("Stopped fixture")
            })
        },
    );
    assert!(!task.is_error);
    let wait = PrintWait {
        ceiling: Some(Duration::ZERO),
        show_notice: false,
        allow_wakeup: false,
        checkin: std::sync::Mutex::new(None),
    };
    assert!(
        !wait
            .next_turn(&mut terminal, &mut state, |_| false)
            .await
            .unwrap()
    );
    assert!(!terminal.background.has_running_tasks());
    assert_eq!(state.history.1, Some(StopReason::EndTurn));
    let report = terminal
        .background
        .command(background_tasks::Command::Show(&id));
    assert!(report.contains("stopped"));
}

#[tokio::test]
async fn main_background_bash_can_complete_past_the_idle_ceiling() {
    let mut terminal = Terminal::new(false, false, true, None);
    let mut state = sessions::ConversationState::new(None);
    state.history.1 = Some(StopReason::EndTurn);
    let (release, gate) = tokio::sync::oneshot::channel();
    terminal.background.adopt_shell(
        managed_sessions::random_session_id().unwrap(),
        "printf fixture".into(),
        noa_code_agent::Interrupt::default(),
        true,
        None,
        async move {
            gate.await.unwrap();
            ToolOutput::ok("Bash finished")
        },
    );
    let wait = PrintWait {
        ceiling: Some(Duration::ZERO),
        show_notice: false,
        allow_wakeup: false,
        checkin: std::sync::Mutex::new(None),
    };
    let mut waiting = std::pin::pin!(wait.next_turn(&mut terminal, &mut state, |_| false));
    let first_poll = std::future::poll_fn(|cx| {
        std::task::Poll::Ready(std::future::Future::poll(waiting.as_mut(), cx))
    })
    .await;
    assert!(first_poll.is_pending());
    release.send(()).unwrap();
    assert!(waiting.await.unwrap());
}
