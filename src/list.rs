//! A navigable, filterable list of rows. Rows without a selectable item are
//! decoration (section headers, graph connectors, diff lines): they are
//! shown but never selected, and hidden while a filter is active.
//!
//! Lists can be huge (the kernel log has 1.7M rows), so rows may be lazy:
//! no styled line is stored, it is painted from the item when on screen.

use crate::fuzzy;
use ratatui::text::Line;

/// What part of a row the fuzzy filter looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Message,
    /// Whole commit messages: not filtered live (rows hold only the
    /// subject), searched by git (`log -i --grep`) once typing pauses.
    Body,
    Hash,
    Author,
    Refs,
    Path,
    /// Diff content: not filtered live, searched by git (`log -G`) once
    /// typing pauses.
    Content,
}

impl Field {
    pub const ALL: [Field; 7] =
        [Field::Message, Field::Body, Field::Hash, Field::Author, Field::Refs, Field::Path, Field::Content];

    pub fn name(self) -> &'static str {
        match self {
            Field::Message => "message",
            Field::Body => "body",
            Field::Hash => "hash",
            Field::Author => "author",
            Field::Refs => "refs",
            Field::Path => "path",
            Field::Content => "content",
        }
    }

    fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// A set of fields, e.g. the ones enabled in the search popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldSet(u8);

impl Default for FieldSet {
    fn default() -> Self {
        FieldSet::of(&[Field::Message, Field::Hash, Field::Refs, Field::Path])
    }
}

impl FieldSet {
    pub const NONE: FieldSet = FieldSet(0);

    pub fn of(fields: &[Field]) -> Self {
        FieldSet(fields.iter().fold(0, |acc, f| acc | f.bit()))
    }

    pub fn contains(self, f: Field) -> bool {
        self.0 & f.bit() != 0
    }

    pub fn toggle(&mut self, f: Field) {
        self.0 ^= f.bit();
    }

    pub fn insert(&mut self, f: Field) {
        self.0 |= f.bit();
    }

    pub fn remove(&mut self, f: Field) {
        self.0 &= !f.bit();
    }

    pub fn intersect(self, other: FieldSet) -> FieldSet {
        FieldSet(self.0 & other.0)
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn iter(self) -> impl Iterator<Item = Field> {
        Field::ALL.into_iter().filter(move |f| self.contains(*f))
    }

    /// Parse space-separated field names.
    pub fn parse(s: &str) -> Result<Self, String> {
        s.split_whitespace().try_fold(FieldSet::NONE, |mut set, name| {
            let f = Field::ALL
                .into_iter()
                .find(|f| f.name() == name)
                .ok_or_else(|| format!("unknown field `{name}`"))?;
            set.insert(f);
            Ok(set)
        })
    }
}

/// What a list needs to know about its items.
pub trait ListItem {
    fn selectable(&self) -> bool {
        true
    }

    /// Fields this item can be searched by, beyond its row's own `fields`.
    fn search_fields(&self) -> FieldSet {
        FieldSet::NONE
    }

    /// Append the text of the enabled `fields` to `out`.
    fn search_text(&self, _fields: FieldSet, _out: &mut String) {}
}

#[derive(Debug, Clone)]
pub struct Row<T> {
    /// Styled line and search fields; `None` for lazy rows, painted from the
    /// item. Boxed so lazy rows (millions in a big log) stay small.
    eager: Option<Box<Eager>>,
    pub item: Option<T>,
}

#[derive(Debug, Clone)]
struct Eager {
    line: Line<'static>,
    /// The right side of a row in two halves (a split diff), `line` being
    /// the left one.
    right: Option<Line<'static>>,
    /// Searchable text by field; may hold more than is displayed (full hashes).
    fields: Vec<(Field, String)>,
    /// Shown only by a query that matches it, never in the unfiltered list.
    search_only: bool,
}

impl<T: ListItem> Row<T> {
    /// An item row, searchable by its displayed text as `message`.
    pub fn new(line: Line<'static>, item: T) -> Self {
        let text = line_text(&line);
        Row {
            eager: Some(Box::new(Eager {
                line,
                right: None,
                fields: vec![(Field::Message, text)],
                search_only: false,
            })),
            item: Some(item),
        }
    }

    /// A row painted from its item when displayed, searched through the item.
    pub fn lazy(item: T) -> Self {
        Row { eager: None, item: Some(item) }
    }

    pub fn deco(line: Line<'static>) -> Self {
        Row {
            eager: Some(Box::new(Eager { line, right: None, fields: vec![], search_only: false })),
            item: None,
        }
    }

    /// A decoration row in two halves, each drawn in half of the width.
    pub fn split(left: Line<'static>, right: Line<'static>) -> Self {
        let mut row = Row::deco(left);
        if let Some(e) = &mut row.eager {
            e.right = Some(right);
        }
        row
    }

    /// The styled line, `None` for lazy rows; the left half of a split row.
    pub fn line(&self) -> Option<&Line<'static>> {
        self.eager.as_ref().map(|e| &e.line)
    }

    /// The right half of a split row.
    pub fn right(&self) -> Option<&Line<'static>> {
        self.eager.as_ref().and_then(|e| e.right.as_ref())
    }

    /// The styled line, or both halves of a split row; none for lazy rows.
    pub fn lines(&self) -> impl Iterator<Item = &Line<'static>> {
        self.line().into_iter().chain(self.right())
    }

    fn fields(&self) -> &[(Field, String)] {
        self.eager.as_ref().map_or(&[], |e| &e.fields)
    }

    pub fn selectable(&self) -> bool {
        self.item.as_ref().is_some_and(ListItem::selectable)
    }

    /// Replace the searchable fields.
    pub fn with_fields(mut self, fields: Vec<(Field, String)>) -> Self {
        if let Some(e) = &mut self.eager {
            e.fields = fields;
        }
        self
    }

    /// Hide the row until a query matches it (a file deep in a tree).
    pub fn search_only(mut self) -> Self {
        if let Some(e) = &mut self.eager {
            e.search_only = true;
        }
        self
    }

    fn is_search_only(&self) -> bool {
        self.eager.as_ref().is_some_and(|e| e.search_only)
    }

    /// The displayed text of an eager row (empty for lazy ones), without
    /// the right half of a split one.
    pub fn text(&self) -> String {
        self.line().map(line_text).unwrap_or_default()
    }

    /// Write the text of the enabled fields into `out` (cleared first).
    fn haystack(&self, enabled: FieldSet, out: &mut String) {
        out.clear();
        for (_, s) in self.fields().iter().filter(|(f, _)| enabled.contains(*f)) {
            out.push_str(s);
            out.push(' ');
        }
        if let Some(item) = &self.item {
            item.search_text(enabled, out);
        }
    }
}

pub fn line_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

#[derive(Debug, Clone)]
pub struct List<T> {
    rows: Vec<Row<T>>,
    query: String,
    fields: FieldSet,
    /// Indices of visible rows.
    view: Vec<usize>,
    /// A filter still running over a big list (see `work`).
    job: Option<FilterJob>,
    /// Selected position in `view`; `select` moves it and shows it.
    pub sel: usize,
    /// First row on screen, in `view` positions.
    pub offset: usize,
    /// The viewport was scrolled away from the selection, to read the rows
    /// above the first item (a commit's message): the renderer leaves
    /// `offset` alone instead of bringing the selection back on screen.
    pub detached: bool,
}

/// Lists longer than this are filtered in slices between keystrokes, so
/// typing never waits on a million rows.
pub const SYNC_FILTER_ROWS: usize = 20_000;

/// Rows still to check against the query; matches are appended to the view.
#[derive(Debug, Clone)]
struct FilterJob {
    candidates: Vec<usize>,
    next: usize,
    /// The row selected before the query changed: selected again if it matches.
    keep: Option<usize>,
}

impl<T: ListItem> Default for List<T> {
    fn default() -> Self {
        List::new(Vec::new())
    }
}

impl<T: ListItem> List<T> {
    pub fn new(rows: Vec<Row<T>>) -> Self {
        let mut l = List {
            view: vec![],
            rows,
            query: String::new(),
            fields: FieldSet::default(),
            job: None,
            sel: 0,
            offset: 0,
            detached: false,
        };
        l.view = l.unfiltered(0);
        l.snap();
        l
    }

    /// Indices of rows from `start` shown without a query.
    fn unfiltered(&self, start: usize) -> Vec<usize> {
        self.unfiltered_in(start..self.rows.len())
    }

    fn unfiltered_in(&self, range: std::ops::Range<usize>) -> Vec<usize> {
        range.filter(|&i| !self.rows[i].is_search_only()).collect()
    }

    pub fn rows(&self) -> &[Row<T>] {
        &self.rows
    }

    pub fn len(&self) -> usize {
        self.view.len()
    }

    pub fn is_empty(&self) -> bool {
        self.view.is_empty()
    }

    pub fn visible(&self) -> impl Iterator<Item = &Row<T>> {
        self.view.iter().map(|&i| &self.rows[i])
    }

    pub fn row(&self, pos: usize) -> Option<&Row<T>> {
        self.view.get(pos).map(|&i| &self.rows[i])
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn selected(&self) -> Option<&T> {
        self.row(self.sel)?.item.as_ref()
    }

    fn selectable(&self, pos: usize) -> bool {
        self.rows[self.view[pos]].selectable()
    }

    /// Indices of rows from `start` that pass the current query.
    fn matching(&self, start: usize) -> Vec<usize> {
        self.matching_in(start..self.rows.len())
    }

    fn matching_in(&self, range: std::ops::Range<usize>) -> Vec<usize> {
        if self.query.trim().is_empty() {
            return self.unfiltered_in(range);
        }
        let mut buf = String::new();
        range
            .filter(|&i| {
                let row = &self.rows[i];
                row.selectable() && {
                    row.haystack(self.fields, &mut buf);
                    fuzzy::filter(&self.query, &buf)
                }
            })
            .collect()
    }

    /// Append rows (a log streaming in), keeping the selection and the filter.
    pub fn extend(&mut self, rows: Vec<Row<T>>) {
        let start = self.rows.len();
        let had_selection = self.selected().is_some();
        self.rows.extend(rows);
        if let Some(job) = &mut self.job {
            // a running filter checks them too
            job.candidates.extend(start..self.rows.len());
            return;
        }
        let new = self.matching(start);
        self.view.extend(new);
        if !had_selection {
            self.snap();
        }
    }

    /// Replace the rows in `at` (by index in `rows`), keeping the selected
    /// item and the row at the top of the screen. Only the new rows are
    /// checked against the query (and a running filter goes on), so a few
    /// rows above a huge log are cheap to replace.
    pub fn splice(&mut self, at: std::ops::Range<usize>, rows: Vec<Row<T>>) {
        let n = rows.len();
        let moved = |i: usize| match i {
            i if i >= at.end => i - at.len() + n,
            i if i >= at.start => i.min((at.start + n).saturating_sub(1)),
            i => i,
        };
        let sel = self.view.get(self.sel).copied().map(moved);
        let top = self.view.get(self.offset).copied().map(moved);
        self.rows.splice(at.clone(), rows);
        let shift = |i: &mut usize| {
            if *i >= at.end {
                *i = *i - at.len() + n;
            }
        };
        // the view is in row order: the rows in `at` are one run of it
        let fresh = self.matching_in(at.start..at.start + n);
        let from = self.view.partition_point(|&i| i < at.start);
        let to = self.view.partition_point(|&i| i < at.end);
        let after = from + fresh.len();
        self.view.splice(from..to, fresh);
        self.view[after..].iter_mut().for_each(shift);
        if let Some(job) = &mut self.job {
            // rows of `at` it hasn't reached yet are gone; the new ones are in the view
            let gone = job.candidates[job.next..].iter().filter(|&&i| at.contains(&i)).count();
            let done = job.candidates.len() - job.next;
            job.candidates.retain(|i| !at.contains(i));
            job.next = job.candidates.len() - (done - gone);
            job.candidates.iter_mut().for_each(shift);
            if job.keep.is_some_and(|k| at.contains(&k)) {
                job.keep = None;
            }
            if let Some(k) = &mut job.keep {
                shift(k);
            }
        }
        let pos = |i: Option<usize>| i.and_then(|i| self.view.iter().position(|&v| v >= i)).unwrap_or(0);
        self.sel = pos(sel);
        self.offset = pos(top);
        self.snap();
    }

    /// Filter rows with a fuzzy query; keeps the selected item if it still
    /// matches. Big lists are only queued here: call `work` until done.
    pub fn set_query(&mut self, query: &str) {
        let keep = self.view.get(self.sel).copied();
        self.offset = 0;
        self.sel = 0;
        self.detached = false;
        if query.trim().is_empty() {
            self.job = None;
            self.query = query.to_string();
            self.view = self.unfiltered(0);
            self.sel = keep.and_then(|k| self.view.iter().position(|&i| i == k)).unwrap_or(0);
            self.snap();
            return;
        }
        // Typing more only narrows: a longer query can't match a row the
        // shorter one rejected, so only the matches so far (and the rows a
        // running filter hasn't reached yet) need checking.
        let narrowing = !self.query.trim().is_empty() && query.starts_with(self.query.as_str());
        let candidates = match (narrowing, self.job.take()) {
            (true, Some(job)) => {
                let mut c = std::mem::take(&mut self.view);
                c.extend_from_slice(&job.candidates[job.next..]);
                c
            }
            (true, None) => std::mem::take(&mut self.view),
            (false, _) => (0..self.rows.len()).collect(),
        };
        self.query = query.to_string();
        self.view.clear();
        let small = candidates.len() <= SYNC_FILTER_ROWS;
        self.job = Some(FilterJob { candidates, next: 0, keep });
        if small {
            self.work(None);
        }
    }

    /// Run the pending filter for at most `budget` (all of it with `None`).
    /// Returns true when the view changed.
    pub fn work(&mut self, budget: Option<std::time::Duration>) -> bool {
        let Some(mut job) = self.job.take() else { return false };
        let start = std::time::Instant::now();
        let mut buf = String::new();
        while job.next < job.candidates.len() {
            let i = job.candidates[job.next];
            job.next += 1;
            let row = &self.rows[i];
            if row.selectable() {
                row.haystack(self.fields, &mut buf);
                if fuzzy::filter(&self.query, &buf) {
                    self.view.push(i);
                    if job.keep == Some(i) {
                        self.sel = self.view.len() - 1;
                        job.keep = None;
                    }
                }
            }
            if job.next % 1024 == 0 && budget.is_some_and(|b| start.elapsed() >= b) {
                self.job = Some(job);
                return true;
            }
        }
        self.snap();
        true
    }

    /// True while a filter is still running.
    pub fn filtering(&self) -> bool {
        self.job.is_some()
    }

    /// Share of the rows checked by the running filter, 0 to 1.
    pub fn progress(&self) -> f32 {
        self.job.as_ref().map_or(1.0, |j| j.next as f32 / j.candidates.len().max(1) as f32)
    }

    pub fn fields(&self) -> FieldSet {
        self.fields
    }

    /// Search only `fields` from now on, and re-apply the query.
    pub fn set_fields(&mut self, fields: FieldSet) {
        if fields != self.fields {
            self.fields = fields;
            let q = std::mem::take(&mut self.query);
            self.set_query(&q);
        }
    }

    /// Fields present on at least one item row.
    pub fn available_fields(&self) -> FieldSet {
        let mut set = FieldSet::NONE;
        // the first rows are representative; huge logs need no full scan
        for row in self.rows.iter().filter(|r| r.selectable()).take(1000) {
            for (f, _) in row.fields() {
                set.insert(*f);
            }
            set = FieldSet(set.0 | row.item.as_ref().map_or(0, |i| i.search_fields().0));
        }
        set
    }

    /// Move the selection onto a selectable row: forwards first, then backwards.
    fn snap(&mut self) {
        if self.view.is_empty() {
            self.sel = 0;
            return;
        }
        self.sel = self.sel.min(self.view.len() - 1);
        if self.selectable(self.sel) {
            return;
        }
        let forward = (self.sel..self.view.len()).find(|&p| self.selectable(p));
        if let Some(p) = forward.or_else(|| (0..self.sel).rev().find(|&p| self.selectable(p))) {
            self.sel = p;
        }
    }

    /// The user picked another row: don't jump to the old one when it
    /// matches, and show it.
    fn forget_keep(&mut self) {
        self.detached = false;
        if let Some(job) = &mut self.job {
            job.keep = None;
        }
    }

    /// Select the row at `pos` in the view (a jump) and show it, also when
    /// the viewport was scrolled away from the selection.
    pub fn select(&mut self, pos: usize) {
        self.forget_keep();
        self.sel = pos;
    }

    /// Move by `d` selectable rows, stopping at the ends.
    pub fn move_by(&mut self, d: isize) {
        self.forget_keep();
        let mut left = d.unsigned_abs();
        let mut pos = self.sel;
        let mut last = self.sel;
        while left > 0 {
            let next =
                if d > 0 { pos.checked_add(1).filter(|&p| p < self.view.len()) } else { pos.checked_sub(1) };
            let Some(next) = next else { break };
            pos = next;
            if self.selectable(pos) {
                last = pos;
                left -= 1;
            }
        }
        self.sel = last;
    }

    /// `move_by` for the keys, which can also read the rows above the
    /// first item: up from it scrolls on through them, and down scrolls
    /// back until the selection is on screen before moving it. `page`:
    /// rows on screen. Without any item (a commit with no files), it
    /// scrolls the rows like a text.
    pub fn step(&mut self, d: isize, page: usize) {
        if self.selected().is_none() {
            self.forget_keep();
            return self.scroll(d, page);
        }
        let page = page.max(1);
        if d < 0 && self.on_first_item() {
            // only scrolls: at the top it stays put, never snapping back to the item
            self.offset = self.offset.saturating_sub(d.unsigned_abs());
            self.detached = true;
        } else if d > 0 && self.detached && self.sel >= self.offset + page {
            self.offset = (self.offset + d.unsigned_abs()).min(self.sel + 1 - page);
            self.detached = self.sel >= self.offset + page;
        } else {
            self.move_by(d);
        }
    }

    /// No item is above the selection: only decoration (a commit's
    /// header and message) is.
    fn on_first_item(&self) -> bool {
        !(0..self.sel.min(self.view.len())).any(|p| self.selectable(p))
    }

    /// A preview, which shows the rows from the top, gets the focus: when
    /// the selection is the first item, below a long commit message, the
    /// view stays where it was instead of jumping down to it (`j`
    /// scrolls down to it, as after reading the message with `k`).
    pub fn hold_top(&mut self) {
        if self.selected().is_some() && self.on_first_item() && self.sel >= self.offset {
            self.detached = true;
        }
    }

    /// The first item, scrolled to the very top (rows above it included).
    pub fn first(&mut self) {
        self.forget_keep();
        self.sel = 0;
        self.offset = 0;
        self.snap();
        self.detached = true;
    }

    /// The last item; without any, the end of the rows (see `step`).
    pub fn last(&mut self, page: usize) {
        self.forget_keep();
        if self.selected().is_none() {
            return self.scroll_to_end(page);
        }
        if let Some(p) = (0..self.view.len()).rev().find(|&p| self.selectable(p)) {
            self.sel = p;
        }
    }

    /// Select the first item matching `pred`; false if there is none.
    pub fn select_where(&mut self, pred: impl Fn(&T) -> bool) -> bool {
        self.select_where_from(0, pred)
    }

    /// `select_where`, looking only at visible rows from position `from` on
    /// (rows that arrived since the last look).
    pub fn select_where_from(&mut self, from: usize, pred: impl Fn(&T) -> bool) -> bool {
        self.detached = false;
        match (from..self.view.len())
            .find(|&p| self.rows[self.view[p]].item.as_ref().is_some_and(|i| i.selectable() && pred(i)))
        {
            Some(p) => {
                self.sel = p;
                true
            }
            None => false,
        }
    }

    /// Scroll the viewport (for read-only text): the last line can reach the bottom of the page.
    pub fn scroll(&mut self, d: isize, page: usize) {
        let max = self.view.len().saturating_sub(page.max(1));
        self.offset = self.offset.saturating_add_signed(d).min(max);
    }

    pub fn scroll_to_end(&mut self, page: usize) {
        self.offset = self.view.len().saturating_sub(page.max(1));
    }

    /// Next/previous visible row after/before `from` matching `pred`.
    /// As `find`, with the index of each row in `rows` instead of the row.
    pub fn find_row(&self, from: usize, forward: bool, pred: impl Fn(usize) -> bool) -> Option<usize> {
        let hit = |&p: &usize| pred(self.view[p]);
        if forward {
            (from + 1..self.view.len()).find(hit)
        } else {
            (0..from.min(self.view.len())).rev().find(hit)
        }
    }

    pub fn find(&self, from: usize, forward: bool, pred: impl Fn(&Row<T>) -> bool) -> Option<usize> {
        let hit = |&p: &usize| pred(&self.rows[self.view[p]]);
        if forward {
            (from + 1..self.view.len()).find(hit)
        } else {
            (0..from.min(self.view.len())).rev().find(hit)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl ListItem for usize {}

    /// `#` rows are decoration, others are items numbered by position.
    fn list(spec: &[&str]) -> List<usize> {
        List::new(
            spec.iter()
                .enumerate()
                .map(|(i, s)| match s.strip_prefix('#') {
                    Some(h) => Row::deco(Line::from(h.to_string())),
                    None => Row::new(Line::from(s.to_string()), i),
                })
                .collect(),
        )
    }

    #[test]
    fn search_only_rows_show_only_when_a_query_matches_them() {
        let mut l = list(&["top"]);
        let deep = |s: &str, i| Row::new(Line::from(s.to_string()), i).search_only();
        l.extend(vec![deep("deep/top", 1), deep("deep/other", 2)]);
        assert_eq!(l.len(), 1);
        l.set_query("top");
        assert_eq!(l.len(), 2);
        l.set_query("");
        assert_eq!(l.len(), 1);
    }

    #[test]
    fn selection_starts_on_first_item() {
        let l = list(&["#Header", "a", "b"]);
        assert_eq!(l.selected(), Some(&1));
        assert!(list(&["#only decoration"]).selected().is_none());
        assert!(List::<usize>::default().selected().is_none());
    }

    #[test]
    fn moving_skips_decoration_and_stops_at_ends() {
        let mut l = list(&["#H1", "a", "#H2", "#", "b", "c"]);
        l.move_by(1);
        assert_eq!(l.selected(), Some(&4));
        l.move_by(10);
        assert_eq!(l.selected(), Some(&5));
        l.move_by(-2);
        assert_eq!(l.selected(), Some(&1));
        l.move_by(-5);
        assert_eq!(l.selected(), Some(&1));
    }

    #[test]
    fn stepping_up_from_the_first_item_scrolls_the_rows_above_it() {
        // a commit: header and message (decoration) above its files
        let mut l = list(&["#commit", "#", "#subject", "#body", "#", "a", "b"]);
        l.offset = 3; // the renderer keeps `a` on a 3-row screen
        l.step(-1, 3);
        assert_eq!((l.selected(), l.offset, l.detached), (Some(&5), 2, true));
        l.step(-5, 3);
        assert_eq!(l.offset, 0);
        l.step(-1, 3);
        assert_eq!((l.offset, l.detached), (0, true), "the top is the end of the way up");
        l.step(1, 3);
        assert_eq!((l.selected(), l.offset, l.detached), (Some(&5), 1, true));
        l.step(10, 3);
        assert_eq!((l.selected(), l.offset, l.detached), (Some(&5), 3, false), "stops once `a` shows");
        l.step(1, 3);
        assert_eq!(l.selected(), Some(&6));
        l.step(-1, 3);
        assert_eq!((l.selected(), l.detached), (Some(&5), false), "items above: a plain move");
    }

    #[test]
    fn a_preview_opened_below_a_long_message_stays_at_the_top() {
        let mut l = list(&["#commit", "#", "#subject", "#body", "#", "a", "b"]);
        l.hold_top();
        assert!(l.detached, "the renderer leaves the message on screen");
        l.step(1, 3);
        assert_eq!((l.selected(), l.offset), (Some(&5), 1), "down scrolls on to `a`");
        l.move_by(1);
        l.hold_top();
        assert!(!l.detached, "an item above: the selection shows as usual");
        let mut l = list(&["#commit", "#", "a", "b", "c", "d"]);
        l.offset = 4;
        l.hold_top();
        assert!(!l.detached, "scrolled past the item: it comes back on screen");
    }

    #[test]
    fn selecting_a_row_shows_it_after_a_jump_to_the_top() {
        let mut l = list(&["#h", "a", "b", "c"]);
        l.first();
        assert!(l.detached, "the top stays on screen");
        l.select(3);
        assert_eq!((l.selected(), l.detached), (Some(&3), false));
    }

    #[test]
    fn stepping_without_items_scrolls_the_rows() {
        // a commit with no files: header and message only
        let mut l = list(&["#commit", "#", "#subject", "#body", "#more"]);
        l.step(1, 3);
        assert_eq!(l.offset, 1);
        l.step(10, 3);
        assert_eq!(l.offset, 2, "the last row reaches the bottom, no further");
        l.step(-1, 3);
        assert_eq!(l.offset, 1);
        l.first();
        assert_eq!(l.offset, 0);
        l.last(3);
        assert_eq!(l.offset, 2);
    }

    #[test]
    fn splicing_keeps_the_selection_and_the_top_row() {
        let mut l = list(&["#h", "#m1", "#m2", "#", "a", "b"]);
        l.move_by(1);
        l.offset = 2;
        l.splice(
            1..3,
            vec![Row::deco(Line::from("x")), Row::deco(Line::from("y")), Row::deco(Line::from("z"))],
        );
        assert_eq!(l.len(), 7);
        assert_eq!(l.selected(), Some(&5));
        assert_eq!(l.offset, 2, "the top row, wrapped differently, stays on top");
        l.offset = 5;
        l.splice(1..4, vec![Row::deco(Line::from("m"))]);
        assert_eq!((l.selected(), l.offset), (Some(&5), 3));
    }

    /// The rows a list shows, by text.
    fn shown(l: &List<usize>) -> Vec<String> {
        l.visible().map(|r| r.text()).collect()
    }

    #[test]
    fn splicing_keeps_the_filter() {
        let mut l = list(&["#h", "#m", "fix a", "add b", "fix c"]);
        l.set_query("fix");
        l.splice(1..2, vec![Row::deco(Line::from("x")), Row::deco(Line::from("y"))]);
        assert_eq!(shown(&l), ["fix a", "fix c"]);
        assert_eq!(l.selected(), Some(&2));
        l.set_query("");
        assert_eq!(shown(&l), ["h", "x", "y", "fix a", "add b", "fix c"]);
    }

    #[test]
    fn splicing_lets_a_running_filter_go_on() {
        let n = SYNC_FILTER_ROWS * 2;
        let rows = |head: &[&'static str]| {
            let mut rows: Vec<Row<usize>> = head.iter().map(|&h| Row::deco(Line::from(h))).collect();
            rows.extend((0..n).map(|i| Row::new(Line::from(format!("row {i}")), i)));
            rows
        };
        let mut l = List::new(rows(&["m"]));
        l.set_query("row 1");
        l.work(Some(std::time::Duration::ZERO));
        assert!(l.filtering());
        l.splice(0..1, vec![Row::deco(Line::from("x")), Row::deco(Line::from("y"))]);
        assert!(l.filtering(), "the filter is not restarted");
        while l.filtering() {
            l.work(None);
        }
        // the same as filtering the new rows from scratch
        let mut fresh = List::new(rows(&["x", "y"]));
        fresh.set_query("row 1");
        while fresh.filtering() {
            fresh.work(None);
        }
        let items = |l: &List<usize>| l.visible().filter_map(|r| r.item).collect::<Vec<_>>();
        assert_eq!(items(&l), items(&fresh));
    }

    #[test]
    fn first_and_last() {
        let mut l = list(&["#H", "a", "b", "#tail"]);
        l.last(3);
        assert_eq!(l.selected(), Some(&2));
        l.first();
        assert_eq!(l.selected(), Some(&1));
    }

    #[test]
    fn filter_hides_decoration_and_keeps_selection_when_possible() {
        let mut l = list(&["#Commits", "fix parser", "add tests", "fix lexer"]);
        l.move_by(2);
        assert_eq!(l.selected(), Some(&3));
        l.set_query("fix");
        assert_eq!(l.len(), 2);
        assert_eq!(l.selected(), Some(&3));
        l.set_query("tests");
        assert_eq!(l.selected(), Some(&2));
        l.set_query("nothing");
        assert!(l.is_empty() && l.selected().is_none());
        l.set_query("");
        assert_eq!(l.len(), 4);
    }

    #[test]
    fn hidden_search_text_is_matched() {
        let rows =
            vec![Row::new(Line::from("abc123 subject"), 0).with_fields(vec![
                (Field::Hash, "abc123ffffeeee".into()),
                (Field::Message, "subject".into()),
            ])];
        let mut l = List::new(rows);
        l.set_query("ffffeeee");
        assert_eq!(l.selected(), Some(&0));
    }

    #[test]
    fn only_enabled_fields_are_searched() {
        let row = |i, author: &str, msg: &str| {
            Row::new(Line::from(msg.to_string()), i)
                .with_fields(vec![(Field::Author, author.into()), (Field::Message, msg.into())])
        };
        let mut l = List::new(vec![row(0, "Ada", "fix parser"), row(1, "Bob", "Ada's idea")]);
        assert_eq!(l.available_fields(), FieldSet::of(&[Field::Author, Field::Message]));
        l.set_query("ada");
        assert_eq!(l.len(), 1, "author is off by default");
        l.set_fields(FieldSet::of(&[Field::Author]));
        assert_eq!(l.selected(), Some(&0));
        assert_eq!(l.len(), 1);
        l.set_fields(FieldSet::of(&[Field::Author, Field::Message]));
        assert_eq!(l.len(), 2);
    }

    #[test]
    fn field_sets_parse_and_toggle() {
        let mut set = FieldSet::parse("message  hash").unwrap();
        assert!(set.contains(Field::Hash) && !set.contains(Field::Author));
        set.toggle(Field::Hash);
        set.toggle(Field::Author);
        assert_eq!(set.iter().collect::<Vec<_>>(), vec![Field::Message, Field::Author]);
        assert!(FieldSet::parse("message nope").is_err());
        assert!(FieldSet::parse("").unwrap().is_empty());
    }

    #[test]
    fn select_where_finds_items() {
        let mut l = list(&["a", "b", "c"]);
        assert!(l.select_where(|&i| i == 2));
        assert_eq!(l.selected(), Some(&2));
        assert!(!l.select_where(|&i| i == 9));
        assert!(!l.select_where_from(1, |&i| i == 0), "rows before `from` are not looked at");
        assert!(l.select_where_from(1, |&i| i == 1));
        assert!(!l.select_where_from(7, |_| true));
    }

    #[test]
    fn scrolling_is_clamped_to_the_last_page() {
        let mut l = list(&["#1", "#2", "#3", "#4", "#5"]);
        l.scroll(10, 2);
        assert_eq!(l.offset, 3);
        l.scroll(-1, 2);
        assert_eq!(l.offset, 2);
        l.scroll(-10, 2);
        assert_eq!(l.offset, 0);
        l.scroll_to_end(10);
        assert_eq!(l.offset, 0);
    }

    #[test]
    fn narrowing_gives_the_same_result_as_a_full_filter() {
        let texts = ["fix parser", "fix lexer", "feat: parse args", "refactor", "fixup! parser"];
        let mut typed = list(&texts);
        for prefix in ["f", "fi", "fix", "fix ", "fix p", "fix pa", "fix par"] {
            typed.set_query(prefix);
            let mut fresh = list(&texts);
            fresh.set_query(prefix);
            assert_eq!(typed.view, fresh.view, "query {prefix:?}");
        }
        typed.set_query("fix"); // backspace widens again
        assert_eq!(typed.len(), 3);
    }

    fn big(n: usize) -> List<usize> {
        List::new((0..n).map(|i| Row::new(Line::from(format!("commit {i} fix{}", i % 7)), i)).collect())
    }

    fn finish(l: &mut List<usize>) {
        while l.filtering() {
            l.work(Some(std::time::Duration::ZERO));
        }
    }

    #[test]
    fn big_lists_filter_in_slices_with_the_same_result() {
        let n = SYNC_FILTER_ROWS * 2;
        let mut l = big(n);
        l.set_query("fix3");
        assert!(l.filtering(), "big lists are filtered in the background");
        assert!(l.work(Some(std::time::Duration::ZERO)));
        assert!(l.filtering() && l.progress() < 1.0, "one slice doesn't finish it");
        finish(&mut l);
        let want: Vec<usize> = (0..n).filter(|i| i % 7 == 3).collect();
        assert_eq!(l.view, want);

        // typing more while a filter runs narrows what was found and finishes the rest
        l.set_query("fix");
        l.work(Some(std::time::Duration::ZERO));
        l.set_query("fix5");
        finish(&mut l);
        assert_eq!(l.view, (0..n).filter(|i| i % 7 == 5).collect::<Vec<_>>());
        l.set_query("");
        assert_eq!(l.len(), n);
        assert!(!l.filtering());
    }

    #[test]
    fn rows_streaming_in_during_a_filter_are_checked() {
        let n = SYNC_FILTER_ROWS + 10;
        let mut l = big(n);
        l.set_query("fix0");
        l.extend(vec![Row::new(Line::from("late fix0"), n)]);
        finish(&mut l);
        assert_eq!(l.view.last(), Some(&n));
    }

    #[test]
    fn extending_keeps_selection_and_filter() {
        let mut l = list(&["#loading"]);
        assert!(l.selected().is_none());
        l.extend(vec![Row::new(Line::from("fix a"), 10), Row::new(Line::from("add b"), 11)]);
        assert_eq!(l.selected(), Some(&10), "first item gets selected when it arrives");
        l.set_query("fix");
        l.extend(vec![Row::new(Line::from("fix c"), 12), Row::new(Line::from("other"), 13)]);
        assert_eq!(l.len(), 2, "new rows are filtered too");
        assert_eq!(l.selected(), Some(&10));
    }

    #[test]
    fn lazy_rows_search_through_their_item() {
        #[derive(Debug, PartialEq)]
        struct Msg(&'static str);
        impl ListItem for Msg {
            fn search_fields(&self) -> FieldSet {
                FieldSet::of(&[Field::Message])
            }
            fn search_text(&self, fields: FieldSet, out: &mut String) {
                if fields.contains(Field::Message) {
                    out.push_str(self.0);
                }
            }
        }
        let mut l = List::new(vec![Row::lazy(Msg("fix parser")), Row::lazy(Msg("add tests"))]);
        assert_eq!(l.available_fields(), FieldSet::of(&[Field::Message]));
        l.set_query("tests");
        assert_eq!(l.selected(), Some(&Msg("add tests")));
        assert_eq!(l.row(0).unwrap().text(), "", "lazy rows have no stored text");
    }

    #[test]
    fn find_rows_in_both_directions() {
        let l = list(&["#@@ 1", "#x", "#@@ 2", "#y"]);
        let hunk = |r: &Row<usize>| r.text().starts_with("@@");
        assert_eq!(l.find(0, true, hunk), Some(2));
        assert_eq!(l.find(2, true, hunk), None);
        assert_eq!(l.find(3, false, hunk), Some(2));
        assert_eq!(l.find(2, false, hunk), Some(0));
    }
}
