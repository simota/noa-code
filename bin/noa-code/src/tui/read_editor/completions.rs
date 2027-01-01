use crate::background_tasks;
use crate::settings::DirectorySettings;
use crate::tui::command_menu::{completion_commands, matching_commands};
use crate::tui::editor::Editor;
use crate::tui::mentions::{EditorWorkspace, matching_emoji, matching_mentions};
use crate::tui::prompt_keys::{PromptMode, complete_command};
use crate::tui::status::StatusLine;
use crate::tui::{completion, keybindings};

pub(super) struct MatchSources<'a, 's> {
    pub(super) mode: PromptMode,
    pub(super) skill_commands: &'a [String],
    pub(super) mcp: Option<&'a crate::mcp::Connections>,
    pub(super) advisor_enabled: bool,
    pub(super) background: Option<(&'a background_tasks::Tasks, &'a DirectorySettings)>,
    pub(super) workspace: Option<EditorWorkspace<'a>>,
    pub(super) status: Option<&'a StatusLine<'s>>,
}

impl MatchSources<'_, '_> {
    fn find(
        &self,
        editor: &Editor,
        dismissed: &mut completion::Dismissed,
    ) -> (Vec<String>, usize, Option<completion::Commands>) {
        if editor.has_images() || !editor.vim_typing() || dismissed.unchanged(editor) {
            return (Vec::new(), 0, None);
        }
        let extra_commands = completion_commands(editor, self.skill_commands, self.mcp);
        if matches!(self.mode, PromptMode::Task | PromptMode::ContextFull)
            && let Some(mid) =
                completion::Commands::new(editor, &extra_commands, self.advisor_enabled)
        {
            return (Vec::new(), 0, Some(mid));
        }
        let directories = self.background.map(|(_, directories)| directories);
        let commands = matching_commands(
            editor,
            self.mode,
            &extra_commands,
            self.workspace.map(|work| work.cwd),
            directories,
            self.advisor_enabled,
        );
        if !commands.is_empty() {
            return (commands, 0, None);
        }
        let emoji = matching_emoji(editor, self.mode);
        if !emoji.is_empty() {
            let count = emoji.len();
            return (emoji, count, None);
        }
        let teammates = self
            .background
            .filter(|_| self.status.is_some_and(|status| status.teammate.is_none()))
            .map(|(tasks, _)| tasks);
        let resources = self
            .mcp
            .filter(|_| editor.text().contains(&'@'))
            .map_or_else(Vec::new, crate::mcp::Connections::resource_mentions);
        let peers = self
            .mcp
            .filter(|_| self.status.is_some_and(|status| status.teammate.is_none()))
            .and_then(|mcp| mcp.peers.as_deref());
        let (mentions, local_count) = matching_mentions(
            editor,
            self.mode,
            self.workspace,
            teammates,
            peers,
            &resources,
        );
        (mentions, local_count, None)
    }
}

pub(super) struct Completions {
    pub(super) matches: Vec<String>,
    pub(super) local_count: usize,
    pub(super) mid_commands: Option<completion::Commands>,
    pub(super) selected: Option<usize>,
    pub(super) dismissed: completion::Dismissed,
}

impl Completions {
    pub(super) fn new(editor: &Editor, sources: &MatchSources<'_, '_>) -> Self {
        let mut dismissed = completion::Dismissed::default();
        let (matches, local_count, mid_commands) = sources.find(editor, &mut dismissed);
        Self {
            matches,
            local_count,
            mid_commands,
            selected: None,
            dismissed,
        }
    }

    pub(super) fn accepts_mention(&self) -> bool {
        self.local_count > 0
            || self.selected.is_some_and(|index| {
                self.matches[index]
                    .rsplit(char::is_whitespace)
                    .find(|word| !word.is_empty())
                    .is_some_and(|word| word.starts_with('@'))
            })
    }

    pub(super) fn refresh(&mut self, editor: &Editor, sources: &MatchSources<'_, '_>) {
        (self.matches, self.local_count, self.mid_commands) =
            sources.find(editor, &mut self.dismissed);
        self.selected = None;
    }

    pub(super) fn autocomplete(
        &mut self,
        action: keybindings::AutocompleteKey,
        editor: &mut Editor,
        command_menu: bool,
        fullscreen: bool,
        sources: &MatchSources<'_, '_>,
    ) {
        use keybindings::AutocompleteKey::*;
        if action == Dismiss {
            self.dismissed.remember(editor);
            self.matches.clear();
            self.local_count = 0;
            self.mid_commands = None;
            self.selected = None;
        } else if self.mid_commands.is_some() {
            completion::Commands::complete(&mut self.mid_commands, editor, action, fullscreen);
        } else {
            let index = self.selected.unwrap_or(0);
            match action {
                Previous => {
                    self.selected = Some(index.checked_sub(1).unwrap_or(self.matches.len() - 1));
                }
                Next => self.selected = Some((index + 1) % self.matches.len()),
                Accept if command_menu => {
                    let index = if self.matches[index]
                        .chars()
                        .eq(editor.text().iter().copied())
                    {
                        (index + 1) % self.matches.len()
                    } else {
                        index
                    };
                    editor.replace_text(&self.matches[index]);
                    self.selected = Some(index);
                    if !editor.vim_typing() {
                        self.refresh(editor, sources);
                    }
                }
                Accept if self.local_count > 0 => {
                    editor.replace_text(&self.matches[index]);
                    self.refresh(editor, sources);
                }
                Accept => {
                    self.matches.rotate_left(index);
                    complete_command(editor, &mut self.matches);
                    self.selected = None;
                    if !editor.vim_typing()
                        || editor.text().first() == Some(&'!') && editor.text().last() == Some(&'/')
                    {
                        self.refresh(editor, sources);
                    }
                }
                Unbound | Dismiss => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enter_accepts_a_chosen_resource_mention_without_any_local_match() {
        let mut completions = Completions {
            matches: vec!["Read @docs:guide".into(), "/status".into()],
            local_count: 0,
            mid_commands: None,
            selected: None,
            dismissed: completion::Dismissed::default(),
        };
        assert!(!completions.accepts_mention());
        completions.selected = Some(0);
        assert!(completions.accepts_mention());
        completions.selected = Some(1);
        assert!(!completions.accepts_mention());
        completions.local_count = 1;
        assert!(completions.accepts_mention());
    }
}
