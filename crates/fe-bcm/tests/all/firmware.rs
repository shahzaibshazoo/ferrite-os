//! Model of the mailbox and of the firmware behind it. The registers follow
//! QEMU hw/misc/bcm2835_mbox.c, the tags QEMU hw/misc/bcm2835_property.c and
//! hw/display/bcm2835_fb.c. `real` switches to what the board does
//! differently. Faults can be switched on.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use fe_hal::Mmio;

use crate::env::TestEnv;

pub const VCRAM_BASE: u32 = 0x3C00_0000;
pub const QEMU_FB_BASE: u32 = VCRAM_BASE + 0x10_0000;

#[derive(Default)]
pub struct State {
    /// The board instead of the emulator.
    pub real: bool,
    /// Time between a request and its answer.
    pub delay_us: u64,
    /// The next this many requests are taken and only answered after
    /// [`State::release_held`].
    pub hold_next: u32,
    held: Vec<u32>,
    /// Requests are swallowed for ever.
    pub dead: bool,
    pub write_full: bool,
    pub stuck_not_empty: bool,
    pub answer_code: Option<u32>,
    /// Answers with a wrong tag number.
    pub corrupt_tag: bool,
    /// Posts the answer word without touching the buffer.
    pub no_write_back: bool,
    pub writes: u32,
    pub irq_enabled: bool,
    requests: VecDeque<(u64, u32)>,
    pub fifo: VecDeque<u32>,
    pub tags: Vec<u32>,
    pub command_line: String,
    pub edid: Vec<[u8; 128]>,
    pub arm_hz: u32,
    pub xres: u32,
    pub yres: u32,
    pub xvirt: u32,
    pub yvirt: u32,
    pub yoffset: u32,
    pub bpp: u32,
    pub pixel_order: u32,
    pub alpha: u32,
    pub blanked: u32,
    /// Size forced by the board, as without a screen.
    pub force_size: Option<(u32, u32)>,
    /// Allocations above this many bytes fail.
    pub alloc_limit: Option<u32>,
    /// Above this many bytes the whole message gets an error code, or with
    /// `true` the buffer that comes back is too small.
    pub reject_above: Option<(u32, bool)>,
    /// Error code for the message in work.
    reject_this: bool,
    pub bad_pitch: Option<u32>,
    pub bad_base: Option<u32>,
    pub gpio: [u32; 8],
    pub xhci_reset: Option<u32>,
    pub reboot_notified: bool,
}

#[derive(Clone)]
pub struct Firmware {
    env: &'static TestEnv,
    pub state: Arc<Mutex<State>>,
}

struct Mem {
    env: &'static TestEnv,
}

impl Mem {
    fn read(&self, phys: u64) -> u32 {
        // SAFETY: `host` checks that the word is inside DMA memory.
        unsafe { (self.env.host(phys, 4) as *const u32).read_volatile() }
    }
    fn write(&self, phys: u64, v: u32) {
        // SAFETY: as above.
        unsafe { (self.env.host(phys, 4) as *mut u32).write_volatile(v) }
    }
}

impl State {
    pub fn release_held(&mut self) {
        for v in std::mem::take(&mut self.held) {
            self.requests.push_back((0, v));
        }
    }

    fn pitch(&self) -> u32 {
        self.xres.max(self.xvirt) * (self.bpp / 8)
    }

    fn fb_size(&self) -> u32 {
        self.yres.max(self.yvirt) * self.pitch()
    }

    fn validate(&mut self) {
        self.xres = self.xres.min(3840);
        self.xvirt = self.xvirt.min(3840);
        self.yres = self.yres.min(2560);
        self.yvirt = self.yvirt.min(2560);
        if self.xres == 0 {
            self.xres = 592;
        }
        if self.yres == 0 {
            self.yres = 488;
        }
        if self.xvirt == 0 {
            self.xvirt = self.xres;
        }
        if self.yvirt == 0 {
            self.yvirt = self.yres;
        }
        if self.xvirt > self.xres || self.yvirt > self.yres {
            self.yoffset = self.yoffset.min(self.yvirt - self.yres.min(self.yvirt));
        }
    }

    fn push(&mut self, mem: &Mem, value: u32) {
        assert_eq!(value & 0xF, 8, "not the property channel");
        assert_eq!(value & 0xC000_0000, 0xC000_0000, "not a bus address");
        let addr = u64::from(value & 0x3FFF_FFF0);
        if !self.no_write_back {
            self.process(mem, addr);
        }
        assert!(self.fifo.len() < 8, "answer FIFO overflow");
        self.fifo.push_back(value);
    }

    fn process(&mut self, mem: &Mem, addr: u64) {
        let total = u64::from(mem.read(addr));
        assert!(total.is_multiple_of(4) && total <= 4096);
        assert_eq!(mem.read(addr + 4), 0, "request code");
        let mut at = addr + 8;
        while at + 8 <= addr + total {
            let tag = mem.read(at);
            if tag == 0 {
                break;
            }
            let size = mem.read(at + 4);
            assert!(size.is_multiple_of(4));
            assert!(at + 12 + u64::from(size) <= addr + total);
            assert_eq!(mem.read(at + 8), 0, "tag request code");
            self.tags.push(tag);
            if let Some(status) = self.tag(mem, tag, at + 12, size) {
                mem.write(at + 8, status);
            }
            if self.corrupt_tag {
                mem.write(at, tag ^ 0x100);
            }
            at += u64::from(size) + 12;
        }
        let code = if std::mem::take(&mut self.reject_this) {
            0x8000_0001
        } else {
            self.answer_code.unwrap_or(0x8000_0000)
        };
        mem.write(addr + 4, code);
    }

    /// Returns the word for the request and response field, if it is written.
    fn tag(&mut self, mem: &Mem, tag: u32, v: u64, size: u32) -> Option<u32> {
        let arg = |i: u64| mem.read(v + i * 4);
        let out = |words: &[u32]| {
            assert!(words.len() * 4 <= size as usize, "value buffer of {tag:#x}");
            for (i, &w) in words.iter().enumerate() {
                mem.write(v + i as u64 * 4, w);
            }
        };
        let len: u32 = match tag {
            0x1 => {
                out(&[346_337]);
                4
            }
            0x0001_0002 => {
                out(&[0x00B0_3115]);
                4
            }
            0x0001_0003 => {
                out(&[u32::from_le_bytes([0x52, 0x54, 0x00, 0x12]), 0x5634]);
                6
            }
            0x0001_0004 => {
                if self.real {
                    out(&[0x1234_5678, 0x1000_0000]);
                }
                8
            }
            0x0001_0005 => {
                out(&[0, VCRAM_BASE]);
                8
            }
            0x0001_0006 => {
                out(&[VCRAM_BASE, 0x0400_0000]);
                8
            }
            0x0002_8001 => {
                let state = arg(1) & 1;
                mem.write(v + 4, state);
                8
            }
            0x0003_0001 => {
                mem.write(v + 4, 1);
                8
            }
            0x0003_0002 | 0x0003_0004 | 0x0003_0007 => {
                let rate = match arg(0) {
                    3 if self.real => match tag {
                        0x0003_0002 => self.arm_hz,
                        0x0003_0004 => 1_500_000_000,
                        _ => 600_000_000,
                    },
                    1 => 50_000_000,
                    2 => 3_000_000,
                    4 => 350_000_000,
                    15.. if self.real => 0,
                    _ => 700_000_000,
                };
                mem.write(v + 4, rate);
                8
            }
            0x0003_8002 => {
                if self.real && arg(0) == 3 {
                    assert_eq!(arg(2), 0, "turbo settings must follow the clock");
                    self.arm_hz = arg(1).clamp(600_000_000, 1_500_000_000);
                    mem.write(v + 4, self.arm_hz);
                }
                8
            }
            0x0003_0006 => {
                mem.write(v + 4, 25_000);
                8
            }
            0x0003_000A => {
                mem.write(v + 4, 99_000);
                8
            }
            0x0003_0046 => {
                out(&[if self.real { 0x0005_0000 } else { 0 }]);
                4
            }
            0x0003_0003 if self.real => {
                mem.write(v + 4, if arg(0) == 1 { 860_000 } else { 0x8000_0000 });
                8
            }
            0x0003_0020 if self.real => {
                let n = arg(0) as usize;
                match self.edid.get(n).copied() {
                    Some(block) => {
                        out(&[n as u32, 0]);
                        for (i, c) in block.chunks(4).enumerate() {
                            mem.write(
                                v + 8 + i as u64 * 4,
                                u32::from_le_bytes(c.try_into().unwrap()),
                            );
                        }
                    }
                    None => out(&[n as u32, 1]),
                }
                136
            }
            0x0003_0030 | 0x0003_8030 if self.real => 8,
            0x0003_0041 | 0x0003_8041 if self.real => {
                let pin = arg(0);
                if !(128..136).contains(&pin) {
                    return Some(0x8000_0000 | 8);
                }
                let i = (pin - 128) as usize;
                if tag == 0x0003_8041 {
                    self.gpio[i] = arg(1);
                    mem.write(v, 0);
                    // The board leaves the answer field of this tag alone.
                    return None;
                }
                out(&[0, self.gpio[i]]);
                8
            }
            0x0003_0043 if self.real => {
                out(&[0, 1, 0, 0, 0]);
                20
            }
            0x0003_8043 if self.real => {
                self.gpio[(arg(0) - 128) as usize] = arg(5);
                mem.write(v, 0);
                return None;
            }
            0x0003_0048 if self.real => {
                self.reboot_notified = true;
                0
            }
            0x0003_0058 if self.real => {
                self.xhci_reset = Some(arg(0));
                4
            }
            0x0004_0001 => {
                let base = self.bad_base.unwrap_or(if self.real {
                    0xC000_0000 | 0x3E00_0000
                } else {
                    QEMU_FB_BASE
                });
                let mut bytes = self.fb_size();
                if let Some((limit, short)) = self.reject_above
                    && bytes > limit
                {
                    if short {
                        bytes = limit / 2;
                    } else {
                        self.reject_this = true;
                    }
                }
                if self.alloc_limit.is_some_and(|l| bytes > l) {
                    out(&[0, 0]);
                } else {
                    out(&[base, bytes]);
                }
                8
            }
            0x0004_8001 => 0,
            0x0004_0002 => {
                self.blanked = arg(0);
                4
            }
            0x0004_8003 | 0x0004_0003 => {
                if tag == 0x0004_8003 {
                    self.xres = arg(0);
                    self.yres = arg(1);
                    self.validate();
                }
                if let Some((w, h)) = self.force_size {
                    self.xres = w;
                    self.yres = h;
                }
                out(&[self.xres, self.yres]);
                8
            }
            0x0004_8004 => {
                self.xvirt = arg(0);
                self.yvirt = arg(1);
                self.validate();
                out(&[self.xvirt, self.yvirt]);
                8
            }
            0x0004_8009 => {
                self.yoffset = arg(1);
                self.validate();
                out(&[0, self.yoffset]);
                8
            }
            0x0004_8005 => {
                self.bpp = arg(0);
                out(&[self.bpp]);
                4
            }
            0x0004_8006 => {
                self.pixel_order = arg(0);
                out(&[self.pixel_order]);
                4
            }
            0x0004_8007 => {
                self.alpha = arg(0);
                out(&[self.alpha]);
                4
            }
            0x0004_800A => {
                out(&[0; 4]);
                16
            }
            0x0004_0008 => {
                out(&[self.bad_pitch.unwrap_or(self.pitch())]);
                4
            }
            0x0004_0013 => {
                out(&[if self.real { 2 } else { 1 }]);
                4
            }
            0x0005_0001 => {
                let bytes = self.command_line.as_bytes();
                if size as usize >= bytes.len() {
                    for (i, c) in bytes.chunks(4).enumerate() {
                        let mut w = [0; 4];
                        w[..c.len()].copy_from_slice(c);
                        mem.write(v + i as u64 * 4, u32::from_le_bytes(w));
                    }
                }
                bytes.len() as u32
            }
            // The board leaves unknown tags alone, QEMU marks them answered.
            _ => {
                return (!self.real).then_some(0x8000_0000);
            }
        };
        Some(0x8000_0000 | len)
    }
}

impl Firmware {
    pub fn new(env: &'static TestEnv) -> Firmware {
        let state = State {
            xres: 640,
            yres: 480,
            xvirt: 640,
            yvirt: 480,
            bpp: 16,
            pixel_order: 1,
            alpha: 2,
            arm_hz: 600_000_000,
            ..State::default()
        };
        Firmware {
            env,
            state: Arc::new(Mutex::new(state)),
        }
    }

    pub fn board(env: &'static TestEnv) -> Firmware {
        let fw = Firmware::new(env);
        {
            let mut s = fw.state.lock().unwrap();
            s.real = true;
            s.delay_us = 300;
            s.command_line = "coherent_pool=1M bcm2708_fb.fbswap=1 console=tty1".into();
        }
        fw
    }

    pub fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn irq_line(&self) -> bool {
        let mut s = self.state();
        self.run(&mut s);
        s.irq_enabled && !s.fifo.is_empty()
    }

    /// Lets the firmware handle requests that are due.
    fn run(&self, s: &mut State) {
        let mem = Mem { env: self.env };
        while let Some(&(due, value)) = s.requests.front() {
            if due > self.env.time() {
                break;
            }
            s.requests.pop_front();
            s.push(&mem, value);
        }
    }
}

impl Mmio for Firmware {
    fn read32(&self, offset: usize) -> u32 {
        let mut s = self.state();
        self.run(&mut s);
        match offset {
            0x00 => s.fifo.pop_front().unwrap_or(0x0F),
            0x18 => {
                if s.fifo.is_empty() && !s.stuck_not_empty {
                    1 << 30
                } else {
                    0
                }
            }
            0x1C => u32::from(s.irq_enabled),
            0x38 => {
                if s.write_full {
                    1 << 31
                } else {
                    1 << 30
                }
            }
            _ => panic!("read of mailbox register {offset:#x}"),
        }
    }

    fn write32(&self, offset: usize, value: u32) {
        let mut s = self.state();
        match offset {
            0x1C => s.irq_enabled = value & 1 != 0,
            0x20 => {
                assert!(!s.write_full, "write into a full mailbox");
                s.writes += 1;
                if s.dead {
                    // Swallowed.
                } else if s.hold_next > 0 {
                    s.hold_next -= 1;
                    s.held.push(value);
                } else {
                    let due = self.env.time() + s.delay_us;
                    s.requests.push_back((due, value));
                }
            }
            _ => panic!("write of mailbox register {offset:#x}"),
        }
        self.run(&mut s);
    }
}
