import { useDspStore } from "@/store/dspStore";
import { Knob } from "@/components/controls/Knob";
import { knobRange } from "@/lib/dspParams";
import { LiveGainReductionMeter } from "@/components/controls/LiveMeters";
import { BypassToggle } from "@/components/controls/BypassToggle";
import { a11y } from "@/i18n/a11yStrings";

export function LimiterPanel() {
  const lim = useDspStore((s) => s.limiter);
  const setParam = useDspStore((s) => s.setParam);
  const setBypass = useDspStore((s) => s.setBypass);

  return (
    <div
      className={`effect-panel${lim.bypassed ? " bypassed" : ""}`}
      role="region"
      aria-label={a11y.panel.limiter()}
    >
      <div className="panel-header">
        <span className="panel-title">Limiter</span>
        <BypassToggle
          bypassed={lim.bypassed}
          onToggle={(v) => setBypass("limiter", v)}
          label="Limiter"
        />
      </div>

      <div className="panel-controls">
        <div className="knobs-row">
          <Knob
            label="Ceiling"
            value={lim.ceiling}
            {...knobRange("limiter", "ceiling")}
            onChange={(v) => setParam("limiter", "ceiling", v)}
            disabled={lim.bypassed}
          />
          <Knob
            label="Release"
            value={lim.release}
            {...knobRange("limiter", "release")}
            onChange={(v) => setParam("limiter", "release", v)}
            disabled={lim.bypassed}
          />
        </div>

        <div className="gr-meter-container">
          <LiveGainReductionMeter
            meterKey="limiterReduction"
            maxReduction={20}
            height={60}
            ariaLabel="Limiter gain reduction"
          />
        </div>
      </div>
    </div>
  );
}
