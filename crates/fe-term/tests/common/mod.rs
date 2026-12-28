//! Shared helpers for the tests.
#![allow(dead_code)]

use fe_term::Terminal;

/// A terminal that has been given `input`.
pub fn term(rows: usize, cols: usize, input: &str) -> Terminal {
    let mut t = Terminal::new(rows, cols);
    t.feed(input.as_bytes());
    t
}

pub fn feed(t: &mut Terminal, input: &str) {
    t.feed(input.as_bytes());
}

/// The screen as one string per line.
pub fn lines(t: &Terminal) -> Vec<String> {
    t.dump().split('\n').map(String::from).collect()
}

#[track_caller]
pub fn assert_screen(t: &Terminal, expected: &[&str]) {
    let got = lines(t);
    assert_eq!(got.len(), t.rows());
    let mut want: Vec<&str> = expected.to_vec();
    want.resize(t.rows(), "");
    assert_eq!(got, want);
}

/// Row and column counted from 1, as escape sequences count them.
pub fn pos(t: &Terminal) -> (usize, usize) {
    let (r, c) = t.cursor_position();
    (r + 1, c + 1)
}

/// The answers to `input`.
pub fn ask(t: &mut Terminal, input: &str) -> String {
    t.take_replies();
    feed(t, input);
    String::from_utf8(t.take_replies()).unwrap()
}

/// Lines `"a"`, `"b"` and so on, filling `n` rows without scrolling.
pub fn letters(n: usize) -> String {
    (0..n)
        .map(|i| format!("\x1b[{};1H{}", i + 1, char::from(b'a' + i as u8)))
        .collect()
}

/// Every visible property of the terminal as text, to compare two of them.
pub fn state(t: &Terminal) -> String {
    let mut s = String::new();
    for number in t.line_numbers() {
        let row = t.line(number).unwrap();
        for (col, cell) in row.cells().iter().enumerate() {
            s.push(cell.ch);
            s.extend(row.marks(col));
            if cell.style != Default::default() {
                s.push_str(&format!(
                    "{{{:?},{:?},{:?},{:?},{:?}}}",
                    cell.style.fg,
                    cell.style.bg,
                    cell.style.underline_color,
                    cell.style.attrs,
                    t.hyperlink(cell.style.link),
                ));
            }
        }
        s.push_str(if row.wrapped() { "+\n" } else { "\n" });
    }
    s.push_str(&format!(
        "{:?} {:?} {} {:?} {:?} {}",
        t.cursor_position(),
        t.modes(),
        t.alternate_screen(),
        t.title(),
        t.working_directory(),
        t.history_len()
    ));
    s
}

/// A small deterministic random number generator.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}
