# Contributing

## Checks

```sh
./ci.sh                 # fmt, check, clippy, test, changelog
./ci.sh clippy test     # any subset, in order
./ci.sh deny            # dependency licences and advisories
```

All steps must pass before a commit; GitHub runs the same steps. The
`deny` step needs [cargo-deny](https://github.com/EmbarkStudios/cargo-deny)
(`cargo install --locked cargo-deny`) and network access, so it only runs
when named; GitHub runs it on every push, which is where a new advisory
against an existing dependency shows up.

## Releasing

gawp follows [Semantic Versioning](https://semver.org/). The version is
defined once, in `Cargo.toml`, and is what the key bar and `--version`
show; `tools/verify-release.sh` checks that it matches the tag.

Release notes are written once, in [CHANGELOG.md](CHANGELOG.md)
([Keep a Changelog](https://keepachangelog.com/en/1.1.0/) format): each
user-visible change adds a line under `## [Unreleased]` in the same
commit. The same notes become the annotated tag message and the GitHub
release notes.

```sh
tools/release.sh X.Y.Z          # on a clean, up-to-date master
git show vX.Y.Z                 # review the commit, tag and notes
git push --atomic origin master vX.Y.Z
```

`tools/release.sh` bumps `Cargo.toml` and `Cargo.lock`, turns the
Unreleased notes into a dated `## [X.Y.Z]` section, updates the links,
runs `./ci.sh`, commits `Release vX.Y.Z` and creates the annotated tag
`vX.Y.Z`. It pushes nothing; to undo before pushing:
`git tag -d vX.Y.Z && git reset --hard HEAD~1`.

Pushing the tag runs `.github/workflows/release.yml`:

1. `tools/verify-release.sh` checks that the tag is an annotated
   `vMAJOR.MINOR.PATCH` tag on `master`, that it matches the `Cargo.toml`
   version, and that its message is exactly the changelog notes.
2. The full CI runs on the tagged commit, while static binaries are built
   for Linux (x86_64, aarch64, musl) and macOS (x86_64, aarch64). Each
   build must report exactly the tag as its version.
3. The GitHub release `vX.Y.Z` is created with the changelog notes, a
   `gawp-X.Y.Z-TARGET.tar.gz` per target and `SHA256SUMS`.

The `changelog` CI step keeps `CHANGELOG.md` in shape between releases:
it needs an Unreleased section and, once a version is released, notes for
the version in `Cargo.toml`.
