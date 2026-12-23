use crate::support::cli::text;
use std::hash::{BuildHasher, RandomState};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::process::Command;

pub(crate) struct Workspace(pub(crate) PathBuf);

impl Workspace {
    pub(crate) fn new() -> Self {
        let root = if cfg!(target_os = "macos") {
            PathBuf::from("/tmp")
        } else {
            std::env::temp_dir()
        };
        let id = RandomState::new().hash_one(());
        let dir = root.canonicalize().unwrap().join(format!("noa-{id:016x}"));
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        Self(dir)
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    pub(crate) fn init_git(&self) {
        self.git(&["init", "-q"]);
    }

    pub(crate) fn git(&self, args: &[&str]) {
        let result = Command::new("git")
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "git {args:?}: {}", text(&result).1);
    }

    pub(crate) fn with_noa_check(script: &str) -> Self {
        let workspace = Self::new();
        std::fs::create_dir_all(workspace.path("crates/noa-vt")).unwrap();
        std::fs::create_dir(workspace.path("scripts")).unwrap();
        let verify = workspace.path("scripts/verify.sh");
        noa_code_tools::subprocess::write_executable(&verify, script).unwrap();
        workspace
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
