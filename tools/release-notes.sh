#!/bin/sh
# Print the CHANGELOG.md section of a version, without its heading.
#
# The same text becomes the annotated tag message and the GitHub release
# notes, so CHANGELOG.md is the only place release notes are written.
#
# Usage: tools/release-notes.sh [--link] VERSION [CHANGELOG]
#   --link  print the version's link definition (compare URL) instead
#
# Fails if the section is missing or empty.
#
# SPDX-License-Identifier: MIT

set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)

link=0
if [ "${1:-}" = "--link" ]; then
	link=1
	shift
fi
[ $# -ge 1 ] || { echo "usage: $0 [--link] VERSION [CHANGELOG]" >&2; exit 2; }
version=$1
changelog=${2:-$ROOT/CHANGELOG.md}

if [ "$link" -eq 1 ]; then
	url=$(awk -v v="$version" '
		index($0, "[" v "]: ") == 1 { print substr($0, length(v) + 5) }
	' "$changelog")
	[ -n "$url" ] || {
		echo "$changelog: no link definition for [$version]" >&2
		exit 1
	}
	echo "$url"
	exit 0
fi

# From the line after "## [VERSION]" up to the next "## " heading or the
# link definitions, with leading and trailing blank lines removed.
notes=$(awk -v v="$version" '
	/^## / {
		if (in_s) exit
		if (index($0, "## [" v "]") == 1) { in_s = 1; next }
	}
	in_s && /^\[[^]]*\]: / { exit }
	in_s {
		if ($0 ~ /^[ \t]*$/) { blank++; next }
		if (seen) while (blank-- > 0) print ""
		blank = 0
		seen = 1
		print
	}
' "$changelog")

[ -n "$notes" ] || {
	echo "$changelog: no notes for version $version" >&2
	exit 1
}
printf '%s\n' "$notes"
