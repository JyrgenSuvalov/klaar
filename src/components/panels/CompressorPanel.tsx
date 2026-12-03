import { useDspStore } from "@/store/dspStore";
import { Knob } from "@/components/controls/Knob";
import { knobRange } from "@/lib/dspParams";
import { LiveGainReductionMeter } from "@/components/controls/LiveMeters";
import { BypassToggle } from "@/components/controls/BypassToggle";
import { a11y } from "@/i18n/a11yStrings";

export function CompressorPanel() {
  const comp = useDspStore((s) => s.compressor);
  const setParam = useDspStore((s) => s.setParam);
  const setBypass = useDspStore((s) => s.setBypass);

  return (
    <div
      className={`effect-panel${comp.bypassed ? " bypassed" : ""}`}
      role="region"
      aria-label={a11y.panel.compressor()}
    >
      <div className="panel-header">
        <span className="panel-title">Compressor</span>
        <BypassToggle
          bypassed={comp.bypassed}
          onToggle={(v) => setBypass("compressor", v)}
          label="Compressor"
        />
      </div>

      <div className="panel-controls">
        <div className="knobs-row">
          <Knob
            label="Threshold"
            value={comp.threshold}
            {...knobRange("compressor", "threshold")}
            onChange={(v) => setParam("compressor", "threshold", v)}
            disabled={comp.bypassed}
          />
          <Knob
            label="Ratio"
            value={comp.ratio}
            {...knobRange("compressor", "ratio")}
            onChange={(v) => setParam("compressor", "ratio", v)}
            disabled={comp.bypassed}
          />
          <Knob
            label="Attack"
            value={comp.attack}
            {...knobRange("compressor", "attack")}
            onChange={(v) => setParam("compressor", "attack", v)}
            disabled={comp.bypassed}
          />
          <Knob
            label="Release"
            value={comp.release}
            {...knobRange("compressor", "release")}
            onChange={(v) => setParam("compressor", "release", v)}
            disabled={comp.bypassed}
          />
          <Knob
            label="Makeup"
            value={comp.makeupGain}
            {...knobRange("compressor", "makeupGain")}
            onChange={(v) => setParam("compressor", "makeupGain", v)}
            disabled={comp.bypassed}
          />
        </div>

        <div className="gr-meter-container">
          <LiveGainReductionMeter
            meterKey="compressorReduction"
            maxReduction={30}
            height={60}
            ariaLabel="Compressor gain reduction"
          />
        </div>
      </div>
    </div>
  );
}
