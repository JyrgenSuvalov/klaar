import { expectTypeOf } from "vitest";
import type table from "@/generated/dsp-params.json";
import {
  DEFAULT_DSP_STATE,
  DEFAULT_EQ_BANDS,
  EQ_BAND_RANGES,
  PARAM_RANGES,
  eqKnobRange,
  knobRange,
  type ScalarEffect,
  type ScalarParam,
} from "./dspParams";
import type { useDspStore } from "@/store/dspStore";

type SetParam = ReturnType<typeof useDspStore.getState>["setParam"];

describe("dsp-params.json mirrors DspState exactly", () => {
  it("has the same effects and parameter names as the state types", () => {
    expectTypeOf<keyof typeof table.effects>().toEqualTypeOf<ScalarEffect>();
    expectTypeOf<keyof typeof table.effects.noiseGate>().toEqualTypeOf<ScalarParam<"noiseGate">>();
    expectTypeOf<keyof typeof table.effects.deEsser>().toEqualTypeOf<ScalarParam<"deEsser">>();
    expectTypeOf<keyof typeof table.effects.compressor>().toEqualTypeOf<ScalarParam<"compressor">>();
    expectTypeOf<keyof typeof table.effects.limiter>().toEqualTypeOf<ScalarParam<"limiter">>();
  });

  it("rejects parameter names that do not exist at compile time", () => {
    // Type-checked only; never called.
    const calls = (setParam: SetParam) => {
      void setParam("compressor", "makeupGain", 1);
      void setParam("deEsser", "attack", 1);
      // @ts-expect-error — snake_case is not an IPC name
      void setParam("compressor", "makeup_gain", 1);
      // @ts-expect-error — the EQ goes through setEqBand
      void setParam("eq", "gain", 1);
      // @ts-expect-error — a parameter of another effect
      void setParam("limiter", "ratio", 1);
    };
    expect(typeof calls).toBe("function");
  });
});

describe("DEFAULT_DSP_STATE", () => {
  it("is the engine's cold-start state", () => {
    expect(DEFAULT_DSP_STATE.noiseGate).toEqual({
      threshold: -80,
      attack: 10,
      release: 100,
      range: -60,
      bypassed: false,
    });
    expect(DEFAULT_DSP_STATE.deEsser).toEqual({
      frequency: 6000,
      threshold: -20,
      ratio: 4,
      attack: 1,
      release: 50,
      bypassed: false,
    });
    expect(DEFAULT_DSP_STATE.compressor).toEqual({
      threshold: 0,
      ratio: 1,
      attack: 10,
      release: 100,
      makeupGain: 0,
      bypassed: false,
    });
    expect(DEFAULT_DSP_STATE.limiter).toEqual({ ceiling: 0, release: 100, bypassed: false });
    expect(DEFAULT_DSP_STATE.eq.bands.map((b) => b.frequency)).toEqual([
      80, 200, 500, 1000, 2500, 5000, 10000, 16000,
    ]);
    for (const band of DEFAULT_DSP_STATE.eq.bands) {
      expect(band).toMatchObject({ enabled: true, filterType: "bell", gain: 0, q: 1 });
    }
  });

  it("gives every default a value inside its range", () => {
    for (const effect of Object.keys(PARAM_RANGES) as ScalarEffect[]) {
      for (const r of Object.values(PARAM_RANGES[effect])) {
        for (const v of [r.default, r.reset]) {
          expect(v).toBeGreaterThanOrEqual(r.min);
          expect(v).toBeLessThanOrEqual(r.max);
        }
      }
    }
  });
});

describe("knob ranges", () => {
  it("reset each knob to the starter-profile value, not the transparent default", () => {
    const resets = Object.fromEntries(
      (Object.keys(PARAM_RANGES) as ScalarEffect[]).map((e) => [
        e,
        Object.fromEntries(Object.entries(PARAM_RANGES[e]).map(([k, r]) => [k, r.reset])),
      ]),
    );
    expect(resets).toEqual({
      noiseGate: { threshold: -40, attack: 5, release: 50, range: -60 },
      deEsser: { frequency: 6000, threshold: -20, ratio: 4, attack: 1, release: 50 },
      compressor: { threshold: -18, ratio: 3, attack: 10, release: 100, makeupGain: 0 },
      limiter: { ceiling: -1, release: 50 },
    });
    expect(knobRange("noiseGate", "range")).toEqual({ min: -80, max: 0, defaultValue: -60, unit: "dB" });
    expect(knobRange("compressor", "ratio")).toEqual({ min: 1, max: 20, defaultValue: 3, unit: ":1" });
    expect(knobRange("limiter", "ceiling")).toEqual({ min: -20, max: 0, defaultValue: -1, unit: "dBFS" });
  });

  it("reset an EQ band's frequency to that band's home", () => {
    DEFAULT_EQ_BANDS.forEach((band, i) => {
      expect(eqKnobRange("frequency", i).defaultValue).toBe(band.frequency);
    });
    expect(eqKnobRange("gain", 3)).toEqual({ min: -24, max: 24, defaultValue: 0, unit: "dB" });
    expect(eqKnobRange("q", 3)).toEqual({ min: 0.1, max: 18, defaultValue: 1, unit: undefined });
    expect(eqKnobRange("frequency", 99).defaultValue).toBe(EQ_BAND_RANGES.frequency.default);
  });
});
