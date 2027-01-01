use std::path::{Path, PathBuf};
use std::sync::RwLock;

static INTERNAL_TEMP_DIR_OVERRIDE: RwLock<Option<PathBuf>> = RwLock::new(None);

pub fn set_internal_temp_dir(path: Option<PathBuf>) {
    *INTERNAL_TEMP_DIR_OVERRIDE
        .write()
        .expect("internal temp dir") = path;
}

pub fn internal_temp_dir() -> PathBuf {
    internal_temp_dir_for(effective_internal_temp_root().as_deref())
}

pub fn internal_temp_dir_for(override_root: Option<&Path>) -> PathBuf {
    let Some(root) = override_root.filter(|path| !path.as_os_str().is_empty()) else {
        return std::env::temp_dir();
    };
    private_claude_dir(root)
}

pub fn sandbox_temp_dir_for(override_root: Option<&Path>) -> Option<PathBuf> {
    let root = override_root.filter(|path| !path.as_os_str().is_empty())?;
    let dir = internal_temp_dir_for(Some(root));
    if dir.as_os_str().len() > 80 {
        Some(private_claude_dir(&std::env::temp_dir()))
    } else {
        Some(dir)
    }
}

pub fn effective_internal_temp_root() -> Option<PathBuf> {
    INTERNAL_TEMP_DIR_OVERRIDE
        .read()
        .expect("internal temp dir")
        .clone()
        .or_else(|| {
            std::env::var_os("CLAUDE_CODE_TMPDIR")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        })
}

fn private_claude_dir(root: &Path) -> PathBuf {
    let dir = root.join(format!("claude-{}", effective_uid()));
    let _ = create_private_dir(&dir);
    dir
}

pub fn effective_uid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    unsafe { geteuid() }
}

fn create_private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

#[cfg(test)]
mod tests;
