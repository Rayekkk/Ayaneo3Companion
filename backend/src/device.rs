// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Which console this is. The plugin works on the AYANEO 3 only (DMI `AYANEO` / `AYANEO 3`, compared without regard to
//! case); every write to hardware asks `require` first. Another AYANEO, even a similar one, is refused.
//! Port of `companion_common.supported_device` / `require_supported_device` of 1.5.0.

use std::path::{Path, PathBuf};

use dk::Error;

/// Where the firmware's identity is.
pub const DMI: &str = "/sys/class/dmi/id";

/// A console's identity, read from a DMI folder (a test points it at a folder of its own).
#[derive(Clone, Debug)]
pub struct Device {
    folder: PathBuf,
}

impl Device {
    /// The identity in `folder`.
    pub fn at(folder: impl Into<PathBuf>) -> Self {
        Self {
            folder: folder.into(),
        }
    }

    /// This machine's.
    pub fn this() -> Self {
        Self::at(DMI)
    }

    fn field(&self, name: &str) -> String {
        std::fs::read_to_string(self.folder.join(name))
            .map(|t| t.trim().to_owned())
            .unwrap_or_default()
    }

    /// Whether this is an AYANEO 3.
    pub fn supported(&self) -> bool {
        self.field("sys_vendor").eq_ignore_ascii_case("AYANEO")
            && self.field("product_name").eq_ignore_ascii_case("AYANEO 3")
    }

    /// `Ok` on an AYANEO 3; otherwise a refusal naming the action.
    pub fn require(&self, action: &str) -> Result<(), Error> {
        if self.supported() {
            Ok(())
        } else {
            Err(Error::refusal(format!(
                "{action} is restricted to AYANEO 3"
            )))
        }
    }

    /// The folder it reads.
    pub fn folder(&self) -> &Path {
        &self.folder
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn console(name: &str, vendor: &str, product: &str) -> Device {
        let folder = std::env::temp_dir().join(format!("device-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("sys_vendor"), format!("{vendor}\n")).unwrap();
        std::fs::write(folder.join("product_name"), format!("{product}\n")).unwrap();
        Device::at(folder)
    }

    #[test]
    fn only_the_ayaneo_3_is_supported_whatever_the_case() {
        assert!(console("a", "AYANEO", "AYANEO 3").supported());
        assert!(console("b", "ayaneo", "Ayaneo 3").supported());
        assert!(!console("c", "AYANEO", "AYANEO 2S").supported());
        assert!(!console("d", "AYANEO", "AYANEO 3 PRO").supported());
        assert!(!console("e", "LENOVO", "AYANEO 3").supported());
    }

    #[test]
    fn a_missing_identity_is_not_supported_and_the_refusal_names_the_action() {
        let device = Device::at(std::env::temp_dir().join("device-nothing-here"));
        assert!(!device.supported());
        let error = device.require("embedded-controller writes").unwrap_err();
        assert!(
            format!("{error:?}").contains("embedded-controller writes is restricted to AYANEO 3")
        );
    }
}
