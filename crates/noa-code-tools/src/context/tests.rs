use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;

use noa_code_core::{Tool, ToolContext, ToolOutput};
use serde_json::json;

use crate::{ApprovalRequest, PermissionRules, permissions::Access};

use super::*;

mod catalog;
mod invocation;
mod listing;
mod permissions;
mod workspace;

#[test]
fn guard_warns_only_on_lint_suppressions_added_by_the_diff() {
    let diff = "--- a/a.rs\n+++ b/a.rs\n-\x23[ignore]\n+\x23[allow(dead_code)]\n";
    let warnings = lint_warnings(diff, &[r"#\[ignore\]".into(), r"#\[allow\(".into()]).unwrap();
    assert_eq!(warnings, ["\x23[allow(dead_code)]"]);
}
