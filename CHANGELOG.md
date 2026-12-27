# Changelog

All notable changes to this project are documented in this file.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.7.0] - 2026-12-27

### Added

- Split diffs, the old version on the left and the new one on the right:
  `s` in a diff (the `split_diff` action), `--split` on the command line
  or `split_diff = true` in the config file. Diffs stay unified by
  default, and so does a merge's combined diff. With `W` too, the
  changed words of each side are coloured, without `[-…-]` and `{+…+}`.
- Word diffs, as `git diff --word-diff`: `W` in a diff (the `word_diff`
  action), `--word-diff` on the command line or `word_diff = true` in
  the config file show each change as `[-removed-]{+added+}` in the new
  text, so a reworded paragraph wrapped anew shows only the words that
  changed. `diff_del_word` and `diff_add_word` style them, now plain red
  and green. A run of lines over 16 KiB shows whole, removed then added,
  without word matching.
- `Y` (the `yank_commit` action) copies the short hash of the commit in
  context: the one the selected file, the open commit or its diff
  belongs to. A comparison of two revisions has none to copy.

### Changed

- Line diffs no longer highlight the changed words of a removed line
  and the added line paired with it; word diffs show them instead.
- `y` on a commit or a blame line copies its short hash instead of the
  full one: as long as shown, longer where that is needed to stay
  unique, so git can always resolve it.

### Fixed

- A file whose mode alone changed (made executable with `chmod +x`, its
  content changed or not) is listed as modified, `M`, as git lists it,
  not as a change of type, `T`: in a commit, a file's history, the
  staged changes and a comparison with the working tree. `T` is kept for
  a file that becomes a symbolic link or a submodule, or the reverse.
- With whitespace changes hidden (`w`), the unchanged lines of a diff are
  those of the new version, as with `git diff -w`, not the old one.
- `y` reaches the system clipboard in terminals that ignore OSC 52
  (GNOME Terminal and other VTE-based ones) and under a tmux that drops
  it: gawp sets the clipboard through X11, Wayland, macOS or Windows,
  and falls back to OSC 52 only without a display (over ssh).
- A commit with a long message no longer jumps down to its first file
  when opened with `l`, and no longer comes back from a diff scrolled
  elsewhere: it stays where the message was being read.
- A diff that cannot be read (a missing object, a stash or revision
  that is gone) says why in its pane instead of showing nothing.
- After `gg`, `n`, `N` and a find in a blame bring the selected line on
  screen, and so does `c` in a log that got new commits. The view stayed
  where it was, which could also crash gawp.
- Reading a commit message longer than the screen no longer highlights
  its last row on screen as if it were the selected file.
- `W`, `w`, `+` and `-` keep the current match of a find, instead of
  going to another one when the number of matches changes.
- `W`, `w`, `+` and `-` keep the place in a long run of removed lines (a
  deleted file) instead of jumping back to its first line.
- Comparing a revision with the working tree (`d` on a commit,
  `:diff REV`) no longer holds gawp for seconds when thousands of files
  differ, nor keeps a core busy while that comparison stays open.

## [0.6.1] - 2026-11-29

### Changed

- The README installs from crates.io with `cargo install gawp`.

## [0.6.0] - 2026-11-29

### Added

- A merge commit shows what it resolved by hand: a `✱ resolution` entry
  opens its combined diff (`git show --cc`), the files where the merge
  took neither side as it was (a conflict resolution, an edit made in the
  merge itself), with one `+`/`-` column per parent. Those files are
  marked `●` in the list. A merge with nothing of the kind says so.
- Diffs show more or less context: `+` and `-` add or remove a line of it
  (`10+` ten), like `git diff -U<n>`, and the next diffs keep it. The line
  at the top of the screen stays there. `gawp -U N` or `context = N` in
  the config sets the starting size.
- In a diff, the words that changed between a removed line and the added
  line that replaced it stand out (new styles `diff_add_word` and
  `diff_del_word`).
- The search popup (`/`) on a graph can search whole commit messages, not
  just subjects: the new `body` field greps them with `git log -i --grep`
  once typing pauses, and the results replace the list, like diff content.
  A commit opened from them highlights the matches in its message.
- Diffing two commits with `m` and `d` also lists the commits between
  them (`git log A..B`; for commits on separate branches, those of both
  sides, `A...B`), beside the files that differ: `h` from the files
  moves into that log, where each commit previews as the selection moves,
  and `l` goes back to the files. The older commit comes first,
  whichever of the two was marked.
- The log of an annotated tag starts with the tag itself, as `git show`
  prints it: name, tagger, date and the whole message, where release
  notes often are. Its preview in the refs view shows them straight away.
  A tag of a tree or a blob shows just the tag instead of failing.

### Fixed

- A commit without files (an empty commit) scrolls its message with
  `j`/`k` and the other moves; it was stuck on the first screen.
- The revision marked with `m` stays in line with the rows around it:
  its `◆` pushed the row one column to the right.

## [0.5.2] - 2026-11-26

### Added

- The README discloses that gawp was written with AI assistance.

## [0.5.1] - 2026-11-26

### Added

- crates.io metadata and a minimum Rust version (1.95).
- Dependency licence and advisory checks (`./ci.sh deny`).

### Changed

- The published crate ships only what it needs.
- The version shown comes from `Cargo.toml`, not `git describe`.

## [0.5.0] - 2026-11-26

### Added

- A commit message wraps to the width of its pane instead of being cut
  at the border, and rewraps when the pane or the terminal changes size.
- Pane layouts: `L` cycles between `columns` (parent, list and preview
  side by side, as before), `stacked` (the preview below the list at full
  width), `compact` (the focused list alone, without borders, for small
  terminals) and `sidebar` (parent above the list, a big preview on the
  right). `:layout NAME` picks one; `gawp --layout NAME` or
  `layout = "NAME"` in the config file sets the one to start with.

### Changed

- gawp reads repositories in process with gitoxide instead of running
  `git`: `git` no longer needs to be installed. On the Linux kernel
  (1.5 million commits), the `--all` graph shows its first commits after
  0.2 s instead of 2.4 s and all of them after 8 s instead of 37 s, a
  file's history takes 4 to 5 s instead of 7 to 11 s, and a diff content
  search (`-G`) runs on every core, 3 to 6 times faster.
- Graph filters and `:log` take a set of `git log` arguments (listed in
  `docs/configuration.md`) and refuse others instead of passing them on.
  A graph filtered by author, message, date, `-G` or path is a plain column.
- Blame no longer ignores whitespace changes.

### Fixed

- A commit message longer than the screen can be read in full: `k` on
  the first file scrolls up through the message, `j` scrolls back down to
  the files, and `gg` goes to the top of the commit.
- A screen opened by a command from the views column (`:log`, `:diff`,
  `:show`…) no longer takes the place of the selected view: after `h`,
  `l` or `gl` opened it again instead of the graph.
- Opening a file of a merge commit shows its diff against the first
  parent; it was empty.

## [0.4.0] - 2026-11-25

### Added

- A commit opened from a diff content search (`S`, or `/` with diff
  content) marks its files that match the pattern with `●`, and lists
  first a `/PATTERN` entry that opens the diff of the matching files
  alone. In those diffs and in the diff of a matching file, the pattern is
  already found: `n`/`N` step through it.

## [0.3.0] - 2026-11-24

### Added

- Blame: `b` shows who last changed each line of the selected file (or
  `:blame PATH [REV]`), with the commit, author and age beside each run of
  lines. `l` opens the line's commit on the blamed file, `p` blames the
  file as it was before that commit, `n`/`N` jump between commits and `/`
  finds in the text.
  Whitespace changes are ignored.
- Diffs can hide whitespace changes (`git diff -w`): `w` toggles it in a
  diff, and it stays for the next diffs. `gawp -w` or
  `ignore_whitespace = true` in the config starts with them hidden. A file
  that only changed whitespace says so.

### Changed

- The configuration is one TOML file, `~/.config/gawp/config.toml`, with
  `[filters]`, `[keymap]` and `[theme]` sections; the `config`, `keymap`
  and `theme` files are no longer read (gawp warns if it finds them).
  Filter arguments are arrays (`mine = ["--all", "--author=Ada L"]`), so
  they need no shell quoting, and comments can follow a value. A bad
  setting is still skipped with a warning; a TOML syntax error ignores
  the file. The schema is in docs/configuration.md.

## [0.2.1] - 2026-11-24

### Changed

- Dependencies updated to their latest patch releases.

## [0.2.0] - 2026-11-24

### Changed

- The graph view starts at full width, without a preview column. `l`
  shows the selected commit beside it, `l` again opens the commit, and `h`
  closes the preview.
- Control characters in repository text are no longer shown as symbols
  (`␛`, `␇`, …); they are dropped (ratatui 0.30).
- A path search in a tree finds files and directories at any depth below
  it, not only in the open directory.

### Fixed

- The `●` and `◆` symbols in branch and tag labels no longer overlap the
  name in fonts that draw them wide.
- No crash when a terminal is too small to show a single row.

## [0.1.0] - 2026-11-24

Initial release.

### Added
- Read-only git browser: gawp never stages, commits, checks out or takes
  git's optional locks.
- Miller-column navigation with a live preview of what `l` opens: branch
  graph, refs, commits, diffs, trees and files at any revision, status,
  stashes and worktrees.
- Diff any two revisions (`m` then `d`), or a revision against the
  working tree (`d`); hunk and file navigation in diffs.
- Follow a file's history across renames (`F`, or `gawp PATH`).
- Filtering with smart-case fuzzy matching, find in diffs and files, and
  search by diff content (`git log -G`).
- Graph filters cycled with `f`, configurable in `~/.config/gawp/config`.
- Syntax highlighting in file views.
- Open the working file or a revision in your editor (`e`/`E`), and copy
  hashes, paths and names over OSC 52 (`y`).
- `:` command line and `?` help listing every key and command.
- Configurable keymap and theme, in `~/.config/gawp/keymap` and
  `~/.config/gawp/theme`.
- The `git describe` version is shown in the key bar.

[Unreleased]: https://github.com/jjungo/gawp/compare/v0.7.0...HEAD
[0.7.0]: https://github.com/jjungo/gawp/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/jjungo/gawp/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/jjungo/gawp/compare/v0.5.2...v0.6.0
[0.5.2]: https://github.com/jjungo/gawp/compare/v0.5.1...v0.5.2
[0.5.1]: https://github.com/jjungo/gawp/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/jjungo/gawp/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/jjungo/gawp/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/jjungo/gawp/compare/v0.2.1...v0.3.0
[0.2.1]: https://github.com/jjungo/gawp/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/jjungo/gawp/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/jjungo/gawp/commits/v0.1.0
