//! Matching a few typed letters against names, for launchers and pickers.
//!
//! The letters have to appear in order. Matches at the start of words and
//! runs of neighbouring letters score higher, gaps cost something. Words of the
//! pattern, separated by spaces, may appear in any order.

use alloc::vec;
use alloc::vec::Vec;

/// Longest word and candidate that get the best possible placement. Longer
/// input is matched greedily.
const MAX_WORD: usize = 64;
const MAX_CANDIDATE: usize = 1024;

const MATCH: i32 = 16;
const BONUS_START: i32 = 12;
const BONUS_WORD: i32 = 8;
const BONUS_NEXT: i32 = 9;
const GAP_OPEN: i32 = 3;
const GAP_MORE: i32 = 1;
const NONE: i32 = i32::MIN / 2;

/// A successful match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FuzzyMatch {
    /// Higher is better. Only scores for the same pattern can be compared.
    pub score: i32,
    /// Byte offsets in the candidate of the characters that matched, rising.
    pub positions: Vec<usize>,
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn bonus(previous: Option<char>, c: char) -> i32 {
    match previous {
        None => BONUS_START,
        Some(p) if !p.is_alphanumeric() && c.is_alphanumeric() => BONUS_WORD,
        Some(p) if p.is_lowercase() && c.is_uppercase() => BONUS_WORD,
        Some(p) if !p.is_numeric() && c.is_numeric() => BONUS_WORD / 2,
        _ => 0,
    }
}

struct Candidate {
    chars: Vec<char>,
    folded: Vec<char>,
    bonus: Vec<i32>,
    offsets: Vec<usize>,
}

impl Candidate {
    fn new(text: &str) -> Candidate {
        let mut previous = None;
        let mut out = Candidate {
            chars: Vec::new(),
            folded: Vec::new(),
            bonus: Vec::new(),
            offsets: Vec::new(),
        };
        for (i, c) in text.char_indices() {
            out.chars.push(c);
            out.folded.push(lower(c));
            out.bonus.push(bonus(previous, c));
            out.offsets.push(i);
            previous = Some(c);
        }
        out
    }

    fn value(&self, want: char, j: usize) -> i32 {
        MATCH + self.bonus[j] + i32::from(self.chars[j] == want)
    }

    /// The best placement of one word: its score and character indices.
    fn best(&self, word: &[char]) -> Option<(i32, Vec<usize>)> {
        let n = self.chars.len();
        let m = word.len();
        let folded: Vec<char> = word.iter().map(|&c| lower(c)).collect();
        // A quick check that the letters are there at all.
        let mut greedy = Vec::with_capacity(m);
        let mut from = 0;
        for &c in &folded {
            let at = from + self.folded[from..].iter().position(|&x| x == c)?;
            greedy.push(at);
            from = at + 1;
        }
        if m > MAX_WORD || n > MAX_CANDIDATE {
            return Some((self.score(word, &greedy), greedy));
        }
        // score[j]: best total with the current letter placed at j.
        let mut score = vec![NONE; n];
        let mut parent = vec![0u16; m * n];
        for (i, &want) in word.iter().enumerate() {
            let mut next = vec![NONE; n];
            // Best earlier placement that leaves a gap, less what the gap costs.
            let mut gapped = NONE;
            let mut gapped_from = 0;
            for j in 0..n {
                if i > 0 && j >= 2 {
                    gapped -= GAP_MORE;
                    let open = score[j - 2] - GAP_OPEN;
                    if open > gapped {
                        gapped = open;
                        gapped_from = j - 2;
                    }
                }
                if self.folded[j] != folded[i] {
                    continue;
                }
                let value = self.value(want, j);
                if i == 0 {
                    next[j] = value - (j.min(5) as i32);
                    continue;
                }
                let mut best = gapped;
                let mut from = gapped_from;
                if j > 0 && score[j - 1] > NONE {
                    let run = score[j - 1] + (BONUS_NEXT - self.bonus[j]).max(0);
                    if run >= best {
                        best = run;
                        from = j - 1;
                    }
                }
                if best > NONE / 2 {
                    next[j] = best + value;
                    parent[i * n + j] = from as u16;
                }
            }
            score = next;
        }
        let (mut j, &total) = score
            .iter()
            .enumerate()
            .max_by_key(|&(j, &s)| (s, core::cmp::Reverse(j)))?;
        let mut positions = vec![0; m];
        for i in (0..m).rev() {
            positions[i] = j;
            if i > 0 {
                j = usize::from(parent[i * n + j]);
            }
        }
        Some((total, positions))
    }

    fn score(&self, word: &[char], positions: &[usize]) -> i32 {
        let mut total = 0;
        let mut last: Option<usize> = None;
        for (&want, &j) in word.iter().zip(positions) {
            total += self.value(want, j);
            match last {
                None => total -= j.min(5) as i32,
                Some(l) if l + 1 == j => total += (BONUS_NEXT - self.bonus[j]).max(0),
                Some(l) => {
                    let gap = (j - l - 2).min(1000) as i32;
                    total -= GAP_OPEN + GAP_MORE * gap;
                }
            }
            last = Some(j);
        }
        total
    }
}

/// Matches a pattern against a candidate. `None` when it does not match. An
/// empty pattern matches everything with score 0.
pub fn fuzzy_match(pattern: &str, candidate: &str) -> Option<FuzzyMatch> {
    let text = Candidate::new(candidate);
    let mut score = 0i32;
    let mut matched = Vec::new();
    for word in pattern.split_whitespace() {
        let word: Vec<char> = word.chars().collect();
        if word.len() > text.chars.len() {
            return None;
        }
        let (s, positions) = text.best(&word)?;
        score = score.saturating_add(s);
        matched.extend(positions);
    }
    matched.sort_unstable();
    matched.dedup();
    if !matched.is_empty() {
        // Among equal matches the shorter name is the better one.
        score = score.saturating_sub((text.chars.len() / 8).min(8) as i32);
    }
    Some(FuzzyMatch {
        score,
        positions: matched.into_iter().map(|j| text.offsets[j]).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;

    fn score(pattern: &str, candidate: &str) -> i32 {
        fuzzy_match(pattern, candidate).unwrap().score
    }

    fn marked(pattern: &str, candidate: &str) -> String {
        let m = fuzzy_match(pattern, candidate).unwrap();
        candidate
            .char_indices()
            .map(|(i, c)| {
                if m.positions.contains(&i) {
                    c.to_ascii_uppercase()
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect()
    }

    #[test]
    fn letters_in_order() {
        assert!(fuzzy_match("abc", "a-b-c").is_some());
        assert!(fuzzy_match("abc", "acb").is_none());
        assert!(fuzzy_match("abcd", "abc").is_none());
        assert_eq!(
            fuzzy_match("", "anything"),
            Some(FuzzyMatch {
                score: 0,
                positions: Vec::new()
            })
        );
    }

    #[test]
    fn picks_the_best_placement() {
        assert_eq!(marked("term", "the terminal"), "the TERMinal");
        assert_eq!(marked("fm", "file manager"), "File Manager");
        assert_eq!(marked("te", "text editor"), "TExt editor");
        assert_eq!(marked("ed", "text editor"), "text EDitor");
        assert_eq!(marked("gc", "gameCenter"), "GameCenter");
        assert_eq!(marked("set", "system settings"), "system SETtings");
    }

    #[test]
    fn ranking() {
        assert!(score("term", "Terminal") > score("term", "Text editor manual"));
        assert!(score("fm", "File manager") > score("fm", "Confirm"));
        assert!(score("cal", "Calculator") > score("cal", "Local files"));
        assert!(score("set", "Settings") > score("set", "Reset"));
        assert!(score("calc", "calc") > score("calc", "calculator and more tools"));
        assert!(score("Set", "Set") > score("Set", "set"));
    }

    #[test]
    fn several_words_in_any_order() {
        assert_eq!(marked("edit text", "text editor"), "TEXT EDITor");
        assert!(fuzzy_match("edit paint", "text editor").is_none());
    }

    #[test]
    fn positions_are_byte_offsets() {
        let m = fuzzy_match("ñu", "año nuevo").unwrap();
        for p in &m.positions {
            assert!("año nuevo".is_char_boundary(*p));
        }
        assert_eq!(fuzzy_match("o", "éo").unwrap().positions, [2]);
    }

    #[test]
    fn long_input_is_handled() {
        let long = "ab".repeat(100_000);
        let m = fuzzy_match("aaab", &long).unwrap();
        assert_eq!(m.positions, [0, 2, 4, 5]);
        assert!(fuzzy_match(&"a".repeat(100), &long).is_some());
    }

    #[test]
    fn repeated_negative_words_do_not_underflow() {
        let candidate = alloc::format!("a{}b", "x".repeat(200));
        let pattern = "ab ".repeat(100);
        let m = fuzzy_match(&pattern, &candidate).expect("match");
        assert!(m.score <= 0);
    }
}
