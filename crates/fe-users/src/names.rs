//! Checks on the text that goes into the account files and environments.

/// True for a user or group name: `[a-z][a-z0-9_-]{0,31}`.
pub fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 32
        && bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// True if the text can be the full name of a user: at most 128 bytes, without
/// colons and control characters.
pub fn valid_full_name(text: &str) -> bool {
    text.len() <= 128 && !text.chars().any(|c| c == ':' || c.is_control())
}

/// True if the path can be the shell of a user: absolute, at most 255 bytes,
/// without colons and control characters.
pub fn valid_shell(path: &str) -> bool {
    path.starts_with('/') && path.len() <= 255 && !path.chars().any(|c| c == ':' || c.is_control())
}

/// True if the text is a plausible terminal type for `TERM`. It comes from
/// outside and ends up in the environment of other programs.
pub fn valid_term(term: &str) -> bool {
    let mut bytes = term.bytes();
    (1..=64).contains(&term.len())
        && bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_rule() {
        for good in ["a", "alice", "a1_b-c", "z".repeat(32).as_str()] {
            assert!(valid_name(good), "{good}");
        }
        for bad in [
            "",
            "Alice",
            "1a",
            "_a",
            "-a",
            "a b",
            "a:b",
            "a\n",
            "a.b",
            "a/b",
            "..",
            "é",
            "z".repeat(33).as_str(),
        ] {
            assert!(!valid_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn fields_cannot_break_a_line() {
        assert!(valid_full_name("Ada Lovelace, Countess"));
        assert!(!valid_full_name("a:0:0"));
        assert!(!valid_full_name("a\nroot::0:0"));
        assert!(valid_shell("/bin/sh"));
        assert!(!valid_shell("bin/sh"));
        assert!(!valid_shell("/bin/sh:x"));
        assert!(!valid_shell("/bin/sh\r"));
        assert!(valid_term("xterm-256color"));
        assert!(!valid_term(""));
        assert!(!valid_term("."));
        assert!(!valid_term(".."));
        assert!(!valid_term("-xterm"));
        assert!(!valid_term("../../x"));
        assert!(!valid_term("a b"));
    }
}
