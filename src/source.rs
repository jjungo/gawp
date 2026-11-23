//! What can be shown, how it is loaded from git and rendered into rows, and
//! what opens when you drill into an item.
//!
//! Each screen is a `Level` of some `Kind`. `Ctx::child` maps the selected
//! item of a level to the `Kind` that `open` pushes (and the preview shows).

use crate::config::{Config, Filter};
use crate::git::{
    self, Area, Change, Commit, FileChange, FileCommit, Git, Ref, RefKind, Stash, TreeKind, Worktree,
    short_age,
};
use crate::highlight;
use crate::keymap::{Action, Keymap};
use crate::list::{Field, List, Row};
use crate::theme::Theme;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use std::path::PathBuf;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    Commit {
        rev: String,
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
    Commit { rev: String, file: FileChange },
    Compare { a: String, b: Option<String>, file: FileChange },
    Status { worktree: Option<PathBuf>, change: Change },
    Stash(String),
}

impl Kind {
    /// Text levels scroll instead of selecting.
    pub fn is_text(&self) -> bool {
        matches!(self, Kind::Diff(_) | Kind::Blob { .. } | Kind::Help)
    }

    /// Graph of commits whose diff matches `pattern` (`git log -G`), on top of `base` arguments.
    pub fn content(base: &[String], pattern: &str) -> Kind {
        let mut args = base.to_vec();
        args.extend(["-G".to_string(), pattern.to_string()]);
        Kind::Graph { title: format!("content · {pattern}"), args }
    }

    /// The pattern and base arguments of a content search graph.
    pub fn content_search(&self) -> Option<(&str, &[String])> {
        match self {
            Kind::Graph { args, .. } => match args.as_slice() {
                [base @ .., g, pattern] if g == "-G" => Some((pattern.as_str(), base)),
                _ => None,
            },
            _ => None,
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
    /// A file of a commit or comparison; `rev` holds this version (`None`: working tree).
    File {
        rev: Option<String>,
        change: FileChange,
    },
    FileCommit(FileCommit),
    Ref(Ref),
    Change {
        worktree: Option<PathBuf>,
        change: Change,
    },
    Stash(Stash),
    Entry {
        rev: String,
        path: String,
        kind: TreeKind,
    },
    Worktree(Worktree),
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
    /// Stable identity, used to keep the selection across reloads.
    pub fn key(&self) -> String {
        match self {
            Item::View(v) => v.name().into(),
            Item::Commit(c) => c.hash.clone(),
            Item::File { change, .. } => change.path.clone(),
            Item::FileCommit(f) => f.commit.hash.clone(),
            Item::Ref(r) => format!("{:?}:{}", r.kind, r.name),
            Item::Change { change, .. } => format!("{:?}:{}", change.area, change.path),
            Item::Stash(s) => s.subject.clone(),
            Item::Entry { path, .. } => path.clone(),
            Item::Worktree(w) => w.path.display().to_string(),
        }
    }

    /// The revision this item stands for, if any.
    pub fn rev(&self) -> Option<&str> {
        match self {
            Item::Commit(c) => Some(&c.hash),
            Item::FileCommit(f) => Some(&f.commit.hash),
            Item::Ref(r) => Some(&r.name),
            Item::Stash(s) => Some(&s.name),
            Item::Worktree(w) => Some(&w.head),
            _ => None,
        }
    }

    pub fn file(&self) -> Option<FileRef> {
        let (rev, path, worktree) = match self {
            Item::File { rev, change } => (rev.clone(), &change.path, None),
            Item::FileCommit(f) => (Some(f.commit.hash.clone()), &f.file.path, None),
            Item::Change { worktree, change } => (None, &change.path, worktree.clone()),
            Item::Entry { rev, path, kind: TreeKind::File | TreeKind::Link } => {
                (Some(rev.clone()), path, None)
            }
            _ => return None,
        };
        Some(FileRef { rev, path: path.clone(), worktree })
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
}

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

    /// Look for `needle` in a text view; the current match becomes the first
    /// one at or below the top of the screen.
    pub fn set_find(&mut self, needle: &str) {
        self.find = needle.to_string();
        self.hits = (0..self.list.len())
            .filter(|&i| self.list.row(i).is_some_and(|r| crate::find::matches(&r.text(), needle)))
            .collect();
        self.hit = self.hits.iter().position(|&h| h >= self.list.offset).unwrap_or(0);
    }

    /// Row of the current match.
    pub fn current_hit(&self) -> Option<usize> {
        self.hits.get(self.hit).copied()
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
}

impl Ctx<'_> {
    /// The kind that opens from the selected item of `level`.
    pub fn child(&self, level: &Level) -> Option<Kind> {
        let item = level.selected()?;
        Some(match (item, &level.kind) {
            (Item::View(v), _) => match v {
                View::Graph => Kind::graph(self.filter),
                View::Refs => Kind::Refs,
                View::Status => Kind::Status { worktree: None },
                View::Stashes => Kind::Stashes,
                View::Worktrees => Kind::Worktrees,
            },
            (Item::Commit(c), _) => Kind::Commit { rev: c.hash.clone() },
            (Item::File { change, .. }, Kind::Commit { rev }) => {
                Kind::Diff(DiffSpec::Commit { rev: rev.clone(), file: change.clone() })
            }
            (Item::File { change, .. }, Kind::Compare { a, b }) => {
                Kind::Diff(DiffSpec::Compare { a: a.clone(), b: b.clone(), file: change.clone() })
            }
            (Item::File { .. }, _) => return None,
            (Item::FileCommit(f), _) => {
                Kind::Diff(DiffSpec::Commit { rev: f.commit.hash.clone(), file: f.file.clone() })
            }
            (Item::Ref(r), _) => {
                Kind::Graph { title: format!("log · {}", r.name), args: vec![r.name.clone()] }
            }
            (Item::Change { worktree, change }, _) => {
                Kind::Diff(DiffSpec::Status { worktree: worktree.clone(), change: change.clone() })
            }
            (Item::Stash(s), _) => Kind::Diff(DiffSpec::Stash(s.name.clone())),
            (Item::Entry { rev, path, kind: TreeKind::Dir }, _) => {
                Kind::Tree { rev: rev.clone(), dir: path.clone() }
            }
            (Item::Entry { rev, path, kind: TreeKind::File | TreeKind::Link }, _) => {
                Kind::Blob { rev: rev.clone(), path: path.clone() }
            }
            (Item::Entry { kind: TreeKind::Submodule, .. }, _) => return None,
            (Item::Worktree(w), _) => Kind::Status { worktree: Some(w.path.clone()) },
        })
    }

    pub fn load(&self, kind: Kind) -> Level {
        match &kind {
            Kind::Views => self.views(kind),
            Kind::Graph { args, .. } => {
                let result = self.git.graph(args, self.config.log_limit);
                self.graph_level(kind, result)
            }
            Kind::Commit { rev } => self.commit(rev.clone(), kind.clone()),
            Kind::Compare { a, b } => {
                let title = format!("{} ↔ {}", short(a), b.as_deref().map_or("worktree", short));
                match self.git.compare_files(a, b.as_deref()) {
                    Ok(files) => {
                        let mut rows = vec![self.section(format!("{} differ", plural(files.len(), "file")))];
                        rows.extend(files.into_iter().map(|f| self.file_row(b.clone(), f)));
                        Level::new(kind.clone(), title, rows)
                    }
                    Err(e) => Level::failed(kind.clone(), title, e),
                }
            }
            Kind::Tree { rev, dir } => {
                let title = format!("{}:{}", short(rev), if dir.is_empty() { "/" } else { dir });
                match self.git.tree(rev, dir) {
                    Ok(entries) => {
                        let rows = entries
                            .into_iter()
                            .map(|e| {
                                let path =
                                    if dir.is_empty() { e.name.clone() } else { format!("{dir}/{}", e.name) };
                                let line = match e.kind {
                                    TreeKind::Dir => Line::from(vec![
                                        Span::styled("▸ ", self.theme.dir),
                                        Span::styled(format!("{}/", e.name), self.theme.dir),
                                    ]),
                                    TreeKind::File => Line::from(vec![
                                        Span::raw("  "),
                                        Span::styled(e.name.clone(), self.theme.file),
                                    ]),
                                    TreeKind::Link => Line::from(vec![
                                        Span::raw("  "),
                                        Span::styled(e.name.clone(), self.theme.file),
                                        Span::styled(" ↪", self.theme.dim),
                                    ]),
                                    TreeKind::Submodule => Line::from(vec![
                                        Span::raw("  "),
                                        Span::styled(format!("{} @submodule", e.name), self.theme.dim),
                                    ]),
                                };
                                let fields = vec![(Field::Path, path.clone())];
                                Row::new(line, Item::Entry { rev: rev.clone(), path, kind: e.kind })
                                    .with_fields(fields)
                            })
                            .collect();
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
                match self.git.file_log(path, self.config.log_limit) {
                    Ok(log) if log.is_empty() => {
                        Level::new(kind.clone(), title, vec![self.note("no history")])
                    }
                    Ok(log) => {
                        let w = author_width(log.iter().map(|f| &f.commit));
                        let rows = log.into_iter().map(|f| self.file_commit_row(f, w)).collect();
                        Level::new(kind.clone(), title, rows)
                    }
                    Err(e) => Level::failed(kind.clone(), title, e),
                }
            }
            Kind::Refs => match self.git.refs() {
                Ok(refs) => Level::new(kind, "refs", self.ref_rows(refs)),
                Err(e) => Level::failed(kind, "refs", e),
            },
            Kind::Status { worktree } => {
                let git = worktree.as_deref().map_or_else(|| self.git.clone(), |p| self.git.at(p));
                let title = match worktree {
                    Some(p) => format!("status · {}", p.display()),
                    None => "status".into(),
                };
                match git.status() {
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
                Level::new(kind.clone(), title, self.diff_rows(&text))
            }
            Kind::Help => Level::new(kind, "help", self.help_rows()),
        }
    }

    /// A graph level from `git log --graph` output (loaded here or in the background).
    pub fn graph_level(&self, kind: Kind, result: git::Result<Vec<git::GraphLine>>) -> Level {
        let title = match &kind {
            Kind::Graph { title, .. } => title.clone(),
            _ => String::new(),
        };
        match result {
            Ok(lines) if lines.is_empty() => Level::new(kind, title, vec![self.note("no commits")]),
            Ok(lines) => {
                let w = author_width(lines.iter().filter_map(|l| l.commit.as_ref()));
                let rows = lines.into_iter().map(|l| self.graph_row(l, w)).collect();
                Level::new(kind, title, rows)
            }
            Err(e) => Level::failed(kind, title, e),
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

    fn age(&self, date: &str) -> Span<'static> {
        let age = short_age(date);
        // right-aligned, exactly AGE_WIDTH columns
        let shown = match AGE_WIDTH.checked_sub(age.width()) {
            Some(pad) => format!("{}{age}", " ".repeat(pad)),
            None => fit(&age, AGE_WIDTH),
        };
        Span::styled(format!("{shown} "), self.theme.date)
    }

    fn author(&self, name: &str, width: usize) -> Span<'static> {
        Span::styled(format!("{} ", fit(name, width)), self.theme.author)
    }

    /// Path with a dimmed directory part.
    fn path_spans(&self, path: &str) -> Vec<Span<'static>> {
        match path.rfind('/') {
            Some(i) => vec![
                Span::styled(path[..=i].to_string(), self.theme.dim),
                Span::styled(path[i + 1..].to_string(), self.theme.file),
            ],
            None => vec![Span::styled(path.to_string(), self.theme.file)],
        }
    }

    /// `HEAD -> main, origin/main, tag: v1` as styled chips.
    fn ref_spans(&self, refs: &str) -> Vec<Span<'static>> {
        let mut spans = Vec::new();
        for r in refs.split(", ").filter(|r| !r.is_empty()) {
            let (text, style) = if let Some(b) = r.strip_prefix("HEAD -> ") {
                (format!("●{b}"), self.theme.head)
            } else if r == "HEAD" {
                ("●HEAD".to_string(), self.theme.head)
            } else if let Some(t) = r.strip_prefix("tag: ") {
                (format!("◆{t}"), self.theme.tag)
            } else if self.remotes.iter().any(|rem| r.starts_with(&format!("{rem}/"))) {
                (r.to_string(), self.theme.remote)
            } else {
                (r.to_string(), self.theme.branch)
            };
            spans.push(Span::styled(format!("[{text}]"), style));
            spans.push(Span::raw(" "));
        }
        spans
    }

    fn graph_spans(&self, graph: &str) -> Vec<Span<'static>> {
        graph
            .chars()
            .enumerate()
            .map(|(i, c)| {
                let style = Style::new().fg(self.theme.lane(i / 2));
                let c = match c {
                    '*' => '●',
                    other => other,
                };
                Span::styled(c.to_string(), style)
            })
            .collect()
    }

    // ------------------------------------------------------------ rows per kind

    fn views(&self, kind: Kind) -> Level {
        let count = |n: Option<usize>| n.filter(|&n| n > 0).map(|n| n.to_string()).unwrap_or_default();
        let rows = View::ALL
            .iter()
            .map(|&v| {
                let n = match v {
                    View::Status => count(self.git.status().ok().map(|s| s.len())),
                    View::Stashes => count(self.git.stashes().ok().map(|s| s.len())),
                    View::Worktrees => count(self.git.worktrees().ok().map(|w| w.len()).filter(|&n| n > 1)),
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

    fn graph_row(&self, l: git::GraphLine, author_w: usize) -> Row<Item> {
        let gutter = AGE_WIDTH + 1 + author_w + 1; // same columns as `age` + `author`
        match l.commit {
            None => {
                let mut spans = vec![Span::raw(" ".repeat(gutter))];
                spans.extend(self.graph_spans(&l.graph));
                Row::deco(Line::from(spans))
            }
            Some(c) => {
                let mut spans = vec![self.age(&c.date), self.author(&c.author, author_w)];
                spans.extend(self.graph_spans(&l.graph));
                spans.push(Span::styled(format!("{} ", c.short), self.theme.hash));
                spans.extend(self.ref_spans(&c.refs));
                spans.push(Span::styled(c.subject.clone(), self.theme.subject));
                let fields = commit_fields(&c);
                Row::new(Line::from(spans), Item::Commit(c)).with_fields(fields)
            }
        }
    }

    fn commit(&self, rev: String, kind: Kind) -> Level {
        let title = format!("commit {}", short(&rev));
        let info = match self.git.commit_info(&rev) {
            Ok(i) => i,
            Err(e) => return Level::failed(kind, title, e),
        };
        let files = match self.git.commit_files(&rev) {
            Ok(f) => f,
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
            let mut spans = vec![label("parents"), Span::styled(parents.join(" "), t.hash)];
            if parents.len() > 1 {
                spans.push(Span::styled("  (diff against the first)", t.dim));
            }
            rows.push(Row::deco(Line::from(spans)));
        }
        rows.push(Self::blank());
        for (i, l) in info.message.lines().enumerate() {
            let style = if i == 0 { t.message } else { t.subject };
            rows.push(Row::deco(Line::styled(format!("  {l}"), style)));
        }
        rows.push(Self::blank());
        rows.push(self.section(plural(files.len(), "file")));
        rows.extend(files.into_iter().map(|f| self.file_row(Some(rev.clone()), f)));
        Level::new(kind, title, rows)
    }

    fn file_row(&self, rev: Option<String>, f: FileChange) -> Row<Item> {
        let mut spans =
            vec![Span::raw("  "), Span::styled(format!("{} ", f.status), self.theme.status(f.status))];
        if let Some(old) = &f.old {
            spans.push(Span::styled(format!("{old} → "), self.theme.dim));
        }
        spans.extend(self.path_spans(&f.path));
        let fields = vec![(Field::Path, path_field(&f))];
        Row::new(Line::from(spans), Item::File { rev, change: f }).with_fields(fields)
    }

    fn file_commit_row(&self, f: FileCommit, author_w: usize) -> Row<Item> {
        let c = &f.commit;
        let mut spans = vec![
            self.age(&c.date),
            self.author(&c.author, author_w),
            Span::styled(format!("{} ", c.short), self.theme.hash),
            Span::styled(format!("{} ", f.file.status), self.theme.status(f.file.status)),
        ];
        spans.extend(self.ref_spans(&c.refs));
        spans.push(Span::styled(c.subject.clone(), self.theme.subject));
        if let Some(old) = &f.file.old {
            spans.push(Span::styled(format!("  ({old} → {})", f.file.path), self.theme.dim));
        }
        let mut fields = commit_fields(c);
        fields.push((Field::Path, path_field(&f.file)));
        Row::new(Line::from(spans), Item::FileCommit(f)).with_fields(fields)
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
                    self.age(&r.date),
                    Span::styled(format!("{track:<6}"), self.theme.track),
                    Span::styled(r.subject.clone(), self.theme.dim),
                ]);
                let fields = vec![
                    (Field::Refs, format!("{} {}", r.name, r.upstream)),
                    (Field::Message, r.subject.clone()),
                ];
                rows.push(Row::new(line, Item::Ref(r.clone())).with_fields(fields));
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
                let item = Item::Change { worktree: worktree.clone(), change: c.clone() };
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
            self.age(&s.date),
            Span::styled(s.subject.clone(), self.theme.subject),
        ]);
        Row::new(line, Item::Stash(s))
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
        Row::new(Line::from(spans), Item::Worktree(w)).with_fields(fields)
    }

    fn diff_text(&self, spec: &DiffSpec) -> (String, String) {
        match spec {
            DiffSpec::Commit { rev, file } => {
                (format!("{}:{}", short(rev), file.path), self.git.commit_diff(rev, file))
            }
            DiffSpec::Compare { a, b, file } => {
                (file.path.clone(), self.git.compare_diff(a, b.as_deref(), file))
            }
            DiffSpec::Status { worktree, change } => {
                let git = worktree.as_deref().map_or_else(|| self.git.clone(), |p| self.git.at(p));
                (change.path.clone(), git.status_diff(change))
            }
            DiffSpec::Stash(name) => (name.clone(), self.git.stash_diff(name)),
        }
    }

    pub fn diff_rows(&self, text: &str) -> Vec<Row<Item>> {
        let t = self.theme;
        let mut rows: Vec<Row<Item>> = text
            .lines()
            .map(|l| {
                let l = l.replace('\t', "    ");
                let style = match l.as_bytes().first() {
                    _ if l.starts_with("+++") || l.starts_with("---") => t.diff_file,
                    _ if l.starts_with("@@") => t.diff_hunk,
                    Some(b'+') => t.diff_add,
                    Some(b'-') => t.diff_del,
                    Some(b' ') | None => Style::new(),
                    _ => t.diff_meta,
                };
                Row::deco(Line::styled(l, style))
            })
            .collect();
        if rows.is_empty() {
            rows.push(self.note("(no textual difference)"));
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
        rows.push(self.section("files".into()));
        let dir = crate::config::dir().map(|d| d.display().to_string()).unwrap_or_else(|| "?".into());
        for (f, desc) in [
            ("config", "graph filters (filter.NAME = git log args), log_limit, refresh_interval"),
            ("keymap", "ACTION = KEYS…, names in parentheses above"),
            ("theme", "STYLE = [fg] [on bg] [bold…], graph, border_type, layout"),
        ] {
            rows.push(Row::deco(Line::from(vec![
                Span::styled(format!("  {dir}/{f:<8}"), t.keys),
                Span::raw(format!("  {desc}")),
            ])));
        }
        rows
    }
}

/// Author names are truncated to this many terminal columns.
const AUTHOR_WIDTH: usize = 16;
/// Author column width: the widest name shown, at most `AUTHOR_WIDTH`.
fn author_width<'a>(commits: impl Iterator<Item = &'a Commit>) -> usize {
    commits.map(|c| c.author.width()).max().unwrap_or(0).min(AUTHOR_WIDTH)
}

/// Ages are at most four columns: `59s`, `10mo`, `12y`.
const AGE_WIDTH: usize = 4;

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
    ("log ARGS…", "graph with any git log arguments"),
    ("filter NAME", "switch to a configured graph filter"),
    ("diff A [B]", "files changed between A and B (default: worktree)"),
    ("show REV", "a commit"),
    ("show REV:PATH", "a file at a revision"),
    ("tree [REV]", "browse the tree (default: HEAD)"),
    ("follow PATH", "history of a file across renames"),
    ("search PATTERN", "commits whose diff matches a regex (git log -G)"),
    ("grep PATTERN", "commits whose message matches (git log --grep)"),
    ("q", "quit"),
];

/// Searchable fields of a commit row.
fn commit_fields(c: &Commit) -> Vec<(Field, String)> {
    vec![
        (Field::Message, c.subject.clone()),
        (Field::Hash, format!("{} {}", c.short, c.hash)),
        (Field::Author, c.author.clone()),
        (Field::Refs, c.refs.clone()),
    ]
}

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
    fn graph_rows_and_connectors_share_columns() {
        let config = Config::default();
        let theme = Theme::default();
        let keymap = Keymap::default();
        let git = Git::discover(std::path::Path::new(".")).unwrap();
        let filter = &config.filters[0];
        let ctx = Ctx { git: &git, config: &config, theme: &theme, keymap: &keymap, filter, remotes: &[] };
        let graph_col =
            |row: &Row<Item>| row.text().find(|c| "●|\\/".contains(c)).map(|i| row.text()[..i].width());
        let commit = |date: &str, author: &str| git::GraphLine {
            graph: "* ".into(),
            commit: Some(Commit {
                hash: "0".repeat(40),
                short: "0000000".into(),
                author: author.into(),
                date: date.into(),
                refs: String::new(),
                subject: "s".into(),
            }),
        };
        let connector = ctx.graph_row(git::GraphLine { graph: "|\\ ".into(), commit: None }, AUTHOR_WIDTH);
        for (date, author) in
            [("10 months ago", "Ada"), ("3 days ago", "李小龍"), ("2 years ago", "Greg Kroah-Hartman")]
        {
            assert_eq!(
                graph_col(&ctx.graph_row(commit(date, author), AUTHOR_WIDTH)),
                graph_col(&connector),
                "{date} / {author}"
            );
        }
    }

    #[test]
    fn author_column_fits_the_widest_name() {
        let c = |author: &str| Commit {
            hash: String::new(),
            short: String::new(),
            author: author.into(),
            date: String::new(),
            refs: String::new(),
            subject: String::new(),
        };
        assert_eq!(author_width([c("Joel Jungo"), c("Ada")].iter()), 10);
        assert_eq!(author_width([c("李小龍")].iter()), 6);
        assert_eq!(author_width([c("Greg Kroah-Hartman")].iter()), AUTHOR_WIDTH);
        assert_eq!(author_width([].iter()), 0);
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
        let file = Item::File { rev: Some("abc".into()), change };
        assert_eq!(file.file().unwrap().rev.as_deref(), Some("abc"));
        let dir = Item::Entry { rev: "HEAD".into(), path: "src".into(), kind: TreeKind::Dir };
        assert!(dir.file().is_none());
        let wt = Item::Worktree(Worktree {
            path: "/w".into(),
            head: "deadbeef".into(),
            branch: None,
            bare: false,
            locked: false,
            prunable: false,
        });
        assert_eq!(wt.rev(), Some("deadbeef"));
    }
}
