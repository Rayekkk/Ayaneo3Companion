# SPDX-License-Identifier: GPL-3.0-or-later
# Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
"""Answers of the plain functions of AYANEO 3 Companion 1.5.0 (Python), written as JSON for the Rust tests.

    git archive 1.5.0 | tar -x -C /tmp/companion-1.5.0
    python3.14 tests/vectors.py /tmp/companion-1.5.0 [backend/src/testdata/vectors.json]

Every entry is {"in": [...], "out": value} or {"in": [...], "error": "Type: text"}; bytes are lower-case hex. The
Rust code is compared with these, byte for byte: the controller's frames and button table, the fan curve rules and
the percent/PWM arithmetic, the power limits' clamping, the EDID's HDR peak. Nothing here talks to hardware.
"""

import json
import sys
import types
from pathlib import Path

APP_IDS = (None, "", "0", "250900", 250900, 0, -1, 1.5, True, False, "a b", "a/b", "a" * 64, "a" * 65, "x_1.2-3", "\n", "\u00f3", [], {},
           9999999999, "gamescope")
SAFE_TEXTS = [(text, limit) for text in (
    "plain text", "see https://example.com/a?b=c now", "Bearer abc.def", "token=secret value\nnext line", "app_id: 250900",
    "/home/deck/.config/x and /root/y", "C:\\Users\\me\\x", "at 192.168.1.20:80", "id 12345678-1234-1234-1234-123456789abc.",
    "tab\tand\x07bell", "\u0105\u0119 za\u017c\u00f3\u0142\u0107", "x" * 5000, "SERIAL = 0123", "") for limit in (256, 10)]


def load(folder: Path):
    decky = types.ModuleType("decky")
    for name, value in dict(DECKY_PLUGIN_DIR=str(folder), DECKY_USER_HOME="/tmp", DECKY_USER="", HOME="/tmp",
                            DECKY_PLUGIN_SETTINGS_DIR="/tmp/vectors-settings", DECKY_PLUGIN_RUNTIME_DIR="/tmp/vectors-run",
                            DECKY_PLUGIN_LOG_DIR="/tmp/vectors-log", DECKY_PLUGIN_NAME="Ayaneo3Companion",
                            DECKY_VERSION="v3.3.1").items():
        setattr(decky, name, value)
    import logging
    decky.logger = logging.getLogger("vectors")
    sys.modules["decky"] = sys.modules["decky_plugin"] = decky
    sys.path.insert(0, str(folder))
    import active_app, controller_backend, diagnostics, display_backend, ec_backend, fan_hwmon, fan_policy, tdp_backend  # noqa: E401
    return active_app, diagnostics, controller_backend, ec_backend, fan_hwmon, fan_policy, tdp_backend, display_backend


def plain(value):
    if isinstance(value, (bytes, bytearray)):
        return bytes(value).hex()
    if isinstance(value, dict):
        return {str(k): plain(v) for k, v in value.items()}
    if isinstance(value, (list, tuple, set, frozenset)):
        return [plain(v) for v in (sorted(value) if isinstance(value, (set, frozenset)) else value)]
    return value


def entry(function, *args):
    try:
        return {"in": plain(list(args)), "out": plain(function(*args))}
    except Exception as error:  # the error text is part of what the panel may show
        return {"in": plain(list(args)), "error": f"{type(error).__name__}: {error}"}


def checked(block):
    """An EDID block with its checksum."""
    block = bytes(block).ljust(127, b"\0")
    return block + bytes([-sum(block) & 0xFF])


def edids():
    """EDIDs as panels and adapters have them, then ones that are malformed."""
    def base(extensions, maker=b"\x07\x21\x13\x01"):
        rest = bytes.fromhex("000000000c240104b50b1378020cf5a6524ea02410505400000001010101010101010101010101010101")
        timing = bytes.fromhex("f9740038408050b02c50e202664400000018")
        name = b"\0\0\0\xfc\0AYAOLED_FHD\n "
        head = b"\x00\xff\xff\xff\xff\xff\xff\x00" + maker + rest + timing + name
        return checked(head.ljust(126, b"\0") + bytes([extensions]))

    def cta(*blocks, start=None, tail=b""):
        data = b"".join(blocks)
        return checked(bytes([2, 3, 4 + len(data) if start is None else start, 0]) + data + tail)

    video, audio = bytes([0x42, 0x10, 0x3F]), bytes([0x23, 0x09, 0x07, 0x07])
    colour = bytes([0xE3, 5, 0x80, 0])

    def hdr(peak, size=6):
        return bytes([0xE0 | size]) + bytes([6, 5, 1, peak, 96, 7])[:size]

    displayid = checked(bytes.fromhex("701320000022") + bytes(40))
    timing = bytes.fromhex("f9740038408050b02c50e202664400000018")
    return [
        base(1) + cta(colour, hdr(138)),
        base(1) + cta(video, audio, colour, hdr(158), tail=timing),
        base(1) + cta(colour, hdr(128)),
        base(1) + cta(hdr(0)),
        base(1) + cta(hdr(255, 4)),
        base(2) + displayid + cta(colour, hdr(138)),
        base(2) + cta(video) + cta(hdr(138)),
        base(1) + cta(colour, hdr(138), start=0),
        base(1) + cta(colour, hdr(138), start=127),
        # no peak that can be changed
        base(1, b"\x10\xac\x13\x01") + cta(colour, hdr(138)),
        base(1, b"\x07\x21\x14\x01") + cta(colour, hdr(138)),
        base(1) + cta(colour, hdr(138, 3)),
        base(1) + cta(video, audio),
        base(1) + displayid,
        base(1) + cta(colour, hdr(138), start=3),
        base(1) + cta(colour, hdr(138), start=128),
        base(1) + cta(colour, hdr(138), start=10),
        base(1) + cta(hdr(138), start=4),
        base(0), base(1) + cta(hdr(138))[:-1], base(1) + cta(hdr(138)) + b"\0", bytes(256), b"",
    ]


def main(folder: Path, target: Path):
    app, diag, cb, ec, hw, fp, tdp, display = load(folder)
    configs = [None, {}, "x", {"vibration": "off"},
               {"vibration": "low", "rgb_mode": "pulse", "color": "ff8800", "brightness": 50, "ff_gain": 40},
               {"vibration": "medium", "rgb_mode": "rainbow", "color": "00ff00", "brightness": 100},
               {"vibration": "high", "rgb_mode": "off", "color": "ABCDEF", "brightness": 0, "ff_gain": 150},
               {"vibration": "loud", "rgb_mode": "solid", "color": "zzzzzz", "brightness": "7"},
               {"rgb_mode": "solid", "color": "6600ff", "brightness": 100, "ff_gain": 100}]
    responses = [bytes(65), bytes([0] * 18 + [2] + [0] * 46), bytes([0] * 18 + [1] + [0] * 46),
                 bytes([0] * 18 + [3] + [0] * 46), bytes(10), bytes([0] * 17 + [2] + [0] * 47)]
    curves = [fp.DEFAULT_CURVE, fp.TEMPLATES["silent"], [[0, 0], [100, 100]], [[0, 5], [100, 100]], [[0, 31]],
              [[0, 31], [50, 31], [40, 50], [100, 100]], [[0, 31], [100, 39]], "x", [[0, 31], [100, 100.5]],
              [[0, 31], [35, 0], [100, 100]]]
    vectors = {
        "source": "AYANEO 3 Companion 1.5.0",
        "active_app": {"app_ids": [{"value": v, "id": app.normalise_app_id(v), "or_none": app.normalise_app_id(v, allow_empty=True)}
                                   for v in APP_IDS]},
        "diagnostics": {"safe_texts": [{"text": t, "limit": n, "safe": diag.safe_text(t, n)} for t, n in SAFE_TEXTS]},
        "controller": {
            "normalize_controller": [entry(cb.normalize_controller, c) for c in configs],
            "controller_command": [entry(cb.controller_command, c, e, r) for c in configs
                                   for e in (None, "left", "right", "both", "up") for r in (False, True)],
            "button_table_commands": entry(cb.button_table_commands),
            "rear_button_command": [entry(cb.rear_button_command, s, u) for s in (0x12, 0x13, 0x00, 0x20)
                                    for u in (None, 0x0F, 0x15, 0xFF)],
            "controller_requires_custom": [entry(cb.controller_requires_custom, r) for r in responses],
            "decode_module_layout": [entry(cb.decode_module_layout, r) for r in responses],
            "aya_check_custom_save": {"check": cb.AYA_CHECK.hex(), "custom": cb.AYA_CUSTOM.hex(), "save": cb.AYA_SAVE.hex()},
        },
        "display": {
            "patch_ayaneo_edid": [entry(display.patch_ayaneo_edid, data) for data in edids()],
            "nits": [entry(lambda data: round(display.published_edid_nits(data) or 0), data)
                     for edid in edids() for data in (edid, display.patch_ayaneo_edid(edid)) if data is not None],
            "script": {"text": display.LUA_SOURCE.read_bytes().hex(), "name": display.SCRIPT_NAME,
                       "older": sorted(display.LEGACY_DISPLAY_SCRIPT_SHA256)},
        },
        "ec": {"registers": {k: getattr(ec, k) for k in dir(ec) if k.startswith("EC_") and isinstance(getattr(ec, k), int)}},
        "fan": {
            "valid_pct": [entry(fp.valid_pct, p) for p in (0, 5, 9, 10, 11, 15, 55, 100, 101, -1, True, 10.0, "10")],
            "expected_rpm": [entry(fp.expected_rpm, p) for p in (0, 10, 40, 55, 100)],
            "stop_timed_out": [entry(fp.stop_timed_out, r, e) for r in (0, 1, 700) for e in (0, 20, 20.1, 60)],
            "validate_curve": [entry(fp.validate_curve, c) for c in curves],
            "target_for": [entry(fp.target_for, fp.DEFAULT_CURVE, t) for t in (-5, 0, 20, 35, 36, 44.9, 45, 62.5, 99, 100, 120)]
                          + [entry(fp.target_for, fp.TEMPLATES["silent"], t) for t in (0, 35, 40, 50, 100)],
            "pwm_for": [entry(hw.pwm_for, p) for p in range(0, 101)],
            "pct_for": [entry(hw.pct_for, p) for p in range(0, 256)],
            "same_target": [entry(hw.same_target, o, x) for o in (None, 0, 10, 12, 13, "mode 0") for x in (None, 0, 10, 11)],
        },
        "tdp": {
            "constants": {"hard_min_mw": tdp.HARD_MIN_MW, "ceilings_mw": list(tdp.CEILINGS_MW),
                          "battery_ceilings_mw": list(tdp.BATTERY_CEILINGS_MW), "presets": plain(tdp.PRESETS)},
            "clamp_triplet": [entry(tdp._clamp_triplet, *t) for t in (
                (15000, 25000, 30000), (0, 0, 0), (50000, 50000, 50000), (30000, 20000, 10000), (5000, 5000, 5000),
                (10000, 50000, 44000), ("12000", "x", 1), (None, None, None), (31000, 43001, 45001), (-1, -1, -1))]
                + [entry(tdp._clamp_triplet, *t, list(tdp.BATTERY_CEILINGS_MW)) for t in (
                    (30000, 43000, 45000), (15000, 25000, 30000), (5000, 40000, 40000))],
            "parse_boost_token": [entry(tdp._parse_boost_token, v) for v in ("1", "0", "enabled", "disabled", "", "yes")],
        },
    }
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(json.dumps(vectors, indent=1, sort_keys=True, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"{target}: {len(json.dumps(vectors))} bytes")


if __name__ == "__main__":
    if len(sys.argv) not in (2, 3):
        sys.exit(__doc__)
    main(Path(sys.argv[1]).resolve(), Path(sys.argv[2] if len(sys.argv) == 3 else "backend/src/testdata/vectors.json"))
