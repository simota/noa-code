use super::section::{Kind, Section};
use super::{Live, Transcript};
use crate::tui::{command_result, render};
use crossterm::style::Color;
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Tone {
    Info,
    Warning,
    Failure,
}

impl Tone {
    pub(crate) fn color(self) -> Color {
        match self {
            Self::Info => Color::Cyan,
            Self::Warning => Color::Yellow,
            Self::Failure => Color::Red,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Position {
    Message(usize),
    Latest,
}

#[derive(Clone)]
struct Notice {
    position: Position,
    section: Section,
}

#[derive(Default)]
struct Record {
    entries: Vec<Notice>,
    completed: Option<String>,
}

#[derive(Clone, Default)]
pub(crate) struct Notices(Arc<Mutex<Record>>);

impl Notices {
    pub(crate) fn push(&self, heading: &str, text: &str, tone: Tone) {
        self.record(
            Position::Latest,
            Section::new(Kind::Notice(tone), heading, text),
        );
    }

    pub(crate) fn push_command(&self, command: &str, output: &str) {
        self.record(
            Position::Latest,
            Section::new(Kind::Command, command, output),
        );
    }

    fn record(&self, position: Position, section: Section) {
        self.lock().entries.push(Notice { position, section });
    }

    fn lock(&self) -> MutexGuard<'_, Record> {
        self.0.lock().expect("conversation notices")
    }

    pub(in crate::tui) fn completed(&self) -> Option<String> {
        self.lock().completed.clone()
    }

    pub(crate) fn truncate(&self, messages: usize) {
        let mut record = self.lock();
        record.completed = None;
        record.entries.retain(|notice| match notice.position {
            Position::Message(position) => position <= messages,
            Position::Latest => false,
        });
    }

    pub(super) fn settled(&self, messages: usize) -> Vec<(usize, Section)> {
        self.lock()
            .entries
            .iter_mut()
            .map(|notice| {
                let position = match notice.position {
                    Position::Message(position) => position,
                    Position::Latest => messages,
                };
                notice.position = Position::Message(position);
                (position, notice.section.clone())
            })
            .collect()
    }
}

impl Live {
    pub(crate) fn notice(&self, heading: &str, text: &str, tone: Tone) {
        let position = Position::Message(self.0.lock().expect("live transcript").message_index);
        self.add_notice(position, Section::new(Kind::Notice(tone), heading, text));
    }

    pub(crate) fn command_result(&self, command: &str, output: &str) {
        let position = Position::Message(self.0.lock().expect("live transcript").message_index);
        self.add_notice(position, Section::new(Kind::Command, command, output));
    }

    pub(crate) fn closing_notice(&self, heading: &str, text: &str, tone: Tone) {
        self.add_notice(
            Position::Latest,
            Section::new(Kind::Notice(tone), heading, text),
        );
    }

    pub(crate) fn turn_completed(&self, timing: Option<&str>) {
        let transcript = self.0.lock().expect("live transcript");
        transcript.notices.lock().completed = timing.map(str::to_owned);
    }

    pub(crate) fn keep_unfinished_reply(&self) {
        let partial = std::mem::take(&mut self.0.lock().expect("live transcript").partial);
        if !partial.trim().is_empty() {
            self.add_notice(
                Position::Latest,
                Section::new(Kind::Reply, "Assistant · unfinished", &partial),
            );
        }
    }

    fn add_notice(&self, position: Position, section: Section) {
        let mut transcript = self.0.lock().expect("live transcript");
        transcript.notices.record(position, section.clone());
        if transcript.sections.last().map(|section| section.kind) != Some(Kind::ShellRunning) {
            transcript.sections.push(section);
        }
        drop(transcript);
        self.notify_change();
    }
}

impl Section {
    pub(super) fn notice_rows(&self, width: usize) -> Vec<String> {
        let rows = if self.kind == Kind::Command {
            command_result::result_rows(&self.title, &self.body, width)
        } else {
            render::labelled(&self.title, self.kind.color(), &self.body, width)
        };
        rows.iter()
            .map(|row| render::styled(row, crate::tui::colors_enabled()))
            .collect()
    }
}

impl Transcript {
    pub(super) fn latest_outcome(&self) -> Option<&Section> {
        self.sections
            .last()
            .filter(|section| matches!(section.kind, Kind::Notice(_) | Kind::Command))
    }
}
