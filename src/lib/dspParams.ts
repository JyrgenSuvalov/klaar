/**
 * DSP state types and the parameter table the backend validates against.
 *
 * Ranges, defaults and units come from `src/generated/dsp-params.json`,
 * which a Rust test writes from `src-tauri/src/dsp/param_table.rs` and
 * keeps current. Edit the Rust table, never the JSON.
 */
import table from "@/generated/dsp-params.json";
import type { AllDspParams } from "@/generated/ipc/AllDspParams";
import type { DeEsserParams } from "@/generated/ipc/DeEsserParams";
import type { EqBandData } from "@/generated/ipc/EqBandData";
import type { FilterType } from "@/generated/ipc/FilterType";

// ── State types ────────────────────────────────────────────────────────────
//
// The profile shape (`AllDspParams`) is generated from the Rust types in
// `src/generated/ipc/`. The store keeps it, except that the de-esser's
// times use their `set_param` names (`attack`/`release`), not the profile's
// (`attackMs`/`releaseMs`).

/**
 * Every filter type with its menu label, in menu order. A `Record`, so a
 * type added in Rust doesn't compile until it has a label here.
 */
export const FILTER_TYPE_LABELS: Record<FilterType, string> = {
  bell: "Bell",
  highPass: "High Pass",
  highPass48: "High Pass ×4",
  lowPass: "Low Pass",
  lowPass48: "Low Pass ×4",
  highShelf: "High Shelf",
  lowShelf: "Low Shelf",
};

/** Every filter type, in menu order. */
export const FILTER_TYPES = Object.keys(FILTER_TYPE_LABELS) as readonly FilterType[];

export type { FilterType };

export type EqBand = EqBandData;

export interface DeEsserState extends Omit<DeEsserParams, "attackMs" | "releaseMs"> {
  attack: number;
  release: number;
}

export interface DspState extends Omit<AllDspParams, "deEsser"> {
  deEsser: DeEsserState;
}

export type EffectName = keyof DspState;

/** Effects whose parameters go through `set_param` (EQ uses `set_eq_band`). */
export type ScalarEffect = Exclude<EffectName, "eq">;

/** The `set_param` parameter names of an effect. */
export type ScalarParam<E extends ScalarEffect> = Exclude<keyof DspState[E], "bypassed"> & string;

export type EqBandParam = "frequency" | "gain" | "q";

// ── Parameter table ────────────────────────────────────────────────────────

export interface ParamRange {
  min: number;
  max: number;
  /** Engine cold-start value (`DspParams::new()`). */
  default: number;
  /** Starter-profile value: where a knob goes on double-click. */
  reset: number;
  /** Display unit; empty when the value has none. */
  unit: string;
}

type ParamTable = { [E in ScalarEffect]: Record<ScalarParam<E>, ParamRange> };

export const PARAM_RANGES: ParamTable = table.effects;

export const EQ_BAND_RANGES: Record<EqBandParam, ParamRange> = table.eqBand;

function asFilterType(name: string): FilterType {
  const known = FILTER_TYPES.find((t) => t === name);
  if (!known) throw new Error(`dsp-params.json: unknown filter type "${name}"`);
  return known;
}

/** Each band's cold-start state: a flat bell at its home frequency. */
export const DEFAULT_EQ_BANDS: readonly EqBand[] = table.eqDefaultBands.map((b) => ({
  ...b,
  filterType: asFilterType(b.filterType),
}));

export function paramRange<E extends ScalarEffect>(effect: E, param: ScalarParam<E>): ParamRange {
  const ranges: Record<ScalarParam<E>, ParamRange> = PARAM_RANGES[effect];
  return ranges[param];
}

function defaults<E extends ScalarEffect>(effect: E): Record<ScalarParam<E>, number> {
  const ranges: Record<ScalarParam<E>, ParamRange> = PARAM_RANGES[effect];
  return Object.fromEntries(
    Object.entries<ParamRange>(ranges).map(([key, r]) => [key, r.default]),
  ) as Record<ScalarParam<E>, number>;
}

/** The engine's cold-start state (`DspParams::new()`), before any profile. */
export const DEFAULT_DSP_STATE: DspState = {
  noiseGate: { ...defaults("noiseGate"), bypassed: false },
  eq: { bands: DEFAULT_EQ_BANDS.map((b) => ({ ...b })), bypassed: false },
  deEsser: { ...defaults("deEsser"), bypassed: false },
  compressor: { ...defaults("compressor"), bypassed: false },
  limiter: { ...defaults("limiter"), bypassed: false },
};

// ── Knob props ─────────────────────────────────────────────────────────────

export interface KnobRangeProps {
  min: number;
  max: number;
  /** Double-click reset value (the parameter's `reset`). */
  defaultValue: number;
  unit?: string;
}

function knobProps(r: ParamRange, defaultValue = r.reset): KnobRangeProps {
  return { min: r.min, max: r.max, defaultValue, unit: r.unit || undefined };
}

/** Range, reset value and unit for a `set_param` knob. */
export function knobRange<E extends ScalarEffect>(effect: E, param: ScalarParam<E>): KnobRangeProps {
  return knobProps(paramRange(effect, param));
}

/**
 * Range, reset value and unit for an EQ band knob. The starter profile's EQ
 * is the default flat EQ, so a band resets to its default band (frequency:
 * the band's home).
 */
export function eqKnobRange(param: EqBandParam, bandIndex: number): KnobRangeProps {
  const r = EQ_BAND_RANGES[param];
  const home = DEFAULT_EQ_BANDS[bandIndex] as EqBand | undefined;
  return knobProps(r, home?.[param] ?? r.reset);
}
