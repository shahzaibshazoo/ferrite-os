//! What a person types in canonical mode, what appears on the screen and what
//! the program gets.

mod common;

use common::*;
use fe_abi::tty::{ECHO, ECHOCTL, ICANON, ICRNL, ONLCR, VEOF, VERASE, VKILL, VWERASE};
use fe_tty::{LINE_MAX, ReadOp, ReadStep};

const BS: &str = "\x08 \x08";

/// Types into a fresh terminal and returns the screen and the reads.
fn run(input: &str) -> (String, Vec<String>) {
    let mut t = tty();
    type_in(&mut t, input.as_bytes());
    let echo = String::from_utf8(screen(&mut t)).unwrap();
    let lines = reads(&mut t)
        .into_iter()
        .map(|r| String::from_utf8(r).unwrap())
        .collect();
    (echo, lines)
}

fn expect(input: &str, echo: &str, lines: &[&str]) {
    let (got_echo, got_lines) = run(input);
    assert_eq!(got_echo, echo, "echo of {input:?}");
    assert_eq!(got_lines, lines, "lines of {input:?}");
}

#[test]
fn a_line_is_only_readable_after_enter() {
    let mut t = tty();
    type_in(&mut t, b"ls -l");
    assert_eq!(screen(&mut t), b"ls -l");
    assert_eq!(read_up_to(&mut t, 100), None);
    assert_eq!(t.bytes_ready(), 0);
    type_in(&mut t, b"\r");
    assert_eq!(screen(&mut t), b"\r\n");
    assert_eq!(t.bytes_ready(), 6);
    assert_eq!(read_up_to(&mut t, 100).unwrap(), b"ls -l\n");
}

#[test]
fn erase_characters_of_every_width() {
    expect("abc\x7f\n", &format!("abc{BS}\r\n"), &["ab\n"]);
    expect("é\x7f\n", &format!("é{BS}\r\n"), &["\n"]);
    // A wide character covers two columns.
    expect("a漢\x7f\n", &format!("a漢{BS}{BS}\r\n"), &["a\n"]);
    expect("😀x\x7f\x7f\n", &format!("😀x{BS}{BS}{BS}\r\n"), &["\n"]);
    // A combining mark goes together with the character below it.
    expect("ae\u{301}\x7f\n", &format!("ae\u{301}{BS}\r\n"), &["a\n"]);
    // A mark with nothing below it takes no column.
    expect("\u{301}\x7f\n", "\u{301}\r\n", &["\n"]);
    // Urdu letters with a short vowel.
    expect("اُ\x7f\n", &format!("اُ{BS}\r\n"), &["\n"]);
}

#[test]
fn erase_on_an_empty_line_does_nothing() {
    expect("\x7f\x15\x17\n", "\r\n", &["\n"]);
    // Nor does it reach into the line before.
    expect("a\n\x7f\x7f\n", "a\r\n\r\n", &["a\n", "\n"]);
}

#[test]
fn control_characters_show_as_two_columns() {
    expect("a\x01\x7f\n", &format!("a^A{BS}{BS}\r\n"), &["a\n"]);
    // With VERASE at DEL, Ctrl-H is an ordinary character.
    expect("ab\x08\n", "ab^H\r\n", &["ab\x08\n"]);
    expect("a\0b\x1b\n", "a^@b^[\r\n", &["a\0b\x1b\n"]);
}

#[test]
fn without_echoctl_a_control_character_takes_no_column() {
    let mut t = tty_with(|m| m.lflag &= !ECHOCTL);
    type_in(&mut t, b"a\x01\x7f\n");
    assert_eq!(screen(&mut t), b"a\x01\r\n");
    assert_eq!(reads(&mut t), [b"a\n".to_vec()]);
}

#[test]
fn erasing_a_tab_goes_back_to_where_it_began() {
    expect(
        "a\t\x7f\n",
        &format!("a\t{}\r\n", "\x08".repeat(7)),
        &["a\n"],
    );
    expect("\t\x7f\n", &format!("\t{}\r\n", "\x08".repeat(8)), &["\n"]);
    // The second tab starts after "cd", at column 10.
    expect(
        "ab\tcd\t\x7f\n",
        &format!("ab\tcd\t{}\r\n", "\x08".repeat(6)),
        &["ab\tcd\n"],
    );
    // A wide character and a control character before the tab.
    expect(
        "漢\x01\t\x7f\n",
        &format!("漢^A\t{}\r\n", "\x08".repeat(4)),
        &["漢\x01\n"],
    );
}

#[test]
fn a_tab_after_a_prompt_counts_the_prompt() {
    for (prompt, back) in [
        ("$ ", 5),
        ("\x1b[1;32m$\x1b[0m ", 5),
        ("name: ", 1),
        ("old\r\n", 7),
    ] {
        let mut t = tty();
        let _ = t.write(prompt.as_bytes()).unwrap();
        screen(&mut t);
        type_in(&mut t, b"a\t\x7f");
        assert_eq!(
            screen(&mut t),
            format!("a\t{}", "\x08".repeat(back)).into_bytes(),
            "prompt {prompt:?}"
        );
    }
}

#[test]
fn kill_erases_the_whole_line() {
    expect(
        "ab c\x15xy\n",
        &format!("ab c{BS}{BS}{BS}{BS}xy\r\n"),
        &["xy\n"],
    );
    expect("漢\x15\n", &format!("漢{BS}{BS}\r\n"), &["\n"]);
    // Only the line being typed.
    expect(
        "one\ntwo\x15\n",
        &format!("one\r\ntwo{BS}{BS}{BS}\r\n"),
        &["one\n", "\n"],
    );
}

#[test]
fn word_erase() {
    let five = BS.repeat(5);
    expect(
        "foo-bar  \x17\n",
        &format!("foo-bar  {five}\r\n"),
        &["foo-\n"],
    );
    let four = BS.repeat(4);
    expect(
        "foo bar.\x17\n",
        &format!("foo bar.{four}\r\n"),
        &["foo \n"],
    );
    for (typed, left) in [
        ("cat /etc/passwd\x17", "cat /etc/"),
        ("a_b c_d\x17", "a_b "),
        ("x   \x17", ""),
        ("...\x17", ""),
        ("salut écoute\x17", "salut "),
        ("ab cafe\u{301}\x17", "ab "),
        ("hello 漢字\x17", "hello "),
        ("one two\x17\x17", ""),
    ] {
        let (_, lines) = run(&format!("{typed}\n"));
        assert_eq!(lines, [format!("{left}\n")], "{typed:?}");
    }
}

#[test]
fn end_of_file() {
    // At the start of a line: a read of 0 bytes, once.
    let mut t = tty();
    type_in(&mut t, b"\x04");
    assert_eq!(screen(&mut t), b"");
    assert_eq!(read_up_to(&mut t, 10).unwrap(), b"");
    assert_eq!(read_up_to(&mut t, 10), None);

    // In the middle of a line: the line without a newline.
    expect("abc\x04", "abc", &["abc"]);
    // Twice: the text, then end of file.
    expect("ab\x04\x04", "ab", &["ab", ""]);
    // Erase cannot reach what has been sent.
    expect("ab\x04\x7fc\n", "abc\r\n", &["ab", "c\n"]);
}

#[test]
fn end_of_file_is_consumed_with_a_read_that_just_fits() {
    let mut t = tty();
    type_in(&mut t, b"abc\x04zz\n");
    assert_eq!(read_up_to(&mut t, 3).unwrap(), b"abc");
    assert_eq!(read_up_to(&mut t, 3).unwrap(), b"zz\n");
    assert_eq!(read_up_to(&mut t, 3), None);
}

#[test]
fn each_read_returns_at_most_one_line() {
    let mut t = tty();
    type_in(&mut t, b"hello\nworld\n");
    assert_eq!(read_up_to(&mut t, 2).unwrap(), b"he");
    assert_eq!(read_up_to(&mut t, 100).unwrap(), b"llo\n");
    assert_eq!(read_up_to(&mut t, 100).unwrap(), b"world\n");
    // An empty buffer takes nothing, not even an end of file.
    type_in(&mut t, b"\x04");
    assert_eq!(read_up_to(&mut t, 0).unwrap(), b"");
    assert_eq!(read_up_to(&mut t, 1).unwrap(), b"");
    assert_eq!(read_up_to(&mut t, 1), None);
}

#[test]
fn a_waiting_canonical_read_has_no_deadline() {
    let mut t = tty();
    let mut op = ReadOp::new(false);
    let mut buf = [0; 16];
    let step = t.read(&mut op, &mut buf, 5).unwrap().value;
    assert_eq!(step, ReadStep::Wait { deadline: None });
    type_in(&mut t, b"par");
    let step = t.read(&mut op, &mut buf, 6).unwrap().value;
    assert_eq!(step, ReadStep::Wait { deadline: None });
    let out = t.input(b"t\n");
    assert!(out.effects.terminal_readable);
    assert_eq!(
        t.read(&mut op, &mut buf, 7).unwrap().value,
        ReadStep::Done(5)
    );
}

#[test]
fn without_echo_nothing_appears() {
    let mut t = tty_with(|m| m.lflag &= !ECHO);
    type_in(&mut t, b"pass\x7fw\x15ab\x17secret\t\x03x\x7f\nok\n");
    assert_eq!(screen(&mut t), b"");
    assert_eq!(reads(&mut t), [b"\n".to_vec(), b"ok\n".to_vec()]);
}

#[test]
fn carriage_return_translation_can_be_switched_off() {
    expect("x\ry\n", "x\r\ny\r\n", &["x\n", "y\n"]);
    let mut t = tty_with(|m| m.iflag &= !ICRNL);
    type_in(&mut t, b"x\ry\n");
    assert_eq!(screen(&mut t), b"x^My\r\n");
    assert_eq!(reads(&mut t), [b"x\ry\n".to_vec()]);
}

#[test]
fn newline_translation_can_be_switched_off() {
    let mut t = tty_with(|m| m.oflag &= !ONLCR);
    type_in(&mut t, b"a\n");
    let _ = t.write(b"b\nc\r\n").unwrap();
    assert_eq!(screen(&mut t), b"a\nb\nc\r\n");
}

#[test]
fn changed_control_characters_are_used() {
    let mut t = tty_with(|m| {
        m.cc[VERASE] = 8;
        m.cc[VKILL] = b'@';
        m.cc[VWERASE] = 1;
        m.cc[VEOF] = b'!';
    });
    type_in(&mut t, b"abc\x08\x7f@one two\x01!");
    assert_eq!(reads(&mut t), [b"one ".to_vec()]);
}

#[test]
fn a_control_character_of_zero_is_switched_off() {
    let mut t = tty_with(|m| {
        m.cc = [0; 12];
        m.lflag |= ICANON;
    });
    t.acquire(3, 3).unwrap();
    let out = t.input(b"a\0\x03\x7f\x04\x15\n");
    assert!(out.effects.signals().is_empty());
    assert_eq!(reads(&mut t), [b"a\0\x03\x7f\x04\x15\n".to_vec()]);
}

#[test]
fn a_long_line_is_cut_but_can_still_be_edited_and_entered() {
    for typed in [LINE_MAX - 2, LINE_MAX - 1, LINE_MAX, 5000] {
        let mut t = tty_with(|m| m.lflag &= !ECHO);
        type_in(&mut t, &vec![b'a'; typed]);
        type_in(&mut t, b"\n");
        let line = read_up_to(&mut t, 2 * LINE_MAX).unwrap();
        assert_eq!(line.len(), typed.min(LINE_MAX - 1) + 1, "typed {typed}");
        assert_eq!(line.last(), Some(&b'\n'));
    }
    // Erase works on a full line, and the freed room can be used again.
    let mut t = tty();
    type_in(&mut t, &vec![b'a'; 6000]);
    screen(&mut t);
    type_in(&mut t, b"\x7fzz\n");
    assert_eq!(screen(&mut t), format!("{BS}z\r\n").into_bytes());
    let line = read_up_to(&mut t, 2 * LINE_MAX).unwrap();
    assert_eq!(line.len(), LINE_MAX);
    assert!(line.ends_with(b"az\n"));
}

#[test]
fn a_full_line_never_splits_a_character() {
    for fill in LINE_MAX - 6..LINE_MAX {
        let mut t = tty_with(|m| m.lflag &= !ECHO);
        type_in(&mut t, &vec![b'a'; fill]);
        type_in(&mut t, "漢é😀b".as_bytes());
        type_in(&mut t, b"\n");
        let line = read_up_to(&mut t, 2 * LINE_MAX).unwrap();
        assert!(line.len() <= LINE_MAX);
        std::str::from_utf8(&line).unwrap_or_else(|e| panic!("fill {fill}: {e}"));
    }
}

#[test]
fn killing_a_full_line_echoes_all_of_it() {
    let mut t = tty();
    type_in(&mut t, &vec![b'a'; 5000]);
    screen(&mut t);
    type_in(&mut t, b"\x15\n");
    assert_eq!(screen(&mut t).len(), (LINE_MAX - 1) * 3 + 2);
    assert_eq!(reads(&mut t), [b"\n".to_vec()]);
}

#[test]
fn broken_utf8_is_edited_byte_by_byte() {
    let mut t = tty();
    type_in(&mut t, b"a\xff\x80\x7f\x7f\n");
    assert_eq!(reads(&mut t), [b"a\n".to_vec()]);
    // An unfinished character is one unit.
    type_in(&mut t, b"a\xe6\xbc\x7f\n");
    assert_eq!(reads(&mut t), [b"a\n".to_vec()]);
}
