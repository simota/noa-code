use super::Presentation;
use super::rows::{RowList, TranscriptRow};
use super::section::{Detail, Section};
use super::wrap::LineState;
use crate::tui::{file_preview, safe_text};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Environment {
    colors: bool,
    hyperlinks: bool,
    palette: u64,
    tmux: bool,
    zone: Option<usize>,
}

impl Environment {
    fn current() -> Self {
        Self {
            colors: crate::tui::colors_enabled(),
            hyperlinks: crate::tui::issue_links::request_links_enabled(),
            palette: crate::tui::theme::palette_revision(),
            tmux: std::env::var_os("TMUX").is_some_and(|value| !value.is_empty()),
            zone: crate::wall_clock::zone::active().map(|zone| Arc::as_ptr(&zone) as usize),
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct StreamingRows(Arc<Mutex<Option<Settled>>>);

#[derive(Clone, Copy, PartialEq, Eq)]
struct StreamingKey {
    width: usize,
    full: bool,
    links: file_preview::Links,
    max_prose_width: usize,
    environment: Environment,
}

struct Settled {
    key: StreamingKey,
    source: String,
    rows: Arc<Vec<TranscriptRow>>,
    state: LineState,
}

impl StreamingRows {
    pub(super) fn rows(
        &self,
        partial: &str,
        (width, full): (usize, bool),
        links: file_preview::Links,
        max_prose_width: usize,
    ) -> (Arc<Vec<TranscriptRow>>, Vec<TranscriptRow>) {
        let key = StreamingKey {
            width,
            full,
            links,
            max_prose_width,
            environment: Environment::current(),
        };
        let mut slot = self.0.lock().expect("streaming rows");
        let settled = match &mut *slot {
            Some(settled) if settled.key == key && partial.starts_with(&settled.source) => settled,
            slot => slot.insert(Settled {
                key,
                source: String::new(),
                rows: Arc::default(),
                state: LineState::new(width, Some(max_prose_width)),
            }),
        };
        let pending = &partial[settled.source.len()..];
        if let Some(end) = pending.rfind('\n')
            && let Some(split) = pending[..end].rfind('\n')
            && let settling = settled.state.settled_end(&pending[..=split])
            && settling > 0
        {
            let text = safe_text(&pending[..settling]);
            let following = safe_text(
                pending[settling..]
                    .split_inclusive('\n')
                    .next()
                    .unwrap_or_default(),
            );
            let targets = file_preview::references(&text, &[], links);
            TranscriptRow::reply_from(
                &mut settled.state,
                (&text, Some(&following)),
                width,
                Arc::make_mut(&mut settled.rows),
                &targets,
                full,
            );
            settled.source.push_str(&pending[..settling]);
        }
        let text = safe_text(&partial[settled.source.len()..]);
        let targets = file_preview::references(&text, &[], links);
        let mut state = settled.state.clone();
        let mut rows = Vec::new();
        TranscriptRow::reply_from(&mut state, (&text, None), width, &mut rows, &targets, full);
        (settled.rows.clone(), rows)
    }
}

#[derive(Clone, Default)]
pub(super) struct SectionRows(Arc<Mutex<Frames>>);

#[derive(Default)]
struct Frames {
    frame: u64,
    entries: HashMap<usize, Entry>,
}

#[derive(PartialEq)]
struct SectionKey {
    width: usize,
    full: bool,
    reveal_advice: bool,
    preview_peers: bool,
    continued: bool,
    expanded: Option<bool>,
    links: file_preview::Links,
    presentation: Presentation,
    environment: Environment,
}

struct Entry {
    used: u64,
    section: Section,
    key: SectionKey,
    rows: Arc<Vec<TranscriptRow>>,
}

impl SectionRows {
    #[cfg(test)]
    pub(super) fn cached(&self) -> usize {
        self.0.lock().expect("section rows").entries.len()
    }

    pub(super) fn next_frame(&self) {
        let mut frames = self.0.lock().expect("section rows");
        let previous = frames.frame;
        frames.entries.retain(|_, entry| entry.used >= previous);
        frames.frame += 1;
    }

    pub(super) fn append(
        &self,
        (index, section): (usize, &Section),
        rows: &mut RowList,
        width: usize,
        detail: Detail,
        presentation: &Presentation,
    ) {
        let key = SectionKey {
            width,
            full: detail.full,
            reveal_advice: detail.reveal_advice,
            preview_peers: detail.preview_peers,
            continued: detail.continued,
            expanded: detail.expanded,
            links: detail.links,
            presentation: presentation.clone(),
            environment: Environment::current(),
        };
        let mut frames = self.0.lock().expect("section rows");
        let frame = frames.frame;
        if let Some(entry) = frames.entries.get_mut(&index)
            && entry.key == key
            && entry.section == *section
        {
            entry.used = frame;
            rows.share(entry.rows.clone());
            return;
        }
        let mut rendered = Vec::new();
        section.append_rows(&mut rendered, width, detail, presentation, None);
        let rendered = Arc::new(rendered);
        rows.share(rendered.clone());
        frames.entries.insert(
            index,
            Entry {
                used: frame,
                section: section.clone(),
                key,
                rows: rendered,
            },
        );
    }
}
