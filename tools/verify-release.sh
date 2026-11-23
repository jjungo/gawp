#!/bin/sh
# Check that a release tag is consistent before it is published.
#
# Usage: tools/verify-release.sh TAG [BRANCH_REF]
#
# - TAG is vMAJOR.MINOR.PATCH and is an annotated tag;
# - the version in Cargo.toml, at TAG, matches it;
# - CHANGELOG.md, at TAG, has notes and a link for that version;
# - the tag message is "gawp TAG", a blank line, then exactly those notes;
# - with BRANCH_REF (e.g. origin/master), TAG is on that branch.
#
# Run by the release workflow, and by tools/release.sh after tagging.
#
# SPDX-License-Identifier: MIT

set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)

[ $# -ge 1 ] || { echo "usage: $0 TAG [BRANCH_REF]" >&2; exit 2; }
tag=$1
branch=${2:-}
version=${tag#v}
fail=0

err() {
	echo "verify-release: $*" >&2
	fail=1
}

cd "$ROOT"

echo "$tag" | grep -Eq '^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$' || {
	echo "verify-release: '$tag' is not vMAJOR.MINOR.PATCH" >&2
	exit 1
}
[ "$(git cat-file -t "refs/tags/$tag" 2>/dev/null)" = tag ] || {
	echo "verify-release: $tag is not an annotated tag" >&2
	exit 1
}

# Check the files as tagged, not the working tree.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
git show "$tag:Cargo.toml" >"$tmp/Cargo.toml"
git show "$tag:CHANGELOG.md" >"$tmp/CHANGELOG.md"

pkg=$(tools/version.sh "$tmp/Cargo.toml") || pkg="?"
[ "$pkg" = "$version" ] ||
	err "Cargo.toml version is $pkg, tag is $tag"

if notes=$(tools/release-notes.sh "$version" "$tmp/CHANGELOG.md"); then
	subject=$(git tag -l --format='%(contents:subject)' "$tag")
	body=$(git tag -l --format='%(contents:body)' "$tag")
	[ "$subject" = "gawp $tag" ] ||
		err "tag subject is '$subject', expected 'gawp $tag'"
	if [ "$body" != "$notes" ]; then
		err "tag message differs from the CHANGELOG.md notes:"
		printf '%s\n' "$notes" >"$tmp/changelog"
		printf '%s\n' "$body" >"$tmp/tag"
		diff -u "$tmp/changelog" "$tmp/tag" >&2 || true
	fi
	tools/release-notes.sh --link "$version" "$tmp/CHANGELOG.md" >/dev/null ||
		fail=1
else
	fail=1
fi

if [ -n "$branch" ]; then
	git merge-base --is-ancestor "$tag" "$branch" ||
		err "$tag is not on $branch"
fi

[ "$fail" -eq 0 ] || exit 1
echo "verify-release: $tag OK"
