use std::io::{self, IsTerminal};
use std::path::Path;

use noa_code_core::StopReason;
use noa_code_tools::ApprovalRequest;

use crate::approval_dialog::{approve_action, approve_action_tui};
use crate::plugin_reload::PluginReload;
use crate::print_notices::write_print_report;
use crate::{doctor, mcp, permission_controls, print_output};

impl PluginReload<'_> {
    pub(crate) fn local_doctor(&self, text: &str) -> bool {
        doctor::skill_command(text)
            || doctor::command(text)
            || (!self.doctor_prompt_audit_enabled && doctor::audit_invocation(text).is_some())
    }

    pub(crate) fn doctor_report(
        &self,
        text: &str,
        history: &[noa_code_core::Message],
        mcp: &mcp::Connections,
        usage_source: doctor::UsageSource<'_>,
    ) -> doctor::Report {
        let listing = || {
            if self.skill_listing_enabled {
                self.files.model_skill_listing_bytes()
            } else {
                Vec::new()
            }
        };
        if doctor::skill_command(text) {
            return doctor::Report::local(
                doctor::ExtensionUsage::from_history(history).skills_report(listing()),
            );
        }
        if !self.doctor_enabled {
            return doctor::Report::local("The /doctor command is disabled.".into());
        }
        if doctor::audit_invocation(text).is_some() && !self.doctor_prompt_audit_enabled {
            return doctor::Report::local(
                "The /doctor prompt-audit command requires the claude-api bundled skill.".into(),
            );
        }
        let setup = doctor::report(
            self.cwd,
            self.config,
            self.sources,
            self.explicit,
            self.managed_plugins.directory(),
        );
        let usage = doctor::ExtensionUsage::from_history(history);
        let (plugins, errors) = self
            .sdk_inventory
            .lock()
            .expect("SDK plugin inventory")
            .clone();
        let extensions = usage.extensions_report(mcp, self.directories, &plugins, errors);
        let instructions = doctor::instruction_report(
            self.cwd,
            self.directories,
            &self.files.explicit_workspace_directories(),
        );
        let (weekly, recommendations) = usage_source.report();
        doctor::Report {
            text: format!(
                "{setup}\n\n{extensions}\n\n{}\n\n{instructions}\n\n{weekly}",
                usage.skills_report(listing())
            ),
            recommendations,
        }
    }

    pub(crate) fn write_doctor_report(
        &self,
        output: Option<&mut print_output::Output>,
        text: &str,
        history: &[noa_code_core::Message],
        mcp: &mcp::Connections,
        usage_source: doctor::UsageSource<'_>,
    ) -> io::Result<()> {
        let report = self.doctor_report(text, history, mcp, usage_source).text;
        if let Some(output) = output {
            let command = if doctor::skill_command(text) {
                "skill-doctor"
            } else {
                "doctor"
            };
            output.finish_local(&report, Some(command))
        } else {
            write_print_report(None, &StopReason::EndTurn, &report)
        }
    }

    pub(crate) fn offer_doctor_repairs(
        &self,
        rich: bool,
        permissions: &permission_controls::Controls,
    ) {
        if !self.doctor_enabled || !io::stdin().is_terminal() || !io::stderr().is_terminal() {
            return;
        }
        let allows_update = |path: &Path| {
            self.rules.permits_confirmed_file_update(
                self.cwd,
                path,
                self.permissions,
                self.protected,
            )
        };
        let approve = if rich {
            approve_action_tui
        } else {
            approve_action
        };
        let settings = doctor::repairs(
            self.cwd,
            self.config,
            self.sources,
            self.rules,
            self.permissions,
            self.protected,
        );
        let instructions = doctor::instruction_repairs(
            self.directories,
            &self.files.explicit_workspace_directories(),
            allows_update,
        );
        for repair in settings.into_iter().chain(instructions) {
            let kind = repair.kind();
            let proposal = repair.proposal();
            let request = ApprovalRequest::Tool {
                name: kind,
                target: &proposal,
            };
            if approve(request) {
                if !allows_update(repair.path()) || !repair.references_allowed(self.directories) {
                    eprintln!("Permissions changed before the {kind} could be applied.");
                    continue;
                }
                match repair.apply() {
                    Ok(()) => {
                        println!("Applied: {proposal}");
                        if kind == "instruction repair" {
                            println!("Start a new session to load the revised instructions.");
                        }
                    }
                    Err(error) => eprintln!("Cannot apply {kind}: {error}"),
                }
            }
        }
        doctor::offer_read_permissions(self.cwd, permissions, allows_update, approve);
        doctor::offer_auto_default(permissions, allows_update, approve);
    }
}
