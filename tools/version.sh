#!/bin/sh
# Print gawp's version, the `version` of the [package] table of Cargo.toml.
#
# Usage: tools/version.sh [CARGO_TOML]
#
# SPDX-License-Identifier: MIT

set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)

awk '
	/^\[/ { in_pkg = ($0 == "[package]"); next }
	in_pkg && /^version[ \t]*=/ {
		v = $0
		sub(/^version[ \t]*=[ \t]*"/, "", v)
		sub(/".*$/, "", v)
		print v
		found = 1
		exit
	}
	END {
		if (!found) {
			print "Cargo.toml: no [package] version" > "/dev/stderr"
			exit 1
		}
	}
' "${1:-$ROOT/Cargo.toml}"
