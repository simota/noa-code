use std::io::{self, Write};
use std::process::Stdio;
use std::time::Instant;

use noa_code_noa::{AgentState, Reporter};
use noa_code_tools::mcp::{
    ElicitationForm, ElicitationMode, ElicitationRequest, ElicitationResponse, UrlCompletions,
};
use serde_json::{Map, Value};

use crate::tui::{self, DialogReply, safe_text};

use super::TaskQuestion;

pub(super) async fn wait_for_urls(
    completion: UrlCompletions,
    deadline: Instant,
    rich: bool,
) -> bool {
    tokio::select! {
        biased;
        complete = completion.wait() => complete,
        _ = tokio::time::sleep_until(deadline.into()) => false,
        result = read_url_retry(rich, None) => result,
    }
}

pub(super) async fn read_url_retry(rich: bool, question: Option<&TaskQuestion>) -> bool {
    loop {
        match tui::with_async_dialog(url_retry_reply(rich, question.is_some())).await {
            Ok(DialogReply::Accepted(())) => return true,
            Ok(DialogReply::Escaped) => {
                let Some(question) = question else {
                    return false;
                };
                question.wait_to_reopen().await;
            }
            Ok(DialogReply::Cancelled) => return false,
            Err(error) => {
                eprintln!("Cannot read MCP retry response: {error}");
                return false;
            }
        }
    }
}

async fn url_retry_reply(rich: bool, deferrable: bool) -> io::Result<DialogReply<()>> {
    let _reporter = Question::report("Waiting for MCP URL authorization");
    if rich {
        return tui::read_mcp_authorization(deferrable).await;
    }
    let dialog = Dialog { rich };
    dialog.line("Waiting for MCP URL authorization. Type retry or cancel.");
    if deferrable {
        dialog.line("Esc answers later.");
    }
    loop {
        match tui::read_terminal_reply_with_escape(false).await? {
            DialogReply::Accepted(line) => match line.trim() {
                "retry" => return Ok(DialogReply::Accepted(())),
                "cancel" => return Ok(DialogReply::Cancelled),
                _ => dialog.line("Choose retry or cancel."),
            },
            DialogReply::Escaped => return Ok(DialogReply::Escaped),
            DialogReply::Cancelled => return Ok(DialogReply::Cancelled),
        }
    }
}

pub(super) async fn prompt(
    server: &str,
    request: &ElicitationRequest,
    rich: bool,
    question: Option<&TaskQuestion>,
) -> ElicitationResponse {
    let mut draft = None;
    loop {
        let response = tui::with_async_dialog(prompt_reply(
            server,
            request,
            rich,
            question.is_some(),
            &mut draft,
        ))
        .await;
        match response {
            Ok(DialogReply::Accepted(response)) => return response,
            Ok(DialogReply::Escaped) => {
                let Some(question) = question else {
                    return ElicitationResponse::Cancel;
                };
                question.wait_to_reopen().await;
            }
            Ok(DialogReply::Cancelled) => return ElicitationResponse::Cancel,
            Err(error) => {
                eprintln!("Cannot read MCP response: {error}");
                return ElicitationResponse::Cancel;
            }
        }
    }
}

async fn prompt_reply(
    server: &str,
    request: &ElicitationRequest,
    rich: bool,
    deferrable: bool,
    draft: &mut Option<Value>,
) -> io::Result<DialogReply<ElicitationResponse>> {
    if crate::runtime::active_interrupt().is_some_and(|interrupt| interrupt.requested()) {
        return Ok(DialogReply::Cancelled);
    }
    let title = format!("MCP request from {server}");
    let _reporter = Question::report(&title);
    let dialog = Dialog { rich };
    dialog.line(&title);
    for line in safe_text(&request.message).lines() {
        dialog.line(&format!("  {line}"));
    }
    if deferrable {
        dialog.line("Esc answers later.");
    }
    match &request.mode {
        ElicitationMode::Form(form) => dialog.form(form, draft).await,
        ElicitationMode::Url { url, host, .. } => dialog.url(url, host).await,
    }
}

struct Question(Reporter);

impl Question {
    fn report(text: &str) -> Self {
        let mut reporter = Reporter::from_env();
        reporter.report(AgentState::Question(text));
        Self(reporter)
    }
}

impl Drop for Question {
    fn drop(&mut self) {
        self.0
            .report(AgentState::Working("Continuing after MCP request"));
    }
}

struct Dialog {
    rich: bool,
}

impl Dialog {
    fn line(&self, text: &str) {
        eprint!(
            "{}{ending}",
            safe_text(text),
            ending = if self.rich { "\r\n" } else { "\n" }
        );
    }

    async fn read(&self, question: &str) -> io::Result<DialogReply<String>> {
        if self.rich {
            self.line(question);
        } else {
            eprint!("{question} ");
        }
        io::stderr().flush()?;
        tui::read_terminal_reply_with_escape(self.rich).await
    }

    async fn form(
        &self,
        form: &ElicitationForm,
        draft: &mut Option<Value>,
    ) -> io::Result<DialogReply<ElicitationResponse>> {
        let schema = form.schema();
        let fields: Vec<_> = schema["properties"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, field)| Field {
                name,
                schema: field,
                required: schema["required"]
                    .as_array()
                    .is_some_and(|required| required.iter().any(|key| key == name)),
            })
            .collect();
        let content = draft.get_or_insert_with(|| {
            Value::Object(
                fields
                    .iter()
                    .filter_map(|field| {
                        Some((field.name.to_owned(), field.schema.get("default")?.clone()))
                    })
                    .collect(),
            )
        });
        loop {
            for (index, field) in fields.iter().enumerate() {
                let value = content
                    .get(field.name)
                    .map_or_else(|| "(unset)".to_owned(), Value::to_string);
                self.line(&format!(
                    "  {}. {} = {}{}",
                    index + 1,
                    field.label(),
                    value,
                    if field.required { " (required)" } else { "" }
                ));
            }
            let choice = match self
                .read("Enter a field number or send, decline, cancel:")
                .await?
            {
                DialogReply::Accepted(choice) => choice,
                DialogReply::Escaped => return Ok(DialogReply::Escaped),
                DialogReply::Cancelled => return Ok(DialogReply::Cancelled),
            };
            match choice.trim() {
                "send" => {
                    if let Some(error) = form.validation_error(content) {
                        self.line(&format!("The form is invalid: {error}"));
                        continue;
                    }
                    return Ok(DialogReply::Accepted(ElicitationResponse::Accept(
                        std::mem::take(content.as_object_mut().expect("form response object")),
                    )));
                }
                "decline" => return Ok(DialogReply::Accepted(ElicitationResponse::Decline)),
                "cancel" => return Ok(DialogReply::Cancelled),
                index => {
                    let field = index
                        .parse::<usize>()
                        .ok()
                        .and_then(|index| index.checked_sub(1))
                        .and_then(|index| fields.get(index));
                    let Some(field) = field else {
                        self.line("Choose a listed field number, send, decline, or cancel.");
                        continue;
                    };
                    let value = match self.edit(field).await? {
                        DialogReply::Accepted(value) => value,
                        DialogReply::Escaped => return Ok(DialogReply::Escaped),
                        DialogReply::Cancelled => return Ok(DialogReply::Cancelled),
                    };
                    let values = content.as_object_mut().expect("form response object");
                    if let Some(value) = value {
                        values.insert(field.name.to_owned(), value);
                    } else {
                        values.remove(field.name);
                    }
                }
            }
        }
    }

    async fn edit(&self, field: &Field<'_>) -> io::Result<DialogReply<Option<Value>>> {
        self.line(&field.label());
        if let Some(description) = field.schema["description"].as_str() {
            self.line(&format!("  {}", single_line(description)));
        }
        let mut constraints = field.schema.clone();
        if let Some(constraints) = constraints.as_object_mut() {
            for key in ["title", "description", "default"] {
                constraints.remove(key);
            }
        }
        self.line(&format!("  {constraints}"));
        loop {
            let answer = match self.read("Enter a value (or :omit):").await? {
                DialogReply::Accepted(answer) => answer,
                DialogReply::Escaped => return Ok(DialogReply::Escaped),
                DialogReply::Cancelled => return Ok(DialogReply::Cancelled),
            };
            let value = answer.trim_end_matches(['\r', '\n']);
            if value == ":omit" {
                return Ok(DialogReply::Accepted(None));
            }
            if field.schema["type"] == "string" && !value.starts_with('"') {
                return Ok(DialogReply::Accepted(Some(Value::String(value.to_owned()))));
            }
            match serde_json::from_str(value) {
                Ok(value) => return Ok(DialogReply::Accepted(Some(value))),
                Err(error) => self.line(&format!("Enter a JSON value for this field: {error}")),
            }
        }
    }

    async fn url(&self, url: &str, host: &str) -> io::Result<DialogReply<ElicitationResponse>> {
        self.line(&format!("Host: {host}"));
        self.line(&format!("URL: {url}"));
        loop {
            match self.read("Enter open, decline, or cancel:").await? {
                DialogReply::Accepted(reply) => match reply.trim() {
                    "open" => {
                        return Ok(DialogReply::Accepted(ElicitationResponse::Accept(
                            Map::new(),
                        )));
                    }
                    "decline" => return Ok(DialogReply::Accepted(ElicitationResponse::Decline)),
                    "cancel" => return Ok(DialogReply::Cancelled),
                    _ => self.line("Choose open, decline, or cancel."),
                },
                DialogReply::Escaped => return Ok(DialogReply::Escaped),
                DialogReply::Cancelled => return Ok(DialogReply::Cancelled),
            }
        }
    }
}

struct Field<'a> {
    name: &'a str,
    schema: &'a Value,
    required: bool,
}

impl Field<'_> {
    fn label(&self) -> String {
        let name = single_line(self.name);
        self.schema["title"].as_str().map_or_else(
            || name.clone(),
            |title| format!("{} ({name})", single_line(title)),
        )
    }
}

fn single_line(text: &str) -> String {
    safe_text(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(in crate::mcp) fn open_url(url: &str) {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    match tokio::process::Command::new(program)
        .arg(url)
        .env_remove("MCP_CLIENT_SECRET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            tokio::spawn(async move {
                match child.wait().await {
                    Ok(status) if status.success() => {}
                    Ok(status) => eprintln!("Cannot open MCP URL: {program} exited with {status}"),
                    Err(error) => eprintln!("Cannot open MCP URL: {error}"),
                }
            });
        }
        Err(error) => eprintln!("Cannot open MCP URL: {error}"),
    }
}
