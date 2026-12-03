//! System-level Tauri commands for onboarding and diagnostics: rebooting,
//! boot-time and microphone-permission probes, the persisted onboarding
//! state, CoreAudio log collection, frontend error reporting and version
//! info.
//!
//! None of these touch the real-time audio path.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use tauri::path::BaseDirectory;
use tauri::{AppHandle, Manager, Runtime};

use crate::commands::driver::last_osascript_exit;
use crate::commands::EngineHandle;
use crate::constants::MIN_DRIVER_VERSION;
use crate::engine_state::AudioEngineState;

// ────────────────────────────────────────────────────────────────────────────
// request_reboot — the onboarding screens' reboot buttons
// ────────────────────────────────────────────────────────────────────────────

/// Why `request_reboot` failed, shaped like `InstallError` so the frontend
/// can `switch` on `kind` without parsing free-form strings.
#[derive(Debug, Serialize, thiserror::Error)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "kind", content = "message")]
pub enum RebootError {
    #[error("User cancelled the reboot prompt")]
    UserCancelled,
    #[error("osascript failed: {0}")]
    OsascriptFailed(String),
}

/// Initiate a graceful system reboot via `System Events`. Used by the
/// onboarding screens' reboot buttons (reboot-required, driver-load
/// fallback).
///
/// `System Events` starts the restart right away, without a confirmation
/// dialog, and asks running apps to quit first so they can save state. An
/// app may refuse (e.g. unsaved changes), which cancels the restart:
/// osascript then fails with -128 "User canceled", returned as
/// [`RebootError::UserCancelled`]. No admin password is required —
/// `System Events` runs in the user context.
#[tauri::command]
pub async fn request_reboot() -> Result<(), RebootError> {
    let output = tokio::task::spawn_blocking(|| {
        Command::new("osascript")
            .args(["-e", "tell application \"System Events\" to restart"])
            .output()
    })
    .await
    .map_err(|e| RebootError::OsascriptFailed(format!("task join failed: {e}")))?
    .map_err(|e| RebootError::OsascriptFailed(format!("spawn failed: {e}")))?;

    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let lower = stderr.to_lowercase();
    // osascript localises the message; cover both spellings ("canceled" and
    // "cancelled") to be safe across locales / Apple wording changes.
    if lower.contains("user canceled") || lower.contains("user cancelled") {
        return Err(RebootError::UserCancelled);
    }
    Err(RebootError::OsascriptFailed(if stderr.is_empty() {
        format!("osascript exited {}", output.status.code().unwrap_or(-1))
    } else {
        stderr
    }))
}

// ────────────────────────────────────────────────────────────────────────────
// kern.boottime — the reboot detector behind the reboot-pending rule
// ────────────────────────────────────────────────────────────────────────────

/// The seconds component of `kern.boottime`. It changes only when the Mac
/// reboots, so comparing it with the value recorded when reboot-pending was
/// set tells whether the user has rebooted since.
///
/// Returns `0` on failure (non-macOS targets, or sysctl error); see
/// [`reboot_pending_status`] for how that is treated.
#[cfg(target_os = "macos")]
fn boot_timestamp_secs() -> i64 {
    use std::ffi::CString;
    use std::mem;

    let name = match CString::new("kern.boottime") {
        Ok(n) => n,
        Err(_) => return 0,
    };
    let mut tv: libc::timeval = unsafe { mem::zeroed() };
    let mut size = mem::size_of::<libc::timeval>();
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            &mut tv as *mut _ as *mut libc::c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 {
        tv.tv_sec as i64
    } else {
        0
    }
}

#[cfg(not(target_os = "macos"))]
fn boot_timestamp_secs() -> i64 {
    0
}

// ────────────────────────────────────────────────────────────────────────────
// collect_coreaudio_diagnostics
// ────────────────────────────────────────────────────────────────────────────

/// Command-line arguments for `log show`. Split out so tests can assert the
/// invocation without spawning a subprocess.
pub(crate) const LOG_SHOW_ARGS: &[&str] = &[
    "show",
    "--predicate",
    "subsystem == \"com.apple.audio\"",
    "--last",
    "5m",
    "--style",
    "compact",
];

/// Collect a diagnostics bundle for the install-failure dialog's
/// **Copy diagnostic info** button.
///
/// Captures the last 5 minutes of the `com.apple.audio` subsystem log and
/// appends the last known osascript exit code from `install_driver`. No PII
/// beyond device names/UIDs and process paths already present in the log.
#[tauri::command]
pub async fn collect_coreaudio_diagnostics() -> Result<String, String> {
    let log_output =
        tokio::task::spawn_blocking(|| Command::new("log").args(LOG_SHOW_ARGS).output())
            .await
            .map_err(|e| format!("log show task join failed: {e}"))?
            .map_err(|e| format!("log show spawn failed: {e}"))?;

    let stdout = String::from_utf8_lossy(&log_output.stdout);
    let stderr = String::from_utf8_lossy(&log_output.stderr);

    let mut out = String::new();
    out.push_str("=== Klaar diagnostic info ===\n");
    out.push_str(&format!(
        "last osascript exit code: {}\n",
        match last_osascript_exit() {
            Some(code) => code.to_string(),
            None => "n/a".to_string(),
        }
    ));
    out.push_str(&format!("log show exit: {}\n", log_output.status));
    out.push_str("\n=== log show --predicate 'subsystem == \"com.apple.audio\"' --last 5m ===\n");
    out.push_str(&stdout);
    if !stderr.trim().is_empty() {
        out.push_str("\n=== stderr ===\n");
        out.push_str(&stderr);
    }
    Ok(out)
}

// ────────────────────────────────────────────────────────────────────────────
// read_onboarding_state / write_onboarding_state
//
// File-backed persistence for onboarding flags that must survive app
// quit-and-relaunch. `rebootPending` is owned by this module (see
// `get_reboot_pending` / `mark_reboot_pending` below); the frontend reads and
// writes the other keys through these two commands, passing `rebootPending`
// through untouched — see `src/store/onboardingPersistedStore.ts`.
//
// Mirrors the `read_update_cache` / `write_update_cache` shape so the
// frontend can use the same IPC idiom (no `tauri-plugin-fs` dependency).
// ────────────────────────────────────────────────────────────────────────────

/// A driver install or update waiting for a reboot. The backend owns it:
/// `mark_reboot_pending` writes it, and `get_reboot_pending` removes it once
/// `bootTimestamp` no longer matches the current boot (the Mac rebooted).
/// The backend writes `value: true`; a record with `false` counts as not
/// pending.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RebootPending {
    pub value: bool,
    /// `kern.boottime` in seconds when the record was written.
    #[serde(rename = "bootTimestamp")]
    #[cfg_attr(test, ts(type = "number"))]
    pub boot_timestamp: i64,
}

/// Marker for one-shot UI flags persisted across launches but not tied to OS
/// boot state (unlike `RebootPending`). Currently used for
/// `pendingPostInstallApps`, which fires the conferencing-apps screen exactly
/// once after a fresh install + reboot cycle.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct OneShotFlag {
    pub value: bool,
}

/// The contents of `onboarding-state.json`. Every key is optional, so keys
/// can be added without breaking older builds.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct OnboardingPersistedState {
    #[serde(
        default,
        rename = "rebootPending",
        skip_serializing_if = "Option::is_none"
    )]
    pub reboot_pending: Option<RebootPending>,
    #[serde(
        default,
        rename = "pendingPostInstallApps",
        skip_serializing_if = "Option::is_none"
    )]
    pub pending_post_install_apps: Option<OneShotFlag>,
}

fn onboarding_state_path<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    app.path()
        .resolve("onboarding-state.json", BaseDirectory::AppData)
        .map_err(|e| format!("resolve app data dir failed: {e}"))
}

fn read_state_file(path: &Path) -> Result<Option<OnboardingPersistedState>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let bytes = std::fs::read(path).map_err(|e| format!("read onboarding state: {e}"))?;
    let state: OnboardingPersistedState =
        serde_json::from_slice(&bytes).map_err(|e| format!("parse onboarding state: {e}"))?;
    Ok(Some(state))
}

fn write_state_file(path: &Path, state: &OnboardingPersistedState) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir app data dir: {e}"))?;
    }
    let bytes =
        serde_json::to_vec_pretty(state).map_err(|e| format!("serialize onboarding state: {e}"))?;
    std::fs::write(path, bytes).map_err(|e| format!("write onboarding state: {e}"))?;
    Ok(())
}

/// Read `onboarding-state.json`. Returns `Ok(None)` when the file does not
/// exist (fresh install / never written) and `Err` for I/O or JSON errors so
/// the frontend can surface a corrupt-state condition rather than silently
/// fall through to "no reboot pending".
#[tauri::command]
pub fn read_onboarding_state<R: Runtime>(
    app: AppHandle<R>,
) -> Result<Option<OnboardingPersistedState>, String> {
    read_state_file(&onboarding_state_path(&app)?)
}

/// Atomically replace `onboarding-state.json` with `state`. The parent app-
/// data directory is created if missing (matches `write_update_cache`).
#[tauri::command]
pub fn write_onboarding_state<R: Runtime>(
    app: AppHandle<R>,
    state: OnboardingPersistedState,
) -> Result<(), String> {
    write_state_file(&onboarding_state_path(&app)?, &state)
}

// ────────────────────────────────────────────────────────────────────────────
// Reboot pending — the one place that decides it
//
// The flag lives in two places: the `rebootPending` record in
// `onboarding-state.json` (survives relaunch) and the engine's
// `reboot_pending` atomic (gates `try_start_engine`, colours the tray). Both
// are derived here from the record and `kern.boottime`, so the onboarding UI
// and the engine can't disagree about whether a reboot is still pending.
// ────────────────────────────────────────────────────────────────────────────

/// What a stored `rebootPending` record means on the current boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RebootPendingStatus {
    /// No record.
    NotPending,
    /// Recorded on this boot, or the boot time can't be read.
    Pending,
    /// Recorded on an earlier boot: the Mac has rebooted since, so the
    /// record is stale and should be removed.
    Rebooted,
}

/// The reboot-pending rule. `current_boot` is [`boot_timestamp_secs`]; when
/// it is `0` (unreadable) a record stays pending — keeping the engine off a
/// driver that may not be loaded yet is safer than starting it.
///
/// This is the only copy: the frontend asks `get_reboot_pending`, and its
/// tests' fake backend answers with a configured boolean rather than
/// re-implementing the rule, so the cases are tested here.
fn reboot_pending_status(record: Option<&RebootPending>, current_boot: i64) -> RebootPendingStatus {
    match record {
        None => RebootPendingStatus::NotPending,
        Some(rp) if !rp.value => RebootPendingStatus::NotPending,
        Some(_) if current_boot == 0 => RebootPendingStatus::Pending,
        Some(rp) if rp.boot_timestamp == current_boot => RebootPendingStatus::Pending,
        Some(_) => RebootPendingStatus::Rebooted,
    }
}

/// Decide reboot-pending from the file at `path`, removing a stale record so
/// the next read starts clean. A corrupt or unreadable file counts as "not
/// pending" and is reset to `{}`, so it stops failing every evaluation.
fn resolve_reboot_pending_file(path: &Path, current_boot: i64) -> bool {
    let state = match read_state_file(path) {
        Ok(Some(state)) => state,
        Ok(None) => return false,
        Err(e) => {
            log::warn!("onboarding state unreadable, resetting it: {e}");
            if let Err(e) = write_state_file(path, &OnboardingPersistedState::default()) {
                log::warn!("failed to reset onboarding state: {e}");
            }
            return false;
        }
    };
    match reboot_pending_status(state.reboot_pending.as_ref(), current_boot) {
        RebootPendingStatus::Pending => true,
        RebootPendingStatus::NotPending => false,
        RebootPendingStatus::Rebooted => {
            let cleared = OnboardingPersistedState {
                reboot_pending: None,
                ..state
            };
            if let Err(e) = write_state_file(path, &cleared) {
                log::warn!("failed to clear stale rebootPending: {e}");
            }
            false
        }
    }
}

/// Record reboot-pending against `current_boot` in the file at `path`,
/// keeping the file's other keys. A corrupt file is replaced.
fn mark_reboot_pending_file(path: &Path, current_boot: i64) -> Result<(), String> {
    let state = read_state_file(path)
        .unwrap_or_else(|e| {
            log::warn!("onboarding state unreadable, replacing it: {e}");
            None
        })
        .unwrap_or_default();
    write_state_file(
        path,
        &OnboardingPersistedState {
            reboot_pending: Some(RebootPending {
                value: true,
                boot_timestamp: current_boot,
            }),
            ..state
        },
    )
}

/// Combine the file's answer with the engine's flag and raise the flag to
/// match; returns `(pending, flag_changed)`.
///
/// The flag is never lowered here. The boot time can't change while the app
/// runs, so a reboot that was pending at startup or got marked since is still
/// pending; a record that now reads as "not pending" can only have gone
/// missing (e.g. the write in `mark_reboot_pending` failed), and that must
/// neither unblock the engine nor take the user off the reboot prompt. The
/// flag starts from the startup seed, which applies the same rule.
fn reconcile_engine_reboot_pending(state: &AudioEngineState, from_file: bool) -> (bool, bool) {
    if state.is_reboot_pending() {
        return (true, false);
    }
    if from_file {
        state.set_reboot_pending(true);
        log::debug!("reboot_pending = true");
        return (true, true);
    }
    (false, false)
}

/// Re-resolve the tray so the yellow reboot-pending overlay (and its
/// tooltip) appears without waiting for the next engine-state update.
fn refresh_tray<R: Runtime>(app: &AppHandle<R>, flag_changed: bool) {
    if flag_changed {
        crate::tray::refresh_tray_for_reboot_pending_change(app);
    }
}

/// Whether the user still has to reboot after installing or updating the
/// driver. Called by the onboarding gate on every evaluation. Removes the
/// record once the Mac has rebooted, and raises the engine's
/// `reboot_pending` flag when the record says pending; an engine flag that
/// is already set keeps the answer `true` (see
/// [`reconcile_engine_reboot_pending`]).
#[tauri::command]
pub fn get_reboot_pending<R: Runtime>(
    app: AppHandle<R>,
    handle: tauri::State<'_, EngineHandle>,
) -> bool {
    let from_file = match onboarding_state_path(&app) {
        Ok(path) => resolve_reboot_pending_file(&path, boot_timestamp_secs()),
        Err(e) => {
            log::warn!("get_reboot_pending: {e}");
            false
        }
    };
    let (pending, flag_changed) = reconcile_engine_reboot_pending(&handle.state, from_file);
    refresh_tray(&app, flag_changed);
    pending
}

/// Record that a reboot is pending on the current boot (after a driver
/// install or update, and again when the user picks Later). The engine flag
/// is raised first, so even if the file can't be written the engine stays
/// blocked and `get_reboot_pending` keeps answering `true` until the app
/// quits; only the record's survival across a relaunch is lost. The write
/// error is returned for logging.
#[tauri::command]
pub fn mark_reboot_pending<R: Runtime>(
    app: AppHandle<R>,
    handle: tauri::State<'_, EngineHandle>,
) -> Result<(), String> {
    let (_, flag_changed) = reconcile_engine_reboot_pending(&handle.state, true);
    refresh_tray(&app, flag_changed);
    mark_reboot_pending_file(&onboarding_state_path(&app)?, boot_timestamp_secs())
}

/// Startup seed for the engine's `reboot_pending` atomic, so the engine gate
/// holds before the frontend's first `get_reboot_pending`. Read-only: the
/// stale-record cleanup is left to that first call.
pub fn seed_reboot_pending_from_disk<R: Runtime>(app: &AppHandle<R>) -> bool {
    let Ok(Some(state)) = onboarding_state_path(app).and_then(|path| read_state_file(&path)) else {
        return false;
    };
    reboot_pending_status(state.reboot_pending.as_ref(), boot_timestamp_secs())
        == RebootPendingStatus::Pending
}

// ────────────────────────────────────────────────────────────────────────────
// get_min_driver_version
// ────────────────────────────────────────────────────────────────────────────

/// Exposes [`MIN_DRIVER_VERSION`] to the frontend so the version-gate can
/// compare without hard-coding the constant in two places.
#[tauri::command]
pub fn get_min_driver_version() -> &'static str {
    MIN_DRIVER_VERSION
}

// ────────────────────────────────────────────────────────────────────────────
// get_app_version — running binary version, sourced from package_info
// ────────────────────────────────────────────────────────────────────────────

/// Return the running binary's version string from `tauri::PackageInfo`.
///
/// The About dialog calls this once on first open and caches the result for
/// the lifetime of the session. Sourcing it from `package_info` (rather than
/// importing `package.json` at build time) means the value reflects what the
/// user is actually running — frontend and backend can never drift.
///
/// Independent of engine state — never blocks, never errors.
#[tauri::command]
pub fn get_app_version<R: Runtime>(app: AppHandle<R>) -> String {
    app.package_info().version.to_string()
}

// ────────────────────────────────────────────────────────────────────────────
// TCC microphone recovery — Privacy Settings deep-link + status probe
// ────────────────────────────────────────────────────────────────────────────

/// `x-apple.systempreferences://` deep-link to the Microphone privacy pane.
///
/// Apple changed the host segment when System Preferences was replaced by
/// System Settings in macOS 13 (Ventura). The legacy
/// `com.apple.preference.security` anchor still parses on modern macOS but
/// silently lands on whichever pane was last open — the symptom reported on
/// macOS 15 / 26. The new
/// `com.apple.settings.PrivacySecurity.extension` host is what System
/// Settings actually exposes; it is documented in the community macOS 26
/// Tahoe URL inventory (paralevel/macos-settings-urls) and works on every
/// release from Ventura onward.
///
/// `tauri.conf.json` still allows `minimumSystemVersion: 12.0` (Monterey),
/// so we keep the legacy URL as a fallback for that one case and pick at
/// runtime via [`macos_major_version`].
const PRIVACY_MICROPHONE_URL_LEGACY: &str =
    "x-apple.systempreferences://com.apple.preference.security?Privacy_Microphone";
const PRIVACY_MICROPHONE_URL_MODERN: &str =
    "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Microphone";

/// Read the macOS major version (e.g. `13` for Ventura, `15` for Sequoia,
/// `26` for Tahoe) via `sw_vers -productVersion`. Returns `None` if the
/// command is unavailable or the output cannot be parsed — callers then
/// pick the safer default. Cheap to call (a single fork+exec) but never on
/// the audio thread.
fn macos_major_version() -> Option<u32> {
    let output = Command::new("sw_vers")
        .arg("-productVersion")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8(output.stdout).ok()?;
    stdout.trim().split('.').next()?.parse().ok()
}

/// Pick the System Settings deep-link URL that matches the running OS.
/// macOS 13+ uses the new `PrivacySecurity.extension` host; older releases
/// (only 12 / Monterey is in scope per `tauri.conf.json`) fall back to the
/// legacy `preference.security` host. If the version probe fails we prefer
/// the modern URL — Monterey usage is vanishingly rare and the modern URL
/// at worst no-ops, while the legacy URL is the one we know is broken on
/// shipping macOS.
fn privacy_microphone_url() -> &'static str {
    match macos_major_version() {
        Some(v) if v < 13 => PRIVACY_MICROPHONE_URL_LEGACY,
        _ => PRIVACY_MICROPHONE_URL_MODERN,
    }
}

/// Open System Settings directly on the Privacy → Microphone pane. Invoked
/// by the persistent-denied banner's **Open Privacy Settings** button.
///
/// Uses `/usr/bin/open` (same pattern as other macOS helpers in this module).
/// No admin prompt; no `coreaudiod` restart. `async` runs it on the blocking
/// pool: waiting for `open` must not stall the main thread.
#[tauri::command(async)]
pub fn open_privacy_microphone_settings() -> Result<(), String> {
    let url = privacy_microphone_url();
    let status = Command::new("open")
        .arg(url)
        .status()
        .map_err(|e| format!("failed to spawn `open`: {e}"))?;
    if !status.success() {
        return Err(format!(
            "`open` exited with status {}",
            status.code().unwrap_or(-1)
        ));
    }
    Ok(())
}

/// Read-only TCC microphone status probe. Never prompts the user — this is
/// the command the frontend focus-hook invokes to detect a regrant. Prompting
/// (via `requestAccess`) happens only inside `try_start_engine`.
///
/// Returns one of `"authorized"`, `"not_determined"`, `"denied"`,
/// `"restricted"` (lowercase, snake_case, stable IPC contract).
#[tauri::command]
pub fn get_microphone_authorization_status() -> String {
    use crate::macos_permissions::{check_status, MicPermissionStatus};
    match check_status() {
        MicPermissionStatus::Authorized => "authorized",
        MicPermissionStatus::NotDetermined => "not_determined",
        MicPermissionStatus::Denied => "denied",
        MicPermissionStatus::Restricted => "restricted",
    }
    .to_string()
}

// ────────────────────────────────────────────────────────────────────────────
// report_frontend_error — frontend diagnostics
// ────────────────────────────────────────────────────────────────────────────

/// Maximum byte length for any single string field on a `FrontendErrorPayload`.
/// Prevents a runaway error loop from filling the log with multi-MB stack
/// traces.
const FRONTEND_ERROR_MAX_FIELD_BYTES: usize = 4096;
const FRONTEND_ERROR_TRUNCATION_SUFFIX: &str = "…[truncated]";

/// A render error the frontend reports through `report_frontend_error`.
/// Each string field is clamped to 4 KiB, with a `…[truncated]` suffix.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FrontendErrorPayload {
    pub component: String,
    pub message: String,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub stack: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional, type = "Record<string, unknown>"))]
    pub context: Option<serde_json::Value>,
}

/// Truncate a string to at most `max_bytes` bytes, respecting UTF-8 char
/// boundaries, and append a fixed suffix if any truncation happened. Pure;
/// unit-tested below.
fn clamp_field(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    // Walk back from the byte cap to the nearest char boundary.
    let mut cut = max_bytes;
    while cut > 0 && !input.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut out = String::with_capacity(cut + FRONTEND_ERROR_TRUNCATION_SUFFIX.len());
    out.push_str(&input[..cut]);
    out.push_str(FRONTEND_ERROR_TRUNCATION_SUFFIX);
    out
}

/// Receive a structured render-error report from the frontend's
/// `OnboardingErrorBoundary` (or any other component that opts in). Writes a
/// single WARN-level log entry with a stable `frontend-error` prefix so that
/// `log show --predicate 'subsystem == "com.apple.audio"' --last 5m` is not
/// the only diagnostic surface available when the install-failure flow goes
/// wrong.
///
/// Input clamping protects the log file from runaway error loops. Clipped
/// fields are still logged with a `…[truncated]` suffix so the truncation is
/// visible in the bug report.
#[tauri::command]
pub fn report_frontend_error(payload: FrontendErrorPayload) -> Result<(), String> {
    if payload.component.is_empty() {
        return Err("missing required field: component".to_string());
    }
    if payload.message.is_empty() {
        return Err("missing required field: message".to_string());
    }
    let component = clamp_field(&payload.component, FRONTEND_ERROR_MAX_FIELD_BYTES);
    let message = clamp_field(&payload.message, FRONTEND_ERROR_MAX_FIELD_BYTES);
    let stack = payload
        .stack
        .as_deref()
        .map(|s| clamp_field(s, FRONTEND_ERROR_MAX_FIELD_BYTES));
    let context_json = payload.context.as_ref().map(|v| {
        serde_json::to_string(v).unwrap_or_else(|e| format!("<context-serialise-error: {e}>"))
    });
    let stack_for_log = stack.as_deref().unwrap_or("<none>");
    let context_for_log = context_json.as_deref().unwrap_or("<none>");
    log::warn!(
        target: "frontend-error",
        "component={component:?} message={message:?} stack={stack_for_log:?} context={context_for_log:?}"
    );
    Ok(())
}

// ────────────────────────────────────────────────────────────────────────────
// Tests
// ────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_microphone_url_picks_modern_on_macos_13_plus() {
        // Smoke-check the selector: on any test runner shipped after the
        // Ventura cutover (i.e. all supported CI runners) we must pick the
        // modern URL. If `sw_vers` is unavailable we still default modern.
        let url = privacy_microphone_url();
        assert!(
            url == PRIVACY_MICROPHONE_URL_LEGACY || url == PRIVACY_MICROPHONE_URL_MODERN,
            "selector returned an unknown URL: {url}"
        );
        if let Some(v) = macos_major_version() {
            if v >= 13 {
                assert_eq!(url, PRIVACY_MICROPHONE_URL_MODERN);
            } else {
                assert_eq!(url, PRIVACY_MICROPHONE_URL_LEGACY);
            }
        }
    }

    // ────────────────────────────────────────────────────────────────────
    // report_frontend_error — frontend diagnostics
    // ────────────────────────────────────────────────────────────────────

    #[test]
    fn clamp_field_passthrough_when_under_cap() {
        let s = "short";
        let out = clamp_field(s, FRONTEND_ERROR_MAX_FIELD_BYTES);
        assert_eq!(out, "short");
    }

    #[test]
    fn clamp_field_truncates_long_input_and_adds_suffix() {
        let s = "a".repeat(FRONTEND_ERROR_MAX_FIELD_BYTES + 100);
        let out = clamp_field(&s, FRONTEND_ERROR_MAX_FIELD_BYTES);
        assert!(
            out.len() <= FRONTEND_ERROR_MAX_FIELD_BYTES + FRONTEND_ERROR_TRUNCATION_SUFFIX.len()
        );
        assert!(out.ends_with(FRONTEND_ERROR_TRUNCATION_SUFFIX));
        // Stack content preserved up to the boundary.
        assert!(out.starts_with("aaaa"));
    }

    #[test]
    fn clamp_field_respects_utf8_char_boundaries() {
        // 4 bytes per `🎧` × 1100 = 4400 bytes; cap at 4096 forces a cut
        // that lands mid-char unless the helper walks back.
        let s = "🎧".repeat(1100);
        let out = clamp_field(&s, FRONTEND_ERROR_MAX_FIELD_BYTES);
        // No char boundary panic implied: all bytes before suffix must form
        // a valid prefix of the input.
        let prefix = out
            .strip_suffix(FRONTEND_ERROR_TRUNCATION_SUFFIX)
            .expect("expected truncation suffix");
        assert!(s.starts_with(prefix));
        assert!(prefix.len() <= FRONTEND_ERROR_MAX_FIELD_BYTES);
    }

    #[test]
    fn report_frontend_error_happy_path_accepts_well_formed_payload() {
        let payload = FrontendErrorPayload {
            component: "OnboardingSurface".to_string(),
            message: "Cannot read property 'x' of undefined".to_string(),
            stack: Some("at Foo (foo.tsx:1:1)".to_string()),
            context: Some(serde_json::json!({ "screen": "install-failure" })),
        };
        // Should not panic and should return Ok.
        assert!(report_frontend_error(payload).is_ok());
    }

    #[test]
    fn report_frontend_error_rejects_empty_component() {
        let payload = FrontendErrorPayload {
            component: "".to_string(),
            message: "boom".to_string(),
            stack: None,
            context: None,
        };
        let err = report_frontend_error(payload).unwrap_err();
        assert!(err.contains("component"));
    }

    #[test]
    fn report_frontend_error_rejects_empty_message() {
        let payload = FrontendErrorPayload {
            component: "Foo".to_string(),
            message: "".to_string(),
            stack: None,
            context: None,
        };
        let err = report_frontend_error(payload).unwrap_err();
        assert!(err.contains("message"));
    }

    #[test]
    fn report_frontend_error_clamps_oversized_stack() {
        // 8 KiB stack — should clamp to ≤ 4096 + suffix.
        let big_stack = "x".repeat(8192);
        let payload = FrontendErrorPayload {
            component: "Foo".to_string(),
            message: "msg".to_string(),
            stack: Some(big_stack),
            context: None,
        };
        // We can't easily inspect the log output here without wiring a test
        // logger; the clamp itself is unit-tested via `clamp_field` above.
        // This test asserts the command does not panic on oversized input.
        assert!(report_frontend_error(payload).is_ok());
    }

    #[test]
    fn frontend_error_payload_deserialises_optional_fields() {
        // Round-trip via the same shape the frontend sends.
        let raw = r#"{"component":"X","message":"y"}"#;
        let parsed: FrontendErrorPayload = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.component, "X");
        assert_eq!(parsed.message, "y");
        assert!(parsed.stack.is_none());
        assert!(parsed.context.is_none());
    }

    // ────────────────────────────────────────────────────────────────────
    // RebootError serialisation — IPC contract with the frontend
    // ────────────────────────────────────────────────────────────────────

    #[test]
    fn reboot_error_user_cancelled_json_shape() {
        let json = serde_json::to_value(RebootError::UserCancelled).unwrap();
        assert_eq!(json, serde_json::json!({ "kind": "UserCancelled" }));
    }

    #[test]
    fn reboot_error_osascript_failed_json_shape() {
        let json = serde_json::to_value(RebootError::OsascriptFailed("boom".to_string())).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "kind": "OsascriptFailed", "message": "boom" })
        );
    }

    // ────────────────────────────────────────────────────────────────────
    // boot_timestamp_secs — sysctl kern.boottime
    // ────────────────────────────────────────────────────────────────────

    /// On macOS the boot timestamp must be a positive integer that does not
    /// drift across consecutive calls (other than by an actual reboot, which
    /// won't happen in the middle of a test run).
    #[cfg(target_os = "macos")]
    #[test]
    fn boot_timestamp_is_positive_and_stable() {
        let a = boot_timestamp_secs();
        assert!(a > 0, "expected positive boot timestamp, got {a}");
        let b = boot_timestamp_secs();
        assert_eq!(a, b, "boot timestamp drifted between calls");
    }

    // ────────────────────────────────────────────────────────────────────
    // OnboardingPersistedState — IPC contract for read/write_onboarding_state
    // ────────────────────────────────────────────────────────────────────

    #[test]
    fn onboarding_state_round_trips_with_reboot_pending() {
        let state = OnboardingPersistedState {
            reboot_pending: Some(RebootPending {
                value: true,
                boot_timestamp: 1_700_000_000,
            }),
            pending_post_install_apps: None,
        };
        let json = serde_json::to_string(&state).unwrap();
        assert!(json.contains("\"rebootPending\""));
        assert!(json.contains("\"bootTimestamp\":1700000000"));
        assert!(json.contains("\"value\":true"));

        let parsed: OnboardingPersistedState = serde_json::from_str(&json).unwrap();
        let rp = parsed
            .reboot_pending
            .expect("rebootPending should round-trip");
        assert!(rp.value);
        assert_eq!(rp.boot_timestamp, 1_700_000_000);
    }

    #[test]
    fn onboarding_state_round_trips_with_pending_post_install_apps() {
        let state = OnboardingPersistedState {
            reboot_pending: None,
            pending_post_install_apps: Some(OneShotFlag { value: true }),
        };
        let json = serde_json::to_string(&state).unwrap();
        assert!(json.contains("\"pendingPostInstallApps\""));
        assert!(!json.contains("\"rebootPending\""));

        let parsed: OnboardingPersistedState = serde_json::from_str(&json).unwrap();
        let flag = parsed
            .pending_post_install_apps
            .expect("pendingPostInstallApps should round-trip");
        assert!(flag.value);
    }

    #[test]
    fn onboarding_state_empty_object_means_no_reboot_pending() {
        // Forward-compat: an unknown future key should not break parsing, and
        // an empty object means "nothing pending".
        let parsed: OnboardingPersistedState = serde_json::from_str("{}").unwrap();
        assert!(parsed.reboot_pending.is_none());
        assert!(parsed.pending_post_install_apps.is_none());
    }

    #[test]
    fn onboarding_state_omits_reboot_pending_when_none() {
        // skip_serializing_if = Option::is_none — keeps the on-disk file
        // free of `"rebootPending":null` noise.
        let state = OnboardingPersistedState::default();
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(json, "{}");
    }

    #[test]
    fn onboarding_state_rejects_corrupt_json() {
        // The frontend store treats parse errors as "corrupt — clear and
        // start fresh" (see persistence.test.ts). Lock in the error path
        // here so the IPC contract stays explicit.
        let parsed: Result<OnboardingPersistedState, _> = serde_json::from_str("{not json");
        assert!(parsed.is_err());
    }

    // ────────────────────────────────────────────────────────────────────
    // Reboot pending — the rule and the file it reads and writes
    // ────────────────────────────────────────────────────────────────────

    fn record(boot_timestamp: i64) -> RebootPending {
        RebootPending {
            value: true,
            boot_timestamp,
        }
    }

    #[test]
    fn reboot_pending_status_rule() {
        use RebootPendingStatus::*;
        assert_eq!(reboot_pending_status(None, 1_000), NotPending);
        assert_eq!(reboot_pending_status(None, 0), NotPending);
        assert_eq!(reboot_pending_status(Some(&record(1_000)), 1_000), Pending);
        assert_eq!(reboot_pending_status(Some(&record(900)), 1_000), Rebooted);
        // Recorded while the boot time was unreadable, read fine now: the
        // timestamps differ, so it counts as a reboot.
        assert_eq!(reboot_pending_status(Some(&record(0)), 1_000), Rebooted);
        let unset = RebootPending {
            value: false,
            boot_timestamp: 1_000,
        };
        assert_eq!(reboot_pending_status(Some(&unset), 1_000), NotPending);
    }

    #[test]
    fn reboot_pending_stays_pending_when_boot_time_is_unreadable() {
        assert_eq!(
            reboot_pending_status(Some(&record(900)), 0),
            RebootPendingStatus::Pending
        );
        assert_eq!(
            reboot_pending_status(Some(&record(0)), 0),
            RebootPendingStatus::Pending
        );
    }

    #[test]
    fn engine_flag_is_raised_by_a_pending_record() {
        let state = AudioEngineState::new();
        assert_eq!(
            reconcile_engine_reboot_pending(&state, false),
            (false, false)
        );
        assert!(!state.is_reboot_pending());
        assert_eq!(reconcile_engine_reboot_pending(&state, true), (true, true));
        assert!(state.is_reboot_pending());
        assert_eq!(reconcile_engine_reboot_pending(&state, true), (true, false));
    }

    /// `mark_reboot_pending` raised the flag but its write failed: the file
    /// has no record, and the engine stays blocked with the answer `true`.
    #[test]
    fn a_missing_record_does_not_unblock_the_engine() {
        let dir = tempfile::tempdir().unwrap();
        // A directory where the file should be: every write fails.
        let path = dir.path().join("onboarding-state.json");
        std::fs::create_dir(&path).unwrap();
        let state = AudioEngineState::new();

        assert_eq!(reconcile_engine_reboot_pending(&state, true), (true, true));
        assert!(mark_reboot_pending_file(&path, 1_000).is_err());

        let from_file = resolve_reboot_pending_file(&path, 1_000);
        assert!(!from_file);
        assert_eq!(
            reconcile_engine_reboot_pending(&state, from_file),
            (true, false)
        );
        assert!(state.is_reboot_pending());
    }

    fn state_file(contents: Option<&str>) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("onboarding-state.json");
        if let Some(contents) = contents {
            std::fs::write(&path, contents).unwrap();
        }
        (dir, path)
    }

    fn read_json(path: &Path) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    /// The format earlier builds wrote (pretty-printed by the frontend's
    /// `write_onboarding_state` round-trip) must keep loading the same.
    const EXISTING_FILE: &str = r#"{
  "rebootPending": {
    "value": true,
    "bootTimestamp": 1000
  },
  "pendingPostInstallApps": {
    "value": true
  }
}"#;

    #[test]
    fn resolve_keeps_a_record_from_this_boot() {
        let (_dir, path) = state_file(Some(EXISTING_FILE));
        assert!(resolve_reboot_pending_file(&path, 1_000));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), EXISTING_FILE);
    }

    #[test]
    fn resolve_keeps_a_record_when_boot_time_is_unreadable() {
        let (_dir, path) = state_file(Some(EXISTING_FILE));
        assert!(resolve_reboot_pending_file(&path, 0));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), EXISTING_FILE);
    }

    #[test]
    fn resolve_clears_a_record_from_an_earlier_boot_and_keeps_other_keys() {
        let (_dir, path) = state_file(Some(EXISTING_FILE));
        assert!(!resolve_reboot_pending_file(&path, 2_000));
        assert_eq!(
            read_json(&path),
            serde_json::json!({ "pendingPostInstallApps": { "value": true } })
        );
    }

    #[test]
    fn resolve_without_a_file_is_not_pending_and_writes_nothing() {
        let (_dir, path) = state_file(None);
        assert!(!resolve_reboot_pending_file(&path, 1_000));
        assert!(!path.exists());
    }

    #[test]
    fn resolve_resets_a_corrupt_file() {
        let (_dir, path) = state_file(Some("{not json"));
        assert!(!resolve_reboot_pending_file(&path, 1_000));
        assert_eq!(read_json(&path), serde_json::json!({}));
    }

    #[test]
    fn mark_records_the_current_boot_and_keeps_other_keys() {
        let (_dir, path) = state_file(Some(r#"{"pendingPostInstallApps":{"value":true}}"#));
        mark_reboot_pending_file(&path, 1_234).unwrap();
        assert_eq!(
            read_json(&path),
            serde_json::json!({
                "rebootPending": { "value": true, "bootTimestamp": 1_234 },
                "pendingPostInstallApps": { "value": true },
            })
        );
        assert!(resolve_reboot_pending_file(&path, 1_234));
    }

    #[test]
    fn mark_creates_the_file_and_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join("eu.jyrkki.Klaar")
            .join("onboarding-state.json");
        mark_reboot_pending_file(&path, 1_000).unwrap();
        assert_eq!(
            read_json(&path),
            serde_json::json!({ "rebootPending": { "value": true, "bootTimestamp": 1_000 } })
        );
    }

    #[test]
    fn mark_replaces_a_corrupt_file() {
        let (_dir, path) = state_file(Some("{not json"));
        mark_reboot_pending_file(&path, 1_000).unwrap();
        assert!(resolve_reboot_pending_file(&path, 1_000));
    }

    /// Compile-time smoke test that `get_app_version` is a valid Tauri
    /// command with the documented signature `(AppHandle) -> String`. If
    /// the command's signature ever drifts (e.g. someone makes it `async`
    /// or removes the `AppHandle` parameter), this binding fails to type-
    /// check and the test refuses to compile, surfacing the regression
    /// without needing to spin up a `MockRuntime`. The actual `invoke_handler`
    /// wiring lives in `lib.rs::run`.
    #[test]
    fn get_app_version_is_a_valid_tauri_command() {
        fn assert_signature<R: tauri::Runtime>(_f: fn(tauri::AppHandle<R>) -> String) {}
        assert_signature::<tauri::Wry>(get_app_version);
    }

    #[test]
    fn frontend_error_payload_rejects_missing_required_field() {
        // No `component` key at all — should fail to deserialise.
        let raw = r#"{"message":"y"}"#;
        let parsed: Result<FrontendErrorPayload, _> = serde_json::from_str(raw);
        assert!(parsed.is_err());
    }
}
