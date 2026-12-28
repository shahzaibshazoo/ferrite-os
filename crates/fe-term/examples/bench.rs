//! Throughput of the terminal. Run it with
//! `cargo run --release -p fe-term --example bench`.

use fe_term::{Config, Terminal};
use std::time::Instant;

/// Bytes fed for each measurement.
const TOTAL: usize = 64 * 1024 * 1024;

fn repeat_to(pattern: &[u8], len: usize) -> Vec<u8> {
    pattern.iter().copied().cycle().take(len).collect()
}

fn run(name: &str, pattern: &[u8], scrollback: usize) {
    let mut term = Terminal::with_config(Config {
        rows: 50,
        cols: 160,
        scrollback_lines: scrollback,
        scrollback_bytes: usize::MAX,
        ..Config::default()
    });
    // Feed in pieces the size a program's output arrives in.
    let chunk = repeat_to(pattern, pattern.len() * (65536 / pattern.len()).max(1));
    let mut fed = 0;
    let start = Instant::now();
    while fed < TOTAL {
        term.feed(&chunk);
        fed += chunk.len();
    }
    let seconds = start.elapsed().as_secs_f64();
    println!(
        "{name:34} {:7.0} MB/s   {:7} lines kept, {:5.1} MiB",
        fed as f64 / 1e6 / seconds,
        term.history_len(),
        term.history_bytes() as f64 / (1024.0 * 1024.0),
    );
}

fn main() {
    let lines = b"the quick brown fox jumps over the lazy dog and keeps on running far away\r\n";
    run("plain lines", lines, 10_000);
    run("plain lines, 200000 line scrollback", lines, 200_000);
    run("one line that never ends", b"abcdefghij", 10_000);
    run("short lines", b"y\r\n", 10_000);
    run(
        "coloured listing",
        b"\x1b[0m\x1b[01;34mbin\x1b[0m  \x1b[01;32mrun.sh\x1b[0m  notes.txt  \x1b[38;2;1;2;3mx\x1b[m\r\n",
        10_000,
    );
    run(
        "cursor movement",
        b"\x1b[10;20Hab\x1b[K\x1b[5;1Hcd\x1b[2C\x1b[1;31me",
        10_000,
    );
    run(
        "unicode",
        "héllo wörld 漢字テキスト ─│┌ 😀\r\n".as_bytes(),
        10_000,
    );

    // Changing the width wraps the whole scrollback again.
    for (name, line) in [("short", &lines[..]), ("long", &[b'x'; 400][..])] {
        let mut term = Terminal::with_config(Config {
            rows: 50,
            cols: 160,
            scrollback_lines: 100_000,
            scrollback_bytes: usize::MAX,
            ..Config::default()
        });
        let mut line = line.to_vec();
        line.extend_from_slice(b"\r\n");
        while term.history_len() < 100_000 {
            term.feed(&line);
        }
        let start = Instant::now();
        term.resize(50, 100);
        println!(
            "rewrap 100000 {name} lines           {:7.1} ms",
            start.elapsed().as_secs_f64() * 1e3
        );
        let start = Instant::now();
        let found = term.search("lazy", false, usize::MAX).len();
        println!(
            "search them ({found} matches)          {:7.1} ms",
            start.elapsed().as_secs_f64() * 1e3
        );
    }
}
