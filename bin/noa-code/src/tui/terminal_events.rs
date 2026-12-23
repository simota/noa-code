use std::collections::VecDeque;
use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use crossterm::event::{
    self, DisableFocusChange, EnableFocusChange, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use tokio::sync::watch;

// https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h2-Functions-using-CSI-_-ordered-by-the-final-character_s_
const VERSION_QUERY: &[u8] = b"\x1b[>0q";
const VERSION_PREFIX: &[u8] = b"\x1bP>|";
// https://www.superlogical.com/rex/docs/build/program-status#feature-detection
const STATUS_QUERY: &[u8] = b"\x1b]7501;?\x1b\\";
const STATUS_PREFIX: &[u8] = b"\x1b]7501;?";
// https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h2-Operating-System-Commands
const BACKGROUND_QUERY: &[u8] = b"\x1b]11;?\x1b\\";
const BACKGROUND_PREFIX: &[u8] = b"\x1b]11;rgb:";
const BACKGROUND_REFRESH: Duration = Duration::from_secs(2);
const BACKGROUND_RETRY: Duration = Duration::from_secs(5);
const BACKGROUND_FOCUS_DEBOUNCE: Duration = Duration::from_millis(250);
const STRING_TERMINATOR: &[u8] = b"\x1b\\";

static INPUT: Mutex<TerminalInput> = Mutex::new(TerminalInput {
    version: Version::Disabled,
    status: Status::Disabled,
    background: Background::new(),
    buffered: VecDeque::new(),
    reply: None,
});
static FOCUS: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::Sender::new(true));
static FOCUS_LISTENERS: Mutex<usize> = Mutex::new(0);
static FOCUS_REPORTED: AtomicBool = AtomicBool::new(false);
static INPUT_FROM_COOKED_MODE: AtomicBool = AtomicBool::new(false);

pub(crate) struct SessionFocus;

pub(crate) fn terminal_reports_focus() -> bool {
    FOCUS_REPORTED.load(Ordering::Acquire) && *FOCUS.borrow()
}

impl SessionFocus {
    pub(crate) fn start() -> io::Result<Self> {
        let mut listeners = FOCUS_LISTENERS.lock().expect("focus listeners");
        if *listeners == 0 {
            FOCUS.send_replace(true);
            FOCUS_REPORTED.store(false, Ordering::Release);
            crossterm::execute!(io::stderr(), EnableFocusChange)?;
        }
        *listeners += 1;
        Ok(Self)
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<bool> {
        FOCUS.subscribe()
    }

    pub(crate) fn focused(&self) -> bool {
        *FOCUS.borrow()
    }

    pub(super) fn reports_focused(&self) -> bool {
        FOCUS_REPORTED.load(Ordering::Acquire) && self.focused()
    }
}

impl Drop for SessionFocus {
    fn drop(&mut self) {
        let mut listeners = FOCUS_LISTENERS.lock().expect("focus listeners");
        *listeners -= 1;
        if *listeners == 0 {
            let _ = crossterm::execute!(io::stderr(), DisableFocusChange);
        }
    }
}

enum Version {
    Disabled,
    Requested,
    Waiting,
    Received(String),
}

enum Status {
    Disabled,
    Requested,
    Waiting(Instant),
    Received,
}

struct Background {
    enabled: bool,
    responded: bool,
    queried: Option<Instant>,
    next: Option<Instant>,
}

impl Background {
    const fn new() -> Self {
        Self {
            enabled: false,
            responded: false,
            queried: None,
            next: None,
        }
    }

    fn track(&mut self, enabled: bool, now: Instant) {
        if self.enabled != enabled {
            self.enabled = enabled;
            self.next = enabled.then_some(now);
        }
    }

    fn refocus(&mut self, now: Instant) {
        if self.enabled {
            self.next = Some(
                self.queried
                    .map_or(now, |at| now.max(at + BACKGROUND_FOCUS_DEBOUNCE)),
            );
        }
    }

    fn request_due(&self, now: Instant) -> bool {
        self.next.is_some_and(|at| now >= at)
    }

    fn request(&mut self, out: &mut impl Write, now: Instant) {
        self.next = self.responded.then_some(now + BACKGROUND_RETRY);
        if out
            .write_all(BACKGROUND_QUERY)
            .and_then(|()| out.flush())
            .is_ok()
        {
            self.queried = Some(now);
        }
    }

    fn received(&mut self, rgb: &[u8], now: Instant) -> Option<TerminalReply> {
        let light = light_background(rgb)?;
        self.responded = true;
        if !self.enabled {
            return None;
        }
        self.next = Some(now + BACKGROUND_REFRESH);
        Some(TerminalReply::Background(light))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum TerminalReply {
    Status(String),
    Background(bool),
}

struct TerminalInput {
    version: Version,
    status: Status,
    background: Background,
    buffered: VecDeque<Event>,
    reply: Option<Reply>,
}

struct Reply {
    bytes: Vec<u8>,
    keys: Vec<Event>,
    expires: Instant,
}

impl TerminalInput {
    fn filtering(&self) -> bool {
        matches!(self.version, Version::Requested | Version::Waiting)
            || matches!(self.status, Status::Requested | Status::Waiting(_))
            || self.background.enabled
            || self.background.queried.is_some()
    }

    fn prefixes(&self) -> impl Iterator<Item = &'static [u8]> + use<> {
        [
            matches!(self.version, Version::Waiting).then_some(VERSION_PREFIX),
            matches!(self.status, Status::Waiting(_)).then_some(STATUS_PREFIX),
            self.background
                .queried
                .is_some()
                .then_some(BACKGROUND_PREFIX),
        ]
        .into_iter()
        .flatten()
    }

    fn flush_reply(&mut self) {
        if let Some(reply) = self.reply.take() {
            self.buffered.extend(reply.keys);
        }
    }

    fn receive(&mut self, event: Event, now: Instant) -> Option<TerminalReply> {
        if self
            .reply
            .as_ref()
            .is_some_and(|reply| reply.expires <= now)
        {
            self.flush_reply();
        }
        let mut bytes = [0; 2];
        let input = key_bytes(&event, &mut bytes);
        let version_pending = matches!(self.version, Version::Waiting);
        if let Some(mut reply) = self.reply.take() {
            reply.bytes.extend_from_slice(input);
            if !input.is_empty() {
                if version_pending
                    && reply.bytes.len() <= 128
                    && let Some(version) = reply.bytes.strip_prefix(VERSION_PREFIX)
                {
                    if let Some(text) = version.strip_suffix(STRING_TERMINATOR)
                        && !text.is_empty()
                        && printable(text)
                    {
                        self.version =
                            Version::Received(String::from_utf8_lossy(text).into_owned());
                        return None;
                    }
                    if printable_without_escape(version) {
                        reply.keys.push(event);
                        reply.expires = now + Duration::from_millis(200);
                        self.reply = Some(reply);
                        return None;
                    }
                } else if let Status::Waiting(deadline) = self.status
                    && reply.bytes.len() <= 4096
                    && let Some(status) = reply.bytes.strip_prefix(STATUS_PREFIX)
                {
                    if let Some(fields) = status
                        .strip_suffix(STRING_TERMINATOR)
                        .or_else(|| status.strip_suffix(b"\x07"))
                        && (fields.is_empty() || fields.starts_with(b":"))
                        && printable(fields)
                    {
                        self.status = Status::Received;
                        return (now <= deadline).then(|| {
                            TerminalReply::Status(String::from_utf8_lossy(fields).into_owned())
                        });
                    }
                    if (status.is_empty() || status.starts_with(b":") || status == b"\x1b")
                        && printable_without_escape(status)
                    {
                        reply.keys.push(event);
                        reply.expires = now + Duration::from_millis(200);
                        self.reply = Some(reply);
                        return None;
                    }
                } else if self.background.queried.is_some()
                    && reply.bytes.len() <= 40
                    && let Some(rgb) = reply.bytes.strip_prefix(BACKGROUND_PREFIX)
                {
                    if let Some(rgb) = rgb
                        .strip_suffix(STRING_TERMINATOR)
                        .or_else(|| rgb.strip_suffix(b"\x07"))
                    {
                        return self.background.received(rgb, now);
                    }
                    if printable_without_escape(rgb) {
                        reply.keys.push(event);
                        reply.expires = now + Duration::from_millis(200);
                        self.reply = Some(reply);
                        return None;
                    }
                } else if self
                    .prefixes()
                    .any(|prefix| prefix.starts_with(&reply.bytes))
                {
                    reply.keys.push(event);
                    self.reply = Some(reply);
                    return None;
                }
            }
            self.buffered.extend(reply.keys);
        }
        if !input.is_empty() && self.prefixes().any(|prefix| prefix.starts_with(input)) {
            self.reply = Some(Reply {
                bytes: input.to_vec(),
                keys: vec![event],
                expires: now + Duration::from_millis(35),
            });
        } else {
            self.buffered.push_back(event);
        }
        None
    }

    fn send_queries(&mut self, now: Instant) {
        let mut output = io::stderr().lock();
        if matches!(self.version, Version::Requested)
            && output
                .write_all(VERSION_QUERY)
                .and_then(|()| output.flush())
                .is_ok()
        {
            self.version = Version::Waiting;
        }
        if matches!(self.status, Status::Requested)
            && output
                .write_all(STATUS_QUERY)
                .and_then(|()| output.flush())
                .is_ok()
        {
            self.status = Status::Waiting(Instant::now() + Duration::from_secs(2));
        }
        if self.background.request_due(now) {
            self.background.request(&mut output, now);
        }
    }
}

fn light_background(rgb: &[u8]) -> Option<bool> {
    let rgb = std::str::from_utf8(rgb).ok()?;
    let channel = |hex: &str| {
        if !(1..=4).contains(&hex.len()) || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let value = u16::from_str_radix(hex, 16).ok()?;
        let max = (1_u32 << (4 * hex.len())) - 1;
        Some(f64::from(value) / f64::from(max))
    };
    let (red, channels) = rgb.split_once('/')?;
    let (green, blue) = channels.split_once('/')?;
    Some(0.2126 * channel(red)? + 0.7152 * channel(green)? + 0.0722 * channel(blue)? >= 0.5)
}

fn printable(bytes: &[u8]) -> bool {
    bytes.iter().all(|byte| (b' '..=b'~').contains(byte))
}

fn printable_without_escape(bytes: &[u8]) -> bool {
    printable(bytes.strip_suffix(b"\x1b").unwrap_or(bytes))
}

fn key_bytes<'a>(event: &Event, bytes: &'a mut [u8; 2]) -> &'a [u8] {
    let Event::Key(key) = event else { return &[] };
    if key.kind == KeyEventKind::Release {
        return &[];
    }
    match key.code {
        KeyCode::Char('g') if key.modifiers == KeyModifiers::CONTROL => {
            bytes[0] = b'\x07';
            &bytes[..1]
        }
        KeyCode::Esc if key.modifiers.is_empty() => {
            bytes[0] = b'\x1b';
            &bytes[..1]
        }
        KeyCode::Char(ch)
            if (' '..='~').contains(&ch)
                && (key.modifiers - (KeyModifiers::ALT | KeyModifiers::SHIFT)).is_empty() =>
        {
            if key.modifiers.contains(KeyModifiers::ALT) {
                *bytes = [b'\x1b', ch as u8];
                bytes
            } else {
                bytes[0] = ch as u8;
                &bytes[..1]
            }
        }
        _ => &[],
    }
}

pub(super) fn request_version() {
    let mut input = INPUT.lock().expect("terminal input");
    if matches!(input.version, Version::Disabled) {
        input.version = Version::Requested;
    }
}

pub(crate) fn request_program_status() {
    let mut input = INPUT.lock().expect("terminal input");
    if matches!(input.status, Status::Disabled) {
        input.status = Status::Requested;
    }
}

pub(super) fn can_query_background() -> bool {
    io::stdin().is_terminal()
        && io::stderr().is_terminal()
        && super::colors_enabled()
        && std::env::var_os("TERM").as_deref() != Some(std::ffi::OsStr::new("dumb"))
}

pub(super) fn track_background(enabled: bool) {
    INPUT
        .lock()
        .expect("terminal input")
        .background
        .track(enabled, Instant::now());
}

pub(crate) fn probe_requested() -> bool {
    let input = INPUT.lock().expect("terminal input");
    !matches!(input.version, Version::Disabled)
        || !matches!(input.status, Status::Disabled)
        || input.background.enabled
        || input.background.queried.is_some()
}

pub(crate) fn known_keyboard_protocol() -> bool {
    matches!(
        std::env::var("TERM").as_deref(),
        Ok("alacritty"
            | "alacritty-direct"
            | "foot"
            | "foot-extra"
            | "xterm-ghostty"
            | "xterm-kitty"
            | "wezterm"
            | "xterm-wezterm")
    ) || matches!(
        std::env::var("TERM_PROGRAM").as_deref(),
        Ok("ghostty" | "Ghostty" | "iTerm.app" | "WarpTerminal" | "WezTerm")
    )
}

pub(super) fn terminal_version<T>(classify: impl FnOnce(&str) -> Option<T>) -> Option<T> {
    match &INPUT.lock().expect("terminal input").version {
        Version::Received(version) => classify(version),
        _ => None,
    }
}

pub(super) fn poll(timeout: Duration) -> io::Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        let wait = {
            let mut input = INPUT.lock().expect("terminal input");
            let now = Instant::now();
            if matches!(input.version, Version::Requested)
                || matches!(input.status, Status::Requested)
                || input.background.request_due(now)
            {
                input.send_queries(now);
            }
            if input
                .reply
                .as_ref()
                .is_some_and(|reply| reply.expires <= now)
            {
                input.flush_reply();
            }
            if !input.buffered.is_empty() {
                return Ok(true);
            }
            if !input.filtering() {
                drop(input);
                return event::poll(deadline.saturating_duration_since(now));
            }
            let deadline = input
                .background
                .next
                .map_or(deadline, |next| deadline.min(next));
            input
                .reply
                .as_ref()
                .map_or(deadline, |reply| deadline.min(reply.expires))
                .saturating_duration_since(now)
        };
        if event::poll(wait)? {
            let event = event::read()?;
            let reply = INPUT
                .lock()
                .expect("terminal input")
                .receive(event, Instant::now());
            match reply {
                Some(TerminalReply::Status(fields)) => {
                    noa_code_noa::TerminalTab::supported(&fields)
                }
                Some(TerminalReply::Background(light)) => super::theme::terminal_background(light),
                None => (),
            }
        } else if Instant::now() >= deadline {
            return Ok(false);
        }
    }
}

pub(super) fn recover_input_typed_before_raw_mode() -> io::Result<()> {
    let pending = event::poll(Duration::ZERO)?;
    INPUT_FROM_COOKED_MODE.store(pending, Ordering::Release);
    Ok(())
}

fn restore_cooked_enter(event: Event, last: bool) -> Event {
    match event {
        Event::Key(key)
            if last && key.code == KeyCode::Char('j') && key.modifiers == KeyModifiers::CONTROL =>
        {
            Event::Key(KeyCode::Enter.into())
        }
        event => event,
    }
}

pub(super) fn read() -> io::Result<Event> {
    let event = next_event()?;
    if !INPUT_FROM_COOKED_MODE.load(Ordering::Acquire) {
        return Ok(event);
    }
    let pending = event::poll(Duration::ZERO)?;
    INPUT_FROM_COOKED_MODE.store(pending, Ordering::Release);
    Ok(restore_cooked_enter(event, !pending))
}

fn next_event() -> io::Result<Event> {
    let event = loop {
        let mut input = INPUT.lock().expect("terminal input");
        if let Some(event) = input.buffered.pop_front() {
            break event;
        }
        let filtering = input.filtering();
        drop(input);
        if !filtering {
            break event::read()?;
        }
        poll(Duration::from_secs(60))?;
    };
    match event {
        Event::FocusGained => {
            FOCUS.send_replace(true);
            FOCUS_REPORTED.store(true, Ordering::Release);
            INPUT
                .lock()
                .expect("terminal input")
                .background
                .refocus(Instant::now());
        }
        Event::FocusLost => {
            FOCUS.send_replace(false);
            FOCUS_REPORTED.store(true, Ordering::Release);
        }
        _ => {}
    }
    if matches!(event, Event::Key(key) if key.kind != KeyEventKind::Release)
        || matches!(event, Event::Paste(_))
    {
        noa_code_noa::TerminalTab::acknowledge_result();
    }
    Ok(event)
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyEvent;

    use super::*;

    #[test]
    fn enter_typed_between_prompts_is_not_kept_as_a_line_break() {
        let typed = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
        let line_feed = typed(KeyCode::Char('j'), KeyModifiers::CONTROL);
        let enter = typed(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(restore_cooked_enter(line_feed.clone(), true), enter);
        assert_eq!(restore_cooked_enter(line_feed.clone(), false), line_feed);
        let letter = typed(KeyCode::Char('j'), KeyModifiers::NONE);
        assert_eq!(restore_cooked_enter(letter.clone(), true), letter);
    }

    fn awaiting_reply() -> TerminalInput {
        TerminalInput {
            version: Version::Waiting,
            status: Status::Disabled,
            background: Background::new(),
            buffered: VecDeque::new(),
            reply: None,
        }
    }

    #[test]
    fn a_terminal_version_reply_is_removed_between_ordinary_key_events() {
        let mut input = awaiting_reply();
        let now = Instant::now();
        let before = Event::Key(KeyCode::Char('a').into());
        let after = Event::Key(KeyCode::Enter.into());
        input.receive(before.clone(), now);
        input.receive(Event::Key(KeyCode::Esc.into()), now);
        input.receive(
            Event::Key(KeyEvent::new(KeyCode::Char('P'), KeyModifiers::SHIFT)),
            now,
        );
        for ch in ">|iTerm2 3.6.9".chars() {
            input.receive(Event::Key(KeyCode::Char(ch).into()), now);
        }
        input.receive(
            Event::Key(KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::ALT)),
            now + Duration::from_millis(75),
        );
        input.receive(after.clone(), now + Duration::from_millis(76));
        assert!(matches!(input.version, Version::Received(version) if version == "iTerm2 3.6.9"));
        assert_eq!(input.buffered, [before, after]);
    }

    #[test]
    fn ordinary_escape_and_alt_keys_are_replayed_when_they_are_not_a_reply() {
        let mut input = awaiting_reply();
        let now = Instant::now();
        let escape = Event::Key(KeyCode::Esc.into());
        let alt_p = Event::Key(KeyEvent::new(
            KeyCode::Char('P'),
            KeyModifiers::ALT | KeyModifiers::SHIFT,
        ));
        let paste = Event::Paste("Keep this text".into());

        input.receive(escape.clone(), now);
        input.receive(alt_p.clone(), now + Duration::from_millis(70));
        input.receive(paste.clone(), now + Duration::from_millis(75));
        assert_eq!(input.buffered, [escape, alt_p, paste]);
        assert!(input.reply.is_none());
        assert!(matches!(input.version, Version::Waiting));
    }

    #[test]
    fn status_reply_accepts_bel_and_st_alongside_a_version_reply() {
        for (suffix, fields) in [
            (
                vec![KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)],
                "",
            ),
            (
                vec![KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::ALT)],
                ":states=idle,working",
            ),
        ] {
            let now = Instant::now();
            let mut input = awaiting_reply();
            input.status = Status::Waiting(now + Duration::from_secs(2));
            let typing = Event::Key(KeyCode::Char('x').into());
            assert_eq!(input.receive(typing.clone(), now), None);
            let version = std::iter::once(KeyEvent::new(KeyCode::Char('P'), KeyModifiers::ALT))
                .chain(">|Ghostty".chars().map(|key| KeyCode::Char(key).into()))
                .chain([KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::ALT)]);
            for key in version {
                assert_eq!(input.receive(Event::Key(key), now), None);
            }
            let status = [KeyEvent::new(KeyCode::Char(']'), KeyModifiers::ALT)];
            let replies: Vec<_> = status
                .into_iter()
                .chain(
                    format!("7501;?{fields}")
                        .chars()
                        .map(|key| KeyCode::Char(key).into()),
                )
                .chain(suffix)
                .filter_map(|key| input.receive(Event::Key(key), now))
                .collect();
            assert_eq!(replies, [TerminalReply::Status(fields.into())]);
            assert!(matches!(input.version, Version::Received(version) if version == "Ghostty"));
            assert_eq!(input.buffered, [typing]);
        }
    }

    #[test]
    fn late_status_reply_is_consumed_after_the_detection_deadline() {
        let now = Instant::now();
        let mut input = awaiting_reply();
        input.status = Status::Waiting(now - Duration::from_millis(1));
        let keys = std::iter::once(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::ALT))
            .chain("7501;?".chars().map(|key| KeyCode::Char(key).into()))
            .chain([KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)]);
        for key in keys {
            assert_eq!(input.receive(Event::Key(key), now), None);
        }
        assert!(matches!(input.status, Status::Received));
        assert!(input.buffered.is_empty());
    }

    #[test]
    fn background_replies_are_consumed_when_auto_is_enabled_or_has_just_been_disabled() {
        let now = Instant::now();
        let mut input = awaiting_reply();
        input.background.track(true, now);
        input.background.queried = Some(now);
        let reply = || {
            std::iter::once(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::ALT))
                .chain(
                    "11;rgb:f/ee/ffff"
                        .chars()
                        .map(|ch| KeyCode::Char(ch).into()),
                )
                .chain([KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::ALT)])
        };
        let before = Event::Key(KeyCode::Char('x').into());
        let after = Event::Key(KeyCode::Enter.into());
        assert!(input.receive(before.clone(), now).is_none());
        assert_eq!(
            reply()
                .filter_map(|key| input.receive(Event::Key(key), now))
                .collect::<Vec<_>>(),
            [TerminalReply::Background(true)]
        );
        assert_eq!(input.background.next, Some(now + BACKGROUND_REFRESH));

        input.background.track(false, now);
        assert_eq!(
            reply()
                .filter_map(|key| input.receive(Event::Key(key), now))
                .count(),
            0
        );
        input.receive(after.clone(), now);
        assert_eq!(input.buffered, [before, after]);
        assert!(input.background.next.is_none());
    }

    #[test]
    fn background_rgb_handles_channel_widths_and_rejects_malformed_values() {
        assert_eq!(light_background(b"1/1/1"), Some(false));
        assert_eq!(light_background(b"ff/a0/1234"), Some(true));
        assert_eq!(light_background(b"0000/fe/0000"), Some(true));
        for invalid in [
            "0/01",
            "0/01/0/0",
            "00000/0/0",
            "0//99",
            "+1/ff/ff",
            "gg/ff/ff",
        ] {
            assert_eq!(light_background(invalid.as_bytes()), None, "{invalid}");
        }
    }

    #[test]
    fn background_waits_for_focus_after_no_reply_and_retries_after_discovering_support() {
        let now = Instant::now();
        let mut background = Background::new();
        let mut out = Vec::new();
        background.track(true, now);
        background.request(&mut out, now);
        assert_eq!(out, BACKGROUND_QUERY);
        assert_eq!(background.next, None);

        background.refocus(now);
        assert_eq!(background.next, Some(now + BACKGROUND_FOCUS_DEBOUNCE));
        let at = now + BACKGROUND_FOCUS_DEBOUNCE;
        background.request(&mut out, at);
        assert_eq!(
            background.received(b"0/0/0", at),
            Some(TerminalReply::Background(false))
        );
        let refresh = at + BACKGROUND_REFRESH;
        assert!(background.request_due(refresh));
        background.request(&mut out, refresh);
        assert_eq!(background.next, Some(refresh + BACKGROUND_RETRY));
    }
}
