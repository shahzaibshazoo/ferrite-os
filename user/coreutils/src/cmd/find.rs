//! `find`: walk directory trees and evaluate expressions on each entry.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use fe_ulib::abi::fs::FileType;
use fe_ulib::fs::{self, Metadata};
use fe_ulib::io::{Write, stdout};
use fe_ulib::process::Command;
use fe_util::tz::TimeZone;

use crate::util::fnmatch::Pattern;
use crate::util::owner::Names;
use crate::util::{
    base_name, dir_name, join, list_dir, local, may_access, mode_string, now_nanos, put, quote,
    time_zone, usage, warn,
};

const HELP: &str = "\
Usage: find [-H | -L | -P] [PATH...] [EXPRESSION]

Walk each PATH (default '.') and evaluate EXPRESSION on every file.

Symlink options:
  -P                  Never follow symbolic links (default)
  -L                  Follow symbolic links everywhere
  -H                  Follow symbolic links on command-line arguments only

Global options:
  -maxdepth LEVELS    Descend at most LEVELS directories below starting points
  -mindepth LEVELS    Do not apply tests or actions at levels less than LEVELS
  -depth, -d          Process directory contents before the directory itself
  -xdev, -mount       Do not descend into directories on other filesystems
  -daystart           Measure times from the beginning of today

Tests:
  -name PATTERN       Base of filename matches shell pattern
  -iname PATTERN      Case-insensitive -name
  -path PATTERN       Full path matches shell pattern
  -ipath PATTERN      Case-insensitive -path
  -lname PATTERN      Symbolic link target matches shell pattern
  -ilname PATTERN     Case-insensitive -lname
  -type CHARS         File type: f d l b c p s (comma-separated)
  -xtype CHARS        File type with opposite symlink mode
  -size [+-]N[UNIT]   File size in units: b (512B), c (bytes), w (2B), k, M, G
  -mtime [+-]N        Modified N*24 hours ago (-atime, -ctime, -mmin, -amin, -cmin)
  -newer FILE         Modified more recently than FILE (-anewer, -cnewer)
  -empty              Regular empty file or empty directory
  -perm [-|/]MODE     Permission bits match MODE (octal or symbolic)
  -readable           Readable by current user
  -writable           Writable by current user
  -executable         Executable by current user
  -user NAME|UID      Owned by user
  -group NAME|GID     Owned by group
  -uid [+-]N          Numeric user ID
  -gid [+-]N          Numeric group ID
  -inum [+-]N         Inode number
  -links [+-]N        Link count
  -true, -false       Always true or always false

Actions:
  -print              Print full path followed by newline (default if no action)
  -print0             Print full path followed by NUL byte
  -ls                 List current file in ls -dils format
  -delete             Delete matching files (implies -depth)
  -prune              Do not descend into current directory
  -quit               Exit immediately
  -exec CMD {} ...    Run CMD per file (terminated by semicolon) or batched (terminated by +)
  -execdir CMD {} ... Like -exec, run from the file's parent directory

Operators (highest to lowest precedence):
  ( EXPR )            Force precedence
  ! EXPR, -not EXPR   Logical negation
  E1 -a E2, E1 E2     Logical AND (short-circuit)
  E1 -o E2            Logical OR (short-circuit)
  E1 , E2             Evaluate E1 then E2, returning result of E2
";

/// Maximum argument bytes collected before flushing a `-exec ... +` batch.
const EXEC_BATCH_BYTES: usize = 64 * 1024;
/// Maximum paths per `-exec ... +` batch.
const EXEC_BATCH_ARGS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SymlinkMode {
    Never,
    CommandLine,
    Always,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CmpOp {
    Less,
    Equal,
    Greater,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NumTest {
    op: CmpOp,
    value: i64,
}

impl NumTest {
    fn matches(self, actual: i64) -> bool {
        match self.op {
            CmpOp::Less => actual < self.value,
            CmpOp::Equal => actual == self.value,
            CmpOp::Greater => actual > self.value,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SizeTest {
    op: CmpOp,
    count: u64,
    unit: u64,
}

impl SizeTest {
    fn matches(self, byte_len: u64) -> bool {
        let blocks = byte_len.div_ceil(self.unit);
        match self.op {
            CmpOp::Less => blocks < self.count,
            CmpOp::Equal => blocks == self.count,
            CmpOp::Greater => blocks > self.count,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimeField {
    Modified,
    Accessed,
    Changed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PermMatch {
    Exact(u32),
    All(u32),
    Any(u32),
}

impl PermMatch {
    fn matches(self, mode: u32) -> bool {
        let bits = mode & 0o7777;
        match self {
            PermMatch::Exact(m) => bits == m,
            PermMatch::All(m) => (bits & m) == m,
            PermMatch::Any(m) => m == 0 || (bits & m) != 0,
        }
    }
}

#[derive(Clone, Debug)]
struct ExecSpec {
    program: String,
    template: Vec<String>,
    dir_mode: bool,
    batch_id: Option<usize>,
}

#[derive(Clone, Debug)]
enum Expr {
    True,
    False,
    Name(Pattern),
    Path(Pattern),
    Lname(Pattern),
    Type {
        types: Vec<FileType>,
        xtype: bool,
    },
    Size(SizeTest),
    Time {
        field: TimeField,
        unit_secs: i64,
        test: NumTest,
    },
    Newer {
        field: TimeField,
        ref_nanos: i64,
    },
    Empty,
    Perm(PermMatch),
    Access(u32),
    Uid(NumTest),
    Gid(NumTest),
    Inum(NumTest),
    Links(NumTest),
    Print,
    Print0,
    Ls,
    Delete,
    Prune,
    Quit,
    Exec(ExecSpec),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Comma(Box<Expr>, Box<Expr>),
}

#[derive(Clone, Debug)]
struct Config {
    symlink_mode: SymlinkMode,
    maxdepth: Option<usize>,
    mindepth: usize,
    depth_first: bool,
    xdev: bool,
    daystart: bool,
    ignore_readdir_race: bool,
    has_action: bool,
    has_delete: bool,
    batch_specs: Vec<ExecSpec>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            symlink_mode: SymlinkMode::Never,
            maxdepth: None,
            mindepth: 0,
            depth_first: false,
            xdev: false,
            daystart: false,
            ignore_readdir_race: false,
            has_action: false,
            has_delete: false,
            batch_specs: Vec::new(),
        }
    }
}

struct BatchBuffer {
    cwd: Option<String>,
    items: Vec<String>,
    bytes: usize,
}

impl BatchBuffer {
    fn new() -> Self {
        BatchBuffer {
            cwd: None,
            items: Vec::new(),
            bytes: 0,
        }
    }
}

struct EvalState {
    cfg: Config,
    expr: Expr,
    ref_time_secs: i64,
    names: Names,
    zone: TimeZone,
    batches: Vec<BatchBuffer>,
    had_error: bool,
    quit: bool,
}

struct EntryCtx<'a> {
    path: &'a str,
    depth: usize,
    meta: &'a Metadata,
    followed_symlink: bool,
    prune_children: bool,
}

fn parse_num_test(arg: &str, opt: &str) -> Result<NumTest, String> {
    let (op, rest) = if let Some(r) = arg.strip_prefix('+') {
        (CmpOp::Greater, r)
    } else if let Some(r) = arg.strip_prefix('-') {
        (CmpOp::Less, r)
    } else {
        (CmpOp::Equal, arg)
    };
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid argument '{}' to '{opt}'", arg));
    }
    let value: i64 = rest
        .parse()
        .map_err(|_| format!("invalid argument '{}' to '{opt}'", arg))?;
    Ok(NumTest { op, value })
}

fn parse_size_test(arg: &str) -> Result<SizeTest, String> {
    let (op, rest) = if let Some(r) = arg.strip_prefix('+') {
        (CmpOp::Greater, r)
    } else if let Some(r) = arg.strip_prefix('-') {
        (CmpOp::Less, r)
    } else {
        (CmpOp::Equal, arg)
    };
    if rest.is_empty() {
        return Err(format!("invalid argument '{arg}' to '-size'"));
    }
    let last = rest.as_bytes()[rest.len() - 1];
    let (digits, unit) = if last.is_ascii_digit() {
        (rest, 512u64)
    } else {
        let u = match last {
            b'b' => 512,
            b'c' => 1,
            b'w' => 2,
            b'k' => 1024,
            b'M' => 1024 * 1024,
            b'G' => 1024 * 1024 * 1024,
            _ => return Err(format!("invalid -size type '{}'", last as char)),
        };
        (&rest[..rest.len() - 1], u)
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid argument '{arg}' to '-size'"));
    }
    let count: u64 = digits
        .parse()
        .map_err(|_| format!("invalid argument '{arg}' to '-size'"))?;
    Ok(SizeTest { op, count, unit })
}

fn parse_types(arg: &str, opt: &str) -> Result<Vec<FileType>, String> {
    if arg.is_empty() {
        return Err(format!(
            "arguments to {opt} should contain at least one letter"
        ));
    }
    let mut out = Vec::new();
    for part in arg.split(',') {
        let ft = match part {
            "f" => FileType::File,
            "d" => FileType::Dir,
            "l" => FileType::Symlink,
            "b" => FileType::BlockDev,
            "c" => FileType::CharDev,
            "p" => FileType::Pipe,
            "s" => FileType::Socket,
            _ => return Err(format!("unknown argument to {opt}: {part}")),
        };
        if !out.contains(&ft) {
            out.push(ft);
        }
    }
    Ok(out)
}

fn parse_symbolic_mode(spec: &str) -> Result<u32, String> {
    let mut mode = 0u32;
    for clause in spec.split(',') {
        if clause.is_empty() {
            return Err(format!("invalid mode '{spec}'"));
        }
        let bytes = clause.as_bytes();
        let mut idx = 0;
        let mut who = 0u32;
        while idx < bytes.len() {
            match bytes[idx] {
                b'u' => who |= 0o4700,
                b'g' => who |= 0o2070,
                b'o' => who |= 0o1007,
                b'a' => who |= 0o7777,
                _ => break,
            }
            idx += 1;
        }
        if who == 0 {
            who = 0o7777;
        }
        if idx >= bytes.len() {
            return Err(format!("invalid mode '{spec}'"));
        }
        while idx < bytes.len() {
            let op = bytes[idx];
            if !matches!(op, b'+' | b'-' | b'=') {
                return Err(format!("invalid mode '{spec}'"));
            }
            idx += 1;
            let mut perms = 0u32;
            while idx < bytes.len() && !matches!(bytes[idx], b'+' | b'-' | b'=') {
                match bytes[idx] {
                    b'r' => perms |= 0o0444,
                    b'w' => perms |= 0o0222,
                    b'x' => perms |= 0o0111,
                    b's' => perms |= 0o6000,
                    b't' => perms |= 0o1000,
                    _ => return Err(format!("invalid mode '{spec}'")),
                }
                idx += 1;
            }
            let masked = perms & who;
            match op {
                b'+' => mode |= masked,
                b'-' => mode &= !masked,
                b'=' => {
                    mode &= !who;
                    mode |= masked;
                }
                _ => unreachable!(),
            }
        }
    }
    Ok(mode)
}

fn parse_perm(arg: &str) -> Result<PermMatch, String> {
    if arg.is_empty() {
        return Err("invalid empty mode for '-perm'".into());
    }
    let (kind, rest) = if let Some(r) = arg.strip_prefix('-') {
        ('a', r)
    } else if let Some(r) = arg.strip_prefix('/') {
        ('y', r)
    } else if let Some(r) = arg.strip_prefix('+') {
        if r.bytes().all(|b| (b'0'..=b'7').contains(&b)) && !r.is_empty() {
            ('y', r)
        } else {
            ('e', arg)
        }
    } else {
        ('e', arg)
    };
    let bits = if !rest.is_empty() && rest.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        u32::from_str_radix(rest, 8).map_err(|_| format!("invalid mode '{arg}'"))?
    } else {
        parse_symbolic_mode(rest)?
    };
    if bits > 0o7777 {
        return Err(format!("invalid mode '{arg}'"));
    }
    Ok(match kind {
        'a' => PermMatch::All(bits),
        'y' => PermMatch::Any(bits),
        _ => PermMatch::Exact(bits),
    })
}

struct Parser<'a> {
    tokens: &'a [String],
    pos: usize,
    cfg: Config,
    names: &'a Names,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a str> {
        self.tokens.get(self.pos).map(String::as_str)
    }

    fn next(&mut self) -> Option<&'a str> {
        let tok = self.tokens.get(self.pos).map(String::as_str)?;
        self.pos += 1;
        Some(tok)
    }

    fn next_arg(&mut self, opt: &str) -> Result<&'a str, String> {
        self.next()
            .ok_or_else(|| format!("missing argument to '{opt}'"))
    }

    fn parse_all(&mut self) -> Result<Expr, String> {
        if self.pos >= self.tokens.len() {
            return Ok(Expr::Print);
        }
        let expr = self.parse_comma()?;
        if let Some(tok) = self.peek() {
            return Err(format!("unexpected token '{tok}'"));
        }
        if !self.cfg.has_action {
            Ok(Expr::And(Box::new(expr), Box::new(Expr::Print)))
        } else {
            Ok(expr)
        }
    }

    fn parse_comma(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_or()?;
        while self.peek() == Some(",") {
            self.pos += 1;
            let right = self.parse_or()?;
            left = Expr::Comma(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Some("-o" | "-or")) {
            self.pos += 1;
            let right = self.parse_and()?;
            left = Expr::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_not()?;
        loop {
            match self.peek() {
                None | Some(")" | "," | "-o" | "-or") => break,
                Some("-a" | "-and") => {
                    self.pos += 1;
                    let right = self.parse_not()?;
                    left = Expr::And(Box::new(left), Box::new(right));
                }
                Some(_) => {
                    let right = self.parse_not()?;
                    left = Expr::And(Box::new(left), Box::new(right));
                }
            }
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<Expr, String> {
        if matches!(self.peek(), Some("!" | "-not")) {
            self.pos += 1;
            let inner = self.parse_not()?;
            return Ok(Expr::Not(Box::new(inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        let tok = self
            .next()
            .ok_or_else(|| String::from("expected an expression"))?;
        match tok {
            "(" => {
                if self.peek() == Some(")") {
                    return Err("invalid empty parentheses".into());
                }
                let inner = self.parse_comma()?;
                if self.next() != Some(")") {
                    return Err("missing closing ')'".into());
                }
                Ok(inner)
            }
            ")" => Err("unexpected ')'".into()),
            "-a" | "-and" | "-o" | "-or" | "," => Err(format!("invalid expression near '{tok}'")),
            // Global options
            "-maxdepth" => {
                let v = self.next_arg(tok)?;
                let n: usize = v.parse().map_err(|_| {
                    format!("expected non-negative integer for -maxdepth, got '{v}'")
                })?;
                self.cfg.maxdepth = Some(n);
                Ok(Expr::True)
            }
            "-mindepth" => {
                let v = self.next_arg(tok)?;
                let n: usize = v.parse().map_err(|_| {
                    format!("expected non-negative integer for -mindepth, got '{v}'")
                })?;
                self.cfg.mindepth = n;
                Ok(Expr::True)
            }
            "-depth" | "-d" => {
                self.cfg.depth_first = true;
                Ok(Expr::True)
            }
            "-xdev" | "-mount" => {
                self.cfg.xdev = true;
                Ok(Expr::True)
            }
            "-follow" => {
                self.cfg.symlink_mode = SymlinkMode::Always;
                Ok(Expr::True)
            }
            "-daystart" => {
                self.cfg.daystart = true;
                Ok(Expr::True)
            }
            "-noleaf" | "-noignore_readdir_race" => Ok(Expr::True),
            "-ignore_readdir_race" => {
                self.cfg.ignore_readdir_race = true;
                Ok(Expr::True)
            }
            // Tests
            "-true" => Ok(Expr::True),
            "-false" => Ok(Expr::False),
            "-name" => {
                let pat = self.next_arg(tok)?;
                Ok(Expr::Name(Pattern::new(pat, false)))
            }
            "-iname" => {
                let pat = self.next_arg(tok)?;
                Ok(Expr::Name(Pattern::new(pat, true)))
            }
            "-path" | "-wholename" => {
                let pat = self.next_arg(tok)?;
                Ok(Expr::Path(Pattern::new(pat, false)))
            }
            "-ipath" | "-iwholename" => {
                let pat = self.next_arg(tok)?;
                Ok(Expr::Path(Pattern::new(pat, true)))
            }
            "-lname" => {
                let pat = self.next_arg(tok)?;
                Ok(Expr::Lname(Pattern::new(pat, false)))
            }
            "-ilname" => {
                let pat = self.next_arg(tok)?;
                Ok(Expr::Lname(Pattern::new(pat, true)))
            }
            "-type" => {
                let arg = self.next_arg(tok)?;
                Ok(Expr::Type {
                    types: parse_types(arg, tok)?,
                    xtype: false,
                })
            }
            "-xtype" => {
                let arg = self.next_arg(tok)?;
                Ok(Expr::Type {
                    types: parse_types(arg, tok)?,
                    xtype: true,
                })
            }
            "-size" => {
                let arg = self.next_arg(tok)?;
                Ok(Expr::Size(parse_size_test(arg)?))
            }
            "-mtime" => {
                let arg = self.next_arg(tok)?;
                Ok(Expr::Time {
                    field: TimeField::Modified,
                    unit_secs: 86_400,
                    test: parse_num_test(arg, tok)?,
                })
            }
            "-atime" => {
                let arg = self.next_arg(tok)?;
                Ok(Expr::Time {
                    field: TimeField::Accessed,
                    unit_secs: 86_400,
                    test: parse_num_test(arg, tok)?,
                })
            }
            "-ctime" => {
                let arg = self.next_arg(tok)?;
                Ok(Expr::Time {
                    field: TimeField::Changed,
                    unit_secs: 86_400,
                    test: parse_num_test(arg, tok)?,
                })
            }
            "-mmin" => {
                let arg = self.next_arg(tok)?;
                Ok(Expr::Time {
                    field: TimeField::Modified,
                    unit_secs: 60,
                    test: parse_num_test(arg, tok)?,
                })
            }
            "-amin" => {
                let arg = self.next_arg(tok)?;
                Ok(Expr::Time {
                    field: TimeField::Accessed,
                    unit_secs: 60,
                    test: parse_num_test(arg, tok)?,
                })
            }
            "-cmin" => {
                let arg = self.next_arg(tok)?;
                Ok(Expr::Time {
                    field: TimeField::Changed,
                    unit_secs: 60,
                    test: parse_num_test(arg, tok)?,
                })
            }
            "-newer" | "-anewer" | "-cnewer" => {
                let file = self.next_arg(tok)?;
                let meta = fs::metadata(file).map_err(|e| format!("{}: {e}", quote(file)))?;
                let ref_nanos = meta.modified().map(|t| t.unix_nanos()).unwrap_or(0);
                let field = match tok {
                    "-anewer" => TimeField::Accessed,
                    "-cnewer" => TimeField::Changed,
                    _ => TimeField::Modified,
                };
                Ok(Expr::Newer { field, ref_nanos })
            }
            "-empty" => Ok(Expr::Empty),
            "-perm" => {
                let arg = self.next_arg(tok)?;
                Ok(Expr::Perm(parse_perm(arg)?))
            }
            "-readable" => Ok(Expr::Access(4)),
            "-writable" => Ok(Expr::Access(2)),
            "-executable" => Ok(Expr::Access(1)),
            "-uid" => {
                let arg = self.next_arg(tok)?;
                Ok(Expr::Uid(parse_num_test(arg, tok)?))
            }
            "-gid" => {
                let arg = self.next_arg(tok)?;
                Ok(Expr::Gid(parse_num_test(arg, tok)?))
            }
            "-user" => {
                let arg = self.next_arg(tok)?;
                let uid = self
                    .names
                    .user_id(arg)
                    .ok_or_else(|| format!("'{arg}' is not the name of a known user"))?;
                Ok(Expr::Uid(NumTest {
                    op: CmpOp::Equal,
                    value: i64::from(uid),
                }))
            }
            "-group" => {
                let arg = self.next_arg(tok)?;
                let gid = self
                    .names
                    .group_id(arg)
                    .ok_or_else(|| format!("'{arg}' is not the name of a known group"))?;
                Ok(Expr::Gid(NumTest {
                    op: CmpOp::Equal,
                    value: i64::from(gid),
                }))
            }
            "-inum" => {
                let arg = self.next_arg(tok)?;
                Ok(Expr::Inum(parse_num_test(arg, tok)?))
            }
            "-links" => {
                let arg = self.next_arg(tok)?;
                Ok(Expr::Links(parse_num_test(arg, tok)?))
            }
            // Actions
            "-print" => {
                self.cfg.has_action = true;
                Ok(Expr::Print)
            }
            "-print0" => {
                self.cfg.has_action = true;
                Ok(Expr::Print0)
            }
            "-ls" => {
                self.cfg.has_action = true;
                Ok(Expr::Ls)
            }
            "-delete" => {
                self.cfg.has_action = true;
                self.cfg.has_delete = true;
                self.cfg.depth_first = true;
                Ok(Expr::Delete)
            }
            "-prune" => Ok(Expr::Prune),
            "-quit" => {
                self.cfg.has_action = true;
                Ok(Expr::Quit)
            }
            "-exec" | "-execdir" => {
                self.cfg.has_action = true;
                let dir_mode = tok == "-execdir";
                self.parse_exec(tok, dir_mode)
            }
            _ => Err(format!("unknown predicate '{tok}'")),
        }
    }

    fn parse_exec(&mut self, opt: &str, dir_mode: bool) -> Result<Expr, String> {
        let mut raw = Vec::new();
        let mut batched = false;
        let mut terminated = false;
        while let Some(arg) = self.next() {
            if arg == ";" {
                terminated = true;
                break;
            }
            if arg == "+" && raw.last().is_some_and(|prev| prev == "{}") {
                raw.pop();
                batched = true;
                terminated = true;
                break;
            }
            raw.push(arg.to_string());
        }
        if !terminated || raw.is_empty() {
            return Err(format!("missing argument to '{opt}'"));
        }
        let program = raw[0].clone();
        let template = raw[1..].to_vec();
        if batched && (program.contains("{}") || template.iter().any(|a| a.contains("{}"))) {
            return Err(format!(
                "only one '{{}}' is supported before '+' in '{opt}'"
            ));
        }
        let batch_id = if batched {
            let id = self.cfg.batch_specs.len();
            let spec = ExecSpec {
                program: program.clone(),
                template: template.clone(),
                dir_mode,
                batch_id: Some(id),
            };
            self.cfg.batch_specs.push(spec);
            Some(id)
        } else {
            None
        };
        Ok(Expr::Exec(ExecSpec {
            program,
            template,
            dir_mode,
            batch_id,
        }))
    }
}

fn entry_basename(path: &str) -> &str {
    base_name(path).unwrap_or("/")
}

fn meta_time_nanos(meta: &Metadata, field: TimeField) -> i64 {
    let t = match field {
        TimeField::Modified => meta.modified(),
        TimeField::Accessed => meta.accessed(),
        TimeField::Changed => meta.changed(),
    };
    t.map(|ts| ts.unix_nanos()).unwrap_or(0)
}

fn is_empty_entry(path: &str, meta: &Metadata) -> Result<bool, String> {
    match meta.file_type().kind() {
        FileType::File => Ok(meta.len() == 0),
        FileType::Dir => {
            let rd = fs::read_dir(path).map_err(|e| format!("{}: {e}", quote(path)))?;
            for item in rd {
                match item {
                    Ok(ent) => {
                        let name = ent.file_name();
                        if name != "." && name != ".." {
                            return Ok(false);
                        }
                    }
                    Err(e) => return Err(format!("{}: {e}", quote(path))),
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn execdir_arg(path: &str) -> (&str, String) {
    let parent = dir_name(path);
    let base = entry_basename(path);
    if base == "/" {
        ("/", String::from("/"))
    } else {
        (parent, format!("./{base}"))
    }
}

fn run_exec_single(spec: &ExecSpec, path: &str, had_error: &mut bool) -> bool {
    let _ = stdout().flush();
    let (cwd, subst) = if spec.dir_mode {
        let (d, b) = execdir_arg(path);
        (Some(d), b)
    } else {
        (None, path.to_string())
    };
    let program = spec.program.replace("{}", &subst);
    let mut cmd = Command::new(&program);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for arg in &spec.template {
        cmd.arg(arg.replace("{}", &subst));
    }
    match cmd.status() {
        Ok(status) => status.success(),
        Err(e) => {
            warn!("find", "{}: {e}", quote(&program));
            *had_error = true;
            false
        }
    }
}

fn flush_batch(spec: &ExecSpec, buf: &mut BatchBuffer, had_error: &mut bool) {
    if buf.items.is_empty() {
        return;
    }
    let _ = stdout().flush();
    let mut cmd = Command::new(&spec.program);
    if let Some(dir) = &buf.cwd {
        cmd.current_dir(dir);
    }
    for arg in &spec.template {
        cmd.arg(arg);
    }
    for item in &buf.items {
        cmd.arg(item);
    }
    match cmd.status() {
        Ok(status) => {
            if !status.success() {
                *had_error = true;
            }
        }
        Err(e) => {
            warn!("find", "{}: {e}", quote(&spec.program));
            *had_error = true;
        }
    }
    buf.items.clear();
    buf.bytes = 0;
    buf.cwd = None;
}

fn format_ls_line(
    path: &str,
    meta: &Metadata,
    names: &Names,
    zone: &TimeZone,
    now_secs: i64,
) -> String {
    let ino = meta.ino();
    let blocks_k = meta.allocated().div_ceil(1024);
    let mode = mode_string(meta.file_type().kind(), meta.mode());
    let nlink = meta.nlink();
    let user = names.user(meta.uid());
    let group = names.group(meta.gid());
    let size = meta.len();
    let mtime_ns = meta.modified().map(|t| t.unix_nanos()).unwrap_or(0);
    let z = local(zone, mtime_ns);
    let mtime_secs = mtime_ns.div_euclid(1_000_000_000);
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mon = months
        .get(usize::from(z.datetime.date.month()).saturating_sub(1))
        .copied()
        .unwrap_or("Jan");
    let six_months = 180 * 86_400;
    let time_part = if (now_secs - mtime_secs).abs() > six_months {
        format!("{:>5}", z.datetime.date.year())
    } else {
        format!(
            "{:02}:{:02}",
            z.datetime.time.hour(),
            z.datetime.time.minute()
        )
    };
    let mut line = format!(
        "{ino:>8} {blocks_k:>4} {mode} {nlink:>3} {user:<8} {group:<8} {size:>8} {mon} {:>2} {time_part} {path}",
        z.datetime.date.day()
    );
    if meta.is_symlink()
        && let Ok(target) = fs::read_link(path)
    {
        line.push_str(" -> ");
        line.push_str(&target);
    }
    line.push('\n');
    line
}

impl EvalState {
    fn eval(&mut self, expr: &Expr, ctx: &mut EntryCtx<'_>) -> bool {
        match expr {
            Expr::True => true,
            Expr::False => false,
            Expr::Name(pat) => pat.matches(entry_basename(ctx.path)),
            Expr::Path(pat) => pat.matches(ctx.path),
            Expr::Lname(pat) => {
                if ctx.followed_symlink || !ctx.meta.is_symlink() {
                    false
                } else {
                    match fs::read_link(ctx.path) {
                        Ok(target) => pat.matches(&target),
                        Err(_) => false,
                    }
                }
            }
            Expr::Type { types, xtype } => {
                let kind = if !*xtype {
                    ctx.meta.file_type().kind()
                } else if ctx.followed_symlink {
                    match fs::symlink_metadata(ctx.path) {
                        Ok(m) => m.file_type().kind(),
                        Err(_) => return false,
                    }
                } else if ctx.meta.is_symlink() {
                    match fs::metadata(ctx.path) {
                        Ok(m) => m.file_type().kind(),
                        Err(_) => FileType::Symlink,
                    }
                } else {
                    ctx.meta.file_type().kind()
                };
                types.contains(&kind)
            }
            Expr::Size(sz) => sz.matches(ctx.meta.len()),
            Expr::Time {
                field,
                unit_secs,
                test,
            } => {
                let file_secs = meta_time_nanos(ctx.meta, *field).div_euclid(1_000_000_000);
                let delta = self.ref_time_secs - file_secs;
                let units = delta.div_euclid(*unit_secs);
                test.matches(units)
            }
            Expr::Newer { field, ref_nanos } => meta_time_nanos(ctx.meta, *field) > *ref_nanos,
            Expr::Empty => match is_empty_entry(ctx.path, ctx.meta) {
                Ok(v) => v,
                Err(msg) => {
                    warn!("find", "{msg}");
                    self.had_error = true;
                    false
                }
            },
            Expr::Perm(pm) => pm.matches(ctx.meta.mode()),
            Expr::Access(want) => may_access(ctx.meta, *want),
            Expr::Uid(t) => t.matches(i64::from(ctx.meta.uid())),
            Expr::Gid(t) => t.matches(i64::from(ctx.meta.gid())),
            Expr::Inum(t) => t.matches(ctx.meta.ino() as i64),
            Expr::Links(t) => t.matches(i64::from(ctx.meta.nlink())),
            Expr::Print => {
                put(ctx.path.as_bytes());
                put(b"\n");
                true
            }
            Expr::Print0 => {
                put(ctx.path.as_bytes());
                put(b"\0");
                true
            }
            Expr::Ls => {
                let line = format_ls_line(
                    ctx.path,
                    ctx.meta,
                    &self.names,
                    &self.zone,
                    self.ref_time_secs,
                );
                put(line.as_bytes());
                true
            }
            Expr::Prune => {
                if !self.cfg.depth_first && ctx.meta.is_dir() {
                    ctx.prune_children = true;
                }
                true
            }
            Expr::Quit => {
                self.quit = true;
                true
            }
            Expr::Delete => {
                let trimmed = ctx.path.trim_end_matches('/');
                if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
                    if ctx.path == "." || ctx.path == "./" {
                        // GNU find skips deleting the starting '.' silently when depth == 0.
                        if ctx.depth == 0 {
                            return true;
                        }
                    }
                    warn!("find", "cannot delete {}", quote(ctx.path));
                    self.had_error = true;
                    return false;
                }
                let res = match fs::symlink_metadata(ctx.path) {
                    Ok(lmeta) if lmeta.is_dir() => fs::remove_dir(ctx.path),
                    Ok(_) => fs::remove_file(ctx.path),
                    Err(e) => Err(e),
                };
                match res {
                    Ok(()) => true,
                    Err(e) => {
                        warn!("find", "cannot delete {}: {e}", quote(ctx.path));
                        self.had_error = true;
                        false
                    }
                }
            }
            Expr::Exec(spec) => {
                if let Some(id) = spec.batch_id {
                    let (cwd, arg_str) = if spec.dir_mode {
                        let (d, b) = execdir_arg(ctx.path);
                        (Some(d.to_string()), b)
                    } else {
                        (None, ctx.path.to_string())
                    };
                    let buf = &mut self.batches[id];
                    let dir_changed = spec.dir_mode && buf.cwd.is_some() && buf.cwd != cwd;
                    let would_overflow = !buf.items.is_empty()
                        && (buf.items.len() >= EXEC_BATCH_ARGS
                            || buf.bytes + arg_str.len() + 1 > EXEC_BATCH_BYTES);
                    if dir_changed || would_overflow {
                        flush_batch(&self.cfg.batch_specs[id], buf, &mut self.had_error);
                    }
                    if buf.cwd.is_none() {
                        buf.cwd = cwd;
                    }
                    buf.bytes += arg_str.len() + 1;
                    buf.items.push(arg_str);
                    true
                } else {
                    run_exec_single(spec, ctx.path, &mut self.had_error)
                }
            }
            Expr::Not(inner) => !self.eval(inner, ctx),
            Expr::And(a, b) => self.eval(a, ctx) && !self.quit && self.eval(b, ctx),
            Expr::Or(a, b) => self.eval(a, ctx) || (!self.quit && self.eval(b, ctx)),
            Expr::Comma(a, b) => {
                let _ = self.eval(a, ctx);
                if self.quit { true } else { self.eval(b, ctx) }
            }
        }
    }

    fn flush_all_batches(&mut self) {
        for (spec, buf) in self.cfg.batch_specs.iter().zip(self.batches.iter_mut()) {
            flush_batch(spec, buf, &mut self.had_error);
        }
    }

    fn stat_entry(&self, path: &str, depth: usize) -> Result<(Metadata, bool), fe_ulib::Errno> {
        let want_follow = if self.cfg.has_delete {
            false
        } else {
            match self.cfg.symlink_mode {
                SymlinkMode::Always => true,
                SymlinkMode::CommandLine => depth == 0,
                SymlinkMode::Never => false,
            }
        };
        if want_follow {
            match fs::metadata(path) {
                Ok(m) => Ok((m, true)),
                Err(fe_ulib::Errno::ENOENT | fe_ulib::Errno::ELOOP) => {
                    // Broken symlink or symlink loop falls back to lstat when following.
                    fs::symlink_metadata(path).map(|m| (m, false))
                }
                Err(e) => Err(e),
            }
        } else {
            fs::symlink_metadata(path).map(|m| (m, false))
        }
    }

    fn walk(&mut self, path: &str, depth: usize, root_dev: u32, ancestors: &mut Vec<(u32, u64)>) {
        if self.quit {
            return;
        }
        let (meta, followed) = match self.stat_entry(path, depth) {
            Ok(v) => v,
            Err(e) => {
                if !(self.cfg.ignore_readdir_race && depth > 0 && e == fe_ulib::Errno::ENOENT) {
                    warn!("find", "{}: {e}", quote(path));
                    self.had_error = true;
                }
                return;
            }
        };

        let effective_root_dev = if depth == 0 { meta.dev() } else { root_dev };
        let is_dir = meta.is_dir();
        let mut prune_children = false;

        if !self.cfg.depth_first && depth >= self.cfg.mindepth {
            let expr = self.expr.clone();
            let mut ctx = EntryCtx {
                path,
                depth,
                meta: &meta,
                followed_symlink: followed,
                prune_children: false,
            };
            let _ = self.eval(&expr, &mut ctx);
            prune_children = ctx.prune_children;
            if self.quit {
                return;
            }
        }

        let can_descend = is_dir
            && !(self.cfg.has_delete && (followed || meta.is_symlink()))
            && !prune_children
            && self.cfg.maxdepth.is_none_or(|max| depth < max)
            && (!self.cfg.xdev || meta.dev() == effective_root_dev);

        if can_descend {
            let id = (meta.dev(), meta.ino());
            if ancestors.contains(&id) {
                warn!("find", "File system loop detected: {}", quote(path));
                self.had_error = true;
            } else {
                ancestors.push(id);
                let mut read_failed = false;
                match list_dir("find", path, &mut read_failed) {
                    Ok(entries) => {
                        if read_failed {
                            self.had_error = true;
                        }
                        for name in entries {
                            if self.quit {
                                break;
                            }
                            if name == "." || name == ".." {
                                continue;
                            }
                            let child = join(path, &name);
                            self.walk(&child, depth + 1, effective_root_dev, ancestors);
                        }
                    }
                    Err(e) => {
                        if !(self.cfg.ignore_readdir_race && e == fe_ulib::Errno::ENOENT) {
                            warn!("find", "{}: {e}", quote(path));
                            self.had_error = true;
                        }
                    }
                }
                ancestors.pop();
            }
        }

        if self.cfg.depth_first && !self.quit && depth >= self.cfg.mindepth {
            let expr = self.expr.clone();
            let mut ctx = EntryCtx {
                path,
                depth,
                meta: &meta,
                followed_symlink: followed,
                prune_children: false,
            };
            let _ = self.eval(&expr, &mut ctx);
        }
    }
}

fn is_expr_start(arg: &str) -> bool {
    arg == "!" || arg == "(" || arg == ")" || arg == "," || (arg.starts_with('-') && arg != "-")
}

/// The `find` command.
pub fn find(args: &[String]) -> i32 {
    let mut idx = 0usize;
    let mut symlink_mode = SymlinkMode::Never;
    while let Some(arg) = args.get(idx).map(String::as_str) {
        match arg {
            "--help" => {
                put(HELP.as_bytes());
                return 0;
            }
            "-P" => {
                symlink_mode = SymlinkMode::Never;
                idx += 1;
            }
            "-L" => {
                symlink_mode = SymlinkMode::Always;
                idx += 1;
            }
            "-H" => {
                symlink_mode = SymlinkMode::CommandLine;
                idx += 1;
            }
            "--" => {
                idx += 1;
                break;
            }
            _ => break,
        }
    }

    let mut paths: Vec<String> = Vec::new();
    while let Some(arg) = args.get(idx).map(String::as_str) {
        if is_expr_start(arg) {
            break;
        }
        paths.push(arg.to_string());
        idx += 1;
    }
    if paths.is_empty() {
        paths.push(String::from("."));
    }

    let names = Names::load();
    let mut parser = Parser {
        tokens: &args[idx..],
        pos: 0,
        cfg: Config {
            symlink_mode,
            ..Config::default()
        },
        names: &names,
    };

    let expr = match parser.parse_all() {
        Ok(e) => e,
        Err(msg) => return usage("find", msg),
    };

    if parser.cfg.has_delete {
        if parser.cfg.symlink_mode == SymlinkMode::Always {
            return usage(
                "find",
                "the -delete action cannot be combined with -L or -follow",
            );
        }
        parser.cfg.symlink_mode = SymlinkMode::Never;
    }

    let zone = time_zone();
    let now_ns = now_nanos();
    let mut ref_secs = now_ns.div_euclid(1_000_000_000);
    if parser.cfg.daystart {
        let z = local(&zone, now_ns);
        let since_midnight = i64::from(z.datetime.time.hour()) * 3600
            + i64::from(z.datetime.time.minute()) * 60
            + i64::from(z.datetime.time.second());
        // End of today (midnight tonight) minus 1 day matches GNU find -daystart.
        ref_secs = ref_secs - since_midnight + 86_400;
    }

    let batch_count = parser.cfg.batch_specs.len();
    let mut batches = Vec::with_capacity(batch_count);
    for _ in 0..batch_count {
        batches.push(BatchBuffer::new());
    }

    let mut state = EvalState {
        cfg: parser.cfg,
        expr,
        ref_time_secs: ref_secs,
        names,
        zone,
        batches,
        had_error: false,
        quit: false,
    };

    let mut ancestors = Vec::new();
    for root in &paths {
        if state.quit {
            break;
        }
        ancestors.clear();
        state.walk(root, 0, 0, &mut ancestors);
    }
    state.flush_all_batches();
    let _ = stdout().flush();

    if state.had_error { 1 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_rounding_matches_gnu_semantics() {
        let gt_1k = parse_size_test("+1k").unwrap();
        assert!(!gt_1k.matches(0));
        assert!(!gt_1k.matches(1024));
        assert!(gt_1k.matches(1025));

        let eq_1k = parse_size_test("1k").unwrap();
        assert!(!eq_1k.matches(0));
        assert!(eq_1k.matches(1));
        assert!(eq_1k.matches(1024));
        assert!(!eq_1k.matches(1025));

        let lt_1k = parse_size_test("-1k").unwrap();
        assert!(lt_1k.matches(0));
        assert!(!lt_1k.matches(1));

        let bytes = parse_size_test("5c").unwrap();
        assert!(bytes.matches(5));
        assert!(!bytes.matches(4));

        let default_blocks = parse_size_test("2").unwrap();
        assert!(!default_blocks.matches(512));
        assert!(default_blocks.matches(513));
        assert!(default_blocks.matches(1024));
        assert!(!default_blocks.matches(1025));
    }

    #[test]
    fn perm_parsing_supports_octal_and_symbolic() {
        assert_eq!(parse_perm("0644").unwrap(), PermMatch::Exact(0o644));
        assert_eq!(parse_perm("-0111").unwrap(), PermMatch::All(0o111));
        assert_eq!(parse_perm("/u+x,g+x").unwrap(), PermMatch::Any(0o110));
        assert!(parse_perm("-u+r").unwrap().matches(0o644));
        assert!(!parse_perm("-u+x").unwrap().matches(0o644));
        assert!(parse_perm("/0111").unwrap().matches(0o641));
        assert!(!parse_perm("/0111").unwrap().matches(0o644));
    }

    #[test]
    fn expression_precedence_and_default_print() {
        let names = Names::load();
        let tokens: Vec<String> = [
            "(", "-name", "*.rs", "-o", "-name", "*.toml", ")", "-a", "!", "-empty",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let mut p = Parser {
            tokens: &tokens,
            pos: 0,
            cfg: Config::default(),
            names: &names,
        };
        let expr = p.parse_all().unwrap();
        assert!(!p.cfg.has_action);
        assert!(matches!(expr, Expr::And(_, _)));
    }

    #[test]
    fn exec_plus_rejects_multiple_placeholders() {
        let names = Names::load();
        let tokens: Vec<String> = ["-exec", "echo", "{}", "{}", "+"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut p = Parser {
            tokens: &tokens,
            pos: 0,
            cfg: Config::default(),
            names: &names,
        };
        assert!(p.parse_all().is_err());
    }
}
