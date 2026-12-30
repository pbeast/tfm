//! File masks: `*` and `?`, lists separated by `,` or `;`, and exclusions after `|`.

use unicode_normalization::UnicodeNormalization;

/// Folds case and Unicode composition, so that a typed "é" matches a decomposed name.
pub fn fold(s: &str) -> String {
    s.nfc().collect::<String>().to_lowercase()
}

/// Whether a name fits a pattern with `*` and `?`, where capitals matter.
pub fn matches(pattern: &str, name: &str) -> bool {
    matches_folded(pattern, name)
}

/// Matches an already folded name against an already folded pattern.
fn matches_folded(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let (mut pi, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ni));
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if let Some((sp, sn)) = star {
            pi = sp + 1;
            ni = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// What to do with the files a mask matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskMode {
    Select,
    Deselect,
    Invert,
}

impl MaskMode {
    pub fn next(self) -> MaskMode {
        match self {
            MaskMode::Select => MaskMode::Deselect,
            MaskMode::Deselect => MaskMode::Invert,
            MaskMode::Invert => MaskMode::Select,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            MaskMode::Select => "Select",
            MaskMode::Deselect => "Deselect",
            MaskMode::Invert => "Invert selection",
        }
    }
}

/// A parsed mask such as `*.rs,*.toml|test*`.
#[derive(Debug, Clone)]
pub struct Mask {
    include: Vec<String>,
    exclude: Vec<String>,
}

impl Mask {
    /// Returns `None` when the text contains no pattern.
    pub fn parse(text: &str) -> Option<Mask> {
        let list = |s: &str| -> Vec<String> {
            s.split([',', ';'])
                .map(str::trim)
                .filter(|p| !p.is_empty())
                // As in FAR and DOS, `*.*` means every file, with or without a dot.
                .map(|p| if p == "*.*" { "*".into() } else { fold(p) })
                .collect()
        };
        let (include, exclude) = text.split_once('|').unwrap_or((text, ""));
        let (mut include, exclude) = (list(include), list(exclude));
        if include.is_empty() {
            if exclude.is_empty() {
                return None;
            }
            include.push("*".into());
        }
        Some(Mask { include, exclude })
    }

    pub fn matches(&self, name: &str) -> bool {
        let name = fold(name);
        self.include.iter().any(|p| matches_folded(p, &name))
            && !self.exclude.iter().any(|p| matches_folded(p, &name))
    }
}

/// Quick find: the name starts with the typed text, which may contain wildcards.
pub fn quick_match(typed: &str, name: &str) -> bool {
    matches_folded(&format!("{}*", fold(typed)), &fold(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(mask: &str, name: &str) -> bool {
        Mask::parse(mask).unwrap().matches(name)
    }

    #[test]
    fn wildcards() {
        assert!(m("*.rs", "main.RS"));
        assert!(!m("*.rs", "main.rst"));
        assert!(m("a?c*", "abcdef"));
        assert!(m("*a*b", "xxayyab"));
        assert!(m("*.*", "Makefile"));
        assert!(!m("?", ""));
    }

    #[test]
    fn lists_and_exclusions() {
        assert!(m("*.rs, *.toml", "Cargo.toml"));
        assert!(!m("*.rs|test*", "test_a.rs"));
        assert!(m("|*.o", "a.c"));
        assert!(Mask::parse(" , ").is_none());
    }

    #[test]
    fn quick_find_ignores_case_and_composition() {
        assert!(quick_match("re", "README.md"));
        assert!(quick_match("*me", "README.md"));
        assert!(!quick_match("me", "README.md"));
        assert!(quick_match("\u{e9}t", "e\u{301}te\u{301}.txt"));
    }
}
