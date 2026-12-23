use super::super::notices::{format_elapsed, retry_line, stop_notice};
use super::super::tool_display::{summarize, tool_outcome};
use super::*;

#[test]
fn tool_lines_name_the_search_and_summarize_the_result() {
    assert_eq!(
        summarize(&serde_json::json!({"pattern": "fn main", "path": "src"})),
        "fn main in src"
    );
    assert_eq!(
        summarize(&serde_json::json!({"command": "ls -la"})),
        "ls -la"
    );
    assert_eq!(
        summarize(&serde_json::json!({"file_path": "notes.txt"})),
        "notes.txt"
    );
    assert_eq!(
        tool_outcome("read", &ToolOutput::ok("a\n\nb\nc")),
        "3 lines"
    );
    assert_eq!(
        tool_outcome("write", &ToolOutput::ok("updated notes.txt")),
        "updated notes.txt"
    );
    assert_eq!(
        tool_outcome("read", &ToolOutput::ok("API_KEY=secret")),
        "1 line"
    );
    assert_eq!(tool_outcome("bash", &ToolOutput::ok("")), "no output");
    assert_eq!(
        tool_outcome("bash", &ToolOutput::error("denied\nmore\nmore")),
        "denied (+2 lines)"
    );
    assert_eq!(format_elapsed(Duration::from_millis(1_250)), "1.2s");
}

#[test]
fn stop_notices_name_the_reason_and_the_next_step() {
    let (heading, detail) = stop_notice(
        &StopReason::Other("stopped after 3 turns".into()),
        "",
        "",
        true,
        false,
    );
    assert_eq!(heading, "Stopped");
    assert!(detail.starts_with("stopped after 3 turns\n"));
    let (_, detail) = stop_notice(
        &StopReason::ContextExceeded,
        "Partial reply\n\nThe conversation no longer fits.\nmore",
        "",
        true,
        false,
    );
    assert!(detail.starts_with("The conversation no longer fits.\n"));
    assert!(detail.contains("/compact"));
    let (heading, detail) = stop_notice(
        &StopReason::Failed("HTTP 502: <html>\nbad gateway</html> (after 4 attempts)".into()),
        "Model request failed: HTTP 502: <html>",
        "",
        true,
        false,
    );
    assert_eq!(heading, "Failed");
    assert!(detail.starts_with(
        "Model request failed: HTTP 502 · <html> bad gateway</html> · 4 attempts\nThe provider is unavailable right now."
    ));
    let (heading, detail) = stop_notice(
        &StopReason::Failed("HTTP 401: invalid x-api-key".into()),
        "",
        "",
        true,
        true,
    );
    assert_eq!(heading, "Failed");
    assert!(!detail.contains("x-api-key"));
    assert!(detail.starts_with("The error is shown above."));
    let (_, detail) = stop_notice(&StopReason::Refusal(None), "I can't", "", true, false);
    assert!(detail.contains("declined"));
    assert_eq!(format_elapsed(Duration::from_secs(75)), "1m 15s");
    let (heading, detail) = stop_notice(&StopReason::Interrupted, "", " in 25s", true, false);
    assert_eq!(heading, "Interrupted");
    assert_eq!(
        detail,
        "Turn interrupted. Submit a new prompt to continue. (25s)"
    );
}

#[test]
fn repeated_retries_of_one_error_write_one_line() {
    let mut shown = None;
    let line = retry_line(&mut shown, "HTTP 500 api_error · first", 2, 11);
    assert_eq!(
        line.as_deref(),
        Some("HTTP 500 api_error · first · up to 11 attempts")
    );
    assert_eq!(
        retry_line(&mut shown, "HTTP 500 api_error · other id", 3, 11),
        None
    );
    assert!(retry_line(&mut shown, "HTTP 529 overloaded_error · busy", 4, 11).is_some());
    assert!(retry_line(&mut shown, "HTTP 529 overloaded_error · busy", 2, 11).is_some());
}

#[test]
fn a_flagged_request_switches_unless_the_setting_asks_where_no_dialog_can_show() {
    for (setting, switched) in [(None, true), (Some(true), true), (Some(false), false)] {
        let mut terminal = Terminal::new(false, false, true, None);
        terminal.switch_models_on_flag = setting;
        assert_eq!(
            terminal.switch_on_refusal("claude-opus-5-5", "claude-opus-4-8"),
            switched
        );
        assert_eq!(
            terminal.refusal_model.as_deref(),
            switched.then_some("claude-opus-4-8")
        );
    }
}
