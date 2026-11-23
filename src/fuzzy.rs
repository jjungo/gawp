//! Small fuzzy matcher: smart-case subsequence matching with a score that
//! favours word starts and consecutive runs.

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

fn is_boundary(prev: Option<char>, c: char) -> bool {
    match prev {
        None => true,
        Some(p) => !p.is_alphanumeric() || (p.is_lowercase() && c.is_uppercase()),
    }
}

fn score_term(term: &str, text: &str) -> Option<i32> {
    let case_sensitive = term.chars().any(char::is_uppercase);
    let fold = |c: char| if case_sensitive { c } else { c.to_lowercase().next().unwrap_or(c) };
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
