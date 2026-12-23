use std::future::{Future, ready};
use std::pin::Pin;

use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};

use super::cron_tools::{create, delete, list};
use super::timing::epoch_now;
use super::wakeup::{mcp_wakeup, wakeup};
use super::{Scheduler, WAKEUP_TOOL};

#[derive(Clone, Copy)]
pub(super) enum Operation {
    Create,
    List,
    Delete,
    Wakeup,
    McpWakeup,
}

pub(super) struct ScheduleTool(pub(super) Scheduler, pub(super) Operation);

impl Tool for ScheduleTool {
    fn spec(&self) -> ToolSpec {
        let (name, description, properties, required) = match self.1 {
            Operation::Create => (
                "CronCreate",
                "Schedule a recurring or one-time prompt, optionally saved in the project across sessions.",
                json!({
                    "cron":{"type":"string","description":"Five-field cron expression in local time."},
                    "prompt":{"type":"string","description":"Prompt to deliver at each scheduled time."},
                    "recurring":{"type":"boolean","default":true},
                    "durable":{"type":"boolean","default":false}
                }),
                json!(["cron", "prompt"]),
            ),
            Operation::List => (
                "CronList",
                "List scheduled tasks and their next run times.",
                json!({}),
                json!([]),
            ),
            Operation::Delete => (
                "CronDelete",
                "Cancel a scheduled task by ID.",
                json!({"id":{"type":"string"}}),
                json!(["id"]),
            ),
            Operation::Wakeup | Operation::McpWakeup => (
                WAKEUP_TOOL,
                "Choose the next check for the active self-paced loop, or stop it.",
                json!({
                    "delaySeconds":{"type":"number","description":"Seconds until the next check, clamped to 60 to 3600. Required unless stop is true."},
                    "reason":{"type":"string","description":"Why this delay was chosen. Required unless stop is true."},
                    "prompt":{"type":"string","description":"The loop input to run at the next check, exactly as the loop instructions give it. Required unless stop is true."},
                    "stop":{"type":"boolean","description":"Set to true to end the loop and cancel its pending check. Other fields are then ignored."},
                    "noop":{"type":"boolean","description":"Whether this check found nothing to do. Always set it when scheduling a check in a self-paced loop."}
                }),
                json!([]),
            ),
        };
        ToolSpec {
            name: name.into(),
            description: description.into(),
            input_schema: json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
        }
    }

    fn available(&self) -> bool {
        let mut state = self.0.0.state.lock().expect("scheduled tasks");
        match self.1 {
            Operation::Wakeup => state.bundled_loop && state.turn.is_some(),
            Operation::McpWakeup => true,
            Operation::Create => state.enabled,
            Operation::List | Operation::Delete => {
                state.enabled
                    || !state.jobs.is_empty()
                    || state.project.as_mut().is_some_and(|store| {
                        store.refresh(false);
                        !store.jobs.is_empty()
                    })
            }
        }
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    fn run<'a, 'b, 'async_trait>(
        &'a self,
        input: Value,
        _: &'b ToolContext,
    ) -> Pin<Box<dyn Future<Output = ToolOutput> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        Self: 'async_trait,
    {
        let mut state = self.0.0.state.lock().expect("scheduled tasks");
        let result = match self.1 {
            Operation::Create => create(&mut state, &input, epoch_now()),
            Operation::List => Ok(list(
                &mut state,
                crate::wall_clock::unix_millis().unwrap_or_default() as i64,
            )),
            Operation::Delete => delete(&mut state, &input),
            Operation::Wakeup => wakeup(&mut state, &input, epoch_now()),
            Operation::McpWakeup => mcp_wakeup(
                &mut state,
                &input,
                crate::wall_clock::unix_millis().unwrap_or_default() as i64,
            ),
        };
        self.0.0.changed.notify_waiters();
        Box::pin(ready(result.unwrap_or_else(ToolOutput::error)))
    }
}
