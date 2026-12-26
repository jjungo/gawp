//! What can be shown, how it is loaded from git and rendered into rows, and
//! what opens when you drill into an item.
//!
//! Each screen is a `Level` of some `Kind`. `Ctx::child` maps the selected
//! item of a level to the `Kind` that `open` pushes (and the preview shows).

use crate::config::{Config, Filter};
use crate::find;
use crate::git::{
    self, Area, Blame, BlameOrigin, Change, Commit, DiffOptions, FileChange, FileCommit, Git, GraphLine, Ref,
    RefKind, Stash, Stream, TreeEntry, TreeKind, Whitespace, Worktree,
    diff::{Parts, Word, WordLine},
};
use crate::highlight;
use crate::keymap::{Action, Keymap};
use crate::list::{Field, FieldSet, List, ListItem, Row, line_text};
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

    /// A search by git in the log with the arguments `base`: the commits
    /// whose diff (`-G`) or whole message (`-i --grep`, like `:grep`)
    /// matches `pattern`. The options of the search go first: `base` may
    /// end with revisions after `--end-of-options`, where an option would
    /// be taken for a revision.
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
    /// Diffs: where each row is.
    pub diff_map: DiffMap,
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
            diff_map: DiffMap::default(),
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

    /// The level showing `rows`, or why they could not be loaded.
    fn loaded(kind: Kind, title: impl Into<String>, rows: git::Result<Vec<Row<Item>>>) -> Self {
        match rows {
            Ok(rows) => Level::new(kind, title, rows),
            Err(e) => Level::failed(kind, title, e),
        }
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

    /// The commit the selection belongs to: the selected commit or blame
    /// line, else the commit this level shows. `None` in a comparison,
    /// which has two, and on a line not committed yet.
    pub fn context_commit(&self) -> Option<&str> {
        match self.selected() {
            Some(Item::Commit(c)) => Some(c.hash()),
            Some(Item::FileCommit(f)) => Some(f.commit.hash()),
            Some(item @ Item::Blame { .. }) => item.rev(),
            _ => match &self.kind {
                Kind::Commit { rev, .. } => Some(rev),
                _ => None,
            },
        }
    }

    /// Look for `needle` in a text view; the current match becomes the first
    /// one at or below the top of the screen.
    pub fn set_find(&mut self, needle: &str) {
        self.find = needle.to_string();
        // a split row matches once, in either half
        let matches = |r: &Row<Item>| r.lines().any(|l| find::matches(&line_text(l), needle));
        self.hits = (0..self.list.len()).filter(|&i| self.list.row(i).is_some_and(matches)).collect();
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
                let rows = self.git.compare_files(a, b.as_deref()).map(|files| {
                    let mut rows = vec![self.section(format!("{} differ", plural(files.len(), "file")))];
                    rows.extend(files.into_iter().map(|f| self.file_row(b.clone(), f, false)));
                    rows
                });
                Level::loaded(kind.clone(), title, rows)
            }
            Kind::Tree { rev, dir } => {
                let title = format!("{}:{}", short(rev), if dir.is_empty() { "/" } else { dir });
                let rows = self
                    .git
                    .tree(rev, dir)
                    .map(|entries| entries.into_iter().map(|e| self.entry_row(rev, dir, e)).collect());
                Level::loaded(kind.clone(), title, rows)
            }
            Kind::Blob { rev, path } => {
                let title = format!("{}:{path}", short(rev));
                let rows = self.git.blob(rev, path).map(|bytes| self.blob_rows(path, &bytes));
                Level::loaded(kind.clone(), title, rows)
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
                let blame = self.git_at(worktree).and_then(|git| git.blame(rev.as_deref(), path));
                Level::loaded(kind.clone(), title, blame.map(|b| self.blame_rows(path, b)))
            }
            Kind::Refs => Level::loaded(kind, "refs", self.git.refs().map(|refs| self.ref_rows(refs))),
            Kind::Status { worktree } => {
                let title = match worktree {
                    Some(p) => format!("status · {}", p.display()),
                    None => "status".into(),
                };
                let changes = self.git_at(worktree).and_then(|git| git.status());
                Level::loaded(kind.clone(), title, changes.map(|c| self.status_rows(worktree, c)))
            }
            Kind::Stashes => {
                let rows = self.git.stashes().map(|stashes| match stashes.is_empty() {
                    true => vec![self.note("no stashes")],
                    false => stashes.into_iter().map(|s| self.stash_row(s)).collect(),
                });
                Level::loaded(kind, "stashes", rows)
            }
            Kind::Worktrees => {
                let rows = self.git.worktrees();
                let rows = rows.map(|wts| wts.into_iter().map(|w| self.worktree_row(w)).collect());
                Level::loaded(kind, "worktrees", rows)
            }
            Kind::Diff(spec) => {
                let (title, text) = self.diff_text(spec);
                let (rows, map) = self.diff_rows(&text);
                let mut level = Level { diff_map: map, ..Level::new(kind.clone(), title, rows) };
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

    /// What a line of the header of a commit or tag is about, in its own column.
    fn label(&self, name: &str) -> Span<'static> {
        Span::styled(format!("{name:<8}"), self.theme.dim)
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
                let row =
                    Line::from(vec![self.label("tag"), Span::styled(format!("unreadable: {e}"), t.error)]);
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
        let mut rows =
            vec![Row::deco(Line::from(vec![self.label("tag"), Span::styled(tag.name.clone(), t.tag)]))];
        if let Some((name, email)) = &tag.tagger {
            rows.push(Row::deco(Line::from(vec![
                self.label("tagger"),
                Span::styled(name.clone(), t.author),
                Span::styled(format!(" <{email}>"), t.dim),
            ])));
        }
        if let Some(date) = &tag.date {
            rows.push(Row::deco(Line::from(vec![self.label("date"), Span::styled(date.clone(), t.date)])));
        }
        if tag.kind != "commit" {
            rows.push(Row::deco(Line::from(vec![
                self.label("object"),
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
        let mut rows = vec![
            Row::deco(Line::from(vec![self.label("commit"), Span::styled(info.hash.clone(), t.hash)])),
            Row::deco(Line::from(vec![
                self.label("author"),
                Span::styled(info.author.clone(), t.author),
                Span::styled(format!(" <{}>", info.email), t.dim),
            ])),
            Row::deco(Line::from(vec![self.label("date"), Span::styled(info.date.clone(), t.date)])),
        ];
        if !info.parents.is_empty() {
            let parents: Vec<&str> = info.parents.iter().map(|p| short(p)).collect();
            rows.push(Row::deco(Line::from(vec![
                self.label("parents"),
                Span::styled(parents.join(" "), t.hash),
            ])));
        }
        rows.push(Self::blank());
        // like `git log -i --grep`; an invalid pattern found nothing to open
        let grep =
            grep.and_then(|p| RegexBuilder::new(p).case_insensitive(true).multi_line(true).build().ok());
        let message = self.message(&mut rows, &info.message, grep);
        rows.push(Self::blank());
        let merge = info.parents.len() > 1;
        if merge {
            rows.push(self.resolution_row(&resolved));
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

    /// What a merge resolved by hand: the files it changed itself, if any.
    fn resolution_row(&self, resolved: &git::Result<Vec<String>>) -> Row<Item> {
        let t = self.theme;
        match resolved {
            Err(e) => Row::deco(Line::styled(format!("  resolution · unknown: {e}"), t.error)),
            Ok(files) if files.is_empty() => {
                Row::deco(Line::styled("  resolution · none: every change comes from a parent", t.dim))
            }
            Ok(files) => Row::new(
                Line::from(vec![
                    Span::styled("✱ ", t.prompt),
                    Span::styled("resolution", t.prompt),
                    Span::styled(format!(" · {} changed in the merge", plural(files.len(), "file")), t.dim),
                ]),
                Item::Resolution,
            ),
        }
    }

    /// `hit`: the file matches the content search (see `Kind::Commit`).
    fn file_row(&self, rev: Option<String>, f: FileChange, hit: bool) -> Row<Item> {
        let lead = if hit { Span::styled("● ", self.theme.prompt) } else { Span::raw("  ") };
        let mut spans = vec![lead, Span::styled(format!("{} ", f.status), self.theme.status(f.status))];
        if let Some(old) = &f.old {
            spans.push(Span::styled(format!("{old} → "), self.theme.dim));
        }
        spans.extend(path_spans(&f.path, self.theme));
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
                spans.extend(path_spans(&c.path, t));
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
        let opts = DiffOptions { both_contexts: self.config.split_diff, ..self.config.diff() };
        let (title, text) = match spec {
            DiffSpec::Commit { rev, file, .. } => {
                (format!("{}:{}", short(rev), file.path), self.git.commit_diff(rev, file, opts))
            }
            DiffSpec::Pickaxe { rev, pattern } => {
                (format!("{} · /{pattern}", short(rev)), self.git.pickaxe_diff(rev, pattern, opts))
            }
            DiffSpec::Combined { rev } => {
                let text =
                    self.git.combined(rev, opts).map(|files| files.into_iter().map(|(_, d)| d).collect());
                (format!("{} · resolution", short(rev)), text)
            }
            DiffSpec::Compare { a, b, file } => {
                (file.path.clone(), self.git.compare_diff(a, b.as_deref(), file, opts))
            }
            DiffSpec::Status { worktree, change } => {
                (change.path.clone(), self.git_at(worktree).and_then(|git| git.status_diff(change, opts)))
            }
            DiffSpec::Stash(name) => (name.clone(), self.git.stash_diff(name, opts)),
        };
        // the pane shows what went wrong rather than nothing
        let text = text.unwrap_or_else(|e| e.to_string());
        let mut flags = Vec::new();
        if opts.whitespace == Whitespace::Ignore {
            flags.push("-w".to_string());
        }
        if opts.context != git::DEFAULT_CONTEXT {
            flags.push(format!("-U{}", opts.context));
        }
        // a merge's combined diff stays a line diff, as with git
        if self.config.word_diff && !matches!(spec, DiffSpec::Combined { .. }) {
            flags.push("--word-diff".to_string());
        }
        match flags.is_empty() {
            true => (title, text),
            false => (format!("{title} ({})", flags.join(" ")), text),
        }
    }

    /// The rows of the unified diff `text`, as a line or word diff, unified
    /// or split, and where each is.
    fn diff_rows(&self, text: &str) -> (Vec<Row<Item>>, DiffMap) {
        let t = self.theme;
        let lines = match self.config.split_diff {
            true => split_lines(text, self.config.word_diff),
            false => diff_lines(text, self.config.word_diff),
        };
        let map = DiffMap::new(&lines);
        let line = |kind: DiffLine, l: &str| {
            let style = match kind {
                _ if is_note(l) => t.diff_meta,
                DiffLine::Meta => t.diff_meta,
                DiffLine::File => t.diff_file,
                DiffLine::Hunk(_) => t.diff_hunk,
                DiffLine::Add(_) => t.diff_add,
                DiffLine::Del(_) => t.diff_del,
                DiffLine::Context(_) => Style::new(),
            };
            Line::styled(expand_tabs(l), style)
        };
        // the side says whether a word is removed or added: no brackets
        let side = |side: Option<Side>| match side {
            Some(Side::Line(kind, l)) => line(kind, l),
            Some(Side::Words(parts)) => Line::from_iter(parts.into_iter().map(|(kind, text)| {
                let style = match kind {
                    Word::Same => Style::new(),
                    Word::Removed => t.diff_del_word,
                    Word::Added => t.diff_add_word,
                };
                Span::styled(expand_tabs(&text), style)
            })),
            None => Line::default(),
        };
        let mut rows: Vec<Row<Item>> = lines
            .into_iter()
            .map(|(kind, text)| match text {
                DiffText::Line(l) => Row::deco(line(kind, l)),
                DiffText::Split { old, new } => Row::split(side(old), side(new)),
                DiffText::Words(parts) => Row::deco(Line::from(
                    parts
                        .into_iter()
                        .map(|(kind, text)| {
                            let text = expand_tabs(&text);
                            match kind {
                                Word::Same => Span::raw(text),
                                Word::Removed => Span::styled(format!("[-{text}-]"), t.diff_del_word),
                                Word::Added => Span::styled(format!("{{+{text}+}}"), t.diff_add_word),
                            }
                        })
                        .collect::<Vec<_>>(),
                )),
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
        (rows, map)
    }

    fn blob_rows(&self, path: &str, bytes: &[u8]) -> Vec<Row<Item>> {
        if git::diff::is_binary(bytes) {
            return vec![self.note(&format!("(binary file, {} bytes)", bytes.len()))];
        }
        let text = String::from_utf8_lossy(bytes);
        let width = text.lines().count().to_string().len();
        let code: Vec<Vec<Span>> = match highlight::highlight(path, &text) {
            Some(lines) => lines
                .into_iter()
                .map(|spans| {
                    let styled =
                        |(tok, s): (_, String)| Span::styled(expand_tabs(&s), self.theme.syntax(tok));
                    spans.into_iter().map(styled).collect()
                })
                .collect(),
            None => text.lines().map(|l| vec![Span::raw(expand_tabs(l))]).collect(),
        };
        code.into_iter()
            .enumerate()
            .map(|(i, mut line)| {
                line.insert(0, Span::styled(format!("{:>width$} ", i + 1), self.theme.line_number));
                Row::deco(Line::from(line))
            })
            .collect()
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
                Some(code) => {
                    spans.extend(code[i].iter().map(|(tok, s)| Span::styled(expand_tabs(s), t.syntax(*tok))))
                }
                None => spans.push(Span::raw(expand_tabs(&l.text))),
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
            ("word_diff", "true: diffs start as with --word-diff"),
            ("split_diff", "true: diffs start split, old on the left, new on the right"),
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

/// A line of a diff as shown: a line of the unified diff, a line of a word
/// diff in parts, or the lines of the old and the new version side by side
/// in a split diff, at least one of them.
enum DiffText<'a> {
    Line(&'a str),
    Words(Vec<(Word, String)>),
    Split { old: Option<Side<'a>>, new: Option<Side<'a>> },
}

/// A side of a row of a split diff, its marker column included.
enum Side<'a> {
    Line(DiffLine, &'a str),
    Words(Parts),
}

impl Side<'_> {
    fn is_note(&self) -> bool {
        matches!(self, Side::Line(_, l) if is_note(l))
    }
}

/// The removed lines `old` and the added lines `new` of a run as sides of a
/// split diff, line or word diff.
fn sides<'a>(
    old: &[(DiffLine, &'a str)],
    new: &[(DiffLine, &'a str)],
    words: bool,
) -> (Vec<Side<'a>>, Vec<Side<'a>>) {
    let text = |lines: &[(DiffLine, &'a str)]| -> Vec<&'a str> {
        lines.iter().filter(|(_, l)| !is_note(l)).map(|(_, l)| &l[1..]).collect()
    };
    let (removed, added) = match words {
        true => git::diff::word_sides(&text(old), &text(new)),
        false => Default::default(),
    };
    let side = |lines: &[(DiffLine, &'a str)], parts: Vec<Parts>, kind: Word| {
        let mut parts = parts.into_iter();
        let sides = lines.iter().map(|&(line, l)| match is_note(l) {
            true => Side::Line(line, l),
            false => match parts.next() {
                Some(mut p) => {
                    p.insert(0, (kind, l[..1].to_string()));
                    Side::Words(p)
                }
                None => Side::Line(line, l),
            },
        });
        sides.collect::<Vec<_>>()
    };
    (side(old, removed, Word::Removed), side(new, added, Word::Added))
}

impl DiffText<'_> {
    /// Whether the row only has notes, see [`is_note`].
    fn is_note(&self) -> bool {
        match self {
            DiffText::Line(l) => is_note(l),
            DiffText::Words(_) => false,
            DiffText::Split { old, new } => [old, new].into_iter().flatten().all(Side::is_note),
        }
    }

    /// Whether this is a line of a word diff with removed words.
    fn has_removed_words(&self) -> bool {
        matches!(self, DiffText::Words(parts) if parts.iter().any(|(kind, _)| *kind == Word::Removed))
    }
}

/// Whether the line `l` of a diff says something of the line above it:
/// `\ No newline at end of file`.
fn is_note(l: &str) -> bool {
    l.starts_with('\\')
}

/// The rows of a run of removed lines `old` and the added lines `new` after
/// them in a split diff, taking them.
fn split_run<'a>(
    old: &mut Vec<(DiffLine, &'a str)>,
    new: &mut Vec<(DiffLine, &'a str)>,
    words: bool,
) -> Vec<(DiffLine, DiffText<'a>)> {
    if old.is_empty() && new.is_empty() {
        return Vec::new();
    }
    let (old, new) = (std::mem::take(old), std::mem::take(new));
    // a row is where its new line is, else its old one
    let kind = |i: usize| {
        let lines = [new.get(i), old.get(i)].into_iter().flatten();
        lines.min_by_key(|(_, l)| is_note(l)).map(|l| l.0)
    };
    let (left, right) = sides(&old, &new, words);
    let (mut left, mut right) = (left.into_iter(), right.into_iter());
    (0..).map_while(kind).map(|k| (k, DiffText::Split { old: left.next(), new: right.next() })).collect()
}

/// The lines of the unified diff `text`, each with the note after it.
fn noted_lines(text: &str) -> impl Iterator<Item = (&str, Option<&str>)> {
    let mut lines = text.lines().peekable();
    std::iter::from_fn(move || Some((lines.next()?, lines.next_if(|l| is_note(l)))))
}

/// The lines of the unified diff `text` as a split diff, line or word diff,
/// each with its kind. The removed lines of a run are paired in order with
/// the added lines after them. Headers and combined diffs are kept as they
/// are. A context line has the old one of `DiffOptions::both_contexts` on
/// its left.
fn split_lines(text: &str, words: bool) -> Vec<(DiffLine, DiffText<'_>)> {
    let mut out = Vec::new();
    let (mut old, mut new) = (Vec::new(), Vec::new());
    let mut old_context = None;
    let mut kind = DiffLine::default();
    for (l, note) in noted_lines(text) {
        kind = kind.next(l);
        let lines = [Some(l), note].into_iter().flatten();
        match kind {
            DiffLine::Del(1) => {
                if !new.is_empty() {
                    out.extend(split_run(&mut old, &mut new, words));
                }
                old.extend(lines.map(|l| (kind, l)));
            }
            DiffLine::Add(1) => new.extend(lines.map(|l| (kind, l))),
            DiffLine::Context(1) => {
                if let Some(old_l) = l.strip_prefix('<') {
                    old_context = Some((old_l, note));
                    continue;
                }
                let (old_l, old_note) = old_context.take().unwrap_or((l, note));
                out.extend(split_run(&mut old, &mut new, words));
                let side = |l| Side::Line(kind, l);
                out.push((kind, DiffText::Split { old: Some(side(old_l)), new: Some(side(l)) }));
                if note.or(old_note).is_some() {
                    out.push((kind, DiffText::Split { old: old_note.map(side), new: note.map(side) }));
                }
            }
            _ => {
                out.extend(split_run(&mut old, &mut new, words));
                out.extend(lines.map(|l| (kind, DiffText::Line(l))));
            }
        }
    }
    out.extend(split_run(&mut old, &mut new, words));
    out
}

/// The lines of the unified diff `text` as shown, line or word diff, each
/// with its kind. A line of a word diff is a line of the new version, or
/// removed words only, at the place of the line after them.
fn diff_lines(text: &str, words: bool) -> Vec<(DiffLine, DiffText<'_>)> {
    let mut state = DiffLine::default();
    let mut line = |l| {
        state = state.next(l);
        (state, DiffText::Line(l))
    };
    if !words {
        return text.lines().map(line).collect();
    }
    git::diff::word_diff(text)
        .into_iter()
        .map(|l| match l {
            WordLine::Kept(l) => line(l),
            WordLine::Words { parts, removed } => {
                (if removed { DiffLine::Del(1) } else { DiffLine::Context(1) }, DiffText::Words(parts))
            }
        })
        .collect()
}

/// The place of a row in a diff, see [`DiffMap`]: file, line, rank.
type Position = (usize, u32, u32);

/// The rank of a line of the new version, after the removed lines before it.
const NEW_LINE: u32 = u32::MAX;

/// Where a row of a diff is, see [`DiffMap`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Place {
    at: Position,
    /// The place of the removed line that shares the row of the new line
    /// `at`: in a split diff, or at the end of removed lines in a word diff.
    removed: Option<Position>,
    /// Whether `at` is an added line.
    added: bool,
    /// Whether the row starts a file or a hunk.
    starts: bool,
}

impl Place {
    /// Whether the line at `at` is on this row.
    fn has(&self, at: Position) -> bool {
        self.at == at || self.removed == Some(at)
    }
}

/// The new line at `at`; of a removed line, the added one paired with it as
/// in a split diff, in order within their run, or the line it would be.
fn new_line((_, line, rank): Position) -> u32 {
    match rank {
        0 | NEW_LINE => line,
        _ => line + rank - 1,
    }
}

/// Where each row of a diff is, and the `diff` header of each of its files,
/// kept from when the rows were made: in a word diff, a line of text has no
/// marker column, so its text cannot tell it from a header.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DiffMap {
    /// The position of a row is the number of its file in the diff, its line
    /// in the file's new version, then its rank among the rows at that line:
    /// 0 for a hunk header, the removed lines before it from 1, then the
    /// line itself (`NEW_LINE`). File headers are at line 0. What stays put
    /// when the context grows or shrinks, or the diff turns into a word
    /// diff or a split one.
    rows: Vec<Place>,
    headers: Vec<String>,
}

impl DiffMap {
    fn new(lines: &[(DiffLine, DiffText)]) -> DiffMap {
        // the next new line, the one the removed lines of the run are before,
        // and how many of them there were
        let (mut file, mut next, mut run, mut removed) = (0, 0u32, 0u32, 0u32);
        let mut headers = Vec::new();
        let mut rows: Vec<Place> = Vec::with_capacity(lines.len());
        for (kind, text) in lines {
            if text.is_note() {
                // with the line above it
                let at = rows.last().map_or((file, 0, 0), |p| p.at);
                rows.push(Place { at, ..Default::default() });
                continue;
            }
            let l = if let DiffText::Line(l) = text { l } else { "" };
            let mut place = Place { at: (file, 0, 0), ..Default::default() };
            match kind {
                DiffLine::Meta | DiffLine::File => {
                    if l.starts_with("diff ") {
                        file += 1;
                        headers.push(l.to_string());
                        place.starts = true;
                    }
                    place.at = (file, 0, 0);
                    (next, run, removed) = (0, 0, 0);
                }
                DiffLine::Hunk(_) => {
                    // the new side's range, the last one: `+start[,len]`
                    let range = l.split(' ').skip(1).find_map(|w| w.strip_prefix('+')).unwrap_or("");
                    let (start, len) = range.split_once(',').unwrap_or((range, "1"));
                    let start: u32 = start.parse().unwrap_or(0);
                    next = if len == "0" { start + 1 } else { start };
                    (run, removed) = (next, 0);
                    place.at = (file, next, 0);
                    place.starts = true;
                }
                DiffLine::Del(_) => {
                    removed += 1;
                    place.at = (file, run, removed);
                }
                DiffLine::Add(_) | DiffLine::Context(_) => {
                    place.at = (file, next, NEW_LINE);
                    place.added = matches!(kind, DiffLine::Add(_));
                    next += 1;
                    let pairs = place.added
                        && matches!(text, DiffText::Split { old: Some(side), .. } if !side.is_note());
                    if pairs || removed > 0 && text.has_removed_words() {
                        removed += 1;
                        place.removed = Some((file, run, removed));
                    }
                    if !matches!((kind, text), (DiffLine::Add(_), DiffText::Split { .. })) {
                        // the added lines of a split run share it with the
                        // removed ones; elsewhere they end it
                        (run, removed) = (next, 0);
                    }
                }
            }
            rows.push(place);
        }
        DiffMap { rows, headers }
    }

    /// Whether row `row` starts a file or a hunk.
    pub fn starts_section(&self, row: usize) -> bool {
        self.rows.get(row).is_some_and(|p| p.starts)
    }

    /// The added line paired with the removed line of row `row`, as a split
    /// diff pairs them: in order, within their run.
    fn paired(&self, row: usize) -> Option<Position> {
        let place = self.rows.get(row)?;
        if place.removed.is_some() {
            return Some(place.at);
        }
        let (file, line, rank) = place.at;
        if rank == 0 || rank == NEW_LINE {
            return None;
        }
        let pair = (file, new_line(place.at), NEW_LINE);
        let in_run = |p: &&Place| p.added || (p.at.0, p.at.1) == (file, line) && p.at.2 != NEW_LINE;
        self.rows[row..].iter().take_while(in_run).find(|p| p.at == pair).map(|p| p.at)
    }

    /// The number in `new` of file `file`: the one with the same header.
    fn file_in(&self, file: usize, new: &DiffMap) -> Option<usize> {
        match file {
            0 => Some(0),
            // file `n` of a diff is the one under its `n`th header, from 1
            _ => new.headers.iter().position(|h| *h == self.headers[file - 1]).map(|i| i + 1),
        }
    }

    /// Whether this is the combined diff of a merge, which is never split.
    pub fn combined(&self) -> bool {
        self.headers.iter().any(|h| h.starts_with("diff --cc "))
    }
}

/// The row of diff `new` showing what row `at` of diff `old` showed: the
/// same line of the same file, or the next one left. Of a removed line and
/// a new one on the same row, it is the removed one, which comes first in a
/// unified diff; a removed line no longer shown is where the added line
/// paired with it is. A file is known by its `diff` header, not by its
/// place: `-w` leaves out the files that only changed whitespace, and the
/// context changes which files a merge's resolution shows. When the file is
/// gone, the first of the files after it that is still there. `None` when
/// the row is past what `new` shows.
pub fn diff_anchor(old: &DiffMap, at: usize, new: &DiffMap) -> Option<usize> {
    let place = old.rows.get(at)?;
    let (file, line, rank) = place.removed.unwrap_or(place.at);
    let same_file = old.file_in(file, new);
    let target = match same_file {
        Some(n) => (n, line, rank),
        None => ((file + 1..=old.headers.len()).find_map(|f| old.file_in(f, new))?, 0, 0),
    };
    let find = |target| new.rows.iter().position(|p| p.has(target));
    let paired = || {
        let (_, line, rank) = old.paired(at)?;
        find((same_file?, line, rank))
    };
    // a split diff has removed lines after the new lines they are before:
    // look for the line itself first
    find(target).or_else(paired).or_else(|| new.rows.iter().position(|p| p.at >= target))
}

/// Which of the matches of a find in diff `new`, on rows `hits`, is the one
/// on row `at` of diff `old`: the one on a line of that row, else the
/// nearest one in the file, a removed line being where the added line
/// paired with it is. When the file has none, the first one after it.
pub fn match_anchor(old: &DiffMap, at: usize, new: &DiffMap, hits: &[usize]) -> Option<usize> {
    let place = old.rows.get(at)?;
    let nearest = old.file_in(place.at.0, new).and_then(|file| {
        let moved = |(_, line, rank): Position| (file, line, rank);
        let lines = [place.removed.map(moved), Some(moved(place.at))];
        let distance = |p: &Place| {
            let same = lines.iter().flatten().any(|&l| p.has(l));
            (!same, new_line(p.at).abs_diff(new_line(place.at)))
        };
        let places = hits.iter().enumerate().filter_map(|(i, &h)| Some((i, new.rows.get(h)?)));
        places.filter(|(_, p)| p.at.0 == file).min_by_key(|(_, p)| distance(p)).map(|(i, _)| i)
    });
    nearest.or_else(|| {
        let from = diff_anchor(old, at, new)?;
        hits.iter().position(|&h| h >= from)
    })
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

/// `s` with each tab as four spaces: a terminal would jump to its own tab stops.
fn expand_tabs(s: &str) -> String {
    s.replace('\t', "    ")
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
const COMMANDS: &[(&str, &str)] = &[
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
    use super::*;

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

    /// The map of the rows of unified diff `text`, as a line or word diff,
    /// and the text of each row.
    fn mapped(text: &str, words: bool) -> (DiffMap, Vec<String>) {
        let lines = diff_lines(text, words);
        let texts = lines
            .iter()
            .map(|(_, t)| match t {
                DiffText::Line(l) => l.to_string(),
                DiffText::Words(parts) => parts
                    .iter()
                    .map(|(k, t)| match k {
                        Word::Same => t.clone(),
                        Word::Removed => format!("[-{t}-]"),
                        Word::Added => format!("{{+{t}+}}"),
                    })
                    .collect(),
                DiffText::Split { .. } => unreachable!("not a split diff"),
            })
            .collect();
        (DiffMap::new(&lines), texts)
    }

    fn row(texts: &[String], text: &str) -> usize {
        texts.iter().position(|l| l == text).unwrap_or_else(|| panic!("{text:?} in {texts:?}"))
    }

    #[test]
    fn diff_anchor_finds_a_file_by_its_header_not_its_place() {
        let a = "diff --git a/a b/a\n@@ -1 +1 @@\n-x\n+x \n";
        let b = "diff --git a/b b/b\n@@ -5,3 +5,3 @@\n 5\n-6\n+six\n 7\n";
        let c = "diff --git a/c b/c\n@@ -9 +9 @@\n-9\n+nine\n";
        let (all, all_t) = mapped(&format!("{a}{b}{c}"), false);
        let (without_a, without_t) = mapped(&format!("{b}{c}"), false);
        // a file before it left: the same line of the same file
        let same = |text: &str| diff_anchor(&all, row(&all_t, text), &without_a);
        assert_eq!(same("+six"), Some(row(&without_t, "+six")));
        assert_eq!(same("-9"), Some(row(&without_t, "-9")));
        // the file itself left: the start of the next one still there
        assert_eq!(same("-x"), Some(0));
        // fewer context lines: the next line still shown
        let (short, _) = mapped("diff --git a/b b/b\n@@ -6 +6 @@\n-6\n+six\n", false);
        let (b_map, _) = mapped(&format!("{b}{c}"), false);
        assert_eq!(diff_anchor(&b_map, 2, &short), Some(1), "from ` 5` to the hunk of `-6`");
        assert_eq!(diff_anchor(&b_map, 5, &short), None, "` 7` is past the end");
    }

    #[test]
    fn diff_anchor_crosses_between_line_and_word_diffs() {
        let text = "diff --git a/f b/f\n@@ -1,6 +1,6 @@\n a\n-old b\n+new b\n c\n-gone\n d\n+-dash\n e\n";
        let ((lines, lt), (words, wt)) = (mapped(text, false), mapped(text, true));
        let to_words = |text: &str| diff_anchor(&lines, row(&lt, text), &words);
        assert_eq!(to_words("+new b"), Some(row(&wt, "[-old-]{+new+} b")));
        assert_eq!(to_words("-old b"), Some(row(&wt, "[-old-]{+new+} b")), "removed: at the next line");
        assert_eq!(to_words(" c"), Some(row(&wt, "c")));
        assert_eq!(to_words("-gone"), Some(row(&wt, "[-gone-]")));
        let to_lines = |text: &str| diff_anchor(&words, row(&wt, text), &lines);
        assert_eq!(to_lines("d"), Some(row(&lt, " d")), "removed words alone take no new line");
        assert_eq!(to_lines("{+-dash+}"), Some(row(&lt, "+-dash")));
        // a new line that starts and ends with removed words, a context line
        // that looks like removed words, a removed blank line
        let text = "diff --git a/f b/f\n@@ -1,6 +1,4 @@\n-foo bar baz\n-\n+qux bar\n [-x-]\n-\n-gone\n y\n";
        let ((lines, lt), (words, wt)) = (mapped(text, false), mapped(text, true));
        assert_eq!(wt[2..], ["[-foo-]{+qux+} bar[-baz-]", "[-x-]", "", "[-gone-]", "y"]);
        let to_lines = |row: usize| diff_anchor(&words, row, &lines);
        assert_eq!(to_lines(2), Some(row(&lt, "+qux bar")), "a new line");
        assert_eq!(to_lines(3), Some(row(&lt, " [-x-]")), "a context line");
        assert_eq!((lt[6].as_str(), to_lines(4)), ("-", Some(6)), "a removed blank line");
        assert_eq!(to_lines(6), Some(row(&lt, " y")));
    }

    #[test]
    fn a_word_diff_tells_headers_from_text_that_looks_like_them() {
        let text = "diff --git a/p b/p\n@@ -1,3 +1,3 @@\n diff --git a/x b/x\n-old\n+new\n @@ -1 +1 @@\n";
        let (words, wt) = mapped(text, true);
        let (lines, _) = mapped(text, false);
        assert_eq!(wt[2], "diff --git a/x b/x");
        let starts: Vec<usize> = (0..wt.len()).filter(|&i| words.starts_section(i)).collect();
        assert_eq!(starts, [0, 1], "only the real file and hunk headers: {wt:?}");
        assert_eq!(words.headers, ["diff --git a/p b/p"]);
        assert_eq!(diff_anchor(&words, row(&wt, "@@ -1 +1 @@"), &lines), Some(5));
    }

    #[test]
    fn diff_positions_follow_the_new_side_of_each_file() {
        let text = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,3 +1,3 @@ fn\n a\n-b\n+B\n c\n\
                    @@ -9,0 +10,1 @@\n+x\ndiff --cc g\n@@@ -1 -1 +1 @@@\n- y\n++z\n";
        let positions = |text: &str| {
            let (map, _) = mapped(text, false);
            map.rows.iter().map(|r| r.at).collect::<Vec<_>>()
        };
        assert_eq!(
            positions(text),
            [
                (1, 0, 0),
                (1, 0, 0),
                (1, 0, 0),
                (1, 1, 0),
                (1, 1, NEW_LINE),
                (1, 2, 1),
                (1, 2, NEW_LINE),
                (1, 3, NEW_LINE),
                (1, 10, 0),
                (1, 10, NEW_LINE),
                (2, 0, 0),
                (2, 1, 0),
                (2, 1, 1),
                (2, 1, NEW_LINE)
            ]
        );
        // an empty new side starts after its line
        assert_eq!(positions("diff --git a/f b/f\n@@ -3 +2,0 @@\n-gone\n")[2], (1, 3, 1));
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
    fn help_lists_every_action_and_command() {
        // the tests run in the crate's directory, a git checkout
        let git = Git::discover(std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        let config = Config::default();
        let ctx = Ctx {
            git: &git,
            config: &config,
            theme: &Theme::default(),
            keymap: &Keymap::default(),
            filter: &config.filters[0],
            remotes: &[],
            counts: &Counts::default(),
        };
        let rows: Vec<String> = ctx.load(Kind::Help).list.rows().iter().map(|r| r.text()).collect();
        for a in Action::ALL {
            let end = format!("{}  ({})", a.description(), a.name());
            assert!(rows.iter().any(|r| r.ends_with(&end)), "{end:?} in {rows:#?}");
        }
        for (cmd, desc) in COMMANDS {
            let listed = |r: &String| r.starts_with(&format!("  :{cmd} ")) && r.ends_with(desc);
            assert!(rows.iter().any(listed), "{cmd:?} in {rows:#?}");
        }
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

    #[test]
    fn the_commit_in_context_is_the_one_shown_never_one_of_a_comparison() {
        let file = |rev: &str| {
            let change = FileChange { status: 'M', path: "a".into(), old: None };
            Row::new(Line::raw("a"), Item::File { rev: Some(rev.into()), change: Box::new(change) })
        };
        let shown = Kind::Commit { rev: "c0ffee".into(), pickaxe: None, grep: None };
        let commit = Level::new(shown, "commit", vec![file("c0ffee")]);
        assert_eq!(commit.context_commit(), Some("c0ffee"));
        let compare = Kind::Compare { a: "aaa".into(), b: Some("bbb".into()) };
        assert_eq!(Level::new(compare, "compare", vec![file("bbb")]).context_commit(), None);
        let log = Level::new(Kind::Graph { title: String::new(), args: vec![] }, "log", vec![]);
        assert_eq!(log.context_commit(), None);
    }
}
