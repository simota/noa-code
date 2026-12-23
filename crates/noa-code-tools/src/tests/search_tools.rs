use super::*;

#[tokio::test]
async fn grep_shortens_long_matches_and_stops_at_its_output_limit() {
    let dir = tempfile::tempdir().unwrap();
    let line = format!("needle {}\n", "y".repeat(5_000));
    std::fs::write(dir.path().join("long.txt"), line.repeat(400)).unwrap();
    let out = Grep::default()
        .run(
            json!({"pattern":"needle", "output_mode":"content"}),
            &cx(dir.path()),
        )
        .await;
    assert!(!out.is_error);
    assert!(out.content.len() <= GREP_MAX_CHARS + 200);
    let lines: Vec<_> = out.content.lines().collect();
    assert!(lines[0].starts_with("long.txt:1:needle yyy"));
    assert!(lines[0].ends_with("[line has 5007 characters; read it for the rest]"));
    let shown = lines.len() - 1;
    assert!(shown > 100 && shown < 400, "{shown}");
    assert_eq!(
        lines.last().unwrap(),
        &format!("[stopped after {shown} matches at the output limit; narrow the pattern or path]")
    );
}

#[tokio::test]
async fn unknown_or_missing_fields_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        Read::default()
            .run(json!({"path": "a", "bogus": 1}), &cx(dir.path()))
            .await
            .is_error
    );
    assert!(
        unrestricted_bash()
            .run(json!({"INVALID_JSON": "{"}), &cx(dir.path()))
            .await
            .is_error
    );
}

#[tokio::test]
async fn grep_skips_gitignored_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::write(dir.path().join(".gitignore"), "skip.txt\n").unwrap();
    std::fs::write(dir.path().join("keep.txt"), "x\nneedle here\n").unwrap();
    std::fs::write(dir.path().join("skip.txt"), "needle\n").unwrap();
    let out = Grep::default()
        .run(
            json!({"pattern":"needle", "output_mode":"content"}),
            &cx(dir.path()),
        )
        .await;
    assert!(!out.is_error);
    assert_eq!(out.content, "keep.txt:2:needle here\n");
}

#[tokio::test]
async fn grep_reports_missing_roots_as_errors() {
    let dir = tempfile::tempdir().unwrap();
    for path in [PathBuf::from("missing"), dir.path().join("missing/nested")] {
        let out = Grep::default()
            .run(
                json!({"pattern":"needle", "path":path, "output_mode":"content"}),
                &cx(dir.path()),
            )
            .await;
        assert!(out.is_error, "{out:?}");
        assert!(out.content.contains("search failed"), "{out:?}");
    }
}

#[tokio::test]
async fn grep_preserves_file_output_and_skips_non_utf8_files() {
    let dir = tempfile::tempdir().unwrap();
    let context = cx(dir.path());
    let empty = Grep::default()
        .run(
            json!({"pattern":"needle", "output_mode":"content"}),
            &context,
        )
        .await;
    assert!(!empty.is_error);
    assert_eq!(empty.content, "no matches");
    std::fs::write(dir.path().join("keep.txt"), "first\n日本語 needle\nlast\n").unwrap();
    std::fs::write(dir.path().join("binary"), b"\xffneedle").unwrap();
    for path in [".", "keep.txt"] {
        let out = Grep::default()
            .run(
                json!({"pattern":"needle", "path":path, "output_mode":"content"}),
                &context,
            )
            .await;
        assert!(!out.is_error);
        assert_eq!(out.content, "keep.txt:2:日本語 needle\n");
    }
    for path in [".", "keep.txt", "binary"] {
        let out = Grep::default()
            .run(
                json!({"pattern":"absent", "path":path, "output_mode":"content"}),
                &context,
            )
            .await;
        assert!(!out.is_error);
        assert_eq!(out.content, "no matches");
    }
}

async fn assert_grep_matches_each_line(dir: &Path, name: &str, text: &str, patterns: &[&str]) {
    std::fs::write(dir.join(name), text).unwrap();
    for pattern in patterns {
        let regex = regex::Regex::new(pattern).unwrap();
        let expected: Vec<usize> = text
            .lines()
            .enumerate()
            .filter(|(_, line)| regex.is_match(line))
            .map(|(index, _)| index + 1)
            .take(GREP_MAX_MATCHES)
            .collect();
        let out = Grep::default()
            .run(
                json!({"pattern": pattern, "path": name, "output_mode":"content"}),
                &cx(dir),
            )
            .await;
        assert!(!out.is_error, "pattern {pattern:?}: {out:?}");
        if expected.is_empty() {
            assert_eq!(out.content, "no matches", "pattern {pattern:?}");
            continue;
        }
        let shown: Vec<usize> = out
            .content
            .lines()
            .filter_map(|line| line.strip_prefix(&format!("{name}:")))
            .map(|rest| rest.split(':').next().unwrap().parse().unwrap())
            .collect();
        assert!(!shown.is_empty(), "pattern {pattern:?}");
        assert_eq!(shown, expected[..shown.len()], "pattern {pattern:?}");
    }
}

#[tokio::test]
async fn grep_matches_each_line_on_its_own_whatever_the_pattern() {
    let dir = tempfile::tempdir().unwrap();
    let patterns = [
        "foo",
        "^foo",
        "foo$",
        "^$",
        "^",
        "$",
        r"\Afoo",
        r"foo\z",
        "(?m)^baz",
        r"(?m)foo$",
        r"\bfoo\b",
        r"\Bfoo",
        r"foo\B",
        r"\b{start}foo",
        r"foo\b{end}",
        r"\r",
        r"\n",
        r"bar\s+baz",
        r"(?s)bar.baz",
        "[^a-z ]",
        "x*",
        r"\w+$",
        "(?i)FOO",
        "é",
        "^\\s+foo",
        "zzz",
        r"\n  foo",
        r"o\nf",
        r"\r\n\r\n",
        "last",
        r"(?s)foo.*last|bar",
    ];
    let small = "foo bar\r\nbaz foo\r\n\r\n  foo\nfoobar\nbarfoo\nx\ty é\nlast foo";
    assert_grep_matches_each_line(dir.path(), "small.txt", small, &patterns).await;
    assert_grep_matches_each_line(dir.path(), "none.txt", "nothing\nhere\n", &patterns).await;
    assert_grep_matches_each_line(dir.path(), "empty.txt", "", &patterns).await;
    let mut large: String = (0..20_000)
        .map(|n| match n {
            5042 | 10084 => format!("foo {n:05}\n"),
            _ => format!("filler {n:05}\n"),
        })
        .collect();
    assert_eq!(&large[65_546..65_549], "foo");
    large.push_str("baz foo\nlast\n");
    large.push_str(&"é".repeat(70_000));
    large.push_str(" foo\nbar\n");
    assert_grep_matches_each_line(dir.path(), "large.txt", &large, &patterns).await;
    assert_grep_matches_each_line(
        dir.path(),
        "large.txt",
        &large,
        &[r"filler 1\d{4}", "a(?s:.)*z|é"],
    )
    .await;
}

#[tokio::test]
async fn grep_keeps_its_match_limit_and_truncation_notice() {
    let dir = tempfile::tempdir().unwrap();
    let text: String = (0..=GREP_MAX_MATCHES)
        .map(|index| format!("needle {index}\n"))
        .collect();
    std::fs::write(dir.path().join("matches.txt"), text).unwrap();
    let out = Grep::default()
        .run(
            json!({"pattern":"needle", "output_mode":"content"}),
            &cx(dir.path()),
        )
        .await;
    assert!(!out.is_error);
    let lines: Vec<_> = out.content.lines().collect();
    assert_eq!(lines.len(), GREP_MAX_MATCHES + 1);
    for (index, line) in lines.iter().take(GREP_MAX_MATCHES).enumerate() {
        assert_eq!(*line, format!("matches.txt:{}:needle {index}", index + 1));
    }
    assert_eq!(
        lines.last().unwrap(),
        &format!("[stopped after {GREP_MAX_MATCHES} matches; narrow the pattern or path]")
    );
}

#[tokio::test]
async fn glob_matches_nested_paths_and_can_skip_ignored_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join(".gitignore"), "skip.rs\n").unwrap();
    for path in ["src/keep.rs", "src/skip.rs", "src/keep.txt"] {
        std::fs::write(dir.path().join(path), "").unwrap();
    }
    let result = search::glob(
        "src/**/*.rs",
        dir.path(),
        dir.path(),
        dir.path(),
        Arc::default(),
        search::GlobOptions {
            respect_ignore: true,
            ..search::GlobOptions::default()
        },
    )
    .unwrap();
    assert_eq!(result.content, "src/keep.rs");
}

#[tokio::test]
async fn search_tools_support_claude_output_modes_and_globs() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    std::fs::create_dir(cwd.join(".git")).unwrap();
    std::fs::create_dir(cwd.join("nested")).unwrap();
    std::fs::write(cwd.join(".gitignore"), "ignored.rs\n").unwrap();
    std::fs::write(cwd.join("a.rs"), "before\nNEEDLE needle\nafter\n").unwrap();
    std::fs::write(cwd.join("b.rs"), "needle\nneedle\n").unwrap();
    std::fs::write(cwd.join("nested/inner.rs"), "unrelated\n").unwrap();
    std::fs::write(cwd.join("ignored.rs"), "needle\n").unwrap();
    std::fs::write(cwd.join("note.txt"), "needle\n").unwrap();

    let files = Grep::default()
        .run(json!({"pattern":"needle", "type":"rust"}), &cx(cwd))
        .await;
    assert_eq!(files.content, "a.rs\nb.rs");

    let counts = Grep::default()
            .run(json!({"pattern":"needle", "glob":"*.rs", "output_mode":"count", "head_limit":1, "offset":1}), &cx(cwd))
            .await;
    let noa_code_core::ToolDisposition::Completed(Some(counts)) = counts.disposition else {
        panic!("expected SDK count output, got {counts:?}");
    };
    assert_eq!(counts["content"], "b.rs:2");
    assert_eq!(counts["numFiles"], 2);
    assert_eq!(counts["numMatches"], 3);

    let files = Glob::default()
        .run(json!({"pattern":"*.{rs,txt}"}), &cx(cwd))
        .await;
    let noa_code_core::ToolDisposition::Completed(Some(files)) = files.disposition else {
        panic!("expected SDK glob output, got {files:?}");
    };
    assert_eq!(files["numFiles"], 4);
    let names = files["filenames"].as_array().unwrap();
    assert!(names.contains(&json!("ignored.rs")));
    assert!(!names.contains(&json!("nested/inner.rs")));
}

#[tokio::test]
async fn grep_supports_multiline_context_and_only_matching_text() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.txt"),
        "before\nBEGIN and END\nNext\nafter\n",
    )
    .unwrap();
    let context = cx(dir.path());
    let out = Grep::default().run(json!({
            "pattern":"begin.*next", "-i":true, "multiline":true, "output_mode":"content", "context":1
        }), &context).await;
    assert_eq!(
        out.content,
        "a.txt-1-before\na.txt:2:BEGIN and END\na.txt:3:Next\na.txt-4-after\n"
    );
    let out = Grep::default()
        .run(
            json!({
                "pattern":"begin|end", "-i":true, "-o":true, "-n":false, "output_mode":"content"
            }),
            &context,
        )
        .await;
    assert_eq!(out.content, "a.txt:BEGIN\na.txt:END\n");
    let out = Grep::default()
        .run(
            json!({
                "pattern":"begin|end", "-i":true, "output_mode":"content", "offset":10
            }),
            &context,
        )
        .await;
    assert_eq!(out.content, "No entries at this offset");
}

#[tokio::test]
async fn grep_keeps_line_semantics_for_lone_carriage_returns_and_cleared_flags() {
    let dir = tempfile::tempdir().unwrap();
    let patterns = [
        "one.two",
        r"e\rt",
        ".$",
        "(?-m)^two",
        "(?-s)o.t",
        "(?i-m)^TWO$",
        "(?-R)four$",
        r"two\sthree",
        r"\Athree",
    ];
    let text = "one\rtwo\nthree\r\nfour\r\nfive\r";
    assert_grep_matches_each_line(dir.path(), "carriage.txt", text, &patterns).await;
}

#[tokio::test]
async fn grep_pages_matches_across_many_files_in_path_order() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let mut names = vec![
        "a.txt".to_owned(),
        "a-x.txt".to_owned(),
        "a b/z.txt".to_owned(),
        "a/b.txt".to_owned(),
        "a/b/c.txt".to_owned(),
    ];
    names.extend((0..300).map(|index| format!("d{}/f{index:03}.txt", index % 7)));
    for (number, name) in names.iter().enumerate() {
        let path = cwd.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = if number % 5 == 3 {
            "nothing here\n".to_owned()
        } else {
            format!("needle {number}\nskip\nneedle again\r\n")
        };
        std::fs::write(path, text).unwrap();
    }
    std::fs::write(cwd.join("binary.txt"), "needle\0\n").unwrap();
    names.sort_by(|left, right| Path::new(left).cmp(Path::new(right)));
    let matched: Vec<_> = names
        .iter()
        .filter(|name| {
            !std::fs::read_to_string(cwd.join(name))
                .unwrap()
                .contains("nothing")
        })
        .collect();
    let lines: Vec<String> = matched
        .iter()
        .flat_map(|name| {
            let text = std::fs::read_to_string(cwd.join(name)).unwrap();
            let first = text.lines().next().unwrap().to_owned();
            [
                format!("{name}:1:{first}"),
                format!("{name}:3:needle again"),
            ]
        })
        .collect();

    let files = Grep::default()
        .run(json!({"pattern":"needle", "head_limit":0}), &cx(cwd))
        .await;
    let shown: Vec<_> = files.content.lines().collect();
    let expected: Vec<_> = matched.iter().map(|name| name.as_str()).collect();
    assert_eq!(shown, expected);

    for (offset, limit) in [(0, 7), (1, 4), (3, 10), (lines.len() - 3, 50)] {
        let out = Grep::default()
            .run(
                json!({"pattern":"needle", "output_mode":"content", "offset":offset, "head_limit":limit}),
                &cx(cwd),
            )
            .await;
        let end = (offset + limit).min(lines.len());
        let expected: String = lines[offset..end]
            .iter()
            .map(|line| format!("{line}\n"))
            .collect();
        assert!(
            out.content.starts_with(&expected),
            "offset {offset} limit {limit}: {}",
            out.content
        );
    }

    let counts = Grep::default()
        .run(
            json!({"pattern":"needle", "output_mode":"count", "offset":2, "head_limit":3}),
            &cx(cwd),
        )
        .await;
    let noa_code_core::ToolDisposition::Completed(Some(counts)) = counts.disposition else {
        panic!("expected SDK count output, got {counts:?}");
    };
    let expected: Vec<_> = matched[2..5]
        .iter()
        .map(|name| format!("{name}:2"))
        .collect();
    assert_eq!(counts["content"], expected.join("\n"));
    assert_eq!(counts["numFiles"], matched.len());
    assert_eq!(counts["numMatches"], 2 * matched.len());
}
