import { create } from "zustand";
import { invoke } from "@tauri-apps/api/core";

import {
  DEFAULT_DSP_STATE,
  DEFAULT_EQ_BANDS,
  type DspState,
  type EffectName,
  type EqBand,
  type ScalarEffect,
  type ScalarParam,
} from "@/lib/dspParams";

export type {
  CompressorParams,
  DeEsserParams,
  DspState,
  EffectName,
  EqBand,
  EqParams,
  FilterType,
  LimiterParams,
  NoiseGateParams,
  ScalarEffect,
  ScalarParam,
} from "@/lib/dspParams";
export { DEFAULT_DSP_STATE };

// ── Store shape ────────────────────────────────────────────────────────────

interface DspActions {
  /** Optimistically update a scalar effect param and sync to backend */
  setParam: <E extends ScalarEffect>(effect: E, param: ScalarParam<E>, value: number) => Promise<void>;
  /** Optimistically update bypass state and sync to backend */
  setBypass: (effect: EffectName, bypassed: boolean) => Promise<void>;
  /** Merge a partial EqBand update into band[index] and sync to backend */
  setEqBand: (index: number, partial: Partial<EqBand>) => Promise<void>;
  /** Bulk replace all DSP state (used by profile load — no IPC, backend already updated) */
  bulkSetState: (state: DspState) => void;
}

type DspStore = DspState & DspActions;

// ── Store ──────────────────────────────────────────────────────────────────

export const useDspStore = create<DspStore>((set, get) => ({
  ...structuredClone(DEFAULT_DSP_STATE),

  setParam: async (effect, param, value) => {
    // Capture previous value for potential rollback
    const prev = get()[effect][param];

    // Optimistic update
    set((state) => ({
      [effect]: { ...state[effect], [param]: value },
    }));

    try {
      await invoke("set_param", { effect, param, value });
    } catch (err) {
      // Revert on error
      console.error(`set_param(${effect}, ${param}) failed:`, err);
      set((state) => ({
        [effect]: { ...state[effect], [param]: prev },
      }));
    }
  },

  setBypass: async (effect, bypassed) => {
    const prev = get()[effect].bypassed;

    set((state) => ({
      [effect]: { ...state[effect], bypassed },
    }));

    try {
      await invoke("set_bypass", { effect, bypassed });
    } catch (err) {
      console.error(`set_bypass(${effect}) failed:`, err);
      set((state) => ({
        [effect]: { ...state[effect], bypassed: prev },
      }));
    }
  },

  setEqBand: async (index, partial) => {
    if (index < 0 || index >= DEFAULT_EQ_BANDS.length) return;

    const prevBand = get().eq.bands[index];
    const updatedBand: EqBand = { ...prevBand, ...partial };

    // Optimistic update
    set((state) => {
      const bands = [...state.eq.bands];
      bands[index] = updatedBand;
      return { eq: { ...state.eq, bands } };
    });

    try {
      await invoke("set_eq_band", {
        bandIndex: index,
        band: {
          enabled: updatedBand.enabled,
          filterType: updatedBand.filterType,
          frequency: updatedBand.frequency,
          gain: updatedBand.gain,
          q: updatedBand.q,
        },
      });
    } catch (err) {
      console.error(`set_eq_band(${index}) failed:`, err);
      // Revert
      set((state) => {
        const bands = [...state.eq.bands];
        bands[index] = prevBand;
        return { eq: { ...state.eq, bands } };
      });
    }
  },

  bulkSetState: (state: DspState) => set(structuredClone(state)),
}));
