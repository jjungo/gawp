//! The working tree: its status, and diffs of what it holds.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::Path;

use gix::ObjectId;
use gix::bstr::{BString, ByteSlice};
use gix::objs::tree::EntryMode;

use super::diff::{self, Version, err};
use super::{Area, Change, DiffOptions, FileChange, Result};

/// `git status --untracked-files=all`, without renames between the index
/// and the working tree. Staged changes come before unstaged ones of the
/// same path; conflicts replace both. Untracked files come last.
pub fn status(repo: &gix::Repository) -> Result<Vec<Change>> {
    use gix::status::plumbing::index_as_worktree::{Change as WtChange, EntryStatus};
    use gix::status::{Item, index_worktree::Item as Wt};

    let iter = repo
        .status(gix::progress::Discard)
        .map_err(err)?
        .untracked_files(gix::status::UntrackedFiles::Files)
        .index_worktree_rewrites(None)
        .into_iter(None)
        .map_err(err)?;
    let mut staged: BTreeMap<String, char> = BTreeMap::new();
    let mut unstaged: BTreeMap<String, char> = BTreeMap::new();
    let mut conflicts: BTreeSet<String> = BTreeSet::new();
    let mut untracked: BTreeSet<String> = BTreeSet::new();
    for item in iter {
        let item = item.map_err(err)?;
        match item {
            Item::TreeIndex(c) => {
                use gix::diff::index::ChangeRef as C;
                let (path, code) = match c {
                    C::Addition { location, .. } => (location.to_str_lossy().into_owned(), 'A'),
                    C::Deletion { location, .. } => (location.to_str_lossy().into_owned(), 'D'),
                    C::Modification { location, previous_entry_mode, entry_mode, .. } => {
                        let code =
                            match (previous_entry_mode.to_tree_entry_mode(), entry_mode.to_tree_entry_mode())
                            {
                                (Some(old), Some(new)) => diff::modified(old, new),
                                (None, None) => 'M',
                                _ => 'T',
                            };
                        (location.to_str_lossy().into_owned(), code)
                    }
                    C::Rewrite { location, copy, .. } => {
                        (location.to_str_lossy().into_owned(), if copy { 'C' } else { 'R' })
                    }
                };
                staged.insert(path, code);
            }
            Item::IndexWorktree(Wt::Modification { rela_path, status, .. }) => {
                let path = rela_path.to_str_lossy().into_owned();
                match status {
                    EntryStatus::Conflict { .. } => {
                        conflicts.insert(path);
                    }
                    EntryStatus::Change(WtChange::Removed) => {
                        unstaged.insert(path, 'D');
                    }
                    EntryStatus::Change(WtChange::Type { .. }) => {
                        unstaged.insert(path, 'T');
                    }
                    EntryStatus::Change(_) => {
                        unstaged.insert(path, 'M');
                    }
                    EntryStatus::IntentToAdd => {
                        unstaged.insert(path, 'A');
                    }
                    EntryStatus::NeedsUpdate(_) => {}
                }
            }
            Item::IndexWorktree(Wt::DirectoryContents { entry, .. }) => {
                if entry.status == gix::dir::entry::Status::Untracked {
                    untracked.insert(entry.rela_path.to_str_lossy().into_owned());
                }
            }
            Item::IndexWorktree(Wt::Rewrite { .. }) => {}
        }
    }
    let mut out = Vec::new();
    let paths: BTreeSet<&String> = staged.keys().chain(unstaged.keys()).chain(conflicts.iter()).collect();
    for path in paths {
        if conflicts.contains(path) {
            out.push(Change { path: path.clone(), area: Area::Conflict, code: 'U' });
            continue;
        }
        if let Some(&code) = staged.get(path) {
            out.push(Change { path: path.clone(), area: Area::Staged, code });
        }
        if let Some(&code) = unstaged.get(path) {
            out.push(Change { path: path.clone(), area: Area::Unstaged, code });
        }
    }
    out.extend(untracked.into_iter().map(|path| Change { path, area: Area::Untracked, code: '?' }));
    Ok(out)
}

/// A file of the working tree as git would store it (line endings
/// normalised by attributes and `core.autocrlf`; filter drivers are off,
/// see `Git::open`), with its mode. `None` when there is no such file.
pub fn worktree_file(repo: &gix::Repository, path: &str) -> Result<Option<(Vec<u8>, EntryMode)>> {
    Worktree::new(repo).file(path)
}

/// Reads the working tree as git would store it. What converting a file
/// takes from the config, the attributes and the index is read for the
/// first one and kept for the next: one reader serves many files. It is
/// read from `repo`, so filter drivers stay off.
struct Worktree<'r> {
    repo: &'r gix::Repository,
    filter: Option<(gix::filter::Pipeline<'r>, gix::worktree::IndexPersistedOrInMemory)>,
}

impl<'r> Worktree<'r> {
    fn new(repo: &'r gix::Repository) -> Self {
        Worktree { repo, filter: None }
    }

    /// See `worktree_file`.
    fn file(&mut self, path: &str) -> Result<Option<(Vec<u8>, EntryMode)>> {
        use gix::filter::plumbing::pipeline::convert::ToGitOutcome;
        use std::io::Read as _;

        let Some(root) = self.repo.workdir() else { return Ok(None) };
        let full = root.join(path);
        let Ok(meta) = std::fs::symlink_metadata(&full) else { return Ok(None) };
        if meta.is_symlink() {
            let target = std::fs::read_link(&full).map_err(err)?;
            let bytes = gix::path::into_bstr(target).map_err(err)?.into_owned().into();
            return Ok(Some((bytes, EntryMode::from(gix::objs::tree::EntryKind::Link))));
        }
        if meta.is_dir() {
            return Ok(None);
        }
        let mode = if is_executable(&meta) {
            gix::objs::tree::EntryKind::BlobExecutable
        } else {
            gix::objs::tree::EntryKind::Blob
        };
        let file = std::fs::File::open(&full).map_err(err)?;
        let (pipeline, index) = match &mut self.filter {
            Some(filter) => filter,
            none => none.insert(self.repo.filter_pipeline(None).map_err(err)?),
        };
        let mut data = Vec::new();
        match pipeline.convert_to_git(file, Path::new(path), index).map_err(err)? {
            ToGitOutcome::Unchanged(mut r) => {
                r.read_to_end(&mut data).map_err(err)?;
            }
            ToGitOutcome::Process(mut r) => {
                r.read_to_end(&mut data).map_err(err)?;
            }
            ToGitOutcome::Buffer(b) => data.extend_from_slice(b),
        }
        Ok(Some((data, EntryMode::from(mode))))
    }

    /// What the working tree holds at `path` as git would store it: a
    /// file's blob, or for a submodule's checkout its HEAD commit.
    fn entry(&mut self, path: &str) -> Result<Loaded> {
        let repo = self.repo;
        if let Some(id) = submodule_head(repo, path) {
            let mode = EntryMode::from(gix::objs::tree::EntryKind::Commit);
            return Ok(Some((id, mode, diff::entry_data(repo, id, mode)?)));
        }
        Ok(self.file(path)?.map(|(data, mode)| (blob_id(repo, &data), mode, data)))
    }
}

fn submodule_head(repo: &gix::Repository, path: &str) -> Option<ObjectId> {
    let dir = repo.workdir()?.join(path);
    if !dir.join(".git").exists() {
        return None;
    }
    gix::open(&dir).ok()?.head_id().ok().map(|id| id.detach())
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &std::fs::Metadata) -> bool {
    false
}

/// The id git would give `data` as a blob.
pub fn blob_id(repo: &gix::Repository, data: &[u8]) -> ObjectId {
    gix::objs::compute_hash(repo.object_hash(), gix::objs::Kind::Blob, data)
        .unwrap_or_else(|_| repo.object_hash().null())
}

/// An entry of the index (stage 0, or "ours" for a conflict).
fn index_entry(repo: &gix::Repository, path: &str) -> Result<Option<(ObjectId, EntryMode)>> {
    let index = repo.index_or_empty().map_err(err)?;
    let found = index.entries().iter().filter(|e| e.path(&index) == path.as_bytes().as_bstr()).min_by_key(
        |e| match e.stage_raw() {
            0 => 0,
            2 => 1,
            s => 2 + s,
        },
    );
    Ok(found.and_then(|e| e.mode.to_tree_entry_mode().map(|m| (e.id, m))))
}

pub fn tree_entry(
    repo: &gix::Repository,
    tree: ObjectId,
    path: &str,
) -> Result<Option<(ObjectId, EntryMode)>> {
    let tree = repo.find_tree(tree).map_err(err)?;
    Ok(tree.lookup_entry(path.split('/')).map_err(err)?.map(|e| (e.object_id(), e.mode())))
}

/// The entries of the trees under one root, each tree read once: looking
/// up many paths costs a pass over each directory they are in, where
/// `tree_entry` makes one per path.
struct Trees<'r> {
    repo: &'r gix::Repository,
    root: ObjectId,
    dirs: HashMap<ObjectId, HashMap<BString, (ObjectId, EntryMode)>>,
}

impl<'r> Trees<'r> {
    fn new(repo: &'r gix::Repository, root: ObjectId) -> Self {
        Trees { repo, root, dirs: HashMap::new() }
    }

    /// As `tree_entry`.
    fn entry(&mut self, path: &str) -> Result<Option<(ObjectId, EntryMode)>> {
        let mut dir = self.root;
        let mut names = path.split('/').peekable();
        while let Some(name) = names.next() {
            let Some(&(id, mode)) = self.dir(dir)?.get(name.as_bytes().as_bstr()) else { return Ok(None) };
            if names.peek().is_none() {
                return Ok(Some((id, mode)));
            }
            if !mode.is_tree() {
                return Ok(None);
            }
            dir = id;
        }
        Ok(None)
    }

    fn dir(&mut self, id: ObjectId) -> Result<&HashMap<BString, (ObjectId, EntryMode)>> {
        if !self.dirs.contains_key(&id) {
            let tree = self.repo.find_tree(id).map_err(err)?;
            let mut entries = HashMap::new();
            for e in tree.iter().filter_map(|e| e.ok()) {
                entries.entry(e.filename().to_owned()).or_insert((e.object_id(), e.mode()));
            }
            self.dirs.insert(id, entries);
        }
        Ok(&self.dirs[&id])
    }
}

/// Where a side of a diff comes from.
pub enum Source {
    Tree(Option<ObjectId>),
    Index,
    Worktree,
}

/// One side of a diff, loaded: id, mode and bytes.
type Loaded = Option<(ObjectId, EntryMode, Vec<u8>)>;

fn load(repo: &gix::Repository, src: &Source, path: &str) -> Result<Loaded> {
    let entry = match src {
        Source::Tree(Some(t)) => tree_entry(repo, *t, path)?,
        Source::Tree(None) => None,
        Source::Index => index_entry(repo, path)?,
        Source::Worktree => return Worktree::new(repo).entry(path),
    };
    match entry {
        Some((id, mode)) if !mode.is_tree() => Ok(Some((id, mode, diff::entry_data(repo, id, mode)?))),
        _ => Ok(None),
    }
}

/// The diff of one file from `a` (at `old`) to `b` (at `new`).
pub fn diff_file(
    repo: &gix::Repository,
    a: &Source,
    old: &str,
    b: &Source,
    new: &str,
    opts: DiffOptions,
    abbrev: usize,
) -> Result<String> {
    let (x, y) = (load(repo, a, old)?, load(repo, b, new)?);
    let mut out = String::new();
    diff::write_file(&mut out, version(&x, old).as_ref(), version(&y, new).as_ref(), opts, abbrev);
    Ok(out)
}

fn version<'a>(l: &'a Loaded, path: &'a str) -> Option<Version<'a>> {
    l.as_ref().map(|(id, mode, data)| Version { path, mode: diff::mode_number(*mode), id: *id, data })
}

/// Files differing between tree `tree` and the working tree (`git diff
/// <rev>`): tracked files, as changed in the index or the working tree.
/// Renames are paired when the content didn't change.
pub fn compare_worktree(repo: &gix::Repository, tree: ObjectId) -> Result<Vec<FileChange>> {
    let iter = repo
        .status(gix::progress::Discard)
        .map_err(err)?
        .head_tree(tree)
        .untracked_files(gix::status::UntrackedFiles::None)
        .index_worktree_rewrites(None)
        .tree_index_track_renames(gix::status::tree_index::TrackRenames::Disabled)
        .into_iter(None)
        .map_err(err)?;
    let mut candidates: BTreeSet<BString> = BTreeSet::new();
    for item in iter {
        match item.map_err(err)? {
            gix::status::Item::TreeIndex(c) => {
                candidates.insert(c.location().to_owned());
            }
            gix::status::Item::IndexWorktree(i) => {
                if i.summary().is_some() {
                    candidates.insert(i.rela_path().to_owned());
                }
            }
        }
    }
    let mut added = Vec::new();
    let mut deleted = Vec::new();
    let mut out = Vec::new();
    let mut trees = Trees::new(repo, tree);
    let mut worktree = Worktree::new(repo);
    for path in candidates {
        let path = path.to_str_lossy().into_owned();
        let old = trees.entry(&path)?;
        let new = worktree.entry(&path)?.map(|(id, mode, _)| (id, mode));
        match (old, new) {
            (None, None) => {}
            (None, Some(n)) => added.push((path, n.0)),
            (Some(o), None) => deleted.push((path, o.0)),
            (Some(o), Some(n)) if o == n => {}
            (Some(o), Some(n)) => {
                out.push(FileChange { status: diff::modified(o.1, n.1), path, old: None });
            }
        }
    }
    // a new file takes the first deleted one left with the same content
    let mut same: HashMap<ObjectId, VecDeque<usize>> = HashMap::new();
    for (i, (_, id)) in deleted.iter().enumerate() {
        same.entry(*id).or_default().push_back(i);
    }
    let mut deleted: Vec<Option<String>> = deleted.into_iter().map(|(path, _)| Some(path)).collect();
    for (path, id) in added {
        let old = same.get_mut(&id).and_then(|at| at.pop_front()).and_then(|i| deleted[i].take());
        let status = if old.is_some() { 'R' } else { 'A' };
        out.push(FileChange { status, path, old });
    }
    out.extend(deleted.into_iter().flatten().map(|path| FileChange { status: 'D', path, old: None }));
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}
