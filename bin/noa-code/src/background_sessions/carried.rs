use std::fs::File;
use std::io;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{CARRIED_SCHEDULES, Job, POLL, plugins};
use crate::model_controls::FastModeHandoff;
use crate::shell_mode::process as shell_process;
use crate::{background_tasks, settings};

impl Job {
    pub(crate) fn receive_handoff(
        &self,
        identity: &str,
    ) -> io::Result<noa_code_agent::SessionResume> {
        let path = self
            .transcript()?
            .ok_or_else(|| io::Error::other("No transcript to hand over."))?;
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            match noa_code_agent::SessionResume::open(&path) {
                Ok(session) if session.storage_identity()? != identity => {
                    return Err(io::Error::other("The foreground transcript was replaced."));
                }
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    std::thread::sleep(POLL);
                }
                result => return result,
            }
        }
    }

    pub(crate) fn receive_shells(&self) -> io::Result<Vec<shell_process::Received>> {
        self.carried_entries("carried-shells", |record| {
            let shell = shell_process::Received::receive(record)?;
            shell.bind_run(&self.run)?;
            Ok(shell)
        })
    }

    pub(crate) fn receive_agents(
        &self,
    ) -> io::Result<Vec<background_tasks::agent_handoff::Carried>> {
        let mut agents = self.carried_entries(
            "carried-agents",
            background_tasks::agent_handoff::Carried::from_record,
        )?;
        agents.sort_by_key(|agent| agent.ancestors.len());
        Ok(agents)
    }

    pub(crate) fn receive_schedules(&self) -> io::Result<Option<Vec<Value>>> {
        match File::open(self.path(CARRIED_SCHEDULES)) {
            Ok(input) => serde_json::from_reader(input)
                .map(Some)
                .map_err(io::Error::from),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn receive_prompts(&self) -> io::Result<Vec<crate::ide::CarriedPrompt>> {
        self.carried_entries("carried-prompts", crate::ide::CarriedPrompt::from_record)
    }

    pub(crate) fn has_carried_plugin_dirs(&self) -> io::Result<bool> {
        self.path(plugins::CARRIED).try_exists()
    }

    pub(crate) fn receive_fast_mode(&self) -> io::Result<Option<FastModeHandoff>> {
        settings::read_personal_file(&self.path("carried-fast-mode"), &self.run)?
            .map(|bytes| FastModeHandoff::from_record(&serde_json::from_slice(&bytes)?))
            .transpose()
    }

    pub(crate) fn receive_team(&self) -> io::Result<Option<background_tasks::CarriedTeam>> {
        match File::open(self.path("carried-team")) {
            Ok(input) => {
                let record = serde_json::from_reader(input)?;
                background_tasks::CarriedTeam::from_record(&record).map(Some)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn carried_entries<T>(
        &self,
        name: &str,
        decode: impl Fn(&Value) -> io::Result<T>,
    ) -> io::Result<Vec<T>> {
        let input = match File::open(self.path(name)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let records: Vec<Value> = serde_json::from_reader(input)?;
        records.iter().map(decode).collect()
    }
}
