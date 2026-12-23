use std::{fs, os::unix::fs::symlink, sync::Arc};

use noa_code_core::{Tool, ToolContext};
use serde_json::{Map, json};

use super::*;
use crate::{ContextFiles, PermissionMode, ProtectedPaths, default_tools_with_permissions};

mod files;
mod layers;
mod modes;
mod sandbox_and_network;
mod shell;
