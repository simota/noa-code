use super::*;

#[tokio::test]
async fn mention_picker_quotes_names_and_inserts_an_address_for_duplicate_sessions() {
    let dir = noa_code_tools::tempdir().unwrap();
    let sender = open(dir.path(), "sender", None);
    let first = open(dir.path(), "release notes", None);
    let second = open(dir.path(), "release notes", None);
    let unusual = open(dir.path(), r#"release "nightly""#, None);
    let mut expected = [
        format!("@\"release notes [{}]\" ", first.id),
        format!("@\"release notes [{}]\" ", second.id),
        r#"@"release \"nightly\"" "#.into(),
    ];
    expected.sort();
    let mut entries = sender.mention_completions("RELEASE", |_| false);
    entries.sort();
    assert_eq!(entries, expected);
    let typed = "Tell @\"release notes\" about @./release\\ notes.";
    let ambiguous = sender.mentions(typed).unwrap();
    assert!(ambiguous.context.contains("\"ambiguous\":true"));
    assert!(ambiguous.context.contains("ask which session"));
    assert!(ambiguous.context.contains(&first.id));
    assert!(ambiguous.context.contains(&second.id));
    assert_eq!(
        ambiguous.attachment_text,
        "Tell   about @./release\\ notes."
    );

    let choice = sender
        .mentions(&format!("Tell @\"release notes [{}]\".", first.id))
        .unwrap();
    assert!(choice.context.contains("\"ambiguous\":false"));
    assert!(choice.context.contains(&first.id));
    assert!(!choice.context.contains(&second.id));

    let quoted = sender.mentions(r#"Ask @"release \"nightly\""."#).unwrap();
    assert!(quoted.context.contains(&unusual.id));
    assert_eq!(quoted.attachment_text, "Ask  .");

    let worker = open(dir.path(), "worker", None);
    let reserved = sender.mention_completions("work", |name| name == "worker");
    assert_eq!(reserved, [format!("@\"worker [{}]\" ", worker.id)]);
}

#[test]
fn mention_parser_leaves_paths_emails_and_nested_references_in_quotes_intact() {
    let text = "Notify @build-worker, @\"Release night\" and @one-two. Keep mail@example.test, @./build-worker, @build-worker.rs and @'filename @worker.txt'.";
    let names = mention_references(text)
        .map(|(span, target)| (text[span].to_owned(), target))
        .collect::<Vec<_>>();
    let expected = [
        ("@build-worker", "build-worker"),
        ("@\"Release night\"", "Release night"),
        ("@one-two", "one-two"),
        ("@'filename @worker.txt'", "filename @worker.txt"),
    ]
    .map(|(span, target)| (span.to_owned(), target.to_owned()));
    assert_eq!(names, expected);
}
