<p><img src="docs/banner.png" alt="AYANEO 3 Companion: TDP, fans, RGB, Magic Modules" width="100%"></p>

<div align="center">

[![Release](https://img.shields.io/github/v/release/Rayekkk/Ayaneo3Companion?label=release&style=flat-square&logoColor=white&logo=github&color=C2410C)](https://github.com/Rayekkk/Ayaneo3Companion/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/Rayekkk/Ayaneo3Companion/total?label=downloads&style=flat-square&logoColor=white&color=15803D&logo=data%3Aimage%2Fsvg%2Bxml%3Bbase64%2CPHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAyNCAyNCIgZmlsbD0iI2ZmZiI%2BPHBhdGggZD0iTTkgMmg2djhoNWwtOCA4LTgtOGg1ek0zIDIwaDE4djJIM3oiLz48L3N2Zz4%3D)](https://github.com/Rayekkk/Ayaneo3Companion/releases)
[![Last commit](https://img.shields.io/github/last-commit/Rayekkk/Ayaneo3Companion?label=last%20commit&style=flat-square&logoColor=white&logo=git&color=0969DA)](https://github.com/Rayekkk/Ayaneo3Companion/commits/main)
[![License](https://img.shields.io/github/license/Rayekkk/Ayaneo3Companion?label=license&style=flat-square&logoColor=white&logo=opensourceinitiative&color=9A6700)](LICENSE)<br>
[![Tested on](https://img.shields.io/badge/tested_on-AYANEO_3_OLED-6E40C9?style=flat-square&logoColor=white)](#requirements)
[![SteamOS 3.9.5 or newer](https://img.shields.io/badge/SteamOS-3.9.5%2B-0E7490?style=flat-square&logoColor=white&logo=steam)](#requirements)

**Hardware controls for the AYANEO 3, in the Steam overlay.** Nine modules for power, cooling, controller, Magic Modules, charging, speakers and the OLED screen. Settings come back after startup, sleep and charger changes, also while the menu is closed.

[Features](#features) · [Requirements](#requirements) · [Compatibility](#compatibility) · [Installation](#installation) · [Quick start](#quick-start) · [Common problems](#common-problems) · [Documentation](#documentation)

</div>

<p><img src="docs/screenshots/fan-curve-editor.png" alt="Full-screen fan curve editor with the live temperature and fan speed" width="100%"></p>

<table>
<tr>
<td align="center" width="25%"><a href="docs/screenshots/overview.png"><img src="docs/screenshots/overview.png" alt="Hardware controls menu with the status of each module"></a><br><a href="docs/GUIDE.md#using-ayaneo-3-companion">All controls</a></td>
<td align="center" width="25%"><a href="docs/screenshots/tdp.png"><img src="docs/screenshots/tdp.png" alt="TDP page with the power presets"></a><br><a href="docs/GUIDE.md#tdp">TDP</a></td>
<td align="center" width="25%"><a href="docs/screenshots/lighting.png"><img src="docs/screenshots/lighting.png" alt="Lighting page with mode, hue, saturation and brightness"></a><br><a href="docs/GUIDE.md#lighting">Lighting</a></td>
<td align="center" width="25%"><a href="docs/screenshots/magic-modules.png"><img src="docs/screenshots/magic-modules.png" alt="Magic Modules page with the attached modules and eject"></a><br><a href="docs/GUIDE.md#magic-modules">Magic Modules</a></td>
</tr>
<tr>
<td align="center" width="25%"><a href="docs/screenshots/key-binding.png"><img src="docs/screenshots/key-binding.png" alt="Key binding page with Fix key binding and TM Guard"></a><br><a href="docs/GUIDE.md#key-binding">Key binding</a></td>
<td align="center" width="25%"><a href="docs/screenshots/vibration.png"><img src="docs/screenshots/vibration.png" alt="Vibration page with strength, FF Gain and test"></a><br><a href="docs/GUIDE.md#vibration">Vibration</a></td>
<td align="center" width="25%"><a href="docs/screenshots/audio.png"><img src="docs/screenshots/audio.png" alt="Audio page with speaker tuning and calibration"></a><br><a href="docs/GUIDE.md#audio">Audio</a></td>
<td align="center" width="25%"><a href="docs/screenshots/oled-display.png"><img src="docs/screenshots/oled-display.png" alt="OLED display page with the display definition"></a><br><a href="docs/GUIDE.md#oled-display">OLED display</a></td>
</tr>
</table>

## Features

| Module | What you can do |
|---|---|
| **[TDP](docs/GUIDE.md#tdp)** | Choose a power preset or your own limits, set CPU Boost and CPU energy preference, and give games their own settings, also separately on battery and charger |
| **[Fan Control](docs/GUIDE.md#fan-control)** | Draw your own 8-point fan curve with touch or controller, and see the APU temperature and measured fan speed |
| **[Vibration](docs/GUIDE.md#vibration)** | Set the controller's vibration strength and scale how strongly games vibrate |
| **[Lighting](docs/GUIDE.md#lighting)** | Set the stick-light effect, color and brightness |
| **[Key binding](docs/GUIDE.md#key-binding)** | Use LC, RC, LC1 and RC1 as four separate buttons, and let **TM Guard** undo an accidental TM press |
| **[Magic Modules](docs/GUIDE.md#magic-modules)** | See which modules are attached, eject either side and reset the controller |
| **[Battery](docs/GUIDE.md#battery)** | Power the console from the charger without charging the battery |
| **[Audio](docs/GUIDE.md#audio)** | Load AYANEO's own speaker tuning and recalibrate the speakers |
| **[OLED display](docs/GUIDE.md#oled-display)** | Install the OLED definition (colors, HDR, 60/90/120/144 Hz) and fix the HDR brightness that games read |

Settings come back after startup, sleep and charger changes, also while the menu is closed.

**Safety:** if Fan Control hits an error, or the plugin unloads or the console goes to sleep, the fan returns to the
console's automatic curve. On battery the power limits written stay at or below 30/35/40 W. Hardware writes that can be
read back are checked against the hardware; TDP writes are the exception: `ryzenadj` reports success by its exit code,
and its limits are read back and drift is corrected only where `ryzenadj --info` works (a kernel with `iomem=relaxed`).
Companion still writes the limits again after every power-source change and wake. Uninstalling turns charge bypass off
and hands the fan, CPU settings, lighting and vibration back.

## Requirements

| Requirement | Details |
|---|---|
| **Device** | AYANEO 3 OLED. Version 2.0.0 was tested on the Ryzen 7 8840U; the Ryzen AI 9 HX 370 was tested on earlier 1.x releases. Other AYANEO handhelds are refused |
| **System** | SteamOS. Version 2.0.0 was tested on 3.9.8 with Decky 4.0.0; SteamOS 3.9.5 was tested on earlier 1.x releases. Fan Control needs SteamOS 3.9.8 or newer |
| **Plugin loader** | The newest stable [Decky Loader](https://decky.xyz) (4.0.0 or newer) |
| **Extra packages** | None. TDP downloads the verified `ryzenadj` helper once |

Not checked yet: Bazzite. One owner reports that it works there, [except Magic Modules detection](docs/GUIDE.md#what-was-tested).

## Compatibility

| Feature | SteamOS | Bazzite |
|---|:---:|:---:|
| TDP, CPU Boost & EPP | ✅ | ⚠️ |
| Fan Control | ✅ ¹ | ⚠️ ¹ |
| Vibration & lighting | ✅ | ⚠️ |
| Key binding & TM Guard | ✅ | ⚠️ |
| Magic Modules | ✅ | ❌ ² |
| Battery (bypass charging) | ✅ | ⚠️ |
| Audio | ✅ | ⚠️ |
| OLED display | ✅ | ⚠️ |

✅ supported · ⚠️ beta, not tested there · ➖ not needed there · ❌ not supported yet

¹ Needs the kernel's `ayaneo-ec` fan interface: SteamOS 3.9.8 or newer. Everything else was also tested on SteamOS 3.9.5 in earlier 1.x releases.
² Detection stays on "detecting…" on Bazzite 44 ([issue #3](https://github.com/Rayekkk/Ayaneo3Companion/issues/3)).

Both processor variants (Ryzen 7 8840U and Ryzen AI 9 HX 370) were tested on earlier 1.x releases; 2.0.0 was tested on the 8840U.

Every condition, model and check: [What was tested in the guide](docs/GUIDE.md#what-was-tested).

## Installation

If the Quick Access button does not work on a fresh system, use the [installer script](docs/GUIDE.md#installing-without-the-quick-access-button) instead.

### From Rayek's store (recommended)

1. In Gaming Mode, open **Quick Access Menu → Decky → Settings → General**.
2. Set **Store channel** to **Custom** and paste this address:

   ```
   https://decky.rayek.workers.dev
   ```

3. Open Decky's **Store** tab and install **AYANEO 3 Companion**.

Plugins from the official store stay installed, but get no update offers while this channel is selected. To go back, set **Store channel** to **Default**.

### From a ZIP file

1. Download `Ayaneo3Companion-<version>.zip` from [Releases](https://github.com/Rayekkk/Ayaneo3Companion/releases/latest).
2. In **Decky → Settings → General**, turn on **Developer mode**.
3. Open **Developer**, choose **Install Plugin from ZIP** and select the file.

### Updating and uninstalling

- **Update:** open **About → Check for updates** and choose **Update to &lt;version&gt;**. Nothing is installed without your confirmation.
- **Uninstall:** remove AYANEO 3 Companion in **Decky Settings → Plugins**. It hands the hardware back to the system first. Your settings [stay on the disk](docs/GUIDE.md#uninstalling).

## Quick start

1. Open **Key binding** and turn on **Fix key binding**, so LC1, RC1 and the Quick Access button work.
2. Open **OLED display**, turn on **Install display definition** and restart Gaming Mode when asked. This closes running games.
3. Open **TDP**, turn on **Enable TDP control** and pick a preset. For a game's own settings, start the game first and choose **This game**.
4. Open **Fan Control**, check the curve, save any edits and turn on **Enable fan control**.

## Common problems

| What you see | What to do |
|---|---|
| LC1, RC1 or the Quick Access button do nothing | Turn on **Fix key binding** |
| The controller changed mode after a TM press | Keep **TM Guard** on. It switches back within a few seconds |
| Fan Control is not available | It needs SteamOS 3.9.8 or newer |
| The battery does not charge | Turn off **Bypass charging** |
| The controller stays off after Eject | Insert both modules fully, or use **Reset Magic Modules** |

More answers are in the [full guide](docs/GUIDE.md#troubleshooting). Still stuck? [Open an issue](https://github.com/Rayekkk/Ayaneo3Companion/issues) with your processor variant, SteamOS version and plugin version.

## Documentation

- [Guide](docs/GUIDE.md): every module and option, [troubleshooting](docs/GUIDE.md#troubleshooting) and
  [what was tested](docs/GUIDE.md#what-was-tested)
- [Installing without the Quick Access button](docs/GUIDE.md#installing-without-the-quick-access-button): the
  `bootstrap.sh` installer for a fresh system
- [Updates](docs/GUIDE.md#updates) and [uninstalling](docs/GUIDE.md#uninstalling): what is checked, what is handed back
  and what stays on the disk
- [How it works](docs/GUIDE.md#how-it-works): which system interface each module uses, and the [changelog](CHANGELOG.md)
- [Building from source](docs/GUIDE.md#development)

## AI disclosure

Most of this code was written by AI. What I tested, and what I haven't, is listed under [Requirements](#requirements), and every release is in the [changelog](CHANGELOG.md). I'm an IT engineer, I know what this code does, and I run it on my own hardware. Bugs are on me, not the AI.

## About this project

Released under the [GPL-3.0-or-later](LICENSE) license with the [additional terms](ADDITIONAL-TERMS.md); other licenses are listed in [NOTICE](NOTICE). Thanks to the [people and projects](docs/GUIDE.md#credits) it builds on. Not affiliated with AYANEO.
