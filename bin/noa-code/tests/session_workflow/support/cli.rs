use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::workspace::Workspace;
use serde_json::Value;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

pub(crate) fn noa_code(server: Option<&FakeAnthropic>, args: &[&str], stdin: &str) -> Output {
    noa_code_with_result(server, args, stdin, None)
}

pub(crate) fn noa_code_with_result(
    server: Option<&FakeAnthropic>,
    args: &[&str],
    stdin: &str,
    result: Option<&Path>,
) -> Output {
    noa_code_in_state(server, args, stdin, result, None)
}

pub(crate) fn noa_code_in_state(
    server: Option<&FakeAnthropic>,
    args: &[&str],
    stdin: &str,
    result: Option<&Path>,
    state: Option<&Path>,
) -> Output {
    let config = Workspace::new();
    let mut child = noa_code_command(server, result)
        .env("XDG_CONFIG_HOME", &config.0)
        .env("XDG_STATE_HOME", state.unwrap_or(&config.0))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

pub(crate) fn noa_code_command(server: Option<&FakeAnthropic>, result: Option<&Path>) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_noa-code"));
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy().into_owned();
        if name.starts_with("NOA")
            || name.starts_with("CLAUDE")
            || name.starts_with("ANTHROPIC")
            || name.starts_with("OPENAI")
            || name.starts_with("TYPESAFE_")
        {
            command.env_remove(name);
        }
    }
    command.env("CLAUDE_CONFIG_DIR", "/dev/null").env(
        "XDG_CONFIG_HOME",
        std::env::current_exe().unwrap().with_extension("config"),
    );
    for variable in [
        "DISPLAY",
        "ENABLE_IDE_INTEGRATION",
        "FORCE_CODE_TERMINAL",
        "TERM_PROGRAM",
        "WAYLAND_DISPLAY",
        "WSL_INTEROP",
        "WSL_DISTRO_NAME",
        "SSH_CONNECTION",
        "SSH_CLIENT",
        "SSH_TTY",
        "TMUX",
    ] {
        command.env_remove(variable);
    }
    command.env("SSH_CLIENT", "fixture");
    command.env_remove("DEBUG");
    command.env_remove("DISABLE_AUTO_COMPACT");
    command.env_remove("DISABLE_COMPACT");
    command.env_remove("ENABLE_TOOL_SEARCH");
    command.env_remove("MCP_PROTOCOL_NEGOTIATION");
    command.env_remove("MCP_SDK_GENERATION");
    if let Some(server) = server {
        command
            .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
            .env("ANTHROPIC_API_KEY", "test-key")
            .env("ANTHROPIC_BASE_URL", &server.base);
    }
    if let Some(path) = result {
        command.env("NOA_RESULT", path);
    }
    command
}

pub(crate) fn text(output: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

pub(crate) fn user_texts(request: &Value) -> Vec<String> {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "user")
        .flat_map(|message| message["content"].as_array().unwrap())
        .filter_map(|block| block["text"].as_str().map(str::to_owned))
        .collect()
}

pub(crate) fn private(path: &Path) -> bool {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o077 == 0
}

pub(crate) fn offline_command(state: &Workspace, workspace: &Workspace) -> Command {
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .current_dir(&workspace.0);
    command
}
