use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec};
use noa_code_tools::{Approval, PermissionRules};
use serde_json::{Value, json};

use super::changes::missing_task;
use super::{Board, Operation, STATUSES, board_result};
use crate::settings::DirectorySettings;
use crate::task_hooks::{Context as HookContext, Event as TaskEvent};

pub(super) struct TaskTool {
    pub(super) board: Board,
    pub(super) operation: Operation,
    pub(super) rules: Arc<PermissionRules>,
    pub(super) approve: Approval,
    pub(super) directories: DirectorySettings,
    pub(super) agent_type: Option<String>,
}

impl Tool for TaskTool {
    fn spec(&self) -> ToolSpec {
        let string = json!({"type":"string"});
        let ids = json!({"type":"array","items":string});
        let object = json!({"type":"object"});
        let (description, properties, required) = match self.operation {
            Operation::Create => (
                "Add a task to the checklist.",
                json!({"subject":string,"description":string,"activeForm":string,"metadata":object}),
                json!(["subject", "description"]),
            ),
            Operation::Update => (
                "Change a task's details, state, or dependencies. Set status to deleted to remove it. To claim an unassigned, unblocked team task, set owner to your teammate name.",
                json!({"taskId":string,"subject":string,"description":string,"activeForm":string,
                    "owner":string,"metadata":object,"status":{"type":"string","enum":["pending","in_progress","completed","deleted"]},
                    "addBlocks":ids,"addBlockedBy":ids}),
                json!(["taskId"]),
            ),
            Operation::Get => (
                "Read a task's description, status, and dependencies by ID.",
                json!({"taskId":string}),
                json!(["taskId"]),
            ),
            Operation::List => (
                "List the checklist with task IDs, statuses, owners, and outstanding dependencies.",
                json!({}),
                json!([]),
            ),
            Operation::Todo => (
                "Replace the session's checklist.",
                json!({"todos":{"type":"array","items":{
                    "type":"object","properties":{"content":string,"status":{"type":"string","enum":STATUSES},"activeForm":string},
                    "required":["content","status","activeForm"],"additionalProperties":false
                }}}),
                json!(["todos"]),
            ),
        };
        ToolSpec {
            name: self.operation.name().into(),
            description: description.into(),
            input_schema: json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
        }
    }

    fn available(&self) -> bool {
        self.rules.permits_tool(self.operation.name())
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    fn interruptible(&self) -> bool {
        matches!(self.operation, Operation::Create | Operation::Update)
    }

    fn run<'a, 'b, 'async_trait>(
        &'a self,
        input: Value,
        context: &'b ToolContext,
    ) -> Pin<Box<dyn Future<Output = ToolOutput> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let name = self.operation.name();
            let target = input["taskId"]
                .as_str()
                .or_else(|| input["subject"].as_str())
                .unwrap_or("task list");
            if let Err(error) = self.rules.authorize_named_tool(name, target, self.approve) {
                return error;
            }
            let hooks = HookContext {
                directories: &self.directories,
                rules: &self.rules,
                cwd: &context.cwd,
                agent_type: self.agent_type.as_deref(),
                sdk: crate::sdk_hooks::task_callbacks(),
            };
            match self.operation {
                Operation::Create if hooks.handles(TaskEvent::Created) => {
                    return self.board.create_with_hook(&input, &hooks).await;
                }
                Operation::Update
                    if input["status"] == "completed" && hooks.handles(TaskEvent::Completed) =>
                {
                    match self.board.prepare_completion(&input) {
                        Ok(Some((previous, completed))) => {
                            if previous["status"] != "completed"
                                && let Err(message) =
                                    hooks.check(TaskEvent::Completed, &completed).await
                            {
                                return ToolOutput::error(message);
                            }
                            return self.board.commit_completion(&input, &previous);
                        }
                        Ok(None) => {
                            return missing_task(
                                input["taskId"].as_str().expect("validated task ID"),
                            );
                        }
                        Err(error) => return board_result(Err(error)),
                    }
                }
                _ => {}
            }
            self.board.execute(self.operation, &input)
        })
    }
}
