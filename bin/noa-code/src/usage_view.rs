use crate::tui::split_command;

mod account;
mod interactive;
mod live;
mod pricing;
mod prompt_cache;
mod rates;
mod report;
mod spend;
#[cfg(test)]
mod tests;
mod totals;

pub(crate) use account::{AccountUsage, prepend_account_usage};
pub use interactive::show_interactive;
pub(crate) use live::{LiveReport, WorkingUsage};
pub(crate) use pricing::Pricing;
pub(crate) use prompt_cache::status_fields as status_cache;
pub use spend::{Spend, parse_budget};
pub(crate) use spend::{StatusCost, cost_warning};
pub(crate) use totals::{counts, display_counts};

pub fn command(prompt: &str) -> Option<&'static str> {
    match split_command(prompt).0 {
        "/usage" => Some("usage"),
        "/cost" => Some("cost"),
        "/stats" => Some("stats"),
        _ => None,
    }
}
