//! Matching for list filters. By default every word of the query must
//! appear in the text (smart case: case-insensitive unless the word has an
//! uppercase letter). A word starting with `~` matches fuzzily: its letters
//! in order, close together. Fuzzy is opt-in because in long texts it finds
//! short words everywhere (`mlx` in `scm/linux`).

const MATCH: i32 = 16;
const CONSECUTIVE: i32 = 12;
const WORD_START: i32 = 10;
const GAP: i32 = 1;
const MAX_GAP_PENALTY: i32 = 8;
/// Skipped characters allowed inside a match, per pattern character.
const MAX_SPREAD: usize = 2;

/// Score `text` against a space-separated query. Every term must match.
/// Returns `None` when something doesn't match; an empty query matches all.
pub fn score(query: &str, text: &str) -> Option<i32> {
    query.split_whitespace().try_fold(0, |acc, term| Some(acc + score_term(term, text)?))
}

/// Whether `text` passes a list filter: every word appears (smart case),
/// `~word` matches fuzzily. Doesn't allocate for ASCII words.
pub fn filter(query: &str, text: &str) -> bool {
    query.split_whitespace().all(|word| match word.strip_prefix('~') {
        Some(fuzzy) if !fuzzy.is_empty() => matches_term(fuzzy, text),
        _ => contains(word, text),
    })
}

/// Smart-case substring test.
pub fn contains(word: &str, text: &str) -> bool {
    if word.chars().any(char::is_uppercase) {
        text.contains(word)
    } else if word.is_ascii() {
        contains_ignore_ascii_case(text.as_bytes(), word.as_bytes())
    } else {
        text.to_lowercase().contains(word)
    }
}

/// ASCII case-insensitive substring test. Scans for the first byte and
/// compares the rest only where it is found: filtering a million-row log is
/// mostly this function.
fn contains_ignore_ascii_case(text: &[u8], word: &[u8]) -> bool {
    let Some((&first, rest)) = word.split_first() else { return true };
    let Some(last) = text.len().checked_sub(word.len()) else { return false };
    let (lower, upper) = (first.to_ascii_lowercase(), first.to_ascii_uppercase());
    let mut from = 0;
    while from <= last {
        let Some(i) = text[from..=last].iter().position(|&b| b == lower || b == upper) else { return false };
        let at = from + i;
        if text[at + 1..at + word.len()].eq_ignore_ascii_case(rest) {
            return true;
        }
        from = at + 1;
    }
    false
}

/// Whether `text` matches the query at all: same rules as `score`, without
/// computing the best score and without allocating. For filtering big lists.
pub fn matches(query: &str, text: &str) -> bool {
    query.split_whitespace().all(|term| matches_term(term, text))
}

fn matches_term(term: &str, text: &str) -> bool {
    let case_sensitive = term.chars().any(char::is_uppercase);
    let fold = |c: char| if case_sensitive { c } else { c.to_lowercase().next().unwrap_or(c) };
    let Some(first) = term.chars().next().map(fold) else { return true };
    let max_spread = term.chars().count() * MAX_SPREAD;
    text.char_indices().filter(|&(_, c)| fold(c) == first).any(|(start, _)| {
        let mut want = term.chars().map(fold).peekable();
        let mut spread = 0;
        for c in text[start..].chars() {
            match want.peek() {
                None => break,
                Some(&w) if w == fold(c) => {
                    want.next();
                }
                Some(_) => {
                    spread += 1;
                    if spread > max_spread {
                        return false;
                    }
                }
            }
        }
        want.peek().is_none()
    })
}

fn is_boundary(prev: Option<char>, c: char) -> bool {
    match prev {
        None => true,
        Some(p) => !p.is_alphanumeric() || (p.is_lowercase() && c.is_uppercase()),
    }
}

fn score_term(term: &str, text: &str) -> Option<i32> {
    let case_sensitive = term.chars().any(char::is_uppercase);
    let fold = |c: char| if case_sensitive { c } else { c.to_lowercase().next().unwrap_or(c) };
    // Cheap rejection first, without allocating: most rows of a big list
    // don't even contain the pattern's characters in order.
    let mut want = term.chars().map(fold).peekable();
    for c in text.chars() {
        if want.peek() == Some(&fold(c)) {
            want.next();
        }
    }
    if want.peek().is_some() {
        return None;
    }
    let pattern: Vec<char> = term.chars().map(fold).collect();
    let text: Vec<char> = text.chars().collect();
    let first = *pattern.first()?;
    // Try every occurrence of the first character, keep the best compact match.
    (0..text.len())
        .filter(|&i| fold(text[i]) == first)
        .filter_map(|i| match_from(&pattern, &text, i, &fold))
        .max()
}

/// Greedy match of `pattern` in `text` starting at `start`. Rejected when the
/// characters are spread too thin to be a meaningful match.
fn match_from(pattern: &[char], text: &[char], start: usize, fold: &impl Fn(char) -> char) -> Option<i32> {
    let max_spread = pattern.len() * MAX_SPREAD;
    let mut score = 0;
    let mut p = 0;
    let mut gap = 0;
    let mut spread = 0;
    for i in start..text.len() {
        if p == pattern.len() {
            break;
        }
        if fold(text[i]) == pattern[p] {
            score += MATCH;
            if p > 0 && gap == 0 {
                score += CONSECUTIVE;
            }
            if is_boundary(i.checked_sub(1).map(|j| text[j]), text[i]) {
                score += WORD_START;
            }
            score -= (gap * GAP).min(MAX_GAP_PENALTY);
            gap = 0;
            p += 1;
        } else if p > 0 {
            gap += 1;
            spread += 1;
            if spread > max_spread {
                return None;
            }
        }
    }
    (p == pattern.len()).then_some(score)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_query_matches_everything() {
        assert_eq!(score("", "anything"), Some(0));
        assert_eq!(score("   ", ""), Some(0));
    }

    #[test]
    fn subsequence_matches() {
        assert!(score("fxbg", "fix the bug").is_some());
        assert!(score("abc", "acb").is_none());
    }

    #[test]
    fn smart_case() {
        assert!(score("readme", "README.md").is_some());
        assert!(score("README", "readme.md").is_none());
        assert!(score("Readme", "Readme.md").is_some());
    }

    #[test]
    fn all_terms_must_match_in_any_order() {
        assert!(score("bug ada", "Ada: fix bug").is_some());
        assert!(score("bug bob", "Ada: fix bug").is_none());
    }

    #[test]
    fn consecutive_and_word_starts_rank_higher() {
        let tight = score("fix", "fix parser").unwrap();
        let loose = score("fix", "f i x").unwrap();
        assert!(tight > loose);
        let start = score("p", "fix parser").unwrap();
        let middle = score("p", "fix upper").unwrap();
        assert!(start > middle);
    }

    #[test]
    fn filters_match_words_not_scattered_letters() {
        let merge = "Merge tag 'keys-next' of git://git.kernel.org/pub/scm/linux/kernel/git/jarkko/linux";
        assert!(!filter("mlx", merge), "letters spread over `scm/linux` are no match");
        assert!(filter("~mlx", merge), "unless asked for fuzzily");
        assert!(filter("mlx5", "net/mlx5e: fix leak"));
        assert!(filter("MLX5 fix", "net/MLX5e: fix leak"), "all words, any order");
        assert!(!filter("Mlx5", "net/mlx5e: fix leak"), "an uppercase letter makes it case-sensitive");
        assert!(filter("fix MLX", "MLX: Fix"), "smart case per word");
        assert!(filter("été", "Un Été chaud") && filter("ÉTÉ", "UN ÉTÉ"));
        assert!(filter("", "anything") && filter("~", "a ~ b"));
    }

    #[test]
    fn contains_agrees_with_a_naive_search() {
        let texts =
            ["", "a", "Fix", "fix the FIXME in fixtures", "aaab", "abababc", "net/MLX5e: é fix", "xfi"];
        let words = ["a", "fix", "fixme", "aab", "ababc", "mlx5e:", "b", "x", "fixtures!", "é"];
        for t in texts {
            for w in words {
                let naive = t.to_lowercase().contains(w);
                assert_eq!(contains(w, t), naive, "word {w:?} in {t:?}");
            }
        }
    }

    #[test]
    fn matches_agrees_with_score() {
        let texts = [
            "fix the bug",
            "Rewrite SPEC.md as rules and make it own",
            "Trim README, move build and release docs",
            "Un été chaud",
            "a1b2c3d fix",
            "",
            "README.md",
        ];
        let queries =
            ["", "fxbg", "release", "été", "ÉTÉ", "a1b2", "bug fix", "readme", "README", "zzz", "r"];
        for t in texts {
            for q in queries {
                assert_eq!(matches(q, t), score(q, t).is_some(), "query {q:?} on {t:?}");
            }
        }
    }

    #[test]
    fn scattered_letters_do_not_match() {
        assert!(score("release", "Rewrite SPEC.md as rules and make it own").is_none());
        assert!(score("release", "Trim README, move build and release docs").is_some());
    }

    #[test]
    fn short_hash_prefix_matches() {
        assert!(score("a1b2", "a1b2c3d fix").is_some());
    }

    #[test]
    fn unicode_is_handled() {
        assert!(score("été", "Un été chaud").is_some());
        assert!(score("ÉTÉ", "été").is_none());
    }
}
