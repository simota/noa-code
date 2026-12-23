use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::tui;

use super::{
    COMPANY_ANNOUNCEMENTS, DISABLE_GIT_INSTRUCTIONS, DISABLE_INSTRUCTION_FILES, RESPONSE_LANGUAGE,
    Settings, local,
};

impl Settings {
    pub(super) fn additional_instructions_enabled(&self) -> bool {
        std::env::var_os("CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD")
            .map_or(self.additional_instructions, |value| value == "1")
    }

    pub(crate) fn git_instructions_enabled(&self) -> bool {
        !self.mode.bare
            && !self.mode.safe
            && !self.mode.restricted
            && self.model_environment(DISABLE_GIT_INSTRUCTIONS).as_deref() != Some("1")
            && std::env::var_os(DISABLE_GIT_INSTRUCTIONS).is_none_or(|value| value != "1")
            && self
                .layers
                .iter()
                .rev()
                .find_map(|layer| layer.get("includeGitInstructions").and_then(Value::as_bool))
                .unwrap_or(true)
    }

    pub(crate) fn response_language(&self) -> Option<&str> {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get(RESPONSE_LANGUAGE)?.as_str())
            .filter(|language| !language.trim().is_empty())
    }

    pub(crate) fn startup_company_announcement(&self) -> Option<String> {
        let first_launch = crate::managed_sessions::first_interactive_launch().unwrap_or(false);
        let announcements = self.layers.iter().rev().find_map(|layer| {
            let values = layer.get(COMPANY_ANNOUNCEMENTS)?.as_array()?;
            values.iter().all(Value::is_string).then_some(values)
        })?;
        let count = announcements.len();
        let mut random = [0; 8];
        let index = if !first_launch
            && count > 1
            && fs::File::open("/dev/urandom")
                .and_then(|mut file| file.read_exact(&mut random))
                .is_ok()
        {
            (u64::from_ne_bytes(random) % count as u64) as usize
        } else {
            0
        };
        let text = announcements.get(index)?.as_str()?;
        let text = tui::safe_text(&tui::strip_terminal_escapes(text)).replace('\t', " ");
        (!text.trim().is_empty()).then_some(text)
    }

    pub(crate) fn pr_url_template(&self) -> Option<&str> {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get("prUrlTemplate")?.as_str())
            .map(str::trim)
            .filter(|template| !template.is_empty())
    }

    pub(super) fn instruction_files_disabled(&self) -> bool {
        self.mode.bare
            || self.mode.safe
            || self.mode.restricted
            || self.configured_environment(DISABLE_INSTRUCTION_FILES) == Some("1")
            || std::env::var_os(DISABLE_INSTRUCTION_FILES).is_some_and(|value| value == "1")
    }

    pub(super) fn instruction_excludes(&self) -> noa_code_tools::InstructionExcludes {
        noa_code_tools::InstructionExcludes::new(
            self.layers
                .iter()
                .filter_map(|layer| layer.get("claudeMdExcludes")?.as_array())
                .flatten()
                .filter_map(Value::as_str),
        )
    }

    pub fn show_clear_context_on_plan_accept(&self) -> bool {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| {
                layer
                    .get("showClearContextOnPlanAccept")
                    .and_then(Value::as_bool)
            })
            .unwrap_or(false)
    }

    pub fn plans_directory(&self, cwd: &Path) -> Option<(PathBuf, PathBuf)> {
        let configured = self
            .layers
            .iter()
            .rev()
            .find_map(|layer| layer.get("plansDirectory").and_then(Value::as_str))?;
        if configured.is_empty()
            || configured.contains('\\')
            || configured.chars().any(char::is_control)
        {
            return None;
        }
        let mut relative = PathBuf::new();
        for part in Path::new(configured).components() {
            match part {
                Component::Normal(part) => relative.push(part),
                Component::CurDir => {}
                Component::ParentDir if relative.pop() => {}
                _ => return None,
            }
        }
        let root = local::repository_worktree(cwd).unwrap_or(cwd);
        Some((root.to_owned(), relative))
    }

    pub fn worktree_uses_head(&self) -> bool {
        self.layers.iter().rev().find_map(|layer| {
            layer
                .get("worktree")
                .and_then(|options| options.get("baseRef"))
                .and_then(Value::as_str)
        }) == Some("head")
    }
}
