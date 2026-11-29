//! What the git layer hands out: commits, changes, refs, trees, blame. Plain
//! data, no I/O.

use std::path::PathBuf;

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
    /// `parents` are space-separated hashes.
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

    /// The graph drawing before the commit, empty outside graphs.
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
    /// Ref names as `git log` decorates commits: `HEAD -> main, origin/main, tag: v1`.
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

pub(crate) fn cap_graph(graph: &str) -> std::borrow::Cow<'_, str> {
    if graph.chars().count() <= GRAPH_MAX {
        return graph.into();
    }
    let mut cut: String = graph.chars().take(GRAPH_MAX - 1).collect();
    cut.push('…');
    cut.into()
}

/// One line of a graph log: a commit, or a connector-only line (`|\`).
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    pub hash: String,
    pub author: String,
    pub email: String,
    pub date: String,
    pub parents: Vec<String>,
    pub message: String,
}

/// An annotated tag, as `git cat-file tag` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagInfo {
    /// The name recorded in the tag (`tag v1`).
    pub name: String,
    /// Name and email; old tags have no tagger.
    pub tagger: Option<(String, String)>,
    /// Tagger date, as `format_date` writes it.
    pub date: Option<String>,
    /// The whole message, without any signature.
    pub message: String,
    /// What the tag points at once tags of tags are peeled: its hash and
    /// kind (`commit`, `tree`, `blob`).
    pub object: String,
    pub kind: String,
}

/// A file touched by a commit or a diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub status: char,
    pub path: String,
    /// Source path of a rename or copy.
    pub old: Option<String>,
}

/// A commit in a file's history, with the file's name at that commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCommit {
    pub commit: Commit,
    pub file: FileChange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Area {
    Conflict,
    Staged,
    Unstaged,
    Untracked,
}

/// A working-tree change, as `git status` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub area: Area,
    pub code: char,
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
    /// `[ahead 1, behind 2]`, `[gone]`, or empty when in sync or without upstream.
    pub track: String,
    /// When the ref's object was made (tagger date of an annotated tag, else
    /// committer date), seconds since the epoch.
    pub time: i64,
    pub subject: String,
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
    /// `stash@{0}`.
    pub name: String,
    /// Committer time of the stash commit, seconds since the epoch.
    pub time: i64,
    pub subject: String,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_graphs_are_capped() {
        let wide = "| ".repeat(100);
        assert_eq!(cap_graph(&wide).chars().count(), GRAPH_MAX);
        assert!(cap_graph(&wide).ends_with('…'));
        assert_eq!(cap_graph("| * "), "| * ");
    }

    #[test]
    fn commit_parts_are_kept_apart() {
        let c = Commit::new("* ", "abc", "p1 p2", "", "tag: v1", "s, with | separators", 7);
        assert_eq!((c.graph(), c.hash(), c.author(), c.refs()), ("* ", "abc", "", "tag: v1"));
        assert_eq!(c.parents().collect::<Vec<_>>(), ["p1", "p2"]);
        assert_eq!((c.subject(), c.time(), c.short(2)), ("s, with | separators", 7, "ab"));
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
}
