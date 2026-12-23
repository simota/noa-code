use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use noa_code_core::{FileLineChanges, Tool, ToolContext, ToolOutput};
use serde_json::{Value, json};

use crate::{ApprovalRequest, PermissionMode, PermissionRules, ProtectedPaths, ReadState};

use super::*;

mod encoding;
mod notebook;
mod permissions;
mod reporting;
mod stale_reads;
