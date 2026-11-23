//! Pure parsers for git's machine-readable output. No I/O here, so every
//! format gawp depends on is pinned down by a unit test.

use std::path::PathBuf;

/// Field separator used in every `--format` string.
pub const SEP: char = '\x1f';
/// Record separator for multi-line records (`git log --name-status`).
pub const REC: char = '\x1e';

/// Fields of a commit line, in `COMMIT_FORMAT` order.
pub const COMMIT_FORMAT: &str = "%H%x1f%h%x1f%an%x1f%ar%x1f%D%x1f%s";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub hash: String,
    pub short: String,
    pub author: String,
    pub date: String,
    pub refs: String,
    pub subject: String,
}

pub fn parse_commit(s: &str) -> Option<Commit> {
    let mut f = s.splitn(6, SEP);
    Some(Commit {
        hash: f.next()?.to_string(),
        short: f.next()?.to_string(),
        author: f.next()?.to_string(),
        date: f.next()?.to_string(),
        refs: f.next()?.to_string(),
        subject: f.next()?.to_string(),
    })
}

/// One line of `git log --graph`: the graph drawing and, on commit lines,
/// the commit itself. Connector-only lines (`|\`) have no commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphLine {
    pub graph: String,
    pub commit: Option<Commit>,
}

/// Parse `git log --graph --format=%x1f<COMMIT_FORMAT>`.
pub fn parse_graph(out: &str) -> Vec<GraphLine> {
    out.lines()
        .map(|line| match line.split_once(SEP) {
            Some((graph, rest)) => GraphLine { graph: graph.to_string(), commit: parse_commit(rest) },
            None => GraphLine { graph: line.to_string(), commit: None },
        })
        .collect()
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

/// Format matching `parse_commit_info`.
pub const COMMIT_INFO_FORMAT: &str = "%H%x1f%an%x1f%ae%x1f%ad%x1f%P%x1f%B";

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

/// Parse `git log --follow --name-status --format=%x1e<COMMIT_FORMAT>`.
pub fn parse_file_log(out: &str) -> Vec<FileCommit> {
    out.split(REC)
        .filter_map(|rec| {
            let mut lines = rec.lines();
            let commit = parse_commit(lines.next()?)?;
            let file = lines.rfind(|l| !l.trim().is_empty()).and_then(parse_name_status_line)?;
            Some(FileCommit { commit, file })
        })
        .collect()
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
    let mut res: Vec<TreeEntry> = out
        .split('\0')
        .filter_map(|rec| {
            let (meta, path) = rec.split_once('\t')?;
            let mut m = meta.split(' ');
            let mode = m.next()?;
            let kind = match m.next()? {
                "tree" => TreeKind::Dir,
                "commit" => TreeKind::Submodule,
                _ if mode == "120000" => TreeKind::Link,
                _ => TreeKind::File,
            };
            let name = path.rsplit('/').next().unwrap_or(path).to_string();
            Some(TreeEntry { kind, name })
        })
        .collect();
    res.sort_by(|a, b| (a.kind, &a.name).cmp(&(b.kind, &b.name)));
    res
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

#[cfg(test)]
mod tests {
    use super::*;

    fn commit_line(hash: &str, refs: &str, subject: &str) -> String {
        format!("{hash}\x1f{}\x1fAda Lovelace\x1f2 days ago\x1f{refs}\x1f{subject}", &hash[..7])
    }

    #[test]
    fn commit_subject_may_contain_separators_of_other_formats() {
        let c = parse_commit(&commit_line("abcdef1234", "HEAD -> main", "fix: a\tb | c")).unwrap();
        assert_eq!(c.short, "abcdef1");
        assert_eq!(c.refs, "HEAD -> main");
        assert_eq!(c.subject, "fix: a\tb | c");
    }

    #[test]
    fn commit_with_missing_fields_is_rejected() {
        assert_eq!(parse_commit("abc\x1fab"), None);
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
        assert_eq!(g[0].graph, "* ");
        assert_eq!(g[0].commit.as_ref().unwrap().subject, "merge");
        assert_eq!(g[1].graph, "|\\  ");
        assert!(g[1].commit.is_none());
        assert_eq!(g[2].graph, "| * ");
        assert_eq!(g[2].commit.as_ref().unwrap().refs, "origin/x");
    }

    #[test]
    fn commit_info_keeps_multiline_message() {
        let s = "h\x1fAda\x1fa@b.c\x1f2024-01-01\x1fp1 p2\x1ftitle\n\nbody line\n\n";
        let i = parse_commit_info(s).unwrap();
        assert_eq!(i.parents, vec!["p1", "p2"]);
        assert_eq!(i.message, "title\n\nbody line");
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
        assert_eq!(log[1].commit.subject, "add");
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
}
