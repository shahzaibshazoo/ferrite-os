//! Conditional and truth builtins: `test`, `[`, `true`, `false`, and `:`.

use fe_ulib::abi::fs::FileType;
use fe_ulib::prelude::*;
use fe_ulib::{fs, process, term};

use crate::shell::{Exec, SET_OPTIONS, Shell};
use crate::vars::Value;

use super::parse_i64;

/// `true` and `:`
pub fn always_true() -> Exec<i32> {
    Ok(0)
}

/// `false`
pub fn always_false() -> Exec<i32> {
    Ok(1)
}

fn is_unary(op: &str) -> bool {
    matches!(
        op,
        "-a" | "-b"
            | "-c"
            | "-d"
            | "-e"
            | "-f"
            | "-g"
            | "-h"
            | "-k"
            | "-L"
            | "-n"
            | "-N"
            | "-o"
            | "-O"
            | "-G"
            | "-p"
            | "-r"
            | "-s"
            | "-S"
            | "-t"
            | "-u"
            | "-v"
            | "-w"
            | "-x"
            | "-z"
    )
}

fn is_binary(op: &str) -> bool {
    matches!(
        op,
        "=" | "=="
            | "!="
            | "<"
            | ">"
            | "-eq"
            | "-ne"
            | "-lt"
            | "-le"
            | "-gt"
            | "-ge"
            | "-nt"
            | "-ot"
            | "-ef"
    )
}

/// Check read (4), write (2), or execute (1) permission against file metadata.
pub(super) fn check_access(meta: &fs::Metadata, bit: u32) -> bool {
    let uid = process::getuid();
    let mode = meta.mode();
    if uid == 0 {
        if bit == 1 {
            return meta.is_dir() || (mode & 0o111 != 0);
        }
        return true;
    }
    let shift = if meta.uid() == uid {
        6
    } else if meta.gid() == process::getgid() {
        3
    } else {
        0
    };
    (mode >> shift) & bit != 0
}

fn eval_unary(shell: &Shell, op: &str, arg: &str) -> Result<bool, String> {
    Ok(match op {
        "-z" => arg.is_empty(),
        "-n" => !arg.is_empty(),
        "-e" | "-a" => fs::metadata(arg).is_ok(),
        "-f" => fs::metadata(arg).is_ok_and(|m| m.file_type().kind() == FileType::File),
        "-d" => fs::metadata(arg).is_ok_and(|m| m.file_type().kind() == FileType::Dir),
        "-L" | "-h" => {
            fs::symlink_metadata(arg).is_ok_and(|m| m.file_type().kind() == FileType::Symlink)
        }
        "-b" => fs::metadata(arg).is_ok_and(|m| m.file_type().kind() == FileType::BlockDev),
        "-c" => fs::metadata(arg).is_ok_and(|m| m.file_type().kind() == FileType::CharDev),
        "-p" => fs::metadata(arg).is_ok_and(|m| m.file_type().kind() == FileType::Pipe),
        "-S" => fs::metadata(arg).is_ok_and(|m| m.file_type().kind() == FileType::Socket),
        "-s" => fs::metadata(arg).is_ok_and(|m| m.len() > 0),
        "-u" => fs::metadata(arg).is_ok_and(|m| m.mode() & 0o4000 != 0),
        "-g" => fs::metadata(arg).is_ok_and(|m| m.mode() & 0o2000 != 0),
        "-k" => fs::metadata(arg).is_ok_and(|m| m.mode() & 0o1000 != 0),
        "-O" => fs::metadata(arg).is_ok_and(|m| m.uid() == process::getuid()),
        "-G" => fs::metadata(arg).is_ok_and(|m| m.gid() == process::getgid()),
        "-r" => fs::metadata(arg).is_ok_and(|m| check_access(&m, 4)),
        "-w" => fs::metadata(arg).is_ok_and(|m| check_access(&m, 2)),
        "-x" => fs::metadata(arg).is_ok_and(|m| check_access(&m, 1)),
        "-N" => fs::metadata(arg).is_ok_and(|m| m.stat().mtime > m.stat().atime),
        "-t" => {
            let Some(fd) = parse_i64(arg) else {
                return Err(format!("{arg}: integer expression expected"));
            };
            (0..=i32::MAX as i64).contains(&fd) && term::is_terminal(&(fd as i32))
        }
        "-o" => SET_OPTIONS
            .iter()
            .find_map(|&(name, _, opt)| (name == arg).then_some(shell.option(opt)))
            .unwrap_or(false),
        "-v" => {
            if let Some((base, rest)) = arg.split_once('[')
                && let Some(idx_str) = rest.strip_suffix(']')
                && let Some(idx) = parse_i64(idx_str)
            {
                shell.vars.element(base, idx).is_some()
            } else {
                shell
                    .vars
                    .get(arg)
                    .is_some_and(|v| !matches!(v.value, Value::Unset))
            }
        }
        _ => return Err(format!("{op}: unary operator expected")),
    })
}

fn eval_binary(left: &str, op: &str, right: &str) -> Result<bool, String> {
    Ok(match op {
        "=" | "==" => left == right,
        "!=" => left != right,
        "<" => left < right,
        ">" => left > right,
        "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
            let a =
                parse_i64(left).ok_or_else(|| format!("{left}: integer expression expected"))?;
            let b =
                parse_i64(right).ok_or_else(|| format!("{right}: integer expression expected"))?;
            match op {
                "-eq" => a == b,
                "-ne" => a != b,
                "-lt" => a < b,
                "-le" => a <= b,
                "-gt" => a > b,
                "-ge" => a >= b,
                _ => unreachable!(),
            }
        }
        "-nt" => match (fs::metadata(left), fs::metadata(right)) {
            (Ok(a), Ok(b)) => a.stat().mtime > b.stat().mtime,
            (Ok(_), Err(_)) => true,
            _ => false,
        },
        "-ot" => match (fs::metadata(left), fs::metadata(right)) {
            (Ok(a), Ok(b)) => a.stat().mtime < b.stat().mtime,
            (Err(_), Ok(_)) => true,
            _ => false,
        },
        "-ef" => match (fs::metadata(left), fs::metadata(right)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        },
        _ => return Err(format!("{op}: binary operator expected")),
    })
}

/// Evaluate 0..=4 arguments with exact POSIX precedence rules before falling
/// back to the general recursive descent parser.
fn eval_slice(shell: &Shell, args: &[String]) -> Result<bool, String> {
    match args {
        [] => Ok(false),
        [a] => Ok(!a.is_empty()),
        [a, b] => {
            if a == "!" {
                Ok(b.is_empty())
            } else if is_unary(a) {
                eval_unary(shell, a, b)
            } else {
                Err(format!("{a}: unary operator expected"))
            }
        }
        [a, b, c] => {
            if is_binary(b) {
                eval_binary(a, b, c)
            } else if a == "!" {
                Ok(!eval_slice(shell, &args[1..])?)
            } else if a == "(" && c == ")" {
                Ok(!b.is_empty())
            } else if b == "-a" {
                Ok(!a.is_empty() && !c.is_empty())
            } else if b == "-o" {
                Ok(!a.is_empty() || !c.is_empty())
            } else {
                Err(format!("{b}: binary operator expected"))
            }
        }
        [a, _, _, d] => {
            if a == "!" {
                Ok(!eval_slice(shell, &args[1..])?)
            } else if a == "(" && d == ")" {
                eval_slice(shell, &args[1..3])
            } else {
                let mut parser = Parser {
                    shell,
                    args,
                    pos: 0,
                };
                let val = parser.parse_or()?;
                if parser.pos < parser.args.len() {
                    return Err(format!(
                        "too many arguments near `{}'",
                        parser.args[parser.pos]
                    ));
                }
                Ok(val)
            }
        }
        _ => {
            let mut parser = Parser {
                shell,
                args,
                pos: 0,
            };
            let val = parser.parse_or()?;
            if parser.pos < parser.args.len() {
                return Err(format!(
                    "too many arguments near `{}'",
                    parser.args[parser.pos]
                ));
            }
            Ok(val)
        }
    }
}

struct Parser<'a> {
    shell: &'a Shell,
    args: &'a [String],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a str> {
        self.args.get(self.pos).map(String::as_str)
    }

    fn peek_at(&self, offset: usize) -> Option<&'a str> {
        self.args.get(self.pos + offset).map(String::as_str)
    }

    fn parse_or(&mut self) -> Result<bool, String> {
        let mut left = self.parse_and()?;
        while self.peek() == Some("-o") {
            self.pos += 1;
            let right = self.parse_and()?;
            left = left || right;
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<bool, String> {
        let mut left = self.parse_not()?;
        while self.peek() == Some("-a") {
            self.pos += 1;
            let right = self.parse_not()?;
            left = left && right;
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<bool, String> {
        if self.peek() == Some("!") && !self.peek_at(1).is_some_and(is_binary) {
            self.pos += 1;
            return Ok(!self.parse_not()?);
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<bool, String> {
        let Some(tok) = self.peek() else {
            return Err("argument expected".into());
        };
        if tok == "(" && !self.peek_at(1).is_some_and(is_binary) {
            self.pos += 1;
            let val = self.parse_or()?;
            if self.peek() != Some(")") {
                return Err("`)' expected".into());
            }
            self.pos += 1;
            return Ok(val);
        }
        if let Some(op) = self.peek_at(1)
            && is_binary(op)
        {
            let Some(right) = self.peek_at(2) else {
                return Err(format!("{op}: argument expected"));
            };
            let left = tok;
            self.pos += 3;
            return eval_binary(left, op, right);
        }
        if is_unary(tok)
            && let Some(arg) = self.peek_at(1)
        {
            let op = tok;
            self.pos += 2;
            return eval_unary(self.shell, op, arg);
        }
        self.pos += 1;
        Ok(!tok.is_empty())
    }
}

/// `test expr` and `[ expr ]`
pub fn test(shell: &mut Shell, name: &str, args: &[String]) -> Exec<i32> {
    let expr = if name == "[" {
        if args.last().map(String::as_str) != Some("]") {
            shell.error("[: missing `]'");
            return Ok(2);
        }
        &args[..args.len() - 1]
    } else {
        args
    };

    match eval_slice(shell, expr) {
        Ok(true) => Ok(0),
        Ok(false) => Ok(1),
        Err(msg) => {
            shell.error(&format!("{name}: {msg}"));
            Ok(2)
        }
    }
}
