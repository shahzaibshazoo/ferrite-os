//! Shell patterns for `find -name`, `tar --exclude` and friends: `*`, `?`,
//! `[a-z]`, `[!a-z]`, `[[:digit:]]` and `\x`. `*` and `?` also match `/` and
//! a leading dot, as `find` expects.

use fe_ulib::prelude::*;

fn class_named(name: &str, c: char) -> Option<bool> {
    Some(match name {
        "alpha" => c.is_alphabetic(),
        "digit" => c.is_ascii_digit(),
        "alnum" => c.is_alphanumeric(),
        "space" => c.is_whitespace(),
        "upper" => c.is_uppercase(),
        "lower" => c.is_lowercase(),
        "punct" => c.is_ascii_punctuation(),
        "xdigit" => c.is_ascii_hexdigit(),
        "cntrl" => c.is_control(),
        "blank" => c == ' ' || c == '\t',
        "print" => !c.is_control(),
        "graph" => !c.is_control() && c != ' ',
        _ => return None,
    })
}

/// Match one bracket expression at the start of `p`, which is behind the `[`.
/// Returns whether `c` belongs to it and how much of `p` it took, or `None`
/// if it is not closed and the `[` is an ordinary character.
fn bracket(p: &[char], c: char) -> Option<(bool, usize)> {
    let mut i = 0;
    let negated = matches!(p.first(), Some('!' | '^'));
    if negated {
        i += 1;
    }
    let mut found = false;
    let mut first = true;
    loop {
        let &item = p.get(i)?;
        if item == ']' && !first {
            return Some((found != negated, i + 1));
        }
        first = false;
        if item == '['
            && p.get(i + 1) == Some(&':')
            && let Some(end) = p[i + 2..].windows(2).position(|w| w == [':', ']'])
        {
            let name: String = p[i + 2..i + 2 + end].iter().collect();
            if let Some(yes) = class_named(&name, c) {
                found |= yes;
                i += end + 4;
                continue;
            }
        }
        let low = if item == '\\' && i + 1 < p.len() {
            i += 1;
            p[i]
        } else {
            item
        };
        i += 1;
        if p.get(i) == Some(&'-') && p.get(i + 1).is_some_and(|&h| h != ']') {
            let high = p[i + 1];
            i += 2;
            found |= (low..=high).contains(&c);
        } else {
            found |= low == c;
        }
    }
}

/// A compiled pattern.
#[derive(Clone, Debug)]
pub struct Pattern {
    chars: Vec<char>,
    fold: bool,
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

impl Pattern {
    /// `fold` ignores the difference between upper and lower case.
    pub fn new(pattern: &str, fold: bool) -> Pattern {
        let chars = if fold {
            pattern.chars().map(lower).collect()
        } else {
            pattern.chars().collect()
        };
        Pattern { chars, fold }
    }

    /// Whether the pattern matches the whole text.
    pub fn matches(&self, text: &str) -> bool {
        let text: Vec<char> = if self.fold {
            text.chars().map(lower).collect()
        } else {
            text.chars().collect()
        };
        let p = &self.chars;
        let (mut i, mut t) = (0, 0);
        // Where to go back to when a later part does not fit: only the last
        // star ever has to take more, which keeps this from exploding.
        let mut star: Option<(usize, usize)> = None;
        while t < text.len() {
            let c = text[t];
            let step = match p.get(i) {
                Some('*') => {
                    star = Some((i + 1, t));
                    i += 1;
                    continue;
                }
                Some('?') => Some(1),
                Some('[') => match bracket(&p[i + 1..], c) {
                    Some((true, used)) => Some(used + 1),
                    Some((false, _)) => None,
                    None => (c == '[').then_some(1),
                },
                Some('\\') if i + 1 < p.len() => (p[i + 1] == c).then_some(2),
                Some(&q) => (q == c).then_some(1),
                None => None,
            };
            match (step, star) {
                (Some(n), _) => {
                    i += n;
                    t += 1;
                }
                (None, Some((after, at))) => {
                    i = after;
                    t = at + 1;
                    star = Some((after, t));
                }
                (None, None) => return false,
            }
        }
        p[i..].iter().all(|&c| c == '*')
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(pattern: &str, text: &str) -> bool {
        Pattern::new(pattern, false).matches(text)
    }

    #[test]
    fn shell_patterns() {
        assert!(check("*", ""));
        assert!(check("*", ".hidden"));
        assert!(check("*.rs", "main.rs"));
        assert!(!check("*.rs", "main.rsx"));
        assert!(check("a?c", "abc"));
        assert!(!check("a?c", "ac"));
        assert!(check("a*b*c", "aXbYbZc"));
        assert!(!check("a*b*c", "aXbY"));
        assert!(check("[a-c]x", "bx"));
        assert!(!check("[!a-c]x", "bx"));
        assert!(check("[!a-c]x", "dx"));
        assert!(check("[]]", "]"));
        assert!(check("[[:digit:]]*", "1abc"));
        assert!(!check("[[:digit:]]*", "abc"));
        assert!(check("a\\*", "a*"));
        assert!(!check("a\\*", "ab"));
        assert!(check("[", "["));
        assert!(check("*/b", "./x/b"));
        assert!(Pattern::new("*.TXT", true).matches("a.txt"));
    }

    #[test]
    fn many_stars_stay_fast() {
        let text = "a".repeat(5000);
        assert!(!check("*a*a*a*a*a*a*a*a*b", &text));
    }
}
