//! Combined diffs of merges, as `git show --cc` prints them: a port of
//! git's `combine-diff.c`.
//!
//! A path is shown when the merge differs from every parent, and only the
//! hunks where the merge took neither side as it was: conflict resolutions
//! and edits made in the merge itself. Each line has one marker column per
//! parent.

use std::fmt::Write as _;

use gix::ObjectId;
use gix::objs::tree::EntryMode;

use super::diff::{self, LineDiff, TreeChange};
use super::{DiffOptions, Result, Whitespace};

/// Bits of a line's flag: one per parent, then these two.
pub const MAX_PARENTS: usize = 62;

/// One side of a combined path.
#[derive(Debug, Clone)]
pub struct Side {
    pub id: Option<ObjectId>,
    pub mode: Option<EntryMode>,
}

/// A path that differs from every parent of a merge.
#[derive(Debug, Clone)]
pub struct CombinedPath {
    pub path: String,
    pub result: Side,
    pub parents: Vec<Side>,
    /// Whether the path was added against each parent (git's status `A`).
    pub added: Vec<bool>,
}

/// The paths changed against every parent: `changes[i]` are the changes
/// from parent `i` to the merge, sorted by path. A parent's side of a
/// rename is the source of the rename.
pub fn paths(changes: &[Vec<TreeChange>]) -> Vec<CombinedPath> {
    let Some((first, rest)) = changes.split_first() else { return Vec::new() };
    let unchanged = |c: &TreeChange| c.old.is_some() && c.old == c.new;
    let side = |e: Option<(ObjectId, EntryMode)>| Side { id: e.map(|e| e.0), mode: e.map(|e| e.1) };
    let mut out: Vec<CombinedPath> = first
        .iter()
        .filter(|c| !unchanged(c))
        .map(|c| CombinedPath {
            path: c.path.clone(),
            result: side(c.new),
            parents: vec![side(c.old)],
            added: vec![c.status == 'A'],
        })
        .collect();
    for parent in rest {
        let mut kept = Vec::with_capacity(out.len());
        let mut i = 0;
        for mut p in out {
            while i < parent.len() && parent[i].path < p.path {
                i += 1;
            }
            match parent.get(i) {
                Some(c) if c.path == p.path && !unchanged(c) => {
                    p.parents.push(side(c.old));
                    p.added.push(c.status == 'A');
                    kept.push(p);
                    i += 1;
                }
                _ => {}
            }
        }
        out = kept;
    }
    out
}

fn mode_number(mode: Option<EntryMode>) -> u32 {
    mode.map_or(0, diff::mode_number)
}

/// Append the combined diff of `p` to `out`, as `git show --cc` prints it.
/// Returns whether anything was written: a path whose every hunk took one
/// side as it was, with no mode change, is left out.
pub fn write_path(
    out: &mut String,
    repo: &gix::Repository,
    p: &CombinedPath,
    opts: DiffOptions,
    abbrev: usize,
) -> Result<bool> {
    let data = |s: &Side| -> Result<Vec<u8>> {
        match (s.id, s.mode) {
            (Some(id), Some(mode)) => diff::entry_data(repo, id, mode),
            _ => Ok(Vec::new()),
        }
    };
    let result = data(&p.result)?;
    let parents = p.parents.iter().map(data).collect::<Result<Vec<_>>>()?;
    let mode = mode_number(p.result.mode);
    let mode_differs = p.parents.iter().any(|s| mode_number(s.mode) != mode);

    let short = |id: Option<ObjectId>| match id {
        Some(id) => id.to_hex_with_len(abbrev).to_string(),
        None => "0".repeat(abbrev),
    };
    let mut head = format!("diff --cc {}\nindex ", p.path);
    for (i, s) in p.parents.iter().enumerate() {
        let _ = write!(head, "{}{}", if i > 0 { "," } else { "" }, short(s.id));
    }
    let _ = writeln!(head, "..{}", short(p.result.id));
    let deleted = p.result.mode.is_none();
    let added = !deleted && p.added.iter().all(|&a| a);
    if mode_differs {
        if added {
            let _ = writeln!(head, "new file mode {mode:06o}");
        } else {
            if deleted {
                head.push_str("deleted file ");
            }
            head.push_str("mode ");
            for (i, s) in p.parents.iter().enumerate() {
                let _ = write!(head, "{}{:06o}", if i > 0 { "," } else { "" }, mode_number(s.mode));
            }
            if !deleted {
                let _ = write!(head, "..{mode:06o}");
            }
            head.push('\n');
        }
    }

    if diff::is_binary(&result) || parents.iter().any(|d| diff::is_binary(d)) {
        out.push_str(&head);
        out.push_str("Binary files differ\n");
        return Ok(true);
    }
    let parent_data: Vec<&[u8]> = parents.iter().map(Vec::as_slice).collect();
    let hunks = hunks(&result, &parent_data, opts);
    if hunks.is_empty() && !mode_differs {
        return Ok(false);
    }
    out.push_str(&head);
    let from = if added { "/dev/null".to_string() } else { format!("a/{}", p.path) };
    let to = if deleted { "/dev/null".to_string() } else { format!("b/{}", p.path) };
    let _ = write!(out, "--- {from}\n+++ {to}\n{hunks}");
    Ok(true)
}

/// A line some parents had and the merge does not.
struct Lost<'a> {
    text: &'a [u8],
    /// The parents that had it.
    parents: u64,
}

/// A line of the merge.
struct Line<'a> {
    /// `None` for the trailer after the last line, which holds the lines
    /// lost at the end.
    text: Option<&'a [u8]>,
    /// Bit `i`: the line is new to parent `i`; then `mark` (shown) and
    /// `no_pre_delete` (context before a hunk: its lost lines are not shown).
    flag: u64,
    lost: Vec<Lost<'a>>,
    /// The lost lines of the parent being diffed, before they are coalesced.
    pending: Vec<Lost<'a>>,
    /// Line number in each parent where a hunk starting here starts.
    p_lno: Vec<usize>,
}

fn strip(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\n").unwrap_or(line)
}

fn same(a: &[u8], b: &[u8], ws: Whitespace) -> bool {
    match ws {
        Whitespace::Show => a == b,
        Whitespace::Ignore => {
            let solid = |l: &[u8]| l.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect::<Vec<_>>();
            solid(a) == solid(b)
        }
    }
}

/// Merge the lines lost from parent `n` into those lost from the parents
/// before it, along their longest common subsequence: a line lost from both
/// is listed once, for both.
fn coalesce<'a>(base: Vec<Lost<'a>>, new: Vec<Lost<'a>>, n: usize, ws: Whitespace) -> Vec<Lost<'a>> {
    if new.is_empty() {
        return base;
    }
    if base.is_empty() {
        return new;
    }
    #[derive(Clone, Copy, PartialEq)]
    enum Dir {
        Match,
        Base,
        New,
    }
    let (bl, nl) = (base.len(), new.len());
    let mut lcs = vec![vec![0usize; nl + 1]; bl + 1];
    let mut dir = vec![vec![Dir::Base; nl + 1]; bl + 1];
    for d in dir[0].iter_mut().skip(1) {
        *d = Dir::New;
    }
    for i in 1..=bl {
        for j in 1..=nl {
            if same(base[i - 1].text, new[j - 1].text, ws) {
                lcs[i][j] = lcs[i - 1][j - 1] + 1;
                dir[i][j] = Dir::Match;
            } else if lcs[i][j - 1] >= lcs[i - 1][j] {
                lcs[i][j] = lcs[i][j - 1];
                dir[i][j] = Dir::New;
            } else {
                lcs[i][j] = lcs[i - 1][j];
                dir[i][j] = Dir::Base;
            }
        }
    }
    let mut base: Vec<Option<Lost>> = base.into_iter().map(Some).collect();
    let mut new: Vec<Option<Lost>> = new.into_iter().map(Some).collect();
    let mut out = Vec::with_capacity(bl + nl);
    let (mut i, mut j) = (bl, nl);
    while i != 0 || j != 0 {
        match dir[i][j] {
            Dir::Match => {
                let mut l = base[i - 1].take().expect("taken once");
                l.parents |= 1 << n;
                out.push(l);
                i -= 1;
                j -= 1;
            }
            Dir::New => {
                out.push(new[j - 1].take().expect("taken once"));
                j -= 1;
            }
            Dir::Base => {
                out.push(base[i - 1].take().expect("taken once"));
                i -= 1;
            }
        }
    }
    out.reverse();
    out
}

/// Record the diff from parent `n` to the merge in `lines`.
fn combine<'a>(lines: &mut [Line<'a>], result: &'a [u8], parent: &'a [u8], n: usize, ws: Whitespace) {
    let bit = 1u64 << n;
    let d = LineDiff::new(parent, result, ws);
    for h in d.hunks() {
        // lost lines hang on the merge line after them
        let at = h.after.start as usize;
        for l in &d.before[h.before.start as usize..h.before.end as usize] {
            lines[at].pending.push(Lost { text: strip(l), parents: bit });
        }
        for l in &mut lines[h.after.start as usize..h.after.end as usize] {
            l.flag |= bit;
        }
    }
    let cnt = lines.len() - 2;
    let mut p_lno = 1;
    for (lno, line) in lines[..=cnt].iter_mut().enumerate() {
        line.p_lno[n] = p_lno;
        if !line.pending.is_empty() {
            let pending = std::mem::take(&mut line.pending);
            line.lost = coalesce(std::mem::take(&mut line.lost), pending, n, ws);
        }
        p_lno += line.lost.iter().filter(|l| l.parents & bit != 0).count();
        if lno < cnt && line.flag & bit == 0 {
            p_lno += 1;
        }
    }
    lines[cnt + 1].p_lno[n] = p_lno;
}

/// Reuse the diff from parent `j` for parent `i`, which has the same content.
fn reuse(lines: &mut [Line], i: usize, j: usize) {
    let (ibit, jbit) = (1u64 << i, 1u64 << j);
    for l in lines.iter_mut() {
        l.p_lno[i] = l.p_lno[j];
        for ll in &mut l.lost {
            if ll.parents & jbit != 0 {
                ll.parents |= ibit;
            }
        }
        if l.flag & jbit != 0 {
            l.flag |= ibit;
        }
    }
}

fn interesting(l: &Line, all: u64) -> bool {
    l.flag & all != 0 || !l.lost.is_empty()
}

/// `i` is the first line after a hunk: when the hunk's last line is there
/// only for the lines lost before it, it already serves as context.
fn adjust_hunk_tail(lines: &[Line], all: u64, hunk_begin: usize, i: usize) -> usize {
    if hunk_begin < i && lines[i - 1].flag & all == 0 { i - 1 } else { i }
}

/// The next line from `i` that is marked (or not, with `unmarked`).
fn find_next(lines: &[Line], mark: u64, mut i: usize, cnt: usize, unmarked: bool) -> usize {
    while i <= cnt {
        if (lines[i].flag & mark == 0) == unmarked {
            return i;
        }
        i += 1;
    }
    i
}

/// Mark `context` lines around the marked ones; whether any line is marked.
fn give_context(lines: &mut [Line], cnt: usize, np: usize, context: usize) -> bool {
    let all = (1u64 << np) - 1;
    let mark = 1u64 << np;
    let no_pre_delete = 2u64 << np;
    let mut i = find_next(lines, mark, 0, cnt, false);
    if cnt < i {
        return false;
    }
    while i <= cnt {
        let mut j = i.saturating_sub(context);
        while j < i {
            if lines[j].flag & mark == 0 {
                lines[j].flag |= no_pre_delete;
            }
            lines[j].flag |= mark;
            j += 1;
        }
        loop {
            let mut j = find_next(lines, mark, i, cnt, true);
            if cnt < j {
                return true; // the rest are all marked
            }
            let k = find_next(lines, mark, j, cnt, false);
            j = adjust_hunk_tail(lines, all, i, j);
            if k < j.saturating_add(context) {
                // a short gap: join the two hunks
                while j < k {
                    lines[j].flag |= mark;
                    j += 1;
                }
                i = k;
                continue;
            }
            i = k;
            let end = j.saturating_add(context).min(cnt + 1);
            while j < end {
                lines[j].flag |= mark;
                j += 1;
            }
            break;
        }
    }
    true
}

/// Mark the hunks worth showing (`--cc`): a hunk where the merge took one
/// side as it was, its changes all against the same parents, is dropped.
fn make_hunks(lines: &mut [Line], cnt: usize, np: usize, context: usize) -> bool {
    let all = (1u64 << np) - 1;
    let mark = 1u64 << np;
    for l in lines[..=cnt].iter_mut() {
        if interesting(l, all) {
            l.flag |= mark;
        } else {
            l.flag &= !mark;
        }
    }
    let mut i = 0;
    while i <= cnt {
        while i <= cnt && lines[i].flag & mark == 0 {
            i += 1;
        }
        if cnt < i {
            break;
        }
        let hunk_begin = i;
        let mut j = i + 1;
        while j <= cnt {
            if lines[j].flag & mark == 0 {
                // an interesting line within context after this one continues the hunk
                let mut la = adjust_hunk_tail(lines, all, hunk_begin, j);
                la = la.saturating_add(context).min(cnt + 1);
                let mut contin = false;
                while la > 0 {
                    la -= 1;
                    if la < j {
                        break;
                    }
                    if lines[la].flag & mark != 0 {
                        contin = true;
                        break;
                    }
                }
                if !contin {
                    break;
                }
                j = la;
            }
            j += 1;
        }
        let hunk_end = j;
        // more than two versions, or a merge unlike every parent?
        let mut same_diff = 0u64;
        let mut has_interesting = false;
        'lines: for l in &lines[i..hunk_end] {
            let this = l.flag & all;
            if this != 0 {
                if same_diff == 0 {
                    same_diff = this;
                } else if same_diff != this {
                    has_interesting = true;
                    break;
                }
            }
            for ll in &l.lost {
                if same_diff == 0 {
                    same_diff = ll.parents;
                } else if same_diff != ll.parents {
                    has_interesting = true;
                    break 'lines;
                }
            }
        }
        if !has_interesting && same_diff != all {
            for l in &mut lines[hunk_begin..hunk_end] {
                l.flag &= !mark;
            }
        }
        i = hunk_end;
    }
    give_context(lines, cnt, np, context)
}

/// `text` without a UTF-8 character cut short at its end (by a byte limit),
/// which would show as `�`.
fn char_boundary(text: &[u8]) -> &[u8] {
    match std::str::from_utf8(text) {
        Err(e) if e.error_len().is_none() => &text[..e.valid_up_to()],
        _ => text,
    }
}

/// Git's hunk header comment: a line starting with a letter, `_` or `$`.
fn is_comment(text: &[u8]) -> bool {
    text.first().is_some_and(|&c| c.is_ascii_alphabetic() || c == b'_' || c == b'$')
}

fn dump(out: &mut String, lines: &[Line], cnt: usize, np: usize) {
    let mark = 1u64 << np;
    let no_pre_delete = 2u64 << np;
    let at = "@".repeat(np + 1);
    let mut lno = 0;
    loop {
        let mut comment = None;
        while lno <= cnt && lines[lno].flag & mark == 0 {
            if let Some(t) = lines[lno].text.filter(|t| is_comment(t)) {
                comment = Some(t);
            }
            lno += 1;
        }
        if cnt < lno {
            break;
        }
        let mut hunk_end = lno + 1;
        while hunk_end <= cnt && lines[hunk_end].flag & mark != 0 {
            hunk_end += 1;
        }
        let mut rlines = hunk_end - lno;
        if cnt < hunk_end {
            rlines -= 1; // the trailer
        }
        out.push_str(&at);
        for n in 0..np {
            let (l0, l1) = (lines[lno].p_lno[n], lines[hunk_end].p_lno[n]);
            let _ = write!(out, " -{l0},{}", l1 - l0);
        }
        let _ = write!(out, " +{},{rlines} {at}", lno + 1);
        if let Some(c) = comment {
            // as git: up to the last non-blank of the first 40 bytes, that one excluded
            let head = &c[..c.len().min(40)];
            let end = head.iter().rposition(|b| !b.is_ascii_whitespace()).unwrap_or(0);
            if end > 0 {
                out.push(' ');
                out.push_str(&String::from_utf8_lossy(char_boundary(&head[..end])));
            }
        }
        out.push('\n');
        while lno < hunk_end {
            let l = &lines[lno];
            lno += 1;
            if l.flag & no_pre_delete == 0 {
                for ll in &l.lost {
                    for n in 0..np {
                        out.push(if ll.parents & (1 << n) != 0 { '-' } else { ' ' });
                    }
                    out.push_str(&String::from_utf8_lossy(ll.text));
                    out.push('\n');
                }
            }
            if cnt < lno {
                break;
            }
            for n in 0..np {
                out.push(if l.flag & (1 << n) != 0 { '+' } else { ' ' });
            }
            out.push_str(&String::from_utf8_lossy(l.text.unwrap_or_default()));
            out.push('\n');
        }
    }
}

/// The hunks of the combined diff of `result` against `parents`, `@@@`
/// headers included; empty when the merge took every change from one side.
pub fn hunks(result: &[u8], parents: &[&[u8]], opts: DiffOptions) -> String {
    let (ws, context) = (opts.whitespace, usize::try_from(opts.context).unwrap_or(usize::MAX));
    let np = parents.len();
    if np == 0 || np > MAX_PARENTS {
        return String::new();
    }
    let text = diff::lines(result);
    let cnt = text.len();
    let mut lines: Vec<Line> = (0..cnt + 2)
        .map(|i| Line {
            text: text.get(i).map(|l| strip(l)),
            flag: 0,
            lost: Vec::new(),
            pending: Vec::new(),
            p_lno: vec![0; np],
        })
        .collect();
    for i in 0..np {
        match (0..i).find(|&j| parents[j] == parents[i]) {
            Some(j) => reuse(&mut lines, i, j),
            None => combine(&mut lines, result, parents[i], i, ws),
        }
    }
    let mut out = String::new();
    if make_hunks(&mut lines, cnt, np, context) {
        dump(&mut out, &lines, cnt, np);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_widest_context_shows_the_whole_file() {
        let opts = DiffOptions { whitespace: Whitespace::Show, context: u32::MAX };
        let out = hunks(b"a\nviolet\nc\n", &[b"a\nrouge\nc\n", b"a\nvert\nc\n"], opts);
        assert!(out.starts_with("@@@ -1,3 -1,3 +1,3 @@@\n  a\n"), "{out}");
    }

    #[test]
    fn a_conflict_resolution_shows_both_sides_and_the_result() {
        let out = hunks(b"a\nviolet\nc\n", &[b"a\nrouge\nc\n", b"a\nvert\nc\n"], DiffOptions::default());
        assert_eq!(out, "@@@ -1,3 -1,3 +1,3 @@@\n  a\n- rouge\n -vert\n++violet\n  c\n");
    }

    #[test]
    fn a_change_taken_from_one_side_is_not_shown() {
        let out = hunks(b"a\nvert\nc\n", &[b"a\nrouge\nc\n", b"a\nvert\nc\n"], DiffOptions::default());
        assert_eq!(out, "");
    }

    #[test]
    fn a_hunk_comment_is_not_cut_inside_a_character() {
        let name = format!("{}é_suffix(void)\n", "f".repeat(38));
        let file = |mid: &str| format!("{name}a\nb\nc\n{mid}\nd\n");
        let (result, one, two) = (file("violet"), file("rouge"), file("vert"));
        let out = hunks(result.as_bytes(), &[one.as_bytes(), two.as_bytes()], DiffOptions::default());
        assert!(!out.contains('\u{fffd}'), "{out}");
        assert!(out.starts_with(&format!("@@@ -2,5 -2,5 +2,5 @@@ {}\n", "f".repeat(38))), "{out}");
    }

    #[test]
    fn char_boundary_drops_only_a_cut_character() {
        assert_eq!(char_boundary("abé".as_bytes()), "abé".as_bytes());
        assert_eq!(char_boundary(&"abé".as_bytes()[..3]), b"ab");
        assert_eq!(char_boundary(b"a\xffb"), b"a\xffb");
    }

    #[test]
    fn a_line_lost_from_both_parents_is_listed_once() {
        let out = hunks(b"a\nc\nz\n", &[b"a\nb\nc\n", b"a\nb\nc\ny\n"], DiffOptions::default());
        assert!(out.contains("--b\n"), "{out}");
        assert_eq!(out.matches("b\n").count(), 1, "{out}");
    }
}
