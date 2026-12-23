use crate::support::cli::noa_code_command;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Command;

pub(crate) fn pre_tool_use_ask_hook(reason: Option<&str>) -> Value {
    let mut decision = json!({
        "hookSpecificOutput":{
            "hookEventName":"PreToolUse",
            "permissionDecision":"ask"
        }
    });
    if let Some(reason) = reason {
        decision["hookSpecificOutput"]["permissionDecisionReason"] = json!(reason);
    }
    json!({
        "type":"command","command":"/bin/sh","args":[
            "-c","cat >/dev/null; printf '%s' \"$1\"","request-permission",decision.to_string()
        ]
    })
}

pub(crate) fn hook_permission_terminal(
    workspace: &Workspace,
    config: &Workspace,
    server: &FakeAnthropic,
) -> Command {
    let mut command = noa_code_command(Some(server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config.0)
        .env("XDG_STATE_HOME", &config.0)
        .env("TERM", "xterm")
        .env("NO_COLOR", "1")
        .env("CLAUDE_AX_SCREEN_READER", "0")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env("CLAUDE_CODE_DISABLE_MOUSE_CLICKS", "1")
        .env("NOA_TEST_TERMINAL_COLUMNS", "100");
    command
}
