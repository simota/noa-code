use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::parse::parse_view;
use super::*;

#[test]
fn diff_lines_color_code_tokens_only_when_highlighting_is_enabled() {
    let render = |enabled: bool| {
        let line = PatchLine::new("+let x = 1;".into(), true).with_grammar("src/a.rs", enabled);
        let mut out = Vec::new();
        line.write(&mut out, 0, None, false, None).unwrap();
        String::from_utf8(out).unwrap()
    };
    let plain = render(false);
    let highlighted = render(true);
    assert_eq!(super::super::mouse::plain_row(&highlighted), "+let x = 1;");
    assert!(
        highlighted.matches("\x1b[38;").count() > plain.matches("\x1b[38;").count(),
        "{highlighted:?} vs {plain:?}"
    );
    let unknown = PatchLine::new("+let x = 1;".into(), true).with_grammar("notes.txt", true);
    assert!(unknown.grammar.is_none());
    let header = PatchLine::new("+++ b/a.rs".into(), false).with_grammar("a.rs", true);
    assert!(header.grammar.is_none());
}

#[test]
fn diff_panel_expands_tests_and_earlier_changes_independently() {
    let mut panel = Panel::default();
    panel.update(Ok(Files::from(ComparisonSnapshot {
        title: "Session changes".into(),
        patch: concat!(
            "diff --git a/normal.rs b/normal.rs\n",
            "diff --git a/src/tool.test.ts b/src/tool.test.ts\n",
            "diff --git a/vendor/lib.js b/vendor/lib.js\n",
        )
        .into(),
        earlier: "diff --git a/tests/older.rs b/tests/older.rs\n".into(),
    })));

    let names = |panel: &Panel| {
        panel
            .files()
            .map(|file| file.path.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&panel), ["normal.rs"]);
    assert_eq!(panel.hidden(), 2);
    assert_eq!(panel.earlier(), 1);
    panel.click(panel.rows(20).earlier.unwrap(), 0, 52, 20);
    assert_eq!(names(&panel), ["normal.rs", "tests/older.rs"]);
    panel.choose(1);
    panel.click(panel.rows(20).hidden.unwrap(), 0, 52, 20);
    assert_eq!(
        names(&panel),
        [
            "normal.rs",
            "src/tool.test.ts",
            "vendor/lib.js",
            "tests/older.rs"
        ]
    );
    assert_eq!(panel.selected_path().as_deref(), Some("tests/older.rs"));
    panel.click(panel.rows(20).hidden.unwrap(), 0, 52, 20);
    assert_eq!(names(&panel), ["normal.rs", "tests/older.rs"]);
    assert_eq!(panel.selected_path().as_deref(), Some("tests/older.rs"));
}

#[test]
fn diff_panel_recognizes_test_and_generated_paths() {
    for path in [
        "src/a.TEST.ts",
        "test/case.json",
        "src/a_test.go",
        "README.spec.md",
        "src/schema.pb.go",
        "src/types.d.ts",
        "npm-shrinkwrap.json",
        "pnpm-lock.yaml",
        "Cargo.lock",
        "public/bundle.min.js",
        "packages/dist/index.js",
    ] {
        assert!(test_or_generated(path), "{path}");
    }
    for path in [
        "test_handler.py",
        "src/test_helpers.rs",
        "src/testament.rs",
        "generated/model.ts",
        "src/bundle.js.map",
        "go.sum",
        "Cargo.lock.tmp",
    ] {
        assert!(!test_or_generated(path), "{path}");
    }
}

#[test]
fn source_pickers_switch_to_the_selected_turn_and_keep_attachments_in_current() {
    let directory = noa_code_tools::tempdir().unwrap();
    let workspace = Arc::new(Workspace::new(directory.path().to_owned(), None));
    let path = directory.path().join("changed.txt");
    workspace.note_edit(&path, Some((Some("before\n"), "first\n")));
    workspace.begin_turn();
    workspace.note_edit(&path, Some((Some("first\n"), "second\n")));
    let press = |code| KeyEvent::new(code, KeyModifiers::NONE);

    let mut panel = Panel::default();
    panel.open(workspace.clone(), None);
    panel.picker.replace(workspace.turn_numbers(None));
    panel.click(0, 49, 52, 20);
    assert!(panel.picking());
    assert!(panel.key(press(KeyCode::Down), 20));
    assert!(panel.key(press(KeyCode::Enter), 20));
    let (_, snapshot) = parse_view(workspace.view(None, 0, true, panel.picker.turn));
    panel.update(snapshot.unwrap());
    assert_eq!(panel.picker.turn, 1);
    assert!(panel.files().next().unwrap().patch.contains("+first\n"));
    panel.click(2, 50, 52, 20);
    assert!(panel.asked.is_none());

    let mut dialog = Dialog {
        files: Vec::new(),
        selected: 0,
        patch: None,
        ask_focused: false,
        screen: None,
        picker: Picker {
            turns: workspace.turn_numbers(None),
            ..Picker::default()
        },
        origin: Some(workspace),
        rules: None,
        notice: String::new(),
        title: String::new(),
    };
    assert!(matches!(
        dialog.key(press(KeyCode::Tab)),
        DialogAction::Keep
    ));
    dialog.key(press(KeyCode::Down));
    dialog.key(press(KeyCode::Down));
    dialog.key(press(KeyCode::Enter));
    assert_eq!(dialog.title, "T2 · Turn edits");
    assert!(dialog.files[0].patch.contains("+second\n"));
    dialog.key(press(KeyCode::Enter));
    dialog.key(press(KeyCode::Tab));
    assert!(dialog.picker.highlight.is_some());
}

#[test]
fn patch_files_keep_quoted_paths_and_count_only_hunk_lines() {
    let files = parse(concat!(
        "diff --git a/place b/file b/place b/file\nold mode 100644\nnew mode 100755\n",
        "diff --git \"a/a\\nfile\" \"b/a\\nfile\"\n--- \"a/a\\nfile\"\n+++ \"b/a\\nfile\"\n",
        "@@ -1 +1,2 @@\n--- old text\n+++ new text\n+second line\n",
    ));
    assert_eq!(files[0].path, "place b/file");
    assert_eq!((files[0].added, files[0].removed), (0, 0));
    assert_eq!(files[1].path, "a\\nfile");
    assert_eq!((files[1].added, files[1].removed), (2, 1));
}
