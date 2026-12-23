use std::path::{Path, PathBuf};

use noa_code_agent::{SessionConfig, SystemPromptUpdate, validate_saved_instructions};

use crate::runtime;
use crate::session_start::check_saved_instruction_sources;
use crate::settings::InstructionSettings;

pub(crate) struct PromptOptions {
    pub(crate) replacement: (Option<String>, Option<PathBuf>),
    pub(crate) appendix: (Option<String>, Option<PathBuf>),
    pub(crate) default: String,
    pub(crate) snapshot: bool,
    pub(crate) exclude_dynamic_sections: bool,
}

impl PromptOptions {
    pub(crate) fn build(&self, primary: &str) -> Result<(String, std::ops::Range<usize>), String> {
        let mut system = prompt_text(self.replacement.0.as_deref(), self.replacement.1.as_deref())?
            .unwrap_or_else(|| self.default.clone());
        let start = system.len();
        system.push_str(primary);
        let range = start..system.len();
        if let Some(appendix) = prompt_text(self.appendix.0.as_deref(), self.appendix.1.as_deref())?
        {
            append_prompt(&mut system, &appendix);
        }
        Ok((system, range))
    }

    pub(crate) fn relocates_dynamic_sections(
        &self,
        system: &str,
        saved_dynamic_context: bool,
    ) -> bool {
        self.replacement.0.is_none()
            && self.replacement.1.is_none()
            && matches!(
                self.default.as_str(),
                noa_code_agent::HARNESS_PROMPT
                    | noa_code_agent::SIMPLE_HARNESS_PROMPT
                    | "You are a coding assistant."
            )
            && system.starts_with(&self.default)
            && (self.exclude_dynamic_sections || saved_dynamic_context)
    }
}

pub(crate) fn prompt_text(
    text: Option<&str>,
    file: Option<&Path>,
) -> Result<Option<String>, String> {
    let Some(path) = file else {
        return Ok(text.map(str::to_owned));
    };
    let mut prompt = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read system prompt file {}: {error}", path.display()))?;
    if let Some(text) = text {
        append_prompt(&mut prompt, text);
    }
    Ok(Some(prompt))
}

pub(crate) fn append_prompt(prompt: &mut String, text: &str) {
    if !prompt.is_empty() && !text.is_empty() {
        prompt.push_str("\n\n");
    }
    prompt.push_str(text);
}

pub(crate) fn conversation_prompt(
    snapshot: Option<&SessionConfig>,
    saved_range: Option<std::ops::Range<usize>>,
    options: &PromptOptions,
    instructions: &InstructionSettings,
) -> Result<(String, std::ops::Range<usize>), String> {
    if let Some(config) = snapshot {
        check_saved_instruction_sources(&config.system, instructions)?;
        validate_saved_instructions(&config.system).map_err(|error| error.to_string())?;
        let system = runtime::without_verification_prompt(&config.system);
        return Ok((
            system.to_owned(),
            saved_range
                .filter(|range| range.end <= system.len())
                .unwrap_or_else(|| SystemPromptUpdate::saved_instruction_range(system)),
        ));
    }
    options.build(&instructions.primary()?)
}
