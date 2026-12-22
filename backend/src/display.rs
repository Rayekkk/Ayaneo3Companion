// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The OLED: a definition for gamescope (colours, HDR, refresh rates), the HDR peak games read from the EDID, and the
//! restart of Gaming Mode that loads the definition.
//!
//! The definition is in the user's `~/.config`, which SteamOS updates keep; only `io`, a process without root, writes
//! there. A definition of somebody else is replaced only after the user agreed, and comes back when ours goes (also
//! before every update, so the next start takes the agreed replacement up again). A profile that SteamOS ships wins
//! over both; the EDID is then still corrected.
//!
//! gamescope makes its EDID copy anew in every session, so a monitor compares what `stat` says once a second and reads
//! only what changed.

mod edid;
mod io;
mod script;

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use dk::process::Options;
use dk::{Error, Map, Value, json};

use crate::core::{Account, Env, Fut, Module, Monitor, Op, boolean, not_implemented};
use crate::diag::{Key, safe_text, shown};
use script::{Found, Gamescope};

const SAVED: &str = "screen_fix_enabled";
const TICK: Duration = Duration::from_secs(1);
const WRITE_LIMIT: Duration = Duration::from_secs(10);
const RESTART_LIMIT: Duration = Duration::from_secs(20);

/// The helper process `display-io`: see `io`.
pub fn io(args: &[String]) -> i32 {
    io::run(args, std::io::stdin())
}

/// The module.
pub struct Display {
    shown: RefCell<Shown>,
    enabled: Cell<bool>,
    gamescope: Arc<Mutex<Gamescope>>,
    monitor: Cell<Option<Monitor>>,
}

/// What the panel shows besides the user's choice.
#[derive(Clone, Copy, Default)]
struct Shown {
    installed: bool,
    conflict: bool,
    restart_needed: bool,
    native: bool,
    nits: i64,
}

impl Display {
    /// Nothing is read yet.
    pub fn new(_env: &Env) -> Self {
        Self {
            shown: RefCell::default(),
            enabled: Cell::default(),
            gamescope: Arc::default(),
            monitor: Cell::default(),
        }
    }

    /// Read everything the panel shows.
    async fn observe(&self, op: &Op) -> Result<(), Error> {
        let gamescope = self.gamescope.clone();
        let shown = op.blocking(move |op| {
            let (root, user) = (&op.env.root, user(op)?);
            let found = Found::of(&user);
            let installed = found.current();
            let mut gamescope = gamescope.lock().unwrap_or_else(PoisonError::into_inner);
            Ok(Shown {
                installed,
                conflict: found.conflict(),
                restart_needed: gamescope.restart_needed(root, &user, installed),
                native: script::native(root),
                nits: edid_nits(&user),
            })
        });
        *self.shown.borrow_mut() = shown.await?;
        Ok(())
    }

    /// Note what the running gamescope loaded, before a copy of the definition moves.
    async fn remember(&self, op: &Op) -> Result<(), Error> {
        let gamescope = self.gamescope.clone();
        op.blocking(move |op| {
            let mut gamescope = gamescope.lock().unwrap_or_else(PoisonError::into_inner);
            gamescope.remember(&op.env.root, &user(op)?);
            Ok(())
        })
        .await
    }

    /// Change the files, then save; when either fails the definition is as before. The monitor sees the change and
    /// corrects the EDID.
    async fn set(&self, op: &Op, on: bool, replace: bool) -> Result<(), Error> {
        op.require("display definition")?;
        let before = op.blocking(|op| {
            let found = Found::of(&user(op)?);
            match found.link {
                true => Err(Error::refusal("refusing a symlinked gamescope definition")),
                false => Ok(found.data),
            }
        });
        let before = before.await?;
        self.remember(op).await?;
        let changed = async {
            match on {
                true => install(op, if replace { Agreed::Now } else { Agreed::No }).await?,
                false => remove(op).await?,
            }
            op.blocking(move |op| op.env.saved.update(&[(SAVED, Some(json!(on)))]))
                .await
        };
        if let Err(error) = changed.await {
            let back = put_back(&op.rollback(), before).await;
            return Err(Error::refusal(match back {
                Ok(()) => format!("{}; previous hardware settings restored", shown(&error)),
                Err(back) => format!(
                    "{}; hardware rollback failed: {}",
                    shown(&error),
                    shown(&back)
                ),
            }));
        }
        self.enabled.set(on);
        self.observe(op).await
    }
}

fn user(op: &Op) -> Result<Account, Error> {
    let user = op.env.account.clone();
    user.ok_or_else(|| Error::refusal("the Gaming Mode user is unknown"))
}

/// Open a regular file, never through a link in its last part and without waiting on a pipe; with `owner`, only that
/// user's. `None`: there is no such file; an error: it cannot be opened now.
fn user_file(path: &Path, owner: Option<u32>, write: bool) -> Result<Option<File>, Error> {
    let mut options = File::options();
    options.read(true).write(write);
    #[cfg(unix)]
    {
        use nix::fcntl::OFlag;
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_NOCTTY).bits());
    }
    let is_file = |info: std::fs::Metadata| info.is_file();
    if !std::fs::symlink_metadata(path).is_ok_and(is_file) {
        return Ok(None);
    }
    let file = options.open(path)?;
    let info = file.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if owner.is_some_and(|owner| owner != info.uid()) {
            return Ok(None);
        }
    }
    #[cfg(not(unix))]
    let _ = owner;
    Ok(info.is_file().then_some(file))
}

/// Run `io` as the user.
async fn change_file(op: &Op, what: &str, data: Vec<u8>) -> Result<(), Error> {
    op.require("display definition")?;
    let user = user(op)?;
    let (uid, gid) = (user.uid.to_string(), user.gid.to_string());
    let config = user.home.join(".config").to_string_lossy().into_owned();
    // this very program, also while an update replaces its file
    let argv = [
        "/proc/self/exe",
        "display-io",
        what,
        &uid,
        &gid,
        &config,
        script::NAME,
    ];
    let options = Options {
        input: Some(data),
        cwd: Some("/".into()),
        ..Options::default()
    };
    let ended = op.env.programs.run(&argv, WRITE_LIMIT, options).await;
    let event = op.event("script_change_failed").with(Key::Stage, what);
    match ended {
        Ok(output) if output.returncode == 0 => return Ok(()),
        Ok(output) if output.returncode == 2 && what == "unlink" => return Ok(()), // already gone
        Ok(output) => event.warning().with(Key::Returncode, output.returncode),
        Err(error) => event.warning().error(&error),
    }
    .log();
    Err(Error::refusal(match what {
        "write" => "could not write the display definition",
        _ => "could not remove the display definition",
    }))
}

async fn write(op: &Op, data: Vec<u8>) -> Result<(), Error> {
    change_file(op, "write", data.clone()).await?;
    op.blocking(
        move |op| match Found::of(&user(op)?).data.as_ref() == Some(&data) {
            true => Ok(()),
            false => Err(Error::refusal("could not confirm the display definition")),
        },
    )
    .await
}

/// Whether the user agreed to replace a definition of somebody else.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Agreed {
    No,
    Now,
    /// To the one that the last uninstall (every update runs it) put back.
    Earlier,
}

/// Put our definition in place, or make way for the one of SteamOS.
async fn install(op: &Op, agreed: Agreed) -> Result<(), Error> {
    enum Next {
        GiveWay,
        Write,
        Nothing,
    }
    op.require("display definition")?;
    let next = op.blocking(move |op| {
        let found = Found::of(&user(op)?);
        if found.link {
            return Err(Error::refusal(
                "refusing to replace a symlinked gamescope definition",
            ));
        }
        if script::native(&op.env.root) {
            return Ok(Next::GiveWay);
        }
        if found.conflict() {
            let known = found.data.is_some() && script::replaced(op) == found.data;
            match (agreed, &found.data) {
                (Agreed::Earlier, _) if known => {}
                (Agreed::Now, Some(data)) => script::keep(op, data)?,
                (Agreed::Now, None) => {
                    return Err(Error::refusal(
                        "the existing display definition cannot be read safely",
                    ));
                }
                _ => {
                    return Err(Error::refusal(
                        "display definition replacement requires confirmation",
                    ));
                }
            }
        }
        // the same content again would look newer than the gamescope that loaded it
        Ok(match found.current() {
            true => Next::Nothing,
            false => Next::Write,
        })
    });
    match next.await? {
        Next::GiveWay => return remove(op).await,
        Next::Write => write(op, script::OURS.to_vec()).await?,
        Next::Nothing => {}
    }
    op.blocking(script::remove_old).await
}

/// Take our definition away; one it replaced comes back, unless SteamOS has its own by now.
async fn remove(op: &Op) -> Result<(), Error> {
    op.require("display definition")?;
    let next = op.blocking(|op| {
        let found = Found::of(&user(op)?);
        if found.link {
            return Err(Error::refusal(
                "refusing to remove a symlinked gamescope definition",
            ));
        }
        if found.conflict() {
            return Err(Error::refusal(
                "another AYANEO 3 gamescope definition is installed",
            ));
        }
        let before = match script::native(&op.env.root) {
            true => None,
            false => script::replaced(op),
        };
        Ok(found.exists.then_some(before))
    });
    match next.await? {
        None => {}
        Some(Some(before)) => write(op, before).await?,
        Some(None) => change_file(op, "unlink", vec![]).await?,
    }
    op.blocking(script::remove_old).await
}

/// Undo a change of ours; what somebody else did meanwhile stays.
async fn put_back(op: &Op, before: Option<Vec<u8>>) -> Result<(), Error> {
    let found = op.blocking(|op| Ok(Found::of(&user(op)?))).await?;
    if found.link {
        return Err(Error::refusal("display definition changed to a symlink"));
    }
    if found.data == before {
        return Ok(());
    }
    if found.conflict() {
        return Err(Error::refusal(
            "display definition changed outside Companion",
        ));
    }
    match before {
        Some(data) => write(op, data).await,
        None => change_file(op, "unlink", vec![]).await,
    }
}

fn edid_path(user: &Account) -> PathBuf {
    user.home.join(".config/gamescope/edid.bin")
}

fn read_edid(user: &Account, write: bool) -> Result<Option<(File, Vec<u8>)>, Error> {
    use std::io::Read;
    let Some(mut file) = user_file(&edid_path(user), Some(user.uid), write)? else {
        return Ok(None);
    };
    let size = file.metadata()?.len();
    if !edid::plausible(size) {
        return Ok(None);
    }
    let mut data = vec![0; size as usize];
    file.read_exact(&mut data)?;
    Ok(Some((file, data)))
}

fn edid_nits(user: &Account) -> i64 {
    let read = read_edid(user, false).ok().flatten(); // the monitor logs why not
    read.map_or(0, |(_, data)| edid::nits(&data))
}

/// Correct the peak in the EDID gamescope published; another display's is left alone.
fn correct_edid(op: &Op) -> Result<(), Error> {
    op.require("EDID correction")?;
    let Some((mut file, before)) = read_edid(&user(op)?, true)? else {
        return Ok(());
    };
    if let Some(after) = edid::patched(&before).filter(|after| *after != before) {
        edid::rewrite(&mut file, &before, &after)?;
        op.event("edid_corrected").log();
    }
    Ok(())
}

/// What decides whether the EDID is corrected; the files only by what `stat` says.
#[derive(Clone, PartialEq, Eq)]
struct Seen {
    script: Option<Stat>,
    edid: Option<Stat>,
    native: bool,
    chosen: bool,
}

type Stat = (u64, u64, SystemTime);

fn stat(path: &Path) -> Option<Stat> {
    let info = std::fs::symlink_metadata(path).ok()?;
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&info);
    #[cfg(not(unix))]
    let inode = 0;
    Some((inode, info.len(), info.modified().ok()?))
}

/// One look of the monitor. A write changes the stat, so the next one checks once more.
fn check_edid(op: &Op, before: Option<Seen>) -> Result<Seen, Error> {
    let user = user(op)?;
    let seen = Seen {
        script: stat(&script::path(&user)),
        edid: stat(&edid_path(&user)),
        native: script::native(&op.env.root),
        chosen: op.env.saved.get(SAVED)? == Some(json!(true)),
    };
    if before.as_ref() != Some(&seen)
        && ((seen.native && seen.chosen) || Found::of(&user).current())
    {
        correct_edid(op)?;
    }
    Ok(seen)
}

async fn watch(op: Op) -> Result<(), Error> {
    let mut seen = None;
    loop {
        let before = seen.clone();
        match op.blocking(move |op| check_edid(op, before)).await {
            Ok(now) => seen = Some(now),
            Err(error) => {
                op.check()?;
                op.transition("edid_check", "failed")
                    .warning()
                    .error(&error)
                    .log();
            }
        }
        op.sleep(TICK).await?;
    }
}

/// Restart the user's Gaming Mode, which closes Steam and the game.
async fn restart(op: &Op) -> Result<(), Error> {
    op.require("Gaming Mode restart")?;
    let user = user(op)?;
    let name = &user.name;
    let environment = [
        format!("HOME={}", user.home.display()),
        format!("USER={name}"),
        format!("LOGNAME={name}"),
        format!("XDG_RUNTIME_DIR=/run/user/{}", user.uid),
        format!(
            "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{}/bus",
            user.uid
        ),
    ];
    let systemctl = "/usr/bin/systemctl --user restart gamescope-session.target";
    // Valve's own switch between the sessions, in case the units ever change
    let select = "/usr/bin/steamos-session-select gamescope";
    for command in [systemctl, select] {
        op.check()?;
        let command: Vec<&str> = command.split(' ').collect();
        let program = op.env.root.path(command[0]);
        let event = op.event("restart_failed").warning();
        let event = event.with(Key::Attribute, command[0].trim_start_matches("/usr/bin/"));
        if !op.blocking(move |_| Ok(program.exists())).await? {
            event.with(Key::Reason, "missing").log();
            continue;
        }
        let mut argv = vec!["/usr/bin/runuser", "-u", name, "--", "/usr/bin/env"];
        argv.extend(environment.iter().map(String::as_str));
        argv.extend(command);
        let ended = op
            .env
            .programs
            .run(&argv, RESTART_LIMIT, Options::default());
        match ended.await {
            Ok(output) if output.returncode == 0 => return Ok(()),
            Ok(output) => {
                event.with(Key::Returncode, output.returncode).log();
                let text = output.stderr_text();
                if let Some(last) = text.trim().lines().last() {
                    let last = safe_text(last, 256);
                    dk::plugin::warn!("[ayaneo3companion] Gaming Mode restart: {last}");
                }
            }
            Err(error) => event.error(&error).log(),
        }
    }
    Err(Error::refusal(
        "Gaming Mode could not be restarted. Restart the console instead.",
    ))
}

impl Module for Display {
    fn start(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            let warn = |action: &str, error: &Error| {
                op.event(action).warning().error(error).log();
            };
            // first: a definition that was replaced is known by its copy
            let copied =
                op.blocking(|op| crate::backups::migrate(&op.env.root, &[script::BACKUPS]));
            if let Err(error) = copied.await {
                warn("backup_migration_failed", &error);
            }
            self.remember(&op).await?;
            let found = op.blocking(|op| {
                let (root, found) = (&op.env.root, Found::of(&user(op)?));
                let old = script::old_one(root);
                let settled = found.current() && !old && !script::native(root);
                let saved = op.env.saved.get(SAVED)?.filter(|saved| !saved.is_null());
                Ok((found.owned() || old, settled, saved))
            });
            let (existing, settled, saved) = found.await?;
            // releases without the setting left the definition itself
            let on = saved.as_ref().and_then(Value::as_bool);
            let wanted = on.unwrap_or(existing);
            op.check()?;
            let restored = match (wanted, on) {
                (true, _) if !settled => install(&op, Agreed::Earlier).await,
                (false, Some(false)) if existing => remove(&op).await,
                _ => Ok(()),
            };
            if let Err(error) = restored {
                warn("restore_failed", &error);
            }
            if saved.is_none() && existing {
                let save = op.blocking(|op| op.env.saved.update(&[(SAVED, Some(json!(true)))]));
                if let Err(error) = save.await {
                    warn("choice_not_saved", &error);
                }
            }
            self.enabled.set(wanted);
            self.observe(&op).await?;
            self.monitor.set(Some(op.monitor(watch)));
            Ok(())
        })
    }

    fn call(&self, op: Op, rpc: &'static str, args: Vec<Value>) -> Fut<'_, Value> {
        Box::pin(async move {
            match rpc {
                "set_screen_fix" => {
                    let replace = boolean(args.get(1..).unwrap_or_default())?;
                    self.set(&op, boolean(&args)?, replace).await?;
                }
                "restart_game_mode" => restart(&op).await?,
                _ => return Err(not_implemented(rpc)),
            }
            Ok(Value::Null)
        })
    }

    fn state(&self) -> Map<String, Value> {
        let shown = *self.shown.borrow();
        let state = json!({
            "screen_installed": shown.installed,
            "screen_conflict": shown.conflict,
            "screen_restart_needed": shown.restart_needed,
            "screen_native": shown.native,
            "screen_fix_enabled": self.enabled.get(),
            "edid_patched": shown.nits == edid::TARGET_NITS,
            "edid_game_nits": shown.nits,
        });
        state.as_object().cloned().unwrap_or_default()
    }

    fn look(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move { self.observe(&op).await })
    }

    fn unload(&self, _op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            if let Some(monitor) = self.monitor.take() {
                monitor.stop().await;
            }
            Ok(())
        })
    }

    /// The EDID stays: gamescope makes it anew in its next session.
    fn uninstall(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            self.remember(&op).await?;
            let ours = op
                .blocking(|op| Ok(Found::of(&user(op)?).owned() || script::old_one(&op.env.root)));
            match ours.await? {
                true => remove(&op).await,
                false => Ok(()),
            }
        })
    }
}

#[cfg(test)]
mod tests;
