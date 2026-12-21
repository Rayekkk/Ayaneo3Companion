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

#[cfg(target_os = "linux")]
fn ioctl_result(rc: libc::c_int) -> io::Result<()> {
    match rc < 0 {
        true => Err(io::Error::last_os_error()),
        false => Ok(()),
    }
}

/// Whether an input node can play `FF_RUMBLE` (`EVIOCGBIT(EV_FF, 32)`).
#[cfg(target_os = "linux")]
pub fn evdev_has_rumble(node: std::os::fd::BorrowedFd) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    const EVIOCGBIT_FF: u32 = 0x8020_4535;
    const FF_RUMBLE: usize = 0x50;
    let mut bits = [0u8; 32];
    // SAFETY: the descriptor is open for the borrow; the kernel writes at most the 32 bytes the request names.
    let rc = unsafe { libc::ioctl(node.as_raw_fd(), EVIOCGBIT_FF as _, bits.as_mut_ptr()) };
    ioctl_result(rc)?;
    Ok(bits[FF_RUMBLE / 8] >> (FF_RUMBLE % 8) & 1 == 1)
}

/// The keys an input node reports as held, a bit for each key code (`EVIOCGKEY(96)`).
#[cfg(target_os = "linux")]
pub fn evdev_keys(node: std::os::fd::BorrowedFd) -> io::Result<[u8; 96]> {
    use std::os::fd::AsRawFd;
    const EVIOCGKEY: u32 = 0x8060_4518;
    let mut keys = [0u8; 96];
    // SAFETY: the descriptor is open for the borrow; the kernel writes at most the 96 bytes the request names.
    let rc = unsafe { libc::ioctl(node.as_raw_fd(), EVIOCGKEY as _, keys.as_mut_ptr()) };
    ioctl_result(rc)?;
    Ok(keys)
}

/// Upload a rumble effect with both motors at `magnitude` and get its id (`EVIOCSFF`). It ends with
/// [`evdev_remove_effect`] or with the descriptor.
#[cfg(target_os = "linux")]
pub fn evdev_upload_rumble(
    node: std::os::fd::BorrowedFd,
    duration_ms: u16,
    magnitude: u16,
) -> io::Result<i16> {
    use std::os::fd::AsRawFd;
    const EVIOCSFF: u32 = 0x4030_4580;
    const FF_RUMBLE: u16 = 0x50;
    // struct ff_effect on x86-64: type, id, direction, trigger (2), replay (2), 2 of padding, then the union
    let mut effect = [0u16; 24];
    effect[0] = FF_RUMBLE;
    effect[1] = u16::MAX; // -1: a new effect
    effect[5] = duration_ms;
    effect[8] = magnitude;
    effect[9] = magnitude;
    // SAFETY: the descriptor is open for the borrow; `effect` has the 48 bytes of a struct ff_effect, which the kernel
    // reads and writes back with the id. A rumble effect has no pointer in it.
    let rc = unsafe { libc::ioctl(node.as_raw_fd(), EVIOCSFF as _, effect.as_mut_ptr()) };
    ioctl_result(rc)?;
    Ok(effect[1] as i16)
}

/// Take an uploaded effect away (`EVIOCRMFF`).
#[cfg(target_os = "linux")]
pub fn evdev_remove_effect(node: std::os::fd::BorrowedFd, id: i16) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    const EVIOCRMFF: u32 = 0x4004_4581;
    // SAFETY: the descriptor is open for the borrow; the id is passed by value.
    ioctl_result(unsafe { libc::ioctl(node.as_raw_fd(), EVIOCRMFF as _, libc::c_int::from(id)) })
}

/// Reset the port of a `/dev/bus/usb` node (`USBDEVFS_RESET`): the kernel enumerates the device again. `ENODEV` when
/// it came back as another device.
#[cfg(target_os = "linux")]
pub fn usb_reset(device: std::os::fd::BorrowedFd) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    const USBDEVFS_RESET: u32 = 0x5514;
    // SAFETY: the descriptor is open for the borrow; the request takes no argument.
    ioctl_result(unsafe { libc::ioctl(device.as_raw_fd(), USBDEVFS_RESET as _, 0) })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::cell::RefCell;
    use std::fs::File;
    use std::os::fd::{AsFd, AsRawFd};

    use super::*;

    const HAS: u32 = 0x8020_4535;
    const KEYS: u32 = 0x8060_4518;
    const UPLOAD: u32 = 0x4030_4580;
    const REMOVE: u32 = 0x4004_4581;
    const RESET: u32 = 0x5514;

    /// What stands in for the drivers: every ioctl of this thread is answered here, no device is opened.
    struct Driver {
        bits: [u8; 32],
        keys: [u8; 96],
        fails: Option<libc::c_int>,
        calls: Vec<(u32, usize)>,
        effect: [u8; 48],
    }

    impl Default for Driver {
        fn default() -> Self {
            Self {
                bits: [0; 32],
                keys: [0; 96],
                fails: None,
                calls: vec![],
                effect: [0; 48],
            }
        }
    }

    thread_local! {
        static DRIVER: RefCell<Option<Driver>> = const { RefCell::new(None) };
    }

    /// In the place of libc's, for the whole test program.
    #[unsafe(no_mangle)]
    extern "C" fn ioctl(
        fd: libc::c_int,
        request: libc::Ioctl,
        arg: *mut libc::c_void,
    ) -> libc::c_int {
        let answer = DRIVER.try_with(|driver| {
            let mut driver = driver.borrow_mut();
            let driver = driver.as_mut()?;
            let request = request as u32;
            let number = [REMOVE, RESET].contains(&request);
            driver
                .calls
                .push((request, if number { arg as usize } else { 0 }));
            if let Some(errno) = driver.fails {
                // SAFETY: errno is this thread's.
                unsafe { *libc::__errno_location() = errno };
                return Some(-1);
            }
            // SAFETY: the sizes are those in the request numbers.
            unsafe {
                match request {
                    HAS => arg.cast::<[u8; 32]>().write_unaligned(driver.bits),
                    KEYS => arg.cast::<[u8; 96]>().write_unaligned(driver.keys),
                    UPLOAD => {
                        let effect = arg.cast::<[u8; 48]>();
                        driver.effect = effect.read_unaligned();
                        let mut given = driver.effect;
                        given[2..4].copy_from_slice(&7i16.to_le_bytes());
                        effect.write_unaligned(given);
                    }
                    _ => {}
                }
            }
            Some(0)
        });
        match answer {
            Ok(Some(answer)) => answer,
            // SAFETY: the caller's own arguments, for the kernel.
            _ => unsafe { libc::syscall(libc::SYS_ioctl, fd, request, arg) as libc::c_int },
        }
    }

    fn with<T>(driver: Driver, work: impl FnOnce(&File) -> T) -> (T, Driver) {
        let file = File::open("/dev/null").unwrap();
        DRIVER.set(Some(driver));
        let out = work(&file);
        (out, DRIVER.take().unwrap())
    }

    #[test]
    fn only_the_rumble_bit_says_a_node_can_rumble() {
        let mut rumble = [0; 32];
        rumble[10] = 1;
        for (bits, expected) in [
            (rumble, true),
            ([0; 32], false),
            (rumble.map(|b| !b), false),
        ] {
            let driver = Driver {
                bits,
                ..Default::default()
            };
            let (has, driver) = with(driver, |file| evdev_has_rumble(file.as_fd()));
            assert_eq!(has.unwrap(), expected);
            assert_eq!(driver.calls, [(HAS, 0)]);
        }
    }

    #[test]
    fn the_held_keys_are_given_as_the_kernel_has_them() {
        let mut keys = [0; 96];
        keys[12] = 0x80;
        let driver = Driver {
            keys,
            ..Default::default()
        };
        let (held, driver) = with(driver, |file| evdev_keys(file.as_fd()));
        assert_eq!(held.unwrap(), keys);
        assert_eq!(driver.calls, [(KEYS, 0)]);
    }

    #[test]
    fn an_effect_is_uploaded_whole_and_removed_by_its_id() {
        let (id, driver) = with(Driver::default(), |file| {
            let id = evdev_upload_rumble(file.as_fd(), 500, 0x8CCC).unwrap();
            evdev_remove_effect(file.as_fd(), id).unwrap();
            id
        });
        assert_eq!(id, 7);
        assert_eq!(driver.calls, [(UPLOAD, 0), (REMOVE, 7)]);
        let mut expected = [0; 48];
        expected[..4].copy_from_slice(&[0x50, 0, 0xFF, 0xFF]);
        expected[10..12].copy_from_slice(&500u16.to_le_bytes());
        expected[16..20].copy_from_slice(&[0xCC, 0x8C, 0xCC, 0x8C]);
        assert_eq!(driver.effect, expected);
    }

    #[test]
    fn a_port_is_reset_without_an_argument() {
        let (reset, driver) = with(Driver::default(), |file| usb_reset(file.as_fd()));
        reset.unwrap();
        assert_eq!(driver.calls, [(RESET, 0)]);
    }

    #[test]
    fn the_systems_error_is_given_on() {
        let fails = || Driver {
            fails: Some(libc::ENODEV),
            ..Default::default()
        };
        let calls: [fn(&File) -> io::Result<()>; 5] = [
            |file| evdev_has_rumble(file.as_fd()).map(drop),
            |file| evdev_keys(file.as_fd()).map(drop),
            |file| evdev_upload_rumble(file.as_fd(), 1, 1).map(drop),
            |file| evdev_remove_effect(file.as_fd(), 1),
            |file| usb_reset(file.as_fd()),
        ];
        for call in calls {
            let error = with(fails(), call).0.unwrap_err();
            assert_eq!(error.raw_os_error(), Some(libc::ENODEV));
        }
    }

    #[test]
    fn own_fd_takes_a_real_descriptor_and_sets_close_on_exec() {
        // Without O_CLOEXEC, so the flag checked below is the one own_fd had to set.
        // SAFETY: the path is a valid C string and O_RDONLY needs no further argument.
        let raw = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY) };
        assert!(raw >= 0, "open /dev/null: {}", io::Error::last_os_error());
        // SAFETY: raw is open until own_fd takes it or the error branch below closes it.
        let flags = unsafe { libc::fcntl(raw, libc::F_GETFD) };
        assert!(flags >= 0, "F_GETFD: {}", io::Error::last_os_error());
        assert_eq!(
            flags & libc::FD_CLOEXEC,
            0,
            "the descriptor starts without FD_CLOEXEC"
        );
        let owned = match own_fd(raw) {
            Ok(owned) => owned,
            Err(error) => {
                // SAFETY: own_fd refused the descriptor, so it is still open and only this test owns it.
                unsafe { libc::close(raw) };
                panic!("own_fd refused a valid descriptor: {error}");
            }
        };
        // SAFETY: owned keeps the descriptor open until the end of this test.
        let flags = unsafe { libc::fcntl(owned.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0, "F_GETFD: {}", io::Error::last_os_error());
        assert_ne!(
            flags & libc::FD_CLOEXEC,
            0,
            "own_fd must close the descriptor on exec"
        );
    }

    #[test]
    fn own_fd_refuses_a_descriptor_that_is_not_open() {
        let error = own_fd(-1).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EBADF));
    }

    #[test]
    fn a_pidfd_opens_for_this_process_and_the_kernel_error_comes_through() {
        let pidfd = pidfd_open(std::process::id()).expect("pidfd_open of this process");
        drop(pidfd);

        // u32::MAX is -1 as a pid_t: pidfd_open refuses it with EINVAL, not the EBADF of a closed descriptor.
        let error = pidfd_open(u32::MAX).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EINVAL));
    }

    #[test]
    fn a_pidfd_can_be_the_descriptor_zero() {
        const CHILD: &str = "AYANEO_SYS_PIDFD_ZERO_CHILD";
        if std::env::var_os(CHILD).is_some() {
            // SAFETY: this child process owns its descriptor table; closing stdin frees descriptor 0.
            let closed = unsafe { libc::close(libc::STDIN_FILENO) };
            assert_eq!(closed, 0);
            let pidfd =
                pidfd_open(std::process::id()).expect("pidfd_open with a free descriptor 0");
            assert_eq!(
                pidfd.as_raw_fd(),
                0,
                "pidfd_open must accept the lowest free descriptor"
            );
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "--test-threads=1",
                "tests::a_pidfd_can_be_the_descriptor_zero",
            ])
            .env(CHILD, "1")
            .stdin(std::process::Stdio::null())
            .output()
            .expect("run this test alone in a child process");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "child status {}: stdout={stdout} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn pidfd_kill_kills_our_own_child_and_reports_it_gone_after_reaping() {
        use std::os::unix::process::ExitStatusExt;

        // A process of this test, not anyone else's: it sleeps until killed or until its short life ends.
        let mut child = std::process::Command::new("sleep")
            .arg("3")
            .spawn()
            .expect("spawn sleep");
        let pidfd = pidfd_open(child.id()).expect("pidfd of our child");
        let killed = pidfd_kill(pidfd.as_fd());
        let status = child.wait().expect("reap our child");
        assert!(killed.is_ok(), "pidfd_kill of a live child: {killed:?}");
        assert_eq!(
            status.signal(),
            Some(libc::SIGKILL),
            "wait status: {status:?}"
        );

        // Reaped, the process is gone; signalling its pidfd again is ESRCH, not a silent success.
        let error = pidfd_kill(pidfd.as_fd()).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ESRCH));
    }
}
