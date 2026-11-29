//! Commits in the order `git log --topo-order` lists them: children before
//! parents, a merge's last parent's line of history first.
//!
//! A commit is listed once all its children are, so the walk counts each
//! commit's children, but no deeper than it must: a child's generation in
//! the commit-graph is greater than its parents', so the children of a
//! commit are all counted once every commit above its generation has had
//! its parents counted. A tip is only taken up when the walk gets to it.
//!
//! Commits outside the commit-graph have no generation, so all of them are
//! counted before the first is listed: `RepoDag::prefetch` reads them in
//! parallel beforehand.

use std::collections::{BinaryHeap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};

use gix::ObjectId;

use super::diff::err;
use super::{Error, Result};

/// The generation of a commit outside the commit-graph: above all others.
pub const UNKNOWN: u32 = u32::MAX;

/// A history whose commits are numbered densely from 0.
pub trait Dag {
    /// Append the parents of `n`, first parent first (only that one with
    /// `first_only`), to `out`.
    fn parents(&mut self, n: u32, first_only: bool, out: &mut Vec<u32>) -> Result<()>;
    fn time(&mut self, n: u32) -> Result<i64>;
    /// Greater than the generation of each parent of `n`; `UNKNOWN` when not
    /// known (then its children are not known either).
    fn generation(&mut self, n: u32) -> u32;
}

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

/// Commits taken in decreasing generation, those of unknown generation first.
#[derive(Default)]
struct Frontier(BinaryHeap<(u32, u32)>);

impl Frontier {
    fn push(&mut self, generation: u32, n: u32) {
        self.0.push((generation, n));
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The next commit that could be a child of a commit of `generation`.
    fn pop_above(&mut self, generation: u32) -> Option<u32> {
        let &(g, n) = self.0.peek()?;
        if g <= generation && g != UNKNOWN {
            return None;
        }
        self.0.pop();
        Some(n)
    }
}

/// A topological walk: commits reachable from the tips and not from the
/// hidden commits, each once all of its children were listed.
pub struct Topo {
    first_parent: bool,
    /// Commits reachable from a hidden one (as far as `is_hidden` went).
    hidden: Bits,
    /// Hidden commits whose parents are not hidden yet.
    to_hide: Frontier,
    found: Bits,
    /// Found commits whose parents are not counted yet.
    to_count: Frontier,
    /// Per commit, how many of its (counted) children are still to be listed.
    waiting: Vec<u32>,
    listed: Bits,
    /// Commits ready to be listed, the next on top.
    ready: Vec<u32>,
    /// Tips not taken up yet, the newest last: when nothing is ready, the
    /// newest tip no commit leads to is next (git's order).
    tips: Vec<u32>,
    buf: Vec<u32>,
}

impl Topo {
    pub fn new(dag: &mut impl Dag, tips: &[u32], hidden: &[u32], first_parent: bool) -> Result<Self> {
        let mut topo = Topo {
            first_parent,
            hidden: Bits::default(),
            to_hide: Frontier::default(),
            found: Bits::default(),
            to_count: Frontier::default(),
            waiting: Vec::new(),
            listed: Bits::default(),
            ready: Vec::new(),
            tips: Vec::new(),
            buf: Vec::new(),
        };
        for &h in hidden {
            if topo.hidden.insert(h) {
                topo.to_hide.push(dag.generation(h), h);
            }
        }
        let mut by_time = Vec::new();
        for &t in tips {
            if !topo.is_hidden(dag, t)? {
                by_time.push((dag.time(t)?, t));
                topo.find(dag, t);
            }
        }
        by_time.sort_by_key(|&(time, _)| time); // stable: equal times keep the tips' order
        topo.tips = by_time.into_iter().map(|(_, t)| t).collect();
        Ok(topo)
    }

    /// Whether `n` is reachable from a hidden commit: settled once every
    /// hidden commit that could be its child has had its parents hidden.
    fn is_hidden(&mut self, dag: &mut impl Dag, n: u32) -> Result<bool> {
        if self.to_hide.is_empty() {
            return Ok(self.hidden.get(n));
        }
        let generation = dag.generation(n);
        while let Some(h) = self.to_hide.pop_above(generation) {
            self.buf.clear();
            dag.parents(h, false, &mut self.buf)?; // all of them, whatever first_parent says (like git)
            for i in 0..self.buf.len() {
                let p = self.buf[i];
                if self.hidden.insert(p) {
                    self.to_hide.push(dag.generation(p), p);
                }
            }
        }
        Ok(self.hidden.get(n))
    }

    fn find(&mut self, dag: &mut impl Dag, n: u32) {
        if self.found.insert(n) {
            self.to_count.push(dag.generation(n), n);
        }
    }

    /// Complete the count of children of `n`: count the parents of every
    /// found commit that could be its child.
    fn count_children(&mut self, dag: &mut impl Dag, n: u32) -> Result<()> {
        let generation = dag.generation(n);
        let mut parents = Vec::new();
        while let Some(c) = self.to_count.pop_above(generation) {
            parents.clear();
            dag.parents(c, self.first_parent, &mut parents)?;
            for &p in &parents {
                if self.is_hidden(dag, p)? {
                    continue;
                }
                if p as usize >= self.waiting.len() {
                    self.waiting.resize(p as usize + 1, 0);
                }
                self.waiting[p as usize] += 1;
                self.find(dag, p);
            }
        }
        Ok(())
    }

    fn waiting(&self, n: u32) -> u32 {
        self.waiting.get(n as usize).copied().unwrap_or(0)
    }

    /// The next commit and its parents (only the first with `first_parent`;
    /// hidden ones too, as git shows them).
    pub fn next(&mut self, dag: &mut impl Dag) -> Result<Option<(u32, Vec<u32>)>> {
        let n = loop {
            if let Some(n) = self.ready.pop() {
                break n;
            }
            let Some(t) = self.tips.pop() else { return Ok(None) };
            self.count_children(dag, t)?;
            // a tip some commit leads to is listed after its last child, if not already
            if !self.listed.get(t) && self.waiting(t) == 0 {
                break t;
            }
        };
        self.listed.insert(n);
        let mut parents = Vec::new();
        dag.parents(n, self.first_parent, &mut parents)?;
        for &p in &parents {
            if self.is_hidden(dag, p)? {
                continue;
            }
            // counting the children of p counts n's parents too: n is one of them
            self.count_children(dag, p)?;
            let Some(w) = self.waiting.get_mut(p as usize).filter(|w| **w > 0) else {
                return Err(Error("the commit-graph's generation numbers are out of order".into()));
            };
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

/// Whether `a` is `b` or in its history. Commits whose generation is known
/// and not above `a`'s cannot lead to it and are skipped; with `a` outside
/// the commit-graph, that is every commit in it.
pub fn is_ancestor(dag: &mut impl Dag, a: u32, b: u32) -> Result<bool> {
    let generation = dag.generation(a);
    let below = |dag: &mut dyn Dag, n: u32| {
        let g = dag.generation(n);
        g != UNKNOWN && g <= generation
    };
    if a == b {
        return Ok(true);
    }
    if below(dag, b) {
        return Ok(false);
    }
    let (mut seen, mut stack, mut parents) = (Bits::default(), vec![b], Vec::new());
    seen.insert(b);
    while let Some(n) = stack.pop() {
        parents.clear();
        dag.parents(n, false, &mut parents)?;
        for &p in parents.iter().rev() {
            if p == a {
                return Ok(true);
            }
            if seen.insert(p) && !below(dag, p) {
                stack.push(p);
            }
        }
    }
    Ok(false)
}

/// Read commit `id`: its parents and committer time; `None` when the
/// repository lacks it (the parents at the edge of a shallow clone).
fn read(repo: &gix::Repository, id: ObjectId) -> Result<Option<Loose>> {
    let Ok(commit) = repo.find_commit(id) else { return Ok(None) };
    let c = commit.decode().map_err(err)?;
    let time = c.committer().map_err(err)?.time().map_err(err)?.seconds;
    Ok(Some(Loose { id, parents: c.parents().collect(), time }))
}

/// The commits of a repository, numbered: those in the commit-graph by their
/// position there, the others (newer than the graph, or all without one) after.
pub struct RepoDag<'r> {
    repo: &'r gix::Repository,
    graph: Option<gix::commitgraph::Graph>,
    in_graph: u32,
    /// Whether the graph has generation numbers (all its layers do, or none).
    generations: bool,
    loose: Vec<Loose>,
    numbers: gix::hashtable::HashMap<ObjectId, u32>,
    ids: Vec<ObjectId>,
}

impl<'r> RepoDag<'r> {
    pub fn new(repo: &'r gix::Repository) -> Self {
        let graph = repo.commit_graph_if_enabled().ok().flatten();
        let in_graph = graph.as_ref().map_or(0, |g| g.num_commits());
        let generations = graph.as_ref().is_some_and(|g| g.generation_numbers_available());
        RepoDag {
            repo,
            graph,
            in_graph,
            generations,
            loose: Vec::new(),
            numbers: Default::default(),
            ids: Vec::new(),
        }
    }

    fn in_graph(&self, id: &ObjectId) -> bool {
        self.graph.as_ref().is_some_and(|g| g.lookup(id).is_some())
    }

    /// Read, on `threads` threads, every commit outside the commit-graph that
    /// a walk from `tips` (through first parents only, with `first_parent`)
    /// and from `hidden` reaches without going through the graph: those of
    /// unknown generation, which the walk counts before listing anything.
    /// Fails once `stop` is set.
    pub fn prefetch(
        &mut self,
        shared: &gix::ThreadSafeRepository,
        tips: &[ObjectId],
        hidden: &[ObjectId],
        first_parent: bool,
        threads: usize,
        stop: &AtomicBool,
    ) -> Result<()> {
        // (commit, whether to follow all its parents)
        let start: Vec<(ObjectId, bool)> = tips
            .iter()
            .map(|&t| (t, !first_parent))
            .chain(hidden.iter().map(|&h| (h, true)))
            .filter(|(id, _)| !self.in_graph(id) && !self.numbers.contains_key(id))
            .collect();
        if start.is_empty() {
            return Ok(());
        }
        struct Shared {
            todo: Vec<(ObjectId, bool)>,
            /// Per commit queued: whether all its parents are followed.
            seen: HashMap<ObjectId, bool>,
            /// Threads reading a share of `todo`, which may lead to more.
            busy: usize,
            failed: Option<Error>,
        }
        let mut seen: HashMap<ObjectId, bool> = HashMap::new();
        for &(id, all) in &start {
            *seen.entry(id).or_default() |= all;
        }
        let state = Mutex::new(Shared { todo: start, seen, busy: 0, failed: None });
        let wake = Condvar::new();
        let graph = self.graph.as_ref();
        let in_graph = |id: &ObjectId| graph.is_some_and(|g| g.lookup(id).is_some());
        let threads = threads.max(1);
        let found: Vec<Vec<Loose>> = std::thread::scope(|s| {
            let workers: Vec<_> = (0..threads)
                .map(|_| {
                    s.spawn(|| {
                        let repo = super::local(shared);
                        let (mut out, mut share, mut next) = (Vec::new(), Vec::new(), Vec::new());
                        let mut failed = None;
                        loop {
                            // one lock per share: queue what the last one led to, take the next
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            if !share.is_empty() {
                                st.busy -= 1;
                            }
                            if let Some(e) = failed.take() {
                                st.failed = Some(e);
                            }
                            for (p, all) in next.drain(..) {
                                match st.seen.get_mut(&p) {
                                    None => {
                                        st.seen.insert(p, all);
                                        st.todo.push((p, all));
                                    }
                                    // reached again, now through all parents: follow them all
                                    Some(followed_all) if all && !*followed_all => {
                                        *followed_all = true;
                                        st.todo.push((p, true));
                                    }
                                    Some(_) => {}
                                }
                            }
                            wake.notify_all();
                            while st.todo.is_empty() && st.busy > 0 && st.failed.is_none() {
                                st = wake.wait(st).unwrap_or_else(|e| e.into_inner());
                            }
                            if st.todo.is_empty() || st.failed.is_some() || stop.load(Ordering::Relaxed) {
                                return out;
                            }
                            // the newest first, a fair share each
                            let take = (st.todo.len() / threads).clamp(1, 64);
                            let at = st.todo.len() - take;
                            share = st.todo.split_off(at);
                            st.busy += 1;
                            drop(st);
                            for &(id, all) in &share {
                                match read(&repo, id) {
                                    Ok(Some(c)) => {
                                        let follow =
                                            if all { c.parents.len() } else { c.parents.len().min(1) };
                                        next.extend(
                                            c.parents[..follow]
                                                .iter()
                                                .filter(|p| !in_graph(p))
                                                .map(|&p| (p, all)),
                                        );
                                        out.push(c);
                                    }
                                    Ok(None) => {}
                                    Err(e) => failed = Some(e),
                                }
                            }
                        }
                    })
                })
                .collect();
            workers.into_iter().map(|w| w.join().unwrap_or_default()).collect()
        });
        if let Some(e) = state.into_inner().unwrap_or_else(|e| e.into_inner()).failed {
            return Err(e);
        }
        if stop.load(Ordering::Relaxed) {
            return Err(Error("stopped".into()));
        }
        for c in found.into_iter().flatten() {
            if !self.numbers.contains_key(&c.id) {
                self.numbers.insert(c.id, self.in_graph + self.loose.len() as u32);
                self.loose.push(c);
            }
        }
        Ok(())
    }

    /// The number of commit `id`; `None` when the repository lacks it (the
    /// parents at the edge of a shallow clone).
    pub fn number(&mut self, id: ObjectId) -> Result<Option<u32>> {
        // the parents of a commit outside the graph mostly are too: look there first
        if let Some(&n) = self.numbers.get(&id) {
            return Ok(Some(n));
        }
        if let Some(pos) = self.graph.as_ref().and_then(|g| g.lookup(id)) {
            return Ok(Some(pos.0));
        }
        let Some(c) = read(self.repo, id)? else { return Ok(None) };
        let n = self.in_graph + self.loose.len() as u32;
        self.loose.push(c);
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
    fn parents(&mut self, n: u32, first_only: bool, out: &mut Vec<u32>) -> Result<()> {
        if n < self.in_graph
            && let Some(g) = &self.graph
        {
            for p in g.commit_at(gix::commitgraph::Position(n)).iter_parents() {
                out.push(p.map_err(err)?.0);
                if first_only {
                    break;
                }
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
            if first_only {
                break;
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

    fn generation(&mut self, n: u32) -> u32 {
        match &self.graph {
            Some(g) if self.generations && n < self.in_graph => {
                let generation = g.commit_at(gix::commitgraph::Position(n)).generation();
                // capped generations no longer grow from parent to child
                if generation >= gix::commitgraph::GENERATION_NUMBER_MAX { UNKNOWN } else { generation }
            }
            _ => UNKNOWN,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A history: per commit, its parents, committer time and generation.
    #[derive(Clone)]
    struct Hist(Vec<(Vec<u32>, i64, u32)>);

    /// A history given as (commit, parents, time), commits named by letter
    /// (`a` = 0); generations computed, unknown from commit `unknown_from` on.
    fn hist(commits: &[(u8, &[u8], i64)], unknown_from: u8) -> Hist {
        let mut h = Hist(vec![(vec![], 0, 0); 26]);
        for &(c, parents, time) in commits {
            h.0[(c - b'a') as usize] = (parents.iter().map(|p| u32::from(p - b'a')).collect(), time, 0);
        }
        h.generations((unknown_from - b'a') as usize);
        h
    }

    impl Hist {
        /// Generations from the parents (which come first), unknown from commit `unknown` on.
        fn generations(&mut self, unknown: usize) {
            for i in 0..self.0.len() {
                let g =
                    self.0[i].0.iter().map(|&p| self.0[p as usize].2).max().unwrap_or(0).saturating_add(1);
                self.0[i].2 = if i >= unknown { UNKNOWN } else { g };
            }
        }
    }

    impl Dag for Hist {
        fn parents(&mut self, n: u32, first_only: bool, out: &mut Vec<u32>) -> Result<()> {
            let ps = &self.0[n as usize].0;
            out.extend(&ps[..if first_only { ps.len().min(1) } else { ps.len() }]);
            Ok(())
        }
        fn time(&mut self, n: u32) -> Result<i64> {
            Ok(self.0[n as usize].1)
        }
        fn generation(&mut self, n: u32) -> u32 {
            self.0[n as usize].2
        }
    }

    fn walk(h: &mut Hist, tips: &[u32], hidden: &[u32], first_parent: bool) -> Vec<u32> {
        let mut t = Topo::new(h, tips, hidden, first_parent).unwrap();
        let mut out = Vec::new();
        while let Some((n, _)) = t.next(h).unwrap() {
            out.push(n);
        }
        out
    }

    fn order(h: &mut Hist, tips: &[u8], hidden: &[u8], first_parent: bool) -> String {
        let num = |s: &[u8]| s.iter().map(|c| u32::from(c - b'a')).collect::<Vec<_>>();
        walk(h, &num(tips), &num(hidden), first_parent)
            .into_iter()
            .map(|n| (b'a' + n as u8) as char)
            .collect()
    }

    /// The same walk the plain way: count every child first, then list.
    fn reference(h: &mut Hist, tips: &[u32], hidden: &[u32], first_parent: bool) -> Vec<u32> {
        let parents = |h: &mut Hist, n: u32, first: bool| {
            let mut v = Vec::new();
            h.parents(n, first, &mut v).unwrap();
            v
        };
        let mut hide = vec![false; h.0.len()];
        let mut stack = hidden.to_vec();
        while let Some(n) = stack.pop() {
            if !std::mem::replace(&mut hide[n as usize], true) {
                stack.extend(parents(h, n, false));
            }
        }
        let tips: Vec<u32> = tips.iter().copied().filter(|&t| !hide[t as usize]).collect();
        let (mut seen, mut waiting) = (vec![false; h.0.len()], vec![0u32; h.0.len()]);
        stack.extend(&tips);
        while let Some(n) = stack.pop() {
            if std::mem::replace(&mut seen[n as usize], true) {
                continue;
            }
            for p in parents(h, n, first_parent) {
                if !hide[p as usize] {
                    waiting[p as usize] += 1;
                    stack.push(p);
                }
            }
        }
        let mut ready: Vec<(i64, u32)> =
            tips.iter().filter(|&&t| waiting[t as usize] == 0).map(|&t| (h.0[t as usize].1, t)).collect();
        ready.sort_by_key(|&(time, _)| time);
        let mut ready: Vec<u32> = ready.into_iter().map(|(_, t)| t).collect();
        let mut out = Vec::new();
        while let Some(n) = ready.pop() {
            out.push(n);
            for p in parents(h, n, first_parent) {
                if !hide[p as usize] {
                    waiting[p as usize] -= 1;
                    if waiting[p as usize] == 0 {
                        ready.push(p);
                    }
                }
            }
        }
        out
    }

    #[test]
    fn is_ancestor_is_reachability() {
        // a - b - c - f (merge of c and e) - g, b - d - e, a - h (side line)
        let commits: &[(u8, &[u8], i64)] = &[
            (b'a', b"", 1),
            (b'b', b"a", 2),
            (b'c', b"b", 3),
            (b'd', b"b", 4),
            (b'e', b"d", 5),
            (b'f', b"ce", 6),
            (b'g', b"f", 7),
            (b'h', b"a", 8),
        ];
        // generations all known, unknown from e or g on, none known
        for &unknown_from in b"zgea" {
            let mut h = hist(commits, unknown_from);
            for a in 0..8u32 {
                let mut reach = [false; 26];
                let mut stack = vec![];
                for b in 0..8u32 {
                    reach.iter_mut().for_each(|r| *r = false);
                    stack.push(b);
                    while let Some(n) = stack.pop() {
                        if !std::mem::replace(&mut reach[n as usize], true) {
                            h.parents(n, false, &mut stack).unwrap();
                        }
                    }
                    let name = |n: u32| (b'a' + n as u8) as char;
                    assert_eq!(
                        is_ancestor(&mut h, a, b).unwrap(),
                        reach[a as usize],
                        "{} in the history of {}, unknown from {}",
                        name(a),
                        name(b),
                        unknown_from as char
                    );
                }
            }
        }
    }

    #[test]
    fn a_merge_lists_its_last_parent_line_first() {
        // a - b - d (merge of b and c), a - c
        let mut h = hist(&[(b'a', b"", 1), (b'b', b"a", 2), (b'c', b"a", 3), (b'd', b"bc", 4)], b'z');
        assert_eq!(order(&mut h, b"d", b"", false), "dcba");
        assert_eq!(order(&mut h, b"d", b"", true), "dba", "first parents only");
    }

    #[test]
    fn a_parent_waits_for_all_its_children() {
        // the old side branch c is newer than b, yet a comes after both
        let mut h = hist(&[(b'a', b"", 1), (b'b', b"a", 2), (b'c', b"a", 9), (b'd', b"b", 3)], b'z');
        assert_eq!(order(&mut h, b"dc", b"", false), "cdba", "newest tip first");
    }

    #[test]
    fn a_tip_reached_from_another_waits_for_it() {
        let mut h = hist(&[(b'a', b"", 1), (b'b', b"a", 2), (b'c', b"b", 3)], b'z');
        assert_eq!(order(&mut h, b"bc", b"", false), "cba");
        // b is newer than its child c (clock skew), and still waits for it
        let mut h = hist(&[(b'a', b"", 1), (b'b', b"a", 9), (b'c', b"b", 3)], b'z');
        assert_eq!(order(&mut h, b"bc", b"", false), "cba");
    }

    #[test]
    fn hidden_commits_and_their_ancestry_are_left_out() {
        // a - b - c (main), b - d (late): main..late
        let mut h = hist(&[(b'a', b"", 1), (b'b', b"a", 2), (b'c', b"b", 3), (b'd', b"b", 4)], b'z');
        assert_eq!(order(&mut h, b"d", b"c", false), "d");
        assert_eq!(order(&mut h, b"cd", b"b", false), "dc");
        assert_eq!(order(&mut h, b"c", b"c", false), "", "a hidden tip");
    }

    #[test]
    fn unknown_generations_are_all_counted_first() {
        // c and d are newer than the commit-graph: no generation
        let mut h = hist(&[(b'a', b"", 1), (b'b', b"a", 2), (b'c', b"b", 3), (b'd', b"bc", 4)], b'c');
        assert_eq!(order(&mut h, b"dab", b"", false), "dcba");
    }

    /// xorshift: random histories without a dependency.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    #[test]
    fn the_lazy_walk_lists_what_counting_everything_first_lists() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for case in 0..3000 {
            let size = 2 + rng.below(60) as usize;
            let mut h = Hist(Vec::new());
            for i in 0..size {
                // up to three parents among older commits, roots now and then; skewed clocks
                let parents =
                    if i == 0 || rng.below(12) == 0 { 0 } else { 1 + rng.below(3).min(rng.below(3)) };
                let mut ps = Vec::new();
                for _ in 0..parents {
                    let p = if rng.below(3) == 0 {
                        rng.below(i as u64)
                    } else {
                        i as u64 - 1 - rng.below(i.min(4) as u64)
                    };
                    if !ps.contains(&(p as u32)) {
                        ps.push(p as u32);
                    }
                }
                let time = i as i64 * 10 + rng.below(40) as i64 - 20;
                h.0.push((ps, time, 0));
            }
            // the newest commits may be outside the commit-graph (it only has the older ones)
            let unknown = if rng.below(3) == 0 { rng.below(size as u64 + 1) as usize } else { size };
            h.generations(unknown);
            let pick = |rng: &mut Rng, n: u64| -> Vec<u32> {
                let mut v: Vec<u32> = (0..n).map(|_| rng.below(size as u64) as u32).collect();
                v.sort_unstable();
                v.dedup();
                v
            };
            let n = 1 + rng.below(5);
            let mut tips = pick(&mut rng, n);
            if rng.below(2) == 0 {
                tips.push(size as u32 - 1);
                tips.sort_unstable();
                tips.dedup();
            }
            let hidden = if rng.below(3) == 0 {
                let n = 1 + rng.below(3);
                pick(&mut rng, n)
            } else {
                vec![]
            };
            let first_parent = rng.below(4) == 0;
            let want = reference(&mut h.clone(), &tips, &hidden, first_parent);
            let got = walk(&mut h, &tips, &hidden, first_parent);
            assert_eq!(got, want, "case {case}: tips {tips:?} hidden {hidden:?} first parent {first_parent}");
        }
    }
}
