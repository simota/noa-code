use std::io;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard};

use noa_code_agent::Delegation;
use noa_code_core::{Block, ToolOutput};
use noa_code_tools::ClaudePermissionMode;
use serde_json::{Value, json};

use super::mail::TeamMail;
use super::{Job, Spawn, Tasks};
use crate::{managed_sessions, team_panes, tui};

#[derive(Default)]
pub(super) struct Teammate {
    pub(super) idle: AtomicBool,
    pub(super) transcript: tui::transcript::Live,
    pub(super) plan: Mutex<TeammatePlan>,
    pub(super) profile: Option<String>,
    pub(super) pane: Mutex<Option<team_panes::Pane>>,
}

impl Teammate {
    pub(super) fn plan(&self) -> MutexGuard<'_, TeammatePlan> {
        self.plan.lock().expect("teammate plan")
    }
}

#[derive(Clone, Default)]
pub(super) struct TeammatePlan {
    pub(super) mode: TeamMode,
    pub(super) next_mode: Option<TeamMode>,
    pub(super) request: Option<TeammatePlanRequest>,
    pub(super) approval_queued: bool,
}

#[derive(Clone)]
pub(super) struct TeammatePlanRequest {
    pub(super) id: String,
    pub(super) text: String,
}

#[derive(Clone)]
pub(super) struct TeammatePrompt {
    pub(super) blocks: Vec<Block>,
    pub(super) exit_plan: bool,
    pub(super) receipt: Option<String>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum TeamMode {
    #[default]
    Manual,
    AcceptEdits,
    ReviewPlan,
    AutoApprovePlan,
}

pub(super) struct TeamLaunch<'a> {
    pub(super) mode: TeamMode,
    pub(super) profile: Option<String>,
    pub(super) revival: Option<TeammateRevival<'a>>,
    pub(super) carried: Option<CarriedTeammate>,
}

pub(crate) struct CarriedTeammate {
    pub(super) profile: Option<String>,
    pub(super) plan: TeammatePlan,
    pub(super) idle: bool,
    pub(super) mail: TeamMail,
    pub(super) pane: Option<team_panes::CarriedPane>,
}

impl CarriedTeammate {
    pub(super) fn record(&self) -> Value {
        let plan_request = self
            .plan
            .request
            .as_ref()
            .map(|request| json!({"id":request.id,"text":request.text}));
        json!({
            "profile":self.profile,
            "mode":self.plan.mode.name(),
            "next_mode":self.plan.next_mode.map(TeamMode::name),
            "plan_request":plan_request,
            "idle":self.idle,
            "mail":self.mail.record(),
            "pane":self.pane.as_ref().map(team_panes::CarriedPane::record),
        })
    }

    pub(super) fn from_record(record: &Value) -> std::io::Result<Self> {
        let mode = |value: &Value| match value.as_str() {
            Some("manual") => Ok(TeamMode::Manual),
            Some("acceptEdits") => Ok(TeamMode::AcceptEdits),
            Some("reviewPlan") => Ok(TeamMode::ReviewPlan),
            Some("autoApprovePlan") => Ok(TeamMode::AutoApprovePlan),
            _ => Err(std::io::Error::other("Invalid carried teammate mode")),
        };
        let mail = record
            .get("mail")
            .map(TeamMail::from_record)
            .transpose()?
            .unwrap_or_default();
        let request = &record["plan_request"];
        let request = if request.is_null() {
            None
        } else {
            Some(TeammatePlanRequest {
                id: serde_json::from_value(request["id"].clone())?,
                text: serde_json::from_value(request["text"].clone())?,
            })
        };
        let plan = TeammatePlan {
            mode: mode(&record["mode"])?,
            next_mode: record
                .get("next_mode")
                .filter(|value| !value.is_null())
                .map(mode)
                .transpose()?,
            request,
            approval_queued: mail.prompts.iter().any(|prompt| prompt.exit_plan),
        };
        for id in plan
            .request
            .iter()
            .map(|request| &request.id)
            .chain(&mail.shutdown_request)
        {
            if managed_sessions::parse_session_id(id).as_ref() != Ok(id) {
                return Err(io::Error::other("Invalid carried teammate request ID"));
            }
        }
        Ok(Self {
            profile: serde_json::from_value(record["profile"].clone())?,
            plan,
            idle: record["idle"]
                .as_bool()
                .ok_or_else(|| std::io::Error::other("Missing carried teammate state"))?,
            mail,
            pane: record
                .get("pane")
                .filter(|pane| !pane.is_null())
                .map(team_panes::CarriedPane::from_record)
                .transpose()?,
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TeammateRevival<'a> {
    pub(crate) sender_id: Option<&'a str>,
    pub(crate) text: &'a str,
}

impl TeamMode {
    fn name(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::AcceptEdits => "acceptEdits",
            Self::ReviewPlan => "reviewPlan",
            Self::AutoApprovePlan => "autoApprovePlan",
        }
    }
    pub(super) fn planning(self) -> bool {
        matches!(self, Self::ReviewPlan | Self::AutoApprovePlan)
    }

    pub(super) fn effective(self, lead: Option<ClaudePermissionMode>) -> ClaudePermissionMode {
        if self.planning() {
            return ClaudePermissionMode::Plan;
        }
        match lead {
            Some(
                mode @ (ClaudePermissionMode::AcceptEdits
                | ClaudePermissionMode::Auto
                | ClaudePermissionMode::BypassPermissions),
            ) => mode,
            _ if self == Self::AcceptEdits => ClaudePermissionMode::AcceptEdits,
            _ => ClaudePermissionMode::Manual,
        }
    }
}

impl Tasks {
    pub(crate) fn launch_teammate(
        &self,
        spec: Spawn,
        profile: Option<String>,
        work: impl FnOnce(Job) -> Delegation,
    ) -> ToolOutput {
        self.launch_agent(
            spec,
            Some(TeamLaunch {
                mode: TeamMode::Manual,
                profile,
                revival: None,
                carried: None,
            }),
            work,
        )
    }

    pub(crate) fn launch_planning_teammate(
        &self,
        spec: Spawn,
        profile: Option<String>,
        work: impl FnOnce(Job) -> Delegation,
    ) -> ToolOutput {
        self.launch_agent(
            spec,
            Some(TeamLaunch {
                mode: TeamMode::AutoApprovePlan,
                profile,
                revival: None,
                carried: None,
            }),
            work,
        )
    }

    pub(crate) fn revive_teammate(
        &self,
        spec: Spawn,
        profile: Option<String>,
        planning: bool,
        revival: TeammateRevival<'_>,
        work: impl FnOnce(Job) -> Delegation,
    ) -> ToolOutput {
        let mode = if planning {
            TeamMode::AutoApprovePlan
        } else {
            TeamMode::Manual
        };
        self.launch_agent(
            spec,
            Some(TeamLaunch {
                mode,
                profile,
                revival: Some(revival),
                carried: None,
            }),
            work,
        )
    }

    pub(crate) fn receive_teammate(
        &self,
        spec: Spawn,
        carried: CarriedTeammate,
        work: impl FnOnce(Job) -> Delegation,
    ) -> ToolOutput {
        if self.team_session_id().is_none() {
            return ToolOutput::error("The carried teammate's team is unavailable.");
        }
        self.launch_agent(
            spec,
            Some(TeamLaunch {
                mode: carried.plan.mode,
                profile: carried.profile.clone(),
                revival: None,
                carried: Some(carried),
            }),
            work,
        )
    }
}
