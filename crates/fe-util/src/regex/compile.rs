//! Turning the tree into a program for the machine in `vm`.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use super::parse::{Assertion, Class, Node, fold};
use super::{MAX_PROGRAM, RegexError};

#[derive(Clone, Copy, Debug)]
pub(super) enum Inst {
    Char(char),
    /// A character in its case folded form.
    Folded(char),
    Any,
    AnyButNewline,
    /// Index into the table of classes.
    Class(usize),
    Assert(Assertion),
    /// Remember the position.
    Save(usize),
    Jump(usize),
    /// Try the first target, and with less priority the second.
    Split(usize, usize),
    /// The end of one round of a repetition whose body can match nothing. If
    /// the round began here, at `head`, without consuming, leave the loop.
    /// This is what backtracking engines do.
    EndRound {
        head: usize,
        again: usize,
        exit: usize,
    },
    Match,
}

#[derive(Debug)]
pub(super) struct Program {
    pub(super) insts: Vec<Inst>,
    pub(super) classes: Vec<Arc<Class>>,
    /// Text that every match starts with.
    pub(super) prefix: String,
    /// Every match starts at the start of the text.
    pub(super) anchored: bool,
    /// What every match begins with, when that leaves something out.
    pub(super) starts: Option<Starts>,
}

/// The first bytes that a match can have, so that a search can pass over all
/// others without running the machine.
#[derive(Debug)]
pub(super) struct Starts {
    ascii: [bool; 128],
    /// A match may begin with a character beyond ASCII.
    other: bool,
}

impl Starts {
    /// Only lead bytes count beyond ASCII, so a search stops at a boundary.
    pub(super) fn admits(&self, byte: u8) -> bool {
        match self.ascii.get(usize::from(byte)) {
            Some(&admitted) => admitted,
            None => self.other && byte >= 0xC0,
        }
    }
}

/// Collects what the instructions reachable without reading can read. `None`
/// when a match may be empty or begin with almost anything.
fn starts(insts: &[Inst], classes: &[Arc<Class>]) -> Option<Starts> {
    let mut out = Starts {
        ascii: [false; 128],
        other: false,
    };
    let mut seen = alloc::vec![false; insts.len()];
    let mut work = alloc::vec![0];
    while let Some(pc) = work.pop() {
        if core::mem::replace(&mut seen[pc], true) {
            continue;
        }
        match insts[pc] {
            Inst::Jump(to) => work.push(to),
            Inst::Split(first, second) => work.extend([first, second]),
            Inst::EndRound { again, exit, .. } => work.extend([again, exit]),
            // Taking an assertion to hold only lets too much through.
            Inst::Save(_) | Inst::Assert(_) => work.push(pc + 1),
            Inst::Char(c) => match out.ascii.get_mut(c as usize) {
                Some(admitted) => *admitted = true,
                None => out.other = true,
            },
            Inst::Folded(want) => {
                for b in 0..128u8 {
                    out.ascii[usize::from(b)] |= fold(char::from(b)) == want;
                }
                out.other = true;
            }
            Inst::Class(i) => {
                for b in 0..128u8 {
                    out.ascii[usize::from(b)] |= classes[i].matches(char::from(b));
                }
                out.other = true;
            }
            Inst::Any | Inst::AnyButNewline | Inst::Match => return None,
        }
    }
    out.ascii.contains(&false).then_some(out)
}

/// Targets that are not known yet.
const UNKNOWN: usize = usize::MAX;

struct Compiler {
    insts: Vec<Inst>,
    classes: Vec<Arc<Class>>,
    /// Bounds the work for patterns that repeat nothing many times over.
    steps: usize,
}

const TOO_LARGE: RegexError = RegexError {
    message: "pattern is too large",
    position: 0,
};

impl Compiler {
    fn emit(&mut self, inst: Inst) -> Result<usize, RegexError> {
        if self.insts.len() >= MAX_PROGRAM {
            return Err(TOO_LARGE);
        }
        self.insts.push(inst);
        Ok(self.insts.len() - 1)
    }

    fn here(&self) -> usize {
        self.insts.len()
    }

    /// A split that prefers to go on with the next instruction when greedy.
    fn branch(&self, at: usize, other: usize, greedy: bool) -> Inst {
        if greedy {
            Inst::Split(at + 1, other)
        } else {
            Inst::Split(other, at + 1)
        }
    }

    fn node(&mut self, node: &Node) -> Result<(), RegexError> {
        self.steps += 1;
        if self.steps > 4 * MAX_PROGRAM {
            return Err(TOO_LARGE);
        }
        match node {
            Node::Empty => {}
            Node::Literal(c, false) => {
                self.emit(Inst::Char(*c))?;
            }
            Node::Literal(c, true) => {
                self.emit(Inst::Folded(fold(*c)))?;
            }
            Node::Any { newline: true } => {
                self.emit(Inst::Any)?;
            }
            Node::Any { newline: false } => {
                self.emit(Inst::AnyButNewline)?;
            }
            Node::Class(class) => {
                self.classes.push(class.clone());
                self.emit(Inst::Class(self.classes.len() - 1))?;
            }
            Node::Assert(a) => {
                self.emit(Inst::Assert(*a))?;
            }
            Node::Concat(nodes) => {
                for n in nodes {
                    self.node(n)?;
                }
            }
            Node::Alternate(branches) => {
                let mut jumps = Vec::new();
                for (i, branch) in branches.iter().enumerate() {
                    if i + 1 == branches.len() {
                        self.node(branch)?;
                    } else {
                        let split = self.emit(Inst::Split(UNKNOWN, UNKNOWN))?;
                        self.node(branch)?;
                        jumps.push(self.emit(Inst::Jump(UNKNOWN))?);
                        self.insts[split] = Inst::Split(split + 1, self.here());
                    }
                }
                let end = self.here();
                for jump in jumps {
                    self.insts[jump] = Inst::Jump(end);
                }
            }
            Node::Group(index, node) => match index {
                Some(i) => {
                    self.emit(Inst::Save(2 * i))?;
                    self.node(node)?;
                    self.emit(Inst::Save(2 * i + 1))?;
                }
                None => self.node(node)?,
            },
            Node::Repeat {
                node,
                min,
                max,
                greedy,
            } => self.repeat(node, *min, *max, *greedy)?,
        }
        Ok(())
    }

    fn repeat(
        &mut self,
        node: &Node,
        min: u32,
        max: Option<u32>,
        greedy: bool,
    ) -> Result<(), RegexError> {
        let empty = node.can_be_empty();
        // `x+` needs only one copy of `x`, unless it can match nothing.
        let plus = max.is_none() && min > 0 && !empty;
        let mut last = self.here();
        for _ in 0..min {
            last = self.here();
            self.node(node)?;
            if self.here() == last {
                // The body has no instructions, so more copies change nothing.
                break;
            }
        }
        match max {
            None if plus => {
                let split = self.here();
                let next = split + 1;
                self.emit(if greedy {
                    Inst::Split(last, next)
                } else {
                    Inst::Split(next, last)
                })?;
            }
            None => {
                let head = self.emit(Inst::Split(UNKNOWN, UNKNOWN))?;
                self.node(node)?;
                let end = if empty {
                    let at = self.here();
                    self.emit(Inst::EndRound {
                        head,
                        again: head,
                        exit: at + 1,
                    })?
                } else {
                    self.emit(Inst::Jump(head))?
                };
                self.insts[head] = self.branch(head, end + 1, greedy);
            }
            Some(max) => {
                let mut splits = Vec::new();
                let mut rounds = Vec::new();
                for _ in min..max {
                    let split = self.emit(Inst::Split(UNKNOWN, UNKNOWN))?;
                    splits.push(split);
                    self.node(node)?;
                    if empty {
                        let at = self.here();
                        rounds.push(self.emit(Inst::EndRound {
                            head: split,
                            again: at + 1,
                            exit: UNKNOWN,
                        })?);
                    }
                }
                let end = self.here();
                for split in splits {
                    self.insts[split] = self.branch(split, end, greedy);
                }
                for round in rounds {
                    if let Inst::EndRound { exit, .. } = &mut self.insts[round] {
                        *exit = end;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Literal characters that every match begins with, and whether every match is
/// tied to the start of the text.
fn leading(insts: &[Inst]) -> (String, bool) {
    let mut prefix = String::new();
    for inst in insts {
        match *inst {
            Inst::Save(_) => {}
            Inst::Char(c) => prefix.push(c),
            Inst::Assert(Assertion::TextStart) if prefix.is_empty() => return (prefix, true),
            _ => break,
        }
    }
    (prefix, false)
}

pub(super) fn compile(node: &Node) -> Result<Program, RegexError> {
    let mut compiler = Compiler {
        insts: Vec::new(),
        classes: Vec::new(),
        steps: 0,
    };
    compiler.emit(Inst::Save(0))?;
    compiler.node(node)?;
    compiler.emit(Inst::Save(1))?;
    compiler.emit(Inst::Match)?;
    let (prefix, anchored) = leading(&compiler.insts);
    let starts = starts(&compiler.insts, &compiler.classes);
    Ok(Program {
        insts: compiler.insts,
        classes: compiler.classes,
        prefix,
        anchored,
        starts,
    })
}
