// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

use super::*;
use crate::controller::session::{Desk, State};
use crate::core::testing::run;
use crate::core::testing::trial::every_trouble;

type Rumble = Box<dyn Fn(&Path) -> bool + Send + Sync>;
type Reset = Box<dyn Fn(&Path) -> io::Result<()> + Send + Sync>;

/// A device wrapper whose answers for the reset and the gamepad can be scripted.
struct Custom {
    inner: Fakes,
    rumble: Rumble,
    reset: Reset,
}

impl Devices for Custom {
    fn open(&self, node: &Path) -> io::Result<Box<dyn Link>> {
        self.inner.open(node)
    }
    fn has_rumble(&self, node: &Path) -> bool {
        (self.rumble)(node)
    }
    fn keys(&self, node: &Path) -> io::Result<[u8; 96]> {
        self.inner.keys(node)
    }
    fn rumble(
        &self,
        node: &Path,
        ms: u16,
        magnitude: u16,
        wait: &mut dyn FnMut(),
    ) -> io::Result<()> {
        self.inner.rumble(node, ms, magnitude, wait)
    }
    fn reset_usb(&self, node: &Path) -> io::Result<()> {
        (self.reset)(node)
    }
}

/// The internal gamepad in its TM identity.
fn stale(console: &Console) {
    console.root.write(&format!("{USB_PAD}/idVendor"), "4001");
    console.root.write(&format!("{USB_PAD}/idProduct"), "0428");
}

/// A second USB device that also sits on the internal gamepad port.
fn second_stale(console: &Console) {
    for (file, value) in [
        ("idVendor", "4001"),
        ("idProduct", "0428"),
        ("busnum", "1"),
        ("devnum", "8"),
        ("devpath", "2"),
    ] {
        console
            .root
            .write(&format!("sys/bus/usb/devices/1-4/{file}"), value);
    }
}

fn custom(
    console: &Console,
    rumble: impl Fn(&Path) -> bool + Send + Sync + 'static,
    reset: impl Fn(&Path) -> io::Result<()> + Send + Sync + 'static,
) -> Custom {
    Custom {
        inner: console.firmware.clone(),
        rumble: Box::new(rumble),
        reset: Box::new(reset),
    }
}

fn enter<'a>(op: &'a Op, desk: &'a Desk) -> Session<'a> {
    Session::enter(op, desk, "monitoring").unwrap()
}

#[test]
fn a_publish_advances_the_revision() {
    let console = Console::new();
    let (op, _) = op(&console.env, Name::Controller, Kind::Work);
    let session = enter(&op, &console.controller.desk);
    let before = console.controller.desk.state().revision;
    session.publish(|state| state.error = "one".into());
    assert_eq!(console.controller.desk.state().revision, before + 1);
    session.publish(|state| state.error = "two".into());
    assert_eq!(console.controller.desk.state().revision, before + 2);
    assert_eq!(console.controller.desk.state().error, "two");
}

#[test]
fn talk_within_keeps_asking_until_the_limit_is_over() {
    let console = Console::new();
    std::fs::remove_file(console.path(HIDRAW)).unwrap();
    let (op, _) = op(&console.env, Name::Controller, Kind::Work);
    let mut session = enter(&op, &console.controller.desk);
    let began = console.env.clock.now();
    assert!(session.talk_within(Duration::from_millis(250)).is_err());
    assert_eq!(
        console.env.clock.now() - began,
        Duration::from_millis(300),
        "it kept trying for the whole limit"
    );
}

#[test]
fn talk_within_stops_at_the_deadline() {
    let console = Console::new();
    std::fs::remove_file(console.path(HIDRAW)).unwrap();
    let (op, _) = op(&console.env, Name::Controller, Kind::Work);
    let mut session = enter(&op, &console.controller.desk);
    let began = console.env.clock.now();
    assert!(session.talk_within(Duration::from_millis(100)).is_err());
    assert_eq!(
        console.env.clock.now() - began,
        Duration::from_millis(100),
        "no extra attempt after the deadline"
    );
}

#[test]
fn a_pad_that_disappeared_before_the_reset_is_skipped() {
    let console = Console::new();
    stale(&console);
    second_stale(&console);
    let inner = console.firmware.clone();
    let devices = custom(
        &console,
        |_| true,
        move |path| match path.ends_with("007") {
            true => Err(io::Error::from(io::ErrorKind::NotFound)),
            false => inner.reset_usb(path),
        },
    );
    let desk = Desk::new(Box::new(devices), State::default());
    let (op, _) = op(&console.env, Name::Controller, Kind::Work);
    let mut session = enter(&op, &desk);
    session.reset_stale_pad(false).unwrap();
    assert_eq!(
        console.firmware.lock().usb_resets,
        ["dev/bus/usb/001/008"],
        "the next pad is still reset"
    );
    assert!(console.env.diag.find("gamepad_reset").is_some());
}

#[test]
fn a_reset_that_fails_for_another_reason_is_an_error() {
    let console = Console::new();
    stale(&console);
    let devices = custom(&console, |_| true, |_| Err(io::Error::from_raw_os_error(5)));
    let desk = Desk::new(Box::new(devices), State::default());
    let (op, _) = op(&console.env, Name::Controller, Kind::Work);
    let mut session = enter(&op, &desk);
    assert!(session.reset_stale_pad(true).is_err());
    assert!(console.env.diag.find("gamepad_reset").is_none());
}

#[test]
fn resetting_the_pad_waits_for_it_to_come_back() {
    let console = Console::new();
    stale(&console);
    let calls = Arc::new(Mutex::new(0u32));
    let seen = calls.clone();
    let devices = custom(
        &console,
        move |_| {
            let mut calls = seen.lock().unwrap();
            *calls += 1;
            *calls > 3
        },
        |_| Err(io::Error::from_raw_os_error(19)),
    );
    let desk = Desk::new(Box::new(devices), State::default());
    let (op, _) = op(&console.env, Name::Controller, Kind::Work);
    let mut session = enter(&op, &desk);
    let began = console.env.clock.now();
    session.reset_stale_pad(true).unwrap();
    assert_eq!(console.env.clock.now() - began, Duration::from_millis(300));
    assert!(session.pad().is_some(), "the gamepad is back");
}

#[test]
fn resetting_the_pad_gives_up_after_five_seconds() {
    let console = Console::new();
    stale(&console);
    let devices = custom(
        &console,
        |_| false,
        |_| Err(io::Error::from_raw_os_error(19)),
    );
    let desk = Desk::new(Box::new(devices), State::default());
    let (op, _) = op(&console.env, Name::Controller, Kind::Work);
    let mut session = enter(&op, &desk);
    let began = console.env.clock.now();
    session.reset_stale_pad(true).unwrap();
    assert_eq!(console.env.clock.now() - began, Duration::from_secs(5));
}

/// With a bug or a full disk at every step of every change (core/testing/trial.rs).
#[test]
fn a_change_that_went_wrong_works_when_made_again() {
    let choice = json!({"color": "ff0000", "vibration": "high", "ff_gain": 40});
    let changes = [
        ("set_controller", choice.clone()),
        ("set_controller_with_vibration_feedback", choice),
        ("set_vibration_gain", json!(40)),
        ("test_vibration", json!(100)),
        ("eject_modules", json!("left")),
        ("reset_modules", json!(null)),
        ("set_button_fix", json!(true)),
        ("set_button_fix", json!(false)),
        ("set_tm_guard", json!(false)),
    ];
    let new = async || {
        let console = Console::saved(json!({"controller": {"color": "00ffff"}}));
        console.tick();
        console
    };
    for (rpc, arg) in changes {
        run(every_trouble(
            rpc,
            new,
            |console| &console.env,
            async |console| console.call(rpc, arg.clone()).await,
            async |console| {
                console.run_for(20);
                let ejected = console.state("modules_reconnecting") == true;
                let power = console.root.read(POWER);
                assert_eq!(power, if ejected { "0\n" } else { "1\n" }, "{rpc}");
                let look = console.op(Kind::Work);
                console.controller.look(look).await.unwrap();
                let map = std::fs::read_to_string(console.path(MAP)).ok();
                let report = console.firmware.lock().report.to_vec();
                let hardware = json!([report, console.gain(), power, map]);
                json!([console.controller.state(), hardware])
            },
        ));
    }
}

/// Damaged, or beside a choice of the user, it must not decide what the controller gets.
#[test]
fn only_a_whole_baseline_without_a_choice_is_used() {
    let (baseline, choice) = (json!({"color": "ff0000"}), json!({"color": "00ffff"}));
    for (saved, baseline, used) in [
        (None, &baseline, true),
        (Some(&choice), &baseline, false),
        (None, &json!("ff0000"), false),
    ] {
        let mut state = State::default();
        state.load(saved, Some(baseline));
        assert_eq!(state.original.is_some(), used, "{saved:?} {baseline}");
    }
}
