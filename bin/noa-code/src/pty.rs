use std::ffi::{c_char, c_int, c_short, c_ulong, c_void};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};

pub(crate) const POLLIN: c_short = 1;
pub(crate) const POLLOUT: c_short = 4;
pub(crate) const F_GETFL: c_int = 3;
pub(crate) const F_SETFL: c_int = 4;
const F_SETFD: c_int = 2;
const FD_CLOEXEC: c_int = 1;
#[cfg(target_os = "macos")]
pub(crate) const O_NONBLOCK: c_int = 4;
#[cfg(not(target_os = "macos"))]
pub(crate) const O_NONBLOCK: c_int = 0o4000;
#[cfg(target_os = "macos")]
pub(crate) const TIOCSWINSZ: c_ulong = 0x8008_7467;
#[cfg(not(target_os = "macos"))]
pub(crate) const TIOCSWINSZ: c_ulong = 0x5414;

#[cfg(target_os = "macos")]
type PollCount = std::ffi::c_uint;
#[cfg(not(target_os = "macos"))]
type PollCount = c_ulong;

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct Size {
    pub(crate) rows: u16,
    pub(crate) columns: u16,
    pub(crate) x_pixels: u16,
    pub(crate) y_pixels: u16,
}

#[repr(C)]
pub(crate) struct PollFd {
    pub(crate) fd: c_int,
    pub(crate) events: c_short,
    pub(crate) returned: c_short,
}

#[cfg_attr(target_os = "linux", link(name = "util"))]
unsafe extern "C" {
    fn openpty(
        master: *mut c_int,
        slave: *mut c_int,
        name: *mut c_char,
        termios: *const c_void,
        size: *const Size,
    ) -> c_int;
}

unsafe extern "C" {
    pub(crate) fn fcntl(fd: c_int, command: c_int, ...) -> c_int;
    pub(crate) fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    pub(crate) fn poll(fds: *mut PollFd, count: PollCount, timeout: c_int) -> c_int;
}

pub(crate) fn checked(result: c_int) -> io::Result<c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

pub(crate) fn open_pty(size: &Size) -> io::Result<(File, File)> {
    let (mut master, mut slave) = (-1, -1);
    checked(unsafe {
        openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            size,
        )
    })?;
    let master = unsafe { File::from_raw_fd(master) };
    let slave = unsafe { File::from_raw_fd(slave) };
    for fd in [master.as_raw_fd(), slave.as_raw_fd()] {
        checked(unsafe { fcntl(fd, F_SETFD, FD_CLOEXEC) })?;
    }
    let flags = checked(unsafe { fcntl(master.as_raw_fd(), F_GETFL) })?;
    checked(unsafe { fcntl(master.as_raw_fd(), F_SETFL, flags | O_NONBLOCK) })?;
    Ok((master, slave))
}
