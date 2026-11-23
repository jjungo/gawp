//! Read-only access to a repository through the `git` CLI.
//!
//! Every command runs with color, pagers, external diff tools and optional
//! locks disabled, so neither user config nor gawp itself can change the
//! repository or break parsing.

pub mod parse;

pub use parse::*;

use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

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
    "--no-pager",
];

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
        let mut h = Head::default();
        match self.run(&["symbolic-ref", "--short", "-q", "HEAD"]) {
            Ok(b) => h.branch = b.trim().to_string(),
            Err(_) => {
                h.detached = true;
                h.branch = self
                    .run(&["rev-parse", "--short", "HEAD"])
                    .map(|s| s.trim().to_string())
                    .unwrap_or_else(|_| "?".into());
            }
        }
        if let Ok(u) = self.run(&["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]) {
            h.upstream = Some(u.trim().to_string());
            if let Ok(c) = self.run(&["rev-list", "--left-right", "--count", "@{u}...HEAD"]) {
                let mut n = c.split_whitespace().map(|n| n.parse().unwrap_or(0));
                h.behind = n.next().unwrap_or(0);
                h.ahead = n.next().unwrap_or(0);
            }
        }
        if let Ok(dir) = self.run(&["rev-parse", "--absolute-git-dir"]) {
            let dir = Path::new(dir.trim());
            h.state = [
                ("MERGE_HEAD", "MERGING"),
                ("rebase-merge", "REBASING"),
                ("rebase-apply", "REBASING"),
                ("CHERRY_PICK_HEAD", "CHERRY-PICKING"),
                ("REVERT_HEAD", "REVERTING"),
                ("BISECT_LOG", "BISECTING"),
            ]
            .iter()
            .find(|(f, _)| dir.join(f).exists())
            .map(|(_, s)| *s);
        }
        h
    }

    /// `git log --graph` with arbitrary extra arguments (revisions, filters, pathspecs).
    pub fn graph(&self, args: &[String], limit: usize) -> Result<Vec<GraphLine>> {
        let a = graph_args(args, limit);
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        match self.run(&a) {
            Ok(out) => Ok(parse_graph(&out)),
            Err(_) if !self.has_commits() => Ok(vec![]),
            Err(e) => Err(e),
        }
    }

    /// `graph` in a background thread, for slow queries like `-G` over all history.
    pub fn spawn_graph(&self, args: &[String], limit: usize) -> Result<Job<Vec<GraphLine>>> {
        let a = graph_args(args, limit);
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        Job::spawn(self.command(&a), |out| parse_graph(&out))
    }

    pub fn commit_info(&self, rev: &str) -> Result<CommitInfo> {
        let format = format!("--format={COMMIT_INFO_FORMAT}");
        let out = self.run(&["show", "-s", &format, "--date=format:%Y-%m-%d %H:%M", rev, "--"])?;
        parse_commit_info(&out).ok_or_else(|| Error(format!("cannot read commit {rev}")))
    }

    /// Files changed by `rev` against its first parent.
    pub fn commit_files(&self, rev: &str) -> Result<Vec<FileChange>> {
        let out = self.run(&[
            "show",
            "--format=",
            "--name-status",
            "-z",
            "-M",
            "--diff-merges=first-parent",
            rev,
            "--",
        ])?;
        Ok(parse_name_status_z(&out))
    }

    pub fn commit_diff(&self, rev: &str, file: &FileChange) -> String {
        let mut a = vec!["show", "--no-ext-diff", "--format=", "-M", "--diff-merges=first-parent", rev, "--"];
        a.extend(pathspec(file));
        self.run_lossy(&a)
    }

    /// Files differing between `a` and `b` (`None` = working tree).
    pub fn compare_files(&self, a: &str, b: Option<&str>) -> Result<Vec<FileChange>> {
        let mut args = vec!["diff", "--name-status", "-z", "-M", a];
        args.extend(b);
        args.push("--");
        Ok(parse_name_status_z(&self.run(&args)?))
    }

    pub fn compare_diff(&self, a: &str, b: Option<&str>, file: &FileChange) -> String {
        let mut args = vec!["diff", "--no-ext-diff", "-M", a];
        args.extend(b);
        args.push("--");
        args.extend(pathspec(file));
        self.run_lossy(&args)
    }

    pub fn status(&self) -> Result<Vec<Change>> {
        let out = self.run(&["status", "--porcelain=v1", "-z", "--untracked-files=all"])?;
        Ok(parse_status(&out))
    }

    pub fn status_diff(&self, c: &Change) -> String {
        let p = c.path.as_str();
        match c.area {
            Area::Staged => self.run_lossy(&["diff", "--no-ext-diff", "--cached", "-M", "--", p]),
            Area::Unstaged | Area::Conflict => self.run_lossy(&["diff", "--no-ext-diff", "--", p]),
            Area::Untracked => self.run_lossy(&["diff", "--no-ext-diff", "--no-index", "--", "/dev/null", p]),
        }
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

    pub fn stash_diff(&self, name: &str) -> String {
        self.run_lossy(&["stash", "show", "--no-ext-diff", "-p", "--include-untracked", name])
    }

    pub fn worktrees(&self) -> Result<Vec<Worktree>> {
        Ok(parse_worktrees(&self.run(&["worktree", "list", "--porcelain"])?))
    }

    /// Entries of directory `dir` ("" for the root) at `rev`.
    pub fn tree(&self, rev: &str, dir: &str) -> Result<Vec<TreeEntry>> {
        let spec = if dir.is_empty() { rev.to_string() } else { format!("{rev}:{dir}") };
        Ok(parse_tree(&self.run(&["ls-tree", "-z", &spec])?))
    }

    /// Raw content of `path` at `rev`.
    pub fn blob(&self, rev: &str, path: &str) -> Result<Vec<u8>> {
        self.run_bytes(&["show", &format!("{rev}:{path}")])
    }

    /// History of one file, following renames.
    pub fn file_log(&self, path: &str, limit: usize) -> Result<Vec<FileCommit>> {
        let format = format!("--format=%x1e{COMMIT_FORMAT}");
        let limit = limit.to_string();
        let out = self.run(&["log", "--follow", "--name-status", "-M", &format, "-n", &limit, "--", path])?;
        Ok(parse_file_log(&out))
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

fn graph_args(args: &[String], limit: usize) -> Vec<String> {
    let mut a: Vec<String> =
        ["log", "--graph", &format!("--format=%x1f{COMMIT_FORMAT}"), "-n", &limit.to_string()]
            .map(String::from)
            .into();
    a.extend(args.iter().cloned());
    a
}

/// A git command running in the background. Dropping it kills the process.
pub struct Job<T> {
    child: Arc<Mutex<Child>>,
    rx: Receiver<Result<T>>,
}

impl<T: Send + 'static> Job<T> {
    fn spawn(mut cmd: Command, parse: impl FnOnce(String) -> T + Send + 'static) -> Result<Self> {
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error(format!("cannot run git: {e}")))?;
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let child = Arc::new(Mutex::new(child));
        let (tx, rx) = mpsc::channel();
        let handle = Arc::clone(&child);
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let mut err = String::new();
            let _ = stdout.read_to_end(&mut out);
            let _ = stderr.read_to_string(&mut err);
            let ok = handle.lock().map(|mut c| c.wait().is_ok_and(|s| s.success())).unwrap_or(false);
            let result = if ok {
                Ok(parse(String::from_utf8_lossy(&out).into_owned()))
            } else {
                let msg = err.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("git failed");
                Err(Error(msg.to_string()))
            };
            let _ = tx.send(result); // the receiver is gone if the job was cancelled
        });
        Ok(Job { child, rx })
    }

    /// The result, once the command has finished.
    pub fn poll(&self) -> Option<Result<T>> {
        self.rx.try_recv().ok()
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        if let Ok(mut c) = self.child.lock() {
            let _ = c.kill();
        }
    }
}

/// Pathspec for a change: both names of a rename, so git can pair them.
fn pathspec(file: &FileChange) -> impl Iterator<Item = &str> {
    std::iter::once(file.path.as_str()).chain(file.old.as_deref())
}
