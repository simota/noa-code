use super::*;

pub(crate) type RequestModelsSlot = Arc<RwLock<Option<Arc<RequestModels>>>>;
pub(crate) type PendingEffortSlot = Arc<RwLock<Option<PendingEffort>>>;
pub(super) type SubagentModel = Arc<RwLock<(String, String)>>;

pub(crate) struct PendingEffort {
    pub(super) requests: Arc<RequestModels>,
    pub(crate) turn_effort: Option<String>,
    pub(super) turn_model: Arc<RwLock<Option<String>>>,
    pub(super) from_skill: bool,
    pub(super) subagent_model: Option<SubagentModel>,
    pub(super) selection: (String, String),
}

impl PendingEffort {
    pub(crate) fn turn_model(&self) -> Option<String> {
        self.turn_model.read().expect("skill model").clone()
    }

    pub(crate) fn apply(self, active: &RequestModelsSlot) {
        if let Some(subagent_model) = self.subagent_model {
            *subagent_model.write().expect("session model selection") = self.selection;
        }
        *self.turn_model.write().expect("skill model") = None;
        *active.write().expect("request model settings") = Some(self.requests);
    }
}
