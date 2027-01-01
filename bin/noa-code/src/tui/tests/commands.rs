use crate::tui::command_help::command_help;
use crate::tui::commands::{COMMANDS, clear_command};
use crate::tui::render;
use crate::tui::task::Task;
use noa_code_tools::SkillContent;
use unicode_width::UnicodeWidthStr;

#[test]
fn onboarding_insights_and_powerup_expand_into_prompts_and_are_listed() {
    for (command, name, needle) in [
        (
            "/team-onboarding backend hires",
            "team-onboarding",
            "onboarding guide",
        ),
        ("/insights last week", "insights", "usage-data/report.html"),
        ("/powerup", "powerup", "lessons"),
    ] {
        assert!(COMMANDS.contains(&command.split(' ').next().unwrap()));
        let mut task = Task::from_user(command.into());
        assert_eq!(
            task.builtin_prompt_command().map(|found| found.0),
            Some(name)
        );
        task.expand_builtin_prompt(&crate::settings::Settings::default(), None)
            .unwrap();
        let [skill] = task.skills.as_slice() else {
            panic!("expected one expanded prompt for {command}");
        };
        let SkillContent::Inline { body, .. } = &skill.content else {
            panic!("expected an inline prompt for {command}");
        };
        assert!(body.contains(needle), "{command}: {body}");
        assert!(command_help(name, false).starts_with(&format!("/{name}")));
    }
}

#[test]
fn help_wraps_whole_commands_under_their_group() {
    let help = command_help("", true);
    let commands: Vec<&str> = help
        .split_whitespace()
        .filter(|word| word.starts_with('/'))
        .collect();
    for width in [40, 60, 79] {
        let rows = render::paragraph(&help, width);
        assert!(rows.iter().all(|row| row.width() <= width), "{width}");
        let words: Vec<&str> = rows
            .iter()
            .flat_map(|row| row.split_whitespace())
            .filter(|word| word.starts_with('/'))
            .collect();
        assert_eq!(words, commands, "{width}");
        let agents = rows
            .iter()
            .position(|row| row.starts_with("Agents"))
            .unwrap();
        assert!(
            rows[agents + 1].starts_with("          ") && !rows[agents + 1][10..].starts_with(' '),
            "{width}: {:?}",
            &rows[agents..agents + 2]
        );
    }
}

#[test]
fn command_help_preserves_shortcuts_omitted_from_compact_hints() {
    let help = command_help("", true);
    for shortcut in ["Ctrl+J newline", "↑↓ history", "Ctrl+C", "Ctrl+D"] {
        assert!(help.contains(shortcut), "missing shortcut: {shortcut}");
    }
    for command in [
        "/skills",
        "/skill -",
        "/sessions",
        "/resume",
        "/save",
        "/export",
        "/diff",
        "/review",
        "/security-review",
        "/handoff",
        "/exit",
    ] {
        assert!(help.contains(command), "missing command: {command}");
    }
}

#[test]
fn command_details_show_arguments_and_recover_from_an_unknown_topic() {
    assert_eq!(command_help("save", true), command_help("/save", true));
    assert!(command_help("save", true).contains("/save <path>"));
    assert!(command_help("skill -", true).contains("Clear the selection"));
    assert!(command_help("keys", true).contains("empty draft"));
    assert!(command_help("missing", true).contains("/help to list commands"));
}

#[test]
fn clear_commands_accept_an_optional_name_and_match_the_full_command() {
    assert_eq!(clear_command("/clear"), Some(""));
    assert_eq!(clear_command("/reset Previous work"), Some("Previous work"));
    assert_eq!(
        clear_command("  /new\tPrevious work  "),
        Some("Previous work")
    );
    assert_eq!(clear_command("/clear-all"), None);
    assert_eq!(clear_command("Show /clear"), None);
}

#[test]
fn every_builtin_command_has_its_own_help() {
    let unknown = command_help("no-such-command", true);
    let unknown = unknown.replace("no-such-command", "");
    for name in COMMANDS {
        let help = command_help(name, true);
        assert_ne!(help.replace(&name[1..], ""), unknown, "{name}");
        assert!(!help.trim().is_empty(), "{name}");
    }
}

#[test]
fn aliases_are_known_commands_but_stay_out_of_the_command_list() {
    use crate::tui::command_menu::command_names;
    use crate::tui::commands::UNLISTED_COMMANDS;

    for alias in UNLISTED_COMMANDS {
        assert!(COMMANDS.contains(alias), "{alias}");
        assert!(
            !command_names(&[], true).any(|name| name == *alias),
            "{alias}"
        );
    }
}

#[test]
fn the_commands_that_leave_a_closed_conversation_include_their_aliases() {
    use crate::tui::commands::leaves_closed_conversation;

    for command in ["/clear", "/new", "/reset", "/resume", "/continue"] {
        assert!(leaves_closed_conversation(command), "{command}");
    }
    for command in ["/status", "/newer", "hello"] {
        assert!(!leaves_closed_conversation(command), "{command}");
    }
}
