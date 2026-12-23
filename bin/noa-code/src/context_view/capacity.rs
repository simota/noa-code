use serde_json::{Value, json};

impl Capacity {
    pub(super) fn new(
        max: u64,
        total: u64,
        counts: Counts,
        buffer: u64,
        auto_compact: bool,
    ) -> Self {
        let categories = [
            Category(
                "system_prompt",
                "System prompt",
                counts.prompt,
                "promptBorder",
                "used",
            ),
            Category(
                "system_tools",
                "System tools",
                counts.system_tools,
                "inactive",
                "used",
            ),
            Category(
                "mcp_tools",
                "MCP tools",
                counts.mcp_tools,
                "suggestion",
                "used",
            ),
            Category(
                "memory_files",
                "Memory files",
                counts.memory,
                "claude",
                "used",
            ),
            Category("messages", "Messages", counts.messages, "text", "used"),
            if auto_compact {
                Category(
                    "autocompact_buffer",
                    "Autocompact buffer",
                    buffer,
                    "inactive",
                    "buffer",
                )
            } else {
                Category(
                    "compact_buffer",
                    "Compact buffer",
                    buffer,
                    "inactive",
                    "buffer",
                )
            },
            Category(
                "free_space",
                "Free space",
                max.saturating_sub(total.saturating_add(buffer)),
                "promptBorder",
                "free",
            ),
        ];
        Self {
            max,
            total,
            categories,
        }
    }

    pub(super) fn from_summary(summary: &Value) -> Option<Self> {
        let max = summary["maxTokens"]
            .as_u64()
            .filter(|max| (1..=u64::from(u32::MAX)).contains(max))?;
        let total = summary["totalTokens"].as_u64()?;
        let categories = summary["categories"].as_array()?;
        let tokens = |id| {
            categories
                .iter()
                .find(|row| row["id"] == id)
                .and_then(|row| row["tokens"].as_u64())
                .unwrap_or_default()
        };
        let counts = Counts {
            prompt: tokens("system_prompt"),
            system_tools: tokens("system_tools"),
            mcp_tools: tokens("mcp_tools"),
            memory: tokens("memory_files"),
            messages: tokens("messages"),
        };
        let auto_compact = summary["isAutoCompactEnabled"] == true;
        let buffer = tokens(if auto_compact {
            "autocompact_buffer"
        } else {
            "compact_buffer"
        });
        Some(Self::new(max, total, counts, buffer, auto_compact))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Counts {
    pub(super) prompt: u64,
    pub(super) system_tools: u64,
    pub(super) mcp_tools: u64,
    pub(super) memory: u64,
    pub(super) messages: u64,
}

impl Counts {
    pub(super) fn total(self) -> u64 {
        [
            self.prompt,
            self.system_tools,
            self.mcp_tools,
            self.memory,
            self.messages,
        ]
        .into_iter()
        .fold(0, u64::saturating_add)
    }
}

pub(super) struct Category(
    pub(super) &'static str,
    pub(super) &'static str,
    pub(super) u64,
    pub(super) &'static str,
    pub(super) &'static str,
);

pub(super) struct Capacity {
    pub(super) max: u64,
    pub(super) total: u64,
    pub(super) categories: [Category; 7],
}

pub(super) fn percent(tokens: u64, max: u64) -> u64 {
    u64::try_from((u128::from(tokens) * 100 + u128::from(max) / 2) / u128::from(max))
        .unwrap_or(u64::MAX)
}

pub(super) fn grid(categories: &[Category; 7], max: u64) -> Vec<Vec<Value>> {
    const COLUMNS: usize = 20;
    const CELLS: usize = 10 * COLUMNS;
    let (free, used) = categories.split_last().expect("free space category");
    let mut cells = Vec::with_capacity(CELLS);
    let cell = |category: &Category, fullness, filled| {
        json!({
            "categoryName":category.1,"tokens":category.2,"color":category.3,
            "percentage":percent(category.2, max),"isFilled":filled,"squareFullness":fullness,
        })
    };
    let (buffer, used) = used.split_last().expect("buffer category");
    let append = |cells: &mut Vec<Value>, category: &Category| {
        let share = category.2 as f64 / max as f64 * CELLS as f64;
        let length = (share.ceil() as usize).min(CELLS - cells.len());
        cells
            .extend((0..length).map(|index| cell(category, (share - index as f64).min(1.0), true)));
    };
    for category in used {
        append(&mut cells, category);
    }
    let buffer_start = cells.len();
    append(&mut cells, buffer);
    cells.splice(
        buffer_start..buffer_start,
        (cells.len()..CELLS).map(|_| cell(free, 0.0, false)),
    );
    cells.chunks(COLUMNS).map(|row| row.to_vec()).collect()
}
