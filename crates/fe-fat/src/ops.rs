//! The operations on files and names.

use alloc::vec;
use alloc::vec::Vec;

use fe_abi::fs::NAME_MAX;
use fe_abi::{Errno, Result};
use fe_hal::fs::Ino;

use crate::dir::Item;
use crate::entry::*;
use crate::name::{self, ShortName};
use crate::time::Stamp;
use crate::volume::{DEPTH, Loc, ROOT, Volume};

/// Longest file FAT can record.
pub(crate) const MAX_FILE: u64 = u32::MAX as u64;

fn check_component(name: &str) -> Result<()> {
    if name.len() > NAME_MAX {
        Err(Errno::ENAMETOOLONG)
    } else if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        Err(Errno::EINVAL)
    } else {
        Ok(())
    }
}

/// The entries of an item, deleted. The short entry comes first.
fn deletion(vol: &mut Volume, dir: Ino, first: u32, slot: u32) -> Result<Vec<(Ino, u32, Slot)>> {
    core::iter::once(slot)
        .chain(first..slot)
        .map(|i| {
            let mut s = vol.read_slot(dir, i)?;
            s[0] = DELETED;
            Ok((dir, i, s))
        })
        .collect()
}

impl Volume {
    /// A directory that names can be looked up in.
    pub fn live_dir(&self, ino: Ino) -> Result<()> {
        let node = self.node(ino)?;
        if !node.is_dir() {
            Err(Errno::ENOTDIR)
        } else if node.removed {
            Err(Errno::ENOENT)
        } else {
            Ok(())
        }
    }

    fn file(&self, ino: Ino) -> Result<u32> {
        let node = self.node(ino)?;
        if node.is_dir() {
            Err(Errno::EISDIR)
        } else {
            Ok(node.meta.size)
        }
    }

    pub fn find(&mut self, dir: Ino, name: &str) -> Result<Option<Item>> {
        self.live_dir(dir)?;
        check_component(name)?;
        Ok(self.index(dir)?.find(name).cloned())
    }

    fn require(&mut self, dir: Ino, name: &str) -> Result<(Item, Ino)> {
        let item = self.find(dir, name)?.ok_or(Errno::ENOENT)?;
        let ino = self.node_for(dir, &item)?;
        Ok((item, ino))
    }

    /// A directory entry may point anywhere. Changing one that claims to be
    /// the root directory would destroy it.
    fn sound_dir(&self, ino: Ino) -> Result<()> {
        let node = self.node(ino)?;
        let claims_root = node.meta.cluster != 0 && node.meta.cluster == self.geo.root_cluster;
        if node.is_dir() && claims_root {
            Err(Errno::EIO)
        } else {
            Ok(())
        }
    }

    // Data.

    pub fn read(&mut self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let size = u64::from(self.file(ino)?);
        if offset >= size {
            return Ok(0);
        }
        let len = (buf.len() as u64).min(size - offset) as usize;
        let cs = u64::from(self.geo.cluster_size);
        let mut done = 0;
        while done < len {
            let (at, n) = self.place(ino, offset + done as u64, len - done, cs)?;
            self.disk.read(at, &mut buf[done..done + n])?;
            done += n;
        }
        Ok(len)
    }

    /// Where byte `pos` of a file is on the device and how many of the next
    /// `len` bytes follow it there.
    fn place(&mut self, ino: Ino, pos: u64, len: usize, cs: u64) -> Result<(u64, usize)> {
        let index = (pos / cs) as u32;
        let want = (pos + len as u64).div_ceil(cs) as u32;
        let (cluster, run) = self.walk(ino, want)?.at(index).ok_or(Errno::EIO)?;
        let within = pos % cs;
        let n = (len as u64).min(u64::from(run) * cs - within) as usize;
        Ok((self.geo.cluster_offset(cluster) + within, n))
    }

    /// Writes `data`, or zeros, into clusters the file already has.
    fn put(&mut self, ino: Ino, offset: u64, len: u64, data: Option<&[u8]>) -> Result<()> {
        let cs = u64::from(self.geo.cluster_size);
        let ss = u64::from(self.geo.sector_size);
        let mut done = 0;
        while done < len {
            let step = (len - done).min(1 << 24) as usize;
            let (at, n) = self.place(ino, offset + done, step, cs)?;
            // These sectors may have belonged to a directory before.
            self.cache
                .forget(at / ss, (at % ss + n as u64).div_ceil(ss));
            match data {
                Some(d) => self.disk.write(at, &d[done as usize..done as usize + n])?,
                None => self.disk.zero(at, n as u64)?,
            }
            done += n as u64;
        }
        Ok(())
    }

    /// Gives a file the clusters for `end` bytes. Returns how far it can go,
    /// which is less than `end` when the volume is full, and fails when that
    /// does not reach `least`.
    fn reserve(&mut self, ino: Ino, end: u64, least: u64) -> Result<u64> {
        let cs = u64::from(self.geo.cluster_size);
        let size = u64::from(self.node(ino)?.meta.size);
        let chain = self.walk(ino, u32::MAX)?;
        let have = chain.count();
        let last = chain.last();
        if u64::from(have) * cs < size {
            return Err(Errno::EIO);
        }
        let need = end.div_ceil(cs) as u32;
        if need <= have {
            return Ok(end);
        }
        // Do not fill the volume for a request that cannot succeed.
        let least_need = least.div_ceil(cs) as u32;
        let missing = least_need.saturating_sub(have);
        if missing > 0
            && self
                .fat
                .lacks(&self.disk, missing.saturating_sub(self.deferred_count))?
        {
            return Err(Errno::ENOSPC);
        }
        let runs = self.allocate(need - have, last)?;
        let total = u64::from(have + runs.iter().map(|r| r.1).sum::<u32>()) * cs;
        if total < least {
            self.release(&runs)?;
            return Err(Errno::ENOSPC);
        }
        self.link(last, &runs)?;
        let chain = self.walk(ino, have)?;
        for &(start, len) in &runs {
            for c in start..start + len {
                chain.push(c)?;
            }
        }
        if have == 0
            && let Some(&(start, _)) = runs.first()
        {
            self.node_mut(ino)?.meta.cluster = start;
        }
        Ok(end.min(total))
    }

    /// Records a change of contents.
    fn changed(&mut self, ino: Ino, size: u64, now: i64, offset_minutes: i32) -> Result<()> {
        let stamp = Stamp::from_nanos(now, offset_minutes);
        let node = self.node_mut(ino)?;
        node.meta.size = size as u32;
        node.meta.written = Stamp { tenth: 0, ..stamp };
        node.meta.accessed = stamp.date;
        node.meta.attr |= ATTR_ARCHIVE;
        node.written = true;
        if node.loc.is_some() {
            self.dirty.insert(ino);
        }
        Ok(())
    }

    pub fn write(&mut self, ino: Ino, offset: u64, buf: &[u8], now: i64, tz: i32) -> Result<usize> {
        let size = u64::from(self.file(ino)?);
        if buf.is_empty() {
            return Ok(0);
        }
        if offset >= MAX_FILE {
            return Err(Errno::EFBIG);
        }
        let end = offset + (buf.len() as u64).min(MAX_FILE - offset);
        let end = self.reserve(ino, end, offset + 1)?;
        if offset > size {
            self.put(ino, size, offset - size, None)?;
        }
        self.put(ino, offset, end - offset, Some(buf))?;
        self.changed(ino, size.max(end), now, tz)?;
        self.maybe_commit()?;
        Ok((end - offset) as usize)
    }

    pub fn truncate(&mut self, ino: Ino, size: u64, now: i64, tz: i32) -> Result<()> {
        let old = u64::from(self.file(ino)?);
        if size > MAX_FILE {
            return Err(Errno::EFBIG);
        }
        if size > old {
            self.reserve(ino, size, size)?;
            self.put(ino, old, size - old, None)?;
        } else if size < old {
            let keep = size.div_ceil(u64::from(self.geo.cluster_size)) as u32;
            if keep == 0 {
                let first = self.node(ino)?.meta.cluster;
                self.defer_chain(first, None);
                let node = self.node_mut(ino)?;
                node.meta.cluster = 0;
                node.chain = None;
            } else {
                let tail = self.walk(ino, keep)?.at(keep - 1).ok_or(Errno::EIO)?.0;
                let next = self.fat.raw(&self.disk, tail)?;
                let mut chain = self.node_mut(ino)?.chain.take().ok_or(Errno::EIO)?;
                chain.split_off(keep);
                chain.complete = true;
                self.defer_chain(next, Some(&chain));
                self.node_mut(ino)?.chain = Some(chain);
                self.fat.set_end(&self.disk, tail)?;
            }
        }
        self.changed(ino, size, now, tz)?;
        self.maybe_commit()
    }

    // Names.

    /// New modification time of a directory whose entries changed.
    fn touch(&mut self, dir: Ino, now: i64, tz: i32) {
        let stamp = Stamp::from_nanos(now, tz);
        if let Some(node) = self.nodes.get_mut(&dir) {
            node.meta.written = Stamp { tenth: 0, ..stamp };
            node.meta.accessed = stamp.date;
            if node.loc.is_some() {
                self.dirty.insert(dir);
            }
        }
    }

    /// Adds a cluster to a directory.
    fn grow(&mut self, dir: Ino) -> Result<()> {
        let cs = self.geo.cluster_size;
        let ss = self.geo.sector_size;
        let last = self.walk(dir, u32::MAX)?.last();
        let runs = self.allocate(1, last)?;
        let &[(new, _)] = &runs[..] else {
            return Err(Errno::ENOSPC);
        };
        let zeros = vec![0; cs as usize];
        let sector = self.geo.cluster_offset(new) / u64::from(ss);
        self.cache.write(&mut self.disk, sector, &zeros)?;
        self.link(last, &runs)?;
        self.walk(dir, 0)?.push(new)?;
        // Reading it again would make large directories slow.
        self.widen_index(dir, cs / SLOT as u32);
        // The new cluster has to be part of the directory before it gets names.
        self.commit()
    }

    /// The first of `want` free entries in a row, growing the directory if needed.
    fn find_room(&mut self, dir: Ino, want: u32) -> Result<u32> {
        loop {
            let index = self.index(dir)?;
            if let Some(slot) = index.free_run(want) {
                return Ok(slot);
            }
            let per_cluster = self.geo.cluster_size / SLOT as u32;
            if self.fixed_root(dir) || self.index(dir)?.capacity + per_cluster > MAX_SLOTS {
                return Err(Errno::ENOSPC);
            }
            self.grow(dir)?;
        }
    }

    /// The changes that store `entries` from `start` on, with a new end mark
    /// when the old one is overwritten.
    fn placement(
        &mut self,
        dir: Ino,
        start: u32,
        entries: &[Slot],
    ) -> Result<Vec<(Ino, u32, Slot)>> {
        let index = self.index(dir)?;
        let stop = start + entries.len() as u32;
        let mut changes: Vec<(Ino, u32, Slot)> = entries
            .iter()
            .enumerate()
            .map(|(i, s)| (dir, start + i as u32, *s))
            .collect();
        if stop > index.end {
            if stop < index.capacity {
                changes.push((dir, stop, [0; SLOT]));
            }
            index.end = stop;
        }
        Ok(changes)
    }

    fn short_for(&mut self, dir: Ino, name: &str, ignore: Option<u32>) -> Result<ShortName> {
        let index = self.index(dir)?;
        name::generate(name, |c| index.short_taken(c, ignore))
    }

    pub fn make(
        &mut self,
        dir: Ino,
        name: &str,
        mode: u32,
        is_dir: bool,
        now: i64,
        tz: i32,
    ) -> Result<Ino> {
        self.live_dir(dir)?;
        check_component(name)?;
        let units = name::validate(name)?;
        if self.index(dir)?.find(name).is_some() {
            return Err(Errno::EEXIST);
        }
        let short = self.short_for(dir, name, None)?;
        let mut entries = if short.needs_long {
            long_slots(&units, &short.raw)
        } else {
            Vec::new()
        };
        // Room first, so that a full volume leaves nothing behind.
        let start = self.find_room(dir, entries.len() as u32 + 1)?;
        let mut stamp = Stamp::from_nanos(now, tz);
        let created = stamp;
        stamp.tenth = 0;
        let mut meta = Meta {
            attr: if is_dir {
                ATTR_DIR
            } else if mode & 0o200 == 0 {
                ATTR_ARCHIVE | ATTR_READ_ONLY
            } else {
                ATTR_ARCHIVE
            },
            cluster: 0,
            size: 0,
            created,
            accessed: stamp.date,
            written: stamp,
        };
        if is_dir {
            meta.cluster = self.new_directory(dir, &meta)?;
        }
        entries.push(short_slot(&short.raw, short.case, &meta, self.wide()));
        let changes = self.placement(dir, start, &entries)?;
        self.write_slots(&changes)?;
        let slot = start + entries.len() as u32 - 1;
        self.index(dir)?.insert(Item {
            first: start,
            slot,
            short: short.raw,
            case: short.case,
            name: if short.needs_long {
                name.into()
            } else {
                name::short_display(&short.raw, short.case)
            },
            is_dir,
        });
        let ino = self.add_node(Loc { dir, slot }, meta);
        self.touch(dir, now, tz);
        self.maybe_commit()?;
        Ok(ino)
    }

    /// The cluster of a new directory with "." and "..", durable.
    fn new_directory(&mut self, parent: Ino, meta: &Meta) -> Result<u32> {
        let runs = self.allocate(1, None)?;
        let &[(cluster, _)] = &runs[..] else {
            return Err(Errno::ENOSPC);
        };
        // The root directory is written as cluster 0 in "..".
        let above = if parent == ROOT {
            0
        } else {
            self.node(parent)?.meta.cluster
        };
        let mut data = vec![0; self.geo.cluster_size as usize];
        for (i, (name, target)) in [(b".          ", cluster), (b"..         ", above)]
            .into_iter()
            .enumerate()
        {
            let dot = Meta {
                attr: ATTR_DIR,
                cluster: target,
                ..*meta
            };
            let slot = short_slot(name, 0, &dot, self.wide());
            data[i * SLOT..(i + 1) * SLOT].copy_from_slice(&slot);
        }
        let sector = self.geo.cluster_offset(cluster) / u64::from(self.geo.sector_size);
        self.cache.write(&mut self.disk, sector, &data)?;
        self.commit()?;
        Ok(cluster)
    }

    /// Removes a file, or an empty directory when `dir_wanted` is set.
    pub fn remove(
        &mut self,
        dir: Ino,
        name: &str,
        dir_wanted: bool,
        now: i64,
        tz: i32,
    ) -> Result<()> {
        let (item, ino) = self.require(dir, name)?;
        match (dir_wanted, self.node(ino)?.is_dir()) {
            (false, true) => return Err(Errno::EISDIR),
            (true, false) => return Err(Errno::ENOTDIR),
            (true, true) => {
                self.sound_dir(ino)?;
                self.require_empty(ino)?;
            }
            (false, false) => {}
        }
        let changes = deletion(self, dir, item.first, item.slot)?;
        self.write_slots(&changes)?;
        self.unindex(dir, item.slot);
        self.detach(ino);
        self.touch(dir, now, tz);
        self.maybe_commit()
    }

    fn require_empty(&mut self, ino: Ino) -> Result<()> {
        // A directory without clusters has nothing in it.
        if self.node(ino)?.meta.cluster != 0 && !self.index(ino)?.items.is_empty() {
            return Err(Errno::ENOTEMPTY);
        }
        Ok(())
    }

    /// Fails when `dir` is `ancestor` or lies below it.
    fn require_outside(&self, mut dir: Ino, ancestor: Ino) -> Result<()> {
        for _ in 0..DEPTH {
            if dir == ancestor {
                return Err(Errno::EINVAL);
            }
            match self.node(dir)?.loc {
                Some(loc) => dir = loc.dir,
                None => return Ok(()),
            }
        }
        Err(Errno::EINVAL)
    }

    pub fn rename(
        &mut self,
        dir: Ino,
        name: &str,
        new_dir: Ino,
        new_name: &str,
        now: i64,
        tz: i32,
    ) -> Result<()> {
        let (src, ino) = self.require(dir, name)?;
        self.live_dir(new_dir)?;
        check_component(new_name)?;
        let units = name::validate(new_name)?;
        if dir == new_dir && new_name == src.name {
            return Ok(());
        }
        let is_dir = self.node(ino)?.is_dir();
        if is_dir {
            self.sound_dir(ino)?;
            self.require_outside(new_dir, ino)?;
        }
        let target = self.find(new_dir, new_name)?;
        // Its own entry means that only the spelling changes.
        let target = target.filter(|t| !(dir == new_dir && t.slot == src.slot));
        let replaced = match &target {
            Some(t) => {
                let old = self.node_for(new_dir, t)?;
                match (is_dir, self.node(old)?.is_dir()) {
                    (true, false) => return Err(Errno::ENOTDIR),
                    (false, true) => return Err(Errno::EISDIR),
                    (true, true) => {
                        self.sound_dir(old)?;
                        self.require_empty(old)?;
                    }
                    (false, false) => {}
                }
                Some(old)
            }
            None => None,
        };
        // Both entries are about to be written from what memory says.
        self.commit()?;
        match target.zip(replaced) {
            Some((t, old)) => self.replace((dir, &src, ino), (new_dir, &t, old))?,
            None => self.move_entry((dir, &src, ino), new_dir, new_name, &units)?,
        }
        if is_dir && dir != new_dir {
            self.set_parent(ino, new_dir)?;
        }
        self.touch(dir, now, tz);
        self.touch(new_dir, now, tz);
        self.commit()
    }

    /// Writes the removal of one name and the appearance of another. In one
    /// sector this is atomic. Otherwise the old name goes first: a power cut
    /// in between loses the file to a check, but never leaves two files
    /// sharing clusters.
    fn exchange(&mut self, gone: Vec<(Ino, u32, Slot)>, new: Vec<(Ino, u32, Slot)>) -> Result<()> {
        let mut all = gone.clone();
        all.extend_from_slice(&new);
        if self.one_sector(&all)? {
            return self.write_slots(&all);
        }
        self.write_slots(&gone)?;
        self.disk.flush()?;
        self.write_slots(&new)?;
        self.disk.flush()
    }

    /// Points the entry of `target` at the file of `src`. The target keeps its
    /// spelling, as on other systems with FAT.
    fn replace(
        &mut self,
        (dir, src, ino): (Ino, &Item, Ino),
        (new_dir, target, old): (Ino, &Item, Ino),
    ) -> Result<()> {
        let meta = self.node(ino)?.meta;
        let mut slot = self.read_slot(new_dir, target.slot)?;
        meta.write(&mut slot, self.wide());
        let gone = deletion(self, dir, src.first, src.slot)?;
        self.exchange(gone, vec![(new_dir, target.slot, slot)])?;
        self.unindex(dir, src.slot);
        // On a damaged volume both may claim the same clusters. Keep them then.
        let old_node = self.node_mut(old)?;
        if old_node.meta.cluster == meta.cluster {
            old_node.meta.cluster = 0;
        }
        self.detach(old);
        self.relocate(ino, new_dir, target.slot)
    }

    /// Moves an entry to a name that is free.
    fn move_entry(
        &mut self,
        (dir, src, ino): (Ino, &Item, Ino),
        new_dir: Ino,
        new_name: &str,
        units: &[u16],
    ) -> Result<()> {
        let same = dir == new_dir;
        let short = self.short_for(new_dir, new_name, same.then_some(src.slot))?;
        let mut entries = if short.needs_long {
            long_slots(units, &short.raw)
        } else {
            Vec::new()
        };
        let meta = self.node(ino)?.meta;
        entries.push(short_slot(&short.raw, short.case, &meta, self.wide()));
        let need = entries.len() as u32;
        // Reusing the old place keeps the position of the file in a listing.
        let in_place = same && need <= src.slot - src.first + 1;
        let start = if in_place {
            src.slot + 1 - need
        } else {
            self.find_room(new_dir, need)?
        };
        let new = self.placement(new_dir, start, &entries)?;
        if in_place {
            let mut changes = new;
            for i in src.first..start {
                let mut s = self.read_slot(dir, i)?;
                s[0] = DELETED;
                changes.push((dir, i, s));
            }
            changes.sort_unstable_by_key(|c| c.1);
            self.write_slots(&changes)?;
        } else {
            let gone = deletion(self, dir, src.first, src.slot)?;
            self.exchange(gone, new)?;
        }
        let slot = start + need - 1;
        self.unindex(dir, src.slot);
        self.index(new_dir)?.insert(Item {
            first: start,
            slot,
            short: short.raw,
            case: short.case,
            name: if short.needs_long {
                new_name.into()
            } else {
                name::short_display(&short.raw, short.case)
            },
            is_dir: src.is_dir,
        });
        self.relocate(ino, new_dir, slot)
    }

    fn relocate(&mut self, ino: Ino, dir: Ino, slot: u32) -> Result<()> {
        let node = self.nodes.get_mut(&ino).ok_or(Errno::ENOENT)?;
        if let Some(old) = node.loc.replace(Loc { dir, slot }) {
            self.by_pos.remove(&(old.dir, old.slot));
        }
        self.by_pos.insert((dir, slot), ino);
        Ok(())
    }

    /// Updates ".." of a directory that has a new parent.
    fn set_parent(&mut self, ino: Ino, parent: Ino) -> Result<()> {
        if self.node(ino)?.meta.cluster == 0 {
            return Ok(());
        }
        let above = if parent == ROOT {
            0
        } else {
            self.node(parent)?.meta.cluster
        };
        let mut slot = self.read_slot(ino, 1)?;
        if short_name(&slot) != *b"..         " {
            return Ok(());
        }
        let mut meta = Meta::read(&slot, self.wide());
        meta.cluster = above;
        meta.write(&mut slot, self.wide());
        self.write_slots(&[(ino, 1, slot)])
    }
}
