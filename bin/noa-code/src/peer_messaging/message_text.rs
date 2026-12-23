use noa_code_core::Block;
use unicode_width::UnicodeWidthStr;

use super::{DELIVERY_FAILURE_PREFIX, MESSAGE_PREFIX};
use crate::tui::{clip_with_ellipsis, safe_text};

pub(super) fn peer_context(sender: &str, address: &str, text: &str) -> Block {
    Block::ModelContext(format!(
        "<cross-session-message sender=\"{}\" address=\"{}\">\n{}\n</cross-session-message>",
        escape(sender),
        escape(address),
        escape(text)
    ))
}

pub(super) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn parts(context: &str) -> Option<(&str, &str)> {
    let (sender, rest) = context.strip_prefix(MESSAGE_PREFIX)?.split_once('"')?;
    let (_, body) = rest.split_once(">\n")?;
    Some((sender, body.strip_suffix("\n</cross-session-message>")?))
}

fn unescape(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

pub(crate) fn message(context: &str) -> Option<(String, String)> {
    let (sender, body) = parts(context)?;
    Some((unescape(sender), unescape(body)))
}

pub(crate) fn message_notice(sender: &str, body: &str) -> String {
    format!("Message from {sender}: {}", peer_preview(body))
}

pub(crate) fn delivery_failure_notice(context: &str) -> Option<String> {
    let (notice, _) = context
        .strip_prefix(DELIVERY_FAILURE_PREFIX)?
        .strip_prefix('\n')?
        .split_once('\n')?;
    Some(unescape(notice))
}

pub(crate) fn conversation_preview(title: &str, body: &str, width: usize) -> (String, bool) {
    let mut lines = body.lines();
    let first = lines.next().unwrap_or_default().replace('\t', " ");
    let multiline = lines.next().is_some();
    let omission = if multiline { "…" } else { "" };
    let preview = format!("{title}: {first}{omission}");
    let clipped = preview.width() > width;
    if clipped {
        (clip_with_ellipsis(&preview, width), true)
    } else {
        (preview, multiline)
    }
}

pub(super) fn peer_preview(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(160)
        .collect()
}

pub(super) fn one_line_status(text: &str) -> Option<String> {
    let text = safe_text(text);
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(clip_with_ellipsis(&line.replace('\t', " "), 160))
}
