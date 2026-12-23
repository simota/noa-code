use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use tokio::process::{Child, Command};
use tokio::sync::{Mutex as AsyncMutex, RwLock, RwLockWriteGuard};
use tokio::task::JoinSet;
use tokio::time::Instant;

const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;

static SPAWNS: RwLock<()> = RwLock::const_new(());
static CHILDREN: Mutex<BTreeMap<u32, Weak<Process>>> = Mutex::new(BTreeMap::new());

pub struct StdioShutdown {
    _spawns: RwLockWriteGuard<'static, ()>,
}

pub async fn shutdown_stdio() -> StdioShutdown {
    let spawns = SPAWNS.write().await;
    let processes: Vec<_> = CHILDREN
        .lock()
        .expect("MCP child processes")
        .values()
        .filter_map(Weak::upgrade)
        .collect();
    let mut pending = JoinSet::new();
    for process in processes {
        pending.spawn(async move { process.stop().await });
    }
    while let Some(result) = pending.join_next().await {
        result.expect("MCP stdio shutdown task");
    }
    StdioShutdown { _spawns: spawns }
}

pub(super) struct Process {
    id: u32,
    state: AsyncMutex<Option<ProcessGroup>>,
}

impl Process {
    pub(super) async fn spawn(
        mut command: Command,
    ) -> io::Result<(
        Arc<Self>,
        tokio::process::ChildStdin,
        tokio::process::ChildStdout,
    )> {
        let _spawns = SPAWNS.read().await;
        let mut child = command.process_group(0).kill_on_drop(true).spawn()?;
        let id = child.id().expect("new MCP child");
        crate::cgroup::attach_pid(Some(id), crate::cgroup::ProcessKind::Mcp, false);
        let input = child.stdin.take().expect("piped MCP input");
        let output = child.stdout.take().expect("piped MCP output");
        let process = Arc::new(Self {
            id,
            state: AsyncMutex::new(Some(ProcessGroup {
                child,
                id: Some(id),
                interrupted: None,
            })),
        });
        CHILDREN
            .lock()
            .expect("MCP child processes")
            .insert(id, Arc::downgrade(&process));
        Ok((process, input, output))
    }

    pub(super) fn stop_in_background(self: &Arc<Self>) {
        if let Ok(mut state) = self.state.try_lock()
            && let Some(process) = state.as_mut()
        {
            process.interrupt();
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let process = self.clone();
            runtime.spawn(async move { process.stop().await });
        }
    }

    async fn stop(&self) {
        let mut state = self.state.lock().await;
        if let Some(process) = state.as_mut() {
            process.stop().await;
        }
        state.take();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let mut children = CHILDREN.lock().expect("MCP child processes");
        if children
            .get(&self.id)
            .is_some_and(|current| std::ptr::eq(current.as_ptr(), self))
        {
            children.remove(&self.id);
        }
    }
}

struct ProcessGroup {
    child: Child,
    id: Option<u32>,
    interrupted: Option<Instant>,
}

impl ProcessGroup {
    fn interrupt(&mut self) -> Instant {
        *self.interrupted.get_or_insert_with(|| {
            if let Some(id) = self.id {
                signal(id, SIGINT);
            }
            Instant::now()
        })
    }

    async fn stop(&mut self) {
        if let Some(id) = self.id {
            let deadline = self.interrupt() + Duration::from_millis(100);
            if !wait_for_exit(id, deadline).await {
                signal(id, SIGTERM);
                wait_for_exit(id, Instant::now() + Duration::from_millis(400)).await;
            }
            signal(id, SIGKILL);
            self.id = None;
        }
        let _ = tokio::time::timeout(Duration::from_millis(100), self.child.wait()).await;
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            signal(id, SIGKILL);
        }
    }
}

fn signal(id: u32, number: i32) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    unsafe { kill(-(id as i32), number) };
}

async fn wait_for_exit(id: u32, deadline: Instant) -> bool {
    loop {
        if exited(id) {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        tokio::time::sleep_until((now + Duration::from_millis(5)).min(deadline)).await;
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn exited(id: u32) -> bool {
    // WNOWAIT retains the child PID through the final group signal, per POSIX waitid().
    unsafe extern "C" {
        fn waitid(kind: i32, id: u32, info: *mut SignalInfo, options: i32) -> i32;
    }
    #[repr(C, align(16))]
    struct SignalInfo {
        signal: i32,
        storage: [u8; 124],
    }
    const P_PID: i32 = 1;
    const WNOHANG: i32 = 1;
    const WEXITED: i32 = 4;
    #[cfg(target_os = "linux")]
    const WNOWAIT: i32 = 0x01000000;
    #[cfg(target_os = "macos")]
    const WNOWAIT: i32 = 0x00000020;
    let mut info = SignalInfo {
        signal: 0,
        storage: [0; 124],
    };
    let result = unsafe { waitid(P_PID, id, &mut info, WNOHANG | WEXITED | WNOWAIT) };
    result == 0 && info.signal != 0
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn exited(_: u32) -> bool {
    false
}
