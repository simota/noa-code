use super::agent_features::positive_depth;
use super::environment::enabled_switch;
use super::{
    DEFAULT_STRUCTURED_OUTPUT_ATTEMPTS, DISABLE_COST_WARNINGS, MAX_CONCURRENT_SUBAGENTS,
    MAX_STRUCTURED_OUTPUT_RETRIES, PRINT_BG_WAIT_CEILING_MS, RESUME_INTERRUPTED_TURN,
    RESUME_INTERRUPTED_TURN_MAX_AGE_MS, RESUME_PROMPT, Settings,
};

impl Settings {
    pub fn print_background_ceiling(&self) -> Option<std::time::Duration> {
        let millis = self
            .model_environment(PRINT_BG_WAIT_CEILING_MS)
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(600_000);
        (millis != 0).then(|| std::time::Duration::from_millis(millis))
    }

    pub fn interrupted_turn_resume_prompt(&self, transcript_millis: u64) -> Option<String> {
        use std::time::{SystemTime, UNIX_EPOCH};

        if self.model_environment(RESUME_INTERRUPTED_TURN).as_deref() != Some("1") {
            return None;
        }
        if let Some(bound) = self.model_environment(RESUME_INTERRUPTED_TURN_MAX_AGE_MS) {
            let bound = bound.trim().parse::<u64>().unwrap_or(3_600_000);
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            if bound != 0 && now.saturating_sub(u128::from(transcript_millis)) > u128::from(bound) {
                return None;
            }
        }
        Some(
            self.model_environment(RESUME_PROMPT)
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| "Continue from where you left off.".into()),
        )
    }

    pub fn background_bash_limits(&self, streamed: bool) -> crate::shell_mode::BackgroundLimits {
        let configured = |key| {
            self.model_environment(key)
                .and_then(|value| value.trim().parse::<u64>().ok())
                .unwrap_or_default()
        };
        let default =
            configured("BASH_DEFAULT_TIMEOUT_MS").max(if streamed { 1_800_000 } else { 600_000 });
        let max = configured("BASH_MAX_TIMEOUT_MS")
            .max(7_200_000)
            .max(default);
        crate::shell_mode::BackgroundLimits {
            default: std::time::Duration::from_millis(default),
            max: std::time::Duration::from_millis(max),
        }
    }

    pub fn concurrent_subagents(&self) -> usize {
        self.model_environment(MAX_CONCURRENT_SUBAGENTS)
            .as_deref()
            .and_then(positive_depth)
            .unwrap_or(20)
    }

    pub fn policy_skills_disabled(&self) -> bool {
        self.model_environment("CLAUDE_CODE_DISABLE_POLICY_SKILLS")
            .as_deref()
            == Some("1")
    }

    pub fn skill_listing_max_desc_chars(&self) -> usize {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get("skillListingMaxDescChars")?.as_u64())
            .filter(|&value| value > 0)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(noa_code_tools::DEFAULT_SKILL_LISTING_MAX_DESC_CHARS)
    }

    pub(super) fn skill_listing_budget_fraction(&self) -> f64 {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get("skillListingBudgetFraction")?.as_f64())
            .filter(|value| value.is_finite() && *value > 0.0 && *value <= 1.0)
            .unwrap_or(0.01)
    }

    pub fn skill_listing_char_budget(&self, context_window_tokens: Option<u64>) -> usize {
        if let Some(override_chars) = self
            .model_environment("SLASH_COMMAND_TOOL_CHAR_BUDGET")
            .and_then(|value| value.trim().parse::<usize>().ok())
            .filter(|&value| value > 0)
        {
            return override_chars;
        }
        let tokens = context_window_tokens
            .filter(|&value| value > 0)
            .unwrap_or(200_000);
        let chars = (tokens as f64) * 4.0 * self.skill_listing_budget_fraction();
        (chars.round() as usize).max(1)
    }

    pub(crate) fn cost_warnings_disabled(&self) -> bool {
        self.model_environment(DISABLE_COST_WARNINGS)
            .as_deref()
            .is_some_and(enabled_switch)
    }

    pub(crate) fn structured_output_attempts(&self) -> usize {
        self.model_environment(MAX_STRUCTURED_OUTPUT_RETRIES)
            .as_deref()
            .and_then(positive_depth)
            .unwrap_or(DEFAULT_STRUCTURED_OUTPUT_ATTEMPTS)
    }

    pub fn stop_hook_cap(&self) -> usize {
        self.model_environment("CLAUDE_CODE_STOP_HOOK_BLOCK_CAP")
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(8)
    }
}
