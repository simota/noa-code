use super::editor::{DraftLayout, Editor};
use super::input_mode::{InputMode, prompt_output};
use super::prompt_hints::prompt_shortcuts;
use super::prompt_keys::PromptMode;
use super::status::StatusLine;
use super::working::ResponseLine;
use super::{
    approval_choices, completion, copy, diff_panel, file_preview, keybindings, mod_band, mouse,
    screen_reader, theme, transcript, working,
};
use crate::settings::WheelPreferences;
use crossterm::cursor::{MoveToColumn, MoveUp, RestorePosition};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::style::{Color, ResetColor};
use crossterm::terminal::{self, Clear, ClearType};
use crossterm::{execute, queue};
use std::io::{self, IsTerminal, Write};
use std::sync::{Arc, Mutex};
use unicode_width::UnicodeWidthChar;

mod frame;
mod output;
mod pointer;
mod scrolling;

pub(super) struct ShortcutHelp {
    pub(super) rows: Vec<String>,
    pub(super) draft: Vec<char>,
}

pub(super) struct Prompt {
    pub(super) _mode: InputMode,
    pub(super) out: Box<dyn Write + Send>,
    pub(super) drawn: bool,
    inline_top: Option<u16>,
    inline_paused: bool,
    output_rows: Vec<Vec<u8>>,
    output_overlay: Vec<u8>,
    panel: frame::Panel,
    pub(super) pointer_event: bool,
    pub(super) redraw_requested: bool,
    pub(super) response_line: Option<ResponseLine>,
    pub(super) display: Option<PromptDisplay>,
    pub(super) alternate_screen: Option<copy::Screen>,
    pub(super) mouse: Option<mouse::Capture>,
    pub(super) wheel: WheelPreferences,
    pub(super) selection: Arc<Mutex<mouse::Selection>>,
    pub(super) draft_region: DraftRegion,
    pub(super) completion: Option<completion::Line>,
    pub(super) completion_menu: Option<(u16, completion::CommandMenu)>,
    pub(super) completion_pointer: Option<(u16, u16)>,
    pub(super) message_hover: transcript::MessageHover,
    pub(super) jump_to_bottom: Option<(u16, usize)>,
    pub(super) previous_prompt: Option<(usize, transcript::RowPosition)>,
    pub(super) disclosures: Vec<(u16, transcript::Disclosure, transcript::RowPosition)>,
    pub(super) links: file_preview::LinkMouse,
    pub(super) focus_offset: usize,
    pub(super) output_height: usize,
    pub(super) diff_region: Option<(u16, u16, u16)>,
    pub(super) edit_hint: Option<String>,
    pub(super) bottom_hint: Option<String>,
    pub(super) completion_hint: Option<String>,
    pub(super) menu_keys: completion::MenuKeys,
    pub(super) suggested_prompt: Option<String>,
    pub(super) shortcut_help: Option<ShortcutHelp>,
    pub(super) session_color: Option<Color>,
    pub(super) theme_revision: Option<u64>,
    pub(super) approval: Option<Box<approval_choices::Buttons>>,
    pub(super) checklist: Option<crate::task_list::Board>,
    pub(super) mods: Option<Arc<crate::mods::Mods>>,
    pub(super) mod_images: mod_band::Images,
    pub(super) pictures: mod_band::Pictures,
    pub(super) size: (u16, u16),
    pub(super) before_cursor: Vec<usize>,
    pub(super) cursor_column: usize,
}

#[derive(Default)]
pub(super) struct DraftRegion {
    pub(super) top: u16,
    pub(super) prefix: u16,
    pub(super) first: usize,
    pub(super) len: usize,
}

#[derive(Clone)]
pub(super) enum PromptDisplay {
    Focus(transcript::FocusContent, Option<String>, bool),
    Fullscreen {
        transcript: Option<transcript::Live>,
        verbose: bool,
        scroll: Arc<Mutex<transcript::FullscreenScroll>>,
        auto_scroll: bool,
        copy_on_select: bool,
        notice: Option<String>,
        diff_panel: diff_panel::Shared,
    },
}

impl Prompt {
    pub(super) fn fullscreen(&self) -> bool {
        self.display.is_some()
    }

    pub(super) fn enter() -> io::Result<Self> {
        Self::enter_with_output(false)
    }

    pub(super) fn enter_with_output(stderr: bool) -> io::Result<Self> {
        Ok(Self {
            _mode: InputMode::enter_draft(stderr)?,
            out: prompt_output(stderr),
            drawn: false,
            inline_top: None,
            inline_paused: false,
            output_rows: Vec::new(),
            output_overlay: Vec::new(),
            panel: Default::default(),
            pointer_event: false,
            redraw_requested: false,
            response_line: None,
            display: None,
            alternate_screen: None,
            mouse: None,
            wheel: WheelPreferences::default(),
            selection: Default::default(),
            draft_region: Default::default(),
            completion: None,
            completion_menu: None,
            completion_pointer: None,
            message_hover: Default::default(),
            jump_to_bottom: None,
            previous_prompt: None,
            disclosures: Vec::new(),
            links: Default::default(),
            focus_offset: 0,
            output_height: 0,
            diff_region: None,
            edit_hint: None,
            bottom_hint: None,
            completion_hint: Some("Tab".into()),
            menu_keys: Default::default(),
            suggested_prompt: None,
            shortcut_help: None,
            session_color: None,
            theme_revision: None,
            approval: None,
            checklist: None,
            mods: None,
            mod_images: mod_band::Images::default(),
            pictures: mod_band::Pictures::from_environment(),
            size: (0, 0),
            before_cursor: Vec::new(),
            cursor_column: 0,
        })
    }

    pub(super) fn enable_approval(
        &mut self,
        options: approval_choices::PromptOptions,
        stderr: bool,
    ) -> io::Result<()> {
        self.approval = Some(Box::new(approval_choices::Buttons::prompt(options)));
        let terminal = if stderr {
            io::stderr().is_terminal()
        } else {
            io::stdout().is_terminal()
        };
        if terminal && !screen_reader::enabled() && mouse::Capture::clicks_allowed() {
            self.mouse = mouse::Capture::start(&mut self.out, stderr, &self.wheel)?;
        }
        Ok(())
    }

    pub(super) fn approval_input(
        &mut self,
        event: &Event,
        editor: &mut Editor,
    ) -> approval_choices::Input {
        self.approval
            .as_mut()
            .map_or(approval_choices::Input::Pass, |buttons| {
                buttons.input(event, editor, self.mouse.as_ref())
            })
    }

    pub(super) fn shortcut_help_input(
        &mut self,
        event: &Event,
        editor: &Editor,
        chat: &mut keybindings::ChatInput,
        (working, slash_commands): (bool, bool),
        notice: &mut Option<String>,
    ) -> bool {
        use keybindings::ChatKey;
        let Event::Key(key) = event else {
            if matches!(event, Event::Paste(_)) && self.shortcut_help.take().is_some() {
                chat.chord.cancel();
            }
            return false;
        };
        if key.kind == KeyEventKind::Release {
            return false;
        }
        let help_trigger = key.code == KeyCode::Char('?')
            && key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
            && (editor.vim_normal() || editor.vim_typing() && editor.text().is_empty());
        if self.shortcut_help.is_some() {
            let (action, error) = chat.try_accept_in(*key, keybindings::KeyContext::Help);
            if let Some(error) = error {
                *notice = Some(error);
                return true;
            }
            match action {
                ChatKey::DismissHelp => {
                    self.shortcut_help = None;
                    *notice = None;
                    return true;
                }
                ChatKey::Waiting | ChatKey::Canceled => {
                    *notice = None;
                    return true;
                }
                _ => {}
            }
            if help_trigger {
                self.shortcut_help = None;
                *notice = None;
                return true;
            }
            if matches!(
                key.code,
                KeyCode::Backspace | KeyCode::Delete | KeyCode::Enter
            ) || editor.vim_typing()
                && matches!(key.code, KeyCode::Char(_))
                && key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
            {
                self.shortcut_help = None;
            }
        } else if help_trigger && key.kind == KeyEventKind::Press && chat.chord.deadline.is_none() {
            *notice = chat.refresh_notice();
            let mut rows = prompt_shortcuts(chat, working, slash_commands);
            rows.insert(
                0,
                format!(
                    "Prompt shortcuts · ? or {} closes",
                    chat.help_dismiss_hint()
                ),
            );
            self.shortcut_help = Some(ShortcutHelp {
                rows,
                draft: editor.text().to_vec(),
            });
            return true;
        }
        false
    }

    pub(super) fn draw(
        &mut self,
        editor: &Editor,
        mode: PromptMode,
        status: Option<&StatusLine<'_>>,
        matches: &[String],
    ) -> io::Result<DraftLayout> {
        self.draw_with_hint(
            editor,
            mode,
            status,
            completion::Suggestions::Entries(matches),
            None,
        )
    }

    pub(super) fn draw_with_hint(
        &mut self,
        editor: &Editor,
        mode: PromptMode,
        status: Option<&StatusLine<'_>>,
        suggestions: completion::Suggestions<'_>,
        override_hint: Option<&str>,
    ) -> io::Result<DraftLayout> {
        self.draw_frame(
            editor,
            mode,
            (
                status,
                status.and_then(|status| status.command.as_ref()),
                None,
            ),
            suggestions,
            override_hint,
        )
    }

    pub(super) fn draw_working(
        &mut self,
        editor: &Editor,
        footer: &working::WorkingFooter<'_>,
        suggestions: completion::Suggestions<'_>,
        hint: Option<&str>,
    ) -> io::Result<DraftLayout> {
        let hint = editor.exit_confirmation.hint().or(hint);
        self.draw_frame(
            editor,
            PromptMode::Working,
            (None, footer.command.as_ref(), Some(footer)),
            suggestions,
            hint,
        )
    }

    pub(super) fn theme_changed(&self) -> bool {
        self.theme_revision != theme::revision()
    }

    fn clear(&mut self, size: (u16, u16)) -> io::Result<()> {
        if self.drawn {
            if size != self.size {
                let width = usize::from(size.0.max(1));
                let rows = self
                    .before_cursor
                    .iter()
                    .map(|cells| cells.div_ceil(width).max(1))
                    .sum::<usize>()
                    + self.cursor_column / width;
                if rows > 0 {
                    queue!(self.out, MoveUp(u16::try_from(rows).unwrap_or(u16::MAX)))?;
                }
                queue!(self.out, MoveToColumn(0))?;
            } else {
                queue!(self.out, RestorePosition)?;
            }
            queue!(self.out, Clear(ClearType::FromCursorDown))?;
            self.drawn = false;
        }
        Ok(())
    }
}

impl Drop for Prompt {
    fn drop(&mut self) {
        self.mouse.take();
        if self.alternate_screen.is_none() {
            let _ = self.clear(terminal::size().unwrap_or(self.size));
        }
        let _ = execute!(self.out, ResetColor);
    }
}

pub(super) struct DraftFrame {
    pub(super) start: usize,
    pub(super) lines: Vec<String>,
    pub(super) cursor_row: usize,
    pub(super) cursor_column: usize,
}

impl DraftFrame {
    pub(super) fn new(editor: &Editor, layout: &DraftLayout, max_rows: usize) -> Self {
        let start = layout
            .cursor_row
            .saturating_sub(max_rows / 2)
            .min(layout.rows.len().saturating_sub(max_rows));
        let lines = layout
            .rows
            .iter()
            .skip(start)
            .take(max_rows)
            .map(|row| {
                editor.text()[row.clone()]
                    .iter()
                    .map(|&ch| {
                        if ch.width().unwrap_or(0) > layout.width {
                            '·'
                        } else {
                            ch
                        }
                    })
                    .collect()
            })
            .collect();
        Self {
            start,
            lines,
            cursor_row: layout.cursor_row - start,
            cursor_column: layout.cursor_column,
        }
    }
}
