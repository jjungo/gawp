//! Times the git layer on a large repository, the Linux kernel above all:
//! `cargo run --release --example bench -- ~/linux [small,commits,combined,status,blame,graph,search,filelog,ancestor]`.
//! It uses only `Git`'s public API, so it builds against older revisions too.
use gawp::git::{Git, Whitespace};
use std::time::{Duration, Instant};

fn t<R>(label: &str, f: impl FnOnce() -> R) -> R {
    let s = Instant::now();
    let r = f();
    println!("{label:<44} {:>9.1} ms", s.elapsed().as_secs_f64() * 1000.0);
    r
}

/// Drain a graph stream: time to `first` commits and to the end (or `cap` commits).
fn stream(git: &Git, label: &str, args: &[&str], first: usize, cap: usize) {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let s = Instant::now();
    let st = git.stream_graph(&args).unwrap();
    let (mut n, mut lines, mut first_at) = (0, 0, None);
    loop {
        let p = st.wait(Duration::from_millis(5));
        lines += p.items.len();
        n += p.items.iter().filter(|l| l.commit().is_some()).count();
        if first_at.is_none() && n >= first {
            first_at = Some(s.elapsed());
        }
        if p.done.is_some() || n >= cap {
            break;
        }
    }
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    println!(
        "{label:<44} first {first}: {:>8.1} ms   all: {:>9.1} ms  ({n} commits, {lines} lines)",
        first_at.map_or(f64::NAN, ms),
        ms(s.elapsed())
    );
}

fn main() {
    let dir = std::env::args().nth(1).unwrap();
    let only = std::env::args().nth(2).unwrap_or_default();
    let on = |k: &str| only.is_empty() || only.split(',').any(|o| o == k);
    let git = t("discover", || Git::discover(std::path::Path::new(&dir)).unwrap());
    if on("small") {
        t("state (head, remotes, refs signature)", || git.state());
        t("abbrev", || git.abbrev());
        t("refs", || git.refs().unwrap().len());
        t("tree HEAD root", || git.tree("HEAD", "").unwrap().len());
        t("tree_recursive HEAD (whole tree)", || git.tree_recursive("HEAD", "").unwrap().len());
        t("blob HEAD:MAINTAINERS", || git.blob("HEAD", "MAINTAINERS").unwrap().len());
    }
    if on("commits") {
        // what moving the selection down the graph costs: commit + first file diff
        let revs: Vec<String> = (0..50).map(|i| format!("HEAD~{i}")).collect();
        t("commit() x50 (first parents of HEAD)", || {
            for r in &revs {
                git.commit(r).unwrap();
            }
        });
        t("commit() + commit_diff(all files) x50", || {
            for r in &revs {
                let (_, files) = git.commit(r).unwrap();
                for f in &files {
                    let _ = git.commit_diff(r, f, Whitespace::Show);
                }
            }
        });
        t("compare_files v6.11 v6.12", || git.compare_files("v6.11", Some("v6.12")).unwrap().len());
    }
    if on("combined") {
        // what opening a merge costs: its combined diff (HEAD's first parents are mostly merges)
        let revs: Vec<String> = (0..50).map(|i| format!("HEAD~{i}")).collect();
        t("combined() HEAD, cold", || git.combined("HEAD", Whitespace::Show).unwrap().len());
        let (mut slowest, mut shown) = ((Duration::ZERO, ""), 0);
        t("combined() x50 (first parents of HEAD)", || {
            for r in &revs {
                let s = Instant::now();
                shown += git.combined(r, Whitespace::Show).unwrap().len();
                slowest = slowest.max((s.elapsed(), r));
            }
        });
        println!("  slowest {} {:.1} ms, {shown} paths shown", slowest.1, slowest.0.as_secs_f64() * 1000.0);
    }
    if on("ancestor") {
        for (a, b) in [
            ("v6.11", "v6.12"),
            ("v6.12", "v6.11"),
            ("HEAD~1000", "HEAD"),
            ("HEAD", "HEAD~1000"),
            ("HEAD~70000", "HEAD"),
            ("HEAD", "HEAD~70000"),
        ] {
            t(&format!("is_ancestor {a} {b}"), || git.is_ancestor(a, b));
        }
    }
    if on("status") {
        t("status (kernel worktree)", || git.status().unwrap().len());
        t("status again (warm)", || git.status().unwrap().len());
    }
    if on("blame") {
        t("blame HEAD Makefile", || git.blame(Some("HEAD"), "Makefile").unwrap().lines.len());
        t("blame HEAD kernel/sched/core.c", || {
            git.blame(Some("HEAD"), "kernel/sched/core.c").unwrap().lines.len()
        });
    }
    if on("graph") {
        stream(&git, "graph --all", &["--all"], 1000, usize::MAX);
        stream(&git, "graph --first-parent HEAD", &["--first-parent", "HEAD"], 1000, usize::MAX);
    }
    if on("search") {
        stream(
            &git,
            "-G needle v6.11..v6.12 (14.6k commits)",
            &["-G", "kmalloc_obj", "v6.11..v6.12"],
            20,
            usize::MAX,
        );
        stream(&git, "-G rare string, HEAD, first 5 hits", &["-G", "rcu_read_lock_trace_held", "HEAD"], 5, 5);
        stream(
            &git,
            "--grep -i, --all (message search)",
            &["-i", "--grep", "use-after-free", "--all"],
            100,
            usize::MAX,
        );
        stream(
            &git,
            "path filter: -- drivers/gpu/drm/i915 (HEAD)",
            &["HEAD", "--", "drivers/gpu/drm/i915"],
            1000,
            20000,
        );
    }
    if on("filelog") {
        let fl = |label: &str, path: &str| {
            let s = Instant::now();
            let st = git.stream_file_log(path).unwrap();
            let (mut n, mut first) = (0, None);
            loop {
                let p = st.wait(Duration::from_millis(5));
                n += p.items.len();
                if first.is_none() && n >= 50 {
                    first = Some(s.elapsed());
                }
                if p.done.is_some() {
                    break;
                }
            }
            println!(
                "{label:<44} first 50: {:>8.1} ms   all: {:>9.1} ms  ({n} commits)",
                first.map_or(f64::NAN, |d| d.as_secs_f64() * 1000.0),
                s.elapsed().as_secs_f64() * 1000.0
            );
        };
        fl("file log --follow Makefile", "Makefile");
        fl("file log --follow kernel/sched/core.c", "kernel/sched/core.c");
    }
}
