use std::collections::VecDeque;
use std::path::PathBuf;

use noa_code_core::ToolSpec;
use serde_json::{Value, json};

const MAX_RECENT_DENIALS: usize = 20;
const SETUP_OFFER_DENIALS: usize = 3;
const MAX_REVIEWABLE_INPUT: usize = 4_096;

#[derive(Clone, PartialEq)]
pub(crate) struct ReviewedAction {
    pub(crate) cwd: PathBuf,
    pub(crate) tool: ToolSpec,
    pub(crate) input: Value,
    pub(crate) server: Option<Value>,
}

impl ReviewedAction {
    pub(crate) fn details(&self) -> Value {
        json!({
            "directory":self.cwd.to_string_lossy(),
            "input":self.input,
            "mcpServer":self.server
        })
    }

    fn reviewable(&self) -> bool {
        self.cwd.to_str().is_some() && self.details().to_string().len() <= MAX_REVIEWABLE_INPUT
    }
}

#[derive(Clone)]
pub(crate) struct Denial {
    pub(crate) number: u64,
    pub(crate) tool_name: String,
    pub(crate) tool_use_id: String,
    pub(crate) reason: String,
    pub(crate) action: Option<ReviewedAction>,
}

#[derive(Default)]
pub(crate) struct Denials {
    session: String,
    number: u64,
    count: usize,
    setup_offered: bool,
    entries: VecDeque<Denial>,
    approved: VecDeque<ReviewedAction>,
}

impl Denials {
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.approved.clear();
        self.count = 0;
        self.setup_offered = false;
    }

    pub(crate) fn record(
        &mut self,
        session: &str,
        id: &str,
        name: &str,
        reason: &str,
        action: ReviewedAction,
    ) {
        if self.session != session {
            self.session = session.to_owned();
            self.clear();
        }
        self.number += 1;
        self.count = self.count.saturating_add(1);
        if self.entries.len() == MAX_RECENT_DENIALS {
            self.entries.pop_back();
        }
        self.entries.push_front(Denial {
            number: self.number,
            tool_name: name.to_owned(),
            tool_use_id: id.to_owned(),
            reason: reason.to_owned(),
            action: action.reviewable().then_some(action),
        });
    }

    pub(crate) fn take_setup_offer(&mut self, session: &str) -> bool {
        if self.session != session || self.count < SETUP_OFFER_DENIALS || self.setup_offered {
            return false;
        }
        self.setup_offered = true;
        true
    }

    pub(crate) fn entries(&self, session: &str) -> Vec<Denial> {
        if self.session == session {
            self.entries.iter().cloned().collect()
        } else {
            Vec::new()
        }
    }

    pub(crate) fn approve(&mut self, session: &str, number: u64) -> bool {
        if self.session != session {
            return false;
        }
        let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.number == number && entry.action.is_some())
        else {
            return false;
        };
        let entry = self.entries.remove(index).expect("selected denial");
        if self.approved.len() == MAX_RECENT_DENIALS {
            self.approved.pop_front();
        }
        self.approved
            .push_back(entry.action.expect("reviewable denial"));
        true
    }

    pub(crate) fn take_approval(&mut self, session: &str, action: &ReviewedAction) -> bool {
        if self.session != session {
            return false;
        }
        let Some(index) = self.approved.iter().position(|approved| approved == action) else {
            return false;
        };
        self.approved.remove(index);
        true
    }
}
