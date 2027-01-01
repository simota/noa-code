pub use async_trait::async_trait;

mod advisor_pairing;
mod base64;
pub mod env;
pub mod file_lock;
pub mod frontmatter;
pub mod instruction_markdown;
pub mod instruction_rules;
pub mod markup;
mod mcp;
mod media;
mod message;
mod model_client;
mod model_error;
mod model_name;
pub mod network;
mod provider_credentials;
pub mod read_path;
mod request;
pub mod sse;
mod temp_dir;
mod tool;
mod tool_output;
pub mod tool_results;
mod usage;

pub use advisor_pairing::AdvisorPairing;
pub use base64::{decode_base64, encode_base64};
pub use mcp::{mcp_tool_name_fits_model, mcp_tool_server, valid_mcp_name};
pub use media::{Image, Pdf};
pub use message::{
    AdvisorThinkingBinding, Block, InvokedSkillBody, MAX_RETAINED_SKILL_BYTES, Message, Provider,
    Role, ToolResultPart,
};
pub use model_client::{LocalCompaction, ModelClient, ModelUpdate, TurnEffort};
pub use model_error::ModelError;
pub use model_name::{claude_model_release, strip_extended_context_suffix};
pub use provider_credentials::{
    PROVIDER_CREDENTIAL_ENV, credential_free_command, withhold_provider_credentials,
};
pub use request::{PromptCache, Request, Response, StopReason, ToolSearchCatalog};
pub use temp_dir::{
    effective_internal_temp_root, effective_uid, internal_temp_dir, internal_temp_dir_for,
    sandbox_temp_dir_for, set_internal_temp_dir,
};
pub use tool::{Tool, ToolContext, ToolSpec, decode_tool_arguments};
pub use tool_output::{
    ApprovedPlan, FileLineChanges, MAX_PLAN_BYTES, PlanDraftCheckpoint, PlanUpdate,
    TOOL_RESULT_MAX_CHARS, ToolDiagnostics, ToolDisposition, ToolOutput,
};
pub use usage::{AdvisorUsage, InferenceGeo, TokenUsage, WebSearchPricing};
