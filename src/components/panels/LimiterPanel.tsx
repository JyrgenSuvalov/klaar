import { LiveGainReductionMeter } from "@/components/controls/LiveMeters";
import { a11y } from "@/i18n/a11yStrings";
import { EffectKnob, EffectPanel } from "./EffectPanel";

export function LimiterPanel() {
  return (
    <EffectPanel
      effect="limiter"
      title="Limiter"
      regionLabel={a11y.panel.limiter()}
      meter={
        <LiveGainReductionMeter
          meterKey="limiterReduction"
          maxReduction={20}
          height={60}
          ariaLabel="Limiter gain reduction"
        />
      }
    >
      <EffectKnob effect="limiter" param="ceiling" label="Ceiling" />
      <EffectKnob effect="limiter" param="release" label="Release" />
    </EffectPanel>
  );
}
