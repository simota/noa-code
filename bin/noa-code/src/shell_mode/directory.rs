use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use noa_code_tools::hooks::{ShellDirectory, shell_directory};

pub(super) struct ForegroundDirectory {
    pub(super) initial: Option<PathBuf>,
    pub(super) shell: Arc<dyn ShellDirectory>,
    pub(super) backgrounded: Arc<AtomicBool>,
}

impl ForegroundDirectory {
    pub(super) fn current_shell(backgrounded: &Arc<AtomicBool>) -> Option<Arc<dyn ShellDirectory>> {
        shell_directory().map(|shell| {
            Arc::new(Self {
                initial: shell.current(),
                shell,
                backgrounded: backgrounded.clone(),
            }) as Arc<dyn ShellDirectory>
        })
    }
}

#[noa_code_core::async_trait]
impl ShellDirectory for ForegroundDirectory {
    fn current(&self) -> Option<PathBuf> {
        self.initial.clone()
    }

    async fn changed(&self, old: &Path, new: &Path) {
        if !self.backgrounded.load(Ordering::Acquire) {
            self.shell.changed(old, new).await;
        }
    }
}
