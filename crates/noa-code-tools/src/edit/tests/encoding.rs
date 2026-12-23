use super::*;

fn utf16_le(text: &str) -> Vec<u8> {
    [0xff, 0xfe]
        .into_iter()
        .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
        .collect()
}

#[tokio::test]
async fn multiline_edit_matches_crlf_and_keeps_the_original_line_endings() {
    use noa_code_core::ToolDisposition;

    let workspace = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: workspace.path().canonicalize().unwrap(),
    };
    let edit = FileChange::edit(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let reader = crate::Read::default();
    let path = cx.cwd.join("fixture.txt");
    let original = "top\r\nold\r\ntext\r\nold\r\ntext\r\nlast";
    std::fs::write(&path, original).unwrap();
    crate::with_read_state(Some(ReadState::default()), async {
        let read = reader.run(json!({"path":path}), &cx).await;
        assert!(read.content.contains("2\told\n3\ttext\n"));
        let output = edit
            .run(
                json!({"path":path,"old":"old\ntext","new":"new\r\nword\nmore","replace_all":true}),
                &cx,
            )
            .await;
        let ToolDisposition::Completed(Some(result)) = output.disposition else {
            panic!("Edit failed: {}", output.content);
        };
        assert_eq!(result["originalFile"], original);
        assert_eq!(result["oldString"], "old\ntext");
        assert_eq!(result["newString"], "new\r\nword\nmore");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "top\r\nnew\r\nword\r\nmore\r\nnew\r\nword\r\nmore\r\nlast"
        );
    })
    .await;
}

#[tokio::test]
async fn new_write_follows_crlf_neighbors_and_prefers_matching_extensions() {
    use noa_code_core::ToolDisposition;

    let workspace = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: workspace.path().canonicalize().unwrap(),
    };
    let write = FileChange::write(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let large = format!("older\r\n{}😀\r\n", "x".repeat(65_528));
    for (directory, neighbors, content, expected) in [
        (
            "same",
            vec![("near.txt", "existing\r\n"), ("other.md", "unrelated\n")],
            "new\ntext\n",
            "new\r\ntext\r\n",
        ),
        (
            "different",
            vec![("near.md", "existing\r\n")],
            "new\ntext\n",
            "new\r\ntext\r\n",
        ),
        (
            "large",
            vec![("near.txt", large.as_str())],
            "new\ntext\n",
            "new\r\ntext\r\n",
        ),
        (
            "mixed",
            vec![("one.txt", "existing\r\n"), ("two.txt", "other\n")],
            "new\ntext\n",
            "new\ntext\n",
        ),
        (
            "empty",
            vec![("near.txt", "no line endings")],
            "new\ntext\n",
            "new\ntext\n",
        ),
        (
            "explicit",
            vec![("near.txt", "existing\r\n")],
            "new\r\ntext\n",
            "new\r\ntext\n",
        ),
    ] {
        let directory = cx.cwd.join(directory);
        std::fs::create_dir(&directory).unwrap();
        for (name, text) in neighbors {
            std::fs::write(directory.join(name), text).unwrap();
        }
        let path = directory.join("new.txt");
        let output = write.run(json!({"path":path,"content":content}), &cx).await;
        let ToolDisposition::Completed(Some(result)) = output.disposition else {
            panic!("Write failed: {}", output.content);
        };
        assert_eq!(result["type"], "create");
        assert_eq!(result["originalFile"], Value::Null);
        assert_eq!(result["content"], expected);
        assert_eq!(std::fs::read_to_string(path).unwrap(), expected);
    }
}

#[tokio::test]
async fn new_write_samples_only_readable_regular_neighbors() {
    let workspace = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let cx = ToolContext { cwd: cwd.clone() };
    let outside = external.path().join("outside.txt");
    std::fs::write(&outside, "outside\n").unwrap();
    std::os::unix::fs::symlink(outside, cwd.join("alias.txt")).unwrap();
    for name in ["denied.txt", "ask.txt", "protected.txt", ".hidden.txt"] {
        std::fs::write(cwd.join(name), "ignored\n").unwrap();
    }
    std::fs::write(cwd.join("visible.txt"), "sample\r\n").unwrap();
    std::fs::write(cwd.join("binary.txt"), b"arbitrary\x00\n").unwrap();
    let mut rules = PermissionRules::default();
    let settings = json!({"permissions":{
        "deny":["Read(./denied.txt)"], "ask":["Read(./ask.txt)"]
    }});
    rules
        .add_settings(&cwd, &cwd, false, settings.as_object().unwrap())
        .unwrap();
    let write = FileChange::write(
        PermissionMode::Full,
        |_| panic!("neighbor inference must never prompt"),
        ProtectedPaths::new(&cwd, &["protected.txt".into()]),
    )
    .with_permission_rules(Arc::new(rules));
    let input = json!({"path":"new.txt","content":"result\n"});
    let output = write.run(input, &cx).await;
    assert!(!output.is_error, "{}", output.content);
    assert_eq!(
        std::fs::read_to_string(cwd.join("new.txt")).unwrap(),
        "result\r\n"
    );
}

#[tokio::test]
async fn write_preserves_crlf_and_only_diffs_changed_content() {
    use noa_code_core::ToolDisposition;

    let workspace = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: workspace.path().canonicalize().unwrap(),
    };
    let write = FileChange::write(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let path = cx.cwd.join("fixture.txt");
    for (original, input, expected, expected_hunks) in [
        ("first\r\nlast\r\n", "first\nlast\n", "first\r\nlast\r\n", 0),
        ("first\r\nlast\r\n", "top\nlast\r\n", "top\r\nlast\r\n", 1),
        ("first\r\nlast\n", "top\r\nlast\n", "top\r\nlast\n", 1),
    ] {
        std::fs::write(&path, original).unwrap();
        let output = write.run(json!({"path":path,"content":input}), &cx).await;
        let ToolDisposition::Completed(Some(result)) = output.disposition else {
            panic!("Write failed: {}", output.content);
        };
        assert_eq!(result["content"], expected);
        assert_eq!(result["originalFile"], original);
        assert_eq!(
            result["structuredPatch"].as_array().unwrap().len(),
            expected_hunks
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
    }
}

#[tokio::test]
async fn write_preserves_crlf_across_chunks_without_capturing_large_preimages() {
    use noa_code_core::ToolDisposition;

    let workspace = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: workspace.path().canonicalize().unwrap(),
    };
    let write = FileChange::write(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let path = cx.cwd.join("fixture.txt");
    let utf8 = format!("{}\r\n{}", "a".repeat(8191), "a".repeat(10 * 1024 * 1024));
    let utf16 = format!("{}\r\n{}", "a".repeat(4094), "a".repeat(5 * 1024 * 1024));
    for (original, expected) in [
        (utf8.into_bytes(), b"replacement\r\n".to_vec()),
        (utf16_le(&utf16), utf16_le("replacement\r\n")),
    ] {
        std::fs::write(&path, original).unwrap();
        let output = write
            .run(json!({"path":path,"content":"replacement\n"}), &cx)
            .await;
        let ToolDisposition::Completed(Some(result)) = output.disposition else {
            panic!("Write failed: {}", output.content);
        };
        assert_eq!(result["originalFile"], Value::Null);
        assert_eq!(std::fs::read(&path).unwrap(), expected);
    }
}

#[tokio::test]
async fn reads_and_mutations_preserve_bom_encoded_text() {
    use noa_code_core::ToolDisposition;

    let workspace = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: workspace.path().canonicalize().unwrap(),
    };
    let edit = FileChange::edit(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let write = FileChange::write(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let reader = crate::Read::default();
    let path = cx.cwd.join("encoded.txt");
    let original = "一行目\r\n古い 😀\r\n";
    for encode in [utf16_le as fn(&str) -> Vec<u8>, |text: &str| {
        [b"\xef\xbb\xbf".as_slice(), text.as_bytes()].concat()
    }] {
        std::fs::write(&path, encode(original)).unwrap();
        crate::with_read_state(Some(ReadState::default()), async {
            let page = reader.run(json!({"path":path,"offset":2}), &cx).await;
            assert_eq!(page.content, "2\t古い 😀\n");
            let read = reader.run(json!({"path":path}), &cx).await;
            assert_eq!(read.content, "1\t一行目\n2\t古い 😀\n");
            let edited = edit
                .run(json!({"path":path,"old":"一行目","new":"先頭"}), &cx)
                .await;
            let ToolDisposition::Completed(Some(result)) = edited.disposition else {
                panic!("Edit failed: {}", edited.content);
            };
            assert_eq!(result["originalFile"], original);
            let updated = "先頭\r\n古い 😀\r\n";
            assert_eq!(std::fs::read(&path).unwrap(), encode(updated));
            let written = write
                .run(json!({"path":path,"content":"変更 🐈\n"}), &cx)
                .await;
            let ToolDisposition::Completed(Some(result)) = written.disposition else {
                panic!("Write failed: {}", written.content);
            };
            assert_eq!(result["originalFile"], updated);
            assert_eq!(result["content"], "変更 🐈\r\n");
            assert_eq!(std::fs::read(&path).unwrap(), encode("変更 🐈\r\n"));
        })
        .await;
    }
}

#[tokio::test]
async fn write_rejects_unsupported_encodings_without_changing_files() {
    let workspace = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: workspace.path().canonicalize().unwrap(),
    };
    let write = FileChange::write(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let path = cx.cwd.join("encoded.txt");
    for (before, message) in [
        (b"caf\xe9".to_vec(), "File is not valid UTF-8"),
        (b"a\0b\0".to_vec(), "File has NUL bytes in its first 8 KB"),
        (b"\xfe\xff\0a".to_vec(), "File is UTF-16 big-endian"),
        (b"\xff\xfea".to_vec(), "has an odd number of bytes"),
        (b"\xff\xfe\0\xd8".to_vec(), "File is not valid UTF-16"),
    ] {
        std::fs::write(&path, &before).unwrap();
        let result = write
            .run(json!({"path":path,"content":"replacement"}), &cx)
            .await;
        assert!(
            result.is_error && result.content.contains(message),
            "{}",
            result.content
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[tokio::test]
async fn write_validates_large_files_without_losing_characters_across_chunks() {
    use noa_code_core::ToolDisposition;

    let workspace = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: workspace.path().canonicalize().unwrap(),
    };
    let write = FileChange::write(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let path = cx.cwd.join("large.txt");
    let utf8 = format!("{}😀{}", "a".repeat(8191), "a".repeat(10 * 1024 * 1024));
    let utf16 = format!("{}😀{}", "a".repeat(4094), "a".repeat(5 * 1024 * 1024));
    for (before, expected) in [
        (utf8.into_bytes(), b"replacement".to_vec()),
        (utf16_le(&utf16), utf16_le("replacement")),
    ] {
        std::fs::write(&path, &before).unwrap();
        let input = json!({"path":path,"content":"replacement"});
        let result = write.run(input.clone(), &cx).await;
        let ToolDisposition::Completed(Some(result)) = result.disposition else {
            panic!("Write failed: {}", result.content);
        };
        assert_eq!(result["originalFile"], Value::Null);
        assert_eq!(std::fs::read(&path).unwrap(), expected);

        let mut invalid = before;
        invalid.push(0xff);
        std::fs::write(&path, &invalid).unwrap();
        assert!(write.run(input, &cx).await.is_error);
        assert_eq!(std::fs::read(&path).unwrap(), invalid);
    }
}
