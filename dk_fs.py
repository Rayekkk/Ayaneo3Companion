# SPDX-License-Identifier: GPL-3.0-or-later
# Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

"""Kept only so that new releases stay installable from older versions.

The in-plugin updaters of 1.4.0 and 1.5.0 accept a release only when its ZIP has this file and bootstrap.sh of those versions
extracts it from the ZIP.
The plugin's code is in bin/backend-x86_64 now; nothing imports this module.
"""
