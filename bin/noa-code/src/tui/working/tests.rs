use super::dialog::{dialog_deadline, wait_for_idle_prompt};
use super::panel::UsagePanel;
use super::{
    DirectorySettings, Duration, IdlePrompt, Instant, NotificationChannel, ResponseLine,
    background_tasks, with_idle_notification,
};

#[test]
fn streamed_replies_color_complete_code_lines_when_highlighting_is_on() {
    let render = |enabled: bool| {
        let line = ResponseLine::default();
        line.set_markdown_styles(enabled, false);
        let mut out = Vec::new();
        line.append(&mut out, "Run:\n```py\nimport os\n").unwrap();
        line.append(&mut out, "```\nok\n").unwrap();
        String::from_utf8(out).unwrap()
    };
    assert_eq!(render(false), "Run:\r\n```py\r\nimport os\r\n```\r\nok\r\n");
    let colored = render(true);
    assert!(colored.contains("\x1b["), "{colored:?}");
    assert_eq!(
        super::super::mouse::plain_row(&colored),
        "Run:\r\n```py\r\nimport os\r\n```\r\nok\r\n"
    );
    assert!(colored.starts_with("Run:\r\n```py\r\n\x1b["));
}

#[test]
fn streamed_replies_strike_through_tilde_spans_outside_code_when_supported() {
    let render = |strike: bool| {
        let line = ResponseLine::default();
        line.set_markdown_styles(false, strike);
        let mut out = Vec::new();
        line.append(&mut out, "a ~~old~~ b\n```\n~~kept~~\n```\n")
            .unwrap();
        String::from_utf8(out).unwrap()
    };
    assert_eq!(render(false), "a ~~old~~ b\r\n```\r\n~~kept~~\r\n```\r\n");
    assert_eq!(
        render(true),
        "a \x1b[9mold\x1b[29m b\r\n```\r\n~~kept~~\r\n```\r\n"
    );
}

#[test]
fn working_usage_updates_replace_cached_limits_and_fill_in_activity() {
    let mut report = UsagePanel {
        session: "Session totals".into(),
        account: "Cached limits".into(),
        activity: "Loading local activity…".into(),
        pending_account: Some(Box::pin(std::future::ready("Fresh limits".into()))),
        pending_activity: Some(Box::pin(std::future::ready("Recorded activity".into()))),
    };
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(report.update(&mut cx));
    assert_eq!(
        report.body(),
        "Fresh limits\n\nSession totals\n\nRecorded activity"
    );
    assert!(!report.update(&mut cx));
}

#[tokio::test]
async fn idle_prompt_waits_from_the_response_and_cancels_on_any_later_input() {
    let old_input = Instant::now() - Duration::from_secs(120);
    let finished = old_input + Duration::from_secs(10);
    let delay = Duration::from_secs(60);
    let (activity, observed) = tokio::sync::watch::channel(Some(old_input));
    assert!(wait_for_idle_prompt(observed.clone(), finished, delay).await);

    let finished = Instant::now();
    let timed = wait_for_idle_prompt(observed.clone(), finished, delay);
    tokio::pin!(timed);
    assert!(futures_util::poll!(&mut timed).is_pending());
    activity.send_replace(Some(finished + Duration::from_millis(1)));
    assert!(!timed.await);

    let finished = old_input + Duration::from_secs(10);
    assert!(!wait_for_idle_prompt(observed, finished, delay).await);
}

#[tokio::test]
async fn idle_prompt_holds_notifications_while_a_background_agent_is_running() {
    let work = noa_code_tools::tempdir().unwrap();
    let cwd = work.path();
    let mut directories = DirectorySettings::default();
    directories.configure_hooks(
        serde_json::json!({"hooks":{"Notification":[{"matcher":"idle_prompt","hooks":[
            {"type":"command","command":"true"}
        ]}]}})
        .as_object()
        .unwrap(),
        true,
        cwd,
    );
    directories
        .start_session(None, Some("idle-session"), false, false)
        .unwrap();
    let (notify, mut events) = tokio::sync::mpsc::unbounded_channel();
    directories.set_observer_callback_input(notify);
    let background = background_tasks::Tasks::default();
    let agent = background_tasks::Spawn {
        id: "idle-worker".into(),
        description: "Inspect a fixture".into(),
        name: None,
        agent_type: "reviewer".into(),
        ancestors: Vec::new(),
        depth: 1,
        limit: None,
        transcript: None,
        skill: None,
    };
    let launched = background.launch(agent, |job| {
        Box::pin(async move {
            job.interrupt.until(std::future::pending::<()>()).await;
            noa_code_core::ToolOutput::ok("Finished")
        })
    });
    assert!(!launched.is_error);
    let finished = Instant::now() - Duration::from_secs(61);
    let mut timer = IdlePrompt::start(
        finished,
        &directories,
        cwd,
        &background,
        NotificationChannel::None,
    )
    .unwrap();
    (&mut timer.0).await.unwrap();
    assert!(events.try_recv().is_err());

    background.cancel_and_wait().await;
    let mut timer = IdlePrompt::start(
        finished,
        &directories,
        cwd,
        &background,
        NotificationChannel::None,
    )
    .unwrap();
    (&mut timer.0).await.unwrap();
    let event = events.try_recv().unwrap();
    assert_eq!(event["notification_type"], "idle_prompt");
    assert_eq!(event["session_id"], "idle-session");
    assert!(events.try_recv().is_err());
}

#[test]
fn waiting_dialog_counts_from_arrival_and_defers_for_new_input() {
    let earlier = Instant::now();
    let arrived = earlier + Duration::from_secs(1);
    let typed = arrived + Duration::from_secs(5);
    let delay = Duration::from_secs(6);
    assert_eq!(
        dialog_deadline(arrived, Some(earlier), delay),
        arrived + delay
    );
    assert_eq!(dialog_deadline(arrived, Some(typed), delay), typed + delay);
}

#[tokio::test]
async fn dialog_inactivity_notification_is_deferred_by_input_and_emitted_once() {
    let arrived = Instant::now();
    let delay = Duration::from_secs(6);
    let typed = arrived + Duration::from_secs(5);
    assert_eq!(dialog_deadline(arrived, Some(typed), delay), typed + delay);

    let (expire, expired) = tokio::sync::oneshot::channel();
    let (reply, response) = tokio::sync::oneshot::channel();
    let notifications = std::cell::Cell::new(0);
    let mut answer = Box::pin(with_idle_notification(
        response,
        async {
            expired.await.unwrap();
        },
        || notifications.set(notifications.get() + 1),
    ));
    assert!(futures_util::poll!(&mut answer).is_pending());
    assert_eq!(notifications.get(), 0);
    expire.send(()).unwrap();
    assert!(futures_util::poll!(&mut answer).is_pending());
    assert_eq!(notifications.get(), 1);
    assert!(futures_util::poll!(&mut answer).is_pending());
    assert_eq!(notifications.get(), 1);
    reply.send("decline").unwrap();
    assert_eq!(answer.await.unwrap(), "decline");
    assert_eq!(notifications.get(), 1);
}

#[test]
fn streamed_line_is_visible_before_it_is_committed_once_to_scrollback() {
    let line = ResponseLine::default();
    let mut log = Vec::new();
    line.append(&mut log, "日本語").unwrap();
    assert!(log.is_empty());
    assert_eq!(line.visible_rows(4, 2), ["日本", "語"]);
    assert_eq!(line.visible_rows(4, 1), ["語"]);
    line.append(&mut log, "です\nsecond\nA\tB").unwrap();
    assert_eq!(log, "日本語です\r\nsecond\r\n".as_bytes());
    assert_eq!(line.visible_rows(12, 1), ["A       B"]);
    line.append(&mut log, "\n").unwrap();
    assert_eq!(log, "日本語です\r\nsecond\r\nA\tB\r\n".as_bytes());
    assert!(line.visible_rows(12, 1).is_empty());
}

#[test]
fn rendered_replies_apply_code_highlighting_and_strikethrough_when_enabled() {
    let render = |code: bool, strike: bool| {
        let line = ResponseLine::markdown();
        line.set_markdown_styles(code, strike);
        let mut out = Vec::new();
        line.append(&mut out, "a ~~old~~ b\n```py\nimport os\n")
            .unwrap();
        line.append(&mut out, "```\n").unwrap();
        String::from_utf8(out).unwrap()
    };
    let plain = super::super::mouse::plain_row;
    let magenta = format!(
        "{}import os",
        crossterm::style::SetForegroundColor(super::super::render::CODE)
    );
    let off = render(false, false);
    assert!(plain(&off).starts_with("a ~~old~~ b\r\n"), "{off:?}");
    assert!(off.contains(&magenta), "{off:?}");
    let on = render(true, true);
    assert!(plain(&on).starts_with("a old b\r\n```py\r\n"), "{on:?}");
    assert!(on.contains("\x1b[9mold"), "{on:?}");
    assert!(!on.contains(&magenta), "{on:?}");
    assert!(plain(&on).contains("import os\r\n```\r\n"), "{on:?}");
}

#[test]
fn rendered_replies_keep_code_fences_across_chunks_and_flushes() {
    let line = ResponseLine::markdown();
    let mut log = Vec::new();
    for chunk in ["- one ", "item\n``", "`sh\n# not", " a heading\n"] {
        line.append(&mut log, chunk).unwrap();
    }
    line.finish();
    line.append(&mut log, "# still code\n```\n## Title\n")
        .unwrap();
    let text = String::from_utf8(log).unwrap();
    let plain: String = text
        .split('\x1b')
        .enumerate()
        .map(|(index, part)| {
            if index == 0 {
                part
            } else {
                part.split_once('m').map_or("", |(_, rest)| rest)
            }
        })
        .collect();
    assert_eq!(
        plain,
        "• one item\r\n```sh\r\n# not a heading\r\n# still code\r\n```\r\nTitle\r\n"
    );
    line.reset();
    let mut log = Vec::new();
    line.append(&mut log, "plain\n").unwrap();
    assert!(String::from_utf8(log).unwrap().ends_with("plain\r\n"));
}

#[test]
fn issue_links_commit_a_reference_split_across_stream_chunks() {
    let line = ResponseLine::default();
    line.set_issue_host(super::issue_links::Host::new("github.com".into()));
    let mut output = Vec::new();
    line.append(&mut output, "A plain line\nSee team/ap")
        .unwrap();
    line.append(&mut output, "p#42.\nAnd more.").unwrap();
    assert_eq!(output, b"A plain line\r\n");
    assert_eq!(line.visible_rows(30, 2), ["See team/app#42.", "And more."]);
    line.finish_to(&mut output, true).unwrap();
    assert_eq!(
            output,
            b"A plain line\r\nSee \x1b]8;;https://github.com/team/app/issues/42\x1b\\team/app#42\x1b]8;;\x1b\\.\r\nAnd more.\r\n"
        );
}

#[test]
fn issue_links_release_a_long_stream_without_linking_its_early_refs() {
    let line = ResponseLine::default();
    line.set_issue_host(super::issue_links::Host::new("github.com".into()));
    let mut output = Vec::new();
    line.append(&mut output, "team/app#42\n").unwrap();
    assert!(output.is_empty());
    line.append(&mut output, &"next\n".repeat(1_000)).unwrap();
    line.finish_to(&mut output, true).unwrap();
    assert!(output.starts_with(b"team/app#42\r\n"));
    assert!(!output.contains(&0x1b));
}

#[test]
fn rendered_replies_link_issue_references_outside_code() {
    let line = ResponseLine::markdown();
    line.set_issue_host(super::issue_links::Host::new("github.com".into()));
    let mut output = Vec::new();
    line.append(&mut output, "- See team/app#42\n```\nteam/app#42\n```\n")
        .unwrap();
    assert!(output.is_empty());
    line.finish_to(&mut output, true).unwrap();
    let text = String::from_utf8(output).unwrap();
    let open = "\x1b]8;;https://github.com/team/app/issues/42\x1b\\";
    assert_eq!(text.matches(open).count(), 1, "{text:?}");
    let (first, rest) = text.split_once("\r\n").unwrap();
    assert!(first.contains('•') && first.contains(open), "{first:?}");
    assert!(!rest.contains(open));
}
