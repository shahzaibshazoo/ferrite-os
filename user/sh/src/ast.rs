//! The syntax tree of the shell language.

use core::cell::OnceCell;
use fe_ulib::prelude::*;

/// A word as written, before any expansion.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Word {
    /// The pieces of the word in order.
    pub parts: Vec<Part>,
}

impl Word {
    /// A word made of one unquoted literal.
    pub fn literal(text: &str) -> Word {
        Word {
            parts: vec![Part::Lit(text.into())],
        }
    }

    /// The text of the word if it is a single unquoted literal.
    pub fn as_literal(&self) -> Option<&str> {
        match self.parts.as_slice() {
            [Part::Lit(t)] => Some(t),
            _ => None,
        }
    }

    /// The text of the word if it contains no expansion at all.
    pub fn static_text(&self) -> Option<String> {
        fn add(parts: &[Part], out: &mut String) -> bool {
            parts.iter().all(|p| match p {
                Part::Lit(t) | Part::Quoted(t) => {
                    out.push_str(t);
                    true
                }
                Part::Double(inner) => add(inner, out),
                _ => false,
            })
        }
        let mut out = String::new();
        add(&self.parts, &mut out).then_some(out)
    }
}

/// One piece of a word.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    /// Unquoted text. Wildcards, braces and a leading tilde are still active.
    Lit(String),
    /// Text from single quotes or after a backslash.
    Quoted(String),
    /// The inside of double quotes.
    Double(Vec<Part>),
    /// `$name` and every `${...}` form.
    Param(Box<Param>),
    /// `$(...)` and backquotes.
    Command(Rc<Program>),
    /// `$((...))`.
    Arith(Box<Word>),
}

/// The subscript of an array expansion.
#[derive(Debug, Clone, PartialEq)]
pub enum Index {
    /// `[@]`
    At,
    /// `[*]`
    Star,
    /// An arithmetic expression.
    Expr(Word),
}

/// A parameter expansion.
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    /// Variable name, digits or one of `@*#?-$!`.
    pub name: String,
    /// Array subscript.
    pub index: Option<Index>,
    /// `${#name}`
    pub length: bool,
    /// `${!name}`
    pub indirect: bool,
    /// What is done with the value.
    pub op: ParamOp,
}

/// The operator of a `${...}` expansion.
#[derive(Debug, Clone, PartialEq)]
pub enum ParamOp {
    /// The plain value.
    Plain,
    /// `-` and `:-`
    Default { colon: bool, word: Word },
    /// `=` and `:=`
    Assign { colon: bool, word: Word },
    /// `?` and `:?`
    Error { colon: bool, word: Word },
    /// `+` and `:+`
    Alternate { colon: bool, word: Word },
    /// `#`, `##`, `%` and `%%`
    Trim {
        suffix: bool,
        longest: bool,
        pattern: Word,
    },
    /// `/`, `//`, `/#` and `/%`
    Replace {
        all: bool,
        anchor: Anchor,
        pattern: Word,
        replacement: Word,
    },
    /// `:offset` and `:offset:length`
    Substring { offset: Word, length: Option<Word> },
    /// `^`, `^^`, `,` and `,,`
    Case {
        upper: bool,
        all: bool,
        pattern: Word,
    },
    /// `@Q`, `@U`, `@L`
    Transform(char),
    /// `${!prefix*}`
    Names,
}

/// Where a `${name/pattern/text}` replacement may match.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Anchor {
    /// Anywhere.
    None,
    /// `/#`
    Start,
    /// `/%`
    End,
}

/// A redirection operator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RedirKind {
    /// `<`
    Read,
    /// `>`
    Write,
    /// `>|`
    Clobber,
    /// `>>`
    Append,
    /// `<>`
    ReadWrite,
    /// `<&`
    DupIn,
    /// `>&`
    DupOut,
    /// `<<` and `<<-`
    HereDoc,
    /// `<<<`
    HereString,
    /// `&>`
    Both,
    /// `&>>`
    BothAppend,
}

/// One redirection.
#[derive(Debug, Clone, PartialEq)]
pub struct Redirect {
    /// The descriptor written before the operator.
    pub fd: Option<i32>,
    /// The operator.
    pub kind: RedirKind,
    /// The file name, descriptor or here string.
    pub target: Word,
    /// The body of a here document, filled in when the line ends.
    pub body: Rc<OnceCell<Word>>,
}

/// The value of an assignment.
#[derive(Debug, Clone, PartialEq)]
pub enum AssignValue {
    /// `name=word`
    Scalar(Word),
    /// `name=(a b [5]=c)`
    Array(Vec<(Option<Word>, Word)>),
}

/// `name=value`, `name+=value` or `name[index]=value`.
#[derive(Debug, Clone, PartialEq)]
pub struct Assign {
    /// The variable.
    pub name: String,
    /// The subscript.
    pub index: Option<Word>,
    /// `+=`
    pub append: bool,
    /// The right hand side.
    pub value: AssignValue,
}

/// An argument of a simple command.
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    /// An ordinary word.
    Word(Word),
    /// An assignment given to `export`, `readonly`, `local` or `declare`.
    Assign(Assign),
}

/// Assignments, words and redirections.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Simple {
    /// Line the command starts on.
    pub line: u32,
    /// Assignments before the command name.
    pub assigns: Vec<Assign>,
    /// Command name and arguments.
    pub args: Vec<Arg>,
    /// Redirections in order.
    pub redirects: Vec<Redirect>,
}

/// The expression of `[[ ... ]]`.
#[derive(Debug, Clone, PartialEq)]
pub enum Cond {
    /// A word alone is true if it is not empty.
    Word(Word),
    /// `-f file` and the like.
    Unary(String, Word),
    /// `a == b` and the like.
    Binary(Word, String, Word),
    /// `! e`
    Not(Box<Cond>),
    /// `a && b`
    And(Box<Cond>, Box<Cond>),
    /// `a || b`
    Or(Box<Cond>, Box<Cond>),
}

/// What ends an arm of `case`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CaseEnd {
    /// `;;`
    Break,
    /// `;&`: run the next arm too.
    FallThrough,
    /// `;;&`: test the next patterns too.
    Continue,
}

/// One arm of `case`.
#[derive(Debug, Clone, PartialEq)]
pub struct CaseArm {
    /// The patterns separated by `|`.
    pub patterns: Vec<Word>,
    /// The commands.
    pub body: Program,
    /// The terminator.
    pub end: CaseEnd,
}

/// A command with a structure of its own.
#[derive(Debug, Clone, PartialEq)]
pub enum Compound {
    /// `{ ...; }`
    Group(Program),
    /// `( ... )`
    Subshell(Program),
    /// `if` with its `elif` branches.
    If {
        branches: Vec<(Program, Program)>,
        otherwise: Option<Program>,
    },
    /// `while` and `until`.
    Loop {
        until: bool,
        condition: Program,
        body: Program,
    },
    /// `for name in words`; without `in` the positional parameters.
    For {
        name: String,
        words: Option<Vec<Word>>,
        body: Program,
    },
    /// `for ((a; b; c))`
    ForArith {
        init: Word,
        condition: Word,
        step: Word,
        body: Program,
    },
    /// `case`
    Case { word: Word, arms: Vec<CaseArm> },
    /// `[[ ... ]]`
    Cond(Cond),
    /// `(( ... ))`
    Arith(Word),
}

/// A function definition.
#[derive(Debug, Clone, PartialEq)]
pub struct Function {
    /// Its name.
    pub name: String,
    /// The body, a compound command with its redirections.
    pub body: Command,
    /// The text of the definition, for `type` and `declare -f`.
    pub source: String,
}

/// Any command.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// A simple command.
    Simple(Simple),
    /// A compound command and the redirections after it.
    Compound {
        line: u32,
        body: Box<Compound>,
        redirects: Vec<Redirect>,
    },
    /// A function definition.
    Function(Rc<Function>),
}

/// Commands joined by `|`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Pipeline {
    /// `!` in front.
    pub negate: bool,
    /// The `time` keyword.
    pub timed: bool,
    /// The stages, at least one unless `time` or `!` stands alone.
    pub commands: Vec<Command>,
    /// Source text, for job messages.
    pub text: String,
}

/// Pipelines joined by `&&` and `||`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AndOr {
    /// The first pipeline.
    pub first: Pipeline,
    /// The others, with true for `&&`.
    pub rest: Vec<(bool, Pipeline)>,
    /// Source text, for job messages.
    pub text: String,
}

/// An and-or list and how it ends.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Item {
    /// The list.
    pub list: AndOr,
    /// Ends with `&`.
    pub background: bool,
}

/// A sequence of and-or lists.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Program {
    /// In order.
    pub items: Vec<Item>,
}

impl Program {
    /// A program with exactly one command.
    pub fn single(command: Command) -> Program {
        Program {
            items: vec![Item {
                list: AndOr {
                    first: Pipeline {
                        commands: vec![command],
                        ..Pipeline::default()
                    },
                    ..AndOr::default()
                },
                background: false,
            }],
        }
    }

    /// The command if the program is nothing but one command.
    pub fn as_single(&self) -> Option<&Command> {
        match self.items.as_slice() {
            [
                Item {
                    list,
                    background: false,
                },
            ] if list.rest.is_empty() && !list.first.negate && !list.first.timed => {
                match list.first.commands.as_slice() {
                    [c] => Some(c),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}
