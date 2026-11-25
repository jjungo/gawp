//! Pane arrangements. Whatever the layout, the screen shows up to three
//! levels: the one you came from (parent), the focused one, and a preview of
//! what `open` would show. A layout decides which of them get a pane and
//! where; [`Layout::panes`] is the pure geometry, `ui` draws into it.

use ratatui::layout::{Constraint, Layout as Split, Rect};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layout {
    /// Parent, focus and preview side by side (Miller columns).
    #[default]
    Columns,
    /// Focus on top, preview below at full width; no parent.
    Stacked,
    /// The focused level alone, borderless, with the least chrome: for
    /// small terminals.
    Compact,
    /// Parent above focus in a left column, a big preview on the right.
    Sidebar,
}

/// The natural size of a small level (the views column), borders included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fit {
    pub cols: u16,
    pub rows: u16,
}

/// What to arrange: the levels to show, and the column widths of
/// [`Layout::Columns`] in % (`[theme] layout`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Want {
    /// A parent level, and its natural size if it is a small one.
    pub parent: Option<Option<Fit>>,
    /// The natural size of the focused level, if it is a small one.
    pub focus: Option<Fit>,
    pub preview: bool,
    pub parent_pct: u16,
    pub list_pct: u16,
}

/// Where each level goes; `None` is not shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Panes {
    pub parent: Option<Rect>,
    pub focus: Rect,
    pub preview: Option<Rect>,
}

/// Share of the height the focused list gets above the preview in
/// [`Layout::Stacked`].
const STACKED_FOCUS_PCT: u16 = 40;
/// Width of the left column of [`Layout::Sidebar`], in %.
const SIDEBAR_PCT: u16 = 40;

impl Layout {
    pub const ALL: [Layout; 4] = [Layout::Columns, Layout::Stacked, Layout::Compact, Layout::Sidebar];

    pub fn name(self) -> &'static str {
        match self {
            Layout::Columns => "columns",
            Layout::Stacked => "stacked",
            Layout::Compact => "compact",
            Layout::Sidebar => "sidebar",
        }
    }

    pub fn parse(name: &str) -> Result<Layout, String> {
        Layout::ALL.into_iter().find(|l| l.name() == name).ok_or_else(|| {
            let names: Vec<&str> = Layout::ALL.iter().map(|l| l.name()).collect();
            format!("unknown layout `{name}` ({})", names.join(", "))
        })
    }

    /// The next layout, in [`Layout::ALL`] order, wrapping around.
    pub fn next(self) -> Layout {
        let i = Layout::ALL.iter().position(|&l| l == self).unwrap_or(0);
        Layout::ALL[(i + 1) % Layout::ALL.len()]
    }

    /// Whether this layout has room for a preview at all.
    pub fn previews(self) -> bool {
        self != Layout::Compact
    }

    /// Whether the focused level shares the width with other panes, so that
    /// levels with wide lines (the graph, blame) start alone.
    pub fn side_by_side(self) -> bool {
        matches!(self, Layout::Columns | Layout::Sidebar)
    }

    /// Whether panes have borders (and titles on them).
    pub fn bordered(self) -> bool {
        self != Layout::Compact
    }

    /// Arrange the wanted levels in `area`.
    pub fn panes(self, area: Rect, want: &Want) -> Panes {
        let alone = Panes { parent: None, focus: area, preview: None };
        match self {
            Layout::Compact => alone,
            Layout::Columns => columns(area, want),
            Layout::Stacked if want.preview => {
                let top = match want.focus {
                    Some(fit) => Constraint::Length(fit.rows.min(area.height / 2)),
                    None => Constraint::Percentage(STACKED_FOCUS_PCT),
                };
                let [focus, preview] = Split::vertical([top, Constraint::Min(3)]).areas(area);
                Panes { parent: None, focus, preview: Some(preview) }
            }
            Layout::Stacked => alone,
            Layout::Sidebar => sidebar(area, want),
        }
    }
}

fn columns(area: Rect, want: &Want) -> Panes {
    let width = |fit: Option<Fit>, pct| match fit {
        Some(fit) => Constraint::Length(fit.cols),
        None => Constraint::Percentage(pct),
    };
    let mut cons = Vec::new();
    if let Some(fit) = want.parent {
        cons.push(width(fit, want.parent_pct));
    }
    if want.preview {
        cons.push(width(want.focus, want.list_pct));
    }
    cons.push(Constraint::Min(10));
    let cols = Split::horizontal(cons).split(area);
    let p = want.parent.is_some() as usize;
    Panes { parent: want.parent.map(|_| cols[0]), focus: cols[p], preview: want.preview.then(|| cols[p + 1]) }
}

/// The right pane always holds the content: the preview, or the focused
/// level when there is none (a diff, the graph before `l`), with the level
/// it came from on the left.
fn sidebar(area: Rect, want: &Want) -> Panes {
    let left = |fit: Option<Fit>| match fit {
        Some(fit) => Constraint::Length(fit.cols),
        None => Constraint::Percentage(SIDEBAR_PCT),
    };
    match (want.parent, want.preview) {
        (Some(parent_fit), true) => {
            let [l, preview] =
                Split::horizontal([Constraint::Percentage(SIDEBAR_PCT), Constraint::Min(10)]).areas(area);
            let top = match parent_fit {
                Some(fit) => Constraint::Length(fit.rows.min(l.height / 3)),
                None => Constraint::Ratio(1, 3),
            };
            let [parent, focus] = Split::vertical([top, Constraint::Min(3)]).areas(l);
            Panes { parent: Some(parent), focus, preview: Some(preview) }
        }
        (None, true) => {
            let [focus, preview] = Split::horizontal([left(want.focus), Constraint::Min(10)]).areas(area);
            Panes { parent: None, focus, preview: Some(preview) }
        }
        (Some(parent_fit), false) => {
            let [parent, focus] = Split::horizontal([left(parent_fit), Constraint::Min(10)]).areas(area);
            Panes { parent: Some(parent), focus, preview: None }
        }
        (None, false) => Panes { parent: None, focus: area, preview: None },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect { x: 0, y: 1, width: 200, height: 50 };
    const VIEWS: Fit = Fit { cols: 20, rows: 8 };

    fn want(parent: Option<Option<Fit>>, focus: Option<Fit>, preview: bool) -> Want {
        Want { parent, focus, preview, parent_pct: 25, list_pct: 45 }
    }

    fn rect(x: u16, y: u16, width: u16, height: u16) -> Rect {
        Rect { x, y, width, height }
    }

    #[test]
    fn names_round_trip_and_next_cycles_through_all() {
        for l in Layout::ALL {
            assert_eq!(Layout::parse(l.name()), Ok(l));
        }
        assert_eq!(
            Layout::parse("tiled").unwrap_err(),
            "unknown layout `tiled` (columns, stacked, compact, sidebar)"
        );
        let seen: Vec<Layout> =
            std::iter::successors(Some(Layout::default()), |l| Some(l.next())).take(5).collect();
        assert_eq!(seen[..4], Layout::ALL);
        assert_eq!(seen[4], Layout::Columns, "wraps around");
    }

    #[test]
    fn columns_put_parent_focus_and_preview_side_by_side() {
        let p = Layout::Columns.panes(AREA, &want(Some(None), None, true));
        assert_eq!(p.parent, Some(rect(0, 1, 50, 50)));
        assert_eq!(p.focus, rect(50, 1, 90, 50));
        assert_eq!(p.preview, Some(rect(140, 1, 60, 50)));

        // the views column keeps its width; without a preview the focus takes the rest
        let p = Layout::Columns.panes(AREA, &want(Some(Some(VIEWS)), None, false));
        assert_eq!(p.parent, Some(rect(0, 1, 20, 50)));
        assert_eq!((p.focus, p.preview), (rect(20, 1, 180, 50), None));
    }

    #[test]
    fn stacked_drops_the_parent_and_puts_the_preview_below() {
        let p = Layout::Stacked.panes(AREA, &want(Some(None), None, true));
        assert_eq!(p.parent, None);
        assert_eq!(p.focus, rect(0, 1, 200, 20));
        assert_eq!(p.preview, Some(rect(0, 21, 200, 30)));

        // the views column only takes the rows it needs
        let p = Layout::Stacked.panes(AREA, &want(None, Some(VIEWS), true));
        assert_eq!(p.focus, rect(0, 1, 200, 8));

        let p = Layout::Stacked.panes(AREA, &want(Some(None), None, false));
        assert_eq!((p.parent, p.focus, p.preview), (None, AREA, None));
    }

    #[test]
    fn compact_shows_only_the_focus() {
        let p = Layout::Compact.panes(AREA, &want(Some(None), None, true));
        assert_eq!((p.parent, p.focus, p.preview), (None, AREA, None));
    }

    #[test]
    fn sidebar_stacks_parent_over_focus_beside_a_big_preview() {
        let p = Layout::Sidebar.panes(AREA, &want(Some(None), None, true));
        assert_eq!(p.parent, Some(rect(0, 1, 80, 17)));
        assert_eq!(p.focus, rect(0, 18, 80, 33));
        assert_eq!(p.preview, Some(rect(80, 1, 120, 50)));

        // a small parent only takes the rows it needs
        let p = Layout::Sidebar.panes(AREA, &want(Some(Some(VIEWS)), None, true));
        assert_eq!(p.parent, Some(rect(0, 1, 80, 8)));
        assert_eq!(p.focus, rect(0, 9, 80, 42));
    }

    #[test]
    fn sidebar_keeps_the_content_on_the_right() {
        // a diff: the files it came from on the left
        let p = Layout::Sidebar.panes(AREA, &want(Some(None), None, false));
        assert_eq!(p.parent, Some(rect(0, 1, 80, 50)));
        assert_eq!((p.focus, p.preview), (rect(80, 1, 120, 50), None));

        // the views column alone
        let p = Layout::Sidebar.panes(AREA, &want(None, Some(VIEWS), true));
        assert_eq!(p.focus, rect(0, 1, 20, 50));
        assert_eq!(p.preview, Some(rect(20, 1, 180, 50)));
    }

    #[test]
    fn tiny_areas_never_panic() {
        for l in Layout::ALL {
            for (w, h) in [(0, 0), (1, 1), (10, 2), (40, 4)] {
                for preview in [false, true] {
                    l.panes(rect(0, 0, w, h), &want(Some(Some(VIEWS)), None, preview));
                    l.panes(rect(0, 0, w, h), &want(None, Some(VIEWS), preview));
                }
            }
        }
    }
}
