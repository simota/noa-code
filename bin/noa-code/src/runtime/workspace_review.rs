use super::*;

pub enum Review {
    Findings(Vec<Value>),
    NoChanges,
    Interrupted,
}

impl Runtime {
    pub async fn review_workspace(
        &self,
        reviewer: &dyn ModelClient,
        task: &str,
        terminal: &mut Terminal,
    ) -> Result<Review, String> {
        let diff = review::repository_diff(&self.agent.cx.cwd)
            .map_err(|error| format!("cannot collect changes: {error}"))?;
        if diff.trim().is_empty() {
            return Ok(Review::NoChanges);
        }
        terminal.stage("Reviewing workspace changes");
        let Some(result) = self
            .collect_findings(reviewer, task, Ok(diff), &[], terminal, &mut None)
            .await
        else {
            return Ok(Review::Interrupted);
        };
        terminal.reporter.report(AgentState::Idle);
        result
            .map(Review::Findings)
            .map_err(|error| format!("review failed: {error}"))
    }

    pub async fn security_review_branch(
        &self,
        reviewer: &dyn ModelClient,
        terminal: &mut Terminal,
    ) -> Result<Review, String> {
        let diff = review::origin_branch_diff(&self.agent.cx.cwd)
            .map_err(|error| format!("cannot collect branch changes: {error}"))?;
        if diff.trim().is_empty() {
            return Ok(Review::NoChanges);
        }
        terminal.stage("Reviewing branch changes for security vulnerabilities");
        let interrupt = terminal.interrupt();
        let latest_usage = terminal.latest_usage.clone();
        let findings = async {
            let mut usage = None;
            noa_code_agent::security_review_metered(
                reviewer,
                self.agent.retry,
                terminal,
                &diff,
                &mut usage,
            )
            .await
        };
        let result = match interrupt {
            Some(interrupt) => interrupt.until(findings).await,
            None => Some(findings.await),
        };
        terminal.latest_usage = latest_usage;
        let Some(result) = result else {
            return Ok(Review::Interrupted);
        };
        terminal.reporter.report(AgentState::Idle);
        result
            .map(Review::Findings)
            .map_err(|error| format!("security review failed: {error}"))
    }

    pub(super) async fn collect_findings(
        &self,
        reviewer: &dyn ModelClient,
        task: &str,
        diff: Result<String, ModelError>,
        previous_findings: &[Value],
        terminal: &mut Terminal,
        usage: &mut Option<RecordedUsage>,
    ) -> Option<Result<Vec<Value>, ModelError>> {
        let verification = terminal.verification.as_ref().map_or_else(
            || "No structured verification result".to_owned(),
            |output| output.content.clone(),
        );
        let interrupt = terminal.interrupt();
        let latest_usage = terminal.latest_usage.clone();
        let findings = async {
            let diff = diff?;
            noa_code_agent::review_with_context(
                reviewer,
                self.agent.retry,
                terminal,
                noa_code_agent::ReviewInput {
                    task,
                    diff: &diff,
                    verification: &verification,
                    previous_findings,
                },
                usage,
            )
            .await
        };
        let result = match interrupt {
            Some(interrupt) => interrupt.until(findings).await,
            None => Some(findings.await),
        };
        terminal.latest_usage = latest_usage;
        result
    }
}
