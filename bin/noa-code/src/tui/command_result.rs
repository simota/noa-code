use super::render::{self, Cell, Style};
use super::text::{clip_with_ellipsis, safe_text, strip_terminal_escapes};
use super::{report_text, theme};
use crossterm::style::Color;
use unicode_width::UnicodeWidthStr;

const FAILURE_OPENINGS: [&str; 6] = [
    "Cannot ",
    "Could not ",
    "Failed to ",
    "Invalid ",
    "Unable to ",
    "Unknown ",
];
const COMMAND_MARK: &str = "› ";
const FAILURE_MARK: &str = "✗ ";

fn is_failure(line: &str) -> bool {
    FAILURE_OPENINGS
        .iter()
        .any(|opening| line.starts_with(opening))
}

fn without_error_codes(line: &str) -> String {
    let mut readable = String::with_capacity(line.len());
    let mut rest = line;
    while let Some((before, after)) = rest.split_once(" (os error ") {
        readable.push_str(before);
        match after.split_once(')') {
            Some((code, tail)) if code.bytes().all(|byte| byte.is_ascii_digit()) => rest = tail,
            _ => {
                readable.push_str(" (os error ");
                rest = after;
            }
        }
    }
    readable.push_str(rest);
    readable
}

fn failure_rows(line: &str, width: usize) -> Vec<Vec<Cell>> {
    let mark = render::cells(FAILURE_MARK, Style::color(theme::color(Color::Red)));
    let hang = render::cells("  ", Style::PLAIN);
    let text = render::cells(&without_error_codes(line), Style::PLAIN);
    render::wrap(&text, width, &mark, &hang)
}

fn command_row(command: &str, width: usize) -> Vec<Cell> {
    let command = safe_text(command).replace(['\n', '\t'], " ");
    render::cells(
        &clip_with_ellipsis(&format!("{COMMAND_MARK}{command}"), width),
        Style::color(theme::color(Color::Cyan)),
    )
}

pub(super) fn result_rows(command: &str, body: &str, width: usize) -> Vec<Vec<Cell>> {
    let mut rows = vec![command_row(command, width)];
    rows.extend(body_rows(body, width));
    rows
}

pub(super) fn body_rows(body: &str, width: usize) -> Vec<Vec<Cell>> {
    body.lines()
        .enumerate()
        .flat_map(|(index, line)| {
            if index == 0 {
                outcome_rows(line, width)
            } else {
                report_text::line_rows(line, width)
            }
        })
        .collect()
}

fn outcome_rows(line: &str, width: usize) -> Vec<Vec<Cell>> {
    if is_failure(line) {
        failure_rows(line, width)
    } else {
        report_text::line_rows(line, width)
    }
}

fn copyable_rows(
    line: &str,
    width: usize,
    layout: fn(&str, usize) -> Vec<Vec<Cell>>,
) -> Vec<Vec<Cell>> {
    let wide = line
        .split(' ')
        .find(|word| word.width() > width)
        .and_then(|word| line.split_once(word).map(|parts| (word, parts)));
    let Some((word, (before, after))) = wide else {
        return layout(line, width);
    };
    let mut rows = Vec::new();
    if !before.trim().is_empty() {
        rows.extend(layout(before.trim_end(), width));
    }
    rows.push(render::cells(word, Style::PLAIN));
    if !after.trim().is_empty() {
        rows.extend(copyable_rows(
            after.trim_start(),
            width,
            report_text::line_rows,
        ));
    }
    rows
}

#[derive(Default)]
pub(super) struct ResultLayout {
    command: Option<String>,
    verbatim: bool,
    width: usize,
    color: bool,
    line: Vec<u8>,
    line_released: bool,
    question_left_open: bool,
    outcome_shown: bool,
}

impl ResultLayout {
    pub(super) fn resize(&mut self, columns: u16, color: bool) {
        self.width = usize::from(columns.saturating_sub(1).max(1));
        self.color = color;
    }

    pub(super) fn begin_input(&mut self, input: &str) {
        self.outcome_shown = false;
        self.verbatim = input.starts_with('!');
        self.command = input.starts_with('/').then(|| input.to_owned());
    }

    pub(super) fn holds_partial_line(&self) -> bool {
        !self.line.is_empty()
    }

    pub(super) fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        if self.verbatim {
            return bytes.to_vec();
        }
        let mut output = Vec::with_capacity(bytes.len());
        for &byte in bytes {
            if self.line_released {
                output.push(byte);
                self.line_released = byte != b'\n';
            } else {
                self.line.push(byte);
                if byte == b'\n' {
                    let line = std::mem::take(&mut self.line);
                    self.complete(&line, &mut output);
                }
            }
        }
        output
    }

    pub(super) fn release_escapes(&mut self) -> Vec<u8> {
        let text = String::from_utf8_lossy(&self.line);
        let ends_outside_escape = strip_terminal_escapes(&format!("{text}|")).ends_with('|');
        if text.contains(['\x1b', '\r']) && ends_outside_escape {
            self.release()
        } else {
            Vec::new()
        }
    }

    pub(super) fn release(&mut self) -> Vec<u8> {
        let line = std::mem::take(&mut self.line);
        let mut output = Vec::with_capacity(line.len());
        let text = String::from_utf8_lossy(&line);
        if !is_visible(&text) {
            output.extend(line);
            return output;
        }
        self.introduce(&mut output);
        self.line_released = true;
        if self.verbatim || text.contains(['\x1b', '\r']) {
            output.extend_from_slice(&line);
            return output;
        }
        for row in self.next_rows(&text) {
            self.write_row(&row, &mut output);
        }
        output.pop();
        output.extend(
            text.bytes()
                .rev()
                .take_while(|byte| *byte == b' ')
                .collect::<Vec<_>>(),
        );
        output
    }

    pub(super) fn leave_open_question(&mut self) {
        self.question_left_open = self.line_released;
    }

    pub(super) fn close_open_question(&mut self) -> bool {
        let open = std::mem::take(&mut self.question_left_open) && self.line_released;
        self.line_released &= !open;
        open
    }

    pub(super) fn introduce(&mut self, output: &mut Vec<u8>) {
        if let Some(row) = self.take_command_row() {
            output.extend(format!("\n{row}\n").bytes());
        }
    }

    pub(super) fn take_command_row(&mut self) -> Option<String> {
        let command = self.command.take()?;
        Some(render::styled(
            &command_row(&command, self.width),
            self.color,
        ))
    }

    pub(super) fn write_row(&self, row: &[Cell], output: &mut Vec<u8>) {
        output.extend(render::styled(row, self.color).bytes());
        output.push(b'\n');
    }

    pub(super) fn width(&self) -> usize {
        self.width
    }

    fn complete(&mut self, line: &[u8], output: &mut Vec<u8>) {
        let text = String::from_utf8_lossy(line);
        if is_visible(&text) {
            self.introduce(output);
        }
        let text = text.trim_end_matches('\n');
        if text.contains(['\x1b', '\r']) || text.trim().is_empty() {
            output.extend(line);
            return;
        }
        for row in self.next_rows(text) {
            self.write_row(&row, output);
        }
    }

    fn next_rows(&mut self, line: &str) -> Vec<Vec<Cell>> {
        let layout = if std::mem::replace(&mut self.outcome_shown, true) {
            report_text::line_rows
        } else {
            outcome_rows
        };
        copyable_rows(line, self.width, layout)
    }
}

fn is_visible(text: &str) -> bool {
    !strip_terminal_escapes(text).trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(columns: u16, input: &str) -> ResultLayout {
        let mut layout = ResultLayout::default();
        layout.resize(columns, false);
        layout.begin_input(input);
        layout
    }

    fn text(bytes: Vec<u8>) -> String {
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn a_result_names_its_command_once_and_wraps_whole_words() {
        let mut layout = layout(33, "/add-dir ../nowhere");
        assert_eq!(
            text(layout.push(b"Cannot add directory \"../nowhere\": No such file or directory (os error 2)\nDone\n")),
            "\n› /add-dir ../nowhere\n✗ Cannot add directory\n  \"../nowhere\": No such file or\n  directory\nDone\n"
        );
    }

    #[test]
    fn links_wider_than_the_terminal_stay_in_one_piece() {
        let mut layout = layout(24, "/mcp");
        let link = "https://auth.example.test/authorize?client=1&state=2";
        assert_eq!(
            text(layout.push(format!("Open this URL to sign in: {link} and return\n").as_bytes())),
            format!("\n› /mcp\nOpen this URL to sign\n  in:\n{link}\nand return\n")
        );
    }

    #[test]
    fn only_the_outcome_is_marked_and_report_text_keeps_its_shape() {
        let body = "Unknown task\nFiles changed\nUnknown fields: 2 (os error 2)\nEnd";
        let rows: Vec<_> = result_rows("/tasks show 1", body, 60)
            .iter()
            .map(|row| render::plain(row))
            .collect();
        assert_eq!(
            rows,
            [
                "› /tasks show 1",
                "✗ Unknown task",
                "Files changed",
                "Unknown fields: 2 (os error 2)",
                "End"
            ]
        );
    }

    #[test]
    fn styled_lines_and_terminal_reports_keep_their_bytes() {
        let mut layout = layout(12, "/status");
        assert_eq!(text(layout.push(b"\x1b]0;title\x07")), "");
        assert_eq!(text(layout.release_escapes()), "\x1b]0;title\x07");
        assert_eq!(
            text(layout.push(b"\x1b[36mWorkspace\x1b[0m  a/long/folder\n")),
            "\n› /status\n\x1b[36mWorkspace\x1b[0m  a/long/folder\n"
        );
    }

    #[test]
    fn an_escape_split_between_reads_is_not_released_early() {
        let mut layout = layout(40, "/status");
        assert_eq!(text(layout.push(b"\x1b]0;ti")), "");
        assert_eq!(text(layout.release_escapes()), "");
        layout.push(b"tle\x07");
        assert_eq!(text(layout.release_escapes()), "\x1b]0;title\x07");
        assert_eq!(text(layout.push(b"Ready\n")), "\n› /status\nReady\n");
    }

    #[test]
    fn a_question_without_a_line_ending_is_released_and_stays_on_its_line() {
        let mut layout = layout(40, "/export");
        assert_eq!(text(layout.push(b"File name (Enter cancels): ")), "");
        assert!(layout.holds_partial_line());
        assert_eq!(
            text(layout.release()),
            "\n› /export\nFile name (Enter cancels): "
        );
        assert_eq!(text(layout.push(b"notes.md\nSaved\n")), "notes.md\nSaved\n");
    }

    #[test]
    fn a_question_answered_in_its_own_prompt_keeps_whole_words_and_its_line() {
        let mut layout = layout(24, "/cd sub");
        layout.push(b"Trust this folder and load it? Type yes: ");
        assert_eq!(
            text(layout.release()),
            "\n› /cd sub\nTrust this folder and\n  load it? Type yes: "
        );
        assert!(!layout.close_open_question());
        layout.leave_open_question();
        assert!(layout.close_open_question());
        assert_eq!(text(layout.push(b"Cancelled.\n")), "Cancelled.\n");
    }

    #[test]
    fn shell_output_is_never_rewrapped() {
        let mut layout = layout(8, "! ls");
        let output = b"Cannot rewrap a table  of  columns\n";
        assert_eq!(layout.push(output), output);
    }

    #[test]
    fn error_codes_are_dropped_only_when_they_are_numbers() {
        assert_eq!(
            without_error_codes("No such file (os error 2): a.txt (os error 13)"),
            "No such file: a.txt"
        );
        for line in ["Plain", "text (os error unknown) stays", "cut (os error 2"] {
            assert_eq!(without_error_codes(line), line);
        }
    }
}
