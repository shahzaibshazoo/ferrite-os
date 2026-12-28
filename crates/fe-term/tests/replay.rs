//! Output of real programs, recorded with `script` in a terminal that said it
//! was `xterm-256color`, then replayed.
//!
//! The expected screens in `recordings/*.screen` were taken from a second,
//! independent terminal (tmux) given the same bytes. For programs that use the
//! alternate screen the comparison is made just before they leave it.

mod common;

use common::*;
use fe_term::Terminal;

struct Recording {
    name: &'static str,
    data: &'static [u8],
    screen: &'static str,
    rows: usize,
    cols: usize,
    /// The screen is compared before the last occurrence of these bytes.
    until: &'static [u8],
}

const LEAVE: &[u8] = b"\x1b[?1049l";

macro_rules! recording {
    ($name:literal, $rows:literal, $cols:literal, $until:expr) => {
        Recording {
            name: $name,
            data: include_bytes!(concat!("recordings/", $name, ".bin")),
            screen: include_str!(concat!("recordings/", $name, ".screen")),
            rows: $rows,
            cols: $cols,
            until: $until,
        }
    };
}

fn recordings() -> [Recording; 7] {
    [
        recording!("ls", 24, 80, b""),
        recording!("top", 24, 80, b"\x1b[?1l\x1b>"),
        recording!("less", 24, 80, LEAVE),
        recording!("nano", 24, 80, LEAVE),
        recording!("vim", 24, 80, LEAVE),
        recording!("whiptail", 20, 60, LEAVE),
        recording!("tmux", 24, 80, b"\x1b[H\x1b[2J"),
    ]
}

impl Recording {
    fn split(&self) -> usize {
        if self.until.is_empty() {
            return self.data.len();
        }
        self.data
            .windows(self.until.len())
            .rposition(|w| w == self.until)
            .expect("the marker is in the recording")
    }
}

fn screen_and_cursor(t: &Terminal) -> String {
    let (row, col) = t.cursor_position();
    format!("{}\ncursor {row} {col}\n", t.dump().trim_end_matches('\n'))
}

#[test]
fn screens_match() {
    for r in recordings() {
        let mut t = Terminal::new(r.rows, r.cols);
        t.feed(&r.data[..r.split()]);
        assert_eq!(screen_and_cursor(&t), r.screen, "{}", r.name);
    }
}

#[test]
fn programs_leave_the_terminal_usable() {
    for r in recordings() {
        let mut t = Terminal::new(r.rows, r.cols);
        t.feed(r.data);
        let m = t.modes();
        assert!(!t.alternate_screen(), "{}", r.name);
        assert!(m.cursor_visible && m.autowrap, "{}", r.name);
        assert!(!m.app_cursor && !m.app_keypad && !m.origin, "{}", r.name);
        assert!(!m.synchronized, "{}", r.name);
        assert_eq!(m.mouse, fe_term::MouseMode::Off, "{}", r.name);
    }
}

#[test]
fn colours_and_styles_of_the_programs() {
    use fe_term::{Attrs, Color};
    let find = |name: &str, needle: &str| {
        let r = recordings()
            .into_iter()
            .find(|r| r.name == name)
            .expect("known recording");
        let mut t = Terminal::new(r.rows, r.cols);
        t.feed(&r.data[..r.split()]);
        let m = t.search(needle, true, 1);
        let start = m
            .first()
            .unwrap_or_else(|| panic!("{name}: {needle}"))
            .start;
        t.line(start.line).unwrap().cells()[start.col].style
    };
    let dir = find("ls", "assets/");
    assert_eq!(dir.fg, Color::Indexed(4));
    assert!(dir.attrs.contains(Attrs::BOLD));
    let comment = find("vim", "/// Count");
    assert_ne!(comment.fg, Color::Default, "syntax colouring");
    let title = find("nano", "GNU nano");
    assert!(title.attrs.contains(Attrs::INVERSE));
    let status = find("tmux", "[demo]");
    assert_eq!(status.bg, Color::Indexed(2));
}

#[test]
fn any_split_gives_the_same_result() {
    let mut rng = Rng(7);
    for r in recordings() {
        let mut whole = Terminal::new(r.rows, r.cols);
        whole.feed(r.data);
        for round in 0..20 {
            let mut t = Terminal::new(r.rows, r.cols);
            let mut rest = r.data;
            while !rest.is_empty() {
                let n = if round == 0 { 1 } else { 1 + rng.below(64) };
                let (part, more) = rest.split_at(n.min(rest.len()));
                t.feed(part);
                rest = more;
            }
            assert_eq!(state(&t), state(&whole), "{}", r.name);
        }
    }
}

#[test]
fn replay_at_other_sizes_with_resizes_in_between() {
    let mut rng = Rng(99);
    for r in recordings() {
        for _ in 0..40 {
            let mut t = Terminal::new(1 + rng.below(50), 1 + rng.below(120));
            for part in r.data.chunks(97) {
                t.feed(part);
                if rng.below(6) == 0 {
                    t.resize(1 + rng.below(50), 1 + rng.below(120));
                }
                t.take_damage();
            }
        }
    }
}
