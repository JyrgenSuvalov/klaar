import { describe, expect, it } from "vitest";

import { isOlderThan } from "./semver";

describe("isOlderThan", () => {
  it("compares numerically, component by component", () => {
    expect(isOlderThan("1.0.0", "1.0.1")).toBe(true);
    expect(isOlderThan("1.9.0", "1.10.0")).toBe(true);
    expect(isOlderThan("0.99.99", "1.0.0")).toBe(true);
    expect(isOlderThan("1.0.1", "1.0.0")).toBe(false);
    expect(isOlderThan("2.0.0", "1.99.99")).toBe(false);
  });

  it("equal versions are not older", () => {
    expect(isOlderThan("1.2.3", "1.2.3")).toBe(false);
  });

  it("accepts a leading v", () => {
    expect(isOlderThan("v1.0.0", "1.0.1")).toBe(true);
  });

  it("fails open when either side is not MAJOR.MINOR.PATCH", () => {
    expect(isOlderThan("1.0", "1.0.1")).toBe(false);
    expect(isOlderThan("1.0.0-beta", "1.0.1")).toBe(false);
    expect(isOlderThan("", "1.0.1")).toBe(false);
    expect(isOlderThan("1.0.0", "garbage")).toBe(false);
  });
});
