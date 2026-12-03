import { Switch } from "@/components/ui/switch";
import { useEngineStore } from "@/store/engineStore";
import { a11y } from "@/i18n/a11yStrings";

/** Header-bar switch between the DSP chain and dry passthrough. */
export function ProcessingToggle() {
  const processingEnabled = useEngineStore((s) => s.processingEnabled);
  const setProcessingEnabled = useEngineStore((s) => s.setProcessingEnabled);
  const isStreaming = useEngineStore((s) => s.isStreaming);

  const statusDot = (
    <span
      className={[
        "inline-block w-2 h-2 rounded-full transition-colors shrink-0",
        !isStreaming
          ? "bg-[var(--color-meter-red)]"
          : processingEnabled
            ? "bg-[var(--color-meter-green)]"
            : "bg-[var(--color-meter-yellow)]",
      ].join(" ")}
      aria-hidden
    />
  );

  return (
    <div className="flex items-center gap-2 shrink-0">
      {statusDot}
      {/* Grid-stack the label so the container always reserves the
          width of the longer glyph string ("BYPASS" is wider than
          "ACTIVE" at 10px uppercase tracking-wider). Prevents the
          divider/switch from shifting when toggling. */}
      <span
        className="grid text-[10px] uppercase tracking-wider"
        style={{ color: "var(--color-text-secondary)" }}
      >
        <span className="col-start-1 row-start-1 invisible" aria-hidden>
          Bypass
        </span>
        <span className="col-start-1 row-start-1">
          {processingEnabled ? "Active" : "Bypass"}
        </span>
      </span>
      <Switch
        id="processing-toggle"
        checked={processingEnabled}
        onCheckedChange={setProcessingEnabled}
        disabled={!isStreaming}
        aria-label={a11y.processingToggle()}
      />
    </div>
  );
}
