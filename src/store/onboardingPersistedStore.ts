/**
 * File-backed onboarding state store.
 *
 * Persists onboarding flags to
 * `~/Library/Application Support/eu.jyrkki.Klaar/onboarding-state.json`
 * (Tauri's `BaseDirectory::AppData` resolves under the bundle identifier from
 * `tauri.conf.json`, NOT the product name — common gotcha when QA-ing) via
 * the `read_onboarding_state` / `write_onboarding_state` Tauri IPCs (which mirror
 * the `read_update_cache` / `write_update_cache` shape — no `tauri-plugin-fs`
 * dependency).
 *
 * Two keys:
 *   - `rebootPending` is owned by the backend: `get_reboot_pending` decides
 *     it (and clears it after a real reboot), `mark_reboot_pending` sets it,
 *     and both keep the engine's start gate in step. This module never reads
 *     or computes it; read-modify-write of the other key passes it through.
 *   - `pendingPostInstallApps` is read and written here.
 *
 * **Failure policy:** every operation fails closed in a way that does not
 * resurrect a stale reboot-pending state.
 *   - Corrupt JSON or read error → treat as empty AND clear the file so the
 *     next launch starts cleanly (the backend does the same for
 *     `get_reboot_pending`).
 *   - Write failures → logged via `console.warn`; the store falls back to
 *     "best effort", matching `updateCheck.ts`.
 */

import { invoke } from "@tauri-apps/api/core";

// ────────────────────────────────────────────────────────────────────────────
// On-disk schema (must stay in sync with Rust `OnboardingPersistedState`)
// ────────────────────────────────────────────────────────────────────────────

interface RebootPendingRecord {
  /**
   * Always `true` when the field is present. Reserved for forward-compat
   * (e.g., a future `false`-with-reason state) without breaking older builds.
   */
  value: true;
  /**
   * `kern.boottime.tv_sec` when reboot-pending was last set. Compared
   * by the backend against a fresh reading to detect actual reboots.
   */
  bootTimestamp: number;
}

interface OneShotFlagRecord {
  value: true;
}

export interface OnboardingPersistedState {
  rebootPending?: RebootPendingRecord;
  /**
   * Set on first-install success (alongside `rebootPending`); cleared by the
   * user clicking Done on the conferencing-apps screen. Survives the post-
   * install reboot — that's the whole point — so the gate can route the user
   * through the screen exactly once after they come back from rebooting.
   *
   * Not set on the update path (`MIN_DRIVER_VERSION` gate); repeat users
   * already configured their conferencing apps the first time around.
   */
  pendingPostInstallApps?: OneShotFlagRecord;
}

// ────────────────────────────────────────────────────────────────────────────
// Internal helpers
// ────────────────────────────────────────────────────────────────────────────

/**
 * Read the on-disk state. Returns an empty object when:
 *   - the file does not exist (fresh install / never written), OR
 *   - the file is corrupt — in which case the file is also wiped so
 *     subsequent reads start cleanly.
 */
async function readState(): Promise<OnboardingPersistedState> {
  try {
    const state = await invoke<OnboardingPersistedState | null>(
      "read_onboarding_state",
    );
    return state ?? {};
  } catch (e) {
    // Most likely cause: malformed JSON on disk. Wipe and start fresh so we
    // don't keep returning a confusing error every gate evaluation.
    console.warn(
      "[onboardingPersistedStore] read_onboarding_state failed, clearing:",
      e,
    );
    try {
      await invoke("write_onboarding_state", { state: {} });
    } catch (clearErr) {
      console.warn(
        "[onboardingPersistedStore] failed to clear corrupt state:",
        clearErr,
      );
    }
    return {};
  }
}

async function writeState(state: OnboardingPersistedState): Promise<void> {
  try {
    await invoke("write_onboarding_state", { state });
  } catch (e) {
    console.warn(
      "[onboardingPersistedStore] write_onboarding_state failed:",
      e,
    );
  }
}

// ────────────────────────────────────────────────────────────────────────────
// Public API
// ────────────────────────────────────────────────────────────────────────────

/**
 * Whether a driver install or update is still waiting for a reboot. Decided
 * by the backend, which also clears the flag once the Mac has rebooted and
 * keeps the engine's start gate in step with the answer.
 */
export async function getRebootPending(): Promise<boolean> {
  return invoke<boolean>("get_reboot_pending");
}

/**
 * Record that a reboot is pending (after a driver install or update, and
 * again when the user picks Later). The backend stamps it with the current
 * boot so a real reboot clears it, and blocks the engine. Idempotent; a
 * failure is logged and otherwise ignored.
 */
export async function setRebootPending(): Promise<void> {
  try {
    await invoke("mark_reboot_pending");
  } catch (e) {
    console.warn("[onboardingPersistedStore] mark_reboot_pending failed:", e);
  }
}

/**
 * Returns `true` when a fresh install has completed and the user has not yet
 * acknowledged the post-install conferencing-apps screen. Survives reboot —
 * the whole reason this exists is to fire the screen *after* the post-install
 * reboot, since `rebootPending` itself blocks the gate from reaching main UI.
 *
 * Unlike `rebootPending`, this flag has no boot-timestamp self-clear: it
 * is cleared exclusively by the user clicking Done.
 */
export async function getPendingPostInstallApps(): Promise<boolean> {
  const state = await readState();
  return state.pendingPostInstallApps?.value === true;
}

/**
 * Persist the post-install-apps one-shot flag. Called from
 * `OnboardingSurface.handleInstallSuccess` *only* on the first-install path,
 * not on driver-version updates.
 */
export async function setPendingPostInstallApps(): Promise<void> {
  const state = await readState();
  await writeState({
    ...state,
    pendingPostInstallApps: { value: true },
  });
}

/**
 * Clear the post-install-apps flag. Called when the user clicks Done on the
 * conferencing-apps screen. Idempotent — safe to call when the flag is absent.
 */
export async function clearPendingPostInstallApps(): Promise<void> {
  const state = await readState();
  if (!state.pendingPostInstallApps) return;
  const { pendingPostInstallApps: _omit, ...rest } = state;
  void _omit;
  await writeState(rest);
}
