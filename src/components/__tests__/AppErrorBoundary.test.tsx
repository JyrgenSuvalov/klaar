import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";

vi.mock("@/lib/reportFrontendError", () => ({
  reportFrontendError: vi.fn().mockResolvedValue(undefined),
}));

import { AppErrorBoundary } from "../AppErrorBoundary";
import { reportFrontendError } from "@/lib/reportFrontendError";

const reportMock = vi.mocked(reportFrontendError);

function Boom(): never {
  throw new Error("kaboom");
}

describe("AppErrorBoundary", () => {
  beforeEach(() => {
    reportMock.mockClear();
  });

  it("renders children when they don't throw", () => {
    render(
      <AppErrorBoundary>
        <div>main ui</div>
      </AppErrorBoundary>,
    );
    expect(screen.getByText("main ui")).toBeDefined();
    expect(reportMock).not.toHaveBeenCalled();
  });

  it("shows a fallback instead of a blank window and reports the error", () => {
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {});
    render(
      <AppErrorBoundary>
        <Boom />
      </AppErrorBoundary>,
    );
    expect(screen.getByRole("alert").textContent).toContain("Something went wrong");
    expect(screen.getByText("kaboom")).toBeDefined();
    expect(reportMock).toHaveBeenCalledTimes(1);
    const payload = reportMock.mock.calls[0][0];
    expect(payload.component).toBe("MainWindow");
    expect(payload.message).toBe("kaboom");
    expect(payload.context).toHaveProperty("componentStack");
    consoleError.mockRestore();
  });

  it("Reload reloads the window", () => {
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {});
    const onReload = vi.fn();
    render(
      <AppErrorBoundary onReload={onReload}>
        <Boom />
      </AppErrorBoundary>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Reload" }));
    expect(onReload).toHaveBeenCalledTimes(1);
    consoleError.mockRestore();
  });
});
