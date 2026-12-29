//! Compares the regex engine with Python's `re` on many random simple
//! patterns and texts.

use std::fmt::Write as _;
use std::io::Write as _;
use std::process::{Command, Stdio};

use fe_util::regex::{Flags, Regex};

/// For every case: the groups of the first match, all matches, and the result
/// of a replacement. All matches follow the rule that an empty match right
/// behind another match does not count.
const ORACLE: &str = r#"
import sys, re

def every(p, t):
    out, pos, last = [], 0, None
    while pos <= len(t):
        m = p.search(t, pos)
        if not m:
            break
        s, e = m.span()
        if s == e:
            pos = e + 1
            if e == last:
                continue
        else:
            pos = e
        last = e
        out.append(m)
    return out

def spans(m, groups):
    return ",".join("%d:%d" % m.span(i) for i in range(groups + 1))

def evaluate(pattern, f, text):
    p = re.compile(pattern, f)
    m = p.search(text)
    first = spans(m, p.groups) if m else "-"
    found = every(p, text)
    all = ";".join("%d:%d" % x.span() for x in found)
    pieces, at = [], 0
    for x in found:
        pieces.append(text[at:x.start()])
        pieces.append("<" + "|".join(x.group(i) or "" for i in range(p.groups + 1)) + ">")
        at = x.end()
    pieces.append(text[at:])
    full = "1" if p.fullmatch(text) else "0"
    return "\t".join([first, all, "".join(pieces).replace("\n", "\\n"), full])

def disable_not_word_boundary(pat):
    out, i, n, in_class = [], 0, len(pat), False
    while i < n:
        ch = pat[i]
        if ch == "\\" and i + 1 < n:
            nxt = pat[i + 1]
            if not in_class and nxt == "B":
                out.append("(?!)")
            else:
                out.append(ch + nxt)
            i += 2
            continue
        if ch == "[" and not in_class:
            in_class = True
            out.append(ch)
            i += 1
            if i < n and pat[i] == "^":
                out.append(pat[i])
                i += 1
            if i < n and pat[i] == "]":
                out.append(pat[i])
                i += 1
            continue
        if ch == "]" and in_class:
            in_class = False
        out.append(ch)
        i += 1
    return "".join(out)

PY314_EMPTY_NOT_WORD_BOUNDARY = re.search(r"\B", "") is not None

for line in sys.stdin.read().split("\n"):
    if not line:
        continue
    flags, pattern, text = line.split("\t")
    f = (re.I if "i" in flags else 0) | (re.M if "m" in flags else 0) | (re.S if "s" in flags else 0)
    text = text.replace("\\n", "\n")
    native = evaluate(pattern, f, text)
    if text == "" and PY314_EMPTY_NOT_WORD_BOUNDARY and r"\B" in pattern:
        compat = evaluate(disable_not_word_boundary(pattern), f, text)
        if compat != native:
            print(native + "\x1f" + compat)
            continue
    print(native)
"#;

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len() as u64) as usize]
    }
}

/// A random pattern. `nullable` tells whether it can match nothing: such a
/// subpattern is not repeated, since groups may then differ by design.
fn pattern(r: &mut Random, depth: u32, groups: &mut u32) -> (String, bool) {
    let branches = if r.below(5) == 0 { 2 + r.below(2) } else { 1 };
    let mut out = Vec::new();
    let mut nullable = false;
    for _ in 0..branches {
        let mut branch = String::new();
        let mut empty = true;
        for _ in 0..r.below(4) + u64::from(depth == 0) {
            let (mut atom, atom_empty, can_repeat) = match r.below(16) {
                0 if depth < 3 && *groups < 6 => {
                    *groups += 1;
                    let (p, n) = pattern(r, depth + 1, groups);
                    (format!("({p})"), n, true)
                }
                1 if depth < 3 => {
                    let (p, n) = pattern(r, depth + 1, groups);
                    (format!("(?:{p})"), n, true)
                }
                2 => (r.pick(&["^", "$", r"\b", r"\B"]).to_string(), true, false),
                3 => (".".to_string(), false, true),
                4 => (
                    r.pick(&["[ab]", "[^a]", "[a-c]", r"[\d ]", r"[^\s1]"])
                        .to_string(),
                    false,
                    true,
                ),
                5 => (
                    r.pick(&[r"\d", r"\w", r"\s", r"\W", r"\D"]).to_string(),
                    false,
                    true,
                ),
                _ => (
                    r.pick(&["a", "a", "a", "b", "b", "c", "1", " "])
                        .to_string(),
                    false,
                    true,
                ),
            };
            let mut atom_empty = atom_empty;
            if can_repeat && !atom_empty && r.below(3) == 0 {
                let q = r.pick(&["*", "+", "?", "{2}", "{1,3}", "{,2}", "{2,}"]);
                atom.push_str(q);
                if r.below(3) == 0 {
                    atom.push('?');
                }
                atom_empty = matches!(q, "*" | "?" | "{,2}");
            }
            empty &= atom_empty;
            branch.push_str(&atom);
        }
        nullable |= empty;
        out.push(branch);
    }
    (out.join("|"), nullable)
}

fn ours(flags: &str, pattern: &str, text: &str) -> String {
    let flags = Flags {
        case_insensitive: flags.contains('i'),
        multiline: flags.contains('m'),
        dot_all: flags.contains('s'),
    };
    let regex = match Regex::with_flags(pattern, flags) {
        Ok(r) => r,
        Err(e) => return format!("error: {e}"),
    };
    let first = regex.captures(text).map_or_else(
        || "-".to_string(),
        |c| {
            (0..=regex.group_count())
                .map(|i| match c.get(i) {
                    Some(m) => format!("{}:{}", m.start(), m.end()),
                    None => "-1:-1".to_string(),
                })
                .collect::<Vec<_>>()
                .join(",")
        },
    );
    let all = regex
        .find_iter(text)
        .map(|m| format!("{}:{}", m.start(), m.end()))
        .collect::<Vec<_>>()
        .join(";");
    let template = (0..=regex.group_count())
        .map(|i| format!("${{{i}}}"))
        .collect::<Vec<_>>()
        .join("|");
    let replaced = regex.replace_all(text, &format!("<{template}>"));
    format!(
        "{first}\t{all}\t{}\t{}",
        replaced.replace('\n', "\\n"),
        u8::from(regex.is_full_match(text))
    )
}

fn compare(cases: &[(String, String, String)]) {
    let mut input = String::new();
    for (flags, pattern, text) in cases {
        writeln!(input, "{flags}\t{pattern}\t{}", text.replace('\n', "\\n")).unwrap();
    }
    let mut child = Command::new("python3")
        .args(["-I", "-W", "ignore::FutureWarning", "-c", ORACLE])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("python3 is needed for this test");
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()).unwrap());
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(out.status.success(), "python failed");
    let expected = String::from_utf8(out.stdout).unwrap();
    let expected: Vec<&str> = expected.lines().collect();
    assert_eq!(expected.len(), cases.len());

    let mut wrong = Vec::new();
    for ((flags, pattern, text), want) in cases.iter().zip(expected) {
        let got = ours(flags, pattern, text);
        if !want.split('\x1f').any(|candidate| got == candidate) {
            wrong.push(format!(
                "flags {flags:?} pattern {pattern:?} text {text:?}\n  ours   {got:?}\n  python {want:?}"
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} differ\n{}",
        wrong.len(),
        cases.len(),
        wrong[..wrong.len().min(10)].join("\n")
    );
}

#[test]
fn random_patterns_agree_with_python() {
    let mut r = Random(0x2545_F491_4F6C_DD1D);
    let mut cases = Vec::new();
    for _ in 0..3000 {
        let mut groups = 0;
        let (pattern, _) = pattern(&mut r, 0, &mut groups);
        let flags = r.pick(&["", "", "", "i", "m", "s", "im"]).to_string();
        for _ in 0..6 {
            let alphabet: &[&str] = if flags.contains('m') || flags.contains('s') {
                &["a", "a", "b", "c", "1", " ", "\n"]
            } else {
                &["a", "a", "a", "b", "b", "c", "1", " ", "-"]
            };
            let mut text: String = (0..r.below(10)).map(|_| r.pick(alphabet)).collect();
            if flags.contains('i') {
                text = text
                    .chars()
                    .map(|c| {
                        if r.below(2) == 0 {
                            c.to_ascii_uppercase()
                        } else {
                            c
                        }
                    })
                    .collect();
            }
            // Python lets `$` match before a final newline, we do not.
            if !flags.contains('m') {
                text = text.trim_end_matches('\n').to_string();
            }
            cases.push((flags.clone(), pattern.clone(), text));
        }
    }
    compare(&cases);
}

#[test]
fn chosen_patterns_agree_with_python() {
    let patterns = [
        r"(\d{4})-(\d\d)-(\d\d)",
        r"^\s*(\w+)\s*=\s*(.*?)\s*$",
        r"[[\]]+",
        r"(a|ab)(c|bcd)(d*)",
        r"(?:(a)|b)+",
        r"\b\w+@\w+\.\w{2,}\b",
        r"x*y|x",
        r"(\w+)\s(\w+)",
        r"a.{0,3}?b",
        r"[^,]*,",
        r"(?i)colou?r",
        r"(?m)^#.*$",
        r"(?P<key>\w+):(?P<value>\S*)",
        r"(\.\d+)?$",
        r"é+|日本",
    ];
    let texts = [
        "",
        "2026-12-28 and 1999-01-02",
        "  theme = core dark  ",
        "abcd abbcd",
        "[[x]]",
        "joe@example.org, a@b.cd",
        "xxxy xx",
        "Colour COLOR colr",
        "# one\ncode\n# two",
        "a:1 b: c:3",
        "3.14 2.",
        "café ééé 日本語",
        "a1b a22b a333b a4444b",
        "one,two,,three,",
        "abab",
    ];
    let mut cases = Vec::new();
    for p in patterns {
        for t in texts {
            cases.push((String::new(), p.to_string(), t.to_string()));
        }
    }
    // Python counts characters, we count bytes: keep these to plain ASCII.
    cases.retain(|(_, _, t)| t.is_ascii());
    compare(&cases);
}
