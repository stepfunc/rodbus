#!/usr/bin/env bash
# Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
# No use to design, develop, specify, test, validate, or improve Other Implementations,
# subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
# Text and data mining rights, including for AI training, are reserved under
# Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

# Fail if a public path through which rodbus re-exports rodbus-core exists at the base revision and not
# in the working tree. cargo-semver-checks can't follow a re-export into another crate, so it misses
# one removed; rodbus-core's own API is its semver check's. Both revisions' rustdoc JSON is built with
# the toolchain the working tree pins, so their formats match. Finding none in the working
# tree is a failure, since the check then compared nothing.
#
# usage: .github/scripts/check-core-reexports.sh <base revision>
set -euo pipefail

base="$1"
here="$(cd "$(dirname "$0")" && pwd)"
root="$(git -C "$here" rev-parse --show-toplevel)"
target="$(realpath -m "${CARGO_TARGET_DIR:-$root/target}")/core-reexports"
work="$(mktemp -d)"
trap 'git -C "$root" worktree remove --force "$work/base" 2>/dev/null || true; rm -rf "$work"' EXIT

toolchain="$(sed -n 's/^channel = "\(.*\)"/\1/p' "$root/rust-toolchain.toml")"

# list the re-exports of the checkout at $1, building into $2 with the feature arguments after them
reexports() {
  local checkout="$1" target="$2"
  shift 2
  (cd "$checkout" && RUSTUP_TOOLCHAIN="$toolchain" RUSTC_BOOTSTRAP=1 CARGO_TARGET_DIR="$target" \
    cargo rustdoc --locked -q -p rodbus --lib "$@" -- -Z unstable-options --output-format json)
  python3 "$here/core-reexports.py" "$target/doc/rodbus.json" rodbus_core
}

# compare the two revisions with the feature arguments given
compare() {
  local features="${*:-default features}" removed
  reexports "$work/base" "$target/base" "$@" > "$work/base.txt"
  reexports "$root" "$target/head" "$@" > "$work/head.txt"
  if [ ! -s "$work/head.txt" ]; then
    echo "$features: found no re-exports of rodbus-core: core-reexports.py may not read this toolchain's rustdoc JSON"
    exit 1
  fi

  removed="$(LC_ALL=C comm -23 <(LC_ALL=C sort "$work/base.txt") <(LC_ALL=C sort "$work/head.txt"))"
  echo "$features: $(wc -l < "$work/head.txt") re-exports of rodbus-core, $(wc -l < "$work/base.txt") at the base"
  if [ -n "$removed" ]; then
    echo "$features: re-exports of rodbus-core removed or moved since the base revision:"
    echo "$removed"
    failed=1
  fi
}

git -C "$root" worktree add -q --detach "$work/base" "$base"
failed=0
compare
# on its own, so that a re-export which now needs a feature isn't hidden by the default ones
compare --no-default-features
exit "$failed"
