use super::*;

#[derive(Default)]
pub(super) enum GoalState {
    #[default]
    Unreported,
    Saved,
    Active(u64),
    Inactive,
}

impl GoalState {
    pub(super) fn from_saved(saved: Option<&noa_code_agent::SavedSession>) -> Self {
        if saved.is_some_and(|saved| saved.context.goal.is_some()) {
            Self::Saved
        } else {
            Self::Unreported
        }
    }

    pub(super) fn elapsed(&self, status: &str, now_ms: Option<u64>) -> Option<Option<u64>> {
        match self {
            Self::Saved => Some(None),
            Self::Active(started) => Some(
                now_ms
                    .filter(|_| status != "Stopped")
                    .map(|now| now.saturating_sub(*started) / 1000),
            ),
            Self::Unreported | Self::Inactive => None,
        }
    }
}

pub(super) fn goal_heading(
    title: &str,
    status: &str,
    elapsed: Option<Option<u64>>,
    width: usize,
) -> String {
    let separator = " · ";
    let remaining = width.saturating_sub(status.width() + separator.width());
    let goal_label = elapsed.and_then(|seconds| match seconds {
        Some(seconds) => crate::tui::status::goal_label(seconds, remaining),
        None => ("Goal active".len() <= remaining).then(|| "Goal active".to_owned()),
    });
    let Some(goal) = goal_label else {
        return format!("{title} · {status}");
    };
    let status = format!("{status} · {goal}");
    let title_space = width.saturating_sub(status.width() + separator.width());
    if title_space == 0 {
        status
    } else {
        format!(
            "{} · {status}",
            crate::tui::clip_with_ellipsis(title, title_space)
        )
    }
}
