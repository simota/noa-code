use std::process::ExitCode;

use serde_json::Value;

use super::super::mocks;
use super::accounting::{RunLabel, RunMetrics};

pub(super) struct Run {
    pub(super) score: f64,
    pub(super) error: Option<RunError>,
    pub(super) graders: Vec<Value>,
    pub(super) skipped_paid: bool,
    pub(super) aborted: Option<mocks::Abort>,
    pub(super) recordings: Vec<mocks::Recording>,
    pub(super) metrics: RunMetrics,
}

impl Run {
    pub(super) fn failed(error: RunError) -> Self {
        Self {
            score: 0.0,
            error: Some(error),
            graders: Vec::new(),
            skipped_paid: false,
            aborted: None,
            recordings: Vec::new(),
            metrics: RunMetrics::default(),
        }
    }

    pub(super) fn passed(&self, threshold: f64) -> bool {
        self.error.as_ref().is_none_or(|error| !error.is_fatal())
            && self.aborted.is_none()
            && !self.skipped_paid
            && self.score >= threshold
    }

    pub(super) fn api_error(&self) -> bool {
        matches!(
            self.error,
            Some(RunError::Authentication | RunError::Api(_))
        )
    }

    pub(super) fn print_progress(&self, label: RunLabel<'_>) {
        let mut line = format!(
            "{:?} · {} arm · run {}/{} · score {:.1}% · ${:.4}",
            label.case,
            label.arm(),
            label.number,
            label.total,
            self.score * 100.0,
            self.metrics.candidate.cost + self.metrics.judge_cost
        );
        if let Some(error) = &self.error {
            line.push_str(&format!(" · {}", crate::tui::safe_text(error.message())));
        } else if self.aborted.is_some() {
            line.push_str(" · aborted by mock");
        }
        for grader in &self.graders {
            let name = grader["name"].as_str().expect("grader name");
            let verdict = if grader["passed"] == true {
                "PASS"
            } else {
                "FAIL"
            };
            let scored = if grader["scored"] == true {
                ""
            } else {
                " · unscored"
            };
            line.push_str(&format!(
                "\n  {verdict} {} · weight {}{scored}",
                crate::tui::safe_line(name),
                grader["weight"],
            ));
        }
        eprintln!("{line}");
    }
}

pub(super) enum RunError {
    Authentication,
    Api(String),
    Gradable(String),
    CostCeiling,
    Other(String),
}

impl RunError {
    pub(super) fn message(&self) -> &str {
        match self {
            Self::Authentication => "Eval model authentication failed",
            Self::CostCeiling => "Cost ceiling reached before answering an agent mock",
            Self::Api(message) | Self::Gradable(message) | Self::Other(message) => message,
        }
    }

    pub(super) fn is_fatal(&self) -> bool {
        !matches!(self, Self::Gradable(_))
    }
}

impl From<String> for RunError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl From<&str> for RunError {
    fn from(message: &str) -> Self {
        Self::Other(message.to_owned())
    }
}

#[derive(Default)]
pub(super) struct Arms {
    pub(super) with: Vec<Run>,
    pub(super) without: Vec<Run>,
}

impl Arms {
    pub(super) fn runs(&self) -> impl Iterator<Item = &Run> {
        self.with.iter().chain(&self.without)
    }
}

#[derive(Clone, Copy)]
pub(super) enum PartialReason {
    CostCeiling,
    AuthFailed,
    Interrupted,
    Terminated,
}

impl PartialReason {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::CostCeiling => "cost_ceiling",
            Self::AuthFailed => "auth_failed",
            Self::Interrupted | Self::Terminated => "interrupted",
        }
    }

    pub(super) fn exit_code(self) -> ExitCode {
        ExitCode::from(match self {
            Self::CostCeiling | Self::AuthFailed => 2,
            Self::Interrupted => 130,
            Self::Terminated => 143,
        })
    }
}
