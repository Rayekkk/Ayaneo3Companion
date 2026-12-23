// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
// Copyright (c) 2026 Rayek
// The Notice, Power, Custom limits and More sections of the TDP page (tdp.tsx).

import { ButtonItem, DropdownItem, PanelSection, PanelSectionRow, SliderField } from "@decky/ui";
import { unwrap } from "./shared";
import { confirmAction, detailsRows, infoRow, Switch } from "@rayek/deckykit/frontend/ui";
import {
  absolute, batteryNote, boostRoomNote, drawText, fromAbsolute, limitsText, normalise, offsetMax, ownTuning, powerSummary, PRESET_LABELS,
  PRESET_ORDER, presetNote, resolvedPreset, scopeNote, simpleTuning, sourceNote, tdpNotice, withFppt, withSpl, withSppt,
  type OwnLimits, type PresetKey, type Tuning,
} from "./tdp_model";
import {
  applyTdp, deleteGameProfile, getGameProfile, getSettings, retryHelper, savedTuning, setAdvancedTdpControlCall,
  setGameAcProfile, setGameProfileActive, setPluginEnabled, toMw, type GameProfile,
} from "./tdp_api";
import type { TdpState } from "./tdp_state";


type Scope = "global" | "game" | "game_ac";

// Sections are plain render functions without hooks, called inline by TdpPage:
// the page keeps one element tree and one hook order.

export const noticeSection = (s: TdpState) => {
  const { capsNow, profileError, profilePending, setProfilePending, setProfileError,
    setProfileAttempt } = s;
  const notice = tdpNotice(capsNow);
  return (notice || profileError) && <PanelSection>
    {notice && infoRow(notice[0], notice[1])}
    {profileError && <>
      {infoRow("Could not load profile", profileError)}
      <PanelSectionRow><ButtonItem layout="below" onClick={() => {
        if (profilePending) return;
        setProfilePending(true); setProfileError("");
        setProfileAttempt(attempt => attempt + 1);
      }}>Retry profile</ButtonItem></PanelSectionRow>
    </>}
  </PanelSection>;
};

export const powerSection = (s: TdpState) => {
  const { sameGame, beginOperation, operationCurrent, finishOperation, done, showError, failureFor, clearDraft, dirtyRef,
    draftBaseRef, setDirty, preset, setBatteryPreset, setAcPreset, tuning, setTuning, acTuning, setAcTuning, active, setActive,
    advancedTdpControl, caps, minW, presets, editingAc, setEditingAc, perGame, setPerGame, game,
    acSeparate, setAcSeparate, acOnline, tdpAvailable, enabled, setEnabled, setSavedPreset, savedPreset,
    setSavedAcPreset, savedAcPreset, globalProfile, setGlobalProfile, adoptGlobalSettings, showGameProfile,
    setProfileAttempt, profilePending, profileError, info, cpuBusy, loading, batteryMax,
    cpuBusyOwnersRef, running: backendRunning, scopeRedraw, redrawScope } = s;
  /** Run `proceed` now, or after confirming that the unsaved Custom limits are dropped. */
  const askDiscard = (proceed: () => void) => {
    const discard = () => {
      if (!sameGame()) return; // it changed under the question, and its draft is gone already
      const base = draftBaseRef.current;
      if (base) (base.ac ? setAcTuning : setTuning)(base.tuning);
      if (base?.preset) (base.ac ? setAcPreset : setBatteryPreset)(base.preset);
      clearDraft();
      proceed();
    };
    if (!dirtyRef.current) return discard();
    confirmAction("Discard unsaved changes?", "Your changes to these limits haven't been applied.", "Discard", discard,
      { destructive: true, onCancel: redrawScope });
  };

  // ── Preset handler ────────────────────────────────────────────────────────────
  const handlePresetChange = async (key: PresetKey) => {
    const scope = beginOperation();
    if (!scope) return;
    const prevPreset = preset;
    const prevTuning = tuning, prevAcTuning = acTuning;
    const setSourcePreset = editingAc ? setAcPreset : setBatteryPreset;
    setSourcePreset(key);
    if (key === "custom") {
      // A preset replaces the Custom sliders, so their draft is dropped without asking.
      clearDraft();
      // One's own limits from before a preset come back as a draft; without them the preset's are the start.
      const read: Promise<OwnLimits> = perGame && game
        ? unwrap(getGameProfile(game.appId)).then(gp => editingAc ? gp.ac_profile : gp.profile)
        : unwrap(getSettings());
      const saved = await read.catch(() => null);
      if (!operationCurrent(scope)) return;
      const own = ownTuning(saved, advancedTdpControl, caps, minW);
      // The preset runs until Apply, so giving Custom up goes back to it.
      draftBaseRef.current = { ac: editingAc, tuning: active, preset: prevPreset };
      if (own) {
        dirtyRef.current = true;
        setDirty(true);
        setActive(own);
      } else if (!advancedTdpControl) setActive(simpleTuning(active.spl, caps, minW));
      finishOperation(scope);
      return;
    }

    const vals = presets[key];
    const next = normalise(fromAbsolute(vals.spl, vals.sppt, vals.fppt), caps, minW);
    if (editingAc) setAcTuning(next); else setTuning(next);
    const appId = (perGame && game) ? game.appId : "";
    const a = absolute(next);
    try {
      if (editingAc && appId) {
        const r = await setGameAcProfile(appId, toMw(a.spl), toMw(a.sppt), toMw(a.fppt), acSeparate, key);
        if (!operationCurrent(scope)) return;
        if (!r.ok) throw new Error(r.error || "The preset was not saved.");
        setSavedAcPreset(key);
        done(`${PRESET_LABELS[key]} saved for ${game!.name} on charger.`);
      } else {
        const r = await applyTdp(
          toMw(a.spl), toMw(a.sppt), toMw(a.fppt), appId, key,
          scope.appId);
        if (!operationCurrent(scope)) return;
        if (!r.ok) throw new Error(r.error || "The preset was not applied.");
        if (!appId) setGlobalProfile({ ...a, preset: key });
        else setSavedPreset(key);
        done(appId ? `${PRESET_LABELS[key]} saved for ${game!.name}.` : `${PRESET_LABELS[key]} applied.`);
      }
      // The draft is dropped only once the preset really replaced it.
      clearDraft();
    } catch (e: unknown) {
      if (!operationCurrent(scope)) return;
      setSourcePreset(prevPreset);
      if (editingAc) setAcTuning(prevAcTuning); else setTuning(prevTuning);
      showError("preset", e);
    } finally { finishOperation(scope); }
  };
  // ── Settings for {game} ───────────────────────────────────────────────────────
  const scope: Scope = !perGame ? "global" : acSeparate ? "game_ac" : "game";
  const applyScope = async (next: Scope) => {
    if (!game) return;
    const op = beginOperation(tdpAvailable);
    if (!op) return;
    const app = game;
    try {
      // Without a TDP provider a profile is still turned on or off, for its CPU settings; else the choice only selects
      // which of them to edit.
      if (!tdpAvailable) {
        const stored = await unwrap(getGameProfile(app.appId));
        if (!operationCurrent(op)) return;
        const on = next !== "global";
        if (!stored.exists || (stored.active !== false) === on) { setPerGame(on); return; }
      }
      if (next === "global") {
        const result = await setGameProfileActive(app.appId, false);
        if (!operationCurrent(op)) return;
        if (!result.ok) throw new Error(result.error || "Could not switch to Global settings.");
        setPerGame(false); setAcSeparate(false); setEditingAc(false);
        setSavedPreset(undefined); setSavedAcPreset(undefined);
        const s = await unwrap(getSettings());
        if (!operationCurrent(op)) return;
        adoptGlobalSettings(s);
        done(`${app.name} uses Global settings.`);
        return;
      }
      let profile: GameProfile | null = null;
      if (!perGame) {
        const result = await setGameProfileActive(app.appId, true);
        if (!operationCurrent(op)) return;
        if (!result.ok) throw new Error(result.error || "Could not turn on this game's settings.");
        profile = await unwrap(getGameProfile(app.appId));
        if (!operationCurrent(op)) return;
        if (!profile.exists || !profile.profile) throw new Error("Game profile data is missing or corrupt.");
        showGameProfile(profile);
      }
      const separate = profile ? profile.ac_separate : acSeparate;
      if ((next === "game_ac") !== separate) {
        // Hand the stored charger values back unchanged, so splitting again restores them.
        const stored = profile ?? await unwrap(getGameProfile(app.appId));
        if (!operationCurrent(op)) return;
        if (!stored.exists || !stored.ac_profile) throw new Error("Game profile data is missing or corrupt.");
        const ac = stored.ac_profile;
        const result = await setGameAcProfile(app.appId, ac.spl, ac.sppt, ac.fppt, next === "game_ac", "");
        if (!operationCurrent(op)) return;
        if (!result.ok) throw new Error(result.error || "Could not change the charger settings.");
        const acView = savedTuning(ac, ac.ac_preset, presets, advancedTdpControl, caps, minW);
        setAcSeparate(next === "game_ac");
        setAcTuning(acView.tuning);
        setAcPreset(acView.preset);
        setEditingAc(next === "game_ac" && acOnline);
        setSavedAcPreset(next === "game_ac" ? (ac.ac_preset ?? "") : undefined);
      }
      done(next === "game_ac" ? `${app.name} has separate battery and charger settings.`
        : `Only ${app.name} uses these settings.`);
    } catch (e: unknown) {
      if (!operationCurrent(op)) return;
      showError("scope", e);
      redrawScope();
      // A step may have landed before the failure; show what the backend kept.
      setProfileAttempt(attempt => attempt + 1);
    } finally { finishOperation(op); }
  };

  // ── Enable / disable plugin ───────────────────────────────────────────────────
  const handleEnabledToggle = async (checked: boolean) => {
    // Off also while nothing sets the limits: else they would be set again as soon as something can.
    const op = beginOperation(tdpAvailable);
    if (!op) return;
    try {
      const result = await setPluginEnabled(checked);
      if (!operationCurrent(op)) return;
      if (!result.ok) throw new Error(result.error || "Could not change TDP control.");
      setEnabled(checked);
      done(checked ? "TDP control on." : "TDP control off. The last limits stay until the console restarts.");
    } catch (e: unknown) {
      if (operationCurrent(op)) showError("enabled", e);
    } finally { finishOperation(op); }
  };

  // What runs now: the game's charger values on AC when it has them, else its battery or the global values.
  const running = perGame && acSeparate && acOnline ? acTuning : tuning;
  const runningStored = !perGame ? globalProfile.preset : acSeparate && acOnline ? savedAcPreset : savedPreset;
  const stored = absolute(running);
  const nowKey = resolvedPreset(stored.spl, stored.sppt, stored.fppt, runningStored, presets);
  // The backend names what runs now; without it (older backend) the page's own scope and values stand in.
  const nowLabel = backendRunning ? PRESET_LABELS[backendRunning.preset] : PRESET_LABELS[nowKey];
  const now = backendRunning ?? (nowKey === "custom" ? stored : presets[nowKey as Exclude<PresetKey, "custom">]);
  const runningOwner = backendRunning ? backendRunning.game : perGame;
  const enableDescription = failureFor("enabled") ?? (enabled && (profilePending || profileError) ? "Reading profile…"
    : enabled && !tdpAvailable ? "On · Companion can't set the limits now."
    : powerSummary(enabled, runningOwner && game ? game.name : "Global", nowLabel, now,
      info?.ok ? info.values?.package_draw : null));
  // for the half that runs on battery
  const held = editingAc || acOnline && !(perGame && acSeparate) ? "" : batteryNote(absolute(active), batteryMax);
  const presetText = presetNote(preset, presets);
  const presetDescription = failureFor("preset") ?? (held ? `${presetText.replace(/\.$/, "")}. ${held}` : presetText);
  const scopeDescription = !game ? "" : failureFor("scope") ?? scopeNote(scope === "game_ac" ? "charger" : scope, game.name);
  const sourceDescription = sourceNote(acOnline, editingAc);

  return (
    <PanelSection title="Power">
      <PanelSectionRow>
        <Switch
          label="Enable TDP control"
          description={enableDescription}
          checked={enabled}
          disabled={cpuBusy || loading || !tdpAvailable && !enabled}
          onChange={handleEnabledToggle}
        />
      </PanelSectionRow>
      {enabled && game && <PanelSectionRow>
        <DropdownItem
          key={scopeRedraw}
          label={`Settings for ${game.name}`}
          description={scopeDescription}
          selectedOption={scope}
          rgOptions={[{ data: "global", label: "Global" }, { data: "game", label: "This game" },
            { data: "game_ac", label: "This game + charger" }]}
          disabled={cpuBusy || loading}
          onChange={option => { if (option.data !== scope && !cpuBusyOwnersRef.current.size) askDiscard(() => void applyScope(option.data)); }}
        />
      </PanelSectionRow>}
      {enabled && game && perGame && acSeparate && <PanelSectionRow>
        <DropdownItem
          key={scopeRedraw}
          label="Edit settings for"
          description={sourceDescription}
          selectedOption={editingAc ? "charger" : "battery"}
          rgOptions={[{ data: "battery", label: "Battery" }, { data: "charger", label: "Charger" }]}
          disabled={cpuBusy || loading}
          onChange={option => {
            if ((option.data === "charger") === editingAc || cpuBusyOwnersRef.current.size) return;
            askDiscard(() => { if (!cpuBusyOwnersRef.current.size) setEditingAc(option.data === "charger"); });
          }}
        />
      </PanelSectionRow>}
      {enabled && PRESET_ORDER.map(key => (
        <PanelSectionRow key={key}>
          <ButtonItem
            layout="below"
            description={preset === key ? presetDescription : undefined}
            disabled={cpuBusy || preset === key || loading || !tdpAvailable}
            onClick={() => void handlePresetChange(key)}
          >
            {preset === key ? `> ${PRESET_LABELS[key]}` : PRESET_LABELS[key]}
          </ButtonItem>
        </PanelSectionRow>
      ))}
    </PanelSection>
  );
};

export const customLimitsSection = (s: TdpState) => {
  const { beginOperation, operationCurrent, finishOperation, done, showError, failureFor, clearDraft, dirty,
    setDirty, dirtyRef, draftBaseRef, active, setActive, caps, minW, advancedTdpControl, loading,
    tdpAvailable, cpuBusy, operationLoading, editingAc, perGame, game, acSeparate, setTuning, setAcTuning, setSavedPreset,
    setSavedAcPreset, setGlobalProfile } = s;
  const om      = offsetMax(active.spl, caps);
  const editActive = (next: Tuning) => {
    draftBaseRef.current ??= { ac: editingAc, tuning: active };
    dirtyRef.current = true;
    setDirty(true);
    setActive(next);
  };
  const handlers = {
    onSpl: (v: number) => editActive(withSpl(active, v, caps, minW)),
    onSppt: (v: number) => editActive(withSppt(active, v, caps)),
    onFppt: (v: number) => editActive(withFppt(active, v, caps)),
  };

  // ── Apply (Custom mode only) ──────────────────────────────────────────────────
  const apply = async () => {
    const op = beginOperation();
    if (!op) return;
    const appId = (perGame && game) ? game.appId : "";
    const target = advancedTdpControl ? active : simpleTuning(active.spl, caps, minW);
    const a = absolute(target);
    try {
      if (editingAc && appId) {
        const r = await setGameAcProfile(appId, toMw(a.spl), toMw(a.sppt), toMw(a.fppt), acSeparate, "custom");
        if (!operationCurrent(op)) return;
        if (!r.ok) throw new Error(r.error || "The limits were not saved.");
        setAcTuning(target);
        setSavedAcPreset("custom");
        clearDraft();
        done(`Saved for ${game!.name} on charger.`);
      } else {
        const r = await applyTdp(
          toMw(a.spl), toMw(a.sppt), toMw(a.fppt), appId, "custom",
          op.appId);
        if (!operationCurrent(op)) return;
        if (!r.ok) throw new Error(r.error || "The limits were not applied.");
        setTuning(target);
        if (!appId) setGlobalProfile({ ...a, preset: "custom" });
        else setSavedPreset("custom");
        clearDraft();
        done(appId ? `Saved for ${game!.name}.` : "Custom limits applied.");
      }
    } catch (e: unknown) {
      if (operationCurrent(op)) showError("apply", e);
    } finally { finishOperation(op); }
  };

  return (
    <PanelSection title={`Custom limits${dirty ? " · unsaved" : ""}`}>
      <PanelSectionRow>
        <SliderField
          label={`Sustained power · ${active.spl} W`}
          value={active.spl} min={minW} max={caps.spl} step={1}
          disabled={loading || !tdpAvailable}
          onChange={advancedTdpControl ? handlers.onSpl
            : (value) => editActive(simpleTuning(value, caps, minW))}
          description={advancedTdpControl ? undefined : "Boost follows automatically."}
        />
      </PanelSectionRow>
      {advancedTdpControl && <>
      <PanelSectionRow>
        <SliderField
          label={`Slow boost · +${active.spptOff} W`}
          value={active.spptOff} min={0} max={om.sppt || 1} step={1}
          disabled={om.sppt === 0 || loading || !tdpAvailable}
          onChange={handlers.onSppt}
          description={boostRoomNote(active.spl, active.spptOff, om.sppt)}
        />
      </PanelSectionRow>
      <PanelSectionRow>
        <SliderField
          label={`Fast boost · +${active.fpptOff} W`}
          value={active.fpptOff} min={0} max={om.fppt || 1} step={1}
          disabled={om.fppt === 0 || loading || !tdpAvailable}
          onChange={handlers.onFppt}
          description={boostRoomNote(active.spl, active.fpptOff, om.fppt)}
        />
      </PanelSectionRow>
      </>}
      <PanelSectionRow>
        <ButtonItem layout="below" onClick={apply} disabled={cpuBusy || loading || !tdpAvailable}
          description={failureFor("apply") ?? (dirty ? "Unsaved changes" : undefined)}>
          {operationLoading ? "Applying…"
            : editingAc && game ? `Apply for ${game.name} on charger`
            : perGame && game ? `Apply for ${game.name}`
            : "Apply"}
        </ButtonItem>
      </PanelSectionRow>
    </PanelSection>
  );
};

export const moreSection = (s: TdpState) => {
  const { beginOperation, operationCurrent, finishOperation, done, showError, failureFor, clearDraft, draftBaseRef, dirtyRef, setBatteryPreset, setAcPreset, setFailure,
    readCaps, adoptCaps, capsNow, advancedTdpControl, setAdvancedTdpControl,
    caps, minW, presets, setTuning, setAcTuning, perGame,
    setPerGame, setProfileExists, profileExists, setAcSeparate, setEditingAc, game, enabled,
    setSavedPreset, setSavedAcPreset, setGlobalProfile,
    adoptGlobalSettings, loading, tdpAvailable, cpuBusy, operationLoading, details, setDetails, info, cpuNote } = s;
  const deleteProfile = async () => {
    if (!game) return;
    const op = beginOperation(tdpAvailable);
    if (!op) return;
    const app = game;
    try {
      const deleted = await deleteGameProfile(app.appId);
      if (!operationCurrent(op)) return;
      if (!deleted.ok) throw new Error(deleted.error || "Could not delete the profile.");
      setPerGame(false); setProfileExists(false); setAcSeparate(false); setEditingAc(false);
      setSavedPreset(undefined); setSavedAcPreset(undefined);
      const s = await unwrap(getSettings());
      if (!operationCurrent(op)) return;
      adoptGlobalSettings(s);
      done(`Profile for ${app.name} deleted.`);
    } catch (e: unknown) {
      if (operationCurrent(op)) showError("delete", e);
    } finally { finishOperation(op); }
  };

  const handleAdvancedTdpControlToggle = async (checked: boolean) => {
    const op = beginOperation();
    if (!op) return;
    try {
    try {
      const result = await setAdvancedTdpControlCall(checked);
      if (!operationCurrent(op)) return;
      if (!result.ok) throw new Error(result.error || "Could not change Separate boost limits.");
      setAdvancedTdpControl(checked);
      setFailure(null);
    } catch (error) {
      if (operationCurrent(op)) showError("advanced", error);
      return;
    }
    try {
      // A saved Custom limit is redrawn as the one-slider target the backend applies in its place;
      // an unsaved draft is not stored, so only the backend's saved values may fill the editor.
      const settings = await unwrap(getSettings());
      if (!operationCurrent(op)) return;
      const global = savedTuning(settings, settings.active_preset, presets, checked, caps, minW);
      let profileView: { tuning: Tuning; acTuning: Tuning } | null = null;
      if (perGame && game) {
        const profile = await unwrap(getGameProfile(game.appId));
        if (!operationCurrent(op)) return;
        if (profile.exists) {
          const p = profile.profile, ac = profile.ac_profile;
          profileView = {
            tuning: savedTuning(p, p.preset, presets, checked, caps, minW).tuning,
            acTuning: savedTuning(ac, ac.ac_preset, presets, checked, caps, minW).tuning,
          };
        }
      }
      setGlobalProfile({ ...absolute(global.tuning), preset: settings.active_preset || undefined });
      if (profileView) {
        setTuning(profileView.tuning);
        setAcTuning(profileView.acTuning);
      } else if (!perGame || !game) {
        setTuning(global.tuning);
      }
      // A dropped draft gives way to what runs; Custom that was only picked stays open with its new sliders.
      const base = draftBaseRef.current, dropped = dirtyRef.current;
      clearDraft();
      if (base?.preset && dropped) (base.ac ? setAcPreset : setBatteryPreset)(base.preset);
      else if (base?.preset) draftBaseRef.current = base;
    } catch (error) {
      if (operationCurrent(op)) showError("advanced", error);
    }
    } finally { finishOperation(op); }
  };

  const handleHelperRetry = async () => {
    const op = beginOperation(false, false);
    if (!op) return;
    try {
      const result = await retryHelper();
      if (!operationCurrent(op)) return;
      if (!result.ok) throw new Error(result.error || "Retry failed");
      const c = await readCaps();
      if (operationCurrent(op)) { adoptCaps(c); setFailure(null); }
    } catch (error) {
      if (operationCurrent(op)) showError("helper", error);
    } finally { finishOperation(op); }
  };

  return (
    <PanelSection title="More">
      <PanelSectionRow>
        <Switch
          label="Separate boost limits"
          description={failureFor("advanced") ?? "Set slow and fast boost yourself in Custom."}
          checked={advancedTdpControl}
          disabled={cpuBusy || loading || !tdpAvailable}
          onChange={handleAdvancedTdpControlToggle}
        />
      </PanelSectionRow>
      {enabled && game && profileExists && <PanelSectionRow>
        <ButtonItem layout="below" disabled={cpuBusy || loading} description={failureFor("delete")}
          onClick={() => confirmAction(`Delete profile for ${game.name}?`,
            `Its power, CPU Boost and energy settings are removed. ${game.name} will use Global settings.`,
            "Delete", () => void deleteProfile(), { destructive: true })}>
          {`Delete profile for ${game.name}`}
        </ButtonItem>
      </PanelSectionRow>}
      {capsNow.helperRetryAvailable && <PanelSectionRow>
        <ButtonItem layout="below" disabled={operationLoading} description={failureFor("helper")}
          onClick={handleHelperRetry}>Retry helper download</ButtonItem>
      </PanelSectionRow>}
      {detailsRows(details, () => setDetails(value => !value), [
        // The kernel lets RyzenAdj read the limits back only with iomem=relaxed.
        ...(capsNow.readback ? [["Limits now", limitsText(info)] as [string, string]] : []),
        ["Package power", drawText(info)],
        ["Set by", "RyzenAdj"],
        ...(cpuNote ? [["CPU energy", cpuNote] as [string, string]] : []),
      ])}
    </PanelSection>
  );
};
