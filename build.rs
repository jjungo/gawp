//! Bakes `git describe` into the binary as `GAWP_VERSION`.

use std::process::Command;

fn main() {
    // Rebuild when HEAD moves, a ref or tag changes, or the index changes.
    for path in ["HEAD", "index", "packed-refs", "refs"] {
        if let Some(p) = git(&["rev-parse", "--git-path", path]) {
            println!("cargo:rerun-if-changed={p}");
        }
    }
    println!("cargo:rerun-if-changed=src");

    let pkg = env!("CARGO_PKG_VERSION");
    let describe = git(&["describe", "--tags", "--always", "--dirty"]);
    let tagged = git(&["describe", "--tags", "--abbrev=0"]).is_some();
    let version = match describe {
        Some(d) if tagged => d,
        // No tag to describe from: `--always` gave a bare hash.
        Some(d) => format!("{pkg}-g{d}"),
        None => pkg.to_string(),
    };
    println!("cargo:rustc-env=GAWP_VERSION={version}");
}

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).env("GIT_OPTIONAL_LOCKS", "0").output().ok()?;
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (out.status.success() && !s.is_empty()).then_some(s)
}
