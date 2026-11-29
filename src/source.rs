//! What can be shown, how it is loaded from git and rendered into rows, and
//! what opens when you drill into an item.
//!
//! Each screen is a `Level` of some `Kind`. `Ctx::child` maps the selected
//! item of a level to the `Kind` that `open` pushes (and the preview shows).

use crate::config::{Config, Filter};
use crate::find;
use crate::git::{
    self, Area, Blame, BlameOrigin, Change, Commit, FileChange, FileCommit, Git, GraphLine, Ref, RefKind,
    Stash, Stream, TreeEntry, TreeKind, Whitespace, Worktree,
};
use crate::highlight;
use crate::keymap::{Action, Keymap};
use crate::list::{Field, FieldSet, List, ListItem, Row};
use crate::theme::Theme;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use regex::{Regex, RegexBuilder};
use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum View {
    Graph,
    Refs,
    Status,
    Stashes,
    Worktrees,
}

impl View {
    pub const ALL: [View; 5] = [View::Graph, View::Refs, View::Status, View::Stashes, View::Worktrees];

    pub fn name(self) -> &'static str {
        match self {
            View::Graph => "Graph",
            View::Refs => "Refs",
            View::Status => "Status",
            View::Stashes => "Stashes",
            View::Worktrees => "Worktrees",
        }
    }

    fn action(self) -> Action {
        match self {
            View::Graph => Action::GoGraph,
            View::Refs => Action::GoRefs,
            View::Status => Action::GoStatus,
            View::Stashes => Action::GoStashes,
            View::Worktrees => Action::GoWorktrees,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Views,
    Graph {
        title: String,
        args: Vec<String>,
    },
    /// A commit; `pickaxe`: opened from a content search (`git log -G`),
    /// whose files matching the pattern are marked; `grep`: opened from a
    /// message search (`git log -i --grep`), whose matches in the message
    /// are highlighted.
    Commit {
        rev: String,
        pickaxe: Option<String>,
        grep: Option<String>,
    },
    /// Files differing between two revisions; `b: None` is the working tree.
    Compare {
        a: String,
        b: Option<String>,
    },
    Tree {
        rev: String,
        dir: String,
    },
    Blob {
        rev: String,
        path: String,
    },
    FileLog {
        path: String,
    },
    /// Who changed each line of a file: at `rev`, or in the working tree of
    /// `worktree` (`None`: the current one).
    Blame {
        rev: Option<String>,
        path: String,
        worktree: Option<PathBuf>,
    },
    Refs,
    Status {
        worktree: Option<PathBuf>,
    },
    Stashes,
    Worktrees,
    Diff(DiffSpec),
    Help,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffSpec {
    /// `pickaxe`: the content search the commit was opened from, found in the diff.
    Commit {
        rev: String,
        file: FileChange,
        pickaxe: Option<String>,
    },
    /// What the merge `rev` resolved by hand (`git show --cc`).
    Combined {
        rev: String,
    },
    /// The files of `rev` whose diff matches `pattern` (`git show -G`).
    Pickaxe {
        rev: String,
        pattern: String,
    },
    Compare {
        a: String,
        b: Option<String>,
        file: FileChange,
    },
    Status {
        worktree: Option<PathBuf>,
        change: Change,
    },
    Stash(String),
}

impl Kind {
    /// Text levels scroll instead of selecting.
    pub fn is_text(&self) -> bool {
        matches!(self, Kind::Diff(_) | Kind::Blob { .. } | Kind::Help)
    }

    /// `/` finds in the text instead of filtering the list.
    pub fn finds(&self) -> bool {
        self.is_text() || matches!(self, Kind::Blame { .. })
    }

    /// Graph of commits whose diff matches `pattern` (`git log -G`), on top of `base` arguments.
    /// `-G pattern` goes first: the base may end with revisions after
    /// `--end-of-options`, where an option would be taken for a revision.
    /// A search by git in the log `base`: diff content (`-G`) or whole
    /// messages (`-i --grep`, like `:grep`).
    pub fn search(field: Field, base: &[String], pattern: &str) -> Kind {
        let flags: &[&str] = if field == Field::Body { &["-i", "--grep"] } else { &["-G"] };
        let mut args: Vec<String> = flags.iter().map(|f| f.to_string()).collect();
        args.push(pattern.to_string());
        args.extend_from_slice(base);
        Kind::Graph { title: format!("{} · {pattern}", field.name()), args }
    }

    /// A commit opened from `level`: from a content search, it keeps the pattern.
    fn commit(rev: &str, level: &Kind) -> Kind {
        let (pickaxe, grep) = match level.git_search() {
            Some((Field::Content, pattern, _)) => (Some(pattern.to_string()), None),
            Some((_, pattern, _)) => (None, Some(pattern.to_string())),
            None => (None, None),
        };
        Kind::Commit { rev: rev.to_string(), pickaxe, grep }
    }

    /// The field, pattern and base arguments of a graph searched by git
    /// (see `search`).
    pub fn git_search(&self) -> Option<(Field, &str, &[String])> {
        match self {
            Kind::Graph { args, .. } => match args.as_slice() {
                [g, pattern, base @ ..] if g == "-G" => Some((Field::Content, pattern.as_str(), base)),
                [i, g, pattern, base @ ..] if i == "-i" && g == "--grep" => {
                    Some((Field::Body, pattern.as_str(), base))
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// `git log A..B`, or `A...B` with `both` (commits on separate branches).
    pub fn range(a: &str, b: &str, both: bool) -> Kind {
        let dots = if both { "..." } else { ".." };
        Kind::Graph {
            title: format!("log · {}{dots}{}", short(a), short(b)),
            args: vec!["--end-of-options".into(), format!("{a}{dots}{b}")],
        }
    }

    pub fn graph(filter: &Filter) -> Kind {
        Kind::Graph { title: format!("graph · {}", filter.name), args: filter.args.clone() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    View(View),
    Commit(Commit),
    /// A connector-only line of a graph (`|\`): shown, never selected.
    Connector(Box<str>),
    /// In a commit opened from a content search: the diff of the matching files.
    Pickaxe,
    /// In a merge: the combined diff of what it resolved by hand.
    Resolution,
    /// A file of a commit or comparison; `rev` holds this version (`None`: working tree).
    File {
        rev: Option<String>,
        change: Box<FileChange>,
    },
    FileCommit(Box<FileCommit>),
    Ref(Box<Ref>),
    Change {
        worktree: Option<PathBuf>,
        change: Box<Change>,
    },
    Stash(Box<Stash>),
    Entry {
        rev: Box<str>,
        path: Box<str>,
        kind: TreeKind,
    },
    Worktree(Box<Worktree>),
    /// A line of a blamed file: `line` here, `orig_line` in its origin.
    Blame {
        origin: Arc<BlameOrigin>,
        line: u32,
        orig_line: u32,
    },
}

// Logs hold millions of items: keep them as small as a commit, boxing the rest.
const _: () = assert!(std::mem::size_of::<Item>() <= 48);

impl ListItem for Item {
    fn selectable(&self) -> bool {
        !matches!(self, Item::Connector(_))
    }

    fn search_fields(&self) -> FieldSet {
        let commit = [Field::Message, Field::Hash, Field::Author, Field::Refs];
        match self {
            Item::Commit(_) => FieldSet::of(&commit),
            Item::FileCommit(_) => {
                let mut set = FieldSet::of(&commit);
                set.insert(Field::Path);
                set
            }
            _ => FieldSet::NONE,
        }
    }

    fn search_text(&self, fields: FieldSet, out: &mut String) {
        let (commit, file) = match self {
            Item::Commit(c) => (c, None),
            Item::FileCommit(f) => (&f.commit, Some(&f.file)),
            _ => return,
        };
        let mut add = |field, text: &str| {
            if fields.contains(field) {
                out.push_str(text);
                out.push(' ');
            }
        };
        add(Field::Message, commit.subject());
        add(Field::Hash, commit.hash());
        add(Field::Author, commit.author());
        add(Field::Refs, commit.refs());
        if let Some(f) = file {
            add(Field::Path, &path_field(f));
        }
    }
}

/// A file an item points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRef {
    /// Revision holding the version, `None` for the working tree.
    pub rev: Option<String>,
    pub path: String,
    /// Worktree the path is relative to, `None` for the current one.
    pub worktree: Option<PathBuf>,
}

impl Item {
    /// Stable identity, used to keep the selection across reloads. Borrowed
    /// where it can be: looking for a key in a big log compares millions.
    pub fn key(&self) -> Cow<'_, str> {
        match self {
            Item::View(v) => v.name().into(),
            Item::Commit(c) => c.hash().into(),
            Item::Connector(_) => "".into(),
            Item::Pickaxe => "\0pickaxe".into(),
            Item::Resolution => "\0resolution".into(),
            Item::File { change, .. } => change.path.as_str().into(),
            Item::FileCommit(f) => f.commit.hash().into(),
            Item::Ref(r) => format!("{:?}:{}", r.kind, r.name).into(),
            Item::Change { change, .. } => format!("{:?}:{}", change.area, change.path).into(),
            Item::Stash(s) => s.subject.as_str().into(),
            Item::Entry { path, .. } => (&**path).into(),
            Item::Worktree(w) => w.path.to_string_lossy(),
            Item::Blame { line, .. } => line.to_string().into(),
        }
    }

    /// The revision this item stands for, if any.
    pub fn rev(&self) -> Option<&str> {
        match self {
            Item::Commit(c) => Some(c.hash()),
            Item::FileCommit(f) => Some(f.commit.hash()),
            Item::Ref(r) => Some(&r.name),
            Item::Stash(s) => Some(&s.name),
            Item::Worktree(w) => Some(&w.head),
            Item::Blame { origin, .. } if !origin.uncommitted() => Some(&origin.hash),
            _ => None,
        }
    }

    pub fn file(&self) -> Option<FileRef> {
        let (rev, path, worktree) = match self {
            Item::File { rev, change } => (rev.clone(), change.path.as_str(), None),
            Item::FileCommit(f) => (Some(f.commit.hash().to_string()), f.file.path.as_str(), None),
            Item::Change { worktree, change } => (None, change.path.as_str(), worktree.clone()),
            Item::Entry { rev, path, kind: TreeKind::File | TreeKind::Link } => {
                (Some(rev.to_string()), &**path, None)
            }
            Item::Blame { origin, .. } => {
                ((!origin.uncommitted()).then(|| origin.hash.clone()), origin.path.as_str(), None)
            }
            _ => return None,
        };
        Some(FileRef { rev, path: path.to_string(), worktree })
    }
}

pub struct Level {
    pub kind: Kind,
    pub title: String,
    pub list: List<Item>,
    pub error: Option<String>,
    /// Text views: what `/` looks for, the rows that match, and the current one.
    pub find: String,
    pub hits: Vec<usize>,
    pub hit: usize,
    /// Logs: the git command still streaming rows in, the author column
    /// width, and an item to select once it has arrived (after a reload).
    pub feed: Option<Feed>,
    pub author_width: usize,
    pub want: Option<Want>,
    /// Trees: entries at every depth are loaded, for search (see `Ctx::deepen`).
    pub deep: bool,
    /// Wide levels (see `App::shows_preview`): the preview was opened beside it.
    pub peek: bool,
    /// Commits: the message, wrapped to the pane it is shown in (see `fit`).
    pub message: Option<Message>,
}

/// A commit message and where its rows are in the list.
pub struct Message {
    /// Lines as git gave them, with their style.
    lines: Vec<(String, Style)>,
    /// Index of the first row and number of rows, as wrapped now.
    start: usize,
    rows: usize,
    /// The width they are wrapped to; 0: not wrapped.
    width: usize,
    /// The message search the commit was opened from, and how its matches
    /// are highlighted.
    grep: Option<(Regex, Style)>,
}

/// An item to select when a streaming log delivers it.
pub struct Want {
    pub key: String,
    /// Visible rows already looked at: only later ones are checked.
    pub seen: usize,
}

/// A log being read in the background.
pub enum Feed {
    Graph(Stream<GraphLine>),
    FileLog(Stream<FileCommit>),
}

/// How long opening a log waits for its first rows, so small repositories
/// show up complete instead of flashing an empty list.
const FIRST_ROWS_WAIT: Duration = Duration::from_millis(80);

impl Level {
    pub fn new(kind: Kind, title: impl Into<String>, rows: Vec<Row<Item>>) -> Self {
        Level {
            kind,
            title: title.into(),
            list: List::new(rows),
            error: None,
            find: String::new(),
            hits: vec![],
            hit: 0,
            feed: None,
            author_width: 0,
            want: None,
            deep: false,
            peek: false,
            message: None,
        }
    }

    /// Wrap the commit message to `width` columns, the inside of the pane
    /// it is drawn in; cheap when the width hasn't changed.
    pub fn fit(&mut self, width: usize) {
        let Some(m) = &mut self.message else { return };
        if m.width == width {
            return;
        }
        let rows = message_rows(&m.lines, width, m.grep.as_ref());
        let n = rows.len();
        let before = self.list.len();
        self.list.splice(m.start..m.start + m.rows, rows);
        m.rows = n;
        m.width = width;
        // the rows of a log below a tag's message moved with it
        if let Some(want) = &mut self.want {
            want.seen = (want.seen + self.list.len()).saturating_sub(before);
        }
    }

    /// A log streaming in below `rows` (an annotated tag's header).
    fn streaming(kind: Kind, title: String, rows: Vec<Row<Item>>, feed: Feed, theme: &Theme) -> Self {
        let mut level = Level { feed: Some(feed), ..Level::new(kind, title, rows) };
        level.pump(theme, Some(FIRST_ROWS_WAIT));
        level
    }

    /// No item has arrived yet: the list is empty or has only a header.
    pub fn no_items(&self) -> bool {
        !self.list.rows().iter().any(|r| r.item.is_some())
    }

    /// True while rows are still streaming in.
    pub fn loading(&self) -> bool {
        self.feed.is_some()
    }

    /// Take the rows that arrived from the feed (waiting up to `wait` for
    /// some). Returns true when something changed.
    pub fn pump(&mut self, theme: &Theme, wait: Option<Duration>) -> bool {
        let Some(feed) = &self.feed else { return false };
        let (rows, width, done) = match feed {
            Feed::Graph(s) => {
                let p = wait.map_or_else(|| s.poll(), |t| s.wait(t));
                let width = author_width(p.items.iter().filter_map(GraphLine::commit));
                let rows = p
                    .items
                    .into_iter()
                    .map(|l| match l {
                        GraphLine::Commit(c) => Row::lazy(Item::Commit(c)),
                        GraphLine::Connector(g) => Row::lazy(Item::Connector(g)),
                    })
                    .collect::<Vec<_>>();
                (rows, width, p.done)
            }
            Feed::FileLog(s) => {
                let p = wait.map_or_else(|| s.poll(), |t| s.wait(t));
                let width = author_width(p.items.iter().map(|f| &f.commit));
                (
                    p.items.into_iter().map(|f| Row::lazy(Item::FileCommit(Box::new(f)))).collect(),
                    width,
                    p.done,
                )
            }
        };
        let changed = !rows.is_empty() || done.is_some();
        if self.no_items() {
            // the first batch is a good sample for the author column
            self.author_width = width;
        }
        self.list.extend(rows);
        if let Some(want) = &mut self.want {
            // the view shrinks when the filter changes: start over then
            let from = if want.seen <= self.list.len() { want.seen } else { 0 };
            want.seen = self.list.len();
            if self.list.select_where_from(from, |i| i.key() == want.key) {
                self.want = None;
            }
        }
        if let Some(result) = done {
            self.feed = None;
            self.want = None;
            match result {
                Err(e) if self.list.rows().is_empty() => self.error = Some(e.to_string()),
                Err(e) => self.list.extend(vec![Row::deco(Line::styled(format!("({e})"), theme.error))]),
                Ok(()) if self.no_items() => {
                    self.list.extend(vec![Row::deco(Line::styled("no commits", theme.dim))])
                }
                Ok(()) => {}
            }
        }
        changed
    }

    fn failed(kind: Kind, title: impl Into<String>, err: impl ToString) -> Self {
        Level { error: Some(err.to_string()), ..Level::new(kind, title, vec![]) }
    }

    pub fn is_text(&self) -> bool {
        self.kind.is_text()
    }

    pub fn selected(&self) -> Option<&Item> {
        self.list.selected()
    }

    /// Look for `needle` in a text view; the current match becomes the first
    /// one at or below the top of the screen.
    pub fn set_find(&mut self, needle: &str) {
        self.find = needle.to_string();
        self.hits = (0..self.list.len())
            .filter(|&i| self.list.row(i).is_some_and(|r| crate::find::matches(&r.text(), needle)))
            .collect();
        let from = if self.is_text() { self.list.offset } else { self.list.sel };
        self.hit = self.hits.iter().position(|&h| h >= from).unwrap_or(0);
    }

    /// In a blame: the first line of the next (or this, or the previous)
    /// run of lines from one commit.
    pub fn blame_group(&self, forward: bool) -> Option<usize> {
        let hash = |p: usize| match self.list.row(p).and_then(|r| r.item.as_ref()) {
            Some(Item::Blame { origin, .. }) => Some(origin.hash.as_str()),
            _ => None,
        };
        let starts = |p: usize| p == 0 || hash(p) != hash(p - 1);
        let sel = self.list.sel;
        if forward {
            (sel + 1..self.list.len()).find(|&p| starts(p))
        } else {
            (0..sel).rev().find(|&p| starts(p))
        }
    }

    /// Row of the current match.
    pub fn current_hit(&self) -> Option<usize> {
        self.hits.get(self.hit).copied()
    }
}

/// The numbers next to the views: changes, stashes, worktrees. `None` while
/// not known. Counting changes is a `git status`, slow in big repositories,
/// so the counts are read in the background and the views column never
/// waits for git.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Counts {
    pub status: Option<usize>,
    pub stashes: Option<usize>,
    pub worktrees: Option<usize>,
}

impl Counts {
    /// Ask git, with the three commands running at the same time.
    pub fn read(git: &Git) -> Self {
        let (status, (stashes, worktrees)) = git::join(
            || git.status().ok().map(|s| s.len()),
            || git::join(|| git.stashes().ok().map(|s| s.len()), || git.worktrees().ok().map(|w| w.len())),
        );
        Counts { status, stashes, worktrees }
    }
}

/// Everything needed to load levels.
pub struct Ctx<'a> {
    pub git: &'a Git,
    pub config: &'a Config,
    pub theme: &'a Theme,
    pub keymap: &'a Keymap,
    pub filter: &'a Filter,
    pub remotes: &'a [String],
    pub counts: &'a Counts,
}

impl Ctx<'_> {
    /// What a view shows.
    pub fn view_kind(&self, view: View) -> Kind {
        match view {
            View::Graph => Kind::graph(self.filter),
            View::Refs => Kind::Refs,
            View::Status => Kind::Status { worktree: None },
            View::Stashes => Kind::Stashes,
            View::Worktrees => Kind::Worktrees,
        }
    }

    /// The kind that opens from the selected item of `level`.
    pub fn child(&self, level: &Level) -> Option<Kind> {
        let item = level.selected()?;
        Some(match (item, &level.kind) {
            (Item::View(v), _) => self.view_kind(*v),
            (Item::Commit(c), kind) => Kind::commit(c.hash(), kind),
            (Item::Connector(_), _) => return None,
            (Item::Pickaxe, Kind::Commit { rev, pickaxe: Some(pattern), .. }) => {
                Kind::Diff(DiffSpec::Pickaxe { rev: rev.clone(), pattern: pattern.clone() })
            }
            (Item::Pickaxe, _) => return None,
            (Item::Resolution, Kind::Commit { rev, .. }) => {
                Kind::Diff(DiffSpec::Combined { rev: rev.clone() })
            }
            (Item::Resolution, _) => return None,
            (Item::File { change, .. }, Kind::Commit { rev, pickaxe, .. }) => Kind::Diff(DiffSpec::Commit {
                rev: rev.clone(),
                file: (**change).clone(),
                pickaxe: pickaxe.clone(),
            }),
            (Item::File { change, .. }, Kind::Compare { a, b }) => {
                Kind::Diff(DiffSpec::Compare { a: a.clone(), b: b.clone(), file: (**change).clone() })
            }
            (Item::File { .. }, _) => return None,
            (Item::FileCommit(f), _) => {
                let rev = f.commit.hash().to_string();
                Kind::Diff(DiffSpec::Commit { rev, file: f.file.clone(), pickaxe: None })
            }
            (Item::Ref(r), _) => {
                Kind::Graph { title: format!("log · {}", r.name), args: vec![r.full_name()] }
            }
            (Item::Change { worktree, change }, _) => {
                Kind::Diff(DiffSpec::Status { worktree: worktree.clone(), change: (**change).clone() })
            }
            (Item::Stash(s), _) => Kind::Diff(DiffSpec::Stash(s.name.clone())),
            (Item::Entry { rev, path, kind: TreeKind::Dir }, _) => {
                Kind::Tree { rev: rev.to_string(), dir: path.to_string() }
            }
            (Item::Entry { rev, path, kind: TreeKind::File | TreeKind::Link }, _) => {
                Kind::Blob { rev: rev.to_string(), path: path.to_string() }
            }
            (Item::Entry { kind: TreeKind::Submodule, .. }, _) => return None,
            (Item::Worktree(w), _) => Kind::Status { worktree: Some(w.path.clone()) },
            (Item::Blame { origin, .. }, kind) => blame_diff(origin, kind),
        })
    }

    /// A tree entry; `e.name` may be a path below `dir`.
    fn entry_row(&self, rev: &str, dir: &str, e: TreeEntry) -> Row<Item> {
        let path = if dir.is_empty() { e.name.clone() } else { format!("{dir}/{}", e.name) };
        let line = match e.kind {
            TreeKind::Dir => Line::from(vec![
                Span::styled("▸ ", self.theme.dir),
                Span::styled(format!("{}/", e.name), self.theme.dir),
            ]),
            TreeKind::File => Line::from(vec![Span::raw("  "), Span::styled(e.name, self.theme.file)]),
            TreeKind::Link => Line::from(vec![
                Span::raw("  "),
                Span::styled(e.name, self.theme.file),
                Span::styled(" ↪", self.theme.dim),
            ]),
            TreeKind::Submodule => Line::from(vec![
                Span::raw("  "),
                Span::styled(format!("{} @submodule", e.name), self.theme.dim),
            ]),
        };
        let fields = vec![(Field::Path, path.clone())];
        Row::new(line, Item::Entry { rev: rev.into(), path: path.into(), kind: e.kind }).with_fields(fields)
    }

    /// Let a path search in a tree find entries at any depth: add everything
    /// below the tree's own entries, shown only when a query matches it.
    /// Does nothing for other levels or a tree that has them already.
    pub fn deepen(&self, level: &mut Level) -> git::Result<()> {
        let Kind::Tree { rev, dir } = &level.kind else { return Ok(()) };
        if level.deep {
            return Ok(());
        }
        let rows = self
            .git
            .tree_recursive(rev, dir)?
            .into_iter()
            .filter(|e| e.name.contains('/'))
            .map(|e| self.entry_row(rev, dir, e).search_only())
            .collect();
        level.list.extend(rows);
        level.deep = true;
        Ok(())
    }

    pub fn load(&self, kind: Kind) -> Level {
        match &kind {
            Kind::Views => self.views(kind),
            Kind::Graph { title, args } => self.graph(kind.clone(), title, args),
            Kind::Commit { rev, pickaxe, grep } => {
                self.commit(rev, pickaxe.as_deref(), grep.as_deref(), kind.clone())
            }
            Kind::Compare { a, b } => {
                let title = format!("{} ↔ {}", short(a), b.as_deref().map_or("worktree", short));
                match self.git.compare_files(a, b.as_deref()) {
                    Ok(files) => {
                        let mut rows = vec![self.section(format!("{} differ", plural(files.len(), "file")))];
                        rows.extend(files.into_iter().map(|f| self.file_row(b.clone(), f, false)));
                        Level::new(kind.clone(), title, rows)
                    }
                    Err(e) => Level::failed(kind.clone(), title, e),
                }
            }
            Kind::Tree { rev, dir } => {
                let title = format!("{}:{}", short(rev), if dir.is_empty() { "/" } else { dir });
                match self.git.tree(rev, dir) {
                    Ok(entries) => {
                        let rows = entries.into_iter().map(|e| self.entry_row(rev, dir, e)).collect();
                        Level::new(kind.clone(), title, rows)
                    }
                    Err(e) => Level::failed(kind.clone(), title, e),
                }
            }
            Kind::Blob { rev, path } => {
                let title = format!("{}:{path}", short(rev));
                match self.git.blob(rev, path) {
                    Ok(bytes) => Level::new(kind.clone(), title, self.blob_rows(path, &bytes)),
                    Err(e) => Level::failed(kind.clone(), title, e),
                }
            }
            Kind::FileLog { path } => {
                let title = format!("follow · {path}");
                match self.git.stream_file_log(path) {
                    Ok(stream) => {
                        Level::streaming(kind.clone(), title, vec![], Feed::FileLog(stream), self.theme)
                    }
                    Err(e) => Level::failed(kind.clone(), title, e),
                }
            }
            Kind::Blame { rev, path, worktree } => {
                let title = match rev {
                    Some(rev) => format!("blame · {}:{path}", short(rev)),
                    None => format!("blame · {path}"),
                };
                match self.git_at(worktree).and_then(|git| git.blame(rev.as_deref(), path)) {
                    Ok(blame) => Level::new(kind.clone(), title, self.blame_rows(path, blame)),
                    Err(e) => Level::failed(kind.clone(), title, e),
                }
            }
            Kind::Refs => match self.git.refs() {
                Ok(refs) => Level::new(kind, "refs", self.ref_rows(refs)),
                Err(e) => Level::failed(kind, "refs", e),
            },
            Kind::Status { worktree } => {
                let title = match worktree {
                    Some(p) => format!("status · {}", p.display()),
                    None => "status".into(),
                };
                match self.git_at(worktree).and_then(|git| git.status()) {
                    Ok(changes) => Level::new(kind.clone(), title, self.status_rows(worktree, changes)),
                    Err(e) => Level::failed(kind.clone(), title, e),
                }
            }
            Kind::Stashes => match self.git.stashes() {
                Ok(s) if s.is_empty() => Level::new(kind, "stashes", vec![self.note("no stashes")]),
                Ok(stashes) => {
                    let rows = stashes.into_iter().map(|s| self.stash_row(s)).collect();
                    Level::new(kind, "stashes", rows)
                }
                Err(e) => Level::failed(kind, "stashes", e),
            },
            Kind::Worktrees => match self.git.worktrees() {
                Ok(wts) => {
                    let rows = wts.into_iter().map(|w| self.worktree_row(w)).collect();
                    Level::new(kind, "worktrees", rows)
                }
                Err(e) => Level::failed(kind, "worktrees", e),
            },
            Kind::Diff(spec) => {
                let (title, text) = self.diff_text(spec);
                let mut level = Level::new(kind.clone(), title, self.diff_rows(&text));
                // the content search the diff was reached from: found here too
                let pattern = match spec {
                    DiffSpec::Commit { pickaxe, .. } => pickaxe.as_deref(),
                    DiffSpec::Pickaxe { pattern, .. } => Some(pattern.as_str()),
                    _ => None,
                };
                if let Some(p) = pattern {
                    level.set_find(p);
                    if level.hits.is_empty() {
                        level.set_find("");
                    }
                }
                level
            }
            Kind::Help => Level::new(kind, "help", self.help_rows()),
        }
    }

    // ------------------------------------------------------------ small pieces

    fn note(&self, text: &str) -> Row<Item> {
        Row::deco(Line::styled(text.to_string(), self.theme.dim))
    }

    fn section(&self, text: String) -> Row<Item> {
        Row::deco(Line::styled(text, self.theme.section))
    }

    fn blank() -> Row<Item> {
        Row::deco(Line::default())
    }

    fn git_at(&self, worktree: &Option<PathBuf>) -> crate::git::Result<Git> {
        match worktree {
            Some(p) => self.git.at(p),
            None => Ok(self.git.clone()),
        }
    }

    /// The age of something made at `time` (seconds since the epoch), in the age column.
    fn age(&self, time: i64) -> Span<'static> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        age_span(&git::age(now - time), self.theme)
    }

    fn path_spans(&self, path: &str) -> Vec<Span<'static>> {
        path_spans(path, self.theme)
    }

    // ------------------------------------------------------------ rows per kind

    fn views(&self, kind: Kind) -> Level {
        let count = |n: Option<usize>| n.filter(|&n| n > 0).map(|n| n.to_string()).unwrap_or_default();
        let rows = View::ALL
            .iter()
            .map(|&v| {
                let n = match v {
                    View::Status => count(self.counts.status),
                    View::Stashes => count(self.counts.stashes),
                    View::Worktrees => count(self.counts.worktrees.filter(|&n| n > 1)),
                    _ => String::new(),
                };
                let key = self.keymap.key(v.action()).unwrap_or_default();
                let line = Line::from(vec![
                    Span::styled(format!("{key:<3}"), self.theme.hint),
                    Span::raw(format!("{:<10}", v.name())),
                    Span::styled(format!("{n:>3}"), self.theme.track),
                ]);
                Row::new(line, Item::View(v))
            })
            .collect();
        Level::new(kind, "gawp", rows)
    }

    /// Add the rows of a commit or tag message to `rows`, the subject
    /// emphasised; `grep`: matches to highlight.
    fn message(&self, rows: &mut Vec<Row<Item>>, text: &str, grep: Option<Regex>) -> Message {
        let t = self.theme;
        let lines: Vec<(String, Style)> = text
            .lines()
            .enumerate()
            .map(|(i, l)| (l.to_string(), if i == 0 { t.message } else { t.subject }))
            .collect();
        let grep = grep.map(|re| (re, t.find_match));
        let start = rows.len();
        rows.extend(message_rows(&lines, 0, grep.as_ref()));
        Message { start, rows: rows.len() - start, lines, width: 0, grep }
    }

    /// A log; the log of an annotated tag starts with the tag, as `git
    /// show` prints it.
    fn graph(&self, kind: Kind, title: &str, args: &[String]) -> Level {
        let tag = match args {
            [name] => self.git.tag(name),
            _ => Ok(None),
        };
        let (rows, message) = match &tag {
            Ok(Some(tag)) => {
                let (rows, message) = self.tag_rows(tag);
                (rows, Some(message))
            }
            Ok(None) => (vec![], None),
            Err(e) => {
                let t = self.theme;
                let row = Line::from(vec![
                    Span::styled(format!("{:<8}", "tag"), t.dim),
                    Span::styled(format!("unreadable: {e}"), t.error),
                ]);
                (vec![Row::deco(row), Self::blank()], None)
            }
        };
        let tag = tag.ok().flatten();
        if tag.is_some_and(|t| t.kind != "commit") {
            // a tag of a tree or a blob: no log to show
            return Level { message, ..Level::new(kind, title, rows) };
        }
        match self.git.stream_graph(args) {
            Ok(stream) => {
                let level = Level::streaming(kind, title.to_string(), rows, Feed::Graph(stream), self.theme);
                Level { message, ..level }
            }
            Err(e) if rows.is_empty() => Level::failed(kind, title, e),
            Err(e) => {
                let mut rows = rows;
                rows.push(Row::deco(Line::styled(format!("({e})"), self.theme.error)));
                Level { message, ..Level::new(kind, title, rows) }
            }
        }
    }

    /// The header of an annotated tag: name, tagger, date, what it points
    /// at when that isn't a commit, and its message.
    fn tag_rows(&self, tag: &git::TagInfo) -> (Vec<Row<Item>>, Message) {
        let t = self.theme;
        let label = |l: &str| Span::styled(format!("{l:<8}"), t.dim);
        let mut rows = vec![Row::deco(Line::from(vec![label("tag"), Span::styled(tag.name.clone(), t.tag)]))];
        if let Some((name, email)) = &tag.tagger {
            rows.push(Row::deco(Line::from(vec![
                label("tagger"),
                Span::styled(name.clone(), t.author),
                Span::styled(format!(" <{email}>"), t.dim),
            ])));
        }
        if let Some(date) = &tag.date {
            rows.push(Row::deco(Line::from(vec![label("date"), Span::styled(date.clone(), t.date)])));
        }
        if tag.kind != "commit" {
            rows.push(Row::deco(Line::from(vec![
                label("object"),
                Span::styled(tag.object.clone(), t.hash),
                Span::styled(format!(" ({})", tag.kind), t.dim),
            ])));
        }
        rows.push(Self::blank());
        let message = self.message(&mut rows, &tag.message, None);
        rows.push(Self::blank());
        (rows, message)
    }

    fn commit(&self, rev: &str, pickaxe: Option<&str>, grep: Option<&str>, kind: Kind) -> Level {
        let title = format!("commit {}", short(rev));
        let opts = self.config.diff();
        let (commit, (hits, resolved)) = git::join(
            || self.git.commit(rev),
            // a failure only loses the marks
            || {
                let hits = pickaxe.map(|p| self.git.pickaxe_files(rev, p).unwrap_or_default());
                let resolved = self
                    .git
                    .combined(rev, opts)
                    .map(|files| files.into_iter().map(|(path, _)| path).collect::<Vec<_>>());
                (hits.unwrap_or_default(), resolved)
            },
        );
        let (info, files) = match commit {
            Ok(c) => c,
            Err(e) => return Level::failed(kind, title, e),
        };
        let t = self.theme;
        let label = |l: &str| Span::styled(format!("{l:<8}"), t.dim);
        let mut rows = vec![
            Row::deco(Line::from(vec![label("commit"), Span::styled(info.hash.clone(), t.hash)])),
            Row::deco(Line::from(vec![
                label("author"),
                Span::styled(info.author.clone(), t.author),
                Span::styled(format!(" <{}>", info.email), t.dim),
            ])),
            Row::deco(Line::from(vec![label("date"), Span::styled(info.date.clone(), t.date)])),
        ];
        if !info.parents.is_empty() {
            let parents: Vec<&str> = info.parents.iter().map(|p| short(p)).collect();
            rows.push(Row::deco(Line::from(vec![label("parents"), Span::styled(parents.join(" "), t.hash)])));
        }
        rows.push(Self::blank());
        // like `git log -i --grep`; an invalid pattern found nothing to open
        let grep =
            grep.and_then(|p| RegexBuilder::new(p).case_insensitive(true).multi_line(true).build().ok());
        let message = self.message(&mut rows, &info.message, grep);
        rows.push(Self::blank());
        let merge = info.parents.len() > 1;
        if merge {
            match &resolved {
                Err(e) => rows.push(Row::deco(Line::styled(format!("  resolution · unknown: {e}"), t.error))),
                Ok(r) if r.is_empty() => rows.push(Row::deco(Line::styled(
                    "  resolution · none: every change comes from a parent",
                    t.dim,
                ))),
                Ok(r) => rows.push(Row::new(
                    Line::from(vec![
                        Span::styled("✱ ", t.prompt),
                        Span::styled("resolution", t.prompt),
                        Span::styled(format!(" · {} changed in the merge", plural(r.len(), "file")), t.dim),
                    ]),
                    Item::Resolution,
                )),
            }
            rows.push(Self::blank());
        }
        let against = if merge { " · against parent 1" } else { "" };
        let resolved = resolved.unwrap_or_default();
        let marked = if pickaxe.is_some() { &hits } else { &resolved };
        let hit = |f: &FileChange| marked.contains(&f.path);
        match pickaxe {
            Some(p) if !hits.is_empty() => {
                let n = files.iter().filter(|f| hit(f)).count();
                rows.push(self.section(format!("{}{against} · {n} match", plural(files.len(), "file"))));
                rows.push(Row::new(
                    Line::from(vec![
                        Span::raw("  "),
                        Span::styled(format!("/{p}"), t.prompt),
                        Span::styled(format!("  the {} matching", plural(n, "file")), t.dim),
                    ]),
                    Item::Pickaxe,
                ));
            }
            _ => rows.push(self.section(format!("{}{against}", plural(files.len(), "file")))),
        }
        rows.extend(files.into_iter().map(|f| {
            let marked = hit(&f);
            self.file_row(Some(rev.to_string()), f, marked)
        }));
        Level { message: Some(message), ..Level::new(kind, title, rows) }
    }

    /// `hit`: the file matches the content search (see `Kind::Commit`).
    fn file_row(&self, rev: Option<String>, f: FileChange, hit: bool) -> Row<Item> {
        let lead = if hit { Span::styled("● ", self.theme.prompt) } else { Span::raw("  ") };
        let mut spans = vec![lead, Span::styled(format!("{} ", f.status), self.theme.status(f.status))];
        if let Some(old) = &f.old {
            spans.push(Span::styled(format!("{old} → "), self.theme.dim));
        }
        spans.extend(self.path_spans(&f.path));
        let fields = vec![(Field::Path, path_field(&f))];
        Row::new(Line::from(spans), Item::File { rev, change: Box::new(f) }).with_fields(fields)
    }

    fn ref_rows(&self, refs: Vec<Ref>) -> Vec<Row<Item>> {
        let width = refs.iter().map(|r| r.name.width()).max().unwrap_or(0).min(40);
        let mut rows = Vec::new();
        for (kind, name) in
            [(RefKind::Local, "branches"), (RefKind::Remote, "remotes"), (RefKind::Tag, "tags")]
        {
            let group: Vec<&Ref> = refs.iter().filter(|r| r.kind == kind).collect();
            if group.is_empty() {
                continue;
            }
            if !rows.is_empty() {
                rows.push(Self::blank());
            }
            rows.push(self.section(format!("{name} ({})", group.len())));
            for r in group {
                let style = match (r.head, kind) {
                    (true, _) => self.theme.head,
                    (_, RefKind::Local) => self.theme.branch,
                    (_, RefKind::Remote) => self.theme.remote,
                    (_, RefKind::Tag) => self.theme.tag,
                };
                let track = r
                    .track
                    .trim_matches(['[', ']'])
                    .replace("ahead ", "↑")
                    .replace("behind ", "↓")
                    .replace(", ", "");
                let line = Line::from(vec![
                    Span::styled(if r.head { "● " } else { "  " }, self.theme.head),
                    Span::styled(format!("{} ", fit(&r.name, width)), style),
                    self.age(r.time),
                    Span::styled(format!("{track:<6}"), self.theme.track),
                    Span::styled(r.subject.clone(), self.theme.dim),
                ]);
                let fields = vec![
                    (Field::Refs, format!("{} {}", r.name, r.upstream)),
                    (Field::Message, r.subject.clone()),
                ];
                rows.push(Row::new(line, Item::Ref(Box::new(r.clone()))).with_fields(fields));
            }
        }
        if rows.is_empty() {
            rows.push(self.note("no refs"));
        }
        rows
    }

    fn status_rows(&self, worktree: &Option<PathBuf>, changes: Vec<Change>) -> Vec<Row<Item>> {
        let mut rows = Vec::new();
        let t = self.theme;
        for (area, name, style) in [
            (Area::Conflict, "conflicts", t.conflict),
            (Area::Staged, "staged", t.staged),
            (Area::Unstaged, "unstaged", t.untracked),
            (Area::Untracked, "untracked", t.untracked),
        ] {
            let group: Vec<&Change> = changes.iter().filter(|c| c.area == area).collect();
            if group.is_empty() {
                continue;
            }
            if !rows.is_empty() {
                rows.push(Self::blank());
            }
            rows.push(Row::deco(Line::styled(format!("{name} ({})", group.len()), style.patch(t.section))));
            for c in group {
                let mut spans = vec![Span::raw("  "), Span::styled(format!("{} ", c.code), style)];
                spans.extend(self.path_spans(&c.path));
                let item = Item::Change { worktree: worktree.clone(), change: Box::new(c.clone()) };
                rows.push(Row::new(Line::from(spans), item).with_fields(vec![(Field::Path, c.path.clone())]));
            }
        }
        if rows.is_empty() {
            rows.push(Row::deco(Line::styled("✓ working tree clean", t.info)));
        }
        rows
    }

    fn stash_row(&self, s: Stash) -> Row<Item> {
        let line = Line::from(vec![
            Span::styled(format!("{} ", s.name), self.theme.hash),
            self.age(s.time),
            Span::styled(s.subject.clone(), self.theme.subject),
        ]);
        Row::new(line, Item::Stash(Box::new(s)))
    }

    fn worktree_row(&self, w: Worktree) -> Row<Item> {
        let current = w.path == self.git.root();
        let mut spans = vec![
            Span::styled(if current { "● " } else { "  " }, self.theme.head),
            Span::styled(
                format!("{} ", w.path.display()),
                if current { self.theme.head } else { self.theme.file },
            ),
        ];
        match &w.branch {
            Some(b) => spans.push(Span::styled(format!("[{b}] "), self.theme.branch)),
            None if w.bare => spans.push(Span::styled("(bare) ", self.theme.dim)),
            None => spans.push(Span::styled(format!("(detached {}) ", short(&w.head)), self.theme.remote)),
        }
        for (flag, name) in [(w.locked, "locked"), (w.prunable, "prunable")] {
            if flag {
                spans.push(Span::styled(format!("{name} "), self.theme.error));
            }
        }
        let fields = vec![
            (Field::Path, w.path.display().to_string()),
            (Field::Refs, w.branch.clone().unwrap_or_default()),
        ];
        Row::new(Line::from(spans), Item::Worktree(Box::new(w))).with_fields(fields)
    }

    /// The title and text of a diff. The title says when whitespace is
    /// hidden or the context is not git's default.
    fn diff_text(&self, spec: &DiffSpec) -> (String, String) {
        let opts = self.config.diff();
        let (title, text) = match spec {
            DiffSpec::Commit { rev, file, .. } => {
                (format!("{}:{}", short(rev), file.path), self.git.commit_diff(rev, file, opts))
            }
            DiffSpec::Pickaxe { rev, pattern } => {
                (format!("{} · /{pattern}", short(rev)), self.git.pickaxe_diff(rev, pattern, opts))
            }
            DiffSpec::Combined { rev } => {
                let text = match self.git.combined(rev, opts) {
                    Ok(files) => files.into_iter().map(|(_, diff)| diff).collect(),
                    Err(e) => e.to_string(),
                };
                (format!("{} · resolution", short(rev)), text)
            }
            DiffSpec::Compare { a, b, file } => {
                (file.path.clone(), self.git.compare_diff(a, b.as_deref(), file, opts))
            }
            DiffSpec::Status { worktree, change } => {
                let text = self.git_at(worktree).map(|git| git.status_diff(change, opts));
                (change.path.clone(), text.unwrap_or_else(|e| e.to_string()))
            }
            DiffSpec::Stash(name) => (name.clone(), self.git.stash_diff(name, opts)),
        };
        let mut flags = Vec::new();
        if opts.whitespace == Whitespace::Ignore {
            flags.push("-w".to_string());
        }
        if opts.context != git::DEFAULT_CONTEXT {
            flags.push(format!("-U{}", opts.context));
        }
        match flags.is_empty() {
            true => (title, text),
            false => (format!("{title} ({})", flags.join(" ")), text),
        }
    }

    pub fn diff_rows(&self, text: &str) -> Vec<Row<Item>> {
        let t = self.theme;
        let mut state = DiffLine::default();
        let lines: Vec<(DiffLine, String)> = text
            .lines()
            .map(|l| {
                state = state.next(l);
                let kind = match state {
                    _ if l.starts_with('\\') => DiffLine::Meta, // \ No newline at end of file
                    k => k,
                };
                (kind, l.replace('\t', "    "))
            })
            .collect();
        let words = changed_words(&lines);
        let mut rows: Vec<Row<Item>> = lines
            .into_iter()
            .zip(words)
            .map(|((kind, l), words)| {
                let (style, word) = match kind {
                    DiffLine::Meta => (t.diff_meta, t.diff_meta),
                    DiffLine::File => (t.diff_file, t.diff_file),
                    DiffLine::Hunk(_) => (t.diff_hunk, t.diff_hunk),
                    DiffLine::Add(_) => (t.diff_add, t.diff_add_word),
                    DiffLine::Del(_) => (t.diff_del, t.diff_del_word),
                    DiffLine::Context(_) => (Style::new(), Style::new()),
                };
                if words.is_empty() {
                    return Row::deco(Line::styled(l, style));
                }
                // the words after the marker column
                let mut spans = Vec::new();
                let mut at = 0;
                for r in words {
                    let r = r.start + 1..r.end + 1;
                    spans.push(Span::styled(l[at..r.start].to_string(), style));
                    spans.push(Span::styled(l[r.clone()].to_string(), word));
                    at = r.end;
                }
                spans.push(Span::styled(l[at..].to_string(), style));
                Row::deco(Line::from(spans))
            })
            .collect();
        if rows.is_empty() {
            let note = match (self.config.whitespace, self.keymap.key(Action::Whitespace)) {
                (Whitespace::Ignore, Some(k)) => format!("(only whitespace changes, hidden: {k} shows them)"),
                (Whitespace::Ignore, None) => "(only whitespace changes, hidden)".into(),
                (Whitespace::Show, _) => "(no textual difference)".into(),
            };
            rows.push(self.note(&note));
        }
        rows
    }

    fn blob_rows(&self, path: &str, bytes: &[u8]) -> Vec<Row<Item>> {
        if bytes.iter().take(8000).any(|&b| b == 0) {
            return vec![self.note(&format!("(binary file, {} bytes)", bytes.len()))];
        }
        let text = String::from_utf8_lossy(bytes);
        let width = text.lines().count().to_string().len();
        let number = |i: usize| Span::styled(format!("{:>width$} ", i + 1), self.theme.line_number);
        match highlight::highlight(path, &text) {
            Some(lines) => lines
                .into_iter()
                .enumerate()
                .map(|(i, spans)| {
                    let mut line = vec![number(i)];
                    line.extend(
                        spans
                            .into_iter()
                            .map(|(tok, s)| Span::styled(s.replace('\t', "    "), self.theme.syntax(tok))),
                    );
                    Row::deco(Line::from(line))
                })
                .collect(),
            None => text
                .lines()
                .enumerate()
                .map(|(i, l)| Row::deco(Line::from(vec![number(i), Span::raw(l.replace('\t', "    "))])))
                .collect(),
        }
    }

    /// A gutter (hash, author, age) on the first line of each run of lines
    /// from the same commit, then the line number and the highlighted code.
    fn blame_rows(&self, path: &str, blame: Blame) -> Vec<Row<Item>> {
        let t = self.theme;
        if blame.lines.is_empty() {
            return vec![self.note("(empty file)")];
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let author = |o: &BlameOrigin| if o.uncommitted() { "uncommitted" } else { &o.author }.to_string();
        let author_w = blame.origins.iter().map(|o| author(o).width()).max().unwrap_or(0).min(AUTHOR_WIDTH);
        let gutter_w = HASH_WIDTH + 1 + author_w + 1 + AGE_WIDTH + 1;
        let number_w = blame.lines.len().to_string().len();
        let text: String = blame.lines.iter().map(|l| format!("{}\n", l.text)).collect();
        let code = highlight::highlight(path, &text).filter(|c| c.len() == blame.lines.len());
        let origins: Vec<Arc<BlameOrigin>> = blame.origins.into_iter().map(Arc::new).collect();
        let mut rows = Vec::with_capacity(blame.lines.len());
        for (i, l) in blame.lines.iter().enumerate() {
            let origin = &origins[l.origin];
            let first = i == 0 || origins[blame.lines[i - 1].origin].hash != origin.hash;
            let mut spans = if !first {
                vec![Span::raw(" ".repeat(gutter_w))]
            } else if origin.uncommitted() {
                vec![
                    Span::styled(format!("{:·<HASH_WIDTH$} ", ""), t.dim),
                    Span::styled(format!("{} ", fit(&author(origin), author_w)), t.untracked),
                    Span::raw(" ".repeat(AGE_WIDTH + 1)),
                ]
            } else {
                vec![
                    Span::styled(format!("{} ", &origin.hash[..HASH_WIDTH.min(origin.hash.len())]), t.hash),
                    Span::styled(format!("{} ", fit(&origin.author, author_w)), t.author),
                    age_span(&git::age(now - origin.time), t),
                ]
            };
            spans.push(Span::styled(format!("{:>number_w$} ", i + 1), t.line_number));
            match &code {
                Some(code) => spans.extend(
                    code[i].iter().map(|(tok, s)| Span::styled(s.replace('\t', "    "), t.syntax(*tok))),
                ),
                None => spans.push(Span::raw(l.text.replace('\t', "    "))),
            }
            let item =
                Item::Blame { origin: Arc::clone(origin), line: i as u32 + 1, orig_line: l.orig_line as u32 };
            rows.push(Row::new(Line::from(spans), item));
        }
        rows
    }

    fn help_rows(&self) -> Vec<Row<Item>> {
        let t = self.theme;
        let mut rows = vec![self.section("keys".into())];
        let width =
            Action::ALL.iter().map(|&a| self.keymap.keys(a).join(" ").chars().count()).max().unwrap_or(0) + 2;
        for &a in Action::ALL {
            let keys = self.keymap.keys(a).join(" ");
            rows.push(Row::deco(Line::from(vec![
                Span::styled(format!("  {keys:<width$}"), t.keys),
                Span::raw(a.description()),
                Span::styled(format!("  ({})", a.name()), t.dim),
            ])));
        }
        rows.push(Self::blank());
        rows.push(self.section("commands".into()));
        for (cmd, desc) in COMMANDS {
            rows.push(Row::deco(Line::from(vec![
                Span::styled(format!("  :{cmd:<24}"), t.keys),
                Span::raw(*desc),
            ])));
        }
        rows.push(Self::blank());
        let path = crate::config::dir()
            .map(|d| d.join(crate::config::FILE).display().to_string())
            .unwrap_or_else(|| crate::config::FILE.into());
        rows.push(self.section(format!("config: {path}")));
        for (key, desc) in [
            ("refresh_interval", "seconds between reloads, 0 disables"),
            ("ignore_whitespace", "true: diffs start as with -w"),
            ("context", "lines of context in diffs, as -U"),
            ("search_fields", "[\"message\", \"hash\", …]: what / looks at"),
            ("layout", "columns | stacked | compact | sidebar, cycled with L"),
            ("[filters]", "NAME = [\"git\", \"log\", \"args\"], cycled with f"),
            ("[keymap]", "ACTION = \"KEY\" or [\"KEY\", …], names in parentheses above"),
            ("[theme]", "STYLE = \"[fg] [on bg] [bold…]\", graph, border_type, layout"),
        ] {
            rows.push(Row::deco(Line::from(vec![
                Span::styled(format!("  {key:<20}"), t.keys),
                Span::raw(format!("  {desc}")),
            ])));
        }
        rows
    }
}

/// What opening a blamed line shows: its commit (`App::sync_preview`
/// selects the file there), or for a line not committed yet, the file
/// against HEAD.
fn blame_diff(origin: &BlameOrigin, kind: &Kind) -> Kind {
    let file = FileChange { status: 'M', path: origin.path.clone(), old: None };
    match kind {
        _ if !origin.uncommitted() => Kind::Commit { rev: origin.hash.clone(), pickaxe: None, grep: None },
        Kind::Blame { worktree: Some(w), .. } => Kind::Diff(DiffSpec::Status {
            worktree: Some(w.clone()),
            change: Change { path: origin.path.clone(), area: Area::Unstaged, code: 'M' },
        }),
        _ => Kind::Diff(DiffSpec::Compare { a: "HEAD".into(), b: None, file }),
    }
}

/// Hashes in a blame gutter are this long.
const HASH_WIDTH: usize = 8;

/// Author names are truncated to this many terminal columns.
const AUTHOR_WIDTH: usize = 16;

/// What a line of a diff is. A hunk's lines start with one marker column
/// per parent: one in a plain diff, more in a merge's combined diff
/// (`@@@` for two parents), where a line is added or removed when any
/// column says so.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum DiffLine {
    /// File headers (`diff --git`, `index`, `Binary files differ`…).
    #[default]
    Meta,
    /// `--- a/x`, `+++ b/x`.
    File,
    /// A hunk header, with the number of marker columns.
    Hunk(usize),
    Add(usize),
    Del(usize),
    Context(usize),
}

impl DiffLine {
    /// The kind of `line`, following a line of kind `self`.
    fn next(self, line: &str) -> DiffLine {
        let columns = match self {
            DiffLine::Hunk(n) | DiffLine::Add(n) | DiffLine::Del(n) | DiffLine::Context(n) => Some(n),
            DiffLine::Meta | DiffLine::File => None,
        };
        let at = line.bytes().take_while(|&b| b == b'@').count();
        if at >= 2 && line.as_bytes().get(at) == Some(&b' ') {
            return DiffLine::Hunk(at - 1);
        }
        match columns {
            Some(n) if !line.starts_with("diff ") => {
                let marks = line.get(..n).unwrap_or(line);
                if marks.contains('+') {
                    DiffLine::Add(n)
                } else if marks.contains('-') {
                    DiffLine::Del(n)
                } else {
                    DiffLine::Context(n)
                }
            }
            _ if line.starts_with("--- ") || line.starts_with("+++ ") => DiffLine::File,
            _ => DiffLine::Meta,
        }
    }
}

/// The changed words of each line of a diff (after its marker column), to
/// emphasise: in a run of removed lines followed by as many added ones, the
/// lines are paired in order. Lines that are not paired have none.
fn changed_words(lines: &[(DiffLine, String)]) -> Vec<git::diff::Ranges> {
    let mut out = vec![Vec::new(); lines.len()];
    // the rows of a run of `kind` from `from`, past `\ No newline at end of file`
    let run = |from: usize, kind: DiffLine| -> Vec<usize> {
        (from..lines.len())
            .take_while(|&j| lines[j].0 == kind || lines[j].1.starts_with('\\'))
            .filter(|&j| lines[j].0 == kind)
            .collect()
    };
    let mut i = 0;
    while i < lines.len() {
        let dels = run(i, DiffLine::Del(1));
        let Some(&last) = dels.last() else {
            i += 1;
            continue;
        };
        let after = (last + 1..lines.len()).find(|&j| !lines[j].1.starts_with('\\')).unwrap_or(lines.len());
        let adds = run(after, DiffLine::Add(1));
        if adds.len() == dels.len() {
            for (&d, &a) in dels.iter().zip(&adds) {
                // the marker is one byte: the ranges are shifted by it
                let (Some(old), Some(new)) = (lines[d].1.strip_prefix('-'), lines[a].1.strip_prefix('+'))
                else {
                    continue;
                };
                if let Some((removed, added)) = git::diff::changed_words(old, new) {
                    out[d] = removed;
                    out[a] = added;
                }
            }
        }
        i = adds.last().map_or(after, |&a| a + 1);
    }
    out
}

/// Where each line of a diff is: the number of its file in the diff, its
/// line in the file's new version, then the kind of line, for the lines
/// at the same place (a removed line is at the line after it, before
/// that line itself). File headers are at line 0. What stays put when the
/// context grows or shrinks.
fn diff_positions<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<(usize, u32, u8)> {
    let (mut file, mut next, mut rank) = (0, 0u32, 0u8);
    let mut kind = DiffLine::default();
    lines
        .into_iter()
        .map(|l| {
            kind = kind.next(l);
            match kind {
                DiffLine::Meta | DiffLine::File => {
                    if l.starts_with("diff ") {
                        file += 1;
                    }
                    (next, rank) = (0, 0);
                    (file, 0, 0)
                }
                DiffLine::Hunk(_) => {
                    // the new side's range, the last one: `+start[,len]`
                    let range = l.split(' ').skip(1).find_map(|w| w.strip_prefix('+')).unwrap_or("");
                    let (start, len) = range.split_once(',').unwrap_or((range, "1"));
                    let start: u32 = start.parse().unwrap_or(0);
                    (next, rank) = (if len == "0" { start + 1 } else { start }, 0);
                    (file, next, 0)
                }
                _ if l.starts_with('\\') => (file, next, rank), // \ No newline at end of file
                DiffLine::Del(_) => {
                    rank = 1;
                    (file, next, 1)
                }
                DiffLine::Add(_) | DiffLine::Context(_) => {
                    (next, rank) = (next + 1, 2);
                    (file, next - 1, 2)
                }
            }
        })
        .collect()
}

/// The row of diff `new` showing what row `at` of diff `old` showed: the
/// same line of the same file, or the next one left. A file is known by
/// its `diff` header, not by its place: `-w` leaves out the files that
/// only changed whitespace, and the context changes which files a merge's
/// resolution shows. When the file is gone, the first of the files after
/// it that is still there. `None` when the row is past what `new` shows.
pub fn diff_anchor(old: &[&str], at: usize, new: &[&str]) -> Option<usize> {
    fn headers<'a>(lines: &[&'a str]) -> Vec<&'a str> {
        lines.iter().copied().filter(|l| l.starts_with("diff ")).collect()
    }
    let (file, line, rank) = *diff_positions(old.iter().copied()).get(at)?;
    let (old_files, new_files) = (headers(old), headers(new));
    let target = match file {
        0 => (0, line, rank),
        // file `n` of a diff is the one under its `n`th header, from 1
        _ => old_files[file - 1..].iter().enumerate().find_map(|(i, h)| {
            let n = new_files.iter().position(|n| n == h)? + 1;
            Some(if i == 0 { (n, line, rank) } else { (n, 0, 0) })
        })?,
    };
    diff_positions(new.iter().copied()).iter().position(|&p| p >= target)
}

/// Author column width: the widest name shown, at most `AUTHOR_WIDTH`.
fn author_width<'a>(commits: impl Iterator<Item = &'a Commit>) -> usize {
    commits.map(|c| c.author().width()).max().unwrap_or(0).min(AUTHOR_WIDTH)
}

/// An age right-aligned in exactly `AGE_WIDTH` columns.
fn age_span(age: &str, theme: &Theme) -> Span<'static> {
    let shown = match AGE_WIDTH.checked_sub(age.width()) {
        Some(pad) => format!("{}{age}", " ".repeat(pad)),
        None => fit(age, AGE_WIDTH),
    };
    Span::styled(format!("{shown} "), theme.date)
}

/// Path with a dimmed directory part.
fn path_spans(path: &str, theme: &Theme) -> Vec<Span<'static>> {
    match path.rfind('/') {
        Some(i) => vec![
            Span::styled(path[..=i].to_string(), theme.dim),
            Span::styled(path[i + 1..].to_string(), theme.file),
        ],
        None => vec![Span::styled(path.to_string(), theme.file)],
    }
}

/// Paints lazy rows (log entries) when they come on screen.
pub struct Painter<'a> {
    pub theme: &'a Theme,
    pub remotes: &'a [String],
    /// Hash abbreviation length.
    pub abbrev: usize,
    /// Now, in seconds since the epoch, for commit ages.
    pub now: i64,
}

impl Painter<'_> {
    /// Paint a lazy row. `graph` is the room for the graph drawing in
    /// columns, `None` to leave it out (filtered lists: rows aren't adjacent).
    pub fn paint(&self, item: &Item, author_width: usize, graph: Option<usize>) -> Line<'static> {
        let t = self.theme;
        match item {
            Item::Commit(c) => {
                let mut spans = vec![self.age(c), self.author(c, author_width)];
                spans.extend(graph.map(|w| self.graph(c.graph(), w)).unwrap_or_default());
                spans.push(Span::styled(format!("{} ", c.short(self.abbrev)), t.hash));
                spans.extend(self.refs(c.refs()));
                spans.push(Span::styled(c.subject().to_string(), t.subject));
                Line::from(spans)
            }
            Item::Connector(graph_text) => {
                // same columns as the age and author of commit rows
                let mut spans = vec![Span::raw(" ".repeat(AGE_WIDTH + 1 + author_width + 1))];
                spans.extend(self.graph(graph_text, graph.unwrap_or(0)));
                Line::from(spans)
            }
            Item::FileCommit(f) => {
                let c = &f.commit;
                let mut spans = vec![
                    self.age(c),
                    self.author(c, author_width),
                    Span::styled(format!("{} ", c.short(self.abbrev)), t.hash),
                    Span::styled(format!("{} ", f.file.status), t.status(f.file.status)),
                ];
                spans.extend(self.refs(c.refs()));
                spans.push(Span::styled(c.subject().to_string(), t.subject));
                if let Some(old) = &f.file.old {
                    spans.push(Span::styled(format!("  ({old} → {})", f.file.path), t.dim));
                }
                Line::from(spans)
            }
            _ => Line::default(),
        }
    }

    fn age(&self, c: &Commit) -> Span<'static> {
        age_span(&git::age(self.now - c.time()), self.theme)
    }

    fn author(&self, c: &Commit, width: usize) -> Span<'static> {
        Span::styled(format!("{} ", fit(c.author(), width)), self.theme.author)
    }

    /// `HEAD -> main, origin/main, tag: v1` as styled chips.
    fn refs(&self, refs: &str) -> Vec<Span<'static>> {
        let t = self.theme;
        let mut spans = Vec::new();
        for r in refs.split(", ").filter(|r| !r.is_empty()) {
            let (text, style) = if let Some(b) = r.strip_prefix("HEAD -> ") {
                (format!("● {b}"), t.head)
            } else if r == "HEAD" {
                ("● HEAD".to_string(), t.head)
            } else if let Some(tag) = r.strip_prefix("tag: ") {
                (format!("◆ {tag}"), t.tag)
            } else if self
                .remotes
                .iter()
                .any(|rem| r.strip_prefix(rem.as_str()).is_some_and(|x| x.starts_with('/')))
            {
                (r.to_string(), t.remote)
            } else {
                (r.to_string(), t.branch)
            };
            spans.push(Span::styled(format!("[{text}]"), style));
            spans.push(Span::raw(" "));
        }
        spans
    }

    /// The graph drawing in lane colours, cut to `max` columns (`…` marks the cut).
    fn graph(&self, graph: &str, max: usize) -> Vec<Span<'static>> {
        let cut = graph.chars().count() > max;
        let keep = if cut { max.saturating_sub(1) } else { max };
        let mut spans: Vec<Span<'static>> = graph
            .chars()
            .take(keep)
            .enumerate()
            .map(|(i, c)| {
                let c = if c == '*' { '●' } else { c };
                Span::styled(c.to_string(), Style::new().fg(self.theme.lane(i / 2)))
            })
            .collect();
        if cut && max > 0 {
            spans.push(Span::styled("… ", self.theme.dim));
        }
        spans
    }
}

/// Ages are at most four columns: `59s`, `10mo`, `12y`.
const AGE_WIDTH: usize = 4;

/// A commit message's rows, indented and wrapped to `width` columns (0:
/// not wrapped).
/// Matches of `grep` are restyled, row by row (one that a wrap cuts in two
/// is not).
fn message_rows(lines: &[(String, Style)], width: usize, grep: Option<&(Regex, Style)>) -> Vec<Row<Item>> {
    const INDENT: &str = "  ";
    let room = if width == 0 { usize::MAX } else { width.saturating_sub(INDENT.len()).max(1) };
    let row = |text: String, style: Style| {
        let line = Line::styled(text, style);
        let Some((re, hl)) = grep else { return line };
        let text: &str = &line.spans[0].content;
        let hits: Vec<_> =
            re.find_iter(text).filter(|m| !m.is_empty()).map(|m| (m.start(), m.end())).collect();
        find::highlight_ranges(&line, &hits, *hl)
    };
    lines
        .iter()
        .flat_map(|(l, style)| {
            wrap(l, room).into_iter().map(|p| Row::deco(row(format!("{INDENT}{p}"), *style)))
        })
        .collect()
}

/// Split `s` into lines at most `width` columns wide, at spaces when it
/// can, mid-word when a word alone is too long. Always at least one line.
fn wrap(s: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for word in s.split_inclusive(' ') {
        let w = word.trim_end_matches(' ').width();
        if w > 0 && used > 0 && used + w > width {
            out.push(line.trim_end_matches(' ').to_string());
            line.clear();
            used = 0;
        }
        for c in word.chars() {
            let cw = c.width().unwrap_or(0);
            if used > 0 && used + cw > width && c != ' ' {
                out.push(std::mem::take(&mut line));
                used = 0;
            }
            line.push(c);
            used += cw;
        }
    }
    out.push(line.trim_end_matches(' ').to_string());
    out
}

/// `s` truncated and padded to exactly `width` terminal columns, counting
/// double-width characters (CJK, emoji) as two.
fn fit(s: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > width {
            break;
        }
        out.push(c);
        used += w;
    }
    out.extend(std::iter::repeat_n(' ', width - used));
    out
}

/// Command-line commands, for the help screen.
pub const COMMANDS: &[(&str, &str)] = &[
    ("log ARGS…", "graph with git log arguments (revisions, filters, -- paths)"),
    ("filter NAME", "switch to a configured graph filter"),
    ("layout [NAME]", "pane layout: columns, stacked, compact, sidebar"),
    ("diff A [B]", "files changed between A and B (default: worktree)"),
    ("show REV", "a commit"),
    ("show REV:PATH", "a file at a revision"),
    ("tree [REV]", "browse the tree (default: HEAD)"),
    ("follow PATH", "history of a file across renames"),
    ("blame PATH [REV]", "who changed each line (default: working tree)"),
    ("search PATTERN", "commits whose diff matches a regex (git log -G)"),
    ("grep PATTERN", "commits whose message matches (git log --grep)"),
    ("q", "quit"),
];

/// Searchable path of a change: both names of a rename.
fn path_field(f: &FileChange) -> String {
    match &f.old {
        Some(old) => format!("{} {old}", f.path),
        None => f.path.clone(),
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") }
}

fn short(rev: &str) -> &str {
    if rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit()) { &rev[..8] } else { rev }
}

#[cfg(test)]
mod tests {

    #[test]
    fn wrap_breaks_at_spaces_and_inside_long_words() {
        assert_eq!(wrap("", 5), vec![""]);
        assert_eq!(wrap("short", 10), vec!["short"]);
        assert_eq!(wrap("one two three", 7), vec!["one two", "three"]);
        assert_eq!(wrap("abcdefgh ij", 3), vec!["abc", "def", "gh", "ij"]);
        assert_eq!(wrap("  indented code", 100), vec!["  indented code"], "leading spaces kept");
        assert_eq!(wrap("a  b", 1), vec!["a", "b"]);
        assert_eq!(wrap("日本語", 4), vec!["日本", "語"], "by display width");
        assert_eq!(wrap("no wrap at all", usize::MAX), vec!["no wrap at all"]);
    }

    use super::*;

    #[test]
    fn short_only_abbreviates_full_hashes() {
        assert_eq!(short("0123456789abcdef0123456789abcdef01234567"), "01234567");
        assert_eq!(short("main"), "main");
        assert_eq!(short("HEAD~2"), "HEAD~2");
    }

    #[test]
    fn fit_counts_terminal_columns() {
        assert_eq!(fit("Linus Torvalds", 16), "Linus Torvalds  ");
        assert_eq!(fit("Greg Kroah-Hartman", 16), "Greg Kroah-Hartm");
        assert_eq!(fit("李小龍", 8), "李小龍  ");
        assert_eq!(fit("李小龍", 5), "李小 ", "a wide char that doesn't fit becomes padding");
        assert_eq!(fit("", 3), "   ");
    }

    #[test]
    fn diff_lines_have_one_marker_column_per_parent() {
        let kinds = |text: &str| {
            let mut k = DiffLine::default();
            text.lines()
                .map(|l| {
                    k = k.next(l);
                    k
                })
                .collect::<Vec<_>>()
        };
        use DiffLine::*;
        assert_eq!(
            kinds("diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-old\n+new\n--- dashes\n ctx\n"),
            [Meta, File, File, Hunk(1), Del(1), Add(1), Del(1), Context(1)]
        );
        assert_eq!(
            kinds(
                "diff --cc f\nindex 1,2..3\n--- a/f\n+++ b/f\n@@@ -1,3 -1,3 +1,3 @@@\n  a\n- one\n -two\n++both\ndiff --cc g\n"
            ),
            [Meta, Meta, File, File, Hunk(2), Context(2), Del(2), Del(2), Add(2), Meta]
        );
    }

    #[test]
    fn changed_words_pair_runs_of_removed_and_added_lines() {
        let lines = |text: &str| {
            let mut k = DiffLine::default();
            text.lines()
                .map(|l| {
                    k = k.next(l);
                    (k, l.to_string())
                })
                .collect::<Vec<_>>()
        };
        let words = |text: &str| changed_words(&lines(text));
        let hunk = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,4 +1,4 @@\n";
        let text = format!("{hunk}-let a = 1;\n-let b = 2;\n+let a = 3;\n+let b = 4;\n ctx\n");
        let shown: Vec<Vec<&str>> = text
            .lines()
            .zip(words(&text))
            .skip(4)
            .map(|(l, ws)| ws.into_iter().map(|r| &l[r.start + 1..r.end + 1]).collect())
            .collect();
        assert_eq!(shown, [vec!["1"], vec!["2"], vec!["3"], vec!["4"], vec![]]);
        // unequal runs: no pairs
        let w = words(&format!("{hunk}-let a = 1;\n-let b = 2;\n+let a = 3;\n"));
        assert!(w.iter().all(Vec::is_empty), "{w:?}");
        // a last line without a newline still pairs
        let text =
            format!("{hunk}-foo(1)\n\\ No newline at end of file\n+foo(2)\n\\ No newline at end of file\n");
        let w = words(&text);
        let word = |row: usize| -> Vec<&str> {
            let l = text.lines().nth(row).unwrap();
            w[row].iter().map(|r| &l[r.start + 1..r.end + 1]).collect()
        };
        assert_eq!((word(4), word(6)), (vec!["1"], vec!["2"]));
        // a line taken for a removed one without its marker (text after a
        // hunk) is left alone
        let odd = [(DiffLine::Del(1), "é-x a".to_string()), (DiffLine::Add(1), "é+y a".to_string())];
        assert!(changed_words(&odd).iter().all(Vec::is_empty));
        // combined diffs are left alone
        let cc = "diff --cc f\n--- a/f\n+++ b/f\n@@@ -1 -1 +1 @@@\n- let a = 1;\n++let a = 3;\n";
        assert!(words(cc).iter().all(Vec::is_empty));
    }

    #[test]
    fn diff_anchor_finds_a_file_by_its_header_not_its_place() {
        let a = "diff --git a/a b/a\n@@ -1 +1 @@\n-x\n+x \n";
        let b = "diff --git a/b b/b\n@@ -5,3 +5,3 @@\n 5\n-6\n+six\n 7\n";
        let c = "diff --git a/c b/c\n@@ -9 +9 @@\n-9\n+nine\n";
        let lines = |text: &str| text.lines().map(String::from).collect::<Vec<_>>();
        let (all, without_a) = (lines(&format!("{a}{b}{c}")), lines(&format!("{b}{c}")));
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        let without_a: Vec<&str> = without_a.iter().map(String::as_str).collect();
        let row = |ls: &[&str], text: &str| ls.iter().position(|l| *l == text).unwrap();
        // a file before it left: the same line of the same file
        assert_eq!(diff_anchor(&all, row(&all, "+six"), &without_a), Some(row(&without_a, "+six")));
        assert_eq!(diff_anchor(&all, row(&all, "-9"), &without_a), Some(row(&without_a, "-9")));
        // the file itself left: the start of the next one still there
        assert_eq!(diff_anchor(&all, row(&all, "-x"), &without_a), Some(0));
        // fewer context lines: the next line still shown
        let short = lines("diff --git a/b b/b\n@@ -6 +6 @@\n-6\n+six\n");
        let short: Vec<&str> = short.iter().map(String::as_str).collect();
        let b_lines: Vec<&str> = all[4..].to_vec();
        assert_eq!(diff_anchor(&b_lines, 2, &short), Some(1), "from ` 5` to the hunk of `-6`");
        assert_eq!(diff_anchor(&b_lines, 5, &short), None, "` 7` is past the end");
    }

    #[test]
    fn diff_positions_follow_the_new_side_of_each_file() {
        let text = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,3 +1,3 @@ fn\n a\n-b\n+B\n c\n\
                    @@ -9,0 +10,1 @@\n+x\ndiff --cc g\n@@@ -1 -1 +1 @@@\n- y\n++z\n";
        assert_eq!(
            diff_positions(text.lines()),
            [
                (1, 0, 0),
                (1, 0, 0),
                (1, 0, 0),
                (1, 1, 0),
                (1, 1, 2),
                (1, 2, 1),
                (1, 2, 2),
                (1, 3, 2),
                (1, 10, 0),
                (1, 10, 2),
                (2, 0, 0),
                (2, 1, 0),
                (2, 1, 1),
                (2, 1, 2)
            ]
        );
        // an empty new side starts after its line
        assert_eq!(diff_positions("diff --git a/f b/f\n@@ -3 +2,0 @@\n-gone\n".lines())[2], (1, 3, 1));
    }

    fn commit(graph: &str, author: &str, time: i64) -> Commit {
        Commit::new(graph, &"0".repeat(40), "", author, "", "s", time)
    }

    #[test]
    fn graph_rows_and_connectors_share_columns() {
        let theme = Theme::default();
        let painter = Painter { theme: &theme, remotes: &[], abbrev: 7, now: 100_000_000 };
        let graph_col = |line: Line| {
            let text = crate::list::line_text(&line);
            text.find(|c| "●|\\/".contains(c)).map(|i| text[..i].width())
        };
        let connector = painter.paint(&Item::Connector("|\\ ".into()), AUTHOR_WIDTH, Some(80));
        let day = 86_400;
        for (age, author) in
            [(300 * day, "Ada"), (3 * day, "李小龍"), (800 * day, "Greg Kroah-Hartman"), (5, "x")]
        {
            let row =
                painter.paint(&Item::Commit(commit("* ", author, painter.now - age)), AUTHOR_WIDTH, Some(80));
            assert_eq!(graph_col(row), graph_col(connector.clone()), "{age}s / {author}");
        }
    }

    #[test]
    fn commits_are_painted_with_abbreviated_hash_and_refs() {
        let theme = Theme::default();
        let remotes = ["origin".to_string()];
        let painter = Painter { theme: &theme, remotes: &remotes, abbrev: 12, now: 1000 };
        let c = Commit::new(
            "* ",
            &"ab".repeat(20),
            "",
            "Ada",
            "HEAD -> main, origin/main, tag: v1",
            "fix",
            1000 - 120,
        );
        let text = crate::list::line_text(&painter.paint(&Item::Commit(c.clone()), 3, Some(80)));
        assert_eq!(text, "  2m Ada ● abababababab [● main] [origin/main] [◆ v1] fix");
        let filtered = crate::list::line_text(&painter.paint(&Item::Commit(c), 3, None));
        assert_eq!(
            filtered, "  2m Ada abababababab [● main] [origin/main] [◆ v1] fix",
            "no graph while filtering"
        );
    }

    #[test]
    fn wide_graphs_are_cut_to_the_room_given() {
        let theme = Theme::default();
        let painter = Painter { theme: &theme, remotes: &[], abbrev: 4, now: 0 };
        let c = commit(&"| ".repeat(20), "a", 0);
        let text = crate::list::line_text(&painter.paint(&Item::Commit(c), 1, Some(6)));
        assert!(text.contains("| | |… 0000"), "{text}");
    }

    #[test]
    fn author_column_fits_the_widest_name() {
        let c = |author: &str| commit("", author, 0);
        assert_eq!(author_width([c("Joel Jungo"), c("Ada")].iter()), 10);
        assert_eq!(author_width([c("李小龍")].iter()), 6);
        assert_eq!(author_width([c("Greg Kroah-Hartman")].iter()), AUTHOR_WIDTH);
        assert_eq!(author_width([].iter()), 0);
    }

    #[test]
    fn commits_search_by_field() {
        let item = Item::Commit(Commit::new("", "abc123", "", "Ada", "tag: v1", "fix parser", 0));
        let mut out = String::new();
        item.search_text(FieldSet::of(&[Field::Author, Field::Message]), &mut out);
        assert_eq!(out, "fix parser Ada ");
        assert!(!Item::Connector("|".into()).selectable());
    }

    #[test]
    fn text_kinds() {
        assert!(Kind::Help.is_text());
        assert!(Kind::Blob { rev: "HEAD".into(), path: "a".into() }.is_text());
        assert!(!Kind::Refs.is_text());
    }

    #[test]
    fn items_expose_revisions_and_files() {
        let change = FileChange { status: 'M', path: "src/a.rs".into(), old: None };
        let file = Item::File { rev: Some("abc".into()), change: Box::new(change) };
        assert_eq!(file.file().unwrap().rev.as_deref(), Some("abc"));
        let dir = Item::Entry { rev: "HEAD".into(), path: "src".into(), kind: TreeKind::Dir };
        assert!(dir.file().is_none());
        let wt = Item::Worktree(Box::new(Worktree {
            path: "/w".into(),
            head: "deadbeef".into(),
            branch: None,
            bare: false,
            locked: false,
            prunable: false,
        }));
        assert_eq!(wt.rev(), Some("deadbeef"));
    }
}
