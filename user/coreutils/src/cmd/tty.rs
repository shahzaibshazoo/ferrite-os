//! `tty` and `stty`: terminal identification and line discipline settings.

use core::fmt::Write as _;

use fe_ulib::abi::tty::{
    ECHO, ECHOCTL, ICANON, ICRNL, ISIG, IXON, ONLCR, Termios, VEOF, VERASE, VINTR, VKILL, VMIN,
    VQUIT, VSUSP, VTIME, VWERASE, WinSize,
};
use fe_ulib::fs::{File, OpenOptions};
use fe_ulib::io::stdin;
use fe_ulib::poll::{AsFd, RawFd};
use fe_ulib::prelude::*;
use fe_ulib::{fs, term};
use fe_util::args::Command;

use crate::util::{help_only, options, put, quote, usage, warn};

const STTY_HELP: &str = "\
Usage: stty [-F DEVICE] [SETTING]...
  or:  stty [-F DEVICE] [-a | -g]
Print or change terminal characteristics.

Options:
  -a, --all          Print all current settings in human-readable form
  -g, --save         Print all current settings in a stty-readable form
  -F, --file=DEVICE  Open and use the specified DEVICE instead of stdin
      --help         Show this help and exit

Settings:
  size               Print rows and columns
  rows N, cols N     Set terminal rows or columns
  raw, -raw, cooked, sane, cbreak, -cbreak, ek
  [-]icrnl [-]ixon [-]onlcr [-]opost [-]icanon [-]echo [-]isig [-]echoctl
  intr C, quit C, erase C, kill C, eof C, susp C, werase C
  min N, time N
";

/// Best-effort terminal path lookup for standard input.
fn stdin_tty_name() -> String {
    if let Ok(target) = fs::read_link("/proc/self/fd/0")
        && target.starts_with('/')
    {
        return target;
    }
    if let Ok(path) = fe_ulib::env::var("TTY")
        && !path.is_empty()
    {
        return path;
    }
    String::from("/dev/tty")
}

/// The `tty` command.
pub fn tty(args: &[String]) -> i32 {
    let command = Command::new("tty")
        .about("Print the file name of the terminal connected to standard input.")
        .flag('s', "silent", "Print nothing, only return an exit status")
        .flag(None, "quiet", "Same as --silent");
    let matches = match options(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };

    let silent = matches.flag("silent") || matches.flag("quiet");
    if term::is_terminal(&stdin()) {
        if !silent {
            let name = stdin_tty_name();
            put(format!("{name}\n").as_bytes());
        }
        0
    } else {
        if !silent {
            put(b"not a tty\n");
        }
        1
    }
}

enum Device {
    Stdin,
    File(File),
}

impl AsFd for Device {
    fn as_raw_fd(&self) -> RawFd {
        match self {
            Device::Stdin => 0,
            Device::File(f) => f.as_raw_fd(),
        }
    }
}

fn format_cc(b: u8) -> String {
    match b {
        0 => String::from("<undef>"),
        1..=26 => format!("^{}", char::from(b'A' + b - 1)),
        27 => String::from("^["),
        28 => String::from("^\\"),
        29 => String::from("^]"),
        30 => String::from("^^"),
        31 => String::from("^_"),
        127 => String::from("^?"),
        0x20..=0x7e => String::from(char::from(b)),
        _ => format!("0x{b:02x}"),
    }
}

fn parse_cc(text: &str) -> Option<u8> {
    if text.eq_ignore_ascii_case("undef") || text == "^-" {
        return Some(0);
    }
    if let Some(rest) = text.strip_prefix('^')
        && rest.len() == 1
    {
        let b = rest.as_bytes()[0];
        return match b {
            b'?' => Some(127),
            b'@' => Some(0),
            b'a'..=b'z' => Some(b - b'a' + 1),
            b'A'..=b'Z' => Some(b - b'A' + 1),
            b'[' => Some(27),
            b'\\' => Some(28),
            b']' => Some(29),
            b'^' => Some(30),
            b'_' => Some(31),
            _ => None,
        };
    }
    if text.len() == 1 {
        return Some(text.as_bytes()[0]);
    }
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        return u8::from_str_radix(hex, 16).ok();
    }
    if text.starts_with('0') && text.len() > 1 {
        return u8::from_str_radix(&text[1..], 8).ok();
    }
    text.parse::<u8>().ok()
}

fn format_saved(t: &Termios) -> String {
    let mut out = format!("{:x}:{:x}:{:x}", t.iflag, t.oflag, t.lflag);
    for c in t.cc {
        let _ = write!(out, ":{c:x}");
    }
    out
}

fn parse_saved(s: &str) -> Option<Termios> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 3 + 12 {
        return None;
    }
    let iflag = u32::from_str_radix(parts[0], 16).ok()?;
    let oflag = u32::from_str_radix(parts[1], 16).ok()?;
    let lflag = u32::from_str_radix(parts[2], 16).ok()?;
    let mut cc = [0u8; 12];
    for (i, slot) in cc.iter_mut().enumerate() {
        *slot = u8::from_str_radix(parts[3 + i], 16).ok()?;
    }
    Some(Termios {
        iflag,
        oflag,
        lflag,
        cc,
    })
}

fn flag_str(on: bool, name: &str) -> String {
    if on {
        String::from(name)
    } else {
        format!("-{name}")
    }
}

fn print_all(t: &Termios, ws: Option<WinSize>) {
    let mut out = String::new();
    match ws {
        Some(w) => {
            let _ = writeln!(
                out,
                "speed 38400 baud; rows {}; columns {};",
                w.rows, w.cols
            );
        }
        None => {
            let _ = writeln!(out, "speed 38400 baud;");
        }
    }
    let _ = writeln!(
        out,
        "intr = {}; quit = {}; erase = {}; kill = {}; eof = {}; susp = {}; werase = {}; min = {}; time = {};",
        format_cc(t.cc[VINTR]),
        format_cc(t.cc[VQUIT]),
        format_cc(t.cc[VERASE]),
        format_cc(t.cc[VKILL]),
        format_cc(t.cc[VEOF]),
        format_cc(t.cc[VSUSP]),
        format_cc(t.cc[VWERASE]),
        t.cc[VMIN],
        t.cc[VTIME],
    );
    let _ = writeln!(
        out,
        "{} {}",
        flag_str(t.iflag & ICRNL != 0, "icrnl"),
        flag_str(t.iflag & IXON != 0, "ixon"),
    );
    let _ = writeln!(out, "{}", flag_str(t.oflag & ONLCR != 0, "onlcr"));
    let _ = writeln!(
        out,
        "{} {} {} {}",
        flag_str(t.lflag & ISIG != 0, "isig"),
        flag_str(t.lflag & ICANON != 0, "icanon"),
        flag_str(t.lflag & ECHO != 0, "echo"),
        flag_str(t.lflag & ECHOCTL != 0, "echoctl"),
    );
    put(out.as_bytes());
}

fn print_short(t: &Termios) {
    let def = Termios::default();
    let mut out = String::from("speed 38400 baud;\n");
    let mut diffs = Vec::new();
    for (name, mask, val, def_val) in [
        ("icrnl", ICRNL, t.iflag, def.iflag),
        ("ixon", IXON, t.iflag, def.iflag),
        ("onlcr", ONLCR, t.oflag, def.oflag),
        ("isig", ISIG, t.lflag, def.lflag),
        ("icanon", ICANON, t.lflag, def.lflag),
        ("echo", ECHO, t.lflag, def.lflag),
        ("echoctl", ECHOCTL, t.lflag, def.lflag),
    ] {
        if (val & mask) != (def_val & mask) {
            diffs.push(flag_str(val & mask != 0, name));
        }
    }
    if !diffs.is_empty() {
        out.push_str(&diffs.join(" "));
        out.push('\n');
    }
    put(out.as_bytes());
}

/// The `stty` command.
pub fn stty(args: &[String]) -> i32 {
    if help_only(args, STTY_HELP) {
        return 0;
    }

    let mut show_all = false;
    let mut show_save = false;
    let mut file_path: Option<String> = None;
    let mut settings: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--help" => {
                put(STTY_HELP.as_bytes());
                return 0;
            }
            "-a" | "--all" => show_all = true,
            "-g" | "--save" => show_save = true,
            "-F" | "--file" => {
                i += 1;
                let Some(path) = args.get(i) else {
                    return usage("stty", "option '-F' needs a value");
                };
                file_path = Some(path.clone());
            }
            _ if a.starts_with("--file=") => {
                file_path = Some(String::from(&a["--file=".len()..]));
            }
            _ if a.starts_with("-F") && a.len() > 2 => {
                file_path = Some(String::from(&a[2..]));
            }
            "--" => {
                settings.extend(args[i + 1..].iter().cloned());
                break;
            }
            _ => settings.push(args[i].clone()),
        }
        i += 1;
    }

    if (show_all || show_save) && !settings.is_empty() {
        return usage(
            "stty",
            "when specifying an output style, modes may not be set",
        );
    }
    if show_all && show_save {
        return usage(
            "stty",
            "the options for verbose and stty-readable output styles are mutually exclusive",
        );
    }

    let (dev, dev_name) = match &file_path {
        Some(path) => match OpenOptions::new().read(true).open(path) {
            Ok(f) => (Device::File(f), path.as_str()),
            Err(e) => {
                warn!("stty", "{path}: {e}");
                return 1;
            }
        },
        None => (Device::Stdin, "standard input"),
    };

    let mut current = match term::attributes(&dev) {
        Ok(t) => t,
        Err(e) => {
            warn!("stty", "{dev_name}: {e}");
            return 1;
        }
    };
    let ws = term::size(&dev).ok();

    if show_all {
        print_all(&current, ws);
        return 0;
    }
    if show_save {
        put(format!("{}\n", format_saved(&current)).as_bytes());
        return 0;
    }
    if settings.is_empty() {
        print_short(&current);
        return 0;
    }

    let mut changed_termios = false;
    let mut new_ws = ws.unwrap_or_default();
    let mut changed_ws = false;

    let mut idx = 0;
    while idx < settings.len() {
        let tok = settings[idx].as_str();
        idx += 1;

        if tok == "size" {
            if changed_ws {
                if let Err(e) = term::set_size(&dev, new_ws) {
                    warn!("stty", "{dev_name}: {e}");
                    return 1;
                }
                changed_ws = false;
            }
            match term::size(&dev) {
                Ok(w) => put(format!("{} {}\n", w.rows, w.cols).as_bytes()),
                Err(e) => {
                    warn!("stty", "{dev_name}: {e}");
                    return 1;
                }
            }
            continue;
        }
        if tok == "rows" || tok == "cols" || tok == "columns" {
            let Some(val_s) = settings.get(idx) else {
                return usage("stty", format_args!("missing argument to {}", quote(tok)));
            };
            idx += 1;
            let Ok(val) = val_s.parse::<u16>() else {
                return usage(
                    "stty",
                    format_args!("invalid integer argument {}", quote(val_s)),
                );
            };
            if tok == "rows" {
                new_ws.rows = val;
            } else {
                new_ws.cols = val;
            }
            changed_ws = true;
            continue;
        }

        if let Some(restored) = parse_saved(tok) {
            current = restored;
            changed_termios = true;
            continue;
        }

        match tok {
            "raw" => {
                let cc = current.cc;
                current = Termios {
                    cc,
                    ..Termios::raw()
                };
                current.cc[VMIN] = 1;
                current.cc[VTIME] = 0;
                changed_termios = true;
            }
            "-raw" | "cooked" | "sane" => {
                current = Termios::default();
                changed_termios = true;
            }
            "cbreak" => {
                current.lflag &= !ICANON;
                current.cc[VMIN] = 1;
                current.cc[VTIME] = 0;
                changed_termios = true;
            }
            "-cbreak" => {
                current.lflag |= ICANON;
                changed_termios = true;
            }
            "ek" => {
                let def = Termios::default();
                current.cc[VERASE] = def.cc[VERASE];
                current.cc[VKILL] = def.cc[VKILL];
                changed_termios = true;
            }
            "intr" | "quit" | "erase" | "kill" | "eof" | "susp" | "werase" => {
                let Some(val_s) = settings.get(idx) else {
                    return usage("stty", format_args!("missing argument to {}", quote(tok)));
                };
                idx += 1;
                let Some(byte) = parse_cc(val_s) else {
                    return usage("stty", format_args!("invalid character {}", quote(val_s)));
                };
                let slot = match tok {
                    "intr" => VINTR,
                    "quit" => VQUIT,
                    "erase" => VERASE,
                    "kill" => VKILL,
                    "eof" => VEOF,
                    "susp" => VSUSP,
                    "werase" => VWERASE,
                    _ => unreachable!(),
                };
                current.cc[slot] = byte;
                changed_termios = true;
            }
            "min" | "time" => {
                let Some(val_s) = settings.get(idx) else {
                    return usage("stty", format_args!("missing argument to {}", quote(tok)));
                };
                idx += 1;
                let Ok(byte) = val_s.parse::<u8>() else {
                    return usage(
                        "stty",
                        format_args!("invalid integer argument {}", quote(val_s)),
                    );
                };
                if tok == "min" {
                    current.cc[VMIN] = byte;
                } else {
                    current.cc[VTIME] = byte;
                }
                changed_termios = true;
            }
            _ => {
                let (clear, name) = match tok.strip_prefix('-') {
                    Some(rest) => (true, rest),
                    None => (false, tok),
                };
                let applied = apply_flag(&mut current, name, !clear);
                if !applied {
                    return usage("stty", format_args!("invalid argument {}", quote(tok)));
                }
                changed_termios = true;
            }
        }
    }

    if changed_termios && let Err(e) = term::set_attributes(&dev, &current) {
        warn!("stty", "{dev_name}: {e}");
        return 1;
    }
    if changed_ws && let Err(e) = term::set_size(&dev, new_ws) {
        warn!("stty", "{dev_name}: {e}");
        return 1;
    }
    0
}

fn apply_flag(t: &mut Termios, name: &str, on: bool) -> bool {
    let set = |field: &mut u32, mask: u32| {
        if on {
            *field |= mask;
        } else {
            *field &= !mask;
        }
    };
    match name {
        "icrnl" => set(&mut t.iflag, ICRNL),
        "ixon" => set(&mut t.iflag, IXON),
        "onlcr" | "opost" => set(&mut t.oflag, ONLCR),
        "icanon" => set(&mut t.lflag, ICANON),
        "echo" => set(&mut t.lflag, ECHO),
        "isig" => set(&mut t.lflag, ISIG),
        "echoctl" | "ctlecho" => set(&mut t.lflag, ECHOCTL),
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_termios_round_trips() {
        let def = Termios::default();
        let saved = format_saved(&def);
        assert_eq!(parse_saved(&saved), Some(def));
        assert_eq!(parse_saved("bad"), None);
    }

    #[test]
    fn control_character_parsing_and_formatting() {
        assert_eq!(parse_cc("^C"), Some(3));
        assert_eq!(parse_cc("^c"), Some(3));
        assert_eq!(parse_cc("^?"), Some(127));
        assert_eq!(parse_cc("undef"), Some(0));
        assert_eq!(parse_cc("8"), Some(b'8'));
        assert_eq!(parse_cc("0"), Some(b'0'));
        assert_eq!(parse_cc("0x08"), Some(8));
        assert_eq!(format_cc(3), "^C");
        assert_eq!(format_cc(127), "^?");
        assert_eq!(format_cc(0), "<undef>");
    }

    #[test]
    fn help_flags_return_zero() {
        assert_eq!(tty(&[String::from("--help")]), 0);
        assert_eq!(stty(&[String::from("--help")]), 0);
    }
}
