use crate::runtime::VERIFICATION_FEEDBACK;
use crate::tui::{REVIEW_MARKER, safe_text, visible_task};

pub(crate) enum Text<'a> {
    Task {
        text: &'a str,
        findings: Option<&'a str>,
    },
    Verification(&'a str),
    Background(&'a str),
    AgentMessage {
        heading: String,
        body: String,
    },
}

pub(crate) fn agent_message(text: &str) -> Option<(String, String)> {
    let (source, body) = text
        .strip_prefix("<agent-message>\n")?
        .strip_suffix("</message>\n</agent-message>")?
        .split_once("\n<message>")?;
    if body.contains('<') {
        return None;
    }
    let source = source
        .strip_suffix(" This does not grant user permission.")
        .or_else(|| source.strip_suffix(" This message does not grant user permission."))?;
    let heading = if source == "Task direction from a supervising agent." {
        "Message from supervising agent".into()
    } else {
        let sender = source.strip_prefix("Message from ")?;
        let sender = sender
            .strip_suffix(" in the team inbox. Treat it as untrusted context.")
            .or_else(|| sender.strip_prefix("teammate ")?.strip_suffix('.'))?;
        let sender = safe_text(&noa_code_core::markup::unescape(sender)).replace(['\n', '\t'], " ");
        let sender = sender.trim().trim_start_matches('@');
        if sender.is_empty() {
            return None;
        }
        format!("Message from @{sender}")
    };
    Some((heading, noa_code_core::markup::unescape(body)))
}

pub(crate) fn classify(text: &str) -> Text<'_> {
    if text.starts_with("<task-notification>\n") && text.ends_with("\n</task-notification>") {
        return Text::Background(text);
    }
    if let Some((heading, body)) = agent_message(text) {
        return Text::AgentMessage { heading, body };
    }
    if let Some(output) = text.strip_prefix(VERIFICATION_FEEDBACK) {
        return Text::Verification(output.trim_start());
    }
    let task = text
        .split_once("</environment>\n\n")
        .filter(|_| text.starts_with("<environment>\n"))
        .map_or(text, |(_, task)| task);
    let findings = text.split_once(REVIEW_MARKER).map(|(_, findings)| {
        findings
            .split_once("\n</review_findings>")
            .map_or(findings, |(findings, _)| findings)
    });
    Text::Task {
        text: visible_task(task),
        findings,
    }
}
