use super::*;
use alloc::format;
use alloc::string::ToString;

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap_or_else(|e| panic!("{p}: {e}"))
}

/// The whole match and the groups of the first match, `-` for unset groups.
fn groups(p: &str, t: &str) -> Option<String> {
    let c = re(p);
    let found = c.captures(t);
    assert_eq!(c.is_match(t), found.is_some(), "{p} on {t:?}");
    let found = found?;
    Some(
        (0..=c.group_count())
            .map(|i| found.get(i).map_or("-", |m| m.as_str()))
            .collect::<Vec<_>>()
            .join("|"),
    )
}

fn is(p: &str, t: &str, expected: &str) {
    assert_eq!(groups(p, t).as_deref(), Some(expected), "{p} on {t:?}");
}

fn not(p: &str, t: &str) {
    assert_eq!(groups(p, t), None, "{p} on {t:?}");
}

#[test]
fn literals_and_dot() {
    is("abc", "xxabcxx", "abc");
    not("abc", "abx");
    is("a.c", "a-c", "a-c");
    not("a.c", "a\nc");
    is("(?s)a.c", "a\nc", "a\nc");
    is("é+", "cafééé!", "ééé");
    is(r"a\.b\*\\", r"xa.b*\", r"a.b*\");
    is(r"\n\t\x41\u0042\u{43}\x{44}", "\n\tABCD", "\n\tABCD");
    is("", "abc", "");
    is("a{,}", "a{,}", "a{,}");
    is("a{x}", "a{x}", "a{x}");
    is("x}]", "x}]", "x}]");
}

#[test]
fn repetition() {
    is("ab*c", "abbbc", "abbbc");
    is("ab+c", "xacabc", "abc");
    is("ab?c", "ac", "ac");
    is("a{3}", "aaaaa", "aaa");
    is("a{2,}", "aaaaa", "aaaaa");
    is("a{2,3}", "aaaaa", "aaa");
    is("a{,2}", "aaaaa", "aa");
    not("a{3}", "aa");
    // Greedy takes as much as it can, lazy as little.
    is("<(.*)>", "<a><b>", "<a><b>|a><b");
    is("<(.*?)>", "<a><b>", "<a>|a");
    is("a+?", "aaa", "a");
    is("a??b", "ab", "ab");
    is("a{1,3}?", "aaa", "a");
    is("x(a+?)*y", "xaaay", "xaaay|a");
}

#[test]
fn alternation_prefers_the_left() {
    is("a|ab", "ab", "a");
    is("ab|a", "ab", "ab");
    is("cat|dog|bird", "hotdog", "dog");
    is("(a|ab)(c|bcd)(d*)", "abcd", "abcd|a|bcd|");
    is("(|a)b", "ab", "ab|a");
}

#[test]
fn groups_and_captures() {
    is(
        r"(\w+)@(\w+)\.org",
        "me: joe@example.org",
        "joe@example.org|joe|example",
    );
    is("(?:ab)+(c)", "ababc", "ababc|c");
    is("(a)|b", "b", "b|-");
    // The last round of a repeated group counts.
    is("(a|b)*c", "abac", "abac|a");
    is("((a)b)+", "abab", "abab|ab|a");
    let r = re(r"(?<year>\d{4})-(?P<month>\d\d)");
    let c = r.captures("on 2026-12.").unwrap();
    assert_eq!(c.name("year").unwrap().as_str(), "2026");
    assert_eq!(c.name("month").unwrap().range(), 8..10);
    assert_eq!(c.name("day"), None);
    assert_eq!(c.get(3), None);
    assert_eq!(c.get(usize::MAX), None);
    assert_eq!(r.group_count(), 2);
    assert_eq!(r.group_index("month"), Some(2));
}

#[test]
fn empty_rounds_behave_like_backtracking() {
    is("(a*)*", "b", "|");
    is("(a*)+b", "b", "b|");
    is("(?:|a)*", "aaa", "");
    is("(?:a|)*", "aaa", "aaa");
    is("(?:a?)*?b", "aab", "aab");
    is("(?:^|x)*y", "xy", "xy");
}

#[test]
fn a_group_may_keep_its_last_round_that_consumed() {
    // Backtracking engines report an empty group here, because they go round
    // once more without consuming. Like RE2 we keep what was consumed. The
    // match itself is the same.
    is("(a*)*b", "aab", "aab|aa");
    is("(a|b*)*c", "abbc", "abbc|bb");
}

#[test]
fn classes() {
    is("[a-c]+", "xxbcaz", "bca");
    is("[^a-c]+", "abxyzab", "xyz");
    is("[]a]+", "]a]b", "]a]");
    is("[^]]+", "ab]", "ab");
    is("[a-]+", "-a-b", "-a-");
    is("[-a]+", "-a-b", "-a-");
    is(r"[\d\s]+", "a1 2b", "1 2");
    is(r"[^\W\d]+", "12ab_3", "ab_");
    is("[[:upper:][:digit:]]+", "abA1b", "A1");
    is("[[:^alpha:]]+", "ab12cd", "12");
    is("[[:alpha]+", "[al:", "[al:");
    is(r"[\]\[]+", "x[]x", "[]");
    is(r"\d+", "abc 4711", "4711");
    is(r"\D+", "12ab34", "ab");
    is(r"\w+", "  grün_1 ", "grün_1");
    is(r"\W+", "ab, cd", ", ");
    is(r"\s+", "a \t\nb", " \t\n");
    is(r"\S+", "  x.y ", "x.y");
}

#[test]
fn anchors_and_boundaries() {
    is("^ab", "abab", "ab");
    not("^b", "ab");
    is("ab$", "abab", "ab");
    not("a$", "a\n");
    is("^$", "", "");
    not("^$", "a");
    is(r"\bcat\b", "concat cat!", "cat");
    assert_eq!(re(r"\bcat\b").find("concat cat!").unwrap().start(), 7);
    assert_eq!(re(r"\Bcat").find("cat concat").unwrap().start(), 7);
    assert_eq!(re(r"\<c.").find("abc cd").unwrap().as_str(), "cd");
    assert_eq!(re(r"c\>").find("ca abc").unwrap().start(), 5);
    let lines = "one\ntwo\nthree";
    not("^two$", lines);
    is("(?m)^two$", lines, "two");
    is(r"(?m)\Aone$", lines, "one");
    not(r"(?m)\Atwo", lines);
    is(r"(?m)three\z", lines, "three");
}

#[test]
fn case_and_flags() {
    is("(?i)hello", "HeLLo", "HeLLo");
    is("(?i)[a-z]+", "ABCdef", "ABCdef");
    is("(?i)[^a]+", "Aabc", "bc");
    is("(?i)ü", "Ü", "Ü");
    is("a(?i:b)c", "aBc", "aBc");
    not("a(?i:b)c", "aBC");
    is("a(?i)bc", "aBC", "aBC");
    is("(?:a(?i)b)c", "aBc", "aBc");
    not("(?:a(?i)b)c", "aBC");
    not("(?i)a(?-i:b)", "AB");
    let flags = Flags {
        case_insensitive: true,
        multiline: true,
        dot_all: true,
    };
    let r = Regex::with_flags("^b.c$", flags).unwrap();
    assert!(r.is_match("a\nB\nC\nd"));
}

#[test]
fn iteration() {
    let all = |p: &str, t: &str| -> Vec<(usize, usize)> {
        re(p).find_iter(t).map(|m| (m.start(), m.end())).collect()
    };
    assert_eq!(all("a", "banana"), [(1, 2), (3, 4), (5, 6)]);
    assert_eq!(all("a*", "baaac"), [(0, 0), (1, 4), (5, 5)]);
    assert_eq!(all("", "ab"), [(0, 0), (1, 1), (2, 2)]);
    assert_eq!(all("", "é"), [(0, 0), (2, 2)]);
    assert_eq!(all("^a", "aaa"), [(0, 1)]);
    assert_eq!(all("(?m)^a", "a\na"), [(0, 1), (2, 3)]);
    assert_eq!(all(r"\b", "ab cd"), [(0, 0), (2, 2), (3, 3), (5, 5)]);
    let words: Vec<String> = re(r"(\w)(\w*)")
        .captures_iter("to do")
        .map(|c| format!("{}{}", c.text(2), c.text(1)))
        .collect();
    assert_eq!(words, ["ot", "od"]);
}

#[test]
fn find_at_keeps_the_context() {
    let r = re(r"\bb");
    assert_eq!(r.find_at("ab b", 1).unwrap().start(), 3);
    assert_eq!(re("^a").find_at("aa", 1), None);
    assert_eq!(re("a").find_at("a", 2), None);
    assert_eq!(re("a").find_at("é", 1), None);
    assert!(re("x?").find_at("ab", 2).is_some());
}

#[test]
fn replacing_and_splitting() {
    let r = re(r"(\w+)=(\w+)");
    assert_eq!(r.replace("a=1 b=2", "$2=$1"), "1=a b=2");
    assert_eq!(r.replace_all("a=1 b=2", "$2=$1"), "1=a 2=b");
    assert_eq!(
        r.replace_all("a=1", "<$0|$&|${2}x|$$|$9|$no|$|$-|${a>"),
        "<a=1|a=1|1x|$|||$|$-|${a>"
    );
    assert_eq!(re("(?<n>b)").replace_all("abc", "[${n}$n]"), "a[bb]c");
    assert_eq!(re("x*").replace_all("abxd", "-"), "-a-b-d-");
    assert_eq!(re("o").replace_all("foo", ""), "f");
    assert_eq!(re(",\\s*").split("a, b,c"), ["a", "b", "c"]);
    assert_eq!(re(",").split(",a,"), ["", "a", ""]);
    assert_eq!(re("").split("ab"), ["a", "b"]);
    assert_eq!(re(",").split(""), [""]);
}

#[test]
fn full_match() {
    assert!(re("a|ab").is_full_match("ab"));
    assert!(re("a*?").is_full_match("aaa"));
    assert!(!re("a").is_full_match("ab"));
    assert!(!re("b").is_full_match("ab"));
    assert!(re("").is_full_match(""));
}

#[test]
fn errors() {
    for (pattern, message) in [
        ("(", "group without a closing parenthesis"),
        ("a)", "closing parenthesis without an opening one"),
        ("*a", "nothing to repeat"),
        ("a**", "nothing to repeat"),
        ("^*", "nothing to repeat"),
        ("a|+", "nothing to repeat"),
        ("(?i)*", "nothing to repeat"),
        ("a(?i)*", "nothing to repeat"),
        ("a*+", "possessive repetition is not supported"),
        ("[a", "class without a closing bracket"),
        ("[", "class without a closing bracket"),
        ("[]", "class without a closing bracket"),
        ("[z-a]", "range is the wrong way round"),
        (r"[\d-z]", "invalid range in a class"),
        ("a{3,2}", "repetition bounds are the wrong way round"),
        ("a{1001}", "repetition count is too large"),
        ("a{99999999999}", "repetition count is too large"),
        (r"\q", "unknown escape"),
        (r"(a)\1", "back references are not supported"),
        ("a\\", "pattern ends in a backslash"),
        (r"\x4", "escape is too short"),
        (r"\x{110000}", "invalid character code"),
        (r"\u{d800}", "invalid character code"),
        (r"\x+1", "invalid character code"),
        ("(?=a)", "unknown group type"),
        ("(?<=a)", "invalid group name"),
        ("(?<1>a)", "invalid group name"),
        ("(?<a>x)(?<a>y)", "group name used twice"),
    ] {
        assert_eq!(
            Regex::new(pattern).map(|_| ()).map_err(|e| e.message),
            Err(message),
            "{pattern}"
        );
    }
    assert_eq!(
        Regex::new("ab(").unwrap_err().to_string(),
        "group without a closing parenthesis at position 3"
    );
}

#[test]
fn hostile_patterns_are_refused() {
    let refused = |p: &str| assert!(Regex::new(p).is_err(), "{p:.60}");
    refused(&"a".repeat(MAX_PATTERN + 1));
    refused(&("(".repeat(2000) + &")".repeat(2000)));
    refused(&"(a)".repeat(MAX_GROUPS + 1));
    refused("(?:a{1000}){1000}");
    refused("(?:(?:(?:a?){1000}){1000}){1000}");
    refused(
        "[ab]{1000}[ab]{1000}[ab]{1000}[ab]{1000}[ab]{1000}[ab]{1000}[ab]{1000}[ab]{1000}[ab]{1000}",
    );
    refused(&("(a)".repeat(40) + &"a{1000}".repeat(3)));
    assert!(Regex::new(&"(a)".repeat(MAX_GROUPS)).is_ok());
    // Repeating nothing is harmless and must not take for ever either.
    assert!(Regex::new("(?:(?:(?:){1000}){1000}){1000}").is_ok());
}

#[test]
fn hostile_patterns_finish() {
    // Each of these takes a backtracking engine longer than the universe has.
    let text = "a".repeat(20_000) + "!";
    for p in [
        "(a+)+$",
        "^(a|a)*$",
        "(a|aa)+$",
        "(.*a){20}$",
        "^(a*)*b",
        "(?:a?){50}a{50}b",
    ] {
        assert_eq!(re(p).find(&text), None, "{p}");
    }
    assert!(re("a*a*a*a*a*a*a*a*b").captures(&text).is_none());
    assert_eq!(re("(a+)+").captures(&text).unwrap().text(0).len(), 20_000);
}

#[test]
fn large_classes_are_cheap() {
    let class: String = (0x4e00..0x5300).filter_map(char::from_u32).collect();
    let r = re(&format!("[{class}]{{1000}}"));
    let text = "一".repeat(2000);
    assert_eq!(r.find(&text).unwrap().len(), 3000);
}

#[test]
fn a_literal_start_is_found_quickly() {
    let text = "x".repeat(200_000) + "needle5";
    let r = re(r"needle(\d)");
    assert_eq!(r.captures(&text).unwrap().text(1), "5");
    assert_eq!(r.find_iter(&text).count(), 1);
    assert_eq!(re("né").find("xxnénx").unwrap().start(), 2);
    assert_eq!(re("aab").find("aaab").unwrap().start(), 1);
}

#[test]
fn escaping() {
    let special = r"a.b*c+d?e(f)g|h[i]j{k}l^m$n\o-p";
    assert!(re(&escape(special)).is_full_match(special));
}

#[test]
fn ignoring_case_keeps_the_sharp_s_apart_from_s() {
    for p in ["(?i)ß", "(?i)ẞ", "(?i)[ß]"] {
        is(p, "sSß", "ß");
        is(p, "sSẞ", "ẞ");
    }
    not("(?i)s", "ßẞ");
    not("(?i)[s]", "ßẞ");
    not("(?i)ﬁ", "f");
    is("(?i)s", "ſ", "ſ");
}

#[test]
fn skipping_to_a_possible_start_misses_nothing() {
    let filler = "é 漢 xyz ".repeat(50);
    for (pattern, found) in [
        ("error|warn", "warn"),
        (r"\d+-\d+", "10-12"),
        ("(?i)Error", "eRRoR"),
        ("[äq]1", "ä1"),
        ("ü|q", "ü"),
        (r"\b(?:q|Q)uit\b", "Quit"),
        (r"(?:^|\s)@\w+", " @joe"),
    ] {
        let text = format!("{filler}{found}");
        let m = re(pattern).find(&text).map(|m| m.as_str());
        assert_eq!(m, Some(found), "{pattern}");
        assert!(re(pattern).find(&filler).is_none(), "{pattern}");
    }
}
