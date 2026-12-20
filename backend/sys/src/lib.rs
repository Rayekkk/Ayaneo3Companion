// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The only code of the backend that may be `unsafe`: system calls neither std nor nix wraps (process descriptors,
//! ioctls of evdev and usbfs). One small function per call, each block with a SAFETY comment; what to read or write, and
//! whether this console allows it, is decided by the caller. Everything with a safe interface (files, hidraw, netlink,
//! clocks) stays out of here.

#[cfg(unix)]
use std::io;

/// Take over a descriptor the kernel gave this process by number: one it was started with (the number is in its
/// arguments) or one that came over a socket (`SCM_RIGHTS`). Once for each. It is closed on exec from here on.
#[cfg(unix)]
pub fn own_fd(fd: std::os::fd::RawFd) -> io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    // SAFETY: F_SETFD takes any number and fails with EBADF when it is no open descriptor.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the descriptor is open (checked above) and, as documented, nothing else here owns it.
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
}

/// A descriptor of exactly this process: readable once it has ended, and never another one that got its pid.
#[cfg(target_os = "linux")]
pub fn pidfd_open(pid: u32) -> io::Result<std::os::fd::OwnedFd> {
    // SAFETY: pidfd_open takes two integers and touches no memory of ours.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    own_fd(fd as std::os::fd::RawFd)
}

/// SIGKILL to the process of a [`pidfd_open`]; `ESRCH` when it has ended and was reaped.
#[cfg(target_os = "linux")]
pub fn pidfd_kill(pidfd: std::os::fd::BorrowedFd) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let info = std::ptr::null::<libc::siginfo_t>();
    // SAFETY: the descriptor is open for the borrow; a null siginfo is allowed and means "as kill() would fill it".
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            libc::SIGKILL,
            info,
            0,
        )
    };
    match rc < 0 {
        true => Err(io::Error::last_os_error()),
        false => Ok(()),
    }
}
