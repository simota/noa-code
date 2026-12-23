use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;
use std::time::Duration;

use noa_code_core::ToolContext;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::*;
use crate::{PermissionMode, PermissionRules};

mod authentication;
mod discovery;
mod headers;
mod notifications_and_timeouts;
mod reconnect;
mod stdio;
