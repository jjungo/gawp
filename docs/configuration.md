# Configuration

gawp reads one optional [TOML](https://toml.io) file,
`$XDG_CONFIG_HOME/gawp/config.toml` (usually `~/.config/gawp/config.toml`),
at startup. Every setting is optional; a bad one is skipped with a warning
on the status line.

## Schema

Every setting, with its default:

```toml
refresh_interval  = 15                                    # integer: seconds between reloads, 0 disables
ignore_whitespace = false                                 # boolean: diffs start as with -w (w toggles)
context           = 3                                     # integer: lines of context in diffs, as -U (+ and - change it)
word_diff         = false                                 # boolean: diffs start as with --word-diff (W toggles)
split_diff        = false                                 # boolean: diffs start split, old on the left, new on the right (s toggles)
search_fields     = ["message", "hash", "refs", "path"]   # array of fields: what / looks at
layout            = "columns"                             # pane arrangement at startup, see below (L cycles)

[filters]                    # NAME = array of git log arguments (see below); f cycles them in order,
all          = ["--all"]     # the first is the default. Any entry replaces all four defaults.
local        = ["--branches", "--tags", "HEAD"]
head         = ["HEAD"]
first-parent = ["--first-parent", "HEAD"]

[keymap]                     # ACTION = "KEY" or ["KEY", ...]; replaces the action's default keys,
down = ["j", "<down>"]       # [] unbinds. One entry per action, see below.

[theme]                      # STYLE = "[fg] [on bg] [bold] [italic] [underline] [dim] [reverse]"
selection   = "white on blue bold"    # one entry per style, see below
graph       = ["blue", "cyan", "green", "yellow", "magenta",
               "lightblue", "lightcyan", "lightgreen", "lightmagenta", "red"]   # lane colours
border_type = "rounded"                       # plain | rounded | double | thick
layout      = { parent = 25, list = 45 }      # widths of the columns layout in %: each >= 5, sum < 95
```

## `layout`

How the screen shows the level you came from (parent), the focused one and
the preview of what `l` would open. `L` cycles through them in this order,
`:layout NAME` picks one, and `gawp --layout NAME` overrides the config file.
Not to be confused with `[theme] layout`, the column widths of `columns`.

| layout    | arrangement                                                                           |
|-----------|---------------------------------------------------------------------------------------|
| `columns` | parent, focus and preview side by side (the default; widths from `[theme] layout`)    |
| `stacked` | focus on top, preview below at full width, no parent: tall terminals, long lines      |
| `compact` | the focus alone, borderless, its title in the header: small terminals                 |
| `sidebar` | parent above focus in a left column, a big preview on the right: reviewing diffs      |

## `[filters]` and `:log` arguments

Filters and `:log` take these `git log` arguments; anything else is refused with an error:

- revisions: `REV`, `^REV`, `A..B`, `A...B`; `--all`, `--branches[=GLOB]`, `--tags[=GLOB]`,
  `--remotes[=GLOB]`, `--glob=GLOB`; HEAD when none is given. After `--end-of-options`,
  everything up to `--` is a revision.
- `--first-parent`, `--no-merges`, `--merges`, `-n N` / `--max-count=N` / `-N`, `--skip=N`
- `--author=RE`, `--committer=RE`, `--grep=RE`, `--all-match`, `--invert-grep`, `-i`, `-E`, `-F`
- `--since=DATE`, `--after=DATE`, `--until=DATE`, `--before=DATE`
- `-G RE`: commits whose diff adds or removes a line matching `RE`
- `-- PATH…`: commits that change these files or directories
- accepted and ignored: `--topo-order`, `--date-order`, `--author-date-order`, `--graph`,
  `--decorate`

Regexes use Rust's `regex` syntax, close to git's extended regexes (no backreferences). With a
filter that leaves commits out (author, message, date, merges, `-G`, paths), the graph is drawn
as a plain column: its lanes would not join. Paths filter without git's history simplification:
side branches whose changes a merge dropped are listed too.

## `search_fields`

| field     | matches                                                         |
|-----------|-----------------------------------------------------------------|
| `message` | commit and stash subjects                                       |
| `body`    | whole commit messages, searched by `git log -i --grep` on enter |
| `hash`    | commit hashes                                                   |
| `author`  | author names                                                    |
| `refs`    | branch, tag and upstream names                                  |
| `path`    | file paths                                                      |
| `content` | diff content, searched by `git log -G` on enter                 |

`body` and `content` are offered on graphs only, and one at a time: git
searches the log for them and the results replace the list.

## `[keymap]`

Keys use vim notation: characters stand for themselves (`"j"`, `"G"`,
`"#"`), sequences are written together (`"gg"`, `"]c"`), named keys go in
angle brackets with optional `C-` (control), `A-`/`M-` (alt) and `S-`
(shift) modifiers: `<space>` `<cr>` `<esc>` `<tab>` `<S-tab>` `<bs>`
`<del>` `<up>` `<down>` `<left>` `<right>` `<home>` `<end>` `<pgup>`
`<pgdown>` `<f1>`…`<f12>` `<lt>` `<gt>`, e.g. `"<C-d>"`, `"<A-left>"`.

| action           | default keys                 | does                                      |
|------------------|------------------------------|-------------------------------------------|
| `down`           | `j` `<down>`                 | move down                                 |
| `up`             | `k` `<up>`                   | move up                                   |
| `open`           | `l` `<right>` `<cr>`         | open the selection                        |
| `back`           | `h` `<left>` `<bs>` `<esc>`  | go back / clear filter                    |
| `top`            | `gg` `<home>`                | go to the top                             |
| `bottom`         | `G` `<end>`                  | go to the bottom                          |
| `half_down`      | `<C-d>`                      | half a page down                          |
| `half_up`        | `<C-u>`                      | half a page up                            |
| `page_down`      | `<C-f>` `<pgdown>`           | a page down                               |
| `page_up`        | `<C-b>` `<pgup>`             | a page up                                 |
| `preview_down`   | `J`                          | scroll preview / next file                |
| `preview_up`     | `K`                          | scroll preview / previous file            |
| `next_hunk`      | `n` `}` `]c`                 | next hunk / match                         |
| `prev_hunk`      | `N` `{` `[c`                 | previous hunk / match                     |
| `parent`         | `p`                          | parent commit (in a diff: previous hunk)  |
| `child`          | `c`                          | child commit                              |
| `search`         | `/`                          | filter a list / find in text              |
| `command`        | `:`                          | command line                              |
| `search_content` | `S`                          | search commits by diff content            |
| `cycle_filter`   | `f`                          | next graph filter                         |
| `mark`           | `m`                          | mark / unmark revision as diff base       |
| `diff`           | `d`                          | diff vs mark (older first) or worktree    |
| `tree`           | `t`                          | browse the tree at the selection          |
| `view_file`      | `v`                          | view the file at that revision            |
| `edit`           | `e`                          | open the working file in your editor      |
| `edit_rev`       | `E`                          | open that revision in your editor         |
| `follow`         | `F`                          | history of the selected file              |
| `blame`          | `b`                          | who changed each line of the file         |
| `whitespace`     | `w`                          | in a diff: hide / show whitespace changes |
| `word_diff`      | `W`                          | in a diff: word diff on / off             |
| `split_diff`     | `s`                          | in a diff: split / unified diff           |
| `more_context`   | `+`                          | in a diff: more lines of context          |
| `less_context`   | `-`                          | in a diff: fewer lines of context         |
| `yank`           | `y`                          | copy short hash / path / name             |
| `yank_commit`    | `Y`                          | copy short hash of the commit in context  |
| `refresh`        | `r` `R` `<C-l>`              | reload from git                           |
| `layout`         | `L`                          | next pane layout                          |
| `go_graph`       | `gl`                         | go to the graph                           |
| `go_refs`        | `gr`                         | go to branches and tags                   |
| `go_status`      | `gs`                         | go to working tree status                 |
| `go_stashes`     | `gz`                         | go to stashes                             |
| `go_worktrees`   | `gw`                         | go to worktrees                           |
| `help`           | `?`                          | show key bindings                         |
| `quit`           | `q`                          | quit                                      |

## `[theme]`

Colours are ANSI names (`black` `red` `green` `yellow` `blue` `magenta`
`cyan` `gray` `darkgray` `lightred` `lightgreen` `lightyellow` `lightblue`
`lightmagenta` `lightcyan` `white`, or `reset`), a 256-colour index
(`0`–`255`) or `#rrggbb`. A style replaces the default entirely;
`""` is plain text.

| style           | default                | used for                                        |
|-----------------|------------------------|-------------------------------------------------|
| `border`        | `darkgray`             | unfocused column borders                        |
| `border_focus`  | `blue`                 | focused column and popup borders                |
| `title`         | `gray`                 | unfocused column titles, breadcrumb             |
| `title_focus`   | `blue bold`            | focused column title, repository name           |
| `selection`     | `white on blue bold`   | selected row in the focused column              |
| `selection_dim` | `white on darkgray`    | selected row in other columns                   |
| `header`        | `""`                   | top line                                        |
| `header_app`    | `black on blue bold`   | the "gawp" badge                                |
| `keys`          | `cyan bold`            | keys in the help screen and hint bar            |
| `hint`          | `darkgray`             | hint bar text                                   |
| `info`          | `green`                | status-line messages                            |
| `error`         | `red bold`             | errors and warnings                             |
| `prompt`        | `yellow bold`          | `/` and `:` prompts, active filter              |
| `dim`           | `darkgray`             | secondary text                                  |
| `section`       | `cyan bold`            | section headers                                 |
| `mark`          | `lightyellow bold`     | the marked revision                             |
| `hash`          | `magenta`              | commit hashes                                   |
| `date`          | `lightcyan`            | dates and ages                                  |
| `author`        | `green`                | author names                                    |
| `subject`       | `""`                   | commit subjects                                 |
| `message`       | `white bold`           | first line of a commit message                  |
| `head`          | `green bold`           | checked-out branch, current worktree            |
| `branch`        | `yellow bold`          | local branches                                  |
| `remote`        | `red`                  | remote branches, detached HEAD                  |
| `tag`           | `lightmagenta bold`    | tags                                            |
| `track`         | `yellow`               | ahead/behind counts                             |
| `dir`           | `blue bold`            | directories                                     |
| `file`          | `""`                   | file names                                      |
| `added`         | `lightgreen`           | status `A`                                      |
| `modified`      | `yellow`               | status `M` and others                           |
| `deleted`       | `lightred`             | status `D`                                      |
| `renamed`       | `lightmagenta`         | status `R`, `C`                                 |
| `untracked`     | `red`                  | status `?`, unstaged/untracked headers          |
| `conflict`      | `magenta bold`         | status `U`                                      |
| `staged`        | `green`                | staged header                                   |
| `diff_add`      | `green`                | added lines                                     |
| `diff_del`      | `red`                  | removed lines                                   |
| `diff_add_word` | `green`                | added words of a word diff, `{+…+}` unless split |
| `diff_del_word` | `red`                  | removed words of a word diff, `[-…-]` unless split |
| `diff_hunk`     | `cyan`                 | hunk headers                                    |
| `diff_meta`     | `yellow`               | other diff headers                              |
| `diff_file`     | `bold`                 | `---` / `+++` lines                             |
| `line_number`   | `darkgray`             | line numbers                                    |
| `find_match`    | `black on yellow`      | find matches                                    |
| `syn_comment`   | `darkgray italic`      | code: comments                                  |
| `syn_string`    | `green`                | code: strings                                   |
| `syn_keyword`   | `magenta`              | code: keywords                                  |
| `syn_constant`  | `lightred`             | code: numbers, constants                        |
| `syn_function`  | `blue`                 | code: functions                                 |
| `syn_type`      | `yellow`               | code: types                                     |
