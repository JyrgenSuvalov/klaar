#!/usr/bin/env bash
# Stage the built driver bundle into src-tauri/resources/Klaar.driver.
#
# That is the only copy this script makes. tauri.conf.json lists
# `resources/Klaar.driver/**/*` as a bundle resource, and tauri-build reads
# that glob in the app's build script: it fails the cargo build when nothing
# matches, and otherwise copies the files to `<target-dir>/<profile>/resources/`,
# where `BaseDirectory::Resource` resolves for `pnpm tauri dev` and
# `cargo run`. The Tauri bundler copies the same files into
# `Klaar.app/Contents/Resources/resources/Klaar.driver` for releases.
#
# So this must run after scripts/build-driver.sh and before any cargo build
# of the app: `pnpm dev:app`, scripts/build-release.sh and CI all do that.
#
# The bundle is copied exactly as build-driver.sh signed it; this script
# only checks the signature, so a bundle that was modified after signing
# fails here instead of being refused by coreaudiod after a reboot.
#
# Fails loudly if the driver bundle doesn't exist — no silent fallback.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC="$("$ROOT/scripts/cargo-target-dir.sh" "$ROOT/driver")/release/Klaar.driver"
DEST="$ROOT/src-tauri/resources/Klaar.driver"

if [[ ! -d "$SRC" ]]; then
  echo "ERROR: driver bundle not found at $SRC" >&2
  echo "       Build it first: scripts/build-driver.sh (pnpm build-driver)" >&2
  exit 1
fi

if ! CODESIGN_OUT="$(codesign --verify --deep --strict "$SRC" 2>&1)"; then
  echo "ERROR: $SRC is not validly signed:" >&2
  echo "$CODESIGN_OUT" | sed 's/^/         /' >&2
  echo "       Rebuild it with scripts/build-driver.sh, which signs it." >&2
  exit 1
fi

mkdir -p "$(dirname "$DEST")"
rm -rf "$DEST"
cp -R "$SRC" "$DEST"
echo "  staged $SRC → $DEST"
