//! Syntax highlighting for file views. syntect parses the file and its
//! scopes are reduced to a few token kinds, which the gawp theme styles; so
//! code follows the terminal palette and the user's theme file.

use std::collections::HashMap;
use std::sync::OnceLock;
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

/// Files larger than this are shown without highlighting, to stay fast.
pub const MAX_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Token {
    Plain,
    Comment,
    String,
    Keyword,
    Constant,
    Function,
    Type,
}

/// A highlighted line: runs of text with their token kind.
pub type Spans = Vec<(Token, String)>;

/// Scope prefixes, most specific first. A prefix matches whole dot-separated
/// segments: `string` matches `string.quoted` but not `stringy`.
const RULES: &[(&str, Token)] = &[
    ("comment", Token::Comment),
    ("constant.character.escape", Token::Constant),
    ("string", Token::String),
    ("markup.raw", Token::String),
    ("constant", Token::Constant),
    ("entity.name.type", Token::Type),
    ("entity.name.class", Token::Type),
    ("entity.name.struct", Token::Type),
    ("entity.name.enum", Token::Type),
    ("entity.name.trait", Token::Type),
    ("support.type", Token::Type),
    ("support.class", Token::Type),
    ("keyword", Token::Keyword),
    ("storage", Token::Keyword),
    ("entity.name.tag", Token::Keyword),
    ("markup.heading", Token::Keyword),
    ("entity.name.function", Token::Function),
    ("entity.name.macro", Token::Function),
    ("support.function", Token::Function),
    ("support.macro", Token::Function),
    ("variable.function", Token::Function),
    ("entity.other.attribute-name", Token::Function),
    ("markup.underline.link", Token::Function),
];

/// Token kind of a single scope name, if it has one.
pub fn classify(scope: &str) -> Option<Token> {
    RULES
        .iter()
        .find(|(prefix, _)| {
            scope.strip_prefix(prefix).is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        })
        .map(|&(_, t)| t)
}

/// Token kind of a scope stack: the innermost classified scope wins.
/// Scope names are classified once and cached; scopes are cheap ids.
fn token_of(stack: &ScopeStack, cache: &mut HashMap<Scope, Option<Token>>) -> Token {
    stack
        .as_slice()
        .iter()
        .rev()
        .find_map(|s| *cache.entry(*s).or_insert_with(|| classify(&s.build_string())))
        .unwrap_or(Token::Plain)
}

fn syntaxes() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(SyntaxSet::load_defaults_newlines)
}

/// Pick a syntax from the file name (extension, then whole name such as
/// `Makefile`), then from the first line (shebangs).
fn syntax_for<'a>(set: &'a SyntaxSet, path: &str, text: &str) -> Option<&'a SyntaxReference> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let by_ext = name.rsplit_once('.').and_then(|(_, ext)| set.find_syntax_by_extension(ext));
    by_ext
        .or_else(|| set.find_syntax_by_extension(name))
        .or_else(|| set.find_syntax_by_first_line(text.lines().next()?))
        .filter(|s| s.name != "Plain Text")
}

/// Highlight `text` as the language of `path`. `None` when the language is
/// unknown, the file is too large, or parsing fails: show it plain then.
pub fn highlight(path: &str, text: &str) -> Option<Vec<Spans>> {
    if text.len() > MAX_BYTES {
        return None;
    }
    let set = syntaxes();
    let mut state = ParseState::new(syntax_for(set, path, text)?);
    let mut stack = ScopeStack::new();
    let mut cache = HashMap::new();
    let mut lines = Vec::new();
    for line in LinesWithEndings::from(text) {
        let ops = state.parse_line(line, set).ok()?;
        let mut spans: Spans = Vec::new();
        let mut pos = 0;
        let mut token = token_of(&stack, &mut cache);
        for (at, op) in ops {
            if at > pos {
                push(&mut spans, token, &line[pos..at]);
                pos = at;
            }
            stack.apply(&op).ok()?;
            token = token_of(&stack, &mut cache);
        }
        push(&mut spans, token, &line[pos..]);
        lines.push(spans);
    }
    Some(lines)
}

/// Append text, merging with the previous run of the same kind; drops line endings.
fn push(spans: &mut Spans, token: Token, text: &str) {
    let text = text.trim_end_matches(['\n', '\r']);
    if text.is_empty() {
        return;
    }
    match spans.last_mut() {
        Some((t, s)) if *t == token => s.push_str(text),
        _ => spans.push((token, text.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_classify_by_whole_segments() {
        assert_eq!(classify("comment.line.double-slash.rust"), Some(Token::Comment));
        assert_eq!(classify("string.quoted.double"), Some(Token::String));
        assert_eq!(classify("constant.character.escape.rust"), Some(Token::Constant));
        assert_eq!(classify("storage.type.function.rust"), Some(Token::Keyword));
        assert_eq!(classify("entity.name.type.struct.rust"), Some(Token::Type));
        assert_eq!(classify("storage.modifier.rust"), Some(Token::Keyword));
        assert_eq!(classify("entity.name.function.rust"), Some(Token::Function));
        assert_eq!(classify("stringy"), None);
        assert_eq!(classify("source.rust"), None);
    }

    fn kinds_of(line: &Spans, text: &str) -> Vec<Token> {
        line.iter().filter(|(_, s)| s.contains(text)).map(|(t, _)| *t).collect()
    }

    #[test]
    fn rust_is_highlighted() {
        let lines = highlight("src/main.rs", "// say hi\nfn main() {\n    let s = \"hi\";\n}\n").unwrap();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], vec![(Token::Comment, "// say hi".to_string())]);
        assert_eq!(kinds_of(&lines[1], "main"), vec![Token::Function]);
        assert_eq!(kinds_of(&lines[2], "let"), vec![Token::Keyword]);
        assert!(kinds_of(&lines[2], "hi").contains(&Token::String));
    }

    #[test]
    fn language_from_file_name_and_shebang() {
        assert!(highlight("Makefile", "all:\n\techo hi\n").is_some());
        assert!(highlight("tools/release", "#!/bin/sh\necho hi\n").is_some());
    }

    #[test]
    fn unknown_or_huge_files_are_plain() {
        assert!(highlight("notes.unknown-ext", "hello\n").is_none());
        let big = "x = 1\n".repeat(MAX_BYTES / 4);
        assert!(highlight("big.py", &big).is_none());
    }

    #[test]
    fn line_text_is_preserved() {
        let src = "def f(a, b):\n    return a + b  # sum\n";
        let lines = highlight("m.py", src).unwrap();
        let rebuilt: Vec<String> =
            lines.iter().map(|l| l.iter().map(|(_, s)| s.as_str()).collect()).collect();
        assert_eq!(rebuilt, vec!["def f(a, b):", "    return a + b  # sum"]);
    }
}
