use crate::tui::{clip_with_ellipsis, safe_text};
use noa_code_anthropic::AdvisorResult;

pub(super) fn advisor_summary(outcome: AdvisorResult<'_>) -> (String, Option<&str>) {
    match outcome {
        AdvisorResult::Reviewed(text) => ("Advisor reviewed".into(), text),
        AdvisorResult::Declined(text) => {
            ("Advisor declined to advise on this request".into(), text)
        }
        AdvisorResult::Unavailable(reason) => {
            let reason = reason
                .map(safe_text)
                .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "));
            let status = reason
                .as_deref()
                .filter(|reason| !reason.is_empty())
                .map_or_else(
                    || "Advisor unavailable".into(),
                    |reason| format!("Advisor unavailable ({})", clip_with_ellipsis(reason, 80)),
                );
            (status, None)
        }
    }
}

pub(crate) fn advisor_status(
    pending: &mut Option<String>,
    model: Option<&str>,
    block: &serde_json::Value,
) -> Option<String> {
    if block["type"] == "server_tool_use" && block["name"] == "advisor" {
        let id = block["id"].as_str()?;
        if pending.as_deref() == Some(id) {
            return None;
        }
        *pending = Some(id.to_owned());
        return Some(model.map_or_else(
            || "Advising".into(),
            |model| format!("Advising {}", safe_text(model)),
        ));
    }
    let outcome = noa_code_anthropic::advisor_result(block)?;
    if pending.as_deref() == block["tool_use_id"].as_str() {
        *pending = None;
    }
    Some(advisor_summary(outcome).0)
}
