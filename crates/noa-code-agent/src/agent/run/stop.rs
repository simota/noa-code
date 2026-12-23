use std::mem::take;
use std::ops::ControlFlow;

use noa_code_core::{ModelError, StopReason};
use serde_json::Value;

use super::super::history::{append_hook_context, record, stop_by_hook};
use super::super::{AgentTurn, Outcome, advance_turn, unexpected_turn_step};
use super::TurnRun;
use crate::{Interrupt, MessageLog, StopCheck, TurnEvent, TurnStep};

impl AgentTurn<'_> {
    pub(super) async fn check_stop(
        &self,
        run: &mut TurnRun<'_, '_>,
        next: TurnStep,
        answer: Option<Value>,
        final_text: String,
    ) -> Result<ControlFlow<Outcome, TurnStep>, ModelError> {
        let TurnStep::CheckStop {
            active,
            consecutive,
        } = next
        else {
            return Err(unexpected_turn_step());
        };
        if run.interrupt.as_ref().is_some_and(Interrupt::requested) {
            return Ok(ControlFlow::Break(Outcome::interrupted(take(
                &mut run.messages,
            ))));
        }
        let feedback = run
            .observer
            .before_stop_with_log(
                StopCheck {
                    last_assistant_message: &final_text,
                    messages: &run.messages,
                    active,
                    consecutive,
                },
                run.interrupt.as_ref(),
                run.log
                    .as_mut()
                    .map(|log| &mut **log as &mut dyn MessageLog),
            )
            .await
            .map_err(|error| ModelError::Protocol(format!("cannot save session: {error}")))?;
        if run.interrupt.as_ref().is_some_and(Interrupt::requested) {
            return Ok(ControlFlow::Break(Outcome::interrupted(take(
                &mut run.messages,
            ))));
        }
        if let Some(evaluation) = feedback.goal_evaluation {
            record(&mut run.log, |log| {
                log.record_goal_evaluation(run.messages.len(), &evaluation)
            })?;
            run.observer.on_goal_evaluation(&evaluation);
        }
        for notice in feedback.notices {
            run.observer.on_tool_notice(notice);
        }
        if let Some(reason) = feedback.stop_after {
            return stop_by_hook(take(&mut run.messages), &mut run.log, &reason)
                .map(ControlFlow::Break);
        }
        if !feedback.context.is_empty() {
            append_hook_context(
                feedback.context,
                Some(&StopReason::Continue),
                &mut run.messages,
                run.observer,
                &mut run.log,
            )?;
            let next = advance_turn(
                run.observer,
                &mut run.schedule,
                TurnEvent::StopHook { blocked: true },
            )
            .await?;
            return Ok(ControlFlow::Continue(next));
        }
        if advance_turn(
            run.observer,
            &mut run.schedule,
            TurnEvent::StopHook { blocked: false },
        )
        .await?
            != TurnStep::Finished
        {
            return Err(unexpected_turn_step());
        }
        if let Some(answer) = answer {
            run.observer.on_final_answer(answer);
        }
        append_hook_context(
            feedback.end_context,
            Some(&StopReason::EndTurn),
            &mut run.messages,
            run.observer,
            &mut run.log,
        )?;
        Ok(ControlFlow::Break(Outcome {
            stop: StopReason::EndTurn,
            final_text,
            messages: take(&mut run.messages),
        }))
    }
}
