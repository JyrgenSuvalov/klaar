import { invoke } from "@tauri-apps/api/core";
import type { FrontendErrorPayload } from "@/generated/ipc/FrontendErrorPayload";

/**
 * Send a structured render-error report to the Rust log pipeline. Used by
 * `OnboardingErrorBoundary` and the gate's webview-remount heartbeat
 * (diagnostics).
 *
 * Never throws — the caller is typically already in a degraded state and a
 * reporting failure should not cascade. On rejection the error is logged to
 * `console.error` so it is at least visible in DevTools during development.
 */
export async function reportFrontendError(
  payload: FrontendErrorPayload,
): Promise<void> {
  try {
    await invoke("report_frontend_error", { payload });
  } catch (e) {
    // Swallow — the boundary fallback UI must still render even if the IPC
    // itself fails (e.g. backend command not registered, capability denied).
    console.error("[reportFrontendError] IPC failed:", e, "payload:", payload);
  }
}
