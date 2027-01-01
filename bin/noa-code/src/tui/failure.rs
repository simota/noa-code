use serde_json::Value;

const KEPT: &str = "The conversation so far is kept.";

pub(crate) struct Failure {
    pub summary: String,
    pub action: String,
}

pub(crate) fn describe(error: &str) -> Failure {
    let error = error
        .strip_prefix("Model request failed: ")
        .unwrap_or(error);
    let error = error
        .split_once(". The conversation so far is kept")
        .map_or(error, |(error, _)| error);
    let (error, attempts) = match error.rsplit_once(" (after ") {
        Some((error, tail)) if tail.ends_with(" attempts)") => {
            (error, Some(tail.trim_end_matches(" attempts)")))
        }
        _ => (error, None),
    };
    let Some((status, body)) = error
        .strip_prefix("HTTP ")
        .and_then(|rest| rest.split_once(": "))
        .and_then(|(status, body)| Some((status.parse::<u16>().ok()?, body)))
    else {
        let mut summary = one_line(error);
        if let Some(attempts) = attempts {
            summary.push_str(&format!(" · {attempts} attempts"));
        }
        return Failure {
            summary,
            action: format!("{KEPT} Send the prompt again, or check /status."),
        };
    };
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let detail = parsed
        .as_ref()
        .and_then(|body| {
            body["error"]["message"]
                .as_str()
                .or(body["message"].as_str())
        })
        .map_or_else(|| one_line(body), one_line);
    let kind = parsed
        .as_ref()
        .and_then(|body| {
            body["error"]["type"]
                .as_str()
                .or(body["error"]["code"].as_str())
        })
        .map(one_line);
    let mut summary = format!("HTTP {status}");
    if let Some(kind) = kind {
        summary.push_str(&format!(" {kind}"));
    }
    if !detail.is_empty() {
        summary.push_str(&format!(" · {detail}"));
    }
    if let Some(attempts) = attempts {
        summary.push_str(&format!(" · {attempts} attempts"));
    }
    let action = match status {
        401 | 403 => format!(
            "Check the provider API key in the environment or {}, then send the prompt again. {KEPT}",
            crate::private_config::directory().map_or_else(
                || "~/.config/noa-code/env".into(),
                |directory| {
                    super::text::safe_text(&directory.join("env").display().to_string())
                }
            )
        ),
        429 => format!(
            "The provider is rate limiting requests. Wait a moment, then send the prompt again. {KEPT}"
        ),
        500..=599 => {
            format!("The provider is unavailable right now. Send the prompt again to retry. {KEPT}")
        }
        400 | 404 | 413 | 422 => format!(
            "The provider rejected the request. Check the model with /status or /model, then send a new prompt. {KEPT}"
        ),
        _ => format!("{KEPT} Send the prompt again, or check /status."),
    };
    Failure { summary, action }
}

pub(crate) fn headline(reason: &str, report: &str) -> String {
    let summary = describe(reason).summary;
    if report.starts_with("Model request failed: ") {
        format!("Model request failed: {summary}")
    } else {
        summary
    }
}

pub(crate) fn short(error: &str) -> String {
    describe(error).summary
}

fn one_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > 160 {
        format!("{}…", line.chars().take(159).collect::<String>())
    } else {
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_errors_show_the_message_and_what_to_do() {
        let failure = describe(
            r#"Model request failed: HTTP 401: {"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}. The conversation so far is kept; send a new prompt or resume the saved session to continue."#,
        );
        assert_eq!(
            failure.summary,
            "HTTP 401 authentication_error · invalid x-api-key"
        );
        assert!(failure.action.contains("API key"));
        assert!(failure.action.contains("kept"));

        let failure = describe(
            r#"HTTP 500: {"type":"error","error":{"type":"api_error","message":"Internal server error"}} (after 4 attempts)"#,
        );
        assert_eq!(
            failure.summary,
            "HTTP 500 api_error · Internal server error · 4 attempts"
        );
        assert!(failure.action.contains("unavailable"));
    }

    #[test]
    fn headline_keeps_the_failure_wording_and_the_attempts_without_the_raw_body() {
        assert_eq!(
            headline(
                r#"HTTP 401: {"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
                "Model request failed: HTTP 401: {}. The conversation so far is kept.",
            ),
            "Model request failed: HTTP 401 authentication_error · invalid x-api-key"
        );
        assert_eq!(
            headline(
                "HTTP 502: <html>\nbad gateway</html> (after 11 attempts)",
                "Model request failed: HTTP 502: <html>\nbad gateway</html> (after 11 attempts).",
            ),
            "Model request failed: HTTP 502 · <html> bad gateway</html> · 11 attempts"
        );
        assert_eq!(headline("connection refused", ""), "connection refused");
    }

    #[test]
    fn other_failures_keep_their_text() {
        let failure = describe("connection refused");
        assert_eq!(failure.summary, "connection refused");
        assert_eq!(
            describe("overloaded_error: busy (after 4 attempts)").summary,
            "overloaded_error: busy · 4 attempts"
        );
        assert_eq!(
            describe("HTTP 502: <html>bad\ngateway</html>").summary,
            "HTTP 502 · <html>bad gateway</html>"
        );
    }

    #[test]
    fn the_api_key_advice_names_the_file_that_is_read() {
        let failure = describe(r#"HTTP 401: {"type":"error"}"#);
        let file = crate::private_config::directory()
            .unwrap()
            .join("env")
            .display()
            .to_string();
        assert!(failure.action.contains(&file), "{}", failure.action);
    }
}
