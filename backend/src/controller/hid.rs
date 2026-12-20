// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Talking to the controller: which hidraw node is its vendor interface, one command and its answer, and the few system
//! calls on devices that a test replaces ([`Devices`]).

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dk::Error;

use super::protocol::{CHECK, Frame, SAVE};
use crate::core::{Op, Root};

/// The vendor interface's report descriptor and the ids in its uevent. 1c4f:0002 alone is a common keyboard chip.
const DESCRIPTOR: &[u8] = b"\x06\x00\xff\x09\x01";
const HID_ID: &str = "HID_ID=0003:00001C4F:00000002";
/// The internal controller's own USB port on the 8840U and on the HX 370.
pub const PORTS: [&str; 2] = ["usb-0000:c4:00.3-1/", "usb-0000:c7:00.0-1/"];

/// How long an ordinary command may take, and how often it is sent.
pub const ANSWER: Duration = Duration::from_millis(400);
pub const ATTEMPTS: usize = 3;
/// A command that moves motors is sent once, so a late answer cannot move them twice.
pub const MOTORS: Duration = Duration::from_millis(1500);
const SAVING: Duration = Duration::from_millis(4500);
/// How soon a wait notices a stop.
const SLICE: Duration = Duration::from_millis(100);

/// An open vendor interface.
pub trait Link {
    /// Send a frame; `false`: only a part of it was taken.
    fn send(&mut self, frame: &Frame) -> io::Result<bool>;
    /// One report, waiting this long for it.
    fn receive(&mut self, wait: Duration) -> io::Result<Option<Vec<u8>>>;
}

/// What is no plain file.
pub trait Devices: Send + Sync {
    /// Open a hidraw node.
    fn open(&self, node: &Path) -> io::Result<Box<dyn Link>>;
    /// Whether an input node can rumble.
    fn has_rumble(&self, node: &Path) -> bool;
    /// The keys an input node reports as held.
    fn keys(&self, node: &Path) -> io::Result<[u8; 96]>;
    /// Rumble until `wait` returns.
    fn rumble(
        &self,
        node: &Path,
        ms: u16,
        magnitude: u16,
        wait: &mut dyn FnMut(),
    ) -> io::Result<()>;
    /// Make the kernel enumerate a USB device again.
    fn reset_usb(&self, node: &Path) -> io::Result<()>;
}

/// Tells a device node from a later one of the same name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token(u64, u64);

/// `None`: there is no such node.
pub fn token(node: &Path) -> Option<Token> {
    let info = std::fs::metadata(node).ok()?;
    #[cfg(unix)]
    return {
        use std::os::unix::fs::MetadataExt;
        Some(Token(info.ino(), info.rdev()))
    };
    #[cfg(not(unix))]
    Some(Token(info.len(), 0)) // tests only: there a new node has another length
}

/// A device node as it was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    /// Its path.
    pub path: PathBuf,
    /// Which one of that name.
    pub token: Token,
}

impl Node {
    /// Whether it is still the same device.
    pub fn stands(&self) -> bool {
        token(&self.path) == Some(self.token)
    }
}

/// The names in a folder, sorted; none when it cannot be read.
pub fn names(folder: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let names = entries.filter_map(|entry| entry.file_name().into_string().ok());
    let mut names: Vec<String> = names.collect();
    names.sort();
    names
}

/// The kernel's own driver for this controller: two that send commands would mix up each other's answers.
fn kernel_driver(device: &Path) -> bool {
    let driver = std::fs::canonicalize(device.join("driver")).unwrap_or_default();
    let name = driver.file_name().unwrap_or_default().to_ascii_lowercase();
    // its attributes tell it also while it has another name
    let attributes = ["module_left", "module_right", "eject", "reset"];
    ["hid-ayaneo", "hid_ayaneo"].iter().any(|n| name == *n)
        || attributes.iter().all(|a| device.join(a).exists())
}

/// The vendor interface, by sysfs only. Call it with the controller lock held: a power cycle makes a new node.
pub fn find(root: &Root) -> Result<Node, Error> {
    let folder = root.path("sys/class/hidraw");
    for name in names(&folder) {
        let path = root.path("dev").join(&name);
        // before sysfs is read: a node that is replaced meanwhile does not stand
        let Some(token) = token(&path) else {
            continue;
        };
        let Ok(device) = std::fs::canonicalize(folder.join(&name)).map(|p| p.join("device")) else {
            continue;
        };
        let descriptor = std::fs::read(device.join("report_descriptor")).unwrap_or_default();
        let uevent = std::fs::read_to_string(device.join("uevent")).unwrap_or_default();
        let port = uevent.lines().find_map(|l| l.strip_prefix("HID_PHYS="));
        let internal = port.is_some_and(|port| PORTS.iter().any(|p| port.starts_with(p)));
        if !descriptor.starts_with(DESCRIPTOR) || !uevent.contains(HID_ID) || !internal {
            continue;
        }
        if kernel_driver(&device) {
            return Err(Error::refusal(
                "kernel hid-ayaneo is active; direct controller commands are disabled to prevent conflicting HID \
                 transactions",
            ));
        }
        return Ok(Node { path, token });
    }
    Err(Error::refusal("AYANEO vendor HID interface not found"))
}

/// How storing the configuration ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Saved {
    /// The controller confirmed it.
    Yes,
    /// No answer.
    No,
    /// The plugin stops; the controller finishes on its own.
    NotWaited,
}

/// A conversation with the controller.
pub struct Talk {
    op: Op,
    link: Box<dyn Link>,
}

impl Talk {
    /// Open the node that was found.
    pub fn open(op: &Op, devices: &dyn Devices, node: &Node) -> Result<Self, Error> {
        let link = devices.open(&node.path)?;
        match node.stands() {
            true => Ok(Self {
                op: op.clone(),
                link,
            }),
            false => Err(Error::refusal("the controller is reconnecting; try again")),
        }
    }

    /// Send a frame and wait for the answer that names the same command; `None`: there was none.
    pub fn exchange(
        &mut self,
        frame: &Frame,
        limit: Duration,
        attempts: usize,
    ) -> Result<Option<Vec<u8>>, Error> {
        for _ in 0..attempts {
            if !self.send(frame)? {
                continue;
            }
            let answer = self.answer(frame, limit, false)?;
            if answer.is_some() {
                return Ok(answer);
            }
        }
        Ok(None)
    }

    /// [`Talk::exchange`] of an ordinary command; without an answer an error with this text.
    pub fn ask(&mut self, frame: &Frame, refused: &str) -> Result<Vec<u8>, Error> {
        let answer = self.exchange(frame, ANSWER, ATTEMPTS)?;
        answer.ok_or_else(|| Error::refusal(refused))
    }

    /// The state report.
    pub fn check(&mut self) -> Result<Vec<u8>, Error> {
        self.ask(&CHECK, "controller did not answer the state check")
    }

    /// Store the configuration in the controller, once: its memory wears.
    pub fn save(&mut self) -> Result<Saved, Error> {
        if !self.send(&SAVE)? {
            return Ok(Saved::No);
        }
        Ok(match self.answer(&SAVE, SAVING, true)? {
            Some(_) => Saved::Yes,
            None if self.op.stopped() => Saved::NotWaited,
            None => Saved::No,
        })
    }

    fn send(&mut self, frame: &Frame) -> io::Result<bool> {
        // answers name the command only: one that came late would confirm the next command of its kind
        for _ in 0..64 {
            if self.link.receive(Duration::ZERO)?.is_none() {
                break;
            }
        }
        self.link.send(frame)
    }

    fn answer(
        &mut self,
        frame: &Frame,
        limit: Duration,
        until_stop: bool,
    ) -> io::Result<Option<Vec<u8>>> {
        let clock = self.op.env.clock.clone();
        let deadline = clock.now() + limit;
        loop {
            let left = deadline.saturating_sub(clock.now());
            if left.is_zero() || until_stop && self.op.stopped() {
                return Ok(None);
            }
            if let Some(report) = self.link.receive(left.min(SLICE))?
                && report.len() == 64
                && report[3] == frame[4]
            {
                return Ok(Some(report));
            }
        }
    }
}

/// The system's devices.
pub struct System;

#[cfg(target_os = "linux")]
mod system {
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Write};
    use std::os::fd::AsFd;
    use std::os::unix::fs::OpenOptionsExt;

    use nix::fcntl::OFlag;
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

    use super::super::evdev::ff_event;
    use super::*;

    fn open(node: &Path, read: bool, write: bool) -> io::Result<File> {
        let flags = OFlag::O_NONBLOCK | OFlag::O_NOFOLLOW;
        let mut options = OpenOptions::new();
        options.read(read).write(write).custom_flags(flags.bits());
        options.open(node)
    }

    impl Link for File {
        fn send(&mut self, frame: &Frame) -> io::Result<bool> {
            Ok(self.write(frame)? == frame.len())
        }

        fn receive(&mut self, wait: Duration) -> io::Result<Option<Vec<u8>>> {
            // rounded up: a wait of less than a millisecond is no busy loop
            let wait = wait.as_micros().div_ceil(1000) as u16;
            let mut polled = [PollFd::new(self.as_fd(), PollFlags::POLLIN)];
            match poll(&mut polled, PollTimeout::from(wait)) {
                Ok(0) | Err(nix::errno::Errno::EINTR) => return Ok(None),
                Ok(_) => {}
                Err(error) => return Err(error.into()),
            }
            let mut report = vec![0; 64];
            match self.read(&mut report) {
                Ok(size) => {
                    report.truncate(size);
                    Ok(Some(report))
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
                Err(error) => Err(error),
            }
        }
    }

    impl Devices for System {
        fn open(&self, node: &Path) -> io::Result<Box<dyn Link>> {
            Ok(Box::new(open(node, true, true)?))
        }

        fn has_rumble(&self, node: &Path) -> bool {
            let has = open(node, true, false).and_then(|f| ayaneo_sys::evdev_has_rumble(f.as_fd()));
            has.unwrap_or_default()
        }

        fn keys(&self, node: &Path) -> io::Result<[u8; 96]> {
            ayaneo_sys::evdev_keys(open(node, true, false)?.as_fd())
        }

        fn rumble(
            &self,
            node: &Path,
            ms: u16,
            magnitude: u16,
            wait: &mut dyn FnMut(),
        ) -> io::Result<()> {
            let mut pad = open(node, true, true)?;
            let id = ayaneo_sys::evdev_upload_rumble(pad.as_fd(), ms, magnitude)?;
            let started = pad.write_all(&ff_event(id as u16, 1));
            if started.is_ok() {
                wait();
            }
            // stopped and removed also when it did not start
            let stopped = pad.write_all(&ff_event(id as u16, 0));
            let removed = ayaneo_sys::evdev_remove_effect(pad.as_fd(), id);
            started.and(stopped).and(removed)
        }

        fn reset_usb(&self, node: &Path) -> io::Result<()> {
            ayaneo_sys::usb_reset(open(node, false, true)?.as_fd())
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl Devices for System {
    fn open(&self, _: &Path) -> io::Result<Box<dyn Link>> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn has_rumble(&self, _: &Path) -> bool {
        false
    }
    fn keys(&self, _: &Path) -> io::Result<[u8; 96]> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn rumble(&self, _: &Path, _: u16, _: u16, _: &mut dyn FnMut()) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn reset_usb(&self, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
