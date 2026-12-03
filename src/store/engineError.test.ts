import { toEngineError } from "./engineStore";

describe("toEngineError", () => {
  it("maps every backend kind to the banner type", () => {
    expect(toEngineError({ kind: "driver_missing" })).toEqual({ type: "driver_missing" });
    expect(toEngineError({ kind: "microphone_permission_denied" })).toEqual({
      type: "microphone_permission_denied",
    });
    expect(toEngineError({ kind: "microphone_permission_denied_persistent" })).toEqual({
      type: "microphone_permission_denied_persistent",
    });
    expect(toEngineError({ kind: "sample_rate_mismatch", message: "44.1 vs 48 kHz" })).toEqual({
      type: "sample_rate_mismatch",
      message: "44.1 vs 48 kHz",
    });
    expect(toEngineError({ kind: "generic", message: "boom" })).toEqual({
      type: "generic",
      message: "boom",
    });
  });

  it("treats anything unstructured as generic without searching its text", () => {
    expect(toEngineError("driver_missing")).toEqual({ type: "generic", message: "driver_missing" });
    expect(toEngineError(new Error("microphone_permission_denied"))).toEqual({
      type: "generic",
      message: "microphone_permission_denied",
    });
    expect(toEngineError({ kind: "something_new", message: "later" })).toEqual({
      type: "generic",
      message: "later",
    });
    expect(toEngineError({ kind: "something_new" })).toEqual({
      type: "generic",
      message: '{"kind":"something_new"}',
    });
  });
});
