#!/usr/bin/env bash
# Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
# No use to design, develop, specify, test, validate, or improve Other Implementations,
# subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
# Text and data mining rights, including for AI training, are reserved under
# Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

# Fail if crates.io has the version of rodbus-core in the working tree, but with other contents. The
# release would then skip publishing the core, and the published rodbus would use the old one while
# the bindings, built from the working tree, use the new one. A version crates.io doesn't have
# passes. A failed request or download is an error, not a pass.
#
# CRATES_IO overrides the registry's address, to test this script.
#
# usage: .github/scripts/check-core-release.sh
set -euo pipefail

cd "$(dirname "$0")/../.."

metadata="$(cargo metadata --no-deps --format-version 1)"
version="$(jq -er '.packages[] | select(.name == "rodbus-core") | .version' <<< "$metadata")"
target="$(jq -er .target_directory <<< "$metadata")"
name="rodbus-core-$version"
url="${CRATES_IO:-https://crates.io}/api/v1/crates/rodbus-core/$version"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

get() {
  curl -sSL --retry 5 --retry-all-errors -A "stepfunc/rodbus release workflow" "$@"
}

status="$(get -o /dev/null -w "%{http_code}" "$url")"
case "$status" in
  200) ;;
  404)
    echo "$name isn't on crates.io yet, so the release publishes it"
    exit 0
    ;;
  *)
    echo "crates.io returned HTTP $status for $name" >&2
    exit 1
    ;;
esac

get --fail -o "$work/published.crate" "$url/download"
cargo package -p rodbus-core --no-verify --locked

mkdir "$work/published" "$work/candidate"
tar -xzf "$work/published.crate" -C "$work/published"
tar -xzf "$target/package/$name.crate" -C "$work/candidate"

# the commit it was packaged from, and the dependencies its own tests ran with, may differ
if ! diff -r -x .cargo_vcs_info.json -x Cargo.lock "$work/published/$name" "$work/candidate/$name"; then
  echo "rodbus-core changed since $version was published: raise its version (see RELEASE.md)" >&2
  exit 1
fi
echo "$name is on crates.io with the same contents"
