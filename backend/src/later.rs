// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The place of a module that is not written yet: it starts, holds nothing and refuses its calls.

use dk::Value;

use crate::core::{Fut, Module, Op, not_implemented};

/// A module to come.
pub struct Later;

impl Module for Later {
    fn start(&self, _op: Op) -> Fut<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn call(&self, _op: Op, rpc: &'static str, _args: Vec<Value>) -> Fut<'_, Value> {
        Box::pin(async move { Err(not_implemented(rpc)) })
    }
    fn unload(&self, _op: Op) -> Fut<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn uninstall(&self, _op: Op) -> Fut<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}
