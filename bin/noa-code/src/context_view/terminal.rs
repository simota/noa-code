use std::fmt::Write as _;
use std::io;

use crossterm::style::Color;
use serde_json::Value;

use super::capacity::{Capacity, Category, percent};
use crate::tui::safe_text;

pub(crate) struct TerminalGrid {
    bands: Vec<(u64, char, Color)>,
    max: u64,
}

const CONTEXT_MARKS: [(char, Color); 7] = [
    ('▉', Color::Blue),
    ('■', Color::Cyan),
    ('◆', Color::Magenta),
    ('▲', Color::Yellow),
    ('●', Color::Green),
    ('░', Color::DarkGrey),
    ('·', Color::Grey),
];

impl TerminalGrid {
    fn new(capacity: &Capacity) -> Self {
        let (used, remaining) = capacity.categories.split_at(5);
        let buffer = &remaining[0];
        let mut bands = Vec::new();
        let occupied = capacity.total.min(capacity.max);
        let classified = used
            .iter()
            .map(|category| category.2)
            .fold(0, u64::saturating_add);
        let denominator = u128::from(classified.max(capacity.total).max(1));
        let mut tokens = 0u64;
        for (category, (mark, color)) in used.iter().zip(CONTEXT_MARKS) {
            tokens = tokens.saturating_add(category.2);
            let boundary = u128::from(tokens) * u128::from(occupied) / denominator;
            bands.push((boundary as u64, mark, color));
        }
        bands.push((occupied, '+', Color::White));
        let (free, free_color) = CONTEXT_MARKS[6];
        let (reserved, reserved_color) = CONTEXT_MARKS[5];
        bands.push((
            capacity.max.saturating_sub(buffer.2).max(occupied),
            free,
            free_color,
        ));
        bands.push((capacity.max, reserved, reserved_color));
        Self {
            bands,
            max: capacity.max,
        }
    }

    pub(crate) fn write_rows(
        &self,
        width: usize,
        rows: &mut Vec<(String, Option<Color>)>,
    ) -> io::Result<()> {
        const ROWS: usize = 5;
        let columns = width.min(20);
        let mut bands = self.bands.iter().peekable();
        for line in 0..ROWS {
            let mut row = Vec::new();
            for column in 0..columns {
                let cell = line * columns + column;
                let offset = self.max * cell as u64 / (ROWS * columns) as u64;
                while bands.peek().is_some_and(|(end, _, _)| offset >= *end) {
                    bands.next();
                }
                let &&(_, mark, color) = bands.peek().expect("grid capacity covers each cell");
                crate::tui::label(&mut row, mark.encode_utf8(&mut [0; 4]), color)?;
            }
            rows.push((String::from_utf8(row).expect("UTF-8 grid row"), None));
        }
        Ok(())
    }
}

pub(crate) struct TerminalReport {
    pub(crate) summary: String,
    pub(crate) body: String,
    pub(crate) grid: TerminalGrid,
}

impl TerminalReport {
    pub(super) fn new(capacity: &Capacity, all: bool, provisional: bool, estimated: bool) -> Self {
        let mut summary = format!(
            "{} / {} tokens used ({}%)",
            capacity.total,
            capacity.max,
            percent(capacity.total, capacity.max)
        );
        if provisional {
            summary.push_str("\nCapacity is provisional until a model is selected.");
        }
        if estimated {
            summary.push_str("\nToken usage is estimated from local context.");
        }
        if capacity.total > capacity.max {
            writeln!(
                summary,
                "\nOver the context window by {} tokens. Use /compact to free space.",
                capacity.total - capacity.max
            )
            .expect("write to String");
        }
        let mut body = String::new();
        for (Category(_, name, tokens, _, kind), (mark, _)) in
            capacity.categories.iter().zip(CONTEXT_MARKS)
        {
            if *tokens != 0 || *kind == "free" {
                let estimate = if *kind == "used" { " estimated" } else { "" };
                writeln!(body, "{mark} {name}: {tokens}{estimate} tokens")
                    .expect("write to String");
            }
        }
        let classified = capacity.categories[..5]
            .iter()
            .map(|category| category.2)
            .fold(0, u64::saturating_add);
        if capacity.total > classified {
            writeln!(
                body,
                "+ Other context: {} tokens",
                capacity.total - classified
            )
            .expect("write to String");
        }
        if capacity.categories[3].2 >= capacity.max.div_ceil(20) {
            body.push_str("Review large instruction files with /memory.\n");
        }
        if capacity.categories[2].2 >= capacity.max.div_ceil(20) {
            body.push_str("Review context-heavy tool definitions with /mcp.\n");
        }
        if !all {
            body.push_str("Use /context all to show the per-item breakdown.\n");
        }
        Self {
            summary,
            body,
            grid: TerminalGrid::new(capacity),
        }
    }

    pub(super) fn append_tools(&mut self, mcp: &[Value], calls: &Value) {
        for tool in mcp {
            if let (Some(name), Some(tokens)) = (tool["name"].as_str(), tool["tokens"].as_u64()) {
                writeln!(self.body, "{}: {tokens} estimated tokens", safe_text(name))
                    .expect("write to String");
            }
        }
        for tool in calls.as_array().into_iter().flatten() {
            if let (Some(name), Some(call), Some(result)) = (
                tool["name"].as_str(),
                tool["callTokens"].as_u64(),
                tool["resultTokens"].as_u64(),
            ) {
                writeln!(
                    self.body,
                    "{}: {call} call / {result} result tokens",
                    safe_text(name)
                )
                .expect("write to String");
            }
        }
    }

    pub(super) fn append_memory_files(&mut self, files: &[Value]) {
        if files.is_empty() {
            return;
        }
        self.body.push_str("\nInstruction files:\n");
        for file in files {
            if let (Some(path), Some(tokens)) = (file["path"].as_str(), file["tokens"].as_u64()) {
                writeln!(
                    self.body,
                    "- {} · {tokens} estimated tokens",
                    safe_text(path)
                )
                .expect("write to String");
            }
        }
    }

    pub(crate) fn from_summary(data: &Value, all: bool) -> Option<Self> {
        let capacity = Capacity::from_summary(data)?;
        let mut report = Self::new(&capacity, all, false, data["apiUsage"].is_null());
        let model = safe_text(data["model"].as_str()?);
        writeln!(report.body, "\nModel: {model}").expect("write to String");
        if all {
            report.append_tools(
                data["mcpTools"].as_array().map_or(&[], Vec::as_slice),
                &data["messageBreakdown"]["toolCallsByType"],
            );
            report.append_memory_files(data["memoryFiles"].as_array().map_or(&[], Vec::as_slice));
        }
        Some(report)
    }
}
