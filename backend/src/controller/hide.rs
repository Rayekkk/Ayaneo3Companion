// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Steam is to see the one gamepad InputPlumber makes, also while TM Guard leaves TM mode:
//!
//! - TM mode shows another gamepad (4001:0428), which InputPlumber does not know.
//! - The internal gamepad (045e:028e) comes back as a new node after a TM press. InputPlumber hides each node only once it
//!   is there, so Steam can open it first and keep a second controller.
//!
//! A udev rule closes both to everyone but root; InputPlumber runs as root. The internal gamepad is closed only while
//! InputPlumber runs, because without it Steam has only that one. The rule is in /run, so it ends with the console's
//! next start, and is there only while TM Guard is on: a TM mode chosen on purpose needs its gamepad.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use dk::Error;
use dk::fs::{Content, WriteOptions};
use dk::process::Options;

use super::session::Desk;
use crate::core::device::processes;
use crate::core::{Op, Root};

/// After the rules that give the desktop user access (60, 70), before the one that applies it (73).
pub const RULE: &str = "run/udev/rules.d/72-ayaneo3companion-tm.rules";
const HEAD: &str =
    "# AYANEO 3 Companion: Steam sees only InputPlumber's gamepad while TM Guard leaves TM mode.\n";
const CLOSED: &str = "TAG-=\"uaccess\", OWNER=\"root\", GROUP=\"root\", MODE=\"0000\"";
const TM_PAD: &str =
    "SUBSYSTEM==\"input|hidraw\", ATTRS{idVendor}==\"4001\", ATTRS{idProduct}==\"0428\", ";
/// On the internal port of the 8840U and of the HX 370: an Xbox controller plugged in stays Steam's.
const PATHS: &str = "pci-0000:c4:00.3-usb-0:2:1.0|pci-0000:c7:00.0-usb-0:2:1.0";

fn text(internal: bool) -> String {
    let mut text = format!("{HEAD}{TM_PAD}{CLOSED}\n");
    if internal {
        text += "SUBSYSTEM==\"input\", KERNEL==\"event*|js*\", ENV{ID_VENDOR_ID}==\"045e\", ENV{ID_MODEL_ID}==\"028e\", \
                 ENV{ID_PATH}==\"";
        text += &format!("{PATHS}\", {CLOSED}\n");
    }
    text
}

/// Where InputPlumber runs, found again only when it is gone.
#[derive(Default)]
pub struct Plumber(Option<PathBuf>);

/// The rule whose reload or trigger failed: `None` inside for its removal.
#[derive(Default)]
pub struct Pending(Option<Option<String>>);

#[cfg(test)]
type HideHook = Arc<dyn Fn(bool) + Send + Sync>;

/// One change of the TM Guard rule at a time.
#[derive(Default)]
pub struct Hide {
    one: Mutex<()>,
    closed: AtomicBool,
    #[cfg(test)]
    hook: Mutex<Option<HideHook>>,
}

impl Hide {
    fn enter(&self) -> MutexGuard<'_, ()> {
        self.one.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// No work writes the rule again; cleanup removes it.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }

    fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub fn hook(&self, hook: impl Fn(bool) + Send + Sync + 'static) {
        *self.hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(hook));
    }

    #[cfg(test)]
    fn run_hook(&self, cleanup: bool) {
        let hook = self.hook.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(hook) = hook {
            hook(cleanup);
        }
    }
}

impl Pending {
    fn is(&self, wanted: &Option<String>) -> bool {
        self.0.as_ref() == Some(wanted)
    }

    fn failed(&mut self, wanted: Option<String>) {
        self.0 = Some(wanted);
    }

    fn done(&mut self, wanted: &Option<String>) {
        if self.is(wanted) {
            self.0 = None;
        }
    }
}

impl Plumber {
    /// Whether it runs now (in a thread).
    pub fn running(&mut self, root: &Root) -> bool {
        let comm = |folder: &PathBuf| std::fs::read_to_string(folder.join("comm"));
        let is_it = |folder: &PathBuf| comm(folder).is_ok_and(|name| name.trim() == "inputplumber");
        if !self.0.as_ref().is_some_and(is_it) {
            self.0 = processes(root).find(is_it);
        }
        self.0.is_some()
    }
}

/// Have the rule that fits TM Guard and InputPlumber now. Only for comfort: a failure is logged and tried again on the
/// next call; a rule that is already in place is not loaded again.
pub async fn hide(op: &Op, desk: &Arc<Desk>) {
    if let Err(error) = change(op, desk.clone()).await {
        let event = op.event("tm_gamepad_rule_failed").warning();
        event.error(&error).log();
    }
}

async fn change(op: &Op, desk: Arc<Desk>) -> Result<(), Error> {
    let shared = desk.clone();
    let changed = op.blocking(move |op| {
        op.require("TM Guard")?;
        #[cfg(test)]
        shared.hide().run_hook(op.cleanup());
        let hide = shared.hide();
        let _one = hide.enter();
        if op.stopped() || (hide.closed() && !op.cleanup()) {
            return Ok((None, false));
        }
        let guard = !hide.closed() && shared.state().guard;
        let running = guard && shared.plumber().running(&op.env.root);
        let wanted = guard.then(|| text(running));
        let path = op.env.root.path(RULE);
        let there = std::fs::read_to_string(&path).ok();
        let retry = shared.pending().is(&wanted);
        if there == wanted && !retry {
            return Ok((wanted, false));
        }
        if there != wanted {
            match &wanted {
                Some(text) => {
                    let options = WriteOptions {
                        mode: Some(0o644),
                        no_links: Some(true),
                        ..WriteOptions::default()
                    };
                    dk::fs::write_atomic(&path, Content::Bytes(text.as_bytes()), &options)?;
                }
                None => std::fs::remove_file(&path)?,
            }
        }
        Ok((wanted, true))
    });
    let (wanted, apply) = changed.await?;
    if !apply {
        return Ok(());
    }
    let options = || Options {
        check: true,
        ..Options::default()
    };
    let limit = Duration::from_secs(2);
    let reload = ["/usr/bin/udevadm", "control", "--reload"];
    let applied = async {
        op.env.programs.run(&reload, limit, options()).await?;
        // reload alone leaves the nodes that are already there with their old mode; the rule covers both gamepads and
        // both subsystems
        let trigger = [
            "/usr/bin/udevadm",
            "trigger",
            "--action=change",
            "--subsystem-match=input",
            "--subsystem-match=hidraw",
        ];
        op.env.programs.run(&trigger, limit, options()).await?;
        Ok::<(), Error>(())
    }
    .await;
    match applied {
        Ok(()) => {
            desk.pending().done(&wanted);
            Ok(())
        }
        Err(error) => {
            desk.pending().failed(wanted);
            Err(error)
        }
    }
}
