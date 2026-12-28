//! Compares every zone in the built in table with the zone files of this
//! machine for 2026 to 2030, through Python's `zoneinfo`.

use std::fmt::Write as _;
use std::io::Write as _;
use std::process::{Command, Stdio};

use fe_util::datetime::DateTime;
use fe_util::tz::{self, LocalResult, TimeZone};

/// For every zone: the offset at the start, every change after it, and what
/// Python makes of local readings around each change.
const ORACLE: &str = r#"
import sys, zoneinfo, datetime as dt
U = dt.timezone.utc
EPOCH = dt.datetime(1970, 1, 1)
start = int(dt.datetime(2026, 1, 1, tzinfo=U).timestamp())
end = int(dt.datetime(2031, 1, 1, tzinfo=U).timestamp())
out = []
for name in sys.stdin.read().split():
    z = zoneinfo.ZoneInfo(name)
    def at(t):
        d = dt.datetime.fromtimestamp(t, z)
        return (int(d.utcoffset().total_seconds()), d.tzname())
    out.append("Z %s" % name)
    prev = at(start)
    out.append("S %d %d %s" % (start, prev[0], prev[1]))
    changes = []
    t = start
    while t < end:
        u = min(t + 86400, end)
        cur = at(u)
        if cur != prev:
            lo, hi = t, u
            while hi - lo > 1:
                m = (lo + hi) // 2
                if at(m) == prev:
                    lo = m
                else:
                    hi = m
            out.append("S %d %d %s" % (hi, cur[0], cur[1]))
            changes.append((hi, prev[0], cur[0]))
            prev = cur
        t = u
    for t, a, b in changes:
        low, high = t + min(a, b), t + max(a, b)
        for local in {low - 3600, low - 1, low, low + (high - low) // 2, high - 1, high, high + 3600}:
            naive = EPOCH + dt.timedelta(seconds=local)
            f = [int(naive.replace(tzinfo=z, fold=k).timestamp()) for k in (0, 1)]
            out.append("P %d %d %d" % (local, f[0], f[1]))
print("\n".join(out))
"#;

fn oracle(names: &str) -> String {
    let mut child = Command::new("python3")
        .args(["-I", "-c", ORACLE])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("python3 is needed for this test");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(names.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "python failed");
    String::from_utf8(out.stdout).unwrap()
}

struct Segment {
    from: i64,
    offset: i32,
    abbreviation: String,
}

fn check_segments(zone: &TimeZone, segments: &[Segment], errors: &mut String) -> usize {
    let end = DateTime::new(2031, 1, 1, 0, 0, 0).unwrap().to_unix_secs();
    let mut checked = 0;
    for (i, segment) in segments.iter().enumerate() {
        let until = segments.get(i + 1).map_or(end, |s| s.from);
        let samples = (segment.from..until).step_by(86_400).chain([until - 1]);
        for t in samples {
            checked += 1;
            let got = zone.offset_at(t);
            if got.seconds != segment.offset || got.abbreviation.as_str() != segment.abbreviation {
                let _ = writeln!(
                    errors,
                    "{} at {t}: {} {} instead of {} {}",
                    zone.name(),
                    got.seconds,
                    got.abbreviation,
                    segment.offset,
                    segment.abbreviation
                );
                break;
            }
        }
    }
    checked
}

#[test]
fn every_zone_matches_the_zone_files_from_2026_to_2030() {
    let names: Vec<&str> = tz::names().collect();
    assert!(names.len() >= 90);
    for required in [
        "Asia/Karachi",
        "Europe/London",
        "Europe/Berlin",
        "America/New_York",
        "America/Los_Angeles",
        "America/Sao_Paulo",
        "Asia/Kolkata",
        "Asia/Kathmandu",
        "Asia/Shanghai",
        "Asia/Tokyo",
        "Australia/Sydney",
        "Pacific/Auckland",
    ] {
        assert!(names.contains(&required), "{required}");
    }

    let text = oracle(&names.join("\n"));
    let mut errors = String::new();
    let mut zone = TimeZone::utc();
    let mut segments = Vec::new();
    let (mut zones, mut instants, mut readings) = (0, 0, 0);
    for line in text.lines().chain(["Z end"]) {
        let fields: Vec<&str> = line.split(' ').collect();
        match fields[0] {
            "Z" => {
                if !segments.is_empty() {
                    instants += check_segments(&zone, &segments, &mut errors);
                    segments.clear();
                }
                if fields[1] != "end" {
                    zone = TimeZone::find(fields[1]).unwrap();
                    zones += 1;
                }
            }
            "S" => segments.push(Segment {
                from: fields[1].parse().unwrap(),
                offset: fields[2].parse().unwrap(),
                abbreviation: fields[3].into(),
            }),
            "P" => {
                let n: Vec<i64> = fields[1..].iter().map(|f| f.parse().unwrap()).collect();
                let local = DateTime::from_unix_secs(n[0]).unwrap();
                let (fold0, fold1) = match zone.local_to_utc(local) {
                    LocalResult::Unique(t) => (t, t),
                    LocalResult::Ambiguous { earlier, later } => (earlier, later),
                    LocalResult::Gap { before, after } => (after, before),
                };
                readings += 1;
                if (fold0, fold1) != (n[1], n[2]) {
                    let _ = writeln!(
                        errors,
                        "{} local {local}: {fold0} {fold1} instead of {} {}",
                        zone.name(),
                        n[1],
                        n[2]
                    );
                }
            }
            _ => panic!("unexpected line {line}"),
        }
    }
    assert!(errors.is_empty(), "{errors}");
    assert_eq!(zones, names.len());
    assert!(instants > 500_000, "{instants}");
    assert!(readings > 5_000, "{readings}");
    println!("{zones} zones, {instants} instants, {readings} local readings");
}
