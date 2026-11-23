//! Look and feel. Defaults use the terminal's ANSI palette so gawp follows
//! whatever colour scheme the terminal has; every style can be overridden
//! in the `theme` file:
//!
//! ```text
//! # style = [fg] [on bg] [bold] [italic] [underline] [dim] [reverse]
//! # colours: names (red, lightblue, darkgray, reset), #rrggbb, or 0-255
//! selection   = on #3b4252 bold
//! hash        = #b48ead
//! syn_keyword = lightmagenta bold                   # code: syn_comment syn_string …
//! graph       = red green yellow blue magenta cyan   # lane colours
//! border_type = rounded                              # plain rounded double thick
//! layout      = 25 35                                # parent and list column, in %
//! ```

use crate::config;
use crate::highlight::Token;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::BorderType;

macro_rules! styles {
    ($($field:ident = $default:expr;)*) => {
        #[derive(Debug, Clone, PartialEq)]
        pub struct Theme {
            $(pub $field: Style,)*
            /// Colours cycled across graph lanes.
            pub graph: Vec<Color>,
            pub border_type: BorderType,
            /// Width of the parent column, percent of the screen.
            pub parent_width: u16,
            /// Width of the focused list column, percent of the screen.
            pub list_width: u16,
        }

        impl Default for Theme {
            fn default() -> Self {
                Theme {
                    $($field: $default,)*
                    // Calm colours first: lane 0 holds most commits of a linear history.
                    graph: vec![
                        Color::Blue, Color::Cyan, Color::Green, Color::Yellow, Color::Magenta, Color::LightBlue,
                        Color::LightCyan, Color::LightGreen, Color::LightMagenta, Color::Red,
                    ],
                    border_type: BorderType::Rounded,
                    parent_width: 25,
                    list_width: 45,
                }
            }
        }

        impl Theme {
            fn style_mut(&mut self, name: &str) -> Option<&mut Style> {
                match name {
                    $(stringify!($field) => Some(&mut self.$field),)*
                    _ => None,
                }
            }
        }
    };
}

const fn fg(c: Color) -> Style {
    Style::new().fg(c)
}

styles! {
    // chrome
    border = fg(Color::DarkGray);
    border_focus = fg(Color::Blue);
    title = fg(Color::Gray);
    title_focus = fg(Color::Blue).add_modifier(Modifier::BOLD);
    selection = Style::new().bg(Color::Blue).fg(Color::White).add_modifier(Modifier::BOLD);
    selection_dim = Style::new().bg(Color::DarkGray).fg(Color::White);
    header = Style::new();
    header_app = Style::new().fg(Color::Black).bg(Color::Blue).add_modifier(Modifier::BOLD);
    keys = fg(Color::Cyan).add_modifier(Modifier::BOLD);
    hint = fg(Color::DarkGray);
    info = fg(Color::Green);
    error = fg(Color::Red).add_modifier(Modifier::BOLD);
    prompt = fg(Color::Yellow).add_modifier(Modifier::BOLD);
    dim = fg(Color::DarkGray);
    section = fg(Color::Cyan).add_modifier(Modifier::BOLD);
    mark = fg(Color::LightYellow).add_modifier(Modifier::BOLD);
    // commits and refs
    hash = fg(Color::Magenta);
    date = fg(Color::LightCyan);
    author = fg(Color::Green);
    subject = Style::new();
    message = fg(Color::White).add_modifier(Modifier::BOLD);
    head = fg(Color::Green).add_modifier(Modifier::BOLD);
    branch = fg(Color::Yellow).add_modifier(Modifier::BOLD);
    remote = fg(Color::Red);
    tag = fg(Color::LightMagenta).add_modifier(Modifier::BOLD);
    track = fg(Color::Yellow);
    // files
    dir = fg(Color::Blue).add_modifier(Modifier::BOLD);
    file = Style::new();
    added = fg(Color::LightGreen);
    modified = fg(Color::Yellow);
    deleted = fg(Color::LightRed);
    renamed = fg(Color::LightMagenta);
    untracked = fg(Color::Red);
    conflict = fg(Color::Magenta).add_modifier(Modifier::BOLD);
    staged = fg(Color::Green);
    // diffs and blobs
    diff_add = fg(Color::Green);
    diff_del = fg(Color::Red);
    diff_hunk = fg(Color::Cyan);
    diff_meta = fg(Color::Yellow);
    diff_file = Style::new().add_modifier(Modifier::BOLD);
    line_number = fg(Color::DarkGray);
    find_match = Style::new().fg(Color::Black).bg(Color::Yellow);
    // code in file views
    syn_comment = fg(Color::DarkGray).add_modifier(Modifier::ITALIC);
    syn_string = fg(Color::Green);
    syn_keyword = fg(Color::Magenta);
    syn_constant = fg(Color::LightRed);
    syn_function = fg(Color::Blue);
    syn_type = fg(Color::Yellow);
}

impl Theme {
    /// Style for a git status letter (A, M, D, R, …).
    pub fn status(&self, code: char) -> Style {
        match code {
            'A' => self.added,
            'D' => self.deleted,
            'R' | 'C' => self.renamed,
            'U' => self.conflict,
            '?' => self.untracked,
            _ => self.modified,
        }
    }

    pub fn syntax(&self, token: Token) -> Style {
        match token {
            Token::Plain => Style::new(),
            Token::Comment => self.syn_comment,
            Token::String => self.syn_string,
            Token::Keyword => self.syn_keyword,
            Token::Constant => self.syn_constant,
            Token::Function => self.syn_function,
            Token::Type => self.syn_type,
        }
    }

    pub fn lane(&self, column: usize) -> Color {
        self.graph.get(column % self.graph.len().max(1)).copied().unwrap_or(Color::Reset)
    }

    pub fn parse(text: &str) -> (Self, Vec<String>) {
        let mut theme = Theme::default();
        let mut warnings = Vec::new();
        for line in config::lines(text) {
            let line = match line {
                Ok(l) => l,
                Err(e) => {
                    warnings.push(format!("theme: {e}"));
                    continue;
                }
            };
            if let Err(e) = theme.set(line.key, line.value) {
                warnings.push(format!("theme: line {}: {e}", line.number));
            }
        }
        (theme, warnings)
    }

    pub fn load() -> (Self, Vec<String>) {
        config::read("theme").map_or_else(|| (Theme::default(), vec![]), |t| Theme::parse(&t))
    }

    fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        match key {
            "graph" => {
                let colors = value.split_whitespace().map(parse_color).collect::<Result<Vec<_>, _>>()?;
                if colors.is_empty() {
                    return Err("graph needs at least one colour".into());
                }
                self.graph = colors;
            }
            "border_type" => {
                self.border_type = match value {
                    "plain" => BorderType::Plain,
                    "rounded" => BorderType::Rounded,
                    "double" => BorderType::Double,
                    "thick" => BorderType::Thick,
                    _ => return Err(format!("unknown border type `{value}`")),
                }
            }
            "layout" => {
                let n: Vec<u16> = value.split_whitespace().filter_map(|n| n.parse().ok()).collect();
                match n[..] {
                    [p, l] if p + l < 95 && p >= 5 && l >= 5 => (self.parent_width, self.list_width) = (p, l),
                    _ => return Err("layout needs two percentages (parent list), summing below 95".into()),
                }
            }
            name => {
                *self.style_mut(name).ok_or_else(|| format!("unknown style `{name}`"))? = parse_style(value)?
            }
        }
        Ok(())
    }
}

/// `[fg] [on bg] [modifiers…]`
pub fn parse_style(spec: &str) -> Result<Style, String> {
    let mut style = Style::new();
    let mut words = spec.split_whitespace();
    while let Some(w) = words.next() {
        let modifier = match w {
            "bold" => Modifier::BOLD,
            "italic" => Modifier::ITALIC,
            "underline" => Modifier::UNDERLINED,
            "dim" => Modifier::DIM,
            "reverse" => Modifier::REVERSED,
            "on" => {
                let c = words.next().ok_or("`on` needs a colour")?;
                style = style.bg(parse_color(c)?);
                continue;
            }
            c => {
                style = style.fg(parse_color(c)?);
                continue;
            }
        };
        style = style.add_modifier(modifier);
    }
    Ok(style)
}

pub fn parse_color(s: &str) -> Result<Color, String> {
    if let Some(hex) = s.strip_prefix('#') {
        let rgb = u32::from_str_radix(hex, 16).ok().filter(|_| hex.len() == 6);
        return rgb
            .map(|v| Color::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
            .ok_or_else(|| format!("bad hex colour `{s}`"));
    }
    if let Ok(i) = s.parse::<u8>() {
        return Ok(Color::Indexed(i));
    }
    let c = match s.to_ascii_lowercase().replace(['_', '-'], "").as_str() {
        "reset" | "default" => Color::Reset,
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" => Color::Magenta,
        "cyan" => Color::Cyan,
        "gray" | "grey" => Color::Gray,
        "darkgray" | "darkgrey" => Color::DarkGray,
        "lightred" => Color::LightRed,
        "lightgreen" => Color::LightGreen,
        "lightyellow" => Color::LightYellow,
        "lightblue" => Color::LightBlue,
        "lightmagenta" => Color::LightMagenta,
        "lightcyan" => Color::LightCyan,
        "white" => Color::White,
        _ => return Err(format!("unknown colour `{s}`")),
    };
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_parse() {
        assert_eq!(parse_color("#3b4252"), Ok(Color::Rgb(0x3b, 0x42, 0x52)));
        assert_eq!(parse_color("238"), Ok(Color::Indexed(238)));
        assert_eq!(parse_color("Light_Blue"), Ok(Color::LightBlue));
        assert_eq!(parse_color("dark-grey"), Ok(Color::DarkGray));
        assert!(parse_color("#12345").is_err());
        assert!(parse_color("#gggggg").is_err());
        assert!(parse_color("chartreuse").is_err());
    }

    #[test]
    fn styles_parse() {
        let s = parse_style("yellow on #000000 bold italic").unwrap();
        assert_eq!(
            s,
            Style::new()
                .fg(Color::Yellow)
                .bg(Color::Rgb(0, 0, 0))
                .add_modifier(Modifier::BOLD | Modifier::ITALIC)
        );
        assert_eq!(parse_style("on blue").unwrap(), Style::new().bg(Color::Blue));
        assert_eq!(parse_style("").unwrap(), Style::new());
        assert!(parse_style("on").is_err());
    }

    #[test]
    fn theme_file_overrides_fields() {
        let (t, warn) = Theme::parse(
            "hash = #b48ead\nselection = on 238 bold\ngraph = red blue\nborder_type = double\nlayout = 20 40",
        );
        assert!(warn.is_empty(), "{warn:?}");
        assert_eq!(t.hash, Style::new().fg(Color::Rgb(0xb4, 0x8e, 0xad)));
        assert_eq!(t.selection, Style::new().bg(Color::Indexed(238)).add_modifier(Modifier::BOLD));
        assert_eq!(t.graph, vec![Color::Red, Color::Blue]);
        assert_eq!(t.lane(3), Color::Blue);
        assert_eq!(t.border_type, BorderType::Double);
        assert_eq!((t.parent_width, t.list_width), (20, 40));
    }

    #[test]
    fn theme_errors_are_reported_and_ignored() {
        let (t, warn) = Theme::parse("hsah = red\nhash = nope\nlayout = 90 9\ngraph =");
        assert_eq!(warn.len(), 4);
        assert_eq!(t, Theme::default());
    }
}
