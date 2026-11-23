#!/bin/sh
# Prepare a release: bump the version, date the changelog, commit and tag.
#
# Usage: tools/release.sh VERSION      (e.g. 1.2.0, semver MAJOR.MINOR.PATCH)
#
# 1. Sets the version in Cargo.toml and Cargo.lock.
# 2. Turns the "## [Unreleased]" notes of CHANGELOG.md into
#    "## [VERSION] - YYYY-MM-DD", opens a new empty Unreleased section and
#    updates the links.
# 3. Runs the full ./ci.sh on the bumped tree.
# 4. Commits "Release vVERSION" and creates the annotated tag vVERSION,
#    whose message is "gawp vVERSION" followed by the changelog notes.
#
# VERSION must be greater than the Cargo.toml version, except for the
# first release (no version section in CHANGELOG.md yet), which may keep it.
#
# Nothing is pushed. Review with `git show vVERSION`, then:
#     git push --atomic origin master vVERSION
# The release workflow checks the tag, runs CI, builds and publishes.
#
# SPDX-License-Identifier: MIT

set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
MANIFEST=$ROOT/Cargo.toml
LOCKFILE=$ROOT/Cargo.lock
CHANGELOG=$ROOT/CHANGELOG.md
BRANCH=master

# Set once the files are being rewritten, so a failure restores them.
touched=0

die() {
	echo "release: $*" >&2
	[ "$touched" -eq 0 ] || git checkout -- "$MANIFEST" "$LOCKFILE" "$CHANGELOG"
	exit 1
}

# Replace file $1 with the output of the remaining command, run on it.
rewrite() {
	f=$1
	shift
	"$@" "$f" >"$f.tmp" && mv "$f.tmp" "$f"
}

[ $# -eq 1 ] || { echo "usage: $0 VERSION" >&2; exit 2; }
version=${1#v}
tag=v$version

echo "$version" | grep -Eq '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$' ||
	die "'$1' is not a MAJOR.MINOR.PATCH version"

cd "$ROOT"

[ -z "$(git status --porcelain)" ] || die "working tree is not clean"
[ "$(git symbolic-ref --short -q HEAD)" = "$BRANCH" ] ||
	die "not on $BRANCH"
! git rev-parse -q --verify "refs/tags/$tag" >/dev/null ||
	die "tag $tag already exists"

current=$(tools/version.sh)
newest=$(printf '%s\n%s\n' "$current" "$version" | sort -t. -k1,1n -k2,2n -k3,3n |
	tail -n 1)
if grep -Eq '^## \[[0-9]+\.[0-9]+\.[0-9]+\]' "$CHANGELOG"; then
	first=0
else
	first=1
fi
if [ "$newest" != "$version" ] || { [ "$version" = "$current" ] && [ "$first" -eq 0 ]; }; then
	die "$version is not greater than the current version $current"
fi

tools/release-notes.sh Unreleased >/dev/null 2>&1 ||
	die "CHANGELOG.md: nothing under ## [Unreleased]"

touched=1
# Only the first `version` line of [package]; dependencies are untouched.
# shellcheck disable=SC2016 # awk program, not shell expansions.
rewrite "$MANIFEST" awk -v v="$version" '
	/^\[/ { in_pkg = ($0 == "[package]") }
	in_pkg && !done && /^version[ \t]*=/ { print "version = \"" v "\""; done = 1; next }
	{ print }'
[ "$(tools/version.sh)" = "$version" ] || die "failed to bump Cargo.toml"
# gawp's own entry in Cargo.lock; ./ci.sh builds with --locked, so a
# mistake here fails below.
# shellcheck disable=SC2016 # awk program, not shell expansions.
rewrite "$LOCKFILE" awk -v v="$version" '
	$0 == "name = \"gawp\"" { print; want = 1; next }
	want && /^version = / { print "version = \"" v "\""; want = 0; done = 1; next }
	{ print }
	END { if (!done) { print "Cargo.lock: no gawp package" > "/dev/stderr"; exit 1 } }' ||
	die "failed to update Cargo.lock"

# shellcheck disable=SC2016 # awk program, not shell expansions.
# "[Unreleased]: BASE/compare/PREV...HEAD" becomes a compare link from the
# new tag, and the new version gets the PREV...tag link. Before the first
# release the link is "BASE/commits/HEAD" and the version gets
# "BASE/commits/tag".
rewrite "$CHANGELOG" awk -v v="$version" -v tag="$tag" \
	-v date="$(date +%Y-%m-%d)" '
	$0 == "## [Unreleased]" {
		print
		print ""
		print "## [" v "] - " date
		heading = 1
		next
	}
	index($0, "[Unreleased]: ") == 1 && match($0, /\/compare\/.+\.\.\.HEAD$/) {
		base = substr($0, 15, RSTART - 15)
		prev = substr($0, RSTART + 9, RLENGTH - 9 - 7)
		print "[Unreleased]: " base "/compare/" tag "...HEAD"
		print "[" v "]: " base "/compare/" prev "..." tag
		link = 1
		next
	}
	index($0, "[Unreleased]: ") == 1 && match($0, /\/commits\/HEAD$/) {
		base = substr($0, 15, RSTART - 15)
		print "[Unreleased]: " base "/compare/" tag "...HEAD"
		print "[" v "]: " base "/commits/" tag
		link = 1
		next
	}
	{ print }
	END {
		if (!heading) { print "no ## [Unreleased] heading" > "/dev/stderr"; exit 1 }
		if (!link) { print "no [Unreleased]: .../compare/REF...HEAD link" > "/dev/stderr"; exit 1 }
	}'

notes=$(tools/release-notes.sh "$version")

# Check the bumped tree before committing: a failure belongs here, not in
# the release workflow.
log=$(mktemp)
if ! ./ci.sh >"$log" 2>&1; then
	die "CI failed with version $version, see $log"
fi
rm -f "$log"

git add "$MANIFEST" "$LOCKFILE" "$CHANGELOG"
git commit -q -m "Release $tag"
printf 'gawp %s\n\n%s\n' "$tag" "$notes" |
	git tag -a --cleanup=verbatim -F - "$tag"

tools/verify-release.sh "$tag" "$BRANCH"

cat <<EOF

Created commit "Release $tag" and tag $tag. Nothing is pushed.

Review:   git show $tag
Publish:  git push --atomic origin $BRANCH $tag
Undo:     git tag -d $tag && git reset --hard HEAD~1
EOF
