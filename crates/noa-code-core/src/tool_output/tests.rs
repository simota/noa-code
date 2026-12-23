use super::*;

#[test]
fn bounded_output_keeps_both_ends_within_the_limit() {
    let small = ToolOutput::ok("short");
    assert_eq!(small.clone().bounded(10), small);
    let text = format!("{}{}", "é".repeat(5_000_000), "end");
    let bounded = ToolOutput::error(text).bounded(TOOL_RESULT_MAX_CHARS);
    assert!(bounded.is_error);
    assert!(bounded.content.chars().count() <= TOOL_RESULT_MAX_CHARS);
    assert!(bounded.content.chars().count() > TOOL_RESULT_MAX_CHARS - 10);
    assert!(bounded.content.starts_with("éé"));
    assert!(bounded.content.ends_with("éend"));
    assert!(bounded.content.contains("characters omitted"));
    assert!(bounded.content.contains("of 5000003 characters"));
}
