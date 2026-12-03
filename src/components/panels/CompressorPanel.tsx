import { LiveGainReductionMeter } from "@/components/controls/LiveMeters";
import { a11y } from "@/i18n/a11yStrings";
import { EffectKnob, EffectPanel } from "./EffectPanel";

export function CompressorPanel() {
  return (
    <EffectPanel
      effect="compressor"
      title="Compressor"
      regionLabel={a11y.panel.compressor()}
      meter={
        <LiveGainReductionMeter
          meterKey="compressorReduction"
          maxReduction={30}
          height={60}
          ariaLabel="Compressor gain reduction"
        />
      }
    >
      <EffectKnob effect="compressor" param="threshold" label="Threshold" />
      <EffectKnob effect="compressor" param="ratio" label="Ratio" />
      <EffectKnob effect="compressor" param="attack" label="Attack" />
      <EffectKnob effect="compressor" param="release" label="Release" />
      <EffectKnob effect="compressor" param="makeupGain" label="Makeup" />
    </EffectPanel>
  );
}
