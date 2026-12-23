use std::path::PathBuf;
use std::time::Duration;

use noa_code_core::{ToolContext, ToolOutput};

use crate::resolve;

pub(crate) const GREP_MAX_MATCHES: usize = 500;
const GREP_MAX_LINE_CHARS: usize = 400;
pub(crate) const GREP_MAX_CHARS: usize = 64_000;
const GLOB_MAX_FILES: usize = 100;

mod glob;
mod grep;
mod page;
mod system_rg;
#[cfg(test)]
mod tests;
mod walk;

pub use glob::Glob;
#[cfg(test)]
pub(crate) use glob::{GlobOptions, glob};
pub use grep::Grep;

fn search_path(cx: &ToolContext, path: Option<&str>) -> Result<PathBuf, ToolOutput> {
    let path = path.unwrap_or(".");
    check_nul(path, "path")?;
    Ok(resolve(cx, path))
}

fn check_nul(value: &str, field: &str) -> Result<(), ToolOutput> {
    if value.contains('\0') {
        return Err(ToolOutput::rejected(format!(
            "Remove the null byte from {field}."
        )));
    }
    Ok(())
}

fn search_timeout_error(tool: &str, timeout: Duration) -> ToolOutput {
    let secs = timeout.as_secs();
    ToolOutput::error(format!("{tool} timed out after {secs}s"))
}
