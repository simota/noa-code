use super::*;

#[test]
fn async_json_accepts_multiline_or_a_single_line_among_logs() {
    let output = br#"{
            "systemMessage": "model only",
            "continue": false,
            "hookSpecificOutput": {
                "hookEventName": "UserPromptSubmit",
                "additionalContext": "extra context"
            }
        }"#;
    let text = async_hook_text("UserPromptSubmit", output).unwrap();
    assert_eq!(text.additional.as_deref(), Some("extra context"));
    assert_eq!(text.system.as_deref(), Some("model only"));
    let output = b"log before\n{\"systemMessage\":7,\"hookSpecificOutput\":{\"hookEventName\":\"PostToolUse\",\"additionalContext\":\"tool note\"}}\n{\"level\":\"info\"}";
    let text = async_hook_text("PostToolUse", output).unwrap();
    assert_eq!(text.additional.as_deref(), Some("tool note"));
    assert_eq!(text.system, None);
    assert!(async_hook_text("PreToolUse", output).is_none());
    assert!(async_hook_text("PostToolUse", b"raw log").is_none());
}
