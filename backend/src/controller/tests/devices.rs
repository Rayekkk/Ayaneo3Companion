// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

use proptest::prelude::*;

use super::*;
use crate::controller::evdev::{Inputs, ff_event, stale_pads};
use crate::controller::hid::{ANSWER, ATTEMPTS, Saved, Talk, find};
use crate::controller::protocol::CHECK;
use crate::core::testing::random::{cases, damage};

fn talk(console: &Console) -> Talk {
    let node = find(&console.env.root).unwrap();
    Talk::open(&console.op(Kind::Work), &console.firmware, &node).unwrap()
}

#[test]
fn only_the_internal_vendor_interface_is_the_controller() {
    let console = Console::new();
    let uevent = |text: &str| console.root.write(HIDRAW_UEVENT, text);
    let path = || find(&console.env.root).map(|node| node.path);
    assert_eq!(path().unwrap(), console.path(HIDRAW));
    for port in ["usb-0000:c7:00.0-1/input0", "usb-0000:c4:00.3-1/input1"] {
        uevent(&format!("HID_ID=0003:00001C4F:00000002\nHID_PHYS={port}\n"));
        assert!(path().is_ok(), "{port}");
    }
    for other in [
        "HID_ID=0003:00001C4F:00000002\nHID_PHYS=usb-0000:c4:00.4-1/input0\n",
        "HID_ID=0003:00001C4F:00000003\nHID_PHYS=usb-0000:c4:00.3-1/input0\n",
        "HID_ID=0003:00001C4F:00000002\n",
        "",
    ] {
        uevent(other);
        let error = path().unwrap_err();
        assert_eq!(error.message(), "AYANEO vendor HID interface not found");
    }
    uevent(UEVENT);
    let descriptor = "sys/class/hidraw/hidraw3/device/report_descriptor";
    console.root.write(descriptor, b"\x05\x01\x09\x06\xa1");
    assert!(path().is_err(), "its keyboard");
}

#[test]
fn the_kernels_own_driver_is_never_disturbed() {
    let console = Console::saved(json!({"controller": {"color": "ff0000"}}));
    for name in ["module_left", "module_right", "eject", "reset"] {
        assert!(find(&console.env.root).is_ok());
        let path = format!("sys/class/hidraw/hidraw3/device/{name}");
        console.root.write(&path, "x");
    }
    console.run_for(5);
    assert_eq!(console.sent(), [""; 0]);
    let error = console.state("controller_error");
    let text = "kernel hid-ayaneo is active; direct controller commands are disabled";
    assert!(error.as_str().unwrap().starts_with(text), "{error}");
}

#[cfg(unix)]
#[test]
fn the_kernels_driver_is_known_by_its_name() {
    let console = Console::new();
    let device = console.path("sys/class/hidraw/hidraw3/device");
    for (name, ours) in [
        ("hid-generic", true),
        ("hid_ayaneo", false),
        ("hid-ayaneo", false),
    ] {
        let driver = console.path(&format!("sys/bus/hid/drivers/{name}"));
        std::fs::create_dir_all(&driver).unwrap();
        let _ = std::fs::remove_file(device.join("driver"));
        std::os::unix::fs::symlink(driver, device.join("driver")).unwrap();
        assert_eq!(find(&console.env.root).is_ok(), ours, "{name}");
    }
}

#[test]
fn a_command_is_sent_three_times_and_one_that_stores_once() {
    let console = Console::new();
    let mut talk = talk(&console);
    console.firmware.lock().deaf = vec![0x08, 0x05];
    let began = console.env.clock.now();
    assert_eq!(talk.exchange(&CHECK, ANSWER, ATTEMPTS).unwrap(), None);
    assert_eq!(console.sent(), ["check"; 3]);
    assert_eq!(console.env.clock.now() - began, ANSWER * 3);
    let began = console.env.clock.now();
    assert_eq!(talk.save().unwrap(), Saved::No);
    assert_eq!(console.sent(), ["save"]);
    let waited = console.env.clock.now() - began;
    assert_eq!(waited, Duration::from_millis(4500));
}

/// Every slot of the button table gets the same answer: one that came late must not confirm the next.
#[test]
fn an_answer_to_an_earlier_command_confirms_nothing() {
    let console = Console::new();
    let late = vec![0x08; 64];
    let other = vec![0x09; 64];
    let short = vec![0x08; 10];
    let console_link = FakeLink(console.firmware.clone(), [late, other, short].into());
    struct One(Mutex<Option<FakeLink>>, Fakes);
    impl Devices for One {
        fn open(&self, _: &Path) -> io::Result<Box<dyn Link>> {
            Ok(Box::new(self.0.lock().unwrap().take().unwrap()))
        }
        fn has_rumble(&self, node: &Path) -> bool {
            self.1.has_rumble(node)
        }
        fn keys(&self, node: &Path) -> io::Result<[u8; 96]> {
            self.1.keys(node)
        }
        fn rumble(&self, _: &Path, _: u16, _: u16, _: &mut dyn FnMut()) -> io::Result<()> {
            unreachable!()
        }
        fn reset_usb(&self, _: &Path) -> io::Result<()> {
            unreachable!()
        }
    }
    let devices = One(Mutex::new(Some(console_link)), console.firmware.clone());
    let node = find(&console.env.root).unwrap();
    let mut talk = Talk::open(&console.op(Kind::Work), &devices, &node).unwrap();
    console.firmware.lock().deaf = vec![0x08];
    assert_eq!(talk.exchange(&CHECK, ANSWER, 1).unwrap(), None);
}

#[test]
fn a_node_that_was_replaced_since_it_was_found_is_not_written_to() {
    let console = Console::new();
    let node = find(&console.env.root).unwrap();
    console.renew(HIDRAW);
    let opened = Talk::open(&console.op(Kind::Work), &console.firmware, &node);
    let error = opened.err().unwrap();
    let text = "the controller is reconnecting; try again";
    assert_eq!(error.message(), text);
}

#[test]
fn only_the_gamepad_in_its_tm_identity_is_stale() {
    let console = Console::new();
    assert!(stale_pads(&console.env.root).is_empty());
    usb_pad(&console.root, ["4001", "0428"]);
    let pad = console.path("dev/bus/usb/001/007");
    assert_eq!(stale_pads(&console.env.root), [pad]);
    console.root.write(&format!("{USB_PAD}/devnum"), "odd");
    assert!(stale_pads(&console.env.root).is_empty());
}

/// Another device with the gamepad's TM identity is never reset, even when its sysfs entry comes first.
#[test]
fn only_the_gamepad_on_the_internal_port_is_reset() {
    let console = Console::new();
    console.press_tm();
    // The same ids first on another port of the controller, then on port 2 of another controller.
    for (name, bus, devnum, devpath) in [("1-1", "1", "8", "1"), ("2-2", "2", "9", "2")] {
        for (file, value) in [
            ("idVendor", "4001"),
            ("idProduct", "0428"),
            ("busnum", bus),
            ("devnum", devnum),
            ("devpath", devpath),
        ] {
            console
                .root
                .write(&format!("sys/bus/usb/devices/{name}/{file}"), value);
        }
    }
    console
        .root
        .write("sys/bus/usb/devices/usb2/serial", "0000:c4:00.4");
    let internal = console.path("dev/bus/usb/001/007");
    let selected = stale_pads(&console.env.root);
    console.tick();
    assert_eq!(
        console.firmware.lock().usb_resets,
        ["dev/bus/usb/001/007"],
        "another device with the same ids is never reset"
    );
    assert_eq!(selected, [internal]);
}

#[test]
fn a_force_feedback_event_is_the_kernels_struct() {
    let event = ff_event(0x60, 0x8000);
    assert_eq!(event[16..], [0x15, 0, 0x60, 0, 0, 0x80, 0, 0]);
    let seconds = u64::from_le_bytes(event[..8].try_into().unwrap());
    assert!(seconds > 1_700_000_000);
    let micros = u64::from_le_bytes(event[8..16].try_into().unwrap());
    assert!(micros < 1_000_000);
}

#[cfg(target_os = "linux")]
#[test]
fn a_real_descriptor_is_waited_on_read_and_written() {
    use nix::sys::socket::{AddressFamily, SockFlag, SockType, socketpair};
    use std::io::{Read, Write};
    let flags = SockFlag::SOCK_NONBLOCK | SockFlag::SOCK_CLOEXEC;
    let pair = socketpair(AddressFamily::Unix, SockType::SeqPacket, None, flags);
    let (ours, theirs) = pair.unwrap();
    let mut link = std::fs::File::from(ours);
    let mut device = std::fs::File::from(theirs);
    assert_eq!(link.receive(Duration::ZERO).unwrap(), None);
    let began = std::time::Instant::now();
    assert_eq!(link.receive(Duration::from_millis(30)).unwrap(), None);
    assert!(began.elapsed() >= Duration::from_millis(29));
    assert!(link.send(&CHECK).unwrap());
    let mut taken = [0; 100];
    assert_eq!(device.read(&mut taken).unwrap(), 65);
    assert_eq!(taken[..65], CHECK);
    device.write_all(&[8; 64]).unwrap();
    let answer = link.receive(Duration::from_secs(10)).unwrap();
    assert_eq!(answer, Some(vec![8; 64]));
}

/// Off a device nothing is sent, and nothing that failed is taken for a held key or a motor.
#[cfg(target_os = "linux")]
#[test]
fn what_is_no_input_device_neither_rumbles_nor_holds_keys() {
    use crate::controller::hid::System;
    let console = Console::new();
    let file = console.path(PAD);
    assert!(!System.has_rumble(&file));
    assert!(System.keys(&file).is_err());
    let wait = &mut || panic!("it does not rumble");
    assert!(System.rumble(&file, 1, 1, wait).is_err());
    assert!(System.reset_usb(&file).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), [0; 30]);
    let gone = System.open(&console.path("dev/hidraw9")).err().unwrap();
    assert_eq!(gone.kind(), io::ErrorKind::NotFound);
}

#[test]
fn only_the_right_ids_on_the_internal_pad_port_are_the_gamepad() {
    for ids in [
        ["045e", "1234"],
        ["1234", "028e"],
        ["045e", "028f"],
        ["1c4e", "028e"],
    ] {
        let console = Console::new();
        input(&console.root, 7, ids, "usb-0000:c4:00.3-2/input0");
        let mut inputs = Inputs::default();
        inputs.refresh(&console.env.root, &console.firmware);
        assert!(inputs.pad().is_none(), "{ids:?}");
    }
}

#[test]
fn a_save_cut_short_by_a_stop_is_not_an_unanswered_save() {
    let console = Console::new();
    console.firmware.lock().deaf = vec![0x05];
    let (op, stop) = op(&console.env, Name::Controller, Kind::Work);
    console.firmware.lock().during = Some(Box::new(move |frame| {
        if frame[4] == 0x05 {
            stop.request();
        }
    }));
    let node = find(&console.env.root).unwrap();
    let mut talk = Talk::open(&op, &console.firmware, &node).unwrap();
    assert_eq!(talk.save().unwrap(), Saved::NotWaited);
    assert!(
        console
            .env
            .diag
            .find("controller_save_unanswered")
            .is_none()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_link_is_never_opened_as_a_device() {
    use crate::controller::hid::{Devices, System};
    let console = Console::new();
    let target = console.path("dev/elsewhere");
    std::fs::write(&target, b"not a device").unwrap();
    let link = console.path("dev/hidraw-link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let opened = System.open(&link);
    assert!(opened.is_err(), "O_NOFOLLOW refuses a symbolic link");
}

#[cfg(target_os = "linux")]
#[test]
fn a_read_error_is_an_error_not_a_missing_report() {
    let console = Console::new();
    let mut dir = std::fs::File::open(console.path("dev")).unwrap();
    assert!(
        dir.receive(Duration::ZERO).is_err(),
        "a directory cannot be read as a report and that is an error"
    );
}

/// Between poll saying a report is there and the read, another reader of the same socket can take it: the
/// non-blocking read then finds none, which is no report rather than an error.
#[cfg(target_os = "linux")]
#[test]
fn a_read_that_would_block_is_no_report_not_an_error() {
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};

    use nix::sys::socket::{AddressFamily, SockFlag, SockType, socketpair};

    let flags = SockFlag::SOCK_NONBLOCK | SockFlag::SOCK_CLOEXEC;
    let pair = socketpair(AddressFamily::Unix, SockType::SeqPacket, None, flags);
    let (ours, theirs) = pair.unwrap();
    let mut link = std::fs::File::from(ours);
    let mut peer = std::fs::File::from(theirs);
    let stop = Arc::new(AtomicBool::new(false));
    let writing = stop.clone();
    let writer = std::thread::spawn(move || {
        while !writing.load(Ordering::Relaxed) {
            if peer.write(&[1]).is_err() {
                std::thread::yield_now();
            }
        }
    });
    let mut thief = link.try_clone().unwrap();
    let stealing = stop.clone();
    let thief = std::thread::spawn(move || {
        let mut report = [0u8; 64];
        while !stealing.load(Ordering::Relaxed) {
            if std::io::Read::read(&mut thief, &mut report).is_err() {
                std::thread::yield_now();
            }
        }
    });
    for _ in 0..300_000 {
        match link.receive(Duration::ZERO) {
            Ok(Some(report)) => assert_eq!(report, [1]),
            Ok(None) => {}
            Err(error) => panic!("a report taken by another reader is no error: {error}"),
        }
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();
    thief.join().unwrap();
}

proptest! {
    #![proptest_config(cases(48))]

    /// Whatever sysfs says of them, only the devices on the internal ports are ever taken for the controller's.
    #[test]
    fn no_text_of_sysfs_makes_another_device_the_controller(
        damage in damage(), port in "[ -~]{0,30}", ids in prop::array::uniform2("[0-9a-f]{0,5}"), number in ".{0,6}",
    ) {
        let console = Console::new();
        let uevent = damage.text(UEVENT);
        console.root.write(HIDRAW_UEVENT, &uevent);
        let internal = uevent.contains("HID_ID=0003:00001C4F:00000002")
            && uevent.contains("HID_PHYS=usb-0000:c4:00.3-1/");
        if find(&console.env.root).is_ok() {
            prop_assert!(internal);
        }
        input(&console.root, 7, [&ids[0], &ids[1]], "usb-0000:c4:00.3-2/input0");
        input(&console.root, 1, ["045e", "028e"], &port);
        input(&console.root, 4, ["1c4f", "0002"], &port);
        let mut inputs = Inputs::default();
        // a keyboard on another port is never opened: the fake refuses it, as it refuses a node that is not event4
        console.firmware.lock().held_keys = vec![103];
        inputs.refresh(&console.env.root, &console.firmware);
        let ours = ids == ["045e", "028e"] || ids[0] == "1c4f";
        prop_assert_eq!(inputs.pad().is_some(), ours);
        prop_assert!(!inputs.arrow_held(&console.firmware));
        usb_pad(&console.root, ["4001", "0428"]);
        console.root.write(&format!("{USB_PAD}/busnum"), &number);
        for pad in stale_pads(&console.env.root) {
            prop_assert!(number.trim().parse::<u16>().is_ok(), "{:?}", pad);
        }
    }
}
