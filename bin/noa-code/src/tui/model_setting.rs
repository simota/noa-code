use super::dialog::read_terminal_line;
use super::input_mode::InputMode;
use super::menu::selected_text;
use super::text::{clip_with_ellipsis, fit_hint, label, one_line, safe_text};
use super::{
    agent_view, copy, keybindings, mouse, screen_reader, scrollbar, terminal_events as event,
};
use crate::model_controls;
use crate::settings::{EFFORTS, WheelPreferences};
use crossterm::cursor::{Hide, MoveTo};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::style::Color;
use crossterm::terminal::{Clear, ClearType, EnterAlternateScreen};
use crossterm::{execute, queue};
use std::io::{self, IsTerminal, Write};
use unicode_width::UnicodeWidthStr;

pub(crate) struct SettingChoice {
    pub(crate) value: String,
    pub(crate) save: bool,
    pub(crate) effort: Option<String>,
}

pub(crate) fn select_model_setting(
    title: &str,
    picker: &model_controls::ModelPicker,
    rich: bool,
) -> io::Result<Option<SettingChoice>> {
    if picker.options.is_empty() && picker.unavailable.is_empty() {
        return Ok(None);
    }
    if screen_reader::enabled() {
        eprintln!("{}", safe_text(title));
        let captions = picker
            .options
            .iter()
            .map(|(value, effort)| model_setting_caption(value, effort.as_ref(), picker))
            .collect::<Vec<_>>();
        screen_reader::print_menu_entries(
            captions.iter().map(String::as_str),
            Some(picker.selected),
        );
        for (name, reason) in &picker.unavailable {
            eprintln!("Unavailable: {}", unavailable_model_caption(name, reason));
        }
        return Ok(screen_reader::numbered_choice(
            captions.len(),
            Some(screen_reader::MenuShortcut::SessionOnly),
        )?
        .map(|(index, session_only)| SettingChoice {
            value: picker.options[index].0.clone(),
            save: !session_only,
            effort: None,
        }));
    }
    if !rich {
        println!("{title}");
        for (index, (value, _)) in picker.options.iter().enumerate() {
            println!(
                "{}. {}",
                index + 1,
                model_setting_caption(value, None, picker)
            );
        }
        for (name, reason) in &picker.unavailable {
            println!("  {}", unavailable_model_caption(name, reason));
        }
        loop {
            print!("Choose a number to save, s NUMBER for this session, or Enter to cancel: ");
            io::stdout().flush()?;
            let mut line = String::new();
            read_terminal_line(&io::stdin(), &mut line)?;
            let line = line.trim();
            if line.is_empty() {
                return Ok(None);
            }
            let (save, number) = line
                .strip_prefix("s ")
                .map_or((true, line), |n| (false, n.trim()));
            if let Some((value, _)) = number
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|index| picker.options.get(index))
            {
                return Ok(Some(SettingChoice {
                    value: value.clone(),
                    save,
                    effort: None,
                }));
            }
            println!("Choose a number from 1 to {}.", picker.options.len());
        }
    }
    let _mode = InputMode::enter()?;
    let _screen = copy::Screen;
    let mouse = {
        let mut out = io::stdout().lock();
        execute!(out, EnterAlternateScreen, Hide)?;
        if io::stdout().is_terminal() {
            mouse::Capture::start(&mut out, false, &WheelPreferences::default())?
        } else {
            None
        }
    };
    read_model_setting(
        || io::stdout().lock(),
        title,
        picker,
        mouse.as_ref(),
        event::read,
        keybindings::ChatInput::default(),
    )
}

fn unavailable_model_caption(name: &str, reason: &str) -> String {
    let text = format!("{name}  ·  {reason}");
    one_line(&text)
}

fn model_name(model: &str, picker: &model_controls::ModelPicker) -> String {
    one_line(
        picker
            .details
            .get(model)
            .map_or(model, |(label, _)| label.as_str()),
    )
}

fn model_description(model: &str, picker: &model_controls::ModelPicker) -> String {
    picker
        .details
        .get(model)
        .and_then(|(_, description)| description.as_deref())
        .or_else(|| picker.notes.get(model).map(String::as_str))
        .map(one_line)
        .unwrap_or_default()
}

fn model_setting_caption(
    model: &str,
    effort: Option<&String>,
    picker: &model_controls::ModelPicker,
) -> String {
    let mut parts = vec![model_name(model, picker)];
    parts.extend(effort.cloned());
    parts.push(model_description(model, picker));
    parts.retain(|part| !part.is_empty());
    parts.join("  ·  ")
}

#[derive(Clone, Copy)]
struct ModelColumns {
    name: usize,
    effort: usize,
}

impl ModelColumns {
    fn fitting(picker: &model_controls::ModelPicker, width: usize) -> Option<Self> {
        let name = picker
            .options
            .iter()
            .map(|(model, _)| model_name(model, picker).width())
            .max()?;
        let has_effort = picker.options.iter().any(|(_, effort)| effort.is_some());
        let effort = if has_effort {
            EFFORTS.iter().map(|effort| effort.width()).max()?
        } else {
            0
        };
        ((name + effort + 4) * 2 <= width).then_some(Self { name, effort })
    }

    fn row(
        self,
        model: &str,
        effort: Option<&String>,
        picker: &model_controls::ModelPicker,
    ) -> String {
        let pad = |text: &str, width: usize| {
            format!("{text}{}", " ".repeat(width.saturating_sub(text.width())))
        };
        let mut row = pad(&model_name(model, picker), self.name);
        if self.effort > 0 {
            row.push_str("  ");
            row.push_str(&pad(
                effort.map(String::as_str).unwrap_or_default(),
                self.effort,
            ));
        }
        row.push_str("  ");
        row.push_str(&model_description(model, picker));
        row.trim_end().to_owned()
    }
}

pub(super) fn read_model_setting<W: Write>(
    output: impl Fn() -> W,
    title: &str,
    picker: &model_controls::ModelPicker,
    mouse: Option<&mouse::Capture>,
    mut read_event: impl FnMut() -> io::Result<Event>,
    mut chat: keybindings::ChatInput,
) -> io::Result<Option<SettingChoice>> {
    use keybindings::{ChatKey, KeyContext, SelectKey};
    let options = &picker.options;
    let count = options.len() + picker.unavailable.len();
    if count == 0 {
        return Ok(None);
    }
    let mut selected = picker.selected.min(count - 1);
    let mut effort: Option<String> = None;
    let mut scroll = scrollbar::Scroll::default();
    let (index, save) = loop {
        let (width, height) = agent_view::dimensions();
        let visible = usize::from(height.saturating_sub(3).max(1));
        let area = scrollbar::Area::new(2, width, visible, count, false);
        scroll.reveal(selected, area);
        let width_chars = usize::from(width.saturating_sub(2));
        draw_model_picker(
            &output,
            &mut chat,
            (title, picker),
            scroll.rows(area),
            (selected, effort.as_ref()),
            width_chars,
        )?;
        let key = match scroll.read(area, mouse, &mut read_event, None)? {
            scrollbar::Input::Choose(index) if index < options.len() => {
                if index != selected {
                    effort = None;
                }
                break (index, true);
            }
            scrollbar::Input::Redraw => {
                let index = scroll.nearest(selected, area);
                if index != selected {
                    selected = index;
                    effort = None;
                }
                continue;
            }
            scrollbar::Input::Event(Event::Key(key)) => key,
            _ => continue,
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if matches!(key.code, KeyCode::Char('c' | 'd'))
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            return Ok(None);
        }
        let option = options.get(selected);
        let binding = match (key.code, key.modifiers) {
            (KeyCode::PageUp | KeyCode::PageDown, KeyModifiers::NONE) => {
                chat.chord.cancel();
                ChatKey::Select(if key.code == KeyCode::PageUp {
                    SelectKey::PageUp
                } else {
                    SelectKey::PageDown
                })
            }
            _ => {
                chat.accept_in(key, KeyContext::Select { text_field: false })
                    .0
            }
        };
        match binding {
            ChatKey::Waiting | ChatKey::Canceled => continue,
            ChatKey::Select(SelectKey::Cancel) => return Ok(None),
            ChatKey::Select(SelectKey::Accept) => {
                if option.is_some() {
                    break (selected, true);
                }
                continue;
            }
            ChatKey::Select(SelectKey::PageUp | SelectKey::PageDown)
                if !matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) =>
            {
                continue;
            }
            ChatKey::Select(action) => {
                if let Some(index) = action.move_selection(selected, count, visible) {
                    selected = index;
                    effort = None;
                }
                continue;
            }
            _ => (),
        }
        match key.code {
            KeyCode::Left | KeyCode::Right if option.is_some_and(|(_, level)| level.is_some()) => {
                let current = effort
                    .as_ref()
                    .or_else(|| option.and_then(|(_, level)| level.as_ref()))
                    .expect("effort picker");
                effort = Some(adjacent_effort(current, key.code == KeyCode::Left).into());
            }
            KeyCode::Left => {
                selected = selected.checked_sub(1).unwrap_or(count - 1);
                effort = None;
            }
            KeyCode::Right => {
                selected = (selected + 1) % count;
                effort = None;
            }
            KeyCode::Char('s') if key.modifiers.is_empty() && option.is_some() => {
                break (selected, false);
            }
            _ => {}
        }
    };
    Ok(Some(SettingChoice {
        value: options[index].0.clone(),
        save,
        effort,
    }))
}

fn draw_model_picker<W: Write>(
    output: &impl Fn() -> W,
    chat: &mut keybindings::ChatInput,
    (title, picker): (&str, &model_controls::ModelPicker),
    rows: impl Iterator<Item = usize>,
    (selected, effort): (usize, Option<&String>),
    width_chars: usize,
) -> io::Result<()> {
    use keybindings::SelectKey;

    let options = &picker.options;
    let notice = chat.refresh_notice();
    let save = chat
        .select_hint(SelectKey::Accept, KeyCode::Enter)
        .map(|key| format!("{key} save"));
    let cancel = chat
        .select_hint(SelectKey::Cancel, KeyCode::Esc)
        .map(|key| format!("{key} cancel"));
    let adjusts_effort = options
        .get(selected)
        .is_some_and(|(_, level)| level.is_some());
    let keys = [save.as_deref(), Some("s this session"), cancel.as_deref()];
    let extras = [
        adjusts_effort.then_some("←→ effort"),
        picker.current.map(|_| "● current"),
    ];
    let hint = (0..=extras.len())
        .rev()
        .map(|kept| {
            keys.iter()
                .chain(&extras[..kept])
                .flatten()
                .copied()
                .collect::<Vec<_>>()
                .join(" · ")
        })
        .find(|hint| hint.width() <= width_chars)
        .unwrap_or_else(|| {
            keys.iter()
                .flatten()
                .copied()
                .collect::<Vec<_>>()
                .join(" · ")
        });
    let mut out = super::frame::begin()?;
    queue!(out, Hide, MoveTo(0, 0), Clear(ClearType::All))?;
    write!(
        out,
        "\x1b[1m{}\x1b[22m\r\n{}",
        clip_with_ellipsis(&safe_text(title), width_chars),
        fit_hint(&hint, width_chars)
    )?;
    let caption_width = width_chars.saturating_sub(2);
    let columns = ModelColumns::fitting(picker, caption_width);
    for index in rows {
        let mark = if index == selected { ">" } else { " " };
        let current = if picker.current == Some(index) {
            "●"
        } else {
            " "
        };
        write!(out, "\r\n{mark} {current} ")?;
        if let Some((option, level)) = options.get(index) {
            let level = effort.filter(|_| index == selected).or(level.as_ref());
            let caption = columns.map_or_else(
                || model_setting_caption(option, level, picker),
                |columns| columns.row(option, level, picker),
            );
            write!(
                out,
                "{}",
                selected_text(
                    &clip_with_ellipsis(&caption, caption_width),
                    index == selected
                )
            )?;
        } else {
            let (name, reason) = &picker.unavailable[index - options.len()];
            let caption = unavailable_model_caption(name, reason);
            label(
                &mut out,
                &clip_with_ellipsis(&caption, caption_width),
                Color::DarkGrey,
            )?;
        }
    }
    if let Some(notice) = notice {
        write!(
            out,
            "\r\n{}",
            clip_with_ellipsis(&safe_text(&notice), width_chars)
        )?;
    }
    super::frame::present(out, output())
}

fn adjacent_effort(current: &str, lower: bool) -> &'static str {
    let index = EFFORTS
        .iter()
        .position(|&level| level == current)
        .unwrap_or(2);
    let index = if lower {
        index.saturating_sub(1)
    } else {
        (index + 1).min(EFFORTS.len() - 1)
    };
    EFFORTS[index]
}

#[test]
fn model_columns_align_when_wide_and_give_way_to_captions_when_narrow() {
    let picker = model_controls::ModelPicker {
        options: vec![
            ("opus".into(), Some("high".into())),
            ("claude-opus-5-5".into(), Some("medium".into())),
        ],
        notes: [("opus".to_owned(), "Opus 5.5".to_owned())].into(),
        ..Default::default()
    };
    let columns = ModelColumns::fitting(&picker, 76).unwrap();
    let row = |index: usize| {
        let (model, effort) = &picker.options[index];
        columns.row(model, effort.as_ref(), &picker)
    };
    assert_eq!(row(0), "opus             high    Opus 5.5");
    assert_eq!(row(1), "claude-opus-5-5  medium");
    assert!(ModelColumns::fitting(&picker, 36).is_none());
}
