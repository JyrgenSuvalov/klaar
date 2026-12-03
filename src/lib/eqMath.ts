/**
 * Client-side biquad frequency response calculation.
 *
 * Implements the RBJ Audio EQ Cookbook formulas (Robert Bristow-Johnson)
 * the same way as `src-tauri/src/dsp/biquad.rs` (`Coeffs::compute`) and
 * `src-tauri/src/dsp/parametric_eq.rs` (48 dB/oct stage Qs), including their
 * input guards, so the drawn curve is the response the engine applies when
 * evaluated at the engine's sample rate (see `engineSampleRate`). The engine
 * computes in f32 and this in f64, so results agree to rounding everywhere
 * the curve is visible. `eqMath.test.ts` checks this against reference values
 * generated from the Rust implementation; change both sides together.
 *
 * All formulas: https://www.w3.org/TR/audio-eq-cookbook/
 */

import type { FilterType } from "@/store/dspStore";
import type { AudioDevice } from "@/generated/ipc/AudioDevice";

// ── Butterworth constants ─────────────────────────────────────────────────

/**
 * Butterworth Q values for an 8th-order filter (4 cascaded biquad stages).
 * Derived from pole placement on the unit circle.
 */
const BUTTERWORTH_8TH_ORDER_QS = [0.5098, 0.6013, 0.8999, 2.5628] as const;

/** Reference Q for Butterworth normalisation (1/√2). */
const BUTTERWORTH_REF_Q = Math.SQRT1_2;

/**
 * Highest usable fraction of the sample rate, as in `Coeffs::compute`.
 * Also caps where responses are evaluated, since above Nyquist |H(e^jω)| is
 * a mirror image of the response below it.
 */
const NYQUIST_LIMIT = 0.499;

/** Returns the base filter type for coefficient computation. */
function baseFilterType(ft: FilterType): FilterType {
  if (ft === "highPass48") return "highPass";
  if (ft === "lowPass48") return "lowPass";
  return ft;
}

/** Returns true if this filter type uses a 4-stage Butterworth cascade. */
function is48dbFilter(ft: FilterType): boolean {
  return ft === "highPass48" || ft === "lowPass48";
}

// ── Biquad coefficients ────────────────────────────────────────────────────

export interface BiquadCoeffs {
  b0: number;
  b1: number;
  b2: number;
  a0: number; // normalisation denominator
  a1: number;
  a2: number;
}

/** Compute RBJ biquad coefficients for the given band parameters. */
export function computeCoeffs(
  filterType: FilterType,
  frequency: number,
  gain: number,
  q: number,
  sampleRate: number,
): BiquadCoeffs {
  // Same degenerate-input guards as the Rust side: keep the corner below
  // Nyquist and Q strictly positive so alpha stays finite.
  const freq = Math.min(Math.max(frequency, 1), sampleRate * NYQUIST_LIMIT);
  const qSafe = Math.max(q, 0.001);

  const w0 = (2 * Math.PI * freq) / sampleRate;
  const cos_w0 = Math.cos(w0);
  const sin_w0 = Math.sin(w0);
  const A = Math.pow(10, gain / 40); // linear amplitude (for peaking/shelf)
  const alpha = sin_w0 / (2 * qSafe);

  let b0: number, b1: number, b2: number, a0: number, a1: number, a2: number;

  switch (filterType) {
    case "bell": {
      // Peaking EQ
      b0 = 1 + alpha * A;
      b1 = -2 * cos_w0;
      b2 = 1 - alpha * A;
      a0 = 1 + alpha / A;
      a1 = -2 * cos_w0;
      a2 = 1 - alpha / A;
      break;
    }
    case "highPass": {
      b0 = (1 + cos_w0) / 2;
      b1 = -(1 + cos_w0);
      b2 = (1 + cos_w0) / 2;
      a0 = 1 + alpha;
      a1 = -2 * cos_w0;
      a2 = 1 - alpha;
      break;
    }
    case "lowPass": {
      b0 = (1 - cos_w0) / 2;
      b1 = 1 - cos_w0;
      b2 = (1 - cos_w0) / 2;
      a0 = 1 + alpha;
      a1 = -2 * cos_w0;
      a2 = 1 - alpha;
      break;
    }
    case "highShelf": {
      // Q form (2·√A·α), not the shelf-slope form: the engine treats the
      // band's Q as a true Q, and the slope form's square root goes
      // negative for Q > 1.
      const sqrtA = Math.sqrt(A);
      b0 = A * (A + 1 + (A - 1) * cos_w0 + 2 * sqrtA * alpha);
      b1 = -2 * A * (A - 1 + (A + 1) * cos_w0);
      b2 = A * (A + 1 + (A - 1) * cos_w0 - 2 * sqrtA * alpha);
      a0 = A + 1 - (A - 1) * cos_w0 + 2 * sqrtA * alpha;
      a1 = 2 * (A - 1 - (A + 1) * cos_w0);
      a2 = A + 1 - (A - 1) * cos_w0 - 2 * sqrtA * alpha;
      break;
    }
    case "lowShelf": {
      // Q form (2·√A·α), not the shelf-slope form: the engine treats the
      // band's Q as a true Q, and the slope form's square root goes
      // negative for Q > 1.
      const sqrtA = Math.sqrt(A);
      b0 = A * (A + 1 - (A - 1) * cos_w0 + 2 * sqrtA * alpha);
      b1 = 2 * A * (A - 1 - (A + 1) * cos_w0);
      b2 = A * (A + 1 - (A - 1) * cos_w0 - 2 * sqrtA * alpha);
      a0 = A + 1 + (A - 1) * cos_w0 + 2 * sqrtA * alpha;
      a1 = -2 * (A - 1 + (A + 1) * cos_w0);
      a2 = A + 1 + (A - 1) * cos_w0 - 2 * sqrtA * alpha;
      break;
    }
    case "highPass48":
      // Delegate to base type — cascade logic is handled in combinedMagnitudeResponse
      return computeCoeffs("highPass", frequency, gain, q, sampleRate);
    case "lowPass48":
      return computeCoeffs("lowPass", frequency, gain, q, sampleRate);
    default: {
      // Identity (bypass)
      b0 = 1; b1 = 0; b2 = 0;
      a0 = 1; a1 = 0; a2 = 0;
    }
  }

  return { b0, b1, b2, a0, a1, a2 };
}

/** Linear magnitude floor (-300 dB) for exact response zeros. */
const MAGNITUDE_FLOOR = 1e-15;

/**
 * Evaluate the magnitude response (in dB) at a single normalised frequency ω.
 *
 * |H(e^jω)| = |b0 + b1·z⁻¹ + b2·z⁻²| / |a0 + a1·z⁻¹ + a2·z⁻²|
 * where z = e^(jω), ω = 2π·f/fs
 *
 * Evaluates using the complex magnitude directly.
 */
export function magnitudeResponseAtFreq(
  coeffs: BiquadCoeffs,
  frequency: number,
  sampleRate: number,
): number {
  const { b0, b1, b2, a0, a1, a2 } = coeffs;
  // Points past Nyquist (a display axis wider than fs/2) take the value at
  // the Nyquist edge instead of the mirrored response.
  const f = Math.min(frequency, sampleRate * NYQUIST_LIMIT);
  const w = (2 * Math.PI * f) / sampleRate;
  const cos1 = Math.cos(w);
  const cos2 = Math.cos(2 * w);
  const sin1 = Math.sin(w);
  const sin2 = Math.sin(2 * w);

  // Numerator: b0 + b1·e^(-jω) + b2·e^(-2jω)
  const numRe = b0 + b1 * cos1 + b2 * cos2;
  const numIm = -(b1 * sin1 + b2 * sin2);

  // Denominator: a0 + a1·e^(-jω) + a2·e^(-2jω)
  const denRe = a0 + a1 * cos1 + a2 * cos2;
  const denIm = -(a1 * sin1 + a2 * sin2);

  const numMag = Math.sqrt(numRe * numRe + numIm * numIm);
  const denMag = Math.sqrt(denRe * denRe + denIm * denIm);

  if (denMag < 1e-12) return 0;

  // A response zero (e.g. a low-pass evaluated at Nyquist) would give
  // -Infinity; floor it so summed curves stay finite.
  return 20 * Math.log10(Math.max(numMag / denMag, MAGNITUDE_FLOOR));
}

/**
 * Generate an array of log-spaced frequencies from fMin to fMax.
 * N = number of points.
 */
export function logSpacedFreqs(fMin: number, fMax: number, n: number): number[] {
  const logMin = Math.log10(fMin);
  const logMax = Math.log10(fMax);
  return Array.from({ length: n }, (_, i) => {
    const t = i / (n - 1);
    return Math.pow(10, logMin + t * (logMax - logMin));
  });
}

/**
 * Compute the combined magnitude response (dB) of multiple EQ bands at each
 * frequency in `freqs`. Disabled bands contribute 0 dB. Responses are summed
 * in log domain (i.e., dB values are additive, equivalent to linear
 * multiplication).
 */
export interface BandInput {
  enabled: boolean;
  filterType: FilterType;
  frequency: number;
  gain: number;
  q: number;
}

export function combinedMagnitudeResponse(
  bands: BandInput[],
  freqs: number[],
  sampleRate: number,
): number[] {
  const result = new Array<number>(freqs.length).fill(0);

  for (const band of bands) {
    if (!band.enabled) continue;

    if (is48dbFilter(band.filterType)) {
      // 48 dB/oct: 3 fixed Butterworth stages + 1 proportionally-scaled stage.
      // At Q ≈ 0.707, stage 3 = 2.5628 → true 8th-order Butterworth.
      // Above 0.707, resonant peak at cutoff increases.
      const base = baseFilterType(band.filterType);
      const resonanceScale = band.q / BUTTERWORTH_REF_Q;
      const stageQs = [
        BUTTERWORTH_8TH_ORDER_QS[0],
        BUTTERWORTH_8TH_ORDER_QS[1],
        BUTTERWORTH_8TH_ORDER_QS[2],
        BUTTERWORTH_8TH_ORDER_QS[3] * resonanceScale,
      ];

      for (const stageQ of stageQs) {
        const coeffs = computeCoeffs(base, band.frequency, band.gain, stageQ, sampleRate);
        for (let i = 0; i < freqs.length; i++) {
          result[i] += magnitudeResponseAtFreq(coeffs, freqs[i], sampleRate);
        }
      }
    } else {
      // Single-stage filter
      const coeffs = computeCoeffs(
        band.filterType,
        band.frequency,
        band.gain,
        band.q,
        sampleRate,
      );

      for (let i = 0; i < freqs.length; i++) {
        result[i] += magnitudeResponseAtFreq(coeffs, freqs[i], sampleRate);
      }
    }
  }

  return result;
}

// ── Sample rate ────────────────────────────────────────────────────────────

/** Rate the curve is evaluated at when the engine's rate isn't known. */
export const FALLBACK_SAMPLE_RATE = 48000;

/**
 * Rates the engine can run at. Output is always the Klaar driver, which only
 * offers these (`driver/src/constants.rs` `SUPPORTED_SAMPLE_RATES`), and the
 * engine refuses to start when input and output rates differ.
 */
const ENGINE_SAMPLE_RATES: readonly number[] = [44100, 48000];

/**
 * Sample rate the engine processes at, for evaluating the curve. The engine
 * runs at the selected input device's nominal rate, and the device list is
 * re-read whenever a device's rate changes, so the selected device's reported
 * rate tracks the engine's. A rate the engine can't run at (e.g. a Bluetooth
 * headset in hands-free mode at 16 kHz) means the engine is stopped or about
 * to be, so the curve falls back to 48 kHz then, as it does when no device is
 * selected.
 */
export function engineSampleRate(
  inputDevices: readonly AudioDevice[],
  selectedInputUid: string | null,
): number {
  const rate = inputDevices.find((d) => d.id === selectedInputUid)?.sampleRate;
  return rate !== undefined && ENGINE_SAMPLE_RATES.includes(rate) ? rate : FALLBACK_SAMPLE_RATE;
}
