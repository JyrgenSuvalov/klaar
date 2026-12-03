import { describe, expect, it } from "vitest";
import type { FilterType } from "@/store/dspStore";
import type { AudioDevice } from "@/generated/ipc/AudioDevice";
import {
  FALLBACK_SAMPLE_RATE,
  combinedMagnitudeResponse,
  computeCoeffs,
  engineSampleRate,
  logSpacedFreqs,
} from "./eqMath";

// Reference values from the Rust engine. The same table lives in
// `EQ_REFERENCES` in src-tauri/src/dsp/parametric_eq.rs, whose tests
// (`coefficients_match_eq_display_reference`,
// `response_matches_eq_display_reference`) hold the engine to it, so a change
// on either side fails a test:
//   - `coeffs` is `Coeffs::compute(type, frequency, gain, q, sampleRate)`
//     as [b0, b1, b2, a1, a2] (a0 normalised to 1). For the 48 dB/oct types
//     this is the base HP/LP section at the band's Q.
//   - `magnitudesDb` is the measured response of a `ParametricEq` with only
//     band 0 enabled: the DFT of its 2^17-sample impulse response at
//     REF_FREQS. This covers the full engine path, including the 48 dB/oct
//     stage cascade.
// To regenerate after an intended change, run (from src-tauri/)
//   cargo test --lib print_eq_reference_table -- --ignored --nocapture
// and paste the output here and into `EQ_REFERENCES`.

/** Bottom of EqCurveDisplay's dB axis; anything lower is drawn at the floor. */
const DISPLAY_DB_MIN = -24;

const REF_FREQS = [20, 50, 100, 200, 500, 1000, 2000, 4000, 8000, 12000, 16000, 20000];

interface Reference {
  filterType: FilterType;
  frequency: number;
  gain: number;
  q: number;
  sampleRate: number;
  coeffs: [number, number, number, number, number];
  magnitudesDb: number[];
}

const REFERENCES: Reference[] = [
  { filterType: "bell", frequency: 1000, gain: 6, q: 1, sampleRate: 48000, coeffs: [1.0439531e0, -1.8953207e0, 8.677223e-1, -1.8953207e0, 9.1167533e-1], magnitudesDb: [0.0026, 0.0162, 0.0652, 0.2665, 1.8794, 6.0000, 1.8660, 0.4053, 0.0844, 0.0280, 0.0093, 0.0020] },
  { filterType: "bell", frequency: 200, gain: -12, q: 4, sampleRate: 44100, coeffs: [9.947165e-1, -1.9850821e0, 9.9117184e-1, -1.9850821e0, 9.8588836e-1], magnitudesDb: [-0.0106, -0.0717, -0.4257, -11.9999, -0.2227, -0.0435, -0.0102, -0.0024, -0.0005, -0.0002, -0.0000, -0.0000] },
  { filterType: "highShelf", frequency: 4000, gain: 6, q: 1, sampleRate: 48000, coeffs: [1.7934779e0, -2.6676269e0, 1.1598523e0, -1.2657242e0, 5.514274e-1], magnitudesDb: [-0.0001, -0.0005, -0.0018, -0.0073, -0.0449, -0.1699, -0.4418, 3.0000, 6.4320, 6.2002, 6.0713, 6.0157] },
  { filterType: "highShelf", frequency: 8000, gain: -9, q: 2.5, sampleRate: 48000, coeffs: [4.7903895e-1, -2.2699054e-1, 3.2481173e-1, -1.1642225e0, 7.4108267e-1], magnitudesDb: [0.0000, 0.0003, 0.0011, 0.0045, 0.0279, 0.1128, 0.4707, 2.2447, -4.5000, -12.7618, -10.0593, -9.2115] },
  { filterType: "highShelf", frequency: 10000, gain: 24, q: 18, sampleRate: 96000, coeffs: [1.0998309e1, -2.0570133e1, 1.0798092e1, -7.234396e-1, 9.4970775e-1], magnitudesDb: [-0.0001, -0.0007, -0.0030, -0.0120, -0.0755, -0.3069, -1.3112, -7.5496, 4.8989, 17.9121, 31.5754, 36.4706] },
  { filterType: "lowShelf", frequency: 120, gain: 6, q: 0.707, sampleRate: 48000, coeffs: [1.0038633e0, -1.9812205e0, 9.7770256e-1, -1.9813067e0, 9.814796e-1], magnitudesDb: [6.0036, 5.8179, 4.0132, 0.7242, 0.0211, 0.0013, 0.0001, 0.0000, -0.0000, -0.0000, 0.0000, 0.0000] },
  { filterType: "lowShelf", frequency: 300, gain: -12, q: 3, sampleRate: 44100, coeffs: [9.9435914e-1, -1.9778339e0, 9.843806e-1, -1.9764835e0, 9.800902e-1], magnitudesDb: [-12.0553, -12.3510, -13.5365, -19.5193, 6.3771, 1.2112, 0.2785, 0.0656, 0.0137, 0.0042, 0.0012, 0.0001] },
  { filterType: "highPass", frequency: 80, gain: 0, q: 0.707, sampleRate: 48000, coeffs: [9.926215e-1, -1.985243e0, 9.926215e-1, -1.9851885e0, 9.852973e-1], magnitudesDb: [-24.1446, -8.7893, -1.4941, -0.1107, -0.0030, -0.0002, -0.0000, -0.0000, -0.0000, 0.0000, 0.0000, 0.0000] },
  { filterType: "lowPass", frequency: 12000, gain: 0, q: 2, sampleRate: 44100, coeffs: [4.562661e-1, 9.125322e-1, 4.562661e-1, 2.2197595e-1, 6.0308856e-1], magnitudesDb: [0.0000, 0.0001, 0.0003, 0.0012, 0.0073, 0.0293, 0.1189, 0.5032, 2.5749, 6.0206, -8.7775, -30.6571] },
  { filterType: "highPass48", frequency: 100, gain: 0, q: 0.707, sampleRate: 48000, coeffs: [9.907853e-1, -1.9815706e0, 9.907853e-1, -1.9814857e0, 9.816555e-1], magnitudesDb: [-74.7530, -48.4371, -3.0145, -0.0020, -0.0004, -0.0001, -0.0000, -0.0000, -0.0000, 0.0000, 0.0000, 0.0000] },
  { filterType: "lowPass48", frequency: 10000, gain: 0, q: 1.5, sampleRate: 48000, coeffs: [2.803309e-1, 5.606618e-1, 2.803309e-1, -3.91564e-1, 5.128876e-1], magnitudesDb: [-0.0000, 0.0000, 0.0000, 0.0001, 0.0009, 0.0038, 0.0160, 0.0799, 1.1696, -17.1030, -56.4212, -109.8430] },
];

const ALL_FILTER_TYPES: FilterType[] = [
  "bell",
  "highPass",
  "lowPass",
  "highShelf",
  "lowShelf",
  "highPass48",
  "lowPass48",
];

function label(r: Reference): string {
  return `${r.filterType} ${r.frequency} Hz ${r.gain} dB Q${r.q} @ ${r.sampleRate}`;
}

describe("eqMath matches the Rust engine", () => {
  it("has a reference for every filter type", () => {
    const covered = new Set(REFERENCES.map((r) => r.filterType));
    for (const ft of ALL_FILTER_TYPES) expect(covered.has(ft), ft).toBe(true);
  });

  it.each(REFERENCES.map((r) => [label(r), r] as const))(
    "coefficients: %s",
    (_name, r) => {
      const c = computeCoeffs(r.filterType, r.frequency, r.gain, r.q, r.sampleRate);
      const normalised = [c.b0 / c.a0, c.b1 / c.a0, c.b2 / c.a0, c.a1 / c.a0, c.a2 / c.a0];
      normalised.forEach((value, i) => {
        // Rust computes in f32; allow for single-precision rounding.
        const tolerance = 1e-5 * Math.max(1, Math.abs(r.coeffs[i]));
        expect(Math.abs(value - r.coeffs[i]), `coeff ${i}`).toBeLessThanOrEqual(tolerance);
      });
    },
  );

  it.each(REFERENCES.map((r) => [label(r), r] as const))(
    "magnitude response: %s",
    (_name, r) => {
      const band = { enabled: true, filterType: r.filterType, frequency: r.frequency, gain: r.gain, q: r.q };
      const response = combinedMagnitudeResponse([band], REF_FREQS, r.sampleRate);
      response.forEach((db, i) => {
        const ref = r.magnitudesDb[i];
        if (ref >= DISPLAY_DB_MIN) {
          expect(Math.abs(db - ref), `${REF_FREQS[i]} Hz`).toBeLessThanOrEqual(0.01);
        } else {
          // Deep in the stop band the f32 engine departs from the ideal
          // response (coefficient quantisation of low-corner filters), but
          // both sides are clamped to the same floor when drawn.
          expect(db, `${REF_FREQS[i]} Hz`).toBeLessThan(DISPLAY_DB_MIN);
        }
      });
    },
  );
});

describe("eqMath stays finite", () => {
  // Every corner of the ranges the backend accepts (frequency 20–20000 Hz,
  // gain ±24 dB, Q 0.1–18) at common device rates.
  const freqs = logSpacedFreqs(20, 20000, 128);
  const sampleRates = [16000, 44100, 48000, 96000, 192000];
  const qs = [0.1, 0.5, 0.707, 1, 1.5, 2.5, 5, 10, 18];
  const gains = [-24, -6, 0, 6, 24];
  const bandFreqs = [20, 1000, 20000];

  it.each(ALL_FILTER_TYPES)("%s produces no NaN or Infinity", (filterType) => {
    for (const sampleRate of sampleRates) {
      for (const q of qs) {
        for (const gain of gains) {
          for (const frequency of bandFreqs) {
            const response = combinedMagnitudeResponse(
              [{ enabled: true, filterType, frequency, gain, q }],
              freqs,
              sampleRate,
            );
            for (const db of response) {
              if (!Number.isFinite(db)) {
                throw new Error(
                  `${filterType} f=${frequency} g=${gain} q=${q} sr=${sampleRate} → ${db}`,
                );
              }
            }
          }
        }
      }
    }
  });
});

describe("engineSampleRate", () => {
  const devices: AudioDevice[] = [
    { id: "builtin", name: "MacBook Pro Microphone", sampleRate: 48000, channels: 1 },
    { id: "usb", name: "USB Interface", sampleRate: 44100, channels: 2 },
    { id: "broken", name: "Unreadable", sampleRate: 0, channels: 1 },
    { id: "headset", name: "Bluetooth Headset", sampleRate: 16000, channels: 1 },
    { id: "studio", name: "Studio Interface", sampleRate: 96000, channels: 2 },
  ];

  it("uses the selected input device's rate", () => {
    expect(engineSampleRate(devices, "usb")).toBe(44100);
    expect(engineSampleRate(devices, "builtin")).toBe(48000);
  });

  it("falls back for rates the engine can't run at", () => {
    expect(engineSampleRate(devices, "headset")).toBe(FALLBACK_SAMPLE_RATE);
    expect(engineSampleRate(devices, "studio")).toBe(FALLBACK_SAMPLE_RATE);
  });

  it("falls back when nothing is selected, the device is gone, or its rate is unknown", () => {
    expect(engineSampleRate(devices, null)).toBe(FALLBACK_SAMPLE_RATE);
    expect(engineSampleRate(devices, "unplugged")).toBe(FALLBACK_SAMPLE_RATE);
    expect(engineSampleRate(devices, "broken")).toBe(FALLBACK_SAMPLE_RATE);
  });
});

describe("eqMath above Nyquist", () => {
  it("holds the Nyquist-edge value instead of mirroring the response", () => {
    // At 16 kHz a +6 dB shelf at 4 kHz would mirror back towards 0 dB at
    // 12–16 kHz if evaluated past fs/2.
    const band = { enabled: true, filterType: "highShelf" as const, frequency: 4000, gain: 6, q: 0.707 };
    const [edge, above, farAbove] = combinedMagnitudeResponse([band], [16000 * 0.499, 12000, 16000], 16000);
    expect(edge).toBeGreaterThan(5.5);
    expect(above).toBeCloseTo(edge, 9);
    expect(farAbove).toBeCloseTo(edge, 9);
  });
});
