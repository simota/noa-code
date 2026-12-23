use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn fullscreen_model_picker_wheel_reveals_a_model_and_click_saves_it() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let options: Vec<_> = (0..32)
        .map(|index| {
            json!({
                "model": format!("picker-fixture-{index:02}"),
                "label": format!("Picker {index:02}")
            })
        })
        .collect();
    std::fs::write(
        config.path("settings.json"),
        json!({"modelPicker":{"replaceBuiltInOptions":true,"options":options}}).to_string(),
    )
    .unwrap();
    let mut command = diff_panel_command(&workspace, &config);
    command
        .env("NOA_TEST_TERMINAL_COLUMNS", "80")
        .env("CLAUDE_CODE_SCROLL_SPEED", "12")
        .env_remove("TERMINAL_EMULATOR")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
    let mut step = 0;
    let output = drive_terminal(
        command,
        &["--trust-project-instructions"],
        true,
        move |screen| {
            let (end, keys) = match step {
                0 => (terminal_prompt(screen, "Enter send")?, "/model\r".into()),
                1 => (
                    terminal_prompt(screen, "Picker 19")?,
                    "\x1b[<65;20;12M".into(),
                ),
                2 => {
                    let end = terminal_prompt(screen, "Picker 29")?;
                    let screen = String::from_utf8_lossy(&screen[..end]);
                    let (_, frame) = screen.rsplit_once("\x1b[2J")?;
                    let row = frame.split("\r\n").count();
                    (end, format!("\x1b[<0;8;{row}M\x1b[<0;8;{row}m"))
                }
                3 => {
                    let end = terminal_prompt(screen, "Set model to `picker-fixture-29`")?;
                    (
                        end + terminal_prompt(&screen[end..], "Enter send")?,
                        "/exit\r".into(),
                    )
                }
                _ => return None,
            };
            step += 1;
            Some((end, keys))
        },
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let settings: Value =
        serde_json::from_slice(&std::fs::read(config.path("settings.json")).unwrap()).unwrap();
    assert_eq!(settings["model"], "picker-fixture-29");
}

#[test]
fn fullscreen_config_click_toggles_the_setting_after_an_ordinary_row_drag() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    std::fs::write(config.path("settings.json"), r#"{"verbose":false}"#).unwrap();
    let mut command = diff_panel_command(&workspace, &config);
    command
        .env("NO_COLOR", "1")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
    let mut step = 0;
    let output = drive_terminal(
        command,
        &["--trust-project-instructions"],
        true,
        move |screen| {
            let (end, keys) = match step {
                0 => (terminal_prompt(screen, "Enter send")?, "/config\r".into()),
                1 => {
                    let end =
                        terminal_prompt(screen, "Verbose output                         Off")?;
                    let screen = String::from_utf8_lossy(&screen[..end]);
                    let (_, frame) = screen.rsplit_once("\x1b[2J")?;
                    let row = frame.split("\r\n").count();
                    let before = row - 1;
                    (
                        end,
                        format!(
                            "\x1b[<0;5;{before}M\x1b[<32;22;{row}M\x1b[<0;22;{row}m\x1b[<0;20;{row}M\x1b[<0;20;{row}m"
                        ),
                    )
                }
                2 => {
                    let end = terminal_prompt(screen, "Set Verbose output to true")?;
                    (
                        end + terminal_prompt(&screen[end..], "Enter send")?,
                        "/exit\r".into(),
                    )
                }
                _ => return None,
            };
            step += 1;
            Some((end, keys))
        },
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let settings: Value =
        serde_json::from_slice(&std::fs::read(config.path("settings.json")).unwrap()).unwrap();
    assert_eq!(settings["verbose"], true);
}

#[test]
fn fullscreen_questionnaire_click_toggles_choices_edits_other_and_submits() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "question",
            "AskUserQuestion",
            json!({"questions":[{
                "question":"Which sections should the report include?",
                "header":"Sections",
                "multiSelect":true,
                "options":[
                    {"label":"Intro","description":"An introduction"},
                    {"label":"End","description":"A conclusion"}
                ]
            }]}),
        )]),
        reply("Mouse answers received.", "end_turn"),
    ]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("TERM", "xterm")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env("NOA_TEST_TERMINAL_COLUMNS", "100")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--tools=AskUserQuestion",
            "--settings",
            r#"{"disableAgentView":true}"#,
        ],
        &[
            ("Enter send", "Prepare the report.\r"),
            (
                "Space toggles",
                concat!(
                    "\x1b[<0;12;3M\x1b[<0;12;3m",
                    "\x1b[<0;12;4M\x1b[<0;12;4m",
                    "\x1b[<0;12;4M\x1b[<0;12;4m",
                    "\x1b[<0;12;5M\x1b[<0;12;5m",
                ),
            ),
            ("Other › ", "Appendix\r"),
            ("Other  Appendix", "\x1b[<0;3;24M\x1b[<0;3;24m"),
            ("Mouse answers received.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let results = requests[1]["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_array()
        .unwrap();
    let answer = results
        .iter()
        .find(|result| result["tool_use_id"] == "question")
        .unwrap();
    assert_eq!(answer["is_error"], false);
    assert_eq!(
        answer["content"],
        "User answers\n- Which sections should the report include? Intro, Appendix"
    );
}

#[test]
fn fullscreen_mcp_scrollbar_track_thumb_and_edge_rows_scroll_the_list() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let servers = (0..40)
        .map(|index| {
            (
                format!("scroll-fixture-{index:02}"),
                json!({"type":"http","url":""}),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    std::fs::write(
        config.path(".claude.json"),
        json!({"mcpServers":servers}).to_string(),
    )
    .unwrap();
    let mut command = diff_panel_command(&workspace, &config);
    command
        .env("NOA_TEST_TERMINAL_COLUMNS", "80")
        .env("NO_COLOR", "1")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
    let output = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[
            ("Enter send", "/mcp\r"),
            (
                "scroll-fixture-00",
                concat!(
                    "\x1b[<35;40;8M",
                    "\x1b[<0;80;21M\x1b[<0;80;21m",
                    "\x1b[<0;80;15M\x1b[<32;80;3M\x1b[<0;80;3m",
                    "\x1b[<0;3;23M\x1b[<0;3;23m",
                    "\x1b[<0;3;2M\x1b[<0;3;2m",
                    "\x1b",
                ),
            ),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains('█'),
        "scrollbar thumb shown on hover\n{screen}"
    );
    let frames = screen
        .split("\x1b[2J")
        .filter(|frame| frame.contains("MCP servers · Enter opens"));
    let mut edges = Vec::new();
    for frame in frames {
        let edge = frame.contains("scroll-fixture-39");
        if edges.last() != Some(&edge) {
            edges.push(edge);
        }
    }
    assert_eq!(edges, [false, true, false, true, false], "{screen}");
    assert!(screen.contains("↑ 20 more"), "{screen}");
    assert!(screen.contains("↓ 20 more"), "{screen}");
}

#[test]
fn fullscreen_skills_scrollbar_scrolls_again_while_an_arrow_is_held() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    for index in 0..40 {
        let root = workspace.path(&format!(".claude/skills/scroll-skill-{index:02}"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("SKILL.md"),
            "---\ndescription: Scrollbar skill fixture\n---\nReview the sample.\n",
        )
        .unwrap();
    }
    let mut command = diff_panel_command(&workspace, &config);
    command
        .env("NOA_TEST_TERMINAL_COLUMNS", "80")
        .env("NO_COLOR", "1")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
    let mut step = 0;
    let output = drive_terminal(
        command,
        &["--trust-project-instructions"],
        true,
        move |screen| {
            let (end, keys) = match step {
                0 => (terminal_prompt(screen, "Enter send")?, "/skills\r"),
                1 => {
                    let start = terminal_prompt(screen, "scroll-skill-00")?;
                    if let Some(end) = terminal_prompt(&screen[start..], "Esc closes") {
                        (start + end, "\x1b[<35;40;8M\x1b[<0;80;23M")
                    } else {
                        let end = terminal_prompt(&screen[start..], "Enter send")?;
                        return Some((start + end, "/exit\r".into()));
                    }
                }
                2 => (
                    terminal_prompt(screen, "scroll-skill-21")?,
                    "\x1b[<0;80;23m\x1b",
                ),
                3 => (terminal_prompt(screen, "Enter send")?, "/exit\r"),
                _ => return None,
            };
            step += 1;
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains('█'),
        "scrollbar thumb shown on hover\n{screen}"
    );
    assert!(screen.contains("↑ 2 more"), "{screen}");
    assert!(!screen.contains("scroll-skill-39"), "{screen}");
}
