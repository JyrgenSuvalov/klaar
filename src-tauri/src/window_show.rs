//! Centralised "surface the main window" pathway.
//!
//! Every code path that wants to make the configuration window visible —
//! cold launch (when not auto-started), `RunEvent::Reopen`, the tray-menu
//! Show item, and tray-icon left-click — funnels through
//! [`show_main_window`]. The helper:
//!
//! 1. Recreates the `main` webview if it was destroyed externally
//!    (defensive — nothing in our own code destroys it).
//! 2. Attaches the close-intercept handler via [`attach_window_handlers`]
//!    to a recreated window (the original gets it once, in `setup()`).
//! 3. Calls `show()` + `set_focus()`.
//! 4. Refreshes the tray Show/Hide label.

use tauri::{AppHandle, Manager, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::tray::refresh_tray_menu_labels;

/// Window label for the configuration window. Single source of truth so
/// the cold-launch, recreate, and tray-menu paths all reference the same
/// constant.
pub const MAIN_WINDOW_LABEL: &str = "main";

/// Window dimensions mirrored from `tauri.conf.json`. Kept in code so the
/// recreate path doesn't have to re-read the JSON config — Tauri does not
/// expose the parsed config on `AppHandle` after setup.
const WINDOW_DEFAULT_WIDTH: f64 = 940.0;
const WINDOW_DEFAULT_HEIGHT: f64 = 720.0;
const WINDOW_MIN_WIDTH: f64 = 800.0;
const WINDOW_MIN_HEIGHT: f64 = 560.0;
const WINDOW_TITLE: &str = "Klaar";

/// Public entry point: surface the configuration window.
///
/// MUST be called from the main thread (Tauri window operations require
/// it). All current call sites (setup hook, `RunEvent::Reopen`, tray menu
/// handlers, tray click) already run on the main thread.
pub fn show_main_window<R: Runtime>(app: &AppHandle<R>) {
    // Ensure the window exists, attach handlers, show.
    if let Err(e) = ensure_visible(app) {
        log::error!("show_main_window: failed to surface window: {e}");
        return;
    }

    // Keep the tray label synced with the new visibility state.
    refresh_tray_menu_labels(app);
}

/// Attach the close-intercept handler (red close button + `Cmd+W` →
/// hide instead of destroy) to a window. Pulled out of the inline
/// `setup()` registration so the same code runs for the original window
/// AND for any window we recreate via the defensive rebuild path.
pub fn attach_window_handlers<R: Runtime>(app: &AppHandle<R>, window: &WebviewWindow<R>) {
    let app_handle = app.clone();
    window.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            if let Some(w) = app_handle.get_webview_window(MAIN_WINDOW_LABEL) {
                let _ = w.hide();
            }
            refresh_tray_menu_labels(&app_handle);
        }
    });
}

/// Internal: ensure the `main` window exists, then `show()` +
/// `set_focus()`. If the window was destroyed externally the rebuild branch
/// recreates it via `WebviewWindowBuilder` mirroring the `tauri.conf.json`
/// config — defensive only; nothing in our own code destroys the window.
fn ensure_visible<R: Runtime>(app: &AppHandle<R>) -> Result<(), Box<dyn std::error::Error>> {
    let window = if let Some(existing) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        existing
    } else {
        log::info!("show_main_window: building main window");
        let window = build_main_window(app)?;
        // `on_window_event` is additive, so handlers are attached exactly
        // once per window: here for a rebuilt window, in `setup()` for the
        // auto-created one.
        attach_window_handlers(app, &window);
        window
    };

    window.show()?;
    window.set_focus()?;
    Ok(())
}

fn build_main_window<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<WebviewWindow<R>, Box<dyn std::error::Error>> {
    let window =
        WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, WebviewUrl::App("index.html".into()))
            .title(WINDOW_TITLE)
            .inner_size(WINDOW_DEFAULT_WIDTH, WINDOW_DEFAULT_HEIGHT)
            .min_inner_size(WINDOW_MIN_WIDTH, WINDOW_MIN_HEIGHT)
            .resizable(true)
            .decorations(true)
            // We explicitly `show()` after creation so the unstyled-flash window
            // doesn't appear before the webview is ready.
            .visible(false)
            .build()?;
    Ok(window)
}
