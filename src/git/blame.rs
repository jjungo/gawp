//! Who last changed each line of a file, at a commit or in the working tree.

use std::collections::HashMap;

use gix::ObjectId;
use gix::bstr::ByteSlice;

use super::diff::{self, Differ, err};
use super::status::{tree_entry, worktree_file};
use super::{Blame, BlameLine, BlameOrigin, Error, Result, UNCOMMITTED, Whitespace, log};

/// Blame `path` at commit `rev`, or in the working tree (`None`: lines not
/// committed yet have hash `UNCOMMITTED`).
pub fn blame(repo: &gix::Repository, rev: Option<ObjectId>, path: &str) -> Result<Blame> {
    let head = match rev {
        Some(id) => Some(id),
        None => repo.head_id().ok().map(|id| id.detach()),
    };
    let committed: Option<(Blame, Vec<u8>)> = match head {
        Some(id) => {
            let tree = repo.find_commit(id).map_err(err)?.tree_id().map_err(err)?.detach();
            match tree_entry(repo, tree, path)? {
                Some(_) => Some(committed(repo, id, path)?),
                None if rev.is_some() => return Err(Error(format!("no such path {path} in {id}"))),
                None => None,
            }
        }
        None => None,
    };
    if rev.is_some() {
        return committed.map(|(b, _)| b).ok_or_else(|| Error(format!("no such path {path}")));
    }
    let Some((data, _)) = worktree_file(repo, path)? else {
        return committed.map(|(b, _)| b).ok_or_else(|| Error(format!("no such path {path}")));
    };
    let (blame, blob) = committed.unwrap_or_default();
    Ok(onto_worktree(blame, &blob, path, &data))
}

/// Blame of the committed file, origin by origin, and the file.
fn committed(repo: &gix::Repository, id: ObjectId, path: &str) -> Result<(Blame, Vec<u8>)> {
    let outcome = repo
        .blame_file(
            path.as_bytes().as_bstr(),
            id,
            gix::repository::blame_file::Options {
                rewrites: Some(gix::diff::Rewrites::default()),
                ..Default::default()
            },
        )
        .map_err(err)?;
    let text = diff::lines(&outcome.blob);
    let mut blame = Blame::default();
    let mut origins: HashMap<(ObjectId, String), usize> = HashMap::new();
    let mut differ = Differ::new(repo)?;
    let mut entries = outcome.entries;
    entries.sort_by_key(|e| e.start_in_blamed_file);
    for e in entries {
        let name =
            e.source_file_name.as_ref().map_or_else(|| path.to_string(), |n| n.to_str_lossy().into_owned());
        let key = (e.commit_id, name.clone());
        let origin = match origins.get(&key) {
            Some(&o) => o,
            None => {
                blame.origins.push(origin(repo, &mut differ, e.commit_id, &name)?);
                origins.insert(key, blame.origins.len() - 1);
                blame.origins.len() - 1
            }
        };
        for k in 0..e.len.get() {
            let line = text.get((e.start_in_blamed_file + k) as usize).copied().unwrap_or_default();
            blame.lines.push(BlameLine {
                origin,
                orig_line: (e.start_in_source_file + k + 1) as usize,
                text: line_text(line),
            });
        }
    }
    Ok((blame, outcome.blob))
}

fn line_text(line: &[u8]) -> String {
    let t = line.strip_suffix(b"\n").unwrap_or(line);
    String::from_utf8_lossy(t).into_owned()
}

/// Commit `id` as the origin of lines of `path`, with where they were before.
fn origin(repo: &gix::Repository, differ: &mut Differ, id: ObjectId, path: &str) -> Result<BlameOrigin> {
    let commit = repo.find_commit(id).map_err(err)?;
    let c = commit.decode().map_err(err)?;
    let author = c.author().map_err(err)?;
    let parent = c.parents().next();
    let previous = match parent {
        Some(p) => {
            let tree = commit.tree_id().map_err(err)?.detach();
            let ptree = repo.find_commit(p).map_err(err)?.tree_id().map_err(err)?.detach();
            if tree_entry(repo, ptree, path)?.is_some() {
                Some((p.to_string(), path.to_string()))
            } else {
                differ
                    .changes(repo, Some(ptree), Some(tree), true)?
                    .into_iter()
                    .find(|ch| ch.status == 'R' && ch.path == path)
                    .and_then(|ch| ch.old_path)
                    .map(|old| (p.to_string(), old))
            }
        }
        None => None,
    };
    Ok(BlameOrigin {
        hash: id.to_string(),
        author: author.name.to_str_lossy().into_owned(),
        time: author.time().map_err(err)?.seconds,
        summary: log::subject(c.message),
        path: path.to_string(),
        previous,
    })
}

/// Carry the blame of the committed file `blob` over to the working tree's
/// version `data`: lines the working tree added or changed are not committed yet.
fn onto_worktree(committed: Blame, blob: &[u8], path: &str, data: &[u8]) -> Blame {
    let d = diff::LineDiff::new(blob, data, Whitespace::Show);
    let mut blame = Blame { origins: committed.origins, lines: Vec::new() };
    let now =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let mut uncommitted = None;
    let mut pos = 0usize; // next line of the committed file
    let mut push_new = |blame: &mut Blame, i: usize| {
        let origin = *uncommitted.get_or_insert_with(|| {
            blame.origins.push(BlameOrigin {
                hash: UNCOMMITTED.into(),
                author: "Not Committed Yet".into(),
                time: now,
                summary: format!("Version of {path} from {path}"),
                path: path.into(),
                previous: None,
            });
            blame.origins.len() - 1
        });
        blame.lines.push(BlameLine { origin, orig_line: i + 1, text: line_text(d.after[i]) });
    };
    let mut after = 0usize;
    let keep = |blame: &mut Blame, from: usize, to: usize, after: &mut usize| {
        for line in &committed.lines[from..to] {
            let mut line = line.clone();
            line.text = line_text(d.after[*after]);
            blame.lines.push(line);
            *after += 1;
        }
    };
    let hunks: Vec<_> = d.hunks().collect();
    for h in hunks {
        keep(&mut blame, pos, h.before.start as usize, &mut after);
        for i in h.after.start..h.after.end {
            push_new(&mut blame, i as usize);
        }
        after = h.after.end as usize;
        pos = h.before.end as usize;
    }
    keep(&mut blame, pos, committed.lines.len(), &mut after);
    blame
}
