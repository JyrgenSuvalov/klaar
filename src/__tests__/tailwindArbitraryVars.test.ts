/**
 * Tailwind 4 dropped the v3 shorthand that wrapped a bare custom-property
 * arbitrary value (square brackets holding just `--name`) in `var()`. Under
 * v4 it compiles to the bare property name as the CSS value, which browsers
 * discard, so the utility silently does nothing. Classes must spell out
 * `var(...)` inside the brackets, or use the v4 parenthesis form.
 *
 * jsdom never runs Tailwind, so component tests can't catch this; scan the
 * sources instead. (Tailwind also scans this file for class candidates, so
 * keep literal example classes out of it.)
 */
import { describe, it, expect } from "vitest";

const sources = import.meta.glob<string>(
  ["/src/**/*.{ts,tsx,css}", "!/src/**/*.test.{ts,tsx}"],
  { query: "?raw", import: "default", eager: true },
);

// Bare `--name` in brackets, optionally after a type hint such as `length:`.
const V3_BARE_VAR = new RegExp(String.raw`\[(?:[a-z-]+:)?--[\w-]+\]`, "g");

describe("Tailwind arbitrary custom-property values", () => {
  it("scans the source tree", () => {
    expect(Object.keys(sources).length).toBeGreaterThan(20);
  });

  it("never use the Tailwind 3 `[--var]` shorthand", () => {
    const offenders: string[] = [];
    for (const [path, text] of Object.entries(sources)) {
      text.split("\n").forEach((line, i) => {
        for (const m of line.matchAll(V3_BARE_VAR)) {
          offenders.push(`${path}:${i + 1}: ${m[0]}`);
        }
      });
    }
    expect(offenders).toEqual([]);
  });
});
