use std::fs::{File, TryLockError};
use std::io;
use std::ops::{Deref, DerefMut};
use std::time::{Duration, Instant};

pub const INHERITED_LOCK_GRACE: Duration = Duration::from_millis(250);
const RETRY_INTERVAL: Duration = Duration::from_millis(5);

#[derive(Debug)]
pub struct FileLock(Option<File>);

#[derive(Debug)]
pub enum LockError {
    Held(File),
    Failed(io::Error),
}

impl From<LockError> for io::Error {
    fn from(error: LockError) -> Self {
        match error {
            LockError::Held(_) => TryLockError::WouldBlock.into(),
            LockError::Failed(error) => error,
        }
    }
}

impl FileLock {
    pub fn exclusive(file: File) -> io::Result<Self> {
        file.lock()?;
        Ok(Self(Some(file)))
    }

    pub fn shared(file: File) -> io::Result<Self> {
        file.lock_shared()?;
        Ok(Self(Some(file)))
    }

    pub fn try_exclusive(file: File) -> Result<Self, LockError> {
        let locked = file.try_lock();
        Self::acquired(file, locked)
    }

    pub fn try_shared(file: File) -> Result<Self, LockError> {
        let locked = file.try_lock_shared();
        Self::acquired(file, locked)
    }

    pub fn exclusive_within(file: File, wait: Duration) -> Result<Self, LockError> {
        let locked = retry_for(|| file.try_lock(), wait.max(INHERITED_LOCK_GRACE));
        Self::acquired(file, locked)
    }

    pub fn shared_within(file: File, wait: Duration) -> Result<Self, LockError> {
        let locked = retry_for(|| file.try_lock_shared(), wait.max(INHERITED_LOCK_GRACE));
        Self::acquired(file, locked)
    }

    pub fn into_inherited(mut self) -> File {
        self.0.take().expect("file lock")
    }

    pub fn into_unlocked(self) -> io::Result<File> {
        let file = self.into_inherited();
        file.unlock()?;
        Ok(file)
    }

    fn acquired(file: File, locked: Result<(), TryLockError>) -> Result<Self, LockError> {
        match locked {
            Ok(()) => Ok(Self(Some(file))),
            Err(TryLockError::WouldBlock) => Err(LockError::Held(file)),
            Err(TryLockError::Error(error)) => Err(LockError::Failed(error)),
        }
    }
}

impl Deref for FileLock {
    type Target = File;

    fn deref(&self) -> &File {
        self.0.as_ref().expect("file lock")
    }
}

impl DerefMut for FileLock {
    fn deref_mut(&mut self) -> &mut File {
        self.0.as_mut().expect("file lock")
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        if let Some(file) = &self.0 {
            let _ = file.unlock();
        }
    }
}

pub fn held_exclusively(file: &File) -> io::Result<bool> {
    released(file, file.try_lock_shared())
}

pub fn held(file: &File) -> io::Result<bool> {
    released(file, file.try_lock())
}

fn released(file: &File, locked: Result<(), TryLockError>) -> io::Result<bool> {
    match locked {
        Ok(()) => file.unlock().map(|()| false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

fn retry_for(
    mut lock: impl FnMut() -> Result<(), TryLockError>,
    wait: Duration,
) -> Result<(), TryLockError> {
    let deadline = Instant::now() + wait;
    loop {
        match lock() {
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(RETRY_INTERVAL);
            }
            outcome => return outcome,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::sync::{Mutex, PoisonError};

    static DESCRIPTORS_INHERITED_BY_FORKS: Mutex<()> = Mutex::new(());

    struct LockPath(std::path::PathBuf);

    impl LockPath {
        fn new(name: &str) -> Self {
            Self(
                std::env::temp_dir()
                    .join(format!("noa-code-core-{name}-{}.lock", std::process::id())),
            )
        }
    }

    impl Drop for LockPath {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn spawn_holding_inherited_locks() -> (std::thread::JoinHandle<()>, io::PipeWriter) {
        let (mut forked, mut child) = io::pipe().unwrap();
        let (mut released, release) = io::pipe().unwrap();
        let spawner = std::thread::spawn(move || {
            let mut command = Command::new("true");
            unsafe {
                command.pre_exec(move || {
                    child.write_all(b"f")?;
                    released.read_exact(&mut [0])?;
                    std::thread::sleep(Duration::from_millis(40));
                    Ok(())
                });
            }
            command.status().unwrap();
        });
        forked.read_exact(&mut [0]).unwrap();
        (spawner, release)
    }

    #[test]
    fn a_lock_inherited_by_a_child_before_exec_is_waited_out() {
        let _alone = DESCRIPTORS_INHERITED_BY_FORKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let path = LockPath::new("inherited");
        let held = File::create(&path.0).unwrap();
        held.try_lock().unwrap();
        let (child, mut release) = spawn_holding_inherited_locks();
        drop(held);
        let while_inherited = FileLock::try_exclusive(File::open(&path.0).unwrap());
        release.write_all(b"r").unwrap();
        let Err(LockError::Held(reopened)) = while_inherited else {
            panic!("the inherited descriptor holds the lock");
        };
        FileLock::exclusive_within(reopened, INHERITED_LOCK_GRACE).unwrap();
        child.join().unwrap();
    }

    #[test]
    fn a_lock_held_by_a_live_owner_still_reports_would_block() {
        let path = LockPath::new("owned");
        let owner = File::create(&path.0).unwrap();
        owner.try_lock().unwrap();
        let other = File::open(&path.0).unwrap();
        let started = Instant::now();
        let error =
            io::Error::from(FileLock::shared_within(other, INHERITED_LOCK_GRACE).unwrap_err());
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(started.elapsed() >= INHERITED_LOCK_GRACE);
    }

    #[test]
    fn exclusive_within_waits_for_a_contended_lock_to_release() {
        let path = LockPath::new("wait");
        let owner = File::create(&path.0).unwrap();
        owner.try_lock().unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(320));
            drop(owner);
        });
        let waiter = File::open(&path.0).unwrap();
        FileLock::exclusive_within(waiter, Duration::from_millis(1000)).unwrap();
        releaser.join().unwrap();
    }

    #[test]
    fn dropping_a_lock_releases_it_despite_an_inherited_descriptor() {
        let path = LockPath::new("dropped");
        let open = || File::options().create(true).append(true).open(&path.0);
        let acquire: [fn(File) -> io::Result<FileLock>; 6] = [
            FileLock::exclusive,
            FileLock::shared,
            |file| Ok(FileLock::try_exclusive(file)?),
            |file| Ok(FileLock::try_shared(file)?),
            |file| Ok(FileLock::exclusive_within(file, Duration::ZERO)?),
            |file| Ok(FileLock::shared_within(file, Duration::ZERO)?),
        ];
        for acquire in acquire {
            let lock = acquire(open().unwrap()).unwrap();
            let inherited = lock.try_clone().unwrap();
            assert!(held(&open().unwrap()).unwrap());
            drop(lock);
            assert!(!held(&open().unwrap()).unwrap());
            drop(inherited);
        }
    }

    #[test]
    fn an_inherited_lock_lasts_until_its_last_descriptor_closes() {
        let _alone = DESCRIPTORS_INHERITED_BY_FORKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let path = LockPath::new("handed-over");
        let lock = FileLock::exclusive(File::create(&path.0).unwrap()).unwrap();
        let child = lock.try_clone().unwrap();
        drop(lock.into_inherited());
        let observer = File::open(&path.0).unwrap();
        assert!(held(&observer).unwrap());
        drop(child);
        assert!(!held(&observer).unwrap());
    }

    #[test]
    fn asking_who_holds_a_lock_leaves_it_free_and_distinguishes_shared_holders() {
        let path = LockPath::new("observed");
        let reader = FileLock::shared(File::create(&path.0).unwrap()).unwrap();
        let observer = File::open(&path.0).unwrap();
        assert!(held(&observer).unwrap());
        assert!(!held_exclusively(&observer).unwrap());
        drop(reader);
        assert!(!held(&observer).unwrap());
        let _writer = FileLock::try_exclusive(File::open(&path.0).unwrap()).unwrap();
        assert!(held_exclusively(&observer).unwrap());
    }
}
