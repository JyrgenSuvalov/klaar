#!/usr/bin/env bash
# Print the absolute cargo target directory of the crate in <crate-dir>.
#
# Asks cargo rather than assuming `<crate-dir>/target`, so CARGO_TARGET_DIR
# and `build.target-dir` in a cargo config are honoured. Build and staging
# scripts use this to find what cargo actually just built, instead of a
# stale artefact left in the default location.
#
# Usage:
#   scripts/cargo-target-dir.sh <crate-dir>

set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "Usage: $0 <crate-dir>" >&2
  exit 2
fi

cd "$1"
# `plutil` reads JSON, so no jq/python dependency is needed.
cargo metadata --format-version 1 --no-deps \
  | plutil -extract target_directory raw -o - -
