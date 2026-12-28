//! Devices and their nodes in /dev.

pub mod block;
pub mod board;
pub mod input;
mod memory;
pub mod power;
pub mod screen;
pub mod sd;
pub mod serial;
pub mod tty;

use crate::file::tree::Node;
use crate::file::{File, OpenFile};
use crate::sync::{Once, RawSleep, SpinLock};
use crate::time::realtime;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use fe_abi::{Errno, Result};
use fe_vfs::{Entry, NodeFs, Perm};

/// Makes the object for a new descriptor. The argument holds READ, WRITE, APPEND and NONBLOCK from
/// `OPEN`, permissions are checked already. `user::current()` tells who opens.
type Opener = Box<dyn Fn(u32) -> Result<Arc<dyn File>> + Send + Sync>;

struct Device {
    path: String,
    open: Arc<Opener>,
}

/// The number of a device node is the index here. Numbers are not used again.
static DEVICES: SpinLock<Vec<Option<Device>>> = SpinLock::new(Vec::new());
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

fn register(
    path: &str,
    perm: Perm,
    open: Opener,
    entry: impl FnOnce(u64) -> Entry,
) -> Result<()> {
    let number = {
        let mut d = DEVICES.lock();
        d.push(Some(Device {
            path: String::from(path),
            open: Arc::new(open),
        }));
        d.len() - 1
    };
    if let Err(e) = tree().add(path, perm, entry(number as u64)) {
        let gone = DEVICES.lock()[number].take();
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
    let gone: Vec<Device> = {
        let mut d = DEVICES.lock();
        d.iter_mut()
            .filter(|d| d.as_ref().is_some_and(|d| d.path == path))
            .filter_map(Option::take)
            .collect()
    };
    drop(gone);
    let _ = tree().remove(path);
}

/// Opens the device behind a node.
pub fn open(number: u64, node: Node, flags: u32) -> Result<Arc<OpenFile>> {
    let open = {
        let d = DEVICES.lock();
        usize::try_from(number)
            .ok()
            .and_then(|i| d.get(i)?.as_ref())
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
