use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

pub fn open_canonical_regular_file(path: &Path) -> io::Result<File> {
    if !path.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    let file = open_read_descriptor(path)?;
    if !file.metadata()?.is_file() || path.canonicalize()? != path {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    check_read_descriptor_path(&file, path)?;
    Ok(file)
}

pub fn canonical_instruction_import(path: &Path) -> io::Result<PathBuf> {
    let mut path = path.to_owned();
    for _ in 0..=40 {
        check_local_instruction_path(&path)?;
        let mut resolved = PathBuf::new();
        let mut parts = path.components();
        let mut link = None;
        while let Some(component) = parts.next() {
            if component == Component::ParentDir {
                resolved.pop();
                continue;
            }
            resolved.push(component);
            check_local_instruction_path(&resolved)?;
            if resolved.symlink_metadata()?.is_symlink() {
                let target = resolved.read_link()?;
                check_local_instruction_path(&target)?;
                resolved.pop();
                link = Some(resolved.join(target).join(parts.as_path()));
                break;
            }
        }
        if let Some(next) = link {
            path = next;
        } else {
            return Ok(resolved);
        }
    }
    Err(io::Error::other("too many instruction import symlinks"))
}

// https://code.claude.com/docs/en/memory#share-rules-across-projects-with-symlinks
fn check_local_instruction_path(path: &Path) -> io::Result<()> {
    let raw = path.as_os_str().as_bytes();
    if path.starts_with("/net")
        || path.starts_with("/Network")
        || raw.starts_with(b"\\\\")
        || raw.starts_with(b"//")
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

// Linux UAPI asm-generic/fcntl.h: O_NOFOLLOW | O_NONBLOCK.
#[cfg(target_os = "linux")]
const READ_FLAGS: i32 = (1 << 17) | (1 << 11);

// XNU bsd/sys/fcntl.h: O_NOFOLLOW_ANY | O_NONBLOCK.
#[cfg(target_os = "macos")]
const READ_FLAGS: i32 = 0x2000_0000 | 0x0004;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const READ_FLAGS: i32 = 0;

pub fn open_read_descriptor(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(READ_FLAGS)
        .open(path)
}

#[cfg(target_os = "linux")]
pub fn check_read_descriptor_path(file: &File, path: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    if std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))? != path {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn check_read_descriptor_path(_: &File, _: &Path) -> io::Result<()> {
    Ok(())
}
