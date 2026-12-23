use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::Row;
use crate::settings::Settings;
use crate::tui::notification_channel::NotificationChannel;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Notice {
    NeedsInput,
    Completed,
    Failed,
}

impl Notice {
    fn kind(self) -> &'static str {
        match self {
            Self::NeedsInput => "agent_needs_input",
            Self::Completed | Self::Failed => "agent_completed",
        }
    }

    fn message(self, name: &str) -> String {
        match self {
            Self::NeedsInput => format!("{name} needs your input"),
            Self::Completed => format!("{name} completed"),
            Self::Failed => format!("{name} failed"),
        }
    }

    fn result(failed: bool) -> Self {
        if failed {
            Self::Failed
        } else {
            Self::Completed
        }
    }
}

struct Seen {
    run: PathBuf,
    approval: Option<String>,
    result: Option<String>,
    exit: Option<Notice>,
}

#[derive(Default)]
struct Activity {
    seen: HashMap<String, Seen>,
    started: bool,
}

impl Activity {
    fn observe(&mut self, rows: &[Row], scope: Option<&Path>, mut emit: impl FnMut(&Row, Notice)) {
        for row in rows.iter().filter(|row| row.in_scope(scope)) {
            let Some(activity) = &row.activity else {
                continue;
            };
            let exit = match row.field("state") {
                "done" => Some(Notice::Completed),
                "failed" => Some(Notice::Failed),
                _ => None,
            };
            let seen = Seen {
                run: activity.run.clone(),
                approval: activity.approval.clone(),
                result: activity.result.as_ref().map(|result| result.id.clone()),
                exit,
            };
            let previous = self.seen.insert(row.id().to_owned(), seen);
            if !self.started {
                continue;
            }
            let previous = previous
                .as_ref()
                .filter(|previous| previous.run == activity.run);
            if let Some(approval) = &activity.approval
                && previous.and_then(|previous| previous.approval.as_ref()) != Some(approval)
            {
                emit(row, Notice::NeedsInput);
            }
            let result = activity.result.as_ref();
            let fresh_result = result.filter(|current| {
                previous.and_then(|previous| previous.result.as_ref()) != Some(&current.id)
            });
            if let Some(exit) = exit {
                if previous.and_then(|previous| previous.exit) != Some(exit)
                    && result.is_none_or(|result| {
                        !result.scheduled
                            && (fresh_result.is_some() || exit != Notice::result(result.failed))
                    })
                {
                    emit(row, exit);
                }
            } else if let Some(result) = fresh_result.filter(|result| !result.scheduled) {
                emit(row, Notice::result(result.failed));
            }
        }
        self.started = true;
    }
}

pub(super) struct Notifications {
    settings: Option<Settings>,
    activity: Activity,
    channel: NotificationChannel,
}

impl Notifications {
    pub(super) async fn new(settings: Option<Settings>) -> Self {
        let preferred = settings.as_ref().map_or_else(
            || "auto".into(),
            |settings| settings.notification_preference().0,
        );
        Self {
            channel: NotificationChannel::from_preference(&preferred).await,
            settings,
            activity: Activity::default(),
        }
    }

    pub(super) fn observe(&mut self, cwd: &Path, rows: &[Row], scope: Option<&Path>) {
        self.activity.observe(rows, scope, |row, notice| {
            let message = notice.message(row.title());
            self.channel.send(&message);
            if let Some(settings) = &self.settings {
                let context = super::jobs::agent_view_hook_context(row.id());
                let background_cwd = context.as_ref().map_or(row.directory(), |(cwd, _)| cwd);
                let transcript = context
                    .as_ref()
                    .and_then(|(_, transcript)| transcript.as_deref())
                    .map_or_else(
                        || std::borrow::Cow::Borrowed(row.field("transcript")),
                        Path::to_string_lossy,
                    );
                settings.directories.notify_agent_view(
                    cwd,
                    notice.kind(),
                    message,
                    (row.id(), background_cwd, &transcript),
                );
            }
        });
    }

    pub(super) fn rebase(&mut self) {
        self.activity = Activity::default();
    }

    pub(super) fn finish(self) {
        if let Some(settings) = self.settings {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(
                    settings
                        .directories
                        .finish_observer_hooks(crate::sdk_hooks::SESSION_END_TIMEOUT),
                );
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Activity, Notice, Row};
    use crate::background_sessions::{AgentViewActivity, AgentViewResult};
    use crate::tui::agent_view::Group;
    use serde_json::json;
    use std::path::Path;

    #[test]
    fn agent_view_reports_new_requests_and_results_once_per_run() {
        let mut row = Row {
            data: json!({"sessionId":"fixture","cwd":"/project","state":"blocked"}),
            activity: Some(AgentViewActivity {
                run: "first".into(),
                approval: Some("initial".into()),
                result: None,
                requests: Default::default(),
            }),
            group: Group::NeedsInput,
            pinned: false,
        };
        let mut activity = Activity::default();
        let mut observed = Vec::new();
        let mut emit = |_: &Row, notice: Notice| observed.push(notice);
        activity.observe(std::slice::from_ref(&row), None, &mut emit);
        row.activity.as_mut().unwrap().approval = Some("another".into());
        activity.observe(std::slice::from_ref(&row), None, &mut emit);
        activity.observe(std::slice::from_ref(&row), None, &mut emit);
        let current = row.activity.as_mut().unwrap();
        current.approval = None;
        current.result = Some(AgentViewResult {
            id: "answer".into(),
            failed: false,
            scheduled: false,
            missing_gateway: false,
        });
        row.data["state"] = json!("working");
        activity.observe(std::slice::from_ref(&row), None, &mut emit);
        row.data["state"] = json!("done");
        activity.observe(std::slice::from_ref(&row), None, &mut emit);
        let current = row.activity.as_mut().unwrap();
        current.run = "resumed".into();
        current.result = None;
        row.data["state"] = json!("failed");
        activity.observe(std::slice::from_ref(&row), None, &mut emit);
        assert!(observed == [Notice::NeedsInput, Notice::Completed, Notice::Failed]);
    }

    #[test]
    fn agent_view_quiets_scheduled_completions_and_respects_the_workspace_scope() {
        let mut row = Row {
            data: json!({"sessionId":"fixture","cwd":"/project","state":"working"}),
            activity: Some(AgentViewActivity {
                run: "first".into(),
                approval: None,
                result: None,
                requests: Default::default(),
            }),
            group: Group::Working,
            pinned: false,
        };
        let mut activity = Activity::default();
        let mut observed = Vec::new();
        let mut emit = |_: &Row, notice: Notice| observed.push(notice);
        activity.observe(std::slice::from_ref(&row), None, &mut emit);
        row.activity.as_mut().unwrap().result = Some(AgentViewResult {
            id: "loop-turn".into(),
            failed: false,
            scheduled: true,
            missing_gateway: false,
        });
        activity.observe(std::slice::from_ref(&row), None, &mut emit);
        row.data["state"] = json!("done");
        activity.observe(std::slice::from_ref(&row), None, &mut emit);
        row.data["state"] = json!("blocked");
        row.activity.as_mut().unwrap().approval = Some("needs-answer".into());
        activity.observe(
            std::slice::from_ref(&row),
            Some(Path::new("/outside")),
            &mut emit,
        );
        activity.observe(
            std::slice::from_ref(&row),
            Some(Path::new("/project")),
            &mut emit,
        );
        assert!(observed == [Notice::NeedsInput]);
    }
}
