//! USB 3 host controller driver (xHCI).
//!
//! Made for the VIA VL805 behind the PCIe link of the Raspberry Pi 4 and for
//! `qemu-xhci`. [`Xhci`] implements [`HostController`], the rest of the USB
//! stack is in `fe-usb`.
//!
//! Section numbers in this crate are those of the xHCI specification 1.2b.
#![no_std]

extern crate alloc;

mod command;
mod ctx;
mod device;
mod event;
mod init;
mod intr;
mod port;
mod regs;
mod ring;
mod transfer;
mod trb;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::fmt;
use core::mem::ManuallyDrop;
use fe_hal::{DmaBuf, Env, Level, Mmio, Mutex, RawMutex, wait_until};
use fe_usb::host::{
    ControlData, DeviceId, EndpointConfig, HostController, HubInfo, PortStatus, Setup, Speed,
    Topology, Translator, UsbResult,
};

pub(crate) const CMD_TIMEOUT_US: u64 = 5_000_000;
/// How long a waiting thread trusts the interrupt before it looks itself.
pub(crate) const LOOK_EVERY_US: u64 = 10_000;
/// One bounce buffer: never crosses a 64 KiB boundary and is a multiple of every
/// packet and burst size.
pub(crate) const BLOCK: usize = 16 * 1024;
pub(crate) const BLOCKS_PER_TD: usize = 8;
/// Setup, data and status.
pub(crate) const MAX_TD: usize = BLOCKS_PER_TD + 2;

/// How the controller is set up.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Size of the register window (BAR 0) in bytes.
    pub window_len: usize,
    /// Most devices at once, hubs included.
    pub max_slots: u8,
    /// Bounce buffers of 16 KiB for bulk and control data. At least 4.
    pub bounce_blocks: usize,
    /// Shortest time between two interrupts, in units of 250 ns.
    pub moderation: u16,
}

impl Config {
    pub const fn new(window_len: usize) -> Config {
        Config {
            window_len,
            max_slots: 32,
            bounce_blocks: 24,
            // 40 microseconds.
            moderation: 160,
        }
    }
}

/// Why the controller could not be started.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum XhciError {
    /// The registers read as all ones.
    NotPresent,
    /// A register points outside the window or a count is impossible.
    BadRegisters,
    /// Needs something this driver does not have.
    Unsupported,
    /// The controller did not become ready or did not finish its reset.
    ResetTimeout,
    /// The controller did not start running.
    StartFailed,
    NoMemory,
}

impl fmt::Display for XhciError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            XhciError::NotPresent => "No controller",
            XhciError::BadRegisters => "Controller registers make no sense",
            XhciError::Unsupported => "Controller not supported",
            XhciError::ResetTimeout => "Controller reset timed out",
            XhciError::StartFailed => "Controller did not start",
            XhciError::NoMemory => "No memory for the controller",
        })
    }
}

/// What the controller said about itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Info {
    /// HCIVERSION, 0x0100 means 1.0.
    pub version: u16,
    pub slots: u8,
    pub usb2_ports: u8,
    pub usb3_ports: u8,
    pub context_size: usize,
    pub scratchpads: u32,
}

/// The data stage and status of the one TD under way on an endpoint.
pub(crate) struct Td {
    pub at: [u64; MAX_TD],
    pub len: [u32; MAX_TD],
    pub n: usize,
    pub control: bool,
    /// Bytes moved when the data stage of a control transfer ended early.
    pub short: Option<usize>,
    /// Completion code and bytes.
    pub done: Option<(u16, usize)>,
}

pub(crate) struct Endpoint {
    /// Tells this endpoint from an earlier one at the same place.
    pub epoch: u64,
    pub ring: ring::Ring,
    pub address: u8,
    pub fields: ctx::EndpointFields,
    pub busy: bool,
    /// Halted after a stall until `reset_endpoint`.
    pub halted: bool,
    pub td: Option<Td>,
    pub poll: Option<Box<intr::Poll>>,
}

pub(crate) struct Slot {
    /// Device context, written by the controller.
    pub out: DmaBuf,
    /// Indexed by device context index minus 1.
    pub eps: [Option<Box<Endpoint>>; 31],
    pub speed: Speed,
    pub route: u32,
    pub translator: Option<Translator>,
    pub closing: bool,
    pub reconfiguring: bool,
}

pub(crate) struct CommandState {
    pub busy: bool,
    pub pending: Option<u64>,
    pub result: Option<(u16, u8)>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct PortState {
    pub changed: bool,
    pub warm_resets: u8,
    pub power_cycles: u8,
    pub retry_at: u64,
    /// Change bits the last `port_status` saw, the only ones to acknowledge.
    pub reported: Option<u32>,
    /// Change bits somebody has been woken for.
    pub noticed: u32,
}

pub(crate) struct State {
    pub commands: ring::Ring,
    pub events: ring::EventRing,
    pub cmd: CommandState,
    /// Indexed by slot ID, entry 0 stays empty.
    pub slots: Vec<Option<Box<Slot>>>,
    pub ports: Vec<PortState>,
    pub dead: bool,
    /// Stopped on purpose, no restart.
    pub stopped: bool,
    pub restarting: bool,
    pub last_restart: Option<u64>,
    /// Counts port changes and reports, `seen_count` is what `wait_event` saw last.
    pub event_count: u64,
    pub seen_count: u64,
    pub next_epoch: u64,
    pub wake_done: bool,
    pub wake_event: bool,
    pub log_death: Option<u32>,
    pub log_overflow: bool,
}

impl State {
    pub fn slot(&mut self, dev: DeviceId) -> Option<&mut Slot> {
        self.slots.get_mut(dev as usize)?.as_deref_mut()
    }
}

/// One xHCI controller. All methods may be called from several threads.
pub struct Xhci<M: Mmio, L: RawMutex> {
    env: &'static dyn Env,
    regs: M,
    hw: init::Hardware,
    config: Config,
    // Memory the controller uses is only given back once it has stopped.
    mem: ManuallyDrop<init::Memory>,
    state: ManuallyDrop<Mutex<L, State>>,
    pool: ManuallyDrop<Mutex<L, Vec<DmaBuf>>>,
}

impl<M: Mmio, L: RawMutex + Send + Sync> Xhci<M, L> {
    /// Takes the controller from the firmware, resets it, sets it up and powers
    /// its ports. Thread context, takes some tens of milliseconds, several
    /// seconds at most when the hardware does not answer.
    ///
    /// `regs` is BAR 0, mapped as device memory. The PCI function must have
    /// memory access and bus mastering enabled.
    pub fn new(env: &'static dyn Env, regs: M, config: Config) -> Result<Xhci<M, L>, XhciError> {
        // Right after a PCIe reset the VL805 has to load its firmware first. Give
        // the registers a moment, what they say is checked below either way.
        wait_until(env, 500_000, || {
            let first = regs.read32(regs::CAPLENGTH);
            first != u32::MAX && first & 0xFF != 0
        });
        let hw = init::read_hardware(env, &regs, &config)?;
        init::reset(env, &regs, &hw)?;
        let mem = init::allocate(env, &hw)?;
        let commands = ring::Ring::new(env).ok_or(XhciError::NoMemory)?;
        let events = ring::EventRing::new(env).ok_or(XhciError::NoMemory)?;
        let blocks = config.bounce_blocks.clamp(4, 256);
        let mut pool = Vec::with_capacity(blocks);
        for _ in 0..blocks {
            pool.push(DmaBuf::new(env, BLOCK, BLOCK).ok_or(XhciError::NoMemory)?);
        }
        let mut slots = Vec::new();
        slots.resize_with(hw.max_slots as usize + 1, || None);
        let mut ports = Vec::new();
        ports.resize(hw.ports.len(), PortState::default());
        let state = State {
            commands,
            events,
            cmd: CommandState {
                busy: false,
                pending: None,
                result: None,
            },
            slots,
            ports,
            dead: false,
            stopped: false,
            restarting: false,
            last_restart: None,
            // The first `wait_event` returns at once, devices may be there already.
            event_count: 1,
            seen_count: 0,
            next_epoch: 1,
            wake_done: false,
            wake_event: false,
            log_death: None,
            log_overflow: false,
        };
        let x = Xhci {
            env,
            regs,
            hw,
            config,
            mem: ManuallyDrop::new(mem),
            state: ManuallyDrop::new(Mutex::new(state)),
            pool: ManuallyDrop::new(Mutex::new(pool)),
        };
        // From here on `Drop` stops the controller before memory is freed.
        {
            let (commands, events) = {
                let st = x.state.lock();
                (st.commands.dequeue_value(), st.events.phys())
            };
            init::start(
                env,
                &x.regs,
                &x.hw,
                &x.mem,
                commands,
                events,
                config.moderation,
            )?;
            init::enable_interrupts(&x.regs, &x.hw);
        }
        x.power_ports();
        let i = x.info();
        env.log(
            Level::Info,
            format_args!(
                "xhci: version {:x}.{:02x}, {} slots, {} USB 2 and {} USB 3 ports",
                i.version >> 8,
                i.version & 0xFF,
                i.slots,
                i.usb2_ports,
                i.usb3_ports
            ),
        );
        Ok(x)
    }

    pub fn info(&self) -> Info {
        let usb3 = self.hw.ports.iter().filter(|p| p.usb3).count() as u8;
        Info {
            version: self.hw.version,
            slots: self.hw.max_slots,
            usb2_ports: self.hw.ports.len() as u8 - usb3,
            usb3_ports: usb3,
            context_size: self.hw.context_size,
            scratchpads: self.hw.scratchpads,
        }
    }

    /// False once the controller has died or was stopped. After an unexpected
    /// death `wait_event` tries one restart.
    pub fn is_alive(&self) -> bool {
        !self.state.lock().dead
    }

    /// Stops the controller for good, for shutdown and restart of the machine.
    /// Everything that waits ends with [`fe_usb::host::UsbError::Gone`].
    pub fn stop(&self) {
        {
            let mut st = self.state.lock();
            st.stopped = true;
            self.mark_dead(&mut st);
            self.unlock_and_notify(st);
        }
        init::halt(self.env, &self.regs, &self.hw);
    }

    pub(crate) fn done_key(&self) -> usize {
        &self.state as *const _ as usize
    }

    pub(crate) fn event_key(&self) -> usize {
        &self.pool as *const _ as usize
    }
}

impl<M: Mmio, L: RawMutex> Drop for Xhci<M, L> {
    fn drop(&mut self) {
        // A reset stops all DMA, then the memory can go.
        if init::halt(self.env, &self.regs, &self.hw)
            && init::reset(self.env, &self.regs, &self.hw).is_ok()
        {
            // SAFETY: dropped once, here, and not used again. The controller has
            // been reset and holds no address of this memory.
            unsafe {
                ManuallyDrop::drop(&mut self.state);
                ManuallyDrop::drop(&mut self.pool);
                ManuallyDrop::drop(&mut self.mem);
            }
        } else {
            self.env.log(
                Level::Error,
                format_args!("xhci: cannot stop the controller, its memory stays in use"),
            );
        }
    }
}

impl<M: Mmio, L: RawMutex + Send + Sync> HostController for Xhci<M, L> {
    fn port_count(&self) -> u8 {
        self.hw.ports.len() as u8
    }
    fn port_status(&self, port: u8) -> PortStatus {
        self.root_port_status(port)
    }
    fn reset_port(&self, port: u8) -> UsbResult<Speed> {
        self.root_port_reset(port)
    }
    fn clear_port_changes(&self, port: u8) {
        self.root_port_clear(port)
    }
    fn attach(&self, place: Topology) -> UsbResult<DeviceId> {
        self.attach_device(place)
    }
    fn set_control_packet_size(&self, dev: DeviceId, bytes: u16) -> UsbResult<()> {
        self.set_packet_size(dev, bytes)
    }
    fn configure(
        &self,
        dev: DeviceId,
        endpoints: &[EndpointConfig],
        hub: Option<HubInfo>,
    ) -> UsbResult<()> {
        self.configure_device(dev, endpoints, hub)
    }
    fn detach(&self, dev: DeviceId) {
        self.detach_device(dev)
    }
    fn control(
        &self,
        dev: DeviceId,
        setup: Setup,
        data: ControlData<'_>,
        timeout_us: u64,
    ) -> UsbResult<usize> {
        self.control_transfer(dev, setup, data, timeout_us)
    }
    fn bulk_in(
        &self,
        dev: DeviceId,
        endpoint: u8,
        buf: &mut [u8],
        timeout_us: u64,
    ) -> UsbResult<usize> {
        self.bulk(dev, endpoint, transfer::Data::In(buf), timeout_us)
    }
    fn bulk_out(
        &self,
        dev: DeviceId,
        endpoint: u8,
        data: &[u8],
        timeout_us: u64,
    ) -> UsbResult<usize> {
        self.bulk(dev, endpoint, transfer::Data::Out(data), timeout_us)
    }
    fn interrupt_start(&self, dev: DeviceId, endpoint: u8, report_len: usize) -> UsbResult<()> {
        self.start_polling(dev, endpoint, report_len)
    }
    fn interrupt_read(
        &self,
        dev: DeviceId,
        endpoint: u8,
        buf: &mut [u8],
    ) -> UsbResult<Option<usize>> {
        self.read_report(dev, endpoint, buf)
    }
    fn reset_endpoint(&self, dev: DeviceId, endpoint: u8) -> UsbResult<()> {
        self.clear_endpoint(dev, endpoint)
    }
    fn wait_event(&self, timeout_us: u64) {
        self.wait_change(timeout_us)
    }
}
