# SPDX-License-Identifier: GPL-3.0-or-later
# Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
"""Builds the stand-in /sys trees and the cases of the comparison with 1.5.0 into tests/diff/fixture/ (not in git).

    python3.14 tests/diff/fixtures.py
    python3.14 <DeckyKit-RS>/tools/compare/diff.py tests/diff/fixture/<case>.json --python <1.5.0 folder> --rust <backend>

A tree is bound over /sys/class, /sys/kernel, /sys/module, /run and the CPUs (a console's identity, the fan's hwmon, the batteries, the
embedded controller's register file, the ec_sys switch). Everything a stand-in cannot give (hidraw, USB resets, gamescope,
RyzenAdj, /proc) is covered by tests/vectors.py and by the unit tests, not here.
"""

import json
from pathlib import Path

OUT = Path(__file__).resolve().parent / "fixture"
IGNORE = [r"drl-diff-\d+", r"\.corrupt-\d{8}T\d{6}Z-[0-9a-f]{6}", r"\.corrupt-\d+",
          r"\d{4}-\d\d-\d\dT[\d:.+Z-]+"]
MOUNTS = {"/sys/class": "class", "/sys/kernel": "kernel", "/sys/module": "module", "/run": "run",
          "/sys/devices/system/cpu": "cpu"}


def put(path: Path, text: str | bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(text if isinstance(text, bytes) else text.encode())


def tree(name: str, vendor="AYANEO", product="AYANEO 3", fan=True, ec=True, kernel_charge=False) -> None:
    root = OUT / name
    put(root / "class/dmi/id/sys_vendor", vendor + "\n")
    put(root / "class/dmi/id/product_name", product + "\n")
    if fan:
        hw = root / "class/hwmon/hwmon3"
        for leaf, value in dict(name="ayaneo_ec", pwm1_enable=2, pwm1=80, fan1_input=1200).items():
            put(hw / leaf, f"{value}\n")
    for index, (sensor, milli) in enumerate((("k10temp", 45000), ("amdgpu", 47000))):
        put(root / f"class/hwmon/hwmon{index}/name", sensor + "\n")
        put(root / f"class/hwmon/hwmon{index}/temp1_input", f"{milli}\n")
    for supply, fields in dict(ACAD=dict(type="Mains", online=1),
                               BAT0=dict(type="Battery", status="Discharging", capacity=64, power_now=9_500_000,
                                         **({"charge_behaviour": "[auto] inhibit-charge"} if kernel_charge else {}))).items():
        for leaf, value in fields.items():
            put(root / "class/power_supply" / supply / leaf, f"{value}\n")
    for cpu in range(2):
        policy = root / f"cpu/cpufreq/policy{cpu}"
        put(policy / "boost", "1\n")
        put(policy / "energy_performance_preference", "balance_performance\n")
        put(policy / "energy_performance_available_preferences",
            "default performance balance_performance balance_power power\n")
    for folder in ("kernel", "module", "run"):
        (root / folder).mkdir(parents=True, exist_ok=True)
    if ec:
        registers = bytearray(256)
        registers[0x1E], registers[0x2D], registers[0x2F] = 0xAA, 0xFF, 0x00
        put(root / "kernel/debug/ec/ec0/io", bytes(registers))
        put(root / "module/ec_sys/parameters/write_support", "Y\n")


def home(name: str, **files) -> str:
    """A user's home with these settings files; a value that is no text becomes JSON as 1.5.0 wrote it."""
    folder = OUT / name / "homebrew/settings/Ayaneo3Companion"
    for leaf, value in files.items():
        put(folder / f"{leaf}.json", value if isinstance(value, str) else json.dumps(value, indent=1) + "\n")
    return name


def case(name: str, tree_name: str, steps: list, programs: dict | None = None, settle: float = 25, of: str = "") -> None:
    """`settle`: 1.5.0 answers "still starting" for ~20 s without a network (RyzenAdj is fetched first)."""
    steps = ([{"sleep": settle}] if settle else []) + steps
    put(OUT / f"{name}.json", json.dumps({
        "name": "Ayaneo3Companion", "root": True, "ignore": IGNORE, "ignore_keys": ["checked_at", "age_seconds"],
        "mounts": {target: f"{tree_name}/{source}" for target, source in MOUNTS.items()},
        "programs": programs or {}, "steps": steps, **({"home": of} if of else {})}, indent=1) + "\n")


def main() -> None:
    tree("console")
    tree("other-console", product="AYANEO 2S")
    tree("kernel-charge", kernel_charge=True)
    tree("no-fan-no-ec", fan=False, ec=False)
    read_only = [{"call": "get_version"}, {"call": "get_state"}, {"call": "get_battery_status"}, {"call": "fan_get_state"},
                 {"call": "get_caps"}, {"call": "get_power_source"}]
    refusals = [{"call": "set_charge_bypass", "args": [True]}, {"call": "fan_set_enabled", "args": [True]},
                {"call": "set_tm_guard", "args": [False]}, {"call": "set_button_fix", "args": [True]},
                {"call": "set_screen_fix", "args": [True]}, {"call": "set_audio_fix", "args": [True]},
                {"call": "eject_modules", "args": ["left"]}, {"call": "reset_modules"}]
    bad_calls = [{"call": "set_epp"}, {"call": "set_charge_bypass", "args": [1]}, {"call": "set_charge_bypass", "args": ["yes"]},
                 {"call": "get_version", "args": [1]}, {"call": "eject_modules", "args": ["sideways"]},
                 {"call": "set_controller", "args": ["x"]}, {"call": "set_vibration_gain", "args": ["loud"]},
                 {"call": "fan_save_curve", "args": ["global", [[0, 1]], 0]}, {"call": "perform_update", "args": [""]}]
    case("unsupported-console", "other-console", read_only + refusals)
    case("bad-calls", "console", bad_calls)
    case("charge-bypass-ec", "console", read_only + [
        {"call": "set_charge_bypass", "args": [True]}, {"call": "get_state"}, {"call": "set_charge_bypass", "args": [False]},
        {"call": "get_state"}], {"modprobe": {}})
    case("charge-bypass-kernel", "kernel-charge", [
        {"call": "set_charge_bypass", "args": [True]}, {"call": "get_state"}, {"call": "set_charge_bypass", "args": [False]}])
    case("no-ec-no-fan", "no-fan-no-ec", read_only + [{"call": "set_charge_bypass", "args": [True]},
                                                      {"call": "fan_set_enabled", "args": [True]}], {"modprobe": {"code": 1}})
    curve = [[0, 31], [35, 31], [45, 38], [55, 50], [65, 63], [75, 77], [85, 92], [100, 100]]
    case("fan-curve-saves", "console", [
        {"call": "fan_get_state"}, {"call": "fan_save_curve", "args": ["global", curve, 0]},
        {"call": "fan_save_curve", "args": ["global", curve, 0]},  # the revision moved on: refused
        {"call": "fan_save_curve", "args": ["global", [[0, 5]] * 8, 1]}, {"call": "fan_save_curve", "args": ["nope", curve, 1]},
        {"call": "fan_save_curve", "args": ["silent", curve, 1]}, {"call": "fan_save_assignment_mode", "args": [True, 2]},
        {"call": "fan_save_assignment_mode", "args": ["yes", 3]}, {"call": "fan_get_state"}])
    # No case enables the fan: it needs logind's sleep inhibitor and the watchdog processes, which a stand-in /sys cannot give
    # (1.5.0 answers "Fan watchdog exited before it was ready" or "suspend protection is unavailable", varying from run to run).
    tdp_reads = [{"call": "is_ready"}, {"call": "get_settings"}, {"call": "get_caps"}, {"call": "get_game_profile", "args": ["250900"]},
                 {"call": "get_cpu_power_controls"}, {"call": "get_cpu_power_controls", "args": ["250900", True]}]
    # without RyzenAdj every limit is refused, so these are the CPU controls, the profiles and the refusals; `stored` edits a
    # game that does not run
    case("tdp-without-the-helper", "console", tdp_reads + [
        {"call": "apply_tdp", "args": [15000, 25000, 30000]}, {"call": "apply_tdp", "args": [99, "x", None]},
        {"call": "set_epp", "args": ["power"]}, {"call": "set_epp", "args": ["nonsense"]}, {"call": "set_cpu_boost", "args": [False]},
        {"call": "set_cpu_boost", "args": ["no"]}, {"call": "set_active_app", "args": ["250900"]},
        {"call": "set_epp", "args": ["performance", "250900", False, "250900"]}, {"call": "set_game_profile_active", "args": ["250900", True]},
        {"call": "set_game_profile_active", "args": ["a b", True]}, {"call": "delete_game_profile", "args": ["250900"]},
        {"call": "set_advanced_tdp_control", "args": [True]}, {"call": "set_plugin_enabled", "args": [False]},
        {"call": "set_plugin_enabled", "args": [1]}, {"call": "reapply"}] + tdp_reads,
        # PowerStation, the other writer of these controls, does not run
        {"busctl": {"code": 1}, "systemctl": {"stdout": "inactive\n"}})
    look = {"vibration": "low", "ff_gain": 40, "rgb_mode": "pulse", "color": "ff8800", "brightness": 50}
    curve2 = [[0, 0], [35, 0], [45, 31], [55, 38], [65, 50], [75, 69], [85, 88], [100, 100]]
    profile = {"spl": 10000, "sppt": 15000, "fppt": 20000, "preset": "silent", "epp": "power", "ac_separate": True,
               "ac_spl": 30000, "ac_sppt": 43000, "ac_fppt": 45000, "ac_preset": "performance"}
    everything = read_only[1:2] + [{"call": "fan_get_state"}] + tdp_reads
    case("update-from-1-5", "console", everything, of=home(
        "home-1-5",
        settings={"controller": look, "controller_baseline": {**look, "color": "00ff00"}, "charge_bypass": True,
                  "audio_fix_enabled": False, "audio_calibration_last": "2026-11-02 10:00:00 \u00b7 L 11956 \u00b7 R 11477",
                  "tm_guard_enabled": False, "button_fix_enabled": False, "screen_fix_enabled": False},
        tdp_settings={"settings": {"spl": 12000, "sppt": 20000, "fppt": 25000, "enabled": True, "cpu_boost_enabled": False,
                                   "epp": "balance_power", "active_preset": "custom"},
                      "game_profiles": {"250900": profile}, "cpu_power_baseline": {"cpu_boost_enabled": True, "epp": None}},
        fan_settings={"state": {"schema": 1, "enabled": False, "assign_tdp_presets": True, "revision": 7,
                                "global_curve": curve2, "presets": {"performance": curve}}}))
    case("update-from-1-2", "console", everything, of=home(
        "home-1-2",
        settings={"controller": look, "tdp": {"spl": 12, "sppt": 20, "fppt": 25}, "tdp_preset": "Custom", "cpu_boost": False,
                  "game_profiles": {"250900": {"spl": 30, "sppt": 43, "fppt": 50, "preset": "Performance"},
                                    "a b": {"spl": 5, "sppt": 5, "fppt": 5}, "400": {"spl": 8, "sppt": 60, "fppt": 70}}}))
    case("damaged-settings", "console", everything + [{"call": "set_tm_guard", "args": [False]}], of=home(
        "home-damaged", settings="{\"charge_bypass\": tr", tdp_settings="", fan_settings="[]"))
    case("while-starting", "console", [{"call": "get_state"}, {"call": "set_charge_bypass", "args": [True]}], settle=0)
    case("unload-and-uninstall", "console", read_only + [{"lifecycle": "unload"}, {"lifecycle": "uninstall"}])


main()
