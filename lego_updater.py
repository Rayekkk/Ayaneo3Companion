# SPDX-License-Identifier: GPL-3.0-or-later
# Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

"""Kept only so that new releases stay downloadable and installable from older versions.

The updaters of 1.1.0 to 1.3.0 offer a release only when its ZIP contains this file, and bootstrap.sh of 1.2.0
and 1.3.0 extracts it next to bootstrap_installer.py (both by name). The plugin's code is in bin/backend-x86_64 now;
nothing imports this module.
"""
