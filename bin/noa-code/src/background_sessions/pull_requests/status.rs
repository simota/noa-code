use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Status {
    ChecksFailed,
    ReviewRequired,
    Blocked,
    ChecksPending,
    Ready,
    Merged,
    Draft,
    Closed,
    Unknown,
}

impl Status {
    const LABELS: [(Self, &'static str, &'static str); 9] = [
        (Self::ChecksFailed, "checks-failed", "Checks failed"),
        (Self::ReviewRequired, "review-required", "Review required"),
        (Self::Blocked, "blocked", "Merge blocked"),
        (Self::ChecksPending, "checks-pending", "Checks pending"),
        (Self::Ready, "ready", "Ready to merge"),
        (Self::Merged, "merged", "Merged"),
        (Self::Draft, "draft", "Draft"),
        (Self::Closed, "closed", "Closed"),
        (Self::Unknown, "unknown", "Status unavailable"),
    ];

    fn names(self) -> (&'static str, &'static str) {
        let (_, id, label) = Self::LABELS
            .into_iter()
            .find(|(status, _, _)| *status == self)
            .expect("pull request status label");
        (id, label)
    }

    pub(super) fn key(self) -> &'static str {
        self.names().0
    }

    pub(crate) fn label(self) -> &'static str {
        self.names().1
    }

    pub(super) fn parse(key: &str) -> Option<Self> {
        Self::LABELS
            .iter()
            .find_map(|(status, id, _)| (*id == key).then_some(*status))
    }

    pub(crate) fn requires_review(self) -> bool {
        matches!(self, Self::ChecksFailed | Self::ReviewRequired)
    }

    pub(super) fn from_github(result: &Value) -> Self {
        let merge = result["mergeStateStatus"].as_str();
        match result["state"].as_str() {
            Some("CLOSED") => return Self::Closed,
            Some("MERGED") => return Self::Merged,
            Some("OPEN") => (),
            _ => return Self::Unknown,
        }
        if result["isDraft"] == true || merge == Some("DRAFT") {
            return Self::Draft;
        }
        let checks = result["statusCheckRollup"].as_array().map(Vec::as_slice);
        let review = result["reviewDecision"].as_str();
        if checks.is_some_and(|checks| checks.iter().any(failed_check)) {
            return Self::ChecksFailed;
        }
        if matches!(review, Some("REVIEW_REQUIRED" | "CHANGES_REQUESTED")) {
            return Self::ReviewRequired;
        }
        if matches!(merge, Some("BLOCKED" | "DIRTY" | "BEHIND")) {
            return Self::Blocked;
        }
        if checks.is_some_and(|checks| !checks.iter().all(passed_check)) || merge == Some("UNKNOWN")
        {
            return Self::ChecksPending;
        }
        if matches!(merge, Some("CLEAN" | "HAS_HOOKS"))
            && result["isDraft"] == false
            && checks.is_some()
            && matches!(review, Some("" | "APPROVED") | None)
        {
            return Self::Ready;
        }
        Self::Unknown
    }

    pub(super) fn from_gitlab(result: &Value) -> Self {
        match result["state"].as_str() {
            Some("closed") => return Self::Closed,
            Some("merged") => return Self::Merged,
            Some("opened") => (),
            _ => return Self::Unknown,
        }
        let merge = result["detailed_merge_status"].as_str();
        if result["draft"] == true
            || result["work_in_progress"] == true
            || merge == Some("draft_status")
        {
            return Self::Draft;
        }
        let pipeline = result
            .get("head_pipeline")
            .or_else(|| result.get("pipeline"));
        let pipeline_status = pipeline.and_then(|pipeline| pipeline["status"].as_str());
        if matches!(pipeline_status, Some("failed" | "canceled")) {
            return Self::ChecksFailed;
        }
        match merge {
            Some("not_approved" | "requested_changes") => return Self::ReviewRequired,
            Some(
                "commits_status"
                | "conflict"
                | "discussions_not_resolved"
                | "jira_association_missing"
                | "merge_request_blocked"
                | "merge_time"
                | "need_rebase"
                | "not_open"
                | "security_policy_violations"
                | "locked_paths"
                | "locked_lfs_files"
                | "title_regex",
            ) => return Self::Blocked,
            Some(
                "approvals_syncing"
                | "checking"
                | "ci_must_pass"
                | "ci_still_running"
                | "preparing"
                | "security_policy_pipeline_check"
                | "status_checks_must_pass"
                | "unchecked",
            ) => return Self::ChecksPending,
            _ => (),
        }
        match pipeline_status {
            Some(
                "created"
                | "waiting_for_resource"
                | "preparing"
                | "waiting_for_callback"
                | "pending"
                | "running"
                | "canceling"
                | "manual"
                | "scheduled",
            ) => Self::ChecksPending,
            Some("success" | "skipped") | None if merge == Some("mergeable") => Self::Ready,
            _ => Self::Unknown,
        }
    }
}

fn failed_check(check: &Value) -> bool {
    matches!(check["state"].as_str(), Some("ERROR" | "FAILURE"))
        || matches!(
            check["conclusion"].as_str(),
            Some(
                "ACTION_REQUIRED"
                    | "CANCELLED"
                    | "FAILURE"
                    | "STALE"
                    | "STARTUP_FAILURE"
                    | "TIMED_OUT"
            )
        )
}

fn passed_check(check: &Value) -> bool {
    check["state"] == "SUCCESS"
        || check["status"] == "COMPLETED"
            && matches!(
                check["conclusion"].as_str(),
                Some("SUCCESS" | "NEUTRAL" | "SKIPPED")
            )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maps_github_review_and_check_states_to_request_statuses() {
        for (result, expected) in [
            (json!({"state":"CLOSED"}), Status::Closed),
            (json!({"state":"MERGED"}), Status::Merged),
            (
                json!({"state":"OPEN","isDraft":true,"reviewDecision":"REVIEW_REQUIRED"}),
                Status::Draft,
            ),
            (
                json!({"state":"OPEN","mergeStateStatus":"BLOCKED","reviewDecision":"CHANGES_REQUESTED"}),
                Status::ReviewRequired,
            ),
            (
                json!({"state":"OPEN","statusCheckRollup":[{"status":"IN_PROGRESS"},{"status":"COMPLETED","conclusion":"TIMED_OUT"}]}),
                Status::ChecksFailed,
            ),
            (
                json!({"state":"OPEN","statusCheckRollup":[{"state":"ERROR"}]}),
                Status::ChecksFailed,
            ),
            (
                json!({"state":"OPEN","statusCheckRollup":[{"state":"PENDING"}]}),
                Status::ChecksPending,
            ),
            (
                json!({"state":"OPEN","mergeStateStatus":"DIRTY"}),
                Status::Blocked,
            ),
            (
                json!({"state":"OPEN","isDraft":false,"mergeStateStatus":"CLEAN","reviewDecision":"APPROVED","statusCheckRollup":[{"status":"COMPLETED","conclusion":"SKIPPED"},{"state":"SUCCESS"}]}),
                Status::Ready,
            ),
            (
                json!({"state":"OPEN","isDraft":false,"mergeStateStatus":"CLEAN","reviewDecision":"","statusCheckRollup":[]}),
                Status::Ready,
            ),
            (json!({"state":"OPEN"}), Status::Unknown),
        ] {
            assert_eq!(Status::from_github(&result), expected, "{result}");
        }
    }

    #[test]
    fn maps_gitlab_approvals_and_head_pipeline_to_request_statuses() {
        for (result, expected) in [
            (json!({"state":"closed"}), Status::Closed),
            (json!({"state":"merged"}), Status::Merged),
            (
                json!({"state":"opened","work_in_progress":true,"head_pipeline":{"status":"failed"}}),
                Status::Draft,
            ),
            (
                json!({"state":"opened","detailed_merge_status":"requested_changes","head_pipeline":{"status":"success"}}),
                Status::ReviewRequired,
            ),
            (
                json!({"state":"opened","detailed_merge_status":"not_approved","head_pipeline":{"status":"canceled"}}),
                Status::ChecksFailed,
            ),
            (
                json!({"state":"opened","detailed_merge_status":"ci_still_running","head_pipeline":{"status":"running"}}),
                Status::ChecksPending,
            ),
            (
                json!({"state":"opened","detailed_merge_status":"conflict","head_pipeline":null}),
                Status::Blocked,
            ),
            (
                json!({"state":"opened","detailed_merge_status":"mergeable","head_pipeline":{"status":"success"},"pipeline":{"status":"failed"}}),
                Status::Ready,
            ),
            (
                json!({"state":"opened","detailed_merge_status":"mergeable","head_pipeline":null}),
                Status::Ready,
            ),
            (
                json!({"state":"opened","pipeline":{"status":"failed"}}),
                Status::ChecksFailed,
            ),
            (
                json!({"state":"opened","head_pipeline":{"status":"success"}}),
                Status::Unknown,
            ),
        ] {
            assert_eq!(Status::from_gitlab(&result), expected, "{result}");
        }
    }
}
