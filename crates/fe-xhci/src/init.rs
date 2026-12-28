//! Finding, taking over, resetting and starting the controller, chapter 4.2.

use crate::regs::*;
use crate::{Config, XhciError};
use alloc::vec::Vec;
use fe_hal::{DmaBuf, Env, Level, Mmio, wait_until};
use fe_usb::host::Speed;

/// Highest number of ports the specification allows is 255, real controllers have fewer.
const MAX_PORTS: u8 = 64;
/// Scratchpad pages the driver is willing to give. The VL805 asks for 31.
const MAX_SCRATCHPADS: u32 = 256;

/// What a port supports, from the supported protocol capability, 7.2.
#[derive(Clone, Copy)]
pub struct PortInfo {
    pub usb3: bool,
    pub slot_type: u8,
    /// Speed of each protocol speed ID, `None` where the ID means nothing.
    pub speeds: [Option<Speed>; 16],
}

impl PortInfo {
    fn new(usb3: bool) -> PortInfo {
        // Default speed ID mapping, table 7-13.
        let mut speeds = [None; 16];
        speeds[1] = Some(Speed::Full);
        speeds[2] = Some(Speed::Low);
        speeds[3] = Some(Speed::High);
        speeds[4] = Some(Speed::Super);
        speeds[5] = Some(Speed::SuperPlus);
        speeds[6] = Some(Speed::SuperPlus);
        speeds[7] = Some(Speed::SuperPlus);
        PortInfo {
            usb3,
            slot_type: 0,
            speeds,
        }
    }

    /// The speed ID to write into a slot context for a device of this speed.
    pub fn speed_id(&self, speed: Speed) -> u32 {
        self.speeds
            .iter()
            .position(|s| *s == Some(speed))
            .unwrap_or(match speed {
                Speed::Full => 1,
                Speed::Low => 2,
                Speed::High => 3,
                Speed::Super => 4,
                Speed::SuperPlus => 5,
            }) as u32
    }
}

/// Fixed properties of the controller.
pub struct Hardware {
    pub op: usize,
    pub runtime: usize,
    pub doorbells: usize,
    pub version: u16,
    pub max_slots: u8,
    pub ports: Vec<PortInfo>,
    pub context_size: usize,
    pub power_control: bool,
    pub addresses_64bit: bool,
    pub scratchpads: u32,
    pub page_size: usize,
}

/// DMA memory that stays with the controller as long as it runs.
pub struct Memory {
    pub dcbaa: DmaBuf,
    pub erst: DmaBuf,
    _scratch_array: Option<DmaBuf>,
    _scratch: Vec<DmaBuf>,
}

/// Reads the capability registers and checks that everything they point at lies
/// inside the register window.
pub fn read_hardware<M: Mmio>(
    env: &'static dyn Env,
    regs: &M,
    config: &Config,
) -> Result<Hardware, XhciError> {
    let len = config.window_len;
    if len < 0x40 {
        return Err(XhciError::BadRegisters);
    }
    let first = regs.read32(CAPLENGTH);
    if first == u32::MAX {
        return Err(XhciError::NotPresent);
    }
    let op = (first & 0xFF) as usize;
    let version = (first >> 16) as u16;
    let hcs1 = regs.read32(HCSPARAMS1);
    let hcs2 = regs.read32(HCSPARAMS2);
    let hcc1 = regs.read32(HCCPARAMS1);
    let doorbells = (regs.read32(DBOFF) & !3) as usize;
    let runtime = (regs.read32(RTSOFF) & !0x1F) as usize;
    let max_slots = ((hcs1 & 0xFF) as u8).min(config.max_slots);
    let ports = ((hcs1 >> 24) as u8).min(MAX_PORTS);
    let inside = |at: usize, size: usize| at.checked_add(size).is_some_and(|end| end <= len);
    if op < 0x20
        || !op.is_multiple_of(4)
        || max_slots == 0
        || ports == 0
        || !inside(op, PORTSC + PORT_STRIDE * ports as usize)
        || runtime < op
        || !inside(runtime, ERDP + 8)
        || doorbells < op
        || !inside(doorbells, 4 * (max_slots as usize + 1))
    {
        return Err(XhciError::BadRegisters);
    }
    let page_bits = regs.read32(op + PAGESIZE) & 0xFFFF;
    // 4 KiB to 64 KiB.
    if page_bits == 0 || page_bits.trailing_zeros() > 4 {
        return Err(XhciError::Unsupported);
    }
    let scratchpads = (((hcs2 >> 21) & 0x1F) << 5) | (hcs2 >> 27);
    if scratchpads > MAX_SCRATCHPADS {
        return Err(XhciError::Unsupported);
    }
    let mut hw = Hardware {
        op,
        runtime,
        doorbells,
        version,
        max_slots,
        ports: (0..ports).map(|_| PortInfo::new(false)).collect(),
        context_size: if hcc1 & HCC1_CSZ != 0 { 64 } else { 32 },
        power_control: hcc1 & HCC1_PPC != 0,
        addresses_64bit: hcc1 & HCC1_AC64 != 0,
        scratchpads,
        page_size: 1 << (12 + page_bits.trailing_zeros()),
    };
    read_extended(env, regs, len, (hcc1 >> 16) as usize * 4, &mut hw);
    Ok(hw)
}

/// Walks the extended capabilities: takes the controller from the firmware and
/// learns which ports are USB 2 and which are USB 3.
fn read_extended<M: Mmio>(
    env: &'static dyn Env,
    regs: &M,
    len: usize,
    mut at: usize,
    hw: &mut Hardware,
) {
    for _ in 0..64 {
        if at == 0 || !at.checked_add(16).is_some_and(|end| end <= len) {
            break;
        }
        let head = regs.read32(at);
        if head == u32::MAX {
            break;
        }
        match head & 0xFF {
            XCAP_LEGACY => take_from_firmware(env, regs, at),
            XCAP_PROTOCOL => read_protocol(regs, len, at, head, hw),
            _ => {}
        }
        let next = ((head >> 8) & 0xFF) as usize * 4;
        if next == 0 {
            break;
        }
        at += next;
    }
}

/// 4.22.1: set the OS owned flag and wait for the firmware to let go.
fn take_from_firmware<M: Mmio>(env: &'static dyn Env, regs: &M, at: usize) {
    regs.write32(at, regs.read32(at) | LEGACY_OS_OWNED);
    // The specification gives the firmware one second.
    if !wait_until(env, 1_000_000, || regs.read32(at) & LEGACY_BIOS_OWNED == 0) {
        env.log(Level::Warn, format_args!("xhci: firmware does not let go"));
        regs.write32(at, regs.read32(at) & !LEGACY_BIOS_OWNED);
    }
    // No system management interrupts any more, old events acknowledged.
    let control = regs.read32(at + 4);
    regs.write32(at + 4, (control & !LEGACY_SMI_ENABLES) | LEGACY_SMI_EVENTS);
}

fn read_protocol<M: Mmio>(
    regs: &M,
    len: usize,
    at: usize,
    head: u32,
    hw: &mut Hardware,
) {
    // "USB " in the name string.
    if regs.read32(at + 4) != 0x2042_5355 {
        return;
    }
    let usb3 = head >> 24 >= 3;
    let range = regs.read32(at + 8);
    let first = (range & 0xFF) as usize;
    let count = ((range >> 8) & 0xFF) as usize;
    let speed_ids = (range >> 28) as usize;
    let mut info = PortInfo::new(usb3);
    info.slot_type = (regs.read32(at + 12) & 0x1F) as u8;
    if speed_ids > 0 && at + 16 + 4 * speed_ids <= len {
        info.speeds = [None; 16];
        for i in 0..speed_ids {
            let psi = regs.read32(at + 16 + 4 * i);
            let exponent = (psi >> 4) & 3;
            let rate = ((psi >> 16) as u64) * 1000u64.pow(exponent);
            info.speeds[(psi & 0xF) as usize] = match rate {
                0 => None,
                r if r < 2_000_000 => Some(Speed::Low),
                r if r < 100_000_000 => Some(Speed::Full),
                r if r < 1_000_000_000 => Some(Speed::High),
                r if r <= 5_000_000_000 => Some(Speed::Super),
                _ => Some(Speed::SuperPlus),
            };
        }
        info.speeds[0] = None;
    }
    for port in first..first.saturating_add(count) {
        if let Some(p) = port.checked_sub(1).and_then(|i| hw.ports.get_mut(i)) {
            *p = info;
        }
    }
}

/// Stops the controller. True when it confirms that it is halted.
pub fn halt<M: Mmio>(env: &'static dyn Env, regs: &M, hw: &Hardware) -> bool {
    let cmd = regs.read32(hw.op + USBCMD);
    if cmd != u32::MAX {
        regs.write32(hw.op + USBCMD, cmd & !(CMD_RUN | CMD_INTE));
    }
    // The controller halts within 16 ms after Run/Stop is cleared, 5.4.1.
    wait_until(env, 100_000, || {
        let sts = regs.read32(hw.op + USBSTS);
        sts != u32::MAX && sts & STS_HCH != 0
    })
}

fn ready<M: Mmio>(env: &'static dyn Env, regs: &M, hw: &Hardware, limit_us: u64) -> bool {
    wait_until(env, limit_us, || regs.read32(hw.op + USBSTS) & STS_CNR == 0)
}

/// Host controller reset, 4.2 and 5.4.1. All registers are at their reset values
/// afterwards and the controller does no more DMA.
pub fn reset<M: Mmio>(env: &'static dyn Env, regs: &M, hw: &Hardware) -> Result<(), XhciError> {
    // Nothing but the status register may be written while the controller is not
    // ready. After a PCIe reset the VL805 first has to get its firmware.
    if !ready(env, regs, hw, 2_000_000) {
        return Err(XhciError::ResetTimeout);
    }
    // A reset of a running controller is undefined. After a failed one (host
    // system error) it may be all that helps, so go on even if it does not halt.
    halt(env, regs, hw);
    regs.write32(hw.op + USBCMD, CMD_HCRST);
    // Some controllers must not be read for a moment after the reset starts
    // (FreeBSD xhci.c waits too).
    env.sleep_us(1000);
    if !wait_until(env, 1_000_000, || {
        regs.read32(hw.op + USBCMD) & CMD_HCRST == 0
    }) || !ready(env, regs, hw, 1_000_000)
    {
        return Err(XhciError::ResetTimeout);
    }
    Ok(())
}

pub fn allocate(env: &'static dyn Env, hw: &Hardware) -> Result<Memory, XhciError> {
    let need = |b: Option<DmaBuf>| b.ok_or(XhciError::NoMemory);
    let dcbaa = need(DmaBuf::new(env, (hw.max_slots as usize + 1) * 8, 4096))?;
    let erst = need(DmaBuf::new(env, 64, 64))?;
    let mut scratch = Vec::new();
    let mut scratch_array = None;
    if hw.scratchpads > 0 {
        let array = need(DmaBuf::new(env, hw.scratchpads as usize * 8, 4096))?;
        for i in 0..hw.scratchpads as usize {
            let page = need(DmaBuf::new(env, hw.page_size, hw.page_size))?;
            array.write::<u64>(i * 8, page.phys().to_le());
            scratch.push(page);
        }
        dcbaa.write::<u64>(0, array.phys().to_le());
        scratch_array = Some(array);
    }
    Ok(Memory {
        dcbaa,
        erst,
        _scratch_array: scratch_array,
        _scratch: scratch,
    })
}

/// Programs a freshly reset controller and lets it run, 4.2. The device context
/// array holds no slots at this time. `commands` is the value for CRCR, `events`
/// the address of the event ring. Interrupts stay off.
pub fn start<M: Mmio>(
    env: &'static dyn Env,
    regs: &M,
    hw: &Hardware,
    mem: &Memory,
    commands: u64,
    events: u64,
    moderation: u16,
) -> Result<(), XhciError> {
    let top = mem.dcbaa.phys().max(events).max(commands);
    if !hw.addresses_64bit && top > u32::MAX as u64 {
        return Err(XhciError::Unsupported);
    }
    regs.write32(hw.op + CONFIG, hw.max_slots as u32);
    regs.write64(hw.op + DCBAAP, mem.dcbaa.phys());
    regs.write64(hw.op + CRCR, commands);

    // One segment. The table entry is base address and size in TRBs, 6.5.
    mem.erst.write::<u64>(0, events.to_le());
    mem.erst
        .write::<u32>(8, (crate::ring::RING_TRBS as u32).to_le());
    mem.erst.write::<u32>(12, 0);
    env.dma_wmb();
    let rt = hw.runtime;
    regs.write32(rt + ERSTSZ, 1);
    regs.write64(rt + ERDP, events);
    // Writing the table address enables the event ring, so it comes last.
    regs.write64(rt + ERSTBA, mem.erst.phys());
    regs.write32(rt + IMOD, moderation as u32);
    regs.write32(rt + IMAN, IMAN_IP);
    regs.write32(hw.op + USBSTS, STS_HSE | STS_EINT | STS_PCD);
    regs.write32(hw.op + USBCMD, CMD_RUN);
    if !wait_until(env, 100_000, || regs.read32(hw.op + USBSTS) & STS_HCH == 0) {
        return Err(XhciError::StartFailed);
    }
    Ok(())
}

/// Lets the controller assert its interrupt line, once the driver is ready for it.
pub fn enable_interrupts<M: Mmio>(regs: &M, hw: &Hardware) {
    regs.write32(hw.runtime + IMAN, IMAN_IE);
    regs.write32(hw.op + USBCMD, CMD_RUN | CMD_INTE);
}
