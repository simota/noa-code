use super::rows::MessageHover;
use super::section::{Kind, Section};
use super::{Transcript, help, search};
use crate::background_sessions::FileLinkClient;
use crate::peer_messaging;
use crate::settings::WheelPreferences;
use crate::tui::copy::Screen;
use crate::tui::keybindings::{ChatInput, KeyContext, SEQUENCE_TIMED_OUT, SelectKey, TabKey};
use crate::tui::{file_preview, mouse, safe_text};
use crossterm::event::{Event, KeyEventKind};
use std::collections::HashSet;
use std::io::{self, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod draw;
mod input;

pub(super) const PEER_INBOX_POLL: Duration = Duration::from_millis(150);

#[derive(Default)]
pub(in crate::tui) struct View {
    pub(super) mouse: Option<mouse::Capture>,
    pub(super) message_hover: MessageHover,
    pub(super) disclosures: Vec<(u16, usize, usize)>,
    pub(super) link_mouse: file_preview::LinkMouse,
    pub(super) file_links: Option<FileLinks>,
    pub(super) peer_inbox: Option<Box<WaitingPeerMessages>>,
    pub(super) expanded: HashSet<usize>,
    pub(super) reveal: Option<usize>,
    pub(super) selection: Option<mouse::Selection>,
    pub(super) copy_on_select: bool,
    pub(super) screen: Option<Screen>,
    pub(super) native_scrollback: bool,
    pub(super) top: Option<usize>,
    pub(super) shown: Range<usize>,
    pub(super) total: usize,
    pub(super) prompts: Vec<usize>,
    pub(super) full: bool,
    pub(super) help: bool,
    pub(super) help_report: bool,
    pub(super) help_browser: Option<help::Browser>,
    pub(super) report_title: Option<&'static str>,
    pub(super) context_grid: Option<(String, crate::context_view::TerminalGrid)>,
    pub(super) notice: Option<String>,
    pub(super) subagent_label: Option<String>,
    pub(super) side_questions: bool,
    pub(super) search: Option<search::Search>,
    pub(super) wheel: WheelPreferences,
    pub(super) scroll_speed: Option<ScrollSpeed>,
    pub(super) keys: ChatInput,
}

pub(super) struct WaitingPeerMessages {
    pub(super) source: PeerInbox,
    pub(super) last_refresh: Option<(Instant, usize)>,
    pub(super) messages: Result<Vec<peer_messaging::WaitingMessage>, String>,
    pub(super) sections: Vec<Section>,
}

pub(super) enum PeerInbox {
    Local(Arc<peer_messaging::Session>),
    Attached(PathBuf),
}

impl WaitingPeerMessages {
    pub(super) fn new(source: PeerInbox) -> Box<Self> {
        Box::new(Self {
            source,
            last_refresh: None,
            messages: Ok(Vec::new()),
            sections: Vec::new(),
        })
    }
}

pub(super) enum FileLinks {
    Workspace(Box<LinkWorkspace>),
    Attached(Box<FileLinkClient>),
}

pub(super) struct LinkWorkspace {
    pub(super) cwd: PathBuf,
    pub(super) rules: noa_code_tools::PermissionRules,
    pub(super) roots: Vec<(PathBuf, PathBuf)>,
}

pub(crate) const SCROLL_SPEED_REQUIRES_FULLSCREEN: &str =
    "/scroll-speed requires fullscreen rendering.";

pub(super) struct ScrollSpeed {
    pub(super) selected: Option<f64>,
}

impl ScrollSpeed {
    fn steps(wheel: &WheelPreferences) -> &'static [f64] {
        const STEPS: &[f64] = &[
            0.25, 0.5, 0.75, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0,
        ];
        if wheel.fine_steps() {
            STEPS
        } else {
            &STEPS[3..]
        }
    }

    pub(super) fn new(wheel: &WheelPreferences) -> Self {
        let steps = Self::steps(wheel);
        Self {
            selected: wheel
                .configured_speed()
                .map(|speed| speed.clamp(steps[0], 10.0)),
        }
    }

    pub(super) fn lines(&self, wheel: &WheelPreferences) -> f64 {
        self.selected.unwrap_or_else(|| wheel.default_speed())
    }

    pub(super) fn title(&self, wheel: &WheelPreferences) -> String {
        let rate = format!("{} lines per notch", self.lines(wheel));
        if self.selected.is_some() {
            format!("Scroll speed · {rate}")
        } else {
            format!("Scroll speed · Auto ({rate})")
        }
    }

    pub(super) fn adjust(&mut self, wheel: &WheelPreferences, faster: bool) {
        let steps = Self::steps(wheel);
        let current = self.lines(wheel);
        let next = if faster {
            steps.iter().find(|&&speed| speed > current)
        } else {
            steps.iter().rfind(|&&speed| speed < current)
        };
        if let Some(&next) = next {
            self.selected = Some(next);
        }
    }
}

pub(in crate::tui) struct Panel {
    pub(super) content: Transcript,
    pub(super) view: View,
}

impl Panel {
    pub(in crate::tui) fn new(content: Transcript, view: View) -> Self {
        Self { content, view }
    }

    pub(in crate::tui) fn context(report: crate::context_view::TerminalReport) -> Self {
        Self::new(Transcript::report(&report.body), View::context(report))
    }

    pub(in crate::tui) fn draw(
        &mut self,
        out: &mut impl Write,
        size: (u16, u16),
    ) -> io::Result<()> {
        self.view.draw_screen(&self.content, out, size)
    }

    pub(in crate::tui) fn input(
        &mut self,
        input: Event,
        mouse: Option<&mouse::Capture>,
    ) -> io::Result<bool> {
        if let Event::Key(key) = &input
            && key.kind != KeyEventKind::Release
            && let Some(action) = self.view.bound_key(*key, KeyContext::Redraw)?
        {
            return self.view.apply(&self.content, action);
        }
        if let Some(action) = self.view.action(input, mouse) {
            self.view.apply(&self.content, action)
        } else {
            Ok(true)
        }
    }
}

pub(super) enum Action {
    Close,
    HelpTab(TabKey),
    HelpSelect(SelectKey),
    HelpFilter(Option<char>),
    HelpFilterClear,
    Move(isize),
    Page(isize),
    HalfPage(isize),
    Prompt(isize),
    Start,
    End,
    ToggleFull,
    ToggleHelp,
    Scrollback,
    Editor,
    Resize,
    Find,
    SearchEdit(Event),
    SearchJump(bool),
    AdjustScrollSpeed(bool),
    ResetScrollSpeed,
    SaveScrollSpeed,
    KeyNotice(Option<String>),
}

impl View {
    pub(in crate::tui) fn conversation(full: bool, copy_on_select: bool, fullscreen: bool) -> Self {
        Self {
            full,
            selection: Some(mouse::Selection::default()),
            copy_on_select,
            search: fullscreen.then(search::Search::default),
            ..Self::default()
        }
    }

    pub(in crate::tui) fn with_wheel(mut self, wheel: &WheelPreferences) -> Self {
        self.wheel = wheel.clone();
        self
    }

    pub(in crate::tui) fn with_peer_inbox(
        mut self,
        session: Option<Arc<peer_messaging::Session>>,
    ) -> Self {
        self.peer_inbox =
            session.map(|session| WaitingPeerMessages::new(PeerInbox::Local(session)));
        self
    }

    pub(in crate::tui) fn with_attached_peer_inbox(mut self, input: PathBuf) -> Self {
        self.peer_inbox = Some(WaitingPeerMessages::new(PeerInbox::Attached(input)));
        self
    }

    pub(super) fn refresh_peer_inbox(&mut self, message_index: usize) -> bool {
        let Some(inbox) = &mut self.peer_inbox else {
            return false;
        };
        let now = Instant::now();
        if inbox.last_refresh.is_some_and(|(at, index)| {
            index == message_index && now.duration_since(at) < PEER_INBOX_POLL
        }) {
            return false;
        }
        inbox.last_refresh = Some((now, message_index));
        let previous = inbox.messages.as_deref().unwrap_or_default();
        let messages = match &inbox.source {
            PeerInbox::Local(session) => session.waiting_to_deliver(previous),
            PeerInbox::Attached(input) => peer_messaging::waiting_in_background(input, previous),
        }
        .map_err(|error| error.to_string());
        if inbox.messages == messages {
            return false;
        }
        inbox.sections = Self::peer_sections(&messages);
        inbox.messages = messages;
        true
    }

    pub(super) fn waiting_peer_sections(&self) -> &[Section] {
        self.peer_inbox
            .as_ref()
            .map_or(&[], |inbox| &inbox.sections)
    }

    fn peer_sections(
        messages: &Result<Vec<peer_messaging::WaitingMessage>, String>,
    ) -> Vec<Section> {
        let title = "Waiting to be delivered";
        match messages {
            Ok(messages) if messages.is_empty() => Vec::new(),
            Ok(messages) => {
                let mut sections = Vec::with_capacity(messages.len() + 1);
                sections.push(Section::new(Kind::Attachment, title, ""));
                sections.extend(messages.iter().map(|message| {
                    Section::new(
                        Kind::PeerMessage,
                        &format!("Message from {}", message.sender),
                        &message.body,
                    )
                }));
                sections
            }
            Err(error) => vec![Section::new(
                Kind::Error,
                title,
                &format!("Cannot read pending peer messages: {error}"),
            )],
        }
    }

    pub(super) fn plain_text(&self, transcript: &Transcript) -> String {
        use std::fmt::Write as _;

        let mut text = transcript.plain_text();
        for section in self.waiting_peer_sections() {
            let _ = writeln!(text, "\n{}\n{}", section.title, section.body);
        }
        text
    }

    pub(in crate::tui) fn with_link_workspace(
        mut self,
        cwd: &Path,
        rules: Option<&noa_code_tools::PermissionRules>,
        roots: &[(PathBuf, PathBuf)],
    ) -> Self {
        if self.search.is_some() {
            self.file_links = rules.map(|rules| {
                FileLinks::Workspace(Box::new(LinkWorkspace {
                    cwd: cwd.to_owned(),
                    rules: rules.clone(),
                    roots: roots.to_vec(),
                }))
            });
        }
        self
    }

    pub(super) fn open_link(&mut self, target: &file_preview::Target) -> io::Result<()> {
        match (target, self.file_links.as_mut()) {
            (file_preview::Target::File { location, .. }, Some(FileLinks::Attached(client))) => {
                client.request(&location.path)
            }
            (target, workspace) => target.open(|path| {
                let Some(FileLinks::Workspace(workspace)) = workspace else {
                    return Err(io::ErrorKind::PermissionDenied.into());
                };
                workspace
                    .rules
                    .resolve_workspace_path(&workspace.cwd, path, &workspace.roots)
            }),
        }
    }

    pub(super) fn poll_links(&mut self) -> bool {
        let Some(FileLinks::Attached(client)) = self.file_links.as_mut() else {
            return false;
        };
        let results = match client.poll() {
            Ok(results) => results,
            Err(error) => vec![Err(error)],
        };
        let changed = !results.is_empty();
        for result in results {
            self.notice = link_notice(result.and_then(|path| file_preview::reveal_file(&path)));
        }
        changed
    }

    pub(super) fn event_wait(&self) -> Option<Duration> {
        let chord = self
            .keys
            .chord
            .deadline
            .map(|deadline| deadline.saturating_duration_since(Instant::now()));
        let links =
            matches!(&self.file_links, Some(FileLinks::Attached(client)) if client.pending())
                .then_some(Duration::from_millis(80));
        let peers = self.peer_inbox.is_some().then_some(PEER_INBOX_POLL);
        [chord, links, peers].into_iter().flatten().min()
    }

    pub(in crate::tui) fn scroll_speed(
        wheel: &WheelPreferences,
        fullscreen: bool,
        full: bool,
        argument: &str,
    ) -> Result<Self, &'static str> {
        if !fullscreen {
            return Err(SCROLL_SPEED_REQUIRES_FULLSCREEN);
        }
        if wheel.jetbrains() {
            return Err("/scroll-speed is unavailable in the JetBrains IDE terminal.");
        }
        if !argument.is_empty() {
            return Err("Use /scroll-speed without arguments.");
        }
        Ok(Self {
            full,
            wheel: wheel.clone(),
            scroll_speed: Some(ScrollSpeed::new(wheel)),
            ..Self::default()
        })
    }

    pub(in crate::tui) fn help(
        topic: &str,
        skills: &noa_code_tools::ContextFiles,
        mcp: &crate::mcp::Connections,
        advisor_enabled: bool,
    ) -> Self {
        let mut view = Self {
            help_report: true,
            help_browser: topic
                .is_empty()
                .then(|| help::Browser::new(skills, mcp, advisor_enabled)),
            ..Self::report("Session help")
        };
        view.notice = view.keys.refresh_notice();
        view
    }

    pub(in crate::tui) fn context(report: crate::context_view::TerminalReport) -> Self {
        Self {
            context_grid: Some((safe_text(&report.summary), report.grid)),
            ..Self::report("Context usage")
        }
    }

    pub(in crate::tui) fn report(title: &'static str) -> Self {
        Self {
            top: Some(0),
            report_title: Some(title),
            ..Self::default()
        }
    }

    pub(crate) fn suspend(&mut self) {
        self.mouse.take();
        self.screen.take();
        self.message_hover = MessageHover::default();
        self.link_mouse = Default::default();
    }

    pub(super) fn expire_shortcut(&mut self) -> bool {
        if !self.keys.chord.expire(std::time::Instant::now()) {
            return false;
        }
        self.notice = Some(SEQUENCE_TIMED_OUT.into());
        true
    }
}

pub(super) fn link_notice(result: io::Result<()>) -> Option<String> {
    result
        .err()
        .map(|error| format!("Cannot open link: {error}"))
}
