use std::io;

use serde_json::{Value, json};

use super::invalid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalEvaluation {
    pub condition: String,
    pub verdict: GoalVerdict,
    pub reason: String,
    pub elapsed_seconds: u64,
    pub evaluated: usize,
    pub tokens: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalVerdict {
    Continue,
    Achieved,
    Impossible,
}

impl GoalVerdict {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "continue" => Self::Continue,
            "achieved" => Self::Achieved,
            "impossible" => Self::Impossible,
            _ => return None,
        })
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Continue => "continue",
            Self::Achieved => "achieved",
            Self::Impossible => "impossible",
        }
    }
}

impl GoalEvaluation {
    pub(super) fn validate(&self, goal: Option<&str>) -> io::Result<()> {
        if goal == Some(self.condition.as_str())
            && self.evaluated > 0
            && !self.reason.trim().is_empty()
        {
            Ok(())
        } else {
            Err(invalid("invalid goal evaluation"))
        }
    }

    pub(super) fn encode(&self) -> Value {
        json!({"goal_evaluation":{
            "condition":self.condition,
            "verdict":self.verdict.as_str(),
            "reason":self.reason,
            "elapsed_seconds":self.elapsed_seconds,
            "evaluated":self.evaluated,
            "tokens":self.tokens,
        }})
    }

    pub(super) fn decode(value: &Value) -> Option<Self> {
        Some(Self {
            condition: value["condition"].as_str()?.to_owned(),
            verdict: GoalVerdict::parse(value["verdict"].as_str()?)?,
            reason: value["reason"].as_str()?.to_owned(),
            elapsed_seconds: value["elapsed_seconds"].as_u64()?,
            evaluated: usize::try_from(value["evaluated"].as_u64()?).ok()?,
            tokens: value["tokens"].as_u64()?,
        })
    }
}
