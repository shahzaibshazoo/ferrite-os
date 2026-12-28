//! The part of a cluster chain that has been walked, as runs of neighbours.
//!
//! It makes access to any place in a long file cheap and notices loops.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use fe_abi::{Errno, Result};

#[derive(Clone, Copy, Debug)]
struct Run {
    /// Position in the file of the first cluster of the run.
    index: u32,
    start: u32,
    len: u32,
}

#[derive(Default)]
pub(crate) struct Chain {
    runs: Vec<Run>,
    /// First cluster of each run with its length, to find repeats.
    used: BTreeMap<u32, u32>,
    count: u32,
    /// The end of the chain has been reached.
    pub complete: bool,
}

impl Chain {
    /// Clusters walked so far.
    pub fn count(&self) -> u32 {
        self.count
    }

    pub fn last(&self) -> Option<u32> {
        self.runs.last().map(|r| r.start + r.len - 1)
    }

    fn contains(&self, c: u32) -> bool {
        self.used
            .range(..=c)
            .next_back()
            .is_some_and(|(&start, &len)| c - start < len)
    }

    /// Adds the next cluster. EIO when the chain has been there before.
    pub fn push(&mut self, c: u32) -> Result<()> {
        if self.contains(c) {
            return Err(Errno::EIO);
        }
        match self.runs.last_mut() {
            Some(r) if r.start + r.len == c => {
                r.len += 1;
                self.used.insert(r.start, r.len);
            }
            _ => {
                self.runs.push(Run {
                    index: self.count,
                    start: c,
                    len: 1,
                });
                self.used.insert(c, 1);
            }
        }
        self.count += 1;
        Ok(())
    }

    /// The cluster at position `index` and how many follow it in a row,
    /// itself included.
    pub fn at(&self, index: u32) -> Option<(u32, u32)> {
        let i = self.runs.partition_point(|r| r.index <= index);
        let r = self.runs.get(i.checked_sub(1)?)?;
        let into = index - r.index;
        (into < r.len).then(|| (r.start + into, r.len - into))
    }

    /// All runs as start and length.
    pub fn runs(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.runs.iter().map(|r| (r.start, r.len))
    }

    /// Keeps the first `keep` clusters and returns the runs cut off.
    pub fn split_off(&mut self, keep: u32) -> Vec<(u32, u32)> {
        let mut cut = Vec::new();
        while let Some(r) = self.runs.last_mut() {
            if r.index + r.len <= keep {
                break;
            }
            let stay = keep.saturating_sub(r.index);
            cut.push((r.start + stay, r.len - stay));
            if stay == 0 {
                self.used.remove(&r.start);
                self.runs.pop();
            } else {
                r.len = stay;
                self.used.insert(r.start, stay);
            }
        }
        self.count = self.count.min(keep);
        cut.reverse();
        cut
    }
}
