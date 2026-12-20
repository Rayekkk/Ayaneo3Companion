// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Which console this is. The plugin works on the AYANEO 3 only (DMI `AYANEO` / `AYANEO 3`, without regard to case);
//! another AYANEO, even a similar one, is refused. Every write to hardware asks [`require`] first.

use dk::Error;

use super::{Op, Root};

/// What the DMI names the machine; empty when it cannot be read.
pub fn model(root: &Root) -> String {
    root.text("sys/class/dmi/id/product_name")
        .unwrap_or_default()
}

/// Whether this is an AYANEO 3.
pub fn supported(root: &Root) -> bool {
    let vendor = root.text("sys/class/dmi/id/sys_vendor").unwrap_or_default();
    vendor.eq_ignore_ascii_case("AYANEO") && model(root).eq_ignore_ascii_case("AYANEO 3")
}

/// `Ok` on an AYANEO 3; otherwise a refusal naming the action.
pub fn require(root: &Root, action: &str) -> Result<(), Error> {
    match supported(root) {
        true => Ok(()),
        false => Err(Error::refusal(format!(
            "{action} is restricted to AYANEO 3"
        ))),
    }
}

impl Op {
    /// [`require`] for this work.
    pub fn require(&self, action: &str) -> Result<(), Error> {
        require(&self.env.root, action)
    }
}

/// `/proc/<pid>` of every process.
pub fn processes(root: &Root) -> impl Iterator<Item = std::path::PathBuf> {
    let entries = std::fs::read_dir(root.path("proc"));
    let number = |name: &str| !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit());
    entries
        .into_iter()
        .flatten()
        .flatten()
        .filter(move |entry| entry.file_name().to_str().is_some_and(number))
        .map(|entry| entry.path())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::Scratch;

    #[test]
    fn only_the_ayaneo_3_is_supported_whatever_the_case() {
        for (vendor, product, expected) in [
            ("AYANEO", "AYANEO 3", true),
            ("ayaneo", "Ayaneo 3", true),
            ("AYANEO", "AYANEO 2S", false),
            ("AYANEO", "AYANEO 3 PRO", false),
            ("AYANEO", "", false),
            ("LENOVO", "AYANEO 3", false),
        ] {
            let root = Scratch::of(vendor, product);
            assert_eq!(supported(&root.root()), expected, "{vendor} {product}");
        }
    }

    #[test]
    fn a_missing_identity_is_refused_and_the_text_names_the_action() {
        let root = Scratch::new();
        assert!(!supported(&root.root()));
        let error = require(&root.root(), "charge bypass").unwrap_err();
        assert!(error.is_refusal());
        assert_eq!(error.message(), "charge bypass is restricted to AYANEO 3");
        assert!(require(&Scratch::ayaneo3().root(), "charge bypass").is_ok());
    }
}
