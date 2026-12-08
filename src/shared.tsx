// SPDX-License-Identifier: BSD-3-Clause
// Helpers shared by the Decky pages: D2 answers and the running app watcher (rows and dialogs are in ui.tsx).
import { watchRunningApp as watch, type GameClient } from "./steamInternals";
import type { Result } from "./result";

/** The state of a D2 answer; a refusal throws its message, as the call rejected before the D2 contract. */
export const unwrap = <T,>(call: Promise<Result<T>>): Promise<T> => call.then(r => {
  if (!r?.ok) throw new Error(r?.error || "Unknown error");
  return r.state as T;
});

// ── Running app watcher (Steam internals: shared steamInternals.ts) ────────────────────

export { runningApp, type RunningApp } from "./steamInternals";
/** The shared watcher, its console warnings tagged with this plugin. */
export const watchRunningApp = (client: GameClient) => watch("ayaneo3companion", client);
