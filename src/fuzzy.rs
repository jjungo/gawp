//! Small fuzzy matcher: smart-case subsequence matching with a score that
//! favours word starts and consecutive runs.

const MATCH: i32 = 16;
const CONSECUTIVE: i32 = 12;
const WORD_START: i32 = 10;
const GAP: i32 = 1;
const MAX_GAP_PENALTY: i32 = 8;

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
    let eq = |a: char, b: char| {
        if case_sensitive { a == b } else { a.to_lowercase().eq(b.to_lowercase()) }
    };

    let mut pattern = term.chars().peekable();
    let mut score = 0;
    let mut prev: Option<char> = None;
    let mut last_match = false;
    let mut gap = 0;
    for c in text.chars() {
        let Some(&p) = pattern.peek() else { break };
        if eq(p, c) {
            score += MATCH;
            if last_match {
                score += CONSECUTIVE;
            }
            if is_boundary(prev, c) {
                score += WORD_START;
            }
            score -= (gap * GAP).min(MAX_GAP_PENALTY);
            gap = 0;
            last_match = true;
            pattern.next();
        } else {
            last_match = false;
            gap += 1;
        }
        prev = Some(c);
    }
    pattern.peek().is_none().then_some(score)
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
    fn short_hash_prefix_matches() {
        assert!(score("a1b2", "a1b2c3d fix").is_some());
    }

    #[test]
    fn unicode_is_handled() {
        assert!(score("été", "Un été chaud").is_some());
        assert!(score("ÉTÉ", "été").is_none());
    }
}
