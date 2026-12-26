//! Actions and their key bindings.
//!
//! Keys use vim notation: `j`, `G`, `gg`, `<C-d>`, `<down>`, `<space>`.
//! The `[keymap]` section of the config file maps an action to a key or an
//! array of keys; listing an action replaces all of its default bindings:
//!
//! ```toml
//! [keymap]
//! down = ["j", "<down>", "<C-n>"]
//! tree = "T"
//! edit = []           # unbind
//! ```

use crate::config;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    pub code: KeyCode,
    pub mods: KeyModifiers,
}

impl Key {
    pub const fn new(code: KeyCode, mods: KeyModifiers) -> Self {
        Key { code, mods }
    }

    pub const fn char(c: char) -> Self {
        Key::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    /// Normalise a terminal event: shift is implied by the character itself.
    pub fn from_event(e: KeyEvent) -> Self {
        let mut mods = e.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT);
        if matches!(e.code, KeyCode::Char(_) | KeyCode::BackTab) {
            mods.remove(KeyModifiers::SHIFT);
        }
        Key::new(e.code, mods)
    }

    /// Parse a key sequence such as `gg`, `<C-d>` or `]c`.
    pub fn parse_seq(s: &str) -> Result<Vec<Key>, String> {
        let mut keys = Vec::new();
        let mut rest = s;
        while let Some(c) = rest.chars().next() {
            if c == '<'
                && let Some(end) = rest.find('>')
                && end > 1
            {
                keys.push(Key::parse_named(&rest[1..end])?);
                rest = &rest[end + 1..];
                continue;
            }
            keys.push(Key::char(c));
            rest = &rest[c.len_utf8()..];
        }
        if keys.is_empty() {
            return Err("empty key".into());
        }
        Ok(keys)
    }

    fn parse_named(token: &str) -> Result<Key, String> {
        let mut mods = KeyModifiers::NONE;
        let mut name = token;
        while let Some((m, rest)) = name.split_once('-').filter(|(m, r)| m.len() == 1 && !r.is_empty()) {
            mods |= match m.to_ascii_uppercase().as_str() {
                "C" => KeyModifiers::CONTROL,
                "A" | "M" => KeyModifiers::ALT,
                "S" => KeyModifiers::SHIFT,
                _ => return Err(format!("unknown modifier `{m}` in <{token}>")),
            };
            name = rest;
        }
        let code = match name.to_ascii_lowercase().as_str() {
            "space" => KeyCode::Char(' '),
            "lt" => KeyCode::Char('<'),
            "gt" => KeyCode::Char('>'),
            "tab" if mods.contains(KeyModifiers::SHIFT) => {
                mods.remove(KeyModifiers::SHIFT);
                KeyCode::BackTab
            }
            "tab" => KeyCode::Tab,
            "cr" | "enter" | "return" => KeyCode::Enter,
            "esc" => KeyCode::Esc,
            "bs" | "backspace" => KeyCode::Backspace,
            "del" => KeyCode::Delete,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "pgup" | "pageup" => KeyCode::PageUp,
            "pgdown" | "pagedown" => KeyCode::PageDown,
            n if n.len() > 1 && n.starts_with('f') && n[1..].parse::<u8>().is_ok() => {
                KeyCode::F(n[1..].parse().unwrap_or(1))
            }
            _ => {
                let mut cs = name.chars();
                match (cs.next(), cs.next()) {
                    (Some(c), None) => {
                        let c = if mods.contains(KeyModifiers::CONTROL) { c.to_ascii_lowercase() } else { c };
                        if c.is_ascii_alphabetic() || !mods.contains(KeyModifiers::SHIFT) {
                            mods.remove(KeyModifiers::SHIFT);
                        }
                        KeyCode::Char(c)
                    }
                    _ => return Err(format!("unknown key <{token}>")),
                }
            }
        };
        Ok(Key::new(code, mods))
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self.code {
            KeyCode::Char(' ') => "space".to_string(),
            KeyCode::Char('<') => "lt".to_string(),
            KeyCode::Char(c) if self.mods.is_empty() => return write!(f, "{c}"),
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Enter => "cr".into(),
            KeyCode::Esc => "esc".into(),
            KeyCode::Backspace => "bs".into(),
            KeyCode::Tab => "tab".into(),
            KeyCode::BackTab => "S-tab".into(),
            KeyCode::Up => "up".into(),
            KeyCode::Down => "down".into(),
            KeyCode::Left => "left".into(),
            KeyCode::Right => "right".into(),
            KeyCode::Home => "home".into(),
            KeyCode::End => "end".into(),
            KeyCode::PageUp => "pgup".into(),
            KeyCode::PageDown => "pgdown".into(),
            KeyCode::Delete => "del".into(),
            KeyCode::F(n) => format!("f{n}"),
            other => format!("{other:?}"),
        };
        let mut prefix = String::new();
        for (m, p) in [(KeyModifiers::CONTROL, "C-"), (KeyModifiers::ALT, "A-"), (KeyModifiers::SHIFT, "S-")]
        {
            if self.mods.contains(m) {
                prefix.push_str(p);
            }
        }
        write!(f, "<{prefix}{name}>")
    }
}

/// Format a key sequence back into vim notation.
pub fn seq_to_string(seq: &[Key]) -> String {
    seq.iter().map(Key::to_string).collect()
}

macro_rules! actions {
    ($($variant:ident $name:literal $desc:literal [$($key:literal)*];)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Action { $($variant),* }

        impl Action {
            pub const ALL: &'static [Action] = &[$(Action::$variant),*];

            /// Name used in the keymap file.
            pub fn name(self) -> &'static str {
                match self { $(Action::$variant => $name),* }
            }

            pub fn description(self) -> &'static str {
                match self { $(Action::$variant => $desc),* }
            }

            fn default_keys(self) -> &'static [&'static str] {
                match self { $(Action::$variant => &[$($key),*]),* }
            }
        }
    };
}

actions! {
    Down          "down"           "move down"                         ["j" "<down>"];
    Up            "up"             "move up"                           ["k" "<up>"];
    Open          "open"           "open the selection"                ["l" "<right>" "<cr>"];
    Back          "back"           "go back / clear filter"            ["h" "<left>" "<bs>" "<esc>"];
    Top           "top"            "go to the top"                     ["gg" "<home>"];
    Bottom        "bottom"         "go to the bottom"                  ["G" "<end>"];
    HalfDown      "half_down"      "half a page down"                  ["<C-d>"];
    HalfUp        "half_up"        "half a page up"                    ["<C-u>"];
    PageDown      "page_down"      "a page down"                       ["<C-f>" "<pgdown>"];
    PageUp        "page_up"        "a page up"                         ["<C-b>" "<pgup>"];
    PreviewDown   "preview_down"   "scroll preview / next file"        ["J"];
    PreviewUp     "preview_up"     "scroll preview / previous file"    ["K"];
    NextHunk      "next_hunk"      "next hunk / match"                 ["n" "}" "]c"];
    PrevHunk      "prev_hunk"      "previous hunk / match"             ["N" "{" "[c"];
    Parent        "parent"         "parent commit (in a diff: previous hunk)" ["p"];
    Child         "child"          "child commit"                      ["c"];
    Search        "search"         "filter a list / find in text"      ["/"];
    Command       "command"        "command line"                      [":"];
    SearchContent "search_content" "search commits by diff content"   ["S"];
    CycleFilter   "cycle_filter"   "next graph filter"                 ["f"];
    Mark          "mark"           "mark / unmark revision as diff base"        ["m"];
    Diff          "diff"           "diff vs mark (older first) or worktree" ["d"];
    Tree          "tree"           "browse the tree at the selection"  ["t"];
    ViewFile      "view_file"      "view the file at that revision"    ["v"];
    Edit          "edit"           "open the working file in your editor"  ["e"];
    EditRev       "edit_rev"       "open that revision in your editor"     ["E"];
    Follow        "follow"         "history of the selected file"      ["F"];
    Blame         "blame"          "who changed each line of the file" ["b"];
    Whitespace    "whitespace"     "in a diff: hide / show whitespace changes" ["w"];
    WordDiff      "word_diff"      "in a diff: word diff on / off"    ["W"];
    SplitDiff     "split_diff"     "in a diff: split / unified diff"   ["s"];
    MoreContext   "more_context"   "in a diff: more lines of context"  ["+"];
    LessContext   "less_context"   "in a diff: fewer lines of context" ["-"];
    Yank          "yank"           "copy short hash / path / name"     ["y"];
    YankCommit    "yank_commit"    "copy short hash of the commit in context" ["Y"];
    Refresh       "refresh"        "reload from git"                   ["r" "R" "<C-l>"];
    Layout        "layout"         "next pane layout"                  ["L"];
    GoGraph       "go_graph"       "go to the graph"                   ["gl"];
    GoRefs        "go_refs"        "go to branches and tags"           ["gr"];
    GoStatus      "go_status"      "go to working tree status"         ["gs"];
    GoStashes     "go_stashes"     "go to stashes"                     ["gz"];
    GoWorktrees   "go_worktrees"   "go to worktrees"                   ["gw"];
    Help          "help"           "show key bindings"                 ["?"];
    Quit          "quit"           "quit"                              ["q"];
}

impl Action {
    pub fn from_name(name: &str) -> Option<Action> {
        Action::ALL.iter().copied().find(|a| a.name() == name)
    }
}

/// Result of feeding a key sequence to the keymap.
#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    Action(Action),
    /// Prefix of a longer binding: wait for more keys.
    Pending,
    None,
}

#[derive(Debug, Clone)]
pub struct Keymap {
    bindings: Vec<(Vec<Key>, Action)>,
}

impl Default for Keymap {
    fn default() -> Self {
        let bindings = Action::ALL
            .iter()
            .flat_map(|&a| {
                a.default_keys().iter().map(move |k| (Key::parse_seq(k).expect("valid default key"), a))
            })
            .collect();
        Keymap { bindings }
    }
}

impl Keymap {
    /// The `[keymap]` section over the defaults; bad entries become warnings.
    pub fn from_table(t: Option<&toml::Table>, warnings: &mut Vec<String>) -> Self {
        let mut km = Keymap::default();
        for (name, v) in t.into_iter().flatten() {
            let path = format!("keymap.{name}");
            let Some(action) = Action::from_name(name) else {
                config::warn(warnings, &path, "unknown action");
                continue;
            };
            match parse_keys(v) {
                Ok(seqs) => km.rebind(action, seqs),
                Err(e) => config::warn(warnings, &path, e),
            }
        }
        km
    }

    /// Replace the bindings of `action`; the keys are taken away from any other action.
    fn rebind(&mut self, action: Action, seqs: Vec<Vec<Key>>) {
        self.bindings.retain(|(seq, a)| *a != action && !seqs.contains(seq));
        self.bindings.extend(seqs.into_iter().map(|s| (s, action)));
    }

    pub fn lookup(&self, seq: &[Key]) -> Lookup {
        if let Some((_, a)) = self.bindings.iter().find(|(s, _)| s == seq) {
            return Lookup::Action(*a);
        }
        if self.bindings.iter().any(|(s, _)| s.starts_with(seq)) {
            return Lookup::Pending;
        }
        Lookup::None
    }

    /// Keys bound to `action`, in vim notation.
    pub fn keys(&self, action: Action) -> Vec<String> {
        self.bindings.iter().filter(|(_, a)| *a == action).map(|(s, _)| seq_to_string(s)).collect()
    }

    /// The first key bound to `action`, for compact hints.
    pub fn key(&self, action: Action) -> Option<String> {
        self.bindings.iter().find(|(_, a)| *a == action).map(|(s, _)| seq_to_string(s))
    }

    pub fn is_bound(&self, key: Key) -> bool {
        self.bindings.iter().any(|(s, _)| s.first() == Some(&key))
    }
}

/// A keymap value: one key sequence, or an array of them (empty unbinds).
fn parse_keys(v: &toml::Value) -> Result<Vec<Vec<Key>>, String> {
    let keys = match v.as_str() {
        Some(one) => vec![one],
        None => config::strings(v)
            .map_err(|_| format!("expected a key or an array of keys, found {}", v.type_str()))?,
    };
    keys.into_iter()
        .map(|k| {
            if k.chars().any(char::is_whitespace) {
                return Err(format!("`{k}`: one key per string, write a space as <space>"));
            }
            Key::parse_seq(k).map_err(|e| format!("`{k}`: {e}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seq(s: &str) -> Vec<Key> {
        Key::parse_seq(s).unwrap()
    }

    #[test]
    fn parses_vim_notation() {
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(seq("gg"), vec![Key::char('g'), Key::char('g')]);
        assert_eq!(seq("<C-d>"), vec![Key::new(KeyCode::Char('d'), ctrl)]);
        assert_eq!(seq("<C-D>"), vec![Key::new(KeyCode::Char('d'), ctrl)]);
        assert_eq!(seq("<space>"), vec![Key::char(' ')]);
        assert_eq!(seq("<S-tab>"), vec![Key::new(KeyCode::BackTab, KeyModifiers::NONE)]);
        assert_eq!(seq("<A-left>"), vec![Key::new(KeyCode::Left, KeyModifiers::ALT)]);
        assert_eq!(seq("<f5>"), vec![Key::new(KeyCode::F(5), KeyModifiers::NONE)]);
        assert_eq!(seq("]c"), vec![Key::char(']'), Key::char('c')]);
        assert_eq!(seq("<"), vec![Key::char('<')]);
        assert_eq!(seq("<lt>"), vec![Key::char('<')]);
        assert_eq!(seq("#"), vec![Key::char('#')]);
        assert!(Key::parse_seq("<nope>").is_err());
        assert!(Key::parse_seq("<X-a>").is_err());
    }

    #[test]
    fn display_round_trips() {
        for s in ["j", "G", "gg", "<C-d>", "<space>", "<down>", "<S-tab>", "<A-x>", "<f2>", "]c"] {
            assert_eq!(seq_to_string(&seq(s)), s);
        }
    }

    #[test]
    fn shift_is_folded_into_characters() {
        let e = KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT);
        assert_eq!(Key::from_event(e), Key::char('G'));
    }

    #[test]
    fn sequences_resolve_with_pending_prefixes() {
        let km = Keymap::default();
        assert_eq!(km.lookup(&seq("j")), Lookup::Action(Action::Down));
        assert_eq!(km.lookup(&seq("g")), Lookup::Pending);
        assert_eq!(km.lookup(&seq("gg")), Lookup::Action(Action::Top));
        assert_eq!(km.lookup(&seq("gs")), Lookup::Action(Action::GoStatus));
        assert_eq!(km.lookup(&seq("gx")), Lookup::None);
    }

    #[test]
    fn every_default_binding_is_unique() {
        let km = Keymap::default();
        for (i, (s, _)) in km.bindings.iter().enumerate() {
            assert!(km.bindings[i + 1..].iter().all(|(o, _)| o != s), "{} bound twice", seq_to_string(s));
        }
    }

    fn parse(text: &str) -> (Keymap, Vec<String>) {
        let table: toml::Table = text.parse().unwrap();
        let mut warnings = Vec::new();
        let km = Keymap::from_table(table.get("keymap").and_then(|v| v.as_table()), &mut warnings);
        (km, warnings)
    }

    #[test]
    fn no_section_means_defaults() {
        let mut w = Vec::new();
        let km = Keymap::from_table(None, &mut w);
        assert!(w.is_empty());
        for &a in Action::ALL {
            assert_eq!(km.keys(a), Keymap::default().keys(a), "{}", a.name());
        }
    }

    #[test]
    fn user_bindings_replace_defaults_and_steal_keys() {
        let (km, warn) = parse("[keymap]\ndown = [\"<C-n>\", \"j\"]\n# x\ntree = \"d\"\nedit = []\n");
        assert!(warn.is_empty(), "{warn:?}");
        assert_eq!(km.keys(Action::Down), vec!["<C-n>", "j"]);
        assert_eq!(km.lookup(&seq("<down>")), Lookup::None);
        assert_eq!(km.lookup(&seq("d")), Lookup::Action(Action::Tree));
        assert!(km.keys(Action::Diff).is_empty());
        assert!(km.keys(Action::Edit).is_empty());
        // untouched actions keep their defaults
        assert_eq!(km.keys(Action::Up), vec!["k", "<up>"]);
    }

    #[test]
    fn a_string_is_one_key_sequence() {
        let (km, warn) = parse("[keymap]\ntop = \"gg\"\nsearch = \"#\"\nhelp = [\"<space>\", \"##\"]");
        assert!(warn.is_empty(), "{warn:?}");
        assert_eq!(km.keys(Action::Top), vec!["gg"]);
        assert_eq!(km.lookup(&seq("#")), Lookup::Action(Action::Search));
        assert_eq!(km.keys(Action::Help), vec!["<space>", "##"]);
    }

    #[test]
    fn later_bindings_win_across_actions() {
        let (km, warn) = parse("[keymap]\ntree = \"x\"\nblame = \"x\"");
        assert!(warn.is_empty(), "{warn:?}");
        assert!(km.keys(Action::Tree).is_empty());
        assert_eq!(km.keys(Action::Blame), vec!["x"]);
    }

    #[test]
    fn bad_entries_are_reported_and_keep_defaults() {
        let (km, warn) = parse(
            "[keymap]\ndwon = \"j\"\ndown = [\"j\", \"<bogus>\"]\nup = \"k <up>\"\ntop = 1\nbottom = [\"G\", 2]\nhelp = \"\"",
        );
        assert_eq!(
            warn,
            vec![
                "config.toml: keymap.dwon: unknown action",
                "config.toml: keymap.down: `<bogus>`: unknown key <bogus>",
                "config.toml: keymap.up: `k <up>`: one key per string, write a space as <space>",
                "config.toml: keymap.top: expected a key or an array of keys, found integer",
                "config.toml: keymap.bottom: expected a key or an array of keys, found array",
                "config.toml: keymap.help: ``: empty key",
            ]
        );
        for a in [Action::Down, Action::Up, Action::Top, Action::Bottom, Action::Help] {
            assert_eq!(km.keys(a), Keymap::default().keys(a), "{}", a.name());
        }
    }
}
