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
        let mut pos = b_start;
        for h in &changes[i..=j] {
            for l in &d.before[pos as usize..h.before.start as usize] {
                push_line(&mut out, ' ', l);
            }
            for l in &d.before[h.before.start as usize..h.before.end as usize] {
                push_line(&mut out, '-', l);
            }
            for l in &d.after[h.after.start as usize..h.after.end as usize] {
                push_line(&mut out, '+', l);
            }
            pos = h.before.end;
        }
        for l in &d.before[pos as usize..b_end as usize] {
            push_line(&mut out, ' ', l);
        }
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

/// Lines longer than this are not diffed word by word.
const MAX_WORDS_LINE: usize = 2000;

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

/// The changed parts of a removed line `old` and the added line `new` that
/// replaced it, as byte ranges, the way `git diff --word-diff` groups them:
/// each from the first word of a change to its last, whitespace between
/// included. `None` when no word is left the same (the whole line
/// changed), or for lines too long to diff.
pub fn changed_words(old: &str, new: &str) -> Option<(Ranges, Ranges)> {
    if old.len() > MAX_WORDS_LINE || new.len() > MAX_WORDS_LINE {
        return None;
    }
    let (a, b) = (words(old), words(new));
    let mut interner = Interner::new(a.len() + b.len());
    let ta: Vec<_> = a.iter().map(|r| interner.intern(&old[r.clone()])).collect();
    let tb: Vec<_> = b.iter().map(|r| interner.intern(&new[r.clone()])).collect();
    let mut diff = Diff::default();
    diff.compute_with(Algorithm::Myers, &ta, &tb, interner.num_tokens());
    let span = |w: &[std::ops::Range<usize>], r: std::ops::Range<u32>| {
        (!r.is_empty()).then(|| w[r.start as usize].start..w[r.end as usize - 1].end)
    };
    let (mut removed, mut added) = (Vec::new(), Vec::new());
    let mut changed = (0, 0);
    for h in diff.hunks() {
        changed.0 += h.before.len();
        changed.1 += h.after.len();
        removed.extend(span(&a, h.before));
        added.extend(span(&b, h.after));
    }
    let unchanged = changed.0 < a.len() || changed.1 < b.len();
    (unchanged && changed != (0, 0)).then_some((removed, added))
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
                            status: if previous_entry_mode.kind() == entry_mode.kind() { 'M' } else { 'T' },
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

    const SHOW: DiffOptions = DiffOptions { whitespace: Whitespace::Show, context: 3 };
    const IGNORE: DiffOptions = DiffOptions { whitespace: Whitespace::Ignore, context: 3 };

    fn id(n: u8) -> ObjectId {
        ObjectId::from_bytes_or_panic(&[n; 20])
    }

    fn file<'a>(path: &'a str, n: u8, data: &'a str) -> Version<'a> {
        Version { path, mode: 0o100644, id: id(n), data: data.as_bytes() }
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

    #[test]
    fn changed_words_are_grouped_like_git_word_diff() {
        let old = "    let timeout = Duration::from_secs(5);";
        let new = "    let timeout = Duration::from_millis(500);";
        let (removed, added) = changed_words(old, new).unwrap();
        let text = |l: &str, rs: Vec<std::ops::Range<usize>>| {
            rs.into_iter().map(|r| l[r].to_string()).collect::<Vec<_>>()
        };
        assert_eq!(text(old, removed), ["from_secs", "5"]);
        assert_eq!(text(new, added), ["from_millis", "500"]);
        let (removed, added) = changed_words("a b c d", "a X Y d").unwrap();
        assert_eq!(text("a b c d", removed), ["b c"], "neighbouring words make one change");
        assert_eq!(text("a X Y d", added), ["X Y"]);
        assert_eq!(changed_words("one two", "three four"), None, "nothing in common");
        assert_eq!(changed_words("a  b", "a b"), None, "only whitespace");
        assert_eq!(changed_words(&"x ".repeat(2000), "x"), None, "too long");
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
