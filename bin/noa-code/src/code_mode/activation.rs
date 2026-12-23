use noa_code_tools::PermissionRules;

use super::REPL_TOOL_NAME;
use crate::providers::Backend;
use crate::tool_selection::Selection;

const ACTIVE_NOTICE: &str =
    "Code Mode (experimental) is on · this session can be resumed only with Code Mode on";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CodeModeEnvSources {
    pub managed: Option<String>,
    pub flag: Option<String>,
    pub user: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodeModeRequest {
    Off,
    BlockedByOrg,
    Requested,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CodeModeState {
    Off,
    Active,
    Unavailable(String),
}

impl CodeModeState {
    pub(crate) fn is_active(&self) -> bool {
        matches!(self, Self::Active)
    }

    pub(crate) fn startup_notice(&self) -> Option<String> {
        match self {
            Self::Off => None,
            Self::Active => Some(ACTIVE_NOTICE.to_owned()),
            Self::Unavailable(reason) => Some(format!(
                "Code Mode (experimental) isn't available: {reason}"
            )),
        }
    }

    pub(crate) fn status_value(&self) -> Option<String> {
        match self {
            Self::Off => None,
            Self::Active => Some("On (experimental)".into()),
            Self::Unavailable(reason) => Some(format!("Unavailable ({reason})")),
        }
    }
}

fn norm_env(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

pub(crate) fn resolve_request(
    sources: &CodeModeEnvSources,
    shell: Option<&str>,
) -> CodeModeRequest {
    let managed = norm_env(sources.managed.as_deref());
    let flag = norm_env(sources.flag.as_deref());
    let user = norm_env(sources.user.as_deref());
    let shell = norm_env(shell);

    if managed == Some("0") {
        let user_asked = flag == Some("1") || user == Some("1") || shell == Some("1");
        return if user_asked {
            CodeModeRequest::BlockedByOrg
        } else {
            CodeModeRequest::Off
        };
    }

    if flag == Some("0") || user == Some("0") || shell == Some("0") {
        return CodeModeRequest::Off;
    }

    if managed == Some("1") {
        if user == Some("1") || flag == Some("1") {
            return CodeModeRequest::Requested;
        }
        return CodeModeRequest::Off;
    }

    if user == Some("1") || flag == Some("1") || shell == Some("1") {
        CodeModeRequest::Requested
    } else {
        CodeModeRequest::Off
    }
}

pub(crate) struct AvailabilityContext<'a> {
    pub backend: Backend,
    pub model: &'a str,
    pub interactive_terminal: bool,
    pub background_worker: bool,
    pub gateway: bool,
    pub api_key_helper_or_custom_auth: bool,
    pub restricted: bool,
    pub selection: &'a Selection,
    pub rules: &'a PermissionRules,
}

pub(super) fn supports_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let stripped = lower
        .split_once('[')
        .map_or(lower.as_str(), |(base, _)| base);
    let parts: Vec<&str> = stripped
        .split(['-', '.', '_', '/', ':'])
        .filter(|part| !part.is_empty())
        .collect();
    for (idx, part) in parts.iter().enumerate() {
        let family_min = match *part {
            "opus" | "sonnet" | "haiku" => Some((5u32, 5u32)),
            "fable" => Some((5u32, 2u32)),
            _ => None,
        };
        let Some((min_major, min_minor)) = family_min else {
            continue;
        };
        let major = parts.get(idx + 1).and_then(|s| s.parse::<u32>().ok());
        let minor = parts.get(idx + 2).and_then(|s| s.parse::<u32>().ok());
        if let (Some(major), Some(minor)) = (major, minor) {
            if (major, minor) >= (min_major, min_minor) {
                return true;
            }
        } else if let Some(major) = major
            && major > min_major
        {
            return true;
        }
    }
    false
}

pub(crate) fn evaluate_availability(
    request: CodeModeRequest,
    ctx: &AvailabilityContext<'_>,
) -> CodeModeState {
    match request {
        CodeModeRequest::Off => CodeModeState::Off,
        CodeModeRequest::BlockedByOrg => {
            CodeModeState::Unavailable("your organization's settings don't allow it".into())
        }
        CodeModeRequest::Requested => {
            if ctx.background_worker {
                return CodeModeState::Unavailable("it doesn't work in background jobs".into());
            }
            if !ctx.interactive_terminal {
                return CodeModeState::Unavailable(
                    "it only works in an interactive terminal session".into(),
                );
            }
            if ctx.backend != Backend::Anthropic {
                return CodeModeState::Unavailable("it only works with the Anthropic API".into());
            }
            if ctx.gateway {
                return CodeModeState::Unavailable(
                    "it isn't offered yet through a gateway or proxy".into(),
                );
            }
            if ctx.api_key_helper_or_custom_auth {
                return CodeModeState::Unavailable("it doesn't work with an API key helper".into());
            }
            if !supports_model(ctx.model) {
                return CodeModeState::Unavailable(
                    "it only works with Opus 5.5, Sonnet 5.5 and later models".into(),
                );
            }
            if ctx.restricted
                || !ctx.selection.permits(REPL_TOOL_NAME)
                || !ctx.rules.permits_tool(REPL_TOOL_NAME)
            {
                return CodeModeState::Unavailable("this launch's tool options".into());
            }
            CodeModeState::Active
        }
    }
}

pub(crate) fn confirm_first_session(
    evaluated: CodeModeState,
    confirmed: bool,
    ask: impl FnOnce() -> std::io::Result<bool>,
    remember: impl FnOnce() -> std::io::Result<()>,
) -> CodeModeState {
    if !evaluated.is_active() || confirmed {
        return evaluated;
    }
    match ask() {
        Ok(true) => match remember() {
            Ok(()) => CodeModeState::Active,
            Err(_) => CodeModeState::Unavailable("couldn't save your answer".into()),
        },
        Ok(false) | Err(_) => CodeModeState::Off,
    }
}

pub(crate) fn check_resume_compatibility(
    saved_code_mode: bool,
    current_state: &CodeModeState,
) -> Result<CodeModeState, String> {
    if saved_code_mode {
        if current_state.is_active() {
            Ok(CodeModeState::Active)
        } else {
            let suffix = match current_state {
                CodeModeState::Unavailable(reason) => format!(" ({reason})"),
                _ => String::new(),
            };
            Err(format!(
                "This session was started with Code Mode and can be resumed only with CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1{suffix}."
            ))
        }
    } else {
        Ok(CodeModeState::Off)
    }
}
