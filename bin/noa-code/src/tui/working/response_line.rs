use super::*;

#[derive(Clone, Default)]
pub struct ResponseLine(Arc<Mutex<ResponseBuffer>>);

#[derive(Default)]
struct ResponseBuffer {
    pub(super) pending: String,
    host: Option<issue_links::Host>,
    pub(super) reply: Option<Reply>,
    pub(super) prose: Option<prose::Layout>,
    pub(super) markdown: Option<Markdown>,
    fences: Option<crate::tui::syntax::Fences>,
    code_colors: bool,
    pub(super) strike: bool,
}

#[derive(Default)]
struct Reply {
    pub(super) text: String,
    characters: usize,
    newlines: usize,
    delayed: bool,
}

impl ResponseLine {
    pub(crate) fn begin_reply(&self) {
        if let Some(markdown) = &mut self.0.lock().expect("response line lock").markdown {
            markdown.begin_reply();
        }
    }

    pub fn markdown() -> Self {
        Self(Arc::new(Mutex::new(ResponseBuffer {
            markdown: Some(Markdown::default()),
            ..ResponseBuffer::default()
        })))
    }

    pub(crate) fn set_max_prose_width(&self, width: Option<usize>) {
        self.0.lock().expect("response line lock").prose = width.map(prose::Layout::new);
    }

    pub(crate) fn set_markdown_styles(&self, code_colors: bool, strike: bool) {
        let mut buffer = self.0.lock().expect("response line lock");
        buffer.code_colors = code_colors;
        buffer.strike = strike;
        buffer.fences = ((code_colors || strike) && crate::tui::colors_enabled())
            .then(crate::tui::syntax::Fences::new);
        let strike = strike && crate::tui::colors_enabled();
        if let Some(markdown) = &mut buffer.markdown {
            *markdown = Markdown::with_strike(strike);
        }
    }

    pub(crate) fn max_prose_width(&self) -> Option<usize> {
        self.0
            .lock()
            .expect("response line lock")
            .prose
            .as_ref()
            .map(prose::Layout::max)
    }

    pub(crate) fn set_issue_host(&self, host: Option<issue_links::Host>) {
        let mut buffer = self.0.lock().expect("response line lock");
        buffer.reply = host.as_ref().map(|_| Reply::default());
        buffer.host = host;
    }

    pub(crate) fn buffered(&self) -> bool {
        let buffer = self.0.lock().expect("response line lock");
        buffer.host.is_some() || buffer.prose.is_some()
    }

    pub fn append(&self, out: &mut impl Write, text: &str) -> io::Result<()> {
        let mut buffer = self.0.lock().expect("response line lock");
        let ResponseBuffer {
            pending,
            reply,
            prose,
            markdown,
            fences,
            code_colors,
            strike,
            ..
        } = &mut *buffer;
        let styles = (*code_colors, *strike);
        let mut end = text.rfind('\n').map_or(0, |end| pending.len() + end + 1);
        pending.push_str(text);
        if let Some(current) = reply {
            current.characters += text.chars().count();
            current.newlines += text.bytes().filter(|&byte| byte == b'\n').count();
            current.text.push_str(text);
            let lines = current.newlines + usize::from(!current.text.ends_with('\n'));
            if issue_links::over_limit(current.characters, lines) {
                *reply = None;
                if end == 0 {
                    end = pending.rfind('\n').map_or(0, |end| end + 1);
                }
            } else if current.delayed || issue_links::has_reference(&pending[..end]) {
                current.delayed = true;
                return Ok(());
            }
        }
        if let Some(markdown) = markdown {
            end = markdown.settled_end(&pending[..end]);
        }
        if prose.is_some() && markdown.is_none() && end != 0 {
            let last = pending[..end - 1].rfind('\n').map_or(0, |index| index + 1);
            if prose::has_table_pipe(&pending[last..end]) {
                end = last;
            }
        }
        if end != 0 {
            if let Some(markdown) = markdown {
                let max = prose.as_ref().map(prose::Layout::max);
                let code = (*code_colors).then_some(fences.as_mut()).flatten();
                write_rendered(out, &pending[..end], markdown, code, None, max)?;
            } else if let Some(layout) = prose {
                write_prose(out, layout, pending, end, &[])?;
            } else {
                write_lines(out, &pending[..end], fences.as_mut(), styles)?;
            }
            pending.drain(..end);
        }
        Ok(())
    }

    pub fn finish(&self) {
        let _ = self.finish_to(&mut io::stdout(), false);
    }

    pub(crate) fn finish_reply(&self) {
        if self.buffered() {
            let _ = self.finish_to(&mut io::stdout(), true);
        }
    }

    pub fn reset(&self) {
        let mut buffer = self.0.lock().expect("response line lock");
        let strike = buffer.strike && crate::tui::colors_enabled();
        if let Some(markdown) = &mut buffer.markdown {
            *markdown = Markdown::with_strike(strike);
        }
        if buffer.fences.is_some() {
            buffer.fences = Some(crate::tui::syntax::Fences::new());
        }
    }

    pub(super) fn finish_to(&self, out: &mut impl Write, complete: bool) -> io::Result<()> {
        let mut buffer = self.0.lock().expect("response line lock");
        let pending = std::mem::take(&mut buffer.pending);
        let ResponseBuffer {
            host,
            reply,
            prose,
            markdown,
            fences,
            code_colors,
            ..
        } = &mut *buffer;
        if let Some(markdown) = markdown {
            let linked = host.as_ref().filter(|_| complete && reply.is_some());
            let max = prose.as_ref().map(prose::Layout::max);
            let code = (*code_colors).then_some(fences.as_mut()).flatten();
            let result = write_rendered(out, &pending, markdown, code, linked, max);
            *reply = host.as_ref().map(|_| Reply::default());
            result?;
            return out.flush();
        }
        if let Some(layout) = prose {
            let mut references = Vec::new();
            if complete && let (Some(host), Some(reply)) = (&*host, &*reply) {
                let start = reply.text.len() - pending.len();
                references = host.references(&reply.text);
                references.retain(|reference| reference.span.start >= start);
                for reference in &mut references {
                    reference.span = reference.span.start - start..reference.span.end - start;
                }
            }
            let result = write_prose(out, layout, &pending, pending.len(), &references);
            layout.reset();
            *reply = host.as_ref().map(|_| Reply::default());
            return result;
        }
        let rendered = if complete && let (Some(host), Some(reply)) = (&*host, &*reply) {
            host.decorate_tail(&reply.text, reply.text.len() - pending.len())
        } else {
            pending
        };
        *reply = host.as_ref().map(|_| Reply::default());
        if !rendered.is_empty() {
            let styles = (buffer.code_colors, buffer.strike);
            write_lines(out, &rendered, buffer.fences.as_mut(), styles)?;
            if !rendered.ends_with('\n') {
                write!(out, "\r\n")?;
            }
        }
        if buffer.fences.is_some() {
            buffer.fences = Some(crate::tui::syntax::Fences::new());
        }
        out.flush()
    }

    pub(in crate::tui) fn visible_rows(&self, width: usize, limit: usize) -> Vec<String> {
        let buffer = self.0.lock().expect("response line lock");
        let pending = &buffer.pending;
        if limit == 0 || pending.is_empty() {
            return Vec::new();
        }
        if buffer.markdown.is_none()
            && let Some(mut layout) = buffer.prose
        {
            let mut rows = Vec::new();
            transcript::wrap_display_lines(layout.lines(pending, width), None, &mut rows, &[]);
            return rows
                .drain(rows.len().saturating_sub(limit)..)
                .map(|(row, _)| row)
                .collect();
        }
        let body = pending.strip_suffix('\n').unwrap_or(pending);
        let mut markdown = buffer.markdown.clone();
        if let Some(markdown) = &mut markdown {
            markdown.max_prose_width = buffer.prose.as_ref().map(prose::Layout::max);
        }
        let lines: Vec<_> = body.split('\n').collect();
        let rows: Vec<String> = lines
            .iter()
            .enumerate()
            .flat_map(|(index, line)| {
                if let Some(markdown) = &mut markdown {
                    markdown.measure_table(&lines[index..], width);
                    return markdown.rows(line, width, render::color_enabled());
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
            .collect();
        rows[rows.len().saturating_sub(limit)..].to_vec()
    }
}

#[test]
fn streaming_reply_previews_match_committed_markdown_without_advancing_it() {
    let line = ResponseLine::markdown();
    line.begin_reply();
    let mut log = Vec::new();
    let (heading, item) = if render::color_enabled() {
        ("● 結果", "  • 成功")
    } else {
        ("● ## 結果", "  - **成功**")
    };
    line.append(&mut log, "## 結果").unwrap();
    assert_eq!(line.visible_rows(40, 2), [heading]);
    assert_eq!(line.visible_rows(40, 2), [heading]);
    line.append(&mut log, "\n- **成功**").unwrap();
    assert_eq!(line.visible_rows(40, 2), [item]);
    line.finish_to(&mut log, true).unwrap();
    let text = String::from_utf8(log).unwrap();
    assert_eq!(
        crate::tui::mouse::plain_row(&text),
        format!("{heading}\r\n{item}\r\n")
    );
}

fn write_rendered(
    out: &mut impl Write,
    text: &str,
    markdown: &mut Markdown,
    mut code: Option<&mut crate::tui::syntax::Fences>,
    host: Option<&issue_links::Host>,
    max: Option<usize>,
) -> io::Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    let width = render::columns();
    markdown.max_prose_width = max;
    let color = render::color_enabled();
    let lines: Vec<_> = text
        .strip_suffix('\n')
        .unwrap_or(text)
        .split('\n')
        .collect();
    for (index, &line) in lines.iter().enumerate() {
        markdown.measure_table(&lines[index..], width);
        let grammar = code
            .as_mut()
            .and_then(|fences| fences.code(line))
            .filter(|_| color);
        if let Some(grammar) = grammar {
            markdown.rows(line, width, color);
            let painted = crate::tui::syntax::paint(
                line.trim_end(),
                0,
                grammar,
                crossterm::style::Color::Reset,
            );
            write!(out, "{}{painted}\r\n", markdown.code_indent(width))?;
            continue;
        }
        let Some(host) = host else {
            for row in markdown.line(line, width, color) {
                write!(out, "{row}\r\n")?;
            }
            continue;
        };
        let prose = !markdown.in_code();
        let rows = markdown.rows(line, width, color);
        for row in rows {
            let links = if prose && !markdown.in_code() {
                row_links(host, &row)
            } else {
                Vec::new()
            };
            write!(out, "{}\r\n", render::linked(&row, color, &links))?;
        }
    }
    Ok(())
}

fn row_links(
    host: &issue_links::Host,
    row: &[render::Cell],
) -> Vec<(std::ops::Range<usize>, String)> {
    let plain = render::plain(row);
    let index = |byte: usize| plain[..byte].chars().count();
    host.references(&plain)
        .into_iter()
        .map(|link| (index(link.span.start)..index(link.span.end), link.url))
        .collect()
}

fn write_lines(
    out: &mut impl Write,
    text: &str,
    fences: Option<&mut crate::tui::syntax::Fences>,
    (code_colors, strike): (bool, bool),
) -> io::Result<()> {
    let Some(fences) = fences else {
        return write!(out, "{}", text.replace('\n', "\r\n"));
    };
    for line in text.split_inclusive('\n') {
        let content = line.strip_suffix('\n').unwrap_or(line);
        let grammar = fences.code(content);
        let struck = (strike && !fences.open())
            .then(|| crate::tui::syntax::strike_text(content))
            .flatten();
        match (grammar.filter(|_| code_colors), struck) {
            (Some(grammar), _) => {
                let painted =
                    crate::tui::syntax::paint(content, 0, grammar, crossterm::style::Color::Reset);
                write!(out, "{painted}")?;
            }
            (None, Some(struck)) => write!(out, "{struck}")?,
            (None, None) => write!(out, "{content}")?,
        }
        if line.ends_with('\n') {
            write!(out, "\r\n")?;
        }
    }
    Ok(())
}

fn write_prose(
    out: &mut impl Write,
    layout: &mut prose::Layout,
    pending: &str,
    end: usize,
    references: &[issue_links::Reference],
) -> io::Result<()> {
    let width = crossterm::terminal::size()
        .ok()
        .map(|(width, _)| usize::from(width))
        .filter(|&width| width > 0)
        .unwrap_or(usize::MAX);
    let count = pending[..end].split_inclusive('\n').count();
    let mut rows = Vec::new();
    transcript::wrap_display_lines(
        layout.lines(pending, width).take(count),
        None,
        &mut rows,
        references,
    );
    for (row, _) in rows {
        write!(out, "{row}\r\n")?;
    }
    Ok(())
}
