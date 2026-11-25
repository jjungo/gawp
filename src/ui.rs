//! Rendering. Layout, top to bottom: header, columns, status line, key hints.
//! Columns, left to right: where you came from, the focused level, and a
//! preview of what `open` would show (text levels and the graph view take
//! the whole width).

use crate::app::{App, Mode};
use crate::find;
use crate::keymap::Action;
use crate::list::Field;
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

pub fn draw(f: &mut Frame, app: &mut App) {
    let [header, body, status, keys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(f.area());
    app.page = body.height.saturating_sub(2).max(1) as usize;

    draw_header(f, header, app);
    draw_body(f, body, app);
    draw_status(f, status, app);
    draw_keys(f, keys, app);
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
    let height = (choices.len() as u16 + 5).min(body.height);
    let width = 58.min(body.width);
    let area = Rect { x: body.x + (body.width - width) / 2, y: body.y + body.height - height, width, height };
    let mut lines = vec![
        Line::from(vec![
            Span::styled("/ ", t.prompt),
            Span::raw(app.input.clone()),
            Span::styled("▏", t.prompt),
            Span::styled(if app.searching() { "  searching…" } else { "" }, t.dim),
        ]),
        Line::styled("  every word must appear · ~word: fuzzy", t.hint),
    ];
    for (i, field) in choices.iter().enumerate() {
        let on = app.search_fields.contains(*field);
        let label = match field {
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
    let used: usize = right.iter().map(Span::width).sum();
    let room = (area.width as usize / 2).saturating_sub(used + 1);
    let crumbs: Vec<&str> = app.stack.iter().skip(1).map(|l| l.title.as_str()).collect();
    right.push(Span::styled(keep_tail(&crumbs.join(" › "), room), t.title));
    right.push(Span::raw(" "));

    let right = Line::from(right).right_aligned();
    let rw = (right.width() as u16).min(area.width / 2);
    let [l, r] = Layout::horizontal([Constraint::Min(0), Constraint::Length(rw)]).areas(area);
    f.render_widget(Paragraph::new(Line::from(left)).style(t.header), l);
    f.render_widget(Paragraph::new(right).style(t.header), r);
}

fn draw_body(f: &mut Frame, area: Rect, app: &mut App) {
    let t = app.theme.clone();
    let remotes = app.remotes.clone();
    let painter = Painter { theme: &t, remotes: &remotes, abbrev: app.abbrev, now: app.painter().now };
    let n = app.stack.len();
    let preview = app.shows_preview();
    let has_parent = n >= 2;
    let width = |l: &Level, pct: u16| match l.kind {
        Kind::Views => Constraint::Length(VIEWS_WIDTH),
        _ => Constraint::Percentage(pct),
    };

    let mut cons = Vec::new();
    if has_parent {
        cons.push(width(&app.stack[n - 2], t.parent_width));
    }
    if preview {
        cons.push(width(app.top(), t.list_width));
    }
    cons.push(Constraint::Min(10));
    let cols = Layout::horizontal(cons).split(area);

    let mut i = 0;
    if has_parent {
        render_level(f, cols[0], &mut app.stack[n - 2], Role::Parent, &painter, app.mark.as_deref());
        i = 1;
    }
    render_level(f, cols[i], &mut app.stack[n - 1], Role::Focus, &painter, app.mark.as_deref());
    if preview {
        match &mut app.preview {
            Some(p) => render_level(f, cols[i + 1], p, Role::Preview, &painter, app.mark.as_deref()),
            None => f.render_widget(block(&t, Role::Preview, Line::default()), cols[i + 1]),
        }
    }
}

fn block<'a>(t: &Theme, role: Role, title: Line<'a>) -> Block<'a> {
    let (border, title_style) =
        if role == Role::Focus { (t.border_focus, t.title_focus) } else { (t.border, t.title) };
    Block::bordered().border_type(t.border_type).border_style(border).title(title.style(title_style))
}

fn render_level(
    f: &mut Frame,
    area: Rect,
    level: &mut Level,
    role: Role,
    painter: &Painter,
    mark: Option<&str>,
) {
    level.fit(area.width.saturating_sub(2) as usize);
    let t = painter.theme;
    let mut title = vec![Span::raw(format!(" {} ", level.title))];
    if !level.list.query().is_empty() {
        title.push(Span::styled(format!("/{} ", level.list.query()), t.prompt));
    }
    if !level.find.is_empty() {
        let at = if level.hits.is_empty() {
            "0".into()
        } else {
            format!("{}/{}", level.hit + 1, level.hits.len())
        };
        title.push(Span::styled(format!("/{} {at} ", level.find), t.prompt));
    }
    let height = area.height.saturating_sub(2) as usize;
    let len = level.list.len();
    if level.list.filtering() {
        title.push(Span::styled(format!("filtering… {:.0}% ", level.list.progress() * 100.0), t.dim));
    }
    if level.loading() {
        title.push(Span::styled(format!("loading… {} ", compact(level.list.rows().len())), t.dim));
    }
    let position = if level.is_text() {
        let end = (level.list.offset + height).min(len);
        format!(" {}-{end}/{len} ", (level.list.offset + 1).min(len))
    } else if level.selected().is_some() {
        format!(" {}/{len} ", level.list.sel + 1)
    } else {
        format!(" {len} ")
    };
    let b = block(t, role, Line::from(title)).title_bottom(Line::styled(position, t.dim).right_aligned());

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
    // purpose), then render only the visible window
    if let Some(sel) = selected.filter(|_| !list.detached) {
        if sel < list.offset {
            list.offset = sel;
        } else if sel >= list.offset + height {
            list.offset = sel + 1 - height;
        }
    }
    list.offset = list.offset.min(len.saturating_sub(1));
    let start = list.offset;
    let items: Vec<ListItem> = (start..(start + height).min(len))
        .filter_map(|pos| list.row(pos))
        .map(|r| {
            let marked = mark.is_some() && r.item.as_ref().and_then(Item::rev) == mark;
            let mut line = match (r.line(), &r.item) {
                (Some(l), _) if level_find.is_empty() => l.clone(),
                (Some(l), _) => find::highlight(l, level_find, t.find_match),
                (None, Some(item)) => painter.paint(item, author_width, graph_room),
                (None, None) => Line::default(),
            };
            if marked {
                line.spans.insert(0, Span::styled("◆", t.mark));
            }
            ListItem::new(line)
        })
        .collect();
    let highlight = match role {
        Role::Focus => t.selection,
        _ => t.selection_dim,
    };
    let mut state = ListState::default().with_selected(selected.map(|s| s - start));
    f.render_stateful_widget(List::new(items).block(b).highlight_style(highlight), area, &mut state);
}

fn draw_status(f: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let line = match app.mode {
        Mode::Search => Line::default(),
        Mode::Find => Line::from(vec![
            Span::styled("/", t.prompt),
            Span::raw(app.input.clone()),
            Span::styled("▏", t.prompt),
        ]),
        Mode::Command => Line::from(vec![
            Span::styled(":", t.prompt),
            Span::raw(app.input.clone()),
            Span::styled("▏", t.prompt),
        ]),
        Mode::Normal => match &app.message {
            Some(m) => Line::styled(m.text.clone(), if m.error { t.error } else { t.info }),
            None => Line::default(),
        },
    };
    f.render_widget(Paragraph::new(line), area);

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
            h.push((Action::Whitespace, "whitespace"));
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
        Some(Item::File { .. } | Item::FileCommit(_) | Item::Entry { .. }) => h.extend([
            (Action::ViewFile, "view"),
            (Action::Blame, "blame"),
            (Action::Follow, "follow"),
            (Action::Edit, "edit"),
        ]),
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
