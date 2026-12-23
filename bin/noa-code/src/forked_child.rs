use std::io::{self, PipeWriter, Read as _, Write as _};
use std::os::unix::process::CommandExt as _;
use std::process::{Command, ExitStatus};
use std::thread::JoinHandle;

pub(crate) struct ForkedChild {
    release: PipeWriter,
    spawner: Option<JoinHandle<io::Result<ExitStatus>>>,
}

impl ForkedChild {
    pub(crate) fn holding_descriptors() -> Self {
        let (forked, forked_signal) = io::pipe().unwrap();
        let (release_wait, release) = io::pipe().unwrap();
        let spawner = std::thread::spawn(move || {
            let mut command = Command::new("true");
            unsafe {
                command.pre_exec(move || {
                    (&forked_signal).write_all(&[0])?;
                    (&release_wait).read_exact(&mut [0])
                });
            }
            command.status()
        });
        (&forked).read_exact(&mut [0]).unwrap();
        Self {
            release,
            spawner: Some(spawner),
        }
    }

    pub(crate) fn release(mut self) -> io::Result<ExitStatus> {
        self.finish()
    }

    fn finish(&mut self) -> io::Result<ExitStatus> {
        (&self.release).write_all(&[0])?;
        self.spawner
            .take()
            .ok_or_else(|| io::Error::other("the forked child was already released"))?
            .join()
            .map_err(|_| io::Error::other("the spawning thread panicked"))?
    }
}

impl Drop for ForkedChild {
    fn drop(&mut self) {
        if self.spawner.is_some() {
            let _ = self.finish();
        }
    }
}
