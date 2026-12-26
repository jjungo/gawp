//! Rendering. Top to bottom: header, body, status line, key hints. The body
//! shows where you came from, the focused level and a preview of what `open`
//! would show, arranged by the current [`Layout`](crate::layout::Layout)
//! (text levels and the graph view take the whole width). The compact layout
//! drops the borders, folds the focused level's title into the header and
//! shares one line between status and key hints.

use crate::app::{App, Mode};
use crate::find;
use crate::keymap::Action;
use crate::layout::{Fit, Layout as Arrangement, Want};
use crate::list::{Field, Row};
use crate::source::{Item, Kind, Level, Painter};
use crate::theme::Theme;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, List, ListItem, ListState, Paragraph, Wrap};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Parent,
    Focus,
    Preview,
}

const VIEWS_WIDTH: u16 = 20;
/// Width of the search popup, borders included.
const SEARCH_WIDTH: u16 = 58;

pub fn draw(f: &mut Frame, app: &mut App) {
    let compact = app.layout == Arrangement::Compact;
    let [header, body, status, keys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(if compact { 0 } else { 1 }),
    ])
    .areas(f.area());

    // the body first: it sets `app.page`, which the compact header shows
    draw_body(f, body, app);
    draw_header(f, header, app);
    let idle = app.mode == Mode::Normal && app.message.is_none();
    if compact && idle {
        draw_keys(f, status, app);
        draw_pending(f, status, app);
    } else {
        draw_status(f, status, app);
        draw_keys(f, keys, app);
    }
    if app.mode == Mode::Search {
        draw_search(f, body, app);
    }
    // Commit messages, names and file contents come from the repository:
    // nothing they contain may reach the terminal as a control sequence.
    defuse(f.buffer_mut());
}

/// The search popup: query, then a checkbox per field of the focused list.
fn draw_search(f: &mut Frame, body: Rect, app: &App) {
    let t = &app.theme;
    let choices = app.search_choices();
    let mut query = prompt("/ ", app);
    query.push_span(Span::styled(if app.searching() { "  searching…" } else { "" }, t.dim));
    let mut lines = vec![query, Line::styled("  every word must appear · ~word: fuzzy", t.hint)];
    for (i, field) in choices.iter().enumerate() {
        let on = app.search_fields.contains(*field);
        let label = match field {
            Field::Body => "message body".to_string(),
            Field::Content => "diff content (git log -G, replaces the list)".to_string(),
            other => other.name().to_string(),
        };
        let line = Line::from(vec![
            Span::styled(if on { " [x] " } else { " [ ] " }, if on { t.info } else { t.dim }),
            Span::raw(label),
        ]);
        lines.push(if i == app.field_cursor { line.style(t.selection) } else { line });
    }
    lines.push(Line::styled("↑↓ field  tab toggle  ^n/^p move  ⏎ keep  esc clear", t.hint));
    let height = (lines.len() as u16 + 2).min(body.height); // with the borders
    let width = SEARCH_WIDTH.min(body.width);
    let area = Rect { x: body.x + (body.width - width) / 2, y: body.y + body.height - height, width, height };
    let block = Block::bordered()
        .border_type(t.border_type)
        .border_style(t.border_focus)
        .title(Line::styled(" search ", t.title_focus));
    f.render_widget(Clear, area);
    f.render_widget(Paragraph::new(lines).block(block), area);
}

fn draw_header(f: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let h = &app.head;
    let repo = app.git.root().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut left = vec![
        Span::styled(" gawp ", t.header_app),
        Span::styled(format!(" {repo} "), t.header.patch(t.title_focus)),
        Span::styled(
            if h.detached { format!("detached {}", h.branch) } else { h.branch.clone() },
            if h.detached { t.remote } else { t.head },
        ),
    ];
    if let Some(up) = &h.upstream {
        let mut sync = String::new();
        if h.ahead > 0 {
            sync.push_str(&format!(" ↑{}", h.ahead));
        }
        if h.behind > 0 {
            sync.push_str(&format!(" ↓{}", h.behind));
        }
        left.push(Span::styled(format!(" → {up}{sync}"), t.dim));
    }
    if let Some(state) = h.state {
        left.push(Span::styled(format!("  {state}"), t.error));
    }

    let mut right = Vec::new();
    if let Some(m) = &app.mark {
        right.push(Span::styled(format!("◆ {} ", short(m)), t.mark));
    }
    right.push(Span::styled(format!("filter:{} ", app.config.filters[app.filter].name), t.dim));
    // without borders, the focused level's title goes here
    let mut tail = Vec::new();
    if !app.layout.bordered() {
        tail = badges(app.top(), t);
        tail.push(Span::styled(position(app.top(), app.page), t.dim));
    }
    let used: usize = right.iter().chain(&tail).map(Span::width).sum();
    let room = (area.width as usize / 2).saturating_sub(used + 1);
    let crumbs: Vec<&str> = app.stack.iter().skip(1).map(|l| l.title.as_str()).collect();
    right.push(Span::styled(keep_tail(&crumbs.join(" › "), room), t.title));
    right.push(Span::raw(" "));
    right.extend(tail);

    let right = Line::from(right).right_aligned();
    let rw = (right.width() as u16).min(area.width / 2);
    let [l, r] = Layout::horizontal([Constraint::Min(0), Constraint::Length(rw)]).areas(area);
    f.render_widget(Paragraph::new(Line::from(left)).style(t.header), l);
    f.render_widget(Paragraph::new(right).style(t.header), r);
}

/// The natural size of a level that needs little room (the views column).
fn fit(l: &Level) -> Option<Fit> {
    let rows = u16::try_from(l.list.len() + 2).unwrap_or(u16::MAX);
    matches!(l.kind, Kind::Views).then_some(Fit { cols: VIEWS_WIDTH, rows })
}

fn draw_body(f: &mut Frame, area: Rect, app: &mut App) {
    let t = &app.theme;
    // not `app.painter()`: it would borrow the levels, which drawing changes
    let painter = Painter { theme: t, remotes: &app.remotes, abbrev: app.abbrev, now: app.painter().now };
    let n = app.stack.len();
    let want = Want {
        parent: (n >= 2).then(|| fit(&app.stack[n - 2])),
        focus: fit(app.top()),
        preview: app.shows_preview(),
        parent_pct: t.parent_width,
        list_pct: t.list_width,
    };
    let layout = app.layout;
    let panes = layout.panes(area, &want);
    let border = if layout.bordered() { 2 } else { 0 };
    app.page = panes.focus.height.saturating_sub(border).max(1) as usize;
    app.preview_page = panes.preview.map_or(app.page, |p| p.height.saturating_sub(border).max(1) as usize);
    let mark = app.mark.as_deref();

    if let Some(area) = panes.parent {
        render_level(f, area, &mut app.stack[n - 2], Role::Parent, &painter, mark, layout);
    }
    render_level(f, panes.focus, &mut app.stack[n - 1], Role::Focus, &painter, mark, layout);
    if let Some(area) = panes.preview {
        match &mut app.preview {
            Some(p) => render_level(f, area, p, Role::Preview, &painter, mark, layout),
            None => f.render_widget(block(t, Role::Preview, Line::default()), area),
        }
    }
}

fn block<'a>(t: &Theme, role: Role, title: Line<'a>) -> Block<'a> {
    let (border, title_style) =
        if role == Role::Focus { (t.border_focus, t.title_focus) } else { (t.border, t.title) };
    Block::bordered().border_type(t.border_type).border_style(border).title(title.style(title_style))
}

/// What a level's title says besides its name: filter, find, loading.
fn badges(level: &Level, t: &Theme) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    if !level.list.query().is_empty() {
        spans.push(Span::styled(format!("/{} ", level.list.query()), t.prompt));
    }
    if !level.find.is_empty() {
        let at = if level.hits.is_empty() {
            "0".into()
        } else {
            format!("{}/{}", level.hit + 1, level.hits.len())
        };
        spans.push(Span::styled(format!("/{} {at} ", level.find), t.prompt));
    }
    if level.list.filtering() {
        spans.push(Span::styled(format!("filtering… {:.0}% ", level.list.progress() * 100.0), t.dim));
    }
    if level.loading() {
        spans.push(Span::styled(format!("loading… {} ", compact(level.list.rows().len())), t.dim));
    }
    spans
}

/// Where in a level the view is: the lines shown of a text, the selection
/// of a list, else its length. `height` is the rows it is shown in.
fn position(level: &Level, height: usize) -> String {
    let len = level.list.len();
    if level.is_text() {
        let end = (level.list.offset + height).min(len);
        format!(" {}-{end}/{len} ", (level.list.offset + 1).min(len))
    } else if level.selected().is_some() {
        format!(" {}/{len} ", level.list.sel + 1)
    } else {
        format!(" {len} ")
    }
}

fn render_level(
    f: &mut Frame,
    area: Rect,
    level: &mut Level,
    role: Role,
    painter: &Painter,
    mark: Option<&str>,
    layout: Arrangement,
) {
    let border = if layout.bordered() { 2 } else { 0 };
    level.fit(area.width.saturating_sub(border) as usize);
    let t = painter.theme;
    let b = if layout.bordered() {
        let mut title = vec![Span::raw(format!(" {} ", level.title))];
        title.extend(badges(level, t));
        let height = area.height.saturating_sub(2) as usize;
        block(t, role, Line::from(title))
            .title_bottom(Line::styled(position(level, height), t.dim).right_aligned())
    } else {
        // compact: the title is in the header
        Block::new()
    };
    let inner = b.inner(area);
    let height = inner.height as usize;
    let len = level.list.len();

    if let Some(err) = &level.error {
        let p = Paragraph::new(Line::styled(err.clone(), t.error)).wrap(Wrap { trim: false }).block(b);
        f.render_widget(p, area);
        return;
    }

    let level_find = level.find.as_str();
    let author_width = level.author_width;
    // a filtered log has no meaningful graph; otherwise leave room for the subject
    let graph_room = level.list.query().is_empty().then_some((area.width as usize / 3).max(8));
    let list = &mut level.list;
    let selected =
        (role != Role::Preview && !level.kind.is_text() && list.selected().is_some()).then_some(list.sel);
    if height == 0 {
        // no room for a row (a tiny terminal): the scroll logic needs one
        f.render_widget(b, area);
        return;
    }
    // keep the selection on screen (unless scrolled away from it on
    // purpose, but a parent always shows it), then render only the
    // visible window
    let follow = selected.filter(|_| !list.detached || role == Role::Parent);
    let start = first_row(list.offset, follow, height, len);
    // a parent pane, narrower, only shows the selection: its scroll is
    // not kept for when it has the focus again
    if role != Role::Parent {
        list.offset = start;
    }
    let rows: Vec<_> = (start..(start + height).min(len)).filter_map(|pos| list.row(pos)).collect();
    let items = paint_rows(&rows, level_find, mark, author_width, graph_room, painter);
    let highlight = match role {
        Role::Focus => t.selection,
        _ => t.selection_dim,
    };
    // a view scrolled away from the selection may not show it: ratatui
    // would highlight the last row for one below the screen
    let highlighted = selected.and_then(|s| s.checked_sub(start)).filter(|&row| row < items.len());
    let mut state = ListState::default().with_selected(highlighted);
    f.render_stateful_widget(List::new(items).block(b).highlight_style(highlight), area, &mut state);
    for (row, y) in rows.iter().zip(inner.y..) {
        if let (Some(left), Some(right)) = (row.line(), row.right()) {
            draw_split(f, Rect { y, height: 1, ..inner }, left, right, level_find, t);
        }
    }
}

/// A row in two halves, as `area` cuts them, with the matches of `find`
/// highlighted in each.
fn draw_split(f: &mut Frame, area: Rect, left: &Line<'static>, right: &Line<'static>, find: &str, t: &Theme) {
    let half = area.width.saturating_sub(1) / 2;
    let [l, divider, r] =
        Layout::horizontal([Constraint::Length(half), Constraint::Length(1), Constraint::Fill(1)])
            .areas(area);
    f.render_widget(find::highlight(left, find, t.find_match), l);
    f.render_widget(Line::styled("│", t.dim), divider);
    f.render_widget(find::highlight(right, find, t.find_match), r);
}

/// The rows on screen, with the matches of `find` highlighted and, when any
/// of them is a revision, a column for the `mark`. See [`Painter::paint`]
/// for `author_width` and `graph_room`.
fn paint_rows(
    rows: &[&Row<Item>],
    find: &str,
    mark: Option<&str>,
    author_width: usize,
    graph_room: Option<usize>,
    painter: &Painter,
) -> Vec<ListItem<'static>> {
    let t = painter.theme;
    fn rev(r: &Row<Item>) -> Option<&str> {
        r.item.as_ref().and_then(Item::rev)
    }
    let gutter = mark.is_some() && rows.iter().any(|r| rev(r).is_some());
    rows.iter()
        .map(|r| {
            let mut line = match (r.line(), &r.item) {
                _ if r.right().is_some() => Line::default(), // see `draw_split`
                (Some(l), _) if find.is_empty() => l.clone(),
                (Some(l), _) => find::highlight(l, find, t.find_match),
                (None, Some(item)) => painter.paint(item, author_width, graph_room),
                (None, None) => Line::default(),
            };
            if gutter {
                let marker = if rev(r) == mark { Span::styled("◆", t.mark) } else { Span::raw(" ") };
                line.spans.insert(0, marker);
            }
            ListItem::new(line)
        })
        .collect()
}

/// The first of `len` rows to show in a pane of `height` rows (at least
/// one): `offset`, moved just enough to have the row `follow` on screen.
fn first_row(offset: usize, follow: Option<usize>, height: usize, len: usize) -> usize {
    let start = match follow {
        Some(row) if row < offset => row,
        Some(row) if row >= offset + height => row + 1 - height,
        _ => offset,
    };
    start.min(len.saturating_sub(1))
}

/// What is being typed, after `sign` and before the cursor.
fn prompt(sign: &'static str, app: &App) -> Line<'static> {
    let style = app.theme.prompt;
    Line::from(vec![Span::styled(sign, style), Span::raw(app.input.clone()), Span::styled("▏", style)])
}

fn draw_status(f: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let line = match app.mode {
        Mode::Search => Line::default(),
        Mode::Find => prompt("/", app),
        Mode::Command => prompt(":", app),
        Mode::Normal => match &app.message {
            Some(m) => Line::styled(m.text.clone(), if m.error { t.error } else { t.info }),
            None => Line::default(),
        },
    };
    f.render_widget(Paragraph::new(line), area);
    draw_pending(f, area, app);
}

/// The count and keys typed so far of a multi-key binding, right aligned.
fn draw_pending(f: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let mut pending: String = app.count.map(|c| c.to_string()).unwrap_or_default();
    pending.extend(app.pending.iter().map(|k| k.to_string()));
    if !pending.is_empty() {
        f.render_widget(Paragraph::new(Line::styled(pending, t.keys).right_aligned()), area);
    }
}

fn draw_keys(f: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let mut spans = Vec::new();
    for (action, label) in hints(app) {
        if let Some(key) = app.keymap.key(action) {
            spans.push(Span::styled(key, t.keys));
            spans.push(Span::styled(format!(" {label}  "), t.hint));
        }
    }
    let used: usize = spans.iter().map(|s| s.width()).sum();
    f.render_widget(Paragraph::new(Line::from(spans)), area);
    let version = format!("gawp {} ", crate::VERSION);
    if used + version.len() < area.width as usize {
        f.render_widget(Paragraph::new(Line::styled(version, t.dim).right_aligned()), area);
    }
}

/// Actions worth advertising for what is focused right now.
fn hints(app: &App) -> Vec<(Action, &'static str)> {
    match app.mode {
        Mode::Search | Mode::Command | Mode::Find => return vec![],
        Mode::Normal => {}
    }
    let mut h = Vec::new();
    if matches!(app.top().kind, Kind::Blame { .. }) {
        let n = if app.finding() { "next match (N back)" } else { "next commit" };
        h.extend([
            (Action::Open, "open"),
            (Action::Parent, "blame before"),
            (Action::NextHunk, n),
            (Action::Search, "find"),
        ]);
    } else if app.top().is_text() {
        let n = if app.finding() { "next match (N back)" } else { "hunk" };
        h.extend([
            (Action::Down, "scroll"),
            (Action::PreviewDown, "next file"),
            (Action::NextHunk, n),
            (Action::Search, "find"),
        ]);
        if matches!(app.top().kind, Kind::Diff(_)) {
            h.extend([
                (Action::Whitespace, "whitespace"),
                (Action::WordDiff, "words"),
                (Action::SplitDiff, "split"),
                (Action::MoreContext, "context"),
            ]);
        }
    } else {
        h.extend([(Action::Open, "open"), (Action::Search, "filter")]);
    }
    h.push((Action::Back, "back"));
    match app.target() {
        Some(Item::Commit(_)) if !app.top().is_text() => h.extend([
            (Action::Parent, "parent"),
            (Action::Child, "child"),
            (Action::Mark, "mark"),
            (Action::Diff, "diff"),
            (Action::Tree, "tree"),
        ]),
        Some(Item::Commit(_) | Item::Ref(_)) => h.extend([
            (Action::Mark, "mark"),
            (Action::Diff, "diff"),
            (Action::Tree, "tree"),
            (Action::Yank, "copy"),
        ]),
        Some(Item::File { .. } | Item::FileCommit(_) | Item::Entry { .. }) => {
            h.extend([
                (Action::ViewFile, "view"),
                (Action::Blame, "blame"),
                (Action::Follow, "follow"),
                (Action::Edit, "edit"),
            ]);
            if app.target().and_then(Item::file).is_some() {
                h.push((Action::Yank, "copy path"));
            }
            if app.target_level().context_commit().is_some() {
                h.push((Action::YankCommit, "copy hash"));
            }
        }
        Some(Item::Change { .. }) => {
            h.extend([(Action::Edit, "edit"), (Action::Blame, "blame"), (Action::Follow, "follow")])
        }
        Some(Item::Blame { .. }) => h.extend([(Action::Mark, "mark"), (Action::Yank, "copy")]),
        _ => {}
    }
    if matches!(app.top().kind, Kind::Graph { .. }) {
        h.push((Action::CycleFilter, "filter"));
    }
    h.extend([(Action::Command, "cmd"), (Action::Help, "help"), (Action::Quit, "quit")]);
    h
}

/// Replace control characters in every cell with visible stand-ins (`␛`
/// for ESC, `�` for C1 controls), so text from a repository can't send
/// escape sequences to the terminal (set the clipboard, retitle the
/// window, redraw the screen). Done on the finished frame: it covers every
/// widget, present and future.
pub fn defuse(buf: &mut Buffer) {
    for cell in &mut buf.content {
        if cell.symbol().chars().any(char::is_control) {
            let shown: String = cell.symbol().chars().map(visible).collect();
            cell.set_symbol(&shown);
        }
    }
}

fn visible(c: char) -> char {
    match c as u32 {
        n @ 0..=0x1f => char::from_u32(0x2400 + n).unwrap_or('�'), // control pictures: ␀ … ␟
        0x7f => '␡',
        _ if c.is_control() => '�',
        _ => c,
    }
}

/// `1234` → `1.2k`, `1_413_982` → `1.4M`.
fn compact(n: usize) -> String {
    match n {
        n if n < 1000 => n.to_string(),
        n if n < 1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        n => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// The last `max` characters of `s`, with an ellipsis when cut.
fn keep_tail(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let tail: String = s.chars().skip(n + 1 - max.max(1)).collect();
    format!("…{tail}")
}

fn short(rev: &str) -> &str {
    if rev.len() == 40 { &rev[..8] } else { rev }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_never_reach_the_terminal() {
        use ratatui::{Terminal, backend::TestBackend, widgets::List as RList};
        let evil = "subj \x1b]52;c;cHduZWQ=\x07 \x1b[2J \u{9b}31m \x7f end";
        let mut term = Terminal::new(TestBackend::new(40, 2)).unwrap();
        term.draw(|f| {
            let [a, b] = Layout::vertical([Constraint::Length(1); 2]).areas(f.area());
            f.render_widget(Paragraph::new(Line::from(evil)), a);
            f.render_widget(RList::new([ListItem::new(Line::from(evil))]), b);
            defuse(f.buffer_mut());
        })
        .unwrap();
        let buf = term.backend().buffer();
        assert!(buf.content.iter().all(|c| !c.symbol().chars().any(char::is_control)));
        let text: String = buf.content.iter().map(|c| c.symbol()).collect();
        // ratatui (≥ 0.30) drops control graphemes from text; `defuse` covers cells set directly.
        assert!(text.contains("subj ]52;c;cHduZWQ= [2J 31m  end"), "{text}");
    }

    #[test]
    fn control_characters_in_cells_become_visible_stand_ins() {
        // set in the cells directly: widgets drop most of them on their own
        let symbols = ["\0", "\x1b", "\x1f", "\x7f", "\u{9b}", "\x1b]52", "a", "é", "日"];
        let mut buf = Buffer::empty(Rect::new(0, 0, symbols.len() as u16, 1));
        for (cell, symbol) in buf.content.iter_mut().zip(symbols) {
            cell.set_symbol(symbol);
        }
        defuse(&mut buf);
        let shown: Vec<&str> = buf.content.iter().map(|c| c.symbol()).collect();
        assert_eq!(shown, ["␀", "␛", "␟", "␡", "�", "␛]52", "a", "é", "日"]);
    }

    #[test]
    fn first_row_moves_just_enough_to_show_the_followed_row() {
        assert_eq!(first_row(10, None, 5, 100), 10, "nothing to follow");
        assert_eq!(first_row(10, Some(10), 5, 100), 10, "on the first row");
        assert_eq!(first_row(10, Some(14), 5, 100), 10, "on the last row");
        assert_eq!(first_row(10, Some(9), 5, 100), 9, "above: becomes the first row");
        assert_eq!(first_row(10, Some(15), 5, 100), 11, "below: becomes the last row");
        assert_eq!(first_row(10, Some(12), 1, 100), 12, "a single row");
        assert_eq!(first_row(10, None, 5, 3), 2, "the list got shorter");
        assert_eq!(first_row(10, None, 5, 0), 0, "an empty list");
    }

    #[test]
    fn counts_are_compact() {
        assert_eq!(compact(999), "999");
        assert_eq!(compact(1234), "1.2k");
        assert_eq!(compact(1_413_982), "1.4M");
    }

    #[test]
    fn keep_tail_cuts_from_the_left() {
        assert_eq!(keep_tail("a › b › c", 20), "a › b › c");
        assert_eq!(keep_tail("abcdef", 4), "…def");
        assert_eq!(keep_tail("abcdef", 0), "…");
    }
}
