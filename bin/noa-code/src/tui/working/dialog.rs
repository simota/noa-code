use super::*;

static ASYNC_DIALOG: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static DIALOG_REQUESTS: AtomicUsize = AtomicUsize::new(0);
static INPUT_ACTIVITY: LazyLock<tokio::sync::watch::Sender<Option<Instant>>> =
    LazyLock::new(|| tokio::sync::watch::channel(None).0);

static DIALOG_SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn take_dialog_shown() -> bool {
    DIALOG_SHOWN.swap(false, std::sync::atomic::Ordering::Relaxed)
}

pub fn with_dialog<T>(read: impl FnOnce() -> T) -> T {
    DIALOG_SHOWN.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = super::output_capture::restore();
    let mut input = WORKING_INPUT.lock().expect("terminal input lock");
    close_prompt_for_dialog(&mut input);
    read()
}

fn close_prompt_for_dialog(input: &mut Option<(Prompt, DraftLayout)>) {
    let conversation = input
        .as_ref()
        .and_then(|(prompt, _)| match &prompt.display {
            Some(crate::tui::PromptDisplay::Fullscreen { transcript, .. }) => {
                Some((transcript.clone()?, prompt.response_line.clone()?))
            }
            _ => None,
        });
    input.take();
    if let Some((transcript, replies)) = conversation {
        let _ = transcript.print_unseen(&replies, false);
    }
}

pub(crate) async fn with_async_dialog<F: Future>(read: F) -> F::Output {
    DIALOG_REQUESTS.fetch_add(1, Ordering::AcqRel);
    let _request = DialogRequest;
    let _dialog = ASYNC_DIALOG.lock().await;
    DIALOG_SHOWN.store(true, std::sync::atomic::Ordering::Relaxed);
    let _pause = crate::tui::plain::pause();
    let _ = super::output_capture::restore();
    close_prompt_for_dialog(&mut WORKING_INPUT.lock().expect("terminal input lock"));
    read.await
}

struct DialogRequest;

impl Drop for DialogRequest {
    fn drop(&mut self) {
        DIALOG_REQUESTS.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) fn dialog_requested() -> bool {
    DIALOG_REQUESTS.load(Ordering::Acquire) != 0
}

pub(crate) fn try_idle_input() -> Option<tokio::sync::MutexGuard<'static, ()>> {
    if dialog_requested() {
        return None;
    }
    ASYNC_DIALOG.try_lock().ok()
}

pub(crate) async fn wait_for_dialog() {
    drop(ASYNC_DIALOG.lock().await);
}

pub(super) fn dialog_active() -> bool {
    ASYNC_DIALOG.try_lock().is_err()
}

pub(in crate::tui) fn record_input(event: &Event) {
    if matches!(event, Event::Paste(_))
        || matches!(event, Event::Key(key) if key.kind != KeyEventKind::Release)
        || matches!(event, Event::Mouse(mouse) if matches!(mouse.kind,
            MouseEventKind::Down(_) | MouseEventKind::ScrollUp | MouseEventKind::ScrollDown))
    {
        INPUT_ACTIVITY.send_replace(Some(Instant::now()));
    }
}

pub(crate) async fn wait_for_idle_dialog(arrived: Instant, delay: Duration) {
    let mut activity = INPUT_ACTIVITY.subscribe();
    loop {
        let deadline = dialog_deadline(arrived, *activity.borrow_and_update(), delay);
        tokio::select! {
            biased;
            changed = activity.changed() => changed.expect("terminal input activity"),
            _ = tokio::time::sleep_until(deadline.into()) => return,
        }
    }
}

pub(crate) struct IdlePrompt(pub(super) tokio::task::JoinHandle<()>);

impl IdlePrompt {
    pub(crate) fn start(
        finished: Instant,
        directories: &DirectorySettings,
        cwd: &std::path::Path,
        background: &background_tasks::Tasks,
        channel: NotificationChannel,
    ) -> Option<Self> {
        let notice = PendingNotification::new(directories, "idle_prompt", channel)?;
        let directories = directories.clone();
        let cwd = cwd.to_owned();
        let background = background.clone();
        Some(Self(tokio::spawn(async move {
            if wait_for_idle_prompt(
                INPUT_ACTIVITY.subscribe(),
                finished,
                Duration::from_secs(60),
            )
            .await
                && !background.has_running_agents()
            {
                notice.send(
                    &directories,
                    &cwd,
                    channel,
                    "Claude is waiting for your input",
                );
            }
        })))
    }
}

impl Drop for IdlePrompt {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) async fn wait_for_idle_prompt(
    mut activity: tokio::sync::watch::Receiver<Option<Instant>>,
    finished: Instant,
    delay: Duration,
) -> bool {
    if activity
        .borrow_and_update()
        .is_some_and(|typed| typed > finished)
    {
        return false;
    }
    tokio::select! {
        biased;
        _ = activity.changed() => false,
        _ = tokio::time::sleep_until((finished + delay).into()) => true,
    }
}

pub(crate) async fn with_idle_notification<F: Future>(
    answer: F,
    idle: impl Future<Output = ()>,
    notify: impl FnOnce(),
) -> F::Output {
    tokio::pin!(answer);
    tokio::select! {
        biased;
        response = &mut answer => response,
        _ = idle => {
            notify();
            answer.await
        }
    }
}

pub(super) fn dialog_deadline(
    arrived: Instant,
    last_input: Option<Instant>,
    delay: Duration,
) -> Instant {
    arrived.max(last_input.unwrap_or(arrived)) + delay
}
