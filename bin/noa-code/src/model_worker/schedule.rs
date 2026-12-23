use noa_code_agent::{TurnDriver, TurnEvent, TurnSchedule, TurnStep};

use super::*;

pub(crate) struct RemoteTurn {
    client: Client,
    history: Vec<Value>,
}

impl Client {
    pub(crate) fn turn_driver(&self) -> RemoteTurn {
        RemoteTurn {
            client: self.clone(),
            history: Vec::new(),
        }
    }

    async fn schedule(&self, event: &Value, history: &[Value]) -> Result<TurnStep, ModelError> {
        let mut slot = self.worker.lock().await;
        let mut worker = match slot.take() {
            Some(worker) => worker,
            None => Worker::spawn(&self.settings).await?,
        };
        let restore = (!worker.has_schedule || history.is_empty()).then_some(history);
        worker
            .write(&json!({"schedule":{"event":event,"restore":restore}}))
            .await?;
        match worker.reply().await? {
            Reply::Schedule(step) => {
                worker.has_schedule = true;
                *slot = Some(worker);
                Ok(step)
            }
            Reply::Error(error) => Err(error.redact(&self.settings.api.key)),
            _ => Err(ModelError::Protocol(
                "Unexpected teammate schedule reply.".into(),
            )),
        }
    }
}

#[async_trait]
impl TurnDriver for RemoteTurn {
    async fn advance(&mut self, event: TurnEvent) -> Result<TurnStep, ModelError> {
        if matches!(event, TurnEvent::Start { .. }) {
            self.history.clear();
        }
        let event = encode_event(event);
        let result = match self.client.schedule(&event, &self.history).await {
            Err(error) if error.is_transient() => self.client.schedule(&event, &self.history).await,
            result => result,
        }?;
        self.history.push(event);
        Ok(result)
    }
}

pub(super) fn handle(
    schedule: &mut TurnSchedule,
    mut command: Value,
) -> Result<TurnStep, ModelError> {
    let mut next = if command["restore"].is_null() {
        schedule.clone()
    } else {
        let mut restored = TurnSchedule::default();
        for event in array(take(&mut command, "restore")).map_err(protocol)? {
            restored.advance(decode_event(event).map_err(protocol)?)?;
        }
        restored
    };
    let step = next.advance(decode_event(take(&mut command, "event")).map_err(protocol)?)?;
    *schedule = next;
    Ok(step)
}

fn encode_event(event: TurnEvent) -> Value {
    match event {
        TurnEvent::Start {
            max_rounds,
            resuming,
        } => {
            json!({"start":{"max_rounds":max_rounds,"resuming":resuming}})
        }
        TurnEvent::Model(stop) => json!({"model":encode_stop(&stop)}),
        TurnEvent::PrepareTools(exclusive) => json!({"prepare_tools":exclusive}),
        TurnEvent::DispatchTools { serial } => json!({"dispatch_tools":serial}),
        TurnEvent::DispatchToolGroups(sizes) => json!({"dispatch_tool_groups":sizes}),
        TurnEvent::ToolGroupComplete => json!("tool_group_complete"),
        TurnEvent::Tools { final_answer } => json!({"tools":final_answer}),
        TurnEvent::StopHook { blocked } => json!({"stop_hook":blocked}),
    }
}

fn decode_event(value: Value) -> io::Result<TurnEvent> {
    if let Some(start) = value.get("start") {
        return Ok(TurnEvent::Start {
            max_rounds: usize_field(&start["max_rounds"])?,
            resuming: boolean(&start["resuming"])?,
        });
    }
    if let Some(stop) = value.get("model") {
        return Ok(TurnEvent::Model(
            decode_stop(stop)?.ok_or_else(invalid_frame)?,
        ));
    }
    if let Some(exclusive) = value.get("prepare_tools").and_then(Value::as_array) {
        return Ok(TurnEvent::PrepareTools(
            exclusive.iter().map(boolean).collect::<io::Result<_>>()?,
        ));
    }
    if let Some(serial) = value.get("dispatch_tools") {
        return Ok(TurnEvent::DispatchTools {
            serial: boolean(serial)?,
        });
    }
    if let Some(sizes) = value.get("dispatch_tool_groups").and_then(Value::as_array) {
        return Ok(TurnEvent::DispatchToolGroups(
            sizes.iter().map(usize_field).collect::<io::Result<_>>()?,
        ));
    }
    if value == "tool_group_complete" {
        return Ok(TurnEvent::ToolGroupComplete);
    }
    if let Some(answer) = value.get("tools") {
        return Ok(TurnEvent::Tools {
            final_answer: boolean(answer)?,
        });
    }
    if let Some(blocked) = value.get("stop_hook") {
        return Ok(TurnEvent::StopHook {
            blocked: boolean(blocked)?,
        });
    }
    Err(invalid_frame())
}

pub(super) fn encode_step(step: TurnStep) -> Value {
    match step {
        TurnStep::Request { resuming } => json!({"request":resuming}),
        TurnStep::RunTools => json!("run_tools"),
        TurnStep::PrepareTools { exclusive } => json!({"prepare_tools":exclusive}),
        TurnStep::RunTool(index) => json!({"run_tool":index}),
        TurnStep::RunToolsTogether => json!("run_tools_together"),
        TurnStep::RunToolGroup { start, end } => json!({"run_tool_group":[start,end]}),
        TurnStep::ToolsDispatched => json!("tools_dispatched"),
        TurnStep::CheckStop {
            active,
            consecutive,
        } => {
            json!({"check_stop":{"active":active,"consecutive":consecutive}})
        }
        TurnStep::Finished => json!("finished"),
        TurnStep::Limit => json!("limit"),
        TurnStep::Stop(stop) => json!({"stop":encode_stop(&stop)}),
    }
}

pub(super) fn decode_step(value: Value) -> io::Result<TurnStep> {
    match value.as_str() {
        Some("run_tools") => return Ok(TurnStep::RunTools),
        Some("run_tools_together") => return Ok(TurnStep::RunToolsTogether),
        Some("tools_dispatched") => return Ok(TurnStep::ToolsDispatched),
        Some("finished") => return Ok(TurnStep::Finished),
        Some("limit") => return Ok(TurnStep::Limit),
        _ => {}
    }
    if let Some(resuming) = value.get("request") {
        return Ok(TurnStep::Request {
            resuming: boolean(resuming)?,
        });
    }
    if let Some(exclusive) = value.get("prepare_tools") {
        return Ok(TurnStep::PrepareTools {
            exclusive: (!exclusive.is_null())
                .then(|| usize_field(exclusive))
                .transpose()?,
        });
    }
    if let Some(index) = value.get("run_tool") {
        return Ok(TurnStep::RunTool(usize_field(index)?));
    }
    if let Some([start, end]) = value
        .get("run_tool_group")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    {
        return Ok(TurnStep::RunToolGroup {
            start: usize_field(start)?,
            end: usize_field(end)?,
        });
    }
    if let Some(check) = value.get("check_stop") {
        return Ok(TurnStep::CheckStop {
            active: boolean(&check["active"])?,
            consecutive: usize_field(&check["consecutive"])?,
        });
    }
    let stop = decode_stop(&value["stop"])?.ok_or_else(invalid_frame)?;
    Ok(TurnStep::Stop(stop))
}

fn usize_field(value: &Value) -> io::Result<usize> {
    value
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(invalid_frame)
}
