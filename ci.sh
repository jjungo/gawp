#!/bin/sh
# Local CI driver for gawp.
#
# SPDX-License-Identifier: MIT

set -eu

# `git rebase -x` and hooks export GIT_DIR and the like: the tests would then
# run git on that repository instead of their scratch ones.
# shellcheck disable=SC2046 # one name per word
unset $(git rev-parse --local-env-vars 2>/dev/null)

ROOT=$(cd "$(dirname "$0")" && pwd)
LOG_DIR="$ROOT/target/ci-logs"
CARGO=${CARGO:-cargo}
STEPS=""
VERBOSE=0

usage() {
	cat <<USAGE
Usage: $0 [-v] [step...]

Steps (default: all, in this order):
  fmt     rustfmt check (cargo fmt --check)
  check   type-check every target (cargo check --all-targets)
  clippy  lints, warnings are errors
  test    unit and integration tests
  changelog
          CHANGELOG.md has an Unreleased section and, once a version is
          released, notes for the version in Cargo.toml
  deny    dependency licences, RustSec advisories and sources (needs
          cargo-deny and network access; not run by default)

By default each step prints one line, ok or FAIL; the output of a step
goes to target/ci-logs/STEP.log and is printed only if the step fails.
The run stops at the first failing step.

Options:
  -v, --verbose  stream every step's output instead of logging it
  -h, --help     show this help

Steps run in the order given. Set CARGO to choose the cargo binary.
USAGE
}

step_fmt() {
	"$CARGO" fmt --all --check
}

step_check() {
	"$CARGO" check --all-targets --locked
}

step_clippy() {
	"$CARGO" clippy --all-targets --locked -- -D warnings
}

step_test() {
	"$CARGO" test --locked
}

step_changelog() {
	grep -qx '## \[Unreleased\]' "$ROOT/CHANGELOG.md" || {
		echo "CHANGELOG.md: no '## [Unreleased]' section" >&2
		return 1
	}
	# Nothing released yet: the Cargo.toml version has no section to check.
	grep -Eq '^## \[[0-9]+\.[0-9]+\.[0-9]+\]' "$ROOT/CHANGELOG.md" || return 0
	"$ROOT/tools/release-notes.sh" "$("$ROOT/tools/version.sh")" >/dev/null
}

step_deny() {
	"$CARGO" deny check licenses advisories sources
}

# run_step NAME: run step_NAME, report ok/FAIL; return its status.
run_step() {
	start=$(date +%s)
	if [ "$VERBOSE" -eq 1 ]; then
		echo "==> $1"
		if "step_$1"; then rc=0; else rc=$?; fi
		printf '==> %s: ' "$1"
	else
		log="$LOG_DIR/$1.log"
		printf '%-10s ' "$1"
		if "step_$1" >"$log" 2>&1; then rc=0; else rc=$?; fi
	fi
	secs=$(($(date +%s) - start))
	if [ "$rc" -eq 0 ]; then
		echo "ok (${secs}s)"
		return 0
	fi
	echo "FAIL (${secs}s, exit $rc)"
	if [ "$VERBOSE" -eq 0 ]; then
		echo "---- $log ----"
		cat "$log"
		echo "---- end of $log ----"
	fi
	return "$rc"
}

while [ $# -gt 0 ]; do
	case $1 in
	-v | --verbose)
		VERBOSE=1
		shift
		;;
	-h | --help)
		usage
		exit 0
		;;
	fmt | check | clippy | test | changelog | deny)
		STEPS="$STEPS $1"
		shift
		;;
	*)
		echo "unknown argument: $1" >&2
		usage >&2
		exit 2
		;;
	esac
done

[ -n "$STEPS" ] || STEPS="fmt check clippy test changelog"

command -v "$CARGO" >/dev/null 2>&1 || {
	echo "$CARGO: not found (set CARGO)" >&2
	exit 127
}

cd "$ROOT"
[ "$VERBOSE" -eq 1 ] || mkdir -p "$LOG_DIR"

for s in $STEPS; do
	run_step "$s" || exit 1
done

echo "CI OK:$STEPS"
