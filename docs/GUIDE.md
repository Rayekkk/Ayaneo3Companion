# AYANEO 3 Companion guide

Everything that does not fit in the [README](../README.md). New here? Start with [Installation](../README.md#installation) and [Quick start](../README.md#quick-start).

**Use it:** [Every module](#using-ayaneo-3-companion) · [Troubleshooting](#troubleshooting) · [Installing without the Quick Access button](#installing-without-the-quick-access-button) · [Updates](#updates)<br>
**Go deeper:** [What was tested](#what-was-tested) · [How it works](#how-it-works) · [Development](#development) · [Credits](#credits)

## Using AYANEO 3 Companion

AYANEO 3 Companion brings the console's hardware controls into one Decky plugin. Your
settings are saved and come back after startup, sleep and charger changes, also while the
menu is closed.

| Module | What you can do |
|---|---|
| [TDP](#tdp) | Choose a power preset or your own limits, set CPU Boost and CPU energy preference, and give games their own settings, also separately on battery and charger |
| [Fan Control](#fan-control) | Draw your own fan curve with touch or controller and see the APU temperature and fan speed |
| [Vibration](#vibration) | Set the controller's vibration strength and scale how strongly games vibrate |
| [Lighting](#lighting) | Set the stick-light effect, color and brightness |
| [Key binding](#key-binding) | Use LC, RC, LC1 and RC1 as four separate buttons, and undo an accidental TM press |
| [Magic Modules](#magic-modules) | See which modules are attached, eject either side and reset the controller |
| [Battery](#battery) | Power the console from the charger without charging the battery |
| [Audio](#audio) | Load AYANEO's own speaker tuning and recalibrate the speakers |
| [OLED display](#oled-display) | Install the OLED color and refresh-rate definition and fix the HDR brightness games read |

**Hardware controls** shows a short status for each module. Select a row to open its page and use
**‹ All Controls** or **B** to go back. **L1** and **R1** switch between module pages. Each page
explains when a control is unavailable on your console.

<a href="screenshots/overview.png"><img src="screenshots/overview.png" alt="Hardware controls overview with module status summaries" width="360"></a>

The screenshots in this guide show the Quick Access panel at full size: click one to open it.

### TDP

Turn on **Enable TDP control**, then pick a preset. The line under the switch shows what runs
now and the live APU power.

<a href="screenshots/tdp.png"><img src="screenshots/tdp.png" alt="TDP presets and power status" width="360"></a>

| Preset | Sustained | Slow boost | Fast boost |
|---|---|---|---|
| Silent | 10 W | 15 W | 20 W |
| Balanced | 15 W | 25 W | 30 W |
| Performance | 30 W | 43 W | 45 W |

- A preset applies and saves as soon as you press it.
- **Custom** opens sliders for your own limits (5–30 W sustained, up to 43 W slow and 45 W fast
  boost); press **Apply** to use them. **Separate boost limits** switches between one slider and three.
  Picking a preset or a change of the game drops an unsaved draft. The limits you applied last in
  Custom are remembered while a preset runs, separately for Global, each game and its charger
  settings: choose **Custom** again and the sliders start from them, unsaved until you press **Apply**.
- **Settings for &lt;game&gt;** (while a game runs) chooses **Global**, **This game**, or
  **This game + charger** for different settings on battery and on charger. **Global** keeps
  the game's settings unused instead of deleting them. To remove them, press **Delete profile for &lt;game&gt;** under
  **More** while the game runs and TDP control is on.
- Turned off, Companion sets no limits: the last ones it set stay until the console
  restarts. A game's own settings, also those for the CPU, are paused.
- If the console refuses or lowers the limits several times in a row, the line under the switch says
  **not held by the firmware**; the watts there are then the last ones that were set.
- **CPU Boost** turns turbo frequencies on or off. **CPU energy preference** leans towards CPU
  speed or leaves more power for the GPU.

<details>
<summary><b>TDP details</b></summary>

The ceilings are the ones the console's SMU accepts, measured on the Ryzen 7 8840U. The
AYANEO 3 has no firmware TDP interface, so Companion writes the limits with a pinned,
checksum-verified `ryzenadj` that it downloads once. The firmware lowers the sustained limit
to 28 W on every charger change, so Companion writes the limits again after each power-source
change and wake, whether or not they can be read back. `ryzenadj` reports success by its exit
code; Companion reads the limits back and corrects drift only where `ryzenadj --info` works
(a kernel booted with `iomem=relaxed`). On battery the limits written stay at or below 30/35/40 W
(SPL/SPPT/FPPT), because higher peaks under load can turn the console off; the page says so and
keeps your values, and they apply in full as soon as the charger is connected. While PowerStation (another TDP service) runs, TDP changes are refused
and the page says why; CPU Boost and EPP stay available. Settings from 1.2.x are carried over
once.

</details>

### Fan Control

Fan Control starts with the **Balanced** curve and stays off until you turn it on.

<a href="screenshots/fan-control.png"><img src="screenshots/fan-control.png" alt="Fan Control readings, enable switch and fan curve" width="360"></a>

1. Check the curve, adjust it if you like and press **Save global curve**.
2. Turn on **Enable fan control**. Turn it off at any time to return the fan to the console's automatic curve.

The graph has **8 points from 0 to 100°C** in percent of full speed. Drag a point, or focus
the graph and use the controller:

| Control | Action |
|---|---|
| A | Start editing points |
| LB / RB | Select the previous / next point |
| D-pad left / right | Change the temperature by 1°C |
| D-pad up / down | Change the speed by **Speed edit step** (1, 2, 5 or 10%) |
| B | Finish editing |

**Starting curve** offers **Silent**, **Balanced** and **Aggressive**. **Full screen curve
editor** gives you more room.

<a href="screenshots/fan-curve-editor.png"><img src="screenshots/fan-curve-editor.png" alt="Full-screen fan curve editor with temperature and measured speed" width="760"></a>

<details>
<summary><b>Curve rules, presets and safety</b></summary>

Below 10% the fan stops; the 100°C point cannot go below 40%, and at 100°C the fan runs at
full speed whatever the curve says. A fan that started again after a stop keeps running for at
least a minute and until it is 5°C cooler, so it does not switch on and off. Temperatures stay in order and speeds can only stay equal
or rise. **Settings → Assign curves to TDP presets** gives each TDP preset its own curve;
this works only while **Enable TDP control** is on. With an assignment running, the page opens on that curve.

The curve runs in its own process, watched by an independent backup. Either one returns the
fan to automatic when the other stops, when the plugin unloads, before sleep or after a fault,
and the page says why. After an error the reason stays there, also after a restart, until you turn
Fan Control on again. Known fan programs (jupiter-fan-control, HHD, fancontrol) block Fan
Control instead of competing with it.

</details>

### Vibration

Choose the controller's **Firmware strength** (Off, Low, Medium, High). **FF Gain** scales
the vibration games send, in 10% steps, without changing the strength. **Test vibration**
plays a short buzz.

<a href="screenshots/vibration.png"><img src="screenshots/vibration.png" alt="Vibration strength, FF Gain and test" width="360"></a>

### Lighting

Turn on **Stick lights** and choose an **LED mode** (Solid, Pulse or Rainbow), then
set **Hue**, **Saturation** and **Brightness**; Rainbow has its own colors. Changes save automatically.
Turning the switch off turns the lights off; turning it on brings the last mode back.

<a href="screenshots/lighting.png"><img src="screenshots/lighting.png" alt="LED mode, hue, saturation and brightness" width="360"></a>

Until you change the lighting or the firmware strength here, Companion leaves the controller's own alone;
**FF Gain** changes only the gain.

### Key binding

**Fix key binding** makes LC, RC, LC1 and RC1 four separate buttons; Steam shows them under
those names. Both QAM button variants of the firmware are recognised.
The controller briefly disconnects while the switch changes.

**TM Guard** (on by default) undoes an accidental press of the TM button: it switches the
controller back to the gamepad mode and restores your lighting, vibration and buttons. The
controller does not respond for about five seconds while it does (about nine when the D-pad was held);
Steam and games keep seeing the same controller. Turn TM Guard off when you want to use
a TM mode on purpose.

<a href="screenshots/key-binding.png"><img src="screenshots/key-binding.png" alt="Fix key binding and TM Guard switches" width="360"></a>

### Magic Modules

The page shows which module is attached on each side and how it is turned. **Eject left**,
**Eject right** and **Eject both** release the modules; insert them again and Companion powers
the controller up and restores your settings. **Reset Magic Modules** restarts the controller
without releasing a module.

<a href="screenshots/magic-modules.png"><img src="screenshots/magic-modules.png" alt="Installed modules and eject controls" width="360"></a>

### Battery

The first row shows the battery level, charging power and the time to full while charging.
**Bypass charging** powers the console from the charger without charging the battery.

<a href="screenshots/battery.png"><img src="screenshots/battery.png" alt="Battery status and Bypass charging" width="360"></a>

Each change is read back from the hardware. Uninstalling Companion turns bypass off.

### Audio

**AYANEO speaker tuning** loads AYANEO's own profile for both speaker amplifiers instead of the
generic one SteamOS uses. **Reapply audio fix** loads it again if the system reset the audio.
Close games and stop other sound first: while something plays, these actions and **Recalibrate audio** change nothing
and say so.

<a href="screenshots/audio.png"><img src="screenshots/audio.png" alt="Speaker tuning" width="360"></a>

**Recalibrate audio** measures both speakers again. Let the console cool to room
temperature first, press **Start** and confirm; measuring takes a few seconds. Restart the console afterwards so the driver uses the
new values. If something fails after the new values are saved, the page says so as a note; the
calibration still counts.

<details>
<summary><b>Calibration safety</b></summary>

Calibration is offered only after both amplifiers report the tuned profile. It rejects
implausible results, keeps both amplifier IDs and saves the original values to
`/home/.ayaneo3companion-backups/audio-calibration` before every write (`/home` survives
SteamOS updates). The calibration file comes from HHD's firmware repository and is checked
against a pinned SHA-256 digest.

</details>

### OLED display

**Install display definition** installs a gamescope definition for the AYANEO 3 OLED: Gamma 2.2
colors, HDR and 60/90/120/144 Hz. It is stored in your home folder, so SteamOS updates keep it.
The HDR fix makes games read AYANEO's advertised 800-nit maximum; the page shows the value they get now.

<a href="screenshots/oled-display.png"><img src="screenshots/oled-display.png" alt="Display definition and HDR metadata" width="360"></a>

> [!IMPORTANT]
> gamescope loads the definition when it starts. When the page offers **Restart Gaming Mode**,
> it asks first, then closes Steam and running games. Save your games first.

If SteamOS ever ships its own AYANEO 3 profile, Companion leaves the display to it and keeps
only the HDR fix. Turning the switch off puts back a definition that Companion replaced.

### About

**About** shows the installed version and checks for updates as described in [Updates](#updates).

**Use Rayek's store** sets Decky's store channel to Rayek's store (`https://decky.rayek.workers.dev`)
after you confirm, so Decky's **Store** tab lists Rayek's plugins and offers their updates. Plugins from
the official store stay installed, but get no update offers while it is selected; switch back in
**Decky Settings → General → Store channel → Default**.

## Troubleshooting

| What you see | What to do |
|---|---|
| LC1/RC1 or the QAM button do nothing | Turn on **Fix key binding**. After a SteamOS update Companion reinstalls it at startup. |
| The controller changed mode after a TM press | Keep **TM Guard** on; it switches back within a few seconds. |
| "Could not leave TM mode; press TM until the light is white" | TM Guard stopped after three attempts. Press TM until the light is white. |
| An arrow key stays pressed after TM mode | It can stay when TM mode ends while the D-pad is held, also through a change of the controller in the panel. TM Guard clears it by restarting the controller. With TM Guard off, turn it on or restart the console. |
| Controller controls are unavailable | When the page names the system's own driver (`hid-ayaneo`), only FF Gain works. After an eject, insert both modules or use **Reset Magic Modules** on the touchscreen. |
| TDP changes are refused | When the page names PowerStation, stop it to use Companion's TDP. When it says that `ryzenadj` is unavailable, connect to the internet and press **Retry helper download** under **More**. |
| Fan Control is blocked | Stop the other fan program (jupiter-fan-control, HHD, fancontrol). |
| Fan Control is not available | Your kernel has no `ayaneo-ec` fan interface yet; Fan Control needs SteamOS 3.9.8 or newer. |
| Magic Modules stays on "detecting…" on Bazzite | Known on Bazzite 44; follow [issue #3](https://github.com/Rayekkk/Ayaneo3Companion/issues/3). |
| My curve is saved but the fan is on Automatic | The console controls the fan until you turn on **Enable fan control**; saving a curve does not do that. |
| The battery does not charge | Turn off **Bypass charging**. Disabling the plugin keeps bypass on; uninstalling turns it off. |
| Colors did not change | Restart Gaming Mode when the OLED display page asks. |
| Calibration made no difference | Restart the console; the driver reads the new values at boot. |
| The controller stays off after Eject | Insert both modules fully, or use **Reset Magic Modules** on the touchscreen. A module swapped after Eject while the console sleeps can need the reset too. |
| A display definition you deleted is back | Turning **Install display definition** off or uninstalling puts back the last definition Companion had replaced, also one you deleted since. Delete it again and restart Gaming Mode. |
| Update check or download failed | Read the error and retry, or download the ZIP from Releases. |

**Reporting a problem:** include the plugin version, SteamOS version, processor variant, what
the page says and what you did. [CHANGELOG.md](../CHANGELOG.md) lists the changes in each version.

## Installing without the Quick Access button

On a fresh system the QAM button may not work before Companion fixes the key binding. Copy
`bootstrap.sh` and the ZIP to the console and run:

```bash
chmod +x bootstrap.sh
./bootstrap.sh Ayaneo3Companion-2.0.1.zip
```

Decky Loader must already be installed. The installer checks the device and the whole ZIP,
replaces the plugin in one step and puts the previous version back if anything fails. In
Desktop Mode you can instead keep the ZIP, `bootstrap.sh` and `Install AYANEO 3 Companion.desktop`
in one folder and double-click the launcher.

## Updates

1. Open **About → Check for updates**.
2. Choose **Update to &lt;version&gt;**. The ZIP is checked, saved to your Downloads folder and Decky's install
   window opens.
3. Confirm it. If you closed the window, **Install &lt;version&gt;** opens it again.

Companion keeps its settings across updates. The ZIP's version, size, SHA-256 digest and contents are checked before it
is saved. It asks GitHub for a new release when Decky starts, then once a day, and
shows a green banner and Decky's update badge when there is one. Turn off **Check automatically** in About to stop the
daily check, or turn on **Hide update banner** to keep only the badge and the About page.

**Update channel** says which versions are offered: **Stable**, the default, only full releases; **Beta** also test
versions such as `2.1.0-pre.1` before their full release. Back on **Stable** you keep the installed version until a
newer full release is out.

### Uninstalling

Uninstall **AYANEO 3 Companion** in **Decky Settings → Plugins**. Before it stops, Companion
hands the hardware back: the fan returns to the console's automatic curve, charge bypass is
turned off, CPU Boost and EPP return to the values they had before Companion changed them,
lighting and vibration return to what Companion found when it first ran, LC1/RC1 are cleared if
Companion had set them,
and its key-binding map, speaker tuning path and OLED display definition are removed. Decky
handles an update as uninstall plus install, so Companion never deletes your settings on its
own: they stay in `~/homebrew/settings/Ayaneo3Companion/`, its root-only files in
`/var/lib/ayaneo3companion-tdp/`, `/var/lib/ayaneo3-companion/` and
`/var/log/ayaneo3companion/`, and its backups in `/home/.ayaneo3companion-backups/`. Delete
those folders after uninstalling for a full cleanup. A speaker calibration stays in the
console's firmware; keep the backups folder if you may want the original values back.
If the Audio page said "The speakers still run their calibration firmware" before you uninstalled,
restart the console: until then they play without their protection.

## What was tested

Version 2.0.0 was tested on an AYANEO 3 OLED with the Ryzen 7 8840U, SteamOS 3.9.8 (kernel 7.2.15) and Decky 4.0.0.
Earlier 1.x releases were tested on AYANEO 3 OLED consoles with the Ryzen 7 8840U and the Ryzen AI 9 HX 370,
on SteamOS 3.9.5. Fan Control needs the kernel's `ayaneo-ec` fan interface and was also tested on SteamOS 3.10.
I tested every module in Gaming Mode, across sleep, restarts, plugin updates and reinstalls, with games
and HDR content, module swaps and TM presses.

I have not tested Bazzite. One owner reported that on Bazzite 44 everything they tried works, except
that Magic Modules stays on "detecting…" ([issue #3](https://github.com/Rayekkk/Ayaneo3Companion/issues/3)).

Power limits, fan control, charging, speaker calibration and display were released only after they
behaved correctly on the device. The fan goes back to automatic on any failure, and hardware writes
that can be read back are checked against the hardware. TDP writes are the exception: `ryzenadj`
reports success by its exit code, and its limits are read back and drift is corrected only where
`ryzenadj --info` works (a kernel with `iomem=relaxed`); Companion still writes them again after
every power-source change and wake. More than 500 automated tests cover Linux and Windows.

Companion controls power, cooling, charging and speaker calibration on your console. It is provided as
is, without warranty (see [LICENSE](../LICENSE)); use it at your own risk.

## How it works

| Area | System interface |
|---|---|
| TDP | Checksum-verified `ryzenadj` writing SPL, SPPT and FPPT; limits read back only where `--info` works |
| CPU Boost / EPP | Kernel CPUFreq controls under sysfs |
| Fan Control | `pwm1` of the `ayaneo-ec` hwmon interface, every value read back |
| Vibration, lighting, TM Guard, buttons, modules | AYANEO's vendor HID protocol; FF Gain through Linux `FF_GAIN` |
| Magic Module power | `ayaneo-ec` sysfs, or the EC directly on older kernels |
| Key bindings | An extension of InputPlumber's `aya7` capability map |
| Charge bypass | The kernel `charge_behaviour` attribute, or the same EC register on older kernels |
| Speakers | CS35L41 tuning files already in SteamOS; calibration in the Cirrus EFI variable |
| OLED | A gamescope display script and gamescope's published EDID copy |

Settings are written atomically with a last-good backup; if neither copy can be read, the
parts that use them stay as they are and the panel explains why and offers **Reset settings**; TDP and Fan
Control have files of their own and go on. Every controller write is confirmed by the
controller's own status report, not by an acknowledgement alone. Background monitors keep TDP,
charge bypass, the controller and FF Gain as saved after startup, sleep, charger changes and
module swaps. Page refreshes pause while Quick Access is hidden.

TM Guard watches the controller's mode. When TM leaves the gamepad mode, it switches back, resets
the gamepad's USB port and reprograms the buttons. With the D-pad held, a switch by command alone would
leave a direction latched as a held arrow key, so then it first cuts the controller's power through the EC
for two seconds. It stops after three such attempts in a row. While TM Guard is on, Steam sees only
InputPlumber's gamepad: the gamepads the controller shows during TM mode are hidden from it.

The updater accepts only this plugin's release ZIP (on **Beta** also a test version's) and checks its SHA-256
digest, paths, sizes and plugin identity before saving it.

## Development

Requires Node.js 24, Python 3.14 (the test scripts) and the Rust toolchain in `backend/rust-toolchain.toml`; the backend is built for
x86_64 musl.

```bash
npm ci --ignore-scripts --no-audit --no-fund
npm run typecheck      # frontend types
npm run test:frontend  # frontend regression suites
npm run test:backend   # the installer, the releases and the panel's calls (Python scripts)
npm run test:rust      # fmt, clippy, tests on Windows, Linux and as root, cargo deny
npm run build          # compile the frontend and the backend
npm run package        # create artifacts/Ayaneo3Companion-<version>.zip
```

Install the result through Decky's **Install plugin from ZIP**. `npm run check` runs all of it. GitHub Actions runs the Rust tests on Linux
only (the aarch64 job is skipped because `plugin.json` lists no aarch64 backend) and checks the frontend and the built ZIP. Locally,
`npm run test:rust` runs the Linux tests, or on Windows in Git Bash the Windows tests and the Linux ones in WSL. Hardware calls are
mocked, so startup, sleep, charger changes, module swaps and the controller still need testing
on an AYANEO 3.

The code shared with my other Decky plugins comes from [DeckyKit-RS](https://github.com/Rayekkk/DeckyKit-RS) at one
tag, named in `package.json`, `backend/Cargo.toml` and `.github/workflows/`.

## Credits

- [Handheld Daemon (HHD)](https://github.com/hhd-dev/hhd) - prior art for the AYANEO 3 controller protocol and module table; no HHD code is included
- [HHD hardware firmware](https://github.com/hhd-dev/hwfirm) - the speaker calibration file, downloaded at runtime
- [RyzenAdj](https://github.com/FlyGoat/RyzenAdj), [InputPlumber](https://github.com/ShadowBlip/InputPlumber), the Linux `ayaneo-ec` driver and [Decky Loader](https://github.com/SteamDeckHomebrew/decky-loader) - the supporting tools and interfaces

Component licenses are recorded in [NOTICE](../NOTICE).
