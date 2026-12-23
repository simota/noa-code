use super::*;

impl View {
    pub(super) fn output(&mut self, value: &Value) {
        if let Some(links) = &self.footer_links {
            links.observe_stream(value);
        }
        let lines = self.first_line + self.lines.len();
        self.apply_output(value);
        if self.first_line + self.lines.len() > lines {
            self.received_messages += 1;
        }
    }

    fn apply_output(&mut self, value: &Value) {
        if let Some(format) = value["noa_time_format"].as_str() {
            self.time_format = TimeFormat::parse(format);
        }
        if self.apply_notice(value) {
            return;
        }
        match value["type"].as_str() {
            Some("stream_event") if value["event"]["delta"]["type"] == "text_delta" => {
                if let Some(text) = value["event"]["delta"]["text"].as_str() {
                    self.turn_summary = None;
                    self.streaming.push_str(text);
                }
            }
            Some("assistant") => {
                self.apply_assistant(value);
            }
            Some("result") => {
                self.apply_result(value);
            }
            Some("user") if value["isReplay"] == true => {
                self.turn_summary = None;
                let content = &value["message"]["content"];
                let rows = if let Some(text) = content.as_str() {
                    self.push_prompt(std::iter::once(text))
                } else if let Some(blocks) = content.as_array() {
                    self.push_prompt(
                        blocks
                            .iter()
                            .filter(|block| block["type"] == "text")
                            .filter_map(|block| block["text"].as_str()),
                    )
                } else {
                    return;
                };
                self.replayed_prompt = value["uuid"].as_str().map(|id| (id.to_owned(), rows));
            }
            _ => {
                if let Some(text) = value.as_str() {
                    self.push(text, Color::Grey);
                }
            }
        }
    }

    fn apply_notice(&mut self, value: &Value) -> bool {
        if value["type"] == "control_response"
            && let Some(id) = value["response"]["request_id"].as_str()
            && self.file_link_requests.remove(id)
        {
            let result = resolved_file_link(&value["response"])
                .and_then(|path| file_preview::reveal_file(&path));
            self.link_notice(result);
            return true;
        }
        if value["type"] == "control_response"
            && let Some(id) = self.kill_agents_request.as_deref()
            && value["response"]["request_id"] == id
        {
            self.kill_agents_request = None;
            self.notice = value["response"]["response"]["message"]
                .as_str()
                .or_else(|| value["response"]["error"].as_str())
                .unwrap_or("Could not stop background subagents.")
                .to_owned();
            return true;
        }
        if value["type"] == "system" && value["subtype"] == "goal_state" {
            if let Some(started) = value.get("started_at_ms") {
                if started.is_null() {
                    self.goal = GoalState::Inactive;
                } else if let Some(started) = started.as_u64() {
                    self.goal = GoalState::Active(started);
                }
            }
            return true;
        }
        if value["type"] == "system"
            && value["subtype"] == "diff_attachment_notice"
            && let Some(message) = value["message"].as_str()
        {
            self.notice = message.to_owned();
            return true;
        }
        if value["type"] == "control_response"
            && let Some((id, all)) = &self.context_request
            && value["response"]["request_id"] == id.as_str()
        {
            let report = crate::context_view::TerminalReport::from_summary(
                &value["response"]["response"],
                *all,
            );
            self.context_request = None;
            if let Some(report) = report {
                self.context_panel = Some(transcript::Panel::context(report));
                self.notice.clear();
            } else {
                self.notice = value["response"]["error"]
                    .as_str()
                    .unwrap_or("The context report is unavailable right now.")
                    .to_owned();
            }
            return true;
        }
        if value["type"] == "control_response"
            && let Some(id) = self.status_request.as_deref()
            && value["response"]["request_id"] == id
        {
            self.status_request = None;
            if let Some(report) = value["response"]["response"]["report"].as_str() {
                self.push_report(report, Color::Grey);
                self.notice.clear();
            } else if let Some(error) = value["response"]["error"].as_str() {
                self.notice = error.to_owned();
            }
            return true;
        }
        if value["type"] == "control_response"
            && let Some(id) = self.wakeup_request.as_deref()
            && value["response"]["request_id"] == id
        {
            self.wakeup_request = None;
            if let Some(error) = value["response"]["error"].as_str() {
                self.notice = error.to_owned();
            }
        }
        if let Some(text) = loop_wakeup_notice(value) {
            self.push_report(text, Color::Yellow);
            return true;
        }
        if value["type"] == "system"
            && value["subtype"] == "peer_notification"
            && let (Some(sender), Some(text)) = (
                value["peer_message"]["sender"].as_str(),
                value["peer_message"]["text"].as_str(),
            )
        {
            let group = self.first_line + self.lines.len();
            self.push_lines(std::iter::once(transcript::DisplayLine::peer_message(
                sender, text, group,
            )));
            if self.focus.enabled() {
                self.focus_report = Some((
                    safe_text(&crate::peer_messaging::message_notice(sender, text)),
                    Color::DarkGrey,
                ));
                self.scroll.action = ScrollAction::End;
            }
            self.notice.clear();
            return true;
        }
        if let Some(text) = local_command_notice(value) {
            self.push_report(text, Color::Grey);
            self.notice.clear();
            return true;
        }
        false
    }

    fn apply_assistant(&mut self, value: &Value) {
        self.streaming.clear();
        if let Some(blocks) = value["message"]["content"].as_array() {
            let mut reply_blocks = issue_links::reply_blocks(
                blocks
                    .iter()
                    .filter(|block| block["type"] == "text")
                    .filter_map(|block| block["text"].as_str()),
            )
            .into_iter();
            let mut reply = None;
            for block in blocks {
                if block["type"] == "text"
                    && let Some(text) = block["text"].as_str()
                {
                    reply.get_or_insert_with(String::new).push_str(text);
                    self.push_reply(reply_blocks.next().expect("assistant text block"));
                } else if block["type"] == "tool_use"
                    && let Some(name) = block["name"].as_str()
                {
                    self.push_tool(name, &block["input"]);
                }
            }
            if let Some(reply) = reply {
                self.last_reply = reply;
            }
        }
    }

    fn apply_result(&mut self, value: &Value) {
        self.turn_summary = None;
        if let Some((_, rows)) = self
            .replayed_prompt
            .take_if(|(id, _)| value["user_message_uuid"].as_str() == Some(id.as_str()))
            && value["local_command"].is_string()
        {
            let start = rows.start.saturating_sub(self.first_line);
            let end = rows.end.saturating_sub(self.first_line);
            for line in self.lines.iter_mut().take(end).skip(start) {
                line.prompt = PromptLine::Other;
            }
        }
        if matches!(
            value["local_command"].as_str(),
            Some("clear" | "reset" | "new")
        ) {
            self.diff_panel.asked = None;
        }
        self.streaming.clear();
        let last = std::mem::take(&mut self.last_reply);
        if let Some(text) = value["result"]
            .as_str()
            .or_else(|| {
                (value["terminal_reason"] == "aborted_streaming")
                    .then(|| value["errors"][0].as_str())
                    .flatten()
            })
            .filter(|text| text.trim() != last.trim())
        {
            if value["is_error"] == true {
                self.push_report(text, Color::Red);
            } else {
                let text = safe_text(text);
                let references = self
                    .issue_host
                    .as_ref()
                    .map_or_else(Vec::new, |host| host.references(&text));
                self.push_lines(transcript::display_lines(
                    &text,
                    Color::White,
                    references,
                    self.max_prose_width,
                    value["local_command"].is_null(),
                ));
            }
        }
        if value["noa_show_turn_duration"]
            .as_bool()
            .unwrap_or(self.show_turn_duration)
            && value["is_error"] == false
            && value["stop_reason"] == "end_turn"
            && let Some(elapsed) = value["duration_ms"].as_u64()
        {
            let finished = value["noa_completed_at_ms"]
                .as_u64()
                .and_then(|ms| UNIX_EPOCH.checked_add(Duration::from_millis(ms)));
            let summary = crate::wall_clock::turn_summary(
                Duration::from_millis(elapsed),
                finished,
                &self.time_format,
            );
            self.push(&summary, Color::Grey);
            self.turn_summary = Some(summary);
        }
    }

    pub(super) fn push(&mut self, text: &str, color: Color) {
        self.push_lines(transcript::display_lines(
            &safe_text(text),
            color,
            Vec::new(),
            None,
            false,
        ));
    }

    fn push_prompt<'a>(&mut self, texts: impl Iterator<Item = &'a str>) -> std::ops::Range<usize> {
        let start = self.first_line + self.lines.len();
        let mut marker = PromptLine::Continuation;
        for text in texts {
            let text = safe_text(text);
            if matches!(marker, PromptLine::Continuation) {
                marker = PromptLine::start(&text);
            }
            let text = format!("You › {text}");
            self.push_lines(
                transcript::display_lines(&text, Color::Blue, Vec::new(), None, true).map(
                    |mut line| {
                        line.prompt = PromptLine::Continuation;
                        line
                    },
                ),
            );
        }
        if let Some(index) = start.checked_sub(self.first_line)
            && let Some(line) = self.lines.get_mut(index)
        {
            line.prompt = marker;
        }
        start..self.first_line + self.lines.len()
    }

    pub(super) fn push_report(&mut self, text: &str, color: Color) {
        self.push(text, color);
        if self.focus.enabled() {
            self.focus_report = Some((safe_text(text), color));
            self.scroll.action = ScrollAction::End;
        }
    }

    fn push_tool(&mut self, name: &str, input: &Value) {
        let path = match name {
            "Read" | "Write" | "Edit" | "MultiEdit" | "read" | "write" | "edit" => {
                input["file_path"]
                    .as_str()
                    .or_else(|| input["path"].as_str())
            }
            "NotebookEdit" => input["notebook_path"].as_str(),
            _ => None,
        };
        if let Some(path) = path {
            let line = format!("{} · {}", safe_text(name), Value::String(path.to_owned()));
            self.push_lines(
                transcript::display_lines(&line, Color::Cyan, Vec::new(), None, true).map(
                    |mut line| {
                        line.preview = true;
                        line
                    },
                ),
            );
        } else {
            self.push(name, Color::Cyan);
        }
    }

    fn push_reply(&mut self, block: issue_links::ReplyBlock) {
        let references = self
            .issue_host
            .as_ref()
            .map_or_else(Vec::new, |host| host.resolve(&block.issues));
        self.push_lines(
            transcript::display_lines(
                &block.text,
                Color::White,
                references,
                self.max_prose_width,
                true,
            )
            .map(|mut line| {
                line.preview = true;
                line
            }),
        );
    }

    fn push_lines(&mut self, lines: impl Iterator<Item = transcript::DisplayLine>) {
        let previous_end = self.first_line + self.lines.len();
        for line in lines {
            if self.lines.len() == OUTPUT_LINES {
                self.lines.pop_front();
                self.scroll.forget_disclosure(self.first_line);
                self.first_line += 1;
            }
            self.lines.push_back(line);
        }
        if !self.streaming.is_empty() {
            self.scroll.insert_sections(
                previous_end,
                self.first_line + self.lines.len() - previous_end,
            );
        }
    }

    pub(super) fn sync_approval(&mut self, id: Option<&str>) {
        if self.approval.as_deref() != id {
            self.chat.chord.cancel();
            if !self.draft.text().is_empty() {
                self.notice = "The pending request changed.".to_owned();
            }
            match (self.approval.is_some(), id.is_some()) {
                (false, true) => self.chat_draft = Some(std::mem::take(&mut self.draft)),
                (true, false) => self.draft = self.chat_draft.take().expect("saved chat draft"),
                (true, true) => self.draft.clear(),
                (false, false) => (),
            }
            self.approval = id.map(str::to_owned);
            self.approval_scroll = 0;
            self.approval_buttons = approval_choices::Buttons::default();
        }
    }
}
