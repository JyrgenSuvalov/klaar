# Klaar — Developer Notes

Operational notes for building, packaging, and shipping Klaar.

## Driver build

The Klaar Virtual Audio Driver is a separate Rust crate in `driver/`
that compiles to a CoreAudio HAL plug-in bundle (`Klaar.driver`).

### Dev build

For day-to-day development, `pnpm dev:app` chains the three steps:

```bash
pnpm dev:app
# expands to:
#   bash scripts/build-driver.sh   # cargo build, assembles + ad-hoc signs the .driver bundle
#   bash scripts/stage-driver.sh   # copies it into src-tauri/resources/
#   pnpm tauri dev
```

`scripts/build-driver.sh` is the mandatory first step — a plain
`cargo build` only emits `libKlaar.dylib`; it never assembles the
`Klaar.driver` bundle that `stage-driver.sh` and the Tauri resource glob
(`resources/Klaar.driver/**/*`) require. On a fresh clone, skipping it
makes `stage-driver.sh` and the Tauri build fail on the missing bundle;
on a repeat run it silently stages a **stale** bundle (cargo refreshes
the dylib but leaves the copy inside `Contents/MacOS/` untouched). See
the build-pipeline note below for why cargo alone is insufficient.

Run the steps individually if you want to iterate on just one — e.g.
rebuild + reassemble the bundle (`pnpm build-driver`), re-stage without
rebuilding (`pnpm stage-driver`), or skip the driver rebuild entirely
when working on frontend code (`pnpm tauri dev`, once the driver has been
staged at least once).

`stage-driver.sh` copies the bundle only into `src-tauri/resources/`. The
app's build script (tauri-build) copies the files listed under
`bundle.resources` into `<target-dir>/<profile>/resources/` on every cargo
build, which is where `install_driver` finds the driver under
`pnpm tauri dev`.

`build-driver.sh` is the only place the driver is signed (ad-hoc). macOS
refuses to load unsigned HAL plug-ins on modern releases; `stage-driver.sh`
refuses to stage a bundle whose signature doesn't verify.

### Release build — Universal Binary

Set `KLAAR_DRIVER_UNIVERSAL=1` when running the driver build script to
produce a fat binary that runs on both Intel and Apple Silicon:

```bash
# Prerequisites: rustup target add x86_64-apple-darwin aarch64-apple-darwin
KLAAR_DRIVER_UNIVERSAL=1 scripts/build-driver.sh
```

The script builds both arch slices, combines them with `lipo`, and runs
`codesign -s - --force --deep` on the final `.driver`. Verify:

```bash
lipo -info driver/target/release/Klaar.driver/Contents/MacOS/Klaar
# → Architectures in the fat file: ... are: x86_64 arm64

codesign -dv driver/target/release/Klaar.driver
# Signature=adhoc
```

`pnpm build:release:universal` sets it for the whole release build (the
release workflow uses that); local dev and the CI checks build host-arch
only.

### Driver debug logging (dev-only)

`driver_log!` and `driver_log_property!` write synchronously to
`/tmp/klaar-driver.log` from inside every CoreAudio HAL property
callback. That's useful when debugging enumeration issues but it must not
ship — the synchronous per-callback disk I/O dramatically slows
coreaudiod's device enumeration.

The macros are gated on the `dev-logging` cargo feature. It is **off** by
default. Opt in during a local build:

```bash
KLAAR_DRIVER_DEV_LOGGING=1 scripts/build-driver.sh
# or, combined with a universal build:
KLAAR_DRIVER_UNIVERSAL=1 KLAAR_DRIVER_DEV_LOGGING=1 scripts/build-driver.sh
# or, from driver/, to check it compiles (doesn't assemble the bundle):
cargo build --release --features dev-logging
```

Shipped release builds (default, no env var) produce no log file.
Verify after a plain `driver/dev-install.sh` cycle:
`/tmp/klaar-driver.log` should not grow during device enumeration or
steady-state playback.

**Important:** Do not modify the bundle after `codesign` runs. Any change to
`Info.plist` or the Mach-O invalidates the ad-hoc signature and `coreaudiod`
will refuse to load the driver. The staging step (which copies the driver
into `src-tauri/resources/`) is a plain `cp -R` that preserves the
signature; re-signing after that copy is not required.

### Note on the driver build pipeline

The driver crate has no `build.rs`. `driver/.cargo/config.toml` sets
`driver/linker-bundle.sh` as the linker for both macOS targets, so cargo
produces an MH_BUNDLE instead of an MH_DYLIB. That config is only picked
up when cargo runs from inside `driver/`. All post-build steps (lipo,
codesign) live in `scripts/build-driver.sh`; `stage-driver.sh` handles the
final copy.

## Generated frontend files

`src/generated/` holds files the frontend reads but Rust owns. Don't edit
them by hand: change the Rust side and regenerate. `cargo test` fails in CI
when they are stale.

- `dsp-params.json` — parameter ranges, defaults and resets from
  `src-tauri/src/dsp/param_table.rs`.
- `ipc/*.ts` — TypeScript types for everything that crosses IPC (profiles,
  settings, meters, engine and install errors, update status,
  onboarding state, …), generated with
  [ts-rs](https://github.com/Aleph-Alpha/ts-rs) from the Rust types that
  derive `TS`. To add one, give it `#[cfg_attr(test, derive(ts_rs::TS))]`
  and list it in `src-tauri/src/ipc_types.rs`.

```bash
cd src-tauri
KLAAR_WRITE_DSP_PARAMS=1 cargo test dsp_params_json
KLAAR_WRITE_IPC_TYPES=1 cargo test ipc_types
```

## Code signing

The build scripts use **ad-hoc signing** (`codesign -s -`) by default for
both the driver and the app. Ad-hoc is the minimum bar `coreaudiod`
enforces for HAL plug-ins on modern macOS, so the driver will load; the
app will trip Gatekeeper on first launch but can be opened via
right-click → Open (macOS ≤14) or System Settings → Privacy & Security →
Open Anyway (macOS 15+).

To use a Developer ID identity instead, replace `codesign -s -` in
`scripts/build-driver.sh` and the relevant
`tauri.conf.json` signing settings with your identity, and add an
`xcrun notarytool submit … --wait` + `xcrun stapler staple` step after
`pnpm tauri build`. Sign both the driver and the app — partial migrations
produce confusing failure modes.

## MIN_DRIVER_VERSION bump policy

`src-tauri/src/constants.rs::MIN_DRIVER_VERSION` is the minimum driver
`CFBundleVersion` the app requires. On launch, the enumeration gate compares
the installed version against this constant and requires the user to update if
it's older. If the installed driver meets the minimum but the app bundles a
newer driver, the gate offers an optional update instead — so a driver fix
ships by bumping only the driver's own version (`driver/Cargo.toml` and
`driver/Info.plist`), not `MIN_DRIVER_VERSION`.

**Only bump this when the driver changes its ABI in a way the app depends
on.** Examples of real ABI changes:

- Device UID changes.
- Ring buffer layout / sample format changes.
- New required properties on the HAL device.

Behaviour fixes, cosmetic changes and refactors do **not** justify a bump —
every bump forces existing users through an admin prompt on next launch.

When you do bump it, also bump `driver/Cargo.toml::version` and
`driver/Info.plist::CFBundleVersion` in lockstep so the rebuilt bundle
reports the new version. `scripts/build-driver.sh` is the single source of
truth for assembling the bundle and copies `driver/Info.plist` into it on
every build, so the plist edit propagates end-to-end (through
`stage-driver.sh`, `tauri build`, and `install_driver`) without extra steps.
Do not skip `scripts/build-driver.sh` — a plain `cargo build --release` only
produces `libKlaar.dylib` and will not assemble the `.driver` bundle.

## Shipping a release build

Use `pnpm build:release` as the canonical command for producing shippable
artifacts. It chains:

1. `scripts/build-driver.sh` — builds (and optionally cross-compiles +
   `lipo`s), ad-hoc signs, and verifies `Klaar.driver`. Set
   `KLAAR_DRIVER_UNIVERSAL=1` in the environment for a fat binary.
2. `scripts/stage-driver.sh` — copies the driver just built into
   `src-tauri/resources/`. It has to run before the app's cargo build,
   whose build script fails when `resources/Klaar.driver/**/*` matches
   nothing.
3. `tauri build` — frontend build, Rust release build, DMG packaging.
   When `KLAAR_DRIVER_UNIVERSAL=1` is set, this step passes
   `--target universal-apple-darwin` so the app binary is a fat
   x86_64+arm64 Mach-O (matching the driver).
4. `scripts/finalize-dmg.sh` — adds `uninstall.command` to the DMG.
5. `scripts/verify-bundle.sh` — runs on the produced `.app`, and on the
   driver embedded in it.

The `verify-bundle.sh` step runs:

- `file` on the main binary — asserts every Mach-O slice is the expected
  type (MH_BUNDLE for drivers, executable for apps). Catches the
  cross-compilation failure mode where a slice is emitted as MH_DYLIB.
- `lipo -info` — asserts expected architectures are present (both x86_64
  and arm64 when `KLAAR_DRIVER_UNIVERSAL=1`, otherwise host arch).
- `codesign --verify --deep --strict` — asserts the bundle verifies cleanly.
  Catches the "unsigned `.app` / Gatekeeper damaged" failure mode.
- For an `.app`: all of the above on the embedded
  `Contents/Resources/resources/Klaar.driver`, plus a check that the driver
  covers every architecture the app binary has (a universal app with a
  host-only driver fails here).

A failing check exits the build non-zero with a human-readable message
identifying which check failed and how to fix it. `scripts/build-driver.sh`
also runs `verify-bundle.sh` on its produced `.driver`, so a broken driver
bundle fails the driver build itself — never reaches `stage-driver` or the
tauri bundler.

**Do not use `pnpm tauri build` directly for release artifacts** — it skips
the verification layer and has historically produced `.app` bundles that
silently failed codesign or carried mismatched Mach-O slices.
Use `pnpm tauri build` only when iterating on the build itself.

## DMG packaging

The DMG produced by `pnpm build:release` contains `Klaar.app`, an
`Applications` link, and `driver/uninstall.command` at its root so users
who've deleted the app can still remove the driver.

Tauri's DMG bundler can't add extra files to the image or record icon
positions for them, so `scripts/finalize-dmg.sh` (step 4 of the release
chain above) post-processes every DMG the bundler produced: it converts
the image to read-write, copies `uninstall.command` in, drives Finder via
AppleScript to lay out the three icons, then re-compresses and verifies
the image in place. Driving Finder is why macOS may ask once to let your
terminal control Finder. The script is idempotent; to re-run it on an
existing DMG:

```bash
bash scripts/finalize-dmg.sh <path-to-dmg>
```

The DMG is named `Klaar_<version>_<arch>.dmg` and lands in
`src-tauri/target/release/bundle/dmg/` (e.g. `Klaar_0.3.1_aarch64.dmg`),
or in `src-tauri/target/universal-apple-darwin/release/bundle/dmg/` as
`Klaar_<version>_universal.dmg` for `pnpm build:release:universal`.

## Update check

The update check runs in Rust, in `src-tauri/src/update_check.rs`. It
fetches `https://api.github.com/repos/JyrgenSuvalov/klaar/releases/latest`,
compares the tag with the running version, and broadcasts the result as
the `update_status` event. Background checks run 30 s after launch, 10 s
after each system wake, and every 6 hours while the app runs; they skip
the network while the cached result is less than 24 hours old. A failed
background check doesn't refresh the cache and is retried with backoff
(2 minutes, doubling, capped at 6 hours), so a flaky network doesn't hide
a release for a day. Background failures are silent. The tray's
**Check for Updates…** always fetches and shows its result in a dialog.

The cache is `~/Library/Application Support/eu.jyrkki.Klaar/update-check.json`
(Tauri's app-data directory, named after the bundle identifier). Tags the
user dismissed from the banner are kept separately, in the webview's
`localStorage` (`src/store/dismissedUpdateTagsStore.ts`), so dismissing
the banner never hides the tray's "update available" item.

`src/lib/updateCheck.ts` is only the frontend bridge: it subscribes to the
event and seeds the initial state. The webview makes no HTTP requests, so
the CSP's `connect-src` in `tauri.conf.json` allows only IPC and does not
include `api.github.com`.

`ENABLED` in `update_check.rs` switches the whole feature off (triggers,
IPC, tray item, banner); `UPDATE_CHECK_ENABLED` in `src/lib/updateCheck.ts`
mirrors it and must be flipped in the same commit. It is on because the
repository is public; turn it off if the repository ever goes private, as
the unauthenticated API call gets a 404 there.

`capabilities/default.json` allows `opener:allow-open-url` (for the
release-page link) and `clipboard-manager:allow-write-text` (for the
install-failure diagnostics copy).

## CoreAudio listener kinds

The app keeps three distinct CoreAudio property listeners running, each
covering a different failure mode. They live in `src-tauri/src/`:

- **`device_change_listener.rs` — topology** — listens on
  `kAudioHardwarePropertyDevices` (system object). Fires when any device is
  added or removed. Drives device-list re-enumeration and disconnects the
  engine if the selected input/output disappears.
- **`device_format_listener.rs` — nominal sample rate** — registers
  `kAudioDevicePropertyNominalSampleRate` per enumerated device, re-synced
  from inside the topology callback. Debounces bursts (~150 ms) and on fire
  emits `audio://devices-changed`, runs the same disconnect-on-removal
  reconcile, and tears down the engine if an in-use device's SR drifted
  from the engine's negotiated rate (so the auto-reconnect path can restart
  it). This is the recovery channel for a stuck `sample_rate_mismatch`.
- **`device_monitor.rs` — alive status** — wraps `coreaudio-rs`'s
  `AliveListener` for the currently selected input + output devices.
  Signals when a device dies underneath a running stream (separate from
  topology removal).

All three callbacks run on a CoreAudio internal thread. `device_change_listener`
keeps Tauri work in the callback (existing pattern); `device_format_listener`
is stricter — its callback only does `AtomicU64::store` + `Thread::unpark`,
deferring all logic to a worker thread.

## Auto-launch and the `--launched-at-login` marker

When the user enables auto-launch in Settings, `tauri-plugin-autostart`
writes a `~/Library/LaunchAgents/eu.jyrkki.Klaar.plist` whose
`ProgramArguments` array contains `Klaar.app/Contents/MacOS/Klaar` followed
by `--launched-at-login`. macOS re-fires that command at every login.

The flag is detected at runtime by `util::launch_mode::launched_at_login_from`
(scanning `std::env::args()`) and gates the cold-launch
`show_main_window()` call in `setup()`. When the flag is present we keep
the configuration window hidden — the early-login WKWebView often comes up
as a wedged white surface, so we let the user surface the window via the
tray once the login session is warm. Without the flag (Finder, `open -a`,
Raycast, `cargo tauri dev`) cold-launch behaviour is unchanged.

### Local testing

```bash
cargo build --manifest-path src-tauri/Cargo.toml --release
./src-tauri/target/release/klaar --launched-at-login
# → tray icon appears, no window opens.
```

### Migrating the LaunchAgent on upgrade

`EXPECTED_LAUNCH_AGENT_ARGS_VERSION` (in `src-tauri/src/lib.rs`) is the
schema marker for the args we expect to be on disk. `setup()` re-registers
the LaunchAgent (idempotent `disable()`+`enable()`) when the persisted
`launch_agent_args_version` lags. Bump the constant whenever the args we
pass to `tauri_plugin_autostart::init` change.
