use super::{Composer, SessionSummary};
use crate::tui::input_mode::prompt_size;
use crate::tui::text::{clip_with_ellipsis, label, safe_text};
use crate::tui::{render, surface};
use crossterm::style::Color;
use std::io::{self, Write};
use unicode_width::UnicodeWidthStr;

impl Composer {
    pub(in crate::tui) fn session_summary<W: Write>(
        &self,
        out: &mut W,
        width: usize,
        summary: &SessionSummary,
        details: bool,
        cloud: Option<&crate::providers::CloudStatus>,
    ) -> io::Result<()> {
        let heading = if details {
            "Session status"
        } else {
            concat!("noa-code  v", env!("CARGO_PKG_VERSION"))
        };
        if !details && surface::enabled(width) && prompt_size().1 >= 16 && cloud.is_none() {
            let mut fields = Vec::new();
            let inner = surface::field_width(width, self.slash_commands);
            self.session_summary_fields(&mut fields, inner, summary, false, None)?;
            if !summary.has_history && summary.name.is_none() {
                writeln!(
                    fields,
                    "Saving     {}",
                    if summary.is_saved {
                        "Recording to file"
                    } else {
                        "In memory"
                    }
                )?;
            }
            surface::dashboard(
                out,
                width,
                heading,
                &String::from_utf8(fields).expect("session text"),
                self.slash_commands,
            )?;
            writeln!(out)?;
        } else {
            if details {
                writeln!(out)?;
            }
            label(out, heading, Color::Cyan)?;
            writeln!(out)?;
            self.session_summary_fields(out, width, summary, details, cloud)?;
        }
        let prose = self
            .renderer
            .max_prose_width()
            .map_or(width, |limit| limit.min(width));
        match &summary.last_exchange {
            Some(exchange) if !details => last_exchange(out, prose, exchange),
            _ => Ok(()),
        }
    }

    pub(in crate::tui) fn status_contents(
        &self,
        summary: &SessionSummary,
        cloud: Option<&crate::providers::CloudStatus>,
    ) -> io::Result<String> {
        let mut body = Vec::new();
        let width = usize::from(prompt_size().0.saturating_sub(1).max(1));
        self.session_summary_fields(&mut body, width, summary, true, cloud)?;
        Ok(String::from_utf8(body).expect("session summary text"))
    }

    fn session_summary_fields(
        &self,
        out: &mut impl Write,
        width: usize,
        summary: &SessionSummary,
        details: bool,
        cloud: Option<&crate::providers::CloudStatus>,
    ) -> io::Result<()> {
        let workspace = if details {
            self.cwd.as_os_str()
        } else {
            self.cwd.file_name().unwrap_or(self.cwd.as_os_str())
        };
        let column = if details && width >= 50 { 12 } else { 9 };
        let field =
            |out: &mut dyn Write, name: &str, value: &str, abbreviate: bool| -> io::Result<()> {
                let value = value.replace(char::is_control, " ");
                let available = width.saturating_sub(name.width().max(column) + 2);
                if width < 25 || (!abbreviate && value.width() > available) {
                    writeln!(out, "{name}")?;
                    if abbreviate {
                        writeln!(out, "{}", clip_with_ellipsis(&value, width))
                    } else {
                        writeln!(out, "{value}")
                    }
                } else {
                    writeln!(
                        out,
                        "{name:<column$}  {}",
                        clip_with_ellipsis(&value, available)
                    )
                }
            };
        if details {
            field(out, "Version", env!("CARGO_PKG_VERSION"), false)?;
            field(out, "Session kind", "interactive", false)?;
        }
        if details || !self.hide_workspace {
            field(out, "Workspace", &workspace.to_string_lossy(), !details)?;
        }
        field(out, "Access", self.permissions_name(), false)?;
        if details {
            field(out, "IDE", &crate::ide::status(self.ide.as_ref()), false)?;
            if let Some(peer) = &self.mcp.peers {
                field(out, "Peer address", &peer.socket_status(), false)?;
            }
        }
        if let Some(cloud) = cloud {
            for (name, value) in &cloud.fields {
                field(out, name, value, false)?;
            }
        }
        let selected_model = cloud.map_or(self.model.as_str(), |cloud| cloud.model.as_str());
        let model = match &self.fast_cooldown {
            Some(cooldown) if cooldown.until().is_some() => format!("{selected_model} ↯ paused"),
            Some(_) => format!("{selected_model} ↯"),
            None => selected_model.to_owned(),
        };
        let available = width.saturating_sub(column + 2);
        let model = if details {
            model
        } else {
            crate::tui::status::model_names(&model)
                .into_iter()
                .find(|name| name.width() <= available)
                .map_or(model.clone(), str::to_owned)
        };
        field(out, "Model", &model, !details)?;
        if let Some(name) = &summary.name {
            field(out, "Session", name, true)?;
        }
        if details || summary.has_history {
            let first = render::cells(&format!("{:<column$}  ", "Last turn"), render::Style::PLAIN);
            let indent = vec![(' ', render::Style::PLAIN); column + 2];
            for row in render::wrap(
                &render::cells(
                    &summary.last_turn.replace(char::is_control, " "),
                    render::Style::PLAIN,
                ),
                width,
                &first,
                &indent,
            ) {
                writeln!(out, "{}", render::plain(&row))?;
            }
        }
        if details {
            field(
                out,
                "Saving",
                if summary.path.is_some() {
                    "Recording to file"
                } else if self.slash_commands {
                    "In memory · /save <path>"
                } else {
                    "In memory"
                },
                false,
            )?;
            if let Some(path) = &summary.path {
                field(out, "File", &safe_text(&path.to_string_lossy()), false)?;
            }
            if let Some(skill) = &self.selected_skill {
                field(out, "Skill", skill, false)?;
            }
            if let Some(code_mode) = &self.code_mode_status {
                field(out, "Code Mode", code_mode, false)?;
            }
            if self.handoff_draft.is_some() {
                field(
                    out,
                    "Draft",
                    if self.slash_commands {
                        "Held for /handoff"
                    } else {
                        "Held in memory"
                    },
                    false,
                )?;
            }
            let ignored = self.skills.ignored_skill_tools();
            if !ignored.is_empty() {
                writeln!(out, "allowed-tools ignored this session")?;
                for skill in ignored {
                    let source = match skill.source {
                        "userSettings" => "personal",
                        "projectSettings" => "project",
                        other => other,
                    };
                    writeln!(
                        out,
                        "  /{} ({source}) · {}",
                        safe_text(&skill.name),
                        skill.policy
                    )?;
                }
            }
        }
        writeln!(out)
    }
}

const RESUMED_TASK_ROWS: usize = 2;
const RESUMED_REPLY_ROWS: usize = 3;

fn last_exchange(
    out: &mut impl Write,
    width: usize,
    (task, reply): &(String, Option<String>),
) -> io::Result<()> {
    let color = render::color_enabled();
    let task = task.split_whitespace().collect::<Vec<_>>().join(" ");
    let rows = render::labelled("You", Color::Blue, &safe_text(&task), width);
    write_rows(out, rows, RESUMED_TASK_ROWS, color)?;
    if let Some(reply) = reply {
        let mark = render::Style {
            bold: true,
            ..render::Style::color(Color::Cyan)
        };
        let first = render::cells("● ", mark);
        let indent = render::cells("  ", render::Style::PLAIN);
        let text = reply_excerpt(reply);
        let rows = render::wrap(
            &render::cells(&safe_text(&text), render::Style::PLAIN),
            width,
            &first,
            &indent,
        );
        write_rows(out, rows, RESUMED_REPLY_ROWS, color)?;
    }
    let hint = render::cells(
        "Ctrl+O shows the full conversation",
        render::Style {
            dim: true,
            ..render::Style::PLAIN
        },
    );
    writeln!(out, "{}", render::styled(&hint, color))?;
    writeln!(out)
}

fn reply_excerpt(reply: &str) -> String {
    let mut fenced = false;
    reply
        .lines()
        .filter(|line| {
            if line.trim_start().starts_with("```") {
                fenced = !fenced;
                return false;
            }
            !fenced
        })
        .map(|line| {
            let line = line.trim().trim_start_matches(['#', '>', '|']).trim_start();
            let line = ["- ", "* ", "+ ", "• "]
                .iter()
                .find_map(|marker| line.strip_prefix(marker))
                .or_else(|| {
                    let digits =
                        line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
                    (digits > 0)
                        .then(|| line[digits..].strip_prefix(". "))
                        .flatten()
                })
                .unwrap_or(line);
            line.replace("**", "").replace('`', "").trim().to_owned()
        })
        .filter(|line| !line.is_empty() && !line.chars().all(|ch| "-=|:".contains(ch)))
        .collect::<Vec<_>>()
        .join(" · ")
}

fn write_rows(
    out: &mut impl Write,
    mut rows: Vec<Vec<render::Cell>>,
    limit: usize,
    color: bool,
) -> io::Result<()> {
    if rows.len() > limit {
        rows.truncate(limit);
        if let Some(last) = rows.last_mut() {
            while last.last().is_some_and(|(ch, _)| *ch == ' ') {
                last.pop();
            }
            last.pop();
            last.push(('…', render::Style::PLAIN));
        }
    }
    for row in rows {
        writeln!(out, "{}", render::styled(&row, color))?;
    }
    Ok(())
}
