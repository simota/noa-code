use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub(crate) fn directory() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".config"))
        })
        .map(|directory| directory.join("noa-code"))
}

pub(crate) fn read(path: &Path) -> io::Result<Option<String>> {
    let entry = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    if !entry.is_file() {
        return Err(io::Error::other(
            "expected a regular file, not a link or directory",
        ));
    }
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    if metadata.dev() != entry.dev()
        || metadata.ino() != entry.ino()
        || metadata.uid() != unsafe { geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::other(
            "use a file owned by the current user with permissions 0600",
        ));
    }
    const LIMIT: u64 = 64 * 1024;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::other("file exceeds 64 KiB"));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| io::Error::other("expected UTF-8"))
}
