/// <reference types="node" />
// WCAG 2.1 AA contrast regression gate.
//
// Two layers, each catching a different failure mode:
//
//   1. Token-pair contrast assertions over the palette parsed from
//      `src/index.css` (the `@theme` block, plus the
//      `prefers-contrast: more` overrides), with `var()` chains resolved.
//      Catches a token edit that breaks contrast.
//
//   2. axe-core scan over a representative DOM fixture painted with the
//      same resolved colours. axe reads the computed style off the
//      rendered DOM, so this exercises its own contrast maths on the
//      combinations components actually use.
//
// The full <App /> shell is *not* rendered for the axe scan — it requires
// ResizeObserver, `invoke()` mocks for the device list, and several other
// JSDOM-incompatible APIs. The fixture covers the same token combinations
// with far less surface area to maintain.

import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, it, expect } from "vitest";
import { render } from "@testing-library/react";
import axe from "axe-core";
import {
  contrastRatio,
  parseColor,
  parsePalettes,
  resolveToken,
  tokenRgb,
  type ContrastPair,
  type TokenMap,
} from "./contrast";

// Read from disk: Vitest replaces CSS imports (even `?raw`) with empty
// modules. Resolved from this file so the working directory doesn't matter.
const indexCss = readFileSync(
  resolve(dirname(fileURLToPath(import.meta.url)), "../index.css"),
  "utf8",
);
const { base, highContrast } = parsePalettes(indexCss);

// ── Pair definitions ────────────────────────────────────────────────────────

const NORMAL_TEXT_PAIRS: ContrastPair[] = [
  { fg: "--color-text-primary", bg: "--color-surface", min: 4.5, label: "primary text on surface" },
  { fg: "--color-text-primary", bg: "--color-surface-elevated", min: 4.5, label: "primary text on elevated surface" },
  { fg: "--color-text-primary", bg: "--color-surface-panel", min: 4.5, label: "primary text on panel" },
  { fg: "--color-text-primary", bg: "--color-background", min: 4.5, label: "primary text on background" },
  { fg: "--color-text-secondary", bg: "--color-surface", min: 4.5, label: "secondary text on surface" },
  { fg: "--color-text-secondary", bg: "--color-background", min: 4.5, label: "secondary text on background" },
  { fg: "--color-text-secondary", bg: "--color-surface-panel", min: 4.5, label: "secondary text on panel" },
  { fg: "--color-text-option", bg: "--color-surface", min: 4.5, label: "option text on surface" },
];

const NON_TEXT_PAIRS: ContrastPair[] = [
  { fg: "--color-accent", bg: "--color-surface", min: 3.0, label: "accent (focus ring) on surface" },
  { fg: "--color-accent", bg: "--color-background", min: 3.0, label: "accent on background" },
  { fg: "--color-border", bg: "--color-surface", min: 3.0, label: "border on surface" },
  { fg: "--color-border", bg: "--color-background", min: 3.0, label: "border on background" },
  { fg: "--color-meter-green", bg: "--color-meter-bg", min: 3.0, label: "meter green on meter bg" },
  { fg: "--color-meter-yellow", bg: "--color-meter-bg", min: 3.0, label: "meter yellow on meter bg" },
  { fg: "--color-meter-red", bg: "--color-meter-bg", min: 3.0, label: "meter red on meter bg" },
  { fg: "--color-band-1", bg: "--color-eq-bg", min: 3.0, label: "EQ band 1 on EQ bg" },
  { fg: "--color-band-2", bg: "--color-eq-bg", min: 3.0, label: "EQ band 2 on EQ bg" },
  { fg: "--color-band-3", bg: "--color-eq-bg", min: 3.0, label: "EQ band 3 on EQ bg" },
  { fg: "--color-band-4", bg: "--color-eq-bg", min: 3.0, label: "EQ band 4 on EQ bg" },
  { fg: "--color-band-5", bg: "--color-eq-bg", min: 3.0, label: "EQ band 5 on EQ bg" },
  { fg: "--color-band-6", bg: "--color-eq-bg", min: 3.0, label: "EQ band 6 on EQ bg" },
  { fg: "--color-band-7", bg: "--color-eq-bg", min: 3.0, label: "EQ band 7 on EQ bg" },
  { fg: "--color-band-8", bg: "--color-eq-bg", min: 3.0, label: "EQ band 8 on EQ bg" },
];

function checkPairs(pairs: ContrastPair[], tokens: TokenMap) {
  for (const pair of pairs) {
    const fg = tokenRgb(pair.fg, tokens);
    const bg = tokenRgb(pair.bg, tokens);
    const ratio = contrastRatio(fg, bg);
    expect(
      ratio,
      `${pair.label}: ${pair.fg} (${fg}) on ${pair.bg} (${bg}) = ${ratio.toFixed(2)}:1, want ≥${pair.min}:1`,
    ).toBeGreaterThanOrEqual(pair.min);
  }
}

// ── Helpers ─────────────────────────────────────────────────────────────────

describe("palette parsing", () => {
  it("resolves var() chains to the literal colour", () => {
    const tokens = { "--a": "var(--b)", "--b": "var(--c)", "--c": "#123456" };
    expect(resolveToken("--a", tokens)).toBe("#123456");
  });

  it("rejects missing tokens and cycles", () => {
    expect(() => resolveToken("--nope", {})).toThrow("Token not found");
    expect(() => resolveToken("--a", { "--a": "var(--b)", "--b": "var(--a)" })).toThrow(
      "Cyclic",
    );
  });

  it("converts oklch to sRGB", () => {
    expect(parseColor("oklch(100% 0 0deg)")).toEqual([255, 255, 255]);
    expect(parseColor("oklch(0% 0 0deg)")).toEqual([0, 0, 0]);
    // CSS Color 4 reference value for sRGB red.
    expect(parseColor("oklch(62.8% 0.2577 29.23deg)")).toEqual([255, 0, 0]);
  });

  it("reads the app palette and its high-contrast overrides from index.css", () => {
    expect(resolveToken("--color-accent", base)).toMatch(/^oklch\(/);
    expect(base["--color-text-primary"]).not.toBe(highContrast["--color-text-primary"]);
    // Tokens the high-contrast block leaves alone keep their base value.
    expect(highContrast["--color-surface"]).toBe(base["--color-surface"]);
  });
});

// ── Tests ───────────────────────────────────────────────────────────────────

describe.each([
  ["default", base],
  ["high-contrast", highContrast],
])("WCAG 2.1 AA contrast — %s palette", (_name, tokens) => {
  it("normal-text token pairs reach 4.5:1", () => {
    checkPairs(NORMAL_TEXT_PAIRS, tokens);
  });

  it("non-text UI token pairs reach 3:1", () => {
    checkPairs(NON_TEXT_PAIRS, tokens);
  });
});

describe("axe-core colour-contrast — representative fixture", () => {
  it("renders a fixture with no contrast violations", async () => {
    const t = (name: string) => tokenRgb(name, base);
    const { container } = render(
      <div style={{ backgroundColor: t("--color-background"), color: t("--color-text-primary") }}>
        <div style={{ backgroundColor: t("--color-surface"), color: t("--color-text-primary") }}>
          Primary on surface
        </div>
        <div style={{ backgroundColor: t("--color-surface"), color: t("--color-text-secondary") }}>
          Secondary on surface
        </div>
        <div style={{ backgroundColor: t("--color-surface"), color: t("--color-text-option") }}>
          Option on surface
        </div>
        <div style={{ backgroundColor: t("--color-surface-elevated"), color: t("--color-text-primary") }}>
          Primary on elevated
        </div>
        <div style={{ backgroundColor: t("--color-surface-panel"), color: t("--color-text-primary") }}>
          Primary on panel
        </div>
        <div style={{ backgroundColor: t("--color-surface-panel"), color: t("--color-text-secondary") }}>
          Secondary on panel
        </div>
        <div style={{ backgroundColor: t("--color-background"), color: t("--color-text-secondary") }}>
          Secondary on background
        </div>
        <button
          style={{
            backgroundColor: t("--color-surface"),
            color: t("--color-text-primary"),
            border: `1px solid ${t("--color-border")}`,
          }}
        >
          Button
        </button>
        <input
          type="text"
          defaultValue="profile name"
          aria-label="Profile name"
          style={{
            backgroundColor: t("--color-surface-elevated"),
            color: t("--color-text-primary"),
            border: `1px solid ${t("--color-border")}`,
          }}
        />
      </div>,
    );

    const results = await axe.run(container, {
      runOnly: { type: "rule", values: ["color-contrast"] },
    });

    if (results.violations.length > 0) {
      const summary = results.violations
        .map(
          (v) =>
            `- ${v.id}: ${v.description}\n  nodes:\n${v.nodes
              .map((n) => `    ${n.target.join(" ")} — ${n.failureSummary ?? ""}`)
              .join("\n")}`,
        )
        .join("\n");
      throw new Error(`axe-core contrast violations:\n${summary}`);
    }
    expect(results.violations).toEqual([]);
  });
});
