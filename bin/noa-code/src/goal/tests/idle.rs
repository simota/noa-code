use super::*;

#[tokio::test]
async fn goal_checks_live_background_tasks_with_backoff_and_caps_idle_wakeups() {
    use noa_code_agent::Observer;
    use noa_code_core::ToolOutput;

    let mut terminal = crate::runtime::Terminal::new(false, false, true, None);
    let mut journal = SessionJournal::default();
    terminal.goal.set(&mut journal, CONDITION).unwrap();
    terminal.goal.configure_checkins(Some("1"), true);
    terminal.goal.prepare(Some(evaluator(&journal, [])), 0);
    let (release, gate) = tokio::sync::oneshot::channel();
    terminal.background.adopt_shell(
        "background-shell".into(),
        "Count passing tests".into(),
        Interrupt::default(),
        false,
        None,
        async move {
            gate.await.unwrap();
            ToolOutput::ok("six")
        },
    );
    let check = StopCheck {
        last_assistant_message: "Waiting for tests.",
        messages: &[],
        active: false,
        consecutive: 0,
    };
    assert!(
        terminal
            .before_stop_with_log(check, None, Some(&mut journal))
            .await
            .unwrap()
            .context
            .is_empty()
    );
    let first = terminal.goal.idle_deadline().unwrap();
    let mut feedback = HookFeedback::default();
    terminal
        .goal
        .defer_for_background(first, &terminal.background, &mut feedback);
    assert!(feedback.context[0].contains("background-shell"));
    assert!(feedback.context[0].contains("Count passing tests"));
    assert!(feedback.context[0].contains("Read the running tasks' output"));
    assert!(
        terminal
            .goal
            .queue_idle_wakeup(first, &terminal.background)
            .is_none()
    );
    let mut due = first + Duration::from_secs(120);
    for checkin in 1..=3 {
        assert_eq!(terminal.goal.idle_deadline(), Some(due));
        let report = terminal
            .goal
            .queue_idle_wakeup(due, &terminal.background)
            .unwrap();
        let context = terminal.take_model_context_with_log(None);
        assert!(context.text[0].contains("background-shell"));
        assert_eq!(
            report["content"]
                .as_str()
                .unwrap()
                .contains("paused until you send another prompt"),
            checkin == 3
        );
        due += Duration::from_secs(240);
    }
    assert!(terminal.goal.idle_deadline().is_none());
    terminal.goal.user_prompt();
    release.send(()).unwrap();
    assert!(terminal.background.wait_for_report().await);
    assert!(!terminal.background.has_running_tasks());
    assert_eq!(terminal.goal.idle_deadline(), Some(due));
    terminal
        .goal
        .queue_idle_wakeup(due, &terminal.background)
        .unwrap();
    let context = terminal.take_model_context_with_log(None);
    let resumed = context.text.last().unwrap();
    assert!(resumed.contains("There are no running background tasks"));
    assert!(resumed.contains(CONDITION));
}

#[test]
fn goal_retries_transient_turn_failures_but_pauses_at_the_limit_or_rate_limit() {
    use noa_code_agent::Failure;

    let mut goal = Session::default();
    let mut journal = SessionJournal::default();
    goal.set(&mut journal, CONDITION).unwrap();
    goal.configure_checkins(Some("1"), true);
    let transient = Failure {
        error: ModelError::Transport("connection dropped".into()),
        attempts: 3,
    };
    let rate_limit = Failure {
        error: ModelError::Unavailable("rate_limit_error: busy".into()),
        attempts: 3,
    };
    let background = crate::background_tasks::Tasks::default();
    let stop = StopReason::Failed("API error".into());
    let mut now = Instant::now();
    for delay in [5, 10, 20] {
        goal.prepare(Some(evaluator(&journal, [])), 0);
        let report = goal
            .on_failure(&StopFailure::Request(&transient), now, || true)
            .unwrap();
        assert!(
            report["content"]
                .as_str()
                .unwrap()
                .contains(&format!("Retrying in {delay}s."))
        );
        goal.finish(&mut journal, 0, &stop).unwrap();
        assert!(goal.queue_idle_wakeup(now, &background).is_none());
        now += Duration::from_secs(delay);
        assert_eq!(goal.idle_deadline(), Some(now));
        goal.queue_idle_wakeup(now, &background).unwrap();
        assert!(goal.take_wakeup().unwrap().contains(CONDITION));
    }
    goal.prepare(Some(evaluator(&journal, [])), 0);
    let report = goal
        .on_failure(&StopFailure::Request(&transient), now, || true)
        .unwrap();
    assert!(
        report["content"]
            .as_str()
            .unwrap()
            .starts_with("Goal paused:")
    );
    assert!(goal.idle_deadline().is_none());
    goal.user_prompt();
    let report = goal
        .on_failure(&StopFailure::Request(&rate_limit), now, || true)
        .unwrap();
    assert!(
        report["content"]
            .as_str()
            .unwrap()
            .starts_with("Goal paused:")
    );
    assert!(goal.idle_deadline().is_none());
    let detached = goal
        .on_failure(&StopFailure::Request(&transient), now, || false)
        .unwrap();
    assert!(
        detached["content"]
            .as_str()
            .unwrap()
            .starts_with("Goal paused:")
    );
    assert!(goal.idle_deadline().is_none());
    goal.on_failure(&StopFailure::Request(&transient), now, || true)
        .unwrap();
    assert_eq!(goal.idle_deadline(), Some(now + Duration::from_secs(5)));
    goal.user_prompt();
    assert!(goal.idle_deadline().is_none());
    assert_eq!(journal.context().goal.as_deref(), Some(CONDITION));
}

#[test]
fn goal_checkin_controls_apply_to_print_and_disabled_interactive_sessions() {
    let mut goal = Session::default();
    let mut journal = SessionJournal::default();
    goal.set(&mut journal, CONDITION).unwrap();
    goal.prepare(Some(evaluator(&journal, [])), 0);
    let failure = noa_code_agent::Failure {
        error: ModelError::Http {
            status: 503,
            body: "unavailable".into(),
            retry_after: None,
        },
        attempts: 3,
    };
    let background = crate::background_tasks::Tasks::default();
    let mut feedback = HookFeedback::default();
    let now = Instant::now();
    goal.configure_checkins(Some("1"), false);
    goal.defer_for_background(now, &background, &mut feedback);
    assert!(goal.idle_deadline().is_none());
    goal.defer_for_background(now + Duration::from_secs(60), &background, &mut feedback);
    assert_eq!(feedback.context.len(), 1);
    let report = goal
        .on_failure(&StopFailure::Request(&failure), now, || true)
        .unwrap();
    assert!(
        report["content"]
            .as_str()
            .unwrap()
            .starts_with("Goal paused:")
    );
    goal.configure_checkins(Some("0"), true);
    feedback.context.clear();
    goal.defer_for_background(now, &background, &mut feedback);
    goal.defer_for_background(now + Duration::from_secs(7200), &background, &mut feedback);
    assert!(feedback.context.is_empty());
    let report = goal
        .on_failure(&StopFailure::Request(&failure), now, || true)
        .unwrap();
    assert!(
        report["content"]
            .as_str()
            .unwrap()
            .starts_with("Goal paused:")
    );
    assert!(goal.idle_deadline().is_none());
}

#[tokio::test]
async fn goal_automatic_retry_resumes_the_conversation_with_model_context() {
    use noa_code_agent::MessageLog;

    use crate::runtime::{Runtime, Terminal, retry};
    use crate::sessions::ConversationState;

    let workspace = noa_code_tools::tempdir().unwrap();
    let worker = Script::new(["Six tests passed."]);
    let requests = worker.requests.clone();
    let runtime = Runtime {
        agent: Agent {
            client: Box::new(worker),
            fallback: None,
            tools: Vec::new(),
            system: String::new(),
            system_update: Default::default(),
            file_instructions: None,
            cx: ToolContext {
                cwd: workspace.path().to_owned(),
            },
            additional_directories: Vec::new(),
            max_turns: 3,
            retry: retry(),
        },
        forks: Default::default(),
        skill_runner: None,
        verification: None,
        reviewer: None,
        review_allowed: false,
        patterns: Vec::new(),
        permissions: crate::permission_controls::Controls::new(
            Arc::default(),
            noa_code_tools::PermissionMode::ReadOnly,
            "default",
            false,
            (false, false),
            Arc::default(),
            Vec::new(),
        ),
        checkpoints: None,
        workflows: Default::default(),
        code_mode: crate::code_mode::CodeModeState::Off,
    };
    let mut terminal = Terminal::new(false, false, true, None);
    let mut state = ConversationState::new(None);
    terminal.goal.set(&mut state.journal, CONDITION).unwrap();
    terminal.goal.configure_checkins(Some("30"), true);
    terminal
        .goal
        .prepare(Some(evaluator(&state.journal, [ACHIEVED])), 0);
    let prompt = Message {
        role: Role::User,
        blocks: vec![Block::Text(CONDITION.into())],
    };
    state.journal.append(&prompt, None).unwrap();
    let stop = StopReason::Failed("a temporary connection issue".into());
    let failure = noa_code_agent::Failure {
        error: ModelError::Transport("connection dropped".into()),
        attempts: 3,
    };
    let now = Instant::now();
    terminal
        .goal
        .on_failure(&StopFailure::Request(&failure), now, || true)
        .unwrap();
    terminal.goal.finish(&mut state.journal, 1, &stop).unwrap();
    terminal
        .goal
        .queue_idle_wakeup(now + Duration::from_secs(5), &terminal.background)
        .unwrap();
    terminal
        .goal
        .prepare(Some(evaluator(&state.journal, [ACHIEVED])), 1);
    let turn = runtime
        .run_turn(
            None,
            None,
            (vec![prompt.clone()], Some(stop)),
            &mut terminal,
            &mut state.journal,
        )
        .await
        .unwrap();
    let outcome = state.finish(turn, false).unwrap();
    terminal
        .goal
        .finish(&mut state.journal, state.history.0.len(), &outcome.stop)
        .unwrap();
    assert_eq!(outcome.final_text, "Six tests passed.");
    assert!(state.journal.context().goal.is_none());
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0][0], prompt);
    let [Block::ModelContext(context)] = requests[0][1].blocks.as_slice() else {
        panic!("expected retry context in the original conversation");
    };
    assert!(context.contains(CONDITION));
    assert!(context.contains("temporary API failure"));
}
