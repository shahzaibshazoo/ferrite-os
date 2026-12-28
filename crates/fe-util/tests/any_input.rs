//! Feeds random text to everything that reads input. Nothing may panic, and
//! what claims to round trip has to.

use fe_util::args::Command;
use fe_util::config::Config;
use fe_util::datetime::{self, DateTime};
use fe_util::glob::{self, Glob};
use fe_util::json;
use fe_util::regex::{Flags, Regex};
use fe_util::text::{diff, encode, fuzzy, shell, size, sort, width, wrap};
use fe_util::tz::TimeZone;

struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    /// Text made of the characters that parsers care about.
    fn text(&mut self, pieces: &[&str], most: u64) -> String {
        (0..self.below(most + 1))
            .map(|_| pieces[self.below(pieces.len() as u64) as usize])
            .collect()
    }
}

const PIECES: &[&str] = &[
    "a",
    "b",
    "z",
    "A",
    "0",
    "1",
    "2",
    "9",
    "99999999999999999999",
    " ",
    " ",
    "\t",
    "\n",
    "\r",
    "\0",
    "\\",
    "\"",
    "'",
    "(",
    ")",
    "[",
    "]",
    "{",
    "}",
    "*",
    "+",
    "?",
    "|",
    "^",
    "$",
    ".",
    ",",
    ":",
    ";",
    "-",
    "--",
    "=",
    "#",
    "%",
    "&",
    "<",
    ">",
    "/",
    "!",
    "~",
    "_",
    "é",
    "漢",
    "\u{301}",
    "😀",
    "\u{feff}",
    "x",
    "u",
    "d",
    "w",
    "s",
    "i",
    "m",
    "P",
    "M",
    "J",
    "T",
    "Z",
    "am",
    "pm",
    "Nov",
    "Sun",
    "GMT",
    "..",
    "**",
    "(?",
    "[:",
    ":]",
    "true",
    "null",
    "e",
    "E",
];

#[test]
fn parsers_accept_anything() {
    let mut r = Random(0x0123_4567_89AB_CDEF);
    let command = Command::new("t")
        .flag('a', "all", "")
        .option('b', "block", "N", "")
        .optional_value('c', "colour", "W", "")
        .allow_negative_numbers()
        .positional("X", "", 0, 3);
    for _ in 0..30_000 {
        let s = r.text(PIECES, 14);
        let t = r.text(PIECES, 20);

        if let Ok(parsed) = datetime::parse(&s) {
            parsed.to_unix_secs(3600);
        }
        datetime::parse_time(&s);
        datetime::parse_http_date(&s);
        DateTime::EPOCH.format(&s);

        if let Some(zone) = TimeZone::from_posix(&s) {
            zone.to_local(1_800_000_000);
            zone.local_to_utc(DateTime::EPOCH);
        }
        TimeZone::find(&s);

        let mut config = Config::parse(&t);
        assert_eq!(config.to_string(), t);
        config.errors();
        if config.set("key", &s).is_ok() {
            assert_eq!(config.get("key"), Some(s.as_str()), "{t:?}");
            let again = Config::parse(&config.to_string());
            assert_eq!(again.get("key"), Some(s.as_str()), "{t:?} {s:?}");
        }
        if config.set_in("s", "k", &s).is_ok() {
            let again = Config::parse(&config.to_string());
            assert_eq!(again.section("s").get("k"), Some(s.as_str()), "{t:?} {s:?}");
        }

        let words: Vec<&str> = s.split(' ').collect();
        if let Err(e) = command.parse(&words) {
            e.to_string();
        }

        if let Ok(pattern) = Glob::new(&s) {
            pattern.matches(&t);
        }
        glob::has_wildcards(&s);
        assert_eq!(glob::unescape(&glob::escape(&s)), s);

        for flags in [
            Flags::default(),
            Flags {
                case_insensitive: true,
                multiline: true,
                dot_all: true,
            },
        ] {
            if let Ok(regex) = Regex::with_flags(&s, flags) {
                for found in regex.captures_iter(&t).take(40) {
                    let mut out = String::new();
                    found.expand(&s, &mut out);
                }
                regex.replace_all(&t, &s);
                regex.split(&t);
                regex.is_full_match(&t);
            }
        }
        assert!(
            Regex::new(&fe_util::regex::escape(&s))
                .unwrap()
                .is_full_match(&s)
        );

        if let Ok(value) = json::parse(&s) {
            assert_eq!(json::parse(&value.to_string()).as_ref(), Ok(&value));
            assert_eq!(json::parse(&value.to_pretty()), Ok(value));
        }
        let quoted = json::Value::from(s.as_str());
        assert_eq!(json::parse(&quoted.to_string()), Ok(quoted));

        encode::base64_decode(&s).ok();
        encode::hex_decode(&s).ok();
        encode::percent_decode(&s).ok();
        encode::form_decode(&s).ok();
        shell::split(&s).ok();
        shell::unescape(&s);
        assert_eq!(shell::unescape(&shell::escape(&s)).bytes, s.as_bytes());
        assert_eq!(shell::split(&shell::quote(&s)).unwrap(), [s.as_str()]);
        size::parse_size(&s);
        size::parse_duration(&s);
        sort::natural_cmp(&s, &t);
        assert_eq!(
            sort::natural_cmp(&s, &t),
            sort::natural_cmp(&t, &s).reverse()
        );
        if let Some(found) = fuzzy::fuzzy_match(&s, &t) {
            assert!(found.positions.iter().all(|&p| t.is_char_boundary(p)));
        }
        let columns = r.below(12) as usize;
        for line in wrap::wrap(&t, columns) {
            assert!(width::str_width(&line) <= columns.max(2), "{t:?} {columns}");
        }
        wrap::truncate(&t, columns);
        diff::unified(&s, &t, "a", "b", columns);
    }
}

/// Patterns that are built to look like regular expressions reach further into
/// the engine than random characters do.
#[test]
fn odd_patterns_do_not_panic() {
    const PIECES: &[&str] = &[
        "a", "b", ".", "*", "+", "?", "|", "(", ")", "(?:", "[", "]", "[^", "-", "{", "}", "2",
        ",", "^", "$", "\\b", "\\B", "\\<", "\\>", "\\d", "\\", "(?i)", "(?m)", "é",
    ];
    let mut r = Random(0xFEED_FACE_CAFE_BEEF);
    let mut accepted = 0;
    for _ in 0..200_000 {
        let pattern = r.text(PIECES, 12);
        let Ok(regex) = Regex::new(&pattern) else {
            continue;
        };
        accepted += 1;
        let text = r.text(&["a", "b", "é", " ", "\n", "-", "2"], 10);
        let found = regex.find(&text);
        assert_eq!(found.is_some(), regex.is_match(&text), "{pattern} {text:?}");
        if let Some(found) = found {
            let groups = regex.captures(&text).unwrap();
            assert_eq!(
                groups.get(0).map(|m| m.range()),
                Some(found.range()),
                "{pattern} {text:?}"
            );
        }
        let mut end = 0;
        for m in regex.find_iter(&text) {
            assert!(m.start() >= end, "{pattern} {text:?}");
            end = m.end();
        }
    }
    assert!(accepted > 10_000, "{accepted}");
}
