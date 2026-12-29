//! What the boot firmware tells us in the device tree.
//! Format: Devicetree Specification, chapter 5 (flattened devicetree).

use crate::mm::phys_to_virt;

/// A range of physical addresses.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Region {
    pub start: u64,
    pub end: u64,
}

/// Short text without the heap, which does not exist this early.
#[derive(Clone, Copy)]
pub struct Text<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Text<N> {
    const EMPTY: Text<N> = Text {
        bytes: [0; N],
        len: 0,
    };

    fn from(value: &[u8]) -> Text<N> {
        let mut t = Self::EMPTY;
        let end = value.iter().position(|&b| b == 0).unwrap_or(value.len());
        t.len = end.min(N);
        t.bytes[..t.len].copy_from_slice(&value[..t.len]);
        t
    }

    /// Joins a NUL-separated devicetree string list (such as `compatible`) with spaces.
    fn from_list(value: &[u8]) -> Text<N> {
        let mut t = Self::EMPTY;
        let mut i = 0;
        while i < value.len() && t.len < N {
            if value[i] == 0 {
                if t.len > 0 && t.bytes[t.len - 1] != b' ' && i + 1 < value.len() {
                    t.bytes[t.len] = b' ';
                    t.len += 1;
                }
            } else {
                t.bytes[t.len] = value[i];
                t.len += 1;
            }
            i += 1;
        }
        while t.len > 0 && t.bytes[t.len - 1] == b' ' {
            t.len -= 1;
        }
        t
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }
}

pub struct BootInfo {
    memory: [Region; 8],
    memory_count: usize,
    reserved: [Region; 8],
    reserved_count: usize,
    pub initrd: Option<Region>,
    pub args: Text<1024>,
    pub model: Text<64>,
    pub compatible: Text<128>,
    pub serial: Text<32>,
    pub mac: Option<[u8; 6]>,
}

impl BootInfo {
    const EMPTY: BootInfo = BootInfo {
        memory: [Region { start: 0, end: 0 }; 8],
        memory_count: 0,
        reserved: [Region { start: 0, end: 0 }; 8],
        reserved_count: 0,
        initrd: None,
        args: Text::EMPTY,
        model: Text::EMPTY,
        compatible: Text::EMPTY,
        serial: Text::EMPTY,
        mac: None,
    };

    pub fn memory(&self) -> &[Region] {
        &self.memory[..self.memory_count]
    }

    pub fn reserved(&self) -> &[Region] {
        &self.reserved[..self.reserved_count]
    }

    /// Words of the command line for the kernel. What follows "--" is for the first program.
    fn words(&self) -> impl Iterator<Item = &str> {
        self.args
            .as_str()
            .split_ascii_whitespace()
            .take_while(|&w| w != "--")
    }

    /// Arguments of the first program.
    pub fn program_args(&self) -> impl Iterator<Item = &str> {
        self.args
            .as_str()
            .split_ascii_whitespace()
            .skip_while(|&w| w != "--")
            .skip(1)
    }

    /// Value of `name=value` on the kernel command line.
    pub fn arg(&self, name: &str) -> Option<&str> {
        self.words()
            .filter_map(|w| w.split_once('='))
            .find_map(|(k, v)| (k == name).then_some(v))
    }

    /// Whether a word is on the kernel command line.
    pub fn has_flag(&self, name: &str) -> bool {
        self.words().any(|w| w == name)
    }

    fn add_memory(&mut self, start: u64, size: u64) {
        // Whole pages only.
        let r = Region {
            start: (start + 4095) & !4095,
            end: start.saturating_add(size) & !4095,
        };
        if r.start < r.end && self.memory_count < self.memory.len() {
            self.memory[self.memory_count] = r;
            self.memory_count += 1;
        }
    }

    /// Keeps the first part of the memory and forgets the rest.
    fn limit_memory(&mut self, total: u64) {
        let mut left = total;
        for r in &mut self.memory[..self.memory_count] {
            r.end = r.end.min(r.start + left);
            left -= r.end - r.start;
        }
        let used = self.memory().iter().take_while(|r| r.start < r.end).count();
        self.memory_count = used;
    }

    fn add_reserved(&mut self, start: u64, size: u64) {
        if size > 0 && self.reserved_count < self.reserved.len() {
            self.reserved[self.reserved_count] = Region {
                start,
                end: start.saturating_add(size),
            };
            self.reserved_count += 1;
        }
    }
}

fn be32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

/// Number made of `cells` 32 bit words, the way addresses and sizes are stored.
fn cells(d: &[u8], at: usize, cells: u32) -> Option<u64> {
    let mut v = 0u64;
    for i in 0..cells as usize {
        v = v << 32 | be32(d, at + 4 * i)? as u64;
    }
    Some(v)
}

fn c_str(d: &[u8], at: usize) -> Option<&str> {
    let rest = d.get(at..)?;
    let end = rest.iter().position(|&b| b == 0)?;
    core::str::from_utf8(&rest[..end]).ok()
}

const MAX_DEPTH: usize = 8;

#[derive(Clone, Copy)]
struct Node<'a> {
    name: &'a str,
    /// Sizes of the addresses of its children.
    address_cells: u32,
    size_cells: u32,
    /// For nodes below /reserved-memory.
    enabled: bool,
    reg: Option<(u64, u64)>,
}

/// Reads the device tree at a physical address. Damaged trees give what could be read before the damage.
pub fn read_device_tree(phys: u64) -> BootInfo {
    let mut info = BootInfo::EMPTY;
    // The tree lies below 1 GiB, which is all that is mapped now.
    if phys != 0 && phys.is_multiple_of(8) && phys < 1 << 30 {
        // SAFETY: mapped memory. The header has 40 bytes.
        let head = unsafe { core::slice::from_raw_parts(phys_to_virt(phys) as *const u8, 40) };
        let size = be32(head, 4).unwrap_or(0) as usize;
        if be32(head, 0) == Some(0xD00D_FEED) && size <= 2 << 20 && phys + size as u64 <= 1 << 30 {
            // SAFETY: mapped memory of the size the header gives.
            let d = unsafe { core::slice::from_raw_parts(phys_to_virt(phys) as *const u8, size) };
            read_reserved_block(d, &mut info);
            let _ = read_nodes(d, &mut info);
        }
    }
    if info.memory_count == 0 {
        // Better than nothing: the smallest board, minus the memory of the video processor.
        info.add_memory(0, 0x3000_0000);
    }
    info.memory[..info.memory_count].sort_unstable_by_key(|r| r.start);
    // `mem=256` leaves the rest alone, to see how the system behaves with little memory.
    if let Some(mib) = info.arg("mem").and_then(|v| v.parse::<u32>().ok()) {
        info.limit_memory((mib.max(192) as u64) << 20);
    }
    info
}

fn read_reserved_block(d: &[u8], info: &mut BootInfo) {
    let mut at = be32(d, 16).unwrap_or(0) as usize;
    while let (Some(start), Some(size)) = (cells(d, at, 2), cells(d, at + 8, 2)) {
        if size == 0 {
            break;
        }
        info.add_reserved(start, size);
        at += 16;
    }
}

fn read_nodes(d: &[u8], info: &mut BootInfo) -> Option<()> {
    let strings = be32(d, 12)? as usize;
    let mut at = be32(d, 8)? as usize;
    let mut path = [Node {
        name: "",
        address_cells: 2,
        size_cells: 1,
        enabled: true,
        reg: None,
    }; MAX_DEPTH];
    let mut depth = 0;
    let (mut initrd_start, mut initrd_end) = (None, None);
    loop {
        let token = be32(d, at)?;
        at += 4;
        match token {
            1 => {
                let name = c_str(d, at)?;
                at = (at + name.len() + 4) & !3;
                if depth < MAX_DEPTH {
                    path[depth] = Node {
                        name,
                        address_cells: 2,
                        size_cells: 1,
                        enabled: true,
                        reg: None,
                    };
                }
                depth += 1;
            }
            2 => {
                if depth == 3 && path[1].name == "reserved-memory" {
                    let n = path[2];
                    if let (true, Some((start, size))) = (n.enabled, n.reg) {
                        info.add_reserved(start, size);
                    }
                }
                depth = depth.checked_sub(1)?;
            }
            3 => {
                let len = be32(d, at)? as usize;
                let name = c_str(d, strings + be32(d, at + 4)? as usize)?;
                let value = d.get(at + 8..at + 8 + len)?;
                at = (at + 8 + len + 3) & !3;
                if depth == 0 || depth > MAX_DEPTH {
                    continue;
                }
                let level = depth - 1;
                let parent = path[level.saturating_sub(1)];
                let node = &mut path[level];
                match name {
                    "#address-cells" => node.address_cells = be32(value, 0)?.min(2),
                    "#size-cells" => node.size_cells = be32(value, 0)?.min(2),
                    "status" => node.enabled = !value.starts_with(b"disabled"),
                    "reg" => {
                        let (a, s) = (parent.address_cells, parent.size_cells);
                        let step = 4 * (a + s) as usize;
                        node.reg = cells(value, 0, a).zip(cells(value, 4 * a as usize, s));
                        if level == 1 && node.name.split('@').next() == Some("memory") && step > 0 {
                            for i in 0..value.len() / step {
                                let start = cells(value, i * step, a)?;
                                info.add_memory(start, cells(value, i * step + 4 * a as usize, s)?);
                            }
                        }
                    }
                    "model" if level == 0 => info.model = Text::from(value),
                    "compatible" if level == 0 => info.compatible = Text::from_list(value),
                    "serial-number" if level == 0 => info.serial = Text::from(value),
                    "bootargs" if node.name == "chosen" => info.args = Text::from(value),
                    "linux,initrd-start" => initrd_start = cells(value, 0, len as u32 / 4),
                    "linux,initrd-end" => initrd_end = cells(value, 0, len as u32 / 4),
                    "local-mac-address" if node.name.starts_with("ethernet@") => {
                        info.mac = value
                            .try_into()
                            .ok()
                            .filter(|m: &[u8; 6]| m.iter().any(|&b| b != 0) && m[0] & 1 == 0);
                    }
                    _ => {}
                }
            }
            4 => {}
            _ => break,
        }
        if let (Some(start), Some(end)) = (initrd_start, initrd_end)
            && start < end
        {
            info.initrd = Some(Region { start, end });
        }
    }
    Some(())
}
