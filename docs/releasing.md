# Releasing Klaar

Releases are produced by three GitHub Actions workflows in
`.github/workflows/`:

- `release-prepare.yml` — bumps the version sites on a
  `release/v<version>` branch and opens a draft PR (runs on
  `ubuntu-latest`).
- `release-tag.yml` — when a version bump lands on `main`, tags the
  commit `v<version>` and dispatches the build (runs on `ubuntu-latest`).
- `release.yml` — runs gates, builds the universal DMG via
  `pnpm build:release:universal`, and creates a **draft** GitHub Release
  with the DMG attached (runs on `macos-15`).

None of them code-signs or notarizes. Klaar ships ad-hoc signed.

`main` requires the CI checks (`ci-must-pass` ruleset), so the version bump
goes through a PR like any other change.

## Standard release

1. Open **Actions** → **release-prepare** on GitHub.
2. Click **Run workflow**, enter the new version (e.g. `0.2.0`, no
   leading `v`), and run.
3. Wait for `release-prepare` to complete (≈1 min). It opens a draft PR
   `release: v<version>` from branch `release/v<version>`.
4. Open the PR and click **Ready for review**. That runs CI; a draft PR
   opened by the workflow doesn't.
5. When CI passes, merge the PR. `release-tag` tags the merge commit
   `v<version>` and dispatches `release.yml` against the tag.
6. Wait for `release.yml` to complete (≈10–15 min). It produces
   `Klaar_<version>_universal.dmg` and creates a draft GitHub Release.
7. Open **Releases**, find the draft `v<version>`, review the
   auto-generated notes and the attached DMG, edit if needed, then click
   **Publish release**.

`release-prepare` opens the PR with `GITHUB_TOKEN`, which needs **Settings
→ Actions → General → Allow GitHub Actions to create and approve pull
requests** turned on.

## Manual version bump

Open a PR that bumps the three version sites and `src-tauri/Cargo.lock`
(see below), then mark it ready and merge it as above. `release-tag` tags
it the same way.

## Manual override: the tag already exists

If `v<version>` was pushed by hand, `release-tag` doesn't retag it. To build
it:

1. Open **Actions** → **release** → **Run workflow**.
2. Select the existing tag (e.g. `v0.2.0`) as the ref.
3. Run. The workflow verifies that `package.json.version` matches the
   tag, runs gates, builds, and creates the draft release.

## Failure recovery: build failed after the tag was pushed

The bump commit and tag stay on `main` even if `release.yml` fails. To
recover:

1. Diagnose the failure from the Actions logs.
2. Merge a fix to `main` through a PR. If the fix needs to be on the tagged ref
   itself, force-move the tag (`git tag -f v<version> <new-sha> && git
   push -f origin v<version>`); otherwise leave the tag alone — gates
   and the build will run against the tagged commit.
3. Open **Actions** → **release** → **Run workflow** and dispatch it
   against the same tag.
4. The DMG is uploaded with `--clobber`, replacing any partial asset.
   The existing draft (and any hand-edited notes) is preserved.

## Version sites kept in sync

Every release moves the three app-version sites together, plus the
src-tauri lockfile:

- `package.json` (`.version`)
- `src-tauri/tauri.conf.json` (`.version`)
- `src-tauri/Cargo.toml` (`[package].version`)
- `src-tauri/Cargo.lock` (refreshed via `cargo update --workspace` in
  `src-tauri/`)

## What is NOT touched by the release workflow

The driver crate is independently versioned. The release workflow does
**not** edit:

- `driver/Cargo.toml` (`[package].version`)
- `driver/Info.plist` (`CFBundleVersion` / `CFBundleShortVersionString`)
- `src-tauri/src/constants.rs` (`MIN_DRIVER_VERSION`)

The first two are the driver's own version; the third is the app's
minimum-driver-version policy. They're bumped **by hand**, never on every app
release (that would push every existing user through an admin-prompted
reinstall for nothing). `src-tauri/src/constants.rs` has a test that fails if
the Cargo.toml and Info.plist versions disagree, or if `MIN_DRIVER_VERSION` is
above the shipped driver.

### Driver fix without an ABI change

1. Bump `driver/Cargo.toml` `[package].version` and both `CFBundleVersion`
   and `CFBundleShortVersionString` in `driver/Info.plist` to the same new
   version (e.g. `1.0.1`).
2. Leave `MIN_DRIVER_VERSION` alone.

Existing users whose installed driver is older than the bundled one get an
optional "Update the Klaar audio driver" prompt on launch, which they can
defer until the next launch.

### Driver ABI change

When you change driver ABI (device UID, ring-buffer layout, property table —
see the `MIN_DRIVER_VERSION` doc-comment):

1. Bump the driver version as above.
2. Set `MIN_DRIVER_VERSION` in `src-tauri/src/constants.rs` to the same
   value.
3. Commit the edits as one change before the next release.

Existing users are then required to update the driver on next launch.
