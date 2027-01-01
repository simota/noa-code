use super::*;
use crate::tui::mentions::matching_emoji;

pub(super) static WORKING_INPUT: Mutex<Option<(Prompt, DraftLayout)>> = Mutex::new(None);

pub(super) struct WorkingInput<'a> {
    pub(super) selection: Arc<Mutex<crate::tui::mouse::Selection>>,
    pub(super) response_line: Option<&'a ResponseLine>,
    pub(super) background_shell: Option<&'a BackgroundKey>,
    pub(super) directories: &'a DirectorySettings,
    pub(super) skills: &'a noa_code_tools::ContextFiles,
    pub(super) mcp: &'a crate::mcp::Connections,
    pub(super) workspace: EditorWorkspace<'a>,
    pub(super) teammates: Option<&'a background_tasks::Tasks>,
    pub(super) skill_commands: Vec<String>,
    pub(super) slash_commands: bool,
    pub(super) advisor_enabled: bool,
    pub(super) session_color: Option<crossterm::style::Color>,
    pub(super) has_permission_controls: bool,
    pub(super) has_model_controls: bool,
    pub(super) fast_cooldown: Option<FastModeCooldown>,
    pub(super) transcript: Option<&'a Live>,
    pub(super) agents_shortcut: bool,
    pub(super) checklist: &'a crate::task_list::Board,
    pub(super) drawn_activity: std::cell::RefCell<Option<(String, u64)>>,
    pub(super) pending_inputs: &'a PendingInputs,
    pub(super) chat: ChatInput,
    pub(super) dismissed: Dismissed,
    pub(super) shortcut_notice: Option<String>,
    pub(super) recall_limited: bool,
    pub(super) submission_notice: Option<String>,
    pub(super) goal_seconds: Option<u64>,
    pub(super) verb: String,
    pub(super) tip: Option<String>,
    pub(super) repaint: bool,
}

#[derive(Default)]
pub(super) struct WorkingMatches {
    pub(super) entries: Vec<String>,
    pub(super) mentions: bool,
    pub(super) selected: bool,
    pub(super) mid_commands: Option<Commands>,
}

impl WorkingMatches {
    pub(super) fn suggestions(&self) -> Suggestions<'_> {
        self.mid_commands
            .as_ref()
            .map_or(Suggestions::Entries(&self.entries), Suggestions::Commands)
    }
}

pub(super) enum WorkingCommand {
    Exit,
    KillAgents,
    ToggleAgents,
    Background(String),
    Ask(String),
    Cancel,
    AddDirectory(String),
    Deferred(QueuedDraft),
    Queue { draft: QueuedDraft, send_now: bool },
    RecallQueued(Vec<QueuedDraft>),
    CyclePermissions,
    Permission(String),
    Tasks(String),
    ModelSetting(String),
    OpenThinking,
    SetThinking(bool),
    CloseThinking,
    OpenTranscript,
    EditDraft,
    Stash,
}

pub(super) fn thinking_hint(choice: Option<bool>) -> Option<&'static str> {
    choice.map(|on| {
        if on {
            "Thinking mode  [On]  Off · ↑/↓ select · Enter confirms · Esc cancels"
        } else {
            "Thinking mode   On  [Off] · ↑/↓ select · Enter confirms · Esc cancels"
        }
    })
}

impl Drop for WorkingInput<'_> {
    fn drop(&mut self) {
        let mut input = WORKING_INPUT.lock().expect("terminal input lock");
        input.take();
        let _ = execute!(io::stdout(), MoveToColumn(0), EndSynchronizedUpdate);
    }
}

impl WorkingInput<'_> {
    pub(super) fn find_matches(&mut self, editor: &Editor) -> WorkingMatches {
        if editor.has_images() || !editor.vim_typing() || self.dismissed.unchanged(editor) {
            return WorkingMatches::default();
        }
        if self.slash_commands {
            let commands =
                crate::tui::completion_commands(editor, &self.skill_commands, Some(self.mcp));
            if let Some(commands) = Commands::new(editor, &commands, self.advisor_enabled) {
                return WorkingMatches {
                    mid_commands: Some(commands),
                    ..Default::default()
                };
            }
            let entries = matching_commands(
                editor,
                PromptMode::Working,
                &[],
                Some(self.workspace.cwd),
                Some(self.directories),
                self.advisor_enabled,
            );
            if !entries.is_empty() {
                return WorkingMatches {
                    entries,
                    ..Default::default()
                };
            }
        }
        let entries = matching_emoji(editor, PromptMode::Working);
        if !entries.is_empty() {
            return WorkingMatches {
                mentions: true,
                entries,
                ..Default::default()
            };
        }
        let resources = if editor.text().contains(&'@') {
            self.mcp.resource_mentions()
        } else {
            Vec::new()
        };
        let (entries, _) = matching_mentions(
            editor,
            PromptMode::Working,
            Some(self.workspace),
            self.teammates,
            self.mcp.peers.as_deref(),
            &resources,
        );
        WorkingMatches {
            mentions: !entries.is_empty(),
            entries,
            ..Default::default()
        }
    }

    pub(super) fn autocomplete(
        &mut self,
        editor: &mut Editor,
        matches: &mut WorkingMatches,
        action: AutocompleteKey,
        fullscreen: bool,
    ) {
        use AutocompleteKey::*;
        if action == Dismiss {
            self.dismissed.remember(editor);
            *matches = WorkingMatches::default();
        } else if matches.mid_commands.is_some() {
            Commands::complete(&mut matches.mid_commands, editor, action, fullscreen);
        } else {
            match action {
                Accept => {
                    complete_command(editor, &mut matches.entries);
                    if matches.mentions || !editor.vim_typing() {
                        *matches = self.find_matches(editor);
                    }
                }
                Previous | Next => {
                    if action == Previous {
                        matches.entries.rotate_right(1);
                    } else {
                        matches.entries.rotate_left(1);
                    }
                    matches.selected = true;
                }
                Unbound | Dismiss => {}
            }
        }
    }

    pub(super) fn hint(&self, thinking: Option<bool>, matches: &WorkingMatches) -> Option<&str> {
        self.chat
            .chord
            .deadline
            .map(|_| WAITING_FOR_KEY)
            .or(thinking_hint(thinking))
            .or(self.shortcut_notice.as_deref())
            .or_else(|| {
                if matches.mentions || matches.mid_commands.is_some() {
                    return None;
                }
                self.background_shell
                    .filter(|key| key.active())
                    .map(|_| {
                        crate::tui::prompt_hints::background_key_hint(crate::tui::prompt_size().0)
                    })
                    .or_else(|| {
                        self.fast_cooldown.as_ref()?.until()?;
                        Some("↯ Standard speed until the fast rate limit resets · Enter queues")
                    })
            })
    }

    pub(super) fn suspend(&self) -> io::Result<()> {
        let mut input = WORKING_INPUT.lock().expect("terminal input lock");
        execute!(io::stdout(), BeginSynchronizedUpdate)?;
        input.take();
        Ok(())
    }

    pub(super) fn pause_for_work(&mut self) -> io::Result<bool> {
        let mut input = WORKING_INPUT.lock().expect("terminal input lock");
        let Some((prompt, _)) = input.as_mut() else {
            return Ok(false);
        };
        self.repaint = true;
        if prompt.fullscreen() {
            return Ok(true);
        }
        prompt.pause_inline()?;
        Ok(false)
    }

    pub(super) fn queue(
        &self,
        editor: &mut Editor,
        matches: &mut WorkingMatches,
        slash_commands: bool,
        send_now: bool,
    ) -> Option<WorkingCommand> {
        let draft = editor.take_queued();
        *matches = WorkingMatches::default();
        if slash_commands && !draft.has_images() && self.immediate_model_setting(&draft.text) {
            return Some(WorkingCommand::ModelSetting(draft.text));
        }
        (send_now || !draft.text.trim().is_empty())
            .then_some(WorkingCommand::Queue { draft, send_now })
    }

    pub(super) fn clean_submission(&mut self, editor: &mut Editor) -> bool {
        let cleanup = editor.clean_submission(self.slash_commands && !editor.has_images());
        if cleanup.ready() {
            self.submission_notice = cleanup.notice();
            true
        } else {
            self.shortcut_notice = cleanup.notice();
            false
        }
    }

    pub(super) fn immediate_model_setting(&self, text: &str) -> bool {
        self.has_model_controls
            && model_controls::Command::parse(text)
                .is_some_and(model_controls::Command::while_working)
    }
}
