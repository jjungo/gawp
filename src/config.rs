//! User configuration. All gawp files (`config`, `keymap`, `theme`) live in
//! `$XDG_CONFIG_HOME/gawp` (or `~/.config/gawp`) and share one format:
//!
//! ```text
//! # comment
//! key = value
//! ```

use crate::git::Whitespace;
use crate::list::FieldSet;
use std::path::PathBuf;

/// A `key = value` line, with its 1-based line number for error messages.
#[derive(Debug, PartialEq, Eq)]
pub struct Line<'a> {
    pub number: usize,
    pub key: &'a str,
    pub value: &'a str,
}

/// Iterate over the meaningful lines of a config file. Lines without `=`
/// are reported as errors.
pub fn lines(text: &str) -> impl Iterator<Item = Result<Line<'_>, String>> {
    text.lines().enumerate().filter_map(|(i, raw)| {
        let number = i + 1;
        let l = raw.trim();
        if l.is_empty() || l.starts_with('#') {
            return None;
        }
        Some(match l.split_once('=') {
            Some((k, v)) => Ok(Line { number, key: k.trim(), value: v.trim() }),
            None => Err(format!("line {number}: expected `key = value`")),
        })
    })
}

/// The directory holding gawp's config files.
pub fn dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("gawp"))
}

/// Read `name` from the config directory; `None` if it doesn't exist.
pub fn read(name: &str) -> Option<String> {
    std::fs::read_to_string(dir()?.join(name)).ok()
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
    /// Graph filters, cycled in order; the first one is the default.
    pub filters: Vec<Filter>,
    /// Seconds between automatic reloads while idle; 0 disables.
    pub refresh_interval: u64,
    /// Fields the fuzzy search looks at, until changed in the search popup.
    pub search_fields: FieldSet,
    /// Whether diffs hide whitespace changes, until toggled in a diff.
    pub whitespace: Whitespace,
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
        }
    }
}

impl Config {
    /// Parse a config file over the defaults. Bad lines are skipped and
    /// reported as warnings. Defining any `filter.*` replaces the default filters.
    pub fn parse(text: &str) -> (Self, Vec<String>) {
        let mut cfg = Config::default();
        let mut filters = Vec::new();
        let mut warnings = Vec::new();
        for line in lines(text) {
            let line = match line {
                Ok(l) => l,
                Err(e) => {
                    warnings.push(format!("config: {e}"));
                    continue;
                }
            };
            let n = line.number;
            match line.key {
                "log_limit" => warnings.push(format!(
                    "config: line {n}: log_limit is gone, logs now load in full in the background"
                )),
                "refresh_interval" => match line.value.parse() {
                    Ok(v) => cfg.refresh_interval = v,
                    _ => warnings
                        .push(format!("config: line {n}: refresh_interval must be seconds (0 disables)")),
                },
                "search_fields" => match FieldSet::parse(line.value) {
                    Ok(f) => cfg.search_fields = f,
                    Err(e) => warnings.push(format!("config: line {n}: {e}")),
                },
                "ignore_whitespace" => match line.value {
                    "true" => cfg.whitespace = Whitespace::Ignore,
                    "false" => cfg.whitespace = Whitespace::Show,
                    _ => warnings.push(format!("config: line {n}: ignore_whitespace must be true or false")),
                },
                k if k.starts_with("filter.") => match split_args(line.value) {
                    Ok(args) => filters.push(Filter { name: k["filter.".len()..].to_string(), args }),
                    Err(e) => warnings.push(format!("config: line {n}: {e}")),
                },
                k => warnings.push(format!("config: line {n}: unknown key `{k}`")),
            }
        }
        if !filters.is_empty() {
            cfg.filters = filters;
        }
        (cfg, warnings)
    }

    pub fn load() -> (Self, Vec<String>) {
        read("config").map_or_else(|| (Config::default(), vec![]), |t| Config::parse(&t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_skip_comments_and_report_garbage() {
        let parsed: Vec<_> = lines("# c\n\n a = b c \nnope\nx=").collect();
        assert_eq!(parsed[0], Ok(Line { number: 3, key: "a", value: "b c" }));
        assert!(parsed[1].as_ref().unwrap_err().contains("line 4"));
        assert_eq!(parsed[2], Ok(Line { number: 5, key: "x", value: "" }));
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
    fn user_filters_replace_defaults() {
        let (cfg, warn) = Config::parse(
            "filter.mine = --all --author=\"Ada L\"\nfilter.main = main origin/main\nrefresh_interval = 0\nsearch_fields = author message\nignore_whitespace = true",
        );
        assert!(warn.is_empty());
        assert_eq!(cfg.whitespace, Whitespace::Ignore);
        assert_eq!(cfg.refresh_interval, 0);
        assert_eq!(cfg.search_fields, FieldSet::parse("message author").unwrap());
        let names: Vec<_> = cfg.filters.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["mine", "main"]);
        assert_eq!(cfg.filters[0].args, vec!["--all", "--author=Ada L"]);
    }

    #[test]
    fn bad_values_keep_defaults_and_warn() {
        let (cfg, warn) =
            Config::parse("log_limit = 10\ncolour = blue\nrefresh_interval = soon\nignore_whitespace = yes");
        assert_eq!(cfg, Config::default());
        assert_eq!(warn.len(), 4);
    }
}
