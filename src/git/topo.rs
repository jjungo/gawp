//! Commits in the order `git log --topo-order` lists them: children before
//! parents, a merge's last parent's line of history first.
//!
//! git (and gix) count each commit's children incrementally, bounded by
//! generation numbers; but with `--all` the oldest tags bring that bound down
//! to the root, so they count the whole history in hash maps before the first
//! commit comes out (seconds on the kernel). Here commits are numbered (their
//! position in the commit-graph, or past it) and the whole history is counted
//! up front in flat arrays, which takes a fraction of that.

use std::collections::HashMap;

use gix::ObjectId;

use super::diff::err;
use super::{Error, Result};

/// A history whose commits are numbered densely from 0.
pub trait Dag {
    /// Append the parents of `n`, first parent first, to `out`.
    fn parents(&mut self, n: u32, out: &mut Vec<u32>) -> Result<()>;
    /// Committer time of `n`, seconds since the epoch.
    fn time(&mut self, n: u32) -> Result<i64>;
}

/// A growable bit set over commit numbers.
#[derive(Default)]
struct Bits(Vec<u64>);

impl Bits {
    fn get(&self, n: u32) -> bool {
        self.0.get(n as usize / 64).is_some_and(|w| w & (1 << (n % 64)) != 0)
    }

    /// Set bit `n`; false if it was set already.
    fn insert(&mut self, n: u32) -> bool {
        let i = n as usize / 64;
        if i >= self.0.len() {
            self.0.resize(i + 1, 0);
        }
        let was = self.0[i] & (1 << (n % 64)) != 0;
        self.0[i] |= 1 << (n % 64);
        !was
    }
}

/// A topological walk: commits reachable from the tips and not from the
/// hidden commits, each once all of its children were listed.
pub struct Topo {
    first_parent: bool,
    hidden: Bits,
    /// Per commit, how many of its children are still to be listed.
    waiting: Vec<u32>,
    /// Commits ready to be listed, the next on top.
    ready: Vec<u32>,
}

impl Topo {
    /// Count every commit's children up front: the walk is ready to list.
    pub fn new(dag: &mut impl Dag, tips: &[u32], hidden: &[u32], first_parent: bool) -> Result<Self> {
        let mut buf = Vec::new();
        // all that the hidden commits reach is hidden, whatever first_parent says (like git)
        let mut hide = Bits::default();
        let mut stack: Vec<u32> = hidden.to_vec();
        while let Some(n) = stack.pop() {
            if hide.insert(n) {
                buf.clear();
                dag.parents(n, &mut buf)?;
                stack.extend(buf.iter().filter(|&&p| !hide.get(p)));
            }
        }
        let tips: Vec<u32> = tips.iter().copied().filter(|&t| !hide.get(t)).collect();
        let mut seen = Bits::default();
        let mut waiting: Vec<u32> = Vec::new();
        stack.extend(&tips);
        while let Some(n) = stack.pop() {
            if !seen.insert(n) {
                continue;
            }
            buf.clear();
            dag.parents(n, &mut buf)?;
            if first_parent {
                buf.truncate(1);
            }
            for &p in &buf {
                if hide.get(p) {
                    continue;
                }
                if p as usize >= waiting.len() {
                    waiting.resize(p as usize + 1, 0);
                }
                waiting[p as usize] += 1;
                if !seen.get(p) {
                    stack.push(p);
                }
            }
        }
        // the tips no other commit leads to start the walk, the newest on top
        let mut ready = Vec::new();
        for &t in &tips {
            if waiting.get(t as usize).is_none_or(|&w| w == 0) {
                ready.push((dag.time(t)?, t));
            }
        }
        ready.sort_by_key(|&(time, _)| time); // stable: equal times keep the tips' order
        Ok(Topo { first_parent, hidden: hide, waiting, ready: ready.into_iter().map(|(_, n)| n).collect() })
    }

    /// The next commit and its parents (only the first with `first_parent`;
    /// hidden ones too, as git shows them).
    pub fn next(&mut self, dag: &mut impl Dag) -> Result<Option<(u32, Vec<u32>)>> {
        let Some(n) = self.ready.pop() else { return Ok(None) };
        let mut parents = Vec::new();
        dag.parents(n, &mut parents)?;
        if self.first_parent {
            parents.truncate(1);
        }
        for &p in &parents {
            if self.hidden.get(p) {
                continue;
            }
            let w = &mut self.waiting[p as usize];
            *w -= 1;
            if *w == 0 {
                self.ready.push(p);
            }
        }
        Ok(Some((n, parents)))
    }
}

/// A commit outside the commit-graph, read from the object database.
struct Loose {
    id: ObjectId,
    parents: Vec<ObjectId>,
    time: i64,
}

/// The commits of a repository, numbered: those in the commit-graph by their
/// position there, the others (newer than the graph, or all without one) after.
pub struct RepoDag<'r> {
    repo: &'r gix::Repository,
    graph: Option<gix::commitgraph::Graph>,
    in_graph: u32,
    loose: Vec<Loose>,
    numbers: HashMap<ObjectId, u32>,
    ids: Vec<ObjectId>,
}

impl<'r> RepoDag<'r> {
    pub fn new(repo: &'r gix::Repository) -> Self {
        let graph = repo.commit_graph_if_enabled().ok().flatten();
        let in_graph = graph.as_ref().map_or(0, |g| g.num_commits());
        RepoDag { repo, graph, in_graph, loose: Vec::new(), numbers: HashMap::new(), ids: Vec::new() }
    }

    /// The number of commit `id`; `None` when the repository lacks it (the
    /// parents at the edge of a shallow clone).
    pub fn number(&mut self, id: ObjectId) -> Result<Option<u32>> {
        if let Some(pos) = self.graph.as_ref().and_then(|g| g.lookup(id)) {
            return Ok(Some(pos.0));
        }
        if let Some(&n) = self.numbers.get(&id) {
            return Ok(Some(n));
        }
        let Ok(commit) = self.repo.find_commit(id) else { return Ok(None) };
        let c = commit.decode().map_err(err)?;
        let time = c.committer().map_err(err)?.time().map_err(err)?.seconds;
        let n = self.in_graph + self.loose.len() as u32;
        self.loose.push(Loose { id, parents: c.parents().collect(), time });
        self.numbers.insert(id, n);
        Ok(Some(n))
    }

    pub fn id(&self, n: u32) -> ObjectId {
        match &self.graph {
            Some(g) if n < self.in_graph => g.id_at(gix::commitgraph::Position(n)).to_owned(),
            _ => self.loose[(n - self.in_graph) as usize].id,
        }
    }

    /// The ids of commits `ns`, reusing one buffer.
    pub fn ids(&mut self, ns: &[u32]) -> &[ObjectId] {
        self.ids.clear();
        for &n in ns {
            let id = self.id(n);
            self.ids.push(id);
        }
        &self.ids
    }
}

impl Dag for RepoDag<'_> {
    fn parents(&mut self, n: u32, out: &mut Vec<u32>) -> Result<()> {
        if n < self.in_graph
            && let Some(g) = &self.graph
        {
            for p in g.commit_at(gix::commitgraph::Position(n)).iter_parents() {
                out.push(p.map_err(err)?.0);
            }
            return Ok(());
        }
        let i = (n - self.in_graph) as usize;
        let ids = std::mem::take(&mut self.loose[i].parents);
        let mut result = Ok(());
        for &id in &ids {
            match self.number(id) {
                Ok(Some(p)) => out.push(p),
                Ok(None) => {}
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        self.loose[i].parents = ids;
        result
    }

    fn time(&mut self, n: u32) -> Result<i64> {
        match &self.graph {
            Some(g) if n < self.in_graph => {
                Ok(g.commit_at(gix::commitgraph::Position(n)).committer_timestamp() as i64)
            }
            _ => self
                .loose
                .get((n - self.in_graph) as usize)
                .map(|l| l.time)
                .ok_or_else(|| Error(format!("commit number {n} out of range"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A history given as (commit, parents, time), commits numbered by letter (`a` = 0).
    struct Hist(Vec<(Vec<u32>, i64)>);

    fn hist(commits: &[(u8, &[u8], i64)]) -> Hist {
        let mut h = vec![(vec![], 0); 26];
        for &(c, parents, time) in commits {
            h[(c - b'a') as usize] = (parents.iter().map(|p| u32::from(p - b'a')).collect(), time);
        }
        Hist(h)
    }

    impl Dag for Hist {
        fn parents(&mut self, n: u32, out: &mut Vec<u32>) -> Result<()> {
            out.extend(&self.0[n as usize].0);
            Ok(())
        }
        fn time(&mut self, n: u32) -> Result<i64> {
            Ok(self.0[n as usize].1)
        }
    }

    fn order(h: &mut Hist, tips: &[u8], hidden: &[u8], first_parent: bool) -> String {
        let num = |s: &[u8]| s.iter().map(|c| u32::from(c - b'a')).collect::<Vec<_>>();
        let mut t = Topo::new(h, &num(tips), &num(hidden), first_parent).unwrap();
        let mut out = String::new();
        while let Some((n, _)) = t.next(h).unwrap() {
            out.push((b'a' + n as u8) as char);
        }
        out
    }

    #[test]
    fn a_merge_lists_its_last_parent_line_first() {
        // a - b - d (merge of b and c), a - c
        let mut h = hist(&[(b'a', b"", 1), (b'b', b"a", 2), (b'c', b"a", 3), (b'd', b"bc", 4)]);
        assert_eq!(order(&mut h, b"d", b"", false), "dcba");
        assert_eq!(order(&mut h, b"d", b"", true), "dba", "first parents only");
    }

    #[test]
    fn a_parent_waits_for_all_its_children() {
        // the old side branch c is newer than b, yet a comes after both
        let mut h = hist(&[(b'a', b"", 1), (b'b', b"a", 2), (b'c', b"a", 9), (b'd', b"b", 3)]);
        assert_eq!(order(&mut h, b"dc", b"", false), "cdba", "newest tip first");
    }

    #[test]
    fn a_tip_reached_from_another_waits_for_it() {
        let mut h = hist(&[(b'a', b"", 1), (b'b', b"a", 2), (b'c', b"b", 3)]);
        assert_eq!(order(&mut h, b"bc", b"", false), "cba");
    }

    #[test]
    fn hidden_commits_and_their_ancestry_are_left_out() {
        // a - b - c (main), b - d (late): main..late
        let mut h = hist(&[(b'a', b"", 1), (b'b', b"a", 2), (b'c', b"b", 3), (b'd', b"b", 4)]);
        assert_eq!(order(&mut h, b"d", b"c", false), "d");
        assert_eq!(order(&mut h, b"cd", b"b", false), "dc");
        assert_eq!(order(&mut h, b"c", b"c", false), "", "a hidden tip");
    }
}
