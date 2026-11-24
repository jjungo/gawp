use gawp::app::{App, Mode};
use gawp::config::Config;
use gawp::git::{Git, Whitespace};
use gawp::keymap::Keymap;
use gawp::source::Kind;
use gawp::theme::Theme;
use gawp::ui;
use ratatui::crossterm::event::{self, Event, KeyEventKind};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

const USAGE: &str = "\
gawp: a fast, read-only, vim-flavoured git browser

Usage: gawp [-w] [PATH]

  PATH   a directory inside a repository (default: the current one),
         or a file, to open its history straight away (follow)
  -w, --ignore-all-space
         hide whitespace changes in diffs (w toggles it in a diff)

Press ? inside gawp for keys and commands.
Config files: $XDG_CONFIG_HOME/gawp/{config,keymap,theme}";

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
    for arg in std::env::args().skip(1) {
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

    let (mut config, mut warnings) = Config::load();
    if ignore_whitespace {
        config.whitespace = Whitespace::Ignore;
    }
    let (keymap, w) = Keymap::load();
    warnings.extend(w);
    let (theme, w) = Theme::load();
    warnings.extend(w);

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
