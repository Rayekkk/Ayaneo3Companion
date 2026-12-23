// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The control core: the one way limits are applied, and the pass that keeps them.
//!
//! Every decision (a pass, a look after a charger change, a change of the user) reads the charger and the game once
//! ([`Control::now`]) and asks once who owns the limits ([`Control::owner`]), then goes by that to its end.

use std::cell::{RefCell, RefMut};
use std::time::Duration;

use dk::process::Options;
use dk::{Error, json};
use tokio::sync::Mutex;

use super::cpu::UNSUPPORTED_MODEL;
use super::draw::{Rapl, energy};
use super::helper::Helper;
use super::limits::{
    self, CPU_FIELDS, Cpu, Mw, NAMES, Object, flag, hardware, on_ac, profile_of, put,
};
use super::saved::{PROFILES, SETTINGS, Saved};
use crate::core::active_app::{reported, scan};
use crate::core::work::STOPPED;
use crate::core::{Env, Op, ResumeWatch};
use crate::diag::{Key, shown};

pub const UNAVAILABLE: &str = "verified ryzenadj is unavailable";
pub const POWERSTATION: &str = "TDP control is unavailable while PowerStation is active: it is another TDP writer, \
                                and two writers would overwrite each other's limits.";
const OWNER_UNKNOWN: &str = "Could not verify whether PowerStation owns TDP control";

/// The panel renews its lease every 30 s; one that is gone stops renewing it.
const PANEL_LEASE: Duration = Duration::from_secs(90);
/// How often CPU Boost and EPP are put back when nothing else does it.
const CPU_EVERY: Duration = Duration::from_secs(60);
/// How old a read of the limits may be for the pass and the panel. Shorter than the pass's 5 s, so that each pass sees
/// what the firmware did since the last one; with the panel open both share one run of the program.
const READ_AGE: Duration = Duration::from_secs(3);
/// `--info` gives back what the SMU holds (30.001 for 30 W): enough to see the firmware's 30 -> 28 W.
const TOLERANCE_W: f64 = 1.0;
/// So many tries to bring back a limit the SMU does not keep; then it is left until the limits move again.
const DRIFT_TRIES: u32 = 3;
/// So many refusals in a row before the panel stops naming the limits as held: a single one is only tried again.
const REFUSALS: u32 = 3;

/// The moment a decision is made for.
#[derive(Clone, Debug)]
pub struct Now {
    /// The game in front, "" for none.
    pub game: String,
    /// On the charger.
    pub ac: bool,
    /// [`Inner::moves`] before the charger was read.
    moves: u64,
}

/// Who writes the limits on this console.
enum Owner {
    Nobody,
    PowerStation,
    /// deliberate: not knowing is a refusal, never a guess.
    Unknown(String),
}

impl Owner {
    fn refusal(&self) -> Option<&str> {
        match self {
            Owner::Nobody => None,
            Owner::PowerStation => Some(POWERSTATION),
            Owner::Unknown(why) => Some(why),
        }
    }
}

/// How applying went. A refusal is an answer, with the text for the user; an `Err` beside it is a stop or a fault.
#[derive(Debug, Default)]
pub struct Applied {
    pub success: bool,
    pub error: String,
    pub code: i32,
    /// RyzenAdj was asked; else somebody else sets the limits or it is not there.
    asked: bool,
    /// What CPU Boost and EPP, applied after the limits, could not do.
    pub cpu_errors: Vec<String>,
}

impl Applied {
    fn refused(error: impl Into<String>) -> Self {
        Self {
            error: error.into(),
            code: -1,
            ..Self::default()
        }
    }
}

/// What should run.
pub struct Plan {
    pub target: Mw,
    pub cpu: Cpu,
}

impl Plan {
    pub fn of(state: &Object, profiles: &Object, now: &Now) -> Self {
        let profile = profile_of(profiles, &now.game);
        let managed = profile.filter(|_| flag(state, "enabled"));
        Self {
            target: limits::wanted(state, profile, now.ac),
            cpu: Cpu::of(state, managed, managed.is_some_and(|p| on_ac(p, now.ac))),
        }
    }
}

/// A new target that could not be applied yet.
struct Failing {
    key: (String, bool, Mw),
    times: u32,
    retry_at: Duration,
}

/// Limits that moved off their target.
#[derive(Default)]
struct Drift {
    target: Mw,
    tries: u32,
    /// What was accepted after [`DRIFT_TRIES`].
    settled: Option<[f64; 3]>,
    /// The last look saw that this is not the target; no write since.
    lost: bool,
}

#[derive(Default)]
pub struct Inner {
    /// The module runs.
    pub ready: bool,
    pub setup_error: String,
    /// The verified RyzenAdj is there.
    pub helper: bool,
    pub helper_error: String,
    /// A loop fetches it until it is there.
    pub fetching: bool,
    /// It can read the limits back.
    pub readback: bool,
    pub panel_at: Option<Duration>,
    pub reported_app: String,
    pub reported_at: Option<Duration>,
    /// The game whose target runs.
    pub game: String,
    /// Why what should run has to be applied, until it was.
    pub pending: Option<&'static str>,
    /// A pass should come now and not with the next five seconds.
    hurry: bool,
    /// The firmware may change the limits in the next seconds.
    unsettled: bool,
    pub ac: Option<bool>,
    resume: Option<ResumeWatch>,
    /// Charger changes and wakes seen so far.
    moves: u64,
    cpu_checked: Option<Duration>,
    failing: Option<Failing>,
    /// How often in a row RyzenAdj refused what should run.
    refused: u32,
    drift: Drift,
    /// The limits as last read, and when; gone with every write.
    read: Option<(Duration, Object)>,
    /// The panel's sample.
    pub info: Object,
    pub info_at: Option<Duration>,
    rapl: Rapl,
    /// Writes to the hardware so far.
    pub writes: u64,
}

pub struct Control {
    inner: RefCell<Inner>,
    /// Held by whoever changes limits, CPU controls or settings, for the whole change.
    pub changes: Mutex<()>,
    /// One RyzenAdj at a time: it talks to the SMU. [`Inner::read`] changes only under it, so a read that began before
    /// a write never stays after it.
    running: Mutex<()>,
    pub saved: Saved,
    pub helper: Helper,
}

impl Control {
    pub fn new(saved: Saved, helper: Helper) -> Self {
        Self {
            inner: RefCell::default(),
            changes: Mutex::default(),
            running: Mutex::default(),
            saved,
            helper,
        }
    }

    /// For a moment only: never across an await.
    pub fn inner(&self) -> RefMut<'_, Inner> {
        self.inner.borrow_mut()
    }

    /// A start, also after an unload: what should run is applied by the first pass. What the panel said stays.
    pub fn begin(&self, env: &Env, helper: bool) {
        let mut inner = self.inner();
        *inner = Inner {
            ready: true,
            helper,
            pending: Some("startup"),
            resume: Some(ResumeWatch::new(&env.clock)),
            panel_at: inner.panel_at,
            reported_app: std::mem::take(&mut inner.reported_app),
            reported_at: inner.reported_at,
            ..Inner::default()
        };
    }

    // ---- what is now ----

    pub async fn now(&self, op: &Op) -> Result<Now, Error> {
        let (app, at, moves) = {
            let inner = self.inner();
            (inner.reported_app.clone(), inner.reported_at, inner.moves)
        };
        op.blocking(move |op| {
            let held = op.firmware()?; // the charger's state is an ACPI method
            let ac = crate::power::ac_online(&op.env.root);
            drop(held);
            // the panel's report comes first: the scan misses games in some containers
            let game = reported(&app, at, op.env.clock.now());
            let game = game.unwrap_or_else(|| scan(&op.env.root));
            Ok(Now { game, ac, moves })
        })
        .await
    }

    /// Note a change of the charger or a wake: the firmware brings its own limits with both, so what should run has to
    /// be written again.
    pub fn note(&self, op: &Op, ac: bool) {
        let changed = {
            let mut inner = self.inner();
            let changed = inner.ac.replace(ac).is_some_and(|before| before != ac);
            let resumed = inner.resume.as_mut().is_some_and(ResumeWatch::resumed);
            if resumed {
                inner.rapl = Rapl::default();
            }
            if changed || resumed {
                inner.pending = Some(if changed { "ac" } else { "resume" });
                inner.moves += 1;
                inner.hurry = true;
                inner.unsettled = true;
                inner.failing = None;
                inner.cpu_checked = None;
                inner.read = None;
            }
            changed
        };
        if changed {
            (op.env.emit)("power_source", json!({"ac": ac}));
        }
    }

    /// RyzenAdj is verified: what could not be applied before is applied at once.
    pub fn use_helper(&self) {
        let mut inner = self.inner();
        inner.helper = true;
        inner.helper_error.clear();
        inner.failing = None;
        inner.pending.get_or_insert("helper");
        inner.hurry = true;
    }

    /// Whether a pass should come at once.
    pub fn take_hurry(&self) -> bool {
        std::mem::take(&mut self.inner().hurry)
    }

    /// Whether the charger changed or the console woke since the last call.
    pub fn take_unsettled(&self) -> bool {
        std::mem::take(&mut self.inner().unsettled)
    }

    pub fn panel_open(&self, env: &Env) -> bool {
        let at = self.inner().panel_at;
        at.is_some_and(|at| env.clock.now().saturating_sub(at) < PANEL_LEASE)
    }

    /// Tell the fan whose assigned curve belongs to what runs.
    pub fn tell_preset(&self, env: &Env) {
        let name = || {
            let (ready, game, ac) = {
                let inner = self.inner();
                (inner.ready, inner.game.clone(), inner.ac == Some(true))
            };
            let state = self.saved.settings().ok().filter(|_| ready)?;
            let profiles = self.saved.profiles(PROFILES).ok()?;
            let (_, name) = limits::chosen(&state, profile_of(&profiles, &game), ac);
            let known = limits::PRESETS.iter().any(|(known, _)| *known == name);
            let known = known || name == "custom";
            (known && flag(&state, "enabled")).then(|| name.to_owned())
        };
        let name = name();
        *env.power_preset.lock().unwrap_or_else(|e| e.into_inner()) = name;
    }

    /// Ask who writes the limits; a stop does not wait for a hanging answer, and gives an undo only a second for it.
    async fn owner(&self, op: &Op) -> Result<Owner, Error> {
        const LIMIT: Duration = Duration::from_secs(5);
        const STOPPING: Duration = Duration::from_secs(1);
        const BUS: &str = "busctl --system status org.shadowblip.PowerStation";
        const UNIT: &str = "systemctl show powerstation.service --property=ActiveState --value";
        let run = async |line: &str| {
            let argv = Vec::from_iter(line.split(' '));
            op.env.programs.run(&argv, LIMIT, Options::default()).await
        };
        let ask = async {
            if run(BUS).await?.returncode == 0 {
                return Ok(Owner::PowerStation);
            }
            // it starts or reloads before its name is on the bus
            let unit = run(UNIT).await?;
            Ok::<_, Error>(match (unit.returncode, unit.stdout_text().trim()) {
                (4, _) | (0, "inactive" | "failed") => Owner::Nobody,
                (0, "active" | "activating" | "reloading" | "deactivating")
                | (0, "refreshing" | "maintenance") => Owner::PowerStation,
                _ => Owner::Unknown(OWNER_UNKNOWN.into()),
            })
        };
        let late = async {
            op.stop_asked().await;
            tokio::time::sleep(STOPPING).await;
        };
        let asked = tokio::select! {
            biased;
            asked = ask => asked,
            Err(stopped) = op.sleep(4 * LIMIT) => return Err(stopped),
            () = late => Err(Error::new(dk::process::TIMED_OUT, "timed out")),
        };
        let unknown = |error| Owner::Unknown(format!("{OWNER_UNKNOWN}: {}", shown(&error)));
        Ok(asked.unwrap_or_else(unknown))
    }

    /// Whether this plugin sets no limits now, for a known reason; not knowing who does is none.
    pub async fn limitless(&self, op: &Op) -> Result<bool, Error> {
        Ok(match self.owner(op).await? {
            Owner::Nobody => !self.inner().helper,
            Owner::PowerStation => true,
            Owner::Unknown(_) => false,
        })
    }

    /// Who writes the limits, and why this plugin cannot now ("" when it can), for the panel.
    pub async fn availability(&self, op: &Op) -> Result<(&'static str, String), Error> {
        const OURS: &str = "RyzenAdj";
        if op.require("TDP control").is_err() {
            return Ok((OURS, UNSUPPORTED_MODEL.into()));
        }
        {
            let inner = self.inner();
            if !inner.helper {
                let text = match inner.helper_error.as_str() {
                    "" => {
                        "Downloading RyzenAdj, which sets the limits. This is needed once.".into()
                    }
                    why => format!("The verified RyzenAdj helper is unavailable: {why}"),
                };
                let again = match inner.fetching && !inner.helper_error.is_empty() {
                    true if text.ends_with('.') => " Companion tries again by itself.",
                    true => ". Companion tries again by itself.",
                    false => "",
                };
                return Ok((OURS, text + again));
            }
        }
        Ok(match self.owner(op).await? {
            Owner::Nobody => (OURS, String::new()),
            Owner::PowerStation => ("PowerStation", POWERSTATION.into()),
            Owner::Unknown(why) => ("Unknown", why),
        })
    }

    // ---- RyzenAdj ----

    /// The pinned binary is gone or another one is in its place: the panel offers to fetch it again.
    fn helper_lost(&self, op: &Op) {
        const LOST: &str = "its file was changed or removed. Press Retry helper download below.";
        let mut inner = self.inner();
        inner.helper = false;
        inner.helper_error = LOST.into();
        drop(inner);
        op.event("helper_verification_failed")
            .failure()
            .with(Key::Stage, "run")
            .log();
    }

    /// Learn whether the limits can be read back. Writes work either way.
    pub async fn learn_readback(&self, op: &Op) -> Result<(), Error> {
        let _one = self.running.lock().await;
        let Some(info) = self.helper.info(op).await? else {
            self.helper_lost(op);
            return Err(Error::refusal(UNAVAILABLE));
        };
        self.inner().readback = triple(&info).is_some();
        Ok(())
    }

    /// The limits in watts, read at most `age` ago, and when; `None` where they cannot be read.
    async fn read(&self, op: &Op, age: Duration) -> Result<Option<(Duration, Object)>, Error> {
        let _one = self.running.lock().await;
        let now = op.env.clock.now();
        {
            let inner = self.inner();
            if !inner.helper || !inner.readback {
                return Ok(None);
            }
            if let Some((at, _)) = &inner.read
                && now.saturating_sub(*at) < age
            {
                return Ok(inner.read.clone());
            }
        }
        let info = self.helper.info(op).await?;
        if info.is_none() {
            self.helper_lost(op);
        }
        let read = info.filter(|info| triple(info).is_some());
        let read = read.map(|info| (now, info));
        self.inner().read.clone_from(&read);
        Ok(read)
    }

    // ---- applying ----

    /// Write the limits with the verified RyzenAdj, unless somebody else owns them. This is the only way to them.
    async fn write_limits(
        &self,
        op: &Op,
        owner: &Owner,
        target: Mw,
        ac: bool,
    ) -> Result<Applied, Error> {
        if op.require("TDP control").is_err() {
            return Ok(Applied::refused(UNSUPPORTED_MODEL));
        }
        if !self.inner().helper {
            return Ok(Applied::refused(UNAVAILABLE));
        }
        if let Some(why) = owner.refusal() {
            return Ok(Applied::refused(why));
        }
        let saved = self.saved.clone();
        // an unreadable CPU control holds up only itself
        op.blocking(move |op| saved.capture_baseline(&op.env))
            .await?;
        let _one = self.running.lock().await;
        op.check()?;
        let ran = self.helper.write(op, hardware(target, ac)).await;
        self.inner().read = None;
        let ran = match ran {
            Ok(Some(ran)) => Ok(ran),
            Ok(None) => {
                self.helper_lost(op);
                return Ok(Applied::refused(UNAVAILABLE));
            }
            Err(error) if error.name() == STOPPED => Err(error),
            Err(error) => {
                // it did not even start
                return Ok(Applied {
                    asked: true,
                    ..Applied::refused(shown(&error))
                });
            }
        };
        self.inner().writes += 1; // also one that a stop ended: it may have set some
        let ran = ran?;
        Ok(Applied {
            success: ran.code == 0,
            error: ran.stderr,
            code: ran.code,
            asked: true,
            cpu_errors: vec![],
        })
    }

    /// Put CPU Boost and EPP where they belong. They are optional: what fails is told, and fails nothing else.
    /// PowerStation writes them too, so beside it they are left alone.
    async fn write_cpu(&self, op: &Op, owner: &Owner, cpu: &Cpu) -> Result<Vec<String>, Error> {
        let wanted = CPU_FIELDS.map(|field| (field, cpu.get(field)));
        let mut wanted = Vec::from(wanted);
        wanted.retain(|(_, value)| !value.is_null());
        let errors = match owner {
            _ if wanted.is_empty() => return Ok(vec![]),
            Owner::PowerStation => return Ok(vec![]),
            Owner::Unknown(why) => Ok(vec![why.clone()]),
            Owner::Nobody => {
                let saved = self.saved.clone();
                let write = op.blocking(move |op| {
                    let (mut wrote, mut errors) = (false, vec![]);
                    for (field, value) in wanted {
                        match saved.write_cpu(op, field, &value) {
                            Ok(Ok(did)) => wrote |= did,
                            Ok(Err(not)) => {
                                wrote |= not.wrote;
                                errors.push(not.error);
                            }
                            Err(error) => return Ok((wrote, Err(error))),
                        }
                    }
                    Ok((wrote, Ok(errors)))
                });
                let (wrote, errors) = write.await?;
                self.inner().writes += u64::from(wrote);
                errors
            }
        };
        let event = || {
            op.event("cpu_power_restore_failed")
                .warning()
                .with(Key::Stage, "saved_cpu_controls")
                .repeat()
        };
        match errors {
            Err(error) if error.name() == STOPPED => Err(error),
            Err(error) => {
                event().error(&error).log();
                Ok(vec![format!("CPU power restore failed: {}", shown(&error))])
            }
            Ok(errors) => {
                if !errors.is_empty() {
                    event()
                        .with(Key::Count, errors.len() as i64)
                        .with(Key::Reason, "hardware_unconfirmed")
                        .log();
                }
                Ok(errors)
            }
        }
    }

    /// CPU Boost and EPP alone.
    pub async fn apply_cpu(&self, op: &Op, cpu: &Cpu) -> Result<Vec<String>, Error> {
        let mut errors = vec![];
        if *cpu != Cpu::default() {
            let owner = self.owner(op).await?;
            errors = self.write_cpu(op, &owner, cpu).await?;
        }
        self.inner().cpu_checked = Some(op.env.clock.now());
        Ok(errors)
    }

    /// Apply the limits, then CPU Boost and EPP. `whole`: refused limits leave the CPU controls alone too, so that
    /// nothing has to be undone. `reason`: what did it when no call of the user did.
    pub async fn apply(
        &self,
        op: &Op,
        plan: &Plan,
        ac: bool,
        whole: bool,
        reason: Option<&str>,
    ) -> Result<Applied, Error> {
        let owner = self.owner(op).await?;
        let mut applied = self.write_limits(op, &owner, plan.target, ac).await?;
        if applied.success {
            {
                let mut inner = self.inner();
                (inner.failing, inner.refused, inner.drift.lost) = (None, 0, false);
            }
            let [spl, sppt, fppt] = hardware(plan.target, ac).map(|mw| mw / 1000);
            op.event("limits_applied")
                .with(Key::Reason, reason)
                .with(Key::Source, "ryzenadj")
                .with(Key::Spl, spl)
                .with(Key::Sppt, sppt)
                .with(Key::Fppt, fppt)
                .log();
        }
        if applied.success || !whole {
            applied.cpu_errors = self.write_cpu(op, &owner, &plan.cpu).await?;
            self.inner().cpu_checked = Some(op.env.clock.now());
        }
        Ok(applied)
    }

    /// Apply what should run and note it as running.
    pub async fn apply_and_keep(
        &self,
        op: &Op,
        mut state: Object,
        plan: &Plan,
        now: &Now,
        reason: Option<&str>,
    ) -> Result<Applied, Error> {
        let applied = self.apply(op, plan, now.ac, false, reason).await?;
        if !applied.success {
            self.inner().refused += u32::from(applied.asked);
            op.event("limits_apply_failed")
                .warning()
                .with(Key::Returncode, applied.code)
                .with(Key::Reason, "hardware_unconfirmed")
                .repeat()
                .log();
            return Ok(applied);
        }
        {
            let mut inner = self.inner();
            inner.game.clone_from(&now.game);
        }
        if limits::limits(&state, "active_") != Some(plan.target) {
            put(&mut state, "active_", plan.target);
            self.save(op, vec![(SETTINGS, state)]).await?;
        }
        {
            let mut inner = self.inner();
            // a charger that changed during the write asks for another one; a failed save above keeps it pending
            if inner.moves == now.moves {
                inner.pending = None;
            }
        }
        Ok(applied)
    }

    pub async fn save(&self, op: &Op, values: Vec<(&'static str, Object)>) -> Result<(), Error> {
        let saved = self.saved.clone();
        op.blocking(move |_| {
            let values = values.iter().map(|(key, value)| (*key, value));
            saved.save(&Vec::from_iter(values))
        })
        .await
    }

    // ---- keeping ----

    /// One pass: follow the game, the charger and a wake, else keep what was applied.
    pub async fn pass(&self, op: &Op) -> Result<(), Error> {
        let _one = self.changes.lock().await;
        op.check()?;
        let result = self.pass_once(op).await;
        self.tell_preset(&op.env);
        result
    }

    async fn pass_once(&self, op: &Op) -> Result<(), Error> {
        let mut now = self.now(op).await?;
        self.note(op, now.ac);
        let state = self.saved.settings()?;
        let profiles = self.saved.profiles(PROFILES)?;
        let plan = Plan::of(&state, &profiles, &now);
        let (on, pending) = {
            let mut inner = self.inner();
            now.moves = inner.moves;
            inner.hurry = false;
            let on = flag(&state, "enabled") && inner.helper;
            let mut pending = inner.pending;
            if inner.game != now.game {
                inner.cpu_checked = None; // a game's CPU choices come with it also when its limits cannot
                pending = Some(match profile_of(&profiles, &now.game) {
                    Some(_) => "game",
                    None => "global",
                });
                if !on {
                    inner.game.clone_from(&now.game);
                }
            }
            (on, pending)
        };
        let applied = match pending {
            _ if !on => false,
            Some(reason) => self.reach(op, state, &plan, &now, reason).await?,
            None => self.keep(op, state, &plan, &now).await?,
        };
        let checked = self.inner().cpu_checked;
        let due = |at| op.env.clock.now().saturating_sub(at) >= CPU_EVERY;
        if !applied && checked.is_none_or(due) {
            self.apply_cpu(op, &plan.cpu).await?;
        }
        Ok(())
    }

    /// Apply a new target; one that fails is tried again after 5 s, from the third time after a minute. `false`: it was
    /// not time yet.
    async fn reach(
        &self,
        op: &Op,
        state: Object,
        plan: &Plan,
        now: &Now,
        reason: &'static str,
    ) -> Result<bool, Error> {
        let key = (now.game.clone(), now.ac, plan.target);
        let times = {
            let mut inner = self.inner();
            inner.pending = Some(reason); // until it worked, also when a stop or a fault ends this
            let same = inner.failing.as_ref().filter(|failing| failing.key == key);
            if same.is_some_and(|failing| op.env.clock.now() < failing.retry_at) {
                return Ok(false);
            }
            same.map_or(0, |failing| failing.times) + 1
        };
        let applied = self
            .apply_and_keep(op, state, plan, now, Some(reason))
            .await;
        let reached = applied.as_ref().is_ok_and(|applied| applied.success);
        let wait = if times >= 3 { 60 } else { 5 };
        self.inner().failing = (!reached).then(|| Failing {
            key,
            times,
            retry_at: op.env.clock.now() + Duration::from_secs(wait),
        });
        applied.map(|_| true)
    }

    /// Whether the console takes and keeps the limits, as far as is known.
    pub fn held(&self) -> bool {
        let inner = self.inner();
        inner.refused < REFUSALS && !inner.drift.lost
    }

    /// Bring the limits back when they can be read and have moved off the target. Whether it wrote.
    async fn keep(&self, op: &Op, state: Object, plan: &Plan, now: &Now) -> Result<bool, Error> {
        let want = hardware(plan.target, now.ac); // the battery's ceilings are no drift
        let read = self.read(op, READ_AGE).await?;
        let Some(read) = read.and_then(|(_, read)| triple(&read)) else {
            return Ok(false);
        };
        {
            let drift = &mut self.inner().drift;
            if drift.target != want {
                *drift = Drift {
                    target: want,
                    ..Drift::default()
                };
            }
            if let Some(settled) = drift.settled {
                if near(read, settled) {
                    drift.lost = !near(read, watts(want));
                    return Ok(false);
                }
                (drift.settled, drift.tries) = (None, 0);
            }
            if near(read, watts(want)) {
                (drift.tries, drift.lost) = (0, false);
                return Ok(false);
            }
            if drift.tries >= DRIFT_TRIES {
                (drift.settled, drift.lost) = (Some(read), true);
                return Ok(false);
            }
            drift.tries += 1;
        }
        // one try, however often its write fails: that says nothing about what the SMU keeps
        self.reach(op, state, plan, now, "drift").await
    }

    /// One look in the seconds after a charger change or a wake, when the firmware may bring its own limits late (the
    /// SMU cuts SPL to 28 W). Always with a new read; without one everything is written again.
    pub async fn settle(&self, op: &Op) -> Result<(), Error> {
        let _one = self.changes.lock().await;
        op.check()?;
        let state = self.saved.settings()?;
        if !flag(&state, "enabled") || !self.inner().helper {
            return Ok(());
        }
        let now = self.now(op).await?;
        let plan = Plan::of(&state, &self.saved.profiles(PROFILES)?, &now);
        let read = self.read(op, Duration::ZERO).await?;
        let read = read.and_then(|(_, read)| triple(&read));
        if read.is_some_and(|read| near(read, watts(hardware(plan.target, now.ac)))) {
            self.apply_cpu(op, &plan.cpu).await?;
        } else {
            self.inner().pending.get_or_insert("settle"); // the passes go on when this fails
            self.apply_and_keep(op, state, &plan, &now, Some("settle"))
                .await?;
        }
        Ok(())
    }

    /// A new sample for the panel.
    pub async fn refresh_info(&self, op: &Op) -> Result<Object, Error> {
        let read = self.read(op, READ_AGE).await?;
        let counter = op.blocking(|op| Ok(energy(&op.env.root))).await?;
        let now = op.env.clock.now();
        let mut inner = self.inner();
        let draw = counter.and_then(|(energy, wraps)| inner.rapl.sample(energy, wraps, now));
        // made anew: a sensor that failed leaves no old value, and the sample is as old as its oldest part
        let (at, mut info) = read.unwrap_or((now, Object::new()));
        if let Some(draw) = draw {
            let rounded = (draw * 10.0).round_ties_even() / 10.0;
            info.insert("package_draw".into(), json!(rounded));
        }
        info.insert("source".into(), json!("ryzenadj"));
        inner.info_at = Some(at);
        inner.info.clone_from(&info);
        Ok(info)
    }
}

fn watts(target: Mw) -> [f64; 3] {
    target.map(|mw| mw as f64 / 1000.0)
}

/// SPL, SPPT and FPPT of a read that has all three.
fn triple(read: &Object) -> Option<[f64; 3]> {
    let [spl, sppt, fppt] = NAMES.map(|name| read.get(&format!("{name}_limit"))?.as_f64());
    Some([spl?, sppt?, fppt?])
}

fn near(a: [f64; 3], b: [f64; 3]) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() <= TOLERANCE_W)
}
