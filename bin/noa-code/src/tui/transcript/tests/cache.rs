use crate::tui::file_preview::{self, Links};
use crate::tui::safe_text;
use crate::tui::transcript::Transcript;
use crate::tui::transcript::fullscreen::{FullscreenScroll, ScrollAction};
use crate::tui::transcript::rows::TranscriptRow;
use crate::tui::transcript::section::Kind;

const REPLY: &str = "## Findings\r\n\
\r\n\
The loop reads `src/main.rs:12` and [the guide](https://example.org/docs) before **acting**.\n\
A very long sentence that keeps going so that it has to wrap across several rows of a narrow pane, with 日本語の文字 mixed in.\n\
\n\
- First item with `crates/noa-code-tools/src/lib.rs`\n\
  - Nested item\x07 with a bell\n\
    ```rust\n\
    fn nested() {}\n\
    ```\n\
1. Numbered\titem\n\
\n\
```rust\n\
fn main() {\n\
\n\
    let path = \"docs/plan.md\"; // **not bold**\n\
}\n\
```\n\
~~~\n\
| not | a table |\n\
~~~\n\
> ```\n\
> quoted fence\n\
> ```\n\
| Step | Time |\n\
|---|---:|\n\
| Walk | 0.19 s |\n\
| Read `README.md` | 0.40 s |\n\
a | b\n\
\n\
    indented code block\n\
after ~~struck~~ text and http://example.com/path.\n\
| lonely | pipes |\n\
no separator follows\n\
Trailing words without a newline src/lib";

fn from_scratch(
    text: &str,
    width: usize,
    full: bool,
    links: Links,
    max: usize,
) -> Vec<TranscriptRow> {
    let text = safe_text(text);
    let targets = file_preview::references(
        &text,
        &[],
        Links {
            streaming: true,
            ..links
        },
    );
    let mut rows = Vec::new();
    TranscriptRow::reply(
        &text,
        width,
        &mut rows,
        (&[], &targets),
        full,
        None,
        Some(max),
    );
    rows
}

fn streamed(transcript: &Transcript, width: usize, full: bool, links: Links) -> Vec<TranscriptRow> {
    let mut rows = Vec::new();
    transcript.append_partial(&mut rows, width, links, full, None);
    rows.remove(0);
    rows
}

#[test]
fn streamed_replies_match_a_full_layout_after_every_delta() {
    let links = Links {
        enabled: true,
        files: true,
        ..Links::default()
    };
    for (width, max_prose_width, full) in
        [(40, None, false), (100, Some(30), false), (24, None, true)]
    {
        let mut transcript = Transcript::default();
        transcript.presentation.max_prose_width = max_prose_width;
        let max = max_prose_width.unwrap_or(width - 1);
        let mut end = 0;
        let mut step = 0;
        while end < REPLY.len() {
            step += 1;
            end = REPLY.ceil_char_boundary(end + 1 + step % 7);
            transcript.partial = REPLY[..end].to_owned();
            let expected = from_scratch(&REPLY[..end], width, full, links, max);
            assert_eq!(
                streamed(&transcript, width, full, links),
                expected,
                "width {width}, prefix {end}"
            );
            let mut scroll = FullscreenScroll {
                links,
                ..FullscreenScroll::default()
            };
            let window = transcript.fullscreen_rows((width, 1000), full, true, &mut scroll);
            assert_eq!(
                window.rows[1..],
                expected,
                "window width {width}, prefix {end}"
            );
        }
    }
}

#[test]
fn streamed_replies_follow_replaced_text_and_layout_changes() {
    let links = Links::default();
    let mut transcript = Transcript {
        partial: REPLY.to_owned(),
        ..Transcript::default()
    };
    streamed(&transcript, 40, false, links);
    let replaced = REPLY.replacen("Findings", "Results", 1);
    transcript.partial = replaced.clone();
    assert_eq!(
        streamed(&transcript, 40, false, links),
        from_scratch(&replaced, 40, false, links, 39)
    );
    assert_eq!(
        streamed(&transcript, 60, true, links),
        from_scratch(&replaced, 60, true, links, 59)
    );
    transcript.partial.clear();
    assert!(streamed(&transcript, 60, true, links).is_empty());
    transcript.partial = "short\n".into();
    assert_eq!(
        streamed(&transcript.clone(), 60, true, links),
        from_scratch("short\n", 60, true, links, 59)
    );
}

fn uncached(transcript: &Transcript) -> Transcript {
    let mut fresh = transcript.clone();
    fresh.section_rows = Default::default();
    fresh.streaming_rows = Default::default();
    fresh
}

fn frame(
    transcript: &Transcript,
    size: (usize, usize),
    scroll: &mut FullscreenScroll,
) -> Vec<TranscriptRow> {
    transcript.fullscreen_rows(size, false, true, scroll).rows
}

#[test]
fn cached_sections_follow_changed_bodies_widths_and_disclosures() {
    let mut transcript = Transcript::default();
    transcript.push(Kind::Prompt, "You", "Explain the project");
    transcript.push(Kind::Reply, "Assistant", REPLY);
    transcript.push(Kind::ToolCall, "read", "src/main.rs");
    transcript.push(Kind::Tool, "read", "fn main() {}\n");
    transcript.register_disclosure(2, 3);
    transcript.push(Kind::ShellRunning, "Shell running", "first line\n");
    let mut scroll = FullscreenScroll {
        disclosure_enabled: true,
        links: Links {
            enabled: true,
            files: true,
            ..Links::default()
        },
        ..FullscreenScroll::default()
    };
    let mut reference = FullscreenScroll {
        disclosure_enabled: true,
        links: scroll.links,
        ..FullscreenScroll::default()
    };
    for size in [(80, 200), (80, 200), (33, 200), (120, 7)] {
        assert_eq!(
            frame(&transcript, size, &mut scroll),
            frame(&uncached(&transcript), size, &mut reference)
        );
    }
    let last = transcript.sections.len() - 1;
    transcript.sections[last].body.push_str("second line\n");
    let grown = frame(&transcript, (120, 200), &mut scroll);
    assert!(grown.iter().any(|row| row.text.contains("second line")));
    assert_eq!(
        grown,
        frame(&uncached(&transcript), (120, 200), &mut reference)
    );
    scroll.toggle_all_disclosures();
    reference.toggle_all_disclosures();
    assert_eq!(
        frame(&transcript, (120, 200), &mut scroll),
        frame(&uncached(&transcript), (120, 200), &mut reference)
    );
    transcript.presentation.max_prose_width = Some(30);
    assert_eq!(
        frame(&transcript, (120, 200), &mut scroll),
        frame(&uncached(&transcript), (120, 200), &mut reference)
    );
}

#[test]
fn section_cache_keeps_only_the_rows_of_recent_frames() {
    let mut transcript = Transcript::default();
    for index in 0..40 {
        transcript.push(Kind::Reply, "Assistant", &format!("Reply {index}\n"));
    }
    let mut scroll = FullscreenScroll::default();
    frame(&transcript, (40, 5), &mut scroll);
    let visible = transcript.section_rows.cached();
    assert!((1..10).contains(&visible), "{visible}");
    scroll.action = ScrollAction::Start;
    frame(&transcript, (40, 5), &mut scroll);
    frame(&transcript, (40, 5), &mut scroll);
    assert!(transcript.section_rows.cached() <= visible + 5);
    assert!(transcript.sections.len() > 3 * transcript.section_rows.cached());
}

#[test]
fn a_collapsed_call_above_its_result_is_dimmed_without_changing_cached_rows() {
    let mut transcript = Transcript::default();
    let input = serde_json::json!({"path": "src/main.rs"});
    transcript.push_tool_call(
        noa_code_core::Role::Assistant,
        ("abc", "read", &input),
        "Assistant",
    );
    transcript.push_tool_result(0, "abc", "one\ntwo", &[], false);
    let mut scroll = FullscreenScroll {
        disclosure_enabled: true,
        ..FullscreenScroll::default()
    };
    for _ in 0..2 {
        let frame = frame(&transcript, (30, 20), &mut scroll);
        assert!(frame[0].text.starts_with("[+]"), "{:?}", frame[0].text);
        assert_eq!(frame[0].foreground, Some(crossterm::style::Color::Grey));
        assert!(frame.len() > 1);
    }
    let mut call = Vec::new();
    transcript.sections[0].append_rows(
        &mut call,
        30,
        crate::tui::transcript::section::Detail {
            expanded: Some(false),
            preview_peers: true,
            ..Default::default()
        },
        &transcript.presentation,
        None,
    );
    assert_eq!(call.len(), 1);
    assert_ne!(call[0].foreground, Some(crossterm::style::Color::Grey));
}

#[test]
fn a_long_streamed_table_keeps_the_columns_of_the_finished_reply() {
    let mut transcript = Transcript::default();
    let row = "| `src/lib.rs` | replaces an unchecked addition with a saturating one | yes |\n";
    let reply = format!(
        "Before\n| File | Change | Ok |\n|---|---|---|\n{}After",
        row.repeat(60)
    );
    for line in reply.split_inclusive('\n') {
        transcript.partial.push_str(line);
        let partial = transcript.partial.clone();
        assert_eq!(
            streamed(&transcript, 70, false, Links::default()),
            from_scratch(&partial, 70, false, Links::default(), 69)
        );
    }
}
