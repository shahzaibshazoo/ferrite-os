//! The machine that runs a program over a text, all alternatives at once. Each
//! instruction is visited at most once per character, which keeps the time
//! linear in the length of the text.

use alloc::vec;
use alloc::vec::Vec;

use super::compile::{Inst, Program};
use super::parse::{Assertion, fold, is_word};

/// A group that has not matched.
pub(super) const UNSET: usize = usize::MAX;

/// Threads waiting to read a character, in order of priority.
#[derive(Default)]
struct List {
    pcs: Vec<usize>,
    /// `width` slots for each thread.
    slots: Vec<usize>,
}

impl List {
    fn clear(&mut self) {
        self.pcs.clear();
        self.slots.clear();
    }
}

enum Frame {
    Explore(usize),
    Restore(usize, usize),
    Leave(usize),
}

struct Machine<'a> {
    program: &'a Program,
    text: &'a str,
    /// Generation in which each instruction was last reached.
    seen: Vec<u64>,
    generation: u64,
    /// Branch points on the way to the instruction being explored.
    on_path: Vec<bool>,
    stack: Vec<Frame>,
    width: usize,
}

impl Machine<'_> {
    fn holds(&self, assertion: Assertion, at: usize) -> bool {
        let before = self.text[..at].chars().next_back();
        let after = self.text[at..].chars().next();
        let word_before = before.is_some_and(is_word);
        let word_after = after.is_some_and(is_word);
        match assertion {
            Assertion::TextStart => before.is_none(),
            Assertion::TextEnd => after.is_none(),
            Assertion::LineStart => before.is_none_or(|c| c == '\n'),
            Assertion::LineEnd => after.is_none_or(|c| c == '\n'),
            Assertion::WordBoundary => word_before != word_after,
            Assertion::NotWordBoundary => !self.text.is_empty() && word_before == word_after,
            Assertion::WordStart => !word_before && word_after,
            Assertion::WordEnd => word_before && !word_after,
        }
    }

    /// Follows every path that reads no character from `pc` and adds the
    /// threads found to `list`.
    fn add(&mut self, list: &mut List, pc: usize, at: usize, slots: &mut [usize]) {
        self.stack.push(Frame::Explore(pc));
        while let Some(frame) = self.stack.pop() {
            let mut pc = match frame {
                Frame::Restore(slot, old) => {
                    slots[slot] = old;
                    continue;
                }
                Frame::Leave(pc) => {
                    self.on_path[pc] = false;
                    continue;
                }
                Frame::Explore(pc) => pc,
            };
            loop {
                if self.seen[pc] == self.generation {
                    break;
                }
                self.seen[pc] = self.generation;
                match self.program.insts[pc] {
                    Inst::Jump(to) => pc = to,
                    Inst::Split(first, second) => {
                        self.on_path[pc] = true;
                        self.stack.push(Frame::Leave(pc));
                        self.stack.push(Frame::Explore(second));
                        pc = first;
                    }
                    Inst::Save(slot) => {
                        if slot < self.width {
                            self.stack.push(Frame::Restore(slot, slots[slot]));
                            slots[slot] = at;
                        }
                        pc += 1;
                    }
                    Inst::Assert(a) => {
                        if !self.holds(a, at) {
                            break;
                        }
                        pc += 1;
                    }
                    Inst::EndRound { head, again, exit } => {
                        pc = if self.on_path[head] { exit } else { again };
                    }
                    _ => {
                        list.pcs.push(pc);
                        list.slots.extend_from_slice(slots);
                        break;
                    }
                }
            }
        }
    }

    fn reads(&self, inst: Inst, c: char) -> bool {
        match inst {
            Inst::Char(want) => c == want,
            Inst::Folded(want) => fold(c) == want,
            Inst::Any => true,
            Inst::AnyButNewline => c != '\n',
            Inst::Class(i) => self.program.classes[i].matches(c),
            _ => false,
        }
    }
}

/// What kind of match is wanted.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// The first match at or after the start.
    Search,
    /// A match that begins at the start.
    Anchored,
    /// A match from the start to the end of the text.
    Whole,
}

/// Looks for a match from `start`, which is a character boundary inside the
/// text. `slots` receives as many positions as it has room for. With no room
/// the answer comes as early as possible.
pub(super) fn run(
    program: &Program,
    text: &str,
    start: usize,
    mode: Mode,
    slots: &mut [usize],
) -> bool {
    let width = slots.len();
    let size = program.insts.len();
    let mut machine = Machine {
        program,
        text,
        seen: vec![0; size],
        generation: 1,
        on_path: vec![false; size],
        stack: Vec::new(),
        width,
    };
    let mut current = List::default();
    let mut next = List::default();
    let mut fresh = vec![UNSET; width];
    let anchored = mode != Mode::Search || program.anchored;
    if program.anchored && start > 0 {
        return false;
    }
    let mut found = false;
    let mut at = start;
    loop {
        if !found && (at == start || !anchored) {
            if current.pcs.is_empty() && !anchored {
                // Nothing is under way, so jump to where a match can begin.
                let skip = if !program.prefix.is_empty() {
                    text[at..].find(program.prefix.as_str())
                } else if let Some(starts) = &program.starts {
                    text.as_bytes()[at..].iter().position(|&b| starts.admits(b))
                } else {
                    Some(0)
                };
                let Some(skip) = skip else {
                    break;
                };
                if skip > 0 {
                    at += skip;
                    machine.generation += 1;
                }
            }
            fresh.fill(UNSET);
            machine.add(&mut current, 0, at, &mut fresh);
        }
        if current.pcs.is_empty() && (found || anchored) {
            break;
        }
        let c = text[at..].chars().next();
        let after = at + c.map_or(0, char::len_utf8);
        machine.generation += 1;
        next.clear();
        for (i, &pc) in current.pcs.iter().enumerate() {
            let thread = &current.slots[i * width..(i + 1) * width];
            let inst = program.insts[pc];
            if matches!(inst, Inst::Match) {
                if mode == Mode::Whole && c.is_some() {
                    continue;
                }
                slots.copy_from_slice(thread);
                found = true;
                // Threads further down have less priority than this match.
                break;
            }
            if let Some(c) = c
                && machine.reads(inst, c)
            {
                fresh.copy_from_slice(thread);
                machine.add(&mut next, pc + 1, after, &mut fresh);
            }
        }
        // A caller that wants no positions only asks whether there is a match.
        if c.is_none() || (found && width == 0) {
            break;
        }
        core::mem::swap(&mut current, &mut next);
        at = after;
    }
    found
}
