// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
// Copyright (c) 2026 Rayek

import { PanelSection, PanelSectionRow, SliderField, Spinner } from "@decky/ui";
import { FC } from "react";
import type { BatteryStatus, State, Vibration } from "./model";
import { StackedAction } from "./sections";
import { infoRow, Switch } from "@rayek/deckykit/frontend/ui";

const titleCase = (value: string) => value ? value[0].toUpperCase() + value.slice(1) : value;
const formatDuration = (seconds: number): string => {
  const minutes = Math.max(1, Math.round(seconds / 60));
  const hours = Math.floor(minutes / 60);
  const remainder = minutes % 60;
  if (!hours) return `${minutes} min`;
  return remainder ? `${hours} hr ${remainder} min` : `${hours} hr`;
};
const vibrationLevels: Vibration[] = ["off", "low", "medium", "high"];
export const controllerUnavailable = (state: State) =>
  state.controller_error ? infoRow("Controller control unavailable", state.controller_error)
    : state.controller_supported !== false ? null
    : state.modules_connected && !state.modules_reconnecting ? infoRow("Controller restarting", "This takes a few seconds.")
    : infoRow("Controller disconnected", "Insert both modules. If they are already in, press Reset on the Magic Modules page on the touchscreen.");

export const VibrationPage: FC<{
  state: State;
  busy: boolean;
  testing: boolean;
  onLevel(value: number): void;
  onGain(value: number): void;
  onTest(): void;
}> = ({ state, busy, testing, onLevel, onGain, onTest }) => <PanelSection title="Vibration">
  {controllerUnavailable(state)}
  <PanelSectionRow><SliderField label={`Firmware strength · ${titleCase(state.controller.vibration)}`} disabled={busy || state.controller_supported === false} description="Off · Low · Medium · High" value={vibrationLevels.indexOf(state.controller.vibration)} min={0} max={3} step={1} notchCount={4} notchTicksVisible validValues="steps" minimumDpadGranularity={1} showValue={false} onChange={onLevel} /></PanelSectionRow>
  <PanelSectionRow><SliderField label="FF Gain" description="Scales force-feedback effects from games and vibration tests." value={state.controller.ff_gain} min={0} max={100} step={10} notchCount={11} notchTicksVisible validValues="steps" minimumDpadGranularity={10} showValue valueSuffix="%" onChange={onGain} disabled={busy} /></PanelSectionRow>
  <StackedAction title="Test vibration" description="Play a short 500 ms rumble pulse." disabled={busy || state.controller.vibration === "off" || state.controller.ff_gain === 0} onClick={onTest}>{testing ? <Spinner /> : "Test"}</StackedAction>
  {infoRow("Two-stage control", "Firmware strength selects the controller's base level; FF Gain scales Linux force-feedback effects from 0 to 100%.")}
</PanelSection>;

export const BatteryPage: FC<{
  state: State;
  battery: BatteryStatus | null;
  error: string;
  busy: boolean;
  onBypass(enabled: boolean): Promise<unknown>;
}> = ({ state, battery, error, busy, onBypass }) => <>
  <PanelSection title="Battery status">
    {!battery
      ? (error ? infoRow("Battery status unavailable", `${error} Retrying automatically.`) : <PanelSectionRow><Spinner /></PanelSectionRow>)
      : infoRow(
          battery.available ? `${battery.percent == null ? "Battery" : `${battery.percent}%`} · ${battery.status}` : "Battery unavailable",
          battery.seconds_to_full != null
            ? `Estimated time to full: ${formatDuration(battery.seconds_to_full)}${battery.power_w == null ? "" : ` · ${battery.power_w.toFixed(1)} W net charge`}`
            : battery.status.toLowerCase() === "charging" ? "Calculating the charging estimate…"
            : battery.status.toLowerCase() === "full" ? "The battery is fully charged."
            : state.charge_bypass_supported && state.charge_bypass ? battery.status.toLowerCase() === "discharging"
              ? "The battery will not charge while Bypass charging is on." : "Not charging because Bypass charging is on."
            : "Time to full is shown while the battery is charging.")}
    {battery && error && infoRow("Battery refresh failed", `${error} Showing the last confirmed battery values. Retrying automatically.`)}
  </PanelSection>
  <PanelSection title="Charge control">
    <PanelSectionRow><Switch label="Bypass charging" description={state.charge_bypass_supported ? "Power the console from the charger without charging the battery." : "AYANEO charge control is not exposed by the current system."} checked={state.charge_bypass} disabled={busy || !state.charge_bypass_supported} onChange={onBypass} /></PanelSectionRow>
    {state.charge_bypass_supported && (state.charge_bypass
      ? infoRow("Bypass active", "While plugged in, the charger powers the console and the battery does not charge.")
      : infoRow("Automatic charging", "The battery charges normally."))}
  </PanelSection>
</>;

const moduleId = (code: number | null) => code == null ? "" : `Module ID 0x${code.toString(16).toUpperCase().padStart(2, "0")}`;

export const MagicModulesPage: FC<{
  state: State;
  busy: boolean;
  pending: boolean;
  onEject(side: "left" | "right" | "both"): void;
  onReset(): void;
}> = ({ state, busy, pending, onEject, onReset }) => <>
  {state.controller_error && controllerUnavailable(state)}
  <PanelSection title="Installed modules">
    {infoRow(`Left · ${state.module_left.label}`, [state.module_left.layout, moduleId(state.module_left.code)].filter(Boolean).join(" · "))}
    {infoRow(`Right · ${state.module_right.label}`, [state.module_right.layout, moduleId(state.module_right.code)].filter(Boolean).join(" · "))}
  </PanelSection>
  <PanelSection title="Controller eject">
    {infoRow(state.modules_reconnecting ? "Waiting for both modules" : state.modules_connected ? "Both modules connected" : "Module disconnected",
      state.modules_reconnecting ? "Insert both modules. If they are already in, press Reset below on the touchscreen."
        : "After ejection, insert both modules to initialize the controller again.")}
    {(["left", "right", "both"] as const).map(side => <StackedAction key={side} title={`Eject ${side}`} description={side === "both" ? "Release both controller modules." : `Release the ${side} controller module.`} disabled={busy || state.modules_reconnecting || !state.module_eject_supported} onClick={() => onEject(side)}>{pending ? <Spinner /> : "Eject"}</StackedAction>)}
  </PanelSection>
  <PanelSection title="Recovery">
    <StackedAction title="Reset Magic Modules" description="Reinitialize both modules and restore lighting, vibration, FF Gain and rear-button mappings." disabled={busy || !state.modules_connected || !state.module_reset_supported} onClick={onReset}>{pending ? <Spinner /> : "Reset"}</StackedAction>
  </PanelSection>
</>;

export const AudioPage: FC<{
  state: State;
  busy: boolean;
  pending: boolean;
  onEnabled(enabled: boolean): Promise<unknown>;
  onReapply(): void;
  onRecalibrate(): void;
}> = ({ state, busy, pending, onEnabled, onReapply, onRecalibrate }) => <>
  <PanelSection title="Smart amp tuning">
    <PanelSectionRow><Switch label="AYANEO speaker tuning" description={state.audio_fix_supported ? "Load the official AYANEO 3 profile for both CS35L41 smart amplifiers." : state.audio_profile === "Checking" || state.audio_profile === "Pending" ? "Waiting for the SteamOS speaker controls." : "The required SteamOS firmware or CS35L41 controls are unavailable."} checked={state.audio_fix_enabled} disabled={busy || !state.audio_fix_supported} onChange={onEnabled} /></PanelSectionRow>
    {infoRow(state.audio_fix_installed ? state.audio_profile : state.audio_profile === "Pending" ? "Applying…" : "Not applied",
      state.audio_fix_error || (state.audio_profile === "AYANEO v0.65" ? "Both speaker DSPs use the device-specific v0.65 tuning."
        : state.audio_profile === "Pending" || state.audio_profile === "Checking" ? "Waiting to verify the speaker profile."
        : state.audio_fix_installed ? "Tuning is installed, but the active speaker profile has not been confirmed."
        : "SteamOS is using the generic Cirrus speaker profile."))}
    <StackedAction title="Reapply audio fix" description="Reload the tuning if audio was reset by the system." disabled={busy || !state.audio_fix_enabled || !state.audio_fix_supported} onClick={onReapply}>{pending ? <Spinner /> : "Apply"}</StackedAction>
  </PanelSection>
  {state.audio_calibration_available && <PanelSection title="Speaker calibration">
    {infoRow(state.audio_calibration_last || "Factory calibration active", "Measures both speakers, checks the result and saves it in the console. The previous calibration is backed up first.")}
    <StackedAction title="Recalibrate audio" description="Let the console cool to room temperature and stop all sound first. Measuring both speakers takes a few seconds." disabled={busy} onClick={onRecalibrate}>{pending ? <Spinner /> : "Start"}</StackedAction>
  </PanelSection>}
</>;

export const ButtonsPage: FC<{
  state: State;
  busy: boolean;
  onButtonFix(enabled: boolean): Promise<unknown>;
  onTmGuard(enabled: boolean): Promise<unknown>;
}> = ({ state, busy, onButtonFix, onTmGuard }) => <PanelSection title="Controller buttons">
  {controllerUnavailable(state)}
  <PanelSectionRow><Switch label="Fix key binding" description="Make LC1/RC1 work next to LC/RC as four separate buttons. Menu/QAM variants are detected automatically. The controller briefly disconnects while this changes." checked={state.button_fix_installed} disabled={busy || state.controller_supported === false} onChange={onButtonFix} /></PanelSectionRow>
  <PanelSectionRow><Switch label="TM Guard" description="Return the controller to gamepad mode after an accidental TM press. It does not respond for about five seconds meanwhile." checked={state.tm_guard_enabled} disabled={busy} onChange={onTmGuard} /></PanelSectionRow>
  {infoRow(state.tm_guard_status, state.tm_guard_recoveries ? `Recovered ${state.tm_guard_recoveries} TM mode change${state.tm_guard_recoveries === 1 ? "" : "s"} since plugin start.` : "The physical TM button remains available when TM Guard is disabled.")}
</PanelSection>;

/** SteamOS's own profile needs no file; Companion's may be gone or replaced although the fix was turned on. */
const displayFixOn = (state: State) => state.screen_native ? Boolean(state.screen_fix_enabled) : state.screen_installed;

export const DisplayPage: FC<{
  state: State;
  busy: boolean;
  onChange(enabled: boolean): Promise<unknown>;
  onRestart(): void;
}> = ({ state, busy, onChange, onRestart }) => <PanelSection title="Display definition">
  {state.screen_native
    ? infoRow("SteamOS display profile in use", "SteamOS now ships its own AYANEO 3 definition, so Companion's is not installed. The HDR peak fix stays on while this switch is on.")
    : null}
  <PanelSectionRow><Switch label="Install display definition" description={state.screen_conflict ? "Another display definition is installed. Turning this on replaces it, after asking you." : "Install the AYANEO 3 OLED HDR, color and 60/90/120/144 Hz gamescope definition with Gamma 2.2 output. It is kept across SteamOS updates."} checked={displayFixOn(state)} disabled={busy} onChange={onChange} /></PanelSectionRow>
  {state.edid_patched ? infoRow("HDR brightness corrected", `Games see AYANEO's advertised ${state.edid_game_nits}-nit maximum.`)
    : !displayFixOn(state) ? infoRow("HDR brightness fix off", `${state.edid_game_nits ? `Games see a ${state.edid_game_nits}-nit maximum. ` : ""}Turn the switch on to give games AYANEO's 800 nits on the built-in screen.`)
    : state.edid_game_nits ? infoRow("HDR brightness not corrected", `Games see a ${state.edid_game_nits}-nit maximum. The fix is only for the built-in screen, where it takes a few seconds.`)
    : infoRow("Checking HDR brightness", "Waiting for the display information from Gaming Mode.")}
  {state.screen_restart_needed && <StackedAction title="Restart Gaming Mode" description="gamescope loads display definitions only when it starts. Running games close and Steam restarts." disabled={busy} onClick={onRestart}>Restart</StackedAction>}
</PanelSection>;
