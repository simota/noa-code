use crate::tui::command_help;
use crate::tui::commands::{COMMAND_GROUPS, COMMANDS};
use crate::tui::keybindings::{ChatInput, SelectKey};
use crate::tui::transcript::help::Browser;
use crate::tui::transcript::view::Action;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn browser(workspace: &std::path::Path) -> Browser {
    let skills = noa_code_tools::ContextFiles::new(workspace, &[], "skills");
    Browser::new(&skills, &crate::mcp::Connections::default(), true)
}

fn commands_tab(browser: &mut Browser) {
    browser.apply(&Action::HelpTab(crate::tui::keybindings::TabKey::Next));
}

fn type_filter(browser: &mut Browser, text: &str) {
    for character in text.chars() {
        let action = browser
            .filter_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE))
            .expect("typing edits the filter");
        browser.apply(&action);
    }
}

fn screen(browser: &mut Browser, width: usize, height: usize) -> Vec<String> {
    let mut out = Vec::new();
    browser
        .draw(&mut out, width, height, &ChatInput::with_config(None), None)
        .unwrap();
    let text = String::from_utf8(out).unwrap();
    let mut rows = vec![String::new()];
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character != '\u{1b}' {
            rows.last_mut().unwrap().push(character);
            continue;
        }
        if characters.next() != Some('[') {
            continue;
        }
        for code in characters.by_ref() {
            if code.is_ascii_alphabetic() || code == '~' {
                if code == 'H' {
                    rows.push(String::new());
                }
                break;
            }
        }
    }
    rows
}

#[test]
fn command_groups_match_the_command_overview_and_known_commands() {
    let overview = command_help("", true);
    for (group, names) in COMMAND_GROUPS {
        let line = overview
            .lines()
            .find(|line| line.starts_with(group))
            .unwrap_or_else(|| panic!("{group} is missing from the overview"));
        for name in *names {
            assert!(COMMANDS.contains(name), "{name} is not a command");
            assert!(
                line.split_whitespace().any(|word| word == *name),
                "{name} is missing from the {group} overview line"
            );
        }
    }
}

#[test]
fn every_builtin_command_has_its_own_description_in_the_browser() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let mut browser = browser(workspace.path());
    commands_tab(&mut browser);
    let text = screen(&mut browser, 200, 400).join("");
    for name in ["/status", "/model", "/save", "/sandbox", "/workflows"] {
        assert!(text.contains(name), "{name}: {text}");
    }
    assert!(!text.contains("Unknown help topic"), "{text}");
    assert!(!text.contains("Use /help to list commands"), "{text}");
    assert!(text.contains("Show and change how Bash commands use the sandbox"));
}

#[test]
fn commands_are_grouped_by_purpose_before_the_remaining_ones() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let mut browser = browser(workspace.path());
    commands_tab(&mut browser);
    let text = screen(&mut browser, 100, 200).join("");
    let inspect = text.find("Inspect").unwrap();
    let status = text.find("/status").unwrap();
    let model = text.find("Model").unwrap();
    let more = text.find("More").unwrap();
    let powerup = text.find("/powerup").unwrap();
    assert!(inspect < status && status < model && model < more && more < powerup);
    assert!(text.contains("Type to filter commands"));
}

#[test]
fn filtering_ranks_name_matches_first_and_reports_no_matches() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let mut browser = browser(workspace.path());
    commands_tab(&mut browser);
    type_filter(&mut browser, "sav");
    let text = screen(&mut browser, 100, 30).join("");
    let save = text.find("› /save").expect(&text);
    assert!(text[..save].contains("Filter: sav ·"), "{text}");
    assert!(text.contains("Usage: /save <path>"), "{text}");
    assert!(text.contains("Esc clears filter"), "{text}");
    type_filter(&mut browser, "zzz");
    let text = screen(&mut browser, 100, 30).join("");
    assert!(text.contains("No commands match \"savzzz\"."), "{text}");
    let clear = browser
        .filter_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    browser.apply(&clear);
    assert!(!browser.list_focused());
    assert!(
        screen(&mut browser, 100, 30)
            .join("")
            .contains("Type to filter")
    );
}

#[test]
fn enter_chooses_the_focused_command_only_when_the_browser_can_insert_it() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let mut passive = browser(workspace.path());
    commands_tab(&mut passive);
    type_filter(&mut passive, "save");
    passive.apply(&Action::HelpSelect(SelectKey::Accept));
    assert_eq!(passive.chosen(), None);
    let mut browser = browser(workspace.path()).choosable();
    commands_tab(&mut browser);
    assert!(!screen(&mut browser, 100, 30).join("").contains("Enter use"));
    type_filter(&mut browser, "save");
    assert!(screen(&mut browser, 100, 30).join("").contains("Enter use"));
    browser.apply(&Action::HelpSelect(SelectKey::Accept));
    assert_eq!(browser.chosen(), Some("/save"));
}

#[test]
fn narrow_help_wraps_the_focused_description_instead_of_cutting_it() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let mut browser = browser(workspace.path());
    commands_tab(&mut browser);
    type_filter(&mut browser, "doctor");
    let rows = screen(&mut browser, 39, 14);
    let text = rows.join("\n");
    assert!(text.contains("Diagnose setup or audit"), "{text}");
    assert!(text.contains("instructions."), "{text}");
    assert!(!text.contains("instructio…"), "{text}");
}

#[test]
fn a_command_name_wider_than_the_side_column_stays_inside_the_row() {
    use unicode_width::UnicodeWidthStr;
    let workspace = noa_code_tools::tempdir().unwrap();
    let name = "inventory-reconciliation-for-the-regional-depots";
    let path = workspace.path().join(format!(".claude/skills/{name}"));
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(
        path.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: Reconcile depot stock.\n---\nCheck."),
    )
    .unwrap();
    let mut browser = browser(workspace.path());
    commands_tab(&mut browser);
    commands_tab(&mut browser);
    for focused in [false, true] {
        if focused {
            browser.apply(&Action::HelpSelect(SelectKey::First));
        }
        let rows = screen(&mut browser, 44, 14);
        let text = rows.join("\n");
        assert!(text.contains("inventory-reconciliation"), "{text}");
        assert!(text.contains("Reconcile depot stock."), "{text}");
        assert!(rows.iter().all(|row| row.width() <= 44), "{text}");
    }
}

#[test]
fn shortcuts_line_up_in_two_columns_when_wide_and_one_when_narrow() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let mut browser = browser(workspace.path());
    let wide = screen(&mut browser, 80, 24);
    let row = wide
        .iter()
        .find(|row| row.starts_with("Enter "))
        .expect("the send shortcut");
    assert!(row.contains("send") && row.contains("tasks"), "{row}");
    let narrow = screen(&mut browser, 44, 14);
    assert!(narrow.contains(&"Ctrl+G        external editor".to_owned()));
    assert!(narrow.last().unwrap().contains("↑↓ scroll"), "{narrow:?}");
    browser.apply(&Action::End);
    let end = screen(&mut browser, 44, 14).join("\n");
    assert!(end.contains("/keybindings  customize"), "{end}");
}
