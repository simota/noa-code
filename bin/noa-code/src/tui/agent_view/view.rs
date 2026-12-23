use super::*;

#[derive(Default)]
pub(super) struct View {
    pub(super) selection: Option<Selection>,
    pub(super) peek: bool,
    pub(super) directories: bool,
    pub(super) collapsed: HashSet<Group>,
    pub(super) draft: Editor,
    pub(super) peek_choice: Option<PeekDraft>,
    pub(super) clear_deadline: Option<Instant>,
    pub(super) exit_confirmation: Option<Instant>,
    pub(super) message: String,
    pub(super) show_shortcuts: bool,
    pub(super) can_start_and_open: bool,
    pub(super) removal: Option<RemovalConfirmation>,
    pub(super) restart: Option<jobs::RestartConfirmation>,
    pub(super) rename: Option<Rename>,
    pub(super) suggestions: Option<completion::Suggestions>,
}

pub(super) struct PeekDraft {
    pub(super) session: String,
    pub(super) question: String,
    pub(super) option: usize,
    pub(super) filled: String,
}

pub(super) const INPUT_CONFIRMATION_TIME: Duration = Duration::from_secs(1);
pub(super) const PRELOAD_PROMPT_BYTES: usize = 64 * 1024;

pub(super) struct Rename {
    pub(super) id: String,
    pub(super) input: Editor,
}

pub(super) struct RemovalConfirmation {
    pub(super) target: jobs::RemovalTarget,
    pub(super) deadline: Instant,
    pub(super) stopped: bool,
}

impl RemovalConfirmation {
    pub(super) fn notice(&self) -> String {
        let state = if self.stopped {
            "Stopped"
        } else {
            "Stop failed"
        };
        format!(
            "{state} · Ctrl+X again to remove {} · Esc cancel",
            self.target.short_id()
        )
    }
}

impl View {
    pub(super) fn rows(&self) -> io::Result<Vec<Row>> {
        let order = jobs::session_order(self.directories)?;
        let mut rows = jobs::agent_view_rows()?
            .into_iter()
            .map(|(data, activity)| {
                let pinned = data["sessionId"].as_str().is_some_and(jobs::pinned);
                Row {
                    group: Group::of(&data, activity.as_ref(), self.directories, pinned),
                    pinned,
                    data,
                    activity,
                }
            })
            .collect::<Vec<_>>();
        rows.sort_by(|left, right| {
            left.group
                .cmp(&right.group)
                .then_with(|| right.pinned.cmp(&left.pinned))
                .then_with(|| {
                    jobs::session_position(&order, left.id())
                        .cmp(&jobs::session_position(&order, right.id()))
                })
                .then_with(|| rank(left).cmp(&rank(right)))
        });
        Ok(rows)
    }

    pub(super) fn lines<'a>(
        &self,
        rows: &'a [Row],
        scope: Option<&Path>,
        filters: &Filters<'_>,
    ) -> Vec<Line<'a>> {
        let mut lines = Vec::new();
        for group in rows.chunk_by(|left, right| left.group == right.group) {
            let heading = &group[0].group;
            let mut visible = group
                .iter()
                .filter(|row| row.in_scope(scope) && row.matches(filters))
                .peekable();
            if visible.peek().is_some() {
                lines.push(Line::Header(heading));
                if !filters.is_empty() || !self.collapsed.contains(heading) {
                    lines.extend(visible.map(Line::Session));
                }
            }
        }
        lines
    }

    pub(super) fn selected(
        &mut self,
        lines: &[Line<'_>],
        rows: &[Row],
        scope: Option<&Path>,
        filtering: bool,
    ) -> Option<usize> {
        let exact = match &self.selection {
            Some(Selection::Session(id)) => lines
                .iter()
                .position(|line| line.row().is_some_and(|row| row.id() == id)),
            Some(Selection::Header(group)) if !filtering => lines
                .iter()
                .position(|line| matches!(line, Line::Header(heading) if *heading == group)),
            _ => None,
        };
        if exact.is_some() {
            return exact;
        }
        let replacement = if filtering {
            lines.iter().position(|line| line.row().is_some())
        } else if let Some(Selection::Session(id)) = &self.selection {
            rows.iter()
                .find(|row| row.id() == id && row.in_scope(scope))
                .and_then(|row| {
                    lines.iter().position(
                        |line| matches!(line, Line::Header(group) if **group == row.group),
                    )
                })
        } else {
            None
        };
        self.select(replacement.map(|index| lines[index]));
        replacement
    }

    pub(super) fn select(&mut self, line: Option<Line<'_>>) {
        self.selection = line.map(|line| match line {
            Line::Header(group) => Selection::Header(group.clone()),
            Line::Session(row) => Selection::Session(row.id().to_owned()),
        });
        if line.and_then(Line::row).is_none() {
            self.peek = false;
        }
    }

    pub(super) fn text(&self) -> String {
        self.draft.text().iter().collect()
    }

    pub(super) fn input_confirmation_notice(&self) -> Option<&'static str> {
        let now = Instant::now();
        if self.clear_deadline.is_some_and(|deadline| now < deadline) {
            return Some("Esc again to clear");
        }
        if self
            .draft
            .exit_confirmation
            .deadline()
            .is_some_and(|deadline| now < deadline)
        {
            return self.draft.exit_confirmation.hint();
        }
        self.exit_confirmation
            .filter(|&deadline| now < deadline)
            .map(|_| "Press Ctrl+C again to exit")
    }

    pub(super) fn preview_height(&self, height: u16, row: Option<&Row>) -> u16 {
        if self.peek {
            let requests = row
                .and_then(|row| row.activity.as_ref())
                .map_or(0, |activity| {
                    u16::try_from(activity.requests.len()).unwrap_or(u16::MAX)
                });
            height.saturating_sub(6).min(8u16.saturating_add(requests))
        } else {
            0
        }
    }
}
