use super::commands::HELP;
use super::composer::CONTEXT_FULL_RESTART_HINT;
use super::prompt_keys::PromptMode;
use super::text::clip_with_ellipsis;
use super::{keybindings, working};
use unicode_width::UnicodeWidthStr;

pub(super) fn prompt_hint(mode: PromptMode, width: usize) -> &'static str {
    let candidates: &[&str] = match mode {
        PromptMode::Working => &[
            "Working · /btw side question · Ctrl+C interrupt",
            "Working · Ctrl+C interrupt",
            "Working",
        ],
        PromptMode::Reply => &[
            "Enter reply  ·  Ctrl+C interrupt",
            "Enter reply · ^C interrupt",
            "Enter reply",
        ],
        PromptMode::Task => &[
            HELP,
            "Enter send  ·  Alt+Enter newline  ·  /help",
            "Enter send · /help commands",
            "Enter send · /help",
            "/help",
        ],
        PromptMode::TaskWithoutCommands => &[
            "Enter send · Alt+Enter newline · Ctrl+D exit",
            "Enter send · Ctrl+D exit",
            "Enter send",
        ],
        PromptMode::ContextFull => &[
            "Context full · /compact · /handoff · /help",
            "Context full · /compact · /handoff",
            "/compact",
        ],
        PromptMode::ContextFullWithoutCommands => &[CONTEXT_FULL_RESTART_HINT, "Context full"],
    };
    candidates
        .iter()
        .copied()
        .find(|hint| hint.width() <= width)
        .unwrap_or("")
}

pub(super) fn working_hint(verb: &str, detail: &str, seconds: u64, width: usize) -> String {
    let time = working::elapsed(seconds);
    for shortcuts in [
        " · /btw side question · Ctrl+C interrupt",
        " · Ctrl+C interrupt",
        "",
    ] {
        let hint = format!("{verb}{shortcuts} · {detail} · {time}");
        if hint.width() <= width {
            return hint;
        }
    }
    clip_with_ellipsis(&format!("{verb} · {time} · {detail}"), width)
}

pub(super) fn interrupt_hint(detail: &str, width: usize) -> String {
    clip_with_ellipsis(&format!("Ctrl+C interrupt · {detail}"), width)
}

#[test]
fn a_narrow_working_hint_keeps_the_interrupt_key_before_the_activity() {
    assert_eq!(
        interrupt_hint("Attempt 3 of 11 after an error", 39),
        "Ctrl+C interrupt · Attempt 3 of 11 aft…"
    );
}

pub(super) fn working_verb_hint(verb: &str, width: usize) -> String {
    let verb_width = verb.width();
    for suffix in [
        " · /btw side question · Ctrl+C interrupt",
        " · Ctrl+C interrupt",
    ] {
        if verb_width + suffix.width() <= width {
            return format!("{verb}{suffix}");
        }
    }
    clip_with_ellipsis(verb, width)
}

pub(super) type Shortcut = (String, String);

pub(super) fn prompt_shortcuts(
    chat: &keybindings::ChatInput,
    working: bool,
    slash_commands: bool,
) -> Vec<String> {
    shortcut_groups(chat, working, slash_commands)
        .iter()
        .map(|group| {
            group
                .iter()
                .map(|(key, action)| format!("{key} {action}"))
                .collect::<Vec<_>>()
                .join(" · ")
        })
        .collect()
}

pub(super) fn shortcut_groups(
    chat: &keybindings::ChatInput,
    working: bool,
    slash_commands: bool,
) -> Vec<Vec<Shortcut>> {
    use keybindings::ChatKey;
    let fixed = |shortcuts: &[(&str, &str)]| {
        shortcuts
            .iter()
            .map(|(key, action)| ((*key).to_owned(), (*action).to_owned()))
            .collect::<Vec<_>>()
    };
    let configured = |actions: &[(ChatKey, &str)]| {
        actions
            .iter()
            .filter_map(|(action, label)| {
                chat.chat_hint(action.clone())
                    .map(|key| (key, (*label).to_owned()))
            })
            .collect::<Vec<_>>()
    };
    let mut input: Vec<_> = chat
        .edit_hint()
        .unwrap_or_else(|| "Enter send · Ctrl+J newline".to_owned())
        .split(" · ")
        .filter_map(|hint| hint.rsplit_once(' '))
        .map(|(key, action)| {
            let action = if working && action == "send" {
                "queue"
            } else {
                action
            };
            (key.to_owned(), action.to_owned())
        })
        .collect();
    if let Some(key) = chat.completion_hint() {
        input.push((key, "complete".to_owned()));
    }
    let mut groups = vec![
        input,
        configured(&[
            (ChatKey::ExternalEditor, "external editor"),
            (ChatKey::Stash, "stash draft"),
            (ChatKey::Undo, "undo"),
        ]),
        configured(&[
            (ChatKey::HistorySearch, "search history"),
            (ChatKey::PasteImage, "paste image"),
        ]),
        fixed(&[
            ("Ctrl+O", "transcript"),
            ("Ctrl+T", "tasks"),
            ("Shift+Tab", "permissions"),
        ]),
        if working {
            fixed(&[("Ctrl+C", "interrupt"), ("↑", "recall queued input")])
        } else {
            fixed(&[
                ("Ctrl+C", "clear draft"),
                ("Ctrl+D", "twice to exit"),
                ("↑↓", "history"),
            ])
        },
    ];
    if slash_commands {
        groups.push(fixed(&[
            ("!", "shell"),
            ("/", "commands"),
            ("@", "files"),
            ("/keybindings", "customize"),
        ]));
    }
    groups.retain(|group| !group.is_empty());
    groups
}

pub(super) fn background_key_hint(columns: u16) -> &'static str {
    const FULL: &str = "Ctrl+B run in background · Ctrl+C interrupt";
    if FULL.width() < usize::from(columns) {
        FULL
    } else {
        "Ctrl+C interrupt · Ctrl+B background"
    }
}
