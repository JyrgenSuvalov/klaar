import { useDspStore } from "@/store/dspStore";
import { LiveGainReductionMeter, LiveMeter } from "@/components/controls/LiveMeters";
import { a11y } from "@/i18n/a11yStrings";
import { EffectKnob, EffectPanel } from "./EffectPanel";

// Display floor for the sidechain meter. The backend publishes
// `deEsserSidechainDb` clamped to [-96, 0], but useful detector readings on
// natural speech (post Q=6 bandpass + envelope-follower magnitude) land in
// the -10 to -50 dBFS range. Pinning the meter floor to the threshold
// knob's range (-40 dB) plus a small headroom gives the bar usable visual
// resolution and keeps the threshold tick in the upper 2/3 of the meter
// where the user can actually move it. Values below this floor are
// graphically clamped (still legitimate for ARIA / debugging).
const SIDECHAIN_FLOOR_DB = -60;

export function DeEsserPanel() {
  const threshold = useDspStore((s) => s.deEsser.threshold);

  return (
    <EffectPanel
      effect="deEsser"
      title="De-esser"
      regionLabel={a11y.panel.deEsser()}
      meter={
        <LiveGainReductionMeter
          meterKey="deEsserReduction"
          maxReduction={12}
          height={60}
          showNumericReadout
          ariaLabel="De-esser gain reduction"
        />
      }
    >
      <EffectKnob effect="deEsser" param="frequency" label="Freq" scale="log" />
      <EffectKnob effect="deEsser" param="threshold" label="Threshold" />
      {/* Sidechain meter beside Threshold so users can dial threshold
          against the live sibilance envelope. Tick at the current
          threshold value; clamped to the meter's display range. */}
      <LiveMeter
        meterKey="deEsserSidechainDb"
        label="SC"
        floor={SIDECHAIN_FLOOR_DB}
        height={60}
        tickDb={Math.max(SIDECHAIN_FLOOR_DB, Math.min(0, threshold))}
        ariaLabel="De-esser sidechain level"
      />
      <EffectKnob effect="deEsser" param="ratio" label="Ratio" step={0.1} decimals={1} />
      <EffectKnob effect="deEsser" param="attack" label="Attack" scale="log" decimals={1} />
      <EffectKnob effect="deEsser" param="release" label="Release" scale="log" />
    </EffectPanel>
  );
}
