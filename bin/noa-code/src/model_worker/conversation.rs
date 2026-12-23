use noa_code_agent::Outcome;
use noa_code_core::{Block, StopReason};

use super::*;

pub(crate) enum ConversationStep {
    Finished(Completion),
    Idle(String),
    Turn { input: Vec<Block>, stop: StopReason },
}

pub(crate) struct Completion {
    stop: StopReason,
    final_text: String,
}

impl Completion {
    pub(crate) fn with_history(self, messages: Vec<Message>) -> Outcome {
        Outcome {
            messages,
            stop: self.stop,
            final_text: self.final_text,
        }
    }

    fn encode(&self) -> Value {
        json!({"stop":encode_stop(&self.stop), "report":self.final_text})
    }

    fn decode(value: &mut Value) -> io::Result<Self> {
        Ok(Self {
            stop: decode_stop(&value["stop"])?.ok_or_else(invalid_frame)?,
            final_text: string(take(value, "report"))?,
        })
    }

    fn receive(mut value: Value, history: &mut History) -> io::Result<Self> {
        let completion = Self::decode(&mut value)?;
        history.receive(take(&mut value, "history"))?;
        Ok(completion)
    }
}

pub(crate) struct Followup {
    pub(crate) input: Vec<Block>,
    pub(crate) monitor_ready: bool,
}

#[derive(Default)]
pub(super) struct Conversation {
    pending: Option<Completion>,
}

impl Conversation {
    pub(super) fn handle(
        &mut self,
        mut command: Value,
        history: &mut History,
    ) -> io::Result<ConversationStep> {
        match command["action"].as_str() {
            Some("complete") => {
                if self.pending.is_some() {
                    return Err(invalid_frame());
                }
                let ending = boolean(&command["ending"])?;
                let outcome = Completion::receive(take(&mut command, "outcome"), history)?;
                if ending || outcome.stop != StopReason::EndTurn {
                    return Ok(ConversationStep::Finished(outcome));
                }
                let report = outcome.final_text.clone();
                self.pending = Some(outcome);
                Ok(ConversationStep::Idle(report))
            }
            Some("wake") => {
                let interrupted = boolean(&command["interrupted"])?;
                let monitor_ready = boolean(&command["monitor_ready"])?;
                let input = decode_input(take(&mut command, "input"))?;
                let outcome = if command["restore"].is_null() {
                    self.pending.take().ok_or_else(invalid_frame)?
                } else {
                    let mut restore = take(&mut command, "restore");
                    let outcome = Completion::decode(&mut restore)?;
                    if self.pending.is_some() || outcome.stop != StopReason::EndTurn {
                        return Err(invalid_frame());
                    }
                    history.receive(take(&mut restore, "history"))?;
                    outcome
                };
                if interrupted {
                    let stopped = Outcome::interrupted(Vec::new());
                    Ok(ConversationStep::Finished(Completion {
                        stop: stopped.stop,
                        final_text: stopped.final_text,
                    }))
                } else if input.is_empty() && !monitor_ready {
                    Ok(ConversationStep::Finished(outcome))
                } else {
                    Ok(ConversationStep::Turn {
                        input,
                        stop: outcome.stop,
                    })
                }
            }
            _ => Err(invalid_frame()),
        }
    }
}

impl ConversationStep {
    pub(super) fn encode(self) -> Value {
        match self {
            Self::Finished(outcome) => json!({"finished":outcome.encode()}),
            Self::Idle(text) => json!({"idle":text}),
            Self::Turn { input, stop } => json!({"turn":{
                "input": encode_input(input),
                "stop": encode_stop(&stop),
            }}),
        }
    }

    pub(super) fn decode(mut value: Value) -> io::Result<Self> {
        if let Some(outcome) = value.get_mut("finished") {
            return Ok(Self::Finished(Completion::decode(outcome)?));
        }
        if let Some(report) = value.get_mut("idle") {
            return Ok(Self::Idle(string(report.take())?));
        }
        let turn = value.get_mut("turn").ok_or_else(invalid_frame)?;
        Ok(Self::Turn {
            input: decode_input(take(turn, "input"))?,
            stop: decode_stop(&turn["stop"])?.ok_or_else(invalid_frame)?,
        })
    }
}

impl Client {
    pub(crate) async fn complete_turn(
        &self,
        outcome: &Outcome,
        ending: bool,
    ) -> Result<ConversationStep, ModelError> {
        self.conversation_step(|worker| {
            json!({
                "action": "complete",
                "ending": ending,
                "outcome": encode_outcome(outcome, &mut worker.history),
            })
        })
        .await
    }

    pub(crate) async fn wake(
        &self,
        outcome: &Outcome,
        followup: Option<Followup>,
    ) -> Result<ConversationStep, ModelError> {
        let interrupted = followup.is_none();
        let (input, monitor_ready) = followup.map_or_else(
            || (Vec::new(), false),
            |followup| (followup.input, followup.monitor_ready),
        );
        let input = encode_input(input);
        self.conversation_step(|worker| {
            let restore = (!worker.idle_turn).then(|| encode_outcome(outcome, &mut worker.history));
            json!({
                "action": "wake",
                "interrupted": interrupted,
                "monitor_ready": monitor_ready,
                "input": input,
                "restore": restore,
            })
        })
        .await
    }

    async fn conversation_step(
        &self,
        encode: impl Fn(&mut Worker) -> Value + Send + Sync,
    ) -> Result<ConversationStep, ModelError> {
        let call = |worker: &mut Worker| json!({"conversation": encode(worker)});
        let reply = match self.call(call, &mut |_| {}).await {
            Err(error) if error.is_transient() => self.call(call, &mut |_| {}).await,
            result => result,
        }?;
        match reply {
            Reply::Conversation(step) => Ok(step),
            _ => Err(ModelError::Protocol(
                "Unexpected teammate conversation reply.".into(),
            )),
        }
    }
}

fn encode_outcome(outcome: &Outcome, history: &mut History) -> Value {
    json!({
        "history": history.prepare(&outcome.messages),
        "stop": encode_stop(&outcome.stop),
        "report": outcome.final_text,
    })
}

fn encode_input(blocks: Vec<Block>) -> Value {
    encode_message(&Message {
        role: Role::User,
        blocks,
    })
}

fn decode_input(value: Value) -> io::Result<Vec<Block>> {
    let input = decode_message(value)?;
    if input.role != Role::User {
        return Err(invalid_frame());
    }
    Ok(input.blocks)
}
