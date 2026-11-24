# gawp

A fast, read-only, vim-flavoured git browser for the terminal.

gawp never writes to your repository: no staging, no commits, no checkouts.
It is for reading history: browse the branch graph, commits, trees and files at
any revision, diff anything against anything, follow a file across renames, and
blame it line by line.

![Graph, commit and diff; J and K step through the commit's files](assets/demo-diff.gif)

## Install

Static binaries for Linux and macOS are attached to each
[release](https://github.com/jjungo/gawp/releases). Or build from source:

```sh
cargo install --path .
```

## Usage

```sh
gawp                 # the repository containing the current directory
gawp ~/code/linux    # another repository
gawp src/main.rs     # straight into a file's history (follow)
gawp -w              # diffs hide whitespace changes (w toggles)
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
| `/` | in a list: filter where every word must appear (`~word` matches fuzzily); a popup chooses the fields (message, hash, author, refs, path, or diff content, searched live by git); in a diff, file or blame: find |
| `S` | search commits by diff content (`git log -G`) |
| `f` | cycle graph filters |
| `m` then `d` | diff the marked revision against the selection |
| `d` | diff the selection against the working tree |
| `t` | browse the tree at the selection |
| `v` | view the file at that revision |
| `e` / `E` | open the working file / that revision in your editor |
| `F` | follow the selected file's history |
| `b` | blame the selected file: who last changed each line (whitespace changes ignored) |
| `w` | in a diff: hide / show whitespace changes (`git diff -w`), for the next diffs too |
| `y` | copy hash, path or name (OSC 52) |
| `gl` `gr` `gs` `gz` `gw` | graph, refs, status, stashes, worktrees |
| `r` | reload (also automatic every 15 s) |
| `:` | command line: `log`, `diff`, `show`, `tree`, `follow`, `blame`, `search`, `grep`, `filter` |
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

Three optional files in `$XDG_CONFIG_HOME/gawp/` (usually `~/.config/gawp/`),
all `key = value` with `#` comments.

`config`:

```
refresh_interval = 15          # seconds, 0 disables
ignore_whitespace = false      # true: diffs start as with -w (gawp -w does too), w toggles
search_fields    = message hash refs path   # default fields for / (also: author content)
filter.all       = --all       # graph filters, cycled with f, first is the default
filter.mine      = --all --author="Ada Lovelace"
filter.release   = main origin/main --first-parent
```

`keymap` (listing an action replaces its default keys; `?` shows action names):

```
down       = j <down> <C-n>
up         = k <up> <C-p>
next_hunk  = ]c
```

`theme` (styles are `[fg] [on bg] [bold] [italic] [underline] [dim] [reverse]`,
colours are names, `#rrggbb` or 0-255):

```
selection   = on #3b4252 bold
hash        = #b48ead
syn_keyword = lightmagenta bold  # code in file views: syn_comment syn_string syn_keyword
                                 # syn_constant syn_function syn_type
graph       = blue cyan green yellow magenta
border_type = rounded          # plain rounded double thick
layout      = 25 45            # parent and list column widths, percent
```

## Development

```sh
./ci.sh                 # fmt, check, clippy, test, changelog
./ci.sh clippy test     # any subset, in order
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for releasing. Changes are noted in
[CHANGELOG.md](CHANGELOG.md).

## License

MIT
