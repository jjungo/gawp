//! Find in text views (diffs, files): smart-case substring matching and
//! match highlighting across styled spans.

use ratatui::style::Style;
use ratatui::text::{Line, Span};

/// Byte ranges of `needle` in `text`. Smart case: case-insensitive (ASCII)
/// unless the needle has an uppercase letter.
pub fn ranges(text: &str, needle: &str) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return vec![];
    }
    let fold = !needle.chars().any(char::is_uppercase);
    // ASCII lowercasing keeps byte offsets valid for the original text.
    let (hay, pat) = if fold {
        (text.to_ascii_lowercase(), needle.to_ascii_lowercase())
    } else {
        (text.to_string(), needle.to_string())
    };
    hay.match_indices(&pat).map(|(i, m)| (i, i + m.len())).collect()
}

pub fn matches(text: &str, needle: &str) -> bool {
    !ranges(text, needle).is_empty()
}

/// `line` with every match of `needle` restyled with `style` (patched over
/// the span's own style), even when a match crosses span boundaries.
pub fn highlight(line: &Line<'static>, needle: &str, style: Style) -> Line<'static> {
    let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    highlight_ranges(line, &ranges(&text, needle), style)
}

/// `line` with the byte ranges `hits` of its text restyled with `style`.
pub fn highlight_ranges(line: &Line<'static>, hits: &[(usize, usize)], style: Style) -> Line<'static> {
    if hits.is_empty() {
        return line.clone();
    }
    let mut out = Vec::new();
    let mut start = 0; // byte offset of the current span in `text`
    for span in &line.spans {
        let content = span.content.as_ref();
        let end = start + content.len();
        // cut points inside this span
        let mut cuts = vec![start, end];
        for &(a, b) in hits {
            cuts.extend([a, b].into_iter().filter(|&c| c > start && c < end));
        }
        cuts.sort_unstable();
        cuts.dedup();
        for w in cuts.windows(2) {
            let (a, b) = (w[0], w[1]);
            let piece = &content[a - start..b - start];
            let hit = hits.iter().any(|&(x, y)| a >= x && b <= y);
            let s = if hit { span.style.patch(style) } else { span.style };
            out.push(Span::styled(piece.to_string(), s));
        }
        start = end;
    }
    Line::from(out).style(line.style)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    #[test]
    fn smart_case_ranges() {
        assert_eq!(ranges("Enum enum ENUM", "enum"), vec![(0, 4), (5, 9), (10, 14)]);
        assert_eq!(ranges("Enum enum ENUM", "Enum"), vec![(0, 4)]);
        assert_eq!(ranges("abc", ""), vec![]);
        assert_eq!(ranges("été Été", "té"), vec![(2, 5), (8, 11)], "byte offsets, é is two bytes");
    }

    fn texts(line: &Line) -> Vec<(String, Style)> {
        line.spans.iter().map(|s| (s.content.to_string(), s.style)).collect()
    }

    #[test]
    fn highlight_splits_spans_and_crosses_boundaries() {
        let kw = Style::new().fg(Color::Magenta);
        let hl = Style::new().bg(Color::Yellow);
        let line = Line::from(vec![Span::styled("fn", kw), Span::raw(" main()")]);
        let got = texts(&highlight(&line, "n ma", hl));
        assert_eq!(
            got,
            vec![
                ("f".into(), kw),
                ("n".into(), kw.patch(hl)),
                (" ma".into(), Style::new().patch(hl)),
                ("in()".into(), Style::new()),
            ]
        );
    }

    #[test]
    fn no_match_keeps_the_line() {
        let line = Line::from("plain text");
        assert_eq!(highlight(&line, "zzz", Style::new()), line);
    }
}
