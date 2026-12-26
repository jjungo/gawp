# gawp

A fast, read-only, vim-flavoured git browser for the terminal.

gawp never writes to your repository: no staging, no commits, no checkouts.
It is for reading history: browse the branch graph, commits, trees and files at
any revision, diff anything against anything, follow a file across renames, and
blame it line by line.

![Graph, commit and diff; J and K step through the commit's files](assets/demo-diff.gif)

## Install

Static binaries for Linux and macOS are attached to each
[release](https://github.com/jjungo/gawp/releases). Or install from
[crates.io](https://crates.io/crates/gawp):

```sh
cargo install gawp
```

Or build from a clone:

```sh
cargo install --path .
```

## Usage

```sh
gawp                 # the repository containing the current directory
gawp ~/code/linux    # another repository
gawp src/main.rs     # straight into a file's history (follow)
gawp -w              # diffs hide whitespace changes (w toggles)
gawp -U 10           # diffs with 10 lines of context (+ and - change it)
gawp --word-diff     # word diffs, [-removed-]{+added+} (W toggles)
gawp --split         # split diffs, old on the left, new on the right (s toggles)
gawp -L compact      # start in another pane layout (L cycles them)
```

## Navigation

Everything is a column. `j`/`k` move, `l` opens the selection, `h` goes back.
The column on the right previews what `l` would open; the graph starts at
full width, and its first `l` shows that preview:

```
views → graph → commit → diff
        refs → log of a ref → commit → diff
        tree → directory → file at a revision
        status / stashes / worktrees → diff
```

| keys | action |
|------|--------|
| `j` `k`, `5j`, `gg` `G`, `C-d` `C-u` | move |
| `l` / `h` | open / back |
| `J` `K` | scroll the preview; in a diff, next/previous file |
| `p` `c` | in a log: parent / child commit (`3p`: three parents back); in a file's history: older / newer change; in a blame: blame the file as it was before the line's commit |
| `n` `N` | next/previous hunk (`p` too, in a diff); in a blame, next/previous commit; after a find, next/previous match |
| `/` | in a list: filter where every word must appear (`~word` matches fuzzily); a popup chooses the fields (message, hash, author, refs, path, or diff content, searched live); in a diff, file or blame: find |
| `S` | search commits by diff content (`git log -G`); a commit found this way marks its matching files and opens the diff of them alone, with the pattern found |
| `f` | cycle graph filters |
| `m` then `d` | diff the marked revision and the selection, the older one first; the commits between them (`git log A..B`) show beside the files |
| `d` | diff the selection against the working tree |
| `t` | browse the tree at the selection |
| `v` | view the file at that revision |
| `e` / `E` | open the working file / that revision in your editor |
| `F` | follow the selected file's history |
| `b` | blame the selected file: who last changed each line (whitespace changes ignored) |
| `w` | in a diff: hide / show whitespace changes (`git diff -w`), for the next diffs too |
| `W` | in a diff: word diff on / off (`git diff --word-diff`: `[-removed-]{+added+}` in the new text; in a split diff, by colour on each side), for the next diffs too |
| `s` | in a diff: split it, the old version on the left and the new one on the right, or show it unified, for the next diffs too |
| `+` `-` | in a diff: one more / one less line of context (`git diff -U<n>`; `5+` adds five), for the next diffs too |
| `y` | copy the selection to the system clipboard (OSC 52 over ssh): a commit's short hash, a file's path, a ref's name |
| `Y` | copy the short hash of the commit in context: the one the selected file, the open commit or its diff belongs to |
| `gl` `gr` `gs` `gz` `gw` | graph, refs, status, stashes, worktrees |
| `r` | reload (also automatic every 15 s) |
| `L` | next pane layout: `columns` (side by side), `stacked` (preview below), `compact` (one pane, for small terminals), `sidebar` (big preview on the right) |
| `:` | command line: `log`, `diff`, `show`, `tree`, `follow`, `blame`, `search`, `grep`, `filter`, `layout` |
| `?` | every key and command |

Find a file in the tree at any depth, open it at that commit, follow its
history, and open an older version in your editor (`t`, `/`, `l`, `F`, `E`):

![Tree path search, file at a commit, follow](assets/demo-follow.gif)

Mark a revision, then diff another against it (`m`, `d`):

![Mark a revision and diff against it](assets/demo-mark.gif)

## Editor

`e` and `E` pick the editor: `$GIT_EDITOR`, then `core.editor` from your git
config, then `$VISUAL`, then `$EDITOR`, then `vi`.

## Configuration

gawp reads one optional file, `~/.config/gawp/config.toml` (or
`$XDG_CONFIG_HOME/gawp/config.toml`). Its schema is in
[docs/configuration.md](docs/configuration.md).

## How it was built

Written with heavy AI assistance (Claude).

## Development

```sh
./ci.sh                 # fmt, check, clippy, test, changelog
./ci.sh clippy test     # any subset, in order
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for releasing. Changes are noted in
[CHANGELOG.md](CHANGELOG.md).

## License

MIT
