//! User configuration: one TOML file, `$XDG_CONFIG_HOME/gawp/config.toml`
//! (or `~/.config/gawp/config.toml`), documented in `docs/configuration.md`.
//!
//! ```toml
//! refresh_interval = 15
//!
//! [filters]
//! all = ["--all"]
//!
//! [keymap]
//! down = ["j", "<down>"]
//!
//! [theme]
//! selection = "on #3b4252 bold"
//! ```
//!
//! Only a TOML syntax error discards the file. Anything else that is wrong
//! (an unknown key, a value of the wrong type, a bad colour) is skipped
//! with a warning, and the rest of the file still applies.

use crate::git::{DEFAULT_CONTEXT, DiffOptions, Whitespace};
use crate::keymap::Keymap;
use crate::layout::Layout;
use crate::list::FieldSet;
use crate::theme::Theme;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

/// Name of the config file in [`dir`].
pub const FILE: &str = "config.toml";

/// A top-level key of the config file.
pub struct Setting {
    pub name: &'static str,
    /// One line for the help screen.
    pub description: &'static str,
    /// Whether it is a `[name]` section rather than a single value.
    pub section: bool,
}

const fn value(name: &'static str, description: &'static str) -> Setting {
    Setting { name, description, section: false }
}

const fn table(name: &'static str, description: &'static str) -> Setting {
    Setting { name, description, section: true }
}

/// Every top-level key, in the order the help shows them. A key missing
/// here is unknown to [`Config::from_table`].
pub const SETTINGS: &[Setting] = &[
    value("refresh_interval", "seconds between reloads, 0 disables"),
    value("ignore_whitespace", "true: diffs start as with -w"),
    value("context", "lines of context in diffs, as -U"),
    value("word_diff", "true: diffs start as with --word-diff"),
    value("split_diff", "true: diffs start split, old on the left, new on the right"),
    value("search_fields", "[\"message\", \"hash\", …]: what / looks at"),
    value("layout", "columns | stacked | compact | sidebar, cycled with L"),
    table("filters", "NAME = [\"git\", \"log\", \"args\"], cycled with f"),
    table("keymap", "ACTION = \"KEY\" or [\"KEY\", …], names in parentheses above"),
    table("theme", "STYLE = \"[fg] [on bg] [bold…]\", graph, border_type, layout"),
];

/// The files of the old `key = value` format, no longer read.
const LEGACY_FILES: [&str; 3] = ["config", "keymap", "theme"];

/// The directory holding gawp's config file.
pub fn dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("gawp"))
}

/// Record a problem with the value at `path` (`keymap.down`, `theme`…).
pub fn warn(warnings: &mut Vec<String>, path: &str, msg: impl std::fmt::Display) {
    warnings.push(format!("{FILE}: {path}: {msg}"));
}

/// `v` as an array of strings.
pub fn strings(v: &Value) -> Result<Vec<&str>, String> {
    let wrong = || format!("expected an array of strings, found {}", v.type_str());
    v.as_array().ok_or_else(wrong)?.iter().map(|s| s.as_str().ok_or_else(wrong)).collect()
}

/// The sub-table `name` of `t`, if present; a value of another type is
/// reported and ignored.
pub fn section<'a>(t: &'a Table, name: &str, warnings: &mut Vec<String>) -> Option<&'a Table> {
    let v = t.get(name)?;
    let s = v.as_table();
    if s.is_none() {
        warn(warnings, name, format!("expected a table, found {}", v.type_str()));
    }
    s
}

/// Everything the config file sets.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub config: Config,
    pub keymap: Keymap,
    pub theme: Theme,
}

impl Settings {
    /// Parse a config file over the defaults; problems become warnings.
    pub fn parse(text: &str) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let table = text.parse::<Table>().unwrap_or_else(|e| {
            warnings.push(syntax_error(text, &e));
            Table::new()
        });
        let settings = Settings {
            config: Config::from_table(&table, &mut warnings),
            keymap: Keymap::from_table(section(&table, "keymap", &mut warnings), &mut warnings),
            theme: Theme::from_table(section(&table, "theme", &mut warnings), &mut warnings),
        };
        (settings, warnings)
    }

    /// Read [`FILE`] from [`dir`]. Without it, the defaults, and a hint if
    /// files of the old format are lying around.
    pub fn load() -> (Self, Vec<String>) {
        let Some(dir) = dir() else { return Default::default() };
        match std::fs::read_to_string(dir.join(FILE)) {
            Ok(text) => Settings::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (Settings::default(), legacy_warning(&dir).into_iter().collect())
            }
            Err(e) => (Settings::default(), vec![format!("{FILE}: {e}")]),
        }
    }
}

/// A TOML syntax error on one line, for the status line.
fn syntax_error(text: &str, e: &toml::de::Error) -> String {
    let msg = e.message().trim().replace('\n', " ");
    match e.span() {
        Some(span) => {
            let line = text[..span.start.min(text.len())].matches('\n').count() + 1;
            format!("{FILE}: line {line}: {msg} (file ignored)")
        }
        None => format!("{FILE}: {msg} (file ignored)"),
    }
}

/// Point users of the old format at the new file.
fn legacy_warning(dir: &Path) -> Option<String> {
    let old: Vec<&str> = LEGACY_FILES.into_iter().filter(|f| dir.join(f).is_file()).collect();
    (!old.is_empty()).then(|| {
        format!(
            "{} no longer read: move the settings to {} (see docs/configuration.md)",
            old.join(", "),
            dir.join(FILE).display()
        )
    })
}

/// Split a command line into arguments: whitespace separated, with
/// `'single'`, `"double"` quotes and backslash escapes.
pub fn split_args(s: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_arg = false;
    let mut quote: Option<char> = None;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"') | None, '\\') => {
                cur.push(chars.next().ok_or("trailing backslash")?);
                in_arg = true;
            }
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                in_arg = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_arg {
                    args.push(std::mem::take(&mut cur));
                    in_arg = false;
                }
            }
            (None, c) => {
                cur.push(c);
                in_arg = true;
            }
        }
    }
    if quote.is_some() {
        return Err("unterminated quote".into());
    }
    if in_arg {
        args.push(cur);
    }
    Ok(args)
}

/// A named set of `git log` arguments for the graph view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub name: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Graph filters, cycled in order; the first one is the default. Never empty.
    pub filters: Vec<Filter>,
    /// Seconds between automatic reloads while idle; 0 disables.
    pub refresh_interval: u64,
    /// Fields the fuzzy search looks at, until changed in the search popup.
    pub search_fields: FieldSet,
    /// Whether diffs hide whitespace changes, until toggled in a diff.
    pub whitespace: Whitespace,
    /// Lines of context in diffs (`-U`), until changed in a diff.
    pub context: u32,
    /// Whether diffs are word diffs (`--word-diff`), until toggled in a diff.
    pub word_diff: bool,
    /// Whether diffs are split, the old version on the left and the new one
    /// on the right, until toggled in a diff.
    pub split_diff: bool,
    /// Pane arrangement at startup, until cycled.
    pub layout: Layout,
}

impl Default for Config {
    fn default() -> Self {
        let filter = |name: &str, args: &[&str]| Filter {
            name: name.into(),
            args: args.iter().map(|s| s.to_string()).collect(),
        };
        Config {
            filters: vec![
                filter("all", &["--all"]),
                filter("local", &["--branches", "--tags", "HEAD"]),
                filter("head", &["HEAD"]),
                filter("first-parent", &["--first-parent", "HEAD"]),
            ],
            refresh_interval: 15,
            search_fields: FieldSet::default(),
            whitespace: Whitespace::Show,
            context: DEFAULT_CONTEXT,
            word_diff: false,
            split_diff: false,
            layout: Layout::default(),
        }
    }
}

impl Config {
    /// How diffs are written now.
    pub fn diff(&self) -> DiffOptions {
        DiffOptions { whitespace: self.whitespace, context: self.context, ..Default::default() }
    }

    /// The top-level keys of the config file over the defaults. Any valid
    /// `[filters]` entry replaces the default filters.
    pub fn from_table(t: &Table, warnings: &mut Vec<String>) -> Self {
        let mut cfg = Config::default();
        for (key, v) in t {
            match key.as_str() {
                // even with an arm below, so that a new setting gets listed
                name if !SETTINGS.iter().any(|s| s.name == name) => warn(warnings, key, "unknown key"),
                "keymap" | "theme" => {} // sections of their own
                "refresh_interval" => match v.as_integer().and_then(|n| u64::try_from(n).ok()) {
                    Some(n) => cfg.refresh_interval = n,
                    None => warn(warnings, key, "expected whole seconds, 0 to disable"),
                },
                "ignore_whitespace" => match v.as_bool() {
                    Some(b) => cfg.whitespace = if b { Whitespace::Ignore } else { Whitespace::Show },
                    None => warn(warnings, key, format!("expected true or false, found {}", v.type_str())),
                },
                "word_diff" => match v.as_bool() {
                    Some(b) => cfg.word_diff = b,
                    None => warn(warnings, key, format!("expected true or false, found {}", v.type_str())),
                },
                "split_diff" => match v.as_bool() {
                    Some(b) => cfg.split_diff = b,
                    None => warn(warnings, key, format!("expected true or false, found {}", v.type_str())),
                },
                "context" => match v.as_integer().and_then(|n| u32::try_from(n).ok()) {
                    Some(n) => cfg.context = n,
                    None => warn(warnings, key, "expected a number of lines, 0 or more"),
                },
                "layout" => {
                    let wrong = || format!("expected a string, found {}", v.type_str());
                    match v.as_str().ok_or_else(wrong).and_then(Layout::parse) {
                        Ok(l) => cfg.layout = l,
                        Err(e) => warn(warnings, key, e),
                    }
                }
                "search_fields" => match strings(v).and_then(|names| FieldSet::parse(&names.join(" "))) {
                    Ok(f) => cfg.search_fields = f,
                    Err(e) => warn(warnings, key, e),
                },
                "filters" => {
                    let Some(table) = section(t, key, warnings) else { continue };
                    let filters: Vec<Filter> = table
                        .iter()
                        .filter_map(|(name, args)| match strings(args) {
                            Ok(args) => Some(Filter {
                                name: name.clone(),
                                args: args.into_iter().map(String::from).collect(),
                            }),
                            Err(e) => {
                                warn(warnings, &format!("filters.{name}"), e);
                                None
                            }
                        })
                        .collect();
                    if !filters.is_empty() {
                        cfg.filters = filters;
                    }
                }
                _ => warn(warnings, key, "unknown key"),
            }
        }
        cfg
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::Action;
    use crate::list::Field;
    use ratatui::style::{Color, Style};

    fn config(text: &str) -> (Config, Vec<String>) {
        let (s, w) = Settings::parse(text);
        (s.config, w)
    }

    fn names(cfg: &Config) -> Vec<&str> {
        cfg.filters.iter().map(|f| f.name.as_str()).collect()
    }

    #[test]
    fn split_args_handles_quotes_and_escapes() {
        assert_eq!(split_args("  --all  --author='Ada L'  ").unwrap(), vec!["--all", "--author=Ada L"]);
        assert_eq!(split_args(r#"--grep "fix \"x\"" a\ b"#).unwrap(), vec!["--grep", "fix \"x\"", "a b"]);
        assert_eq!(split_args("''").unwrap(), vec![""]);
        assert!(split_args("'open").is_err());
        assert!(split_args("end\\").is_err());
    }

    #[test]
    fn empty_file_is_all_defaults() {
        for text in ["", "# only a comment\n\n"] {
            let (s, w) = Settings::parse(text);
            assert!(w.is_empty(), "{w:?}");
            assert_eq!(s.config, Config::default());
            assert_eq!(s.theme, Theme::default());
            assert_eq!(s.keymap.keys(Action::Down), Keymap::default().keys(Action::Down));
        }
    }

    #[test]
    fn every_top_level_key_is_read() {
        let (cfg, w) = config(
            "refresh_interval = 0   # off\nignore_whitespace = true\ncontext = 0\nword_diff = true\nsplit_diff = true\nsearch_fields = [\"author\", \"message\"]\nlayout = \"compact\"\n",
        );
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(cfg.layout, Layout::Compact);
        assert_eq!(cfg.refresh_interval, 0);
        assert_eq!(cfg.whitespace, Whitespace::Ignore);
        assert_eq!(cfg.context, 0);
        assert!(cfg.word_diff);
        assert!(cfg.split_diff);
        assert_eq!(cfg.search_fields, FieldSet::of(&[Field::Message, Field::Author]));
        assert_eq!(cfg.filters, Config::default().filters);

        let (cfg, w) = config("ignore_whitespace = false\nrefresh_interval = 300");
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(cfg.whitespace, Whitespace::Show);
        assert_eq!(cfg.refresh_interval, 300);
    }

    #[test]
    fn search_fields_take_every_field_or_none() {
        let all = r#"search_fields = ["message", "body", "hash", "author", "refs", "path", "content"]"#;
        assert_eq!(config(all).0.search_fields, FieldSet::of(&Field::ALL));
        let (cfg, w) = config("search_fields = []");
        assert!(w.is_empty());
        assert!(cfg.search_fields.is_empty());
    }

    #[test]
    fn filters_replace_the_defaults_in_file_order() {
        let (cfg, w) = config(
            r#"
            [filters]
            mine = ["--all", "--author=Ada L", "--grep", "fix # 12"]
            release = ["main", "origin/main", "--first-parent"]
            "a.b" = []
            all = ["--all"]
            "#,
        );
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(names(&cfg), vec!["mine", "release", "a.b", "all"]);
        assert_eq!(cfg.filters[0].args, vec!["--all", "--author=Ada L", "--grep", "fix # 12"]);
        assert!(cfg.filters[2].args.is_empty());
    }

    #[test]
    fn filters_inline_table_works_too() {
        let (cfg, w) = config(r#"filters = { head = ["HEAD"], all = ["--all"] }"#);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(names(&cfg), vec!["head", "all"]);
    }

    #[test]
    fn bad_filters_are_skipped_and_never_leave_none() {
        let (cfg, w) = config("[filters]\nok = [\"HEAD\"]\nstring = \"--all\"\nmixed = [\"--all\", 3]");
        assert_eq!(names(&cfg), vec!["ok"]);
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(w[0].contains("filters.string: expected an array of strings, found string"), "{w:?}");
        assert!(w[1].contains("filters.mixed"), "{w:?}");

        // nothing valid, or an empty section: the defaults stay
        for text in ["[filters]\nbad = 1", "[filters]", "filters = 3"] {
            assert_eq!(config(text).0.filters, Config::default().filters, "{text}");
        }
        assert!(config("filters = 3").1[0].contains("filters: expected a table, found integer"));
    }

    #[test]
    fn bad_top_level_values_keep_defaults_and_warn() {
        let (cfg, w) = config(
            r#"
            refresh_interval = -1
            ignore_whitespace = "yes"
            context = -2
            search_fields = ["message", "subjet"]
            layout = "tiled"
            colour = "blue"
            log_limit = 10
            "#,
        );
        assert_eq!(cfg, Config::default());
        assert_eq!(
            w,
            vec![
                "config.toml: refresh_interval: expected whole seconds, 0 to disable",
                "config.toml: ignore_whitespace: expected true or false, found string",
                "config.toml: context: expected a number of lines, 0 or more",
                "config.toml: search_fields: unknown field `subjet`",
                "config.toml: layout: unknown layout `tiled` (columns, stacked, compact, sidebar)",
                "config.toml: colour: unknown key",
                "config.toml: log_limit: unknown key",
            ]
        );
        for text in [
            "refresh_interval = 1.5",
            "refresh_interval = \"15\"",
            "search_fields = \"message\"",
            "layout = 2",
        ] {
            let (cfg, w) = config(text);
            assert_eq!(cfg, Config::default(), "{text}");
            assert_eq!(w.len(), 1, "{text}: {w:?}");
        }
    }

    #[test]
    fn a_syntax_error_discards_the_file_and_names_the_line() {
        let (s, w) = Settings::parse("refresh_interval = 5\n[theme]\nhash = #b48ead\n");
        assert_eq!(s.config, Config::default());
        assert_eq!(s.theme, Theme::default());
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].starts_with("config.toml: line 3: "), "{w:?}");
        assert!(w[0].ends_with("(file ignored)") && !w[0].contains('\n'), "{w:?}");

        // the old format is not TOML
        let (_, w) = Settings::parse("down = j <down>\n");
        assert!(w[0].starts_with("config.toml: line 1: "), "{w:?}");
    }

    #[test]
    fn sections_of_the_wrong_type_are_reported() {
        let (s, w) = Settings::parse("keymap = \"vim\"\ntheme = [1]");
        assert_eq!(s.theme, Theme::default());
        assert_eq!(
            w,
            vec![
                "config.toml: keymap: expected a table, found string",
                "config.toml: theme: expected a table, found array",
            ]
        );
    }

    #[test]
    fn sections_reach_keymap_and_theme() {
        let (s, w) = Settings::parse("[keymap]\ntree = \"T\"\n[theme]\nhash = \"red\"\n");
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(s.keymap.keys(Action::Tree), vec!["T"]);
        assert_eq!(s.theme.hash, Style::new().fg(Color::Red));
    }

    #[test]
    fn legacy_files_get_a_hint() {
        let dir = std::env::temp_dir().join(format!("gawp-legacy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(legacy_warning(&dir), None);
        std::fs::write(dir.join("keymap"), "down = j").unwrap();
        std::fs::write(dir.join("config"), "refresh_interval = 5").unwrap();
        let w = legacy_warning(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(w.starts_with("config, keymap no longer read: move the settings to "), "{w}");
        assert!(w.contains("config.toml"), "{w}");
    }
}
