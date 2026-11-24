//! Pure parsers for git's machine-readable output. No I/O here, so every
//! format gawp depends on is pinned down by a unit test.

use std::path::PathBuf;

/// Field separator used in every `--format` string.
pub const SEP: char = '\x1f';
/// Record separator for multi-line records (`git log --name-status`).
pub const REC: char = '\x1e';

/// Fields of a commit line, in `COMMIT_FORMAT` order: hash, parent hashes,
/// author, committer timestamp, ref names, subject.
pub const COMMIT_FORMAT: &str = "%H%x1f%P%x1f%an%x1f%ct%x1f%D%x1f%s";

/// Graph drawings wider than this are cut: no pane is wide enough to show
/// more, and huge histories (the kernel) have lines hundreds of lanes wide.
pub const GRAPH_MAX: usize = 48;

/// A commit as listed in a log, stored compactly: logs can hold millions.
/// Graph prefix, hash, parents, author, refs and subject share one buffer.
#[derive(Clone, PartialEq, Eq)]
pub struct Commit {
    buf: Box<str>,
    /// End offsets of graph, hash, parents, author and refs in `buf`; the subject runs to the end.
    ends: [u32; 5],
    /// Committer time, seconds since the epoch (u32 keeps the struct small; fine until 2106).
    time: u32,
}

impl Commit {
    /// `parents` are space-separated hashes, as `%P` prints them.
    pub fn new(
        graph: &str,
        hash: &str,
        parents: &str,
        author: &str,
        refs: &str,
        subject: &str,
        time: i64,
    ) -> Self {
        let parts = [graph, hash, parents, author, refs];
        let mut buf = String::with_capacity(parts.iter().map(|p| p.len()).sum::<usize>() + subject.len());
        let mut ends = [0u32; 5];
        for (i, part) in parts.into_iter().enumerate() {
            buf.push_str(part);
            ends[i] = buf.len() as u32;
        }
        buf.push_str(subject);
        Commit { buf: buf.into_boxed_str(), ends, time: time.clamp(0, u32::MAX as i64) as u32 }
    }

    /// Committer time, seconds since the epoch.
    pub fn time(&self) -> i64 {
        self.time.into()
    }

    fn part(&self, i: usize) -> &str {
        let start = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        let end = self.ends.get(i).map_or(self.buf.len(), |&e| e as usize);
        &self.buf[start..end]
    }

    /// The `git log --graph` drawing before the commit, empty outside graphs.
    pub fn graph(&self) -> &str {
        self.part(0)
    }
    pub fn hash(&self) -> &str {
        self.part(1)
    }
    /// Parent hashes, first parent first (none for a root commit).
    pub fn parents(&self) -> impl Iterator<Item = &str> {
        self.part(2).split_whitespace()
    }
    pub fn author(&self) -> &str {
        self.part(3)
    }
    /// Ref names as `%D` prints them: `HEAD -> main, origin/main, tag: v1`.
    pub fn refs(&self) -> &str {
        self.part(4)
    }
    pub fn subject(&self) -> &str {
        self.part(5)
    }
    /// The first `len` characters of the hash.
    pub fn short(&self, len: usize) -> &str {
        let h = self.hash();
        &h[..len.min(h.len())]
    }
}

impl std::fmt::Debug for Commit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Commit")
            .field("graph", &self.graph())
            .field("hash", &self.hash())
            .field("parents", &self.parents().collect::<Vec<_>>())
            .field("author", &self.author())
            .field("time", &self.time)
            .field("refs", &self.refs())
            .field("subject", &self.subject())
            .finish()
    }
}

/// Parse a `COMMIT_FORMAT` line, with an optional graph prefix.
pub fn parse_commit_with_graph(graph: &str, s: &str) -> Option<Commit> {
    let mut f = s.splitn(6, SEP);
    let (hash, parents, author) = (f.next()?, f.next()?, f.next()?);
    let (time, refs, subject) = (f.next()?, f.next()?, f.next()?);
    Some(Commit::new(&cap_graph(graph), hash, parents, author, refs, subject, time.parse().ok()?))
}

pub fn parse_commit(s: &str) -> Option<Commit> {
    parse_commit_with_graph("", s)
}

fn cap_graph(graph: &str) -> std::borrow::Cow<'_, str> {
    if graph.chars().count() <= GRAPH_MAX {
        return graph.into();
    }
    let mut cut: String = graph.chars().take(GRAPH_MAX - 1).collect();
    cut.push('…');
    cut.into()
}

/// One line of `git log --graph`: a commit, or a connector-only line (`|\`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphLine {
    Commit(Commit),
    Connector(Box<str>),
}

impl GraphLine {
    pub fn commit(&self) -> Option<&Commit> {
        match self {
            GraphLine::Commit(c) => Some(c),
            GraphLine::Connector(_) => None,
        }
    }
}

/// Parse one line of `git log --graph --format=%x1f<COMMIT_FORMAT>`.
pub fn parse_graph_line(line: &str) -> Option<GraphLine> {
    match line.split_once(SEP) {
        Some((graph, rest)) => parse_commit_with_graph(graph, rest).map(GraphLine::Commit),
        None if line.trim().is_empty() => None,
        None => Some(GraphLine::Connector(cap_graph(line.trim_end()).into())),
    }
}

pub fn parse_graph(out: &str) -> Vec<GraphLine> {
    out.lines().filter_map(parse_graph_line).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    pub hash: String,
    pub author: String,
    pub email: String,
    pub date: String,
    pub parents: Vec<String>,
    pub message: String,
}

/// Parse the commit part of `COMMIT_SHOW_FORMAT`.
pub fn parse_commit_info(s: &str) -> Option<CommitInfo> {
    let mut f = s.splitn(6, SEP);
    Some(CommitInfo {
        hash: f.next()?.to_string(),
        author: f.next()?.to_string(),
        email: f.next()?.to_string(),
        date: f.next()?.to_string(),
        parents: f.next()?.split_whitespace().map(String::from).collect(),
        message: f.next()?.trim_end().to_string(),
    })
}

/// `git show --name-status -z` format matching `parse_commit_show`: the
/// commit info, a NUL, then the files it changed.
pub const COMMIT_SHOW_FORMAT: &str = "%H%x1f%an%x1f%ae%x1f%ad%x1f%P%x1f%B%x00";

/// Parse a commit and its files from one `git show` (a message has no NUL).
pub fn parse_commit_show(out: &str) -> Option<(CommitInfo, Vec<FileChange>)> {
    let (info, files) = out.split_once('\0')?;
    // git separates the message from the files with a NUL and a newline
    let files = files.trim_start_matches(['\0', '\n']);
    Some((parse_commit_info(info)?, parse_name_status_z(files)))
}

/// A file touched by a commit or a diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub status: char,
    pub path: String,
    /// Source path of a rename or copy.
    pub old: Option<String>,
}

/// Parse `--name-status -z`: `M\0path\0`, `R100\0old\0new\0`.
pub fn parse_name_status_z(out: &str) -> Vec<FileChange> {
    let mut toks = out.split('\0').filter(|t| !t.is_empty());
    let mut res = Vec::new();
    while let Some(st) = toks.next() {
        let Some(status) = st.chars().next() else { continue };
        let Some(first) = toks.next() else { break };
        let change = if matches!(status, 'R' | 'C') {
            match toks.next() {
                Some(new) => FileChange { status, path: new.into(), old: Some(first.into()) },
                None => break,
            }
        } else {
            FileChange { status, path: first.into(), old: None }
        };
        res.push(change);
    }
    res
}

/// Parse one tab-separated `--name-status` line.
pub fn parse_name_status_line(line: &str) -> Option<FileChange> {
    let mut f = line.split('\t');
    let status = f.next()?.chars().next()?;
    let a = f.next()?;
    Some(match f.next() {
        Some(b) => FileChange { status, path: b.into(), old: Some(a.into()) },
        None => FileChange { status, path: a.into(), old: None },
    })
}

/// A commit in a file's history, with the file's name at that commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCommit {
    pub commit: Commit,
    pub file: FileChange,
}

/// Incremental parser for `git log --follow --name-status --format=%x1e<COMMIT_FORMAT>`:
/// feed it lines as they arrive; a record is complete when the next starts.
#[derive(Default)]
pub struct FileLogParser {
    commit: Option<Commit>,
    file: Option<FileChange>,
}

impl FileLogParser {
    pub fn feed(&mut self, line: &str) -> Option<FileCommit> {
        if let Some(rest) = line.strip_prefix(REC) {
            let done = self.finish();
            self.commit = parse_commit(rest);
            return done;
        }
        if !line.trim().is_empty()
            && let Some(f) = parse_name_status_line(line)
        {
            self.file = Some(f);
        }
        None
    }

    pub fn finish(&mut self) -> Option<FileCommit> {
        let (commit, file) = (self.commit.take()?, self.file.take()?);
        Some(FileCommit { commit, file })
    }
}

pub fn parse_file_log(out: &str) -> Vec<FileCommit> {
    let mut p = FileLogParser::default();
    let mut res: Vec<FileCommit> = out.lines().filter_map(|l| p.feed(l)).collect();
    res.extend(p.finish());
    res
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Area {
    Conflict,
    Staged,
    Unstaged,
    Untracked,
}

/// A working-tree change from `git status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub area: Area,
    pub code: char,
}

/// Parse `git status --porcelain=v1 -z`.
pub fn parse_status(out: &str) -> Vec<Change> {
    let mut res = Vec::new();
    let mut toks = out.split('\0');
    while let Some(t) = toks.next() {
        let mut cs = t.chars();
        let (Some(x), Some(y), Some(' ')) = (cs.next(), cs.next(), cs.next()) else { continue };
        let path = cs.as_str().to_string();
        if matches!(x, 'R' | 'C') {
            toks.next(); // source path
        }
        match (x, y) {
            ('?', '?') => res.push(Change { path, area: Area::Untracked, code: '?' }),
            ('!', '!') => {}
            ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D') => {
                res.push(Change { path, area: Area::Conflict, code: 'U' })
            }
            _ => {
                if x != ' ' {
                    res.push(Change { path: path.clone(), area: Area::Staged, code: x });
                }
                if y != ' ' {
                    res.push(Change { path, area: Area::Unstaged, code: y });
                }
            }
        }
    }
    res
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    Local,
    Remote,
    Tag,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ref {
    pub kind: RefKind,
    pub name: String,
    pub head: bool,
    pub upstream: String,
    pub track: String,
    pub date: String,
    pub subject: String,
}

pub const REF_FORMAT: &str = "%(HEAD)%09%(refname)%09%(refname:short)%09%(upstream:short)%09%(upstream:track)%09%(creatordate:relative)%09%(contents:subject)";

/// Parse `git for-each-ref --format=REF_FORMAT`. Symbolic `*/HEAD` refs are skipped.
pub fn parse_refs(out: &str) -> Vec<Ref> {
    out.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.splitn(7, '\t').collect();
            let [head, full, name, upstream, track, date, subject] = f[..] else { return None };
            let kind = if full.starts_with("refs/heads/") {
                RefKind::Local
            } else if full.starts_with("refs/remotes/") {
                RefKind::Remote
            } else if full.starts_with("refs/tags/") {
                RefKind::Tag
            } else {
                return None;
            };
            if kind == RefKind::Remote && full.ends_with("/HEAD") {
                return None;
            }
            Some(Ref {
                kind,
                name: name.into(),
                head: head == "*",
                upstream: upstream.into(),
                track: track.into(),
                date: date.into(),
                subject: subject.into(),
            })
        })
        .collect()
}

impl Ref {
    /// The full ref name (`refs/tags/v1`): unlike the short name, it can't be
    /// mistaken for a command-line option, whatever the ref is called.
    pub fn full_name(&self) -> String {
        let prefix = match self.kind {
            RefKind::Local => "refs/heads/",
            RefKind::Remote => "refs/remotes/",
            RefKind::Tag => "refs/tags/",
        };
        format!("{prefix}{}", self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stash {
    pub name: String,
    pub date: String,
    pub subject: String,
}

/// Parse `git stash list --format=%gd%x1f%cr%x1f%s`.
pub fn parse_stashes(out: &str) -> Vec<Stash> {
    out.lines()
        .filter_map(|l| {
            let mut f = l.splitn(3, SEP);
            Some(Stash { name: f.next()?.into(), date: f.next()?.into(), subject: f.next()?.into() })
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TreeKind {
    Dir,
    Submodule,
    File,
    Link,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    pub kind: TreeKind,
    pub name: String,
}

/// Parse `git ls-tree -z`: `<mode> <type> <hash>\t<name>`. Directories first.
pub fn parse_tree(out: &str) -> Vec<TreeEntry> {
    let mut res: Vec<TreeEntry> = tree_records(out)
        .map(|(kind, path)| TreeEntry { kind, name: path.rsplit('/').next().unwrap_or(path).to_string() })
        .collect();
    res.sort_by(|a, b| (a.kind, &a.name).cmp(&(b.kind, &b.name)));
    res
}

/// Parse `git ls-tree -r -t -z`: `name` is the whole path below the listed
/// tree. Git's order, a directory before what it holds.
pub fn parse_tree_paths(out: &str) -> Vec<TreeEntry> {
    tree_records(out).map(|(kind, path)| TreeEntry { kind, name: path.to_string() }).collect()
}

fn tree_records(out: &str) -> impl Iterator<Item = (TreeKind, &str)> {
    out.split('\0').filter_map(|rec| {
        let (meta, path) = rec.split_once('\t')?;
        let mut m = meta.split(' ');
        let mode = m.next()?;
        let kind = match m.next()? {
            "tree" => TreeKind::Dir,
            "commit" => TreeKind::Submodule,
            _ if mode == "120000" => TreeKind::Link,
            _ => TreeKind::File,
        };
        Some((kind, path))
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    pub head: String,
    /// Short branch name, `None` when detached.
    pub branch: Option<String>,
    pub bare: bool,
    pub locked: bool,
    pub prunable: bool,
}

/// Parse `git worktree list --porcelain`: blank-line separated records.
pub fn parse_worktrees(out: &str) -> Vec<Worktree> {
    out.split("\n\n")
        .filter_map(|rec| {
            let mut wt = Worktree {
                path: PathBuf::new(),
                head: String::new(),
                branch: None,
                bare: false,
                locked: false,
                prunable: false,
            };
            for line in rec.lines() {
                let (k, v) = line.split_once(' ').unwrap_or((line, ""));
                match k {
                    "worktree" => wt.path = PathBuf::from(v),
                    "HEAD" => wt.head = v.into(),
                    "branch" => wt.branch = Some(v.trim_start_matches("refs/heads/").into()),
                    "bare" => wt.bare = true,
                    "locked" => wt.locked = true,
                    "prunable" => wt.prunable = true,
                    _ => {}
                }
            }
            (!wt.path.as_os_str().is_empty()).then_some(wt)
        })
        .collect()
}

/// Compact age of something `secs` seconds old: `45s`, `12m`, `3h`, `5d`, `2w`, `10mo`, `3y`.
pub fn age(secs: i64) -> String {
    let s = secs.max(0);
    let (n, unit) = match s {
        s if s < 60 => (s, "s"),
        s if s < 3600 => (s / 60, "m"),
        s if s < 86_400 => (s / 3600, "h"),
        s if s < 14 * 86_400 => (s / 86_400, "d"),
        s if s < 60 * 86_400 => (s / (7 * 86_400), "w"),
        s if s < 365 * 86_400 => (s / (30 * 86_400), "mo"),
        s => (s / (365 * 86_400), "y"),
    };
    format!("{n}{unit}")
}

/// `"3 weeks ago"` → `"3w"`, `"2 years, 1 month ago"` → `"2y"`.
pub fn short_age(s: &str) -> String {
    let mut it = s.split_whitespace();
    let (Some(n), Some(unit)) = (it.next(), it.next()) else { return s.to_string() };
    let unit = unit.trim_end_matches(',');
    let u = [
        ("sec", "s"),
        ("min", "m"),
        ("hour", "h"),
        ("day", "d"),
        ("week", "w"),
        ("month", "mo"),
        ("year", "y"),
    ]
    .iter()
    .find(|(p, _)| unit.starts_with(p))
    .map(|(_, u)| *u);
    match u {
        Some(u) => format!("{n}{u}"),
        None => s.to_string(),
    }
}

/// Hash git blame gives lines not committed yet.
pub const UNCOMMITTED: &str = "0000000000000000000000000000000000000000";

/// Where blamed lines come from: a commit, and the file's name in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlameOrigin {
    pub hash: String,
    pub author: String,
    /// Author time, seconds since the epoch.
    pub time: i64,
    pub summary: String,
    pub path: String,
    /// The parent commit and the file's name there, to blame what was before
    /// (`None` for lines a root or boundary commit added).
    pub previous: Option<(String, String)>,
}

impl BlameOrigin {
    /// The lines are in the working tree only.
    pub fn uncommitted(&self) -> bool {
        self.hash == UNCOMMITTED
    }
}

/// A line of a blamed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlameLine {
    /// Index in `Blame::origins`.
    pub origin: usize,
    /// Line number in the origin's version of the file (from 1).
    pub orig_line: usize,
    pub text: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Blame {
    pub origins: Vec<BlameOrigin>,
    pub lines: Vec<BlameLine>,
}

/// Parse `git blame --porcelain`. Every line comes as a header (`hash
/// orig-line final-line [count]`), the commit's details the first time it is
/// seen (and its `filename` again when it touched several names), then the
/// line itself after a tab.
pub fn parse_blame(out: &str) -> Blame {
    #[derive(Default)]
    struct Details {
        author: String,
        time: i64,
        summary: String,
        path: String,
    }
    let mut blame = Blame::default();
    let mut details: std::collections::HashMap<String, Details> = Default::default();
    let mut origins: std::collections::HashMap<(String, String), usize> = Default::default();
    // the current line: hash, original line number, `previous` seen since its header
    let mut hash = String::new();
    let mut orig_line = 0;
    let mut previous = None;
    for line in out.lines() {
        if let Some(text) = line.strip_prefix('\t') {
            let d = details.entry(hash.clone()).or_default();
            let key = (hash.clone(), d.path.clone());
            let origin = *origins.entry(key).or_insert_with(|| {
                blame.origins.push(BlameOrigin {
                    hash: hash.clone(),
                    author: d.author.clone(),
                    time: d.time,
                    summary: d.summary.clone(),
                    path: d.path.clone(),
                    previous: None,
                });
                blame.origins.len() - 1
            });
            if let Some(p) = previous.take() {
                blame.origins[origin].previous = Some(p);
            }
            blame.lines.push(BlameLine { origin, orig_line, text: text.to_string() });
            continue;
        }
        let (tag, value) = line.split_once(' ').unwrap_or((line, ""));
        if tag.len() == 40 && tag.bytes().all(|b| b.is_ascii_hexdigit()) {
            hash = tag.to_string();
            orig_line = value.split(' ').next().and_then(|n| n.parse().ok()).unwrap_or(0);
            previous = None;
            continue;
        }
        let d = details.entry(hash.clone()).or_default();
        match tag {
            "author" => d.author = value.to_string(),
            "author-time" => d.time = value.parse().unwrap_or(0),
            "summary" => d.summary = value.to_string(),
            "filename" => d.path = unquote(value),
            "previous" => {
                previous = value.split_once(' ').map(|(h, p)| (h.to_string(), unquote(p)));
            }
            _ => {}
        }
    }
    blame
}

/// A path as git prints it: C-quoted (`"a\"b\tc"`) when it has special
/// characters, else as is.
pub fn unquote(s: &str) -> String {
    let Some(inner) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return s.to_string();
    };
    let mut bytes = Vec::with_capacity(inner.len());
    let mut it = inner.bytes().peekable();
    while let Some(b) = it.next() {
        if b != b'\\' {
            bytes.push(b);
            continue;
        }
        match it.next() {
            Some(b'n') => bytes.push(b'\n'),
            Some(b't') => bytes.push(b'\t'),
            Some(b'r') => bytes.push(b'\r'),
            Some(b'a') => bytes.push(7),
            Some(b'b') => bytes.push(8),
            Some(b'f') => bytes.push(12),
            Some(b'v') => bytes.push(11),
            Some(d @ b'0'..=b'7') => {
                let mut n = u32::from(d - b'0');
                for _ in 0..2 {
                    match it.peek() {
                        Some(&d @ b'0'..=b'7') => {
                            n = n * 8 + u32::from(d - b'0');
                            it.next();
                        }
                        _ => break,
                    }
                }
                bytes.push(n as u8);
            }
            Some(other) => bytes.push(other),
            None => bytes.push(b'\\'),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit_line(hash: &str, refs: &str, subject: &str) -> String {
        format!("{hash}\x1fp1 p2\x1fAda Lovelace\x1f1700000000\x1f{refs}\x1f{subject}")
    }

    #[test]
    fn commit_subject_may_contain_separators_of_other_formats() {
        let c = parse_commit(&commit_line("abcdef1234", "HEAD -> main", "fix: a\tb | c")).unwrap();
        assert_eq!(c.hash(), "abcdef1234");
        assert_eq!(c.short(7), "abcdef1");
        assert_eq!(c.short(99), "abcdef1234");
        assert_eq!(c.author(), "Ada Lovelace");
        assert_eq!(c.time(), 1_700_000_000);
        assert_eq!(c.parents().collect::<Vec<_>>(), vec!["p1", "p2"]);
        assert_eq!(c.refs(), "HEAD -> main");
        assert_eq!(c.subject(), "fix: a\tb | c");
        assert_eq!(c.graph(), "");
    }

    #[test]
    fn empty_fields_are_kept_apart() {
        let c = Commit::new("", "h", "", "", "", "s", 0);
        assert_eq!((c.hash(), c.author(), c.refs(), c.subject()), ("h", "", "", "s"));
        assert_eq!(c.parents().count(), 0, "a root commit");
    }

    #[test]
    fn commit_with_missing_fields_is_rejected() {
        assert_eq!(parse_commit("abc\x1fab"), None);
        assert_eq!(parse_commit("h\x1f\x1fa\x1fnot-a-time\x1f\x1fs"), None);
    }

    #[test]
    fn graph_separates_drawing_from_commit() {
        let out = format!(
            "* \x1f{}\n|\\  \n| * \x1f{}\n|/  \n",
            commit_line("1111111aaa", "", "merge"),
            commit_line("2222222bbb", "origin/x", "side")
        );
        let g = parse_graph(&out);
        assert_eq!(g.len(), 4);
        assert_eq!(g[0].commit().unwrap().graph(), "* ");
        assert_eq!(g[0].commit().unwrap().subject(), "merge");
        assert_eq!(g[1], GraphLine::Connector("|\\".into()));
        assert_eq!(g[2].commit().unwrap().graph(), "| * ");
        assert_eq!(g[2].commit().unwrap().refs(), "origin/x");
    }

    #[test]
    fn wide_graphs_are_capped() {
        let wide = "| ".repeat(100);
        let line = format!("{wide}* \x1f{}", commit_line("abc", "", "s"));
        let c = parse_graph_line(&line).unwrap();
        let graph = c.commit().unwrap().graph();
        assert_eq!(graph.chars().count(), GRAPH_MAX);
        assert!(graph.ends_with('…'));
        assert_eq!(c.commit().unwrap().subject(), "s");
    }

    #[test]
    fn commit_info_keeps_multiline_message() {
        let s = "h\x1fAda\x1fa@b.c\x1f2024-01-01\x1fp1 p2\x1ftitle\n\nbody line\n\n";
        let i = parse_commit_info(s).unwrap();
        assert_eq!(i.parents, vec!["p1", "p2"]);
        assert_eq!(i.message, "title\n\nbody line");
    }

    #[test]
    fn commit_show_splits_info_and_files() {
        let s = "h\x1fAda\x1fa@b.c\x1f2024-01-01\x1fp1\x1ftitle\n\nbody\n\0\0\nM\0src/a.rs\0R100\0old\0new\0";
        let (info, files) = parse_commit_show(s).unwrap();
        assert_eq!(info.message, "title\n\nbody");
        assert_eq!(files.len(), 2);
        assert_eq!((files[0].status, files[0].path.as_str()), ('M', "src/a.rs"));
        assert_eq!(files[1].old.as_deref(), Some("old"));
        let (info, files) = parse_commit_show("h\x1fAda\x1fa@b.c\x1fd\x1f\x1fempty\n\0").unwrap();
        assert!(info.parents.is_empty() && files.is_empty(), "a commit without changes");
        assert!(parse_commit_show("no separator").is_none());
    }

    #[test]
    fn name_status_z_handles_renames() {
        let out = "M\0src/a.rs\0R087\0old.rs\0new.rs\0A\0b c.txt\0";
        let f = parse_name_status_z(out);
        assert_eq!(f.len(), 3);
        assert_eq!(f[0], FileChange { status: 'M', path: "src/a.rs".into(), old: None });
        assert_eq!(f[1], FileChange { status: 'R', path: "new.rs".into(), old: Some("old.rs".into()) });
        assert_eq!(f[2].path, "b c.txt");
    }

    #[test]
    fn file_log_tracks_name_across_renames() {
        let out = format!(
            "\x1e{}\n\nR100\tlib.rs\tsrc/lib.rs\n\x1e{}\n\nA\tlib.rs\n",
            commit_line("aaaaaaa111", "", "move"),
            commit_line("bbbbbbb222", "", "add")
        );
        let log = parse_file_log(&out);
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].file.path, "src/lib.rs");
        assert_eq!(log[0].file.old.as_deref(), Some("lib.rs"));
        assert_eq!(log[1].file.path, "lib.rs");
        assert_eq!(log[1].commit.subject(), "add");
    }

    #[test]
    fn file_log_parser_streams_records() {
        let mut p = FileLogParser::default();
        assert_eq!(p.feed(&format!("\x1e{}", commit_line("aaa", "", "one"))), None);
        assert_eq!(p.feed(""), None);
        assert_eq!(p.feed("M\tsrc/a.rs"), None);
        let first = p.feed(&format!("\x1e{}", commit_line("bbb", "", "two"))).unwrap();
        assert_eq!((first.commit.subject(), first.file.path.as_str()), ("one", "src/a.rs"));
        p.feed("A\tsrc/a.rs");
        assert_eq!(p.finish().unwrap().commit.subject(), "two");
        assert_eq!(p.finish(), None);
    }

    #[test]
    fn ages_from_seconds() {
        let day = 86_400;
        assert_eq!(age(5), "5s");
        assert_eq!(age(-3), "0s");
        assert_eq!(age(150), "2m");
        assert_eq!(age(3 * 3600), "3h");
        assert_eq!(age(5 * day), "5d");
        assert_eq!(age(20 * day), "2w");
        assert_eq!(age(300 * day), "10mo");
        assert_eq!(age(1000 * day), "2y");
    }

    #[test]
    fn status_splits_index_and_worktree() {
        let out = "MM both.rs\0A  new.rs\0?? untracked.txt\0R  new\0old\0UU conflict.rs\0!! ignored\0";
        let s = parse_status(out);
        let summary: Vec<(Area, char, &str)> = s.iter().map(|c| (c.area, c.code, c.path.as_str())).collect();
        assert_eq!(
            summary,
            vec![
                (Area::Staged, 'M', "both.rs"),
                (Area::Unstaged, 'M', "both.rs"),
                (Area::Staged, 'A', "new.rs"),
                (Area::Untracked, '?', "untracked.txt"),
                (Area::Staged, 'R', "new"),
                (Area::Conflict, 'U', "conflict.rs"),
            ]
        );
    }

    #[test]
    fn refs_are_classified_and_symbolic_head_skipped() {
        let out = "*\trefs/heads/main\tmain\torigin/main\t[ahead 1]\t2 days ago\tsubject\n\
                    \trefs/remotes/origin/HEAD\torigin\t\t\t2 days ago\ts\n\
                    \trefs/remotes/origin/main\torigin/main\t\t\t3 days ago\ts\n\
                    \trefs/tags/v1.0\tv1.0\t\t\t1 year ago\tRelease\n";
        let r = parse_refs(out);
        assert_eq!(r.len(), 3);
        assert!(r[0].head);
        assert_eq!((r[0].kind, r[0].track.as_str()), (RefKind::Local, "[ahead 1]"));
        assert_eq!((r[1].kind, r[1].name.as_str()), (RefKind::Remote, "origin/main"));
        assert_eq!(r[2].kind, RefKind::Tag);
    }

    #[test]
    fn stashes_parse() {
        let s = parse_stashes("stash@{0}\x1f1 hour ago\x1fWIP on main: x\n");
        assert_eq!(s[0].name, "stash@{0}");
        assert_eq!(s[0].subject, "WIP on main: x");
    }

    #[test]
    fn tree_lists_directories_first() {
        let out = "100644 blob aaa\tsrc/z.rs\x00040000 tree bbb\tsrc/sub\x00120000 blob ccc\tsrc/link\x00100644 blob ddd\tsrc/a.rs\0";
        let t = parse_tree(out);
        let names: Vec<&str> = t.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["sub", "a.rs", "z.rs", "link"]);
        assert_eq!(t[0].kind, TreeKind::Dir);
        assert_eq!(t[3].kind, TreeKind::Link);
    }

    #[test]
    fn recursive_tree_keeps_paths_and_order() {
        let out = "040000 tree aaa\tsub\x00100644 blob bbb\tsub/z.rs\x00160000 commit ccc\tsub/mod\x00100644 blob ddd\ta.rs\0";
        let t = parse_tree_paths(out);
        let names: Vec<&str> = t.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["sub", "sub/z.rs", "sub/mod", "a.rs"]);
        assert_eq!(t[0].kind, TreeKind::Dir);
        assert_eq!(t[2].kind, TreeKind::Submodule);
    }

    #[test]
    fn worktrees_parse() {
        let out = "worktree /src/main\nHEAD abc\nbranch refs/heads/main\n\n\
                   worktree /src/fix\nHEAD def\ndetached\nlocked reason\n\n";
        let w = parse_worktrees(out);
        assert_eq!(w.len(), 2);
        assert_eq!(w[0].branch.as_deref(), Some("main"));
        assert_eq!(w[1].branch, None);
        assert!(w[1].locked);
        assert_eq!(w[1].path, PathBuf::from("/src/fix"));
    }

    #[test]
    fn ages_are_shortened() {
        assert_eq!(short_age("3 weeks ago"), "3w");
        assert_eq!(short_age("2 years, 1 month ago"), "2y");
        assert_eq!(short_age("5 months ago"), "5mo");
        assert_eq!(short_age("just now"), "just now");
    }

    const BLAME: &str = "\
1111111111111111111111111111111111111111 1 1 1
author Ada
author-mail <ada@x>
author-time 1700000000
author-tz +0100
committer Ada
committer-mail <ada@x>
committer-time 1700000000
committer-tz +0100
summary Add f
boundary
filename f
\ta
2222222222222222222222222222222222222222 2 2 2
author Bob
author-mail <bob@x>
author-time 1700000100
summary Rename f to g
previous 1111111111111111111111111111111111111111 f
filename g
\tB
2222222222222222222222222222222222222222 3 3
\t\tindented
1111111111111111111111111111111111111111 2 4 1
filename f
\tlast
0000000000000000000000000000000000000000 4 5 1
author Not Committed Yet
author-time 1700000200
summary Version of g from g
previous 2222222222222222222222222222222222222222 g
filename g
\t
";

    #[test]
    fn blame_porcelain_groups_lines_by_origin() {
        let b = parse_blame(BLAME);
        let lines: Vec<(&str, usize, &str)> = b
            .lines
            .iter()
            .map(|l| (b.origins[l.origin].hash.get(..1).unwrap(), l.orig_line, l.text.as_str()))
            .collect();
        assert_eq!(
            lines,
            [("1", 1, "a"), ("2", 2, "B"), ("2", 3, "\tindented"), ("1", 2, "last"), ("0", 4, "")]
        );
        let first = &b.origins[0];
        assert_eq!((first.author.as_str(), first.time, first.summary.as_str()), ("Ada", 1700000000, "Add f"));
        assert_eq!(first.path, "f");
        assert_eq!(first.previous, None, "a boundary commit has nothing before it");
        let renamed = &b.origins[1];
        assert_eq!(renamed.path, "g");
        assert_eq!(renamed.previous, Some(("1".repeat(40), "f".into())));
        assert_eq!(b.lines[3].origin, 0, "a commit seen again reuses its details");
        assert!(b.origins[2].uncommitted());
        assert_eq!(b.origins[2].previous, Some(("2".repeat(40), "g".into())));
    }

    #[test]
    fn quoted_paths_are_unquoted() {
        assert_eq!(unquote("plain name"), "plain name");
        assert_eq!(unquote(r#""tab\there \"q\" back\\slash""#), "tab\there \"q\" back\\slash");
        assert_eq!(unquote(r#""caf\303\251""#), "café");
    }
}
