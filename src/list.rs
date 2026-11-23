//! A navigable, filterable list of rows. Rows without an item are
//! decoration (section headers, graph connectors, diff lines): they are
//! shown but never selected, and hidden while a filter is active.

use crate::fuzzy;
use ratatui::text::Line;

/// What part of a row the fuzzy filter looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Message,
    Hash,
    Author,
    Refs,
    Path,
    /// Diff content: not filtered live, searched by git (`log -G`) on enter.
    Content,
}

impl Field {
    pub const ALL: [Field; 6] =
        [Field::Message, Field::Hash, Field::Author, Field::Refs, Field::Path, Field::Content];

    pub fn name(self) -> &'static str {
        match self {
            Field::Message => "message",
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

#[derive(Debug, Clone)]
pub struct Row<T> {
    pub line: Line<'static>,
    /// Searchable text by field; may hold more than is displayed (full hashes).
    pub fields: Vec<(Field, String)>,
    pub item: Option<T>,
}

impl<T> Row<T> {
    /// An item row, searchable by its displayed text as `message`.
    pub fn new(line: Line<'static>, item: T) -> Self {
        let text = line_text(&line);
        Row { line, fields: vec![(Field::Message, text)], item: Some(item) }
    }

    pub fn deco(line: Line<'static>) -> Self {
        Row { line, fields: vec![], item: None }
    }

    /// Replace the searchable fields.
    pub fn with_fields(mut self, fields: Vec<(Field, String)>) -> Self {
        self.fields = fields;
        self
    }

    /// The displayed text.
    pub fn text(&self) -> String {
        line_text(&self.line)
    }

    fn haystack(&self, enabled: FieldSet) -> String {
        let parts: Vec<&str> =
            self.fields.iter().filter(|(f, _)| enabled.contains(*f)).map(|(_, s)| s.as_str()).collect();
        parts.join(" ")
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
    /// Per row, the text of the enabled fields; rebuilt when they change.
    haystack: Vec<String>,
    /// Indices of visible rows.
    view: Vec<usize>,
    /// Selected position in `view`.
    pub sel: usize,
    /// First row on screen, in `view` positions.
    pub offset: usize,
}

impl<T> Default for List<T> {
    fn default() -> Self {
        List::new(Vec::new())
    }
}

impl<T> List<T> {
    pub fn new(rows: Vec<Row<T>>) -> Self {
        let fields = FieldSet::default();
        let haystack = rows.iter().map(|r| r.haystack(fields)).collect();
        let mut l = List {
            view: (0..rows.len()).collect(),
            rows,
            query: String::new(),
            fields,
            haystack,
            sel: 0,
            offset: 0,
        };
        l.snap();
        l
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
        self.rows[self.view[pos]].item.is_some()
    }

    /// Filter rows with a fuzzy query; keeps the selected item if it still matches.
    pub fn set_query(&mut self, query: &str) {
        let keep = self.view.get(self.sel).copied();
        self.query = query.to_string();
        self.view = if query.trim().is_empty() {
            (0..self.rows.len()).collect()
        } else {
            (0..self.rows.len())
                .filter(|&i| self.rows[i].item.is_some() && fuzzy::score(query, &self.haystack[i]).is_some())
                .collect()
        };
        self.sel = keep.and_then(|k| self.view.iter().position(|&i| i == k)).unwrap_or(0);
        self.offset = 0;
        self.snap();
    }

    pub fn fields(&self) -> FieldSet {
        self.fields
    }

    /// Search only `fields` from now on, and re-apply the query.
    pub fn set_fields(&mut self, fields: FieldSet) {
        if fields != self.fields {
            self.fields = fields;
            self.haystack = self.rows.iter().map(|r| r.haystack(fields)).collect();
            let q = std::mem::take(&mut self.query);
            self.set_query(&q);
        }
    }

    /// Fields present on at least one item row.
    pub fn available_fields(&self) -> FieldSet {
        let mut set = FieldSet::NONE;
        for (f, _) in self.rows.iter().filter(|r| r.item.is_some()).flat_map(|r| &r.fields) {
            set.insert(*f);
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

    /// Move by `d` selectable rows, stopping at the ends.
    pub fn move_by(&mut self, d: isize) {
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

    pub fn first(&mut self) {
        self.sel = 0;
        self.offset = 0;
        self.snap();
    }

    pub fn last(&mut self) {
        if let Some(p) = (0..self.view.len()).rev().find(|&p| self.selectable(p)) {
            self.sel = p;
        }
    }

    /// Select the first item matching `pred`; false if there is none.
    pub fn select_where(&mut self, pred: impl Fn(&T) -> bool) -> bool {
        match (0..self.view.len()).find(|&p| self.rows[self.view[p]].item.as_ref().is_some_and(&pred)) {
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
    fn first_and_last() {
        let mut l = list(&["#H", "a", "b", "#tail"]);
        l.last();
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
    fn find_rows_in_both_directions() {
        let l = list(&["#@@ 1", "#x", "#@@ 2", "#y"]);
        let hunk = |r: &Row<usize>| r.text().starts_with("@@");
        assert_eq!(l.find(0, true, hunk), Some(2));
        assert_eq!(l.find(2, true, hunk), None);
        assert_eq!(l.find(3, false, hunk), Some(2));
        assert_eq!(l.find(2, false, hunk), Some(0));
    }
}
