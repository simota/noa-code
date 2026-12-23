use crate::tui::render::plain;
use crate::tui::report_text::report_rows;

fn lines(title: Option<&str>, body: &str, width: usize) -> Vec<String> {
    report_rows(title, body, width)
        .iter()
        .map(|row| plain(row))
        .collect()
}

#[test]
fn reports_separate_sections_and_hang_wrapped_values_under_their_column() {
    let body = "Estimated cost:        $0.0258\nUsage by model:\n  claude-haiku-5-5: 5321 input, 321 output, 4200 cache read, 0 cache write ($0.0007)";
    assert_eq!(
        lines(Some("Session cost"), body, 60),
        [
            "",
            "Session cost",
            "Estimated cost:        $0.0258",
            "",
            "Usage by model:",
            "  claude-haiku-5-5: 5321 input, 321 output, 4200 cache read,",
            "                    0 cache write ($0.0007)",
        ]
    );
}

#[test]
fn reports_wrap_sentences_at_words_and_keep_a_repeated_title_once() {
    let body = "Context usage\nNo uncommitted changes: tracked files match the last commit.";
    assert_eq!(
        lines(Some("Context usage"), body, 40),
        [
            "",
            "Context usage",
            "No uncommitted changes: tracked files",
            "  match the last commit.",
        ]
    );
}

#[test]
fn narrow_reports_indent_continuations_when_the_value_column_is_too_far_right() {
    let body = "Usage by model:\n  claude-haiku-5-5: 5321 input, 321 output, 4200 cache read";
    assert_eq!(
        lines(None, body, 36),
        [
            "",
            "Usage by model:",
            "  claude-haiku-5-5: 5321 input, 321",
            "    output, 4200 cache read",
        ]
    );
}

#[test]
fn long_paths_break_in_place_after_their_label() {
    let body = "Executable  /home/user/noa-code/target/debug/noa-code";
    assert_eq!(
        lines(None, body, 32),
        [
            "",
            "Executable  /home/user/noa-code/",
            "            target/debug/noa-cod",
            "            e",
        ]
    );
}
