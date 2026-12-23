use crate::tui::diff_output::{write_approval_request, write_edit_diff};
use crate::tui::mouse;
use std::path::Path;

#[test]
fn approval_request_lists_the_action_then_the_diff_with_carriage_returns() {
    let render = |lines: &[&str], diff, width| {
        let lines: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
        let mut out = Vec::new();
        write_approval_request(&mut out, &lines, diff, (width, false)).unwrap();
        String::from_utf8(out).unwrap()
    };
    let text = render(
        &["Bash cargo test --workspace"],
        Some("@@ -0,0 +1,1 @@\n+hello\n"),
        20,
    );
    assert_eq!(
        text,
        "Bash cargo test\r\n  --workspace\r\n@@ -0,0 +1,1 @@\r\n+hello\r\n"
    );
    assert!(!text.replace("\r\n", "").contains('\n'), "{text:?}");

    let text = render(&["Hook asked first", "Write notes.txt"], Some(""), 40);
    assert_eq!(
        mouse::plain_row(&text),
        "Hook asked first\r\nWrite notes.txt\r\nNo changes\r\n"
    );
    assert_eq!(render(&["Bash ls"], None, 40), "Bash ls\r\n");
}

#[test]
fn edit_diff_uses_the_line_end_it_is_given() {
    let write = |rejected, line_end| {
        let mut out = Vec::new();
        write_edit_diff(
            &mut out,
            Path::new("notes.txt"),
            "@@ -0,0 +1,1 @@\n+hello\n",
            (false, rejected),
            line_end,
        )
        .unwrap();
        String::from_utf8(out).unwrap()
    };
    assert_eq!(
        write(false, "\r\n"),
        "Proposed changes to notes.txt\r\n@@ -0,0 +1,1 @@\r\n+hello\r\n"
    );
    assert_eq!(
        write(false, "\n"),
        "Proposed changes to notes.txt\n@@ -0,0 +1,1 @@\n+hello\n"
    );
    assert_eq!(write(true, "\r\n"), "Edit rejected for notes.txt\r\n");
}

#[test]
fn long_approval_diff_lines_mark_their_continuation() {
    let mut out = Vec::new();
    let diff = "@@ -1,1 +1,1 @@\n-short\n+let value = \"日本語\";\n";
    write_approval_request(&mut out, &[], Some(diff), (16, false)).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "@@ -1,1 +1,1 @@\r\n-short\r\n+let value = \"日\r\n↳ 本語\";\r\n"
    );
}
