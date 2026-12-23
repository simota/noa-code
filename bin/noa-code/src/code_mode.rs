mod activation;
mod bridge;
mod repl_tool;
#[cfg(test)]
mod tests;

pub(crate) use activation::{
    AvailabilityContext, CodeModeEnvSources, CodeModeRequest, CodeModeState,
    check_resume_compatibility, confirm_first_session, evaluate_availability, resolve_request,
};
pub(crate) use repl_tool::{ReplTool, format_repl_replacement};

pub(crate) const ENV: &str = "CLAUDE_CODE_EXPERIMENTAL_CODE_MODE";
pub(crate) const REPL_TOOL_NAME: &str = "REPL";

pub(crate) const SYSTEM_PROMPT_APPENDIX: &str = "Code Mode is active. Use the `REPL` tool to run JavaScript that invokes session tools (`$`, `bash`, `read`, `edit`, `write`, `grep`, `glob`, `tool`) in parallel or sequence, filters intermediate output in code, and returns only the final result.";
