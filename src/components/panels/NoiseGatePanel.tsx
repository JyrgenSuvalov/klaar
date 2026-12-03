import { LiveGainReductionMeter } from "@/components/controls/LiveMeters";
import { a11y } from "@/i18n/a11yStrings";
import { EffectKnob, EffectPanel } from "./EffectPanel";

export function NoiseGatePanel() {
  return (
    <EffectPanel
      effect="noiseGate"
      title="Noise Gate"
      regionLabel={a11y.panel.noiseGate()}
      meter={
        <LiveGainReductionMeter
          meterKey="gateReduction"
          maxReduction={40}
          height={60}
          ariaLabel="Noise gate gain reduction"
        />
      }
    >
      <EffectKnob effect="noiseGate" param="threshold" label="Threshold" />
      <EffectKnob effect="noiseGate" param="attack" label="Attack" />
      <EffectKnob effect="noiseGate" param="release" label="Release" />
      <EffectKnob effect="noiseGate" param="range" label="Range" />
    </EffectPanel>
  );
}
