# fe-util, calendar, time zones, configuration, arguments, patterns and text helpers

* State on 29 December 2026: **written, review not finished**
* Paths: `crates/fe-util`

## Task

Pure helper code that most programs share. no_std with alloc, no dependencies on other crates.
- datetime: civil date and time from and to nanoseconds since 1970, weekday, day of year, ISO week, adding days and months, formatting with strftime like patterns, parsing of common forms such as 2026-12-28, 2026-12-28 14:05:00 and HTTP dates, relative text such as "3 minutes ago".
- tz: time zones by IANA name with a compact built in table: the current rules of at least 90 zones on all continents including Asia/Karachi, Europe/London, Europe/Berlin, America/New_York, America/Los_Angeles, America/Sao_Paulo, Asia/Kolkata, Asia/Kathmandu, Asia/Shanghai, Asia/Tokyo, Australia/Sydney, Pacific/Auckland, with their daylight saving rules (start and end month, week, weekday, hour). utc_offset(zone, utc) and local_to_utc with defined behaviour in gaps and overlaps. Compare against the zone files of the laptop in tests for 2026 to 2030 (tests may read /usr/share/zoneinfo or call python3 -I with zoneinfo).
- config: the key = value files from DESIGN.md with comments kept when a value is changed and written back, typed getters with defaults, sections with [name].
- args: argument parsing in GNU style: combined short flags, --long, --long=value, values, --, repeated options, positional arguments with minimum and maximum, generated --help text and good error messages.
- glob: shell patterns with *, ?, [a-z], [!x], ** and brace expansion, without exponential run time.
- regex: a regular expression engine with linear run time (Pike VM or lazy DFA): alternation, groups with captures, classes, escapes such as \\d \\w \\s \\b, anchors, counted repetition, lazy quantifiers, case insensitive flag. Find, find all, replace with $1. Hostile patterns are limited in size and never hang.
- text: human readable sizes and durations, natural sort order, display width of characters (combining and wide characters), wrapping and padding by display width, fuzzy matching with a score and positions for launchers, base64, hex, percent encoding, a line diff (Myers) with unified output, escaping and unescaping of shell words, CRC32.
- json: a small reader and writer with depth limits.
Thorough tests for all of it, in particular date arithmetic around leap years and century boundaries, and regex results compared with python3 -I re for a few hundred random simple patterns.

## Notes for users of this module

datetime: Date::new(y,m,d)->Option. Add_days/add_months(i64)->Option. Weekday(), iso_week(). DateTime{date,time}: from_unix_nanos(i64), to_unix_secs(), format("%F %T"). parse(&str)->Result<Parsed,_>, parse_http_date->Option<i64>, http_date(secs), relative(then_ns, now_ns).

tz: TimeZone::find(name)->Option (default UTC). To_local_nanos(ns)->Zoned{datetime,offset,abbreviation}.format(). Local_to_utc(DateTime).resolve(). Names().

config: Config::parse(text) never fails (see errors()). Get, str_or, bool_or, int_or, list. Section("x").get(..). Set/set_in return Result. To_string() keeps comments. Inline comments need space, #, space.

args: Command::new(n).about(..).flag('a',"all",help).option(None,"width","COLS",help).positional(NAME,help,min,max).trailing(). parse(&args without argv[0])->Result<Matches,ArgError>. On Err, print it and return exit_code() (0 for help). Matches: flag, value, values, parsed::<T>, positionals, named, last_of. Querying undeclared ids debug-panics.

glob: Glob::new(p)?.matches(path) (path aware, hidden files excluded, braces expanded). GlobOptions. Expand_braces, has_wildcards, escape.

regex: Regex::new/with_flags. Is_match, find, find_iter, captures (.text(i), .name), replace_all(text,"$1"), split, escape. Perl/ERE syntax, not grep's basic syntax. Offsets are bytes.

text:: size::{human_size, human_size_short, parse_size, human_duration, parse_duration}, sort::natural_cmp, width::str_width, wrap::{wrap, truncate, pad_end}, fuzzy::fuzzy_match(pattern, name) -> score and byte positions, encode::{base64_*, hex_*, percent_*}, shell::{split, quote, join, unescape}, diff::unified(old,new,a,b,context), crc::crc32.

json: json::parse -> Value (get, at, as_str, set, to_string, to_pretty).

## Known gaps

* Nothing was run on QEMU or the board. The target builds only compile the library.
* tz applies each zone's current rule to all years, so local times before 2026 can be wrong where rules changed. Only the 2026 changes are listed as history. No leap seconds.
* The tz table is a snapshot of tzdata 2026e. The zoneinfo test depends on the laptop's database and may fail after a tzdata update until src/tz_table.rs is regenerated (the generator script was temporary and is not in the repo).
* regex has no POSIX basic syntax, so grep and sed need -E style patterns or their own translation. No back references or look-around.
* regex: a group inside a repetition that can match nothing, such as (a*)*, may report its last consuming round where Python reports empty. The overall match agrees.
* regex run time is linear per search, but find_iter can be quadratic in text length for some patterns. Speed was not benchmarked.
* Python regex comparison uses ASCII texts only. Non-ASCII and case folding are covered by a few hand written tests.
* args has no subcommands and no abbreviation of long option names.
* text::width uses Unicode 16 and counts joined emoji as their parts. fuzzy ranking was checked on small examples, not on a real application list.
* text::diff is not guaranteed minimal beyond a few thousand edits.
* Month and weekday names are English only.
* Tests need python3, bash, sh, GNU diff, patch and numfmt on the host.

## Remarks on the contract

* DESIGN.md section 6 does not define sections or inline comments in config files. fe-util accepts [name] sections, and a comment after a value needs a space on both sides of # so that values like #0B7358 stay values. Programs that write config files should go through fe_util::config.
* Cargo prints manifest warnings for workspace dependencies in the root Cargo.toml that no crate uses yet (for example fe-xhci). This is harmless, and outside fe-util.
