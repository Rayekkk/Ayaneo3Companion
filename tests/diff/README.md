# Backend comparison with AYANEO 3 Companion 1.5.0

The Python backend of 1.5.0 is the reference. Two tools compare it with the Rust backend:

- `tests/vectors.py` asks the plain functions of 1.5.0 (controller frames and button table, fan curve rules and
  percent/PWM arithmetic, power limit clamping, EC register constants, the EDID peak) and writes `backend/src/testdata/vectors.json`
  for the Rust tests:

  ```sh
  git archive 1.5.0 | tar -x -C /tmp/companion-1.5.0
  python3.14 tests/vectors.py /tmp/companion-1.5.0
  ```

- `tests/diff/fixtures.py` builds stand-in `/sys` trees (identity, fan hwmon, batteries, EC register file) and the cases
  `tests/diff/fixture/*.json` for DeckyKit-RS's `tools/compare/diff.py` (WSL, Python 3.14):

  ```sh
  python3.14 tests/diff/fixtures.py
  python3.14 tests/diff/python_twice.py tests/diff/fixture/<case>.json /tmp/companion-1.5.0 <DeckyKit-RS>   # the case is deterministic
  python3.14 <DeckyKit-RS>/tools/compare/diff.py tests/diff/fixture/<case>.json --python /tmp/companion-1.5.0 --rust backend/target/x86_64-unknown-linux-musl/release/backend
  ```

Each case has a sandbox below the temporary folder: with another `TMPDIR` for each they can run side by side.

What the cases cannot cover (no stand-in for hidraw, USB resets, gamescope, RyzenAdj, `/proc`, logind's sleep inhibitor and so
the fan's watchdog, which is why no case turns Fan Control on) is covered by the vectors
and by unit tests with the hardware behind a small trait.

## Errors of 1.5.0 that are fixed

Each with the test that fails on its behaviour, or the case that shows it.

| What 1.5.0 did | Now | Test or case |
|---|---|---|
| A settings file damaged beyond its copy closed every control, also TDP and the fan, until it was deleted by hand. | Only the parts that use it wait, and the panel offers to reset it. | `lost_settings_stop_their_modules_only_until_they_are_reset`, case `damaged-settings` |
| Every change was refused until TDP and the fan had started, one after the other. | All parts start at once. | `a_slow_start_holds_back_only_its_module`, case `while-starting` |
| Every uninstall, so every update, rewrote LC1 and RC1 in the controller's memory. | Only where this plugin had set them. | `an_uninstall_clears_lc1_and_rc1_only_where_*` |
| An unload after an eject left the controller without power although both modules were in. | It gets its power back unless a module is out. | `an_unload_after_an_eject_*` |
| When the user had never chosen any lighting, an eject, a reset or the key binding wrote the nearest one the panel knows, and the plugin's own before the controller was read. | They carry what the controller reports; without that they are refused. | `without_a_choice_an_eject_*`, `a_controller_that_does_not_say_*` |
| LC1 and RC1 stayed silent after a restart that came before the button table TM mode had wiped was written, and after a TM mode left by hand. | The table is written as soon as it can be. | `a_button_table_that_tm_mode_wiped_is_written_after_a_restart`, `the_button_table_is_written_after_the_user_left_tm_mode_by_hand` |
| Bypass charging could not be turned off while its choice could not be saved, as on a full disk. | Charging is on again and stays on, the error says that this is not saved, and it is saved as soon as the disk takes it. | `it_is_turned_off_also_while_the_disk_is_full` |
| What the controller had was saved only after the first change, so a plugin killed in between took its own look for it. | It is saved before the change, and taken out again with a change that is refused. | `what_the_controller_had_is_saved_before_the_first_change_reaches_it`, `a_first_change_that_was_taken_back_*` |
| An uninstall left the battery without charging when the EC driver was not loaded yet. | The driver is loaded first. | `an_uninstall_ends_a_bypass_also_before_the_driver_is_loaded` |
| The read of the power limits was kept for 15 s in a loop of 5 s, so a limit the firmware cut after a charger change could stay. | Each look reads anew; a wake gets the same four looks. | `each_pass_sees_the_drift_*`, `a_charger_change_and_a_wake_*` |
| A refusal before any write said that a rollback had failed. | It says only the reason. | `a_refusal_before_any_write_is_told_alone`, case `tdp-without-the-helper` |
| A running game's profile could not be turned on or off, or deleted, while nothing set the limits, so its CPU Boost and EPP could not be changed. | It is turned on and off, or deleted, for its CPU settings; the limits follow once something sets them. | `a_profile_is_turned_on_and_off_where_nothing_sets_limits`, `a_profile_is_deleted_where_nothing_sets_limits`, `tests/tdp.test.cjs` |
| The fan's backup was a fork of its guardian. | It is a program of its own. | `the_backup_is_a_program_of_its_own` |
| A release of a fan left in manual mode that failed half-way was not finished. | It is. | `a_release_at_the_start_that_fails_is_finished` |
| Any program with the name of a fan controller in its arguments blocked Fan Control. | What runs counts, not what is mentioned. | `a_fan_controller_is_known_by_what_runs_*` |
| Sound that began after one look at the start was cut by the speaker tuning. | It is looked for before each step that would cut it. | `a_game_that_starts_while_the_monitor_works_keeps_its_sound` |
| A change of the tuning or a calibration stopped PipeWire while a game played, which could crash the Steam client. | It is refused, unless the speakers may be without protection. | `a_change_of_the_tuning_is_refused_while_something_plays`, `a_calibration_is_refused_while_something_plays` |
| What failed after a calibration was saved was told as a failed calibration. | It is a warning. | `what_fails_after_the_calibration_was_saved_is_only_a_warning` |
| Speakers could stay with the calibration firmware, which does not protect them. | The normal one is loaded again until it is there. | `the_protecting_firmware_is_loaded_again_until_it_is_there` |
| Every update with the OLED fix on asked for a restart of Gaming Mode, also when gamescope had loaded the same definition. | Which run loaded it is kept in `/run/ayaneo3companion-display`. | `an_update_asks_for_a_restart_only_with_another_definition` |
| A session that began with a failed temperature reading left the duty of a killed one in place. | It releases first; without a temperature also when Fan Control is off and at an uninstall. | `a_failed_first_reading_never_leaves_an_old_duty`, `an_old_duty_is_released_without_a_temperature` |
| Fan Control turned off before the first session after a crash, or a change that failed then, left the duty of the killed session. | It is released, with five more tries if that fails. | `what_two_killed_processes_left_is_never_forgotten`, `an_old_duty_goes_also_when_the_fan_is_turned_off_right_after_the_start` |
| A guardian killed before it was ready turned Fan Control off when its connection was seen to end before its process. | It is started again, like one whose process was seen to end first. | `a_connection_lost_before_the_guardian_is_ready_is_a_retry` |
| An uninstall left the chosen FF Gain when the controller did not answer. | The original one is written on its own. | `an_uninstall_gives_the_gain_back_whatever_the_controller_says` |
| An EDID that could not be opened was not tried again until it changed. | It is, and the log says why. | `an_edid_that_could_not_be_read_is_tried_again` |
| Every failed fan reading was shown as another app that controls the fan. | A fan program that was found is (state `foreign_owner`), and a manual speed as before; a failed reading is not. | `the_fan_of_another_program_is_left_alone`, `tests/fan.test.cjs` |
| On a warm console, whose kernel does not tell `pwm1` while the firmware drives the fan, the fan had no reading and Fan Control could not be turned on. | The duty counts only while the firmware does not drive the fan. | `a_fan_is_shown_taken_and_given_back_without_the_firmwares_duty` |
| A curve that was saved although the fan refused it, a change of another curve or a fault during the full-screen editor left unsaved curves that could not be saved any more. | Only a change of the same curve elsewhere refuses the save. | `tests/fan.test.cjs` |
| The panel reported no further game after a report without an answer. | It gives up after 20 s. | `tests/tdp.test.cjs` |
| The restart of Gaming Mode and the change of the EDID did not ask for the console. | They do. | `another_console_or_no_user_gets_nothing` |

## Behaviour that is changed on purpose

| What 1.5.0 does | Now | Test |
|---|---|---|
| TDP control is on after the installation and sets Balanced at once. | It is off until it is turned on; where 1.5.0 saved limits or a game's profile, or 1.2.x any setting, it stays on. | `tdp_starts_off_only_where_nothing_was_saved`, `what_1_2_saved_is_taken_over_once` |
| A preset replaced the Custom limits for good. | They stay saved next to the preset and are where Custom starts. | `own_limits_outlive_a_preset` |
| On battery the panel named the chosen boosts as what runs. | `running` and the page have the 35/40 W written then; `get_caps` tells them as `battery_max`. | `the_batterys_ceilings_lower_the_write_and_what_runs_but_not_the_choice` |
| The panel went on naming limits that RyzenAdj refuses or the SMU does not keep. | From the third time `running.held` is false and the line says "not held by the firmware", until a write works. | `limits_that_ryzenadj_refuses_are_not_named_as_held`, `limits_the_smu_does_not_keep_are_held_again_with_the_next_write` |
| TDP control could not be turned off while PowerStation ran or RyzenAdj was missing. | It can. | `it_is_turned_off_also_while_nothing_sets_the_limits`, `tests/tdp.test.cjs` |
| Before the first download RyzenAdj was "unavailable". | The text says that it is downloading, that a failed download is tried again, or that the file was changed. | `without_a_network_the_start_is_over_and_the_monitor_tries_again` |
| Why an error turned the fan off was forgotten with a restart. | It is saved as `stopped` until the fan is turned on again; 1.5.0 ignores the key. | `why_the_fan_was_turned_off_is_still_known_after_a_restart` |
| The first change of FF Gain also made the lights and the strength found then the user's choice. | Only `ff_gain` is saved. | `a_gain_chosen_first_chooses_nothing_else` |
| An ejected controller was reported as a failure. | `controller_error` is empty while the power is off on purpose or a module is out. | `a_controller_away_on_purpose_is_no_failure` |
| The calibration summary was saved with "Restart required". | The words are shown until the next start and cut from what 1.x saved. | `a_saved_calibration_no_longer_asks_for_the_restart` |

## Differences that are intended

- The backend reports version `2.0.0` (`get_version`, `get_state` and the state every change returns). `reset_settings`
  and `reset_tdp_settings` are new, and `is_ready` says `settings_lost`. `get_state` has no `controller_owned`,
  `controller_seeded` and `modules_detached`, which only the backend used; 1.5.0 also left all the other fields out
  while it starts. `controller_error` is always there, `""` too when the controller was not probed as in
  `damaged-settings`; 1.5.0 left it out on that path.
- `get_version.home` is a difference of the test environment, not of the plugin: 1.5.0 returned Decky's
  `DECKY_USER_HOME`, which `diff.py` sets to the sandbox home (`/tmp/.../home`), while Rust reads the home of the
  `DECKY_USER` account from the system account database (`/home/rayek` in WSL). On the console both are `/home/deck`.
- A fan that started again after a stop runs for 60 s at least and stops only 5 °C lower (`a_restarted_fan_stops_late`).
- A healthy controller is asked for its state every 5 s instead of twice a second; a new device node, an arrow key held, a
  wake or a switch asks at once (`a_healthy_controller_is_asked_once_*`).
- A failed download of RyzenAdj is tried again by itself.
- Answers of TDP changes have no `stdout`; `returncode` is there only when the apply failed, and `cpu_power_errors` only
  where CPU Boost/EPP results are reported (not on a refusal before the write, as `apply_tdp` without the helper); the
  panel reads neither `stdout` nor `returncode`.
- An unexpected error is "Unexpected error. Details are in the Decky log." without the name of its type (a call with
  arguments of a wrong kind or number in `bad-calls`, `no-devices`, `reads-and-hints` and the two `resets-*`).
- What is no number is "Expected a number" (`set_vibration_gain("loud")` in `bad-calls`, also in `no-devices`), not
  Python's text; the texts of damaged JSON (`settings_error`, the fan's `error` and `set_tm_guard` in
  `damaged-settings`) are those of the Rust parser.
- A module that is being looked for is "Detecting…", with one character for the dots.
- `get_cpu_power_controls` with a scope that is not valid answers the same refusal, but its `profile` names the game
  that was asked for and is not `active` (`reads-and-hints`); 1.5.0 answered with the running Global one.
- `no-devices`: the stand-in has neither the kernel's setting for the firmware folder nor the audio firmware.
  `reapply_audio_fix` looks at the setting first and says that; 1.5.0 named the firmware, and a failed rollback.
- Another console refuses fan changes with the same text as all others (case `unsupported-console`).
- `fan_settings.json` and its `.last-good` copy have the keys in another order (`fan-curve-saves`, `written-by-hand`);
  the values are the same.
- Runtime files. 1.5.0 had neither `/run/drl-plugin/` nor the udev rule folder of TM Guard.
  - `/run/drl-plugin/` (0700) with `Ayaneo3Companion.lock` (0600): the shared lock of the Rust runtime, one backend of
    the plugin at a time.
  - `/run/udev/` and `/run/udev/rules.d/` (0755): where the temporary udev rule of TM Guard
    (`72-ayaneo3companion-tm.rules`, 0644) is written. It hides the TM-mode gamepad from Steam, and the internal one
    while InputPlumber runs, and is removed at unload, so only the folders remain in the snapshot. Where the rule is
    never written the folders stay absent too: TM Guard off (`update-from-1-5`), shared settings lost so the
    controller does not start (`damaged-settings`), or another console (`unsupported-console`).
  - `/run/ayaneo3companion-fan/` (0700) with `ec.lock` (0600, serialises every writer of the EC) and `owner.lock`
    (0600, held by the one fan session or its backup): 1.5.0 has them too, but Rust creates them in `damaged-settings`
    (it still reads the fan there, see below) and `ec.lock` in `no-ec-no-fan` (opened before the missing fan hwmon is
    noticed), where 1.5.0 did not get that far.
- `damaged-settings` (approved): a damaged `fan_settings.json` no longer disables the fan reading. `fan_get_state` still
  reports the hardware: `supported: true`, valid readings (1200 rpm, k10temp 45 °C, amdgpu 47 °C, `apu_temperature`
  47.0), `ownership` not blocked with state `firmware_auto`, and `error` naming the broken store with
  `needs_curve_review: true`; only saving a curve or enabling waits. TDP and the CPU power controls wait while
  `tdp_settings.json` is lost: `is_ready` is `ready: false`, `settings_lost: true`, with the
  `TDP settings recovery failed; saved power controls were left untouched.` error and the store's text (empty
  `tdp_settings.json`, no last-good copy); `get_settings` and `get_game_profile` answer `ok: false` with that error,
  and `get_cpu_power_controls` answers `ok: false`, `available: false`, `error: "CPU power controls unavailable"`, with
  unavailable CPU Boost/EPP fields (null values, empty `profiles`). The kept copies are named
  `<file>.corrupt-<YYYYMMDDTHHMMSSZ>-<6 hex>`; `IGNORE` in `fixtures.py` scrubs that time and random token so the
  identical bytes and modes of both sides compare as one file.
- `charge-bypass-kernel`: the state returned by `set_charge_bypass` is fresh: `module_eject_supported` and
  `module_reset_supported` are false, as the fixture has no controller HID interface. 1.5.0 built that answer from its
  cached snapshot, which still said true; the following `get_state` already agreed. `set_tm_guard` in `no-devices` is
  the same, there also with both modules "Unavailable" instead of "Detecting...".
- `resets-of-damaged-settings`: after the two resets the settings are new files (0600, each with its `.last-good`), TDP
  control is off as after an installation, and `is_ready` is `ready: true`. 1.5.0 has no resets, so all stays damaged.
  `resets-keep-good-settings`: with settings in order both are refused and nothing changes.
- `no-ec-no-fan`: without an EC the backend runs `modprobe ec_sys write_support=1` three times instead of twice; each
  module that needs the EC makes its own idempotent attempt. The effect is the same.
- `tdp-without-the-helper`, with TDP control on in the saved settings: without the verified helper a TDP write is
  refused before asking PowerStation who owns the limits, so there are fewer pairs of `busctl`/`systemctl` questions
  than in 1.5.0, also in `game-profiles` and `written-by-hand`; the refusal is the same
  `verified ryzenadj is unavailable`.
  There `set_game_profile_active` and `delete_game_profile` for the running game answer `ok: true` instead of that refusal:
  the profile is saved, then gone, with an empty `inactive_game_profiles`.
- `while-starting`: Rust has mostly initialized at the first call (`initializing: false`, full state with version
  2.0.0; about one run in ten still says `true` there, also between two runs of one program), accepts `set_charge_bypass` and writes `settings.json`, its `.last-good`, and EC register 0x1E = 0x55. 1.5.0
  still answered `initializing: true` with only `initializing`, controller defaults, the two module placeholders and
  `settings_error`, refused with `Plugin is still starting; try again shortly` and wrote nothing (the fixed startup
  delay above).
