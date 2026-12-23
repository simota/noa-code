use std::sync::{Arc, Mutex};

use noa_code_agent::UsageRecorder;
use noa_code_tools::ReadState;
use noa_code_tools::memory::MemoryDirectory;

mod catalog;
mod child_run;
mod child_skill;
mod delegator;
mod followups;
mod forks;
mod observer;
mod profile_context;
mod report;
mod revival;
mod selection;
mod skill_runner;
mod stall;
mod store;
mod teammate_tools;

pub(crate) use catalog::{Catalog, Definitions};
pub(crate) use child_skill::ChildSkillModel;
pub(crate) use delegator::Delegator;
pub(crate) use followups::{Followups, authorize_message};
pub(crate) use forks::{ConversationFork, ConversationForks};
#[cfg(test)]
pub(crate) use report::reviewed_report;
pub(crate) use selection::{
    MainAgentTools, add_memory_tools, builtins_disabled, custom_dispatch_agent, dispatch_agent,
    dispatch_mention, dispatch_mentions, from_flag, mention_names, select,
};
pub(crate) use skill_runner::SkillRunner;
pub(crate) use stall::stall_timeout;

pub(crate) type SkillEffortSource = Arc<dyn Fn() -> Option<String> + Send + Sync>;

tokio::task_local! {
    pub(crate) static SESSION_USAGE: Option<UsageRecorder>;
    pub(crate) static FORK_FILES: Option<ForkFiles>;
    pub(crate) static SKILL_EFFORT: Option<SkillEffortSource>;
}

#[derive(Clone)]
pub(crate) struct ForkFiles {
    pub(crate) read_state: ReadState,
    pub(crate) memory: Option<MemoryDirectory>,
    pub(crate) parent: Arc<Mutex<Option<Arc<noa_code_agent::ForkParent>>>>,
}

#[cfg(test)]
mod tests;
