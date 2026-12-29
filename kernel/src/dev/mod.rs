//! Devices and their nodes in /dev.

pub mod block;
pub mod board;
pub mod input;
mod memory;
pub mod pins;
pub mod power;
pub mod screen;
pub mod sd;
pub mod serial;
pub mod tty;
pub mod usb;

use crate::file::tree::Node;
use crate::file::{File, OpenFile};
use crate::sync::{Once, RawSleep, SpinLock};
use crate::time::realtime;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use fe_abi::{Errno, Result};
use fe_vfs::{Entry, NodeFs, Perm};

/// Makes the object for a new descriptor. The argument holds READ, WRITE, APPEND and NONBLOCK from
/// `OPEN`, permissions are checked already. `user::current()` tells who opens.
type Opener = Box<dyn Fn(u32) -> Result<Arc<dyn File>> + Send + Sync>;

struct Device {
    open: Arc<Opener>,
}

struct DeviceSlot {
    generation: u32,
    device: Option<Device>,
}

struct DeviceTable {
    slots: Vec<DeviceSlot>,
    free: Vec<u32>,
    by_path: BTreeMap<String, u32>,
}

impl DeviceTable {
    const fn new() -> DeviceTable {
        DeviceTable {
            slots: Vec::new(),
            free: Vec::new(),
            by_path: BTreeMap::new(),
        }
    }

    fn encode(idx: u32, generation: u32) -> u64 {
        (u64::from(generation) << 32) | u64::from(idx)
    }

    fn insert(&mut self, path: String, device: Device) -> Result<(u32, u64)> {
        if self.by_path.contains_key(&path) {
            return Err(Errno::EEXIST);
        }
        let (idx, generation) = if let Some(idx) = self.free.pop() {
            let slot = &mut self.slots[idx as usize];
            slot.generation = slot.generation.wrapping_add(1).max(1);
            slot.device = Some(device);
            (idx, slot.generation)
        } else {
            let idx = u32::try_from(self.slots.len()).map_err(|_| Errno::ENOSPC)?;
            self.slots.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
            self.slots.push(DeviceSlot {
                generation: 1,
                device: Some(device),
            });
            (idx, 1)
        };
        self.by_path.insert(path, idx);
        Ok((idx, Self::encode(idx, generation)))
    }

    fn remove_index(&mut self, path: &str, idx: u32) -> Option<Device> {
        let removed = self.by_path.remove(path);
        debug_assert_eq!(removed, Some(idx));
        let slot = self.slots.get_mut(idx as usize)?;
        let gone = slot.device.take();
        if gone.is_some() {
            slot.generation = slot.generation.wrapping_add(1).max(1);
            if self.free.try_reserve(1).is_ok() {
                self.free.push(idx);
            }
        }
        gone
    }

    fn remove_path(&mut self, path: &str) -> Option<Device> {
        let idx = self.by_path.remove(path)?;
        let slot = self.slots.get_mut(idx as usize)?;
        let gone = slot.device.take();
        if gone.is_some() {
            slot.generation = slot.generation.wrapping_add(1).max(1);
            if self.free.try_reserve(1).is_ok() {
                self.free.push(idx);
            }
        }
        gone
    }
}

/// Device slots indexed by the low 32 bits of the node number and validated by its high 32-bit generation.
static DEVICES: SpinLock<DeviceTable> = SpinLock::new(DeviceTable::new());
static TREE: Once<Arc<NodeFs<RawSleep>>> = Once::new();

/// The file system behind /dev.
pub fn tree() -> &'static Arc<NodeFs<RawSleep>> {
    match TREE.get() {
        Some(t) => t,
        None => {
            TREE.set(Arc::new(NodeFs::new("devfs", realtime())));
            tree()
        }
    }
}

fn register(path: &str, perm: Perm, open: Opener, entry: impl FnOnce(u64) -> Entry) -> Result<()> {
    let key = String::from(path);
    let device = Device {
        open: Arc::new(open),
    };
    let (idx, number) = DEVICES.lock().insert(key, device)?;
    if let Err(e) = tree().add(path, perm, entry(number)) {
        let gone = DEVICES.lock().remove_index(path, idx);
        drop(gone);
        return Err(e);
    }
    Ok(())
}

/// Adds a character device such as "null" or "pts/3".
pub fn add(
    path: &str,
    perm: Perm,
    open: impl Fn(u32) -> Result<Arc<dyn File>> + Send + Sync + 'static,
) -> Result<()> {
    register(path, perm, Box::new(open), Entry::CharDevice)
}

/// Adds a block device such as "usb0p1", for `block`.
fn add_block(
    path: &str,
    perm: Perm,
    open: impl Fn(u32) -> Result<Arc<dyn File>> + Send + Sync + 'static,
) -> Result<()> {
    register(path, perm, Box::new(open), Entry::BlockDevice)
}

/// Removes a node. Descriptors that are open stay as they are.
pub fn remove(path: &str) {
    let gone = DEVICES.lock().remove_path(path);
    drop(gone);
    let _ = tree().remove(path);
}

/// Opens the device behind a node.
pub fn open(number: u64, node: Node, flags: u32) -> Result<Arc<OpenFile>> {
    let idx = (number & 0xFFFF_FFFF) as usize;
    let generation = (number >> 32) as u32;
    let open = {
        let d = DEVICES.lock();
        d.slots
            .get(idx)
            .filter(|s| s.generation == generation)
            .and_then(|s| s.device.as_ref())
            .map(|d| d.open.clone())
            .ok_or(Errno::ENXIO)?
    };
    Ok(OpenFile::with_node(open(flags)?, flags, Some(node)))
}

/// Devices that need no hardware. Called before the file tree is made.
pub fn init() -> Result<()> {
    memory::init()?;
    input::init()?;
    tty::init()
}
