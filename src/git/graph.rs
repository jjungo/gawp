//! The lane drawing beside a log, in the style of `git log --graph`: `*` for
//! the commit, `|` for lanes passing by, `\` where a merge opens a lane for a
//! parent, `/` (and `_` across other lanes) where two lanes meet.
//!
//! Lanes are two columns wide, so the painter colours column `i` as lane `i / 2`.

/// Lanes of a graph log, fed commits in topological order (children first).
pub struct Graph<Id> {
    /// The commit each lane leads to; never twice the same.
    lanes: Vec<Id>,
}

/// The lines a commit takes: connectors above it, its own line, connectors below.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Drawn {
    pub before: Vec<String>,
    pub commit: String,
    pub after: Vec<String>,
}

impl<Id: PartialEq + Copy> Default for Graph<Id> {
    fn default() -> Self {
        Graph { lanes: Vec::new() }
    }
}

/// Columns drawn: those shown (see `GRAPH_MAX`) and one more, to tell a
/// drawing that is cut. Wide histories (the kernel) reach hundreds of lanes.
const WIDTH: usize = super::GRAPH_MAX + 1;

impl<Id: PartialEq + Copy> Graph<Id> {
    /// Draw commit `id` with `parents` (first parent first), then make its
    /// lane lead to them.
    pub fn push(&mut self, id: Id, parents: &[Id]) -> Drawn {
        let mut d = Drawn::default();
        let i = match self.lanes.iter().position(|&l| l == id) {
            Some(i) => i,
            None => {
                self.lanes.push(id);
                self.lanes.len() - 1
            }
        };
        let mut line = Cols::new(self.lanes.len());
        for j in 0..self.lanes.len() {
            line.set(2 * j, if j == i { b'*' } else { b'|' });
        }
        d.commit = line.text();
        d.commit.push(' ');

        match parents.split_first() {
            None => {
                self.lanes.remove(i);
                if i < self.lanes.len() {
                    d.after.push(self.shift_left(i, None));
                }
            }
            Some((&first, rest)) => {
                self.lanes[i] = first;
                // each further parent opens a lane right of the previous one
                for (t, &p) in rest.iter().enumerate() {
                    d.after.push(self.open(i + t + 1, p));
                }
                // only the parents can now have two lanes
                for &p in parents {
                    self.collapse(p, &mut d.after);
                }
            }
        }
        d
    }

    /// Insert a lane for `id` at `q`, branching off lane `q - 1`; the lanes
    /// from `q` on move one to the right.
    fn open(&mut self, q: usize, id: Id) -> String {
        let n = self.lanes.len();
        let mut cols = Cols::new(n + 1);
        for j in 0..q {
            cols.set(2 * j, b'|');
        }
        cols.set(2 * q - 1, b'\\');
        for j in q..n {
            cols.set(2 * j + 1, b'\\');
        }
        self.lanes.insert(q, id);
        cols.text()
    }

    /// Lane `k` ends: into lane `into` (left of it) when given. The lanes
    /// right of `k` move one to the left.
    fn shift_left(&mut self, k: usize, into: Option<usize>) -> String {
        // drawn before `k` is removed: positions are those of the line above
        let n = self.lanes.len() + usize::from(into.is_none());
        let mut cols = Cols::new(n);
        for j in 0..k.min(n) {
            cols.set(2 * j, b'|');
        }
        if let Some(t) = into {
            for j in t..k.saturating_sub(1) {
                cols.set(2 * j + 1, b'_');
            }
            cols.set(2 * k - 1, b'/');
        }
        for j in k + 1..n {
            cols.set(2 * j - 1, b'/');
        }
        if into.is_some() {
            self.lanes.remove(k);
        }
        cols.text()
    }

    /// Merge the lanes leading to `id` into the leftmost, one per line.
    fn collapse(&mut self, id: Id, out: &mut Vec<String>) {
        loop {
            let mut at = self.lanes.iter().enumerate().filter(|&(_, &l)| l == id).map(|(j, _)| j);
            let (Some(t), Some(k)) = (at.next(), at.next()) else { return };
            out.push(self.shift_left(k, Some(t)));
        }
    }
}

/// A line of the drawing, cut at `WIDTH` columns.
struct Cols(Vec<u8>);

impl Cols {
    /// Room for `lanes` lanes.
    fn new(lanes: usize) -> Self {
        Cols(vec![b' '; (2 * lanes).min(WIDTH)])
    }

    fn set(&mut self, col: usize, c: u8) {
        if let Some(slot) = self.0.get_mut(col) {
            *slot = c;
        }
    }

    fn text(self) -> String {
        String::from_utf8_lossy(&self.0).trim_end().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draw a history given as (commit, parents), commits in topological order.
    fn draw(history: &[(u8, &[u8])]) -> Vec<String> {
        let mut g = Graph::default();
        let mut out = Vec::new();
        for (id, parents) in history {
            let d = g.push(*id, parents);
            out.extend(d.before);
            out.push(format!("{}{}", d.commit, *id as char));
            out.extend(d.after);
        }
        out
    }

    #[test]
    fn a_straight_history_is_one_lane() {
        assert_eq!(draw(&[(b'c', b"b"), (b'b', b"a"), (b'a', b"")]), ["* c", "* b", "* a"]);
    }

    #[test]
    fn a_merge_opens_a_lane_and_the_fork_closes_it() {
        let lines = draw(&[(b'm', b"bx"), (b'x', b"a"), (b'b', b"a"), (b'a', b"")]);
        assert_eq!(lines, ["* m", "|\\", "| * x", "* | b", "|/", "* a"]);
    }

    #[test]
    fn two_tips_on_one_base() {
        let lines = draw(&[(b'y', b"a"), (b'x', b"a"), (b'a', b"")]);
        assert_eq!(lines, ["* y", "| * x", "|/", "* a"]);
    }

    #[test]
    fn a_lane_far_right_crosses_over_to_meet() {
        // y's parent is already two lanes left: the lane runs along `_` to it
        let lines = draw(&[(b'z', b"a"), (b'w', b"b"), (b'y', b"a"), (b'b', b"a"), (b'a', b"")]);
        assert_eq!(lines, ["* z", "| * w", "| | * y", "|_|/", "| * b", "|/", "* a"]);
    }

    #[test]
    fn a_merge_left_of_other_lanes_pushes_them_right() {
        let lines = draw(&[(b't', b"a"), (b'm', b"bx"), (b'x', b"a"), (b'b', b"a"), (b'a', b"")]);
        assert_eq!(lines, ["* t", "| * m", "| |\\", "| | * x", "|_|/", "| * b", "|/", "* a"]);
    }

    #[test]
    fn a_root_in_the_middle_lets_the_lanes_right_of_it_move_in() {
        let lines = draw(&[(b'x', b"a"), (b'z', b"r"), (b'w', b"b"), (b'r', b""), (b'b', b""), (b'a', b"")]);
        assert_eq!(lines, ["* x", "| * z", "| | * w", "| * | r", "|  /", "| * b", "* a"]);
    }

    #[test]
    fn a_merge_whose_parent_has_a_lane_meets_it() {
        let lines = draw(&[(b'x', b"a"), (b'm', b"ba"), (b'b', b"a"), (b'a', b"")]);
        assert_eq!(lines, ["* x", "| * m", "| |\\", "|_|/", "| * b", "|/", "* a"]);
    }

    #[test]
    fn wide_drawings_stop_past_what_is_shown() {
        let mut g = Graph::default();
        for id in 0..200u32 {
            g.push(id, &[1000 + id]);
        }
        let d = g.push(1199, &[5000]);
        assert_eq!(d.commit.len(), WIDTH + 1, "cut, then the space before the commit");
        assert!(d.commit.starts_with("| | "));
    }
}
