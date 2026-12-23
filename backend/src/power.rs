// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The battery: its state, and charge bypass ("bypass charging"), which the user's saved choice keeps.
//!
//! Without a saved choice the plugin leaves charging alone. The firmware can forget the choice on a new charger or after
//! sleep, so a monitor looks every 15 s and at once after either, and writes only when it differs.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use dk::process::Options;
use dk::{Error, Map, Value, json};

use crate::core::{Env, Fut, Module, Monitor, Op, ResumeWatch, Root, boolean, not_implemented};
use crate::diag::shown;
use crate::ec::{self, Switch};

const SAVED: &str = "charge_bypass";
const TICK: Duration = Duration::from_secs(1);
const CHECK: Duration = Duration::from_secs(15);
/// Longer estimates are noise of a battery that hardly charges.
const LONGEST: i64 = 48 * 60 * 60;

/// The module.
pub struct Power {
    seen: Rc<Seen>,
    changing: Changing,
    monitor: Cell<Option<Monitor>>,
}

/// Held from the look at the saved choice to the end of the write: the monitor never writes back a choice that the user
/// is changing. Before the firmware lock. `true`: the bypass was turned off, but the disk still has it on.
type Changing = Arc<Mutex<bool>>;

/// What the panel shows.
#[derive(Default)]
struct Seen {
    bypass: Cell<bool>,
    supported: Cell<bool>,
}

impl Seen {
    fn set(&self, read: &Result<bool, Error>) {
        self.supported.set(read.is_ok());
        if let Ok(on) = read {
            self.bypass.set(*on);
        }
    }
}

impl Power {
    /// Nothing is read yet.
    pub fn new(_env: &Env) -> Self {
        Self {
            seen: Rc::default(),
            changing: Changing::default(),
            monitor: Cell::default(),
        }
    }

    /// Switch, then save; when either fails the battery charges as before. Only off stays off also unsaved, or a full
    /// disk would keep the battery from charging.
    async fn set(&self, op: &Op, on: bool) -> Result<(), Error> {
        ec::prepare(op, Switch::ChargeBypass).await?;
        let changing = self.changing.clone();
        let result = op.blocking(move |op| {
            let mut off_unsaved = changing.lock().unwrap_or_else(PoisonError::into_inner);
            let before = ec::read(op, Switch::ChargeBypass)?;
            let undone = |error| {
                let back = ec::write(&op.rollback(), Switch::ChargeBypass, before);
                Error::refusal(match back {
                    Ok(()) => format!("{}; previous hardware settings restored", shown(&error)),
                    Err(back) => format!(
                        "{}; hardware rollback failed: {}",
                        shown(&error),
                        shown(&back)
                    ),
                })
            };
            ec::write(op, Switch::ChargeBypass, on).map_err(undone)?;
            let saved = match op.env.saved.update(&[(SAVED, Some(json!(on)))]) {
                Err(error) if on => return Err(undone(error)),
                saved => saved,
            };
            *off_unsaved = saved.is_err();
            Ok(saved)
        });
        let saved = result.await?;
        self.seen.set(&Ok(on));
        saved.map_err(|error| {
            let error = shown(&error);
            Error::refusal(format!(
                "Charging is on again, but the choice could not be saved: {error}"
            ))
        })
    }
}

/// The user's choice; `None`: leave charging alone.
fn choice(op: &Op) -> Option<bool> {
    op.env.saved.get(SAVED).ok().flatten()?.as_bool()
}

/// Save an off that could not be saved, and bring the choice back where the firmware forgot it. Returns what is so now.
fn restore(op: &Op, changing: &Changing) -> Result<Option<bool>, Error> {
    let mut off_unsaved = changing.lock().unwrap_or_else(PoisonError::into_inner);
    if *off_unsaved && choice(op) == Some(true) {
        // else the next start of the plugin would turn the bypass on again
        *off_unsaved = op.env.saved.update(&[(SAVED, Some(json!(false)))]).is_err();
    }
    let Some(on) = choice(op).map(|on| on && !*off_unsaved) else {
        return Ok(None);
    };
    if ec::read(op, Switch::ChargeBypass)? != on {
        ec::write(op, Switch::ChargeBypass, on)?;
        op.event("charge_bypass_restored").log();
    }
    Ok(Some(on))
}

async fn watch(op: Op, seen: Rc<Seen>, changing: Changing) -> Result<(), Error> {
    let mut slept = ResumeWatch::new(&op.env.clock);
    let mut charger = None;
    let mut checked: Option<Duration> = None;
    loop {
        let online = op.blocking(|op| Ok(ac_online(&op.env.root))).await?;
        let changed = charger
            .replace(online)
            .is_some_and(|before| before != online);
        let now = op.env.clock.now();
        let due = checked.is_none_or(|at| now.saturating_sub(at) >= CHECK);
        if slept.resumed() || changed || due {
            checked = Some(now);
            let restored = async {
                if choice(&op).is_some() {
                    ec::prepare(&op, Switch::ChargeBypass).await?;
                }
                let changing = changing.clone();
                op.blocking(move |op| restore(op, &changing)).await
            };
            match restored.await {
                Ok(Some(on)) => seen.set(&Ok(on)),
                Ok(None) => {}
                Err(error) => {
                    op.check()?;
                    op.transition("charge_bypass_check", "failed")
                        .warning()
                        .error(&error)
                        .log();
                }
            }
        }
        op.sleep(TICK).await?;
    }
}

impl Module for Power {
    fn start(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            if let Err(error) = ec::prepare(&op, Switch::ChargeBypass).await {
                op.event("ec_driver_unavailable")
                    .warning()
                    .error(&error)
                    .log();
            }
            self.look(op.clone()).await?;
            let (seen, changing) = (self.seen.clone(), self.changing.clone());
            self.monitor
                .set(Some(op.monitor(|op| watch(op, seen, changing))));
            Ok(())
        })
    }

    fn call(&self, op: Op, rpc: &'static str, args: Vec<Value>) -> Fut<'_, Value> {
        Box::pin(async move {
            match rpc {
                "get_battery_status" => battery_status(&op).await,
                "set_charge_bypass" => {
                    self.set(&op, boolean(&args)?).await?;
                    Ok(Value::Null)
                }
                _ => Err(not_implemented(rpc)),
            }
        })
    }

    fn state(&self) -> Map<String, Value> {
        let state = json!({
            "charge_bypass": self.seen.bypass.get(),
            "charge_bypass_supported": self.seen.supported.get(),
        });
        state.as_object().cloned().unwrap_or_default()
    }

    fn look(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            let read = op.blocking(|op| Ok(ec::read(op, Switch::ChargeBypass)));
            self.seen.set(&read.await?);
            Ok(())
        })
    }

    fn unload(&self, _op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            if let Some(monitor) = self.monitor.take() {
                monitor.stop().await;
            }
            Ok(())
        })
    }

    /// By the hardware, not by the saved choice: a bypass left on keeps the battery from charging with nothing left to
    /// undo it.
    fn uninstall(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            // also when the module never started: without the driver the hardware cannot even be read
            if !ec::prepare(&op, Switch::ChargeBypass).await? {
                return Ok(()); // a kernel without a way to it: the plugin cannot have set it
            }
            if op.blocking(|op| ec::read(op, Switch::ChargeBypass)).await? {
                op.blocking(|op| ec::write(op, Switch::ChargeBypass, false))
                    .await?;
                op.event("charging_given_back").log();
            }
            Ok(())
        })
    }
}

fn supplies(root: &Root) -> Vec<PathBuf> {
    let folder = std::fs::read_dir(root.path("sys/class/power_supply"));
    let entries = folder.into_iter().flatten().flatten();
    let mut supplies: Vec<PathBuf> = entries.map(|entry| entry.path()).collect();
    supplies.sort();
    supplies
}

fn text(supply: &Path, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(supply.join(name)).ok()?;
    Some(text.trim().to_owned()).filter(|text| !text.is_empty())
}

/// Whether a charger gives power. USB-C ports (which can be the source) do not count; without a mains supply the
/// battery's state tells.
pub fn ac_online(root: &Root) -> bool {
    let supplies = supplies(root);
    let mut mains = supplies
        .iter()
        .filter(|supply| text(supply, "type").as_deref() == Some("Mains"))
        .peekable();
    if mains.peek().is_some() {
        return mains.any(|supply| text(supply, "online").as_deref() == Some("1"));
    }
    let status = text(&root.path("sys/class/power_supply/BAT0"), "status");
    status.is_some_and(|status| !["Discharging", "Unknown"].contains(&status.as_str()))
}

/// What sysfs says of the battery, and the name UPower has for it.
fn battery(root: &Root) -> Option<(String, Value)> {
    let supplies = supplies(root);
    let battery = supplies
        .iter()
        .find(|s| text(s, "type").as_deref() == Some("Battery"))?;
    let number = |name: &str| text(battery, name)?.parse::<i64>().ok();
    let status = text(battery, "status").unwrap_or_else(|| "Unknown".into());
    let (energy, energy_full) = (number("energy_now"), number("energy_full"));
    let (charge, charge_full) = (number("charge_now"), number("charge_full"));
    let (power, current) = (number("power_now"), number("current_now"));
    let share = |now: i64, full: i64| {
        (full > 0).then(|| (100.0 * now as f64 / full as f64).round_ties_even() as i64)
    };
    let percent = number("capacity").or_else(|| share(energy?, energy_full?));
    let watts = power.map(|p| p as f64 / 1e6);
    let watts = watts.or_else(|| Some(current? as f64 * number("voltage_now")? as f64 / 1e12));
    let left = |now: Option<i64>, full: Option<i64>, rate: Option<i64>| {
        let (now, full, rate) = (now?, full?, rate.filter(|rate| *rate > 0)?);
        Some(((full - now).max(0) as f64 * 3600.0 / rate as f64).round_ties_even() as i64)
    };
    let charging = status.eq_ignore_ascii_case("charging");
    let seconds = charging
        .then(|| left(energy, energy_full, power).or_else(|| left(charge, charge_full, current)));
    let state = json!({
        "available": true,
        "percent": percent.map(|percent| percent.clamp(0, 100)),
        "status": status,
        "seconds_to_full": seconds.flatten(),
        "power_w": watts.map(|watts| (watts.abs() * 100.0).round_ties_even() / 100.0),
        "source": "none",
    });
    let name = battery.file_name()?.to_string_lossy().into_owned();
    Some((name, state))
}

/// `get_battery_status`: while it charges UPower's filtered estimate comes before the one from this moment's power.
async fn battery_status(op: &Op) -> Result<Value, Error> {
    let found = op.blocking(|op| Ok(battery(&op.env.root))).await?;
    let Some((name, mut state)) = found else {
        return Ok(
            json!({"available": false, "percent": null, "status": "Unavailable",
            "seconds_to_full": null, "power_w": null, "source": "none"}),
        );
    };
    if !state["status"]
        .as_str()
        .unwrap_or_default()
        .eq_ignore_ascii_case("charging")
    {
        return Ok(state);
    }
    let (seconds, source) = match time_to_full(op, &name).await {
        Some(seconds) => (Some(seconds), "UPower"),
        None => (state["seconds_to_full"].as_i64(), "sysfs"),
    };
    let seconds = seconds.filter(|seconds| (1..=LONGEST).contains(seconds));
    state["seconds_to_full"] = json!(seconds);
    state["source"] = json!(if seconds.is_some() { source } else { "none" });
    Ok(state)
}

async fn time_to_full(op: &Op, battery: &str) -> Option<i64> {
    if !battery
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    let path = format!("/org/freedesktop/UPower/devices/battery_{battery}");
    let argv = [
        "busctl",
        "--system",
        "get-property",
        "org.freedesktop.UPower",
        &path,
        "org.freedesktop.UPower.Device",
        "TimeToFull",
    ];
    let limit = Duration::from_secs(3);
    let answer = op
        .env
        .programs
        .run(&argv, limit, Options::default())
        .await
        .ok()?;
    let text = answer.stdout_text();
    let seconds = text.split_whitespace().last()?.parse().ok()?;
    (answer.returncode == 0 && seconds > 0).then_some(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Name;
    use crate::core::programs::{Programs, ended};
    use crate::core::testing::trial::every_trouble;
    use crate::core::testing::{Scratch, env, op, run};
    use crate::core::work::Kind;

    const CHARGE: &str = "sys/class/power_supply/BAT0/charge_behaviour";

    fn console() -> Scratch {
        let root = Scratch::ayaneo3();
        root.write("sys/class/power_supply/ACAD/type", "Mains\n");
        root.write("sys/class/power_supply/ACAD/online", "1\n");
        root.write("sys/class/power_supply/BAT0/type", "Battery\n");
        root.write(CHARGE, "[auto] inhibit-charge\n");
        root
    }

    fn saved(root: &Scratch) -> Value {
        serde_json::from_str(&root.read("settings/settings.json")).unwrap()
    }

    async fn set(power: &Power, env: &Env, on: Value) -> Result<Value, Error> {
        let (op, _) = op(env, Name::Power, Kind::Work);
        power.call(op, "set_charge_bypass", vec![on]).await
    }

    #[test]
    fn the_choice_is_saved_only_after_the_hardware_took_it() {
        run(async {
            let root = console();
            let env = env(&root);
            let power = Power::new(&env);
            assert_eq!(set(&power, &env, json!(true)).await.unwrap(), Value::Null);
            assert_eq!(root.read(CHARGE), "inhibit-charge\n");
            assert_eq!(saved(&root)["charge_bypass"], true);
            assert_eq!(power.state()["charge_bypass"], true);
            for wrong in [json!(1), json!("yes"), json!(null)] {
                let error = set(&power, &env, wrong).await.unwrap_err();
                assert_eq!(error.message(), "Expected a boolean value");
            }
            root.write(CHARGE, "odd\n");
            assert!(set(&power, &env, json!(false)).await.is_err());
            assert_eq!(saved(&root)["charge_bypass"], true);
        });
    }

    #[test]
    fn a_change_that_went_wrong_works_when_made_again() {
        run(async {
            let new = async || {
                let root = console();
                let env = env(&root);
                (Power::new(&env), env, root)
            };
            let call = async |c: &(Power, Env, Scratch)| set(&c.0, &c.1, json!(true)).await;
            let left = async |c: &(Power, Env, Scratch)| {
                c.0.look(op(&c.1, Name::Power, Kind::Work).0).await.unwrap();
                json!([c.0.state(), c.2.read(CHARGE)])
            };
            every_trouble("bypass", new, |c| &c.1, call, left).await;
        });
    }

    #[test]
    fn a_choice_that_cannot_be_saved_is_undone() {
        run(async {
            let root = console();
            root.write("settings/settings.json", "{}");
            let env = env(&root);
            env.saved.load();
            std::fs::remove_dir_all(root.0.join("settings")).unwrap();
            root.write("settings", "not a folder");
            let power = Power::new(&env);
            let error = set(&power, &env, json!(true)).await.unwrap_err();
            let text = error.message();
            assert!(
                text.ends_with("; previous hardware settings restored"),
                "{text}"
            );
            assert!(!text.contains("ayaneo3-test"), "{text}");
            assert_eq!(root.read(CHARGE), "auto\n");
            assert_eq!(power.state()["charge_bypass"], false);
        });
    }

    #[test]
    fn it_is_turned_off_also_while_the_disk_is_full() {
        run(async {
            let root = console();
            let env = env(&root);
            let power = Power::new(&env);
            set(&power, &env, json!(true)).await.unwrap();
            let (start, _) = op(&env, Name::Power, Kind::Start);
            power.start(start).await.unwrap();
            std::fs::rename(root.0.join("settings"), root.0.join("away")).unwrap();
            root.write("settings", "not a folder");
            let error = set(&power, &env, json!(false)).await.unwrap_err();
            let text = error.message();
            let told = "Charging is on again, but the choice could not be saved: ";
            assert!(text.starts_with(told), "{text}");
            assert!(!text.contains("ayaneo3-test"), "{text}");
            assert_eq!(power.state()["charge_bypass"], false);
            env.clock.advance(CHECK);
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert_eq!(root.read(CHARGE), "auto\n", "not turned on again");
            // on again cannot be saved either, which leaves it off
            set(&power, &env, json!(true)).await.unwrap_err();
            env.clock.advance(CHECK);
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert_eq!(root.read(CHARGE), "auto\n");
            std::fs::remove_file(root.0.join("settings")).unwrap();
            std::fs::rename(root.0.join("away"), root.0.join("settings")).unwrap();
            assert_eq!(env.saved.get(SAVED).unwrap(), Some(json!(true)));
            env.clock.advance(CHECK);
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert_eq!(saved(&root)[SAVED], false, "saved once the disk takes it");
            set(&power, &env, json!(true)).await.unwrap();
            root.write(CHARGE, "auto\n");
            env.clock.advance(CHECK);
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert_eq!(root.read(CHARGE), "inhibit-charge\n", "watched again");
        });
    }

    #[test]
    fn the_monitor_brings_the_choice_back_at_once_after_a_charger_or_sleep() {
        run(async {
            let root = console();
            let env = env(&root);
            env.saved.update(&[(SAVED, Some(json!(true)))]).unwrap();
            let power = Power::new(&env);
            let (start, _) = op(&env, Name::Power, Kind::Start);
            power.start(start).await.unwrap();
            let forgets = || root.write(CHARGE, "auto\n");
            let after = async |seconds: f64| {
                tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
                root.read(CHARGE) == "inhibit-charge\n"
            };
            assert!(after(0.5).await, "also after a start");
            forgets();
            assert!(!after(3.0).await, "not looked at all the time");
            root.write("sys/class/power_supply/ACAD/online", "0\n");
            assert!(after(2.0).await);
            forgets();
            env.clock.sleep_until(Some(Duration::from_secs(60)));
            assert!(after(2.0).await);
            forgets();
            env.clock.advance(CHECK);
            assert!(after(2.0).await);
            let (end, _) = op(&env, Name::Power, Kind::Cleanup);
            power.unload(end).await.unwrap();
            forgets();
            env.clock.advance(CHECK);
            assert!(!after(5.0).await);
        });
    }

    #[test]
    fn without_a_choice_charging_is_left_alone() {
        run(async {
            let root = console();
            root.write(CHARGE, "auto [inhibit-charge]\n");
            let env = env(&root);
            let power = Power::new(&env);
            let (start, _) = op(&env, Name::Power, Kind::Start);
            power.start(start).await.unwrap();
            tokio::time::sleep(Duration::from_secs(3)).await;
            assert_eq!(root.read(CHARGE), "auto [inhibit-charge]\n");
            assert_eq!(
                power.state()["charge_bypass"],
                true,
                "what the hardware says"
            );
        });
    }

    #[test]
    fn an_uninstall_lets_the_battery_charge_and_keeps_the_choice() {
        run(async {
            let root = console();
            let env = env(&root);
            let power = Power::new(&env);
            set(&power, &env, json!(true)).await.unwrap();
            let (end, _) = op(&env, Name::Power, Kind::Cleanup);
            power.uninstall(end).await.unwrap();
            assert_eq!(root.read(CHARGE), "auto\n");
            assert_eq!(saved(&root)["charge_bypass"], true);
            root.write(CHARGE, "[auto] inhibit-charge\n");
            let (end, _) = op(&env, Name::Power, Kind::Cleanup);
            power.uninstall(end).await.unwrap();
            assert_eq!(
                root.read(CHARGE),
                "[auto] inhibit-charge\n",
                "not written again"
            );
        });
    }

    #[test]
    fn only_a_mains_supply_is_a_charger_and_without_one_the_battery_tells() {
        let root = Scratch::new();
        assert!(!ac_online(&root.root()));
        for (status, online) in [
            ("Charging", true),
            ("Full", true),
            ("Not charging", true),
            ("Discharging", false),
            ("Unknown", false),
            ("", false),
        ] {
            root.write("sys/class/power_supply/BAT0/status", status);
            assert_eq!(ac_online(&root.root()), online, "{status}");
        }
        root.write("sys/class/power_supply/BAT0/status", "Charging");
        root.write("sys/class/power_supply/ucsi/type", "USB\n");
        root.write("sys/class/power_supply/ucsi/online", "1\n");
        root.write("sys/class/power_supply/ACAD/type", "Mains\n");
        root.write("sys/class/power_supply/ACAD/online", "0\n");
        assert!(!ac_online(&root.root()));
        root.write("sys/class/power_supply/ACAD/online", "1\n");
        assert!(ac_online(&root.root()));
    }

    /// The battery with these fields; UPower answers `upower`.
    async fn status(fields: &[(&str, &str)], upower: &'static str) -> Value {
        let root = Scratch::ayaneo3();
        root.write("sys/class/power_supply/BAT0/type", "Battery\n");
        for (name, value) in fields {
            root.write(
                &format!("sys/class/power_supply/BAT0/{name}"),
                format!("{value}\n"),
            );
        }
        let mut env = env(&root);
        env.programs = Programs::fake(move |_| ended(0, upower));
        let (op, _) = op(&env, Name::Power, Kind::Work);
        Power::new(&env)
            .call(op, "get_battery_status", vec![])
            .await
            .unwrap()
    }

    #[test]
    fn the_time_to_full_comes_from_upower_then_energy_then_charge() {
        run(async {
            let energy = [
                ("status", "Charging"),
                ("capacity", "50"),
                ("energy_now", "20000000"),
                ("energy_full", "40000000"),
                ("power_now", "20000000"),
            ];
            let state = status(&energy, "x 1800\n").await;
            assert_eq!(
                (&state["seconds_to_full"], &state["source"]),
                (&json!(1800), &json!("UPower"))
            );
            assert_eq!(state["power_w"], 20.0);
            for none in ["x 0\n", "odd", ""] {
                let state = status(&energy, none).await;
                assert_eq!(
                    (&state["seconds_to_full"], &state["source"]),
                    (&json!(3600), &json!("sysfs"))
                );
            }
            let charge = [
                ("status", "Charging"),
                ("charge_now", "1000000"),
                ("charge_full", "2000000"),
                ("current_now", "2000000"),
                ("voltage_now", "10000000"),
            ];
            let state = status(&charge, "").await;
            assert_eq!(state["seconds_to_full"], 1800);
            assert_eq!(state["power_w"], 20.0);
            assert_eq!(state["percent"], Value::Null);
            let mut slow = energy;
            slow[4].1 = "1";
            let state = status(&slow, "").await;
            assert_eq!(
                (&state["seconds_to_full"], &state["source"]),
                (&json!(null), &json!("none"))
            );
        });
    }

    #[test]
    fn a_zero_energy_power_reading_falls_back_to_the_charge_estimate() {
        run(async {
            let state = status(
                &[
                    ("status", "Charging"),
                    ("energy_now", "20000000"),
                    ("energy_full", "40000000"),
                    ("power_now", "0"),
                    ("charge_now", "1000000"),
                    ("charge_full", "2000000"),
                    ("current_now", "2000000"),
                    ("voltage_now", "10000000"),
                ],
                "",
            )
            .await;
            assert_eq!(
                (&state["seconds_to_full"], &state["source"]),
                (&json!(1800), &json!("sysfs"))
            );
        });
    }

    #[test]
    fn a_battery_that_does_not_charge_gets_no_estimate() {
        run(async {
            let state = status(
                &[
                    ("status", "Discharging"),
                    ("energy_now", "30"),
                    ("energy_full", "40"),
                    ("power_now", "-9504000"),
                ],
                "x 1800\n",
            )
            .await;
            let expected = json!({"available": true, "percent": 75, "status": "Discharging", "seconds_to_full": null,
                "power_w": 9.5, "source": "none"});
            assert_eq!(state, expected);
            let state = status(&[("capacity", "140")], "").await;
            assert_eq!(
                (&state["percent"], &state["status"]),
                (&json!(100), &json!("Unknown"))
            );
            let root = Scratch::ayaneo3();
            let env = env(&root);
            let (op, _) = op(&env, Name::Power, Kind::Work);
            let none = battery_status(&op).await.unwrap();
            assert_eq!(
                (&none["available"], &none["status"]),
                (&json!(false), &json!("Unavailable"))
            );
        });
    }

    #[test]
    fn the_monitor_never_undoes_a_choice_made_meanwhile() {
        let root = console();
        let env = env(&root);
        env.saved.update(&[(SAVED, Some(json!(true)))]).unwrap();
        let mut wrong = 0;
        for round in 0..300u64 {
            env.saved.update(&[(SAVED, Some(json!(true)))]).unwrap();
            root.write(CHARGE, "inhibit-charge\n");
            let watcher = op(&env, Name::Power, Kind::Work).0;
            let power = Changing::default();
            let changing = power.clone();
            let watcher = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_micros(round % 60 * 100));
                drop(restore(&watcher, &changing));
            });
            let user = env.clone();
            let user = std::thread::spawn(move || {
                run(async {
                    let mut module = Power::new(&user);
                    module.changing = power;
                    set(&module, &user, json!(false)).await.unwrap();
                })
            });
            user.join().unwrap();
            watcher.join().unwrap();
            wrong += usize::from(root.read(CHARGE) != "auto\n");
        }
        assert_eq!(
            wrong, 0,
            "of 300: saved off, but the battery does not charge"
        );
    }

    #[test]
    fn an_uninstall_ends_a_bypass_also_before_the_driver_is_loaded() {
        run(async {
            let root = Scratch::ayaneo3();
            let io = root.0.join("sys/kernel/debug/ec/ec0/io");
            let flag = root.0.join("sys/module/ec_sys/parameters/write_support");
            let mut env = env(&root);
            let (made, set) = (io.clone(), flag.clone());
            env.programs = Programs::fake(move |_| {
                for path in [&made, &set] {
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                }
                let mut registers = [0x77; 256];
                registers[0x1E] = 0x55;
                std::fs::write(&made, registers).unwrap();
                std::fs::write(&set, "Y\n").unwrap();
                ended(0, "")
            });
            // the module never started: settings.json is damaged
            let (end, _) = op(&env, Name::Power, Kind::Cleanup);
            Power::new(&env).uninstall(end).await.unwrap();
            assert_eq!(env.programs.ran(), ["modprobe ec_sys write_support=1"]);
            assert_eq!(std::fs::read(io).unwrap()[0x1E], 0xAA);
        });
    }

    #[test]
    fn a_charge_estimate_up_to_two_days_is_kept() {
        run(async {
            let energy = [
                ("status", "Charging"),
                ("energy_now", "20000000"),
                ("energy_full", "40000000"),
                ("power_now", "20000000"),
            ];
            let state = status(&energy, "x 7200\n").await;
            assert_eq!(
                (&state["seconds_to_full"], &state["source"]),
                (&json!(7200), &json!("UPower"))
            );
        });
    }

    #[test]
    fn a_battery_with_no_full_energy_has_no_percentage() {
        run(async {
            for (now, full) in [("0", "0"), ("50", "0")] {
                let state = status(
                    &[
                        ("status", "Discharging"),
                        ("energy_now", now),
                        ("energy_full", full),
                    ],
                    "",
                )
                .await;
                assert_eq!(state["percent"], Value::Null, "now={now} full={full}");
            }
        });
    }

    #[test]
    fn a_battery_name_with_an_underscore_still_asks_upower() {
        run(async {
            let root = Scratch::ayaneo3();
            root.write("sys/class/power_supply/BAT_0/type", "Battery\n");
            root.write("sys/class/power_supply/BAT_0/status", "Charging\n");
            root.write("sys/class/power_supply/BAT_0/energy_now", "20000000\n");
            root.write("sys/class/power_supply/BAT_0/energy_full", "40000000\n");
            root.write("sys/class/power_supply/BAT_0/power_now", "20000000\n");
            let mut env = env(&root);
            env.programs = Programs::fake(|_| ended(0, "x 1800\n"));
            let (op, _) = op(&env, Name::Power, Kind::Work);
            let state = Power::new(&env)
                .call(op, "get_battery_status", vec![])
                .await
                .unwrap();
            assert_eq!(
                (&state["seconds_to_full"], &state["source"]),
                (&json!(1800), &json!("UPower"))
            );
            let ran = env.programs.ran();
            assert!(
                ran.iter()
                    .any(|line| line.contains("/org/freedesktop/UPower/devices/battery_BAT_0")),
                "{ran:?}"
            );
        });
    }
}
