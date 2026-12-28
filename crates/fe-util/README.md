# fe-util

Plain helpers that most Ferrite programs share. `no_std` with `alloc`, no dependencies, no system calls,
no `unsafe`. Anything read from outside is bounded and never causes a panic.

| module | what it does |
|---|---|
| `datetime` | dates and times from and to nanoseconds since 1970, weekdays, ISO weeks, `strftime` patterns, parsing, "3 minutes ago" |
| `tz` | the 418 zones of the IANA database with their daylight saving rules, local time and back |
| `config` | `key = value` files with `[sections]`, comments kept when written back |
| `args` | GNU style command lines with generated `--help` |
| `glob` | `*`, `?`, `[a-z]`, `**`, `{a,b}` |
| `regex` | linear time regular expressions with groups |
| `json` | reader and writer with limits |
| `text::size`, `text::sort`, `text::width`, `text::wrap` | sizes and durations for people, natural order, terminal columns, line breaking |
| `text::fuzzy` | ranked matching for launchers |
| `text::encode`, `text::crc`, `text::shell`, `text::diff` | Base64, hex, percent encoding, CRC-32, shell words, line diff in unified format |

## Example

```rust
use fe_util::args::Command;
use fe_util::config::Config;
use fe_util::datetime::relative;
use fe_util::tz::TimeZone;

let command = Command::new("when")
    .about("Show the time in a zone")
    .option('z', "zone", "NAME", "Zone to use");
let matches = command.parse(&["--zone", "Asia/Karachi"]).unwrap();

let mut config = Config::parse("timezone = UTC # set by the installer\n");
config.set("timezone", matches.value("zone").unwrap_or("UTC")).unwrap();
assert_eq!(config.to_string(), "timezone = Asia/Karachi # set by the installer\n");

let zone = TimeZone::find(config.str_or("timezone", "UTC")).unwrap_or_default();
let now = 1_798_450_000_000_000_000; // from the real time clock
assert_eq!(zone.to_local_nanos(now).format("%H:%M %Z"), "14:26 PKT");
assert_eq!(relative(now - 180_000_000_000, now), "3 minutes ago");
```

## Limits

* `tz` applies today's rule of a zone to all years, so local times long ago can be off where a country
  has changed its rules. Changes made during 2026 are listed, so 2026 onwards follows the database
  release 2026e. There are no leap seconds anywhere.
* `datetime` covers the years -9999 to 9999, nanosecond counts cover 1677 to 2262.
* `regex` has no back references and no look around. Patterns are at most 4096 bytes and 64 groups, and
  compiled size is limited. `$` means the very end. Groups inside a repetition that can match nothing may
  report a different text than Python does.
* `glob` braces stand for at most 1024 patterns.
* `json` reads at most 16 MiB and 128 levels by default.
* `text::width` counts each character for itself, so joined emoji take the width of their parts.
* `text::diff` is minimal unless the two sides differ in thousands of places.

## Tests

`cargo test -p fe-util` needs `python3`, `bash`, `sh`, GNU `diff`, `patch` and `numfmt` on the laptop. The
zone table is compared with `/usr/share/zoneinfo` for 2026 to 2030, so a newer database on the laptop can
make that test fail until `src/tz_table.rs` is updated.
