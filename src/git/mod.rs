//! Read-only access to a repository through the `git` CLI.
//!
//! Every command runs with color, pagers, external diff tools and optional
//! locks disabled, so neither user config nor gawp itself can change the
//! repository or break parsing.

pub mod parse;

pub use parse::*;

use std::fmt;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

const BASE_ARGS: &[&str] = &[
    "-c",
    "color.ui=never",
    "-c",
    "core.quotepath=false",
    "-c",
    "log.showSignature=false",
    "-c",
    "diff.noprefix=false",
    // A repository's own config can name programs for git to run. gawp only
    // reads and never needs them: no fsmonitor hook (run by `git status`);
    // diffs pass --no-textconv for the same reason.
    "-c",
    "core.fsmonitor=false",
    "--no-pager",
];

/// Whether diffs show whitespace changes (`git diff -w` when ignored).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Whitespace {
    #[default]
    Show,
    Ignore,
}

impl Whitespace {
    pub fn flag(self) -> Option<&'static str> {
        match self {
            Whitespace::Show => None,
            Whitespace::Ignore => Some("-w"),
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Whitespace::Show => Whitespace::Ignore,
            Whitespace::Ignore => Whitespace::Show,
        }
    }
}

/// Summary of HEAD for the header bar.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Head {
    pub branch: String,
    pub detached: bool,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub state: Option<&'static str>,
}

/// What the header shows and what logs depend on, read in one go.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RepoState {
    pub head: Head,
    pub remotes: Vec<String>,
    /// See `Git::refs_signature`.
    pub refs_sig: String,
}

/// Run `a` and `b` at the same time: git calls are processes, so independent
/// ones cost the time of the slowest instead of the sum.
pub fn join<A: Send, B: Send>(a: impl FnOnce() -> A + Send, b: impl FnOnce() -> B + Send) -> (A, B) {
    std::thread::scope(|s| {
        let a = s.spawn(a);
        let b = b();
        match a.join() {
            Ok(a) => (a, b),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

/// A repository (or one of its worktrees) rooted at `root`.
#[derive(Debug, Clone)]
pub struct Git {
    root: PathBuf,
}

impl Git {
    /// Find the worktree containing `dir`.
    pub fn discover(dir: &Path) -> Result<Self> {
        let probe = Git { root: dir.to_path_buf() };
        let top = probe.run(&["rev-parse", "--show-toplevel"])?;
        Ok(Git { root: PathBuf::from(top.trim()) })
    }

    /// The same repository seen from another worktree.
    pub fn at(&self, root: &Path) -> Self {
        Git { root: root.to_path_buf() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new("git");
        c.current_dir(&self.root)
            .args(BASE_ARGS)
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null());
        c
    }

    fn output(&self, args: &[&str]) -> Result<std::process::Output> {
        self.command(args).output().map_err(|e| Error(format!("cannot run git: {e}")))
    }

    /// Run git: stdout on success, the first useful stderr line otherwise.
    pub fn run(&self, args: &[&str]) -> Result<String> {
        let out = self.output(args)?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("hint:"))
            .unwrap_or("git failed");
        Err(Error(msg.to_string()))
    }

    /// Run git and keep stdout whatever the exit code (`diff --no-index` exits 1).
    fn run_lossy(&self, args: &[&str]) -> String {
        self.output(args).map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
    }

    fn run_bytes(&self, args: &[&str]) -> Result<Vec<u8>> {
        let out = self.output(args)?;
        if out.status.success() {
            Ok(out.stdout)
        } else {
            Err(Error(String::from_utf8_lossy(&out.stderr).trim().to_string()))
        }
    }

    pub fn has_commits(&self) -> bool {
        self.run(&["rev-parse", "-q", "--verify", "HEAD"]).is_ok()
    }

    pub fn head(&self) -> Head {
        let ((branch, detached), (upstream, state)) =
            join(|| self.branch(), || join(|| self.upstream(), || self.operation()));
        let (upstream, behind, ahead) = match upstream {
            Some((name, behind, ahead)) => (Some(name), behind, ahead),
            None => (None, 0, 0),
        };
        Head { branch, detached, upstream, ahead, behind, state }
    }

    /// The checked-out branch, or the short hash of a detached HEAD (then true).
    fn branch(&self) -> (String, bool) {
        match self.run(&["symbolic-ref", "--short", "-q", "HEAD"]) {
            Ok(b) => (b.trim().to_string(), false),
            Err(_) => {
                let hash = self.run(&["rev-parse", "--short", "HEAD"]);
                (hash.map(|s| s.trim().to_string()).unwrap_or_else(|_| "?".into()), true)
            }
        }
    }

    /// The upstream of HEAD, and how many commits HEAD is behind and ahead of it.
    fn upstream(&self) -> Option<(String, usize, usize)> {
        let (name, count) = join(
            || self.run(&["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]),
            || self.run(&["rev-list", "--left-right", "--count", "@{u}...HEAD"]),
        );
        let count = count.unwrap_or_default();
        let mut n = count.split_whitespace().map(|n| n.parse().unwrap_or(0));
        Some((name.ok()?.trim().to_string(), n.next().unwrap_or(0), n.next().unwrap_or(0)))
    }

    /// The operation in progress (merge, rebase…), if any.
    fn operation(&self) -> Option<&'static str> {
        let dir = self.run(&["rev-parse", "--absolute-git-dir"]).ok()?;
        let dir = Path::new(dir.trim());
        [
            ("MERGE_HEAD", "MERGING"),
            ("rebase-merge", "REBASING"),
            ("rebase-apply", "REBASING"),
            ("CHERRY_PICK_HEAD", "CHERRY-PICKING"),
            ("REVERT_HEAD", "REVERTING"),
            ("BISECT_LOG", "BISECTING"),
        ]
        .iter()
        .find(|(f, _)| dir.join(f).exists())
        .map(|(_, s)| *s)
    }

    /// HEAD, remotes and the refs signature, read with concurrent git calls.
    pub fn state(&self) -> RepoState {
        let (head, (remotes, refs_sig)) =
            join(|| self.head(), || join(|| self.remotes(), || self.refs_signature()));
        RepoState { head, remotes, refs_sig }
    }

    /// `git log --graph` with arbitrary extra arguments (revisions, filters, pathspecs).
    pub fn graph(&self, args: &[String]) -> Result<Vec<GraphLine>> {
        let a = graph_args(args);
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        match self.run(&a) {
            Ok(out) => Ok(parse_graph(&out)),
            Err(_) if !self.has_commits() => Ok(vec![]),
            Err(e) => Err(e),
        }
    }

    /// `graph`, streamed from a background thread: the whole history, however long.
    pub fn stream_graph(&self, args: &[String]) -> Result<Stream<GraphLine>> {
        let a = graph_args(args);
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        // a log fails in a repository without commits: checked only if it does
        let git = self.clone();
        Stream::spawn(
            self.command(&a),
            move || !git.has_commits(),
            |line| line.and_then(parse_graph_line).into_iter().collect(),
        )
    }

    /// A commit and the files it changed against its first parent, from a
    /// single git call: this runs for every commit the selection stops on.
    pub fn commit(&self, rev: &str) -> Result<(CommitInfo, Vec<FileChange>)> {
        let out = self.run(&[
            "show",
            &format!("--format={COMMIT_SHOW_FORMAT}"),
            "--date=format:%Y-%m-%d %H:%M",
            "--name-status",
            "-z",
            "-M",
            "--diff-merges=first-parent",
            "--end-of-options",
            rev,
            "--",
        ])?;
        parse_commit_show(&out).ok_or_else(|| Error(format!("cannot read commit {rev}")))
    }

    pub fn commit_diff(&self, rev: &str, file: &FileChange, ws: Whitespace) -> String {
        let mut a =
            vec!["show", "--no-ext-diff", "--no-textconv", "--format=", "-M", "--diff-merges=first-parent"];
        a.extend(ws.flag());
        a.extend(["--end-of-options", rev, "--"]);
        a.extend(pathspec(file));
        self.run_lossy(&a)
    }

    /// Paths of the files of `rev` whose diff matches `pattern` (`-G`): without
    /// `--pickaxe-all`, git leaves out the files that don't match.
    pub fn pickaxe_files(&self, rev: &str, pattern: &str) -> Result<Vec<String>> {
        let out = self.run(&[
            "show",
            "--no-ext-diff",
            "--no-textconv",
            "--format=",
            "--name-only",
            "-z",
            "-M",
            "--diff-merges=first-parent",
            "-G",
            pattern,
            "--end-of-options",
            rev,
            "--",
        ])?;
        Ok(out
            .split('\0')
            .map(|p| p.trim_start_matches('\n'))
            .filter(|p| !p.is_empty())
            .map(String::from)
            .collect())
    }

    /// The diff of the files of `rev` that match `pattern` (`-G`), one after the other.
    pub fn pickaxe_diff(&self, rev: &str, pattern: &str, ws: Whitespace) -> String {
        let mut a =
            vec!["show", "--no-ext-diff", "--no-textconv", "--format=", "-M", "--diff-merges=first-parent"];
        a.extend(ws.flag());
        a.extend(["-G", pattern, "--end-of-options", rev, "--"]);
        self.run_lossy(&a)
    }

    /// Files differing between `a` and `b` (`None` = working tree).
    pub fn compare_files(&self, a: &str, b: Option<&str>) -> Result<Vec<FileChange>> {
        let mut args = vec!["diff", "--name-status", "-z", "-M", "--end-of-options", a];
        args.extend(b);
        args.push("--");
        Ok(parse_name_status_z(&self.run(&args)?))
    }

    pub fn compare_diff(&self, a: &str, b: Option<&str>, file: &FileChange, ws: Whitespace) -> String {
        let mut args = vec!["diff", "--no-ext-diff", "--no-textconv", "-M"];
        args.extend(ws.flag());
        args.extend(["--end-of-options", a]);
        args.extend(b);
        args.push("--");
        args.extend(pathspec(file));
        self.run_lossy(&args)
    }

    pub fn status(&self) -> Result<Vec<Change>> {
        let out = self.run(&["status", "--porcelain=v1", "-z", "--untracked-files=all"])?;
        Ok(parse_status(&out))
    }

    pub fn status_diff(&self, c: &Change, ws: Whitespace) -> String {
        let mut args = vec!["diff", "--no-ext-diff", "--no-textconv"];
        args.extend(ws.flag());
        match c.area {
            Area::Staged => args.extend(["--cached", "-M", "--", &c.path]),
            Area::Unstaged | Area::Conflict => args.extend(["--", &c.path]),
            Area::Untracked => args.extend(["--no-index", "--", "/dev/null", &c.path]),
        }
        self.run_lossy(&args)
    }

    pub fn refs(&self) -> Result<Vec<Ref>> {
        let format = format!("--format={REF_FORMAT}");
        let out = self.run(&[
            "for-each-ref",
            "--sort=-creatordate",
            &format,
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ])?;
        Ok(parse_refs(&out))
    }

    pub fn stashes(&self) -> Result<Vec<Stash>> {
        Ok(parse_stashes(&self.run(&["stash", "list", "--format=%gd%x1f%cr%x1f%s"])?))
    }

    pub fn stash_diff(&self, name: &str, ws: Whitespace) -> String {
        let mut args = vec!["stash", "show", "--no-ext-diff", "--no-textconv", "-p", "--include-untracked"];
        args.extend(ws.flag());
        args.push(name);
        self.run_lossy(&args)
    }

    pub fn worktrees(&self) -> Result<Vec<Worktree>> {
        Ok(parse_worktrees(&self.run(&["worktree", "list", "--porcelain"])?))
    }

    /// Entries of directory `dir` ("" for the root) at `rev`.
    pub fn tree(&self, rev: &str, dir: &str) -> Result<Vec<TreeEntry>> {
        let spec = if dir.is_empty() { rev.to_string() } else { format!("{rev}:{dir}") };
        Ok(parse_tree(&self.run(&["ls-tree", "-z", "--end-of-options", &spec])?))
    }

    /// Every entry below `dir` at `rev`, at any depth; names are paths relative to `dir`.
    pub fn tree_recursive(&self, rev: &str, dir: &str) -> Result<Vec<TreeEntry>> {
        let spec = if dir.is_empty() { rev.to_string() } else { format!("{rev}:{dir}") };
        Ok(parse_tree_paths(&self.run(&["ls-tree", "-r", "-t", "-z", "--end-of-options", &spec])?))
    }

    /// Raw content of `path` at `rev`.
    pub fn blob(&self, rev: &str, path: &str) -> Result<Vec<u8>> {
        // `show <rev>:<path>` ignores --end-of-options (git 2.34): a revision
        // that looks like an option is resolved to its hash first.
        let rev = if rev.starts_with('-') { self.resolve(rev)? } else { rev.to_string() };
        self.run_bytes(&["show", &format!("{rev}:{path}")])
    }

    /// Who last changed each line of `path`: at `rev`, or in the working tree
    /// (`None`; lines not committed yet have hash `UNCOMMITTED`). Ignores
    /// whitespace changes.
    pub fn blame(&self, rev: Option<&str>, path: &str) -> Result<Blame> {
        // blame doesn't take --end-of-options (git 2.34): a revision that
        // looks like an option is resolved to its hash first.
        let rev = match rev {
            Some(r) if r.starts_with('-') => Some(self.resolve(r)?),
            r => r.map(String::from),
        };
        let mut args = vec!["blame", "--porcelain", "-w"];
        args.extend(rev.as_deref());
        args.extend(["--", path]);
        Ok(parse_blame(&self.run(&args)?))
    }

    /// History of one file, following renames.
    pub fn file_log(&self, path: &str) -> Result<Vec<FileCommit>> {
        Ok(parse_file_log(&self.run(&file_log_args(path).iter().map(String::as_str).collect::<Vec<_>>())?))
    }

    /// `file_log`, streamed from a background thread.
    pub fn stream_file_log(&self, path: &str) -> Result<Stream<FileCommit>> {
        let a = file_log_args(path);
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        let mut parser = FileLogParser::default();
        Stream::spawn(
            self.command(&a),
            || false,
            move |line| match line {
                Some(l) => parser.feed(l).into_iter().collect(),
                None => parser.finish().into_iter().collect(),
            },
        )
    }

    /// Length git abbreviates hashes to in this repository (`core.abbrev`, or
    /// what's needed to stay unique: 12 for the kernel).
    pub fn abbrev(&self) -> usize {
        self.run(&["rev-parse", "--short", "HEAD"])
            .map(|s| s.trim().len())
            .ok()
            .filter(|&n| n >= 4)
            .unwrap_or(7)
    }

    /// Changes whenever a ref or HEAD moves; cheap enough to poll.
    pub fn refs_signature(&self) -> String {
        let (refs, head) = join(
            || self.run(&["for-each-ref", "--format=%(objectname) %(refname)"]).unwrap_or_default(),
            || self.run(&["rev-parse", "HEAD"]).unwrap_or_default(),
        );
        format!("{head}{refs}")
    }

    /// A git config value as git resolves it (repo, global, system), if set.
    pub fn config(&self, key: &str) -> Option<String> {
        self.run(&["config", "--get", key]).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
    }

    pub fn remotes(&self) -> Vec<String> {
        self.run(&["remote"]).map(|o| o.lines().map(String::from).collect()).unwrap_or_default()
    }

    /// Resolve a revision to a full hash.
    pub fn resolve(&self, rev: &str) -> Result<String> {
        self.run(&["rev-parse", "--verify", "--end-of-options", &format!("{rev}^{{commit}}")])
            .map(|s| s.trim().to_string())
    }
}

fn graph_args(args: &[String]) -> Vec<String> {
    let mut a: Vec<String> = ["log", "--graph", "--no-textconv", &format!("--format=%x1f{COMMIT_FORMAT}")]
        .map(String::from)
        .into();
    a.extend(args.iter().cloned());
    a
}

fn file_log_args(path: &str) -> Vec<String> {
    ["log", "--follow", "--name-status", "-M", &format!("--format=%x1e{COMMIT_FORMAT}"), "--", path]
        .map(String::from)
        .into()
}

/// Items are handed over in batches of at most this many...
const BATCH_ITEMS: usize = 2000;
/// ...or at least this often, so the first screen shows up quickly.
const BATCH_EVERY: Duration = Duration::from_millis(40);

enum Chunk<T> {
    Items(Vec<T>),
    Done(Result<()>),
}

/// What a stream produced since it was last polled.
pub struct Polled<T> {
    pub items: Vec<T>,
    /// Set once, when the command has finished.
    pub done: Option<Result<()>>,
}

/// Output of a git command parsed line by line in a background thread.
/// Dropping the stream kills the command.
pub struct Stream<T> {
    child: Arc<Mutex<Child>>,
    rx: Receiver<Chunk<T>>,
}

impl<T: Send + 'static> Stream<T> {
    /// `parse` gets each line, then `None` at the end of the output.
    /// When the command fails and `empty_ok` says so, it just yields nothing
    /// (log of an empty repository).
    fn spawn(
        mut cmd: Command,
        empty_ok: impl FnOnce() -> bool + Send + 'static,
        mut parse: impl FnMut(Option<&str>) -> Vec<T> + Send + 'static,
    ) -> Result<Self> {
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error(format!("cannot run git: {e}")))?;
        let stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let child = Arc::new(Mutex::new(child));
        let handle = Arc::clone(&child);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut raw = Vec::new();
            let mut batch = Vec::new();
            let mut sent = Instant::now();
            loop {
                raw.clear();
                match reader.read_until(b'\n', &mut raw) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let line = String::from_utf8_lossy(&raw);
                batch.extend(parse(Some(line.trim_end_matches(['\n', '\r']))));
                if batch.len() >= BATCH_ITEMS || (!batch.is_empty() && sent.elapsed() >= BATCH_EVERY) {
                    if tx.send(Chunk::Items(std::mem::take(&mut batch))).is_err() {
                        return; // nobody listens any more: the stream was dropped
                    }
                    sent = Instant::now();
                }
            }
            batch.extend(parse(None));
            if !batch.is_empty() && tx.send(Chunk::Items(batch)).is_err() {
                return;
            }
            let mut err = String::new();
            let _ = stderr.read_to_string(&mut err);
            let ok = handle.lock().map(|mut c| c.wait().is_ok_and(|s| s.success())).unwrap_or(false);
            let result = if ok || empty_ok() {
                Ok(())
            } else {
                let msg = err.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("git failed");
                Err(Error(msg.to_string()))
            };
            let _ = tx.send(Chunk::Done(result));
        });
        Ok(Stream { child, rx })
    }

    /// Everything that arrived since the last call, without blocking.
    pub fn poll(&self) -> Polled<T> {
        self.collect(None)
    }

    /// Like `poll`, but waits up to `timeout` for something to arrive.
    pub fn wait(&self, timeout: Duration) -> Polled<T> {
        self.collect(Some(timeout))
    }

    fn collect(&self, timeout: Option<Duration>) -> Polled<T> {
        let mut polled = Polled { items: Vec::new(), done: None };
        let mut add = |chunk| match chunk {
            Chunk::Items(items) => polled.items.extend(items),
            Chunk::Done(r) => polled.done = Some(r),
        };
        if let Some(t) = timeout
            && let Ok(chunk) = self.rx.recv_timeout(t)
        {
            add(chunk);
        }
        while let Ok(chunk) = self.rx.try_recv() {
            add(chunk);
        }
        polled
    }
}

impl<T> Drop for Stream<T> {
    fn drop(&mut self) {
        if let Ok(mut c) = self.child.lock() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Pathspec for a change: both names of a rename, so git can pair them.
fn pathspec(file: &FileChange) -> impl Iterator<Item = &str> {
    std::iter::once(file.path.as_str()).chain(file.old.as_deref())
}
