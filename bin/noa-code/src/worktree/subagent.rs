use std::io;
use std::path::{Path, PathBuf};

use super::identity::directory_identity;
use super::recorded::{RecordedBinding, RecordedCheckout};
use super::temporary::{Cleanup, Temporary};
use noa_code_core::file_lock::FileLock;

pub enum SubagentCheckout {
    Git(Temporary),
    Hook(HookCheckout),
}

impl SubagentCheckout {
    pub fn hook(origin: &Path, root: PathBuf) -> io::Result<Self> {
        if origin.starts_with(&root) {
            return Err(io::Error::other(
                "WorktreeCreate returned the parent workspace or one of its ancestors",
            ));
        }
        let binding = RecordedBinding::Hook {
            origin_identity: directory_identity(origin)?,
            root_identity: directory_identity(&root)?,
        };
        let recorded = RecordedCheckout {
            origin: origin.to_owned(),
            root,
            binding,
        };
        recorded.acquire_hook()
    }

    pub fn path(&self) -> &Path {
        match self {
            Self::Git(checkout) => &checkout.path,
            Self::Hook(checkout) => &checkout.recorded.root,
        }
    }

    pub fn record(&self, origin: &Path) -> io::Result<RecordedCheckout> {
        match self {
            Self::Git(checkout) => checkout.record(origin),
            Self::Hook(checkout) => Ok(checkout.recorded.clone()),
        }
    }

    pub fn finish(self, completed: bool) -> io::Result<Cleanup> {
        match self {
            Self::Git(checkout) => checkout.finish(completed),
            Self::Hook(_) => Ok(Cleanup::Kept),
        }
    }
}

pub struct HookCheckout {
    pub(super) recorded: RecordedCheckout,
    pub(super) _directory: FileLock,
}
