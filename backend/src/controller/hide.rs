// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! TM mode shows another gamepad for the seconds TM Guard needs to leave it. InputPlumber does not know it, so Steam would
//! take it for a second controller in the middle of a game. A udev rule closes its nodes to everyone but root.
//!
//! The rule is in /run: it ends with the console's next start, whatever happens to the plugin. It is there only while TM
//! Guard is on, because a TM mode chosen on purpose needs this gamepad.

use std::time::Duration;

use dk::Error;
use dk::fs::{Content, WriteOptions};
use dk::process::Options;

use crate::core::Op;

/// After the rules that give the desktop user access (60, 70), before the one that applies it (73).
pub const RULE: &str = "run/udev/rules.d/72-ayaneo3companion-tm.rules";
const TEXT: &str = "# AYANEO 3 Companion: the gamepad of TM mode stays hidden while TM Guard leaves that mode.\n\
    SUBSYSTEM==\"input|hidraw\", ATTRS{idVendor}==\"4001\", ATTRS{idProduct}==\"0428\", TAG-=\"uaccess\", \
    OWNER=\"root\", GROUP=\"root\", MODE=\"0000\"\n";

/// Hide that gamepad from now on, or no longer. Only for comfort: a failure is logged and stops nothing.
pub async fn hide_tm_pad(op: &Op, hide: bool) {
    if let Err(error) = change(op, hide).await {
        let event = op.event("tm_gamepad_rule_failed").warning();
        event.error(&error).log();
    }
}

async fn change(op: &Op, hide: bool) -> Result<(), Error> {
    let changed = op.blocking(move |op| {
        op.require("TM Guard")?;
        let path = op.env.root.path(RULE);
        let there = std::fs::read(&path).ok();
        if there.as_deref() == hide.then_some(TEXT.as_bytes()) {
            return Ok(false);
        }
        match hide {
            true => {
                let options = WriteOptions {
                    mode: Some(0o644),
                    no_links: Some(true),
                    ..WriteOptions::default()
                };
                dk::fs::write_atomic(&path, Content::Bytes(TEXT.as_bytes()), &options)?;
            }
            false => std::fs::remove_file(&path)?,
        }
        Ok(true)
    });
    if changed.await? {
        let argv = ["/usr/bin/udevadm", "control", "--reload"];
        let options = Options {
            check: true,
            ..Options::default()
        };
        let limit = Duration::from_secs(2);
        op.env.programs.run(&argv, limit, options).await?;
    }
    Ok(())
}
