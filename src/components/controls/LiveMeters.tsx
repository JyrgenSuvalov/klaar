/**
 * Store-connected meters.
 *
 * Meter values change every animation frame while audio is flowing. Each
 * wrapper subscribes to exactly the two scalars it draws, so a meter update
 * re-renders only that meter — never the panel or App that contains it.
 * Parents must not select meter values themselves.
 */
import type { ComponentProps } from "react";
import { useEngineStore, type MeterKey } from "@/store/engineStore";
import { Meter } from "./Meter";
import { GainReductionMeter } from "./GainReductionMeter";

type LiveMeterProps = Omit<ComponentProps<typeof Meter>, "level" | "peakLevel"> & {
  meterKey: MeterKey;
};

export function LiveMeter({ meterKey, ...rest }: LiveMeterProps) {
  const level = useEngineStore((s) => s.smoothedMeters[meterKey]);
  const peakLevel = useEngineStore((s) => s.peakMeters[meterKey]);
  return <Meter level={level} peakLevel={peakLevel} {...rest} />;
}

type LiveGainReductionMeterProps = Omit<
  ComponentProps<typeof GainReductionMeter>,
  "reduction" | "peakReduction"
> & {
  meterKey: MeterKey;
};

export function LiveGainReductionMeter({ meterKey, ...rest }: LiveGainReductionMeterProps) {
  const reduction = useEngineStore((s) => s.smoothedMeters[meterKey]);
  const peakReduction = useEngineStore((s) => s.peakMeters[meterKey]);
  return <GainReductionMeter reduction={reduction} peakReduction={peakReduction} {...rest} />;
}
