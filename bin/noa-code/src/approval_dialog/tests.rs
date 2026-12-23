use noa_code_tools::ApprovalRequest;

use super::*;
use crate::tui;

#[test]
fn approval_subject_names_the_relative_edit_target_and_keeps_the_reason() {
    let preview = tui::approval_choices::EditPreview {
        action: "Write".into(),
        path: "notes.txt".into(),
        diff: String::new(),
    };
    let request = ApprovalRequest::Tool {
        name: "tool call",
        target: "Hook asked first\nWrite /work/repo/notes.txt",
    };
    assert_eq!(
        approval_subject(&request, Some(&preview)),
        ["Hook asked first", "Write notes.txt"]
    );
    assert_eq!(
        approval_subject(&request, None),
        ["Hook asked first", "Write /work/repo/notes.txt"]
    );
    let switch = std::sync::atomic::AtomicBool::new(false);
    assert_eq!(
        approval_subject(
            &ApprovalRequest::BashWithAuto {
                command: "cargo test",
                switch_to_auto: &switch,
            },
            None,
        ),
        ["Bash cargo test"]
    );
}

#[test]
fn doctor_suggestions_read_as_optional_while_tool_calls_still_require_approval() {
    let suggestion = ApprovalRequest::Tool {
        name: "permission default",
        target: "Set your default permission mode to auto",
    };
    assert_eq!(approval_heading(&suggestion), "Suggested change · optional");
    assert_eq!(approval_declined_note(&suggestion), "Nothing was changed.");
    let tool = ApprovalRequest::Tool {
        name: "tool call",
        target: "Write notes.txt",
    };
    assert_eq!(approval_heading(&tool), "Approval required");
    assert_eq!(approval_declined_note(&tool), "The tool call was not run.");
}
