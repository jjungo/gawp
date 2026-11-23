//! Which editor opens files.

/// Pick the editor command: `$GIT_EDITOR`, then git's `core.editor`, then
/// `$VISUAL`, then `$EDITOR`, then `vi`. Empty values are skipped.
pub fn resolve(env: impl Fn(&str) -> Option<String>, core_editor: Option<String>) -> String {
    let set = |v: Option<String>| v.filter(|s| !s.trim().is_empty());
    set(env("GIT_EDITOR"))
        .or_else(|| set(core_editor))
        .or_else(|| set(env("VISUAL")))
        .or_else(|| set(env("EDITOR")))
        .unwrap_or_else(|| "vi".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn git_editor_wins() {
        let vars = [("GIT_EDITOR", "hx"), ("VISUAL", "code -w"), ("EDITOR", "nano")];
        assert_eq!(resolve(env(&vars), Some("nvim".into())), "hx");
    }

    #[test]
    fn core_editor_beats_visual_and_editor() {
        let vars = [("VISUAL", "code -w"), ("EDITOR", "subl -w")];
        assert_eq!(resolve(env(&vars), Some("nvim".into())), "nvim");
    }

    #[test]
    fn visual_then_editor_then_vi() {
        assert_eq!(resolve(env(&[("VISUAL", "code -w"), ("EDITOR", "nano")]), None), "code -w");
        assert_eq!(resolve(env(&[("EDITOR", "subl -w")]), None), "subl -w");
        assert_eq!(resolve(env(&[]), None), "vi");
    }

    #[test]
    fn empty_values_are_skipped() {
        let vars = [("GIT_EDITOR", ""), ("VISUAL", "  "), ("EDITOR", "nano")];
        assert_eq!(resolve(env(&vars), Some(String::new())), "nano");
    }
}
