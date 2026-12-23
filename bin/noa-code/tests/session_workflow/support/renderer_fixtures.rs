use crate::support::cli::noa_code_command;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) fn save_focus_fixture(path: &Path, workspace: &Workspace) {
    let session = noa_code_agent::Session::create(
        path,
        noa_code_agent::SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "medium".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: String::new(),
            agent: None,
        },
    )
    .unwrap();
    drop(session);
    let mut log = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    for (prompt, interim, answer, added, removed) in [
        (
            "Earlier prompt",
            "Earlier working note",
            "Earlier answer",
            19,
            17,
        ),
        (
            "Latest prompt",
            "Latest working note",
            "Latest final answer",
            3,
            2,
        ),
    ] {
        for event in [
            json!({"message":{"role":"user","blocks":[{"type":"text","text":prompt}]}}),
            json!({"message":{"role":"assistant","blocks":[
                {"type":"text","text":interim},
                {"type":"call","id":"edit-focus","name":"edit","input":{"path":"sample"}}
            ]},"stop":"tool_use","tracked_tool_batch":true}),
            json!({"tool_dispatch":[0]}),
            json!({"tool_result":{"index":0,"content":"Raw tool output","error":false,
                "line_changes":{"added":added,"removed":removed}}}),
            json!({"tool_results_complete":true}),
            json!({"message":{"role":"assistant","blocks":[{"type":"text","text":answer}]},"stop":"end_turn"}),
        ] {
            writeln!(log, "{event}").unwrap();
        }
    }
}

pub(crate) fn with_clipboard_fixture(
    command: &mut Command,
    state: &Workspace,
) -> noa_code_core::Image {
    let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde\x00\x00\x00\x0cIDATx\x9cc\xe8pQ\x02\x00\x02F\x00\xef\x8aX\xfa\x9e\x00\x00\x00\x00IEND\xaeB\x60\x82";
    let source = state.path("clipboard.png");
    std::fs::write(&source, png).unwrap();
    let (name, script) = if cfg!(target_os = "macos") {
        let hex = png
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join("");
        (
            "osascript",
            format!("#!/bin/sh\nprintf '%s\\n' '«data PNGf{hex}»'\n"),
        )
    } else {
        (
            "wl-paste",
            "#!/bin/sh\n/bin/cat \"$NOA_TEST_CLIPBOARD\"\n".to_owned(),
        )
    };
    let adapter = state.path(name);
    noa_code_tools::subprocess::write_executable(&adapter, script).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    command
        .env(
            "PATH",
            std::env::join_paths(
                std::iter::once(state.0.clone()).chain(std::env::split_paths(&path)),
            )
            .unwrap(),
        )
        .env("WAYLAND_DISPLAY", "fixture")
        .env_remove("WSL_INTEROP")
        .env_remove("WSL_DISTRO_NAME")
        .env("NOA_TEST_CLIPBOARD", source);
    noa_code_core::Image::from_base64("image/png", &noa_code_core::encode_base64(png)).unwrap()
}

pub(crate) fn selection_reply(
    state: &Workspace,
    workspace: &Workspace,
    reply: &str,
) -> (Command, PathBuf) {
    let path = state.path("mouse-selection-gestures.jsonl");
    save_focus_fixture(&path, workspace);
    let mut journal = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(
        journal,
        "{}",
        json!({"message":{"role":"assistant","blocks":[
        {"type":"text","text":reply}
    ]},"stop":"end_turn"})
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env("TERM", "xterm");
    (command, path)
}

pub(crate) fn clipboard_helper(helpers: &Workspace, name: &str, body: &str) {
    let script = helpers.path(name);
    noa_code_tools::subprocess::write_executable(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
}

pub(crate) fn transcript_row(screen: &[u8], text: &str) -> Option<u16> {
    String::from_utf8_lossy(screen)
        .rsplit_once(text)?
        .0
        .rsplit_once(";1H")?
        .0
        .rsplit_once("\x1b[")?
        .1
        .parse()
        .ok()
}
