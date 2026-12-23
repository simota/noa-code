use std::fmt::Write as _;
use std::io::IsTerminal;
use std::io::{self, Write as _};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use noa_code_agent::SessionJournal;
use noa_code_anthropic::{CacheTtl, GatewayUsageStatus};

use super::account::{AccountUsage, prepend_account_usage};
use super::pricing::Pricing;
use crate::doctor::{Recommendation, UsageSource};

pub async fn show_interactive(
    pricing: &Pricing,
    command: &str,
    (provider, journal): (&str, &SessionJournal),
    cache_ttl: CacheTtl,
    (rich, fullscreen): (bool, bool),
    api: Option<&crate::providers::Api>,
    can_fix: impl Fn(Recommendation) -> bool,
) -> io::Result<Vec<Recommendation>> {
    if command == "stats" {
        let activity = crate::activity::Activity::load(journal)?;
        if rich {
            crate::tui::activity_panel(
                &activity,
                &pricing.report(provider, &journal.recorded_usage()),
            )?;
        } else {
            println!("{}", activity.report(crate::activity::Period::All));
        }
        return Ok(Vec::new());
    }
    let usage = journal.recorded_usage();
    if command == "cost" {
        let report = pricing.report(provider, &usage);
        if fullscreen {
            crate::tui::transcript::Transcript::open_report("Session cost", &report)?;
        } else if rich {
            crate::tui::print_report(Some("Session cost"), &report)?;
        } else {
            println!("{report}");
        }
        return Ok(Vec::new());
    }
    let session =
        pricing.session_report(provider, &usage, &journal.context().prompt_cache, cache_ttl);
    let mut account = AccountUsage::load(command, api).await;
    let mut account_report = account.report(rich);
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        println!("{}", prepend_account_usage(session, &account_report));
        return Ok(Vec::new());
    }

    let mut pages = UsageSource::Journal(journal).day_and_week().map(|report| {
        let total = report.recommendations.len();
        let fixes = report
            .recommendations
            .into_iter()
            .filter(|item| can_fix(*item))
            .collect::<Vec<_>>();
        let mut hint = "d Day · w Week".to_owned();
        if !fixes.is_empty() {
            let _ = write!(hint, " · f Fix {} of {total}", fixes.len());
        }
        UsagePage {
            report: report.text,
            hint,
            fixes,
        }
    });
    let mut panel = rich.then(crate::tui::ReportPanel::open).transpose()?;
    if panel.is_none() {
        println!(
            "{}\n",
            prepend_account_usage(session.clone(), &account_report)
        );
    }
    let mut index = 1;
    loop {
        let page = &mut pages[index];
        let retry = matches!(account.gateway, GatewayUsageStatus::Unavailable { .. });
        let retry_hint = if retry { " · r Retry" } else { "" };
        let action = if let Some(panel) = &mut panel {
            page.read_panel(panel, &session, &account_report, retry_hint)?
        } else {
            page.read_plain(retry_hint)?
        };
        let next = match action {
            UsageAction::Close => return Ok(Vec::new()),
            UsageAction::Day => 0,
            UsageAction::Week => 1,
            UsageAction::Fix if !page.fixes.is_empty() => {
                return Ok(std::mem::take(&mut page.fixes));
            }
            UsageAction::Retry if retry => {
                account = AccountUsage::fetch(api.expect("usage gateway")).await;
                account_report = account.report(rich);
                if let Some(panel) = &mut panel {
                    panel.reset_scroll();
                } else {
                    println!("{}", account_report);
                }
                continue;
            }
            _ => continue,
        };
        if next != index
            && let Some(panel) = &mut panel
        {
            panel.reset_scroll();
        }
        index = next;
    }
}

struct UsagePage {
    report: String,
    hint: String,
    fixes: Vec<Recommendation>,
}

impl UsagePage {
    fn read_panel(
        &self,
        panel: &mut crate::tui::ReportPanel,
        session: &str,
        account: &str,
        retry_hint: &str,
    ) -> io::Result<UsageAction> {
        let (title, details) = self.report.split_once('\n').unwrap_or((&self.report, ""));
        let details = prepend_account_usage(details.to_owned(), account);
        let report = format!("{title}\n{details}\n\nSession usage\n{session}");
        let hint = format!("{}{retry_hint} · ↑/↓ Scroll · Esc Close", self.hint);
        Ok(match panel.read_key(&report, &hint)? {
            None => UsageAction::Close,
            Some(KeyEvent {
                code: KeyCode::Char(ch),
                modifiers,
                ..
            }) if !modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) =>
            {
                UsageAction::shortcut(ch)
            }
            _ => UsageAction::Other,
        })
    }

    fn read_plain(&self, retry_hint: &str) -> io::Result<UsageAction> {
        println!("{}\n\n{}{retry_hint} · Enter Close", self.report, self.hint);
        print!("Usage options: ");
        io::stdout().flush()?;
        let mut reply = String::new();
        crate::tui::read_terminal_line(&io::stdin(), &mut reply)?;
        Ok(match reply.trim().as_bytes() {
            [] => UsageAction::Close,
            [ch] => UsageAction::shortcut(char::from(*ch)),
            _ => UsageAction::Other,
        })
    }
}

enum UsageAction {
    Day,
    Week,
    Fix,
    Retry,
    Close,
    Other,
}

impl UsageAction {
    fn shortcut(key: char) -> Self {
        match key {
            'd' => Self::Day,
            'w' => Self::Week,
            'f' => Self::Fix,
            'r' => Self::Retry,
            _ => Self::Other,
        }
    }
}
