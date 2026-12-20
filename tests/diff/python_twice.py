# SPDX-License-Identifier: GPL-3.0-or-later
# Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
"""Run a case twice on 1.5.0 only: its stand-ins must give the same answers every time, so that a difference with the Rust
backend comes from the backend. Linux, Python 3.14.

    python3.14 tests/diff/python_twice.py <case.json> <1.5.0 folder> <DeckyKit-RS folder> [show]
"""
import json
import sys
from pathlib import Path

if len(sys.argv) < 4:
    sys.exit(__doc__)
sys.path.insert(0, str(Path(sys.argv[3]) / "tools/compare"))
import diff  # noqa: E402

path = Path(sys.argv[1])
case = json.loads(path.read_text())
first, second = (diff.run_side(case, path.resolve().parent, "python", Path(sys.argv[2]), 120) for _ in range(2))
differences = diff.compare(case, first, second)
print(path.name, "DIFFERS" if differences else "STABLE", len(first["answers"]), "answers")
for d in differences:
    print(" ", d["where"], json.dumps(d["python"])[:200], "|", json.dumps(d["rust"])[:200])
if len(sys.argv) > 4:
    for i, answer in enumerate(first["answers"]):
        print(i, json.dumps(answer))
sys.exit(bool(differences))
