use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use noa_code_agent::{
    FallbackChain, FallbackModel, PlanningClient, RefusalFallback, RequestModels, SessionConfig,
    SessionJournal,
};
use noa_code_anthropic::{
    FastModeCooldown, GatewayModel, MIN_SERVER_COMPACTION_TOKENS, ModelAvailability,
    ModelUnavailability, ThinkingConfig, ThinkingDisplay, ThinkingMode,
    strip_extended_context_suffix, supports_fast_mode, thinking_required,
};
use noa_code_core::{ModelClient, ModelError};
use serde_json::Value;

use crate::model_diagnostics::ModelDiagnostics;
use crate::model_switch_hooks::{ModelSwitchHooks, PreparedSwitch, Source as SwitchSource};
use crate::print_output::{SdkModelError, SdkModelResult};
use crate::providers::{
    ANTHROPIC_BASE_URL, Api, Backend, ClientCompaction, SelectedModel, requires_explicit_model,
};
use crate::runtime::Runtime;
use crate::settings::{
    AutoCompaction, CUSTOM_MODEL_DESCRIPTION, CUSTOM_MODEL_NAME, CompactionWindow, EFFORTS,
    Settings, canonical_id, known_anthropic_model_id,
};
use crate::tui;

mod advisor;
mod apply;
mod clients;
mod command;
mod compaction;
mod controls;
mod effort;
mod fast_mode;
mod model_cache;
mod pending_effort;
mod picker;
mod sdk_selection;
mod selection;
#[cfg(test)]
mod tests;
mod thinking;
mod working;
mod working_effort;

pub(crate) use apply::{SelectionSnapshot, drive_turn_during_model_switch};
pub use command::{Action, Choice, Command, Environment};
pub use compaction::CompactionControls;
pub use controls::Controls;
use fast_mode::FastOptions;
pub(crate) use fast_mode::{FastModeHandoff, FastModeStatus, FastPreference};
pub(crate) use model_cache::ModelCache;
use pending_effort::SubagentModel;
pub(crate) use pending_effort::{PendingEffort, PendingEffortSlot, RequestModelsSlot};
pub(crate) use picker::{ModelPicker, ModelPickerReply, ModelPickerRequest, picker_model_name};
pub use thinking::{LaunchThinking, LaunchThinkingDisplay};
pub(crate) use working::Working;
