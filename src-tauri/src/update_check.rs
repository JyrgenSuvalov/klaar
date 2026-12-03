//! Rust-owned GitHub release update check.
//!
//! Owns the whole pipeline: HTTP fetch, JSON parse, semver compare, on-disk cache, state machine, and an `update_status`
//! event consumed by the in-window banner and the tray menu rebuild.
//!
//! ## Triggers
//!
//! - **T1 (launch)**: fires after a 30s grace period.
//! - **T3 (system wake)**: `NSWorkspaceDidWakeNotification` observer on
//!   `[NSWorkspace sharedWorkspace].notificationCenter`. The check runs
//!   [`WAKE_DELAY`] after the most recent wake so Wi-Fi has time to
//!   associate; a burst of wakes collapses into one check.
//! - **Periodic**: every [`PERIODIC_INTERVAL`] while the app runs, so a Mac
//!   that never sleeps still notices new releases.
//! - **T5 (manual)**: tray menu "Check for Updates…" → IPC
//!   [`check_for_app_update`] with `force = true`.
//!
//! T1, T3 and the periodic trigger share one scheduler task
//! ([`run_background_triggers`]) and honour the 24h freshness cache; T5
//! always bypasses it. Only a successful fetch refreshes the cache, so a
//! failed background check is retried by the next trigger instead of being
//! served as "up to date" for a day.
//!
//! At most one check runs at a time: a background trigger that finds a check
//! in flight is dropped (that check will publish a result), while a manual
//! check waits for it and then runs its own fetch.
//!
//! ## Kill-switch contract
//!
//! [`ENABLED`] is a single compile-time boolean that gates *all* behaviour:
//! trigger registration, IPC commands, tray rendering, banner subscription.
//! Turn it off if the release endpoint stops being reachable without
//! authentication (e.g. the repo goes private): `/releases/latest` would then
//! return 404 and every check would end in `Error { kind: Parse }`. Flip it
//! together with its frontend mirror, `UPDATE_CHECK_ENABLED` in
//! `src/lib/updateCheck.ts`.
//!
//! ## State machine
//!
//! ```text
//!   Idle ──► Checking { manual } ──► UpToDate    (cache hit OR fresh, no newer)
//!                                ├─► Available   (newer stable tag)
//!                                └─► Error       (network, parse, or rate-limited)
//!
//!   For manual checks, UpToDate / Error auto-revert to Idle (or the prior
//!   Available, if cached) after ~5 s so transient tray feedback unwinds.
//!   A failed background check keeps showing a cached newer release as
//!   Available rather than hiding it behind a silent Error.
//! ```

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tauri::path::BaseDirectory;
use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tokio::sync::{mpsc, Mutex, MutexGuard, RwLock};

// ────────────────────────────────────────────────────────────────────────────
// Kill-switch
// ────────────────────────────────────────────────────────────────────────────

/// Compile-time kill-switch for the entire update-check pipeline. See the
/// module docs for when to turn it off.
pub const ENABLED: bool = true;

/// Endpoint queried for the latest stable release.
const RELEASE_URL: &str = "https://api.github.com/repos/JyrgenSuvalov/klaar/releases/latest";

/// Connect + read timeout for the network call. Aborts a stuck check rather
/// than waiting indefinitely; background-check failures are silent anyway.
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// Freshness window for the on-disk cache. Background triggers (T1, T3,
/// periodic) skip the network call when `last_checked_at < 24h` ago; T5
/// always bypasses.
const CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Grace period at app launch before T1 fires the first background check —
/// gives the audio engine startup path room to settle.
const LAUNCH_GRACE: Duration = Duration::from_secs(30);

/// Delay between a system wake and the check it triggers. Right after wake
/// Wi-Fi is usually still associating, so an immediate fetch fails.
const WAKE_DELAY: Duration = Duration::from_secs(10);

/// Interval of the periodic background trigger. Shorter than [`CACHE_TTL`]
/// so a tick that lands on a fresh cache doesn't push the next real check
/// towards two days; the gate still keeps network calls to about one a
/// day. Measured on the monotonic clock, which does not advance while the
/// Mac sleeps — wakes have their own trigger.
const PERIODIC_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// First retry delay after a failed background fetch. Doubles on each
/// further failure, capped at [`PERIODIC_INTERVAL`], so a flaky network
/// right after wake doesn't leave the check waiting for the next wake.
const RETRY_INITIAL: Duration = Duration::from_secs(2 * 60);

/// How long manual `UpToDate` / `Error` feedback stays in the tray before
/// auto-reverting (to `Idle` or the prior `Available`).
const MANUAL_REVERT_AFTER: Duration = Duration::from_secs(5);

/// Tauri event channel name for state broadcasts.
pub const UPDATE_STATUS_EVENT: &str = "update_status";

/// Tauri event channel name for manual-trigger terminal results. Fired
/// alongside `update_status` whenever a check launched with `manual: true`
/// resolves to `UpToDate`, `Available`, or `Error`. Background-trigger
/// terminals (T1 / T3) do NOT emit this event. The frontend uses this as a
/// "render the result dialog now" trigger; `update_status` continues to be
/// the canonical state stream.
pub const UPDATE_MANUAL_RESULT_EVENT: &str = "update_manual_result";

/// User-Agent for the GitHub API call. GitHub requires a non-empty UA;
/// using the bundle identifier makes traffic identifiable in their logs.
const USER_AGENT: &str = "klaar-app-update-check (eu.jyrkki.Klaar)";

// ────────────────────────────────────────────────────────────────────────────
// State machine
// ────────────────────────────────────────────────────────────────────────────

/// Update-check state as the frontend sees it. The `kind` discriminator is
/// `snake_case` so JS callers can `switch` on string literals.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UpdateStatus {
    Idle,
    Checking {
        manual: bool,
    },
    UpToDate {
        checked_at: String,
    },
    Available {
        tag: String,
        url: String,
        checked_at: String,
    },
    /// Inner field is named `error` on the wire (not `kind`) to avoid
    /// colliding with the outer `#[serde(tag = "kind")]` discriminator.
    Error {
        error: ErrorKind,
        checked_at: String,
    },
}

/// Why an update check failed. Kept narrow so the frontend and the tray can
/// decide what to show: a rate limit is silent in the banner, but the tray
/// reports it during a manual check.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// Connection refused, DNS failure, TLS error, timeout.
    Network,
    /// HTTP 403 / 429.
    RateLimited,
    /// Response body did not deserialise, OR the tag did not parse as
    /// `vMAJOR.MINOR.PATCH`.
    Parse,
}

// ────────────────────────────────────────────────────────────────────────────
// On-disk cache schema
// ────────────────────────────────────────────────────────────────────────────

/// Tolerant on-disk schema. `#[serde(default)]` on every field lets a legacy
/// `update-check.json` written by the old TypeScript pipeline (which had
/// `dismissedTags` and `lastCheckedAt` as Unix-ms) deserialise without panic
/// — unknown fields are simply ignored, missing ones get defaults.
///
/// **Note**: the legacy schema stored `lastCheckedAt` as Unix milliseconds
/// (number). The new schema uses RFC3339 string. They are NOT compatible —
/// a legacy file's number-shaped `lastCheckedAt` will fail this struct's
/// `String` field. We choose to silently fall back to the default (epoch),
/// which forces a fresh fetch on the next trigger. That's the safer side of
/// the trade vs. parsing both shapes and risking a freshness false-positive.
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct UpdateCacheV2 {
    /// RFC3339 UTC timestamp of the last successful fetch. Failed fetches
    /// never touch the cache, so this always describes data that was really
    /// observed. Empty string when never written.
    #[serde(default)]
    pub last_checked_at: String,
    /// Most recent stable tag observed, if any.
    #[serde(default)]
    pub latest_tag: Option<String>,
    /// Most recent release HTML URL, if any.
    #[serde(default)]
    pub latest_url: Option<String>,
}

fn cache_path<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    app.path()
        .resolve("update-check.json", BaseDirectory::AppData)
        .map_err(|e| format!("resolve app data dir failed: {e}"))
}

fn read_cache<R: Runtime>(app: &AppHandle<R>) -> UpdateCacheV2 {
    let Ok(path) = cache_path(app) else {
        return UpdateCacheV2::default();
    };
    if !path.exists() {
        return UpdateCacheV2::default();
    }
    match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<UpdateCacheV2>(&bytes) {
            Ok(cache) => cache,
            Err(e) => {
                // Likely a legacy schema (number-shaped `lastCheckedAt` or
                // present-but-unrelated keys). Tolerate by falling through
                // to defaults — a fresh fetch will overwrite shortly.
                log::debug!("update_check: cache parse failed ({e}); using defaults");
                UpdateCacheV2::default()
            }
        },
        Err(e) => {
            log::warn!("update_check: cache read failed: {e}");
            UpdateCacheV2::default()
        }
    }
}

fn write_cache<R: Runtime>(app: &AppHandle<R>, cache: &UpdateCacheV2) {
    let Ok(path) = cache_path(app) else {
        return;
    };
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            log::warn!("update_check: mkdir cache dir failed: {e}");
            return;
        }
    }
    match serde_json::to_vec_pretty(cache) {
        Ok(bytes) => {
            if let Err(e) = std::fs::write(&path, bytes) {
                log::warn!("update_check: write cache failed: {e}");
            }
        }
        Err(e) => log::warn!("update_check: serialise cache failed: {e}"),
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Pure helpers (semver, freshness)
// ────────────────────────────────────────────────────────────────────────────

/// True iff `candidate` (with optional leading `v`) is a strictly newer
/// semver than `current`. Returns `Err(ErrorKind::Parse)` if either side
/// fails to parse.
pub fn is_newer_than(candidate: &str, current: &str) -> Result<bool, ErrorKind> {
    let strip = |s: &str| s.strip_prefix('v').unwrap_or(s).to_string();
    let cand = semver::Version::parse(&strip(candidate)).map_err(|_| ErrorKind::Parse)?;
    let curr = semver::Version::parse(&strip(current)).map_err(|_| ErrorKind::Parse)?;
    Ok(cand > curr)
}

/// True iff the cache's `last_checked_at` is within [`CACHE_TTL`] of `now`.
/// A timestamp in the future (clock moved backwards) counts as stale.
fn cache_is_fresh(cache: &UpdateCacheV2, now: DateTime<Utc>) -> bool {
    if cache.last_checked_at.is_empty() {
        return false;
    }
    let Ok(checked) = DateTime::parse_from_rfc3339(&cache.last_checked_at) else {
        return false;
    };
    let elapsed = now.signed_duration_since(checked.with_timezone(&Utc));
    let elapsed_secs = elapsed.num_seconds();
    elapsed_secs >= 0 && (elapsed_secs as u64) < CACHE_TTL.as_secs()
}

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

// ────────────────────────────────────────────────────────────────────────────
// HTTP
// ────────────────────────────────────────────────────────────────────────────

/// Subset of the GitHub release JSON we care about.
#[derive(Clone, Debug, Deserialize)]
pub struct GitHubRelease {
    pub tag_name: Option<String>,
    pub html_url: Option<String>,
    pub prerelease: Option<bool>,
    pub draft: Option<bool>,
}

/// Fetch the latest release JSON. Categorises errors per [`ErrorKind`].
pub async fn fetch_latest_release(
    client: &reqwest::Client,
    url: &str,
) -> Result<GitHubRelease, ErrorKind> {
    let resp = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", USER_AGENT)
        .send()
        .await
        .map_err(|e| {
            log::debug!("update_check: HTTP send failed: {e}");
            ErrorKind::Network
        })?;

    let status = resp.status();
    if status.as_u16() == 403 || status.as_u16() == 429 {
        return Err(ErrorKind::RateLimited);
    }
    if !status.is_success() {
        log::debug!("update_check: HTTP non-success: {status}");
        return Err(ErrorKind::Network);
    }
    resp.json::<GitHubRelease>().await.map_err(|e| {
        log::debug!("update_check: JSON parse failed: {e}");
        ErrorKind::Parse
    })
}

// ────────────────────────────────────────────────────────────────────────────
// Pure decision logic
// ────────────────────────────────────────────────────────────────────────────

/// True iff the transition `prev -> next` should toggle the tray's transient
/// manual-terminal feedback (`Up to date` / `Couldn't reach GitHub`). Pure;
/// covers `UpToDate` and `Error` only — `Available` has its own contextual
/// tray sub-item, so the transient slot stays available.
fn tray_manual_terminal_transition(prev: &UpdateStatus, next: &UpdateStatus) -> bool {
    matches!(prev, UpdateStatus::Checking { manual: true })
        && matches!(
            next,
            UpdateStatus::UpToDate { .. } | UpdateStatus::Error { .. }
        )
}

/// True iff the transition `prev -> next` should fire the
/// [`UPDATE_MANUAL_RESULT_EVENT`]. Pure; covers all three terminal variants
/// (`UpToDate`, `Available`, `Error`) when the previous state is the manual
/// `Checking { manual: true }` flavour. Background-trigger checks
/// (`Checking { manual: false }`) NEVER fire this event.
fn manual_result_event_transition(prev: &UpdateStatus, next: &UpdateStatus) -> bool {
    matches!(prev, UpdateStatus::Checking { manual: true })
        && matches!(
            next,
            UpdateStatus::UpToDate { .. }
                | UpdateStatus::Available { .. }
                | UpdateStatus::Error { .. }
        )
}

/// The cached release, if it is newer than the running version.
fn cached_newer_release(cache: &UpdateCacheV2, current_version: &str) -> Option<UpdateStatus> {
    let (tag, url) = (cache.latest_tag.as_ref()?, cache.latest_url.as_ref()?);
    is_newer_than(tag, current_version)
        .unwrap_or(false)
        .then(|| UpdateStatus::Available {
            tag: tag.clone(),
            url: url.clone(),
            checked_at: cache.last_checked_at.clone(),
        })
}

/// Terminal state derived from the cache alone (freshness hit, or a
/// response without a stable release): `Available` if the cached tag is
/// newer than the running version, otherwise `UpToDate`.
fn status_from_cache(cache: &UpdateCacheV2, current_version: &str) -> UpdateStatus {
    cached_newer_release(cache, current_version).unwrap_or_else(|| UpdateStatus::UpToDate {
        checked_at: cache.last_checked_at.clone(),
    })
}

/// Where transient manual feedback (`UpToDate` / `Error`) settles once it
/// has been shown: the cached newer release if there is one, else `Idle`.
fn resting_state(cache: &UpdateCacheV2, current_version: &str) -> UpdateStatus {
    cached_newer_release(cache, current_version).unwrap_or(UpdateStatus::Idle)
}

/// What a `check()` call should do before touching the network.
#[derive(Debug, PartialEq)]
enum CheckPlan {
    /// Go to the network.
    Fetch,
    /// Background trigger within the freshness window: publish this
    /// cache-derived state without a `Checking` flicker.
    Serve(UpdateStatus),
    /// Background trigger within the freshness window while a manual
    /// result is still on screen: leave it, its auto-revert settles on the
    /// same cached data.
    Skip,
}

fn plan_check(
    cache: &UpdateCacheV2,
    force: bool,
    manual_feedback_showing: bool,
    current_version: &str,
    now: DateTime<Utc>,
) -> CheckPlan {
    if force || !cache_is_fresh(cache, now) {
        CheckPlan::Fetch
    } else if manual_feedback_showing {
        CheckPlan::Skip
    } else {
        CheckPlan::Serve(status_from_cache(cache, current_version))
    }
}

/// Result of a network attempt: the state to publish, and the cache to
/// persist (`None` = leave the on-disk cache untouched).
#[derive(Debug, PartialEq)]
struct FetchOutcome {
    status: UpdateStatus,
    cache: Option<UpdateCacheV2>,
}

/// Turn a fetch result into the next state and cache. Only a response that
/// yields a usable answer refreshes the cache; any failure leaves it alone
/// so the next background trigger retries instead of serving stale data as
/// fresh. A background failure keeps a cached newer release visible.
fn resolve_fetch(
    result: Result<GitHubRelease, ErrorKind>,
    cache: &UpdateCacheV2,
    current_version: &str,
    now: &str,
    manual: bool,
) -> FetchOutcome {
    let failure = |error: ErrorKind| {
        let status = match cached_newer_release(cache, current_version) {
            Some(available) if !manual => available,
            _ => UpdateStatus::Error {
                error,
                checked_at: now.to_string(),
            },
        };
        FetchOutcome {
            status,
            cache: None,
        }
    };

    let release = match result {
        Ok(release) => release,
        Err(kind) => return failure(kind),
    };
    let mut new_cache = UpdateCacheV2 {
        last_checked_at: now.to_string(),
        ..cache.clone()
    };

    let is_stable = !release.prerelease.unwrap_or(false) && !release.draft.unwrap_or(false);
    let Some(tag) = release.tag_name.filter(|_| is_stable) else {
        // Stable-only filter: refresh the timestamp, keep the cached tag.
        return FetchOutcome {
            status: status_from_cache(&new_cache, current_version),
            cache: Some(new_cache),
        };
    };
    let newer = match is_newer_than(&tag, current_version) {
        Ok(newer) => newer,
        Err(kind) => return failure(kind),
    };
    let url = release
        .html_url
        .unwrap_or_else(|| default_release_url(&tag));
    new_cache.latest_tag = Some(tag.clone());
    new_cache.latest_url = Some(url.clone());
    let status = if newer {
        UpdateStatus::Available {
            tag,
            url,
            checked_at: now.to_string(),
        }
    } else {
        UpdateStatus::UpToDate {
            checked_at: now.to_string(),
        }
    };
    FetchOutcome {
        status,
        cache: Some(new_cache),
    }
}

/// True iff a check's terminal state is transient manual feedback that
/// should auto-revert. `Available` is sticky.
fn needs_manual_revert(manual: bool, status: &UpdateStatus) -> bool {
    manual
        && matches!(
            status,
            UpdateStatus::UpToDate { .. } | UpdateStatus::Error { .. }
        )
}

// ────────────────────────────────────────────────────────────────────────────
// Background trigger scheduler
// ────────────────────────────────────────────────────────────────────────────

/// What a check run tells the background scheduler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    /// Nothing left to retry: fresh data was fetched or served from cache,
    /// or another check already had it in hand.
    Settled,
    /// A network fetch was attempted and failed.
    FetchFailed,
}

#[derive(Clone, Copy, Debug)]
struct TriggerTiming {
    launch_grace: Duration,
    wake_delay: Duration,
    periodic: Duration,
    retry_initial: Duration,
}

const TRIGGER_TIMING: TriggerTiming = TriggerTiming {
    launch_grace: LAUNCH_GRACE,
    wake_delay: WAKE_DELAY,
    periodic: PERIODIC_INTERVAL,
    retry_initial: RETRY_INITIAL,
};

/// Delay before retrying a failed background fetch, given the delay used
/// after the previous consecutive failure (if any): starts at
/// `retry_initial` and doubles, never exceeding `periodic`.
fn next_retry_delay(previous: Option<Duration>, timing: &TriggerTiming) -> Duration {
    previous
        .map_or(timing.retry_initial, |d| d.saturating_mul(2))
        .min(timing.periodic)
}

/// Deadline bookkeeping for [`run_background_triggers`]: how long until the
/// next check, given what just happened.
struct Schedule {
    timing: TriggerTiming,
    /// Delay armed after the last consecutive failed fetch, if any.
    retry: Option<Duration>,
}

impl Schedule {
    fn new(timing: TriggerTiming) -> Self {
        Self {
            timing,
            retry: None,
        }
    }

    /// After a check: the periodic interval, or after a failed fetch the
    /// next backoff step (see [`next_retry_delay`]).
    fn after_check(&mut self, outcome: CheckOutcome) -> Duration {
        match outcome {
            CheckOutcome::Settled => {
                self.retry = None;
                self.timing.periodic
            }
            CheckOutcome::FetchFailed => {
                let delay = next_retry_delay(self.retry, &self.timing);
                self.retry = Some(delay);
                delay
            }
        }
    }

    /// After a wake: the wake delay. Also resets the backoff — the network
    /// the earlier fetches failed on is not necessarily the one we woke on.
    fn after_wake(&mut self) -> Duration {
        self.retry = None;
        self.timing.wake_delay
    }
}

/// Single owner of the background triggers (launch, wake, periodic). Exactly
/// one deadline is armed at a time: it starts at the launch grace, every
/// wake re-arms it [`TriggerTiming::wake_delay`] out (so a burst of wakes
/// yields one check, after the last), and every check re-arms it a periodic
/// interval out — or, after a failed fetch, a backoff delay out (see
/// [`Schedule`]). Runs for the life of the app; a closed wake channel only
/// stops wake triggers.
async fn run_background_triggers<F, Fut>(
    timing: TriggerTiming,
    mut wakes: mpsc::UnboundedReceiver<()>,
    mut run_check: F,
) where
    F: FnMut() -> Fut,
    Fut: Future<Output = CheckOutcome>,
{
    use tokio::time::{sleep_until, Instant};

    let mut schedule = Schedule::new(timing);
    let mut deadline = Instant::now() + timing.launch_grace;
    let mut wakes_open = true;
    loop {
        tokio::select! {
            () = sleep_until(deadline) => {
                let outcome = run_check().await;
                deadline = Instant::now() + schedule.after_check(outcome);
            }
            wake = wakes.recv(), if wakes_open => match wake {
                Some(()) => deadline = Instant::now() + schedule.after_wake(),
                None => wakes_open = false,
            },
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Handle (Tauri-managed state)
// ────────────────────────────────────────────────────────────────────────────

/// Tauri-managed update-check handle. Holds the current state and a single
/// reusable HTTP client. Cloning is cheap (Arc).
pub struct UpdateCheckHandle {
    inner: Arc<HandleInner>,
}

struct HandleInner {
    state: RwLock<UpdateStatus>,
    client: reqwest::Client,
    /// Incremented on every committed transition, only while `state` is
    /// write-locked. The auto-revert task carries the token of the state it
    /// wants to revert and commits only if nothing has happened since.
    state_token: AtomicU64,
    /// True iff the most recent terminal state (`UpToDate` or `Error`) was
    /// produced by a manual check. The tray reads this to decide whether to
    /// surface the "Up to date" / "Couldn't reach GitHub" disabled feedback
    /// items. Cleared when the state moves to anything else (auto-revert
    /// or a new background check).
    last_manual_terminal: AtomicBool,
    /// Held for the whole of a check so overlapping triggers can't
    /// interleave their `Checking` / terminal transitions.
    check_lock: Mutex<()>,
    /// URL queried by the network path. Defaults to the GitHub release feed
    /// in production; tests inject a mockito URL.
    url: String,
}

/// Bookkeeping produced by [`HandleInner::commit`].
#[derive(Debug, PartialEq)]
struct Committed {
    token: u64,
    manual_result_event: bool,
}

impl HandleInner {
    /// Apply `next` to the write-locked `state`, updating the token and the
    /// manual-terminal flag in the same critical section. With
    /// `expect_token`, the transition only happens if no other transition
    /// has been committed since that token was issued.
    fn commit(
        &self,
        state: &mut UpdateStatus,
        next: UpdateStatus,
        expect_token: Option<u64>,
    ) -> Option<Committed> {
        if expect_token.is_some_and(|t| t != self.state_token.load(Ordering::Acquire)) {
            return None;
        }
        // Two related-but-distinct manual-terminal flags:
        //
        //   - tray manual terminal: drives the tray's transient
        //     "Up to date" / "Couldn't reach GitHub" disabled feedback. Only
        //     covers `UpToDate` / `Error`; `Available` is intentionally
        //     excluded (the tray's contextual "Update available: vX.Y.Z →"
        //     sub-item already surfaces it).
        //
        //   - manual result event: drives the frontend's `<UpdateResultDialog>`.
        //     Covers all three terminals (`UpToDate` / `Available` / `Error`)
        //     when transitioning out of `Checking { manual: true }`. Background
        //     terminals (T1 / T3 / periodic) are silent — only the banner +
        //     tray sub-item surface them.
        let tray_manual_terminal = tray_manual_terminal_transition(state, &next);
        let manual_result_event = manual_result_event_transition(state, &next);
        *state = next;
        self.last_manual_terminal
            .store(tray_manual_terminal, Ordering::Release);
        let token = self.state_token.fetch_add(1, Ordering::AcqRel) + 1;
        Some(Committed {
            token,
            manual_result_event,
        })
    }

    /// Commit `next` (see [`Self::commit`]), broadcast it and ask the tray to
    /// rebuild. Broadcasting happens under the state lock so listeners see
    /// transitions in the order they were committed. Returns the new token,
    /// or `None` if `expect_token` was stale and nothing changed.
    async fn set_status<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        next: UpdateStatus,
        expect_token: Option<u64>,
    ) -> Option<u64> {
        let mut guard = self.state.write().await;
        let committed = self.commit(&mut guard, next.clone(), expect_token)?;
        let _ = app.emit(UPDATE_STATUS_EVENT, &next);
        if committed.manual_result_event {
            let _ = app.emit(UPDATE_MANUAL_RESULT_EVENT, &next);
        }
        let app_clone = app.clone();
        let _ = app.run_on_main_thread(move || {
            crate::tray::rebuild_for_update_status(&app_clone, &next);
        });
        Some(committed.token)
    }

    /// Claim the single check slot. A manual check waits for an in-flight
    /// check to finish so its own result is never swallowed; a background
    /// trigger gives up (`None`) because the in-flight check already answers
    /// it.
    async fn acquire_check_slot(&self, manual: bool) -> Option<MutexGuard<'_, ()>> {
        if manual {
            Some(self.check_lock.lock().await)
        } else {
            self.check_lock.try_lock().ok()
        }
    }
}

impl UpdateCheckHandle {
    fn build(url: String) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(HTTP_TIMEOUT)
            .timeout(HTTP_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            inner: Arc::new(HandleInner {
                state: RwLock::new(UpdateStatus::Idle),
                client,
                state_token: AtomicU64::new(0),
                last_manual_terminal: AtomicBool::new(false),
                check_lock: Mutex::new(()),
                url,
            }),
        }
    }

    pub fn new() -> Self {
        Self::build(RELEASE_URL.to_string())
    }

    pub async fn snapshot(&self) -> UpdateStatus {
        self.inner.state.read().await.clone()
    }

    /// True iff the *current* terminal state was reached via a manual check
    /// (i.e., `Checking { manual: true }` immediately preceded it). Used by
    /// the tray to surface transient "Up to date" / "Couldn't reach GitHub"
    /// feedback items. Cleared by any subsequent state change.
    pub fn last_manual_terminal(&self) -> bool {
        self.inner.last_manual_terminal.load(Ordering::Acquire)
    }

    /// Run an update check. `force = true` bypasses the freshness cache and
    /// flags the in-flight `Checking` variant as manual (which the tray
    /// uses to decide whether to surface transient feedback). The outcome
    /// drives the background scheduler's retry; manual callers ignore it.
    pub async fn check<R: Runtime>(&self, app: &AppHandle<R>, force: bool) -> CheckOutcome {
        if !ENABLED {
            return CheckOutcome::Settled;
        }
        let Some(_slot) = self.inner.acquire_check_slot(force).await else {
            log::debug!("update_check: background trigger dropped, a check is in flight");
            return CheckOutcome::Settled;
        };

        let cache = read_cache(app);
        let current_version = app.package_info().version.to_string();

        match plan_check(
            &cache,
            force,
            self.last_manual_terminal(),
            &current_version,
            Utc::now(),
        ) {
            CheckPlan::Fetch => {}
            CheckPlan::Skip => return CheckOutcome::Settled,
            CheckPlan::Serve(status) => {
                self.inner.set_status(app, status, None).await;
                return CheckOutcome::Settled;
            }
        }

        self.inner
            .set_status(app, UpdateStatus::Checking { manual: force }, None)
            .await;
        let result = fetch_latest_release(&self.inner.client, &self.inner.url).await;
        let outcome = resolve_fetch(result, &cache, &current_version, &now_rfc3339(), force);
        let check_outcome = match &outcome.cache {
            Some(new_cache) => {
                write_cache(app, new_cache);
                CheckOutcome::Settled
            }
            None => CheckOutcome::FetchFailed,
        };
        let revert = needs_manual_revert(force, &outcome.status);
        let token = self.inner.set_status(app, outcome.status, None).await;
        if let (true, Some(token)) = (revert, token) {
            self.spawn_manual_revert(app.clone(), token);
        }
        check_outcome
    }

    /// After [`MANUAL_REVERT_AFTER`], move the manual terminal committed as
    /// `token` to its [`resting_state`]. No-op if any other transition has
    /// been committed in the meantime.
    fn spawn_manual_revert<R: Runtime>(&self, app: AppHandle<R>, token: u64) {
        let inner = self.inner.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(MANUAL_REVERT_AFTER).await;
            let current_version = app.package_info().version.to_string();
            let target = resting_state(&read_cache(&app), &current_version);
            inner.set_status(&app, target, Some(token)).await;
        });
    }
}

impl Default for UpdateCheckHandle {
    fn default() -> Self {
        Self::new()
    }
}

fn default_release_url(tag: &str) -> String {
    format!(
        "https://github.com/JyrgenSuvalov/klaar/releases/tag/{}",
        urlencoding_minimal(tag)
    )
}

/// Tiny URL-encoder used as a fallback when GitHub's response omits
/// `html_url`. Avoids pulling a full `url` crate just for this. Encodes
/// only characters that legitimately need it for the tag-segment context;
/// callers pass tag names like `v1.4.0` which are ASCII-safe anyway.
fn urlencoding_minimal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => out.push(ch),
            _ => {
                let mut buf = [0u8; 4];
                let bytes = ch.encode_utf8(&mut buf).as_bytes();
                for b in bytes {
                    out.push_str(&format!("%{:02X}", b));
                }
            }
        }
    }
    out
}

// ────────────────────────────────────────────────────────────────────────────
// Tauri IPC commands
// ────────────────────────────────────────────────────────────────────────────

/// Manual / IPC-driven check. Frontend short-circuits on `UPDATE_CHECK_ENABLED`
/// for defence-in-depth, but the Rust side is the authoritative gate.
#[tauri::command]
pub async fn check_for_app_update(
    app: AppHandle,
    handle: State<'_, UpdateCheckHandle>,
    force: bool,
) -> Result<(), String> {
    if !ENABLED {
        return Err("update-check disabled".to_string());
    }
    handle.check(&app, force).await;
    Ok(())
}

/// Synchronous snapshot of the current state. Frontend calls this once on
/// mount to seed initial state before the event subscription kicks in.
#[tauri::command]
pub async fn get_update_status(
    handle: State<'_, UpdateCheckHandle>,
) -> Result<UpdateStatus, String> {
    Ok(handle.snapshot().await)
}

// ────────────────────────────────────────────────────────────────────────────
// Registration (launch grace + NSWorkspace observer + managed handle)
// ────────────────────────────────────────────────────────────────────────────

/// One-time setup, called from `tauri::Builder::setup`.
///
/// When [`ENABLED`] is `false`, we still register the handle (so IPC commands
/// can return the canonical error rather than panicking on missing state)
/// but skip trigger registration entirely — no tokio task, no NSWorkspace
/// observer, no network calls.
pub fn register<R: Runtime>(app: &AppHandle<R>) {
    let handle = UpdateCheckHandle::new();
    app.manage(handle);

    if !ENABLED {
        log::info!("update_check: ENABLED=false — triggers not registered");
        return;
    }

    // T1 (launch), T3 (wake) and the periodic trigger all run through one
    // scheduler task; the wake observer only feeds it notifications.
    let (wake_tx, wake_rx) = mpsc::unbounded_channel();
    {
        let app = app.clone();
        tauri::async_runtime::spawn(run_background_triggers(
            TRIGGER_TIMING,
            wake_rx,
            move || {
                let app = app.clone();
                async move {
                    let handle = app.state::<UpdateCheckHandle>();
                    handle.check(&app, false).await
                }
            },
        ));
    }

    // T3: NSWorkspace wake observer (macOS only).
    #[cfg(target_os = "macos")]
    {
        match wake::register_wake_observer(wake_tx) {
            Ok(observer) => {
                app.manage(observer);
            }
            Err(e) => {
                log::warn!("update_check: NSWorkspace observer registration failed: {e}");
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    drop(wake_tx);
}

// ────────────────────────────────────────────────────────────────────────────
// macOS NSWorkspace wake observer
// ────────────────────────────────────────────────────────────────────────────

#[cfg(target_os = "macos")]
mod wake {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{define_class, msg_send, AllocAnyThread};
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSNotification, NSNotificationCenter, NSObject, NSObjectProtocol};
    use std::sync::Mutex;
    use tokio::sync::mpsc::UnboundedSender;

    /// Boxed handler invoked from the wake selector. We type-erase over the
    /// Tauri runtime so the Objective-C class doesn't need to be generic
    /// (which it can't be).
    type WakeHandler = Box<dyn Fn() + Send + Sync + 'static>;

    /// Single global handler slot. AppKit dispatches the wake notification
    /// on the main thread; the selector reads this slot and fires the
    /// closure (which only hands the wake to the scheduler task).
    static HANDLER: Mutex<Option<WakeHandler>> = Mutex::new(None);

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "KlaarWakeObserver"]
        pub struct WakeObserver;

        impl WakeObserver {
            #[unsafe(method(handleWake:))]
            fn handle_wake(&self, _note: &NSNotification) {
                if let Ok(guard) = HANDLER.lock() {
                    if let Some(h) = guard.as_ref() {
                        h();
                    }
                }
            }
        }

        unsafe impl NSObjectProtocol for WakeObserver {}
    );

    impl WakeObserver {
        fn create() -> Retained<Self> {
            let this = Self::alloc();
            unsafe { msg_send![this, init] }
        }
    }

    /// Holds the observer + notification center so AppKit doesn't dealloc
    /// them while we still want to receive wake events. Dropped when the
    /// app exits, which clears the global handler slot.
    pub struct WakeObserverHandle {
        _observer: Retained<WakeObserver>,
        _center: Retained<NSNotificationCenter>,
    }

    pub fn register_wake_observer(
        wakes: UnboundedSender<()>,
    ) -> Result<WakeObserverHandle, String> {
        let workspace = NSWorkspace::sharedWorkspace();
        let center = workspace.notificationCenter();
        let observer = WakeObserver::create();

        // The notification name constant is exposed as a static NSString.
        // Cast our observer to the generic `AnyObject` reference the
        // notification-center API expects. `Retained<T>` derefs to `T`, and
        // every objc2 class trivially up-casts to `AnyObject`.
        let observer_obj: &AnyObject = &*observer as &AnyObject;

        unsafe {
            center.addObserver_selector_name_object(
                observer_obj,
                objc2::sel!(handleWake:),
                Some(objc2_app_kit::NSWorkspaceDidWakeNotification),
                None,
            );
        }

        // Install the wake handler. It only notifies the scheduler, which
        // delays and coalesces the actual check off the AppKit thread.
        let handler: WakeHandler = Box::new(move || {
            let _ = wakes.send(());
        });
        if let Ok(mut slot) = HANDLER.lock() {
            *slot = Some(handler);
        }

        Ok(WakeObserverHandle {
            _observer: observer,
            _center: center,
        })
    }

    impl Drop for WakeObserverHandle {
        fn drop(&mut self) {
            if let Ok(mut slot) = HANDLER.lock() {
                *slot = None;
            }
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Tests
// ────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ────────── semver comparison ──────────

    #[test]
    fn is_newer_than_strips_v_prefix_and_compares() {
        assert!(is_newer_than("v1.4.0", "1.3.0").unwrap());
        assert!(!is_newer_than("v1.3.0", "1.3.0").unwrap());
        assert!(!is_newer_than("v1.3.0", "1.4.0").unwrap());
    }

    #[test]
    fn is_newer_than_handles_optional_v_on_either_side() {
        assert!(is_newer_than("1.4.0", "v1.3.0").unwrap());
        assert!(is_newer_than("v1.4.0", "v1.3.0").unwrap());
    }

    #[test]
    fn is_newer_than_returns_parse_error_for_unparseable_tags() {
        assert_eq!(is_newer_than("latest", "1.3.0"), Err(ErrorKind::Parse));
        assert_eq!(
            is_newer_than("release-2024-01-01", "1.3.0"),
            Err(ErrorKind::Parse)
        );
    }

    // ────────── cache file tolerance ──────────

    #[test]
    fn cache_deserialises_with_legacy_dismissed_tags_field() {
        // Legacy schema had `dismissedTags` and stored `lastCheckedAt` as a
        // RFC3339 string is fine (we changed type but kept name); this test
        // covers a clean v2-shaped file with extra unknown legacy fields.
        let raw = r#"{
            "last_checked_at": "2026-04-01T00:00:00Z",
            "latest_tag": "v1.4.0",
            "latest_url": "https://github.com/x/y/releases/tag/v1.4.0",
            "dismissedTags": ["v1.3.0"]
        }"#;
        let parsed: UpdateCacheV2 = serde_json::from_str(raw).expect("legacy field tolerated");
        assert_eq!(parsed.last_checked_at, "2026-04-01T00:00:00Z");
        assert_eq!(parsed.latest_tag.as_deref(), Some("v1.4.0"));
    }

    #[test]
    fn cache_deserialises_empty_object_to_defaults() {
        let parsed: UpdateCacheV2 = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, UpdateCacheV2::default());
    }

    // ────────── freshness check ──────────

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-04-02T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn cache_checked(ago: chrono::Duration) -> UpdateCacheV2 {
        UpdateCacheV2 {
            last_checked_at: (t0() - ago).to_rfc3339(),
            ..Default::default()
        }
    }

    #[test]
    fn cache_is_fresh_returns_false_when_empty() {
        assert!(!cache_is_fresh(&UpdateCacheV2::default(), t0()));
    }

    #[test]
    fn cache_is_fresh_returns_true_within_ttl() {
        assert!(cache_is_fresh(
            &cache_checked(chrono::Duration::hours(1)),
            t0()
        ));
    }

    #[test]
    fn cache_is_fresh_returns_false_after_ttl() {
        assert!(!cache_is_fresh(
            &cache_checked(chrono::Duration::hours(25)),
            t0()
        ));
    }

    #[test]
    fn cache_is_fresh_returns_false_for_future_timestamp() {
        assert!(!cache_is_fresh(
            &cache_checked(chrono::Duration::hours(-1)),
            t0()
        ));
    }

    // ────────── plan_check (freshness gate, T1/T3/periodic vs T5) ──────────

    const CURRENT: &str = "1.3.0";

    fn cache_with_tag(tag: &str, ago: chrono::Duration) -> UpdateCacheV2 {
        UpdateCacheV2 {
            latest_tag: Some(tag.into()),
            latest_url: Some(format!("https://example/{tag}")),
            ..cache_checked(ago)
        }
    }

    #[test]
    fn plan_serves_fresh_cache_to_background_trigger() {
        let cache = cache_with_tag("v1.3.0", chrono::Duration::hours(1));
        assert_eq!(
            plan_check(&cache, false, false, CURRENT, t0()),
            CheckPlan::Serve(UpdateStatus::UpToDate {
                checked_at: cache.last_checked_at.clone()
            })
        );
    }

    #[test]
    fn plan_serves_cached_newer_release_as_available() {
        let cache = cache_with_tag("v1.4.0", chrono::Duration::hours(1));
        assert!(matches!(
            plan_check(&cache, false, false, CURRENT, t0()),
            CheckPlan::Serve(UpdateStatus::Available { tag, .. }) if tag == "v1.4.0"
        ));
    }

    #[test]
    fn plan_fetches_when_forced_even_if_fresh() {
        let cache = cache_with_tag("v1.3.0", chrono::Duration::hours(1));
        assert_eq!(
            plan_check(&cache, true, false, CURRENT, t0()),
            CheckPlan::Fetch
        );
        assert_eq!(
            plan_check(&cache, true, true, CURRENT, t0()),
            CheckPlan::Fetch
        );
    }

    #[test]
    fn plan_fetches_when_cache_stale_or_missing() {
        let stale = cache_with_tag("v1.3.0", chrono::Duration::hours(48));
        assert_eq!(
            plan_check(&stale, false, false, CURRENT, t0()),
            CheckPlan::Fetch
        );
        assert_eq!(
            plan_check(&UpdateCacheV2::default(), false, false, CURRENT, t0()),
            CheckPlan::Fetch
        );
    }

    #[test]
    fn plan_leaves_manual_feedback_alone_when_cache_fresh() {
        let cache = cache_with_tag("v1.3.0", chrono::Duration::hours(1));
        assert_eq!(
            plan_check(&cache, false, true, CURRENT, t0()),
            CheckPlan::Skip
        );
    }

    #[test]
    fn failed_background_check_is_retried_by_next_trigger() {
        // Wake with Wi-Fi still down: the fetch fails. The cache must stay as
        // it was, so the next background trigger goes to the network rather
        // than serving the old data as fresh.
        let stale = cache_with_tag("v1.3.0", chrono::Duration::hours(30));
        let outcome = resolve_fetch(
            Err(ErrorKind::Network),
            &stale,
            CURRENT,
            &t0().to_rfc3339(),
            false,
        );
        assert_eq!(
            outcome.cache, None,
            "a failed fetch must not touch the cache"
        );
        let cache_after = outcome.cache.unwrap_or(stale);
        let one_minute_later = t0() + chrono::Duration::minutes(1);
        assert_eq!(
            plan_check(&cache_after, false, false, CURRENT, one_minute_later),
            CheckPlan::Fetch
        );
    }

    // ────────── resolve_fetch (network result → state + cache) ──────────

    const NOW: &str = "2026-04-01T00:00:00Z";

    fn release(tag: Option<&str>, prerelease: bool, draft: bool) -> GitHubRelease {
        GitHubRelease {
            tag_name: tag.map(Into::into),
            html_url: tag.map(|t| format!("https://example/{t}")),
            prerelease: Some(prerelease),
            draft: Some(draft),
        }
    }

    fn prior_cache() -> UpdateCacheV2 {
        UpdateCacheV2 {
            last_checked_at: "2026-03-01T00:00:00Z".into(),
            latest_tag: Some("v1.3.0".into()),
            latest_url: Some("https://example/v1.3.0".into()),
        }
    }

    #[test]
    fn newer_stable_tag_yields_available_and_caches_it() {
        let outcome = resolve_fetch(
            Ok(release(Some("v1.4.0"), false, false)),
            &UpdateCacheV2::default(),
            CURRENT,
            NOW,
            false,
        );
        assert_eq!(
            outcome.status,
            UpdateStatus::Available {
                tag: "v1.4.0".into(),
                url: "https://example/v1.4.0".into(),
                checked_at: NOW.into(),
            }
        );
        let cache = outcome.cache.expect("success writes the cache");
        assert_eq!(cache.last_checked_at, NOW);
        assert_eq!(cache.latest_tag.as_deref(), Some("v1.4.0"));
        assert_eq!(cache.latest_url.as_deref(), Some("https://example/v1.4.0"));
    }

    #[test]
    fn equal_stable_tag_yields_up_to_date_and_caches_it() {
        let outcome = resolve_fetch(
            Ok(release(Some("v1.3.0"), false, false)),
            &UpdateCacheV2::default(),
            CURRENT,
            NOW,
            false,
        );
        assert_eq!(
            outcome.status,
            UpdateStatus::UpToDate {
                checked_at: NOW.into()
            }
        );
        let cache = outcome.cache.expect("success writes the cache");
        assert_eq!(cache.latest_tag.as_deref(), Some("v1.3.0"));
    }

    #[test]
    fn missing_html_url_falls_back_to_release_page() {
        let mut r = release(Some("v1.4.0"), false, false);
        r.html_url = None;
        let outcome = resolve_fetch(Ok(r), &UpdateCacheV2::default(), CURRENT, NOW, false);
        assert!(matches!(
            outcome.status,
            UpdateStatus::Available { url, .. } if url == default_release_url("v1.4.0")
        ));
    }

    #[test]
    fn prerelease_refreshes_timestamp_but_not_tag() {
        let outcome = resolve_fetch(
            Ok(release(Some("v1.5.0-beta.1"), true, false)),
            &prior_cache(),
            CURRENT,
            NOW,
            false,
        );
        let cache = outcome
            .cache
            .expect("a successful fetch refreshes the cache");
        assert_eq!(cache.last_checked_at, NOW);
        assert_eq!(cache.latest_tag.as_deref(), Some("v1.3.0"));
        // State reflects the cache: v1.3.0 == current → UpToDate.
        assert_eq!(
            outcome.status,
            UpdateStatus::UpToDate {
                checked_at: NOW.into()
            }
        );
    }

    #[test]
    fn draft_and_tagless_releases_do_not_seed_cache_tag() {
        for r in [
            release(Some("v1.4.0"), false, true),
            release(None, false, false),
        ] {
            let outcome = resolve_fetch(Ok(r), &UpdateCacheV2::default(), CURRENT, NOW, false);
            let cache = outcome
                .cache
                .expect("a successful fetch refreshes the cache");
            assert!(cache.latest_tag.is_none());
            assert_eq!(
                outcome.status,
                UpdateStatus::UpToDate {
                    checked_at: NOW.into()
                }
            );
        }
    }

    #[test]
    fn non_stable_response_keeps_cached_newer_release_available() {
        let cache = UpdateCacheV2 {
            latest_tag: Some("v1.4.0".into()),
            latest_url: Some("https://example/v1.4.0".into()),
            ..prior_cache()
        };
        let outcome = resolve_fetch(
            Ok(release(Some("v1.5.0-rc.1"), true, false)),
            &cache,
            CURRENT,
            NOW,
            true,
        );
        assert!(matches!(
            outcome.status,
            UpdateStatus::Available { tag, checked_at, .. } if tag == "v1.4.0" && checked_at == NOW
        ));
    }

    #[test]
    fn unparseable_tag_is_a_parse_error_and_leaves_cache() {
        let outcome = resolve_fetch(
            Ok(release(Some("latest"), false, false)),
            &prior_cache(),
            CURRENT,
            NOW,
            true,
        );
        assert_eq!(
            outcome.status,
            UpdateStatus::Error {
                error: ErrorKind::Parse,
                checked_at: NOW.into()
            }
        );
        assert_eq!(outcome.cache, None);
    }

    #[test]
    fn fetch_failure_leaves_cache_and_reports_error() {
        for manual in [false, true] {
            for kind in [ErrorKind::Network, ErrorKind::RateLimited, ErrorKind::Parse] {
                let outcome = resolve_fetch(Err(kind), &prior_cache(), CURRENT, NOW, manual);
                assert_eq!(outcome.cache, None);
                assert_eq!(
                    outcome.status,
                    UpdateStatus::Error {
                        error: kind,
                        checked_at: NOW.into()
                    }
                );
            }
        }
    }

    #[test]
    fn background_failure_keeps_cached_newer_release_visible() {
        let cache = UpdateCacheV2 {
            latest_tag: Some("v1.4.0".into()),
            latest_url: Some("https://example/v1.4.0".into()),
            ..prior_cache()
        };
        let background = resolve_fetch(Err(ErrorKind::Network), &cache, CURRENT, NOW, false);
        assert_eq!(
            background.status,
            UpdateStatus::Available {
                tag: "v1.4.0".into(),
                url: "https://example/v1.4.0".into(),
                checked_at: cache.last_checked_at.clone(),
            }
        );
        assert_eq!(background.cache, None);

        // A manual check reports the failure; its revert restores Available.
        let manual = resolve_fetch(Err(ErrorKind::Network), &cache, CURRENT, NOW, true);
        assert!(matches!(
            manual.status,
            UpdateStatus::Error {
                error: ErrorKind::Network,
                ..
            }
        ));
    }

    // ────────── manual auto-revert ──────────

    #[test]
    fn only_manual_up_to_date_and_error_revert() {
        assert!(needs_manual_revert(
            true,
            &UpdateStatus::UpToDate {
                checked_at: NOW.into()
            }
        ));
        assert!(needs_manual_revert(
            true,
            &UpdateStatus::Error {
                error: ErrorKind::Network,
                checked_at: NOW.into()
            }
        ));
        assert!(!needs_manual_revert(
            true,
            &UpdateStatus::Available {
                tag: "v1.4.0".into(),
                url: "u".into(),
                checked_at: NOW.into()
            }
        ));
        assert!(!needs_manual_revert(
            false,
            &UpdateStatus::UpToDate {
                checked_at: NOW.into()
            }
        ));
    }

    #[test]
    fn resting_state_is_cached_newer_release_else_idle() {
        let newer = UpdateCacheV2 {
            latest_tag: Some("v1.4.0".into()),
            latest_url: Some("https://example/v1.4.0".into()),
            ..prior_cache()
        };
        assert_eq!(
            resting_state(&newer, CURRENT),
            UpdateStatus::Available {
                tag: "v1.4.0".into(),
                url: "https://example/v1.4.0".into(),
                checked_at: newer.last_checked_at.clone(),
            }
        );
        assert_eq!(resting_state(&prior_cache(), CURRENT), UpdateStatus::Idle);
        assert_eq!(
            resting_state(&UpdateCacheV2::default(), CURRENT),
            UpdateStatus::Idle
        );
        let garbage = UpdateCacheV2 {
            latest_tag: Some("nightly".into()),
            ..newer
        };
        assert_eq!(resting_state(&garbage, CURRENT), UpdateStatus::Idle);
    }

    // ────────── HandleInner::commit (state + token + flag, atomically) ──────────

    fn test_handle() -> UpdateCheckHandle {
        UpdateCheckHandle::build("http://127.0.0.1:9/unused".into())
    }

    #[tokio::test]
    async fn commit_sets_and_clears_manual_feedback() {
        let handle = test_handle();
        let inner = &handle.inner;
        let mut state = inner.state.write().await;

        let checking = inner
            .commit(&mut state, UpdateStatus::Checking { manual: true }, None)
            .unwrap();
        assert!(!checking.manual_result_event);

        let terminal = inner
            .commit(
                &mut state,
                UpdateStatus::UpToDate {
                    checked_at: NOW.into(),
                },
                None,
            )
            .unwrap();
        assert!(terminal.manual_result_event);
        assert_eq!(terminal.token, checking.token + 1);
        assert!(handle.last_manual_terminal());

        let reverted = inner
            .commit(&mut state, UpdateStatus::Idle, Some(terminal.token))
            .expect("revert with the current token commits");
        assert!(!reverted.manual_result_event);
        assert!(!handle.last_manual_terminal());
        assert_eq!(*state, UpdateStatus::Idle);
    }

    #[tokio::test]
    async fn commit_rejects_stale_revert() {
        let handle = test_handle();
        let inner = &handle.inner;
        let mut state = inner.state.write().await;

        inner.commit(&mut state, UpdateStatus::Checking { manual: true }, None);
        let terminal = inner
            .commit(
                &mut state,
                UpdateStatus::UpToDate {
                    checked_at: NOW.into(),
                },
                None,
            )
            .unwrap();
        // A new check starts before the revert timer fires.
        inner.commit(&mut state, UpdateStatus::Checking { manual: true }, None);

        assert_eq!(
            inner.commit(&mut state, UpdateStatus::Idle, Some(terminal.token)),
            None
        );
        assert_eq!(*state, UpdateStatus::Checking { manual: true });
    }

    // ────────── check slot (in-flight guard) ──────────

    #[tokio::test]
    async fn background_trigger_is_dropped_while_a_check_is_in_flight() {
        let handle = test_handle();
        let inner = &handle.inner;
        let held = inner.acquire_check_slot(false).await.expect("slot free");
        assert!(inner.acquire_check_slot(false).await.is_none());
        drop(held);
        assert!(inner.acquire_check_slot(false).await.is_some());
    }

    #[tokio::test]
    async fn manual_check_waits_for_in_flight_check() {
        let handle = test_handle();
        let inner = handle.inner.clone();
        let held = inner.acquire_check_slot(false).await.expect("slot free");

        let waiter = {
            let inner = inner.clone();
            tokio::spawn(async move {
                let _slot = inner.acquire_check_slot(true).await;
            })
        };
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished(), "manual check must wait, not skip");

        drop(held);
        tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("manual check proceeds once the slot frees")
            .unwrap();
    }

    // ────────── background trigger scheduler ──────────
    //
    // Real timers with short durations. Assertions only bound how *early*
    // something may happen (tokio timers never fire early) and wait
    // generously for it to happen at all, so a loaded machine that
    // oversleeps cannot fail them.

    use std::sync::Mutex as StdMutex;
    use tokio::time::Instant;

    const LONG: Duration = Duration::from_secs(3600);

    struct SchedulerHarness {
        runs: Arc<StdMutex<Vec<Instant>>>,
        wakes: Option<mpsc::UnboundedSender<()>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl SchedulerHarness {
        fn start(timing: TriggerTiming) -> Self {
            Self::start_scripted(timing, Vec::new())
        }

        /// Run `i` reports `outcomes[i]`; runs past the script settle.
        fn start_scripted(timing: TriggerTiming, outcomes: Vec<CheckOutcome>) -> Self {
            let runs = Arc::new(StdMutex::new(Vec::new()));
            let (tx, rx) = mpsc::unbounded_channel();
            let task = {
                let runs = runs.clone();
                tokio::spawn(run_background_triggers(timing, rx, move || {
                    let mut runs = runs.lock().unwrap();
                    let outcome = outcomes
                        .get(runs.len())
                        .copied()
                        .unwrap_or(CheckOutcome::Settled);
                    runs.push(Instant::now());
                    async move { outcome }
                }))
            };
            Self {
                runs,
                wakes: Some(tx),
                task,
            }
        }

        fn wake(&self) {
            self.wakes.as_ref().unwrap().send(()).unwrap();
        }

        fn runs(&self) -> Vec<Instant> {
            self.runs.lock().unwrap().clone()
        }

        async fn wait_for_runs(&self, n: usize) -> Vec<Instant> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let runs = self.runs();
                if runs.len() >= n {
                    return runs;
                }
                assert!(
                    Instant::now() < deadline,
                    "only {} of {n} checks ran",
                    runs.len()
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }

    impl Drop for SchedulerHarness {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    #[tokio::test]
    async fn launch_check_runs_after_grace_then_periodically() {
        let timing = TriggerTiming {
            launch_grace: Duration::from_millis(30),
            wake_delay: LONG,
            periodic: Duration::from_millis(40),
            retry_initial: LONG,
        };
        let start = Instant::now();
        let h = SchedulerHarness::start(timing);
        let runs = h.wait_for_runs(3).await;
        assert!(runs[0] - start >= timing.launch_grace);
        assert!(runs[1] - runs[0] >= timing.periodic);
        assert!(runs[2] - runs[1] >= timing.periodic);
    }

    #[tokio::test]
    async fn wake_runs_check_after_wake_delay() {
        let timing = TriggerTiming {
            launch_grace: LONG,
            wake_delay: Duration::from_millis(50),
            periodic: LONG,
            retry_initial: LONG,
        };
        let h = SchedulerHarness::start(timing);
        let woke_at = Instant::now();
        h.wake();
        let runs = h.wait_for_runs(1).await;
        assert!(
            runs[0] - woke_at >= timing.wake_delay,
            "check ran before the wake delay"
        );
    }

    #[tokio::test]
    async fn burst_of_wakes_runs_one_check() {
        let timing = TriggerTiming {
            launch_grace: LONG,
            wake_delay: Duration::from_millis(20),
            periodic: LONG,
            retry_initial: LONG,
        };
        let h = SchedulerHarness::start(timing);
        for _ in 0..5 {
            h.wake();
        }
        h.wait_for_runs(1).await;
        tokio::time::sleep(timing.wake_delay * 5).await;
        assert_eq!(h.runs().len(), 1);
    }

    #[tokio::test]
    async fn periodic_trigger_survives_closed_wake_channel() {
        let timing = TriggerTiming {
            launch_grace: Duration::from_millis(10),
            wake_delay: LONG,
            periodic: Duration::from_millis(10),
            retry_initial: LONG,
        };
        let mut h = SchedulerHarness::start(timing);
        h.wakes = None;
        h.wait_for_runs(3).await;
    }

    #[test]
    fn retry_delay_doubles_up_to_periodic() {
        let timing = TriggerTiming {
            launch_grace: LONG,
            wake_delay: LONG,
            periodic: Duration::from_secs(60),
            retry_initial: Duration::from_secs(10),
        };
        let mut delays = Vec::new();
        let mut previous = None;
        for _ in 0..5 {
            let delay = next_retry_delay(previous, &timing);
            delays.push(delay.as_secs());
            previous = Some(delay);
        }
        assert_eq!(delays, [10, 20, 40, 60, 60]);

        let production = next_retry_delay(None, &TRIGGER_TIMING);
        assert!(production < TRIGGER_TIMING.periodic);
    }

    #[tokio::test]
    async fn failed_check_is_retried_with_backoff_then_goes_periodic() {
        let timing = TriggerTiming {
            launch_grace: Duration::from_millis(10),
            wake_delay: LONG,
            periodic: LONG,
            retry_initial: Duration::from_millis(30),
        };
        let h = SchedulerHarness::start_scripted(
            timing,
            vec![CheckOutcome::FetchFailed, CheckOutcome::FetchFailed],
        );
        // With the periodic interval at an hour, these runs can only come
        // from the retry backoff.
        let runs = h.wait_for_runs(3).await;
        assert!(runs[1] - runs[0] >= timing.retry_initial);
        assert!(
            runs[2] - runs[1] >= timing.retry_initial * 2,
            "backoff doubles"
        );

        // The third run settles: back to the (hour-long) periodic interval.
        tokio::time::sleep(timing.retry_initial * 8).await;
        assert_eq!(h.runs().len(), 3);
    }

    fn backoff_timing() -> TriggerTiming {
        TriggerTiming {
            launch_grace: LONG,
            wake_delay: Duration::from_secs(5),
            periodic: Duration::from_secs(60),
            retry_initial: Duration::from_secs(10),
        }
    }

    #[test]
    fn schedule_backs_off_on_failure_and_settles_to_periodic() {
        use CheckOutcome::{FetchFailed, Settled};
        let mut schedule = Schedule::new(backoff_timing());
        let delays: Vec<u64> = [FetchFailed, FetchFailed, Settled, FetchFailed]
            .into_iter()
            .map(|o| schedule.after_check(o).as_secs())
            .collect();
        // A success resets the backoff, so the next failure starts over.
        assert_eq!(delays, [10, 20, 60, 10]);
    }

    #[test]
    fn schedule_wake_resets_backoff() {
        let mut schedule = Schedule::new(backoff_timing());
        for _ in 0..3 {
            schedule.after_check(CheckOutcome::FetchFailed);
        }
        assert_eq!(schedule.after_wake(), Duration::from_secs(5));
        assert_eq!(
            schedule.after_check(CheckOutcome::FetchFailed),
            Duration::from_secs(10),
            "first failure after a wake retries at the initial delay"
        );
    }

    // ────────── Manual-terminal transition predicates ──────────
    //
    // The state machine in `set_status` calls `manual_result_event_transition`
    // to decide whether to emit `update_manual_result`, and
    // `tray_manual_terminal_transition` to decide whether to set the tray
    // transient-feedback flag. Both are pure; we exhaustively test the
    // transition matrix here rather than spinning up a Tauri MockRuntime.

    fn fixture_now() -> String {
        "2026-05-05T00:00:00Z".to_string()
    }

    fn t_up_to_date() -> UpdateStatus {
        UpdateStatus::UpToDate {
            checked_at: fixture_now(),
        }
    }
    fn t_available() -> UpdateStatus {
        UpdateStatus::Available {
            tag: "v1.4.0".into(),
            url: "https://example/v1.4.0".into(),
            checked_at: fixture_now(),
        }
    }
    fn t_error() -> UpdateStatus {
        UpdateStatus::Error {
            error: ErrorKind::Network,
            checked_at: fixture_now(),
        }
    }

    #[test]
    fn manual_result_event_fires_on_each_manual_terminal() {
        // Manual UpToDate → emit.
        assert!(manual_result_event_transition(
            &UpdateStatus::Checking { manual: true },
            &t_up_to_date(),
        ));
        // Manual Available → emit.
        assert!(manual_result_event_transition(
            &UpdateStatus::Checking { manual: true },
            &t_available(),
        ));
        // Manual Error → emit.
        assert!(manual_result_event_transition(
            &UpdateStatus::Checking { manual: true },
            &t_error(),
        ));
    }

    #[test]
    fn manual_result_event_silent_for_background_terminals() {
        // Background (manual: false) terminals MUST NOT emit, regardless of
        // which terminal we land in.
        assert!(!manual_result_event_transition(
            &UpdateStatus::Checking { manual: false },
            &t_up_to_date(),
        ));
        assert!(!manual_result_event_transition(
            &UpdateStatus::Checking { manual: false },
            &t_available(),
        ));
        assert!(!manual_result_event_transition(
            &UpdateStatus::Checking { manual: false },
            &t_error(),
        ));
    }

    #[test]
    fn manual_result_event_silent_when_prev_is_not_checking() {
        // The freshness short-circuit path (`CheckPlan::Serve`) writes a
        // terminal directly without going through `Checking`. That is by
        // definition a background trigger and MUST NOT emit.
        assert!(!manual_result_event_transition(
            &UpdateStatus::Idle,
            &t_up_to_date(),
        ));
        assert!(!manual_result_event_transition(
            &UpdateStatus::Idle,
            &t_available(),
        ));
        // Manual revert (Available -> Idle, etc.) must not fire either.
        assert!(!manual_result_event_transition(
            &t_up_to_date(),
            &UpdateStatus::Idle,
        ));
    }

    #[test]
    fn tray_manual_terminal_excludes_available() {
        // The tray's transient-feedback slot does NOT cover Available — that
        // state is surfaced via the contextual sub-item instead.
        assert!(!tray_manual_terminal_transition(
            &UpdateStatus::Checking { manual: true },
            &t_available(),
        ));
        // But it does cover the other two manual terminals.
        assert!(tray_manual_terminal_transition(
            &UpdateStatus::Checking { manual: true },
            &t_up_to_date(),
        ));
        assert!(tray_manual_terminal_transition(
            &UpdateStatus::Checking { manual: true },
            &t_error(),
        ));
    }

    #[test]
    fn tray_manual_terminal_silent_for_background() {
        assert!(!tray_manual_terminal_transition(
            &UpdateStatus::Checking { manual: false },
            &t_up_to_date(),
        ));
        assert!(!tray_manual_terminal_transition(
            &UpdateStatus::Checking { manual: false },
            &t_error(),
        ));
    }

    // ────────── HTTP fetch path (mockito) ──────────

    #[tokio::test]
    async fn fetch_latest_release_parses_a_typical_response() {
        let mut server = mockito::Server::new_async().await;
        let _m = server
            .mock("GET", "/releases/latest")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"tag_name":"v1.4.0","html_url":"https://example/v1.4.0","prerelease":false,"draft":false}"#,
            )
            .create_async()
            .await;
        let url = format!("{}/releases/latest", server.url());
        let client = reqwest::Client::new();
        let release = fetch_latest_release(&client, &url).await.unwrap();
        assert_eq!(release.tag_name.as_deref(), Some("v1.4.0"));
        assert_eq!(release.prerelease, Some(false));
    }

    #[tokio::test]
    async fn fetch_latest_release_returns_rate_limited_on_403() {
        let mut server = mockito::Server::new_async().await;
        let _m = server
            .mock("GET", "/releases/latest")
            .with_status(403)
            .create_async()
            .await;
        let url = format!("{}/releases/latest", server.url());
        let client = reqwest::Client::new();
        assert_eq!(
            fetch_latest_release(&client, &url).await.unwrap_err(),
            ErrorKind::RateLimited
        );
    }

    #[tokio::test]
    async fn fetch_latest_release_returns_rate_limited_on_429() {
        let mut server = mockito::Server::new_async().await;
        let _m = server
            .mock("GET", "/releases/latest")
            .with_status(429)
            .create_async()
            .await;
        let url = format!("{}/releases/latest", server.url());
        let client = reqwest::Client::new();
        assert_eq!(
            fetch_latest_release(&client, &url).await.unwrap_err(),
            ErrorKind::RateLimited
        );
    }

    #[tokio::test]
    async fn fetch_latest_release_returns_parse_on_garbage_body() {
        let mut server = mockito::Server::new_async().await;
        let _m = server
            .mock("GET", "/releases/latest")
            .with_status(200)
            .with_body("not-json")
            .create_async()
            .await;
        let url = format!("{}/releases/latest", server.url());
        let client = reqwest::Client::new();
        assert_eq!(
            fetch_latest_release(&client, &url).await.unwrap_err(),
            ErrorKind::Parse
        );
    }

    // ────────── default release URL ──────────

    #[test]
    fn default_release_url_includes_tag() {
        assert!(default_release_url("v1.4.0").ends_with("/v1.4.0"));
    }

    #[test]
    fn url_encoder_passes_safe_chars() {
        assert_eq!(urlencoding_minimal("v1.4.0"), "v1.4.0");
        assert_eq!(urlencoding_minimal("a/b"), "a%2Fb");
    }

    // ────────── UpdateStatus serialisation (IPC contract) ──────────

    #[test]
    fn status_serialises_with_snake_case_kind() {
        let s = UpdateStatus::Checking { manual: true };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["kind"], "checking");
        assert_eq!(v["manual"], true);

        let s = UpdateStatus::Available {
            tag: "v1.4.0".into(),
            url: "https://x/y".into(),
            checked_at: "2026-01-01T00:00:00Z".into(),
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["kind"], "available");
        assert_eq!(v["tag"], "v1.4.0");

        let s = UpdateStatus::Error {
            error: ErrorKind::Network,
            checked_at: "2026-01-01T00:00:00Z".into(),
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["kind"], "error");
        assert_eq!(v["kind"], "error");
        assert_eq!(v["checked_at"], "2026-01-01T00:00:00Z");
        // Inner ErrorKind serialises as snake_case too.
        assert_eq!(v["kind"], "error");
    }

    #[test]
    fn error_kind_serialises_snake_case() {
        assert_eq!(serde_json::to_value(ErrorKind::Network).unwrap(), "network");
        assert_eq!(
            serde_json::to_value(ErrorKind::RateLimited).unwrap(),
            "rate_limited"
        );
        assert_eq!(serde_json::to_value(ErrorKind::Parse).unwrap(), "parse");
    }
}
