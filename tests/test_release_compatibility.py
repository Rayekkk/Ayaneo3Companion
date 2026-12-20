# SPDX-License-Identifier: GPL-3.0-or-later
# Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
"""A new release stays installable by what users already run: the in-plugin updaters since 1.1.0 and the bootstrap.sh of
each version (they look for files by name; DeckyKit-RS's tools/compare/legacy-updaters.py runs the updaters of every tag on
the built ZIP, also before a release) and the offline installer."""
import json
import unittest
from pathlib import Path

import bootstrap_installer

ROOT = Path(__file__).resolve().parents[1]
# bootstrap_installer.REQUIRED of 1.5.0 (the same in 1.4.0) without dist/index.js, a superset of what the updaters of 1.1.0
# to 1.3.0 ask for: checked by name, not empty.
LEGACY_REQUIRED = (
    "main.py", "plugin.json", "package.json",
    "safe_settings.py", "quality_runtime.py", "lego_updater.py", "fan_backend.py", "fan_sleep.py", "fan_guardian.py",
    "fan_hwmon.py", "fan_policy.py", "active_app.py", "tdp_backend.py", "display_script_io.py", "module_runtime.py",
    "diagnostics.py", "system_process.py", "input_backend.py", "display_backend.py", "audio_backend.py",
    "controller_backend.py", "ec_backend.py", "companion_common.py",
    "dk_update.py", "dk_net.py", "dk_fs.py", "dk_process.py", "dk_rpc.py",
    "assets/ayaneo.ayaneo3.oled.lua", "assets/ayaneo3-companion.yaml",
)


class ReleaseCompatibilityTests(unittest.TestCase):
    def listed(self):
        return json.loads((ROOT / "package.json").read_text(encoding="utf-8"))["decky"]["files"]

    def test_files_older_updaters_require_by_name_ship_and_are_not_empty(self):
        listed = self.listed()
        for name in LEGACY_REQUIRED:
            with self.subTest(name=name):
                self.assertGreater((ROOT / name).stat().st_size, 0)
                self.assertTrue(name in listed or name.split("/")[0] in listed)

    def test_the_installer_asks_for_every_legacy_file_and_the_backend_and_only_for_files_that_ship(self):
        required = set(bootstrap_installer.REQUIRED)
        self.assertLessEqual(set(LEGACY_REQUIRED), required)
        self.assertIn("bin/backend-x86_64", required)
        listed = self.listed()
        for name in required:
            with self.subTest(name=name):
                self.assertTrue(name in listed or name.split("/")[0] in listed)
        for name in ("bootstrap.sh", "bootstrap_installer.py", "Install AYANEO 3 Companion.desktop"):
            self.assertIn(name, listed)

    def test_the_manifests_say_what_the_installer_checks(self):
        plugin = json.loads((ROOT / "plugin.json").read_text(encoding="utf-8"))
        package = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))
        self.assertEqual((plugin["name"], plugin["main"], plugin["bin"], plugin["flags"]),
                         ("AYANEO 3 Companion", "main.py", "dist/index.js", ["root"]))
        self.assertEqual((package["name"], package["decky"]["folder"]), ("ayaneo3companion", bootstrap_installer.ARCHIVE_ROOT))
        self.assertEqual(plugin["decky_reloaded"]["backend"], {"x86_64": "bin/backend-x86_64"})


if __name__ == "__main__":
    unittest.main()
