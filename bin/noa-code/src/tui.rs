use crossterm::cursor::Hide;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::style::Color;
use crossterm::terminal::{
    self, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate, EnterAlternateScreen,
};
use crossterm::{execute, queue};
use unicode_width::UnicodeWidthStr;

use crate::runtime::active_interrupt;
use crate::settings::{EFFORTS, WheelPreferences};

pub(crate) mod agent_view;
#[cfg(any(target_os = "macos", test))]
mod apple_terminal;
pub(crate) mod approval_choices;
pub(crate) mod attachment;
mod completion;
pub mod copy;
mod diff_panel;
mod editor;
mod emoji;
mod exit_confirmation;
pub(crate) mod export;
pub(crate) mod failure;
pub(crate) mod file_preview;
mod frame;
mod history_search;
pub(crate) mod hook_browser;
pub(crate) mod issue_links;
pub(crate) mod keybindings;
pub(crate) mod memory;
pub(crate) mod mod_band;
mod mouse;
pub(crate) mod notification_channel;
pub(crate) mod permission_notifications;
pub(crate) mod permission_panel;
pub(crate) mod plain;
pub(crate) mod prompt_cleanup;
pub(crate) mod questionnaire;
pub(crate) mod render;
pub(crate) mod screen_reader;
mod scrollbar;
pub(crate) mod side_question_panel;
pub(crate) mod spellcheck;
mod status;
mod status_command;
mod surface;
mod syntax;
pub(crate) use status_command::{
    Live as WorkingStatus, Metadata as StatusMetadata, StatusCommand, Worktree as StatusWorktree,
};
pub(crate) mod terminal_events;
pub(crate) mod terminal_options;
pub(crate) use terminal_events::SessionFocus;
mod background_task_menu;
mod command_help;
mod command_menu;
pub(crate) mod command_output;
mod command_result;
mod commands;
mod composer;
mod confirm;
mod dialog;
mod diff_output;
mod directories;
pub(crate) mod footer_links;
mod input_mode;
mod mentions;
mod menu;
mod model_setting;
mod pending_inputs;
mod plan_review;
mod plugin_list;
mod prompt;
mod prompt_hints;
mod prompt_keys;
mod prose;
mod read_editor;
mod report_panel;
mod report_text;
mod session_color;
mod session_picker;
mod task;
#[cfg(any(target_os = "macos", test))]
mod terminal_command;
pub(crate) mod terminal_setup;
#[cfg(test)]
mod tests;
mod text;
pub(crate) mod theme;
mod thinking;
pub(crate) mod transcript;
mod working;
pub(crate) use background_task_menu::{
    BackgroundTaskChoice, SubagentQuestions, choose_background_task,
};
pub(crate) use command_help::command_help;
use command_menu::{command_description, command_names, completion_commands, matching_commands};
use commands::{COMMANDS, SDK_BUILTIN_COMMANDS};
pub(crate) use commands::{
    add_dir_command, agents_notice, branch_command, cd_command, clear_command, color_command,
    compact_command, context_command, copy_command, leaves_closed_conversation, rewind_command,
    side_question, split_command,
};
pub(crate) use commands::{
    builtin_command, chat_command_available, clear_invocation, reload_plugins_command,
    reload_skills_command, sdk_builtin_command, sdk_builtin_commands, skill_command, skills_report,
};
use composer::SessionSummary;
pub(crate) use composer::{CONTEXT_FULL_HINT, CONTEXT_FULL_RESTART_HINT, Composer, Input};
pub(crate) use confirm::{
    confirm_background, confirm_code_mode, confirm_development_channels, confirm_workspace,
};
pub(crate) use dialog::read_dialog;
pub(crate) use dialog::{
    DialogReply, confirm_peer_delivery, read_approval, read_dialog_event, read_directory,
    read_mcp_authorization, read_terminal_approval, read_terminal_line, read_terminal_reply,
    read_terminal_reply_with_escape, read_timed_approval,
};
use dialog::{cancels_dialog, read_dialog_line, read_plain_reply, read_prefilled_reply};
pub(crate) use diff_output::show_diff;
pub(crate) use diff_output::{show_approval_request, show_edit_diff};
pub(crate) use directories::{
    ADD_DIR_HEADLESS, add_directory, directory_argument, show_file_notices,
};
use editor::{DraftLayout, Editor, VimKey};
pub(crate) use editor::{QueuedDraft, RECALL_LIMIT_NOTICE, RecallLimit, StashRecord};
pub(crate) use input_mode::{InputMode, open_in_editor, prompt_size};
#[cfg(test)]
pub(crate) use mentions::draft_with_ide_mentions;
use mentions::{EditorWorkspace, matching_mentions, mention_query};
pub(crate) use menu::select_menu_item;
pub(crate) use menu::{
    MENU_DETAIL, select_menu_item_at, select_menu_item_with_details, select_searchable_menu_item,
    select_settings_item, selected_text,
};
use menu::{MenuAction, MenuBindings, read_menu_on, select_theme};
pub(crate) use model_setting::SettingChoice;
use model_setting::read_model_setting;
pub(crate) use model_setting::select_model_setting;
pub(crate) use pending_inputs::{
    BackgroundRequest, CANNOT_OPEN_AGENTS_WITH_QUEUED_INPUT, PendingInputs, RecallRecorder,
};
pub(crate) use plan_review::{PlanChoice, review_plan};
pub(crate) use plugin_list::{
    DisabledPluginGroup, PluginShortcut, PluginTabControls, TabDirection, select_plugin_tab,
};
use prompt::{Prompt, PromptDisplay};
use prompt_hints::shortcut_groups;
use prompt_keys::{
    Action, PromptMode, chat_edit_event, checklist_key, complete_command, cycle_permission_key,
    edit_key, edit_reply_key, thinking_key,
};
use read_editor::tick_footer;
pub(crate) use report_panel::ReportPanel;
pub(crate) use report_panel::activity_panel;
pub(crate) use report_text::{eprint_wrapped, print_report};
pub(crate) use session_color::{apply_color, choose_color, color_report};
pub(crate) use session_picker::{
    SessionPickerAction, SessionPickerScope, copy_resume_command, read_session_picker_name,
    select_session_picker_item,
};
pub(crate) use task::{FORKED_SKILL_RESULT, REVIEW_MARKER, Task, visible_task};
pub(crate) use task::{SkillShellFailure, expanded_skill_names};
#[cfg(any(target_os = "macos", test))]
use terminal_command::terminal_command_output;
use terminal_events as event;
pub(crate) use text::{OPEN_PROGRAM, colors_enabled, in_tmux, one_line, typed_no, typed_yes};
pub(crate) use text::{
    available, clip_with_ellipsis, label, location, result_location, safe_line, safe_text,
};
use text::{clip, label_in_color, styled_label};
pub(crate) use text::{strip_terminal_escapes, write_message_text};
pub(crate) use thinking::select_fast_mode;
pub(crate) use thinking::{select_thinking, thinking_result};
pub(crate) use working::{
    IdlePrompt, wait_for_dialog, wait_for_idle_dialog, with_async_dialog, with_idle_notification,
};
pub(crate) use working::{
    ResponseLine, begin_activity, elapsed, end_activity, set_activity, take_dialog_shown,
    while_working, while_working_with_side, with_dialog,
};
pub(crate) use working::{dialog_requested, try_idle_input};
