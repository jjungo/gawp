//! Integration tests against real scratch repositories.

use gawp::app::{App, Mode};
use gawp::config::{Config, SETTINGS, Settings};
use gawp::git::{Area, DiffOptions, Git, Head, RefKind, Whitespace};
use gawp::keymap::{Action, Keymap};
use gawp::layout::Layout;
use gawp::list::Field;
use gawp::source::{Item, Kind};
use gawp::theme::Theme;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// A throwaway repository, removed on drop.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("gawp-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let s = Scratch { root };
        s.git(&["init", "-q", "-b", "main"]);
        s
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.root, args)
    }

    fn write(&self, path: &str, content: &str) {
        let p = self.root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    fn commit(&self, msg: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", msg]);
    }

    fn open(&self) -> Git {
        Git::discover(&self.root).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A `git` command that runs in `dir`, whatever repository the environment
/// names: `git rebase -x` and hooks export `GIT_DIR` and the like, which
/// take precedence over the directory. No automatic maintenance: it may go on
/// in the background and change the repository after the command is done.
fn git_command(dir: &Path) -> Command {
    static LOCAL_VARS: OnceLock<Vec<String>> = OnceLock::new();
    let vars = LOCAL_VARS.get_or_init(|| {
        let out = Command::new("git").args(["rev-parse", "--local-env-vars"]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().lines().map(String::from).collect()
    });
    let mut git = Command::new("git");
    git.current_dir(dir).args(["-c", "maintenance.auto=false"]);
    for var in vars {
        git.env_remove(var);
    }
    git
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = git_command(dir)
        .args([
            "-c",
            "user.name=Ada Lovelace",
            "-c",
            "user.email=ada@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// main: add lib.rs → move to src/lib.rs (tag v1) → edit; branch `feature` off v1.
fn history() -> Scratch {
    let s = Scratch::new(&format!("history-{}", rand_suffix()));
    s.write("lib.rs", "fn a() {}\n");
    s.write("README.md", "# demo\n");
    s.commit("Add lib");
    std::fs::create_dir_all(s.root.join("src")).unwrap();
    s.git(&["mv", "lib.rs", "src/lib.rs"]);
    s.commit("Move lib into src");
    s.git(&["tag", "-a", "v1", "-m", "Release v1"]);
    s.git(&["branch", "feature"]);
    s.write("src/lib.rs", "fn a() {}\nfn b() {}\n");
    s.commit("Add b");
    s
}

fn rand_suffix() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
}

/// Every file under `dir` with its content.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(snapshot(&path));
        } else {
            files.insert(path.clone(), std::fs::read(&path).unwrap());
        }
    }
    files
}

#[test]
fn tests_leave_the_repository_named_in_the_environment_alone() {
    let s = history();
    let before = snapshot(&s.root);
    // another test, in a process of its own: the environment is shared by all threads
    let test = "is_ancestor_matches_git_merge_base";
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test])
        .env("GIT_DIR", s.root.join(".git"))
        .output()
        .unwrap();
    assert!(snapshot(&s.root) == before, "{test} wrote to the repository in GIT_DIR");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && stdout.contains("1 passed"), "{stdout}");
}

#[test]
fn graph_lists_commits_newest_first_with_refs() {
    let s = history();
    let g = s.open().graph(&["--all".into()]).unwrap();
    let commits: Vec<_> = g.iter().filter_map(|l| l.commit()).collect();
    let subjects: Vec<&str> = commits.iter().map(|c| c.subject()).collect();
    assert_eq!(subjects, vec!["Add b", "Move lib into src", "Add lib"]);
    assert!(commits[0].refs().contains("HEAD -> main"));
    assert!(commits[1].refs().contains("tag: v1"));
    assert!(commits[1].refs().contains("feature"));
    assert_eq!(commits[0].author(), "Ada Lovelace");
}

/// `history` with tags of every shape: multi-line notes, a tag of a tag, a
/// lightweight tag, a signed tag, tags of a tree (with no tagger, as
/// old tags have) and of a blob.
fn tags() -> Scratch {
    let s = history();
    s.git(&["tag", "-a", "v2", "-m", "Release v2\n\nNotes:\n- added b\n- moved lib"]);
    s.git(&["-c", "advice.nestedTag=false", "tag", "-a", "v1-again", "-m", "Again", "v1"]);
    s.git(&["tag", "light", "HEAD~1"]);
    s.git(&["tag", "-a", "blob", "-m", "The readme", "HEAD:README.md"]);
    let head = s.git(&["rev-parse", "HEAD"]);
    let signed = format!(
        "object {}type commit\ntag signed\ntagger Ada Lovelace <ada@example.invalid> 1700000000 +0200\n\n\
         Signed release\n-----BEGIN PGP SIGNATURE-----\n\nabc\n-----END PGP SIGNATURE-----\n",
        head
    );
    let signed = write_object(&s.root, "tag", signed.as_bytes());
    s.git(&["update-ref", "refs/tags/signed", &signed]);
    let tree = s.git(&["rev-parse", "HEAD^{tree}"]);
    let raw = format!("object {}type tree\ntag tree\n\nThe whole tree.\n", tree);
    let raw = write_object(&s.root, "tag", raw.as_bytes());
    s.git(&["update-ref", "refs/tags/tree", &raw]);
    s
}

#[test]
fn annotated_tags_match_git_cat_file() {
    let s = tags();
    let git = s.open();
    let names = git_lines(&s, &["for-each-ref", "--format=%(refname)", "refs/tags", "refs/heads"]);
    assert_eq!(names.len(), 9, "{names:?}");
    for name in names {
        let tag = git.tag(&name).unwrap();
        if s.git(&["cat-file", "-t", &name]).trim() != "tag" {
            assert_eq!(tag, None, "{name}");
            continue;
        }
        let tag = tag.unwrap_or_else(|| panic!("{name} is an annotated tag"));
        let raw = s.git(&["cat-file", "tag", &name]);
        let (head, body) = raw.split_once("\n\n").unwrap();
        let field = |key: &str| head.lines().find_map(|l| l.strip_prefix(&format!("{key} ")));
        assert_eq!(Some(tag.name.as_str()), field("tag"), "{name}");
        let tagger = field("tagger").map(|t| {
            let (who, _) = t.rsplit_once('>').unwrap();
            let (n, e) = who.split_once(" <").unwrap();
            (n.to_string(), e.to_string())
        });
        assert_eq!(tag.tagger, tagger, "{name}");
        let date = s.git(&["for-each-ref", "--format=%(taggerdate:format:%Y-%m-%d %H:%M)", &name]);
        assert_eq!(tag.date.as_deref().unwrap_or(""), date.trim(), "{name}");
        // git keeps the signature at the end of the message
        let message = body.split("-----BEGIN PGP SIGNATURE-----").next().unwrap().trim_end();
        assert_eq!(tag.message, message, "{name}");
        let peeled = format!("{name}^{{}}");
        assert_eq!(tag.object, s.git(&["rev-parse", &peeled]).trim(), "{name}");
        assert_eq!(tag.kind, s.git(&["cat-file", "-t", &peeled]).trim(), "{name}");
    }
    assert_eq!(git.tag("v1").unwrap(), None, "only full ref names");
    assert_eq!(git.tag("refs/tags/missing").unwrap(), None);
}

/// The text of the rows of the focused level.
fn texts(app: &App) -> Vec<String> {
    app.top().list.rows().iter().map(|r| r.text()).collect()
}

#[test]
fn an_annotated_tag_shows_its_notes_above_its_log() {
    let s = tags();
    let missing = "object 0123456789012345678901234567890123456789\ntype commit\ntag broken\n\nGone.\n";
    let missing = write_object(&s.root, "tag", missing.as_bytes());
    s.git(&["update-ref", "refs/tags/broken", &missing]);
    let mut app = app(&s);
    app.run(Action::GoRefs, 1);

    // the preview shows the notes straight away
    select_ref(&mut app, "v2");
    app.sync_preview();
    settle(&mut app);
    let preview = app.preview.as_ref().expect("a preview of v2");
    let text: Vec<String> = preview.list.rows().iter().map(|r| r.text()).collect();
    assert_eq!(text[0], "tag     v2");
    assert!(text[1].starts_with("tagger  Ada Lovelace <ada@example.invalid>"), "{text:?}");
    assert!(text[2].starts_with("date    "), "{text:?}");
    let notes = ["  Release v2", "  ", "  Notes:", "  - added b", "  - moved lib"];
    assert_eq!(text[4..9], notes.map(String::from), "{text:?}");

    app.run(Action::Open, 1);
    settle(&mut app);
    assert_eq!(app.top().title, "log · v2");
    assert_eq!(commits_shown(&app), 3);
    assert!(matches!(app.top().selected(), Some(Item::Commit(c)) if c.subject() == "Add b"));
    assert!(app.search_choices().contains(&Field::Content));

    // a tag of a tag: its own notes, the log of the commit
    app.run(Action::Back, 1);
    select_ref(&mut app, "v1-again");
    app.run(Action::Open, 1);
    settle(&mut app);
    assert!(texts(&app).contains(&"  Again".to_string()), "{:?}", texts(&app));
    assert_eq!(commits_shown(&app), 2);

    // a signed tag: the notes without the signature
    app.run(Action::Back, 1);
    select_ref(&mut app, "signed");
    app.run(Action::Open, 1);
    settle(&mut app);
    assert!(texts(&app).contains(&"  Signed release".to_string()), "{:?}", texts(&app));
    assert!(!texts(&app).iter().any(|t| t.contains("PGP")), "{:?}", texts(&app));

    // a tag of a tree or blob: the tag, no log, no error
    for (name, kind, notes) in [("tree", "tree", "  The whole tree."), ("blob", "blob", "  The readme")] {
        app.run(Action::Back, 1);
        select_ref(&mut app, name);
        app.run(Action::Open, 1);
        settle(&mut app);
        assert!(app.top().error.is_none(), "{name}: {:?}", app.top().error);
        let text = texts(&app);
        assert!(
            text.iter().any(|t| t.starts_with("object  ") && t.ends_with(&format!("({kind})"))),
            "{text:?}"
        );
        assert!(text.contains(&notes.to_string()), "{text:?}");
        assert_eq!(commits_shown(&app), 0);
        assert!(!app.search_choices().contains(&Field::Content), "no log to search");
        assert_eq!(
            text.iter().any(|t| t.starts_with("tagger")),
            name == "blob",
            "only the tree tag has no tagger"
        );
    }

    // a tag of a missing commit: why the tag can't be read, then the log's error
    app.run(Action::Back, 1);
    select_ref(&mut app, "broken");
    app.run(Action::Open, 1);
    settle(&mut app);
    assert!(app.top().error.is_none(), "{:?}", app.top().error);
    let text = texts(&app);
    assert!(text[0].starts_with("tag     unreadable: "), "{text:?}");
    assert!(text.last().is_some_and(|t| t.starts_with('(')), "the log's error: {text:?}");
    assert_eq!(commits_shown(&app), 0);

    // lightweight tags and branches: the log alone
    for name in ["light", "main"] {
        app.run(Action::Back, 1);
        select_ref(&mut app, name);
        app.run(Action::Open, 1);
        settle(&mut app);
        assert!(matches!(app.top().list.rows()[0].item, Some(Item::Commit(_))), "{name}");
    }
}

#[test]
fn a_relative_directory_gives_an_absolute_root() {
    // the tests run in the crate's directory, a git checkout
    let root = std::fs::canonicalize(env!("CARGO_MANIFEST_DIR")).unwrap();
    for dir in [".", "src"] {
        assert_eq!(Git::discover(Path::new(dir)).unwrap().root(), root, "{dir}");
    }
}

#[test]
fn empty_repository_has_an_empty_graph() {
    let s = Scratch::new(&format!("empty-{}", rand_suffix()));
    for args in [&["--all"][..], &["HEAD"], &["--branches", "--tags", "HEAD"]] {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        assert_eq!(s.open().graph(&args).unwrap(), vec![], "{args:?}");
    }
    assert!(!s.open().has_commits());
}

#[test]
fn commit_files_and_diff() {
    let s = history();
    let git = s.open();
    let (_, files) = git.commit("HEAD~1").unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].status, 'R');
    assert_eq!(files[0].old.as_deref(), Some("lib.rs"));
    let (info, files) = git.commit("HEAD").unwrap();
    let diff = git.commit_diff("HEAD", &files[0], Whitespace::Show).unwrap();
    assert!(diff.contains("+fn b() {}"), "{diff}");
    assert_eq!(info.message, "Add b");
    assert_eq!(info.parents.len(), 1);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "src/lib.rs");
    let (root, files) = git.commit("HEAD~2").unwrap();
    assert!(root.parents.is_empty());
    assert_eq!(files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["README.md", "lib.rs"]);
}

#[test]
fn diffs_that_cannot_be_read_say_why() {
    let s = history();
    let git = s.open();
    let (_, files) = git.commit("HEAD").unwrap();
    let e = git.commit_diff("no-such-rev", &files[0], Whitespace::Show).unwrap_err();
    assert!(e.to_string().contains("no-such-rev"), "{e}");
    assert!(git.compare_diff("HEAD", Some("no-such-rev"), &files[0], Whitespace::Show).is_err());
    assert!(git.pickaxe_diff("no-such-rev", "x", Whitespace::Show).is_err());
    assert!(git.stash_diff("stash@{9}", Whitespace::Show).is_err());
}

#[test]
fn file_history_follows_renames() {
    let s = history();
    let log = s.open().file_log("src/lib.rs").unwrap();
    let names: Vec<(&str, &str)> = log.iter().map(|f| (f.commit.subject(), f.file.path.as_str())).collect();
    assert_eq!(
        names,
        vec![("Add b", "src/lib.rs"), ("Move lib into src", "src/lib.rs"), ("Add lib", "lib.rs")]
    );
}

#[test]
fn compare_revisions_and_worktree() {
    let s = history();
    let git = s.open();
    let files = git.compare_files("v1", Some("main")).unwrap();
    assert_eq!(files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), vec!["src/lib.rs"]);
    s.write("README.md", "# changed\n");
    let files = git.compare_files("HEAD", None).unwrap();
    assert_eq!(files[0].path, "README.md");
    assert!(git.compare_diff("HEAD", None, &files[0], Whitespace::Show).unwrap().contains("+# changed"));
}

/// What `compare_files` found, a line per file as `git diff --name-status`
/// writes them.
fn name_status(files: &[gawp::git::FileChange]) -> Vec<String> {
    files
        .iter()
        .map(|f| match &f.old {
            Some(old) => format!("{}100\t{old}\t{}", f.status, f.path),
            None => format!("{}\t{}", f.status, f.path),
        })
        .collect()
}

#[test]
fn worktree_comparison_matches_git_diff_name_status() {
    let s = Scratch::new(&format!("garden-{}", rand_suffix()));
    s.write("beds/north/herbs/basil.txt", "basil by the wall\n");
    s.write("beds/north/kale.txt", "kale in two rows\n");
    s.write("beds/south/leek.txt", "leeks, earthed up\n");
    s.write("shed/rake.txt", "a rake with twelve teeth\n");
    s.write("shed/spade.txt", "a spade, freshly oiled\n");
    s.write("pond", "still water\n");
    s.write("path.txt", "gravel to the gate\n");
    #[cfg(unix)]
    std::os::unix::fs::symlink("beds/north", s.root.join("gate")).unwrap();
    s.commit("Plant a garden");

    // changed in a nested directory, in the working tree only
    s.write("beds/north/herbs/basil.txt", "basil by the wall, gone to seed\n");
    // staged, then put back as it was: no change
    s.write("beds/south/leek.txt", "leeks, pulled\n");
    s.git(&["add", "beds/south/leek.txt"]);
    s.write("beds/south/leek.txt", "leeks, earthed up\n");
    // added and moved into directories the commit doesn't have
    s.write("barn/hay.txt", "three bales of hay\n");
    std::fs::create_dir_all(s.root.join("barn/loft")).unwrap();
    s.git(&["mv", "shed/rake.txt", "barn/loft/rake.txt"]);
    std::fs::remove_file(s.root.join("shed/spade.txt")).unwrap();
    // a file that became a directory
    s.git(&["rm", "-q", "pond"]);
    s.write("pond/frog.txt", "one green frog\n");
    s.git(&["add", "barn/hay.txt", "pond/frog.txt"]);
    #[cfg(unix)]
    {
        std::fs::remove_file(s.root.join("gate")).unwrap();
        std::os::unix::fs::symlink("beds/south", s.root.join("gate")).unwrap();
        std::fs::remove_file(s.root.join("path.txt")).unwrap();
        std::os::unix::fs::symlink("beds", s.root.join("path.txt")).unwrap();
    }
    s.write("untracked.txt", "nobody added this\n");

    let ours = name_status(&s.open().compare_files("HEAD", None).unwrap());
    let theirs = s.git(&["diff", "--name-status", "-M100%", "HEAD"]);
    assert_eq!(ours, theirs.lines().collect::<Vec<_>>());
    for line in ["A\tbarn/hay.txt", "R100\tshed/rake.txt\tbarn/loft/rake.txt", "D\tpond", "A\tpond/frog.txt"]
    {
        assert!(ours.iter().any(|l| l == line), "no {line:?} in {ours:?}");
    }
    #[cfg(unix)]
    assert!(ours.iter().any(|l| l == "M\tgate") && ours.iter().any(|l| l == "T\tpath.txt"), "{ours:?}");
}

#[test]
fn files_added_in_the_worktree_take_the_deleted_ones_of_the_same_content_in_order() {
    let s = Scratch::new(&format!("twins-{}", rand_suffix()));
    s.write("old/a.txt", "the same seed\n");
    s.write("old/b.txt", "the same seed\n");
    s.write("old/c.txt", "another seed\n");
    s.commit("Sow twins");
    s.git(&["rm", "-q", "-r", "old"]);
    for name in ["x.txt", "y.txt", "z.txt"] {
        s.write(&format!("new/{name}"), "the same seed\n");
    }
    s.git(&["add", "new"]);
    let ours = name_status(&s.open().compare_files("HEAD", None).unwrap());
    assert_eq!(
        ours,
        ["R100\told/a.txt\tnew/x.txt", "R100\told/b.txt\tnew/y.txt", "A\tnew/z.txt", "D\told/c.txt"]
    );
}

#[test]
fn status_reports_every_area() {
    let s = history();
    s.write("README.md", "# staged\n");
    s.git(&["add", "README.md"]);
    s.write("README.md", "# staged then edited\n");
    s.write("new.txt", "hello\n");
    let git = s.open();
    let st = git.status().unwrap();
    let areas: Vec<(Area, &str)> = st.iter().map(|c| (c.area, c.path.as_str())).collect();
    assert!(areas.contains(&(Area::Staged, "README.md")));
    assert!(areas.contains(&(Area::Unstaged, "README.md")));
    assert!(areas.contains(&(Area::Untracked, "new.txt")));
    let untracked = st.iter().find(|c| c.area == Area::Untracked).unwrap();
    assert!(git.status_diff(untracked, Whitespace::Show).unwrap().contains("+hello"));
}

#[test]
fn refs_trees_and_blobs() {
    let s = history();
    let git = s.open();
    let refs = git.refs().unwrap();
    assert!(refs.iter().any(|r| r.kind == RefKind::Local && r.name == "main" && r.head));
    assert!(refs.iter().any(|r| r.kind == RefKind::Local && r.name == "feature"));
    assert!(refs.iter().any(|r| r.kind == RefKind::Tag && r.name == "v1"));

    let root: Vec<String> = git.tree("HEAD", "").unwrap().into_iter().map(|e| e.name).collect();
    assert_eq!(root, vec!["src", "README.md"]);
    let src: Vec<String> = git.tree("HEAD", "src").unwrap().into_iter().map(|e| e.name).collect();
    assert_eq!(src, vec!["lib.rs"]);
    assert_eq!(git.blob("v1", "src/lib.rs").unwrap(), b"fn a() {}\n");
}

#[test]
fn blame_follows_lines_across_renames_and_into_the_worktree() {
    let s = history();
    let git = s.open();
    let b = git.blame(Some("HEAD"), "src/lib.rs").unwrap();
    let who = |b: &gawp::git::Blame, i: usize| {
        let o = &b.origins[b.lines[i].origin];
        (o.summary.clone(), o.path.clone(), b.lines[i].text.clone())
    };
    assert_eq!(who(&b, 0), ("Add lib".into(), "lib.rs".into(), "fn a() {}".into()), "blamed before the move");
    assert_eq!(who(&b, 1), ("Add b".into(), "src/lib.rs".into(), "fn b() {}".into()));
    let added_b = &b.origins[b.lines[1].origin];
    let (parent, path) = added_b.previous.clone().unwrap();
    assert_eq!(path, "src/lib.rs");
    assert_eq!(git.blame(Some(&parent), &path).unwrap().lines.len(), 1);

    s.write("src/lib.rs", "fn a() {}\nfn b() {}\nfn c() {}\n");
    let b = git.blame(None, "src/lib.rs").unwrap();
    assert!(b.origins[b.lines[2].origin].uncommitted());
    assert!(!b.origins[b.lines[1].origin].uncommitted());
    assert!(git.blame(Some("HEAD"), "nope.rs").is_err());
}

#[test]
fn blame_keeps_unchanged_lines_committed_in_the_worktree() {
    let s = Scratch::new(&format!("blame-worktree-{}", rand_suffix()));
    s.write("tail", "a\nno newline at the end");
    std::fs::write(s.root.join("latin1"), b"caf\xe9\nna\xefve\n").unwrap();
    s.commit("Add files");
    let git = s.open();
    for path in ["tail", "latin1"] {
        let b = git.blame(None, path).unwrap();
        assert_eq!(b.lines.len(), 2, "{path}");
        assert!(b.lines.iter().all(|l| !b.origins[l.origin].uncommitted()), "{path}");
    }
}

#[test]
fn a_moved_submodule_is_modified_in_the_worktree() {
    let s = Scratch::new(&format!("submodule-{}", rand_suffix()));
    let sub = s.root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    git_in(&sub, &["init", "-q", "-b", "main"]);
    git_in(&sub, &["commit", "-q", "--allow-empty", "-m", "one"]);
    s.git(&["add", "sub"]);
    s.commit("Add sub");
    git_in(&sub, &["commit", "-q", "--allow-empty", "-m", "two"]);
    let git = s.open();
    let files = git.compare_files("HEAD", None).unwrap();
    assert_eq!(files.iter().map(|f| (f.status, f.path.as_str())).collect::<Vec<_>>(), [('M', "sub")]);
    let diff = git.compare_diff("HEAD", None, &files[0], Whitespace::Show).unwrap();
    let theirs = s.git(&["diff", "--no-color", "HEAD", "--", "sub"]);
    assert_eq!(
        diff.lines().filter(|l| l.starts_with(['-', '+'])).collect::<Vec<_>>(),
        theirs.lines().filter(|l| l.starts_with(['-', '+'])).collect::<Vec<_>>()
    );
    let change = git.status().unwrap().into_iter().find(|c| c.path == "sub").unwrap();
    assert!(git.status_diff(&change, Whitespace::Show).unwrap().contains("+Subproject commit"), "{change:?}");
}

#[test]
fn stashes_and_worktrees() {
    let s = history();
    s.write("README.md", "# wip\n");
    s.git(&["stash", "push", "-q", "-m", "wip readme"]);
    let git = s.open();
    let stashes = git.stashes().unwrap();
    assert_eq!(stashes.len(), 1);
    assert!(stashes[0].subject.contains("wip readme"));
    assert!(git.stash_diff(&stashes[0].name, Whitespace::Show).unwrap().contains("+# wip"));

    let other = s.root.with_extension("wt");
    let _ = std::fs::remove_dir_all(&other);
    s.git(&["worktree", "add", "-q", other.to_str().unwrap(), "feature"]);
    std::fs::write(other.join("README.md"), "# in worktree\n").unwrap();
    let wts = git.worktrees().unwrap();
    assert_eq!(wts.len(), 2);
    assert_eq!(wts[1].branch.as_deref(), Some("feature"));
    let st = git.at(&wts[1].path).unwrap().status().unwrap();
    assert_eq!(st[0].path, "README.md");
    s.git(&["worktree", "remove", "--force", other.to_str().unwrap()]);
    assert!(git.at(&wts[1].path).is_err(), "a removed worktree is not the main one");
}

#[test]
fn reads_git_config_values() {
    let s = history();
    let git = s.open();
    s.git(&["config", "core.editor", "nvim -u NONE"]);
    assert_eq!(git.config("core.editor").as_deref(), Some("nvim -u NONE"));
    assert_eq!(git.config("gawp.unset-key"), None);
}

#[test]
fn gawp_never_writes_to_the_repository() {
    let s = history();
    s.write("README.md", "# dirty\n");
    let index = s.root.join(".git/index");
    let before = std::fs::metadata(&index).unwrap().modified().unwrap();
    let git = s.open();
    let _ = git.status().unwrap();
    let _ = git.head();
    assert_eq!(std::fs::metadata(&index).unwrap().modified().unwrap(), before);
}

/// Pump background loads (logs stream in) until everything has arrived.
fn settle(app: &mut App) {
    let start = std::time::Instant::now();
    while app.stack.iter().chain(app.preview.as_ref()).any(|l| l.loading()) {
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "logs never finished loading");
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.tick();
    }
}

fn app(s: &Scratch) -> App {
    let mut app = App::new(s.open(), Config::default(), Theme::default(), Keymap::default());
    settle(&mut app);
    app
}

#[test]
fn app_drills_from_graph_to_diff_and_back() {
    let s = history();
    let mut app = app(&s);
    assert!(matches!(app.top().kind, Kind::Graph { .. }));
    app.run(Action::Open, 1); // preview the commit
    app.run(Action::Open, 1);
    assert!(matches!(app.top().kind, Kind::Commit { .. }));
    assert!(matches!(app.top().selected(), Some(Item::File { .. })));
    app.run(Action::Open, 1);
    assert!(app.top().is_text());
    app.run(Action::Back, 1);
    app.run(Action::Back, 1);
    assert!(matches!(app.top().kind, Kind::Graph { .. }));
    app.run(Action::Back, 1); // close the preview
    assert!(matches!(app.top().kind, Kind::Graph { .. }));
}

#[test]
fn the_graph_view_opens_its_preview_before_the_commit() {
    let s = history();
    let mut app = app(&s);
    app.sync_preview();
    assert!(!app.shows_preview());
    assert!(app.preview.is_none());
    // l: the commit shows beside the graph
    app.run(Action::Open, 1);
    assert!(matches!(app.top().kind, Kind::Graph { .. }));
    app.sync_preview();
    assert!(matches!(app.preview.as_ref().map(|p| &p.kind), Some(Kind::Commit { .. })));
    // l again: the commit is focused
    app.run(Action::Open, 1);
    assert!(matches!(app.top().kind, Kind::Commit { .. }));
    // h: back to the graph, preview still open
    app.run(Action::Back, 1);
    app.sync_preview();
    assert!(matches!(app.top().kind, Kind::Graph { .. }));
    assert!(app.shows_preview());
    // h: the preview closes, the graph stays focused
    app.run(Action::Back, 1);
    app.sync_preview();
    assert_eq!(app.stack.len(), 2);
    assert!(app.preview.is_none());
}

#[test]
fn app_commands_and_mark_diff() {
    let s = history();
    let mut app = app(&s);
    app.execute("follow src/lib.rs");
    settle(&mut app);
    assert_eq!(app.top().list.len(), 3);
    app.execute("show v1:src/lib.rs");
    assert!(matches!(app.top().kind, Kind::Blob { .. }));
    app.execute("tree feature");
    assert!(matches!(app.top().kind, Kind::Tree { .. }));
    app.execute("search fn b");
    settle(&mut app);
    assert_eq!(app.top().list.rows().iter().filter(|r| r.selectable()).count(), 1);

    app.run(Action::GoGraph, 1);
    settle(&mut app);
    app.run(Action::Down, 2); // "Add lib"
    app.run(Action::Mark, 1);
    assert!(app.mark.is_some());
    app.run(Action::Mark, 1);
    assert!(app.mark.is_none(), "m on the marked entry clears the mark");
    app.run(Action::Mark, 1);
    app.run(Action::Top, 1); // "Add b"
    app.run(Action::Diff, 1);
    assert!(matches!(&app.top().kind, Kind::Compare { b: Some(_), .. }));
    assert!(app.message.is_some());
    app.execute("nonsense");
    assert!(app.message.as_ref().unwrap().error);
}

#[test]
fn commands_open_what_they_name() {
    let s = history();
    s.git(&["commit", "--allow-empty", "-q", "-m", "Tidy up", "-m", "Hang the lantern higher."]);
    let hash = |rev: &str| s.git(&["rev-parse", rev]).trim().to_string();
    let mut app = app(&s);
    let shows = |app: &App, text: &str| app.top().list.rows().iter().any(|r| r.text().contains(text));

    app.execute("diff v1");
    assert_eq!(app.top().kind, Kind::Compare { a: "v1".into(), b: None });
    assert!(shows(&app, "src/lib.rs"));
    app.execute("diff  v1   main");
    assert_eq!(app.top().kind, Kind::Compare { a: "v1".into(), b: Some("main".into()) });
    assert!(shows(&app, "src/lib.rs"));

    app.execute("show main");
    assert_eq!(app.top().kind, Kind::Commit { rev: hash("main"), pickaxe: None, grep: None });
    assert!(shows(&app, "Tidy up"));
    app.execute("show :README.md");
    assert_eq!(app.top().kind, Kind::Blob { rev: "HEAD".into(), path: "README.md".into() });
    assert!(shows(&app, "# demo"));
    app.execute("tree");
    assert_eq!(app.top().kind, Kind::Tree { rev: "HEAD".into(), dir: String::new() });
    assert!(shows(&app, "README.md"));

    app.execute("blame lib.rs v1~1");
    let blame = Kind::Blame { rev: Some("v1~1".into()), path: "lib.rs".into(), worktree: None };
    assert_eq!(app.top().kind, blame);
    assert_eq!(blamed(&app), (1, "Add lib".into()));

    // whole messages, ignoring case, in the commits of the current filter
    app.execute("grep THE LANTERN");
    settle(&mut app);
    assert!(matches!(&app.top().kind, Kind::Graph { args, .. } if args.last().unwrap() == "--all"));
    assert_eq!(commits_shown(&app), 1);
    assert_eq!(selected_subject(&app), "Tidy up");

    app.execute("  quit ");
    assert!(app.quit);
}

#[test]
fn commands_that_cannot_run_say_why_and_open_nothing() {
    let s = history();
    let mut app = app(&s);
    let depth = app.stack.len();
    for (line, why) in [
        ("diff", "usage: diff A [B]"),
        ("diff a b c", "usage: diff A [B]"),
        ("show", "usage: show REV or show REV:PATH"),
        ("follow", "usage: follow PATH"),
        ("blame", "usage: blame PATH [REV]"),
        ("blame a b c", "usage: blame PATH [REV]"),
        ("search", "usage: search PATTERN"),
        ("grep ", "usage: grep PATTERN"),
        ("filter nope", "filters: all, local, head, first-parent"),
        ("nonsense", "unknown command `nonsense` (? lists them)"),
    ] {
        app.message = None;
        app.execute(line);
        let message = app.message.as_ref().unwrap_or_else(|| panic!("`{line}` says nothing"));
        assert_eq!((message.text.as_str(), message.error), (why, true), "`{line}`");
        assert_eq!(app.stack.len(), depth, "`{line}` opened something");
    }
    app.message = None;
    app.execute("show nope");
    assert!(app.message.as_ref().is_some_and(|m| m.error), "an unknown revision is an error");
    app.message = None;
    app.execute("log 'unclosed");
    assert!(app.message.as_ref().is_some_and(|m| m.error), "an unclosed quote is an error");
    assert_eq!(app.stack.len(), depth);
}

#[test]
fn the_filter_command_shows_the_graph_with_that_filter() {
    let s = history();
    s.git(&["checkout", "-q", "-b", "side", "v1"]);
    s.write("side.txt", "side\n");
    s.commit("Side work");
    s.git(&["checkout", "-q", "main"]);
    let mut app = app(&s);
    assert_eq!(commits_shown(&app), 4);

    app.execute("filter head");
    settle(&mut app);
    assert!(matches!(&app.top().kind, Kind::Graph { title, .. } if title == "graph · head"));
    assert_eq!(commits_shown(&app), 3, "the side branch is left out");
    assert_eq!(app.message.as_ref().unwrap().text, "filter: head (HEAD)");

    // from another view, it goes to the graph
    app.run(Action::GoRefs, 1);
    app.execute("filter all");
    settle(&mut app);
    assert!(matches!(&app.top().kind, Kind::Graph { title, .. } if title == "graph · all"));
    assert_eq!((app.stack.len(), commits_shown(&app)), (2, 4));
}

#[test]
fn mark_diff_shows_the_commits_of_the_range_beside_the_files() {
    let s = tangled();
    let mut app = app(&s);
    let select = |app: &mut App, subject: &str| {
        let top = app.stack.last_mut().unwrap();
        assert!(top.list.select_where(|i| matches!(i, Item::Commit(c) if c.subject() == subject)));
    };
    select(&mut app, "Start");
    app.run(Action::Mark, 1);
    select(&mut app, "Only whitespace");
    app.run(Action::Diff, 1);
    settle(&mut app);
    assert!(matches!(&app.top().kind, Kind::Compare { b: Some(_), .. }));

    // the level under the files is the range log, as `git log A..B` lists it
    let range = &app.stack[app.stack.len() - 2];
    let ours: Vec<String> = range
        .list
        .rows()
        .iter()
        .filter_map(|r| match &r.item {
            Some(Item::Commit(c)) => Some(c.hash().to_string()),
            _ => None,
        })
        .collect();
    let Kind::Compare { a, b: Some(b) } = app.top().kind.clone() else { unreachable!() };
    let theirs = git_lines(&s, &["log", "--topo-order", "--format=%H", &format!("{a}..{b}")]);
    assert_eq!(theirs.len(), 5, "the merge, both sides and the commit after it");
    assert_eq!(ours, theirs);

    // h: the range log, the files stay beside it; l goes back to them
    app.run(Action::Back, 1);
    app.sync_preview();
    assert!(matches!(app.top().kind, Kind::Graph { .. }));
    assert!(matches!(app.preview.as_ref().map(|p| &p.kind), Some(Kind::Compare { .. })));
    app.run(Action::Open, 1);
    assert!(matches!(app.top().kind, Kind::Compare { .. }));

    // moving through the range log previews each commit
    app.run(Action::Back, 1);
    app.run(Action::Down, 1);
    app.sync_preview();
    assert!(matches!(app.preview.as_ref().map(|p| &p.kind), Some(Kind::Commit { .. })));

    // marking the newer commit compares the same way round: older first
    app.run(Action::GoGraph, 1);
    select(&mut app, "Only whitespace");
    app.run(Action::Mark, 1);
    select(&mut app, "Start");
    app.run(Action::Diff, 1);
    settle(&mut app);
    assert_eq!(app.top().kind, Kind::Compare { a: a.clone(), b: Some(b.clone()) });
    assert_eq!(app.stack[app.stack.len() - 2].kind, Kind::range(&a, &b, false));

    // commits on separate branches: the commits of both sides, as
    // `git log A...B` lists them, since the files differ by both
    app.run(Action::GoGraph, 1);
    select(&mut app, "Add hay");
    app.run(Action::Mark, 1);
    select(&mut app, "Drop the needle and the readme");
    app.run(Action::Diff, 1);
    settle(&mut app);
    let Kind::Compare { a: late, b: Some(main) } = app.top().kind.clone() else { unreachable!() };
    let range = &app.stack[app.stack.len() - 2];
    assert_eq!(range.kind, Kind::range(&late, &main, true));
    let ours: Vec<String> = range
        .list
        .rows()
        .iter()
        .filter_map(|r| match &r.item {
            Some(Item::Commit(c)) => Some(c.hash().to_string()),
            _ => None,
        })
        .collect();
    let theirs = git_lines(&s, &["log", "--topo-order", "--format=%H", &format!("{late}...{main}")]);
    assert_eq!(theirs.len(), 3, "one commit on one side, two on the other");
    assert_eq!(ours, theirs);
    app.run(Action::Back, 1);
    app.sync_preview();
    assert!(matches!(app.preview.as_ref().map(|p| &p.kind), Some(Kind::Compare { .. })));

    // the same commit by two names: the range log is empty, and the files
    // still stay beside it for `l`
    app.run(Action::GoGraph, 1);
    app.mark = Some("main".into());
    select(&mut app, "Drop the needle and the readme");
    app.run(Action::Diff, 1);
    settle(&mut app);
    assert_eq!(commits_shown_in(&app.stack[app.stack.len() - 2]), 0);
    app.run(Action::Back, 1);
    app.sync_preview();
    assert!(matches!(app.preview.as_ref().map(|p| &p.kind), Some(Kind::Compare { .. })));
    app.run(Action::Open, 1);
    assert!(matches!(app.top().kind, Kind::Compare { .. }));
}

#[test]
fn short_hashes_stay_unique_as_git_rev_parse_short() {
    let s = Scratch::new(&format!("short-{}", rand_suffix()));
    s.git(&["config", "core.abbrev", "4"]);
    // about 30 pairs of objects share their first four digits
    for i in 0..2000 {
        s.write(&format!("f{i}"), &format!("{i}\n"));
    }
    s.commit("Many blobs");
    let object = |line: &str| line.split_whitespace().nth(2).unwrap().to_string();
    let ids: Vec<String> = s.git(&["ls-tree", "HEAD"]).lines().map(object).collect();
    let want: Vec<String> = s.git(&["ls-tree", "--abbrev=4", "HEAD"]).lines().map(object).collect();
    let git = s.open();
    let got: Vec<String> = ids.iter().map(|id| git.short_hash(id, 4)).collect();
    assert_eq!(got, want);
    assert!(got.iter().any(|h| h.len() > 4), "no ambiguous prefix to test");
    assert_eq!(git.short_hash(&ids[0], 60), ids[0]);
    assert_eq!(git.short_hash("HEAD", 4), "HEAD");
}

#[test]
fn is_ancestor_matches_git_merge_base() {
    let s = tangled();
    let check = |revs: &[&str]| {
        let git = s.open();
        for a in revs {
            for b in revs {
                let theirs = git_command(&s.root)
                    .args(["merge-base", "--is-ancestor", a, b])
                    .status()
                    .unwrap()
                    .success();
                assert_eq!(git.is_ancestor(a, b), theirs, "{a} ancestor of {b}");
            }
        }
        assert!(!git.is_ancestor("nope", "main"));
    };
    let mut revs = vec!["main", "late", "side", "spread", "main~1", "main~2", "main~2^2", "main~3"];
    check(&revs); // no commit-graph: no generations
    s.git(&["commit-graph", "write", "--reachable"]);
    check(&revs);
    // commits newer than the commit-graph have no generation
    s.git(&["checkout", "-q", "-b", "after", "late"]);
    s.write("after.txt", "after\n");
    s.commit("After the graph");
    s.git(&["checkout", "-q", "main"]);
    s.git(&["merge", "-q", "--no-ff", "-m", "Merge after", "after"]);
    revs.extend(["after", "main^2", "main^1"]);
    check(&revs);
}

fn press(app: &mut App, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn type_text(app: &mut App, text: &str) {
    text.chars().for_each(|c| press(app, KeyCode::Char(c)));
}

/// Move the popup cursor onto `field` and toggle it.
fn toggle_field(app: &mut App, field: Field) {
    let target = app.search_choices().iter().position(|f| *f == field).unwrap();
    while app.field_cursor > target {
        press(app, KeyCode::Up);
    }
    while app.field_cursor < target {
        press(app, KeyCode::Down);
    }
    press(app, KeyCode::Tab);
}

#[test]
fn ctrl_u_ctrl_w_and_backspace_edit_the_input() {
    let s = history();
    let mut app = app(&s);
    let ctrl = |app: &mut App, c: char| {
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
    };
    press(&mut app, KeyCode::Char(':'));
    type_text(&mut app, "show  main~1 ");
    ctrl(&mut app, 'x');
    assert_eq!(app.input, "show  main~1 ", "an unknown ctrl key types nothing");
    ctrl(&mut app, 'w');
    assert_eq!(app.input, "show  ", "the last word goes, with the space after it");
    ctrl(&mut app, 'w');
    assert_eq!(app.input, "");
    ctrl(&mut app, 'w');
    assert_eq!((app.input.as_str(), app.mode), ("", Mode::Command));

    type_text(&mut app, "show main");
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.input, "show mai");
    ctrl(&mut app, 'u');
    assert_eq!((app.input.as_str(), app.mode), ("", Mode::Command));
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.mode, Mode::Normal, "backspace on an empty line leaves it");

    // in the search popup, the list follows the edited text
    app.run(Action::Search, 1);
    type_text(&mut app, "lib nothing");
    assert_eq!(app.top().list.len(), 0);
    ctrl(&mut app, 'w');
    assert_eq!(app.input, "lib ");
    assert_eq!(app.top().list.len(), 2, "Add lib and Move lib into src");
}

/// Drive background work until the content search has finished.
fn wait_for_search(app: &mut App) {
    let start = std::time::Instant::now();
    while app.searching() {
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "content search timed out");
        std::thread::sleep(std::time::Duration::from_millis(10));
        app.tick();
    }
}

#[test]
fn logs_stream_in_the_background() {
    let s = history();
    let stream = s.open().stream_graph(&["--all".into()]).unwrap();
    let start = std::time::Instant::now();
    let mut lines = Vec::new();
    loop {
        let p = stream.wait(std::time::Duration::from_millis(20));
        lines.extend(p.items);
        if let Some(done) = p.done {
            done.unwrap();
            break;
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "stream never finished");
    }
    assert_eq!(lines.iter().filter(|l| l.commit().is_some()).count(), 3);

    let log = s.open().stream_file_log("src/lib.rs").unwrap();
    let mut commits = Vec::new();
    loop {
        let p = log.wait(std::time::Duration::from_millis(20));
        commits.extend(p.items);
        if p.done.is_some() {
            break;
        }
    }
    assert_eq!(commits.len(), 3, "follows the rename");
}

#[test]
fn dropping_a_stream_stops_git() {
    let s = history();
    let stream = s.open().stream_graph(&["--all".into()]).unwrap();
    drop(stream); // must not hang or leave a zombie behind
}

#[test]
fn path_search_in_a_tree_looks_at_every_depth() {
    let s = history();
    let mut app = app(&s);
    app.execute("tree HEAD");
    let paths = |app: &App| -> Vec<String> {
        app.top()
            .list
            .visible()
            .filter_map(|r| match &r.item {
                Some(Item::Entry { path, .. }) => Some(path.to_string()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(paths(&app), vec!["src", "README.md"]);

    app.run(Action::Search, 1);
    type_text(&mut app, "lib");
    assert_eq!(paths(&app), vec!["src/lib.rs"]);
    app.refresh(true);
    settle(&mut app);
    assert_eq!(paths(&app), vec!["src/lib.rs"], "a refresh keeps the deep entries");

    press(&mut app, KeyCode::Esc);
    assert_eq!(paths(&app), vec!["src", "README.md"], "deep entries hide again");
}

#[test]
fn search_popup_filters_by_chosen_fields_and_searches_content() {
    let s = history();
    let mut app = app(&s);
    app.run(Action::Search, 1);
    assert_eq!(app.mode, Mode::Search);
    assert!(app.search_choices().contains(&Field::Content));

    type_text(&mut app, "lovelace");
    assert_eq!(app.top().list.len(), 0, "author is not searched by default");
    toggle_field(&mut app, Field::Author);
    assert_eq!(app.top().list.len(), 3);
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.top().list.query().is_empty());

    // Diff content: results replace the list while typing, without enter.
    app.run(Action::Search, 1);
    toggle_field(&mut app, Field::Content);
    type_text(&mut app, "fn b");
    wait_for_search(&mut app);
    assert_eq!(app.mode, Mode::Search, "still typing");
    assert!(matches!(&app.top().kind, Kind::Graph { title, .. } if title == "content · fn b"));
    assert_eq!(app.top().list.rows().iter().filter(|r| r.selectable()).count(), 1);

    // Esc goes back to the full graph.
    press(&mut app, KeyCode::Esc);
    assert!(app.top().kind.git_search().is_none());
    assert_eq!(app.top().list.rows().iter().filter(|r| r.selectable()).count(), 3);

    // Enter keeps the results; reopening the popup edits the same search.
    app.run(Action::Search, 1);
    type_text(&mut app, "fn a");
    press(&mut app, KeyCode::Enter);
    wait_for_search(&mut app);
    assert_eq!(app.mode, Mode::Normal);
    // only "Add lib" changes a line with `fn a` (the move is a pure rename)
    assert_eq!(app.top().list.rows().iter().filter(|r| r.selectable()).count(), 1);
    app.run(Action::Search, 1);
    assert_eq!(app.input, "fn a");
}

#[test]
fn search_popup_searches_whole_messages() {
    let s = history();
    s.git(&["commit", "--allow-empty", "-q", "-m", "Tidy up", "-m", "The parser chokes on a Needle."]);
    let mut app = app(&s);
    app.run(Action::Search, 1);
    assert!(app.search_choices().contains(&Field::Body));

    type_text(&mut app, "needle");
    assert_eq!(app.top().list.len(), 0, "subjects alone don't mention it");

    // Body: git greps whole messages, ignoring case; the results replace the list.
    toggle_field(&mut app, Field::Body);
    wait_for_search(&mut app);
    assert!(matches!(&app.top().kind, Kind::Graph { title, .. } if title == "body · needle"));
    let subjects: Vec<_> = app
        .top()
        .list
        .rows()
        .iter()
        .filter_map(|r| match &r.item {
            Some(Item::Commit(c)) => Some(c.subject()),
            _ => None,
        })
        .collect();
    assert_eq!(subjects, vec!["Tidy up"]);

    // The commit opened from it highlights the match in its message.
    press(&mut app, KeyCode::Enter);
    app.run(Action::Open, 1);
    app.run(Action::Open, 1);
    assert!(matches!(&app.top().kind, Kind::Commit { grep: Some(p), .. } if p == "needle"));
    let found: Vec<String> = (0..app.top().list.len())
        .filter_map(|i| app.top().list.row(i)?.line())
        .flat_map(|l| {
            l.spans.iter().filter(|s| s.style == app.theme.find_match).map(|s| s.content.to_string())
        })
        .collect();
    assert_eq!(found, vec!["Needle"]);
    app.run(Action::Back, 1);
    app.run(Action::Search, 1);

    // Body and content are searched one at a time.
    toggle_field(&mut app, Field::Content);
    assert!(!app.search_fields.contains(Field::Body));
    wait_for_search(&mut app);
    assert!(matches!(&app.top().kind, Kind::Graph { title, .. } if title == "content · needle"));

    press(&mut app, KeyCode::Esc);
    assert!(app.top().kind.git_search().is_none());
}

#[test]
fn find_in_a_diff_steps_through_matches() {
    let s = history();
    s.write("src/lib.rs", "fn a() {}\nfn b() {}\nfn c() {}\n");
    s.write("README.md", "# demo\nfn in readme\n");
    s.commit("Add c and document");
    let mut app = app(&s);
    app.run(Action::Open, 1); // preview the commit
    app.run(Action::Open, 1); // commit: README.md, src/lib.rs
    app.run(Action::Open, 1); // diff of README.md
    assert!(app.top().is_text());

    app.run(Action::Search, 1);
    assert_eq!(app.mode, Mode::Find);
    type_text(&mut app, "fn");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.finding());
    assert_eq!(app.top().hits.len(), 1, "README diff has one line with fn");

    // the find follows to the next file
    app.run(Action::PreviewDown, 1);
    assert_eq!(app.top().find, "fn");
    let hits = app.top().hits.len();
    assert!(hits >= 2, "lib.rs diff has several fn lines, got {hits}");
    let first = app.top().hit;
    press(&mut app, KeyCode::Char('n'));
    assert_eq!(app.top().hit, (first + 1) % hits);
    assert!(app.message.as_ref().unwrap().text.starts_with("match"));
    press(&mut app, KeyCode::Char('N'));
    assert_eq!(app.top().hit, first, "N goes back like in vim");

    // a refresh keeps the find
    app.refresh(false);
    assert_eq!((app.top().find.as_str(), app.top().hits.len(), app.top().hit), ("fn", hits, first));

    // h clears the find first, then leaves the diff
    app.run(Action::Back, 1);
    assert!(!app.finding() && app.top().is_text());
    app.run(Action::Back, 1);
    assert!(!app.top().is_text());
}

#[test]
fn slash_in_a_text_edits_the_last_find() {
    let s = history();
    let mut app = app(&s);
    app.execute("show main:src/lib.rs");
    app.run(Action::Search, 1);
    type_text(&mut app, "fn");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.top().hits.len(), 2);
    app.run(Action::Search, 1);
    assert_eq!((app.input.as_str(), app.mode), ("fn", Mode::Find));
    type_text(&mut app, " b");
    assert_eq!(app.top().hits.len(), 1);
}

/// The line selected in a blame: its number and its commit's summary.
fn blamed(app: &App) -> (u32, String) {
    match app.top().selected() {
        Some(Item::Blame { line, origin, .. }) => (*line, origin.summary.clone()),
        other => panic!("not a blamed line: {other:?}"),
    }
}

#[test]
fn blame_drills_into_commits_and_back_in_time() {
    let s = history();
    s.write("src/lib.rs", "fn a() {}\nfn b() {}\nfn c() {}\n");
    s.commit("Add c");
    let mut app = app(&s);
    app.execute("blame src/lib.rs");
    assert!(matches!(&app.top().kind, Kind::Blame { rev: None, .. }), "{:?}", app.top().error);
    assert_eq!(blamed(&app), (1, "Add lib".into()));
    // wide like the graph: l shows the commit's change beside it, l again opens it
    assert!(!app.shows_preview());

    // n/N jump between runs of lines from one commit
    app.run(Action::NextHunk, 1);
    assert_eq!(blamed(&app), (2, "Add b".into()));
    app.run(Action::NextHunk, 1);
    assert_eq!(blamed(&app), (3, "Add c".into()));
    app.run(Action::PrevHunk, 1);
    assert_eq!(blamed(&app).0, 2);

    // / finds in the text (the list is not filtered) and selects the match
    app.run(Action::Search, 1);
    assert_eq!(app.mode, Mode::Find);
    type_text(&mut app, "fn c");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.top().list.len(), 3);
    assert_eq!(blamed(&app).0, 3);
    app.run(Action::Back, 1); // clears the find
    assert!(!app.finding() && matches!(app.top().kind, Kind::Blame { .. }));

    // p: blame before "Add c", on the same line of that version
    app.run(Action::Parent, 1);
    assert!(matches!(&app.top().kind, Kind::Blame { rev: Some(_), .. }));
    assert_eq!(app.top().list.len(), 2);
    assert_eq!(blamed(&app), (2, "Add b".into()));
    // a line the first commit added has nothing before it
    app.run(Action::Top, 1);
    app.run(Action::Parent, 1);
    assert_eq!(app.top().list.len(), 2, "stays");
    assert!(app.message.as_ref().unwrap().text.contains("nothing to blame"));

    // l, l: the line's commit, on the blamed file; l again: its change
    app.run(Action::Open, 1);
    app.sync_preview();
    assert!(app.shows_preview());
    app.run(Action::Open, 1);
    assert!(matches!(&app.top().kind, Kind::Commit { .. }));
    assert!(matches!(app.top().selected(), Some(Item::File { change, .. }) if change.path == "lib.rs"));
    app.sync_preview();
    app.run(Action::Open, 1);
    assert!(app.top().is_text());
    assert!(app.top().title.ends_with("lib.rs"), "{}", app.top().title);
    app.run(Action::Back, 1);
    app.run(Action::Back, 1);
    app.run(Action::Back, 1); // closes the preview
    assert!(!app.shows_preview());
    app.run(Action::Back, 1);
    assert!(matches!(&app.top().kind, Kind::Blame { rev: None, .. }));
}

/// A blame of 100 lines, drawn; a later commit changed line 61 only.
fn long_blame() -> (Scratch, App) {
    let s = Scratch::new(&format!("long-blame-{}", rand_suffix()));
    let text = |line_61: &str| -> String {
        (1..=100).map(|i| if i == 61 { format!("{line_61}\n") } else { format!("line {i}\n") }).collect()
    };
    s.write("list.txt", &text("line 61"));
    s.commit("Start");
    s.write("list.txt", &text("a needle"));
    s.commit("Hide a needle");
    let mut app = app(&s);
    app.execute("blame list.txt");
    screen(&mut app);
    (s, app)
}

/// Draw the app, then check that the selected row is on screen.
fn assert_selection_on_screen(app: &mut App) {
    screen(app);
    let list = &app.top().list;
    let shown = list.offset..list.offset + app.page;
    assert!(shown.contains(&list.sel), "row {} is not among the rows shown, {shown:?}", list.sel);
}

#[test]
fn n_in_a_blame_shows_the_selection_after_gg() {
    let (_s, mut app) = long_blame();
    type_text(&mut app, "ggn");
    assert_eq!(blamed(&app), (61, "Hide a needle".into()));
    assert_selection_on_screen(&mut app);
}

#[test]
fn a_find_in_a_blame_shows_the_selection_after_gg() {
    let (_s, mut app) = long_blame();
    type_text(&mut app, "gg/needle");
    press(&mut app, KeyCode::Enter);
    assert_eq!(blamed(&app).0, 61);
    assert_selection_on_screen(&mut app);
    type_text(&mut app, "hN"); // clear the find, then the previous run
    assert_eq!(blamed(&app), (1, "Start".into()));
    assert_selection_on_screen(&mut app);
}

#[test]
fn b_blames_the_selected_file() {
    let s = history();
    s.write("src/lib.rs", "fn a() {}\nfn b() {}\nfn changed() {}\n");
    let mut app = app(&s);
    // a file of a commit: blamed at that commit
    app.run(Action::Open, 1);
    app.run(Action::Open, 1);
    app.run(Action::Blame, 1);
    assert!(matches!(&app.top().kind, Kind::Blame { rev: Some(_), path, .. } if path == "src/lib.rs"));
    assert_eq!(app.top().list.len(), 2);
    // v makes no sense there: the blame already shows the file
    app.run(Action::ViewFile, 1);
    assert!(matches!(app.top().kind, Kind::Blame { .. }));
    assert!(app.message.as_ref().unwrap().error);
    // b on a blamed line: the file at that line's commit, where it had another name
    app.run(Action::Blame, 1);
    assert!(matches!(&app.top().kind, Kind::Blame { path, .. } if path == "lib.rs"));
    // a working tree change: the working tree, uncommitted lines included
    app.run(Action::GoStatus, 1);
    app.run(Action::Blame, 1);
    assert!(matches!(&app.top().kind, Kind::Blame { rev: None, .. }));
    app.run(Action::Bottom, 1);
    assert_eq!(app.top().selected().and_then(Item::rev), None, "not committed yet");
    assert_eq!(app.top().list.len(), 3);
}

/// The subject of the selected commit.
fn selected_subject(app: &App) -> String {
    match app.top().selected() {
        Some(Item::Commit(c)) => c.subject().to_string(),
        other => panic!("no commit selected: {other:?}"),
    }
}

#[test]
fn p_and_c_walk_to_parents_and_children() {
    let s = history(); // main: Add lib → Move lib into src (feature) → Add b
    s.git(&["checkout", "-q", "feature"]);
    s.write("side.txt", "side\n");
    s.commit("Side work");
    s.git(&["checkout", "-q", "main"]);
    s.git(&["merge", "-q", "--no-ff", "-m", "Merge feature", "feature"]);
    let mut app = app(&s);
    assert_eq!(selected_subject(&app), "Merge feature");

    press(&mut app, KeyCode::Char('p'));
    assert_eq!(selected_subject(&app), "Add b", "p follows the first parent");
    press(&mut app, KeyCode::Char('p'));
    assert_eq!(selected_subject(&app), "Move lib into src");
    press(&mut app, KeyCode::Char('c'));
    let child = selected_subject(&app);
    assert!(child == "Side work" || child == "Add b", "nearest child above, got {child}");
    press(&mut app, KeyCode::Char('c'));
    assert_eq!(selected_subject(&app), "Merge feature");
    press(&mut app, KeyCode::Char('c'));
    assert!(app.message.as_ref().unwrap().error, "the tip has no child");

    // counts walk several parents; the root has none
    press(&mut app, KeyCode::Char('3'));
    press(&mut app, KeyCode::Char('p'));
    assert_eq!(selected_subject(&app), "Add lib");
    press(&mut app, KeyCode::Char('p'));
    assert!(app.message.as_ref().unwrap().text.contains("root commit"));
}

#[test]
fn c_shows_the_child_after_gg_and_a_refresh() {
    let s = history();
    let mut app = app(&s);
    type_text(&mut app, "gg");
    screen(&mut app);
    // more commits than fit on screen arrive above the selected one
    for i in 0..40 {
        s.git(&["commit", "-q", "--allow-empty", "-m", &format!("Step {i}")]);
    }
    app.refresh(false);
    settle(&mut app);
    assert_eq!(selected_subject(&app), "Add b");
    type_text(&mut app, "c");
    assert_eq!(selected_subject(&app), "Step 0");
    assert_selection_on_screen(&mut app);
}

#[test]
fn p_and_c_say_why_they_cannot_move() {
    let s = history(); // Add lib → Move lib into src → Add b
    let short = |rev: &str| s.git(&["log", "-1", "--format=%h", rev]).trim().to_string();
    let (tip, middle, root) = (short("main"), short("main~1"), short("main~2"));
    let mut app = app(&s);
    let says = |app: &mut App, key: char, text: String, error: bool| {
        let before = selected_subject(app);
        press(app, KeyCode::Char(key));
        let message = app.message.as_ref().unwrap();
        assert_eq!((message.text.as_str(), message.error), (text.as_str(), error));
        assert_eq!(selected_subject(app), before, "the selection stays");
    };
    says(&mut app, 'c', format!("no child of {tip} in this list"), true);
    app.run(Action::Bottom, 1);
    says(&mut app, 'p', format!("{root} is a root commit: no parent"), false);

    // a filter hides the commit between the other two
    app.stack.last_mut().unwrap().list.set_query("Add");
    assert_eq!(app.top().list.len(), 2);
    app.run(Action::Bottom, 1);
    says(&mut app, 'c', format!("no child of {root} in this list (filtered out)"), true);
    app.run(Action::Top, 1);
    says(&mut app, 'p', format!("parent {middle} is not in this list (filtered out)"), true);

    // a range leaves the parent out for good
    app.execute("log v1..main");
    settle(&mut app);
    says(&mut app, 'p', format!("parent {middle} is not in this list"), true);

    app.run(Action::GoStatus, 1);
    press(&mut app, KeyCode::Char('p'));
    assert_eq!(app.message.as_ref().unwrap().text, "select a commit in a log");

    app.execute("blame lib.rs v1~1");
    press(&mut app, KeyCode::Char('p'));
    let text = &app.message.as_ref().unwrap().text;
    assert_eq!(*text, format!("{root} added this line: nothing to blame before it"));
}

#[test]
fn p_still_means_previous_in_a_diff() {
    let s = history();
    let mut app = app(&s);
    app.run(Action::Open, 1);
    app.run(Action::Open, 1);
    app.run(Action::Open, 1);
    assert!(app.top().is_text());
    press(&mut app, KeyCode::Char('p'));
    press(&mut app, KeyCode::Char('c'));
    assert!(app.top().is_text(), "c and p don't leave the diff");
}

#[test]
fn n_steps_through_the_files_and_hunks_of_a_diff() {
    let s = Scratch::new(&format!("hunks-{}", rand_suffix()));
    let numbered = |tag: &str| (1..=60).map(|i| format!("{tag} {i}\n")).collect::<String>();
    s.write("a.txt", &numbered("a"));
    s.write("b.txt", &numbered("b"));
    s.write("notes.txt", "one\ntwo\nthree\n@@ four\ndiff five\nsix\nseven\neight\n");
    s.commit("Start");
    s.write("a.txt", &numbered("a").replace("a 5\n", "A 5\n").replace("a 50\n", "A 50\n"));
    s.write("b.txt", &numbered("b").replace("b 30\n", "B 30\n"));
    s.git(&["stash", "-q"]);
    let mut app = app(&s);
    app.page = 3;
    app.push(Kind::Diff(gawp::source::DiffSpec::Stash("stash@{0}".into())));
    let starts = |level: &gawp::source::Level| -> Vec<usize> {
        let text = |i: usize| level.list.rows()[i].text();
        (0..level.list.len()).filter(|&i| text(i).starts_with("diff ") || text(i).starts_with("@@")).collect()
    };
    let at = starts(app.top());
    assert_eq!(at.len(), 5, "two files, three hunks");
    assert_eq!(app.top().list.offset, at[0]);
    for &row in &at[1..] {
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(app.top().list.offset, row);
    }
    press(&mut app, KeyCode::Char('n'));
    assert_eq!(app.top().list.offset, at[4], "stays on the last one");
    for (key, row) in [('N', at[3]), ('p', at[2])] {
        press(&mut app, KeyCode::Char(key));
        assert_eq!(app.top().list.offset, row, "{key} goes back");
    }

    // from the list of stashes, n moves the diff shown beside it
    app.run(Action::GoStashes, 1);
    app.sync_preview();
    press(&mut app, KeyCode::Char('n'));
    assert_eq!(app.preview.as_ref().unwrap().list.offset, at[1]);
    assert_eq!(app.top().list.offset, 0);

    // a file has no hunks, whatever its lines look like: n leaves it where it is
    app.execute("show HEAD:notes.txt");
    app.run(Action::Down, 1);
    press(&mut app, KeyCode::Char('n'));
    assert_eq!(app.top().list.offset, 1);
}

#[test]
fn whitespace_changes_can_be_ignored_in_every_kind_of_diff() {
    let s = history();
    s.write("README.md", "#   demo  \n");
    s.commit("Reindent the readme");
    s.write("README.md", "# demo\n");
    let git = s.open();
    let (_, files) = git.commit("HEAD").unwrap();
    assert!(git.commit_diff("HEAD", &files[0], Whitespace::Show).unwrap().contains("+#   demo"));
    assert_eq!(git.commit_diff("HEAD", &files[0], Whitespace::Ignore).unwrap(), "");
    assert_eq!(git.compare_diff("HEAD~1", Some("HEAD"), &files[0], Whitespace::Ignore).unwrap(), "");
    let status = git.status().unwrap();
    assert!(git.status_diff(&status[0], Whitespace::Show).unwrap().contains("+# demo"));
    assert_eq!(git.status_diff(&status[0], Whitespace::Ignore).unwrap(), "");
}

#[test]
fn plus_and_minus_change_the_context_of_diffs_keeping_the_line_on_top() {
    let s = history();
    let numbered = |changed: &str| -> String {
        (1..=40).map(|i| if i == 20 { format!("{changed}\n") } else { format!("line {i}\n") }).collect()
    };
    s.write("src/lib.rs", &numbered("let x = old(20);"));
    s.commit("Number the lines");
    s.write("src/lib.rs", &numbered("let x = new(20);"));
    s.commit("Change line 20");
    let mut app = app(&s);
    press(&mut app, KeyCode::Char('+'));
    assert!(app.message.as_ref().is_some_and(|m| m.error), "+ outside a diff is an error");
    app.run(Action::Open, 1);
    app.run(Action::Open, 1);
    app.run(Action::Open, 1);
    assert!(app.top().is_text());
    let texts = |app: &App| app.top().list.rows().iter().map(|r| r.text()).collect::<Vec<_>>();
    let context = |app: &App| texts(app).iter().filter(|t| t.starts_with(' ')).count();
    assert_eq!(context(&app), 6);

    // with the removed line on top, more context keeps it there
    app.page = 3;
    let at = texts(&app).iter().position(|t| t == "-let x = old(20);").unwrap();
    app.run(Action::Down, at);
    assert_eq!(app.top().list.offset, at);
    type_text(&mut app, "7+");
    assert_eq!(app.config.context, 10);
    assert_eq!(context(&app), 20);
    assert!(app.top().title.ends_with("(-U10)"), "{}", app.top().title);
    assert_eq!(texts(&app)[app.top().list.offset], "-let x = old(20);");

    type_text(&mut app, "10-");
    assert_eq!(app.config.context, 0);
    assert_eq!(context(&app), 0, "{:?}", texts(&app));
    press(&mut app, KeyCode::Char('-'));
    assert_eq!(app.config.context, 0, "no less than none");
    type_text(&mut app, "3+");
    assert!(!app.top().title.ends_with(')'), "back to git's default: {}", app.top().title);
    // a count past what the context holds: as much as it holds
    app.run(Action::MoreContext, 1 << 32);
    assert_eq!(app.config.context, u32::MAX);
    app.run(Action::LessContext, 1 << 32);
    assert_eq!(app.config.context, 0);
}

fn top_text(app: &App) -> String {
    app.top().list.rows()[app.top().list.offset].text()
}

#[test]
fn w_in_a_multi_file_diff_keeps_the_top_line_in_its_file() {
    let s = Scratch::new(&format!("anchor-{}", rand_suffix()));
    let numbered = |tag: &str| (1..=40).map(|i| format!("{tag} {i}\n")).collect::<String>();
    s.write("a.rs", "fn a() {}\n");
    s.write("b.rs", &numbered("b"));
    s.write("c.rs", &numbered("c"));
    s.commit("Start");
    s.write("a.rs", "fn a()   {}\n"); // whitespace only: gone under -w
    s.write("b.rs", &numbered("b").replace("b 20\n", "B 20\n"));
    s.write("c.rs", &numbered("c").replace("c 30\n", "C 30\n"));
    s.git(&["stash", "-q"]);
    let mut app = app(&s);
    app.push(Kind::Diff(gawp::source::DiffSpec::Stash("stash@{0}".into())));
    app.page = 3;
    let texts: Vec<String> = app.top().list.rows().iter().map(|r| r.text()).collect();
    let at = texts.iter().position(|t| t == "-c 30").unwrap();
    app.run(Action::Down, at);
    assert_eq!(top_text(&app), "-c 30");
    press(&mut app, KeyCode::Char('w'));
    assert_eq!(top_text(&app), "-c 30", "a.rs left the diff: c.rs is its second file now");
    press(&mut app, KeyCode::Char('w'));
    assert_eq!(top_text(&app), "-c 30");
}

#[test]
fn merge_marks_follow_the_context() {
    let s = Scratch::new(&format!("marks-{}", rand_suffix()));
    let file = |three: &str, five: &str| {
        (1..=10)
            .map(|i| match i {
                3 => format!("{three}\n"),
                5 => format!("{five}\n"),
                _ => format!("line {i}\n"),
            })
            .collect::<String>()
    };
    s.write("f.txt", &file("line 3", "line 5"));
    s.commit("Start");
    s.git(&["checkout", "-q", "-b", "side"]);
    s.write("f.txt", &file("side 3", "line 5"));
    s.commit("Side");
    s.git(&["checkout", "-q", "main"]);
    s.write("f.txt", &file("line 3", "main 5"));
    s.commit("Main");
    let _ = git_command(&s.root).args(["merge", "-q", "--no-ff", "--no-commit", "side"]).output();
    s.write("f.txt", &file("side 3", "main 5"));
    s.git(&["add", "-A"]);
    s.git(&["commit", "-q", "--no-edit"]);
    // git itself: the file is a resolution under -U3, not under -U0
    let cc = |u: &str| s.git(&["show", "--cc", "--format=", u, "HEAD"]);
    assert!(cc("-U3").contains("f.txt") && !cc("-U0").contains("f.txt"), "{}\n---\n{}", cc("-U3"), cc("-U0"));

    let mut app = app(&s);
    let marked =
        |app: &App, level: usize| app.stack[level].list.rows().iter().any(|r| r.text() == "● M f.txt");
    app.push(Kind::Commit { rev: "HEAD".into(), pickaxe: None, grep: None });
    let commit = app.stack.len() - 1;
    assert!(marked(&app, commit));
    app.push(Kind::Diff(gawp::source::DiffSpec::Combined { rev: "HEAD".into() }));
    type_text(&mut app, "3-");
    assert!(!marked(&app, commit), "no resolution left under -U0");
    type_text(&mut app, "+");
    assert!(!marked(&app, commit), "nor under -U1, as in git");
    type_text(&mut app, "+");
    assert!(marked(&app, commit), "the two changes meet again under -U2");
    // a combined diff stays a line diff, and says so
    press(&mut app, KeyCode::Char('W'));
    assert!(app.config.word_diff);
    assert!(!app.top().title.contains("--word-diff"), "{}", app.top().title);
    assert!(app.top().list.rows().iter().any(|r| r.text().starts_with("@@@ ")));
}

#[test]
fn plus_and_minus_reach_the_diffs_below_too() {
    let s = history();
    let mut app = app(&s);
    app.run(Action::Open, 1);
    app.run(Action::Open, 1);
    app.run(Action::Open, 1);
    assert!(app.top().is_text());
    let first = app.stack.len() - 1;
    // a second diff above the first: the same file's history, then its diff
    press(&mut app, KeyCode::Char('F'));
    app.run(Action::Open, 1);
    app.run(Action::Open, 1);
    assert!(app.top().is_text() && app.stack.len() > first + 1, "{}", app.top().title);
    type_text(&mut app, "5+");
    assert!(app.top().title.ends_with("(-U8)"), "{}", app.top().title);
    let below = &app.stack[first];
    assert!(below.title.ends_with("(-U8)"), "{:?}", below.title);
}

#[test]
fn w_toggles_whitespace_only_in_a_diff() {
    let s = history();
    s.write("src/lib.rs", "fn a()   {}\nfn b() {}\nfn c() {}\n");
    s.commit("Space out a, add c");
    let mut app = app(&s);
    press(&mut app, KeyCode::Char('w'));
    assert!(app.message.as_ref().is_some_and(|m| m.error), "w outside a diff is an error");
    assert_eq!(app.config.whitespace, Whitespace::Show);
    app.run(Action::Open, 1);
    app.run(Action::Open, 1);
    app.run(Action::Open, 1);
    assert!(app.top().is_text());
    let has = |app: &App, line: &str| app.top().list.rows().iter().any(|r| r.text() == line);
    assert!(has(&app, "+fn a()   {}") && has(&app, "+fn c() {}"));
    press(&mut app, KeyCode::Char('w'));
    assert_eq!(app.config.whitespace, Whitespace::Ignore);
    assert!(!has(&app, "+fn a()   {}") && has(&app, "+fn c() {}"));
    assert!(app.top().title.ends_with("(-w)"), "{}", app.top().title);
    // the next file keeps the setting until w again
    press(&mut app, KeyCode::Char('w'));
    assert!(has(&app, "+fn a()   {}"));
}

#[test]
fn shift_w_toggles_word_diffs_only_in_a_diff_keeping_the_line_on_top() {
    let s = history();
    let numbered = |line20: &str| {
        (1..=40)
            .map(|i| if i == 20 { format!("{line20}\n") } else { format!("line {i}\n") })
            .collect::<String>()
    };
    s.write("src/lib.rs", &numbered("let x = old(20);"));
    s.commit("Number the lines");
    s.write("src/lib.rs", &numbered("let x = new(20);"));
    s.commit("Change line 20");
    let mut app = app(&s);
    press(&mut app, KeyCode::Char('W'));
    assert!(app.message.as_ref().is_some_and(|m| m.error), "W outside a diff is an error");
    assert!(!app.config.word_diff);
    app.run(Action::Open, 1);
    app.run(Action::Open, 1);
    app.run(Action::Open, 1);
    let texts = |app: &App| app.top().list.rows().iter().map(|r| r.text()).collect::<Vec<_>>();
    let row = |app: &App, line: &str| texts(app).iter().position(|t| t == line);
    assert!(row(&app, "-let x = old(20);").is_some(), "{:?}", texts(&app));
    app.page = 3;
    let at = row(&app, " line 19").unwrap();
    app.run(Action::Down, at);
    assert_eq!(app.top().list.offset, at);

    press(&mut app, KeyCode::Char('W'));
    assert!(app.config.word_diff);
    assert!(app.top().title.ends_with("(--word-diff)"), "{}", app.top().title);
    let at = row(&app, "let x = [-old-]{+new+}(20);").unwrap_or_else(|| panic!("{:?}", texts(&app)));
    assert_eq!(app.top().list.offset, at - 1, "line 19 stays on top");
    assert_eq!(texts(&app)[at - 1], "line 19", "context lines lose their marker");
    let spans = &app.top().list.rows()[at].line().unwrap().spans;
    let styled =
        |style| spans.iter().filter(|s| s.style == style).map(|s| s.content.to_string()).collect::<Vec<_>>();
    assert_eq!(styled(app.theme.diff_del_word), ["[-old-]"]);
    assert_eq!(styled(app.theme.diff_add_word), ["{+new+}"]);

    // and back, for this diff and the next ones
    press(&mut app, KeyCode::Char('W'));
    assert!(!app.config.word_diff);
    assert_eq!(app.top().list.offset, row(&app, " line 19").unwrap());
    assert!(row(&app, "+let x = new(20);").is_some());
}

#[test]
fn toggling_a_diff_keeps_the_place_in_a_run_of_removed_lines() {
    let s = history();
    s.write("poem.txt", &(1..=40).map(|i| format!("verse {i}\n")).collect::<String>());
    s.commit("Add a poem");
    std::fs::remove_file(s.root.join("poem.txt")).unwrap();
    s.commit("Drop the poem");
    let mut app = app(&s);
    app.run(Action::Open, 1);
    app.run(Action::Open, 1);
    app.run(Action::Open, 1);
    app.page = 3;
    let at = texts(&app).iter().position(|t| t == "-verse 20").unwrap();
    app.run(Action::Down, at);
    press(&mut app, KeyCode::Char('W'));
    assert_eq!(texts(&app)[app.top().list.offset], "[-verse 20-]");
    press(&mut app, KeyCode::Char('W'));
    assert_eq!(texts(&app)[app.top().list.offset], "-verse 20");
}

fn commits_shown(app: &App) -> usize {
    commits_shown_in(app.top())
}

fn commits_shown_in(level: &gawp::source::Level) -> usize {
    level.list.rows().iter().filter(|r| matches!(r.item, Some(Item::Commit(_)))).count()
}

#[test]
fn switching_views_keeps_them_instead_of_reloading() {
    let s = history();
    let mut app = app(&s);
    app.run(Action::Down, 1);
    let picked = selected_subject(&app);

    app.run(Action::GoRefs, 1);
    s.write("new.txt", "x\n");
    s.commit("Made while away"); // refs moved, but gawp hasn't refreshed yet
    app.run(Action::GoGraph, 1);
    assert_eq!(selected_subject(&app), picked, "selection kept");
    assert_eq!(commits_shown(&app), 3, "the parked log was not rerun");

    // a refresh notices the new commit; the parked log is then rerun on return
    app.refresh(false);
    settle(&mut app);
    assert_eq!(commits_shown(&app), 4);

    // cheap views are reloaded when shown again
    app.run(Action::GoStatus, 1);
    app.run(Action::GoGraph, 1);
    s.write("dirty.txt", "y\n");
    app.run(Action::GoStatus, 1);
    assert!(app.top().list.rows().iter().any(|r| r.text().contains("dirty.txt")));
}

/// Tick until the background refresh has been applied.
fn wait_for_refresh(app: &mut App) {
    let start = std::time::Instant::now();
    while app.refreshing() {
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "refresh never finished");
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.tick();
    }
}

fn view_count(app: &App, view: &str) -> String {
    let row = app.stack[0].list.rows().iter().find(|r| r.text().contains(view)).unwrap();
    row.text().rsplit(' ').next().unwrap().to_string()
}

#[test]
fn background_refresh_reloads_levels_and_counts_changes() {
    let s = history();
    let mut app = app(&s);
    wait_for_refresh(&mut app); // the one started at launch, for the counts
    assert_eq!(view_count(&app, "Status"), "", "clean: no count");

    app.run(Action::GoStatus, 1);
    s.write("dirty.txt", "y\n");
    s.write("more.txt", "z\n");
    app.refresh_in_background();
    assert!(!app.top().list.rows().iter().any(|r| r.text().contains("dirty.txt")), "not waited for");
    wait_for_refresh(&mut app);
    assert!(app.top().list.rows().iter().any(|r| r.text().contains("dirty.txt")));
    assert_eq!(view_count(&app, "Status"), "2");

    // a level left while the refresh ran is not brought back
    std::fs::remove_file(s.root.join("more.txt")).unwrap();
    app.refresh_in_background();
    app.run(Action::GoRefs, 1);
    wait_for_refresh(&mut app);
    assert_eq!(app.top().kind, Kind::Refs);
    assert_eq!(view_count(&app, "Status"), "1");
}

#[test]
fn browsing_the_views_column_previews_parked_levels() {
    let s = history();
    let mut app = app(&s);
    app.run(Action::Down, 2);
    let picked = selected_subject(&app);
    app.run(Action::Back, 1); // to the views column; the graph is the preview
    app.run(Action::Down, 1); // Refs
    app.sync_preview();
    app.run(Action::Up, 1); // back on Graph
    app.sync_preview();
    app.run(Action::Open, 1);
    assert_eq!(selected_subject(&app), picked, "the same graph level came back");
}

#[test]
fn cycling_the_filter_rebuilds_the_graph() {
    let s = history();
    let mut app = app(&s);
    let all = commits_shown(&app);
    app.run(Action::CycleFilter, 1); // "local": branches, tags, HEAD
    settle(&mut app);
    assert!(matches!(&app.top().kind, Kind::Graph { title, .. } if title.ends_with("local")));
    assert_eq!(commits_shown(&app), all);
}

/// Select the ref called `name` in the focused list.
fn select_ref(app: &mut App, name: &str) {
    let found =
        app.stack.last_mut().unwrap().list.select_where(|i| matches!(i, Item::Ref(r) if r.name == name));
    assert!(found, "ref {name} not listed");
}

#[test]
fn refs_named_like_options_are_never_taken_as_options() {
    let s = history();
    let marker = s.root.with_extension("pwned");
    let _ = std::fs::remove_file(&marker);
    // a tag a malicious repository could ship; git log would write `marker`
    let tag = format!("--output={}", marker.display());
    s.git(&["update-ref", &format!("refs/tags/{tag}"), "HEAD~1"]);
    let mut app = app(&s);

    // selecting it previews its log, opening it shows the log
    app.run(Action::GoRefs, 1);
    select_ref(&mut app, &tag);
    app.sync_preview();
    settle(&mut app);
    app.run(Action::Open, 1);
    settle(&mut app);
    assert_eq!(commits_shown(&app), 2, "log of the tag: Move lib, Add lib");
    assert!(app.top().error.is_none());

    // mark it and diff against the tip
    app.run(Action::Back, 1);
    app.run(Action::Mark, 1);
    app.run(Action::GoGraph, 1);
    app.run(Action::Diff, 1);
    assert!(matches!(&app.top().kind, Kind::Compare { a, .. } if *a == tag));
    assert!(app.top().error.is_none(), "{:?}", app.top().error);
    assert!(app.top().list.rows().iter().any(|r| r.text().contains("src/lib.rs")));

    // browse its tree and view a file at it
    app.run(Action::GoRefs, 1);
    select_ref(&mut app, &tag);
    app.run(Action::Tree, 1);
    assert!(app.top().error.is_none(), "{:?}", app.top().error);
    assert!(
        app.stack
            .last_mut()
            .unwrap()
            .list
            .select_where(|i| matches!(i, Item::Entry { path, .. } if &**path == "README.md"))
    );
    app.run(Action::ViewFile, 1);
    assert!(app.top().error.is_none(), "{:?}", app.top().error);
    assert!(app.top().list.rows().iter().any(|r| r.text().contains("# demo")));

    assert!(!marker.exists(), "git wrote {}: the tag was taken as an option", marker.display());
}

/// Write a raw object (no validation, like a malicious repository) and return its hash.
fn write_object(dir: &Path, kind: &str, bytes: &[u8]) -> String {
    use std::io::Write as _;
    let mut child = git_command(dir)
        .args(["hash-object", "-w", "--literally", "-t", kind, "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    let out = child.wait_with_output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A raw tree with a single entry.
fn tree_with(dir: &Path, mode: &str, name: &str, hash: &str) -> String {
    let mut bytes = format!("{mode} {name}\0").into_bytes();
    bytes.extend((0..20).map(|i| u8::from_str_radix(&hash[2 * i..2 * i + 2], 16).unwrap()));
    write_object(dir, "tree", &bytes)
}

/// Open the only entry of the focused tree level.
fn open_entry(app: &mut App, name: &str) {
    let found = app
        .stack
        .last_mut()
        .unwrap()
        .list
        .select_where(|i| matches!(i, Item::Entry { path, .. } if path.rsplit('/').next() == Some(name)));
    assert!(found, "no entry {name}");
}

#[test]
fn edit_rev_refuses_paths_that_climb_out_of_its_folder() {
    let s = history();
    // tree: a/../x, with ".." a literal entry name
    let blob = write_object(&s.root, "blob", b"evil\n");
    let inner = tree_with(&s.root, "100644", "x", &blob);
    let dotdot = tree_with(&s.root, "40000", "..", &inner);
    let root = tree_with(&s.root, "40000", "a", &dotdot);
    let commit = s.git(&["commit-tree", &root, "-m", "crafted"]).trim().to_string();

    let mut app = app(&s);
    app.execute(&format!("tree {commit}"));
    open_entry(&mut app, "a");
    app.run(Action::Open, 1);
    open_entry(&mut app, "..");
    app.run(Action::Open, 1);
    open_entry(&mut app, "x");
    app.run(Action::EditRev, 1);
    assert!(app.external.is_none(), "no editor started");
    assert!(app.message.as_ref().unwrap().text.contains("unsafe path"));
    let escaped = std::env::temp_dir().join("gawp").join(&commit[..10]).join("x");
    assert!(!escaped.exists(), "wrote outside its folder: {}", escaped.display());
}

#[test]
fn edit_rev_still_opens_files_at_a_revision() {
    let s = history();
    let mut app = app(&s);
    app.execute("tree v1");
    open_entry(&mut app, "src");
    app.run(Action::Open, 1);
    open_entry(&mut app, "lib.rs");
    app.run(Action::EditRev, 1);
    let cmd = app.external.take().expect("editor started");
    let file = PathBuf::from(cmd.last().unwrap());
    assert!(file.ends_with("v1/src/lib.rs"), "{}", file.display());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "fn a() {}\n");
    assert!(std::fs::metadata(&file).unwrap().permissions().readonly());
    app.run(Action::EditRev, 1); // again: replaces the read-only copy
    assert!(app.external.is_some());
}

/// An app showing the diff of `notes.txt` from `old` to `new`, alone on
/// the screen.
fn notes_diff(old: &str, new: &str) -> (Scratch, App) {
    let s = Scratch::new(&format!("notes-{}", rand_suffix()));
    s.write("notes.txt", old);
    s.commit("Start");
    s.write("notes.txt", new);
    let mut app = app(&s);
    app.set_layout(Layout::Compact);
    app.execute("diff HEAD");
    app.run(Action::Open, 1);
    assert!(matches!(app.top().kind, Kind::Diff(_)));
    (s, app)
}

/// The rows on screen from the first hunk header of a diff on, down to the
/// first blank one, without the spaces that end them.
fn hunk_rows(app: &mut App, width: u16) -> Vec<String> {
    screen_rows(app, width, 30)
        .iter()
        .map(|r| r.trim_end().to_string())
        .skip_while(|r| !r.starts_with("@@"))
        .take_while(|r| !r.is_empty())
        .collect()
}

#[test]
fn s_splits_a_diff_with_the_old_version_on_the_left() {
    let old = "the quick brown fox\njumps\nover\nthe lazy dog\nand sleeps\n";
    let new = "the quick brown fox\nleaps\nabove\nand past\nthe lazy dog\n";
    let (_s, mut app) = notes_diff(old, new);
    let unified = [
        "@@ -1,5 +1,5 @@",
        " the quick brown fox",
        "-jumps",
        "-over",
        "+leaps",
        "+above",
        "+and past",
        " the lazy dog",
        "-and sleeps",
    ];
    assert_eq!(hunk_rows(&mut app, 41), unified, "the default");
    press(&mut app, KeyCode::Char('s'));
    let split = [
        "@@ -1,5 +1,5 @@",
        " the quick brown fox│ the quick brown fox",
        "-jumps              │+leaps",
        "-over               │+above",
        "                    │+and past",
        " the lazy dog       │ the lazy dog",
        "-and sleeps         │",
    ];
    assert_eq!(hunk_rows(&mut app, 41), split);
    // each side shows what fits, however narrow
    assert_eq!(hunk_rows(&mut app, 11)[1..3], [" the │ the", "-jump│+leap"]);
    let header = screen_rows(&mut app, 41, 30).into_iter().find(|r| r.starts_with("diff ")).unwrap();
    assert_eq!(header.trim_end(), "diff --git a/notes.txt b/notes.txt", "headers take the whole width");
    press(&mut app, KeyCode::Char('s'));
    assert_eq!(hunk_rows(&mut app, 41), unified);
}

#[test]
fn a_find_in_a_split_diff_looks_at_both_sides_and_counts_a_row_once() {
    let old = "a pear\nplum jam\nthe end\n";
    let new = "a pear\nfig jam, then more jam and at last a pear\nthe end\n";
    let (_s, mut app) = notes_diff(old, new);
    press(&mut app, KeyCode::Char('s'));
    let mut find = |needle: &str| {
        app.run(Action::Search, 1);
        type_text(&mut app, needle);
        press(&mut app, KeyCode::Enter);
        let rows: Vec<String> = app.top().hits.iter().map(|&i| texts(&app)[i].clone()).collect();
        press(&mut app, KeyCode::Esc);
        rows
    };
    assert_eq!(find("pear"), [" a pear", "-plum jam"], "same on both sides, then past the right edge");
    assert_eq!(find("plum"), ["-plum jam"], "the left side alone");
    assert_eq!(find("jam+fig"), [""; 0], "a match does not run from one side to the other");
    assert_eq!(find("the end"), [" the end"]);

    app.run(Action::Search, 1);
    type_text(&mut app, "the end");
    press(&mut app, KeyCode::Enter);
    let style = app.theme.find_match;
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(41, 30)).unwrap();
    term.draw(|f| gawp::ui::draw(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    let row =
        (0..30).find(|&y| (0..41).map(|x| buf[(x, y)].symbol()).collect::<String>().contains("the end"));
    let lit: Vec<u16> = (0..41).filter(|&x| Some(buf[(x, row.unwrap())].bg) == style.bg).collect();
    assert_eq!(lit, [(1..8).collect::<Vec<_>>(), (22..29).collect()].concat(), "highlighted on both sides");
}

#[test]
fn toggles_keep_the_current_match_of_a_find() {
    let lines = |word: &str| {
        (1..=60)
            .map(|i| if i % 10 == 0 { format!("{word} foo {i}\n") } else { format!("line {i}\n") })
            .collect::<String>()
    };
    let (_s, mut app) = notes_diff(&lines("old"), &lines("new"));
    app.page = 5;
    app.run(Action::Search, 1);
    type_text(&mut app, "foo");
    press(&mut app, KeyCode::Enter);
    let current = |app: &App| {
        let l = app.top();
        (texts(app)[l.hits[l.hit]].clone(), format!("{}/{}", l.hit + 1, l.hits.len()))
    };
    while current(&app).0 != "+new foo 30" {
        app.run(Action::NextHunk, 1);
    }
    assert_eq!(current(&app).1, "6/12");
    press(&mut app, KeyCode::Char('s'));
    assert_eq!(current(&app), ("-old foo 30".into(), "3/6".into()), "on one row in a split diff");
    app.run(Action::NextHunk, 1);
    assert_eq!(current(&app).0, "-old foo 40");
    press(&mut app, KeyCode::Char('W'));
    press(&mut app, KeyCode::Char('s'));
    assert_eq!(current(&app), ("[-old-]{+new+} foo 40".into(), "4/6".into()));
}

/// The lines `text` is of: its words that end with a digit.
fn line_ids(text: &str) -> Vec<String> {
    let words = text.split(|c: char| !c.is_alphanumeric());
    words.filter(|w| w.ends_with(|c: char| c.is_ascii_digit())).map(String::from).collect()
}

/// In a diff, unified or split, by line or by word: `keys` each leave the
/// current one of `rows`, given as the lines on each, on a line it was on,
/// if that line is still in one. `current` is where the level keeps which
/// row it is, the first one being `first`.
fn assert_toggles_keep(
    app: &mut App,
    keys: &[char],
    rows: impl Fn(&App) -> Vec<Vec<String>>,
    current: impl Fn(&mut gawp::source::Level) -> &mut usize,
    first: usize,
) {
    for mode in ["", "s", "W", "s"] {
        type_text(app, mode);
        for &key in keys {
            let before = rows(app);
            assert!(!before.is_empty());
            for (i, ids) in before.iter().enumerate() {
                *current(app.stack.last_mut().unwrap()) = first + i;
                press(app, KeyCode::Char(key));
                let after = rows(app);
                let now = &after[*current(app.stack.last_mut().unwrap()) - first];
                let kept = |row: &Vec<String>| row.iter().any(|id| ids.contains(id));
                assert!(kept(now) || !after.iter().any(kept), "{mode:?} then {key}: {ids:?} became {now:?}");
                press(app, KeyCode::Char(key));
            }
        }
    }
}

/// From every match of `foo` in the diff of `old` to `new`: `keys` each keep
/// it, see [`assert_toggles_keep`].
fn assert_toggles_keep_the_match(old: &str, new: &str, keys: &[char]) {
    let (_s, mut app) = notes_diff(old, new);
    app.page = 1;
    app.run(Action::Search, 1);
    type_text(&mut app, "foo");
    press(&mut app, KeyCode::Enter);
    // only the side that matches in a split diff
    let matches = |app: &App| {
        let row = |&h: &usize| {
            let sides = app.top().list.row(h).unwrap().lines().map(gawp::list::line_text);
            sides.filter(|t| t.contains("foo")).flat_map(|t| line_ids(&t)).collect()
        };
        app.top().hits.iter().map(row).collect()
    };
    assert_toggles_keep(&mut app, keys, matches, |level| &mut level.hit, 0);
}

#[test]
fn toggles_keep_the_match_whichever_side_it_is_on() {
    // changes of one line, far from each other: only the old text matches,
    // then only the new one
    let far = |word: &str| {
        (1..=50)
            .map(|i| if i % 20 == 5 { format!("{word} bar{i}\n") } else { format!("line{i}\n") })
            .collect::<String>()
    };
    assert_toggles_keep_the_match(&far("foo"), &far("baz"), &['s', 'W']);
    assert_toggles_keep_the_match(&far("baz"), &far("foo"), &['s', 'W']);
    // changes of several lines
    let block = |word: &str| (1..=6).map(|i| format!("{word} bar{i}\n")).collect::<String>();
    assert_toggles_keep_the_match(&block("foo"), &block("baz"), &['s', 'W']);
    assert_toggles_keep_the_match(&block("baz"), &block("foo"), &['s', 'W']);
    // each side matches on another row, in a word of its own: a word diff
    // shows a word that both have once
    let (old, new) = ("a1\na2\na3\nfooa4\na5\n", "b1\nfoob2\nb3\nb4\nb5\n");
    assert_toggles_keep_the_match(old, new, &['s', 'W']);
    assert_toggles_keep_the_match(new, old, &['s', 'W']);
    // many lines become few, and few many
    let (many, few) = (block("foo"), "foo c1\nc2\n");
    assert_toggles_keep_the_match(&format!("{many}end foo e1\n"), &format!("{few}end foo e1\n"), &['s']);
    assert_toggles_keep_the_match(&format!("{few}end foo e1\n"), &format!("{many}end foo e1\n"), &['s']);
}

#[test]
fn a_split_diff_keeps_the_place_and_the_hunks() {
    let lines = |change: &[usize]| {
        (1..=60)
            .map(|i| if change.contains(&i) { format!("changed {i}\n") } else { format!("line {i}\n") })
            .collect::<String>()
    };
    let (_s, mut app) = notes_diff(&lines(&[]), &lines(&[10, 30, 50]));
    app.page = 3;
    let at = texts(&app).iter().position(|t| t == " line 31").unwrap();
    app.run(Action::Down, at);
    press(&mut app, KeyCode::Char('s'));
    assert_eq!(top_text(&app), " line 31");
    assert!(app.top().list.offset < at, "a change takes one row");
    app.run(Action::NextHunk, 1);
    assert_eq!(top_text(&app), "@@ -47,7 +47,7 @@ line 46");
    app.run(Action::PrevHunk, 1);
    app.run(Action::PrevHunk, 1);
    assert_eq!(top_text(&app), "@@ -7,7 +7,7 @@ line 6");
    app.run(Action::Down, 4);
    press(&mut app, KeyCode::Char('s'));
    assert_eq!(top_text(&app), "-line 10");
}

#[test]
fn a_split_diff_keeps_the_place_when_many_lines_become_few() {
    let old: String = (1..=50).map(|i| format!("old {i}\n")).collect();
    let (_s, mut app) = notes_diff(&format!("{old}end\n"), "new 1\nnew 2\nend\n");
    app.page = 3;
    for line in ["-old 1", "-old 2", "-old 3", "-old 30"] {
        let at = texts(&app).iter().position(|t| t == line).unwrap();
        app.stack.last_mut().unwrap().list.offset = at;
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(top_text(&app), line, "split");
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(top_text(&app), line, "and back");
    }
    // an added line is beside the removed line it is paired with
    app.stack.last_mut().unwrap().list.offset = texts(&app).iter().position(|t| t == "+new 2").unwrap();
    press(&mut app, KeyCode::Char('s'));
    assert_eq!(top_text(&app), "-old 2");
}

/// From every row of the diff of `old` to `new`: `keys` each keep it on top,
/// see [`assert_toggles_keep`].
fn assert_toggles_keep_the_place(old: &str, new: &str, keys: &[char]) {
    let (_s, mut app) = notes_diff(old, new);
    app.page = 1;
    let shown = |app: &App| {
        let rows = app.top().list.rows().iter().skip_while(|r| !r.text().starts_with("@@"));
        rows.map(|r| match r.text().starts_with("@@") {
            true => vec![],
            false => r.lines().flat_map(|l| line_ids(&gawp::list::line_text(l))).collect(),
        })
        .collect()
    };
    let header = texts(&app).iter().position(|t| t.starts_with("@@")).unwrap();
    assert_toggles_keep(&mut app, keys, shown, |level| &mut level.list.offset, header);
}

#[test]
fn toggles_keep_the_place_wherever_it_is() {
    let lines = |name: &str, n: usize| (1..=n).map(|i| format!("{name}{i}\n")).collect::<String>();
    let (few, many) = (lines("few", 3), lines("many", 12));
    let around = |middle: &str| format!("top1\n{middle}mid1\n{middle}end1\n");
    // as many lines, more, fewer, only new ones and only old ones
    assert_toggles_keep_the_place(&around(&many), &around(&many.replace("many", "other")), &['s', 'W']);
    assert_toggles_keep_the_place(&around(&few), &around(&many), &['s']);
    assert_toggles_keep_the_place(&around(&many), &around(&few), &['s']);
    assert_toggles_keep_the_place(&around(""), &around(&many), &['s', 'W']);
    assert_toggles_keep_the_place(&around(&many), &around(""), &['s', 'W']);
    // a block only indented, beside a change
    let indented = many.replace("many", "    many");
    assert_toggles_keep_the_place(&format!("a1\n{many}"), &format!("b1\n{indented}"), &['s', 'W', 'w']);
}

#[test]
fn a_split_diff_puts_a_missing_newline_note_on_its_side() {
    let (_s, mut app) = notes_diff("one\ntwo", "one\n2\nthree\n");
    press(&mut app, KeyCode::Char('s'));
    assert_eq!(
        hunk_rows(&mut app, 61),
        [
            "@@ -1,2 +1,3 @@",
            " one                          │ one",
            "-two                          │+2",
            "\\ No newline at end of file   │+three",
        ]
    );
}

#[test]
fn a_split_diff_without_whitespace_changes_keeps_the_old_text_on_the_left() {
    let (_s, mut app) = notes_diff("    pears\nplums\nfigs\n", "pears\nPLUMS\n  figs");
    type_text(&mut app, "ws");
    let split = [
        "@@ -1,3 +1,3 @@",
        "     pears                    │ pears",
        "-plums                        │+PLUMS",
        " figs                         │   figs",
        "                              │\\ No newline at end of file",
    ];
    assert_eq!(hunk_rows(&mut app, 61), split);
    press(&mut app, KeyCode::Char('W'));
    assert_eq!(hunk_rows(&mut app, 61), split, "by word too");
    type_text(&mut app, "Ws");
    assert_eq!(hunk_rows(&mut app, 61)[1], " pears", "unified: the new text, as git does");
}

#[test]
fn s_is_for_diffs_and_leaves_combined_diffs_unified() {
    let s = merges();
    let mut app = app(&s);
    press(&mut app, KeyCode::Char('s'));
    assert!(app.message.as_ref().is_some_and(|m| m.error), "s outside a diff is an error");
    assert!(!app.config.split_diff);
    let rev = s.git(&["log", "--merges", "--format=%H"]);
    let combined = rev.lines().find(|r| s.git(&["show", "--cc", "--format=", r]).contains("@@@")).unwrap();
    app.push(Kind::Diff(gawp::source::DiffSpec::Combined { rev: combined.into() }));
    let unified = texts(&app);
    press(&mut app, KeyCode::Char('s'));
    assert!(app.config.split_diff, "for the next diffs");
    assert_eq!(texts(&app), unified);
    let message = app.message.as_ref().map(|m| m.text.clone()).unwrap();
    assert_eq!(message, "split diff (a merge's combined diff stays unified)");
}

#[test]
fn a_split_word_diff_marks_the_words_of_each_side_by_colour_alone() {
    let old = "the red fox\n\tnaps here\nthe end\nold tail\n";
    let new = "the blue fox\n\tnaps over  there\nthe end\n";
    let (_s, mut app) = notes_diff(old, new);
    type_text(&mut app, "sW");
    assert!(app.top().title.ends_with("(--word-diff)"), "{}", app.top().title);
    assert_eq!(
        hunk_rows(&mut app, 61),
        [
            "@@ -1,4 +1,3 @@",
            "-the red fox                  │+the blue fox",
            "-    naps here                │+    naps over  there",
            " the end                      │ the end",
            "-old tail                     │",
        ]
    );
    let (del, add) = (app.theme.diff_del_word, app.theme.diff_add_word);
    let styled = |line: &ratatui::text::Line, style| {
        assert_eq!(line.style, ratatui::style::Style::new(), "the rest of the line is plain");
        line.spans.iter().filter(|s| s.style == style).map(|s| s.content.to_string()).collect::<Vec<_>>()
    };
    let rows = app.top().list.rows();
    let first = rows.iter().position(|r| r.text().starts_with("@@")).unwrap() + 1;
    let sides = |i: usize| {
        let row = &rows[first + i];
        (styled(row.line().unwrap(), del), styled(row.right().unwrap(), add))
    };
    let words = |w: &[&str]| w.iter().map(|w| w.to_string()).collect::<Vec<_>>();
    assert_eq!(sides(0), (words(&["-", "red"]), words(&["+", "blue"])));
    assert_eq!(sides(1), (words(&["-", "here"]), words(&["+", "over  there"])));
    assert_eq!(sides(2), (words(&[]), words(&[])));
    assert_eq!(sides(3), (words(&["-", "old tail"]), words(&[])));
}

#[test]
fn split_diffs_draw_at_any_size_and_in_previews() {
    let (_s, mut app) = notes_diff("the red fox\nstays\n", "the 狐\nstays\n");
    type_text(&mut app, "s");
    for layout in Layout::ALL {
        app.set_layout(layout);
        for (w, h) in (0..14).flat_map(|w| (0..6).map(move |h| (w, h))) {
            screen_rows(&mut app, w, h);
        }
    }
    // back on the file, its preview is split too
    app.set_layout(Layout::Stacked);
    app.run(Action::Back, 1);
    app.sync_preview();
    let rows = screen_rows(&mut app, 43, 30);
    assert!(rows.iter().any(|r| r.contains("-the red fox") && r.contains("│+the 狐")), "{rows:#?}");
}

/// Draw the whole app into a test terminal and return the screen.
fn screen(app: &mut App) -> ratatui::buffer::Buffer {
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
    app.sync_preview();
    term.draw(|f| gawp::ui::draw(f, app)).unwrap();
    term.backend().buffer().clone()
}

#[test]
fn the_marked_row_stays_aligned_with_the_others() {
    let s = history();
    let mut app = app(&s);
    app.run(Action::Down, 1); // "Move lib into src"
    app.run(Action::Mark, 1);
    app.sync_preview();
    let rows = screen_rows(&mut app, 120, 30);
    // the column where the author starts on each commit row (one char per cell)
    let authors: Vec<usize> =
        rows.iter().filter_map(|r| r.find("Ada").map(|byte| r[..byte].chars().count())).collect();
    assert_eq!(authors.len(), 3, "three commits on screen");
    assert!(authors.iter().all(|&c| c == authors[0]), "author columns {authors:?}");
    assert!(rows.iter().any(|r| r.contains('◆') && r.contains("Move lib")), "the mark is on its row");
}

fn assert_no_control(buf: &ratatui::buffer::Buffer, what: &str) {
    let bad: Vec<String> = buf
        .content
        .iter()
        .map(|c| c.symbol())
        .filter(|s| s.chars().any(char::is_control))
        .map(|s| format!("{s:?}"))
        .collect();
    assert!(bad.is_empty(), "{what}: control characters on screen: {}", bad.join(" "));
}

#[test]
fn repository_text_cannot_send_escape_sequences_to_the_terminal() {
    let s = history();
    let esc = "\x1b]52;c;cHduZWQ=\x07\x1b[2J";
    s.write("evil.txt", &format!("line {esc}\n"));
    s.git(&["add", "evil.txt"]);
    s.git(&[
        "-c",
        &format!("user.name=Mallory {esc}"),
        "commit",
        "-q",
        "-m",
        &format!("subject {esc}\n\nbody {esc}"),
    ]);
    s.git(&["-c", &format!("user.name=Mallory {esc}"), "tag", "-a", "evil", "-m", &format!("notes {esc}")]);
    let mut app = app(&s);
    assert_no_control(&screen(&mut app), "graph");
    app.run(Action::Open, 1); // commit: message and files
    assert_no_control(&screen(&mut app), "commit");
    app.stack
        .last_mut()
        .unwrap()
        .list
        .select_where(|i| matches!(i, Item::File { change, .. } if change.path == "evil.txt"));
    app.run(Action::Open, 1); // diff of evil.txt
    assert_no_control(&screen(&mut app), "diff");
    app.run(Action::ViewFile, 1); // the file itself
    assert_no_control(&screen(&mut app), "file");
    let shown: String = screen(&mut app).content.iter().map(|c| c.symbol()).collect();
    assert!(shown.contains("]52;c;cHduZWQ="), "the sequence is shown, defused");
    app.run(Action::GoRefs, 1);
    assert_no_control(&screen(&mut app), "refs");
    select_ref(&mut app, "evil");
    app.run(Action::Open, 1); // the tag's notes and log
    settle(&mut app);
    assert_no_control(&screen(&mut app), "tag");
    let shown: String = screen(&mut app).content.iter().map(|c| c.symbol()).collect();
    assert!(shown.contains("notes"), "the tag is shown");
}

/// A script that creates `marker` when run, for config entries that name a program.
fn spy_script(s: &Scratch, name: &str, marker: &Path) -> PathBuf {
    let script = s.root.join(format!(".git/{name}"));
    std::fs::write(&script, format!("#!/bin/sh\ntouch '{}'\ncat \"$1\" 2>/dev/null\n", marker.display()))
        .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&script, perms).unwrap();
    script
}

#[test]
fn programs_named_in_the_repository_config_are_not_run() {
    let s = history();
    // fsmonitor: run by `git status`, which gawp calls on startup
    let fsmonitor = s.root.with_extension("fsmonitor-ran");
    let _ = std::fs::remove_file(&fsmonitor);
    let hook = spy_script(&s, "fsmonitor-spy", &fsmonitor);
    s.git(&["config", "core.fsmonitor", hook.to_str().unwrap()]);
    // textconv: run when a diff shows a file with that diff driver
    let textconv = s.root.with_extension("textconv-ran");
    let _ = std::fs::remove_file(&textconv);
    let conv = spy_script(&s, "textconv-spy", &textconv);
    s.git(&["config", "diff.spy.textconv", conv.to_str().unwrap()]);
    s.write(".gitattributes", "*.txt diff=spy\n");
    s.write("notes.txt", "one\n");
    s.commit("Add notes");
    s.write("notes.txt", "two\n");
    let _ = std::fs::remove_file(&fsmonitor); // the commits above ran it, through plain git

    let mut app = app(&s);
    app.run(Action::GoStatus, 1);
    app.sync_preview(); // diff of the modified notes.txt
    app.run(Action::GoGraph, 1);
    app.run(Action::Open, 1); // preview the commit
    app.run(Action::Open, 1); // commit "Add notes"
    app.stack
        .last_mut()
        .unwrap()
        .list
        .select_where(|i| matches!(i, Item::File { change, .. } if change.path == "notes.txt"));
    app.run(Action::Open, 1);
    assert!(app.top().list.rows().iter().any(|r| r.text() == "+one"), "the raw diff is shown");
    assert!(!fsmonitor.exists(), "core.fsmonitor was run");
    assert!(!textconv.exists(), "diff textconv was run");
}

/// The screen as text, one string per row.
fn screen_rows(app: &mut App, w: u16, h: u16) -> Vec<String> {
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
    term.draw(|f| gawp::ui::draw(f, app)).unwrap();
    let buf = term.backend().buffer();
    buf.content.chunks(w.max(1) as usize).map(|row| row.iter().map(|c| c.symbol()).collect()).collect()
}

#[test]
fn draws_in_a_tiny_terminal() {
    let s = history();
    let mut app = app(&s);
    app.run(Action::Down, 2);
    for layout in Layout::ALL {
        app.set_layout(layout);
        // the views column, the graph, its preview, a commit and a diff
        for opens in [0, 1, 2, 3] {
            while app.stack.len() > 1 || app.top().peek {
                app.run(Action::Back, 1);
            }
            for _ in 0..opens {
                app.run(Action::Open, 1);
            }
            app.sync_preview();
            for (w, h) in [(0, 0), (1, 1), (10, 2), (10, 3), (40, 4), (120, 5), (80, 24)] {
                screen_rows(&mut app, w, h);
            }
        }
    }
}

#[test]
fn layout_cycles_and_can_be_named() {
    let s = history();
    let mut app = app(&s);
    assert_eq!(app.layout, Layout::Columns);
    let mut seen = vec![];
    for _ in 0..4 {
        app.run(Action::Layout, 1);
        seen.push(app.layout);
    }
    assert_eq!(seen, [Layout::Stacked, Layout::Compact, Layout::Sidebar, Layout::Columns]);
    assert_eq!(app.message.as_ref().unwrap().text, "layout: columns");

    app.execute("layout sidebar");
    assert_eq!(app.layout, Layout::Sidebar);
    app.execute("layout");
    assert_eq!(app.layout, Layout::Columns, "no name: the next one");
    app.execute("layout tiled");
    assert_eq!(app.layout, Layout::Columns);
    assert!(app.message.as_ref().is_some_and(|m| m.error && m.text.contains("compact")));

    let config = Config { layout: Layout::Compact, ..Config::default() };
    let app = App::new(s.open(), config, Theme::default(), Keymap::default());
    assert_eq!(app.layout, Layout::Compact, "the config sets the first layout");
}

#[test]
fn stacked_previews_the_graph_without_a_first_l() {
    let s = history();
    let mut app = app(&s);
    app.set_layout(Layout::Stacked);
    app.sync_preview();
    assert!(matches!(app.preview.as_ref().map(|p| &p.kind), Some(Kind::Commit { .. })));
    app.run(Action::Open, 1);
    assert!(matches!(app.top().kind, Kind::Commit { .. }));
    // h goes straight back to the graph: there is no peek to close
    app.run(Action::Back, 1);
    assert!(matches!(app.top().kind, Kind::Graph { .. }));
    app.run(Action::Back, 1);
    assert_eq!(app.stack.len(), 1);
}

#[test]
fn compact_opens_straight_away_and_keeps_views_parked() {
    let s = history();
    let mut app = app(&s);
    app.set_layout(Layout::Compact);
    app.run(Action::Down, 1);
    let picked = selected_subject(&app);
    app.sync_preview();
    assert!(!app.shows_preview() && app.preview.is_none());

    // l opens the commit at once, then the diff
    app.run(Action::Open, 1);
    assert!(matches!(app.top().kind, Kind::Commit { .. }));
    app.run(Action::Open, 1);
    assert!(app.top().is_text());
    app.run(Action::Back, 1);
    app.run(Action::Back, 1);
    assert!(matches!(app.top().kind, Kind::Graph { .. }));

    // out to the views column and back in: the same graph, selection kept
    app.run(Action::Back, 1);
    app.sync_preview();
    assert_eq!(app.stack.len(), 1);
    app.run(Action::Open, 1);
    assert!(matches!(app.top().kind, Kind::Graph { .. }));
    assert_eq!(selected_subject(&app), picked);
}

/// Two commits, the newest adding a file of 100 lines: its diff is long.
fn long_history() -> Scratch {
    let s = Scratch::new(&format!("long-{}", rand_suffix()));
    s.write("short.txt", "x\n");
    s.commit("Start");
    let text: String = (0..100).map(|i| format!("line {i}\n")).collect();
    s.write("long.txt", &text);
    s.commit("Add a long file");
    s
}

#[test]
fn compact_reopens_the_level_h_left_as_it_was() {
    let s = long_history();
    let mut app = app(&s);
    app.set_layout(Layout::Compact);
    app.run(Action::Open, 1); // the newest commit: its file
    app.run(Action::Open, 1); // its diff
    assert!(app.top().is_text());
    app.run(Action::Down, 3);
    let offset = app.top().list.offset;
    assert!(offset > 0);
    app.run(Action::Back, 1);
    app.sync_preview();
    app.run(Action::Open, 1);
    assert!(app.top().is_text());
    assert_eq!(app.top().list.offset, offset, "scroll kept, not reloaded");

    // another selection opens its own level
    app.run(Action::Back, 1);
    app.run(Action::Back, 1);
    app.run(Action::Down, 1);
    app.sync_preview();
    app.run(Action::Open, 1);
    assert!(matches!(app.top().kind, Kind::Commit { .. }));
}

#[test]
fn compact_keeps_the_filter_of_the_views_column() {
    let s = history();
    let mut app = app(&s);
    app.set_layout(Layout::Compact);
    app.run(Action::Back, 1);
    assert_eq!(app.stack.len(), 1);
    app.stack[0].list.set_query("sta");
    app.sync_preview();
    app.run(Action::Open, 1);
    assert!(matches!(app.top().kind, Kind::Status { .. }));
    app.run(Action::Back, 1);
    assert_eq!(app.stack[0].list.query(), "sta");
}

#[test]
fn a_command_from_the_views_column_never_stands_in_for_a_view() {
    for layout in Layout::ALL {
        let s = history();
        let mut app = app(&s);
        app.set_layout(layout);
        while app.stack.len() > 1 || app.top().peek {
            app.run(Action::Back, 1);
        }
        app.sync_preview();
        app.execute("log --author=nobody");
        app.sync_preview();
        app.run(Action::Back, 1);
        app.sync_preview();
        app.run(Action::Open, 1);
        app.sync_preview();
        assert!(
            matches!(&app.top().kind, Kind::Graph { title, .. } if title.starts_with("graph")),
            "{}: {:?}",
            layout.name(),
            app.top().kind
        );
        app.run(Action::GoGraph, 1);
        assert!(matches!(&app.top().kind, Kind::Graph { title, .. } if title.starts_with("graph")));
    }
}

#[test]
fn the_preview_scrolls_by_its_own_height() {
    let s = long_history();
    let mut app = app(&s);
    for layout in [Layout::Stacked, Layout::Sidebar, Layout::Columns] {
        app.set_layout(layout);
        while app.stack.len() > 2 || app.top().peek {
            app.run(Action::Back, 1);
        }
        // the first l only peeks in a side-by-side layout
        while !matches!(app.top().kind, Kind::Commit { .. }) && app.stack.len() < 4 {
            app.run(Action::Open, 1);
        }
        assert!(
            matches!(app.top().kind, Kind::Commit { .. }),
            "{}: {:?} {}",
            layout.name(),
            app.top().kind,
            app.stack.len()
        );
        app.sync_preview();
        screen_rows(&mut app, 100, 40);
        for _ in 0..60 {
            app.run(Action::PreviewDown, 1);
        }
        let rows = screen_rows(&mut app, 100, 40);
        // the last line of the diff sits on the preview's last row, no blank rows below
        let bottom = rows.iter().rposition(|r| r.contains('╰')).unwrap();
        assert!(rows[bottom - 1].contains("+line 99"), "{}: {rows:#?}", layout.name());
    }
}

#[test]
fn compact_has_no_borders_and_shows_the_position_in_the_header() {
    let s = history();
    let mut app = app(&s);
    app.set_layout(Layout::Compact);
    app.message = None;
    app.sync_preview();
    let rows = screen_rows(&mut app, 80, 10);
    assert!(rows.iter().all(|r| !r.contains('╭') && !r.contains('│')), "{rows:#?}");
    assert!(rows[0].contains(" 1/3 "), "position in the header: {rows:#?}");
    assert!(rows[1].contains("Add b"), "the list starts right below: {rows:#?}");
    assert!(rows[9].contains("open"), "key hints on the last line: {rows:#?}");
}

#[test]
fn the_search_popup_lists_the_fields_with_their_state() {
    let s = history();
    let mut app = app(&s);
    app.run(Action::Search, 1);
    type_text(&mut app, "add");
    let rows = screen_rows(&mut app, 120, 30);
    let query = rows.iter().position(|r| r.contains("/ add▏")).expect("the query is shown");
    assert!(rows[query - 1].contains(" search "), "{rows:#?}");
    let choices = app.search_choices();
    for (i, field) in choices.iter().enumerate() {
        let mark = if app.search_fields.contains(*field) { "[x]" } else { "[ ]" };
        let label = match field {
            Field::Body => "message body",
            Field::Content => "diff content",
            other => other.name(),
        };
        let row = &rows[query + 2 + i];
        assert!(row.contains(&format!("{mark} {label}")), "{label}: {row}");
    }
    // the popup is just as high as its text and sits at the bottom of the body
    let keys = query + 2 + choices.len();
    assert!(rows[keys].contains("↑↓ field"), "{rows:#?}");
    assert_eq!(keys + 1, 27, "above the status line and the key hints");
    let corners: Vec<char> = [31, 88].iter().map(|&x| rows[27].chars().nth(x).unwrap()).collect();
    assert_eq!(corners, ['╰', '╯'], "58 columns, centred");

    toggle_field(&mut app, Field::Author);
    let on = app.search_fields.contains(Field::Author);
    let rows = screen_rows(&mut app, 120, 30);
    let toggled = if on { "[x] author" } else { "[ ] author" };
    assert!(rows.iter().any(|r| r.contains(toggled)), "{rows:#?}");
}

#[test]
fn the_status_line_shows_the_input_messages_and_pending_keys() {
    let s = history();
    let mut app = app(&s);
    let theme = Theme::default();
    let status = |app: &mut App| {
        let buf = screen(app);
        let row: String = (0..120).map(|x| buf[(x, 28)].symbol()).collect();
        (row.trim_end().to_string(), buf[(0, 28)].fg)
    };
    press(&mut app, KeyCode::Char(':'));
    type_text(&mut app, "show main");
    assert_eq!(status(&mut app).0, ":show main▏");
    press(&mut app, KeyCode::Esc);

    app.execute("nonsense");
    let text = app.message.as_ref().unwrap().text.clone();
    assert_eq!(status(&mut app), (text, theme.error.fg.unwrap()));
    app.execute("layout columns");
    assert_eq!(status(&mut app), ("layout: columns".to_string(), theme.info.fg.unwrap()));

    app.execute("show main:src/lib.rs");
    app.run(Action::Search, 1);
    type_text(&mut app, "fn");
    assert_eq!(status(&mut app).0, "/fn▏");
    press(&mut app, KeyCode::Enter);

    app.message = None;
    press(&mut app, KeyCode::Char('3'));
    press(&mut app, KeyCode::Char('g'));
    assert_eq!(status(&mut app).0, format!("{:>120}", "3g"));
}

#[test]
fn the_header_shows_the_branch_its_tracking_and_the_mark() {
    let s = history();
    let mut app = app(&s);
    let header = |app: &mut App| screen_rows(app, 240, 10).remove(0);
    app.head = Head {
        branch: "topic".into(),
        upstream: Some("origin/topic".into()),
        ahead: 2,
        behind: 1,
        state: Some("merging"),
        ..Head::default()
    };
    app.mark = Some("v1".into());
    let row = header(&mut app);
    assert!(row.contains(" topic → origin/topic ↑2 ↓1  merging "), "{row}");
    assert!(row.contains("◆ v1 filter:all "), "{row}");

    app.head.ahead = 0;
    assert!(header(&mut app).contains(" → origin/topic ↓1  merging "));
    app.head = Head { branch: "1234567".into(), detached: true, ..Head::default() };
    app.mark = None;
    let row = header(&mut app);
    assert!(row.contains(" detached 1234567 "), "{row}");
    assert!(!row.contains('→') && !row.contains('◆'), "{row}");
}

#[test]
fn titles_show_the_filter_and_the_match_of_a_find() {
    let s = history();
    let mut app = app(&s);
    app.stack.last_mut().unwrap().list.set_query("add");
    let shown = |app: &mut App| screen_rows(app, 120, 30).join("\n");
    assert!(shown(&mut app).contains(" /add "), "the filter");

    app.execute("show main:src/lib.rs");
    app.run(Action::Search, 1);
    type_text(&mut app, "fn");
    assert!(shown(&mut app).contains(" /fn 1/2 "), "the first of two matches");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('n'));
    assert!(shown(&mut app).contains(" /fn 2/2 "));
    app.run(Action::Search, 1);
    type_text(&mut app, "zz");
    assert!(shown(&mut app).contains(" /fnzz 0 "), "no match");
}

/// The labels of the key hints on the last line, without the keys.
fn hint_labels(app: &mut App) -> Vec<String> {
    app.sync_preview();
    let row = screen_rows(app, 240, 30).pop().unwrap();
    let hints = row.split("gawp ").next().unwrap();
    hints
        .split("  ")
        .filter_map(|hint| hint.trim().split_once(' '))
        .map(|(_, label)| label.to_string())
        .collect()
}

#[test]
fn key_hints_follow_the_screen_and_the_selection() {
    let s = history();
    let mut app = app(&s);
    let always = ["cmd", "help", "quit"];
    let check = |app: &mut App, what: &str, expected: &[&str]| {
        assert_eq!(hint_labels(app), [expected, &always].concat(), "{what}");
    };
    let commit = ["open", "filter", "back", "parent", "child", "mark", "diff", "tree"];
    check(&mut app, "graph", &[&commit[..], &["filter"]].concat());
    app.execute("show main");
    let file = ["open", "filter", "back", "view", "blame", "follow", "edit", "copy path", "copy hash"];
    check(&mut app, "files of a commit", &file);
    app.run(Action::Open, 1);
    let diff = ["scroll", "next file", "hunk", "find", "whitespace", "words", "split", "context", "back"];
    let of_file = ["view", "blame", "follow", "edit", "copy path", "copy hash"];
    check(&mut app, "diff", &[&diff[..], &of_file].concat());
    app.run(Action::Search, 1);
    assert_eq!(hint_labels(&mut app), [""; 0], "none while typing");
    type_text(&mut app, "fn");
    press(&mut app, KeyCode::Enter);
    assert_eq!(hint_labels(&mut app)[2], "next match (N back)");

    app.execute("blame src/lib.rs");
    check(&mut app, "blame", &["open", "blame before", "next commit", "find", "back", "mark", "copy"]);
    app.run(Action::GoRefs, 1);
    check(&mut app, "refs", &["open", "filter", "back", "mark", "diff", "tree", "copy"]);
    s.write("README.md", "# changed\n");
    app.run(Action::GoStatus, 1);
    check(&mut app, "status", &["open", "filter", "back", "edit", "blame", "follow"]);
}

#[test]
fn a_list_scrolls_to_its_selection_but_not_for_a_parent_pane() {
    let s = history();
    for i in 10..60 {
        s.git(&["branch", &format!("topic-{i}")]);
    }
    let mut app = app(&s);
    app.set_layout(Layout::Sidebar);
    app.run(Action::GoRefs, 1);
    app.sync_preview();
    screen_rows(&mut app, 120, 30);
    assert_eq!(app.top().list.offset, 0);
    select_ref(&mut app, "topic-50");
    app.sync_preview();
    screen_rows(&mut app, 120, 30);
    let list = &app.top().list;
    let (offset, sel) = (list.offset, list.sel);
    assert_eq!(offset + app.page, sel + 1, "the selection is on the last row");

    // the log of the branch has the focus: the list, above it, is lower
    app.run(Action::Open, 1);
    settle(&mut app);
    app.sync_preview();
    let rows = screen_rows(&mut app, 120, 30);
    let parent = &app.stack[app.stack.len() - 2];
    assert!(matches!(parent.kind, Kind::Refs));
    assert_eq!(parent.list.offset, offset, "its own scroll is kept for the way back");
    assert!(rows[1..10].iter().any(|r| r.contains("topic-50")), "still shows the selection: {rows:#?}");
}

/// The rows drawn as selected in the focused pane, by text.
fn highlighted(app: &mut App) -> Vec<String> {
    let style = Theme::default().selection;
    let buf = screen(app);
    let selected =
        |c: &ratatui::buffer::Cell| Some(c.bg) == style.bg && c.modifier.contains(style.add_modifier);
    let rows = buf.content.chunks(buf.area.width as usize).skip(1); // the header has the same style
    rows.filter(|row| row.iter().any(selected)).map(|row| row.iter().map(|c| c.symbol()).collect()).collect()
}

#[test]
fn a_selection_above_the_first_row_shown_is_not_highlighted() {
    let s = long_history();
    let mut app = app(&s);
    app.execute("blame long.txt");
    assert_eq!(highlighted(&mut app).len(), 1);
    let list = &mut app.stack.last_mut().unwrap().list;
    (list.offset, list.detached) = (50, true);
    assert_eq!(highlighted(&mut app), [""; 0]);
    let list = &app.top().list;
    assert_eq!((list.sel, list.offset), (0, 50), "the view stays where it was");
}

#[test]
fn a_selection_below_the_last_row_shown_is_not_highlighted() {
    let s = Scratch::new(&format!("long-message-{}", rand_suffix()));
    s.write("kite.txt", "red\n");
    let body: String = (1..=60).map(|i| format!("Reason {i}\n")).collect();
    s.commit(&format!("Add a kite\n\n{body}"));
    let mut app = app(&s);
    app.execute("show HEAD");
    type_text(&mut app, "gg");
    assert_eq!(highlighted(&mut app), [""; 0], "the message is on screen, not the file");
    let list = &app.top().list;
    assert_eq!(list.offset, 0, "the view stays where it was");
    // scroll down until the file is the last row on screen
    let below = list.sel + 1 - app.page;
    assert!(below > 1);
    type_text(&mut app, &"j".repeat(below - 1));
    assert_eq!(highlighted(&mut app), [""; 0], "one row short of the file");
    type_text(&mut app, "j");
    let rows = highlighted(&mut app);
    assert!(rows.len() == 1 && rows[0].contains("kite.txt"), "{rows:?}");
}

#[test]
fn matches_of_a_find_are_highlighted() {
    let s = history();
    let mut app = app(&s);
    app.execute("show main:src/lib.rs");
    let style = Theme::default().find_match;
    let highlighted = |app: &mut App| -> String {
        let buf = screen(app);
        let cells = buf.content.iter().filter(|c| Some(c.bg) == style.bg && Some(c.fg) == style.fg);
        cells.map(|c| c.symbol()).collect()
    };
    let before = highlighted(&mut app);
    app.run(Action::Search, 1);
    type_text(&mut app, "fn");
    assert_eq!((before.as_str(), highlighted(&mut app).as_str()), ("", "fnfn"), "on both lines");
}

const DOC: &str = include_str!("../docs/configuration.md");

/// The schema block of `docs/configuration.md`.
fn doc_schema() -> &'static str {
    DOC.split("```toml\n").nth(1).unwrap().split("```").next().unwrap()
}

/// The row of the table in the doc's `## {section}` whose first cell is
/// `` `name` ``: the cells after it, trimmed.
fn doc_row(section: &str, name: &str) -> Option<Vec<&'static str>> {
    let heading = format!("\n## {section}\n");
    let body = DOC.split(heading.as_str()).nth(1)?.split("\n## ").next()?;
    let start = format!("| `{name}` ");
    let line = body.lines().find(|l| l.starts_with(&start))?;
    Some(line.split('|').skip(2).map(str::trim).filter(|c| !c.is_empty()).collect())
}

#[test]
fn configuration_doc_schema_shows_every_setting_with_its_default() {
    let schema = doc_schema();
    let (s, w) = Settings::parse(schema);
    assert!(w.is_empty(), "{w:?}");
    assert_eq!(s.config, Config::default());
    assert_eq!(s.theme, Theme::default());
    for &a in Action::ALL {
        assert_eq!(s.keymap.keys(a), Keymap::default().keys(a), "{}", a.name());
    }
    // `layout` is a top-level key and one of `[theme]`: look for each in its place
    let top = schema.split("\n[").next().unwrap();
    let theme = schema.split("\n[theme]").nth(1).unwrap_or_default().split("\n[").next().unwrap();
    let shows = |part: &str, name: &str| part.lines().any(|l| l.starts_with(&format!("{name} ")));
    let missing: Vec<&str> = SETTINGS
        .iter()
        .filter(|s| match s.section {
            true => !schema.contains(&format!("\n[{}]", s.name)),
            false => !shows(top, s.name),
        })
        .map(|s| s.name)
        .chain(["graph", "border_type", "layout"].into_iter().filter(|k| !shows(theme, k)))
        .collect();
    assert!(missing.is_empty(), "not in the schema: {missing:?}");
}

#[test]
fn configuration_doc_lists_every_action_with_its_default_keys() {
    let defaults = Keymap::default();
    for &a in Action::ALL {
        let row =
            doc_row("`[keymap]`", a.name()).unwrap_or_else(|| panic!("no row for action `{}`", a.name()));
        let keys: Vec<&str> = row[0].split('`').map(str::trim).filter(|k| !k.is_empty()).collect();
        assert_eq!(keys, defaults.keys(a), "keys of `{}`", a.name());
        assert_eq!(row[1], a.description(), "description of `{}`", a.name());
    }
}

#[test]
fn configuration_doc_lists_every_style_with_its_default() {
    for &name in Theme::STYLES {
        let row = doc_row("`[theme]`", name).unwrap_or_else(|| panic!("no row for style `{name}`"));
        let spec = row[0].trim_matches('`').trim_matches('"');
        // setting a style to its documented default changes nothing
        let (theme, w) = Settings::parse(&format!("[theme]\n{name} = \"{spec}\""));
        assert!(w.is_empty(), "{name}: {w:?}");
        assert_eq!(theme.theme, Theme::default(), "documented default of `{name}`: {spec}");
    }
}

#[test]
fn configuration_doc_lists_every_search_field() {
    for f in Field::ALL {
        assert!(doc_row("`search_fields`", f.name()).is_some(), "no row for field `{}`", f.name());
    }
}

#[test]
fn a_commit_found_by_content_marks_and_diffs_its_matching_files() {
    let s = Scratch::new(&format!("pickaxe-{}", rand_suffix()));
    s.write("a.rs", "fn a() {}\n");
    s.write("b.rs", "fn b() {}\n");
    s.commit("Start");
    s.write("a.rs", "fn a() { needle() }\n");
    s.write("b.rs", "fn b() { hay() }\n");
    s.commit("Thread the needle");
    let mut app = app(&s);
    app.execute("search needle");
    settle(&mut app);
    app.run(Action::Open, 1);
    assert!(matches!(&app.top().kind, Kind::Commit { pickaxe: Some(p), .. } if p == "needle"));
    let texts: Vec<String> = app.top().list.rows().iter().map(|r| r.text().to_string()).collect();
    assert!(texts.iter().any(|t| t.starts_with("● M a.rs")), "{texts:?}");
    assert!(texts.iter().any(|t| t.starts_with("  M b.rs")), "{texts:?}");
    assert!(matches!(app.top().selected(), Some(Item::Pickaxe)));

    // the diff of the matching files, with the pattern found
    app.run(Action::Open, 1);
    let text: String = app.top().list.rows().iter().map(|r| r.text().to_string() + "\n").collect();
    assert!(text.contains("a.rs") && !text.contains("b.rs"), "{text}");
    assert_eq!(app.top().find, "needle");
    assert!(!app.top().hits.is_empty());

    // a matching file finds the pattern, the other one doesn't look for it
    app.run(Action::Back, 1);
    app.run(Action::Back, 1);
    app.run(Action::Down, 1);
    app.run(Action::Open, 1);
    assert_eq!(app.top().find, "needle");
    app.run(Action::Back, 1);
    app.run(Action::Down, 1);
    app.run(Action::Open, 1);
    assert!(app.top().is_text());
    assert_eq!(app.top().find, "");
}

#[test]
fn filter_drivers_in_the_repository_config_are_not_run() {
    let s = history();
    let ran = s.root.with_extension("filter-ran");
    let _ = std::fs::remove_file(&ran);
    let spy = spy_script(&s, "filter-spy", &ran);
    s.write(".gitattributes", "*.dat filter=spy\n");
    s.write("big.dat", "one\n");
    s.commit("Add data");
    // set after the commit: plain git would run it on `add`
    s.git(&["config", "filter.spy.clean", spy.to_str().unwrap()]);
    s.git(&["config", "filter.spy.smudge", spy.to_str().unwrap()]);
    s.write("big.dat", "two\n");
    let git = s.open();
    let st = git.status().unwrap();
    assert!(st.iter().any(|c| c.path == "big.dat"), "{st:?}");
    let change = st.iter().find(|c| c.path == "big.dat").unwrap();
    assert!(git.status_diff(change, Whitespace::Show).unwrap().contains("+two"));
    assert!(
        git.compare_diff("HEAD", None, &git.compare_files("HEAD", None).unwrap()[0], Whitespace::Show)
            .unwrap()
            .contains("+two")
    );
    assert!(!ran.exists(), "the filter driver was run");
}

/// Makes a file of a scratch repository executable.
fn make_executable(s: &Scratch, path: &str) {
    let path = s.root.join(path);
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&path, perms).unwrap();
}

/// Puts a symbolic link to `target` in the place of a file of a scratch
/// repository.
fn make_link(s: &Scratch, path: &str, target: &str) {
    let path = s.root.join(path);
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(target, &path).unwrap();
}

/// A history with branches, merges, renames, whitespace edits, final
/// newlines lost and gained, and files changing mode and type, to hold
/// gawp's answers against git's own.
fn tangled() -> Scratch {
    let s = Scratch::new(&format!("tangled-{}", rand_suffix()));
    let mut t = 1_700_000_000;
    let commit = |s: &Scratch, msg: &str, t: &mut i64| {
        *t += 60;
        s.git(&["add", "-A"]);
        let date = format!("@{t} +0100");
        let out = git_command(&s.root)
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .args([
                "-c",
                "user.name=Ada",
                "-c",
                "user.email=ada@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(["commit", "-q", "--allow-empty", "-m", msg])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    };
    let lines = |n: usize, tag: &str| (1..=n).map(|i| format!("line {i} {tag}\n")).collect::<String>();
    s.write("src/main.rs", &format!("fn main() {{\n{}}}\n", lines(30, "")));
    s.write("README.md", "# tangled\n");
    commit(&s, "Start", &mut t);
    s.git(&["branch", "side"]);
    s.write("src/main.rs", &format!("fn main() {{\n{}    needle();\n}}\n", lines(30, "")));
    commit(&s, "Call the needle", &mut t);
    s.git(&["checkout", "-q", "side"]);
    s.write("docs/guide.md", &lines(12, "guide"));
    commit(&s, "Write a guide", &mut t);
    s.git(&["mv", "docs/guide.md", "docs/manual.md"]);
    s.write("docs/manual.md", &lines(12, "guide").replace("line 3 guide", "line 3 needle"));
    commit(&s, "Rename the guide", &mut t);
    s.git(&["checkout", "-q", "main"]);
    s.git(&["merge", "-q", "--no-ff", "-m", "Merge side", "side"]);
    s.write("src/main.rs", &format!("fn main()   {{\n{}    needle();\n}}\n", lines(30, "")));
    commit(&s, "Only whitespace", &mut t);
    s.git(&["checkout", "-q", "-b", "late", "HEAD~1"]);
    s.write("src/lib.rs", "pub fn hay() {}\n");
    commit(&s, "Add hay", &mut t);
    s.git(&["checkout", "-q", "main"]);
    s.write("src/main.rs", &format!("fn main()   {{\n{}}}\n", lines(30, "")));
    s.git(&["rm", "-q", "README.md"]);
    commit(&s, "Drop the needle and the readme", &mut t);
    s.git(&["tag", "v1"]);
    // a file made executable, with its content as it was or not, is still a
    // file: only the one that becomes a link changes type
    s.git(&["checkout", "-q", "-b", "modes", "HEAD"]);
    for tool in ["rake", "prune", "sow", "weed", "hoe", "path"] {
        s.write(&format!("tools/{tool}.sh"), &format!("echo {tool} around the pond\n"));
    }
    commit(&s, "Add tools for the orchard", &mut t);
    make_executable(&s, "tools/rake.sh");
    commit(&s, "Let the rake run", &mut t);
    s.write("tools/prune.sh", "echo prune the pear trees\n");
    make_executable(&s, "tools/prune.sh");
    commit(&s, "Let the pruner run on the pear trees", &mut t);
    make_link(&s, "tools/path.sh", "rake.sh");
    commit(&s, "Point the path at the rake", &mut t);
    s.git(&["checkout", "-q", "main"]);
    // changes 1, 2, 3, 6, 9 and 21 lines apart: hunks join or not by context
    s.git(&["checkout", "-q", "-b", "spread", "HEAD"]);
    let spread: String = (1..=30)
        .map(|i| match i {
            2 | 4 | 7 | 11 | 18 | 28 => format!("line {i} spread\n"),
            5 => String::new(),
            _ => format!("line {i} \n"),
        })
        .collect();
    s.write("src/main.rs", &format!("fn main()   {{\n{spread}    tail();\n}}\n"));
    commit(&s, "Spread changes", &mut t);
    // lines only reindented around a real change, and final newlines lost and
    // gained, with the other change far from the last line or next to it
    s.git(&["checkout", "-q", "-b", "edges", "main"]);
    let rows = lines(12, "row");
    let far = rows.replace("line 2 row", "line 2 needle");
    let near = rows.replace("line 11 row", "line 11 needle");
    s.write("src/indent.rs", "a();\nif b {\n    c();\n    old();\n\td();\n}\ne();\n");
    s.write("loses/far.txt", &rows);
    s.write("loses/near.txt", &rows);
    s.write("gains/far.txt", rows.trim_end());
    s.write("gains/near.txt", rows.trim_end());
    commit(&s, "Add files with and without a final newline", &mut t);
    s.write("src/indent.rs", "a();\nif b {\n\tc();\n    needle();\n        d();\n}\ne();\n");
    commit(&s, "Reindent around the needle", &mut t);
    s.write("loses/far.txt", far.trim_end());
    s.write("loses/near.txt", near.trim_end());
    s.write("gains/far.txt", &far);
    s.write("gains/near.txt", &near);
    commit(&s, "Lose and gain final newlines", &mut t);
    s.git(&["checkout", "-q", "main"]);
    s
}

fn hashes(lines: &[gawp::git::GraphLine]) -> Vec<String> {
    lines.iter().filter_map(|l| l.commit()).map(|c| c.hash().to_string()).collect()
}

fn git_lines(s: &Scratch, args: &[&str]) -> Vec<String> {
    s.git(args).lines().map(String::from).filter(|l| !l.is_empty()).collect()
}

#[test]
fn logs_list_what_git_log_lists() {
    let s = tangled();
    let git = s.open();
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    for log in [
        &["--all"][..],
        &["HEAD"],
        &["--first-parent", "HEAD"],
        &["--no-merges", "--all"],
        &["main..late"],
        &["--all", "--", "docs"],
        &["-G", "needle", "--all"],
        &["-G", "line 3", "HEAD"],
        &["-G", "guide", "--first-parent", "HEAD"],
        &["--all", "--", "src/main.rs", "README.md"],
        &["--since=@1700000200", "--all"],
        &["-i", "--grep", "NEEDLE", "--all"],
        &["--author=Ada", "-n", "2", "HEAD"],
    ] {
        let mut want = vec!["log", "--topo-order", "--format=%H"];
        want.extend(log);
        assert_eq!(hashes(&git.graph(&args(log)).unwrap()), git_lines(&s, &want), "git log {log:?}");
    }
    assert!(git.graph(&args(&["--frobnicate"])).unwrap_err().0.contains("--frobnicate"));
}

#[test]
fn file_history_matches_git_log_follow() {
    let s = tangled();
    for (branch, path) in [
        ("main", "docs/manual.md"),
        ("main", "src/main.rs"),
        ("main", "README.md"),
        ("modes", "tools/rake.sh"),
        ("modes", "tools/prune.sh"),
        ("modes", "tools/path.sh"),
    ] {
        s.git(&["checkout", "-q", branch]);
        let git = s.open();
        let ours: Vec<String> = git
            .file_log(path)
            .unwrap()
            .iter()
            .map(|f| format!("{} {} {}", f.commit.hash(), f.file.status, f.file.path))
            .collect();
        let out = s.git(&["log", "--follow", "--name-status", "--format=%x1e%H", "--", path]);
        let theirs: Vec<String> = out
            .split('\x1e')
            .filter(|r| !r.trim().is_empty())
            .filter_map(|r| {
                let mut lines = r.lines().filter(|l| !l.is_empty());
                let hash = lines.next()?;
                let f: Vec<&str> = lines.next()?.split('\t').collect();
                Some(format!("{hash} {} {}", &f[0][..1], f.last()?))
            })
            .collect();
        assert_eq!(ours, theirs, "{path}");
    }
}

/// `git show` of one file, as gawp writes it: no `similarity index` line.
fn git_show(s: &Scratch, rev: &str, paths: &[&str], extra: &[&str]) -> String {
    let mut args =
        vec!["show", "--format=", "-M", "--no-ext-diff", "--no-textconv", "--diff-merges=first-parent"];
    args.extend(extra);
    args.extend([rev, "--"]);
    args.extend(paths);
    s.git(&args).lines().filter(|l| !l.starts_with("similarity index")).map(|l| format!("{l}\n")).collect()
}

#[test]
fn commits_and_diffs_match_git_show() {
    let s = tangled();
    let git = s.open();
    for rev in git_lines(&s, &["rev-list", "--all"]) {
        let (info, files) = git.commit(&rev).unwrap();
        let theirs = s.git(&["show", "--format=", "--name-status", "-M", "--diff-merges=first-parent", &rev]);
        let ours: String = files
            .iter()
            .map(|f| match &f.old {
                Some(old) => format!("{}\t{old}\t{}\n", f.status, f.path),
                None => format!("{}\t{}\n", f.status, f.path),
            })
            .collect();
        let theirs: String = theirs
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| {
                let mut f: Vec<String> = l.split('\t').map(String::from).collect();
                f[0].truncate(1);
                f.join("\t") + "\n"
            })
            .collect();
        assert_eq!(ours, theirs, "files of {rev}");
        assert_eq!(
            info.date,
            s.git(&["show", "-s", "--date=format:%Y-%m-%d %H:%M", "--format=%ad", &rev]).trim()
        );
        // a change of type is listed as git lists it, but written as one diff
        // where git writes a deletion and an addition
        if files.iter().any(|f| f.status == 'T') {
            continue;
        }
        // the files one after the other make the whole diff (a pathspec would
        // hide a merge's files from git: history simplification)
        for (ws, flag) in [(Whitespace::Show, &[][..]), (Whitespace::Ignore, &["-w"][..])] {
            let ours: String = files.iter().map(|f| git.commit_diff(&rev, f, ws).unwrap()).collect();
            assert_eq!(ours, git_show(&s, &rev, &[], flag), "{rev} {ws:?}");
        }
        for context in [0, 1, 10] {
            let opts = DiffOptions { context, ..Default::default() };
            let ours: String = files.iter().map(|f| git.commit_diff(&rev, f, opts).unwrap()).collect();
            assert_eq!(ours, git_show(&s, &rev, &[], &[&format!("-U{context}")]), "{rev} -U{context}");
        }
        let ours: String =
            files.iter().map(|f| git.commit_diff(&rev, f, Whitespace::Show).unwrap()).collect();
        assert_eq!(plain_word_diff(&ours), git_show(&s, &rev, &[], &WORD_DIFF), "{rev} --word-diff");
        let content = git.pickaxe_diff(&rev, "needle", Whitespace::Show).unwrap();
        assert_eq!(content, git_show(&s, &rev, &[], &["-G", "needle"]), "{rev} -G needle");
    }
}

/// Git's word diff options, with the words gawp splits text into.
const WORD_DIFF: [&str; 2] = ["--word-diff=plain", "--word-diff-regex=[[:alnum:]_]+|[^[:space:]]"];

/// A word diff written out as `git diff --word-diff=plain` writes it.
fn plain_word_diff(diff: &str) -> String {
    use gawp::git::diff::{Word, WordLine};
    gawp::git::diff::word_diff(diff)
        .iter()
        .map(|l| match l {
            WordLine::Kept(l) => format!("{l}\n"),
            WordLine::Words { parts, .. } => {
                let mut line: String = parts
                    .iter()
                    .map(|(kind, t)| match kind {
                        Word::Same => t.clone(),
                        Word::Removed => format!("[-{t}-]"),
                        Word::Added => format!("{{+{t}+}}"),
                    })
                    .collect();
                line.push('\n');
                line
            }
        })
        .collect()
}

#[test]
fn context_lines_are_the_new_ones_under_w_as_in_git() {
    let s = Scratch::new(&format!("context-w-{}", rand_suffix()));
    s.write("notes.txt", "    pears\nplums\n\tfigs\n");
    s.commit("Start");
    s.write("notes.txt", "pears\nPLUMS\n  figs");
    s.commit("Change");
    let git = s.open();
    let (_, files) = git.commit("HEAD").unwrap();
    let ours = git.commit_diff("HEAD", &files[0], Whitespace::Ignore).unwrap();
    assert_eq!(ours, git_show(&s, "HEAD", &[], &["-w"]));
    assert!(ours.contains("\n pears\n") && ours.contains("\n   figs\n"), "{ours}");
}

#[test]
fn word_diffs_match_git_word_diff() {
    let s = Scratch::new(&format!("words-{}", rand_suffix()));
    let pairs = [
        ("    let timeout = Duration::from_secs(5);", "    let timeout = Duration::from_millis(500);"),
        ("foo bar baz qux", "foo BAR  BAZ qux x"),
        ("a b c d e f", "a c d x f"),
        ("if (x == 1 && y) {", "if (x != 1 || !y) {"),
        ("fn add(a: u32, b: u32) -> u32", "fn add(a: u64, b: u64, c: u64) -> u64"),
        ("café au lait", "café noir"),
        ("call(one, two, three)", "call(one,two , four)"),
        ("x", "x y z"),
        ("drop the end of it", "drop the"),
        ("same words", "same  words"),
        ("one two", "three four"),
        // runs of lines: one stream of words, wrapped anew or not
        (
            "The quick brown fox jumps over the dog\nand runs back to the barn, at noon\nevery day.",
            "A quick fox jumps over, at\nnoon every day. Cows in the\nbarn sleep all day long.",
        ),
        ("a b c\nd e f\ng h", "a X\nY f g\nh i"),
        ("one\ntwo\nthree", "one two\nfour"),
        ("x(1);\ny(2);", "x(1); z(3);\ny(2);\nw(4);"),
        ("keep\n    gone(1);\n    gone(2);\nkeep too", "keep\nkeep too"),
        ("keep\nkeep too", "keep\n    new(1);\n\n    new(2);\nkeep too"),
        ("a\n\n\tb c", "a\n\tb d\n"),
        // a change that could go before or after a word like it
        ("a. b.", "a. c. b."),
        ("f(x);\ng(y);", "f(x);\nh(z);\ng(y);"),
    ];
    let numbered = |middle: &str| format!("1\n2\n3\n4\n{middle}\n5\n6\n7\n8\n");
    s.write("f.txt", "");
    s.commit("Start");
    for (old, new) in pairs {
        s.write("f.txt", &numbered(old));
        s.commit(old);
        s.write("f.txt", &numbered(new));
        // unified diff hunks, without the file's headers
        let ours = gawp::git::diff::unified(
            numbered(old).as_bytes(),
            numbered(new).as_bytes(),
            DiffOptions { context: 3, ..Default::default() },
        );
        let mut args = vec!["diff"];
        args.extend(WORD_DIFF);
        let theirs = s.git(&args).split_once("\n@@").map(|(_, h)| format!("@@{h}")).unwrap_or_default();
        assert_eq!(plain_word_diff(&ours), theirs, "{old:?} -> {new:?}");
    }
    // files without a line end at the end: only the words count, as in git
    for (old, new) in [("a\nx", "a\nx\n"), ("a\nx\n", "a\nx"), ("a\nx", "a\nx y"), ("a\nx y\n", "a\nx")] {
        s.write("f.txt", old);
        s.commit(old);
        s.write("f.txt", new);
        let ours = gawp::git::diff::unified(
            old.as_bytes(),
            new.as_bytes(),
            DiffOptions { context: 3, ..Default::default() },
        );
        let mut args = vec!["diff"];
        args.extend(WORD_DIFF);
        let theirs = s.git(&args).split_once("\n@@").map(|(_, h)| format!("@@{h}")).unwrap_or_default();
        assert_eq!(plain_word_diff(&ours), theirs, "{old:?} -> {new:?}");
    }
}

/// Merges with conflicts resolved by hand, edits made in the merge itself
/// (content, a new file, a deletion, a mode), a rename on one side and an
/// octopus, to hold combined diffs against `git show --cc`.
fn merges() -> Scratch {
    let s = Scratch::new(&format!("merges-{}", rand_suffix()));
    let numbered = |n: usize, f: &dyn Fn(usize) -> Option<String>| {
        (1..=n).map(|i| f(i).unwrap_or_else(|| format!("line {i}\n"))).collect::<String>()
    };
    let code = |ten: &str, eighteen: &str| {
        let body = numbered(20, &|i| match i {
            10 => Some(format!("    {ten};\n")),
            18 => Some(format!("    {eighteen};\n")),
            _ => Some(format!("    step({i});\n")),
        });
        format!("int compute(void)\n{{\n{body}}}\n")
    };
    let merge = |args: &[&str]| {
        // conflicts make it fail: they are resolved by hand below
        let _ = git_command(&s.root).args(["merge", "-q", "--no-ff", "--no-commit"]).args(args).output();
    };
    s.write("code.c", &code("step(10)", "step(18)"));
    s.write("story.txt", &numbered(10, &|_| None));
    s.write("gone.txt", "gone\n");
    s.write("keep.txt", &numbered(8, &|_| None));
    s.write("run.sh", "echo run\n");
    s.write("old.txt", &numbered(12, &|_| None));
    s.write("tail.txt", "x\ny\nz\n");
    s.commit("Start");
    s.git(&["checkout", "-q", "-b", "side"]);
    s.write("code.c", &code("side(10)", "step(18)"));
    s.write("story.txt", &numbered(10, &|i| (i == 3).then(|| "side three\n".into())));
    s.write("gone.txt", "gone on side\n");
    s.git(&["mv", "old.txt", "new.txt"]);
    s.write("new.txt", &numbered(12, &|i| (i == 2).then(|| "side two\n".into())));
    s.write("tail.txt", "x\ny\nside\n");
    s.commit("Side work");
    s.git(&["checkout", "-q", "main"]);
    s.write("code.c", &code("main(10)", "main(18)"));
    s.write(
        "story.txt",
        &numbered(10, &|i| match i {
            3 => Some("main three\n".into()),
            9 => Some(String::new()),
            _ => None,
        }),
    );
    s.write("gone.txt", "gone on main\n");
    s.write("old.txt", &numbered(12, &|i| (i == 11).then(|| "main eleven\n".into())));
    s.write("tail.txt", "x\ny\nmain\n");
    s.commit("Main work");
    merge(&["side"]);
    s.write("code.c", &code("both(10)", "main(18)"));
    s.write(
        "story.txt",
        &numbered(10, &|i| match i {
            3 => Some("both three\n".into()),
            9 => Some(String::new()),
            _ => None,
        }),
    );
    s.write(
        "new.txt",
        &numbered(12, &|i| match i {
            2 => Some("side two\n".into()),
            6 => Some("evil six\n".into()),
            11 => Some("main eleven\n".into()),
            _ => None,
        }),
    );
    s.write("tail.txt", "x\ny\n");
    s.write("keep.txt", &numbered(8, &|i| (i == 4).then(|| "evil four\n".into())));
    s.write("brand-new.txt", "made in the merge\n");
    let _ = std::fs::remove_file(s.root.join("gone.txt"));
    s.git(&["add", "-A"]);
    s.git(&["update-index", "--chmod=+x", "run.sh"]);
    s.git(&["commit", "-q", "--no-edit"]);
    for (branch, line) in [("o1", 2), ("o2", 5), ("o3", 8)] {
        s.git(&["checkout", "-q", "-b", branch, "main"]);
        s.write(
            "keep.txt",
            &numbered(8, &|i| match i {
                4 => Some("evil four\n".into()),
                _ if i == line => Some(format!("{branch} {i}\n")),
                _ => None,
            }),
        );
        s.commit(&format!("Work on {branch}"));
    }
    s.git(&["checkout", "-q", "main"]);
    merge(&["o1", "o2", "o3"]);
    s.write("story.txt", "rewritten in the octopus\n");
    s.git(&["add", "-A"]);
    s.git(&["commit", "-q", "-m", "Octopus"]);
    s
}

#[test]
fn combined_diffs_match_git_show_cc() {
    let s = merges();
    let git = s.open();
    let revs = git_lines(&s, &["rev-list", "--merges", "--all"]);
    assert_eq!(revs.len(), 2);
    for rev in revs {
        for (ws, flag) in [(Whitespace::Show, &[][..]), (Whitespace::Ignore, &["-w"][..])] {
            let ours: String = git.combined(&rev, ws).unwrap().into_iter().map(|(_, d)| d).collect();
            let mut args = vec!["show", "--cc", "--format=", "-M", "--no-ext-diff", "--no-textconv"];
            args.extend(flag);
            args.push(&rev);
            let theirs = s.git(&args);
            assert!(!theirs.is_empty(), "{rev}: nothing to compare");
            assert_eq!(ours, theirs, "{rev} {ws:?}");
        }
        for context in [0, 1, 10] {
            let opts = DiffOptions { context, ..Default::default() };
            let ours = git.combined(&rev, opts).unwrap();
            let unified = format!("-U{context}");
            let theirs =
                s.git(&["show", "--cc", "--format=", "-M", "--no-ext-diff", "--no-textconv", &unified, &rev]);
            let theirs: Vec<String> =
                theirs.split("diff --cc ").skip(1).map(|d| format!("diff --cc {d}")).collect();
            assert_eq!(ours.len(), theirs.len(), "{rev} -U{context}");
            for ((path, ours), theirs) in ours.iter().zip(&theirs) {
                // git's -U0 underflows the range of lines lost at the end: `+3,18446744073709551615`
                if !theirs.contains(&u64::MAX.to_string()) {
                    assert_eq!(ours, theirs, "{rev} {path} -U{context}");
                }
            }
        }
    }
    assert!(git.combined("main~1^2", Whitespace::Show).unwrap().is_empty(), "not a merge");
}

#[test]
fn status_matches_git_status() {
    let s = tangled();
    s.git(&["checkout", "-q", "modes"]);
    s.write("src/main.rs", "changed\n");
    s.git(&["add", "src/main.rs"]);
    s.write("src/main.rs", "changed again\n");
    s.write("src/lib.rs", "pub fn staged() {}\n");
    s.git(&["add", "src/lib.rs"]);
    s.write("notes/todo.txt", "untracked\n");
    std::fs::remove_file(s.root.join("docs/manual.md")).unwrap();
    // modes and types: staged, then not
    make_executable(&s, "tools/sow.sh");
    s.write("tools/weed.sh", "echo weed between the pebbles\n");
    make_executable(&s, "tools/weed.sh");
    make_link(&s, "tools/prune.sh", "rake.sh");
    s.git(&["add", "tools"]);
    make_executable(&s, "tools/hoe.sh");
    make_link(&s, "tools/rake.sh", "sow.sh");
    let git = s.open();
    let ours: Vec<String> =
        git.status().unwrap().iter().map(|c| format!("{:?} {} {}", c.area, c.code, c.path)).collect();
    assert_eq!(
        ours,
        [
            "Unstaged D docs/manual.md",
            "Staged A src/lib.rs",
            "Staged M src/main.rs",
            "Unstaged M src/main.rs",
            "Unstaged M tools/hoe.sh",
            "Staged T tools/prune.sh",
            "Unstaged T tools/rake.sh",
            "Staged M tools/sow.sh",
            "Staged M tools/weed.sh",
            "Untracked ? notes/todo.txt"
        ]
    );
    let porcelain = s.git(&["status", "--porcelain", "--untracked-files=all"]);
    let mut theirs = Vec::new();
    for line in porcelain.lines() {
        let (codes, path) = line.split_at(3);
        for (area, code) in ["Staged", "Unstaged"].into_iter().zip(codes.chars()) {
            match code {
                ' ' => {}
                '?' => theirs.push(format!("Untracked ? {path}")),
                _ => theirs.push(format!("{area} {code} {path}")),
            }
        }
    }
    theirs.dedup();
    let sorted = |mut v: Vec<String>| {
        v.sort();
        v
    };
    assert_eq!(sorted(ours), sorted(theirs), "{porcelain}");
    // against a revision, the staged and unstaged changes are one
    let ours: Vec<String> = git
        .compare_files("HEAD", None)
        .unwrap()
        .iter()
        .map(|f| format!("{}\t{}", f.status, f.path))
        .collect();
    assert_eq!(ours, git_lines(&s, &["diff", "--name-status", "--no-renames", "HEAD"]));
}

#[test]
fn a_file_of_a_merge_commit_has_its_diff() {
    let s = history();
    s.git(&["checkout", "-q", "feature"]);
    s.write("docs.md", "# docs\n");
    s.commit("Write docs");
    s.git(&["checkout", "-q", "main"]);
    s.git(&["merge", "-q", "--no-ff", "-m", "Merge feature", "feature"]);
    let git = s.open();
    let (_, files) = git.commit("HEAD").unwrap();
    let docs = files.iter().find(|f| f.path == "docs.md").expect("the merge brings docs.md");
    let diff = git.commit_diff("HEAD", docs, Whitespace::Show).unwrap();
    assert!(diff.contains("+# docs"), "empty or wrong diff: {diff:?}");
}

/// `texts`, with each age (its column is four wide, then a space) as `<age> `.
/// Blamed hashes can look like ages: replace them first.
fn mask_ages(texts: Vec<String>) -> Vec<String> {
    let age = regex::Regex::new(r"[ \d]{2}\d[smhdwy] ").unwrap();
    texts.iter().map(|t| age.replace(t, "<age> ").into_owned()).collect()
}

#[test]
fn refs_are_grouped_with_the_current_branch_marked_and_its_tracking() {
    let s = history();
    s.git(&["checkout", "-q", "feature"]);
    s.git(&["commit", "-q", "--allow-empty", "-m", "Side work"]);
    s.git(&["checkout", "-q", "main"]);
    // main and its upstream diverged by a commit each; feature's is gone
    s.git(&["remote", "add", "origin", "nowhere"]);
    s.git(&["update-ref", "refs/remotes/origin/main", "feature"]);
    for branch in ["main", "feature"] {
        s.git(&["config", &format!("branch.{branch}.remote"), "origin"]);
        s.git(&["config", &format!("branch.{branch}.merge"), &format!("refs/heads/{branch}")]);
    }
    let mut app = app(&s);
    app.push(Kind::Refs);
    assert_eq!(app.top().title, "refs");
    let mut rows = mask_ages(texts(&app));
    rows[1..3].sort(); // the newest first, in the same second or not
    assert_eq!(
        rows,
        [
            "branches (2)",
            "  feature     <age> gone  Side work",
            "● main        <age> ↑1↓1  Add b",
            "",
            "remotes (1)",
            "  origin/main <age>       Side work",
            "",
            "tags (1)",
            "  v1          <age>       Release v1",
        ]
    );
}

#[test]
fn status_groups_changes_by_area() {
    let s = history();
    s.write("README.md", "# staged\n");
    s.git(&["add", "README.md"]);
    s.write("README.md", "# staged then edited\n");
    s.write("docs/new.txt", "hello\n");
    s.write("docs/other.txt", "hello\n");
    let mut app = app(&s);
    app.push(Kind::Status { worktree: None });
    assert_eq!(app.top().title, "status");
    assert_eq!(
        texts(&app),
        [
            "staged (1)",
            "  M README.md",
            "",
            "unstaged (1)",
            "  M README.md",
            "",
            "untracked (2)",
            "  ? docs/new.txt",
            "  ? docs/other.txt",
        ]
    );
    app.push(Kind::Status { worktree: Some(s.root.clone()) });
    assert_eq!(app.top().title, format!("status · {}", s.root.display()));
    assert_eq!(texts(&app).len(), 9);
}

#[test]
fn status_lists_conflicts_first() {
    let s = history();
    s.git(&["checkout", "-q", "feature"]);
    s.write("README.md", "# side\n");
    s.commit("Side title");
    s.git(&["checkout", "-q", "main"]);
    s.write("README.md", "# main\n");
    s.commit("Main title");
    let merge = git_command(&s.root).args(["merge", "-q", "feature"]).output().unwrap();
    assert!(!merge.status.success(), "the merge conflicts");
    s.write("new.txt", "hello\n");
    let mut app = app(&s);
    app.push(Kind::Status { worktree: None });
    assert_eq!(texts(&app), ["conflicts (1)", "  U README.md", "", "untracked (1)", "  ? new.txt"]);
}

#[test]
fn stashes_show_their_name_age_and_subject() {
    let s = history();
    for name in ["first idea", "second idea"] {
        s.write("README.md", &format!("# {name}\n"));
        s.git(&["stash", "push", "-q", "-m", name]);
    }
    let mut app = app(&s);
    app.push(Kind::Stashes);
    assert_eq!(app.top().title, "stashes");
    assert_eq!(
        mask_ages(texts(&app)),
        ["stash@{0} <age> On main: second idea", "stash@{1} <age> On main: first idea"]
    );
}

#[test]
fn worktrees_show_their_branch_and_state() {
    let s = history();
    let path = |name: &str| s.root.join("trees").join(name).display().to_string();
    s.git(&["worktree", "add", "-q", &path("a"), "feature"]);
    s.git(&["worktree", "lock", &path("a")]);
    s.git(&["worktree", "add", "-q", "--detach", &path("b"), "v1"]);
    s.git(&["worktree", "add", "-q", "-b", "gone", &path("c")]);
    std::fs::remove_dir_all(path("c")).unwrap();
    let v1 = s.git(&["rev-parse", "v1^{commit}"]);
    let mut app = app(&s);
    app.push(Kind::Worktrees);
    assert_eq!(app.top().title, "worktrees");
    assert_eq!(
        texts(&app),
        [
            format!("● {} [main] ", s.root.display()),
            format!("  {} [feature] locked ", path("a")),
            format!("  {} (detached {}) ", path("b"), &v1[..8]),
            format!("  {} [gone] prunable ", path("c")),
        ]
    );
}

#[test]
fn a_comparison_counts_its_files_and_shows_both_names_of_a_rename() {
    let s = history();
    s.write("README.md", "# changed\n");
    s.commit("Change the title");
    s.git(&["mv", "README.md", "NOTES.md"]);
    let mut app = app(&s);
    app.execute("diff main~3 v1");
    assert_eq!(app.top().title, "main~3 ↔ v1");
    assert_eq!(texts(&app)[1..], ["  R lib.rs → src/lib.rs"]);
    app.execute("diff v1 main");
    assert_eq!(texts(&app), ["2 files differ", "  M README.md", "  M src/lib.rs"]);
    app.execute("diff v1");
    assert_eq!(app.top().title, "v1 ↔ worktree");
}

#[test]
fn screens_with_nothing_to_list_say_so() {
    let s = Scratch::new(&format!("nothing-{}", rand_suffix()));
    let mut app = app(&s);
    for (kind, note) in [
        (Kind::Refs, "no refs"),
        (Kind::Stashes, "no stashes"),
        (Kind::Status { worktree: None }, "✓ working tree clean"),
    ] {
        app.push(kind);
        assert_eq!(texts(&app), [note]);
        assert!(app.top().error.is_none());
        assert!(app.top().selected().is_none(), "{note}: nothing to select");
    }
}

#[test]
fn a_level_that_cannot_be_loaded_keeps_its_title_and_says_why() {
    let s = history();
    let mut app = app(&s);
    let (rev, path) = (|| "no-such-rev".to_string(), || "lib.rs".to_string());
    for (kind, title) in [
        (Kind::Compare { a: rev(), b: None }, "no-such-rev ↔ worktree"),
        (Kind::Tree { rev: rev(), dir: String::new() }, "no-such-rev:/"),
        (Kind::Blob { rev: rev(), path: path() }, "no-such-rev:lib.rs"),
        (Kind::Blame { rev: Some(rev()), path: path(), worktree: None }, "blame · no-such-rev:lib.rs"),
        (Kind::Commit { rev: rev(), pickaxe: None, grep: None }, "commit no-such-rev"),
    ] {
        app.push(kind.clone());
        assert_eq!((&app.top().kind, app.top().title.as_str()), (&kind, title));
        assert!(app.top().list.rows().is_empty(), "{title}");
        let error = app.top().error.as_deref().unwrap_or_else(|| panic!("{title}: no error"));
        assert!(error.contains("no-such-rev"), "{title}: {error}");
    }
    let gone = s.root.join("gone");
    app.push(Kind::Status { worktree: Some(gone.clone()) });
    assert_eq!(app.top().title, format!("status · {}", gone.display()));
    assert!(app.top().error.is_some() && app.top().list.rows().is_empty());
}

/// The number of differently styled runs of text in each row of the focused level.
fn runs(app: &App) -> Vec<usize> {
    app.top().list.rows().iter().map(|r| r.line().unwrap().spans.len()).collect()
}

#[test]
fn a_file_view_numbers_its_lines_and_expands_tabs() {
    let s = Scratch::new(&format!("blobs-{}", rand_suffix()));
    let ten = "one\n\ttwo\t2\n\n4\n5\n6\n7\n8\n9\nten";
    s.write("notes.txt", ten);
    s.write("code.rs", "fn a() {\n\tlet s = \"\t\";\n}\n");
    s.write("empty.txt", "");
    s.commit("Add files");
    let mut app = app(&s);
    let blob = |path: &str| Kind::Blob { rev: "HEAD".into(), path: path.into() };

    app.push(blob("notes.txt"));
    assert_eq!(app.top().title, "HEAD:notes.txt");
    let rows = texts(&app);
    assert_eq!(rows.len(), 10);
    assert_eq!(rows[..4], [" 1 one", " 2     two    2", " 3 ", " 4 4"]);
    assert_eq!(rows[9], "10 ten");
    assert_eq!(runs(&app), [2; 10], "a number and plain text");

    app.push(blob("code.rs"));
    assert_eq!(texts(&app), ["1 fn a() {", "2     let s = \"    \";", "3 }"]);
    assert!(runs(&app)[0] > 2, "highlighted");

    app.push(blob("empty.txt"));
    assert!(texts(&app).is_empty() && app.top().error.is_none());
}

#[test]
fn a_file_with_a_nul_in_its_first_8000_bytes_is_binary() {
    let s = Scratch::new(&format!("binary-{}", rand_suffix()));
    s.write("early", &format!("{}\0", "x".repeat(7999)));
    s.write("late", &format!("{}\0", "x".repeat(8000)));
    s.commit("Add files");
    let mut app = app(&s);
    app.push(Kind::Blob { rev: "HEAD".into(), path: "early".into() });
    assert_eq!(texts(&app), ["(binary file, 8000 bytes)"]);
    app.push(Kind::Blob { rev: "HEAD".into(), path: "late".into() });
    assert!(texts(&app)[0].starts_with("1 xxx"));
}

#[test]
fn a_blame_names_the_commit_on_the_first_line_of_each_run() {
    for (path, highlighted) in [("code.rs", true), ("notes.txt", false)] {
        let s = Scratch::new(&format!("gutter-{}", rand_suffix()));
        s.write(path, "fn a() {\n\t1\n}\n");
        s.commit("Start");
        s.write(path, "fn a() {\n\t1\n}\nfn b() {}\n");
        s.commit("Add b");
        s.write(path, "fn a() {\n\t1\n}\nfn b() {}\nfn c() {}\n");
        let mut app = app(&s);
        app.push(Kind::Blame { rev: None, path: path.into(), worktree: None });
        assert_eq!(app.top().title, format!("blame · {path}"));
        let short = |rev: &str| s.git(&["rev-parse", rev])[..8].to_string();
        let (start, add_b) = (short("HEAD~1"), short("HEAD"));
        let rows = texts(&app)
            .iter()
            .map(|t| t.replacen(&start, "<start>", 1).replacen(&add_b, "<add b>", 1))
            .collect();
        let gutter = " ".repeat(8 + 1 + 12 + 1 + 4 + 1);
        assert_eq!(
            mask_ages(rows),
            [
                "<start> Ada Lovelace <age> 1 fn a() {".to_string(),
                format!("{gutter}2     1"),
                format!("{gutter}3 }}"),
                "<add b> Ada Lovelace <age> 4 fn b() {}".to_string(),
                "········ uncommitted       5 fn c() {}".to_string(),
            ]
        );
        assert_eq!(runs(&app)[0] > 5, highlighted, "{path}: {:?}", runs(&app));
    }
}

#[test]
fn a_blame_of_an_empty_file_says_so() {
    let s = Scratch::new(&format!("empty-blame-{}", rand_suffix()));
    s.write("empty.txt", "");
    s.commit("Add a file");
    let mut app = app(&s);
    app.push(Kind::Blame { rev: Some("HEAD".into()), path: "empty.txt".into(), worktree: None });
    assert_eq!(app.top().title, "blame · HEAD:empty.txt");
    assert_eq!(texts(&app), ["(empty file)"]);
}

/// The rows a commit starts with, up to its message, written from what git says.
fn commit_header(s: &Scratch, rev: &str) -> Vec<String> {
    let show = |format: &str| {
        let format = format!("--format={format}");
        s.git(&["show", "-s", "--date=format:%Y-%m-%d %H:%M", &format, rev]).trim().to_string()
    };
    let mut rows = vec![
        format!("commit  {}", show("%H")),
        "author  Ada Lovelace <ada@example.invalid>".to_string(),
        format!("date    {}", show("%ad")),
    ];
    let parents = show("%P");
    if !parents.is_empty() {
        let short: Vec<&str> = parents.split(' ').map(|p| &p[..8]).collect();
        rows.push(format!("parents {}", short.join(" ")));
    }
    rows.push(String::new());
    rows
}

#[test]
fn a_commit_starts_with_its_header_and_message() {
    let s = history();
    let mut app = app(&s);
    for (rev, rest) in [
        ("HEAD", &["  Add b", "", "1 file", "  M src/lib.rs"][..]),
        ("HEAD~2", &["  Add lib", "", "2 files", "  A README.md", "  A lib.rs"]), // no parents
    ] {
        app.push(Kind::Commit { rev: rev.into(), pickaxe: None, grep: None });
        assert_eq!(app.top().title, format!("commit {rev}"));
        let mut want = commit_header(&s, rev);
        want.extend(rest.iter().map(|r| r.to_string()));
        assert_eq!(texts(&app), want);
    }
}

#[test]
fn a_merge_says_what_it_resolved_by_hand() {
    let s = merges();
    let mut app = app(&s);
    app.push(Kind::Commit { rev: "main".into(), pickaxe: None, grep: None });
    let mut want = commit_header(&s, "main");
    want.extend(["  Octopus", "", "✱ resolution · 2 files changed in the merge", ""].map(String::from));
    let rows = texts(&app);
    assert_eq!(rows[..want.len()], want);
    assert!(rows[want.len()].ends_with(" · against parent 1"), "{rows:?}");
    assert!(rows.contains(&"● M story.txt".to_string()), "{rows:?}");
    assert!(matches!(app.top().selected(), Some(Item::Resolution)));
}

#[test]
fn a_merge_that_resolved_nothing_says_so() {
    let s = history();
    s.git(&["checkout", "-q", "feature"]);
    s.write("side.txt", "side\n");
    s.commit("Side work");
    s.git(&["checkout", "-q", "main"]);
    s.git(&["merge", "-q", "--no-ff", "-m", "Merge feature", "feature"]);
    let mut app = app(&s);
    app.push(Kind::Commit { rev: "main".into(), pickaxe: None, grep: None });
    let mut want = commit_header(&s, "main");
    want.extend(
        [
            "  Merge feature",
            "",
            "  resolution · none: every change comes from a parent",
            "",
            "1 file · against parent 1",
            "  A side.txt",
        ]
        .map(String::from),
    );
    assert_eq!(texts(&app), want);
    assert!(matches!(app.top().selected(), Some(Item::File { .. })), "the resolution is not selectable");
}

#[test]
fn diffs_expand_tabs_by_line_and_by_word() {
    let s = Scratch::new(&format!("diff-tabs-{}", rand_suffix()));
    s.write("notes.txt", "\tthe slow fox\n");
    s.commit("Start");
    s.write("notes.txt", "\tthe quick fox\n");
    let mut app = app(&s);
    app.execute("diff HEAD");
    app.run(Action::Open, 1);
    assert!(matches!(app.top().kind, Kind::Diff(_)));
    let rows = texts(&app);
    assert_eq!(rows[rows.len() - 2..], ["-    the slow fox", "+    the quick fox"]);
    app.run(Action::WordDiff, 1);
    assert_eq!(texts(&app).last().unwrap(), "    the [-slow-]{+quick+} fox");
}
