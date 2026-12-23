#!/usr/bin/env bash
# Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
# No use to design, develop, specify, test, validate, or improve Other Implementations,
# subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
# Text and data mining rights, including for AI training, are reserved under
# Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

# Link rodbus-core's no-panic check with the settings in the environment (RUSTFLAGS and the release
# profile, as the no-panic job in ci.yml sets them) and without tracing, whose formatting can't be
# proven. Then list the linked binary's tests, which starts it without running any, and compare them
# with the harnesses below. Without the listing, a misspelled cfg or a dropped harness module links
# nothing and passes. Then link the canary (rodbus-core/tests/no_panic_canary.rs) the same way, which
# must fail on its known panic: if it links, the check no longer detects panics and the harnesses'
# clean link proves nothing.
#
# usage: RUSTFLAGS="--cfg rodbus_no_panic" CARGO_PROFILE_RELEASE_LTO=thin \
#   CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 .github/scripts/no-panic-check.sh
set -euo pipefail

# sorted as LC_ALL=C sort orders them
expected='no_panic_check::harnesses::client_session_with_unknown_input: test
no_panic_check::harnesses::parsers_with_unknown_input: test
no_panic_check::harnesses::server_session_with_unknown_input: test
no_panic_check::harnesses::writers_with_unknown_input: test'

# a diff means the binary doesn't hold exactly these harnesses; pipefail fails on cargo or sort too
cargo test -p rodbus-core --features std --lib --release \
  -- --list --format terse no_panic_check:: |
  LC_ALL=C sort |
  diff -u <(printf '%s\n' "$expected") -

# the canary must fail to link, and on its own panic rather than for some other reason
log=$(mktemp)
if cargo test -p rodbus-core --features std --release --test no_panic_canary --no-run >"$log" 2>&1; then
  echo "the no-panic canary linked, so the check no longer detects panics" >&2
  exit 1
fi
if ! grep -q 'detected panic in function `canary`' "$log"; then
  cat "$log" >&2
  echo "the no-panic canary failed to link for a reason other than its panic" >&2
  exit 1
fi
