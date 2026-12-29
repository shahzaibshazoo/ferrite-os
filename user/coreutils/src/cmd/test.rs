//! `test` and `[`: evaluate conditional expressions.

use fe_ulib::abi::fs::FileType;
use fe_ulib::fs;
use fe_ulib::prelude::*;
use fe_ulib::{process, term};

use crate::util::{help_only, may_access, quote, same_file, warn};

const TEST_HELP: &str = "\
Usage: test EXPRESSION
  or:  [ EXPRESSION ]
Evaluate conditional EXPRESSION and exit with status 0 (true), 1 (false),
or 2 (syntax error).

File tests:
  -e FILE       FILE exists
  -f FILE       FILE exists and is a regular file
  -d FILE       FILE exists and is a directory
  -L, -h FILE   FILE exists and is a symbolic link
  -b FILE       FILE exists and is block special
  -c FILE       FILE exists and is character special
  -p FILE       FILE exists and is a named pipe
  -S FILE       FILE exists and is a socket
  -s FILE       FILE exists and has a size greater than zero
  -r/-w/-x FILE FILE exists and read/write/execute permission is granted
  -u/-g/-k FILE FILE exists and its set-user-ID/set-group-ID/sticky bit is set
  -O/-G FILE    FILE exists and is owned by the effective user/group ID
  -N FILE       FILE exists and has been modified since it was last read
  -t FD         file descriptor FD is opened on a terminal
  F1 -ef F2     F1 and F2 have the same device and inode numbers
  F1 -nt/-ot F2 F1 is newer/older than F2

String and integer tests:
  -n STRING     length of STRING is nonzero
  -z STRING     length of STRING is zero
  S1 = S2       strings are equal (also ==)
  S1 != S2      strings are not equal
  S1 < S2       S1 sorts before S2
  S1 > S2       S1 sorts after S2
  N1 -eq/-ne/-gt/-ge/-lt/-le N2   integer comparisons

Logic:
  ! EXPR        EXPR is false
  EXPR1 -a EXPR2  both are true
  EXPR1 -o EXPR2  either is true
  ( EXPR )      group expressions

Options:
      --help    Show this help and exit
";

/// The `[` command.
pub fn bracket(args: &[String]) -> i32 {
    if help_only(args, TEST_HELP) {
        return 0;
    }
    match args.split_last() {
        Some((last, rest)) if last == "]" => eval_slice("[", rest),
        _ => {
            warn!("[", "missing ']'");
            2
        }
    }
}

/// The `test` command.
pub fn test(args: &[String]) -> i32 {
    if help_only(args, TEST_HELP) {
        return 0;
    }
    eval_slice("test", args)
}

fn eval_slice(name: &str, args: &[String]) -> i32 {
    match eval_args(args) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(msg) => {
            warn!(name, "{msg}");
            2
        }
    }
}

fn is_unary(op: &str) -> bool {
    matches!(
        op,
        "-n" | "-z"
            | "-e"
            | "-f"
            | "-d"
            | "-L"
            | "-h"
            | "-b"
            | "-c"
            | "-p"
            | "-S"
            | "-s"
            | "-r"
            | "-w"
            | "-x"
            | "-u"
            | "-g"
            | "-k"
            | "-O"
            | "-G"
            | "-N"
            | "-t"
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
            | "-gt"
            | "-ge"
            | "-lt"
            | "-le"
            | "-ef"
            | "-nt"
            | "-ot"
    )
}

fn eval_unary(op: &str, arg: &str) -> Result<bool, String> {
    Ok(match op {
        "-n" => !arg.is_empty(),
        "-z" => arg.is_empty(),
        "-e" => fs::metadata(arg).is_ok(),
        "-f" => fs::metadata(arg).is_ok_and(|m| m.is_file()),
        "-d" => fs::metadata(arg).is_ok_and(|m| m.is_dir()),
        "-L" | "-h" => fs::symlink_metadata(arg).is_ok_and(|m| m.is_symlink()),
        "-b" => fs::metadata(arg).is_ok_and(|m| m.file_type().kind() == FileType::BlockDev),
        "-c" => fs::metadata(arg).is_ok_and(|m| m.file_type().kind() == FileType::CharDev),
        "-p" => fs::metadata(arg).is_ok_and(|m| m.file_type().kind() == FileType::Pipe),
        "-S" => fs::metadata(arg).is_ok_and(|m| m.file_type().kind() == FileType::Socket),
        "-s" => fs::metadata(arg).is_ok_and(|m| m.len() > 0),
        "-r" => fs::metadata(arg).is_ok_and(|m| may_access(&m, 4)),
        "-w" => fs::metadata(arg).is_ok_and(|m| may_access(&m, 2)),
        "-x" => fs::metadata(arg).is_ok_and(|m| may_access(&m, 1)),
        "-u" => fs::metadata(arg).is_ok_and(|m| m.mode() & 0o4000 != 0),
        "-g" => fs::metadata(arg).is_ok_and(|m| m.mode() & 0o2000 != 0),
        "-k" => fs::metadata(arg).is_ok_and(|m| m.mode() & 0o1000 != 0),
        "-O" => fs::metadata(arg).is_ok_and(|m| m.uid() == process::getuid()),
        "-G" => fs::metadata(arg).is_ok_and(|m| m.gid() == process::getgid()),
        "-N" => fs::metadata(arg).is_ok_and(|m| m.stat().mtime > m.stat().atime),
        "-t" => {
            let trimmed = arg.trim();
            let digits = trimmed
                .strip_prefix('+')
                .or_else(|| trimmed.strip_prefix('-'))
                .unwrap_or(trimmed);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("invalid integer {}", quote(arg)));
            }
            match trimmed.parse::<i32>() {
                Ok(fd) if fd >= 0 => term::is_terminal(&fd),
                _ => false,
            }
        }
        _ => return Err(format!("unary operator expected: {}", quote(op))),
    })
}

fn parse_int(s: &str) -> Result<i128, String> {
    s.trim()
        .parse::<i128>()
        .map_err(|_| format!("invalid integer {}", quote(s)))
}

fn eval_binary(lhs: &str, op: &str, rhs: &str) -> Result<bool, String> {
    Ok(match op {
        "=" | "==" => lhs == rhs,
        "!=" => lhs != rhs,
        "<" => lhs < rhs,
        ">" => lhs > rhs,
        "-eq" => parse_int(lhs)? == parse_int(rhs)?,
        "-ne" => parse_int(lhs)? != parse_int(rhs)?,
        "-gt" => parse_int(lhs)? > parse_int(rhs)?,
        "-ge" => parse_int(lhs)? >= parse_int(rhs)?,
        "-lt" => parse_int(lhs)? < parse_int(rhs)?,
        "-le" => parse_int(lhs)? <= parse_int(rhs)?,
        "-ef" => match (fs::metadata(lhs), fs::metadata(rhs)) {
            (Ok(a), Ok(b)) => same_file(&a, &b),
            _ => false,
        },
        "-nt" => match (fs::metadata(lhs), fs::metadata(rhs)) {
            (Ok(a), Ok(b)) => a.stat().mtime > b.stat().mtime,
            (Ok(_), Err(_)) => true,
            _ => false,
        },
        "-ot" => match (fs::metadata(lhs), fs::metadata(rhs)) {
            (Ok(a), Ok(b)) => a.stat().mtime < b.stat().mtime,
            (Err(_), Ok(_)) => true,
            _ => false,
        },
        _ => return Err(format!("binary operator expected: {}", quote(op))),
    })
}

/// Evaluate according to POSIX 0..=4 argument rules, then general grammar.
fn eval_args(args: &[String]) -> Result<bool, String> {
    match args.len() {
        0 => Ok(false),
        1 => Ok(!args[0].is_empty()),
        2 => {
            if args[0] == "!" {
                Ok(args[1].is_empty())
            } else if is_unary(&args[0]) {
                eval_unary(&args[0], &args[1])
            } else {
                Err(format!("unary operator expected: {}", quote(&args[0])))
            }
        }
        3 => {
            if is_binary(&args[1]) {
                eval_binary(&args[0], &args[1], &args[2])
            } else if args[0] == "!" {
                Ok(!eval_args(&args[1..])?)
            } else if args[0] == "(" && args[2] == ")" {
                Ok(!args[1].is_empty())
            } else if args[1] == "-a" {
                Ok(!args[0].is_empty() && !args[2].is_empty())
            } else if args[1] == "-o" {
                Ok(!args[0].is_empty() || !args[2].is_empty())
            } else {
                Err(format!("binary operator expected: {}", quote(&args[1])))
            }
        }
        4 => {
            if args[0] == "!" {
                Ok(!eval_args(&args[1..])?)
            } else if args[0] == "(" && args[3] == ")" {
                eval_args(&args[1..3])
            } else {
                parse_general(args)
            }
        }
        _ => parse_general(args),
    }
}

fn parse_general(args: &[String]) -> Result<bool, String> {
    let mut parser = Parser {
        args,
        pos: 0,
        paren_depth: 0,
    };
    let result = parser.or_expr()?;
    if let Some(extra) = parser.peek() {
        return Err(format!("extra argument {}", quote(extra)));
    }
    Ok(result)
}

struct Parser<'a> {
    args: &'a [String],
    pos: usize,
    paren_depth: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a str> {
        self.args.get(self.pos).map(String::as_str)
    }

    fn peek_at(&self, offset: usize) -> Option<&'a str> {
        self.args.get(self.pos + offset).map(String::as_str)
    }

    fn next(&mut self) -> Option<&'a str> {
        let tok = self.peek()?;
        self.pos += 1;
        Some(tok)
    }

    fn or_expr(&mut self) -> Result<bool, String> {
        let mut lhs = self.and_expr()?;
        while self.peek() == Some("-o") {
            self.pos += 1;
            let rhs = self.and_expr()?;
            lhs = lhs || rhs;
        }
        Ok(lhs)
    }

    fn and_expr(&mut self) -> Result<bool, String> {
        let mut lhs = self.not_expr()?;
        while self.peek() == Some("-a") {
            self.pos += 1;
            let rhs = self.not_expr()?;
            lhs = lhs && rhs;
        }
        Ok(lhs)
    }

    fn not_expr(&mut self) -> Result<bool, String> {
        if self.peek() == Some("!")
            && let Some(next) = self.peek_at(1)
            && !is_binary(next)
            && !(self.paren_depth > 0 && next == ")")
            && next != "-a"
            && next != "-o"
        {
            self.pos += 1;
            return Ok(!self.not_expr()?);
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<bool, String> {
        let Some(tok) = self.peek() else {
            return Err(String::from("argument expected"));
        };
        if tok == "(" && !self.peek_at(1).is_some_and(is_binary) {
            if self.peek_at(1) == Some(")") {
                if self.paren_depth > 0 {
                    // Single literal "(" inside enclosing parentheses: `( ( )`.
                    self.pos += 1;
                    return Ok(true);
                }
                return Err(String::from("argument expected"));
            }
            self.pos += 1;
            self.paren_depth += 1;
            let val = self.or_expr()?;
            self.paren_depth -= 1;
            match self.next() {
                Some(")") => return Ok(val),
                _ => return Err(String::from("missing ')'")),
            }
        }
        if let Some(op) = self.peek_at(1)
            && is_binary(op)
            && let Some(rhs) = self.peek_at(2)
        {
            self.pos += 3;
            return eval_binary(tok, op, rhs);
        }
        if is_unary(tok)
            && let Some(next) = self.peek_at(1)
            && !(self.paren_depth > 0 && next == ")")
        {
            self.pos += 1;
            let arg = self.next().unwrap_or("");
            return eval_unary(tok, arg);
        }
        self.pos += 1;
        Ok(!tok.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|&x| String::from(x)).collect()
    }

    #[test]
    fn posix_string_and_integer_tests() {
        assert_eq!(test(&s(&[])), 1);
        assert_eq!(test(&s(&[""])), 1);
        assert_eq!(test(&s(&["abc"])), 0);
        assert_eq!(test(&s(&["!", ""])), 0);
        assert_eq!(test(&s(&["!", "abc"])), 1);
        assert_eq!(test(&s(&["-z", ""])), 0);
        assert_eq!(test(&s(&["-n", ""])), 1);
        assert_eq!(test(&s(&["-n", "x"])), 0);
        assert_eq!(test(&s(&["foo", "=", "foo"])), 0);
        assert_eq!(test(&s(&["foo", "!=", "bar"])), 0);
        assert_eq!(test(&s(&["!", "=", "!"])), 0);
        assert_eq!(test(&s(&["(", "=", "("])), 0);
        assert_eq!(test(&s(&["10", "-gt", "2"])), 0);
        assert_eq!(test(&s(&["-5", "-lt", "0"])), 0);
        assert_eq!(test(&s(&["5", "-eq", "5"])), 0);
        assert_eq!(test(&s(&["abc", "-eq", "5"])), 2);
    }

    #[test]
    fn compound_and_bracket_tests() {
        assert_eq!(
            bracket(&s(&["(", "1", "-eq", "1", "-a", "2", "-lt", "3", ")", "]"])),
            0
        );
        assert_eq!(
            bracket(&s(&[
                "!", "(", "1", "-eq", "2", "-o", "3", "-eq", "4", ")", "]"
            ])),
            0
        );
        assert_eq!(bracket(&s(&["1", "-eq", "1"])), 2);
        assert_eq!(test(&s(&["--help"])), 0);
        assert_eq!(bracket(&s(&["--help"])), 0);
    }
}
