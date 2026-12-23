use std::fs;
use std::future::Future;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use noa_code_agent::Interrupt;
use noa_code_core::ToolOutput;

use super::process;
use crate::background_tasks::Tasks;

pub(super) struct Capture {
    pub(super) id: String,
    pub(super) path: PathBuf,
    pub(super) file: Mutex<(fs::File, u64)>,
    pub(super) keep: AtomicBool,
}

impl Capture {
    pub(super) fn new() -> io::Result<Self> {
        let id = crate::managed_sessions::random_session_id()?;
        let path = std::path::absolute(
            noa_code_core::internal_temp_dir().join(format!("noa-code-bash-{id}.output")),
        )?;
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        Ok(Self {
            id,
            path,
            file: Mutex::new((file, 0)),
            keep: AtomicBool::new(false),
        })
    }

    pub(super) fn write(&self, chunk: &str) -> io::Result<()> {
        Self::write_chunk(&mut self.file.lock().expect("background shell log"), chunk)
    }

    pub(super) fn write_chunk(output: &mut (fs::File, u64), chunk: &str) -> io::Result<()> {
        if output.1 + chunk.len() as u64 > 5_000_000_000 {
            return Err(io::Error::other("Bash output exceeded 5 GB"));
        }
        output.0.write_all(chunk.as_bytes())?;
        output.1 += chunk.len() as u64;
        Ok(())
    }

    pub(super) fn adopt_background(
        &self,
        tasks: &Tasks,
        description: String,
        interrupt: Interrupt,
        respond: bool,
        runner: Option<Arc<process::Runner>>,
        work: impl Future<Output = ToolOutput> + Send + 'static,
    ) {
        let hosted = runner.clone();
        let finish = async move {
            let output = work.await;
            if let Some(runner) = hosted {
                runner.settle_background().await;
            }
            output
        };
        if let Some(runner) = runner {
            tasks.adopt_hosted_shell(
                self.id.clone(),
                description,
                interrupt,
                respond,
                (self.path.clone(), runner),
                finish,
            );
        } else {
            tasks.adopt_shell(
                self.id.clone(),
                description,
                interrupt,
                respond,
                Some(self.path.clone()),
                finish,
            );
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if !self.keep.load(Ordering::Acquire) {
            let _ = fs::remove_file(&self.path);
        }
    }
}
