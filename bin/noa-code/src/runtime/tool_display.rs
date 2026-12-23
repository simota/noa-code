use super::*;

fn workspace_edit<'a>(name: &str, output: &'a ToolOutput) -> Option<(&'a Path, &'a Value)> {
    if output.is_error || output.plan_update.is_some() {
        return None;
    }
    let field = match name {
        "write" | "edit" => "filePath",
        "NotebookEdit" => "notebook_path",
        _ => return None,
    };
    let noa_code_core::ToolDisposition::Completed(Some(response)) = &output.disposition else {
        return None;
    };
    if output.line_changes == noa_code_core::FileLineChanges::default()
        && response["type"] != "create"
        && !matches!(response["edit_mode"].as_str(), Some("insert" | "delete"))
        && !(name == "write" && response["type"] == "update" && response["originalFile"].is_null())
    {
        return None;
    }
    Some((Path::new(response[field].as_str()?), response))
}

pub(super) fn summarize(input: &Value) -> String {
    let text = tui::render::tool_target(input).unwrap_or_else(|| input.to_string());
    text.chars().take(120).collect()
}

pub(super) fn tool_outcome(name: &str, output: &ToolOutput) -> String {
    if !output.is_error {
        let changes = output.line_changes;
        if changes.added > 0 || changes.removed > 0 {
            return format!("+{} −{}", changes.added, changes.removed);
        }
        if let noa_code_core::ToolDisposition::Completed(Some(data)) = &output.disposition
            && let Some(summary) = result_counts(name, data)
        {
            return summary;
        }
    }
    let echoes = output.is_error || matches!(name, "write" | "edit" | "NotebookEdit");
    let mut lines =
        tui::render::output_lines(name, &output.content).filter(|line| !line.trim().is_empty());
    match (lines.next(), lines.count()) {
        (None, _) if output.is_error => "failed".to_owned(),
        (None, _) => "no output".to_owned(),
        (Some(line), 0) if echoes => line.trim().to_owned(),
        (Some(_), 0) => "1 line".to_owned(),
        (Some(line), more) if output.is_error => format!("{} (+{more} lines)", line.trim()),
        (Some(_), more) => format!("{} lines", more + 1),
    }
}

fn result_counts(name: &str, data: &Value) -> Option<String> {
    let count = |n: u64, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
    let page = |n: u64, total: &Value, unit: &str| {
        if let Some(total) = total.as_u64().filter(|&total| total > n) {
            format!("{n} of {}", count(total, unit))
        } else {
            count(n, unit)
        }
    };
    Some(match name {
        "read" => {
            let file = &data["file"];
            page(file["numLines"].as_u64()?, &file["totalLines"], "line")
        }
        "grep" if data["numMatches"].is_u64() => {
            let hits = data["numMatches"].as_u64()?;
            let files = count(data["numFiles"].as_u64()?, "file");
            format!(
                "{hits} match{} in {files}",
                if hits == 1 { "" } else { "es" }
            )
        }
        "grep" if data["numLines"].is_u64() => {
            page(data["numLines"].as_u64()?, &data["totalLines"], "line")
        }
        "glob" if data["countIsComplete"] == true && data["totalMatches"].is_u64() => {
            page(data["numFiles"].as_u64()?, &data["totalMatches"], "file")
        }
        "grep" | "glob" => {
            let files = page(data["numFiles"].as_u64()?, &data["totalFiles"], "file");
            if data["truncated"] == true {
                format!("{files} (partial)")
            } else {
                files
            }
        }
        _ => return None,
    })
}

fn question_answers(name: &str, output: &ToolOutput) -> Option<String> {
    if name != noa_code_tools::AskUserQuestion::NAME || output.is_error {
        return None;
    }
    if let noa_code_core::ToolDisposition::Completed(Some(response)) = &output.disposition
        && response["response"].is_null()
        && let Some(questions) = response["questions"].as_array()
    {
        let lines: Vec<_> = questions
            .iter()
            .filter_map(|question| {
                let text = question["question"].as_str()?;
                let header = question["header"].as_str().unwrap_or(text);
                let answer = response["answers"][text].as_str().unwrap_or("No answer");
                let mut line = format!("{header}: {answer}");
                if let Some(notes) = response["annotations"][text]["notes"].as_str() {
                    line.push_str(&format!("\nNote: {notes}"));
                }
                Some(line)
            })
            .collect();
        if lines.len() == questions.len() && !lines.is_empty() {
            return Some(lines.join("\n"));
        }
    }
    output
        .content
        .strip_prefix("User answers\n")
        .map(str::to_owned)
}

fn compact_call(name: &str) -> bool {
    matches!(name, "read" | "grep" | "glob")
}

#[test]
fn question_answers_lead_with_each_header_and_the_chosen_answer() {
    let question = "Which storage backend should the cache use?";
    let response = serde_json::json!({
        "questions": [{"question": question, "header": "Storage", "multiSelect": false,
            "options": [{"label": "SQLite", "description": "One file"},
                        {"label": "JSON files", "description": "Readable"}]}],
        "answers": {question: "JSON files"},
        "annotations": {question: {"notes": "Keep it simple"}}
    });
    let output =
        ToolOutput::ok(format!("User answers\n- {question} JSON files")).with_response(response);
    assert_eq!(
        question_answers(noa_code_tools::AskUserQuestion::NAME, &output).as_deref(),
        Some("Storage: JSON files\nNote: Keep it simple")
    );
    let free_form = ToolOutput::ok("User answers\n- Q? typed")
        .with_response(serde_json::json!({"questions": [], "answers": {}, "response": "typed"}));
    assert_eq!(
        question_answers(noa_code_tools::AskUserQuestion::NAME, &free_form).as_deref(),
        Some("- Q? typed")
    );
    assert_eq!(question_answers("read", &output), None);
}

#[test]
fn glob_summary_distinguishes_complete_and_partial_counts() {
    let output = |complete| {
        ToolOutput::ok("paths").with_response(serde_json::json!({
            "numFiles":100, "totalMatches":103, "truncated":true, "countIsComplete":complete
        }))
    };
    assert_eq!(tool_outcome("glob", &output(true)), "100 of 103 files");
    assert_eq!(tool_outcome("glob", &output(false)), "100 files (partial)");
}

#[test]
fn summaries_use_structured_counts_without_showing_contents() {
    let output = |response| ToolOutput::ok("private text").with_response(response);
    assert_eq!(
        tool_outcome(
            "read",
            &output(serde_json::json!({"file":{"numLines":2, "totalLines":9}}))
        ),
        "2 of 9 lines"
    );
    assert_eq!(
        tool_outcome(
            "grep",
            &output(serde_json::json!({"numMatches":3, "numFiles":1}))
        ),
        "3 matches in 1 file"
    );
    assert_eq!(
        tool_outcome("glob", &output(serde_json::json!({"numFiles":0}))),
        "0 files"
    );
    assert!(compact_call("read"));
    assert!(!compact_call("bash"));
}

impl Terminal {
    pub(super) fn show_tool_call(&mut self, name: &str, input: &Value) {
        if name == crate::brief::NAME {
            return;
        }
        let summary = if self.rich && !tui::screen_reader::enabled() {
            tui::render::tool_target(input).unwrap_or_default()
        } else {
            summarize(input)
        };
        let verbose = self.verbose_output.enabled();
        let detail = if verbose {
            let arguments = serde_json::to_string_pretty(input).expect("tool input JSON");
            format!("{name}\n{arguments}")
        } else {
            let spacing = if self.rich { "  " } else { " " };
            format!("{name}{spacing}{summary}")
        };
        if tui::screen_reader::enabled() {
            self.end_response();
            tui::screen_reader::prepark();
            eprintln!("tool: {}", tui::safe_text(&detail));
        } else if self.fullscreen() {
            self.last_line = LastLine::ToolCall;
        } else if self.rich {
            if self.last_line == LastLine::Response {
                self.end_response();
                print!("\r\n");
            }
            if verbose {
                self.notice("Tool", &detail, Color::Yellow);
            } else if !compact_call(name) {
                self.tool_line("▸", Color::Yellow, name, &summary, "");
            }
            self.last_line = LastLine::ToolCall;
        } else {
            eprintln!("\n▸ {}", tui::safe_text(&detail));
        }
        if self.rich {
            self.pending_calls
                .push_back((name.to_owned(), summary.clone()));
            self.update_tool_activity();
        }
        let activity = tui::clip_with_ellipsis(&summary, 120);
        self.reporter
            .report(AgentState::Working(&format!("{name} {activity}")));
    }

    fn update_tool_activity(&self) {
        match self.pending_calls.front() {
            None => tui::set_activity("Waiting for the model"),
            Some((name, target)) if self.pending_calls.len() == 1 => tui::set_activity(&format!(
                "Running {name} {}",
                tui::clip_with_ellipsis(target, 120)
            )),
            Some((name, _)) => tui::set_activity(&format!(
                "Running {name} +{} more",
                self.pending_calls.len() - 1
            )),
        }
    }

    pub(super) fn show_tool_result(&mut self, name: &str, output: &ToolOutput) {
        if name == crate::brief::NAME
            && !output.is_error
            && let noa_code_core::ToolDisposition::Completed(Some(message)) = &output.disposition
        {
            self.show_brief_message(output, message);
            return;
        }
        self.note_workspace_edit(name, output);
        if let Some(transcript) = &self.transcript {
            transcript.tool_line_changes(output.line_changes);
        }
        if self.telemetry.is_enabled() {
            self.record_tool_telemetry(name, output);
        }
        for warning in output
            .parts
            .iter()
            .filter_map(noa_code_core::ToolResultPart::warning)
        {
            if self.rich {
                self.notice("MCP output", warning, Color::Yellow);
            } else {
                eprintln!("  {}", tui::safe_text(warning));
            }
        }
        match name {
            StructuredOutput::NAME if output.is_error => {
                self.invalid_structured_answer = true;
                self.structured_failures += 1;
            }
            "verify" => self.verification = Some(output.clone()),
            "write" | "edit" | "NotebookEdit" | "bash" | "Monitor" => self.verification = None,
            _ => {}
        }
        let position = self
            .pending_calls
            .iter()
            .position(|(pending, _)| pending == name);
        let target = position
            .and_then(|index| self.pending_calls.remove(index))
            .map(|(_, summary)| summary)
            .unwrap_or_default();
        if self.rich {
            self.update_tool_activity();
        }
        let request_link = if name == "bash" && !output.is_error && !self.final_only {
            self.pr_url_template.as_deref().and_then(|template| {
                crate::background_sessions::links::tool_result_request_link(
                    &output.content,
                    template,
                )
            })
        } else {
            None
        };
        self.show_tool_outcome(name, output, position, &target);
        if let Some(link) = request_link {
            self.request_notice(&link.label, &link.destination);
        }
        if let Some(diagnostics) = &output.diagnostics {
            if self.rich {
                self.announce(
                    "Diagnostics",
                    &format!("{} (Ctrl+O to expand)", diagnostics.summary),
                    tui::transcript::Tone::Warning,
                );
            } else {
                eprintln!("  {}", diagnostics.summary);
            }
        }
    }

    fn show_brief_message(&mut self, output: &ToolOutput, message: &Value) {
        self.last_user_message = Some(output.content.clone());
        if self.structured_output.is_none() {
            let label = if message["status"] == "proactive" {
                "Update"
            } else {
                "Assistant"
            };
            if self.rich {
                self.notice(label, &output.content, Color::Cyan);
            } else {
                self.end_response();
                let text = tui::safe_text(&output.content);
                if self.final_only {
                    eprintln!("{label}: {text}");
                } else {
                    println!("{label}: {text}");
                }
            }
        }
    }

    fn note_workspace_edit(&mut self, name: &str, output: &ToolOutput) {
        if let Some((workspace, rules)) = &self.diff_workspace
            && !rules.has_read_restrictions()
            && let Some((path, response)) = workspace_edit(name, output)
        {
            let versions = noa_code_tools::edit_versions(name, response);
            let first = workspace.note_edit(
                path,
                versions
                    .as_ref()
                    .map(|(before, after)| (*before, after.as_ref())),
            );
            if first
                && let Some(input) = self.goal_worker_input.as_deref()
                && let Err(error) = review::attached::set_workspace_edited(input, true)
            {
                eprintln!("Cannot publish the workspace edit state: {error}");
            }
        }
    }

    fn record_tool_telemetry(&mut self, name: &str, output: &ToolOutput) {
        if output.line_changes.added > 0 || output.line_changes.removed > 0 {
            self.telemetry.record_lines_of_code(
                output.line_changes.added,
                output.line_changes.removed,
                None,
            );
        }
        if matches!(name, "bash" | "Bash") && !output.is_error {
            if output.content.contains("create mode ")
                || output.content.contains(" files changed")
                || output.content.contains(" file changed")
            {
                self.telemetry.record_commit();
            }
            if output.content.contains("/pull/") || output.content.contains("/merge_requests/") {
                self.telemetry.record_pull_request();
            }
        }
    }

    fn show_tool_outcome(
        &mut self,
        name: &str,
        output: &ToolOutput,
        position: Option<usize>,
        target: &str,
    ) {
        if self.fullscreen() {
            self.end_response();
            self.last_line = LastLine::ToolResult;
            return;
        }
        if self.verbose_output.enabled() {
            let detail = if output.content.is_empty() {
                name.to_owned()
            } else {
                format!("{name}\n{}", output.content)
            };
            let (label, color) = if output.is_error {
                ("Tool failed", Color::Red)
            } else {
                ("Tool done", Color::Green)
            };
            if self.rich {
                self.notice(label, &detail, color);
                self.last_line = LastLine::ToolResult;
            } else {
                self.end_response();
                eprintln!("{label}: {}", tui::safe_text(&detail));
            }
        } else if self.rich {
            let dialog = tui::take_dialog_shown();
            let adjacent = !dialog
                && !compact_call(name)
                && self.last_line == LastLine::ToolCall
                && self.pending_calls.is_empty()
                && position == Some(0);
            let outcome = tool_outcome(name, output);
            let (mark, color) = if output.is_error {
                ("✗", Color::Red)
            } else {
                ("✓", Color::Green)
            };
            let answers = question_answers(name, output);
            let (name, target) = if adjacent && !output.is_error {
                ("", "")
            } else {
                (name, target)
            };
            if let Some(answers) = answers {
                self.notice("  └ ✓", &answers, color);
            } else if output.is_error {
                self.tool_line(mark, color, name, target, "");
                let reason = tui::render::failure_detail(name, target, &outcome);
                let reason = tui::clip_with_ellipsis(&tui::safe_text(reason), 240);
                self.notice("  └", &reason, color);
            } else {
                self.tool_line(mark, color, name, target, &outcome);
            }
            self.last_line = LastLine::ToolResult;
        } else if output.is_error {
            let first = output.content.lines().next().unwrap_or("");
            let label = if tui::screen_reader::enabled() {
                "tool error:"
            } else {
                "  ✗"
            };
            eprintln!("{label} {name}: {}", tui::safe_text(first));
        }
    }

    pub(super) fn record_tool_result(&mut self, id: &str, name: &str, output: &ToolOutput) {
        self.on_tool_result(name, output);
        if let Some(title) = &mut self.session_title
            && let Some(
                noa_code_core::PlanUpdate::Approved(plan) | noa_code_core::PlanUpdate::Reset(plan),
            ) = output.plan_update.as_deref()
        {
            title.start(&plan.text);
        }
        if let Some(output_stream) = &mut self.structured_output
            && let noa_code_core::ToolDisposition::Completed(Some(response)) = &output.disposition
            && (matches!(
                name,
                noa_code_tools::AskUserQuestion::NAME
                    | crate::brief::NAME
                    | "CronCreate"
                    | "CronList"
                    | "CronDelete"
                    | "ScheduleWakeup"
                    | "Monitor"
                    | "NotebookEdit"
                    | "read"
                    | "edit"
                    | "write"
                    | "Skill"
                    | "grep"
                    | "glob"
                    | crate::mcp::search::NAME
            ) || crate::task_list::NAMES.contains(&name))
        {
            output_stream.record_tool_response(id, response.clone());
        }
    }
}
