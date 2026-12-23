use crate::support::fake_anthropic::FakeAnthropic;
use std::path::Path;
use std::process::{Command, Output, Stdio};

pub(crate) fn base_cmd(cwd: &Path, anthropic: Option<&FakeAnthropic>) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_noa-code"));
    for (k, _) in std::env::vars() {
        if k.starts_with("CLAUDE")
            || k.starts_with("TYPESAFE_")
            || k.starts_with("OPENAI_")
            || k.starts_with("OTEL_")
            || matches!(
                k.as_str(),
                "NOA_SURFACE_ID"
                    | "DISABLE_TELEMETRY"
                    | "DO_NOT_TRACK"
                    | "BETA_TRACING_ENDPOINT"
                    | "ENABLE_BETA_TRACING_DETAILED"
                    | "ENABLE_ENHANCED_TELEMETRY_BETA"
                    | "TRACEPARENT"
                    | "TRACESTATE"
            )
        {
            cmd.env_remove(k);
        }
    }
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .env("CLAUDE_CONFIG_DIR", "/dev/null")
        .env("XDG_CONFIG_HOME", cwd.join(".config"))
        .env("ANTHROPIC_API_KEY", "test-api-key-fixture")
        .env("XDG_STATE_HOME", cwd.join(".state"));
    if let Some(server) = anthropic {
        cmd.env("ANTHROPIC_BASE_URL", server.url());
    }
    cmd
}

pub(crate) fn run_print(
    cwd: &Path,
    anthropic: &FakeAnthropic,
    prompt: &str,
    extra_args: &[&str],
    extra_env: &[(&str, &str)],
) -> Output {
    let mut cmd = base_cmd(cwd, Some(anthropic));
    cmd.args([
        "-p",
        "--model",
        "claude-sonnet-4-5",
        "--no-session-persistence",
        "--permission-mode",
        "bypassPermissions",
    ]);
    cmd.args(extra_args);
    cmd.args(["--", prompt]);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}
