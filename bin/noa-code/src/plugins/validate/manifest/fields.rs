use serde_json::Value;

use super::super::FileReport;
use super::{ARRAYS, OBJECTS, PATHS, STRINGS};

fn value_type(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

pub(super) fn expected(report: &mut FileReport, field: &str, value: Option<&Value>, wanted: &str) {
    let actual = value_type(value);
    if actual != wanted {
        report.error(
            field,
            format!("Invalid input: expected {wanted}, received {actual}"),
        );
    }
}

pub(super) fn name(field: &str, value: Option<&Value>, report: &mut FileReport) {
    if let Some(name) = value.and_then(Value::as_str) {
        if name.is_empty() {
            report.error(field, "Name must not be empty");
        } else if name.contains(char::is_whitespace) {
            report.error(
                field,
                "Plugin name cannot contain spaces. Use kebab-case (e.g., \"my-plugin\")",
            );
        } else if name.contains(|ch: char| {
            ch.is_control()
                || "\\/@:".contains(ch)
                || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        }) {
            report.error(
                field,
                "Name contains a character that cannot be used in a plugin ID",
            );
        }
    } else {
        expected(report, field, value, "string");
    }
}

pub(super) fn unknown(report: &mut FileReport, field: String, key: &str) {
    report.warn(
        field,
        format!("Unknown field '{key}'. Claude Code ignores it at load time."),
    );
}

pub(super) fn known_plugin_field(key: &str) -> bool {
    matches!(
        key,
        "$schema" | "name" | "defaultEnabled" | "mod" | "mcpServers" | "network"
    ) || [STRINGS, OBJECTS, ARRAYS, PATHS]
        .iter()
        .any(|fields| fields.contains(&key))
}

pub(super) fn author(report: &mut FileReport, field: &str, value: &Value) {
    expected(report, field, Some(value), "object");
    if value.is_object() {
        expected(
            report,
            &format!("{field}.name"),
            value.get("name"),
            "string",
        );
        for key in ["email", "url"] {
            if let Some(value) = value.get(key) {
                expected(report, &format!("{field}.{key}"), Some(value), "string");
            }
        }
    }
}

pub(super) fn name_words(name: &str) -> Vec<String> {
    name.split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

pub(super) fn brand(word: &str) -> bool {
    matches!(word, "claude" | "anthropic" | "anthropics")
}

pub(in crate::plugins) fn reserved_plugin_name(name: &str) -> bool {
    let words = name_words(name);
    words.first().is_some_and(|word| brand(word))
        || words.starts_with(&["cc".into(), "plugin".into()])
        || words.windows(2).any(|pair| {
            pair[0] == "official" && brand(&pair[1]) || brand(&pair[0]) && pair[1] == "official"
        })
}
