# GitHub Actions workflows

This directory contains the release automation for Klaar.

## Workflows

### `release-prepare.yml` — version bump PR

- **Trigger:** manual (`workflow_dispatch`) only.
- **Runner:** `ubuntu-latest`.
- **Inputs:** `version` (required, semver like `0.2.0` or `0.2.0-rc.1`, no leading `v`).
- **What it does:**
  1. Validates the `version` input against the semver pattern.
  2. Checks out `main` and ensures neither tag `v<version>` nor branch
     `release/v<version>` already exists.
  3. Bumps the three app-version sites: `package.json`,
     `src-tauri/tauri.conf.json`, and `src-tauri/Cargo.toml`. The driver
     crate (`driver/Cargo.toml`, `driver/Info.plist`,
     `MIN_DRIVER_VERSION`) is intentionally not touched — see
     `docs/releasing.md` for the manual driver-ABI-bump procedure.
  4. Refreshes `src-tauri/Cargo.lock`.
  5. Commits `release: v<version>` to branch `release/v<version>` and
     opens a **draft** PR against `main`. `main` requires the CI checks
     (`ci-must-pass` ruleset), so the bump can't be pushed there directly.

The PR is a draft because `ci.yml` skips drafts, and CI runs on a PR opened
with `GITHUB_TOKEN` would otherwise wait for manual approval. Marking it
ready for review runs CI as you.

Creating PRs with `GITHUB_TOKEN` needs **Settings → Actions → General →
Allow GitHub Actions to create and approve pull requests** turned on.

### `release-tag.yml` — tag + dispatch

- **Trigger:** `push` to `main` that touches `package.json`.
- **Runner:** `ubuntu-latest`.
- **What it does:**
  1. Compares `package.json`'s version before and after the push. If it
     didn't change, or `v<version>` already exists, it stops.
  2. Checks that `tauri.conf.json` and `src-tauri/Cargo.toml` agree.
  3. Creates and pushes annotated tag `v<version>` on the pushed commit.
  4. Dispatches `release.yml` against the tag (tags pushed by the default
     `GITHUB_TOKEN` do not trigger downstream workflows).

It fires for any version bump that lands on `main`, whether it came from
`release-prepare` or from a PR made by hand.

### `release.yml` — build + draft release

- **Trigger:** `workflow_dispatch` and `push` of tags matching `v*`.
- **Runner:** `macos-15` (Apple Silicon).
- **What it does:**
  1. Verifies `package.json.version` matches the tag.
  2. Sets up Node 24 / pnpm and the Rust version pinned in `rust-toolchain.toml` (both Darwin targets).
  3. Runs gates: `pnpm typecheck`, `pnpm lint`, `pnpm test`,
     `cargo test --workspace` in `src-tauri/` and in `driver/`.
  4. Runs `pnpm build:release:universal`.
  5. Creates the GitHub Release as a **draft** with auto-generated notes
     (or leaves an existing draft's notes untouched on re-runs).
  6. Uploads the universal DMG to the release (replacing on re-run via
     `--clobber`) and as a 14-day workflow artifact for debugging.

## Operator flow

1. Open the **Actions** tab on GitHub.
2. Select **release-prepare**, click **Run workflow**, enter the new
   version, and run. It opens a draft PR `release: v<version>`.
3. Open the PR, click **Ready for review**, and wait for CI.
4. Merge the PR. `release-tag` tags the merge commit and dispatches
   `release` for the new tag.
5. Wait for `release` to finish (~10–15 min on `macos-15`).
6. Open the **Releases** tab, find the draft, review the auto-generated
   notes and the attached DMG, then click **Publish release**.

## Manual override paths

- **Re-run a failed build:** the bump commit and tag stay in place if
  `release.yml` fails. Fix the issue, push the fix to `main` (if the fix
  needs to be on the tagged ref, retag), then dispatch `release.yml`
  manually against the tag from the Actions tab. The asset is uploaded
  with `--clobber`, so re-runs replace it cleanly without touching the
  draft's release notes.
- **Bump versions by hand:** open a PR that bumps the three version sites
  and `src-tauri/Cargo.lock`; merging it triggers `release-tag` like a
  `release-prepare` PR. If the tag already exists, `release-tag` skips it:
  dispatch `release.yml` against the existing tag instead. The
  tag-vs-`package.json` consistency check will catch a mismatch.

## What this workflow does not do

- No code-signing or notarization. Klaar ships ad-hoc signed
  (`signingIdentity: "-"` in `tauri.conf.json`); first-launch users see
  Gatekeeper "unidentified developer" warnings.
- No PATs, no Apple secrets, no non-default tokens. Everything uses the
  default `GITHUB_TOKEN`.
- No automatic publishing. Drafts only.
