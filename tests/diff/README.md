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

What the cases cannot cover (no stand-in for hidraw, USB resets, gamescope, RyzenAdj, `/proc`, logind's sleep inhibitor and so
the fan's watchdog, which is why no case turns Fan Control on) is covered by the vectors
and by unit tests with the hardware behind a small trait.

## Differences that are intended

A module that is not ported yet refuses its calls with "not available in this build yet" (`backend/src/rpcs.rs` lists
them). Each module that is ported adds its rows here, with the test that fails on the behaviour of 1.5.0.

| Module | 1.5.0 | Now | Test |
|---|---|---|---|
| Display | `restart_game_mode` did not ask which console it is on | refused on anything but an AYANEO 3 | `another_console_or_no_user_gets_nothing` |
| Display | the last line of `systemctl` was shown in the panel, with any path in it | a short reason; the line is in the Decky log, without private paths | `gaming_mode_restarts_as_the_user_and_failures_stay_in_the_log` |
| Display | the EDID was written without asking which console it is | refused on anything but an AYANEO 3 | `another_console_or_no_user_gets_nothing` |
| Display | the helper's exit code was all that confirmed a written definition | it is read back | `a_failing_helper_is_told_without_paths_and_changes_nothing` |
| Display | every replacement of the same foreign definition left one more copy | one copy of the same definition | `a_definition_of_others_needs_consent_and_comes_back` |
| Display | the copy to bring back was chosen by the local time in its name | by the file's time, then its name | `the_newest_copy_of_others_comes_back` |
| Display | without a known Decky user the definition went to root's home | refused | `another_console_or_no_user_gets_nothing` |
