//! Command line arguments in the GNU style.
//!
//! ```
//! use fe_util::args::Command;
//!
//! let command = Command::new("grep")
//!     .about("Print lines that match a pattern")
//!     .flag('i', "ignore-case", "Treat upper and lower case as equal")
//!     .option('e', "regexp", "PATTERN", "A pattern to look for")
//!     .positional("FILE", "Files to search", 0, usize::MAX);
//! let matches = command.parse(&["-ie", "needle", "--", "-odd-name"]).unwrap();
//! assert!(matches.flag("ignore-case"));
//! assert_eq!(matches.value("regexp"), Some("needle"));
//! assert_eq!(matches.positionals(), ["-odd-name"]);
//! ```
//!
//! A program handles the result like this:
//!
//! ```text
//! let matches = match command.parse(&arguments) {
//!     Ok(matches) => matches,
//!     Err(e) => {
//!         if e.exit_code() == 0 { println!("{e}") } else { eprintln!("{e}") }
//!         return e.exit_code();
//!     }
//! };
//! ```
//!
//! Short options combine (`-la`), a value follows either directly (`-n5`,
//! `--lines=5`) or as the next argument, `--` ends the options and `-` is an
//! ordinary argument. `--help` and `--version` are provided. Long names have to
//! be written in full.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;
use core::str::FromStr;

use crate::text::wrap::wrap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Takes {
    Nothing,
    Value(&'static str),
    OptionalValue(&'static str),
}

#[derive(Clone, Copy, Debug)]
struct Opt {
    short: Option<char>,
    long: &'static str,
    takes: Takes,
    help: &'static str,
}

impl Opt {
    fn shown(&self) -> String {
        if self.long.is_empty() {
            format!("-{}", self.short.unwrap_or('?'))
        } else {
            format!("--{}", self.long)
        }
    }

    fn is(&self, id: &str) -> bool {
        if !self.long.is_empty() && self.long == id {
            return true;
        }
        let mut chars = id.chars();
        self.short.is_some() && chars.next() == self.short && chars.next().is_none()
    }
}

#[derive(Clone, Copy, Debug)]
struct Positional {
    name: &'static str,
    help: &'static str,
    min: usize,
    max: usize,
}

/// The description of a program's arguments.
#[derive(Clone, Debug)]
pub struct Command {
    name: &'static str,
    about: &'static str,
    version: Option<&'static str>,
    usage: Option<&'static str>,
    after_help: &'static str,
    options: Vec<Opt>,
    positionals: Vec<Positional>,
    trailing: bool,
    negative_numbers: bool,
}

/// Why there are no matches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArgError {
    /// `--help` was given. Holds the help text.
    Help(String),
    /// `--version` was given. Holds the version line.
    Version(String),
    /// The arguments are wrong.
    Usage {
        /// Name of the program.
        command: &'static str,
        /// What is wrong.
        message: String,
    },
}

impl ArgError {
    /// 0 after `--help` and `--version`, 2 for wrong usage.
    pub fn exit_code(&self) -> i32 {
        match self {
            ArgError::Help(_) | ArgError::Version(_) => 0,
            ArgError::Usage { .. } => 2,
        }
    }
}

impl fmt::Display for ArgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArgError::Help(text) | ArgError::Version(text) => f.write_str(text.trim_end()),
            ArgError::Usage { command, message } => write!(
                f,
                "{command}: {message}\nTry '{command} --help' for more information."
            ),
        }
    }
}

impl core::error::Error for ArgError {}

impl Command {
    /// A program without any arguments.
    pub fn new(name: &'static str) -> Command {
        Command {
            name,
            about: "",
            version: None,
            usage: None,
            after_help: "",
            options: Vec::new(),
            positionals: Vec::new(),
            trailing: false,
            negative_numbers: false,
        }
    }

    /// One or two sentences for the help text.
    pub fn about(mut self, text: &'static str) -> Self {
        self.about = text;
        self
    }

    /// Enables `--version`.
    pub fn version(mut self, version: &'static str) -> Self {
        self.version = Some(version);
        self
    }

    /// Replaces the generated part after `Usage: name`.
    pub fn usage(mut self, usage: &'static str) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Text below the list of options, such as examples.
    pub fn after_help(mut self, text: &'static str) -> Self {
        self.after_help = text;
        self
    }

    fn add(
        mut self,
        short: Option<char>,
        long: &'static str,
        takes: Takes,
        help: &'static str,
    ) -> Self {
        debug_assert!(
            short.is_some() || !long.is_empty(),
            "an option needs a name"
        );
        debug_assert!(
            !self
                .options
                .iter()
                .any(|o| (short.is_some() && o.short == short)
                    || (!long.is_empty() && o.long == long)),
            "two options share a name"
        );
        self.options.push(Opt {
            short,
            long,
            takes,
            help,
        });
        self
    }

    /// An option without a value. Pass `None` for no short form and `""` for no
    /// long form.
    pub fn flag(
        self,
        short: impl Into<Option<char>>,
        long: &'static str,
        help: &'static str,
    ) -> Self {
        self.add(short.into(), long, Takes::Nothing, help)
    }

    /// An option with a value. `value` names it in the help text.
    pub fn option(
        self,
        short: impl Into<Option<char>>,
        long: &'static str,
        value: &'static str,
        help: &'static str,
    ) -> Self {
        self.add(short.into(), long, Takes::Value(value), help)
    }

    /// An option whose value may be left out, such as `--color[=WHEN]`. The
    /// value must be attached to the option.
    pub fn optional_value(
        self,
        short: impl Into<Option<char>>,
        long: &'static str,
        value: &'static str,
        help: &'static str,
    ) -> Self {
        self.add(short.into(), long, Takes::OptionalValue(value), help)
    }

    /// Declares arguments that are not options, in order. Between `min` and
    /// `max` of them are accepted, use `usize::MAX` for any number.
    pub fn positional(
        mut self,
        name: &'static str,
        help: &'static str,
        min: usize,
        max: usize,
    ) -> Self {
        self.positionals.push(Positional {
            name,
            help,
            min,
            max: max.max(min),
        });
        self
    }

    /// Stops reading options at the first other argument, for programs that run
    /// a command, such as `sudo`.
    pub fn trailing(mut self) -> Self {
        self.trailing = true;
        self
    }

    /// Takes `-5` as an argument instead of an option.
    pub fn allow_negative_numbers(mut self) -> Self {
        self.negative_numbers = true;
        self
    }

    /// A usage error of this program, for checks the program makes itself.
    pub fn error(&self, message: impl fmt::Display) -> ArgError {
        ArgError::Usage {
            command: self.name,
            message: message.to_string(),
        }
    }

    fn unknown_long(&self, name: &str) -> ArgError {
        let near = self
            .options
            .iter()
            .filter(|o| !o.long.is_empty())
            .map(|o| (distance(name, o.long), o.long))
            .filter(|&(d, long)| d <= 2 && d < long.len())
            .min();
        match near {
            Some((_, long)) => self.error(format_args!(
                "unknown option '--{name}', did you mean '--{long}'?"
            )),
            None => self.error(format_args!("unknown option '--{name}'")),
        }
    }

    /// Reads the arguments that follow the program name.
    pub fn parse<S: AsRef<str>>(&self, args: &[S]) -> Result<Matches, ArgError> {
        let mut found: Vec<(usize, Option<String>)> = Vec::new();
        let mut rest: Vec<String> = Vec::new();
        let mut args = args.iter().map(AsRef::as_ref);
        let mut options_done = false;
        while let Some(arg) = args.next() {
            let is_number = self.negative_numbers
                && arg
                    .strip_prefix('-')
                    .is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit() || c == '.'));
            if options_done || arg == "-" || !arg.starts_with('-') || is_number {
                rest.push(arg.to_string());
                options_done |= self.trailing;
            } else if arg == "--" {
                options_done = true;
            } else if let Some(body) = arg.strip_prefix("--") {
                let (name, attached) = match body.split_once('=') {
                    Some((name, value)) => (name, Some(value)),
                    None => (body, None),
                };
                let index = self
                    .options
                    .iter()
                    .position(|o| !o.long.is_empty() && o.long == name);
                let Some(index) = index else {
                    if attached.is_none() && name == "help" {
                        return Err(ArgError::Help(self.help()));
                    }
                    if attached.is_none()
                        && name == "version"
                        && let Some(version) = self.version
                    {
                        return Err(ArgError::Version(format!("{} {version}", self.name)));
                    }
                    if name == "help" || (name == "version" && self.version.is_some()) {
                        return Err(
                            self.error(format_args!("option '--{name}' does not take a value"))
                        );
                    }
                    return Err(self.unknown_long(name));
                };
                let value = match self.options[index].takes {
                    Takes::Nothing if attached.is_some() => {
                        return Err(
                            self.error(format_args!("option '--{name}' does not take a value"))
                        );
                    }
                    Takes::Nothing | Takes::OptionalValue(_) => attached,
                    Takes::Value(_) => match attached.or_else(|| args.next()) {
                        Some(value) => Some(value),
                        None => {
                            return Err(self.error(format_args!("option '--{name}' needs a value")));
                        }
                    },
                };
                found.push((index, value.map(ToString::to_string)));
            } else {
                let cluster = &arg[1..];
                for (at, c) in cluster.char_indices() {
                    let Some(index) = self.options.iter().position(|o| o.short == Some(c)) else {
                        return Err(self.error(format_args!("unknown option '-{c}'")));
                    };
                    let after = &cluster[at + c.len_utf8()..];
                    let value = match self.options[index].takes {
                        Takes::Nothing => {
                            found.push((index, None));
                            continue;
                        }
                        Takes::OptionalValue(_) => (!after.is_empty()).then_some(after),
                        Takes::Value(_) if !after.is_empty() => Some(after),
                        Takes::Value(_) => match args.next() {
                            Some(value) => Some(value),
                            None => {
                                return Err(self.error(format_args!("option '-{c}' needs a value")));
                            }
                        },
                    };
                    found.push((index, value.map(ToString::to_string)));
                    break;
                }
            }
        }
        let ranges = self.distribute(&rest)?;
        let mut values = alloc::vec![Vec::new(); self.options.len()];
        let mut counts = alloc::vec![0; self.options.len()];
        for (index, value) in &found {
            counts[*index] += 1;
            if let Some(value) = value {
                values[*index].push(value.clone());
            }
        }
        Ok(Matches {
            command: self.clone(),
            found,
            values,
            counts,
            rest,
            ranges,
        })
    }

    /// Shares the arguments among the declared names. Every name first gets its
    /// minimum, then the spare ones go from left to right.
    fn distribute(&self, rest: &[String]) -> Result<Vec<(usize, usize)>, ArgError> {
        let mut needed = 0usize;
        for p in &self.positionals {
            needed = needed.saturating_add(p.min);
            if needed > rest.len() {
                return Err(self.error(format_args!("missing operand {}", p.name)));
            }
        }
        let mut spare = rest.len() - needed;
        let mut at = 0;
        let mut ranges = Vec::new();
        for p in &self.positionals {
            let extra = spare.min(p.max - p.min);
            spare -= extra;
            ranges.push((at, at + p.min + extra));
            at += p.min + extra;
        }
        match rest.get(at) {
            Some(extra) => Err(self.error(format_args!("extra operand '{extra}'"))),
            None => Ok(ranges),
        }
    }

    /// The help text, at most 80 columns wide.
    pub fn help(&self) -> String {
        let mut out = format!("Usage: {}", self.name);
        match self.usage {
            Some(usage) => {
                out.push(' ');
                out.push_str(usage);
            }
            None => {
                out.push_str(" [OPTION]...");
                for p in &self.positionals {
                    let many = if p.max > 1 { "..." } else { "" };
                    if p.min == 0 {
                        out.push_str(&format!(" [{}]{many}", p.name));
                    } else {
                        out.push_str(&format!(" {}{many}", p.name));
                    }
                }
            }
        }
        out.push('\n');
        if !self.about.is_empty() {
            for line in wrap(self.about, 80) {
                out.push_str(&line);
                out.push('\n');
            }
        }

        let arguments: Vec<(String, &str)> = self
            .positionals
            .iter()
            .filter(|p| !p.help.is_empty())
            .map(|p| (format!("  {}", p.name), p.help))
            .collect();

        let mut options: Vec<(String, &str)> = self
            .options
            .iter()
            .map(|o| {
                let mut left = match o.short {
                    Some(c) if o.long.is_empty() => format!("  -{c}"),
                    Some(c) => format!("  -{c}, --{}", o.long),
                    None => format!("      --{}", o.long),
                };
                match o.takes {
                    Takes::Nothing => {}
                    Takes::Value(v) if o.long.is_empty() => left.push_str(&format!(" {v}")),
                    Takes::Value(v) => left.push_str(&format!("={v}")),
                    Takes::OptionalValue(v) if o.long.is_empty() => {
                        left.push_str(&format!("[{v}]"))
                    }
                    Takes::OptionalValue(v) => left.push_str(&format!("[={v}]")),
                }
                (left, o.help)
            })
            .collect();
        if !self.options.iter().any(|o| o.long == "help") {
            options.push(("      --help".to_string(), "Show this help and exit"));
        }
        if self.version.is_some() && !self.options.iter().any(|o| o.long == "version") {
            options.push(("      --version".to_string(), "Show the version and exit"));
        }

        let column = arguments
            .iter()
            .chain(&options)
            .map(|(left, _)| left.chars().count())
            .filter(|&n| n <= 28)
            .max()
            .unwrap_or(0)
            + 2;
        for (title, rows) in [("Arguments", arguments), ("Options", options)] {
            if rows.is_empty() {
                continue;
            }
            out.push_str(&format!("\n{title}:\n"));
            for (left, help) in rows {
                let width = left.chars().count();
                out.push_str(&left);
                let mut used = width;
                if width + 2 > column {
                    out.push('\n');
                    used = 0;
                }
                for (i, line) in wrap(help, 80 - column).iter().enumerate() {
                    if i > 0 {
                        out.push('\n');
                        used = 0;
                    }
                    if !line.is_empty() {
                        for _ in used..column {
                            out.push(' ');
                        }
                        out.push_str(line);
                    }
                }
                out.push('\n');
            }
        }
        if !self.after_help.is_empty() {
            out.push('\n');
            for line in wrap(self.after_help, 80) {
                out.push_str(&line);
                out.push('\n');
            }
        }
        out
    }
}

/// Edit distance, for suggestions.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    // Longer input cannot be a typo of a short option name.
    if a.len() > 64 {
        return usize::MAX;
    }
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let next = (diagonal + usize::from(ca != cb))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            diagonal = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

/// What was found on the command line.
///
/// Options are looked up by their long name, or by the short letter.
#[derive(Clone, Debug)]
pub struct Matches {
    command: Command,
    found: Vec<(usize, Option<String>)>,
    values: Vec<Vec<String>>,
    counts: Vec<usize>,
    rest: Vec<String>,
    ranges: Vec<(usize, usize)>,
}

impl Matches {
    fn index(&self, id: &str) -> Option<usize> {
        let index = self.command.options.iter().position(|o| o.is(id));
        debug_assert!(index.is_some(), "option {id} was never declared");
        index
    }

    /// Whether the option was given.
    pub fn flag(&self, id: &str) -> bool {
        self.count(id) > 0
    }

    /// How often the option was given.
    pub fn count(&self, id: &str) -> usize {
        self.index(id).map_or(0, |i| self.counts[i])
    }

    /// The value of the last occurrence that had one.
    pub fn value(&self, id: &str) -> Option<&str> {
        self.values(id).last().map(String::as_str)
    }

    /// All values of a repeated option, in order.
    pub fn values(&self, id: &str) -> &[String] {
        self.index(id).map_or(&[], |i| &self.values[i])
    }

    /// The value read as a number or another type. The error names the option.
    pub fn parsed<T: FromStr>(&self, id: &str) -> Result<Option<T>, ArgError> {
        let Some(text) = self.value(id) else {
            return Ok(None);
        };
        match text.parse() {
            Ok(value) => Ok(Some(value)),
            Err(_) => {
                let option = self
                    .index(id)
                    .map_or_else(String::new, |i| self.command.options[i].shown());
                Err(self
                    .command
                    .error(format_args!("invalid value '{text}' for {option}")))
            }
        }
    }

    /// Which of several options came last, as in `ls -l -1`. Returns the id
    /// from the list that was passed in.
    pub fn last_of<'a>(&self, ids: &[&'a str]) -> Option<&'a str> {
        self.found.iter().rev().find_map(|(index, _)| {
            ids.iter()
                .find(|id| self.command.options[*index].is(id))
                .copied()
        })
    }

    /// Every option in the order given, with its long name (or letter) and value.
    pub fn in_order(&self) -> impl Iterator<Item = (String, Option<&str>)> {
        self.found.iter().map(|(index, value)| {
            let o = &self.command.options[*index];
            let name = match o.short {
                Some(c) if o.long.is_empty() => c.to_string(),
                _ => o.long.to_string(),
            };
            (name, value.as_deref())
        })
    }

    /// All arguments that are not options.
    pub fn positionals(&self) -> &[String] {
        &self.rest
    }

    /// The `n`th argument that is not an option.
    pub fn positional(&self, n: usize) -> Option<&str> {
        self.rest.get(n).map(String::as_str)
    }

    /// The arguments that belong to a declared name.
    pub fn named(&self, name: &str) -> &[String] {
        let index = self.command.positionals.iter().position(|p| p.name == name);
        debug_assert!(index.is_some(), "argument {name} was never declared");
        index.map_or(&[], |i| {
            let (from, to) = self.ranges[i];
            &self.rest[from..to]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command() -> Command {
        Command::new("demo")
            .about("Show what the parser does")
            .version("1.0")
            .flag('a', "all", "Include everything")
            .flag('v', "verbose", "Say more")
            .flag(None, "dry-run", "Do nothing")
            .flag('1', "", "One per line")
            .option('n', "lines", "COUNT", "How many lines")
            .option('e', "exclude", "PATTERN", "Skip matching names")
            .optional_value(None, "color", "WHEN", "Use colour")
            .optional_value('i', "in-place", "SUFFIX", "Edit files in place")
            .positional("FILE", "Files to read", 0, usize::MAX)
    }

    fn parse(args: &[&str]) -> Matches {
        command().parse(args).unwrap()
    }

    fn message(args: &[&str]) -> String {
        match command().parse(args).unwrap_err() {
            ArgError::Usage { message, .. } => message,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn short_options_combine() {
        let m = parse(&["-avv1", "-n5", "-e", "x", "-ae=y"]);
        assert!(m.flag("all") && m.flag("a") && m.flag("1"));
        assert_eq!(m.count("verbose"), 2);
        assert_eq!(m.count("all"), 2);
        assert_eq!(m.value("lines"), Some("5"));
        assert_eq!(m.values("exclude"), ["x", "=y"]);
        assert_eq!(m.value("e"), Some("=y"));
        let m = parse(&["-an", "7"]);
        assert_eq!(m.parsed::<u32>("lines"), Ok(Some(7)));
        assert_eq!(parse(&[]).parsed::<u32>("lines"), Ok(None));
    }

    #[test]
    fn long_options() {
        let m = parse(&[
            "--all",
            "--lines=3",
            "--lines",
            "4",
            "--exclude=",
            "--dry-run",
        ]);
        assert!(m.flag("all") && m.flag("dry-run"));
        assert_eq!(m.values("lines"), ["3", "4"]);
        assert_eq!(m.value("lines"), Some("4"));
        assert_eq!(m.value("exclude"), Some(""));
        // A required value may begin with a dash.
        assert_eq!(parse(&["--lines", "-3"]).value("lines"), Some("-3"));
        assert_eq!(parse(&["-n", "--all"]).value("lines"), Some("--all"));
    }

    #[test]
    fn optional_values_must_be_attached() {
        let m = parse(&["--color", "auto"]);
        assert!(m.flag("color"));
        assert_eq!(m.value("color"), None);
        assert_eq!(m.positionals(), ["auto"]);
        assert_eq!(parse(&["--color=never"]).value("color"), Some("never"));
        assert_eq!(parse(&["-i.bak"]).value("in-place"), Some(".bak"));
        let m = parse(&["-i", "file"]);
        assert!(m.flag("in-place"));
        assert_eq!(m.value("in-place"), None);
        assert_eq!(m.positionals(), ["file"]);
    }

    #[test]
    fn end_of_options_and_dash() {
        let m = parse(&["x", "-a", "-", "--", "-v", "--help", "--"]);
        assert!(m.flag("all") && !m.flag("verbose"));
        assert_eq!(m.positionals(), ["x", "-", "-v", "--help", "--"]);
        assert_eq!(m.positional(1), Some("-"));
        assert_eq!(m.positional(9), None);
    }

    #[test]
    fn errors_say_what_is_wrong() {
        assert_eq!(message(&["-x"]), "unknown option '-x'");
        assert_eq!(message(&["-ax"]), "unknown option '-x'");
        assert_eq!(message(&["--nope"]), "unknown option '--nope'");
        assert_eq!(
            message(&["--verbos"]),
            "unknown option '--verbos', did you mean '--verbose'?"
        );
        assert_eq!(
            message(&["--all=1"]),
            "option '--all' does not take a value"
        );
        assert_eq!(message(&["--lines"]), "option '--lines' needs a value");
        assert_eq!(
            message(&["--help=all"]),
            "option '--help' does not take a value"
        );
        assert_eq!(
            message(&["--version=2"]),
            "option '--version' does not take a value"
        );
        assert_eq!(message(&["-n"]), "option '-n' needs a value");
        assert_eq!(message(&["-é"]), "unknown option '-é'");
        let e = parse(&["-n", "many"]).parsed::<u32>("lines").unwrap_err();
        assert_eq!(e.exit_code(), 2);
        assert_eq!(
            e.to_string(),
            "demo: invalid value 'many' for --lines\nTry 'demo --help' for more information."
        );
    }

    #[test]
    fn positional_counts() {
        let cp = Command::new("cp")
            .positional("SOURCE", "", 1, usize::MAX)
            .positional("DEST", "", 1, 1);
        let m = cp.parse(&["a", "b", "c"]).unwrap();
        assert_eq!(m.named("SOURCE"), ["a", "b"]);
        assert_eq!(m.named("DEST"), ["c"]);
        let e = cp.parse(&["a"]).unwrap_err();
        assert_eq!(e, cp.error("missing operand DEST"));
        let e = cp.parse::<&str>(&[]).unwrap_err();
        assert_eq!(e, cp.error("missing operand SOURCE"));
        let one = Command::new("one").positional("X", "", 0, 1);
        assert_eq!(
            one.parse(&["a", "b"]).unwrap_err(),
            one.error("extra operand 'b'")
        );
        assert!(one.parse::<&str>(&[]).unwrap().named("X").is_empty());
        let none = Command::new("none");
        assert_eq!(
            none.parse(&["a"]).unwrap_err(),
            none.error("extra operand 'a'")
        );
    }

    #[test]
    fn trailing_and_negative_numbers() {
        let sudo = Command::new("sudo")
            .flag('n', "", "")
            .trailing()
            .positional("COMMAND", "", 1, usize::MAX);
        let m = sudo.parse(&["-n", "ls", "-l", "--", "-n"]).unwrap();
        assert_eq!(m.positionals(), ["ls", "-l", "--", "-n"]);
        assert_eq!(m.count("n"), 1);
        let seq = Command::new("seq")
            .allow_negative_numbers()
            .positional("N", "", 1, 3);
        assert_eq!(
            seq.parse(&["-5", "-.5", "5"]).unwrap().positionals(),
            ["-5", "-.5", "5"]
        );
        assert!(seq.parse(&["-x"]).is_err());
    }

    #[test]
    fn order_between_options() {
        let m = parse(&["-a1", "--verbose", "-n2", "-a"]);
        assert_eq!(m.last_of(&["all", "verbose"]), Some("all"));
        assert_eq!(m.last_of(&["1", "verbose"]), Some("verbose"));
        assert_eq!(m.last_of(&["dry-run"]), None);
        let order: Vec<_> = m.in_order().collect();
        assert_eq!(order[1], ("1".to_string(), None));
        assert_eq!(order[3], ("lines".to_string(), Some("2")));
    }

    #[test]
    fn help_and_version() {
        let Err(ArgError::Help(help)) = command().parse(&["x", "--help", "--bogus"]) else {
            panic!("no help");
        };
        assert!(
            help.starts_with("Usage: demo [OPTION]... [FILE]...\nShow what"),
            "{help}"
        );
        for part in [
            "\nArguments:\n  FILE ",
            "  -a, --all ",
            "      --dry-run ",
            "  -1  ",
            "  -n, --lines=COUNT ",
            "      --color[=WHEN] ",
            "      --help ",
            "      --version ",
        ] {
            assert!(help.contains(part), "{part:?} in {help}");
        }
        assert!(help.lines().all(|l| l.chars().count() <= 80), "{help}");
        assert_eq!(
            command().parse(&["--version"]).unwrap_err(),
            ArgError::Version("demo 1.0".to_string())
        );
        assert_eq!(command().parse(&["--version"]).unwrap_err().exit_code(), 0);
        let plain = Command::new("x");
        assert!(
            plain
                .parse(&["--version"])
                .is_err_and(|e| e.exit_code() == 2)
        );
        // A program may use -h for something else.
        let du = Command::new("du").flag('h', "human", "Readable sizes");
        assert!(du.parse(&["-h"]).unwrap().flag("human"));
    }

    #[test]
    fn long_help_is_wrapped() {
        let c = Command::new("x").option(
            None,
            "a-very-long-option-name-indeed",
            "VALUE",
            "This help text is long enough that it has to be broken over more than one line of output",
        );
        let help = c.help();
        assert!(help.lines().all(|l| l.chars().count() <= 80), "{help}");
        assert!(help.contains("=VALUE\n"), "{help}");
    }
}
