//! Diffs, written the way `git diff` prints them: tree changes with rename
//! detection, unified text diffs, and the line search behind `-G`.
//!
//! Blobs are diffed as stored: no textconv, no external diff driver.

use std::fmt::Write as _;

use gix::ObjectId;
use gix::bstr::ByteSlice;
use gix::diff::blob::{Algorithm, Diff, InternedInput, Interner};
use gix::objs::tree::EntryMode;

use super::{DiffOptions, Error, FileChange, Result, Whitespace};

/// Git takes a file for binary when its first 8000 bytes hold a NUL.
pub fn is_binary(data: &[u8]) -> bool {
    data.iter().take(8000).any(|&b| b == 0)
}

/// One side of a file diff.
pub struct Version<'a> {
    pub path: &'a str,
    /// Git's octal mode (`100644`, `120000`, `160000`…).
    pub mode: u32,
    pub id: ObjectId,
    pub data: &'a [u8],
}

/// Append the diff of one file to `out`, as `git diff` prints it. Nothing
/// when nothing differs (or, ignoring whitespace, only whitespace does).
pub fn write_file(
    out: &mut String,
    old: Option<&Version>,
    new: Option<&Version>,
    opts: DiffOptions,
    abbrev: usize,
) {
    let (a, b) = match (old, new) {
        (Some(o), Some(n)) => (o.path, n.path),
        (Some(o), None) => (o.path, o.path),
        (None, Some(n)) => (n.path, n.path),
        (None, None) => return,
    };
    let mut head = format!("diff --git a/{a} b/{b}\n");
    let mut structural = false;
    match (old, new) {
        (None, Some(n)) => {
            let _ = writeln!(head, "new file mode {:06o}", n.mode);
            structural = true;
        }
        (Some(o), None) => {
            let _ = writeln!(head, "deleted file mode {:06o}", o.mode);
            structural = true;
        }
        (Some(o), Some(n)) => {
            if o.mode != n.mode {
                let _ = writeln!(head, "old mode {:06o}\nnew mode {:06o}", o.mode, n.mode);
                structural = true;
            }
            if a != b {
                let _ = writeln!(head, "rename from {a}\nrename to {b}");
                structural = true;
            }
        }
        (None, None) => unreachable!(),
    }
    let (oid, nid) = (old.map(|v| v.id), new.map(|v| v.id));
    if oid != nid {
        let short = |id: Option<ObjectId>| match id {
            Some(id) => id.to_hex_with_len(abbrev).to_string(),
            None => "0".repeat(abbrev),
        };
        let _ = write!(head, "index {}..{}", short(oid), short(nid));
        match (old, new) {
            (Some(o), Some(n)) if o.mode == n.mode => {
                let _ = writeln!(head, " {:06o}", o.mode);
            }
            _ => head.push('\n'),
        }
    } else if !structural {
        return;
    }

    let empty: &[u8] = &[];
    let (od, nd) = (old.map_or(empty, |v| v.data), new.map_or(empty, |v| v.data));
    let from = if old.is_some() { format!("a/{a}") } else { "/dev/null".into() };
    let to = if new.is_some() { format!("b/{b}") } else { "/dev/null".into() };
    if oid != nid && (is_binary(od) || is_binary(nd)) {
        out.push_str(&head);
        let _ = writeln!(out, "Binary files {from} and {to} differ");
        return;
    }
    let hunks = unified(od, nd, opts);
    if hunks.is_empty() && !structural {
        return;
    }
    out.push_str(&head);
    if !hunks.is_empty() {
        let _ = write!(out, "--- {from}\n+++ {to}\n{hunks}");
    }
}

/// Lines of `data`, each with its newline (the last may have none).
pub fn lines(data: &[u8]) -> Vec<&[u8]> {
    data.split_inclusive(|&b| b == b'\n').collect()
}

fn text(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\n").unwrap_or(line)
}

/// The line diff of `old` and `new`: their lines, and the changed ranges.
pub struct LineDiff<'a> {
    pub before: Vec<&'a [u8]>,
    pub after: Vec<&'a [u8]>,
    diff: Diff,
}

impl<'a> LineDiff<'a> {
    pub fn new(old: &'a [u8], new: &'a [u8], ws: Whitespace) -> Self {
        let (before, after) = (lines(old), lines(new));
        let diff = match ws {
            Whitespace::Show => {
                let mut input = InternedInput::default();
                input.update_before(before.iter().copied());
                input.update_after(after.iter().copied());
                let mut diff = Diff::compute(Algorithm::Myers, &input);
                diff.postprocess_lines(&input);
                diff
            }
            Whitespace::Ignore => {
                // lines compare equal when they do without any whitespace
                let key = |l: &[u8]| -> Vec<u8> {
                    l.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect()
                };
                let mut interner = Interner::new(before.len() + after.len());
                let b: Vec<_> = before.iter().map(|l| interner.intern(key(l))).collect();
                let a: Vec<_> = after.iter().map(|l| interner.intern(key(l))).collect();
                let mut diff = Diff::default();
                diff.compute_with(Algorithm::Myers, &b, &a, interner.num_tokens());
                diff
            }
        };
        LineDiff { before, after, diff }
    }

    /// Changed ranges: removed lines of `before`, added lines of `after`.
    pub fn hunks(&self) -> impl Iterator<Item = gix::diff::blob::Hunk> + '_ {
        self.diff.hunks()
    }
}

/// The hunks of a unified diff, `@@` headers included.
pub fn unified(old: &[u8], new: &[u8], opts: DiffOptions) -> String {
    let context = opts.context;
    let d = LineDiff::new(old, new, opts.whitespace);
    let changes: Vec<_> = d.hunks().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < changes.len() {
        // join changes whose context would touch
        let mut j = i;
        while j + 1 < changes.len()
            && changes[j + 1].before.start - changes[j].before.end <= context.saturating_mul(2)
        {
            j += 1;
        }
        let (first, last) = (&changes[i], &changes[j]);
        let b_start = first.before.start.saturating_sub(context);
        let b_end = last.before.end.saturating_add(context).min(d.before.len() as u32);
        let a_start = first.after.start - (first.before.start - b_start);
        let a_end = last.after.end + (b_end - last.before.end);
        let _ =
            write!(out, "@@ -{} +{} @@", range(b_start, b_end - b_start), range(a_start, a_end - a_start));
        if let Some(f) = funcname(&d.before[..b_start as usize]) {
            out.push(' ');
            out.push_str(&f);
        }
        out.push('\n');
        // the context between two places, given in both versions
        let context = |out: &mut String, old: std::ops::Range<u32>, new: std::ops::Range<u32>| {
            for (o, n) in old.zip(new) {
                let (o, n) = (d.before[o as usize], d.after[n as usize]);
                if opts.both_contexts && o != n {
                    out.push('<');
                    push_line(out, ' ', o);
                }
                push_line(out, ' ', n);
            }
        };
        let (mut old, mut new) = (b_start, a_start);
        for h in &changes[i..=j] {
            context(&mut out, old..h.before.start, new..h.after.start);
            for l in &d.before[h.before.start as usize..h.before.end as usize] {
                push_line(&mut out, '-', l);
            }
            for l in &d.after[h.after.start as usize..h.after.end as usize] {
                push_line(&mut out, '+', l);
            }
            (old, new) = (h.before.end, h.after.end);
        }
        context(&mut out, old..b_end, new..a_end);
        i = j + 1;
    }
    out
}

/// A hunk range: `start,len` from 1, git style (`,1` left out; an empty
/// range starts at the line before it).
fn range(start: u32, len: u32) -> String {
    match len {
        0 => format!("{start},0"),
        1 => format!("{}", start + 1),
        n => format!("{},{n}", start + 1),
    }
}

fn push_line(out: &mut String, sign: char, line: &[u8]) {
    out.push(sign);
    out.push_str(&String::from_utf8_lossy(text(line)));
    out.push('\n');
    if !line.ends_with(b"\n") {
        out.push_str("\\ No newline at end of file\n");
    }
}

/// Git's default hunk header: the last line before the hunk that starts with
/// a letter, `_` or `$`, cut to 80 bytes.
fn funcname(before: &[&[u8]]) -> Option<String> {
    let line = before
        .iter()
        .rev()
        .find(|l| l.first().is_some_and(|&c| c.is_ascii_alphabetic() || c == b'_' || c == b'$'))?;
    let mut t = text(line);
    t = &t[..t.len().min(80)];
    Some(String::from_utf8_lossy(t).trim_end().to_string())
}

/// Byte ranges of a line.
pub type Ranges = Vec<std::ops::Range<usize>>;

/// Runs of lines bigger than this, on either side, are not diffed word by
/// word: all their words are taken for changed.
const MAX_WORDS_RUN: usize = 16 * 1024;

/// The words of `line`, as byte ranges: runs of letters, digits and `_`,
/// or any other character that is not whitespace on its own. Git's
/// `--word-diff-regex='[[:alnum:]_]+|[^[:space:]]'`.
fn words(line: &str) -> Ranges {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = Vec::new();
    let mut chars = line.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        let mut end = i + c.len_utf8();
        if word(c) {
            while let Some(&(j, d)) = chars.peek().filter(|&&(_, d)| word(d)) {
                end = j + d.len_utf8();
                chars.next();
            }
        }
        out.push(i..end);
    }
    out
}

/// What a part of a line of a word diff is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Word {
    Same,
    /// `[-removed-]`.
    Removed,
    /// `{+added+}`.
    Added,
}

/// A line of a word diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WordLine<'a> {
    /// A line of the unified diff kept as it is: a header, or a line of a
    /// merge's combined diff.
    Kept(&'a str),
    /// A line of text, in parts. `removed`: it ends where a removed line
    /// ends, not a line of the new version: removed words only.
    Words { parts: Vec<(Word, String)>, removed: bool },
}

/// The unified diff `diff` as `git diff --word-diff` writes it: context
/// lines lose their marker column, and each run of removed and added
/// lines between them becomes the new text with the removed words and the
/// added ones in place. Words are those of
/// `--word-diff-regex='[[:alnum:]_]+|[^[:space:]]'`. Combined diffs are
/// kept as they are. Unlike git, a run over `MAX_WORDS_RUN` on either side
/// is not diffed word by word, to keep the screen responsive: it shows as
/// all its removed text, then all its added text.
pub fn word_diff(diff: &str) -> Vec<WordLine<'_>> {
    let mut out = Vec::new();
    let (mut old, mut new) = (Vec::new(), Vec::new());
    let flush = |out: &mut Vec<WordLine>, old: &mut Vec<&str>, new: &mut Vec<&str>| {
        if !old.is_empty() || !new.is_empty() {
            out.extend(
                word_run(old, new).into_iter().map(|(parts, removed)| WordLine::Words { parts, removed }),
            );
            old.clear();
            new.clear();
        }
    };
    let mut in_hunk = false;
    for line in diff.lines() {
        if in_hunk {
            match line.as_bytes().first() {
                Some(b'-') => old.push(&line[1..]),
                Some(b'+') => new.push(&line[1..]),
                Some(b'\\') => {} // \ No newline at end of file
                Some(b' ') => {
                    flush(&mut out, &mut old, &mut new);
                    let text = &line[1..];
                    let parts = if text.is_empty() { vec![] } else { vec![(Word::Same, text.into())] };
                    out.push(WordLine::Words { parts, removed: false });
                }
                _ => in_hunk = false,
            }
            if in_hunk {
                continue;
            }
        }
        flush(&mut out, &mut old, &mut new);
        in_hunk = line.starts_with("@@ ");
        out.push(WordLine::Kept(line));
    }
    flush(&mut out, &mut old, &mut new);
    out
}

/// The lines of the word diff of a run of removed lines `old` and the
/// added lines `new` after them, the way git writes it: the text of `new`
/// with each change put where it is, removed words before added ones,
/// each part cut at line ends. The lines of a run are one stream of
/// words, so a removed line can end up in the middle of an added one.
/// With each line, whether it ends a removed line rather than a new one.
fn word_run(old: &[&str], new: &[&str]) -> Vec<(Parts, bool)> {
    let (minus, plus) = (join_lines(old), join_lines(new));
    let changes = word_changes(&minus, &plus);
    mark_words(&plus, changes.into_iter().map(|(removed, added)| (&minus[removed], added)), Word::Added)
}

/// The lines of `text`, which ends with a line end, in parts: each of the
/// `changes` is the removed text to put before a range of it, and that range
/// is marked as `kind`. With each line, whether it ends a removed line.
fn mark_words<'a>(
    text: &str,
    changes: impl IntoIterator<Item = (&'a str, std::ops::Range<usize>)>,
    kind: Word,
) -> Vec<(Parts, bool)> {
    let mut lines = vec![(Vec::new(), false)];
    let mut write = |kind: Word, text: &str| {
        for (i, piece) in text.split('\n').enumerate() {
            if i > 0 {
                // the line end written is a removed one or a new one
                lines.last_mut().expect("never empty").1 = kind == Word::Removed;
                lines.push((Vec::new(), false));
            }
            if !piece.is_empty() {
                lines.last_mut().expect("never empty").0.push((kind, piece.to_string()));
            }
        }
    };
    let mut at = 0;
    for (removed, range) in changes {
        write(Word::Same, &text[at..range.start]);
        write(Word::Removed, removed);
        write(kind, &text[range.clone()]);
        at = range.end;
    }
    write(Word::Same, &text[at..]);
    // the text ends with a line end: nothing after it
    lines.pop();
    lines
}

/// `lines` as one text, each with its line end.
fn join_lines(lines: &[&str]) -> String {
    lines.iter().map(|l| format!("{l}\n")).collect()
}

/// The changes from `minus` to `plus` word by word: the bytes removed from
/// one and those added to the other, either of which can be empty. Texts
/// over `MAX_WORDS_RUN` are changed as a whole.
fn word_changes(minus: &str, plus: &str) -> Vec<(std::ops::Range<usize>, std::ops::Range<usize>)> {
    if plus.is_empty() || minus.len() > MAX_WORDS_RUN || plus.len() > MAX_WORDS_RUN {
        return vec![(0..minus.len(), 0..plus.len())];
    }
    let (a, b) = (words(minus), words(plus));
    let mut input = InternedInput::default();
    input.update_before(a.iter().map(|r| &minus[r.clone()]));
    input.update_after(b.iter().map(|r| &plus[r.clone()]));
    let mut diff = Diff::compute(Algorithm::Myers, &input);
    // ambiguous changes slide down, as git places them
    diff.postprocess_no_heuristic(&input);
    // where the words are, or the end of the word before
    let bytes = |words: &Ranges, r: std::ops::Range<u32>| match (r.start as usize, r.end as usize) {
        (0, 0) => 0..0,
        (s, e) if s == e => words[s - 1].end..words[s - 1].end,
        (s, e) => words[s].start..words[e - 1].end,
    };
    diff.hunks().map(|h| (bytes(&a, h.before), bytes(&b, h.after))).collect()
}

/// A line of text in parts, changed or not.
pub type Parts = Vec<(Word, String)>;

/// The removed lines `old` and the added lines `new` after them, each line
/// in parts: the words of [`word_diff`] marked in the text they are from.
pub fn word_sides(old: &[&str], new: &[&str]) -> (Vec<Parts>, Vec<Parts>) {
    let (minus, plus) = (join_lines(old), join_lines(new));
    let (removed, added): (Ranges, Ranges) = word_changes(&minus, &plus).into_iter().unzip();
    let side = |text: &str, changed: Ranges, kind: Word| {
        let changes = changed.into_iter().map(|r| ("", r));
        mark_words(text, changes, kind).into_iter().map(|(parts, _)| parts).collect()
    };
    (side(&minus, removed, Word::Removed), side(&plus, added, Word::Added))
}

/// Whether an added or removed line of the diff of `old` and `new` matches
/// `re` (`git log -G`). `re` must be built multi-line, so that a blob without
/// a match on any line rules out the diff before it is computed.
pub fn pickaxe(old: &[u8], new: &[u8], re: &regex::bytes::Regex) -> bool {
    if !re.is_match(old) && !re.is_match(new) {
        return false;
    }
    if is_binary(old) || is_binary(new) {
        return false;
    }
    let d = LineDiff::new(old, new, Whitespace::Show);
    let hit = |ls: &[&[u8]]| ls.iter().any(|l| re.is_match(text(l)));
    d.hunks().any(|h| {
        hit(&d.before[h.before.start as usize..h.before.end as usize])
            || hit(&d.after[h.after.start as usize..h.after.end as usize])
    })
}

/// A file changed between two trees.
#[derive(Debug, Clone)]
pub struct TreeChange {
    pub status: char,
    pub path: String,
    /// The source of a rename.
    pub old_path: Option<String>,
    pub old: Option<(ObjectId, EntryMode)>,
    pub new: Option<(ObjectId, EntryMode)>,
}

impl TreeChange {
    pub fn file(&self) -> FileChange {
        FileChange { status: self.status, path: self.path.clone(), old: self.old_path.clone() }
    }
}

/// Reusable state for tree diffs: one per thread.
pub struct Differ {
    cache: gix::diff::blob::Platform,
    state: gix::diff::tree::State,
}

impl Differ {
    pub fn new(repo: &gix::Repository) -> Result<Self> {
        Ok(Differ {
            cache: repo.diff_resource_cache_for_tree_diff().map_err(err)?,
            state: Default::default(),
        })
    }

    /// Files differing between trees `old` and `new` (`None`: empty), with
    /// renames paired as `git diff -M` does. Sorted by path.
    pub fn changes(
        &mut self,
        repo: &gix::Repository,
        old: Option<ObjectId>,
        new: Option<ObjectId>,
        renames: bool,
    ) -> Result<Vec<TreeChange>> {
        let data = |id: Option<ObjectId>| -> Result<Vec<u8>> {
            match id {
                Some(id) => Ok(repo.find_tree(id).map_err(err)?.detach().data),
                None => Ok(Vec::new()),
            }
        };
        let (a, b) = (data(old)?, data(new)?);
        let mut out = Vec::new();
        let options = gix::diff::tree_with_rewrites::Options {
            location: Some(gix::diff::tree::recorder::Location::Path),
            rewrites: renames.then(gix::diff::Rewrites::default),
        };
        self.cache.clear_resource_cache_keep_allocation();
        gix::diff::tree_with_rewrites(
            gix::objs::TreeRefIter::from_bytes(&a, repo.object_hash()),
            gix::objs::TreeRefIter::from_bytes(&b, repo.object_hash()),
            &mut self.cache,
            &mut self.state,
            &repo.objects,
            |c| {
                use gix::diff::tree_with_rewrites::ChangeRef as C;
                let s = |p: &gix::bstr::BStr| p.to_str_lossy().into_owned();
                let change = match c {
                    C::Addition { location, entry_mode, id, .. } => TreeChange {
                        status: 'A',
                        path: s(location),
                        old_path: None,
                        old: None,
                        new: Some((id, entry_mode)),
                    },
                    C::Deletion { location, entry_mode, id, .. } => TreeChange {
                        status: 'D',
                        path: s(location),
                        old_path: None,
                        old: Some((id, entry_mode)),
                        new: None,
                    },
                    C::Modification { location, previous_entry_mode, previous_id, entry_mode, id } => {
                        TreeChange {
                            status: modified(previous_entry_mode, entry_mode),
                            path: s(location),
                            old_path: None,
                            old: Some((previous_id, previous_entry_mode)),
                            new: Some((id, entry_mode)),
                        }
                    }
                    C::Rewrite {
                        source_location,
                        source_entry_mode,
                        source_id,
                        entry_mode,
                        id,
                        location,
                        copy,
                        ..
                    } => TreeChange {
                        status: if copy { 'C' } else { 'R' },
                        path: s(location),
                        old_path: Some(s(source_location)),
                        old: Some((source_id, source_entry_mode)),
                        new: Some((id, entry_mode)),
                    },
                };
                let is_tree = |e: Option<(ObjectId, EntryMode)>| e.is_some_and(|(_, m)| m.is_tree());
                if !is_tree(change.old) && !is_tree(change.new) {
                    out.push(change);
                }
                Ok(std::ops::ControlFlow::Continue(()))
            },
            options,
        )
        .map_err(err)?;
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }
}

/// Bytes git diffs for an entry: a submodule is the line naming its commit.
pub fn entry_data(repo: &gix::Repository, id: ObjectId, mode: EntryMode) -> Result<Vec<u8>> {
    if mode.is_commit() {
        return Ok(format!("Subproject commit {id}\n").into_bytes());
    }
    Ok(repo.find_blob(id).map_err(err)?.detach().data)
}

pub fn mode_number(mode: EntryMode) -> u32 {
    u32::from(mode.value())
}

/// The status of an entry that is on both sides and differs, as git gives
/// it: `T` when its type changed (a file, a symbolic link, a submodule),
/// `M` otherwise. A file made executable is still a file.
pub fn modified(old: EntryMode, new: EntryMode) -> char {
    const TYPE: u32 = 0o170000;
    if mode_number(old) & TYPE == mode_number(new) & TYPE { 'M' } else { 'T' }
}

pub fn write_change(
    out: &mut String,
    repo: &gix::Repository,
    c: &TreeChange,
    opts: DiffOptions,
    abbrev: usize,
) -> Result<()> {
    let old_data = c.old.map(|(id, m)| entry_data(repo, id, m)).transpose()?;
    let new_data = c.new.map(|(id, m)| entry_data(repo, id, m)).transpose()?;
    let old_path = c.old_path.as_deref().unwrap_or(&c.path);
    let old = c.old.zip(old_data.as_deref()).map(|((id, m), data)| Version {
        path: old_path,
        mode: mode_number(m),
        id,
        data,
    });
    let new = c.new.zip(new_data.as_deref()).map(|((id, m), data)| Version {
        path: &c.path,
        mode: mode_number(m),
        id,
        data,
    });
    write_file(out, old.as_ref(), new.as_ref(), opts, abbrev);
    Ok(())
}

/// Whether a tree change has an added or removed line matching `re`.
pub fn change_matches(repo: &gix::Repository, c: &TreeChange, re: &regex::bytes::Regex) -> Result<bool> {
    let blob = |e: Option<(ObjectId, EntryMode)>| -> Result<Vec<u8>> {
        match e {
            Some((id, m)) if m.is_blob_or_symlink() => Ok(repo.find_blob(id).map_err(err)?.detach().data),
            _ => Ok(Vec::new()),
        }
    };
    Ok(pickaxe(&blob(c.old)?, &blob(c.new)?, re))
}

/// Build the regex of a `-G` search: extended syntax, line by line.
pub fn pickaxe_regex(pattern: &str, ignore_case: bool) -> Result<regex::bytes::Regex> {
    regex::bytes::RegexBuilder::new(pattern)
        .multi_line(true)
        .case_insensitive(ignore_case)
        .build()
        .map_err(|e| Error(format!("invalid regex `{pattern}`: {}", first_line(&e.to_string()))))
}

fn first_line(s: &str) -> &str {
    s.lines().last().unwrap_or(s).trim_start_matches("error: ")
}

pub(crate) fn err(e: impl std::fmt::Display) -> Error {
    Error(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHOW: DiffOptions = DiffOptions { whitespace: Whitespace::Show, context: 3, both_contexts: false };
    const IGNORE: DiffOptions =
        DiffOptions { whitespace: Whitespace::Ignore, context: 3, both_contexts: false };

    fn id(n: u8) -> ObjectId {
        ObjectId::from_bytes_or_panic(&[n; 20])
    }

    fn file<'a>(path: &'a str, n: u8, data: &'a str) -> Version<'a> {
        Version { path, mode: 0o100644, id: id(n), data: data.as_bytes() }
    }

    #[test]
    fn only_a_change_of_type_is_a_type_change() {
        use gix::objs::tree::EntryKind::{Blob, BlobExecutable, Commit, Link};
        let status = |old: gix::objs::tree::EntryKind, new: gix::objs::tree::EntryKind| {
            modified(EntryMode::from(old), EntryMode::from(new))
        };
        assert_eq!(status(Blob, Blob), 'M');
        assert_eq!(status(Blob, BlobExecutable), 'M');
        assert_eq!(status(BlobExecutable, Blob), 'M');
        assert_eq!(status(Blob, Link), 'T');
        assert_eq!(status(Link, BlobExecutable), 'T');
        assert_eq!(status(Blob, Commit), 'T');
        assert_eq!(status(Commit, Commit), 'M');
    }

    #[test]
    fn modification_is_written_like_git_diff() {
        let mut out = String::new();
        let old = file("src/a.rs", 1, "fn a() {\n    1\n}\n");
        let new = file("src/a.rs", 2, "fn a() {\n    2\n}\n");
        write_file(&mut out, Some(&old), Some(&new), SHOW, 7);
        assert_eq!(
            out,
            "diff --git a/src/a.rs b/src/a.rs\nindex 0101010..0202020 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n\
             @@ -1,3 +1,3 @@\n fn a() {\n-    1\n+    2\n }\n"
        );
    }

    #[test]
    fn added_and_deleted_files_use_dev_null() {
        let mut out = String::new();
        write_file(&mut out, None, Some(&file("n", 1, "x\n")), SHOW, 7);
        assert_eq!(
            out,
            "diff --git a/n b/n\nnew file mode 100644\nindex 0000000..0101010\n--- /dev/null\n+++ b/n\n@@ -0,0 +1 @@\n+x\n"
        );
        let mut out = String::new();
        write_file(&mut out, Some(&file("d", 1, "x\ny\n")), None, SHOW, 7);
        assert!(out.contains("deleted file mode 100644\n"), "{out}");
        assert!(out.ends_with("--- a/d\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-x\n-y\n"), "{out}");
    }

    #[test]
    fn a_missing_final_newline_is_marked() {
        let out = unified(b"a\nb", b"a\nc", SHOW);
        assert_eq!(
            out,
            "@@ -1,2 +1,2 @@\n a\n-b\n\\ No newline at end of file\n+c\n\\ No newline at end of file\n"
        );
    }

    #[test]
    fn far_apart_changes_make_separate_hunks_with_a_function_header() {
        let old: String = (1..=20).map(|i| format!("l{i}\n")).collect();
        let new = old.replace("l2\n", "L2\n").replace("l18\n", "L18\n");
        let out = unified(old.as_bytes(), new.as_bytes(), SHOW);
        let headers: Vec<&str> = out.lines().filter(|l| l.starts_with("@@")).collect();
        assert_eq!(headers, ["@@ -1,5 +1,5 @@", "@@ -15,6 +15,6 @@ l14"]);
        let near = old.replace("l2\n", "L2\n").replace("l8\n", "L8\n");
        assert_eq!(unified(old.as_bytes(), near.as_bytes(), SHOW).matches("@@ -").count(), 1);
    }

    #[test]
    fn whitespace_only_changes_vanish_when_ignored() {
        let (old, new) = ("fn a() {}\nx\n", "fn a()   {}\nx\n");
        assert!(!unified(old.as_bytes(), new.as_bytes(), SHOW).is_empty());
        assert!(unified(old.as_bytes(), new.as_bytes(), IGNORE).is_empty());
        let mut out = String::new();
        write_file(&mut out, Some(&file("a", 1, old)), Some(&file("a", 2, new)), IGNORE, 7);
        assert_eq!(out, "", "nothing at all for that file");
    }

    #[test]
    fn renames_and_binaries_have_their_headers() {
        let mut out = String::new();
        write_file(&mut out, Some(&file("a", 1, "x\n")), Some(&file("b", 1, "x\n")), SHOW, 7);
        assert_eq!(out, "diff --git a/a b/b\nrename from a\nrename to b\n");
        let mut out = String::new();
        let bin = Version { path: "p.bin", mode: 0o100644, id: id(2), data: b"\0\x01" };
        write_file(&mut out, Some(&file("p.bin", 1, "x")), Some(&bin), SHOW, 7);
        assert!(out.ends_with("Binary files a/p.bin and b/p.bin differ\n"), "{out}");
    }

    #[test]
    fn words_are_identifiers_or_single_symbols() {
        let line = "  a_1(é, x)->y ";
        let w: Vec<&str> = words(line).into_iter().map(|r| &line[r]).collect();
        assert_eq!(w, ["a_1", "(", "é", ",", "x", ")", "-", ">", "y"]);
    }

    /// A word diff written out as git writes it, `[-removed-]{+added+}`.
    fn plain(lines: &[WordLine]) -> Vec<String> {
        lines
            .iter()
            .map(|l| match l {
                WordLine::Kept(l) => l.to_string(),
                WordLine::Words { parts, .. } => parts
                    .iter()
                    .map(|(kind, t)| match kind {
                        Word::Same => t.clone(),
                        Word::Removed => format!("[-{t}-]"),
                        Word::Added => format!("{{+{t}+}}"),
                    })
                    .collect(),
            })
            .collect()
    }

    #[test]
    fn word_diffs_are_written_like_git_word_diff() {
        let diff = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,4 +1,4 @@\n ctx\n-let timeout = from_secs(5);\n+let timeout = from_millis(500);\n \n-gone\n";
        assert_eq!(
            plain(&word_diff(diff)),
            [
                "diff --git a/f b/f",
                "--- a/f",
                "+++ b/f",
                "@@ -1,4 +1,4 @@",
                "ctx",
                "let timeout = [-from_secs-]{+from_millis+}([-5-]{+500+});",
                "",
                "[-gone-]",
            ]
        );
        let diff = "@@ -1 +1 @@\n-a b c d\n+a X Y d\n";
        assert_eq!(plain(&word_diff(diff))[1], "a [-b c-]{+X Y+} d", "neighbouring words make one change");
        let diff = "@@ -1 +1,2 @@\n-x\n+x\n+    added(1);\n";
        assert_eq!(plain(&word_diff(diff))[1..], ["x", "    {+added(1);+}"], "indent kept as it is");
        let cc = "@@@ -1 -1 +1 @@@\n- a\n++b\n";
        assert!(word_diff(cc).iter().all(|l| matches!(l, WordLine::Kept(_))), "combined diffs kept");
    }

    #[test]
    fn runs_too_big_show_whole_removed_then_added() {
        let big = "x ".repeat(MAX_WORDS_RUN / 2 + 1);
        let diff = format!("@@ -1,2 +1,2 @@\n-{big}\n-b\n+{big}\n+c\n");
        let removed = |t: &str| WordLine::Words { parts: vec![(Word::Removed, t.into())], removed: true };
        let added = |t: &str| WordLine::Words { parts: vec![(Word::Added, t.into())], removed: false };
        assert_eq!(word_diff(&diff)[1..], [removed(&big), removed("b"), added(&big), added("c")]);
    }

    #[test]
    fn both_contexts_are_written_where_they_differ() {
        let both = |old: &str, new: &str| {
            unified(old.as_bytes(), new.as_bytes(), DiffOptions { both_contexts: true, ..IGNORE })
        };
        assert_eq!(
            both("  a\nb\n-c\nd\n", "a\nb\n+c\nd"),
            "@@ -1,4 +1,4 @@\n<   a\n a\n b\n--c\n++c\n< d\n d\n\\ No newline at end of file\n"
        );
        assert_eq!(
            both("a\n d", "b\nd\n"),
            "@@ -1,2 +1,2 @@\n-a\n+b\n<  d\n\\ No newline at end of file\n d\n"
        );
    }

    #[test]
    fn word_sides_keep_the_text_of_each_side() {
        let part = |kind, text: &str| (kind, text.to_string());
        let (same, del, add) =
            (|t| part(Word::Same, t), |t| part(Word::Removed, t), |t| part(Word::Added, t));
        // spaces are those of the side, and an empty line stays one
        assert_eq!(
            word_sides(&["a  red fox", "", "ran"], &["a blue fox", "ran far"]),
            (
                vec![vec![same("a  "), del("red"), same(" fox")], vec![], vec![same("ran")]],
                vec![vec![same("a "), add("blue"), same(" fox")], vec![same("ran "), add("far")]],
            )
        );
        assert_eq!(word_sides(&["gone", "too"], &[]), (vec![vec![del("gone")], vec![del("too")]], vec![]));
        assert_eq!(word_sides(&[], &["new"]), (vec![], vec![vec![add("new")]]));
        // too long to match words: changed as a whole
        let long = "x ".repeat(MAX_WORDS_RUN);
        assert_eq!(word_sides(&[&long], &["x"]), (vec![vec![del(&long)]], vec![vec![add("x")]]));
    }

    #[test]
    fn word_diffs_follow_text_wrapped_anew() {
        let diff = "@@ -1,3 +1,3 @@\n-The quick brown fox jumps over the dog\n-and runs back to the barn, at noon\n-every day.\n+A quick fox jumps over, at\n+noon every day. Cows in the\n+barn sleep all day long.\n";
        assert_eq!(
            plain(&word_diff(diff))[1..],
            [
                "[-The-]{+A+} quick[-brown-] fox jumps over[-the dog-]",
                "[-and runs back to the barn-], at",
                "noon every day. {+Cows in the+}",
                "{+barn sleep all day long.+}",
            ]
        );
        let diff = "@@ -1,2 +1 @@\n-a b\n-c\n+a c\n";
        assert_eq!(plain(&word_diff(diff))[1..], ["a[-b-] c"], "removed lines join the text around them");
    }

    #[test]
    fn pickaxe_looks_at_changed_lines_only() {
        let re = pickaxe_regex("needle", false).unwrap();
        assert!(pickaxe(b"a\n", b"a\nneedle\n", &re));
        assert!(pickaxe(b"needle\n", b"", &re));
        assert!(!pickaxe(b"needle\na\n", b"needle\nb\n", &re), "only in context");
        assert!(!pickaxe(b"a\n", b"b\n", &re));
        let re = pickaxe_regex("^fn (a|b)$", true).unwrap();
        assert!(pickaxe(b"", b"x\nFN B\n", &re), "anchors are per line, case ignored");
        assert!(pickaxe_regex("(", false).is_err());
    }
}
