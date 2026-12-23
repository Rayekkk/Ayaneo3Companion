// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
// Copyright (c) 2026 Rayek
// TDP Control page adapted from LegionGo2Companion (https://github.com/Rayekkk/LeGoTDP):
// RyzenAdj is the only writer on the AYANEO 3, so there is no Extras range and no battery preset table.

import { FC, useEffect } from "react";
import { PanelSection, PanelSectionRow } from "@decky/ui";
import { ActionButton, confirmAction, notify, statusPlaceholder } from "@rayek/deckykit/frontend/ui";
import { settle } from "@rayek/deckykit/frontend/result";
import { CpuPowerControlsSection } from "./tdp_cpu";
import { customLimitsSection, moreSection, noticeSection, powerSection } from "./tdp_sections";
import { resetTdpSettings } from "./tdp_api";
import { useTdpState } from "./tdp_state";
import { AppWatcher } from "./tdp_watcher";

export const TdpPage: FC<{ visible?: boolean; guardLeave?: (check: (() => string | null) | null) => void }> =
  ({ visible: tabShown = true, guardLeave }) => {
  const s = useTdpState(tabShown);
  // Leaving the page with Custom limits not applied asks first (index.tsx).
  useEffect(() => {
    guardLeave?.(() => s.dirtyRef.current ? "Your Custom limit changes haven't been applied and are lost. The applied limits stay." : null);
    return () => guardLeave?.(null);
  }, []);
  const { ready, setupErr, initialize, enabled, preset, profilePending, profileError, game, perGame,
    acSeparate, editingAc, acOnline, onCpuBusyChange, setCpuNote } = s;

  // The error shows as soon as one read fails, also while others still run; initialize() ignores a click meanwhile.
  if (!ready) {
    const placeholder = statusPlaceholder({ label: "TDP status unavailable", error: setupErr, onRetry: () => void initialize() });
    if (!s.settingsLost) return placeholder;
    // The dialog hides the panel, so the outcome is a toast.
    const reset = () => confirmAction("Reset TDP settings?",
      "Power limits, CPU settings and game profiles return to their defaults, and TDP control stays off until you turn it on. The damaged file stays in the settings folder.",
      "Reset", () => void settle(resetTdpSettings()).then(result => {
        notify("TDP", result.ok ? "TDP settings were reset." : result.error || "TDP settings could not be reset.");
        void initialize();
      }), { destructive: true });
    return <>{placeholder}<PanelSection><PanelSectionRow><ActionButton onClick={reset}>Reset TDP settings</ActionButton></PanelSectionRow></PanelSection></>;
  }

  return (
    <>
      {noticeSection(s)}

      {powerSection(s)}

      {enabled && preset === "custom" && customLimitsSection(s)}

      {!profilePending && !profileError && <CpuPowerControlsSection
        key={`${enabled}:${game?.appId ?? ""}:${perGame}:${acSeparate && editingAc}`}
        appId={enabled && perGame && game ? game.appId : ""}
        acProfile={!!(enabled && perGame && game && acSeparate && editingAc)}
        expectedAppId={game?.appId ?? ""}
        powerSource={acOnline}
        onBusyChange={onCpuBusyChange}
        onCompatibilityNote={setCpuNote}
        pageBusy={s.loading}
      />}

      {moreSection(s)}
    </>
  );
};

// ── Plugin entry point ─────────────────────────────────────────────────────────

export const startTdpWatcher = () => AppWatcher.start();
export const stopTdpWatcher = () => AppWatcher.stop();
