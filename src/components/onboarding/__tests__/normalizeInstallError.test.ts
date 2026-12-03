import { describe, expect, it } from "vitest";

import { normalizeInstallError } from "../types";

describe("normalizeInstallError", () => {
  it("passes the backend's two kinds through", () => {
    expect(normalizeInstallError({ kind: "UserCancelled" })).toEqual({ kind: "UserCancelled" });
    expect(normalizeInstallError({ kind: "CopyFailed", message: "disk full" })).toEqual({
      kind: "CopyFailed",
      message: "disk full",
    });
  });

  it("treats a CopyFailed without a message as an empty message", () => {
    expect(normalizeInstallError({ kind: "CopyFailed" })).toEqual({
      kind: "CopyFailed",
      message: "",
    });
  });

  it("names an unknown kind in the message", () => {
    expect(normalizeInstallError({ kind: "Mystery" })).toEqual({
      kind: "CopyFailed",
      message: "Unknown error: Mystery",
    });
  });

  it("stringifies a non-object rejection", () => {
    expect(normalizeInstallError("IPC denied")).toEqual({
      kind: "CopyFailed",
      message: "IPC denied",
    });
  });
});
