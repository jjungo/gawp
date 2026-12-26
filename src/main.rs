use gawp::app::{App, Mode};
use gawp::config::Settings;
use gawp::git::{Git, Whitespace};
use gawp::layout::Layout;
use gawp::source::Kind;
use gawp::ui;
use ratatui::crossterm::event::{self, Event, KeyEventKind};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

const USAGE: &str = "\
gawp: a fast, read-only, vim-flavoured git browser

Usage: gawp [-w] [-U N] [--word-diff] [--split] [-L LAYOUT] [PATH]

  PATH   a directory inside a repository (default: the current one),
         or a file, to open its history straight away (follow)
  -w, --ignore-all-space
         hide whitespace changes in diffs (w toggles it in a diff)
  -U, --unified N
         lines of context in diffs, 0 or more (+ and - change it)
  --word-diff
         word diffs, [-removed-]{+added+} (W toggles it in a diff)
  --split
         split diffs, the old version on the left and the new one on
         the right (s toggles it in a diff)
  -L, --layout LAYOUT
         pane arrangement: columns, stacked, compact (small
         terminals) or sidebar (L cycles them)

Press ? inside gawp for keys and commands.
Config file: $XDG_CONFIG_HOME/gawp/config.toml (or ~/.config/gawp/config.toml)";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("gawp: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut path: Option<PathBuf> = None;
    let mut ignore_whitespace = false;
    let mut word_diff = false;
    let mut split_diff = false;
    let mut context: Option<u32> = None;
    let mut layout: Option<Layout> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut set_layout = |name: Option<String>| -> Result<(), String> {
            let name = name.ok_or_else(|| format!("{arg} needs a layout name\n\n{USAGE}"))?;
            layout = Some(Layout::parse(&name)?);
            Ok(())
        };
        let mut set_context = |n: Option<String>| -> Result<(), String> {
            let n = n.ok_or_else(|| format!("{arg} needs a number of lines\n\n{USAGE}"))?;
            context = Some(n.parse().map_err(|_| format!("{arg}: not a number of lines: {n}"))?);
            Ok(())
        };
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("gawp {}", gawp::VERSION);
                return Ok(());
            }
            "-w" | "--ignore-all-space" => ignore_whitespace = true,
            "--word-diff" => word_diff = true,
            "--split" => split_diff = true,
            "-U" | "--unified" => set_context(args.next())?,
            a if a.starts_with("--unified=") => set_context(Some(a["--unified=".len()..].into()))?,
            a if a.starts_with("-U") => set_context(Some(a["-U".len()..].into()))?,
            "-L" | "--layout" => set_layout(args.next())?,
            a if a.starts_with("--layout=") => set_layout(Some(a["--layout=".len()..].into()))?,
            a if a.starts_with('-') => return Err(format!("unknown option {a}\n\n{USAGE}").into()),
            a if path.is_none() => path = Some(PathBuf::from(a)),
            _ => return Err(format!("too many arguments\n\n{USAGE}").into()),
        }
    }

    let target = path.unwrap_or_else(|| PathBuf::from("."));
    if !target.exists() {
        return Err(format!("{}: no such file or directory", target.display()).into());
    }
    let file = target.is_file().then(|| target.clone());
    let dir = match &file {
        Some(f) => f.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf(),
        None => target,
    };
    let git = Git::discover(&dir).map_err(|_| format!("{}: not inside a git repository", dir.display()))?;

    let (Settings { mut config, keymap, theme }, warnings) = Settings::load();
    if let Some(l) = layout {
        config.layout = l;
    }
    if ignore_whitespace {
        config.whitespace = Whitespace::Ignore;
    }
    if word_diff {
        config.word_diff = true;
    }
    if split_diff {
        config.split_diff = true;
    }
    if let Some(n) = context {
        config.context = n;
    }

    let mut app = App::new(git, config, theme, keymap);
    app.warn_all(&warnings);
    if let Some(f) = file {
        let rel = relative_to(&f, app.git.root())?;
        app.push(Kind::FileLog { path: rel });
    }

    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app);
    ratatui::restore();
    result
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
) -> Result<(), Box<dyn std::error::Error>> {
    let interval =
        (app.config.refresh_interval > 0).then(|| Duration::from_secs(app.config.refresh_interval));
    let mut last_refresh = Instant::now();
    // Nothing to draw after a wake-up that found no news (a poll of a
    // background load, the refresh timer).
    let mut dirty = true;
    loop {
        if dirty {
            app.sync_preview();
            terminal.draw(|f| ui::draw(f, app))?;
        }
        dirty = true;

        // Wait for input, background work (content search), or the next refresh.
        let refresh_in = interval.map(|every| every.saturating_sub(last_refresh.elapsed()));
        let wait = [refresh_in, app.wake_in()].into_iter().flatten().min();
        let ready = match wait {
            Some(d) => event::poll(d)?,
            None => true,
        };
        if !ready {
            if app.tick() {
                continue;
            }
            dirty = false;
            if interval.is_some_and(|every| last_refresh.elapsed() >= every) {
                if app.mode == Mode::Normal && app.pending.is_empty() {
                    app.refresh_in_background();
                }
                last_refresh = Instant::now();
            }
            continue;
        }

        // Handle one event, then drain whatever else is queued before
        // redrawing, so key repeat never waits for git or the renderer.
        let mut ev = Some(event::read()?);
        while let Some(e) = ev.take() {
            if let Event::Key(k) = e
                && k.kind != KeyEventKind::Release
            {
                app.on_key(k);
            }
            if app.quit || app.external.is_some() {
                break;
            }
            if event::poll(Duration::ZERO)? {
                ev = Some(event::read()?);
            }
        }

        if app.quit {
            return Ok(());
        }
        if let Some(cmd) = app.external.take() {
            ratatui::restore();
            let status = Command::new(&cmd[0]).args(&cmd[1..]).status();
            *terminal = ratatui::init();
            terminal.clear()?;
            match status {
                Ok(s) if s.success() => app.refresh(false),
                Ok(s) => app.error(format!("{} exited with {s}", cmd[0])),
                Err(e) => app.error(format!("cannot run {}: {e}", cmd[0])),
            }
            last_refresh = Instant::now();
        }
    }
}

/// `file` as a path relative to the repository root.
fn relative_to(file: &Path, root: &Path) -> Result<String, Box<dyn std::error::Error>> {
    let abs = std::fs::canonicalize(file)?;
    let root = std::fs::canonicalize(root)?;
    Ok(abs.strip_prefix(&root).map_err(|_| "file is outside the repository")?.to_string_lossy().into_owned())
}
