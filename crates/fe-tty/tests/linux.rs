//! Types the same bytes into this line discipline and into a pseudo terminal of
//! the machine that runs the tests, and compares the screen and the reads.
//!
//! Skipped, with a message, where Linux or `python3` is missing.

mod common;

use common::Rng;
use fe_abi::tty::{ECHO, ECHOCTL, ICANON, ICRNL, IXON};
use fe_tty::{ReadOp, ReadStep, Tty};
use std::io::Write;
use std::process::{Command, Stdio};

/// Reads one case per line, `prompt input echo ctl icrnl canonical` in hex and
/// digits, and answers with the screen and the reads of a real pseudo terminal.
/// The parts of `input`, separated by `/`, are typed with the canonical mode
/// switched between them. The argument is how long to wait for the screen.
const SCRIPT: &str = r#"
import os, pty, termios, select, sys

wait = float(sys.argv[1])

def drain(fd, wait):
    out = []
    while select.select([fd], [], [], wait)[0]:
        # An empty read is an end of file that was typed. More may follow it.
        out.append(os.read(fd, 65536))
        if len(out) > 500:
            break
    return out

for case in sys.stdin.read().splitlines():
    prompt, data, echo, ctl, icrnl, canonical = case.split(' ')
    master, slave = pty.openpty()
    a = termios.tcgetattr(slave)
    a[0] |= 0o40000
    if icrnl == '0':
        a[0] &= ~termios.ICRNL
    if echo == '0':
        a[3] &= ~termios.ECHO
    if ctl == '0':
        a[3] &= ~termios.ECHOCTL
    if canonical == '0':
        a[3] &= ~termios.ICANON
    a[6][termios.VWERASE] = b'\x17'
    a[6][termios.VMIN] = 1
    a[6][termios.VTIME] = 0
    termios.tcsetattr(slave, termios.TCSANOW, a)
    screen = b''
    if prompt != '-':
        os.write(slave, bytes.fromhex(prompt))
        screen += b''.join(drain(master, wait / 2))
    for index, part in enumerate(data.split('/')):
        if index:
            a[3] ^= termios.ICANON
            a[6][termios.VMIN] = 1
            a[6][termios.VTIME] = 0
            termios.tcsetattr(slave, termios.TCSANOW, a)
        if part != '-':
            os.write(master, bytes.fromhex(part))
            screen += b''.join(drain(master, wait))
    reads = drain(slave, wait / 4)
    # "-" is nothing at all, "e" is one empty read.
    print(screen.hex() or '-', ','.join(r.hex() or 'e' for r in reads) or '-')
    os.close(master)
    os.close(slave)
"#;

/// The screen and what each read returned.
type Seen = (Vec<u8>, Vec<Vec<u8>>);

#[derive(Debug)]
struct Case {
    prompt: Vec<u8>,
    /// The canonical mode is switched between the parts.
    parts: Vec<Vec<u8>>,
    echo: bool,
    echoctl: bool,
    icrnl: bool,
    canonical: bool,
}

impl Case {
    fn new(input: &[u8]) -> Case {
        Case {
            prompt: Vec::new(),
            parts: vec![input.to_vec()],
            echo: true,
            echoctl: true,
            icrnl: true,
            canonical: true,
        }
    }

    fn ours(&self) -> Seen {
        let mut t = Tty::new().unwrap();
        let mut modes = t.termios();
        if !self.echo {
            modes.lflag &= !ECHO;
        }
        if !self.echoctl {
            modes.lflag &= !ECHOCTL;
        }
        if !self.icrnl {
            modes.iflag &= !ICRNL;
        }
        if !self.canonical {
            modes.lflag &= !ICANON;
        }
        // Linux starts with flow control on.
        modes.iflag |= IXON;
        let _ = t.set_termios(modes);
        if !self.prompt.is_empty() {
            let _ = t.write(&self.prompt).unwrap();
        }
        let mut screen = Vec::new();
        for (index, part) in self.parts.iter().enumerate() {
            if index > 0 {
                modes.lflag ^= ICANON;
                let _ = t.set_termios(modes);
            }
            common::type_in(&mut t, part);
            screen.extend(common::screen(&mut t));
        }
        let mut reads = Vec::new();
        let mut buf = [0; 65536];
        let mut op = ReadOp::new(true);
        while let Ok(out) = t.read(&mut op, &mut buf, 0) {
            let ReadStep::Done(n) = out.value else { break };
            reads.push(buf[..n].to_vec());
        }
        (screen, reads)
    }
}

fn hex(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return "-".into();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    if text == "-" {
        return Vec::new();
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

fn host_pty_supports_echoctl() -> Option<bool> {
    let probe = r#"
import os, pty, select, termios
m, s = pty.openpty()
a = termios.tcgetattr(s)
a[3] |= termios.ECHO | termios.ECHOCTL | termios.ICANON
termios.tcsetattr(s, termios.TCSANOW, a)
os.write(m, b'')
out = b''
while select.select([m], [], [], 0.05)[0]:
    out += os.read(m, 64)
os.close(m)
os.close(s)
print('ok' if out == b'^A' else 'no')
"#;
    let output = Command::new("python3")
        .args(["-I", "-c", probe])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim() == "ok")
}

fn linux(cases: &[&Case], wait: f64) -> Option<Vec<Seen>> {
    if !cfg!(target_os = "linux") {
        eprintln!("skipped: not Linux");
        return None;
    }
    match host_pty_supports_echoctl() {
        None => {
            eprintln!("skipped: python3 not found or PTY unavailable");
            return None;
        }
        Some(false) => {
            eprintln!("skipped: host PTY does not implement ECHOCTL");
            return None;
        }
        Some(true) => {}
    }
    let child = Command::new("python3")
        .args(["-I", "-c", SCRIPT, &wait.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn();
    let Ok(mut child) = child else {
        eprintln!("skipped: python3 not found");
        return None;
    };
    let mut request = String::new();
    for c in cases {
        let parts: Vec<String> = c.parts.iter().map(|p| hex(p)).collect();
        request += &format!(
            "{} {} {} {} {} {}\n",
            hex(&c.prompt),
            parts.join("/"),
            u8::from(c.echo),
            u8::from(c.echoctl),
            u8::from(c.icrnl),
            u8::from(c.canonical)
        );
    }
    // The script reads all cases before it answers, so this cannot block.
    child
        .stdin
        .take()
        .unwrap()
        .write_all(request.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "the script failed");
    let answers = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| {
            let (screen, reads) = line.split_once(' ').unwrap();
            let reads = if reads == "-" {
                Vec::new()
            } else {
                reads
                    .split(',')
                    .map(|r| if r == "e" { Vec::new() } else { unhex(r) })
                    .collect()
            };
            (unhex(screen), reads)
        })
        .collect::<Vec<_>>();
    assert_eq!(answers.len(), cases.len());
    Some(answers)
}

fn text(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(bytes)
}

fn compare(cases: Vec<Case>) {
    let all: Vec<&Case> = cases.iter().collect();
    let Some(answers) = linux(&all, 0.03) else {
        return;
    };
    let differ: Vec<&Case> = all
        .iter()
        .zip(answers)
        .filter(|(case, theirs)| case.ours() != *theirs)
        .map(|(case, _)| *case)
        .collect();
    if differ.is_empty() {
        return;
    }
    // A busy machine can be slow to deliver. Ask again with more patience.
    let again = &differ[..differ.len().min(20)];
    let answers = linux(again, 0.4).unwrap();
    let mut wrong = 0;
    for (case, (screen, reads)) in again.iter().zip(answers) {
        let (our_screen, our_reads) = case.ours();
        if our_screen == screen && our_reads == reads {
            continue;
        }
        wrong += 1;
        let parts: Vec<_> = case.parts.iter().map(|p| text(p)).collect();
        eprintln!(
            "{case:?}\n  typed  {parts:?}\n  screen {:?}\n  linux  {:?}\n  reads  {:?}\n  linux  {:?}",
            text(&our_screen),
            text(&screen),
            our_reads.iter().map(|r| text(r)).collect::<Vec<_>>(),
            reads.iter().map(|r| text(r)).collect::<Vec<_>>(),
        );
    }
    assert!(
        wrong == 0 && differ.len() <= again.len(),
        "{} of {} cases differ",
        differ.len(),
        cases.len()
    );
}

#[test]
fn chosen_sequences_behave_as_on_linux() {
    let inputs: &[&[u8]] = &[
        b"abc\x7f\n",
        "é\x7f\n".as_bytes(),
        b"a\x01\x7f\n",
        b"a\tb\x7f\x7f\n",
        b"ab\tcd\t\x7f\x7f\x7f\x7f\n",
        b"ab c\x15xy\n",
        b"a\tb\x01\x15z\n",
        b"foo-bar  \x17\n",
        b"foo bar.\x17\n",
        b"a_1 b_2\x17\x17c\n",
        b"abc\x04",
        b"\x04",
        b"ab\x04\x04",
        b"ab\x04\x7fc\n",
        b"x\ry\n",
        b"\x03",
        b"\x1c",
        b"\x1a",
        b"ab\x08\n",
        b"a\x00b\x1b[A\n",
        b"\x7f\x15\x17\n",
        b"one\ntwo\x7f\x7f\x7f\x7f\n\n\x04",
        b"\t\t\x7f\x7f\n",
        b"a\x13b\x11c\n",
        b"\x13typed while stopped\n\x11",
        b"\x13hidden",
    ];
    let mut cases: Vec<Case> = inputs.iter().map(|i| Case::new(i)).collect();
    for input in [b"ab\x7f\x01\x03\t\x7fc\r\n" as &[u8], b"q\x01\t\x7f\x15w\n"] {
        for (echo, echoctl, icrnl) in [
            (false, true, true),
            (true, false, true),
            (true, true, false),
        ] {
            // A signal character drops echo that Linux has not yet shown, so
            // cases with one in the middle only compare with echo off.
            if echo && input.contains(&3) {
                continue;
            }
            cases.push(Case {
                echo,
                echoctl,
                icrnl,
                ..Case::new(input)
            });
        }
    }
    for prompt in ["$ ", "name: ", "12345678901> ", "a\tb"] {
        cases.push(Case {
            prompt: prompt.into(),
            ..Case::new(b"x\ty\t\x7f\x7f\x7f\x7f\x7f\n")
        });
    }
    compare(cases);
}

#[test]
fn a_long_line_behaves_as_on_linux() {
    let cases = [4094, 4095, 4096, 4300]
        .iter()
        .map(|&n| {
            let mut input = vec![b'a'; n];
            input.push(b'\n');
            Case {
                echo: false,
                ..Case::new(&input)
            }
        })
        .collect();
    compare(cases);
}

#[test]
fn random_typing_behaves_as_on_linux() {
    // Wide characters and combining marks are left out: Linux erases one column
    // for any character, this terminal erases as many as the character takes.
    const KEYS: &[&str] = &[
        "a", "b", "Z", "7", "_", " ", " ", "-", ".", "/", "é", "ü", "\t", "\x7f", "\x7f", "\x7f",
        "\x17", "\x15", "\x04", "\r", "\n", "\x01", "\x1b",
    ];
    let mut rng = Rng(0x5EED_0F7E_57ED);
    let cases = (0..300)
        .map(|_| {
            let mut input = String::new();
            for _ in 0..1 + rng.below(30) {
                input += KEYS[rng.below(KEYS.len())];
            }
            let mut case = Case::new(input.as_bytes());
            if rng.below(3) == 0 {
                case.prompt = ["$ ", "> ", "abc: "][rng.below(3)].into();
            }
            case.echoctl = rng.below(8) != 0;
            case
        })
        .collect();
    compare(cases);
}

/// Keys for raw mode: anything that does not send a signal.
const RAW_KEYS: &[&str] = &[
    "a", "b", " ", "é", "漢", "\t", "\x7f", "\x17", "\x15", "\x04", "\r", "\n", "\x01", "\x1b",
    "\0",
];

fn random_text(rng: &mut Rng, keys: &[&str], most: usize) -> Vec<u8> {
    let mut text = String::new();
    for _ in 0..rng.below(most) {
        text += keys[rng.below(keys.len())];
    }
    text.into_bytes()
}

#[test]
fn raw_mode_behaves_as_on_linux() {
    let mut rng = Rng(0x0BAD_5EED_1234);
    let cases = (0..100)
        .map(|_| Case {
            echo: rng.below(3) != 0,
            echoctl: rng.below(4) != 0,
            icrnl: rng.below(4) != 0,
            canonical: false,
            ..Case::new(&random_text(&mut rng, RAW_KEYS, 20))
        })
        .collect();
    compare(cases);
}

#[test]
fn switching_modes_with_input_waiting_behaves_as_on_linux() {
    // No end of file here: Linux hands an unread one to a raw mode reader as a
    // NUL byte, this terminal drops it.
    const KEYS: &[&str] = &["a", "b", "c", " ", "é", "\x7f", "\x17", "\x15", "\r", "\n"];
    let mut rng = Rng(0x1357_9BDF_2468);
    let cases = (0..150)
        .map(|_| {
            let parts = (0..2 + rng.below(3))
                .map(|_| random_text(&mut rng, KEYS, 8))
                .collect();
            Case {
                parts,
                canonical: rng.below(2) == 0,
                ..Case::new(b"")
            }
        })
        .collect();
    compare(cases);
}
