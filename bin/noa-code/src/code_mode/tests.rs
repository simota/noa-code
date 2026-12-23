mod activation;
mod concurrency;
mod repl;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use noa_code_agent::SharedTool;
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec, async_trait};
use noa_code_tools::{PermissionMode, PermissionRules, ProtectedPaths};
use serde_json::{Value, json};

use super::activation::supports_model;
use super::*;
use crate::providers::Backend;
use crate::sdk_hooks;
use crate::tool_selection::Selection;
