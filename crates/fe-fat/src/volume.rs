//! The mounted volume: nodes, directories, allocation and the order of writes.
//!
//! # Order of writes
//!
//! File data goes to the device at once. The table and the size and place
//! recorded in directory entries are held back until a commit, which writes
//!
//! 1. the table with new links shown as chain ends, then flushes,
//! 2. the new links and the changed directory entries, then flushes,
//! 3. the table with the clusters marked free that lost their last reference
//!    in step 2 or earlier, then FSInfo.
//!
//! So no entry on the disk ever leads to a cluster that the disk shows as
//! free, and a cluster is never reused while an old reference may survive.

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec;
use alloc::vec::Vec;

use fe_abi::{Errno, Result};
use fe_hal::fs::Ino;

use crate::bpb::{FatType, Geometry};
use crate::bytes::{put32, u32le};
use crate::cache::Cache;
use crate::chain::Chain;
use crate::dir::{DirIndex, Item};
use crate::disk::Disk;
use crate::entry::*;
use crate::table::{Link, Table};

pub(crate) const ROOT: Ino = 1;

/// Parsed directories kept in memory, and the names they may hold together.
const INDEXES: usize = 32;
const INDEXED_NAMES: usize = 100_000;
/// Deepest directory tree followed upwards.
pub(crate) const DEPTH: usize = 4096;
/// Changed table blocks or clusters waiting to be freed that start a commit.
const COMMIT_BLOCKS: usize = 64;
const COMMIT_DEFERRED: u32 = 1 << 16;

const LEAD_SIGNATURE: u32 = 0x4161_5252;
const STRUCT_SIGNATURE: u32 = 0x6141_7272;

/// Where the short entry of a node is.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Loc {
    pub dir: Ino,
    pub slot: u32,
}

/// What is known about a file or directory. It plays the part of an inode.
pub(crate) struct Node {
    /// `None` for the root and for files without a name.
    pub loc: Option<Loc>,
    /// The name is gone, the node lives on until the last `forget`.
    pub removed: bool,
    /// Newer than the directory entry while the node is in `dirty`.
    pub meta: Meta,
    pub holds: u32,
    /// Data was written since the last commit.
    pub written: bool,
    pub chain: Option<Chain>,
}

impl Node {
    pub fn new(loc: Option<Loc>, meta: Meta) -> Node {
        Node {
            loc,
            removed: false,
            meta,
            holds: 0,
            written: false,
            chain: None,
        }
    }

    pub fn is_dir(&self) -> bool {
        self.meta.attr & ATTR_DIR != 0
    }
}

pub(crate) struct Volume {
    pub disk: Disk,
    pub geo: Geometry,
    pub fat: Table,
    pub cache: Cache,
    pub nodes: BTreeMap<Ino, Node>,
    /// Node of the entry at a directory and slot, for the names seen so far.
    pub by_pos: BTreeMap<(Ino, u32), Ino>,
    next_ino: Ino,
    /// Nodes whose directory entry is out of date.
    pub dirty: BTreeSet<Ino>,
    /// Runs of clusters to free once their references are gone from the disk.
    deferred: Vec<(u32, u32)>,
    pub deferred_count: u32,
    indexes: BTreeMap<Ino, DirIndex>,
    index_order: VecDeque<Ino>,
    pub read_only: bool,
}

impl Volume {
    pub fn new(disk: Disk, geo: Geometry, read_only: bool) -> Volume {
        let root = Meta {
            attr: ATTR_DIR,
            cluster: geo.root_cluster,
            ..Meta::default()
        };
        let mut nodes = BTreeMap::new();
        nodes.insert(ROOT, Node::new(None, root));
        Volume {
            fat: Table::new(&geo),
            cache: Cache::new(geo.sector_size),
            disk,
            geo,
            nodes,
            by_pos: BTreeMap::new(),
            next_ino: ROOT + 1,
            dirty: BTreeSet::new(),
            deferred: Vec::new(),
            deferred_count: 0,
            indexes: BTreeMap::new(),
            index_order: VecDeque::new(),
            read_only,
        }
    }

    pub fn wide(&self) -> bool {
        self.geo.fat_type == FatType::Fat32
    }

    pub fn writable(&self) -> Result<()> {
        if self.read_only || self.disk.broken {
            Err(Errno::EROFS)
        } else {
            Ok(())
        }
    }

    pub fn node(&self, ino: Ino) -> Result<&Node> {
        self.nodes.get(&ino).ok_or(Errno::ENOENT)
    }

    pub fn node_mut(&mut self, ino: Ino) -> Result<&mut Node> {
        self.nodes.get_mut(&ino).ok_or(Errno::ENOENT)
    }

    /// The root directory of FAT12 and FAT16 has a fixed place.
    pub fn fixed_root(&self, ino: Ino) -> bool {
        ino == ROOT && !self.wide()
    }

    fn root_cluster_of(&self, ino: Ino) -> bool {
        ino == ROOT && self.wide()
    }

    // Cluster chains.

    /// Whether a directory has the clusters of one it lies in, as only a
    /// damaged volume can. Following it would never end.
    fn inside_itself(&self, ino: Ino) -> bool {
        let Some(node) = self.nodes.get(&ino).filter(|n| n.is_dir()) else {
            return false;
        };
        let mut at = node.loc.map(|l| l.dir);
        for _ in 0..DEPTH {
            let Some(above) = at.and_then(|a| self.nodes.get(&a)) else {
                return false;
            };
            if above.meta.cluster == node.meta.cluster {
                return true;
            }
            at = above.loc.map(|l| l.dir);
        }
        true
    }

    /// Walks the chain of a node until it holds `want` clusters or ends.
    pub fn walk(&mut self, ino: Ino, want: u32) -> Result<&mut Chain> {
        let is_root = self.root_cluster_of(ino);
        let root = self.geo.root_cluster;
        if self.node(ino)?.chain.is_none() && self.inside_itself(ino) {
            return Err(Errno::EIO);
        }
        let Volume {
            nodes,
            geo,
            fat,
            disk,
            ..
        } = self;
        let node = nodes.get_mut(&ino).ok_or(Errno::ENOENT)?;
        let chain = match &mut node.chain {
            Some(c) => c,
            none => {
                let mut c = Chain::default();
                match node.meta.cluster {
                    0 => c.complete = true,
                    n if geo.valid_cluster(n) && (is_root || n != root) => c.push(n)?,
                    _ => return Err(Errno::EIO),
                }
                none.insert(c)
            }
        };
        while chain.count() < want && !chain.complete {
            let last = chain.last().ok_or(Errno::EIO)?;
            match fat.get(disk, last)? {
                // Running into the root directory would let a file overwrite it.
                Link::Next(n) if n != root => chain.push(n)?,
                Link::End => chain.complete = true,
                _ => return Err(Errno::EIO),
            }
        }
        Ok(chain)
    }

    /// Queues the chain starting at `first` for freeing. A damaged chain is
    /// freed up to the damage. Clusters in `keep` are left alone.
    pub fn defer_chain(&mut self, first: u32, keep: Option<&Chain>) {
        let mut seen = Chain::default();
        let mut c = first;
        loop {
            if !self.geo.valid_cluster(c)
                || c == self.geo.root_cluster
                || keep.is_some_and(|k| k.runs().any(|(s, l)| c >= s && c - s < l))
                || seen.push(c).is_err()
            {
                break;
            }
            match self.fat.get(&self.disk, c) {
                Ok(Link::Next(n)) => c = n,
                _ => break,
            }
        }
        let mut added = 0u32;
        for (start, len) in seen.runs() {
            for offset in 0..len {
                let cluster = start + offset;
                let already = self
                    .deferred
                    .iter()
                    .any(|&(ds, dl)| cluster >= ds && cluster - ds < dl);
                if !already {
                    added = added.saturating_add(1);
                    match self.deferred.last_mut() {
                        Some((ls, ll)) if *ls + *ll == cluster => *ll += 1,
                        _ => self.deferred.push((cluster, 1)),
                    }
                }
            }
        }
        self.deferred_count = self
            .deferred_count
            .saturating_add(added)
            .min(self.geo.clusters);
    }

    // Allocation.

    fn take(&mut self, runs: &mut Vec<(u32, u32)>, c: u32) -> Result<()> {
        self.fat.set_end(&self.disk, c)?;
        match runs.last_mut() {
            Some((start, len)) if *start + *len == c => *len += 1,
            _ => runs.push((c, 1)),
        }
        Ok(())
    }

    /// Marks up to `want` free clusters as used, preferably following `after`.
    /// Returns fewer only when the volume is full. They are not linked yet.
    pub fn allocate(&mut self, want: u32, after: Option<u32>) -> Result<Vec<(u32, u32)>> {
        let mut runs: Vec<(u32, u32)> = Vec::new();
        let mut got = 0;
        loop {
            let mut next = runs.last().map(|r| r.0 + r.1).or(after.map(|a| a + 1));
            while let Some(c) = next.filter(|&c| got < want && self.geo.valid_cluster(c)) {
                if self.fat.raw(&self.disk, c)? != 0 {
                    break;
                }
                self.take(&mut runs, c)?;
                got += 1;
                next = Some(c + 1);
            }
            if got >= want {
                break;
            }
            match self.fat.find_free(&self.disk, want - got)? {
                Some((start, len)) => {
                    for c in start..start + len.min(want - got) {
                        self.take(&mut runs, c)?;
                        got += 1;
                        self.fat.next = c + 1;
                    }
                }
                None if !self.deferred.is_empty() => self.commit()?,
                None => break,
            }
        }
        if let Some(&(start, len)) = runs.last() {
            self.fat.next = start + len;
            self.fat.info_stale = true;
        }
        Ok(runs)
    }

    /// Gives back clusters that nothing has referred to.
    pub fn release(&mut self, runs: &[(u32, u32)]) -> Result<()> {
        for &(start, len) in runs {
            for c in start..start + len {
                self.fat.set_free(&self.disk, c)?;
            }
        }
        Ok(())
    }

    /// Chains the clusters of `runs` together and after `after`.
    pub fn link(&mut self, after: Option<u32>, runs: &[(u32, u32)]) -> Result<()> {
        let mut prev = after;
        for &(start, len) in runs {
            for c in start..start + len {
                if let Some(p) = prev {
                    self.fat.set_next(&self.disk, p, c)?;
                }
                prev = Some(c);
            }
        }
        Ok(())
    }

    // Directories.

    /// Bytes on the device where entry `slot` of a directory is.
    pub fn slot_offset(&mut self, dir: Ino, slot: u32) -> Result<u64> {
        let byte = u64::from(slot) * SLOT as u64;
        if self.fixed_root(dir) {
            if slot >= self.geo.root_entries {
                return Err(Errno::EIO);
            }
            return Ok(self.geo.sector_offset(self.geo.root_start) + byte);
        }
        let cs = u64::from(self.geo.cluster_size);
        let index = (byte / cs) as u32;
        let (cluster, _) = self.walk(dir, index + 1)?.at(index).ok_or(Errno::EIO)?;
        Ok(self.geo.cluster_offset(cluster) + byte % cs)
    }

    fn read_directory(&mut self, dir: Ino) -> Result<Vec<u8>> {
        let ss = u64::from(self.geo.sector_size);
        let mut bytes = Vec::new();
        if self.fixed_root(dir) {
            let len = self.geo.root_entries as usize * SLOT;
            let sectors = len.div_ceil(ss as usize) as u32;
            self.cache
                .read(&self.disk, self.geo.root_start, sectors, &mut bytes)?;
            bytes.truncate(len);
            return Ok(bytes);
        }
        // A directory other than a FAT12 or FAT16 root has at least one cluster.
        if self.node(dir)?.meta.cluster == 0 {
            return Err(Errno::EIO);
        }
        let cs = self.geo.cluster_size;
        let most = (MAX_SLOTS * SLOT as u32).div_ceil(cs);
        let chain = self.walk(dir, most + 1)?;
        if chain.count() > most {
            return Err(Errno::EIO);
        }
        let runs: Vec<(u32, u32)> = chain.runs().collect();
        for (start, len) in runs {
            let sector = self.geo.cluster_offset(start) / ss;
            let sectors = len * (cs / ss as u32);
            self.cache.read(&self.disk, sector, sectors, &mut bytes)?;
        }
        bytes.truncate(MAX_SLOTS as usize * SLOT);
        Ok(bytes)
    }

    /// The parsed form of a directory.
    pub fn index(&mut self, dir: Ino) -> Result<&mut DirIndex> {
        if !self.indexes.contains_key(&dir) {
            let parsed = DirIndex::parse(&self.read_directory(dir)?);
            while self.indexes.len() >= INDEXES
                || self.indexes.values().map(|i| i.items.len()).sum::<usize>() >= INDEXED_NAMES
            {
                match self.index_order.pop_front() {
                    Some(old) => {
                        self.indexes.remove(&old);
                    }
                    None => break,
                }
            }
            self.indexes.insert(dir, parsed);
            self.index_order.push_back(dir);
        }
        self.indexes.get_mut(&dir).ok_or(Errno::EIO)
    }

    /// Takes a name out of the parsed form of a directory, after it was removed on disk.
    pub fn unindex(&mut self, dir: Ino, slot: u32) {
        match self.indexes.get_mut(&dir) {
            Some(i) if i.duplicates => self.drop_index(dir),
            Some(i) => i.remove(slot),
            None => {}
        }
    }

    /// Records that a directory with a parsed form has `slots` more entries.
    pub fn widen_index(&mut self, dir: Ino, slots: u32) {
        if let Some(i) = self.indexes.get_mut(&dir) {
            i.capacity = (i.capacity + slots).min(MAX_SLOTS);
        }
    }

    pub fn drop_index(&mut self, dir: Ino) {
        self.indexes.remove(&dir);
        self.index_order.retain(|&d| d != dir);
    }

    pub fn read_sector(&mut self, offset: u64) -> Result<(u64, Vec<u8>)> {
        let ss = u64::from(self.geo.sector_size);
        let mut data = Vec::new();
        self.cache.read(&self.disk, offset / ss, 1, &mut data)?;
        Ok((offset / ss, data))
    }

    pub fn read_slot(&mut self, dir: Ino, slot: u32) -> Result<Slot> {
        let at = self.slot_offset(dir, slot)?;
        let (_, data) = self.read_sector(at)?;
        let o = (at % u64::from(self.geo.sector_size)) as usize;
        let mut out = [0; SLOT];
        out.copy_from_slice(&data[o..o + SLOT]);
        Ok(out)
    }

    /// Writes directory entries. Neighbours in the list that share a sector
    /// are written together, the sectors in the order of the list.
    pub fn write_slots(&mut self, changes: &[(Ino, u32, Slot)]) -> Result<()> {
        let ss = u64::from(self.geo.sector_size);
        let mut pending: Option<(u64, Vec<u8>)> = None;
        for &(dir, slot, content) in changes {
            let at = self.slot_offset(dir, slot)?;
            if pending.as_ref().is_none_or(|p| p.0 != at / ss) {
                if let Some((sector, data)) = pending.take() {
                    self.cache.write(&mut self.disk, sector, &data)?;
                }
                pending = Some(self.read_sector(at)?);
            }
            if let Some((_, data)) = &mut pending {
                let o = (at % ss) as usize;
                data[o..o + SLOT].copy_from_slice(&content);
            }
        }
        if let Some((sector, data)) = pending {
            self.cache.write(&mut self.disk, sector, &data)?;
        }
        Ok(())
    }

    /// Whether all these entries are in one sector, which is written atomically.
    pub fn one_sector(&mut self, changes: &[(Ino, u32, Slot)]) -> Result<bool> {
        let ss = u64::from(self.geo.sector_size);
        let mut first = None;
        for &(dir, slot, _) in changes {
            let sector = self.slot_offset(dir, slot)? / ss;
            if *first.get_or_insert(sector) != sector {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The node of a name, created on first sight.
    pub fn node_for(&mut self, dir: Ino, item: &Item) -> Result<Ino> {
        if let Some(&ino) = self.by_pos.get(&(dir, item.slot)) {
            return Ok(ino);
        }
        let slot = self.read_slot(dir, item.slot)?;
        let meta = Meta::read(&slot, self.wide());
        Ok(self.add_node(
            Loc {
                dir,
                slot: item.slot,
            },
            meta,
        ))
    }

    pub fn add_node(&mut self, loc: Loc, meta: Meta) -> Ino {
        let ino = self.next_ino;
        self.next_ino += 1;
        self.evict_unused_leaves();
        self.nodes.insert(ino, Node::new(Some(loc), meta));
        self.by_pos.insert((loc.dir, loc.slot), ino);
        ino
    }

    /// Takes the name from a node, after the entry is gone from the disk.
    pub fn detach(&mut self, ino: Ino) {
        self.dirty.remove(&ino);
        let Some(node) = self.nodes.get_mut(&ino) else {
            return;
        };
        if let Some(loc) = node.loc.take() {
            self.by_pos.remove(&(loc.dir, loc.slot));
        }
        node.removed = true;
        if node.holds == 0 {
            self.destroy(ino);
        }
    }

    /// Bounds in-memory node growth by reclaiming unreferenced, clean leaf file
    /// nodes once the table exceeds `MAX_CACHED_NODES`.
    pub fn evict_unused_leaves(&mut self) {
        const MAX_CACHED_NODES: usize = 4096;
        if self.nodes.len() <= MAX_CACHED_NODES {
            return;
        }
        let excess = self.nodes.len() - MAX_CACHED_NODES;
        let victims: Vec<Ino> = self
            .nodes
            .iter()
            .filter(|&(&ino, n)| {
                ino != ROOT
                    && n.holds == 0
                    && !n.removed
                    && !n.is_dir()
                    && !self.dirty.contains(&ino)
            })
            .take(excess)
            .map(|(&ino, _)| ino)
            .collect();
        for ino in victims {
            if let Some(node) = self.nodes.remove(&ino)
                && let Some(loc) = node.loc
            {
                self.by_pos.remove(&(loc.dir, loc.slot));
            }
        }
    }

    /// Forgets a node without a name and queues its clusters for freeing.
    pub fn destroy(&mut self, ino: Ino) {
        self.dirty.remove(&ino);
        self.drop_index(ino);
        if let Some(node) = self.nodes.remove(&ino) {
            self.defer_chain(node.meta.cluster, None);
        }
    }

    // Commit.

    fn write_entries_of_dirty_nodes(&mut self) -> Result<()> {
        let ss = u64::from(self.geo.sector_size);
        let wide = self.wide();
        let mut places = Vec::new();
        for ino in core::mem::take(&mut self.dirty) {
            if let Some(loc) = self.nodes.get(&ino).and_then(|n| n.loc) {
                places.push((self.slot_offset(loc.dir, loc.slot)?, ino));
            }
        }
        places.sort_unstable();
        let mut rest = &places[..];
        while let Some(&(first, _)) = rest.first() {
            let (sector, mut data) = self.read_sector(first)?;
            let n = rest.partition_point(|p| p.0 / ss == sector);
            for &(at, ino) in &rest[..n] {
                let o = (at % ss) as usize;
                let mut slot = [0; SLOT];
                slot.copy_from_slice(&data[o..o + SLOT]);
                self.node(ino)?.meta.write(&mut slot, wide);
                data[o..o + SLOT].copy_from_slice(&slot);
            }
            self.cache.write(&mut self.disk, sector, &data)?;
            rest = &rest[n..];
        }
        Ok(())
    }

    /// The free count and search start recorded in FSInfo, if it is there.
    pub fn read_fsinfo(&self) -> Result<Option<(u32, u32)>> {
        if self.geo.fsinfo == 0 {
            return Ok(None);
        }
        let mut s = vec![0; 512];
        self.disk
            .read(self.geo.sector_offset(u64::from(self.geo.fsinfo)), &mut s)?;
        let found = u32le(&s, 0) == LEAD_SIGNATURE && u32le(&s, 484) == STRUCT_SIGNATURE;
        Ok(found.then(|| (u32le(&s, 488), u32le(&s, 492))))
    }

    fn write_fsinfo(&mut self) -> Result<()> {
        if !self.fat.info_stale || self.geo.fsinfo == 0 {
            return Ok(());
        }
        let at = self.geo.sector_offset(u64::from(self.geo.fsinfo));
        let mut s = vec![0; 512];
        self.disk.read(at, &mut s)?;
        if u32le(&s, 0) == LEAD_SIGNATURE && u32le(&s, 484) == STRUCT_SIGNATURE {
            put32(&mut s, 488, self.fat.free.unwrap_or(u32::MAX));
            put32(&mut s, 492, self.fat.next);
            self.disk.write(at, &s)?;
        }
        self.fat.info_stale = false;
        Ok(())
    }

    /// Brings the disk up to date and makes it durable.
    pub fn commit(&mut self) -> Result<()> {
        if self.read_only {
            return Ok(());
        }
        if self.disk.broken {
            return Err(Errno::EIO);
        }
        let result = self.commit_steps();
        // Memory has moved on, going on writing would not be safe.
        if result.is_err() {
            self.disk.broken = true;
        }
        result
    }

    fn commit_steps(&mut self) -> Result<()> {
        if self.fat.is_dirty() {
            self.fat.write_unlinked(&mut self.disk)?;
        }
        // Also makes file data durable before entries count it.
        self.disk.flush()?;
        self.fat.write_all(&mut self.disk)?;
        self.write_entries_of_dirty_nodes()?;
        self.disk.flush()?;
        if !self.deferred.is_empty() {
            let runs = core::mem::take(&mut self.deferred);
            self.deferred_count = 0;
            self.release(&runs)?;
            self.fat.write_all(&mut self.disk)?;
        }
        for node in self.nodes.values_mut() {
            node.written = false;
        }
        self.write_fsinfo()?;
        self.disk.flush()
    }

    /// Commits when a lot has piled up.
    pub fn maybe_commit(&mut self) -> Result<()> {
        if self.fat.dirty_blocks() > COMMIT_BLOCKS || self.deferred_count > COMMIT_DEFERRED {
            self.commit()?;
        }
        Ok(())
    }

    // The mark for a volume in use.

    /// The bits of the second table entry that mean clean and free of errors.
    fn clean_bits(&self) -> (u32, u32) {
        match self.geo.fat_type {
            FatType::Fat12 => (0, 0),
            FatType::Fat16 => (0x8000, 0x4000),
            FatType::Fat32 => (0x0800_0000, 0x0400_0000),
        }
    }

    pub fn is_clean(&mut self) -> Result<bool> {
        let mut boot = vec![0; 512];
        self.disk.read(0, &mut boot)?;
        let (clean, sound) = self.clean_bits();
        let second = self.fat.raw(&self.disk, 1)?;
        Ok(boot[self.geo.state_offset] & 1 == 0 && second & (clean | sound) == clean | sound)
    }

    pub fn set_in_use(&mut self, in_use: bool) -> Result<()> {
        let mut boot = vec![0; 512];
        self.disk.read(0, &mut boot)?;
        let at = self.geo.state_offset;
        // A backup that is a true copy stays one, or checkers complain.
        let mut backup = None;
        if self.geo.backup != 0 {
            let offset = self.geo.sector_offset(u64::from(self.geo.backup));
            let mut copy = vec![0; 512];
            self.disk.read(offset, &mut copy)?;
            if copy[..at] == boot[..at] && copy[at + 1..] == boot[at + 1..] {
                backup = Some((offset, copy));
            }
        }
        boot[at] = boot[at] & !1 | u8::from(in_use);
        self.disk.write(0, &boot)?;
        if let Some((offset, mut copy)) = backup {
            copy[at] = boot[at];
            self.disk.write(offset, &copy)?;
        }
        let (clean, _) = self.clean_bits();
        if clean != 0 {
            let second = self.fat.raw(&self.disk, 1)?;
            let second = if in_use {
                second & !clean
            } else {
                second | clean
            };
            self.fat.set_raw(&self.disk, 1, second)?;
            self.fat.write_all(&mut self.disk)?;
        }
        self.disk.flush()
    }
}
