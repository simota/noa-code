use std::io;
use std::path::Path;

use noa_code_tools::{PermissionMode, SandboxControl, SandboxSettings};

use super::Controls;
use crate::settings::WheelPreferences;
use crate::tui;
use crate::tui::permission_panel::Menu;

impl Controls {
    pub(super) fn sandbox_dialog(
        &self,
        cwd: &Path,
        argument: &str,
        rich: bool,
        wheel: &WheelPreferences,
    ) -> io::Result<()> {
        const TABS: &[&str] = &["Mode", "Overrides", "Config", "Dependencies"];
        const MODES: &[&str] = &[
            "Regular permissions",
            "Auto-allow sandboxed Bash",
            "Use launch defaults",
        ];
        const OVERRIDES: &[&str] = &[
            "Require sandboxed execution",
            "Ask before an unsandboxed retry",
        ];
        let backend = noa_code_tools::sandbox_backend();
        let probe = noa_code_tools::sandbox_probe(cwd);
        let available = probe.is_ok();
        let dependency = match probe {
            Ok(()) => format!("{backend} · Available"),
            Err(error) => format!(
                "{backend} · Unavailable: {}",
                tui::safe_text(&error.to_string())
            ),
        };
        let configured_profile =
            self.rules
                .probe_configured_sandbox(cwd, self.base, &self.protected);
        let profile_status = match &configured_profile {
            Ok(()) => "Configured sandbox · Available".to_owned(),
            Err(error) => format!(
                "Configured sandbox · Unavailable: {}",
                tui::safe_text(&error.to_string())
            ),
        };
        let mut menu = Menu::new("Sandbox", TABS, if available { 0 } else { 3 });
        loop {
            let settings = self.rules.sandbox_settings();
            let operating_mode = if !settings.enabled() {
                "Launch defaults"
            } else if settings.auto_allow() {
                "Auto-allow sandboxed Bash"
            } else {
                "Regular permissions"
            };
            let readonly = !available
                || self.rules.sandbox_controls_overridden()
                || self.files.local_path().is_none();
            let details = self.sandbox_details(cwd, &settings, operating_mode, readonly);
            let report = || {
                details
                    .iter()
                    .chain([&dependency, &profile_status])
                    .map(|line| tui::safe_text(line))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            if !argument.is_empty() || !rich || !tui::available() || tui::screen_reader::enabled() {
                println!("{}", report());
                return Ok(());
            }
            let mode_rows = if readonly {
                vec![operating_mode]
            } else {
                MODES.to_vec()
            };
            let override_rows = if readonly {
                vec![details[2].as_str()]
            } else {
                OVERRIDES.to_vec()
            };
            let rows = [
                mode_rows,
                override_rows,
                details.iter().map(String::as_str).collect(),
                vec![dependency.as_str(), profile_status.as_str()],
            ];
            let Some((tab, index)) =
                menu.read(&format!("{operating_mode} · {backend}"), &rows, wheel)?
            else {
                return Ok(());
            };
            let Some(fields) = sandbox_fields(tab, index, readonly) else {
                tui::transcript::Transcript::open_report(TABS[tab], &report())?;
                continue;
            };
            if tab == 0
                && index < 2
                && settings.fail_if_unavailable()
                && let Err(error) = &configured_profile
            {
                tui::transcript::Transcript::open_report(
                    "Sandbox settings not changed",
                    &error.to_string(),
                )?;
                continue;
            }
            match self.files.save_sandbox(&self.rules, &fields) {
                Ok(()) => self.update_prompt(),
                Err(error) => tui::transcript::Transcript::open_report(
                    "Sandbox settings not changed",
                    &error.to_string(),
                )?,
            }
        }
    }

    fn sandbox_details(
        &self,
        cwd: &Path,
        settings: &SandboxSettings,
        operating_mode: &str,
        readonly: bool,
    ) -> Vec<String> {
        let mut scope = self.rules.sandbox_mode(self.base);
        if settings.enabled() && scope == PermissionMode::Full {
            scope = PermissionMode::WorkspaceWrite;
        }
        let mut details = vec![
            format!("Sandbox mode · {operating_mode}"),
            format!("Shell isolation · {}", scope.name()),
            format!(
                "Unsandboxed retry · {}",
                if settings.allows_unsandboxed() {
                    "Ask for approval"
                } else {
                    "Disabled"
                }
            ),
            format!(
                "Bash · {}",
                if self.rules.can_use_bash() {
                    "Permitted by settings"
                } else {
                    "Blocked by permission or sandbox settings"
                }
            ),
            format!("Working directory · {}", cwd.display()),
        ];
        details.extend(
            self.rules
                .additional_directories()
                .iter()
                .map(|path| format!("Additional directory · {}", path.display())),
        );
        if settings.enabled() {
            details.extend(
                settings
                    .write_paths()
                    .map(|path| format!("Sandbox write path · {}", path.display())),
            );
            details.extend(
                settings
                    .denied_reads()
                    .map(|path| format!("Sandbox read denial · {}", path.display())),
            );
            details.extend(
                settings
                    .denied_writes()
                    .map(|path| format!("Sandbox write denial · {}", path.display())),
            );
        }
        if settings.strict_network() && settings.unsupported().is_empty() {
            details.push("Network · Empty strict allowlist".into());
        }
        if settings.fail_if_unavailable() {
            details.push("Startup · Sandbox required when enabled".into());
        }
        if settings.enabled() && !settings.unsupported().is_empty() {
            details.push(format!(
                "Unsupported sandbox settings · {}",
                settings
                    .unsupported()
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if readonly {
            details.push("Local sandbox settings are read-only in this session".into());
        }
        details
    }
}

fn sandbox_fields(
    tab: usize,
    index: usize,
    readonly: bool,
) -> Option<Vec<(SandboxControl, Option<bool>)>> {
    Some(match (tab, index, readonly) {
        (0, index, false) if index < 2 => vec![
            (SandboxControl::Enabled, Some(true)),
            (SandboxControl::AutoAllow, Some(index == 1)),
        ],
        (0, _, false) => vec![
            (SandboxControl::Enabled, None),
            (SandboxControl::AutoAllow, None),
        ],
        (1, index, false) => vec![(SandboxControl::AllowUnsandboxed, Some(index == 1))],
        _ => return None,
    })
}
