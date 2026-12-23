use super::*;

pub(super) struct Child<'a> {
    pub(super) command: Command,
    pub(super) prompt: &'a str,
    pub(super) clipboard: Option<&'a QueuedDraft>,
    preload_prompt: bool,
    attach_after_launch: bool,
}

impl<'a> Child<'a> {
    pub(super) fn launch(
        mut command: Command,
        prompt: &'a str,
        clipboard: Option<&'a QueuedDraft>,
        preload_prompt: bool,
        trust: bool,
        attach_after_launch: bool,
    ) -> Self {
        if trust {
            command.arg("--trust-project-instructions");
        }
        command.stdin(Stdio::inherit()).stderr(Stdio::inherit());
        Self {
            command,
            prompt,
            clipboard,
            preload_prompt,
            attach_after_launch,
        }
    }

    pub(super) fn run(mut self) -> io::Result<(String, Option<String>)> {
        let id = self
            .attach_after_launch
            .then(managed_sessions::random_session_id)
            .transpose()?;
        if let Some(id) = &id {
            self.command.args(["--session-id", id]);
        }
        if self.preload_prompt || self.clipboard.is_some() {
            let args = self.command.get_args().map(OsStr::to_owned).collect();
            return crate::dispatch_preloaded(args, self.prompt, self.clipboard)
                .map(|message| (message, id));
        }
        let result = self.command.args(["--", self.prompt]).output()?;
        result
            .status
            .success()
            .then(|| {
                (
                    String::from_utf8_lossy(&result.stdout).trim().to_owned(),
                    id,
                )
            })
            .ok_or_else(|| io::Error::other("Could not start session."))
    }
}
