use noa_code_core::async_trait;
use serde_json::json;

use super::output::{event, nonempty_string};
use super::tool_dispatch::ToolHookAnswer;
use super::tool_hooks::ToolHooks;
use super::{SKILL_SHELL, ToolEvent};
use crate::managed_sessions::random_session_id;

#[async_trait]
impl noa_code_tools::SkillShellGuard for ToolHooks {
    async fn check(
        &self,
        call: noa_code_tools::SkillShellInput<'_>,
    ) -> noa_code_tools::SkillShellDecision {
        use noa_code_tools::SkillShellDecision;

        let mut input = self.base_input(SKILL_SHELL);
        let Ok(id) = random_session_id() else {
            return SkillShellDecision::Stop("cannot allocate a skill command ID".into());
        };
        let args = json!({"command":call.command});
        input["tool_name"] = json!("Bash");
        input["tool_input"] = args.clone();
        input["tool_use_id"] = json!(id);
        input["command_name"] = json!(call.name);
        input["command_source"] = json!(call.source);
        input["invoked_by"] = json!(call.invoked_by);
        let answers = futures_util::future::join_all(self.command_tool_hooks(
            ToolEvent::SkillShell,
            "Bash",
            &args,
            &input,
        ))
        .await;
        let mut blocked = None;
        for answer in answers.into_iter().flatten() {
            match answer {
                ToolHookAnswer::Output(output, _) if output["async"] != true => {
                    if let Some(message) = nonempty_string(&output["systemMessage"]) {
                        self.emit_notice(event("notice", format!("{SKILL_SHELL} says: {message}")));
                    }
                    if output["continue"] == false {
                        return SkillShellDecision::Stop(
                            nonempty_string(&output["stopReason"])
                                .unwrap_or("Hook requested stop")
                                .to_owned(),
                        );
                    }
                    let specific = &output["hookSpecificOutput"];
                    if output["decision"] == "block"
                        || matches!(
                            specific["permissionDecision"].as_str(),
                            Some("deny" | "ask" | "defer")
                        )
                        || specific.get("updatedInput").is_some()
                    {
                        let reason = nonempty_string(&specific["permissionDecisionReason"])
                            .or_else(|| nonempty_string(&output["reason"]))
                            .unwrap_or("Hook blocked the skill command");
                        blocked.get_or_insert_with(|| reason.to_owned());
                    }
                }
                ToolHookAnswer::Warning { notice, block } => {
                    self.emit_notice(notice);
                    blocked = blocked.or(block);
                }
                ToolHookAnswer::Output(_, _) => (),
            }
        }
        if let Some(reason) = blocked {
            self.emit_notice(event(
                "warning",
                format!(
                    "Not run in /{}: {} (blocked by hook: {reason})",
                    call.name, call.command
                ),
            ));
            SkillShellDecision::Skip(reason)
        } else {
            SkillShellDecision::Run
        }
    }
}
