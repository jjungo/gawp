//! Read-only access to a repository through gitoxide (`gix`), in process.
//!
//! The repository is opened with every program its config could name
//! switched off (filter drivers; gix runs no fsmonitor, textconv or external
//! diff), and nothing here writes to it: no index refresh, no lock files.

mod blame;
mod combined;
pub mod diff;
pub mod graph;
pub mod log;
mod status;
mod topo;
mod types;

pub use types::*;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use gix::ObjectId;
use gix::bstr::ByteSlice;
use gix::prelude::ObjectIdExt as _;

use diff::err;
use status::Source;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// Whether diffs show whitespace changes (`git diff -w` when ignored).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Whitespace {
    #[default]
    Show,
    Ignore,
}

impl Whitespace {
    pub fn toggled(self) -> Self {
        match self {
            Whitespace::Show => Whitespace::Ignore,
            Whitespace::Ignore => Whitespace::Show,
        }
    }
}

/// Lines of context around changes, as git's default (`-U3`).
pub const DEFAULT_CONTEXT: u32 = 3;

/// How diffs are written: `-w` or not, and `-U<context>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffOptions {
    pub whitespace: Whitespace,
    /// Lines of context around changes.
    pub context: u32,
}

impl Default for DiffOptions {
    fn default() -> Self {
        DiffOptions { whitespace: Whitespace::Show, context: DEFAULT_CONTEXT }
    }
}

/// Git's default context with these whitespace rules.
impl From<Whitespace> for DiffOptions {
    fn from(whitespace: Whitespace) -> Self {
        DiffOptions { whitespace, ..Default::default() }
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
#[derive(Clone)]
pub struct Git {
    root: PathBuf,
    repo: gix::ThreadSafeRepository,
}

impl fmt::Debug for Git {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Git").field("root", &self.root).finish()
    }
}

/// Open the repository whose worktree holds `dir`, made safe to read.
fn open(dir: &Path) -> Result<gix::ThreadSafeRepository> {
    let repo = gix::discover(dir).map_err(err)?;
    if repo.workdir().is_none() {
        return Err(Error(format!("{}: a bare repository has no working tree", dir.display())));
    }
    Ok(defuse(repo).into_sync())
}

/// Drop what in the config names programs to run: filter drivers (run to
/// compare working-tree files), and keep fsmonitor off.
fn defuse(mut repo: gix::Repository) -> gix::Repository {
    let mut config = repo.config_snapshot_mut();
    let filters: Vec<_> = config
        .sections_and_ids()
        .filter(|(s, _)| s.header().name().eq_ignore_ascii_case(b"filter"))
        .map(|(_, id)| id)
        .collect();
    for id in filters {
        config.remove_section_by_id(id);
    }
    let _ = config.set_raw_value("core.fsmonitor", "false");
    let _ = config.commit();
    repo.object_cache_size_if_unset(32 * 1024 * 1024);
    repo
}

/// A handle on `repo` for the current thread.
pub(crate) fn local(repo: &gix::ThreadSafeRepository) -> gix::Repository {
    let mut r = repo.to_thread_local();
    r.object_cache_size_if_unset(32 * 1024 * 1024);
    r
}

/// The object a revision names: a full ref name is looked up as is (it can't
/// be taken for anything else, whatever it is called), else rev-parse syntax.
pub(crate) fn find_object(repo: &gix::Repository, rev: &str) -> Result<ObjectId> {
    if (rev.starts_with("refs/") || rev == "HEAD")
        && let Ok(Some(mut r)) = repo.try_find_reference(rev)
    {
        return r.peel_to_id().map(|id| id.detach()).map_err(err);
    }
    if rev.starts_with('-') {
        // not an option, never: a name only
        return match repo.try_find_reference(rev) {
            Ok(Some(mut r)) => r.peel_to_id().map(|id| id.detach()).map_err(err),
            _ => Err(Error(format!("unknown revision {rev}"))),
        };
    }
    repo.rev_parse_single(rev).map(|id| id.detach()).map_err(|_| Error(format!("unknown revision {rev}")))
}

impl Git {
    /// Find the worktree containing `dir`.
    pub fn discover(dir: &Path) -> Result<Self> {
        // gix keeps the spelling it is given: `.` would make a root without a name
        let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let repo = open(&dir)?;
        let root = repo.to_thread_local().workdir().map(Path::to_path_buf).unwrap_or_default();
        Ok(Git { root, repo })
    }

    /// The same repository seen from another worktree.
    pub fn at(&self, root: &Path) -> Result<Self> {
        let repo = open(root).map_err(|e| Error(format!("{}: {e}", root.display())))?;
        Ok(Git { root: root.to_path_buf(), repo })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn repo(&self) -> gix::Repository {
        local(&self.repo)
    }

    /// A handle of its own on the repository, for a walk over all of history:
    /// the pack files it maps are unmapped once it is dropped.
    fn own_handle(&self) -> gix::ThreadSafeRepository {
        open(&self.root).unwrap_or_else(|_| self.repo.clone())
    }

    pub fn has_commits(&self) -> bool {
        self.repo().head_id().is_ok()
    }

    pub fn head(&self) -> Head {
        let repo = self.repo();
        let (branch, detached) = match repo.head_name() {
            Ok(Some(name)) => (name.shorten().to_str_lossy().into_owned(), false),
            _ => match repo.head_id() {
                Ok(id) => (short(&repo, id.detach()), true),
                Err(_) => ("?".into(), true),
            },
        };
        let (upstream, behind, ahead) = match self.upstream(&repo) {
            Some((name, behind, ahead)) => (Some(name), behind, ahead),
            None => (None, 0, 0),
        };
        Head { branch, detached, upstream, ahead, behind, state: operation(&repo) }
    }

    /// The upstream of HEAD, and how many commits HEAD is behind and ahead of it.
    fn upstream(&self, repo: &gix::Repository) -> Option<(String, usize, usize)> {
        let head = repo.head_name().ok()??;
        let (name, up) = tracking(repo, head.as_ref())?;
        let head_id = repo.head_id().ok()?.detach();
        let (behind, ahead) = ahead_behind(repo, up, head_id);
        Some((name, behind, ahead))
    }

    pub fn state(&self) -> RepoState {
        let (head, (remotes, refs_sig)) =
            join(|| self.head(), || join(|| self.remotes(), || self.refs_signature()));
        RepoState { head, remotes, refs_sig }
    }

    /// A graph log of what `git log` arguments `args` select (revisions,
    /// filters, pathspecs: see `log::LogSpec`).
    pub fn graph(&self, args: &[String]) -> Result<Vec<GraphLine>> {
        let mut out = Vec::new();
        log::walk(&self.own_handle(), args, &AtomicBool::new(false), &mut |l| {
            out.push(l);
            true
        })?;
        Ok(out)
    }

    /// `graph`, streamed from a background thread: the whole history, however long.
    pub fn stream_graph(&self, args: &[String]) -> Result<Stream<GraphLine>> {
        let repo = self.own_handle();
        let args = args.to_vec();
        Ok(Stream::spawn(move |stop, emit| log::walk(&repo, &args, stop, emit)))
    }

    fn commit_id(&self, repo: &gix::Repository, rev: &str) -> Result<ObjectId> {
        let id = find_object(repo, rev)?;
        let c = repo
            .find_object(id)
            .map_err(err)?
            .peel_to_commit()
            .map_err(|_| Error(format!("not a commit: {rev}")))?;
        Ok(c.id)
    }

    /// The tree of `rev` and of its first parent (`None` for a root commit).
    fn trees(&self, repo: &gix::Repository, rev: &str) -> Result<(Option<ObjectId>, ObjectId)> {
        let id = self.commit_id(repo, rev)?;
        let commit = repo.find_commit(id).map_err(err)?;
        let tree = commit.tree_id().map_err(err)?.detach();
        let parent = match commit.parent_ids().next() {
            Some(p) => Some(repo.find_commit(p).map_err(err)?.tree_id().map_err(err)?.detach()),
            None => None,
        };
        Ok((parent, tree))
    }

    /// A commit and the files it changed against its first parent.
    pub fn commit(&self, rev: &str) -> Result<(CommitInfo, Vec<FileChange>)> {
        let repo = self.repo();
        let id = self.commit_id(&repo, rev)?;
        let commit = repo.find_commit(id).map_err(err)?;
        let c = commit.decode().map_err(err)?;
        let author = c.author().map_err(err)?;
        let time = author.time().map_err(err)?;
        let info = CommitInfo {
            hash: id.to_string(),
            author: author.name.to_str_lossy().into_owned(),
            email: author.email.to_str_lossy().into_owned(),
            date: format_date(time.seconds, time.offset),
            parents: c.parents().map(|p| p.to_string()).collect(),
            message: c.message.to_str_lossy().trim_end().to_string(),
        };
        let (parent, tree) = self.trees(&repo, rev)?;
        let mut differ = diff::Differ::new(&repo)?;
        let files = differ.changes(&repo, parent, Some(tree), true)?.iter().map(|c| c.file()).collect();
        Ok((info, files))
    }

    pub fn commit_diff(&self, rev: &str, file: &FileChange, opts: impl Into<DiffOptions>) -> String {
        let opts: DiffOptions = opts.into();
        let repo = self.repo();
        let Ok((parent, tree)) = self.trees(&repo, rev) else { return String::new() };
        let old = file.old.as_deref().unwrap_or(&file.path);
        status::diff_file(
            &repo,
            &Source::Tree(parent),
            old,
            &Source::Tree(Some(tree)),
            &file.path,
            opts,
            self.abbrev_of(&repo),
        )
        .unwrap_or_default()
    }

    /// The combined diff of a merge, as `git show --cc` prints it: the paths
    /// where the merge differs from every parent and took neither side as it
    /// was (a conflict resolution, an edit in the merge itself), each with
    /// its diff. Empty for a commit that is not a merge.
    pub fn combined(&self, rev: &str, opts: impl Into<DiffOptions>) -> Result<Vec<(String, String)>> {
        let opts: DiffOptions = opts.into();
        let repo = self.repo();
        let commit = repo.find_commit(self.commit_id(&repo, rev)?).map_err(err)?;
        let tree = commit.tree_id().map_err(err)?.detach();
        let parents = commit
            .parent_ids()
            .map(|p| Ok(repo.find_commit(p).map_err(err)?.tree_id().map_err(err)?.detach()))
            .collect::<Result<Vec<_>>>()?;
        if parents.len() < 2 {
            return Ok(Vec::new());
        }
        if parents.len() > combined::MAX_PARENTS {
            return Err(Error(format!(
                "a merge of {} parents is beyond the {} a combined diff handles",
                parents.len(),
                combined::MAX_PARENTS
            )));
        }
        // A path is shown only if it changed against every parent: diff the
        // first parent, then look its changed paths up in the others rather
        // than diff them too (a parent far behind differs in thousands of
        // files). Rename detection only pairs added files with deleted ones:
        // it runs against a parent where a path left was added or deleted.
        let mut differ = diff::Differ::new(&repo)?;
        let mut changes = vec![differ.changes(&repo, Some(parents[0]), Some(tree), false)?];
        for &p in &parents[1..] {
            let ptree = repo.find_tree(p).map_err(err)?;
            let mut theirs = Vec::new();
            for c in &changes[0] {
                let old = ptree
                    .lookup_entry_by_path(&c.path)
                    .map_err(err)?
                    .map(|e| (e.object_id(), e.mode()))
                    .filter(|(_, m)| !m.is_tree());
                if old != c.new {
                    let status = match (old, c.new) {
                        (None, _) => 'A',
                        (_, None) => 'D',
                        (Some((_, a)), Some((_, b))) if a.kind() != b.kind() => 'T',
                        _ => 'M',
                    };
                    theirs.push(diff::TreeChange {
                        status,
                        path: c.path.clone(),
                        old_path: None,
                        old,
                        new: c.new,
                    });
                }
            }
            changes.push(theirs);
        }
        let candidates = combined::paths(&changes);
        for (i, &p) in parents.iter().enumerate() {
            if candidates.iter().any(|c| c.added[i] || c.result.id.is_none()) {
                changes[i] = differ.changes(&repo, Some(p), Some(tree), true)?;
            }
        }
        let abbrev = self.abbrev_of(&repo);
        let mut out = Vec::new();
        for p in combined::paths(&changes) {
            let mut text = String::new();
            if combined::write_path(&mut text, &repo, &p, opts, abbrev)? {
                out.push((p.path, text));
            }
        }
        Ok(out)
    }

    /// The changes of `rev` whose diff has an added or removed line matching `pattern` (`-G`).
    fn pickaxe(&self, repo: &gix::Repository, rev: &str, pattern: &str) -> Result<Vec<diff::TreeChange>> {
        let re = diff::pickaxe_regex(pattern, false)?;
        let (parent, tree) = self.trees(repo, rev)?;
        let mut differ = diff::Differ::new(repo)?;
        let mut out = Vec::new();
        for c in differ.changes(repo, parent, Some(tree), true)? {
            if diff::change_matches(repo, &c, &re)? {
                out.push(c);
            }
        }
        Ok(out)
    }

    /// Paths of the files of `rev` whose diff matches `pattern` (`-G`).
    pub fn pickaxe_files(&self, rev: &str, pattern: &str) -> Result<Vec<String>> {
        let repo = self.repo();
        Ok(self.pickaxe(&repo, rev, pattern)?.into_iter().map(|c| c.path).collect())
    }

    /// The diff of the files of `rev` that match `pattern` (`-G`), one after the other.
    pub fn pickaxe_diff(&self, rev: &str, pattern: &str, opts: impl Into<DiffOptions>) -> String {
        let opts: DiffOptions = opts.into();
        let repo = self.repo();
        let abbrev = self.abbrev_of(&repo);
        let mut out = String::new();
        for c in self.pickaxe(&repo, rev, pattern).unwrap_or_default() {
            let _ = diff::write_change(&mut out, &repo, &c, opts, abbrev);
        }
        out
    }

    /// The tree a revision names (a commit's, a tag's…).
    fn tree_of(&self, repo: &gix::Repository, rev: &str) -> Result<ObjectId> {
        let id = find_object(repo, rev)?;
        Ok(repo
            .find_object(id)
            .map_err(err)?
            .peel_to_tree()
            .map_err(|_| Error(format!("not a tree: {rev}")))?
            .id)
    }

    /// Files differing between `a` and `b` (`None` = working tree).
    pub fn compare_files(&self, a: &str, b: Option<&str>) -> Result<Vec<FileChange>> {
        let repo = self.repo();
        let ta = self.tree_of(&repo, a)?;
        match b {
            Some(b) => {
                let tb = self.tree_of(&repo, b)?;
                let mut differ = diff::Differ::new(&repo)?;
                Ok(differ.changes(&repo, Some(ta), Some(tb), true)?.iter().map(|c| c.file()).collect())
            }
            None => status::compare_worktree(&repo, ta),
        }
    }

    pub fn compare_diff(
        &self,
        a: &str,
        b: Option<&str>,
        file: &FileChange,
        opts: impl Into<DiffOptions>,
    ) -> String {
        let opts: DiffOptions = opts.into();
        let repo = self.repo();
        let Ok(ta) = self.tree_of(&repo, a) else { return String::new() };
        let to = match b {
            Some(b) => match self.tree_of(&repo, b) {
                Ok(t) => Source::Tree(Some(t)),
                Err(_) => return String::new(),
            },
            None => Source::Worktree,
        };
        let old = file.old.as_deref().unwrap_or(&file.path);
        status::diff_file(&repo, &Source::Tree(Some(ta)), old, &to, &file.path, opts, self.abbrev_of(&repo))
            .unwrap_or_default()
    }

    pub fn status(&self) -> Result<Vec<Change>> {
        // comparing HEAD's tree to the index reads trees all over the packs:
        // a handle of its own, so that what it maps goes once it is done
        status::status(&local(&self.own_handle()))
    }

    pub fn status_diff(&self, c: &Change, opts: impl Into<DiffOptions>) -> String {
        let opts: DiffOptions = opts.into();
        let repo = self.repo();
        let head = repo.head_tree_id().ok().map(|t| t.detach());
        let (a, b) = match c.area {
            Area::Staged => (Source::Tree(head), Source::Index),
            Area::Unstaged | Area::Conflict => (Source::Index, Source::Worktree),
            Area::Untracked => (Source::Tree(None), Source::Worktree),
        };
        status::diff_file(&repo, &a, &c.path, &b, &c.path, opts, self.abbrev_of(&repo)).unwrap_or_default()
    }

    pub fn refs(&self) -> Result<Vec<Ref>> {
        let repo = self.repo();
        let head = repo.head_name().ok().flatten().map(|n| n.as_bstr().to_owned());
        let mut out = Vec::new();
        let refs = repo.references().map_err(err)?;
        for (prefix, kind) in [
            ("refs/heads/", RefKind::Local),
            ("refs/remotes/", RefKind::Remote),
            ("refs/tags/", RefKind::Tag),
        ] {
            for r in refs.prefixed(prefix).map_err(err)? {
                let Ok(mut r) = r else { continue };
                let full = r.name().as_bstr().to_owned();
                if kind == RefKind::Remote && (full.ends_with(b"/HEAD") || r.target().try_id().is_none()) {
                    continue;
                }
                let name = full[prefix.len()..].to_str_lossy().into_owned();
                let (time, subject) = ref_details(&repo, &mut r);
                let (upstream, track) = match kind {
                    RefKind::Local => match tracking(&repo, full.as_bstr().try_into().map_err(err)?) {
                        Some((up, up_id)) => {
                            let track = match r.peel_to_id() {
                                Ok(id) => track_text(ahead_behind(&repo, up_id, id.detach())),
                                Err(_) => String::new(),
                            };
                            (up, track)
                        }
                        None => match configured_upstream(&repo, &name) {
                            Some(up) => (up, "[gone]".into()),
                            None => (String::new(), String::new()),
                        },
                    },
                    _ => (String::new(), String::new()),
                };
                out.push(Ref {
                    kind,
                    name,
                    head: head.as_ref() == Some(&full),
                    upstream,
                    track,
                    time,
                    subject,
                });
            }
        }
        // newest first, like `for-each-ref --sort=-creatordate`
        out.sort_by_key(|r| std::cmp::Reverse(r.time));
        Ok(out)
    }

    /// The annotated tag the full ref name `name` (`refs/tags/v1`) points
    /// at, `None` when it points at anything else (a lightweight tag, a
    /// branch) or isn't a ref.
    pub fn tag(&self, name: &str) -> Result<Option<TagInfo>> {
        let repo = self.repo();
        if !name.starts_with("refs/") {
            return Ok(None);
        }
        let Some(r) = repo.try_find_reference(name).map_err(err)? else { return Ok(None) };
        let Some(id) = r.target().try_id().map(|id| id.to_owned()) else { return Ok(None) };
        let obj = repo.find_object(id).map_err(err)?;
        if obj.kind != gix::objs::Kind::Tag {
            return Ok(None);
        }
        let tag = obj.clone().into_tag();
        let t = tag.decode().map_err(err)?;
        let tagger = t.tagger().map_err(err)?;
        let date = tagger.and_then(|s| s.time().ok()).map(|time| format_date(time.seconds, time.offset));
        let tagger =
            tagger.map(|s| (s.name.to_str_lossy().into_owned(), s.email.to_str_lossy().into_owned()));
        let info = TagInfo {
            name: t.name.to_str_lossy().into_owned(),
            tagger,
            date,
            message: t.message.to_str_lossy().trim_end().to_string(),
            object: String::new(),
            kind: String::new(),
        };
        let end = obj.peel_tags_to_end().map_err(err)?;
        Ok(Some(TagInfo { object: end.id.to_string(), kind: end.kind.to_string(), ..info }))
    }

    pub fn stashes(&self) -> Result<Vec<Stash>> {
        let repo = self.repo();
        let Ok(Some(r)) = repo.try_find_reference("refs/stash") else { return Ok(Vec::new()) };
        let mut log = r.log_iter();
        let Some(entries) = log.rev().map_err(err)? else { return Ok(Vec::new()) };
        let mut out = Vec::new();
        for (i, e) in entries.enumerate() {
            let Ok(e) = e else { continue };
            let Ok(commit) = repo.find_commit(e.new_oid) else { continue };
            let Ok(c) = commit.decode() else { continue };
            let time = c.committer().ok().and_then(|s| s.time().ok()).map_or(0, |t| t.seconds);
            out.push(Stash { name: format!("stash@{{{i}}}"), time, subject: log::subject(c.message) });
        }
        Ok(out)
    }

    /// The commit of stash `name` (`stash@{n}`).
    fn stash_commit(&self, repo: &gix::Repository, name: &str) -> Result<ObjectId> {
        let n: usize = name
            .strip_prefix("stash@{")
            .and_then(|s| s.strip_suffix('}'))
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| Error(format!("not a stash: {name}")))?;
        let r = repo.find_reference("refs/stash").map_err(err)?;
        let mut log = r.log_iter();
        let entries = log.rev().map_err(err)?.ok_or_else(|| Error("no stashes".into()))?;
        let e = entries.flatten().nth(n).ok_or_else(|| Error(format!("no {name}")))?;
        Ok(e.new_oid)
    }

    /// `git stash show -p --include-untracked`.
    pub fn stash_diff(&self, name: &str, opts: impl Into<DiffOptions>) -> String {
        let opts: DiffOptions = opts.into();
        let repo = self.repo();
        let run = || -> Result<String> {
            let id = self.stash_commit(&repo, name)?;
            let commit = repo.find_commit(id).map_err(err)?;
            let parents: Vec<ObjectId> = commit.parent_ids().map(|p| p.detach()).collect();
            let tree = commit.tree_id().map_err(err)?.detach();
            let tree_of = |c: ObjectId| -> Result<ObjectId> {
                Ok(repo.find_commit(c).map_err(err)?.tree_id().map_err(err)?.detach())
            };
            let base = parents.first().map(|&p| tree_of(p)).transpose()?;
            let mut differ = diff::Differ::new(&repo)?;
            let mut changes = differ.changes(&repo, base, Some(tree), true)?;
            if let Some(&untracked) = parents.get(2) {
                changes.extend(differ.changes(&repo, None, Some(tree_of(untracked)?), false)?);
                changes.sort_by(|a, b| a.path.cmp(&b.path));
            }
            let abbrev = self.abbrev_of(&repo);
            let mut out = String::new();
            for c in &changes {
                diff::write_change(&mut out, &repo, c, opts, abbrev)?;
            }
            Ok(out)
        };
        run().unwrap_or_default()
    }

    pub fn worktrees(&self) -> Result<Vec<Worktree>> {
        let repo = self.repo();
        let main = repo.main_repo().map_err(err)?;
        let describe = |r: &gix::Repository, path: PathBuf| Worktree {
            path,
            head: r.head_id().map(|id| id.to_string()).unwrap_or_default(),
            branch: r.head_name().ok().flatten().map(|n| n.shorten().to_str_lossy().into_owned()),
            bare: false,
            locked: false,
            prunable: false,
        };
        let mut out = Vec::new();
        match main.workdir() {
            Some(dir) => out.push(describe(&main, dir.to_path_buf())),
            None => {
                let mut w = describe(&main, main.git_dir().to_path_buf());
                w.bare = true;
                out.push(w);
            }
        }
        for proxy in main.worktrees().map_err(err)? {
            let locked = proxy.is_locked();
            let prunable = proxy.is_prunable();
            let Ok(base) = proxy.base() else { continue };
            let mut w = match proxy.into_repo_with_possibly_inaccessible_worktree() {
                Ok(r) => describe(&r, base),
                Err(_) => describe(&main, base),
            };
            w.locked = locked;
            w.prunable = prunable;
            out.push(w);
        }
        Ok(out)
    }

    /// Entries of directory `dir` ("" for the root) at `rev`: directories first.
    pub fn tree(&self, rev: &str, dir: &str) -> Result<Vec<TreeEntry>> {
        let mut entries = Vec::new();
        self.list_tree(rev, dir, false, &mut entries)?;
        entries.sort_by(|a, b| (a.kind, &a.name).cmp(&(b.kind, &b.name)));
        Ok(entries)
    }

    /// Every entry below `dir` at `rev`, at any depth; names are paths relative
    /// to `dir`, a directory before what it holds.
    pub fn tree_recursive(&self, rev: &str, dir: &str) -> Result<Vec<TreeEntry>> {
        let mut entries = Vec::new();
        self.list_tree(rev, dir, true, &mut entries)?;
        Ok(entries)
    }

    fn list_tree(&self, rev: &str, dir: &str, recurse: bool, out: &mut Vec<TreeEntry>) -> Result<()> {
        let repo = self.repo();
        let root = self.tree_of(&repo, rev)?;
        let tree = if dir.is_empty() {
            root
        } else {
            match status::tree_entry(&repo, root, dir)? {
                Some((id, mode)) if mode.is_tree() => id,
                _ => return Err(Error(format!("no directory {dir} at {rev}"))),
            }
        };
        fn walk(
            repo: &gix::Repository,
            tree: ObjectId,
            prefix: &str,
            recurse: bool,
            out: &mut Vec<TreeEntry>,
        ) -> Result<()> {
            let t = repo.find_tree(tree).map_err(err)?;
            let decoded = t.decode().map_err(err)?;
            for e in &decoded.entries {
                let name = format!("{prefix}{}", e.filename.to_str_lossy());
                let kind = if e.mode.is_tree() {
                    TreeKind::Dir
                } else if e.mode.is_commit() {
                    TreeKind::Submodule
                } else if e.mode.is_link() {
                    TreeKind::Link
                } else {
                    TreeKind::File
                };
                out.push(TreeEntry { kind, name: name.clone() });
                if recurse && kind == TreeKind::Dir {
                    walk(repo, e.oid.to_owned(), &format!("{name}/"), recurse, out)?;
                }
            }
            Ok(())
        }
        walk(&repo, tree, "", recurse, out)
    }

    /// Raw content of `path` at `rev`.
    pub fn blob(&self, rev: &str, path: &str) -> Result<Vec<u8>> {
        let repo = self.repo();
        let tree = self.tree_of(&repo, rev)?;
        match status::tree_entry(&repo, tree, path)? {
            Some((id, mode)) if !mode.is_tree() => diff::entry_data(&repo, id, mode),
            _ => Err(Error(format!("path '{path}' does not exist in '{rev}'"))),
        }
    }

    /// Who last changed each line of `path`: at `rev`, or in the working tree
    /// (`None`; lines not committed yet have hash `UNCOMMITTED`).
    pub fn blame(&self, rev: Option<&str>, path: &str) -> Result<Blame> {
        let repo = self.repo();
        let rev = rev.map(|r| self.commit_id(&repo, r)).transpose()?;
        blame::blame(&repo, rev, path)
    }

    /// History of one file, following renames.
    pub fn file_log(&self, path: &str) -> Result<Vec<FileCommit>> {
        let mut out = Vec::new();
        log::file_log(&self.own_handle(), path, &AtomicBool::new(false), &mut |c| {
            out.push(c);
            true
        })?;
        Ok(out)
    }

    /// `file_log`, streamed from a background thread.
    pub fn stream_file_log(&self, path: &str) -> Result<Stream<FileCommit>> {
        let repo = self.own_handle();
        let path = path.to_string();
        Ok(Stream::spawn(move |stop, emit| log::file_log(&repo, &path, stop, emit)))
    }

    /// Length git abbreviates hashes to in this repository (`core.abbrev`, or
    /// what's needed to stay unique: 12 for the kernel).
    pub fn abbrev(&self) -> usize {
        self.abbrev_of(&self.repo())
    }

    fn abbrev_of(&self, repo: &gix::Repository) -> usize {
        repo.head_id()
            .ok()
            .and_then(|id| id.shorten().ok())
            .map(|p| p.hex_len())
            .filter(|&n| n >= 4)
            .unwrap_or(7)
    }

    /// `hash` abbreviated to at least `min` digits, longer if needed to
    /// stay unique among the objects of the repository now, so git can
    /// resolve it (`git rev-parse --short=<min>`). Other text is returned
    /// unchanged.
    pub fn short_hash(&self, hash: &str, min: usize) -> String {
        let Ok(id) = ObjectId::from_hex(hash.as_bytes()) else { return hash.to_string() };
        let repo = self.repo();
        let unique = id.attach(&repo).shorten().map(|p| p.hex_len()).unwrap_or(hash.len());
        hash[..unique.max(min).min(hash.len())].to_string()
    }

    /// Changes whenever a ref or HEAD moves; cheap enough to poll.
    pub fn refs_signature(&self) -> String {
        let repo = self.repo();
        let mut sig = repo.head_id().map(|id| id.to_string()).unwrap_or_default();
        if let Ok(refs) = repo.references()
            && let Ok(all) = refs.all()
        {
            for r in all.flatten() {
                let target = match r.target().try_id() {
                    Some(id) => id.to_string(),
                    None => r.target().try_name().map(|n| n.as_bstr().to_string()).unwrap_or_default(),
                };
                sig.push_str(&format!("\n{target} {}", r.name().as_bstr()));
            }
        }
        sig
    }

    /// A git config value from the config files (repository, global,
    /// system), read afresh, if set. Environment variables that git reads
    /// in its place (`GIT_EDITOR`…) are left to the caller, as with `git config`.
    pub fn config(&self, key: &str) -> Option<String> {
        use gix::config::Source;
        let repo = gix::open(self.repo().git_dir()).ok()?;
        let files = |m: &gix::config::file::Metadata| {
            !matches!(m.source, Source::Env | Source::EnvOverride | Source::Api)
        };
        let v =
            repo.config_snapshot().plumbing().string_filter(key, files)?.to_str_lossy().trim().to_string();
        (!v.is_empty()).then_some(v)
    }

    pub fn remotes(&self) -> Vec<String> {
        self.repo().remote_names().into_iter().map(|n| n.to_str_lossy().into_owned()).collect()
    }

    pub fn resolve(&self, rev: &str) -> Result<String> {
        let repo = self.repo();
        self.commit_id(&repo, rev).map(|id| id.to_string())
    }

    /// `git merge-base --is-ancestor A B`; false when either is not a commit.
    pub fn is_ancestor(&self, a: &str, b: &str) -> bool {
        let repo = self.repo();
        let (Ok(a), Ok(b)) = (self.commit_id(&repo, a), self.commit_id(&repo, b)) else { return false };
        let mut dag = topo::RepoDag::new(&repo);
        let (Ok(Some(a)), Ok(Some(b))) = (dag.number(a), dag.number(b)) else { return false };
        topo::is_ancestor(&mut dag, a, b).unwrap_or(false)
    }
}

fn short(repo: &gix::Repository, id: ObjectId) -> String {
    id.attach(repo).shorten().map(|p| p.to_string()).unwrap_or_else(|_| id.to_hex_with_len(7).to_string())
}

/// The operation in progress (merge, rebase…), if any.
fn operation(repo: &gix::Repository) -> Option<&'static str> {
    use gix::state::InProgress as P;
    Some(match repo.state()? {
        P::Merge => "MERGING",
        P::Rebase | P::RebaseInteractive | P::ApplyMailboxRebase => "REBASING",
        P::ApplyMailbox => "AM",
        P::CherryPick | P::CherryPickSequence => "CHERRY-PICKING",
        P::Revert | P::RevertSequence => "REVERTING",
        P::Bisect => "BISECTING",
    })
}

/// The remote-tracking branch `branch` follows, short name and tip, if it exists.
fn tracking(repo: &gix::Repository, branch: &gix::refs::FullNameRef) -> Option<(String, ObjectId)> {
    let name = repo.branch_remote_tracking_ref_name(branch, gix::remote::Direction::Fetch)?.ok()?;
    let mut r = repo.try_find_reference(name.as_ref()).ok()??;
    let id = r.peel_to_id().ok()?.detach();
    Some((name.shorten().to_str_lossy().into_owned(), id))
}

/// `branch.<name>.merge` is set but its tracking branch is gone: its short name.
fn configured_upstream(repo: &gix::Repository, branch: &str) -> Option<String> {
    let config = repo.config_snapshot();
    let remote = config.string(format!("branch.{branch}.remote").as_str())?;
    let merge = config.string(format!("branch.{branch}.merge").as_str())?;
    let merge = merge.to_str_lossy();
    Some(format!("{}/{}", remote.to_str_lossy(), merge.strip_prefix("refs/heads/").unwrap_or(&merge)))
}

/// Commits in `upstream` not in `local`, and in `local` not in `upstream`.
fn ahead_behind(repo: &gix::Repository, upstream: ObjectId, local: ObjectId) -> (usize, usize) {
    if upstream == local {
        return (0, 0);
    }
    let count = |tip: ObjectId, hide: ObjectId| {
        repo.rev_walk([tip]).with_hidden([hide]).all().map(|w| w.filter(|i| i.is_ok()).count()).unwrap_or(0)
    };
    (count(upstream, local), count(local, upstream))
}

/// `[ahead 1, behind 2]`, empty when in sync.
fn track_text((behind, ahead): (usize, usize)) -> String {
    match (ahead, behind) {
        (0, 0) => String::new(),
        (a, 0) => format!("[ahead {a}]"),
        (0, b) => format!("[behind {b}]"),
        (a, b) => format!("[ahead {a}, behind {b}]"),
    }
}

/// When a ref's object was made and its subject: an annotated tag's own,
/// else its commit's.
fn ref_details(repo: &gix::Repository, r: &mut gix::Reference<'_>) -> (i64, String) {
    let Ok(id) = r.target().try_id().map(|id| id.to_owned()).ok_or(()) else { return (0, String::new()) };
    let Ok(obj) = repo.find_object(id) else { return (0, String::new()) };
    match obj.kind {
        gix::objs::Kind::Tag => {
            let tag = obj.into_tag();
            match tag.decode() {
                Ok(t) => {
                    let time = t.tagger().ok().flatten().and_then(|s| s.time().ok()).map_or(0, |t| t.seconds);
                    (time, log::subject(t.message))
                }
                Err(_) => (0, String::new()),
            }
        }
        gix::objs::Kind::Commit => {
            let commit = obj.into_commit();
            match commit.decode() {
                Ok(c) => {
                    let time = c.committer().ok().and_then(|s| s.time().ok()).map_or(0, |t| t.seconds);
                    (time, log::subject(c.message))
                }
                Err(_) => (0, String::new()),
            }
        }
        _ => (0, String::new()),
    }
}

/// `YYYY-MM-DD HH:MM` in the timezone the date was recorded in.
pub fn format_date(seconds: i64, offset: i32) -> String {
    let t = seconds + i64::from(offset);
    let (days, secs) = (t.div_euclid(86_400), t.rem_euclid(86_400));
    // civil from days, Howard Hinnant's algorithm
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", secs / 3600, secs % 3600 / 60)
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
    /// Set once, when the producer has finished.
    pub done: Option<Result<()>>,
}

/// Items produced in a background thread. Dropping the stream stops it.
pub struct Stream<T> {
    rx: Receiver<Chunk<T>>,
    stop: Arc<AtomicBool>,
}

/// Feeds a stream: each item, true to go on.
pub type Emit<'a, T> = dyn FnMut(T) -> bool + 'a;

impl<T: Send + 'static> Stream<T> {
    /// Run `produce` on a thread; it hands items to `emit`, which returns
    /// false once nobody wants more. Work that emits nothing for long checks
    /// the flag it gets, set once the stream is dropped.
    fn spawn(produce: impl FnOnce(&AtomicBool, &mut Emit<T>) -> Result<()> + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut batch = Vec::new();
            let mut sent = Instant::now();
            let mut alive = true;
            let result = produce(&stopped, &mut |item| {
                if stopped.load(Ordering::Relaxed) {
                    return false;
                }
                batch.push(item);
                if batch.len() >= BATCH_ITEMS || sent.elapsed() >= BATCH_EVERY {
                    if tx.send(Chunk::Items(std::mem::take(&mut batch))).is_err() {
                        alive = false;
                        return false; // nobody listens any more: the stream was dropped
                    }
                    sent = Instant::now();
                }
                true
            });
            if !alive || stopped.load(Ordering::Relaxed) {
                return;
            }
            if !batch.is_empty() && tx.send(Chunk::Items(batch)).is_err() {
                return;
            }
            let _ = tx.send(Chunk::Done(result));
        });
        Stream { rx, stop }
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
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_written_in_their_own_timezone() {
        assert_eq!(format_date(0, 0), "1970-01-01 00:00");
        assert_eq!(format_date(1_700_000_000, 0), "2023-11-14 22:13");
        assert_eq!(format_date(1_700_000_000, 3600), "2023-11-14 23:13");
        assert_eq!(format_date(951_782_400, -60), "2000-02-28 23:59", "leap year, west of UTC");
    }

    #[test]
    fn tracking_text_is_written_like_git() {
        assert_eq!(track_text((0, 0)), "");
        assert_eq!(track_text((0, 2)), "[ahead 2]");
        assert_eq!(track_text((3, 0)), "[behind 3]");
        assert_eq!(track_text((3, 2)), "[ahead 2, behind 3]");
    }
}
