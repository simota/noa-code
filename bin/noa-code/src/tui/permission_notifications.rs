use std::future::Future;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use noa_code_agent::Interrupt;
use noa_code_noa::{AgentState, Reporter};
use tokio::task::JoinHandle;

use super::notification_channel::{NotificationChannel, PendingNotification};
use super::wait_for_idle_dialog;
use crate::settings::DirectorySettings;
use crate::team_panes::{SetupDecision, SetupNeeded};

pub(crate) struct PermissionNotifications {
    directories: DirectorySettings,
    cwd: PathBuf,
    channel: RwLock<NotificationChannel>,
}

pub(crate) struct PermissionNotification(JoinHandle<()>);

impl Drop for PermissionNotification {
    fn drop(&mut self) {
        self.0.abort();
    }
}

tokio::task_local! {
    static FOREGROUND: Option<Foreground>;
    static QUEUED: ();
}

#[derive(Clone)]
struct Foreground {
    notifications: Arc<PermissionNotifications>,
    rich: bool,
}

impl PermissionNotifications {
    pub(crate) fn new(
        directories: DirectorySettings,
        cwd: PathBuf,
        channel: NotificationChannel,
    ) -> Self {
        Self {
            directories,
            cwd,
            channel: RwLock::new(channel),
        }
    }

    pub(crate) fn channel(&self) -> NotificationChannel {
        *self.channel.read().expect("terminal notification channel")
    }

    pub(crate) fn set_channel(&self, channel: NotificationChannel) {
        *self.channel.write().expect("terminal notification channel") = channel;
    }

    pub(crate) fn start(
        self: &Arc<Self>,
        arrived: Instant,
        interrupt: Option<Interrupt>,
    ) -> Option<PermissionNotification> {
        self.start_notice(
            arrived,
            interrupt,
            "permission_prompt",
            "Claude needs your permission",
        )
    }

    fn start_notice(
        self: &Arc<Self>,
        arrived: Instant,
        interrupt: Option<Interrupt>,
        kind: &'static str,
        message: &'static str,
    ) -> Option<PermissionNotification> {
        let notice = PendingNotification::new(&self.directories, kind, self.channel())?;
        let context = Arc::downgrade(self);
        Some(PermissionNotification(tokio::spawn(async move {
            let idle = wait_for_idle_dialog(arrived, Duration::from_secs(6));
            if let Some(interrupt) = interrupt {
                if interrupt.until(idle).await.is_none() {
                    return;
                }
            } else {
                idle.await;
            }
            if let Some(context) = context.upgrade() {
                notice.send(
                    &context.directories,
                    &context.cwd,
                    context.channel(),
                    message,
                );
            }
        })))
    }
}

pub(crate) async fn with_foreground<F: Future>(
    notifications: Option<Arc<PermissionNotifications>>,
    rich: bool,
    work: F,
) -> F::Output {
    let foreground = notifications.map(|notifications| Foreground {
        notifications,
        rich,
    });
    FOREGROUND.scope(foreground, work).await
}

pub(crate) fn with_queued<T>(read: impl FnOnce() -> T) -> T {
    QUEUED.sync_scope((), read)
}

pub(crate) fn begin() -> Option<PermissionNotification> {
    if queued() {
        return None;
    }
    FOREGROUND
        .try_with(|context| {
            context
                .as_ref()?
                .notifications
                .start(Instant::now(), crate::runtime::active_interrupt())
        })
        .ok()
        .flatten()
}

pub(crate) fn teammate_setup(setup: SetupNeeded) -> io::Result<Option<SetupDecision>> {
    let Ok(Some(foreground)) = FOREGROUND.try_with(Clone::clone) else {
        return Ok(None);
    };
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(super::with_async_dialog(async {
            let heading = "Teammate terminal setup";
            let mut reporter = Reporter::from_env();
            reporter.report(AgentState::Question(heading));
            eprintln!("{heading}\n{setup}\n1. Retry split pane\n2. Use in-process teammates\nEnter a number, or Esc to cancel.");
            io::stderr().flush()?;
            let _notice = foreground.notifications.start_notice(
                Instant::now(),
                crate::runtime::active_interrupt(),
                "agent_needs_input",
                "Teammate terminal setup needs your input",
            );
            let result = loop {
                match super::read_terminal_reply(foreground.rich).await {
                    Ok(Some(reply)) => match reply.trim() {
                        "1" => break Ok(Some(SetupDecision::Retry)),
                        "2" => break Ok(Some(SetupDecision::InProcess)),
                        "" => break Ok(None),
                        _ => eprintln!("Enter 1 to retry, 2 to use in-process teammates, or Esc to cancel."),
                    },
                    Ok(None) => break Ok(None),
                    Err(error) => break Err(error),
                }
            };
            reporter.report(AgentState::Working("Running task"));
            result
        }))
    })
}

pub(crate) fn queued() -> bool {
    QUEUED.try_with(|_| ()).is_ok()
}
