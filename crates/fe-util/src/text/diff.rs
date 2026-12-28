//! Differences between two sequences, by the algorithm of Eugene Myers, and
//! the unified format that `patch` reads.
//!
//! The result is the smallest possible one for two sides that differ in up to
//! a few hundred places, and in a few thousand when together they are shorter
//! than some ten thousand items. Past that point the search gives up on
//! minimality, so that the time grows about as the length of the input does.
//! Memory grows with the length of the input only.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write;
use core::ops::Range;

/// Edits from each end after which one search settles for the best path so
/// far. The time is about the length of the input times this, so long input
/// gets less of it.
fn cost_limit(length: usize) -> isize {
    const WORK: usize = 1 << 26;
    (WORK / length.max(1)).clamp(256, 2048) as isize
}

/// What happened to a stretch of items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    /// Present on both sides.
    Equal,
    /// Only in the old sequence.
    Delete,
    /// Only in the new sequence.
    Insert,
}

/// One stretch of a difference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// What happened.
    pub tag: Tag,
    /// The items of the old sequence, empty for an insertion.
    pub old: Range<usize>,
    /// The items of the new sequence, empty for a deletion.
    pub new: Range<usize>,
}

/// Unreached diagonal.
const NONE: isize = -1;

/// One step of the search from one end: the furthest point on diagonal `k`
/// after `d` edits, before following equal items.
fn advance(v: &[isize], at: usize, k: isize, d: isize, n: isize, m: isize) -> isize {
    if d == 0 {
        return 0;
    }
    let mut x = NONE;
    // From diagonal k+1 by taking an item of the second side.
    if k != d && v[at + 1] != NONE && v[at + 1] - (k + 1) < m {
        x = v[at + 1];
    }
    // From diagonal k-1 by taking an item of the first side.
    if k != -d && v[at - 1] != NONE && v[at - 1] < n {
        x = x.max(v[at - 1] + 1);
    }
    x
}

/// A point on a shortest path, about half way. Both sides are non empty and
/// differ at both ends, so the point cuts the problem into two smaller ones.
fn middle<T: PartialEq>(a: &[T], b: &[T], limit: isize) -> (usize, usize) {
    let n = a.len() as isize;
    let m = b.len() as isize;
    let delta = n - m;
    let odd = delta & 1 != 0;
    let max = ((n + m + 1) / 2).min(limit);
    let zero = max + 1;
    let mut forward = vec![NONE; (2 * max + 3) as usize];
    let mut backward = vec![NONE; (2 * max + 3) as usize];
    let index = |k: isize| (zero + k) as usize;
    let mut best = (0, 0);
    for d in 0..=max {
        for k in (-d..=d).step_by(2) {
            let mut x = advance(&forward, index(k), k, d, n, m);
            if x == NONE || x - k < 0 || x - k > m || x > n {
                forward[index(k)] = NONE;
                continue;
            }
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            forward[index(k)] = x;
            if x + y > best.0 + best.1 {
                best = (x, y);
            }
            let other = delta - k;
            if odd
                && other.abs() < d
                && backward[index(other)] != NONE
                && x + backward[index(other)] >= n
            {
                return (x as usize, y as usize);
            }
        }
        for k in (-d..=d).step_by(2) {
            let mut x = advance(&backward, index(k), k, d, n, m);
            if x == NONE || x - k < 0 || x - k > m || x > n {
                backward[index(k)] = NONE;
                continue;
            }
            let mut y = x - k;
            while x < n && y < m && a[(n - 1 - x) as usize] == b[(m - 1 - y) as usize] {
                x += 1;
                y += 1;
            }
            backward[index(k)] = x;
            let other = delta - k;
            if !odd
                && other.abs() <= d
                && forward[index(other)] != NONE
                && forward[index(other)] + x >= n
            {
                return ((n - x) as usize, (m - y) as usize);
            }
        }
    }
    // Too different: cut at the point that got furthest.
    (best.0 as usize, best.1 as usize)
}

/// A part of the problem that is still to be done.
enum Work {
    /// Compare these stretches of the two sides.
    Compare(Range<usize>, Range<usize>),
    /// This many equal items start here.
    Same(usize, usize, usize),
}

/// Appends the pairs of equal items, in order. The parts to do are kept in a
/// list, because a long input has too many of them for the call stack.
fn matches<T: PartialEq>(a: &[T], b: &[T], limit: isize, out: &mut Vec<(usize, usize)>) {
    let mut work = vec![Work::Compare(0..a.len(), 0..b.len())];
    while let Some(next) = work.pop() {
        let (old, new) = match next {
            Work::Compare(old, new) => (old, new),
            Work::Same(x, y, count) => {
                out.extend((0..count).map(|i| (x + i, y + i)));
                continue;
            }
        };
        let (at_a, at_b) = (old.start, new.start);
        let (a, b) = (&a[old], &b[new]);
        let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
        out.extend((0..prefix).map(|i| (at_a + i, at_b + i)));
        let (a, b) = (&a[prefix..], &b[prefix..]);
        let (at_a, at_b) = (at_a + prefix, at_b + prefix);
        let suffix = a
            .iter()
            .rev()
            .zip(b.iter().rev())
            .take_while(|(x, y)| x == y)
            .count();
        let (a, b) = (&a[..a.len() - suffix], &b[..b.len() - suffix]);
        // The list is read from its end, so what comes last goes in first.
        work.push(Work::Same(at_a + a.len(), at_b + b.len(), suffix));
        if !a.is_empty() && !b.is_empty() {
            let (x, y) = middle(a, b, limit);
            // A cut at a corner would not make the problem smaller.
            if (x, y) != (0, 0) && (x, y) != (a.len(), b.len()) {
                work.push(Work::Compare(
                    at_a + x..at_a + a.len(),
                    at_b + y..at_b + b.len(),
                ));
                work.push(Work::Compare(at_a..at_a + x, at_b..at_b + y));
            }
        }
    }
}

fn changes(pairs: &[(usize, usize)], old_len: usize, new_len: usize) -> Vec<Change> {
    let mut out: Vec<Change> = Vec::new();
    let (mut x, mut y) = (0, 0);
    let gap = |out: &mut Vec<Change>, x: usize, y: usize, to_x: usize, to_y: usize| {
        if to_x > x {
            out.push(Change {
                tag: Tag::Delete,
                old: x..to_x,
                new: y..y,
            });
        }
        if to_y > y {
            out.push(Change {
                tag: Tag::Insert,
                old: to_x..to_x,
                new: y..to_y,
            });
        }
    };
    for &(i, j) in pairs {
        gap(&mut out, x, y, i, j);
        match out.last_mut() {
            Some(last) if last.tag == Tag::Equal && last.old.end == i && last.new.end == j => {
                last.old.end += 1;
                last.new.end += 1;
            }
            _ => out.push(Change {
                tag: Tag::Equal,
                old: i..i + 1,
                new: j..j + 1,
            }),
        }
        (x, y) = (i + 1, j + 1);
    }
    gap(&mut out, x, y, old_len, new_len);
    out
}

/// Compares two sequences. The changes cover both of them from start to end,
/// and a deletion comes before the insertion at the same place.
pub fn diff<T: Ord>(old: &[T], new: &[T]) -> Vec<Change> {
    // Numbers are quicker to compare than lines.
    let mut ids: BTreeMap<&T, usize> = BTreeMap::new();
    let mut number = |item| {
        let next = ids.len();
        *ids.entry(item).or_insert(next)
    };
    let a: Vec<usize> = old.iter().map(&mut number).collect();
    let b: Vec<usize> = new.iter().map(&mut number).collect();

    // An item that the other side does not have at all cannot be part of any
    // match. Leaving those out keeps the search short and changes nothing else.
    let mut in_a = vec![false; ids.len()];
    let mut in_b = vec![false; ids.len()];
    a.iter().for_each(|&i| in_a[i] = true);
    b.iter().for_each(|&i| in_b[i] = true);
    let kept_a: Vec<usize> = (0..a.len()).filter(|&i| in_b[a[i]]).collect();
    let kept_b: Vec<usize> = (0..b.len()).filter(|&i| in_a[b[i]]).collect();
    let short_a: Vec<usize> = kept_a.iter().map(|&i| a[i]).collect();
    let short_b: Vec<usize> = kept_b.iter().map(|&i| b[i]).collect();

    let mut pairs = Vec::new();
    let limit = cost_limit(short_a.len() + short_b.len());
    matches(&short_a, &short_b, limit, &mut pairs);
    for pair in &mut pairs {
        *pair = (kept_a[pair.0], kept_b[pair.1]);
    }
    changes(&pairs, old.len(), new.len())
}

/// The lines of a text, each with its newline. The last may have none.
pub fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// `start,length` of a hunk header.
fn span(out: &mut String, range: &Range<usize>) {
    let length = range.end - range.start;
    // An empty range is named by the line before it.
    let start = range.start + usize::from(length > 0);
    // Writing into a String cannot fail.
    let _ = if length == 1 {
        write!(out, "{start}")
    } else {
        write!(out, "{start},{length}")
    };
}

fn put(out: &mut String, mark: char, line: &str) {
    out.push(mark);
    out.push_str(line);
    if !line.ends_with('\n') {
        out.push_str("\n\\ No newline at end of file\n");
    }
}

/// A unified diff of two texts with `context` unchanged lines around each
/// change. Empty when the texts are the same.
pub fn unified(old: &str, new: &str, old_name: &str, new_name: &str, context: usize) -> String {
    let a = lines(old);
    let b = lines(new);
    let all = diff(&a, &b);
    let mut out = String::new();
    let edits: Vec<usize> = (0..all.len())
        .filter(|&i| all[i].tag != Tag::Equal)
        .collect();
    if edits.is_empty() {
        return out;
    }
    let _ = write!(out, "--- {old_name}\n+++ {new_name}\n");
    let mut next = 0;
    while next < edits.len() {
        // Changes that are close enough share a hunk.
        let first = edits[next];
        let mut last = first;
        next += 1;
        while next < edits.len() {
            let between: usize = all[last + 1..edits[next]].iter().map(|c| c.old.len()).sum();
            if between > context.saturating_mul(2) {
                break;
            }
            last = edits[next];
            next += 1;
        }
        let (start, end) = (&all[first], &all[last]);
        // Unchanged lines are the same on both sides, so one count serves both.
        let before = first
            .checked_sub(1)
            .map_or(0, |i| all[i].old.len().min(context));
        let after = all.get(last + 1).map_or(0, |c| c.old.len().min(context));
        let old_range = start.old.start - before..end.old.end + after;
        let new_range = start.new.start - before..end.new.end + after;
        out.push_str("@@ -");
        span(&mut out, &old_range);
        out.push_str(" +");
        span(&mut out, &new_range);
        out.push_str(" @@\n");
        for line in &a[old_range.start..start.old.start] {
            put(&mut out, ' ', line);
        }
        for change in &all[first..=last] {
            match change.tag {
                Tag::Equal => a[change.old.clone()]
                    .iter()
                    .for_each(|l| put(&mut out, ' ', l)),
                Tag::Delete => a[change.old.clone()]
                    .iter()
                    .for_each(|l| put(&mut out, '-', l)),
                Tag::Insert => b[change.new.clone()]
                    .iter()
                    .for_each(|l| put(&mut out, '+', l)),
            }
        }
        for line in &a[end.old.end..old_range.end] {
            put(&mut out, ' ', line);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks that the changes rebuild both sides and returns the edit count.
    fn check(a: &[u8], b: &[u8]) -> usize {
        let all = diff(a, b);
        let (mut x, mut y, mut edits) = (0, 0, 0);
        for c in &all {
            assert_eq!((c.old.start, c.new.start), (x, y), "{a:?} {b:?}");
            match c.tag {
                Tag::Equal => assert_eq!(a[c.old.clone()], b[c.new.clone()]),
                Tag::Delete => assert!(c.new.is_empty() && !c.old.is_empty()),
                Tag::Insert => assert!(c.old.is_empty() && !c.new.is_empty()),
            }
            if c.tag != Tag::Equal {
                edits += c.old.len() + c.new.len();
            }
            (x, y) = (c.old.end, c.new.end);
        }
        assert_eq!((x, y), (a.len(), b.len()));
        edits
    }

    /// Edit distance by the table method, as a reference.
    fn shortest(a: &[u8], b: &[u8]) -> usize {
        let mut row = vec![0usize; b.len() + 1];
        for x in a {
            let mut diagonal = 0;
            for (j, y) in b.iter().enumerate() {
                let up = row[j + 1];
                row[j + 1] = if x == y { diagonal + 1 } else { up.max(row[j]) };
                diagonal = up;
            }
        }
        a.len() + b.len() - 2 * row[b.len()]
    }

    fn random(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    #[test]
    fn always_shortest() {
        let mut state = 0x1234_5678_9abc_def0;
        for round in 0..4000 {
            let alphabet = 1 + random(&mut state) % 6;
            let mut side = || -> Vec<u8> {
                let len = random(&mut state) % (1 + round % 60);
                (0..len)
                    .map(|_| (random(&mut state) % alphabet) as u8)
                    .collect()
            };
            let (a, b) = (side(), side());
            assert_eq!(check(&a, &b), shortest(&a, &b), "{a:?} {b:?}");
        }
    }

    #[test]
    fn very_different_input_finishes() {
        let mut state = 7;
        let mut side =
            |len: usize| -> Vec<u8> { (0..len).map(|_| (random(&mut state) % 4) as u8).collect() };
        let (a, b) = (side(20_000), side(20_000));
        let edits = check(&a, &b);
        assert!(edits < 30_000, "{edits}");
        let a: Vec<u8> = vec![1; 50_000];
        let b: Vec<u8> = vec![2; 50_000];
        assert_eq!(check(&a, &b), 100_000);
    }

    #[test]
    fn long_shuffled_input_needs_little_stack() {
        let mut state = 99;
        let mut side = |len: usize| -> Vec<u8> {
            (0..len).map(|_| (random(&mut state) % 200) as u8).collect()
        };
        let (a, b) = (side(150_000), side(150_000));
        let small = std::thread::Builder::new().stack_size(64 * 1024);
        let worker = small.spawn(move || check(&a, &b)).unwrap();
        assert!(worker.join().unwrap() < 300_000);
        assert_eq!(cost_limit(100), 2048);
        assert_eq!(cost_limit(usize::MAX), 256);
    }

    #[test]
    fn unified_format() {
        assert_eq!(unified("a\nb\n", "a\nb\n", "x", "y", 3), "");
        assert_eq!(
            unified("a\nb\nc\nd\ne\n", "a\nb\nC\nd\ne\n", "x", "y", 1),
            "--- x\n+++ y\n@@ -2,3 +2,3 @@\n b\n-c\n+C\n d\n"
        );
        assert_eq!(
            unified("", "a\n", "x", "y", 3),
            "--- x\n+++ y\n@@ -0,0 +1 @@\n+a\n"
        );
        assert_eq!(
            unified("a\nb\n", "", "x", "y", 3),
            "--- x\n+++ y\n@@ -1,2 +0,0 @@\n-a\n-b\n"
        );
        assert_eq!(
            unified("a", "a\n", "x", "y", 0),
            "--- x\n+++ y\n@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+a\n"
        );
    }

    #[test]
    fn hunks_join_when_their_context_meets() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";
        let new = "one\n2\n3\n4\nfive\n6\n7\n8\n9\n";
        assert_eq!(unified(old, new, "x", "y", 1).matches("@@ -").count(), 2);
        assert_eq!(unified(old, new, "x", "y", 2).matches("@@ -").count(), 1);
    }
}
