import { create } from "zustand";
import { invoke } from "@tauri-apps/api/core";
import type { AllDspParams } from "@/generated/ipc/AllDspParams";
import type { ProfileSummary } from "@/generated/ipc/ProfileSummary";
import type { RestoreSessionResult } from "@/generated/ipc/RestoreSessionResult";
import { useDspStore, type DspState } from "./dspStore";
import { useEngineStore, toEngineError, type EngineError } from "./engineStore";

/**
 * The engine error a restore result should surface, given the error already
 * shown (e.g. `driver_missing` from the device load that precedes restore).
 * A failed start wins; otherwise a saved mic that is not connected yet shows
 * as disconnected — unless another error is already showing — and the
 * devices-changed auto-reconnect clears it once the mic appears.
 */
function restoreEngineError(result: RestoreSessionResult, current: EngineError): EngineError {
  if (result.engineStartError) {
    return toEngineError(result.engineStartError);
  }
  if (result.inputDeviceMissing && !current) {
    return { type: "device_disconnected" };
  }
  return current;
}

// ── Store shape ──────────────────────────────────────────────────────────

interface ProfileState {
  profiles: ProfileSummary[];
  activeProfileId: string | null;
  activeProfileName: string | null;
  autoLaunch: boolean;
  isLoading: boolean;
  /** Non-null when a profile operation (save/load/delete/update) fails. */
  profileError: string | null;
}

interface ProfileActions {
  fetchProfiles: () => Promise<void>;
  loadProfile: (id: string) => Promise<void>;
  saveProfile: (name: string) => Promise<void>;
  updateProfile: (id: string) => Promise<void>;
  deleteProfile: (id: string) => Promise<void>;
  setAutoLaunch: (enabled: boolean) => Promise<void>;
  restoreSession: () => Promise<RestoreSessionResult>;
  clearProfileError: () => void;
}

type ProfileStore = ProfileState & ProfileActions;

// ── Helper: convert AllDspParams from Rust to DspState for the dspStore ──

/** The store names the de-esser times as `set_param` does; the rest is as loaded. */
function allParamsToDspState({ deEsser, ...rest }: AllDspParams): DspState {
  const { attackMs, releaseMs, ...deEsserRest } = deEsser;
  return { ...rest, deEsser: { ...deEsserRest, attack: attackMs, release: releaseMs } };
}

// ── Store ────────────────────────────────────────────────────────────────

/** Extract a human-readable message from an IPC error (string or Error object). */
function extractError(err: unknown): string {
  if (typeof err === "string") return err;
  if (err instanceof Error) return err.message;
  return String(err);
}

export const useProfileStore = create<ProfileStore>((set, get) => ({
  profiles: [],
  activeProfileId: null,
  activeProfileName: null,
  autoLaunch: false,
  isLoading: false,
  profileError: null,

  clearProfileError: () => set({ profileError: null }),

  fetchProfiles: async () => {
    try {
      const profiles = await invoke<ProfileSummary[]>("list_profiles");
      set({ profiles });
    } catch (err) {
      console.error("Failed to fetch profiles:", err);
      // Listing failures are silent — the UI just shows an empty dropdown
    }
  },

  loadProfile: async (id: string) => {
    set({ isLoading: true, profileError: null });
    try {
      const params = await invoke<AllDspParams>("load_profile", { id });

      // Update dspStore without triggering individual IPC calls
      const dspState = allParamsToDspState(params);
      useDspStore.getState().bulkSetState(dspState);

      // Find the profile name
      const profile = get().profiles.find((p) => p.id === id);
      set({
        activeProfileId: id,
        activeProfileName: profile?.name ?? null,
        isLoading: false,
      });
    } catch (err) {
      console.error("Failed to load profile:", err);
      set({ isLoading: false, profileError: `Failed to load profile: ${extractError(err)}` });
    }
  },

  saveProfile: async (name: string) => {
    set({ profileError: null });
    try {
      const summary = await invoke<ProfileSummary>("save_profile", { name });
      set({
        activeProfileId: summary.id,
        activeProfileName: summary.name,
      });
      // Refresh profile list
      await get().fetchProfiles();
    } catch (err) {
      console.error("Failed to save profile:", err);
      set({ profileError: `Failed to save profile: ${extractError(err)}` });
    }
  },

  updateProfile: async (id: string) => {
    set({ profileError: null });
    try {
      await invoke<ProfileSummary>("update_profile", { id });
      // Refresh profile list (updatedAt changed)
      await get().fetchProfiles();
    } catch (err) {
      console.error("Failed to update profile:", err);
      set({ profileError: `Failed to update profile: ${extractError(err)}` });
    }
  },

  deleteProfile: async (id: string) => {
    set({ profileError: null });
    try {
      await invoke("delete_profile", { id });

      // If we deleted the active profile, clear it
      if (get().activeProfileId === id) {
        set({ activeProfileId: null, activeProfileName: null });
      }

      // Refresh profile list
      await get().fetchProfiles();
    } catch (err) {
      console.error("Failed to delete profile:", err);
      set({ profileError: `Failed to delete profile: ${extractError(err)}` });
    }
  },

  setAutoLaunch: async (enabled: boolean) => {
    try {
      await invoke("set_auto_launch", { enabled });
      set({ autoLaunch: enabled });
    } catch (err) {
      console.error("Failed to set auto-launch:", err);
      set({ profileError: `Failed to update auto-launch setting: ${extractError(err)}` });
    }
  },

  restoreSession: async () => {
    set({ isLoading: true });
    try {
      const result = await invoke<RestoreSessionResult>("restore_session");

      // Update profile store state from settings
      set({
        activeProfileId: result.settings.activeProfileId,
        autoLaunch: result.settings.autoLaunch,
      });

      // Sync mic and processing state to engineStore so DeviceSelector,
      // ProcessingToggle, and isStreaming reflect the restored state.
      // The output device is hard-wired to the Klaar driver — the backend
      // resolves it at engine start; no persisted output UID is read here.
      const { inputDeviceId, processingEnabled } = result.settings;
      useEngineStore.setState({
        selectedInputUid: inputDeviceId,
        processingEnabled,
        isStreaming: result.engineStarted,
      });
      useEngineStore.setState({
        engineError: restoreEngineError(result, useEngineStore.getState().engineError),
      });

      // If a profile was loaded, sync its params to the DSP store
      if (result.loadedProfileParams) {
        const dspState = allParamsToDspState(result.loadedProfileParams);
        useDspStore.getState().bulkSetState(dspState);

        // Find the profile name
        const profiles = await invoke<ProfileSummary[]>("list_profiles");
        const active = profiles.find((p) => p.id === result.settings.activeProfileId);
        set({
          profiles,
          activeProfileName: active?.name ?? null,
          isLoading: false,
        });
      } else {
        await get().fetchProfiles();
        set({ isLoading: false });
      }

      // Log warnings
      for (const w of result.warnings) {
        console.warn("Session restore:", w);
      }

      return result;
    } catch (err) {
      console.error("Failed to restore session:", err);
      set({ isLoading: false });
      throw err;
    }
  },
}));
