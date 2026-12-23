use std::io::{self, IsTerminal, Write};
use std::path::Path;

use crossterm::cursor::{Hide, MoveTo};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::queue;
use crossterm::style::Color;
use crossterm::terminal::{Clear, ClearType, EnterAlternateScreen};
use noa_code_tools::PermissionRules;

use std::sync::Arc;

use super::{FileDiff, Picker, RESTRICTED, parse};
use crate::review::PromptDiff;
use crate::review::comparison::Workspace;
use crate::tui::{clip_with_ellipsis, label, safe_text};

pub(in crate::tui) const NO_UNCOMMITTED_CHANGES: &str =
    "No uncommitted changes: tracked files match the last commit and there are no new files.";

pub(in crate::tui) fn report(
    cwd: &Path,
    workspace: Option<&Workspace>,
    rules: Option<&PermissionRules>,
) -> String {
    let diff = if let Some(workspace) = workspace {
        workspace.snapshot(rules, 0, false).map(|snapshot| {
            snapshot.map_or_else(
                || "Waiting for Git to finish…".into(),
                |snapshot| snapshot.patch,
            )
        })
    } else {
        crate::review::repository_diff(cwd).map_err(|error| format!("Cannot show changes: {error}"))
    };
    match diff {
        Ok(diff) if diff.trim().is_empty() => NO_UNCOMMITTED_CHANGES.into(),
        Ok(diff) => diff,
        Err(error) => error,
    }
}

pub(in crate::tui) struct Dialog {
    pub(super) files: Vec<FileDiff>,
    pub(super) selected: usize,
    pub(super) patch: Option<usize>,
    pub(super) ask_focused: bool,
    pub(super) screen: Option<crate::tui::copy::Screen>,
    pub(super) origin: Option<Arc<Workspace>>,
    pub(super) rules: Option<PermissionRules>,
    pub(super) picker: Picker,
    pub(super) notice: String,
    pub(super) title: String,
}

pub(in crate::tui) enum DialogAction {
    Keep,
    Close,
    Attach(PromptDiff),
}

impl Dialog {
    pub(in crate::tui) fn open(
        report: &str,
        origin: Option<Arc<Workspace>>,
        rules: Option<&PermissionRules>,
    ) -> io::Result<Option<Self>> {
        if crate::tui::screen_reader::enabled() || !io::stdout().is_terminal() {
            return Ok(None);
        }
        let files = parse(report);
        let turns = origin
            .as_ref()
            .map_or_else(Vec::new, |origin| origin.turn_numbers(rules));
        if files.is_empty() && turns.is_empty() {
            return Ok(None);
        }
        let mut dialog = Self {
            files,
            selected: 0,
            patch: None,
            ask_focused: false,
            screen: None,
            picker: Picker {
                turns,
                ..Picker::default()
            },
            origin,
            rules: rules.cloned(),
            notice: report.lines().next().unwrap_or("No changes.").to_owned(),
            title: "Workspace changes".into(),
        };
        dialog.draw()?;
        Ok(Some(dialog))
    }

    pub(in crate::tui) fn suspend(&mut self) {
        self.screen = None;
    }

    pub(in crate::tui) fn draw(&mut self) -> io::Result<()> {
        let (width, height) = crate::tui::prompt_size();
        let width = usize::from(width.saturating_sub(1));
        let visible = usize::from(height.saturating_sub(2));
        if self
            .rules
            .as_ref()
            .is_some_and(PermissionRules::has_read_restrictions)
        {
            self.files.clear();
            self.patch = None;
            self.ask_focused = false;
            self.picker = Picker::default();
            self.notice = RESTRICTED.into();
        }
        let mut stdout = crate::tui::frame::begin()?;
        if self.screen.is_none() {
            self.screen = Some(crate::tui::copy::Screen);
            queue!(stdout, EnterAlternateScreen, Hide)?;
        }
        queue!(stdout, MoveTo(0, 0), Clear(ClearType::All))?;
        label(
            &mut stdout,
            &clip_with_ellipsis(&safe_text(&self.title), width),
            Color::Cyan,
        )?;
        if self.picker.highlight.is_some() {
            for (_, option) in self.picker.rows(visible) {
                write!(stdout, "\r\n{}", clip_with_ellipsis(&option, width))?;
            }
        } else if let Some(top) = self.patch
            && let Some(file) = self.files.get(self.selected)
        {
            for line in file.lines.iter().skip(top).take(visible.saturating_sub(1)) {
                write!(stdout, "\r\n")?;
                line.write(&mut stdout, width, Some(Color::Grey), false, None)?;
            }
        } else if self.files.is_empty() {
            write!(
                stdout,
                "\r\n{}",
                clip_with_ellipsis(&safe_text(&self.notice).replace(['\n', '\t'], " "), width)
            )?;
        } else {
            let top = self.selected.saturating_sub(visible.saturating_sub(1));
            for (index, file) in self.files.iter().enumerate().skip(top).take(visible) {
                let marker = if index == self.selected { "›" } else { " " };
                let row = format!("{marker} {} +{} -{}", file.path, file.added, file.removed);
                write!(stdout, "\r\n{}", clip_with_ellipsis(&row, width))?;
            }
        }
        queue!(stdout, MoveTo(0, height.saturating_sub(1)))?;
        let hint = if self.picker.highlight.is_some() {
            "↑↓ select source · Enter open · Esc back"
        } else if self.ask_focused {
            "[Attach diff] · Enter attach · Esc back"
        } else if self.patch.is_some() && self.picker.turn == 0 {
            "↑↓ PgUp/PgDn scroll · Tab attach diff · Esc back"
        } else if self.patch.is_some() {
            "↑↓ PgUp/PgDn scroll · Tab sources · Esc back"
        } else if !self.picker.turns.is_empty() && self.files.is_empty() {
            "Tab sources · Esc close"
        } else if !self.picker.turns.is_empty() {
            "↑↓ select file · Enter open · Tab sources · Esc close"
        } else {
            "↑↓ select file · Enter open · Esc close"
        };
        label(&mut stdout, &clip_with_ellipsis(hint, width), Color::Cyan)?;
        crate::tui::frame::present(stdout, io::stdout().lock())
    }

    pub(in crate::tui) fn read(&mut self) -> io::Result<DialogAction> {
        let action = match event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            Event::Resize(_, _) => DialogAction::Keep,
            _ => return Ok(DialogAction::Keep),
        };
        if matches!(action, DialogAction::Keep) {
            self.draw()?;
        }
        Ok(action)
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> DialogAction {
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c' | 'd'))
        {
            return DialogAction::Close;
        }
        if self.picker.highlight.is_some() {
            if self.picker.key(key.code) {
                self.change_source();
            }
            return DialogAction::Keep;
        }
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab)
            && (self.patch.is_none() || self.picker.turn != 0 || self.ask_focused)
            && !self.picker.turns.is_empty()
        {
            self.ask_focused = false;
            self.picker.open();
            return DialogAction::Keep;
        }
        if let Some(top) = &mut self.patch {
            let page = usize::from(crate::tui::prompt_size().1.saturating_sub(3)).max(1);
            let file = &self.files[self.selected];
            let delta = match key.code {
                KeyCode::Esc => {
                    self.patch = None;
                    self.ask_focused = false;
                    return DialogAction::Keep;
                }
                KeyCode::Tab | KeyCode::BackTab => {
                    self.ask_focused = !self.ask_focused;
                    0
                }
                KeyCode::Enter if self.ask_focused && self.picker.turn == 0 => {
                    return DialogAction::Attach(file.prompt_diff());
                }
                KeyCode::Up => -1,
                KeyCode::Down => 1,
                KeyCode::PageUp => -(page as isize),
                KeyCode::PageDown => page as isize,
                _ => 0,
            };
            if delta != 0 {
                *top = top
                    .saturating_add_signed(delta)
                    .min(file.lines.len().saturating_sub(page));
            }
        } else {
            match key.code {
                KeyCode::Esc => return DialogAction::Close,
                KeyCode::Up => self.selected = self.selected.saturating_sub(1),
                KeyCode::Down => {
                    self.selected = (self.selected + 1).min(self.files.len().saturating_sub(1))
                }
                KeyCode::Enter if !self.files.is_empty() => self.patch = Some(0),
                _ => {}
            }
        }
        DialogAction::Keep
    }

    fn change_source(&mut self) {
        let origin = self.origin.as_ref().expect("turn picker workspace");
        let view = origin.view(self.rules.as_ref(), 0, false, self.picker.turn);
        self.picker.replace(view.turns);
        self.selected = 0;
        self.patch = None;
        self.files.clear();
        self.notice = "No changes.".into();
        self.title = "Workspace changes".into();
        match view.snapshot {
            Ok(Some(snapshot)) => {
                self.title = snapshot.title;
                self.files = parse(&snapshot.patch);
            }
            Ok(None) => self.notice = "Waiting for Git to finish…".into(),
            Err(error) => self.notice = error,
        }
    }
}
