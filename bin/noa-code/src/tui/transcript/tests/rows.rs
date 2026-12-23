use crate::tui::issue_links;
use crate::tui::transcript::Transcript;
use crate::tui::transcript::rows::TranscriptRow;
use crate::tui::transcript::wrap::{wrap, wrap_display_lines, wrap_linked};

#[test]
fn formatted_replies_render_markdown_and_preserve_code_and_link_positions() {
    let text = "## 結果\n- **確認** `src/main.rs`\n> 引用\n[資料](https://example.org/docs)\n```rust\n// **raw**\n```";
    let targets = crate::tui::file_preview::references(
        text,
        &[],
        crate::tui::file_preview::Links {
            enabled: true,
            files: true,
            ..Default::default()
        },
    );
    let mut rows = Vec::new();
    TranscriptRow::reply(text, 40, &mut rows, (&[], &targets), false, None, None);
    let visible: Vec<_> = rows
        .iter()
        .map(|row| crate::tui::mouse::plain_row(&row.text))
        .collect();
    assert_eq!(
        visible,
        [
            "結果",
            "• 確認 src/main.rs",
            "│ 引用",
            "資料",
            "╭─ rust",
            "// **raw**",
            "╰─"
        ]
    );
    assert!(rows[1].text.contains("\x1b[1m"));
    assert_eq!(rows[1].links[0].cells, 7..18);
    assert_eq!(rows[3].links[0].cells, 0..4);
    assert!(rows[3].links[0].target.web().is_some());
    rows.clear();
    TranscriptRow::reply(text, 40, &mut rows, (&[], &targets), true, None, None);
    assert_eq!(crate::tui::mouse::plain_row(&rows[0].text), "## 結果");
}

#[test]
fn formatted_tables_align_wide_text_and_keep_links_across_rows() {
    let text = "| 項目 | 内容 |\n| --- | --- |\n| **実行** | `src/main.rs` |";
    let targets = crate::tui::file_preview::references(
        text,
        &[],
        crate::tui::file_preview::Links {
            enabled: true,
            files: true,
            ..Default::default()
        },
    );
    let mut rows = Vec::new();
    TranscriptRow::reply(text, 21, &mut rows, (&[], &targets), false, None, None);
    let visible: Vec<_> = rows
        .iter()
        .map(|row| crate::tui::mouse::plain_row(&row.text))
        .collect();
    assert_eq!(visible[1], "├─────────┼─────────┤");
    assert!(
        visible
            .iter()
            .all(|s| unicode_width::UnicodeWidthStr::width(s.as_ref()) == 21)
    );
    assert!(rows[2..].iter().all(|row| row.links[0].cells.start == 12));
}

#[test]
fn reply_headings_keep_their_color_across_wraps_and_leave_code_alone() {
    let text = "## 実行結果一覧\n本文\n```\n# note\n```\n#123";
    let mut rows = Vec::new();
    TranscriptRow::wrap_with_links(text, 9, None, &mut rows, (&[], &[], true), None, None);
    assert_eq!(rows[0].text, "## 実行結");
    assert_eq!(rows[1].text, "果一覧");
    assert!(
        rows[..2]
            .iter()
            .all(|row| row.foreground == Some(crossterm::style::Color::Cyan))
    );
    assert!(rows[2..].iter().all(|row| row.foreground.is_none()));
}

#[test]
fn reply_code_blocks_are_colored_by_language_and_prose_stays_plain() {
    let text = "Use this:\n```rust\nlet x = 1\n```\nDone\n";
    let mut rows = Vec::new();
    TranscriptRow::wrap_with_links(text, 80, None, &mut rows, (&[], &[], true), None, None);
    assert!(!rows[0].text.contains('\x1b'));
    assert!(rows[2].text.contains('\x1b'), "{:?}", rows[2].text);
    assert!(rows[2].text.ends_with("\x1b[39m"));
    assert_eq!(crate::tui::mouse::plain_row(&rows[2].text), "let x = 1");
    assert!(!rows[4].text.contains('\x1b'));
    let mut plain = Vec::new();
    TranscriptRow::wrap_with_links(text, 80, None, &mut plain, (&[], &[], false), None, None);
    assert!(plain.iter().all(|row| !row.text.contains('\x1b')));
}

#[test]
fn reply_rows_drop_strikethrough_markers_only_when_the_terminal_supports_it() {
    let text = "keep ~~old~~ new\n";
    let mut rows = Vec::new();
    TranscriptRow::wrap_with_links(text, 80, None, &mut rows, (&[], &[], true), None, None);
    let expected = if crate::tui::terminal_options::options().strikethrough {
        "keep \x1b[9mold\x1b[29m new"
    } else {
        "keep ~~old~~ new"
    };
    assert_eq!(rows[0].text, expected);
    let mut tool = Vec::new();
    TranscriptRow::wrap_with_links(text, 80, None, &mut tool, (&[], &[], false), None, None);
    assert_eq!(tool[0].text, "keep ~~old~~ new");
}

#[test]
fn help_view_keeps_each_command_whole_at_narrow_widths() {
    let commands: Vec<String> = crate::tui::command_help("commands", true)
        .split_whitespace()
        .filter(|word| word.starts_with('/'))
        .map(str::to_owned)
        .collect();
    for width in [40, 60] {
        let help = Transcript::help_at("commands", true, width);
        let body = &help.sections[0].body;
        assert!(
            body.lines()
                .all(|row| unicode_width::UnicodeWidthStr::width(row) <= width),
            "{width}"
        );
        let words: Vec<&str> = body
            .split_whitespace()
            .filter(|word| word.starts_with('/'))
            .collect();
        assert_eq!(words, commands, "{width}");
    }
}

#[test]
fn transcript_wraps_wide_characters_and_expands_tabs_to_fit() {
    let mut lines = Vec::new();
    wrap("日a\tb\n語\nlast", 4, None, &mut lines);
    assert_eq!(
        lines.into_iter().map(|line| line.0).collect::<Vec<_>>(),
        ["日a", "    ", "b", "語", "last",]
    );
}

#[test]
fn prose_rows_fill_the_last_column_and_start_the_next_row_with_a_word() {
    let mut rows = Vec::new();
    wrap_display_lines(
        [(
            "Prose begins with a series of words that should end.",
            40,
            true,
        )]
        .into_iter(),
        None,
        &mut rows,
        &[],
    );
    assert_eq!(
        rows.into_iter().map(|row| row.0).collect::<Vec<_>>(),
        ["Prose begins with a series of words that", "should end."]
    );
}

#[test]
fn issue_links_close_at_a_wrapped_row_and_resume_on_the_next_row() {
    let host = issue_links::Host::new("github.com".into()).unwrap();
    let mut rows = Vec::new();
    let reference = "team/app#42!";
    wrap_linked(
        reference,
        8,
        None,
        &mut rows,
        &host.references(reference),
        None,
    );
    let open = "\x1b]8;;https://github.com/team/app/issues/42\x1b\\";
    assert_eq!(
        rows,
        [
            (format!("{open}team/app{}", issue_links::END_LINK), None),
            (format!("{open}#42{}!", issue_links::END_LINK), None),
        ]
    );
}
