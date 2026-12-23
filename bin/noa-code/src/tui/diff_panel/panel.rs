use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use noa_code_tools::PermissionRules;
use tokio::sync::oneshot;
use unicode_width::UnicodeWidthStr;

use super::parse::parse_view;
use super::{
    ASK, ASKED, AutoOpen, FileDiff, Files, PICKER, PREFERENCES, Panel, PanelRows, Pending, Picker,
    REFRESH, RESTRICTED, Snapshot, Source,
};
use crate::review::comparison::Workspace;
use crate::tui::file_preview;

impl Panel {
    pub(in crate::tui) fn open(
        &mut self,
        workspace: Arc<Workspace>,
        rules: Option<&PermissionRules>,
    ) {
        self.source = Some(Source::Local {
            workspace,
            rules: rules.cloned().map(Arc::new),
        });
        self.refresh_at = None;
    }

    pub(in crate::tui) fn open_attached(&mut self, requests: PathBuf) {
        self.source = Some(Source::Attached(requests));
        self.refresh_at = None;
    }

    pub(in crate::tui) fn close(&mut self) {
        self.source = None;
        self.preview = None;
        self.generation += 1;
        self.snapshot = None;
        self.paused = false;
        self.advance = 0;
        self.show_earlier = false;
        self.show_hidden = false;
        self.selected = 0;
        self.patch_offset = 0;
        self.picker = Picker::default();
    }

    pub(in crate::tui) fn is_open(&self) -> bool {
        self.source.is_some()
    }

    pub(in crate::tui) fn visible(&self) -> bool {
        self.is_open()
            || self
                .preview
                .as_ref()
                .is_some_and(file_preview::Preview::permitted)
    }

    pub(in crate::tui) fn show_file(&mut self, preview: file_preview::Preview) {
        self.preview = Some(preview);
    }

    pub(in crate::tui) fn close_file(&mut self) -> bool {
        self.preview.take().is_some()
    }

    pub(in crate::tui) fn should_auto_open(&mut self, width: u16) -> bool {
        !self.visible()
            && self
                .auto_open
                .get_or_insert_with(AutoOpen::read)
                .allows(width)
    }

    pub(in crate::tui) fn remember(&mut self, enabled: bool) -> Result<(), String> {
        self.auto_open = Some(if enabled {
            AutoOpen::Enabled
        } else {
            AutoOpen::Disabled
        });
        if let Some(config) = crate::claude_config_dir() {
            crate::settings::update_settings_file(&config, PREFERENCES, |preferences| {
                preferences.insert("autoOpen".into(), enabled.into());
                Ok(())
            })
            .map_err(|error| format!("Cannot save diff panel preference: {error}"))?;
        }
        Ok(())
    }

    pub(in crate::tui) fn cycle(&mut self) {
        if self.picker.turn == 0 && !self.picking() {
            self.advance = (self.advance + 1) % 3;
        }
    }

    pub(in crate::tui) fn picking(&self) -> bool {
        self.picker.highlight.is_some()
    }

    fn source_changed(&mut self) {
        self.generation += 1;
        self.refresh_at = None;
        self.advance = 0;
        self.snapshot = None;
        self.paused = false;
        self.show_earlier = false;
        self.selected = 0;
        self.patch_offset = 0;
    }

    pub(in crate::tui) fn poll(&mut self) -> bool {
        let revoked = self
            .preview
            .take_if(|preview| !preview.permitted())
            .is_some();
        let Some(source) = &self.source else {
            return revoked;
        };
        if matches!(source, Source::Local { rules: Some(rules), .. }
            if rules.has_read_restrictions())
        {
            self.close();
            self.asked = None;
            return true;
        }
        let now = Instant::now();
        let mut changed = revoked;
        if let Some(pending) = &mut self.pending
            && let Some((turns, snapshot)) = match pending.output.try_recv() {
                Ok(view) => Some(view),
                Err(oneshot::error::TryRecvError::Empty) => None,
                Err(oneshot::error::TryRecvError::Closed) => {
                    Some((Vec::new(), Some(Err("Could not collect changes.".into()))))
                }
            }
        {
            let generation = pending.generation;
            self.pending = None;
            if generation == self.generation {
                self.refresh_at = Some(now + REFRESH);
                let paused = snapshot.is_none();
                changed |= self.paused != paused || self.picker.turns != turns;
                self.paused = paused;
                self.picker.replace(turns);
                if self.picker.turn != 0 && self.picker.turns.is_empty() {
                    self.picker.turn = 0;
                    self.source_changed();
                    return true;
                }
                if let Some(snapshot) = snapshot
                    && self.snapshot.as_ref() != Some(&snapshot)
                {
                    changed = true;
                    self.update(snapshot);
                }
            }
        }
        if self.pending.is_none()
            && (self.advance != 0 || self.refresh_at.is_none_or(|at| now >= at))
        {
            let advance = std::mem::take(&mut self.advance);
            let turn = self.picker.turn;
            let (send, output) = oneshot::channel();
            match self.source.as_ref().expect("open diff source") {
                Source::Local { workspace, rules } => {
                    let (workspace, rules) = (workspace.clone(), rules.clone());
                    tokio::task::spawn_blocking(move || {
                        let view = workspace.view(rules.as_deref(), advance, true, turn);
                        let _ = send.send(parse_view(view));
                    });
                }
                Source::Attached(requests) => {
                    let requests = requests.clone();
                    tokio::spawn(async move {
                        let view = crate::review::attached::view(&requests, advance, turn).await;
                        let _ = send.send(parse_view(view));
                    });
                }
            }
            self.pending = Some(Pending {
                generation: self.generation,
                output,
            });
        }
        changed
    }

    pub(super) fn update(&mut self, snapshot: Snapshot) {
        if matches!(&snapshot, Err(error) if error == RESTRICTED) {
            self.asked = None;
        }
        let previous = self.selected_path();
        if snapshot.as_ref().ok().map(|files| files.title.as_str())
            != self.contents().map(|files| files.title.as_str())
        {
            self.show_earlier = false;
        }
        self.snapshot = Some(snapshot);
        self.restore_selection(previous.as_deref());
    }

    pub(super) fn selected_path(&self) -> Option<String> {
        self.files()
            .nth(self.selected)
            .map(|file| file.path.clone())
    }

    fn restore_selection(&mut self, previous: Option<&str>) {
        let same = previous.and_then(|name| self.files().position(|file| file.path == name));
        self.selected = same.unwrap_or(0);
        if same.is_none() {
            self.patch_offset = 0;
        }
    }

    pub(super) fn contents(&self) -> Option<&Files> {
        self.snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.as_ref().ok())
    }

    pub(super) fn files(&self) -> impl Iterator<Item = &FileDiff> {
        self.contents()
            .into_iter()
            .flat_map(|files| {
                let count = files.rows.len() - if self.show_earlier { 0 } else { files.earlier };
                &files.rows[..count]
            })
            .filter(|file| self.show_hidden || !file.test_or_generated)
    }

    pub(super) fn earlier(&self) -> usize {
        self.contents().map_or(0, |files| files.earlier)
    }

    pub(super) fn hidden(&self) -> usize {
        self.contents().map_or(0, |files| files.hidden)
    }

    pub(super) fn rows(&self, height: u16) -> PanelRows {
        let end = self.files().count();
        let hidden = self.hidden() != 0;
        let earlier = self.earlier() != 0;
        let summaries = u16::from(hidden) + u16::from(earlier);
        let count = usize::from((height / 3).min(height.saturating_sub(summaries + 3))).min(end);
        let start = (self.selected + 1).saturating_sub(count);
        let files = start..(start + count).min(end);
        let bottom = 1 + files.len() as u16;
        PanelRows {
            files,
            hidden: hidden.then_some(bottom),
            earlier: earlier.then_some(bottom + u16::from(hidden)),
            patch: bottom + summaries,
        }
    }

    pub(super) fn choose(&mut self, index: usize) {
        if self.selected != index && self.files().nth(index).is_some() {
            self.selected = index;
            self.patch_offset = 0;
        }
    }

    pub(super) fn ask_label(&self, file: &FileDiff) -> &'static str {
        if self
            .asked
            .as_ref()
            .is_some_and(|asked| asked.path == file.path)
        {
            ASKED
        } else {
            ASK
        }
    }

    pub(in crate::tui) fn key(&mut self, key: KeyEvent, height: u16) -> bool {
        if let Some(preview) = &mut self.preview {
            match (key.code, key.modifiers) {
                (KeyCode::Esc, KeyModifiers::NONE) => self.preview = None,
                (KeyCode::PageUp, KeyModifiers::ALT) => preview.scroll(-((height / 2) as isize)),
                (KeyCode::PageDown, KeyModifiers::ALT) => preview.scroll((height / 2) as isize),
                _ => return false,
            }
            return true;
        }
        if self.picking() {
            if key.modifiers.is_empty() && self.picker.key(key.code) {
                self.source_changed();
            }
            return true;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Up, KeyModifiers::ALT | KeyModifiers::CONTROL) => {
                self.choose(self.selected.saturating_sub(1));
            }
            (KeyCode::Down, KeyModifiers::ALT | KeyModifiers::CONTROL) => {
                self.choose(self.selected + 1);
            }
            (KeyCode::PageUp, KeyModifiers::ALT) => self.scroll(-((height / 2) as isize)),
            (KeyCode::PageDown, KeyModifiers::ALT) => self.scroll((height / 2) as isize),
            _ => return false,
        }
        true
    }

    pub(in crate::tui) fn click(
        &mut self,
        row: u16,
        column: u16,
        width: u16,
        height: u16,
    ) -> Option<String> {
        if self.preview.is_some() {
            if row == 0 && column == width - 1 {
                self.preview = None;
            }
            return None;
        }
        if row == 0 {
            if column == width - 1 {
                self.close();
                return self.remember(false).err();
            }
            if !self.picker.turns.is_empty() && usize::from(width - column) <= PICKER.width() + 2 {
                if self.picking() {
                    self.picker.highlight = None;
                } else {
                    self.picker.open();
                }
            }
        } else if self.picking() {
            let choice = self
                .picker
                .rows(usize::from(height.saturating_sub(2)))
                .nth(usize::from(row - 1))
                .map(|(index, _)| index);
            if let Some(index) = choice {
                self.picker.choose(index);
                self.source_changed();
            }
        } else {
            let rows = self.rows(height);
            if rows.hidden == Some(row) || rows.earlier == Some(row) {
                let previous = self.selected_path();
                if rows.hidden == Some(row) {
                    self.show_hidden = !self.show_hidden;
                } else {
                    self.show_earlier = !self.show_earlier;
                }
                self.restore_selection(previous.as_deref());
            } else if let Some(index) = rows.files.clone().nth(usize::from(row - 1)) {
                self.choose(index);
            } else if row == rows.patch && self.picker.turn == 0 {
                let asked = self
                    .files()
                    .nth(self.selected)
                    .filter(|file| {
                        self.ask_label(file) == ASK
                            && usize::from(width.saturating_sub(column)) <= ASK.len()
                    })
                    .map(FileDiff::prompt_diff);
                if let Some(asked) = asked {
                    self.asked = Some(asked);
                }
            }
        }
        None
    }

    pub(in crate::tui) fn scroll(&mut self, delta: isize) {
        if let Some(preview) = &mut self.preview {
            preview.scroll(delta);
        } else {
            self.patch_offset = self.patch_offset.saturating_add_signed(delta);
        }
    }
}
