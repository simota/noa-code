use crate::support::cli::noa_code;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::workspace::Workspace;

#[test]
fn no_arguments_starts_the_repl_and_accepts_a_followup() {
    let server = FakeAnthropic::answering(&["First answer.", "Second answer."]);
    let output = noa_code(
        Some(&server),
        &[],
        "first question\nsecond question\n/exit\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stdout.contains("First answer.") && stdout.contains("Second answer."),
        "{stdout}"
    );
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn top_level_print_and_interactive_prompts_reach_the_model() {
    let workspace = Workspace::new();
    let dir = workspace.0.to_str().unwrap();
    for (args, stdin, tasks) in [
        (vec!["-p", "question"], "", vec!["question"]),
        (
            vec!["--print"],
            "line one\nline two",
            vec!["line one\nline two"],
        ),
        (
            vec!["-p", "explain"],
            "some text",
            vec!["some text\n\nexplain"],
        ),
        (
            vec!["--plain", "first"],
            "second\n/exit\n",
            vec!["first", "second"],
        ),
    ] {
        let server = FakeAnthropic::answering(&vec!["Answer."; tasks.len()]);
        let mut options = vec!["--cwd", dir, "--permissions", "read-only"];
        options.extend(args);
        let output = noa_code(Some(&server), &options, stdin);
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stderr}");
        assert!(stdout.contains("Answer."), "{stdout}");
        let requests = server.requests();
        assert_eq!(requests.len(), tasks.len());
        for (request, task) in requests.iter().zip(tasks) {
            assert!(user_texts(request).last().unwrap().ends_with(task));
        }
    }
}
