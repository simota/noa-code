use super::*;

#[derive(PartialEq)]
pub(super) struct PreviewLayout {
    pub(super) width: usize,
    pub(super) color: bool,
    pub(super) markdown: Option<Markdown>,
}

#[derive(Default)]
pub(super) struct Preview {
    layout: Option<PreviewLayout>,
    source: String,
    markdown: Option<Markdown>,
    rows: Vec<String>,
}

impl Preview {
    pub(super) fn last_rows(
        &mut self,
        pending: &str,
        layout: PreviewLayout,
        limit: usize,
    ) -> Vec<String> {
        if self.layout.as_ref() != Some(&layout) || !pending.starts_with(&self.source) {
            *self = Self {
                markdown: layout.markdown.clone(),
                layout: Some(layout),
                ..Self::default()
            };
        }
        let Some(&PreviewLayout { width, color, .. }) = self.layout.as_ref() else {
            return Vec::new();
        };
        let fresh = &pending[self.source.len()..];
        let complete = &fresh[..fresh.rfind('\n').map_or(0, |end| end + 1)];
        let settled = self
            .markdown
            .as_ref()
            .map_or(complete.len(), |markdown| markdown.settled_end(complete));
        let (settled, tail) = fresh.split_at(settled);
        self.rows
            .extend(screen_rows(settled, &mut self.markdown, width, color));
        self.source.push_str(settled);
        let tail = screen_rows(tail, &mut self.markdown.clone(), width, color);
        let earlier = limit.saturating_sub(tail.len()).min(self.rows.len());
        let skipped = tail.len().saturating_sub(limit);
        self.rows[self.rows.len() - earlier..]
            .iter()
            .cloned()
            .chain(tail.into_iter().skip(skipped))
            .collect()
    }
}

fn screen_rows(
    text: &str,
    markdown: &mut Option<Markdown>,
    width: usize,
    color: bool,
) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let lines: Vec<_> = text
        .strip_suffix('\n')
        .unwrap_or(text)
        .split('\n')
        .collect();
    lines
        .iter()
        .enumerate()
        .flat_map(|(index, line)| {
            if let Some(markdown) = markdown {
                markdown.measure_table(&lines[index..], width);
                return markdown.rows(line, width, color);
            }
            render::wrap(&render::cells(line, render::Style::PLAIN), width, &[], &[])
        })
        .flat_map(|row| {
            if render::cells_width(&row) > width {
                render::wrap(&row, width, &[], &[])
            } else {
                vec![row]
            }
        })
        .map(|row| render::plain(&row))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINES: [&str; 9] = [
        "",
        "plain words that wrap",
        "- **item** with ~~old~~ `code`",
        "| a | longer cell value |",
        "|---|---|",
        "| much longer first cell | b |",
        "```",
        "  | indented | row |",
        "# 見出し\r",
    ];

    fn whole_reply_rows(pending: &str, layout: &PreviewLayout) -> Vec<String> {
        let (width, color) = (layout.width, layout.color);
        let mut markdown = layout.markdown.clone();
        let body = pending.strip_suffix('\n').unwrap_or(pending);
        let lines: Vec<_> = body.split('\n').collect();
        let mut rows = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let wrapped = match &mut markdown {
                Some(markdown) => {
                    markdown.measure_table(&lines[index..], width);
                    markdown.rows(line, width, color)
                }
                None => render::wrap(&render::cells(line, render::Style::PLAIN), width, &[], &[]),
            };
            for row in wrapped {
                if render::cells_width(&row) > width {
                    rows.extend(render::wrap(&row, width, &[], &[]));
                } else {
                    rows.push(row);
                }
            }
        }
        rows.iter().map(|row| render::plain(row)).collect()
    }

    fn layout(width: usize, color: bool, markdown: Option<(bool, Option<usize>)>) -> PreviewLayout {
        PreviewLayout {
            width,
            color,
            markdown: markdown.map(|(reply, max)| {
                let mut markdown = Markdown::with_strike(true);
                markdown.max_prose_width = max;
                if reply {
                    markdown.begin_reply();
                }
                markdown
            }),
        }
    }

    fn assert_frame(
        preview: &mut Preview,
        pending: &str,
        layout: impl Fn() -> PreviewLayout,
        limit: usize,
    ) {
        let whole = whole_reply_rows(pending, &layout());
        let expected = &whole[whole.len().saturating_sub(limit)..];
        let shown = preview.last_rows(pending, layout(), limit);
        assert_eq!(shown, expected, "limit {limit}, pending {pending:?}");
    }

    struct Random(u64);

    impl Random {
        fn below(&mut self, bound: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % bound as u64) as usize
        }
    }

    #[test]
    fn every_short_reply_previews_like_a_whole_redraw_while_it_arrives() {
        fn extend(preview_source: &mut Vec<usize>, depth: usize) {
            if depth == 0 {
                let mut preview = Preview::default();
                let mut pending = String::new();
                for &line in &*preview_source {
                    let (start, end) = LINES[line].split_at(LINES[line].floor_char_boundary(3));
                    for piece in [start, end, "\n"] {
                        pending.push_str(piece);
                        if !pending.is_empty() {
                            let layout = || layout(24, true, Some((true, None)));
                            assert_frame(&mut preview, &pending, layout, usize::MAX);
                        }
                    }
                }
                return;
            }
            for line in 0..LINES.len() {
                preview_source.push(line);
                extend(preview_source, depth - 1);
                preview_source.pop();
            }
        }
        extend(&mut Vec::new(), 4);
    }

    #[test]
    fn random_replies_preview_like_a_whole_redraw_across_resizes_and_restarts() {
        let mut settled_tables = 0;
        for seed in 1..=300 {
            let mut random = Random(0x9E37_79B9_7F4A_7C15 ^ seed);
            let mut text = String::new();
            for _ in 0..random.below(12) {
                let line = LINES[random.below(LINES.len())];
                let repeats = if line.contains('|') && random.below(4) == 0 {
                    37 + random.below(6)
                } else {
                    1 + random.below(2)
                };
                text.push_str(&format!("{line}\n").repeat(repeats));
            }
            text.push_str(LINES[random.below(LINES.len())]);
            let mut preview = Preview::default();
            let mut shape = (24, true, Some((true, None)));
            let mut start = 0;
            let mut end = 0;
            while end < text.len() {
                end = text.ceil_char_boundary(end + 1 + random.below(60));
                match random.below(12) {
                    0 => shape.0 = [1, 7, 8, 24, 61][random.below(5)],
                    1 => shape.1 = !shape.1,
                    2 => {
                        shape.2 = [
                            None,
                            Some((false, None)),
                            Some((true, None)),
                            Some((true, Some(15))),
                        ][random.below(4)];
                    }
                    3 => start = text.floor_char_boundary(random.below(end)),
                    _ => {}
                }
                let (width, color, markdown) = shape;
                let limit = [1, 5, 40, usize::MAX][random.below(4)];
                let pending = &text[start..end];
                assert_frame(
                    &mut preview,
                    pending,
                    || layout(width, color, markdown),
                    limit,
                );
                settled_tables += usize::from(preview.source.lines().count() >= 40);
            }
        }
        assert!(settled_tables > 100, "{settled_tables}");
    }

    #[test]
    fn held_replies_commit_the_rows_they_previewed() {
        for seed in 1..=200 {
            let mut random = Random(0x9E37_79B9_7F4A_7C15 ^ seed);
            let mut text = String::from("team/app#1\n");
            for _ in 0..random.below(9) {
                text.push_str(LINES[random.below(LINES.len())]);
                text.push('\n');
            }
            text.push_str(LINES[random.below(LINES.len())]);
            let line = ResponseLine::markdown();
            line.set_issue_host(issue_links::Host::new("github.com".into()));
            line.begin_reply();
            let mut out = Vec::new();
            line.append(&mut out, &text).unwrap();
            assert!(out.is_empty());
            let previewed = line.visible_rows(render::columns(), usize::MAX);
            line.finish_to(&mut out, true).unwrap();
            let committed = String::from_utf8(out).unwrap();
            let committed = crate::tui::mouse::plain_row(&committed);
            assert_eq!(committed, previewed.join("\r\n") + "\r\n", "{text:?}");
        }
    }

    #[test]
    fn a_held_reply_lays_out_a_hundredth_of_what_whole_redraws_would() {
        let section = [
            "## Section with a heading",
            "",
            "A paragraph explains **one change** in `module` and why the earlier behaviour was not enough.",
            "- an item keeps the order of events and mentions `value` so that several spans are styled",
            "| name | meaning |",
            "|---|---|",
            "| `row` | the first value, which wraps inside its own column on narrow terminals |",
            "",
            "```rust",
            "fn section(input: &str) -> usize { input.len() }",
            "```",
        ];
        let mut reply = String::from("This continues team/app#42.");
        for line in section.iter().cycle().take(989) {
            reply.push('\n');
            reply.push_str(line);
        }
        let frames = || {
            (20..reply.len())
                .step_by(20)
                .map(|end| &reply[..reply.floor_char_boundary(end)])
        };
        let layout = || layout(100, true, Some((true, None)));
        let mut preview = Preview::default();
        let (mut whole, mut laid_out) = (0, 0);
        let started = Instant::now();
        for pending in frames() {
            let settled = preview.source.len();
            preview.last_rows(pending, layout(), 34);
            whole += pending.len();
            laid_out += pending.len() - settled;
        }
        let incremental = started.elapsed();
        assert!(whole > 100 * laid_out, "{whole} and {laid_out} bytes");
        if cfg!(debug_assertions) {
            return;
        }
        let started = Instant::now();
        for pending in frames() {
            whole_reply_rows(pending, &layout());
        }
        let redrawn = started.elapsed();
        println!(
            "{} frames: whole {redrawn:?}, preview {incremental:?}, ratio {:.0}",
            frames().count(),
            redrawn.as_secs_f64() / incremental.as_secs_f64()
        );
    }
}
