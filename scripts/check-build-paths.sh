#!/usr/bin/env bash
# Checks that a binary names no path of the machine that built it, which
# publishing the binary would publish:
#
#   scripts/check-build-paths.sh <binary>
#
# The paths, each matched as a folder (with its slash):
# - the home folder;
# - Cargo's and rustup's, CARGO_HOME and RUSTUP_HOME, when set (they may be
#   outside the home folder, as in a container);
# - this checkout's own folders, crates/ and target/. Not the checkout
#   itself: a container's short checkout path, such as /src, is part of
#   every Rust path (/rustc/…/library/core/src/…).
#
# The package scripts run it on every binary they package, built here or
# not. Exits 1, with the strings it found, if the binary names any.
set -euo pipefail

if [[ $# -ne 1 || ! -f "$1" ]]; then
	echo "usage: $0 <binary>" >&2
	exit 2
fi
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

patterns=(-e "$ROOT/crates/" -e "$ROOT/target/")
for dir in "${HOME:-}" "${CARGO_HOME:-}" "${RUSTUP_HOME:-}"; do
	dir="${dir%/}"
	# Unset, or the root itself (a home of /): no folder to look for.
	if [[ -n "$dir" ]]; then
		patterns+=(-e "$dir/")
	fi
done

if grep -q -a -F "${patterns[@]}" "$1"; then
	# Whole strings, so the file that recorded its path can be named.
	strings -a "$1" | grep -F "${patterns[@]}" | head -5 >&2 || true
	exit 1
fi
