# Backend comparison with AYANEO 3 Companion 1.5.0

The Python backend of 1.5.0 is the reference. Two tools compare it with the Rust backend:

- `tests/vectors.py` asks the plain functions of 1.5.0 (controller frames and button table, fan curve rules and
  percent/PWM arithmetic, power limit clamping, EC register constants) and writes `backend/src/testdata/vectors.json`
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

None yet: the Rust backend does not answer for its modules (every call but the list in `backend/src/rpcs.rs` refuses
with "not available in this build yet"). Each module that is ported adds its rows here, with the test that fails on the
behaviour of 1.5.0.
