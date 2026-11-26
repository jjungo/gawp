//! Logs: what `git log` arguments select, the walk that lists those commits
//! with their graph, and a file's history across renames.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use gix::ObjectId;
use gix::bstr::{BStr, ByteSlice};
use gix::objs::tree::EntryMode;
use gix::revision::walk::Sorting;
use regex::bytes::{Regex, RegexBuilder};

use super::diff::{self, Differ, err};
use super::graph::Graph;
use super::topo::{RepoDag, Topo};
use super::{Commit, Error, FileChange, FileCommit, GraphLine, Result, find_object};

/// The `git log` arguments gawp understands, from filters, commands and
/// content searches. Anything else is refused rather than ignored.
#[derive(Default)]
pub struct LogSpec {
    tips: Vec<ObjectId>,
    hidden: Vec<ObjectId>,
    first_parent: bool,
    /// `Some(false)`: `--no-merges`; `Some(true)`: `--merges`.
    merges: Option<bool>,
    authors: Vec<Regex>,
    committers: Vec<Regex>,
    greps: Vec<Regex>,
    all_match: bool,
    invert_grep: bool,
    since: Option<i64>,
    until: Option<i64>,
    max_count: Option<usize>,
    skip: usize,
    /// `-G`: added or removed lines must match.
    pickaxe: Option<Regex>,
    /// Commits must change one of these paths (a file, or a directory with all below it).
    paths: Vec<String>,
}

/// Options that take a value, as `--opt=value` or `--opt value`.
const WITH_VALUE: &[&str] = &[
    "--author",
    "--committer",
    "--grep",
    "--since",
    "--after",
    "--until",
    "--before",
    "--max-count",
    "--skip",
    "-G",
    "-n",
    "--branches",
    "--tags",
    "--remotes",
    "--glob",
];

impl LogSpec {
    /// Parse `git log` arguments: options, then revisions (`A`, `^A`, `A..B`,
    /// `A...B`; after `--end-of-options` anything is a revision), then
    /// paths after `--`. Without revisions, HEAD.
    pub fn parse(repo: &gix::Repository, args: &[String]) -> Result<LogSpec> {
        let mut spec = LogSpec::default();
        let mut ignore_case = false;
        let mut fixed = false;
        let (mut authors, mut committers, mut greps, mut pickaxe) = (vec![], vec![], vec![], None);
        let mut revs: Vec<String> = Vec::new();
        let mut options = true;
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            if arg == "--" {
                spec.paths.extend(it.by_ref().map(|p| p.trim_end_matches('/').to_string()));
                break;
            }
            if !options || !arg.starts_with('-') || arg == "-" {
                revs.push(arg.clone());
                continue;
            }
            if arg == "--end-of-options" {
                options = false;
                continue;
            }
            // split `--opt=value`, `-Gvalue`, `-n5`; take the next argument as the value otherwise
            let (name, inline) = match arg.split_once('=') {
                Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
                _ if !arg.starts_with("--") && arg.len() > 2 && matches!(&arg[..2], "-G" | "-n") => {
                    (arg[..2].to_string(), Some(arg[2..].to_string()))
                }
                _ => (arg.clone(), None),
            };
            let optional = matches!(name.as_str(), "--branches" | "--tags" | "--remotes");
            let value = if WITH_VALUE.contains(&name.as_str()) && !optional {
                match inline {
                    Some(v) => Some(v),
                    None => Some(it.next().ok_or_else(|| Error(format!("{name} needs a value")))?.clone()),
                }
            } else {
                inline
            };
            let v = || value.clone().unwrap_or_default();
            match name.as_str() {
                "--all" => {
                    spec.tips.extend(head_id(repo));
                    spec.tips.extend(refs_matching(repo, "refs/", None)?);
                }
                "--branches" => spec.tips.extend(refs_matching(repo, "refs/heads/", value.as_deref())?),
                "--tags" => spec.tips.extend(refs_matching(repo, "refs/tags/", value.as_deref())?),
                "--remotes" => spec.tips.extend(refs_matching(repo, "refs/remotes/", value.as_deref())?),
                "--glob" => {
                    let pattern = v();
                    let pattern = pattern.strip_prefix("refs/").unwrap_or(&pattern).to_string();
                    spec.tips.extend(refs_matching(repo, "refs/", Some(&pattern))?);
                }
                "--first-parent" => spec.first_parent = true,
                "--no-merges" => spec.merges = Some(false),
                "--merges" => spec.merges = Some(true),
                "--author" => authors.push(v()),
                "--committer" => committers.push(v()),
                "--grep" => greps.push(v()),
                "-i" | "--regexp-ignore-case" => ignore_case = true,
                "-F" | "--fixed-strings" => fixed = true,
                "-E" | "--extended-regexp" => {}
                "--all-match" => spec.all_match = true,
                "--invert-grep" => spec.invert_grep = true,
                "--since" | "--after" => spec.since = Some(date(&v())?),
                "--until" | "--before" => spec.until = Some(date(&v())?),
                "-n" | "--max-count" => spec.max_count = Some(number(&v())?),
                "--skip" => spec.skip = number(&v())?,
                "-G" => pickaxe = Some(v()),
                // ordering: a graph always lists children before their parents
                "--topo-order" | "--date-order" | "--author-date-order" | "--graph" | "--decorate" => {}
                n if n.len() > 1 && n[1..].bytes().all(|b| b.is_ascii_digit()) => {
                    spec.max_count = Some(number(&n[1..])?)
                }
                _ => return Err(Error(format!("unsupported log option `{arg}`"))),
            }
        }
        let build = |p: &str| -> Result<Regex> {
            let p = if fixed { regex::escape(p) } else { p.to_string() };
            RegexBuilder::new(&p)
                .multi_line(true)
                .case_insensitive(ignore_case)
                .build()
                .map_err(|e| Error(format!("invalid regex `{p}`: {e}")))
        };
        spec.authors = authors.iter().map(|p| build(p)).collect::<Result<_>>()?;
        spec.committers = committers.iter().map(|p| build(p)).collect::<Result<_>>()?;
        spec.greps = greps.iter().map(|p| build(p)).collect::<Result<_>>()?;
        spec.pickaxe = pickaxe.map(|p| diff::pickaxe_regex(&p, ignore_case)).transpose()?;

        for r in &revs {
            if let Some(r) = r.strip_prefix('^') {
                spec.hidden.push(commit_of(repo, r)?);
            } else if let Some((a, b)) = r.split_once("...") {
                let (a, b) = (commit_or_head(repo, a)?, commit_or_head(repo, b)?);
                spec.tips.extend([a, b]);
                if let Ok(Some(base)) = repo.merge_base(a, b) {
                    spec.hidden.push(base.detach());
                }
            } else if let Some((a, b)) = r.split_once("..") {
                spec.hidden.push(commit_or_head(repo, a)?);
                spec.tips.push(commit_or_head(repo, b)?);
            } else {
                spec.tips.push(commit_of(repo, r)?);
            }
        }
        if spec.tips.is_empty()
            && !args.iter().any(|a| {
                matches!(
                    a.split('=').next(),
                    Some("--all" | "--branches" | "--tags" | "--remotes" | "--glob")
                )
            })
        {
            spec.tips.extend(head_id(repo));
        }
        spec.tips.sort();
        spec.tips.dedup();
        Ok(spec)
    }

    /// Whether some commits are left out: the graph can't draw their lanes then.
    fn filters(&self) -> bool {
        self.merges.is_some()
            || !self.authors.is_empty()
            || !self.committers.is_empty()
            || !self.greps.is_empty()
            || self.since.is_some()
            || self.until.is_some()
            || self.pickaxe.is_some()
            || !self.paths.is_empty()
    }

    /// The filters that only need the commit itself.
    fn keeps(&self, c: &gix::objs::CommitRef<'_>, time: i64) -> bool {
        let parents = c.parents.len();
        if self.merges.is_some_and(|m| m != (parents > 1)) {
            return false;
        }
        if self.since.is_some_and(|s| time < s) || self.until.is_some_and(|u| time > u) {
            return false;
        }
        let ident = |s: &gix::actor::SignatureRef<'_>| -> Vec<u8> {
            let mut v = s.name.to_vec();
            v.extend_from_slice(b" <");
            v.extend_from_slice(s.email);
            v.push(b'>');
            v
        };
        if !self.authors.is_empty() {
            let Ok(a) = c.author() else { return false };
            let who = ident(&a);
            if !self.authors.iter().any(|r| r.is_match(&who)) {
                return false;
            }
        }
        if !self.committers.is_empty() {
            let Ok(a) = c.committer() else { return false };
            let who = ident(&a);
            if !self.committers.iter().any(|r| r.is_match(&who)) {
                return false;
            }
        }
        if !self.greps.is_empty() {
            let m = c.message;
            let hit = if self.all_match {
                self.greps.iter().all(|r| r.is_match(m))
            } else {
                self.greps.iter().any(|r| r.is_match(m))
            };
            if hit == self.invert_grep {
                return false;
            }
        }
        true
    }

    /// The filters that look at what the commit changed, run in parallel.
    fn costly(&self) -> bool {
        self.pickaxe.is_some() || !self.paths.is_empty()
    }
}

fn number(s: &str) -> Result<usize> {
    s.parse().map_err(|_| Error(format!("not a number: `{s}`")))
}

fn date(s: &str) -> Result<i64> {
    gix::date::parse(s, Some(gix::date::ZonedDateTime::now()))
        .map(|t| t.seconds)
        .map_err(|_| Error(format!("cannot read date `{s}`")))
}

fn head_id(repo: &gix::Repository) -> Option<ObjectId> {
    repo.head_id().ok().map(|id| id.detach())
}

fn commit_of(repo: &gix::Repository, rev: &str) -> Result<ObjectId> {
    let id = find_object(repo, rev)?;
    let commit = repo
        .find_object(id)
        .map_err(err)?
        .peel_to_commit()
        .map_err(|_| Error(format!("not a commit: {rev}")))?;
    Ok(commit.id)
}

/// `commit_of`, HEAD for an empty side of a range (`A..`).
fn commit_or_head(repo: &gix::Repository, rev: &str) -> Result<ObjectId> {
    commit_of(repo, if rev.is_empty() { "HEAD" } else { rev })
}

/// Commits that refs under `prefix` point to, those matching the glob only
/// when given (a glob without wildcard means everything below it).
fn refs_matching(repo: &gix::Repository, prefix: &str, glob: Option<&str>) -> Result<Vec<ObjectId>> {
    let glob = glob.map(|g| {
        let g = g.strip_prefix(prefix).unwrap_or(g);
        if g.contains(['*', '?', '[']) { g.to_string() } else { format!("{}/*", g.trim_end_matches('/')) }
    });
    let mut out = Vec::new();
    let refs = repo.references().map_err(err)?;
    for r in refs.prefixed(prefix).map_err(err)? {
        let Ok(mut r) = r else { continue };
        let name = r.name().as_bstr().to_str_lossy().into_owned();
        if let Some(g) = &glob
            && !wildmatch(g.as_bytes(), &name.as_bytes()[prefix.len()..])
        {
            continue;
        }
        // refs to trees or blobs (the kernel's v2.6.11-tree) have no history
        if let Ok(id) = r.peel_to_id()
            && let Ok(obj) = id.object()
            && let Ok(c) = obj.peel_to_commit()
        {
            out.push(c.id);
        }
    }
    Ok(out)
}

/// Shell-style match where `*` and `?` stop at `/` like git's ref globs.
fn wildmatch(pat: &[u8], s: &[u8]) -> bool {
    match (pat.first(), s.first()) {
        (None, None) => true,
        (Some(b'*'), _) => {
            wildmatch(&pat[1..], s) || (s.first().is_some_and(|&c| c != b'/') && wildmatch(pat, &s[1..]))
        }
        (Some(b'?'), Some(&c)) if c != b'/' => wildmatch(&pat[1..], &s[1..]),
        (Some(p), Some(c)) if p == c => wildmatch(&pat[1..], &s[1..]),
        _ => false,
    }
}

/// Ref names to show beside commits, as `git log` decorates them:
/// `HEAD -> main, origin/main, tag: v1`.
pub fn decorations(repo: &gix::Repository) -> HashMap<ObjectId, String> {
    let mut map: HashMap<ObjectId, Vec<String>> = HashMap::new();
    let head = repo.head().ok();
    let head_ref = head.as_ref().and_then(|h| h.referent_name().map(|n| n.as_bstr().to_owned()));
    if let Some(id) = head_id(repo) {
        let label = match &head_ref {
            Some(name) => format!("HEAD -> {}", short_name(name.as_ref())),
            None => "HEAD".into(),
        };
        map.entry(id).or_default().push(label);
    }
    if let Ok(refs) = repo.references()
        && let Ok(all) = refs.all()
    {
        for r in all.flatten() {
            let full = r.name().as_bstr().to_owned();
            if head_ref.as_ref() == Some(&full) || full == "HEAD" {
                continue;
            }
            let mut r = r;
            let Ok(id) = r.peel_to_id() else { continue };
            let label = match full.strip_prefix(b"refs/tags/") {
                Some(t) => format!("tag: {}", t.to_str_lossy()),
                None => short_name(full.as_ref()),
            };
            let target = match id.object().ok().and_then(|o| o.peel_to_commit().ok()) {
                Some(c) => c.id,
                None => continue,
            };
            map.entry(target).or_default().push(label);
        }
    }
    map.into_iter().map(|(k, v)| (k, v.join(", "))).collect()
}

/// `refs/heads/main` → `main`, `refs/remotes/origin/main` → `origin/main`.
fn short_name(full: &BStr) -> String {
    let s = full.to_str_lossy();
    for p in ["refs/heads/", "refs/remotes/"] {
        if let Some(rest) = s.strip_prefix(p) {
            return rest.to_string();
        }
    }
    s.into_owned()
}

/// Git's `%s`: the first paragraph of the message on one line.
pub fn subject(message: &BStr) -> String {
    let text = message.to_str_lossy();
    let mut out = String::new();
    for line in text.lines().skip_while(|l| l.trim().is_empty()) {
        if line.trim().is_empty() {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(line.trim());
    }
    out
}

pub fn commit_row(
    repo: &gix::Repository,
    id: ObjectId,
    graph: &str,
    deco: &HashMap<ObjectId, String>,
) -> Result<Commit> {
    let c = repo.find_commit(id).map_err(err)?;
    let c = c.decode().map_err(err)?;
    row(id, &c, graph, deco)
}

fn row(
    id: ObjectId,
    c: &gix::objs::CommitRef<'_>,
    graph: &str,
    deco: &HashMap<ObjectId, String>,
) -> Result<Commit> {
    let parents: Vec<String> = c.parents().map(|p| p.to_string()).collect();
    let author = c.author().map_err(err)?;
    let time = c.committer().map_err(err)?.time().map_err(err)?.seconds;
    Ok(Commit::new(
        &super::cap_graph(graph),
        &id.to_string(),
        &parents.join(" "),
        &author.name.to_str_lossy(),
        deco.get(&id).map_or("", String::as_str),
        &subject(c.message),
        time,
    ))
}

/// Entries at given paths in trees, remembered by subtree: commits next to
/// each other share most subtrees, so few trees are read twice.
struct Paths {
    /// Each path, split at `/` ("" or "." is the whole tree).
    paths: Vec<Vec<Vec<u8>>>,
    /// (tree, path, depth) → the entry the rest of the path leads to.
    memo: HashMap<(ObjectId, usize, usize), Option<(ObjectId, EntryMode)>>,
}

impl Paths {
    fn new(paths: &[String]) -> Self {
        let split = |p: &String| -> Vec<Vec<u8>> {
            if p.is_empty() || p == "." {
                vec![]
            } else {
                p.split('/').map(|c| c.as_bytes().to_vec()).collect()
            }
        };
        Paths { paths: paths.iter().map(split).collect(), memo: HashMap::new() }
    }

    fn entry(
        &mut self,
        repo: &gix::Repository,
        tree: ObjectId,
        pi: usize,
    ) -> Result<Option<(ObjectId, EntryMode)>> {
        let comps = &self.paths[pi];
        if comps.is_empty() {
            return Ok(Some((tree, EntryMode::from(gix::objs::tree::EntryKind::Tree))));
        }
        if self.memo.len() > 1 << 15 {
            self.memo.clear();
        }
        let mut visited = Vec::new();
        let mut cur = tree;
        let mut found = None;
        for (depth, comp) in comps.iter().enumerate() {
            if let Some(&r) = self.memo.get(&(cur, pi, depth)) {
                found = r;
                break;
            }
            visited.push((cur, depth));
            let t = repo.find_tree(cur).map_err(err)?;
            let entry = t.find_entry(comp.as_slice()).map(|e| (e.oid().to_owned(), e.mode()));
            match entry {
                Some(e) if depth + 1 == comps.len() => {
                    found = Some(e);
                    break;
                }
                Some((id, mode)) if mode.is_tree() => cur = id,
                _ => break,
            }
        }
        for (t, depth) in visited {
            self.memo.insert((t, pi, depth), found);
        }
        Ok(found)
    }

    fn entries(
        &mut self,
        repo: &gix::Repository,
        tree: ObjectId,
    ) -> Result<Vec<Option<(ObjectId, EntryMode)>>> {
        (0..self.paths.len()).map(|i| self.entry(repo, tree, i)).collect()
    }
}

/// The root tree of commit `id`, from the commit-graph when it has it.
fn commit_tree(
    repo: &gix::Repository,
    graph: Option<&gix::commitgraph::Graph>,
    id: ObjectId,
) -> Result<ObjectId> {
    if let Some(c) = graph.and_then(|g| g.commit_by_id(id)) {
        return Ok(c.root_tree_id().to_owned());
    }
    Ok(repo.find_commit(id).map_err(err)?.tree_id().map_err(err)?.detach())
}

/// A thread's share of a walk: its own handle on the repository.
struct Worker {
    repo: gix::Repository,
    differ: Differ,
    graph: Option<gix::commitgraph::Graph>,
    paths: Paths,
}

impl Worker {
    fn new(repo: &gix::ThreadSafeRepository, spec: &LogSpec) -> Result<Self> {
        let mut repo = super::local(repo);
        // one of many: small caches, or a dozen of them take a gigabyte
        repo.object_cache_size(8 * 1024 * 1024);
        repo.objects.set_pack_cache(|| {
            Box::new(gix::odb::pack::cache::lru::StaticLinkedList::<64>::new(16 * 1024 * 1024))
        });
        let differ = Differ::new(&repo)?;
        let graph = repo.commit_graph().ok();
        Ok(Worker { repo, differ, graph, paths: Paths::new(&spec.paths) })
    }

    /// The row of commit `id` (`parents` as walked) with `graph` before it, if
    /// it passes the filters of `spec`: the cheap ones first.
    fn row(
        &mut self,
        spec: &LogSpec,
        deco: &HashMap<ObjectId, String>,
        id: ObjectId,
        parents: &[ObjectId],
        graph: &str,
    ) -> Result<Option<Commit>> {
        let tree = if spec.costly() { Some(commit_tree(&self.repo, self.graph.as_ref(), id)?) } else { None };
        if let Some(tree) = tree
            && !spec.paths.is_empty()
        {
            let mine = self.paths.entries(&self.repo, tree)?;
            let changed = if parents.is_empty() {
                mine.iter().any(Option::is_some)
            } else {
                // a merge that keeps one parent's version is no change (git's default simplification)
                let mut all = true;
                for &p in parents {
                    let pt = commit_tree(&self.repo, self.graph.as_ref(), p)?;
                    if self.paths.entries(&self.repo, pt)? == mine {
                        all = false;
                        break;
                    }
                }
                all
            };
            if !changed {
                return Ok(None);
            }
        }
        let commit = self.repo.find_commit(id).map_err(err)?;
        let c = commit.decode().map_err(err)?;
        let time = c.committer().map_err(err)?.time().map_err(err)?.seconds;
        if !spec.keeps(&c, time) {
            return Ok(None);
        }
        if let (Some(re), Some(tree)) = (&spec.pickaxe, tree) {
            // like `git log -G`: merges aren't diffed (but with --first-parent, against it)
            if c.parents.len() > 1 && !spec.first_parent {
                return Ok(None);
            }
            let old = match parents.first() {
                Some(&p) => Some(commit_tree(&self.repo, self.graph.as_ref(), p)?),
                None => None,
            };
            let changes = self.differ.changes(&self.repo, old, Some(tree), true)?;
            let mut hit = false;
            for ch in &changes {
                if in_paths(&spec.paths, &ch.path) && diff::change_matches(&self.repo, ch, re)? {
                    hit = true;
                    break;
                }
            }
            if !hit {
                return Ok(None);
            }
        }
        Ok(Some(row(id, &c, graph, deco)?))
    }
}

fn in_paths(paths: &[String], path: &str) -> bool {
    paths.is_empty()
        || paths.iter().any(|p| {
            p.is_empty()
                || p == "."
                || path == p
                || path.strip_prefix(p.as_str()).is_some_and(|r| r.starts_with('/'))
        })
}

/// Commits as a walk yields them: id, parents (as walked), and what the
/// walking thread made of them.
type Batch<X> = Vec<(ObjectId, Vec<ObjectId>, X)>;

/// A walk over a repository: each commit with its parents (as walked).
type Commits<'r> = Box<dyn Iterator<Item = Result<(ObjectId, Vec<ObjectId>)>> + 'r>;

/// Run the walk `start` makes in a thread of its own, which also runs
/// `annotate` on each commit, handing `consume` batches that grow from a
/// few dozen commits, so the first come early. `consume` returns false to
/// stop; so does setting `stop`.
fn walk_batches<X: Send>(
    shared: &gix::ThreadSafeRepository,
    stop: &AtomicBool,
    start: impl for<'r> FnOnce(&'r gix::Repository) -> Result<Commits<'r>> + Send,
    mut annotate: impl FnMut(ObjectId, &[ObjectId]) -> X + Send,
    mut consume: impl FnMut(Batch<X>) -> Result<bool>,
) -> Result<()> {
    std::thread::scope(|s| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Batch<X>>>(4);
        s.spawn(move || {
            let repo = super::local(shared);
            let mut walk = match start(&repo) {
                Ok(w) => w,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let mut size = 32;
            while !stop.load(Ordering::Relaxed) {
                let mut batch = Vec::with_capacity(size);
                for commit in walk.by_ref().take(size) {
                    match commit {
                        Ok((id, parents)) => {
                            let x = annotate(id, &parents);
                            batch.push((id, parents, x));
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            return;
                        }
                    }
                }
                // nobody listens any more once the consumer has stopped
                if batch.is_empty() || tx.send(Ok(batch)).is_err() {
                    return;
                }
                size = (size * 2).min(4096);
            }
        });
        for batch in rx {
            if stop.load(Ordering::Relaxed) || !consume(batch?)? {
                break;
            }
        }
        Ok(())
    })
}

/// Run `job` on each item, split among `workers` in order-keeping chunks.
fn parallel<W: Send, I: Sync, O: Send>(
    workers: &mut [W],
    items: &[I],
    job: impl Fn(&mut W, &I) -> Result<O> + Sync,
) -> Result<Vec<O>> {
    let chunk = items.len().div_ceil(workers.len()).max(1);
    let job = &job;
    std::thread::scope(|s| {
        let handles: Vec<_> = workers
            .iter_mut()
            .zip(items.chunks(chunk))
            .map(|(w, part)| s.spawn(move || part.iter().map(|i| job(w, i)).collect::<Result<Vec<O>>>()))
            .collect();
        let mut out = Vec::with_capacity(items.len());
        for h in handles {
            out.extend(h.join().map_err(|_| Error("a log thread failed".into()))??);
        }
        Ok(out)
    })
}

/// A walk maker, typed so that the walk may borrow the repository it gets.
fn starter<F: for<'r> FnOnce(&'r gix::Repository) -> Result<Commits<'r>>>(f: F) -> F {
    f
}

fn topo_walk<'r>(
    repo: &'r gix::Repository,
    shared: &gix::ThreadSafeRepository,
    spec: &LogSpec,
    stop: &AtomicBool,
) -> Result<Commits<'r>> {
    let mut dag = RepoDag::new(repo);
    dag.prefetch(shared, &spec.tips, &spec.hidden, spec.first_parent, threads(), stop)?;
    let mut number = |ids: &[ObjectId]| -> Result<Vec<u32>> {
        let mut out = Vec::new();
        for &id in ids {
            out.extend(dag.number(id)?);
        }
        Ok(out)
    };
    let (tips, hidden) = (number(&spec.tips)?, number(&spec.hidden)?);
    let mut topo = Topo::new(&mut dag, &tips, &hidden, spec.first_parent)?;
    Ok(Box::new(std::iter::from_fn(move || match topo.next(&mut dag) {
        Ok(Some((n, parents))) => {
            let id = dag.id(n);
            Some(Ok((id, dag.ids(&parents).to_vec())))
        }
        Ok(None) => None,
        Err(e) => Some(Err(e)),
    })))
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).min(16)
}

/// How the walking thread prepared a commit's lines.
enum Lane {
    /// Left out by `--skip`.
    Skipped,
    /// A filtered log: a plain column, the lanes wouldn't join.
    Plain,
    /// Its lines in the graph: connectors above, its own prefix, connectors below.
    Drawn { before: Vec<Box<str>>, commit: String, after: Vec<Box<str>> },
}

/// List the commits `args` select, children before parents, with their graph.
/// `emit` gets each line; it returns false to stop, and so does setting `stop`.
///
/// The walk only yields ids (from the commit-graph when there is one) and
/// draws their lanes, in a thread of its own; reading, filtering and
/// formatting commits is spread over all cores.
pub fn walk(
    shared: &gix::ThreadSafeRepository,
    args: &[String],
    stop: &AtomicBool,
    emit: &mut dyn FnMut(GraphLine) -> bool,
) -> Result<()> {
    let repo = super::local(shared);
    let spec = match LogSpec::parse(&repo, args) {
        // no commits yet: `HEAD` names nothing, and there is nothing to list
        Err(_) if head_id(&repo).is_none() => return Ok(()),
        spec => spec?,
    };
    if spec.tips.is_empty() {
        return Ok(()); // no commits yet
    }
    // the workers open their handles while the decorations are read
    let (deco, workers) = std::thread::scope(|s| {
        let workers: Vec<_> = (0..threads()).map(|_| s.spawn(|| Worker::new(shared, &spec))).collect();
        let deco = decorations(&repo);
        let workers: Result<Vec<Worker>> =
            workers.into_iter().map(|w| w.join().map_err(|_| Error("a log thread failed".into()))?).collect();
        (deco, workers)
    });
    let mut workers = workers?;
    let filtered = spec.filters();
    // in the walking thread: every commit is shown unless filtered, so
    // --skip can be applied there, before drawing
    let mut graph = Graph::default();
    let mut to_skip = if filtered { 0 } else { spec.skip };
    let lanes = move |id: ObjectId, parents: &[ObjectId]| {
        if filtered {
            return Lane::Plain;
        }
        if to_skip > 0 {
            to_skip -= 1;
            return Lane::Skipped;
        }
        let d = graph.push(id, parents);
        let cap = |l: &String| -> Box<str> { super::cap_graph(l).into() };
        Lane::Drawn {
            before: d.before.iter().map(cap).collect(),
            commit: super::cap_graph(&d.commit).into_owned(),
            after: d.after.iter().map(cap).collect(),
        }
    };

    let start = starter(|repo| topo_walk(repo, shared, &spec, stop));
    let (spec, deco) = (&spec, &deco);
    let (mut skipped, mut shown) = (0, 0);
    walk_batches(shared, stop, start, lanes, |batch| {
        let rows = parallel(&mut workers, &batch, |w, (id, parents, lane)| match lane {
            _ if stop.load(Ordering::Relaxed) => Ok(None),
            Lane::Skipped => Ok(None),
            Lane::Plain => w.row(spec, deco, *id, parents, "* "),
            Lane::Drawn { commit, .. } => w.row(spec, deco, *id, parents, commit),
        })?;
        for ((_, _, lane), row) in batch.into_iter().zip(rows) {
            let Some(c) = row else { continue };
            let (before, after) = match lane {
                Lane::Drawn { before, after, .. } => (before, after),
                _ if skipped < spec.skip => {
                    skipped += 1;
                    continue;
                }
                _ => (vec![], vec![]),
            };
            let lines = before
                .into_iter()
                .map(GraphLine::Connector)
                .chain([GraphLine::Commit(c)])
                .chain(after.into_iter().map(GraphLine::Connector));
            for l in lines {
                if !emit(l) {
                    return Ok(false);
                }
            }
            shown += 1;
            if spec.max_count.is_some_and(|m| shown >= m) {
                return Ok(false);
            }
        }
        Ok(true)
    })
}

/// How one commit (not a merge) touched the followed file: its entry in the
/// commit and in the parent, with both trees.
struct Touch {
    mine: Option<(ObjectId, EntryMode)>,
    theirs: Option<(ObjectId, EntryMode)>,
    tree: ObjectId,
    parent_tree: Option<ObjectId>,
}

/// A thread's share of a file history: its own handle and path memo.
struct FileWorker {
    repo: gix::Repository,
    graph: Option<gix::commitgraph::Graph>,
    paths: Paths,
    path: String,
}

impl FileWorker {
    fn new(shared: &gix::ThreadSafeRepository) -> Self {
        let mut repo = super::local(shared);
        repo.object_cache_size(8 * 1024 * 1024);
        repo.objects.set_pack_cache(|| {
            Box::new(gix::odb::pack::cache::lru::StaticLinkedList::<64>::new(16 * 1024 * 1024))
        });
        let graph = repo.commit_graph().ok();
        FileWorker { repo, graph, paths: Paths::new(&[]), path: String::new() }
    }

    /// How commit `id` touched `path`; `None` when it didn't, or is a merge.
    fn touch(&mut self, path: &str, id: ObjectId, parents: &[ObjectId]) -> Result<Option<Touch>> {
        if parents.len() > 1 {
            return Ok(None); // like git log --follow: merges show no change
        }
        if self.path != path {
            self.path = path.to_string();
            self.paths = Paths::new(std::slice::from_ref(&self.path));
        }
        let tree = commit_tree(&self.repo, self.graph.as_ref(), id)?;
        let mine = self.paths.entry(&self.repo, tree, 0)?;
        let parent_tree = match parents.first() {
            Some(&p) => Some(commit_tree(&self.repo, self.graph.as_ref(), p)?),
            None => None,
        };
        let theirs = match parent_tree {
            Some(t) => self.paths.entry(&self.repo, t, 0)?,
            None => None,
        };
        Ok((mine != theirs).then_some(Touch { mine, theirs, tree, parent_tree }))
    }
}

/// History of `path` from HEAD, newest first, following renames: each
/// commit that changed it against its parent, with its name there. Like
/// `git log --follow`, every commit is looked at (no history simplification)
/// and merges aren't listed.
///
/// Commits are checked in parallel batches for the current name; a rename
/// found in a batch has the rest of it checked again under the old name.
pub fn file_log(
    shared: &gix::ThreadSafeRepository,
    path: &str,
    stop: &AtomicBool,
    emit: &mut dyn FnMut(FileCommit) -> bool,
) -> Result<()> {
    let repo = super::local(shared);
    let Some(head) = head_id(&repo) else { return Ok(()) };
    let deco = decorations(&repo);
    let mut differ = Differ::new(&repo)?;
    let mut path = path.trim_end_matches('/').to_string();
    let mut workers: Vec<FileWorker> = (0..threads()).map(|_| FileWorker::new(shared)).collect();
    let mut pending: std::collections::VecDeque<(ObjectId, Vec<ObjectId>)> = Default::default();
    let start = starter(move |repo| {
        let walk =
            repo.rev_walk([head]).sorting(Sorting::ByCommitTime(Default::default())).all().map_err(err)?;
        Ok(Box::new(walk.map(|info| {
            let info = info.map_err(err)?;
            Ok((info.id, info.parent_ids.iter().copied().collect()))
        })) as Commits<'_>)
    });
    let nothing = |_: ObjectId, _: &[ObjectId]| ();
    walk_batches(shared, stop, start, nothing, |batch| {
        pending.extend(batch.into_iter().map(|(id, parents, ())| (id, parents)));
        while !pending.is_empty() {
            let batch: Vec<_> = pending.drain(..).collect();
            let at = path.as_str();
            let touches = parallel(&mut workers, &batch, |w, (id, parents)| {
                if stop.load(Ordering::Relaxed) { Ok(None) } else { w.touch(at, *id, parents) }
            })?;
            for (i, (touch, (id, _))) in touches.into_iter().zip(&batch).enumerate() {
                let Some(t) = touch else { continue };
                let mut renamed = false;
                let file = match (t.theirs, t.mine) {
                    (Some(_), None) => FileChange { status: 'D', path: path.clone(), old: None },
                    (Some((_, a)), Some((_, b))) => FileChange {
                        status: if a.kind() == b.kind() { 'M' } else { 'T' },
                        path: path.clone(),
                        old: None,
                    },
                    (None, Some(_)) => {
                        // added here: renamed from another name?
                        let source = match t.parent_tree {
                            Some(pt) => differ
                                .changes(&repo, Some(pt), Some(t.tree), true)?
                                .into_iter()
                                .find(|c| c.status == 'R' && c.path == path)
                                .and_then(|c| c.old_path),
                            None => None,
                        };
                        match source {
                            Some(old) => {
                                let f =
                                    FileChange { status: 'R', path: path.clone(), old: Some(old.clone()) };
                                path = old;
                                renamed = true;
                                f
                            }
                            None => FileChange { status: 'A', path: path.clone(), old: None },
                        }
                    }
                    (None, None) => continue,
                };
                let commit = repo.find_commit(*id).map_err(err)?;
                let c = commit.decode().map_err(err)?;
                if !emit(FileCommit { commit: row(*id, &c, "", &deco)?, file }) {
                    return Ok(false);
                }
                if renamed {
                    // the rest was checked under the new name: again
                    pending.extend(batch[i + 1..].iter().cloned());
                    break;
                }
            }
        }
        Ok(true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects_join_the_first_paragraph() {
        assert_eq!(subject(b"title\n\nbody\n".as_bstr()), "title");
        assert_eq!(subject(b"two\nlines\n\nbody".as_bstr()), "two lines");
        assert_eq!(subject(b"\n\nlate\n".as_bstr()), "late");
    }

    #[test]
    fn ref_globs_stop_at_slashes() {
        assert!(wildmatch(b"feat*", b"feature"));
        assert!(!wildmatch(b"feat*", b"feat/x"));
        assert!(wildmatch(b"feat/*", b"feat/x"));
        assert!(wildmatch(b"v?", b"v1"));
        assert!(!wildmatch(b"v?", b"v12"));
    }

    #[test]
    fn paths_match_files_and_what_directories_hold() {
        let p = vec!["src".to_string()];
        assert!(in_paths(&p, "src/a.rs") && in_paths(&p, "src") && !in_paths(&p, "srcx/a"));
        assert!(in_paths(&[], "anything"));
    }

    #[test]
    fn walks_list_nothing_once_stopped() {
        let repo = super::super::open(std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        let stop = AtomicBool::new(true);
        let mut lines = 0;
        let _ = walk(&repo, &["--all".into()], &stop, &mut |_| {
            lines += 1;
            true
        });
        let _ = file_log(&repo, "Cargo.toml", &stop, &mut |_| {
            lines += 1;
            true
        });
        assert_eq!(lines, 0);
    }
}
