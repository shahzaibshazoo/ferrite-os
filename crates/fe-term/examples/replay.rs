//! Feed a recording to the terminal and print the screen.
//!
//! `cargo run -p fe-term --example replay -- recording [rows cols]`

use fe_term::Terminal;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: replay recording [rows cols]");
        return ExitCode::from(2);
    };
    let mut size = |default| args.next().and_then(|s| s.parse().ok()).unwrap_or(default);
    let (rows, cols) = (size(24), size(80));
    match std::fs::read(&path) {
        Ok(bytes) => {
            let mut term = Terminal::new(rows, cols);
            term.feed(&bytes);
            println!("{}", term.dump());
            let (row, col) = term.cursor_position();
            println!("cursor {row} {col}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("replay: {path}: {e}");
            ExitCode::FAILURE
        }
    }
}
