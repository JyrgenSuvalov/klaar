import { Component, type ErrorInfo, type ReactNode } from "react";
import { reportFrontendError } from "@/lib/reportFrontendError";

interface Props {
  children: ReactNode;
  /** Reloads the window. Injectable for tests; defaults to a full page reload. */
  onReload?: () => void;
}

interface State {
  error: Error | null;
}

/**
 * Top-level error boundary for the main window.
 *
 * Without it, a render throw anywhere in the main UI unmounts the whole
 * React tree and leaves a blank window. This reports the error to the
 * backend log and shows a fallback with a Reload action. Reload (rather
 * than re-mounting in place) gives the stores, IPC listeners and polling
 * loops a clean start instead of resuming from the state that just threw.
 */
export class AppErrorBoundary extends Component<Props, State> {
  state: State = { error: null };

  static getDerivedStateFromError(error: Error): State {
    return { error };
  }

  componentDidCatch(error: Error, errorInfo: ErrorInfo): void {
    // Fire-and-forget; reportFrontendError never throws.
    void reportFrontendError({
      component: "MainWindow",
      message: error.message || "<no message>",
      stack: error.stack,
      context: {
        componentStack: errorInfo.componentStack ?? null,
      },
    });
  }

  private handleReload = (): void => {
    if (this.props.onReload) {
      this.props.onReload();
    } else {
      window.location.reload();
    }
  };

  render(): ReactNode {
    if (this.state.error === null) {
      return this.props.children;
    }
    return (
      <div
        role="alert"
        className="flex h-screen flex-col items-center justify-center gap-3 px-6 text-center text-sm"
        style={{ backgroundColor: "var(--color-background)", color: "var(--color-text-primary)" }}
      >
        <p className="font-medium">Something went wrong in Klaar's window.</p>
        <p style={{ color: "var(--color-text-secondary)" }}>
          The error has been logged. Reload the window to continue; if it keeps happening,
          restart Klaar.
        </p>
        <pre
          className="max-h-32 max-w-full overflow-auto rounded px-2 py-1.5 text-[10px] font-mono whitespace-pre-wrap break-all"
          style={{
            backgroundColor: "var(--color-surface)",
            border: "1px solid var(--color-border)",
          }}
        >
          {this.state.error.message || "<no message>"}
        </pre>
        <button
          type="button"
          onClick={this.handleReload}
          className="cursor-pointer rounded bg-[var(--color-accent)] px-3 py-1 text-xs text-white hover:bg-[var(--color-accent-hover)] focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-[var(--color-accent)]"
        >
          Reload
        </button>
      </div>
    );
  }
}
