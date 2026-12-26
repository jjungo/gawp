//! Application state and behaviour. The screen is a stack of levels:
//! `open` pushes the child of the selected item, `back` pops it. The column
//! right of the focused level previews that child, loaded lazily once input
//! is idle so holding `j` never waits on git.

use crate::config::{self, Config};
use crate::editor;
use crate::git::{self, Git, Head, RepoState, TreeKind, Whitespace};
use crate::keymap::{Action, Key, Keymap, Lookup};
use crate::layout::Layout;
use crate::list::{Field, FieldSet};
use crate::source::{self, Counts, Ctx, FileRef, Item, Kind, Level, Painter, View, Want};
use crate::theme::Theme;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    /// Fuzzy filter of the focused list, applied as you type.
    Search,
    /// `:` command line.
    Command,
    /// `/` in a text view: find, applied as you type.
    Find,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub text: String,
    pub error: bool,
}

pub struct App {
    pub git: Git,
    pub config: Config,
    pub theme: Theme,
    pub keymap: Keymap,
    pub remotes: Vec<String>,
    /// Hash abbreviation length of this repository.
    pub abbrev: usize,
    /// Refs and HEAD as of the last reload: logs are rerun only when they move.
    refs_sig: String,
    /// The numbers in the views column, as of the last refresh.
    counts: Counts,
    /// A refresh running in the background.
    refreshing: Option<Receiver<Refreshed>>,
    pub stack: Vec<Level>,
    pub preview: Option<Level>,
    /// What the preview was loaded for: stack depth and item key.
    preview_for: Option<(usize, String)>,
    /// The view whose level is the preview, while browsing the views column.
    preview_view: Option<View>,
    /// Levels of the views not shown, kept so switching back is instant
    /// (a big log takes long to load).
    parked: HashMap<View, Parked>,
    pub mode: Mode,
    pub input: String,
    pub message: Option<Message>,
    pub head: Head,
    /// Base revision for `diff`.
    pub mark: Option<String>,
    pub filter: usize,
    /// How the levels are arranged on screen.
    pub layout: Layout,
    /// Rows of the focused level, set by the renderer.
    pub page: usize,
    /// Rows of the preview, set by the renderer.
    pub preview_page: usize,
    pub pending: Vec<Key>,
    pub count: Option<usize>,
    /// Fields the fuzzy search looks at, toggled in the search popup.
    pub search_fields: FieldSet,
    /// Highlighted checkbox in the search popup.
    pub field_cursor: usize,
    /// Diff content search driven by the search popup.
    content: Option<ContentSearch>,
    pub quit: bool,
    /// Program to run with the terminal released (editor).
    pub external: Option<Vec<String>>,
    /// The system clipboard, opened on the first copy and kept: on X11 and
    /// Wayland its owner must stay alive to hand out what was copied.
    clipboard: Option<arboard::Clipboard>,
}

impl App {
    pub fn new(git: Git, config: Config, theme: Theme, keymap: Keymap) -> Self {
        let search_fields = config.search_fields;
        let layout = config.layout;
        let (state, abbrev) = git::join(|| git.state(), || git.abbrev());
        let mut app = App {
            remotes: state.remotes,
            abbrev,
            refs_sig: state.refs_sig,
            counts: Counts::default(),
            refreshing: None,
            head: state.head,
            git,
            config,
            theme,
            keymap,
            stack: vec![],
            preview: None,
            preview_for: None,
            preview_view: None,
            parked: HashMap::new(),
            mode: Mode::Normal,
            input: String::new(),
            message: None,
            mark: None,
            filter: 0,
            layout,
            page: 20,
            preview_page: 20,
            pending: vec![],
            count: None,
            search_fields,
            field_cursor: 0,
            content: None,
            quit: false,
            external: None,
            clipboard: None,
        };
        let views = app.load(Kind::Views);
        app.stack.push(views);
        app.go(View::Graph);
        // the counts of the views column arrive later: the first screen doesn't wait for them
        app.refresh_in_background();
        app
    }

    fn ctx(&self) -> Ctx<'_> {
        Ctx {
            git: &self.git,
            config: &self.config,
            theme: &self.theme,
            keymap: &self.keymap,
            filter: &self.config.filters[self.filter],
            remotes: &self.remotes,
            counts: &self.counts,
        }
    }

    fn load(&self, kind: Kind) -> Level {
        self.ctx().load(kind)
    }

    pub fn top(&self) -> &Level {
        self.stack.last().expect("stack is never empty")
    }

    fn top_mut(&mut self) -> &mut Level {
        self.stack.last_mut().expect("stack is never empty")
    }

    pub fn info(&mut self, text: impl Into<String>) {
        self.message = Some(Message { text: text.into(), error: false });
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.message = Some(Message { text: text.into(), error: true });
    }

    pub fn warn_all(&mut self, warnings: &[String]) {
        if let Some(first) = warnings.first() {
            let more =
                if warnings.len() > 1 { format!(" (+{} more)", warnings.len() - 1) } else { String::new() };
            self.error(format!("{first}{more}"));
        }
    }

    // ------------------------------------------------------------ navigation

    /// Nothing selected is a key too: a level `h` left stays beside an empty list.
    fn preview_key(&self) -> (usize, String) {
        (self.stack.len(), self.top().selected().map(|i| i.key().into_owned()).unwrap_or_default())
    }

    /// The focused level's lines are too wide to share the screen until its
    /// preview is asked for: it starts at full width, and `l` opens the
    /// preview beside it (`Level::peek`) before opening the selection.
    fn wide(&self) -> bool {
        if !self.layout.side_by_side() {
            return false;
        }
        match self.top().kind {
            Kind::Graph { .. } => self.stack.len() == 2,
            Kind::Blame { .. } => true,
            _ => false,
        }
    }

    /// Whether a pane previews the focused level's selection. Not in text
    /// levels (they take the whole width), nor in a wide level until `l`
    /// opens it, nor in a layout without room for it.
    pub fn shows_preview(&self) -> bool {
        self.layout.previews() && !self.top().is_text() && (self.top().peek || !self.wide())
    }

    /// Load the preview for the current selection if it changed.
    pub fn sync_preview(&mut self) {
        if !self.shows_preview() {
            // Without room for a preview, the level `h` left stays, hidden,
            // for `l` to reopen as it was, until the selection moves.
            let key = Some(self.preview_key());
            if self.layout.previews() || key != self.preview_for {
                // a view's level going out of sight is kept, not dropped
                self.park_preview();
                self.preview = None;
                self.preview_for = None;
            }
            return;
        }
        let key = Some(self.preview_key());
        if key == self.preview_for {
            return;
        }
        if self.stack.len() == 1 {
            // browsing the views column: preview the parked levels
            self.park_preview();
            let view = self.selected_view();
            self.preview = view.map(|v| self.unpark(v));
            self.preview_view = view;
        } else {
            self.preview = self.load_child();
        }
        self.preview_for = key;
    }

    /// What `open` shows for the focused level's selection.
    fn load_child(&self) -> Option<Level> {
        let mut child = self.load(self.ctx().child(self.top())?);
        // a blamed line opens its commit: on the blamed file
        if let Some(Item::Blame { origin, .. }) = self.top().selected() {
            child.list.select_where(|i| matches!(i, Item::File { change, .. } if change.path == origin.path));
        }
        Some(child)
    }

    /// The view selected in the views column.
    fn selected_view(&self) -> Option<View> {
        match self.stack[0].selected() {
            Some(Item::View(v)) => Some(*v),
            _ => None,
        }
    }

    fn park(&mut self, view: View, mut level: Level) {
        level.peek = false;
        self.parked.insert(view, Parked { level, refs_sig: self.refs_sig.clone() });
    }

    /// Park the preview if it is a view's level.
    fn park_preview(&mut self) {
        if let (Some(v), Some(p)) = (self.preview_view.take(), self.preview.take()) {
            self.park(v, p);
        }
    }

    /// The level of `view`: the parked one when still good, else a fresh load.
    /// Cheap views are reloaded anyway (status changes all the time); logs
    /// only when a ref moved since they were parked.
    fn unpark(&mut self, view: View) -> Level {
        match self.parked.remove(&view) {
            Some(p) => {
                let log = matches!(p.level.kind, Kind::Graph { .. } | Kind::FileLog { .. });
                if log && p.refs_sig == self.refs_sig { p.level } else { self.reload(&p.level) }
            }
            None => self.load(self.ctx().view_kind(view)),
        }
    }

    /// Park the current view's level; what was opened on top of it is dropped.
    fn leave_view(&mut self) {
        if self.stack.len() > 1 {
            self.stack.truncate(2);
            if let (Some(level), Some(v)) = (self.stack.pop(), self.selected_view()) {
                self.park(v, level);
            }
        }
        self.park_preview();
        self.preview_for = None;
    }

    pub fn push(&mut self, kind: Kind) {
        // the view previewed beside the views column goes out of sight
        self.park_preview();
        let level = self.load(kind);
        self.stack.push(level);
        self.preview_for = None;
    }

    fn go(&mut self, view: View) {
        self.leave_view();
        self.stack[0].list.set_query("");
        self.stack[0].list.select_where(|i| *i == Item::View(view));
        let level = self.unpark(view);
        self.stack.push(level);
    }

    fn open(&mut self) {
        if self.top().is_text() {
            return;
        }
        if self.layout.previews() && !self.shows_preview() {
            self.top_mut().peek = true;
            return;
        }
        self.sync_preview();
        if self.preview.is_none() && !self.layout.previews() {
            // no preview to promote (compact): load what `open` shows
            self.preview = match self.stack.len() {
                1 => self.selected_view().map(|v| self.unpark(v)),
                _ => self.load_child(),
            };
        }
        if let Some(mut level) = self.preview.take() {
            level.list.hold_top();
            self.stack.push(level);
            self.preview_for = None;
            self.preview_view = None;
        }
    }

    fn back(&mut self) {
        if self.finding() {
            self.top_mut().set_find("");
            return;
        }
        if !self.top().list.query().is_empty() {
            self.top_mut().list.set_query("");
            return;
        }
        if self.wide() && self.top().peek {
            self.top_mut().peek = false;
            return;
        }
        if self.stack.len() > 1 {
            let left = self.stack.pop();
            self.park_preview();
            // The level we left becomes the preview again: no reload, scroll kept.
            self.preview = left.filter(|l| self.belongs_beside(l));
            self.preview_for = self.preview.is_some().then(|| self.preview_key());
            let kept = self.stack.len() == 1 && self.preview.is_some();
            self.preview_view = if kept { self.selected_view() } else { None };
        }
    }

    /// Whether `level` can stand as the focused level's preview: it is what
    /// `open` shows, or the files of a range log; not one opened by another
    /// key (`o`, `t`, `d`…).
    fn belongs_beside(&self, level: &Level) -> bool {
        if self.ctx().child(self.top()).as_ref() == Some(&level.kind) {
            return true;
        }
        let Kind::Compare { a, b: Some(b) } = &level.kind else { return false };
        [false, true].into_iter().any(|both| self.top().kind == Kind::range(a, b, both))
    }

    fn move_by(&mut self, d: isize) {
        let page = self.page;
        let top = self.top_mut();
        if top.is_text() { top.list.scroll(d, page) } else { top.list.step(d, page) }
    }

    fn goto_top(&mut self) {
        let top = self.top_mut();
        top.list.first();
    }

    fn goto_bottom(&mut self) {
        let page = self.page;
        let top = self.top_mut();
        if top.is_text() { top.list.scroll_to_end(page) } else { top.list.last(page) }
    }

    /// In a text level: step the list it came from (next/previous file).
    /// Elsewhere: scroll the preview.
    fn neighbour(&mut self, d: isize) {
        let n = self.stack.len();
        if self.top().is_text() && n >= 2 {
            self.stack[n - 2].list.move_by(d);
            if let Some(kind) = self.ctx().child(&self.stack[n - 2]).filter(Kind::is_text) {
                let needle = self.top().find.clone();
                self.stack[n - 1] = self.load(kind);
                if !needle.is_empty() {
                    self.top_mut().set_find(&needle);
                }
            }
            return;
        }
        self.sync_preview();
        let page = self.preview_page;
        if let Some(p) = &mut self.preview {
            p.list.scroll(d * 3, page);
        }
    }

    /// A find is active in the focused text view or blame: `n`/`N` step
    /// through matches.
    pub fn finding(&self) -> bool {
        self.top().kind.finds() && !self.top().find.is_empty()
    }

    /// `/` in a text view or a blame: find, from what was last looked for.
    fn start_find(&mut self) {
        self.input = self.top().find.clone();
        self.mode = Mode::Find;
    }

    fn apply_find(&mut self) {
        let needle = self.input.clone();
        self.top_mut().set_find(&needle);
        self.show_hit();
    }

    fn next_match(&mut self, forward: bool) {
        let l = self.top_mut();
        let n = l.hits.len();
        if n == 0 {
            let needle = l.find.clone();
            return self.error(format!("not found: {needle}"));
        }
        let wrapped = (forward && l.hit + 1 == n) || (!forward && l.hit == 0);
        l.hit = if forward { (l.hit + 1) % n } else { (l.hit + n - 1) % n };
        let at = format!("match {}/{n}{}", l.hit + 1, if wrapped { " (wrapped)" } else { "" });
        self.show_hit();
        self.info(at);
    }

    /// Scroll so the current match is on screen, a third down from the top;
    /// in a blame, select it too.
    fn show_hit(&mut self) {
        let page = self.page.max(1);
        let l = self.top_mut();
        let Some(row) = l.current_hit() else { return };
        if !l.is_text() {
            l.list.select(row);
        }
        if row < l.list.offset || row >= l.list.offset + page {
            l.list.offset = 0;
            l.list.scroll(row.saturating_sub(page / 3) as isize, page);
        }
    }

    /// `p`/`c`: select the parent / child of the selected commit, `n` times.
    /// In a file's history, step to the older / newer change of the file.
    fn walk(&mut self, to_parent: bool, n: usize) {
        if matches!(self.top().kind, Kind::FileLog { .. }) {
            let n = n.max(1) as isize;
            return self.move_by(if to_parent { n } else { -n });
        }
        for _ in 0..n.max(1) {
            if !self.step(to_parent) {
                break;
            }
        }
    }

    fn step(&mut self, to_parent: bool) -> bool {
        let Some(Item::Commit(c)) = self.top().selected() else {
            self.error("select a commit in a log");
            return false;
        };
        let hash = c.hash().to_string();
        let short = self.abbreviate(&hash);
        let list = &self.top().list;
        let why = if self.top().loading() {
            " yet (still loading)"
        } else if !list.query().is_empty() {
            " (filtered out)"
        } else {
            ""
        };
        if to_parent {
            let Some(parent) = c.parents().next().map(String::from) else {
                self.info(format!("{short} is a root commit: no parent"));
                return false;
            };
            if self.top_mut().list.select_where(|i| matches!(i, Item::Commit(p) if p.hash() == parent)) {
                return true;
            }
            let parent = self.abbreviate(&parent);
            self.error(format!("parent {parent} is not in this list{why}"));
            return false;
        }
        // children are above their parents: take the nearest one
        let is_child = |r: &crate::list::Row<Item>| matches!(&r.item, Some(Item::Commit(p)) if p.parents().any(|h| h == hash));
        match list.find(list.sel, false, is_child) {
            Some(pos) => {
                self.top_mut().list.select(pos);
                true
            }
            None => {
                self.error(format!("no child of {short} in this list{why}"));
                false
            }
        }
    }

    fn hunk(&mut self, forward: bool) {
        if matches!(self.top().kind, Kind::Blame { .. }) {
            if let Some(p) = self.top().blame_group(forward) {
                self.top_mut().list.select(p);
            }
            return;
        }
        let level = if self.top().is_text() {
            self.stack.last_mut()
        } else {
            self.preview.as_mut().filter(|p| p.is_text())
        };
        let Some(l) = level else { return };
        // the map knows where files and hunks start, also in a word diff,
        // whose text has no marker; other texts have an empty one
        let starts_section = |i: usize| l.diff_map.starts_section(i);
        if let Some(pos) = l.list.find_row(l.list.offset, forward, starts_section) {
            l.list.offset = pos;
        }
    }

    /// Reload every level (and the preview) from git, keeping selections,
    /// filters and scroll positions. Logs (which can take long on big
    /// histories) are rerun only when a ref or HEAD moved, unless `force`;
    /// content searches only when forced. Waits for git: see
    /// `refresh_in_background` for the periodic refresh.
    pub fn refresh(&mut self, force: bool) {
        self.refreshing = None;
        let refreshed = self.refresh_job(force)();
        self.apply(refreshed);
    }

    /// `refresh(false)` without waiting for git (a `git status` takes a
    /// while in a big repository): `tick` shows the result when it is there.
    pub fn refresh_in_background(&mut self) {
        if self.refreshing.is_some() {
            return;
        }
        let job = self.refresh_job(false);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(job());
        });
        self.refreshing = Some(rx);
    }

    /// True while a background refresh is running.
    pub fn refreshing(&self) -> bool {
        self.refreshing.is_some()
    }

    /// The git side of a refresh, free of `self` so it can run in a thread.
    fn refresh_job(&self, force: bool) -> impl FnOnce() -> Refreshed + Send + 'static {
        let (git, config, theme, keymap) =
            (self.git.clone(), self.config.clone(), self.theme.clone(), self.keymap.clone());
        let (filter, old_sig) = (self.filter, self.refs_sig.clone());
        let stack: Vec<(Kind, bool)> = self.stack.iter().map(|l| (l.kind.clone(), l.deep)).collect();
        let preview = self.preview.as_ref().map(|p| p.kind.clone());
        move || {
            let levels = || {
                let state = git.state();
                let refs_moved = state.refs_sig != old_sig;
                let wanted = |k: &Kind| match k {
                    // rebuilt from the counts by `apply`, without git
                    Kind::Views => false,
                    Kind::Graph { .. } if k.git_search().is_some() => force,
                    Kind::Graph { .. } | Kind::FileLog { .. } => force || refs_moved,
                    // a revision's blame only changes if its name now means another
                    Kind::Blame { rev: Some(_), .. } => force || refs_moved,
                    _ => true,
                };
                let ctx = Ctx {
                    git: &git,
                    config: &config,
                    theme: &theme,
                    keymap: &keymap,
                    filter: &config.filters[filter],
                    remotes: &state.remotes,
                    counts: &Counts::default(),
                };
                let stack: Vec<(usize, Level)> = stack
                    .into_iter()
                    .enumerate()
                    .filter(|(_, (k, _))| wanted(k))
                    .map(|(i, (k, deep))| {
                        let mut level = ctx.load(k);
                        if deep {
                            // a failure shows the shallow tree; the next search retries
                            let _ = ctx.deepen(&mut level);
                        }
                        (i, level)
                    })
                    .collect();
                let preview = preview.filter(wanted).map(|k| ctx.load(k));
                (state, stack, preview)
            };
            let (counts, (state, stack, preview)) = git::join(|| Counts::read(&git), levels);
            Refreshed { state, counts, stack, preview }
        }
    }

    /// Show what a refresh loaded. Levels the user has left since it started
    /// are dropped; the others keep their selection, filter and scroll position.
    fn apply(&mut self, refreshed: Refreshed) {
        let Refreshed { state, counts, stack, preview } = refreshed;
        self.head = state.head;
        self.remotes = state.remotes;
        self.refs_sig = state.refs_sig;
        if counts != self.counts {
            self.counts = counts;
            self.stack[0] = self.reload(&self.stack[0]);
        }
        for (i, mut new) in stack {
            if let Some(old) = self.stack.get_mut(i).filter(|old| old.kind == new.kind) {
                restore(old, &mut new);
                *old = new;
            }
        }
        if let (Some(old), Some(mut new)) = (&mut self.preview, preview)
            && old.kind == new.kind
        {
            restore(old, &mut new);
            *old = new;
        }
    }

    fn reload(&self, old: &Level) -> Level {
        let mut new = self.load(old.kind.clone());
        restore(old, &mut new);
        new
    }

    /// Paints log rows on screen.
    pub fn painter(&self) -> Painter<'_> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        Painter { theme: &self.theme, remotes: &self.remotes, abbrev: self.abbrev, now }
    }

    /// The start of `hash`, as long as logs show it: for messages. What is
    /// copied goes through `Git::short_hash`, which keeps it unique.
    fn abbreviate(&self, hash: &str) -> String {
        hash.chars().take(self.abbrev).collect()
    }

    // ------------------------------------------------------------ targets

    /// The item actions apply to: in a text level, the one it was opened from.
    pub fn target(&self) -> Option<&Item> {
        self.target_level().selected()
    }

    /// The level whose selection actions apply to: below a text view, the
    /// list it was opened from.
    pub fn target_level(&self) -> &Level {
        let n = self.stack.len();
        if self.top().is_text() && n >= 2 { &self.stack[n - 2] } else { self.top() }
    }

    fn target_rev(&self) -> Option<String> {
        let item = self.target()?;
        item.rev().map(String::from).or_else(|| item.file().and_then(|f| f.rev))
    }

    fn target_file(&self) -> Option<FileRef> {
        let mut f = self.target()?.file()?;
        if let Kind::Blame { worktree, .. } = &self.top().kind
            && f.worktree.is_none()
        {
            f.worktree = worktree.clone();
        }
        Some(f)
    }

    fn absolute(&self, f: &FileRef) -> PathBuf {
        f.worktree.clone().unwrap_or_else(|| self.git.root().to_path_buf()).join(&f.path)
    }

    // ------------------------------------------------------------ actions

    pub fn run(&mut self, action: Action, count: usize) {
        let n = count.max(1) as isize;
        let lines = |count: usize| u32::try_from(count.max(1)).unwrap_or(u32::MAX);
        let half = (self.page / 2).max(1) as isize;
        let page = self.page.max(1) as isize;
        match action {
            Action::Down => self.move_by(n),
            Action::Up => self.move_by(-n),
            Action::HalfDown => self.move_by(half * n),
            Action::HalfUp => self.move_by(-half * n),
            Action::PageDown => self.move_by(page * n),
            Action::PageUp => self.move_by(-page * n),
            Action::Top => self.goto_top(),
            Action::Bottom => self.goto_bottom(),
            Action::Open => self.open(),
            Action::Back => self.back(),
            Action::PreviewDown => self.neighbour(n),
            Action::PreviewUp => self.neighbour(-n),
            Action::NextHunk if self.finding() => self.next_match(true),
            Action::PrevHunk if self.finding() => self.next_match(false),
            Action::NextHunk => self.hunk(true),
            Action::PrevHunk => self.hunk(false),
            // in a diff or a file, p keeps meaning "previous" (hunk or match)
            Action::Parent if self.finding() && self.top().is_text() => self.next_match(false),
            Action::Parent if self.top().is_text() => self.hunk(false),
            Action::Parent if matches!(self.top().kind, Kind::Blame { .. }) => self.blame_parent(),
            Action::Child if self.top().is_text() => {}
            Action::Parent => self.walk(true, count),
            Action::Child => self.walk(false, count),
            Action::Search if self.top().kind.finds() => self.start_find(),
            Action::Search => self.start_search(),
            Action::Command => self.start_command(""),
            Action::SearchContent => self.start_command("search "),
            Action::CycleFilter => self.cycle_filter(),
            Action::Mark => self.toggle_mark(),
            Action::Diff => self.diff(),
            Action::Tree => self.tree(),
            Action::ViewFile => self.view_file(),
            Action::Edit => self.edit(),
            Action::EditRev => self.edit_rev(),
            Action::Follow => self.follow(),
            Action::Blame => self.blame(),
            Action::Whitespace => self.toggle_whitespace(),
            Action::WordDiff => self.toggle_word_diff(),
            Action::SplitDiff => self.toggle_split_diff(),
            Action::MoreContext => self.set_context(self.config.context.saturating_add(lines(count))),
            Action::LessContext => self.set_context(self.config.context.saturating_sub(lines(count))),
            Action::Yank => self.yank(),
            Action::YankCommit => self.yank_commit(),
            Action::Layout => self.set_layout(self.layout.next()),
            Action::Refresh => {
                self.refresh(true);
                self.info("reloaded");
            }
            Action::GoGraph => self.go(View::Graph),
            Action::GoRefs => self.go(View::Refs),
            Action::GoStatus => self.go(View::Status),
            Action::GoStashes => self.go(View::Stashes),
            Action::GoWorktrees => self.go(View::Worktrees),
            Action::Help => self.push(Kind::Help),
            Action::Quit => self.quit = true,
        }
    }

    fn cycle_filter(&mut self) {
        self.filter = (self.filter + 1) % self.config.filters.len();
        self.apply_filter();
    }

    fn apply_filter(&mut self) {
        let f = &self.config.filters[self.filter];
        let text = format!("filter: {} ({})", f.name, f.args.join(" "));
        // the graph of the old filter is stale, wherever it is kept
        self.parked.remove(&View::Graph);
        if self.preview_view == Some(View::Graph) {
            self.preview = None;
            self.preview_view = None;
            self.preview_for = None;
        }
        let on_graph = matches!(self.stack[0].selected(), Some(Item::View(View::Graph)));
        if on_graph && self.stack.len() >= 2 {
            self.stack.truncate(1);
            self.go(View::Graph);
        }
        self.info(text);
    }

    /// Mark the selected revision as diff base; marking it again clears the mark.
    fn toggle_mark(&mut self) {
        match self.target_rev() {
            Some(rev) if self.mark.as_ref() == Some(&rev) => {
                self.mark = None;
                self.info("mark cleared");
            }
            Some(rev) => {
                self.info(format!("mark: {rev}  (d on another revision diffs against it, m again clears)"));
                self.mark = Some(rev);
            }
            None => self.error("nothing to mark here"),
        }
    }

    /// In a diff: hide or show whitespace changes, in this diff and the next
    /// ones, keeping the scroll position.
    fn toggle_whitespace(&mut self) {
        if !matches!(self.top().kind, Kind::Diff(_)) {
            return self.error("whitespace can only be toggled in a diff");
        }
        self.config.whitespace = self.config.whitespace.toggled();
        self.reload_diff();
        self.info(match self.config.whitespace {
            Whitespace::Ignore => "whitespace changes hidden (git diff -w)",
            Whitespace::Show => "whitespace changes shown",
        });
    }

    /// In a diff: show it as a word diff (`--word-diff`) or a line diff,
    /// this diff and the next ones, keeping the scroll position.
    fn toggle_word_diff(&mut self) {
        if !matches!(self.top().kind, Kind::Diff(_)) {
            return self.error("word diff can only be toggled in a diff");
        }
        self.config.word_diff = !self.config.word_diff;
        self.reload_diff();
        self.info(match self.config.word_diff {
            true => "word diff (git diff --word-diff)",
            false => "line diff",
        });
    }

    /// In a diff: split it, the old version on the left and the new one on
    /// the right, or show it unified, this diff and the next ones, keeping
    /// the scroll position.
    fn toggle_split_diff(&mut self) {
        if !matches!(self.top().kind, Kind::Diff(_)) {
            return self.error("diffs can only be split in a diff");
        }
        self.config.split_diff = !self.config.split_diff;
        self.reload_diff();
        self.info(match self.config.split_diff {
            true if self.top().diff_map.combined() => "split diff (a merge's combined diff stays unified)",
            true => "split diff",
            false => "unified diff",
        });
    }

    /// In a diff: show `n` lines of context around changes (`-U<n>`), in
    /// this diff and the next ones.
    fn set_context(&mut self, n: u32) {
        if !matches!(self.top().kind, Kind::Diff(_)) {
            return self.error("the context can only be changed in a diff");
        }
        if n != self.config.context {
            self.config.context = n;
            self.reload_diff();
        }
        self.info(format!("{n} lines of context (git diff -U{n})"));
    }

    /// Reload the diffs of the stack, each keeping the line at the top of
    /// its screen there (or the next one left) and the match of a find it was
    /// at, and the commits: which
    /// files of a merge were resolved by hand depends on the diff options
    /// too.
    fn reload_diff(&mut self) {
        for i in 0..self.stack.len() {
            match self.stack[i].kind {
                Kind::Diff(_) => {
                    let mut reloaded = self.reload(&self.stack[i]);
                    let old = &self.stack[i];
                    let at = source::diff_anchor(&old.diff_map, old.list.offset, &reloaded.diff_map);
                    // the matches are other rows now, and not as many
                    let hit = old.current_hit().and_then(|row| {
                        source::match_anchor(&old.diff_map, row, &reloaded.diff_map, &reloaded.hits)
                    });
                    if let Some(hit) = hit {
                        reloaded.hit = hit;
                    }
                    reloaded.list.offset = at.unwrap_or(reloaded.list.len());
                    // the diff may have got shorter
                    reloaded.list.scroll(0, self.page);
                    self.stack[i] = reloaded;
                }
                Kind::Commit { .. } => self.stack[i] = self.reload(&self.stack[i]),
                _ => {}
            }
        }
    }

    fn diff(&mut self) {
        let Some(rev) = self.target_rev() else { return self.error("nothing to diff here") };
        match self.mark.clone() {
            Some(base) if base != rev => {
                let (base, rev, both) = if self.git.is_ancestor(&base, &rev) {
                    (base, rev, false)
                } else if self.git.is_ancestor(&rev, &base) {
                    (rev, base, false)
                } else {
                    (base, rev, true)
                };
                self.push(Kind::range(&base, &rev, both));
                self.push(Kind::Compare { a: base, b: Some(rev) });
            }
            _ => self.push(Kind::Compare { a: rev, b: None }),
        }
    }

    fn tree(&mut self) {
        let file = self.target_file().filter(|f| f.rev.is_some());
        let rev = self.target_rev().unwrap_or_else(|| "HEAD".into());
        match file {
            // open the file's directory with the file selected
            Some(f) => {
                let dir = f.path.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
                self.push(Kind::Tree { rev, dir });
                self.top_mut()
                    .list
                    .select_where(|i| matches!(i, Item::Entry { path, .. } if **path == *f.path));
            }
            None => self.push(Kind::Tree { rev, dir: String::new() }),
        }
    }

    fn view_file(&mut self) {
        if let Some(Item::Blame { .. }) = self.target() {
            return self.error("in a blame, b shows the file at the line's commit");
        }
        match self.target_file() {
            Some(FileRef { rev: Some(rev), path, .. }) => self.push(Kind::Blob { rev, path }),
            Some(_) => self.error("that's the working tree file: e opens it in your editor"),
            None => self.error("no file selected"),
        }
    }

    fn editor(&mut self, path: PathBuf) {
        let ed = editor::resolve(|k| std::env::var(k).ok(), self.git.config("core.editor"));
        match config::split_args(&ed) {
            Ok(mut cmd) if !cmd.is_empty() => {
                cmd.push(path.display().to_string());
                self.external = Some(cmd);
            }
            _ => self.error(format!("cannot parse editor command `{ed}`")),
        }
    }

    fn edit(&mut self) {
        let Some(f) = self.target_file() else { return self.error("no file selected") };
        let path = self.absolute(&f);
        if path.exists() {
            self.editor(path);
        } else {
            self.error(format!("{} is not in the working tree (E opens that revision)", f.path));
        }
    }

    /// Write the file at its revision to a read-only temp file and open it.
    fn edit_rev(&mut self) {
        let Some(f) = self.target_file() else { return self.error("no file selected") };
        let Some(rev) = f.rev.clone() else { return self.edit() };
        let base = std::env::temp_dir().join("gawp");
        let Some(path) = temp_path(&base, &rev, &f.path) else {
            // a crafted tree can hold `..` entries: never write outside `base`
            return self.error(format!("refusing to open {}: unsafe path", f.path));
        };
        let result = self
            .git
            .blob(&rev, &f.path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| write_readonly(&path, &bytes).map(|_| path).map_err(|e| e.to_string()));
        match result {
            Ok(path) => self.editor(path),
            Err(e) => self.error(e),
        }
    }

    fn follow(&mut self) {
        match self.target() {
            Some(Item::Entry { rev, path, kind: TreeKind::Dir }) => {
                let args = vec!["--end-of-options".into(), rev.to_string(), "--".into(), path.to_string()];
                let title = format!("log · {path}/");
                self.push(Kind::Graph { title, args });
            }
            _ => match self.target_file() {
                Some(f) => self.push(Kind::FileLog { path: f.path }),
                None => self.error("no file selected"),
            },
        }
    }

    /// Blame the selected file; from a blamed line, at that line's commit;
    /// from a file view, at the line at the top of the screen.
    fn blame(&mut self) {
        let top = self.top();
        let (file, line) = match (&top.kind, self.target()) {
            (Kind::Blob { rev, path }, _) => {
                let f = FileRef { rev: Some(rev.clone()), path: path.clone(), worktree: None };
                (Some(f), top.list.offset + 1)
            }
            (_, Some(Item::Blame { orig_line, .. })) => (self.target_file(), *orig_line as usize),
            _ => (self.target_file(), 1),
        };
        match file {
            Some(f) => self.push_blame(f.rev, f.path, f.worktree, line),
            None => self.error("no file selected"),
        }
    }

    /// `p` in a blame: blame the file as it was before the selected line's
    /// commit, on that line.
    fn blame_parent(&mut self) {
        let Kind::Blame { worktree, .. } = &self.top().kind else { return };
        let worktree = worktree.clone();
        let Some(Item::Blame { origin, orig_line, .. }) = self.top().selected() else { return };
        let line = *orig_line as usize;
        match origin.previous.clone() {
            Some((rev, path)) => self.push_blame(Some(rev), path, worktree, line),
            None => {
                let short = self.abbreviate(&origin.hash);
                self.info(format!("{short} added this line: nothing to blame before it"))
            }
        }
    }

    /// Open a blame with line `line` (from 1) selected, a third down the screen.
    fn push_blame(&mut self, rev: Option<String>, path: String, worktree: Option<PathBuf>, line: usize) {
        self.push(Kind::Blame { rev, path, worktree });
        let page = self.page.max(1);
        let top = self.top_mut();
        let line = line.clamp(1, top.list.len().max(1)) as u32;
        if top.list.select_where(|i| matches!(i, Item::Blame { line: l, .. } if *l == line)) {
            top.list.offset = top.list.sel.saturating_sub(page / 3);
        }
    }

    /// Copy the selection: a commit or blame line gives its short hash, a
    /// file its path.
    fn yank(&mut self) {
        let short = |hash: &str| self.git.short_hash(hash, self.abbrev);
        let text = match self.target() {
            Some(Item::Worktree(w)) => Some(w.path.display().to_string()),
            Some(item @ (Item::Commit(_) | Item::Blame { .. })) => item.rev().map(short),
            Some(item) => item.file().map(|f| f.path).or_else(|| item.rev().map(String::from)),
            None => None,
        };
        self.copy_or_say(text)
    }

    /// Copy the short hash of the commit the selection belongs to, or the
    /// open commit or diff shows.
    fn yank_commit(&mut self) {
        let text = self.target_level().context_commit().map(|h| self.git.short_hash(h, self.abbrev));
        self.copy_or_say(text)
    }

    fn copy_or_say(&mut self, text: Option<String>) {
        let Some(text) = text else { return self.error("nothing to copy") };
        match self.copy(&text) {
            Ok(()) => self.info(format!("copied {text}")),
            Err(e) => self.error(format!("copy failed: {e}")),
        }
    }

    /// Put `text` in the system clipboard through the display server, or,
    /// without one (over ssh), ask the terminal to with OSC 52.
    fn copy(&mut self, text: &str) -> std::io::Result<()> {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        if let Some(clipboard) = &mut self.clipboard
            && clipboard.set_text(text).is_ok()
        {
            return Ok(());
        }
        let seq = format!("\x1b]52;c;{}\x07", base64(text.as_bytes()));
        let mut out = std::io::stdout();
        out.write_all(seq.as_bytes()).and_then(|_| out.flush())
    }

    // ------------------------------------------------------------ search popup

    /// `/` in a list: open the popup on the current filter or search.
    fn start_search(&mut self) {
        self.input = self.top().list.query().to_string();
        // On a graph, the popup can also search diff content and whole
        // messages; reopening it on such a result edits that search.
        let top = &self.top().kind;
        let (content, input) = match (top, top.git_search()) {
            (_, Some((field, pattern, base))) => {
                (Some(ContentSearch::new(base.to_vec(), field, pattern)), Some(pattern.to_string()))
            }
            (Kind::Graph { args, .. }, None) => {
                (Some(ContentSearch::new(args.clone(), Field::Content, "")), None)
            }
            _ => (None, None),
        };
        self.content = content;
        if let Some(input) = input {
            self.input = input;
        }
        self.mode = Mode::Search;
        self.field_cursor = self.field_cursor.min(self.search_choices().len().saturating_sub(1));
        self.apply_search();
    }

    /// Checkboxes offered by the search popup for the focused list.
    pub fn search_choices(&self) -> Vec<Field> {
        let top = self.top();
        let mut choices: Vec<Field> = top.list.available_fields().iter().collect();
        // not over a tag of a tree or a blob: git has no log to search there
        if matches!(top.kind, Kind::Graph { .. }) && (top.loading() || !top.no_items()) {
            choices.extend([Field::Body, Field::Content]);
        }
        choices
    }

    /// The field enabled in the popup that git searches, if any: diff
    /// content first, then whole messages.
    fn git_field(&self) -> Option<Field> {
        [Field::Content, Field::Body].into_iter().find(|&f| self.search_fields.contains(f))
    }

    /// Apply the popup to the list: a fuzzy filter on the enabled fields, or,
    /// with diff content or body enabled, a (debounced) `git log -G` or
    /// `git log --grep` search.
    fn apply_search(&mut self) {
        let pattern = self.input.trim().to_string();
        if let Some(field) = self.git_field()
            && let Some(cs) = &mut self.content
        {
            cs.set_pattern(field, &pattern);
            self.top_mut().list.set_query("");
            if pattern.is_empty() {
                self.pop_content();
            }
            return;
        }
        if let Some(cs) = &mut self.content {
            cs.set_pattern(Field::Content, "");
        }
        self.pop_content();
        let live = self.search_fields.intersect(self.top().list.available_fields());
        let query = if live.is_empty() { String::new() } else { self.input.clone() };
        if live.contains(Field::Path) && !query.trim().is_empty() && !self.top().deep {
            // a path search in a tree looks at every depth, not just this directory
            let mut level = self.stack.pop().expect("stack is never empty");
            let res = self.ctx().deepen(&mut level);
            self.stack.push(level);
            if let Err(e) = res {
                self.error(e.to_string());
            }
        }
        let list = &mut self.top_mut().list;
        list.set_fields(live);
        list.set_query(&query);
    }

    /// Enter: keep the filter; a pending content search starts right away.
    fn finish_search(&mut self) {
        if let Some(cs) = &mut self.content
            && cs.due.is_some()
        {
            cs.due = Some(Instant::now());
        }
    }

    /// Esc: drop the filter and any content search.
    fn cancel_search(&mut self) {
        self.content = None;
        self.pop_content();
        self.top_mut().list.set_query("");
    }

    /// Leave a content search result, back to the graph it was started from.
    fn pop_content(&mut self) {
        if self.stack.len() > 1 && self.top().kind.git_search().is_some() {
            self.stack.pop();
            self.preview_for = None;
        }
    }

    /// True while a content search is waiting or running.
    pub fn searching(&self) -> bool {
        let pending = self.content.as_ref().is_some_and(|cs| cs.due.is_some());
        pending || (self.top().kind.git_search().is_some() && self.top().loading())
    }

    /// Levels on screen (stack and preview).
    fn levels_mut(&mut self) -> impl Iterator<Item = &mut Level> {
        self.stack.iter_mut().chain(self.preview.as_mut())
    }

    /// How long the main loop may sleep before `tick` has work to do.
    pub fn wake_in(&self) -> Option<Duration> {
        let due =
            self.content.as_ref().and_then(|cs| cs.due).map(|d| d.saturating_duration_since(Instant::now()));
        let levels = || self.stack.iter().chain(self.preview.as_ref());
        // a running filter continues right away; a loading log is polled
        let filtering = levels().any(|l| l.list.filtering()).then_some(Duration::ZERO);
        let waiting = self.refreshing.is_some() || levels().any(Level::loading);
        let poll = waiting.then_some(Duration::from_millis(40));
        due.into_iter().chain(filtering).chain(poll).min()
    }

    /// Advance background work: start a pending content search, take the rows
    /// streaming into logs. Returns true when the screen should be redrawn.
    pub fn tick(&mut self) -> bool {
        let mut changed = self.start_content_search();
        changed |= self.finish_refresh();
        let theme = self.theme.clone();
        for level in self.levels_mut() {
            changed |= level.pump(&theme, None);
            changed |= level.list.work(Some(FILTER_SLICE));
        }
        changed
    }

    /// Take the result of a background refresh, if it is there.
    fn finish_refresh(&mut self) -> bool {
        let Some(rx) = &self.refreshing else { return false };
        match rx.try_recv() {
            Ok(refreshed) => {
                self.refreshing = None;
                self.apply(refreshed);
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.refreshing = None;
                false
            }
        }
    }

    /// Run the content search once typing has paused, replacing the results
    /// shown; only where the search was started from.
    fn start_content_search(&mut self) -> bool {
        let Some(cs) = &mut self.content else { return false };
        if !cs.due.is_some_and(|d| Instant::now() >= d) {
            return false;
        }
        cs.due = None;
        let kind = Kind::search(cs.field, &cs.base, &cs.pattern);
        let base = cs.base.clone();
        let top = &self.top().kind;
        let on_base = matches!(top, Kind::Graph { args, .. } if *args == base) || top.git_search().is_some();
        if !on_base {
            return false;
        }
        let level = self.load(kind);
        if self.top().kind.git_search().is_some() {
            *self.top_mut() = level;
        } else {
            self.stack.push(level);
        }
        self.preview_for = None;
        true
    }

    fn on_search_key(&mut self, e: KeyEvent) -> bool {
        let choices = self.search_choices();
        match e.code {
            KeyCode::Up => self.field_cursor = self.field_cursor.saturating_sub(1),
            KeyCode::Down => self.field_cursor = (self.field_cursor + 1).min(choices.len().saturating_sub(1)),
            KeyCode::Tab => {
                if let Some(&f) = choices.get(self.field_cursor) {
                    self.search_fields.toggle(f);
                    // git searches one of them at a time: turning one on turns the other off
                    let other = match f {
                        Field::Body => Some(Field::Content),
                        Field::Content => Some(Field::Body),
                        _ => None,
                    };
                    if let Some(other) = other.filter(|_| self.search_fields.contains(f)) {
                        self.search_fields.remove(other);
                    }
                }
            }
            _ => return false,
        }
        true
    }

    pub fn set_layout(&mut self, layout: Layout) {
        self.layout = layout;
        // the preview may come or go: sync_preview decides
        self.preview_for = None;
        self.info(format!("layout: {}", layout.name()));
    }

    // ------------------------------------------------------------ command line

    fn start_command(&mut self, prefill: &str) {
        self.input = prefill.to_string();
        self.mode = Mode::Command;
    }

    pub fn execute(&mut self, line: &str) {
        let line = line.trim();
        let (cmd, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        let filter_args = || self.config.filters[self.filter].args.clone();
        match cmd {
            "" => {}
            "q" | "quit" => self.quit = true,
            "log" => match config::split_args(rest) {
                Ok(args) => self.push(Kind::Graph { title: format!("log · {rest}"), args }),
                Err(e) => self.error(e),
            },
            "filter" => match self.config.filters.iter().position(|f| f.name == rest) {
                Some(i) => {
                    self.filter = i;
                    self.go(View::Graph);
                    self.apply_filter();
                }
                None => {
                    let names: Vec<&str> = self.config.filters.iter().map(|f| f.name.as_str()).collect();
                    self.error(format!("filters: {}", names.join(", ")));
                }
            },
            "layout" if rest.is_empty() => self.set_layout(self.layout.next()),
            "layout" => match Layout::parse(rest) {
                Ok(l) => self.set_layout(l),
                Err(e) => self.error(e),
            },
            "diff" => match rest.split_whitespace().collect::<Vec<_>>()[..] {
                [a] => self.push(Kind::Compare { a: a.into(), b: None }),
                [a, b] => self.push(Kind::Compare { a: a.into(), b: Some(b.into()) }),
                _ => self.error("usage: diff A [B]"),
            },
            "show" if rest.is_empty() => self.error("usage: show REV or show REV:PATH"),
            "show" => match rest.split_once(':') {
                Some((rev, path)) => {
                    let rev = if rev.is_empty() { "HEAD" } else { rev };
                    self.push(Kind::Blob { rev: rev.into(), path: path.into() });
                }
                None => match self.git.resolve(rest) {
                    Ok(hash) => self.push(Kind::Commit { rev: hash, pickaxe: None, grep: None }),
                    Err(e) => self.error(e.to_string()),
                },
            },
            "tree" => {
                let rev = if rest.is_empty() { "HEAD" } else { rest };
                self.push(Kind::Tree { rev: rev.into(), dir: String::new() });
            }
            "follow" if rest.is_empty() => self.error("usage: follow PATH"),
            "follow" => self.push(Kind::FileLog { path: rest.into() }),
            "blame" => match rest.split_whitespace().collect::<Vec<_>>()[..] {
                [path] => self.push_blame(None, path.into(), None, 1),
                [path, rev] => self.push_blame(Some(rev.into()), path.into(), None, 1),
                _ => self.error("usage: blame PATH [REV]"),
            },
            "search" | "grep" if rest.is_empty() => self.error(format!("usage: {cmd} PATTERN")),
            "search" => {
                let mut args = vec!["-G".into(), rest.into()];
                args.extend(filter_args());
                self.push(Kind::Graph { title: format!("search · {rest}"), args });
            }
            "grep" => {
                let mut args = vec!["-i".into(), "--grep".into(), rest.into()];
                args.extend(filter_args());
                self.push(Kind::Graph { title: format!("grep · {rest}"), args });
            }
            other => self.error(format!("unknown command `{other}` (? lists them)")),
        }
    }

    // ------------------------------------------------------------ input

    pub fn on_key(&mut self, e: KeyEvent) {
        if e.modifiers.contains(KeyModifiers::CONTROL) && e.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        match self.mode {
            Mode::Normal => self.on_normal(Key::from_event(e)),
            Mode::Search | Mode::Command | Mode::Find => self.on_input(e),
        }
    }

    fn on_normal(&mut self, key: Key) {
        self.message = None;
        if self.pending.is_empty()
            && let KeyCode::Char(c @ '0'..='9') = key.code
            && key.mods.is_empty()
            && (self.count.is_some() || c != '0')
            && !self.keymap.is_bound(key)
        {
            let digit = c as usize - '0' as usize;
            self.count = Some(self.count.unwrap_or(0).saturating_mul(10).saturating_add(digit).min(99_999));
            return;
        }
        self.pending.push(key);
        match self.keymap.lookup(&self.pending) {
            Lookup::Pending => {}
            Lookup::Action(a) => {
                self.pending.clear();
                let n = self.count.take().unwrap_or(1);
                self.run(a, n);
            }
            Lookup::None => {
                self.pending.clear();
                self.count = None;
            }
        }
    }

    fn on_input(&mut self, e: KeyEvent) {
        let ctrl = e.modifiers.contains(KeyModifiers::CONTROL);
        if self.mode == Mode::Search && self.on_search_key(e) {
            self.apply_search();
            return;
        }
        match e.code {
            KeyCode::Esc => {
                match self.mode {
                    Mode::Search => self.cancel_search(),
                    Mode::Find => self.top_mut().set_find(""),
                    _ => {}
                }
                self.mode = Mode::Normal;
                return;
            }
            KeyCode::Enter => {
                let was = self.mode;
                self.mode = Mode::Normal;
                match was {
                    Mode::Command => {
                        let line = std::mem::take(&mut self.input);
                        self.execute(&line);
                    }
                    Mode::Search => self.finish_search(),
                    Mode::Find | Mode::Normal => {}
                }
                return;
            }
            KeyCode::Backspace if self.input.is_empty() => self.mode = Mode::Normal,
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Char('u') if ctrl => self.input.clear(),
            KeyCode::Char('w') if ctrl => delete_last_word(&mut self.input),
            KeyCode::Down | KeyCode::Char('n') if ctrl || e.code == KeyCode::Down => {
                self.top_mut().list.move_by(1)
            }
            KeyCode::Up | KeyCode::Char('p') if ctrl || e.code == KeyCode::Up => {
                self.top_mut().list.move_by(-1)
            }
            KeyCode::Char(c) if !ctrl => self.input.push(c),
            _ => {}
        }
        match self.mode {
            Mode::Search => self.apply_search(),
            Mode::Find => self.apply_find(),
            _ => {}
        }
    }
}

/// What a refresh read from git.
struct Refreshed {
    state: RepoState,
    counts: Counts,
    /// Reloaded levels, by position in the stack.
    stack: Vec<(usize, Level)>,
    preview: Option<Level>,
}

/// Carry the user's place in `old` over to `new`, the same level reloaded:
/// filter, selection, scroll position and find.
fn restore(old: &Level, new: &mut Level) {
    new.list.set_fields(old.list.fields());
    new.list.set_query(old.list.query());
    if let Some(key) = old.selected().map(Item::key)
        && !new.list.select_where(|it| it.key() == key)
        && new.loading()
    {
        // a streaming log: select it when it arrives
        new.want = Some(Want { key: key.into_owned(), seen: new.list.len() });
    }
    new.list.offset = old.list.offset;
    new.list.detached = old.list.detached;
    new.peek = old.peek;
    if !old.find.is_empty() {
        new.set_find(&old.find);
        new.hit = old.hit.min(new.hits.len().saturating_sub(1));
    }
}

/// A view's level kept aside while another view is shown.
struct Parked {
    level: Level,
    /// Refs and HEAD when it was parked: a log is stale once they moved.
    refs_sig: String,
}

/// Filtering a big list runs in slices this long, between keystrokes.
const FILTER_SLICE: Duration = Duration::from_millis(8);

/// Debounce before a content search starts, so typing doesn't spawn a git per key.
const CONTENT_DEBOUNCE: Duration = Duration::from_millis(300);

/// A search by git typed in the search popup: diff content (`git log -G`)
/// or whole messages (`git log -i --grep`).
struct ContentSearch {
    /// Arguments of the graph the search started from.
    base: Vec<String>,
    /// `Field::Content` or `Field::Body`.
    field: Field,
    pattern: String,
    /// When to start the search, once typing pauses.
    due: Option<Instant>,
}

impl ContentSearch {
    fn new(base: Vec<String>, field: Field, pattern: &str) -> Self {
        ContentSearch { base, field, pattern: pattern.to_string(), due: None }
    }

    /// A new pattern or field schedules another search (the running one is
    /// replaced).
    fn set_pattern(&mut self, field: Field, pattern: &str) {
        if pattern != self.pattern || field != self.field {
            self.field = field;
            self.pattern = pattern.to_string();
            self.due = (!pattern.is_empty()).then(|| Instant::now() + CONTENT_DEBOUNCE);
        }
    }
}

/// Delete the last word of `input` and the spaces after it, as Ctrl-w does.
fn delete_last_word(input: &mut String) {
    let cut = input.trim_end().rfind(char::is_whitespace).map_or(0, |i| i + 1);
    input.truncate(cut);
}

/// Where `E` puts `path` at `rev`: `base/<rev>/<path>`, or `None` when the
/// path could escape `base` (empty, `.` or `..` components, absolute paths;
/// a crafted tree can contain entries named `..`).
pub fn temp_path(base: &Path, rev: &str, path: &str) -> Option<PathBuf> {
    let rev: String = rev
        .chars()
        .take(10)
        .map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' })
        .collect();
    let rev = if rev.is_empty() || rev.chars().all(|c| c == '.') { "_".to_string() } else { rev };
    let mut out = base.join(rev);
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains('\0') {
            return None;
        }
        out.push(part);
    }
    Some(out)
}

/// Write `bytes` to a fresh read-only file at `path`. Whatever was there is
/// removed first (a symlink is removed, not followed) and the file is
/// created exclusively, so the write can't land anywhere else.
fn write_readonly(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    let mut perms = file.metadata()?.permissions();
    perms.set_readonly(true);
    file.set_permissions(perms)
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], chunk.get(1).copied().unwrap_or(0), chunk.get(2).copied().unwrap_or(0)];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            out.push(if i <= chunk.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleting_a_word_takes_the_spaces_after_it() {
        for (input, left) in [
            ("", ""),
            ("  ", ""),
            ("one", ""),
            ("one two", "one "),
            ("one two  ", "one "),
            ("one\ttwo", "one\t"),
            ("  one", "  "),
            ("déjà vu", "déjà "),
        ] {
            let mut text = input.to_string();
            delete_last_word(&mut text);
            assert_eq!(text, left, "{input:?}");
        }
    }

    #[test]
    fn temp_paths_stay_inside_their_folder() {
        let base = Path::new("/tmp/gawp");
        assert_eq!(
            temp_path(base, "a1b2c3d4e5f6", "src/lib.rs"),
            Some(PathBuf::from("/tmp/gawp/a1b2c3d4e5/src/lib.rs"))
        );
        assert_eq!(temp_path(base, "HEAD~2", "README"), Some(PathBuf::from("/tmp/gawp/HEAD_2/README")));
        assert_eq!(
            temp_path(base, "..", "x"),
            Some(PathBuf::from("/tmp/gawp/_/x")),
            "rev can't climb either"
        );
        assert_eq!(temp_path(base, "../../etc", "x"), Some(PathBuf::from("/tmp/gawp/.._.._etc/x")));
        for bad in ["a/../x", "../x", "a/../../../../home/u/.bashrc", "/etc/passwd", "a//b", "./x", "", "a/"]
        {
            assert_eq!(temp_path(base, "abc", bad), None, "{bad:?}");
        }
    }

    #[test]
    fn rewriting_a_temp_file_replaces_a_planted_symlink_instead_of_following_it() {
        let dir = std::env::temp_dir().join(format!("gawp-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, "precious").unwrap();
        let path = dir.join("file");
        std::os::unix::fs::symlink(&victim, &path).unwrap();
        write_readonly(&path, b"blob").unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "blob");
        write_readonly(&path, b"again").unwrap(); // re-opening the same file works
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "again");
        assert!(std::fs::metadata(&path).unwrap().permissions().readonly());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        for (input, want) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), want);
        }
    }
}
