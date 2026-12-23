use std::io::{self, IsTerminal};

use noa_code_tools::ApprovalRequest;

use crate::approval_dialog::{approve_action, approve_action_tui};
use crate::conversation::Conversation;
use crate::providers::Backend;
use crate::runtime::Terminal;
use crate::session_status::{cloud_status_report, custom_headers_row, peer_address_row};
use crate::{context_view, doctor, ide, model_controls, tui, usage_view};

impl Conversation<'_, '_> {
    pub(crate) fn show_status(
        &self,
        composer: Option<&tui::Composer>,
        ide: Option<&ide::Session>,
    ) -> io::Result<()> {
        let model = self.model_controls.settings.request_model(
            self.provider,
            &self.config.model,
            self.model_controls.settings.permissions.planning(),
        );
        let cloud = self.api.connection_status(&model);
        if let Some(composer) = composer {
            return composer.show_session_details(self.state, true, cloud.as_ref());
        }
        let peer = peer_address_row(self.mcp.peers.as_deref());
        let code_mode_row = self
            .runtime
            .code_mode
            .status_value()
            .map(|value| format!("\nCode Mode  {}", tui::safe_text(&value)))
            .unwrap_or_default();
        println!(
            "Session status\nVersion  {}\nSession kind  interactive\nWorkspace  {}\nAccess  {}\nIDE  {}\n{peer}{}{}{code_mode_row}",
            env!("CARGO_PKG_VERSION"),
            tui::safe_text(&self.config.cwd.to_string_lossy()),
            self.runtime.permissions.name(),
            ide::status(ide),
            cloud_status_report(cloud, self.provider, &model),
            custom_headers_row(self.api.headers_helper.as_deref())
        );
        Ok(())
    }

    pub(crate) fn show_context(
        &self,
        all: bool,
        fullscreen: Option<&Terminal>,
        rich: bool,
    ) -> io::Result<()> {
        self.plugin_reload.styles.apply_live_settings();
        let system = self.runtime.agent.system_prompt();
        let view = context_view::View::current(self.config, self.state, &system);
        if let Some(terminal) = fullscreen {
            let mcp_tools = terminal.mcp_tools();
            view.show_terminal(
                all,
                &self
                    .model_controls
                    .context_window(self.provider, &self.config.model),
                context_view::available_specs(&self.runtime.agent.tools)
                    .chain(context_view::available_specs(&mcp_tools)),
                false,
            )
        } else if rich {
            view.show_inline(all)
        } else {
            view.show(all, None)
        }
    }

    pub(crate) async fn show_doctor(
        &mut self,
        text: &str,
        rich: bool,
        mut composer: Option<&mut tui::Composer>,
    ) -> io::Result<()> {
        let report = self.plugin_reload.doctor_report(
            text,
            &self.state.history.0,
            self.mcp,
            doctor::UsageSource::Journal(&self.state.journal),
        );
        if rich {
            tui::print_report(None, &report.text)?;
        } else {
            println!("{}", report.text);
        }
        if self.plugin_reload.doctor_enabled && doctor::command(text) {
            if !rich {
                println!();
            }
            self.show_context(false, None, rich)?;
            self.plugin_reload
                .offer_doctor_repairs(rich, &self.runtime.permissions);
            if io::stdin().is_terminal() && io::stderr().is_terminal() {
                let approve = if rich {
                    approve_action_tui
                } else {
                    approve_action
                };
                for recommendation in report.recommendations {
                    if self.can_fix_usage(recommendation)
                        && approve(ApprovalRequest::Tool {
                            name: "usage recommendation",
                            target: recommendation.command(),
                        })
                    {
                        self.apply_usage_fix(recommendation, composer.as_deref_mut())
                            .await?;
                    }
                }
            }
        }
        Ok(())
    }

    fn can_fix_usage(&self, recommendation: doctor::Recommendation) -> bool {
        match recommendation {
            doctor::Recommendation::Effort => {
                matches!(self.config.effort.as_str(), "max" | "xhigh")
            }
            doctor::Recommendation::Fast => self
                .model_controls
                .fast_mode_for(self.provider, &self.config.model),
        }
    }

    async fn apply_usage_fix(
        &mut self,
        recommendation: doctor::Recommendation,
        composer: Option<&mut tui::Composer>,
    ) -> io::Result<()> {
        self.select_model(
            model_controls::Command::parse(recommendation.command()).expect("usage command"),
            composer,
        )
        .await
    }

    pub(crate) async fn show_usage(
        &mut self,
        command: &str,
        rich: bool,
        mut composer: Option<&mut tui::Composer>,
    ) -> io::Result<()> {
        let api = (self.provider == Backend::Anthropic).then_some(self.api);
        let fullscreen = composer.as_deref().is_some_and(tui::Composer::fullscreen);
        let fixes = usage_view::show_interactive(
            &self.background.spend().pricing(),
            command,
            (&self.config.provider, &self.state.journal),
            self.model_controls.settings.prompt_cache_ttl(),
            (rich, fullscreen),
            api,
            |recommendation| self.can_fix_usage(recommendation),
        )
        .await?;
        let approve = if rich {
            approve_action_tui
        } else {
            approve_action
        };
        for recommendation in fixes {
            if matches!(recommendation, doctor::Recommendation::Effort)
                || approve(ApprovalRequest::Tool {
                    name: "usage recommendation",
                    target: recommendation.command(),
                })
            {
                self.apply_usage_fix(recommendation, composer.as_deref_mut())
                    .await?;
            }
        }
        Ok(())
    }
}
