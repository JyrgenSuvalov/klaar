import type { ComponentProps, ReactNode } from "react";

import { BypassToggle } from "@/components/controls/BypassToggle";
import { Knob } from "@/components/controls/Knob";
import { knobRange, type ScalarEffect, type ScalarParam } from "@/lib/dspParams";
import { useDspStore } from "@/store/dspStore";

interface EffectPanelProps {
  effect: ScalarEffect;
  /** Visible title; also names the bypass switch. */
  title: string;
  /** Accessible name of the panel region. */
  regionLabel: string;
  /** The knob row: `EffectKnob`s plus any effect-specific controls. */
  children: ReactNode;
  /** Gain-reduction meter shown beside the knobs. */
  meter: ReactNode;
}

/**
 * Shell shared by the set_param effect panels: header with the bypass
 * switch, the knob row, and the gain-reduction meter. Bypass dims the
 * panel through the `bypassed` class.
 */
export function EffectPanel({ effect, title, regionLabel, children, meter }: EffectPanelProps) {
  const bypassed = useDspStore((s) => s[effect].bypassed);
  const setBypass = useDspStore((s) => s.setBypass);

  return (
    <div
      className={`effect-panel${bypassed ? " bypassed" : ""}`}
      role="region"
      aria-label={regionLabel}
    >
      <div className="panel-header">
        <span className="panel-title">{title}</span>
        <BypassToggle bypassed={bypassed} onToggle={(v) => setBypass(effect, v)} label={title} />
      </div>

      <div className="panel-controls">
        <div className="knobs-row">{children}</div>
        <div className="gr-meter-container">{meter}</div>
      </div>
    </div>
  );
}

type KnobDisplayProps = Pick<ComponentProps<typeof Knob>, "scale" | "step" | "decimals">;

interface EffectKnobProps<E extends ScalarEffect> extends KnobDisplayProps {
  effect: E;
  param: ScalarParam<E>;
  label: string;
}

/**
 * A knob bound to one `set_param` parameter: range, unit and double-click
 * reset come from the parameter table; the knob is disabled while the
 * effect is bypassed.
 */
export function EffectKnob<E extends ScalarEffect>({
  effect,
  param,
  label,
  ...display
}: EffectKnobProps<E>) {
  const value = useDspStore((s) => s[effect][param] as number);
  const bypassed = useDspStore((s) => s[effect].bypassed);
  const setParam = useDspStore((s) => s.setParam);

  return (
    <Knob
      label={label}
      value={value}
      {...knobRange(effect, param)}
      {...display}
      onChange={(v) => setParam(effect, param, v)}
      disabled={bypassed}
    />
  );
}
