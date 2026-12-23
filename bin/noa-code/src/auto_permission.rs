use noa_code_agent::response_text;

mod classifier;
mod client;
mod command;
mod context;
mod denials;
mod fallback;
pub(crate) mod git_amend;
mod review;
mod rules;
pub(crate) mod setup;
#[cfg(test)]
mod tests;
mod worktree;

pub(crate) use classifier::Classifier;
pub(crate) use client::policy_client;
pub(crate) use command::Command;
pub(crate) use denials::{Denial, Denials, ReviewedAction};
pub(crate) use fallback::{BlockLimit, Fallback, FallbackSession};
pub(crate) use review::{ReviewOptions, Verdict};
pub(crate) use rules::{EDITABLE_FIELDS, Policy, validate_auto_mode_field};

const MAX_HISTORY_BYTES: usize = 24_000;

fn prefix(text: &str, bytes: usize) -> &str {
    &text[..text.floor_char_boundary(bytes)]
}
