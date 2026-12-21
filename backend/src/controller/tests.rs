// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The module on a console of files, with a controller that keeps and reports what it is sent.

mod buttons;
mod devices;
mod lights;
mod modules;
mod session;
mod tm;
mod watch;

use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use dk::{Error, Value, json};

use super::Controller;
use super::hid::{Devices, Link};
use super::protocol::{Action, Config, Frame, Look};
use super::session::Session;
use crate::core::testing::{Scratch, op, with_clock};
use crate::core::work::Kind;
use crate::core::{Clock, Env, Module, Name, Op};

const POWER: &str = "sys/devices/platform/ayaneo-ec/controller_power";
const MODULES: &str = "sys/devices/platform/ayaneo-ec/controller_modules";
const HIDRAW: &str = "dev/hidraw3";
const HIDRAW_UEVENT: &str = "sys/class/hidraw/hidraw3/device/uevent";
const KEYBOARD: &str = "dev/input/event4";
const PAD: &str = "dev/input/event7";
const USB_PAD: &str = "sys/bus/usb/devices/1-2";
const MAP: &str = "etc/inputplumber/capability_maps.d/ayaneo_type7.yaml";
const RESTART: &str = "/usr/bin/systemctl restart inputplumber";
const UEVENT: &str =
    "HID_ID=0003:00001C4F:00000002\nHID_PHYS=usb-0000:c4:00.3-1/input0\nMODALIAS=x\n";

type Hook = Box<dyn FnMut(&Frame) + Send>;

/// What the controller is and was told.
pub struct Firmware {
    clock: Clock,
    diag: crate::diag::Diag,
    /// Byte 18 of the report.
    mode: u8,
    /// Byte 18 of the next check reports, until empty.
    modes: VecDeque<u8>,
    report: [u8; 64],
    table: HashMap<u8, [u8; 3]>,
    sent: Vec<Frame>,
    /// Commands that get no answer, by their number.
    deaf: Vec<u8>,
    /// It confirms a configuration without taking it.
    forgets: bool,
    /// It stays in TM mode whatever it is told.
    stubborn: bool,
    /// So many reports say that the latches still move.
    latches: u32,
    /// Runs while a command is taken.
    during: Option<Hook>,
    held_keys: Vec<usize>,
    power_losses: usize,
    rumbles: Vec<(u16, u16)>,
    usb_resets: Vec<String>,
    root: std::path::PathBuf,
}

impl Firmware {
    fn show(&mut self, look: &Look) {
        let frame = look.frame(Action::Apply);
        self.report[7..15].copy_from_slice(&frame[8..16]);
        self.report[21..24].copy_from_slice(&frame[22..25]);
    }

    /// A loss of power frees a latched key; a custom mode set by command is gone with it.
    fn notice_power(&mut self) {
        let records = self.diag.records();
        let losses = records
            .iter()
            .filter(|r| r["event"] == "controller_power_cycle")
            .count();
        if losses > self.power_losses {
            self.power_losses = losses;
            if !self.stubborn {
                self.held_keys.clear();
            }
            self.mode = 3;
        }
    }

    fn take(&mut self, frame: &Frame) -> Option<Vec<u8>> {
        self.sent.push(*frame);
        if self.deaf.contains(&frame[4]) {
            return None;
        }
        let mut answer = vec![0; 64];
        match frame[4] {
            0x08 => {
                answer.copy_from_slice(&self.report);
                answer[18] = self.modes.pop_front().unwrap_or(self.mode);
                if self.latches > 0 {
                    self.latches -= 1;
                    answer[19] = 0x02;
                }
            }
            0x0A if !self.stubborn => self.mode = 2,
            0x09 if !self.forgets => {
                self.report[7..15].copy_from_slice(&frame[8..16]);
                self.report[21..24].copy_from_slice(&frame[22..25]);
            }
            0x07 => drop(
                self.table
                    .insert(frame[5], [frame[7], frame[10], frame[12]]),
            ),
            _ => {}
        }
        answer[3] = frame[4];
        Some(answer)
    }
}

/// The devices of a [`Console`].
#[derive(Clone)]
pub struct Fakes(Arc<Mutex<Firmware>>);

impl Fakes {
    fn lock(&self) -> MutexGuard<'_, Firmware> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct FakeLink(Fakes, VecDeque<Vec<u8>>);

impl Link for FakeLink {
    fn send(&mut self, frame: &Frame) -> io::Result<bool> {
        let during = self.0.lock().during.take();
        if let Some(mut during) = during {
            during(frame);
            self.0.lock().during = Some(during);
        }
        let answer = self.0.lock().take(frame);
        self.1.extend(answer);
        Ok(true)
    }

    fn receive(&mut self, wait: Duration) -> io::Result<Option<Vec<u8>>> {
        let report = self.1.pop_front();
        if report.is_none() {
            self.0.lock().clock.advance(wait);
        }
        Ok(report)
    }
}

impl Devices for Fakes {
    fn open(&self, node: &Path) -> io::Result<Box<dyn Link>> {
        let mut firmware = self.lock();
        assert_eq!(node, firmware.root.join(HIDRAW));
        firmware.notice_power();
        match std::fs::read_to_string(firmware.root.join(POWER)) {
            Ok(power) if power.trim() == "0" => Err(io::Error::from_raw_os_error(19)),
            _ => Ok(Box::new(FakeLink(self.clone(), VecDeque::new()))),
        }
    }

    fn has_rumble(&self, _: &Path) -> bool {
        true
    }

    fn keys(&self, node: &Path) -> io::Result<[u8; 96]> {
        let mut firmware = self.lock();
        assert_eq!(node, firmware.root.join(KEYBOARD), "not its keyboard");
        firmware.notice_power();
        let mut keys = [0; 96];
        for key in &firmware.held_keys {
            keys[key / 8] |= 1 << (key % 8);
        }
        Ok(keys)
    }

    fn rumble(
        &self,
        node: &Path,
        ms: u16,
        magnitude: u16,
        wait: &mut dyn FnMut(),
    ) -> io::Result<()> {
        assert_eq!(node, self.lock().root.join(PAD), "not its gamepad");
        self.lock().rumbles.push((ms, magnitude));
        wait();
        Ok(())
    }

    /// The gamepad comes back as the one games know.
    fn reset_usb(&self, node: &Path) -> io::Result<()> {
        let mut firmware = self.lock();
        let path = node.strip_prefix(&firmware.root).unwrap();
        let path = path.to_string_lossy().replace('\\', "/");
        firmware.usb_resets.push(path);
        for (name, id) in [("idVendor", "045e"), ("idProduct", "028e")] {
            std::fs::write(firmware.root.join(USB_PAD).join(name), id)?;
        }
        std::fs::write(firmware.root.join(PAD), [1; 30])?;
        Err(io::Error::from_raw_os_error(19))
    }
}

/// An AYANEO 3 with both modules in.
pub struct Console {
    pub root: Scratch,
    pub env: Env,
    pub firmware: Fakes,
    pub controller: Controller,
}

impl Console {
    pub fn new() -> Self {
        Self::saved(json!({}))
    }

    /// With this settings.json.
    pub fn saved(settings: Value) -> Self {
        Self::saved_at(settings, Clock::fake())
    }

    /// With this settings.json and a fake clock that starts at `clock`'s time.
    pub fn saved_at(settings: Value, clock: Clock) -> Self {
        let root = Scratch::ayaneo3();
        root.write("settings/settings.json", settings.to_string());
        root.write(POWER, "1\n");
        root.write(MODULES, "both\n");
        let map = include_str!("../../../assets/ayaneo3-companion.yaml").replace("\r\n", "\n");
        let asset = "plugins/Ayaneo3Companion/assets/ayaneo3-companion.yaml";
        root.write(asset, map);
        let descriptor = "sys/class/hidraw/hidraw3/device/report_descriptor";
        root.write(descriptor, b"\x06\x00\xff\x09\x01\xa1");
        root.write(HIDRAW_UEVENT, UEVENT);
        root.write(HIDRAW, "a node");
        input(&root, 4, ["1c4f", "0002"], "usb-0000:c4:00.3-1/input1");
        input(&root, 7, ["045e", "028e"], "usb-0000:c4:00.3-2/input0");
        usb_pad(&root, ["045e", "028e"]);
        let env = with_clock(&root, clock);
        env.saved.load();
        let mut report = [0; 64];
        (report[32], report[33]) = (0x44, 0x50);
        let mut firmware = Firmware {
            clock: env.clock.clone(),
            diag: env.diag.clone(),
            mode: 2,
            modes: VecDeque::new(),
            report,
            table: HashMap::new(),
            sent: vec![],
            deaf: vec![],
            forgets: false,
            stubborn: false,
            latches: 0,
            during: None,
            held_keys: vec![],
            power_losses: 0,
            rumbles: vec![],
            usb_resets: vec![],
            root: root.0.clone(),
        };
        firmware.show(&found().look());
        let firmware = Fakes(Arc::new(Mutex::new(firmware)));
        let controller = Controller::over(&env, Box::new(firmware.clone()));
        super::load(&op(&env, Name::Controller, Kind::Start).0, &controller.desk).unwrap();
        Self {
            root,
            env,
            firmware,
            controller,
        }
    }

    pub fn op(&self, kind: Kind) -> Op {
        op(&self.env, Name::Controller, kind).0
    }

    pub async fn call(&self, rpc: &'static str, arg: Value) -> Result<Value, Error> {
        let op = self.op(Kind::Work);
        self.controller.call(op, rpc, vec![arg]).await
    }

    /// One look of the monitor; how long it then waits.
    pub fn tick(&self) -> Duration {
        self.tick_after(false)
    }

    pub fn tick_after(&self, slept: bool) -> Duration {
        let op = self.op(Kind::Work);
        let session = Session::enter(&op, &self.controller.desk, "monitoring");
        session.unwrap().tick(slept).unwrap()
    }

    /// The monitor for so long.
    pub fn run_for(&self, seconds: u64) {
        let end = self.env.clock.now() + Duration::from_secs(seconds);
        while self.env.clock.now() < end {
            let wait = self.tick();
            self.env.clock.advance(wait);
        }
    }

    pub fn state(&self, field: &str) -> Value {
        self.controller.state()[field].clone()
    }

    /// The commands since the last call, in words; the 33 of a whole button table are one.
    pub fn sent(&self) -> Vec<String> {
        let frames = std::mem::take(&mut self.firmware.lock().sent);
        let words = frames.iter().map(|frame| match frame[4] {
            0x08 => "check".to_owned(),
            0x0A => "custom".to_owned(),
            0x05 => "save".to_owned(),
            0x07 => format!("slot {:02x}={:02x}", frame[5], frame[12]),
            _ => match frame[20] {
                0x00 => "look".to_owned(),
                0x88 => "reset".to_owned(),
                side => format!("eject {side:02x}"),
            },
        });
        let mut sent: Vec<String> = words.collect();
        let first = sent.iter().position(|word| word == "slot 00=00");
        if let Some(first) = first
            && sent
                .get(first + 32)
                .is_some_and(|word| word == "slot 20=00")
        {
            sent.splice(first..first + 33, ["table".to_owned()]);
        }
        sent
    }

    pub fn settings(&self) -> Value {
        serde_json::from_str(&self.root.read("settings/settings.json")).unwrap()
    }

    /// Whether the controller shows this.
    pub fn shows(&self, config: &Config) -> bool {
        let report = self.firmware.lock().report;
        let mut report = report.to_vec();
        report[3] = 0x08;
        super::protocol::Report(&report).shows(&config.look())
    }

    /// The gain last written to the gamepad; `None`: none was.
    pub fn gain(&self) -> Option<i32> {
        let event = std::fs::read(self.root.0.join(PAD)).unwrap();
        let written = event[16..20] == [0x15, 0, 0x60, 0];
        written.then(|| i32::from_le_bytes(event[20..24].try_into().unwrap()))
    }

    /// Another device gets the name of this node.
    pub fn renew(&self, node: &str) {
        let path = self.root.0.join(node);
        let size = std::fs::metadata(&path).map_or(40, |info| info.len() as usize);
        let new = path.with_extension("new");
        std::fs::write(&new, vec![7; size + 1]).unwrap();
        std::fs::rename(new, path).unwrap();
    }

    /// The user presses TM: the console enumerates both USB devices again.
    pub fn press_tm(&self) {
        self.firmware.lock().mode = 3;
        self.renew(HIDRAW);
        std::fs::remove_file(self.root.0.join(PAD)).unwrap();
        usb_pad(&self.root, ["4001", "0428"]);
    }

    pub fn path(&self, path: &str) -> std::path::PathBuf {
        self.root.0.join(path)
    }
}

/// What the controller shows before the plugin ever wrote to it.
pub fn found() -> Config {
    Config::saved(&json!({"vibration": "low", "rgb_mode": "pulse", "color": "00ff00"}))
}

fn input(root: &Scratch, number: u32, ids: [&str; 2], port: &str) {
    let device = format!("sys/class/input/event{number}/device");
    root.write(&format!("{device}/id/vendor"), ids[0]);
    root.write(&format!("{device}/id/product"), ids[1]);
    root.write(&format!("{device}/phys"), port);
    root.write(&format!("dev/input/event{number}"), [0; 30]);
}

fn usb_pad(root: &Scratch, ids: [&str; 2]) {
    for (name, value) in [
        ("idVendor", ids[0]),
        ("idProduct", ids[1]),
        ("busnum", "1"),
        ("devnum", "7"),
        ("devpath", "2"),
    ] {
        root.write(&format!("{USB_PAD}/{name}"), value);
    }
    root.write("sys/bus/usb/devices/usb1/serial", "0000:c4:00.3");
}
