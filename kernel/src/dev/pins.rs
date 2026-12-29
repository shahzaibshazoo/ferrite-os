//! Raspberry Pi 40-pin header GPIO, I2C1, SPI0, PWM0, and AUX UART (`/dev/ttyS1`).
//!
//! Only GPIO 0 to 27 are exposed to userspace. GPIO 28 to 57 remain reserved for board
//! peripherals. Every device node is `0660 root:gpio` (`GID_GPIO = 45`).

use crate::file::File;
use crate::mm::phys_to_virt;
use crate::mm::space::AddressSpace;
use crate::sync::{Once, RawSpin, Sleep, SleepLock, SpinLock, WaitQueue};
use crate::time::now_ns;
use crate::{board, irq, user};
use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use fe_abi::fs::{FileType, POLLIN, POLLOUT, Stat};
use fe_abi::pins::{
    GPIO_EDGE_BOTH, GPIO_EDGE_FALLING, GPIO_EDGE_NONE, GPIO_EDGE_RISING, GPIO_FUNC_ALT0,
    GPIO_FUNC_ALT1, GPIO_FUNC_ALT2, GPIO_FUNC_ALT3, GPIO_FUNC_ALT4, GPIO_FUNC_ALT5,
    GPIO_FUNC_INPUT, GPIO_FUNC_OUTPUT, GPIO_HEADER_PINS, GPIO_PULL_DOWN, GPIO_PULL_NONE,
    GPIO_PULL_UP, GpioClaim, GpioConfig, GpioEvent, GpioPinInfo, GpioWrite, I2C_MAX_LEN,
    I2cTransfer, IOCTL_GPIO_CLAIM, IOCTL_GPIO_CONFIG, IOCTL_GPIO_GET_ALL, IOCTL_GPIO_READ,
    IOCTL_GPIO_RELEASE, IOCTL_GPIO_WRITE, IOCTL_I2C_SET_SPEED, IOCTL_I2C_TRANSFER,
    IOCTL_PWM_CONFIG, IOCTL_PWM_STATUS, IOCTL_SERIAL_CONFIG, IOCTL_SPI_CONFIG, IOCTL_SPI_TRANSFER,
    PWM_CHANNELS, PwmConfig, SPI_MAX_LEN, SerialConfig, SpiConfig, SpiTransfer,
};
use fe_abi::sys::GID_GPIO;
use fe_abi::{Errno, Result};
use fe_bcm::{BscI2c, Edge, Function, Gpio, MiniUart, Pull, Pwm0, Spi0, Spi0Config};
use fe_hal::RawMmio;
use fe_vfs::Perm;

const HEADER_MASK: u32 = (1u32 << GPIO_HEADER_PINS) - 1;
const MAX_GPIO_EVENTS: usize = 256;
const SERIAL_BUF_CAP: usize = 4096;

#[derive(Clone, Copy)]
struct PinOwner {
    handle_id: u64,
    pid: i32,
    edge: u8,
    label: [u8; 24],
}

impl PinOwner {
    const EMPTY: Self = Self {
        handle_id: 0,
        pid: 0,
        edge: 0,
        label: [0; 24],
    };
}

struct GpioManager {
    gpio: Gpio<RawMmio, RawSpin>,
    owners: SpinLock<[PinOwner; GPIO_HEADER_PINS]>,
    handles: SpinLock<Vec<(u64, Weak<GpioHandleInner>)>>,
    next_id: AtomicU64,
}

static GPIO_MGR: Once<GpioManager> = Once::new();
static I2C1: Once<SleepLock<BscI2c<RawMmio>>> = Once::new();
static SPI0: Once<SleepLock<Spi0<RawMmio>>> = Once::new();
static PWM0: Once<SleepLock<Pwm0<RawMmio, RawMmio>>> = Once::new();
static AUX_UART: Once<AuxSerialState> = Once::new();

struct AuxSerialState {
    uart: SpinLock<MiniUart<RawMmio>>,
    rx: SpinLock<VecDeque<u8>>,
    wait: WaitQueue,
}

fn mmio(phys: u64) -> RawMmio {
    // SAFETY: every board peripheral base is verified inside `board::current().device_regions`.
    unsafe { RawMmio::new(phys_to_virt(phys)) }
}

fn decode_function(raw: u32) -> Result<Function> {
    match raw {
        GPIO_FUNC_INPUT => Ok(Function::Input),
        GPIO_FUNC_OUTPUT => Ok(Function::Output),
        GPIO_FUNC_ALT0 => Ok(Function::Alt0),
        GPIO_FUNC_ALT1 => Ok(Function::Alt1),
        GPIO_FUNC_ALT2 => Ok(Function::Alt2),
        GPIO_FUNC_ALT3 => Ok(Function::Alt3),
        GPIO_FUNC_ALT4 => Ok(Function::Alt4),
        GPIO_FUNC_ALT5 => Ok(Function::Alt5),
        _ => Err(Errno::EINVAL),
    }
}

fn decode_pull(raw: u32) -> Result<Pull> {
    match raw {
        GPIO_PULL_NONE => Ok(Pull::None),
        GPIO_PULL_UP => Ok(Pull::Up),
        GPIO_PULL_DOWN => Ok(Pull::Down),
        _ => Err(Errno::EINVAL),
    }
}

fn decode_edge(raw: u32) -> Result<Edge> {
    match raw {
        GPIO_EDGE_NONE => Ok(Edge::None),
        GPIO_EDGE_RISING => Ok(Edge::Rising),
        GPIO_EDGE_FALLING => Ok(Edge::Falling),
        GPIO_EDGE_BOTH => Ok(Edge::Both),
        _ => Err(Errno::EINVAL),
    }
}

fn check_header_pin(pin: u32) -> Result<usize> {
    if (pin as usize) < GPIO_HEADER_PINS {
        Ok(pin as usize)
    } else {
        Err(Errno::EINVAL)
    }
}

fn current_pid() -> i32 {
    user::current().map_or(0, |p| p.pid)
}

fn check_pins_unclaimed(pins: &[u32]) -> Result<()> {
    let Some(mgr) = GPIO_MGR.get() else {
        return Err(Errno::ENODEV);
    };
    let owners = mgr.owners.lock();
    for &p in pins {
        if let Some(o) = owners.get(p as usize)
            && o.handle_id != 0
        {
            return Err(Errno::EBUSY);
        }
    }
    Ok(())
}

/// Initializes `/dev/gpio`, `/dev/i2c1`, `/dev/spi0`, `/dev/pwm0`, and `/dev/ttyS1`.
pub fn init() -> Result<()> {
    let desc = board::current();
    let perm = Perm::owned(0o660, 0, GID_GPIO);

    GPIO_MGR.set(GpioManager {
        gpio: Gpio::with_pull_mode(mmio(desc.gpio_phys), desc.gpio_pull_mode.into()),
        owners: SpinLock::new([PinOwner::EMPTY; GPIO_HEADER_PINS]),
        handles: SpinLock::new(Vec::new()),
        next_id: AtomicU64::new(1),
    });

    // Register BCM GPIO bank 0 IRQ (covers GPIO 0..=27).
    irq::register(desc.gpio_irqs[0], 0, on_gpio_irq);

    I2C1.set(SleepLock::new(BscI2c::new(
        mmio(desc.i2c1_phys),
        150_000_000,
    )));
    SPI0.set(SleepLock::new(Spi0::new(mmio(desc.spi0_phys), 250_000_000)));
    PWM0.set(SleepLock::new(Pwm0::new(
        mmio(desc.pwm0_phys),
        mmio(desc.cm_phys),
        54_000_000,
    )));

    super::add("gpio", perm, |_| Ok(Arc::new(GpioHandle::open()?)))?;
    super::add("i2c1", perm, |_| Ok(Arc::new(I2c1Handle)))?;
    super::add("spi0", perm, |_| Ok(Arc::new(Spi0Handle)))?;
    super::add("pwm0", perm, |_| Ok(Arc::new(Pwm0Handle)))?;

    if let Some(uart1_phys) = desc.uart1_phys {
        // AUX base is 0x40 bytes before the mini UART block (`0xFE21_5000`).
        let aux_base = uart1_phys.saturating_sub(0x40);
        AUX_UART.set(AuxSerialState {
            uart: SpinLock::new(MiniUart::new(mmio(aux_base), 500_000_000)),
            rx: SpinLock::new(VecDeque::with_capacity(SERIAL_BUF_CAP)),
            wait: WaitQueue::new(),
        });
        if let Some(aux_irq) = desc.uart1_irq {
            irq::register(aux_irq, 0, on_aux_uart_irq);
        }
        super::add("ttyS1", perm, |_| Ok(Arc::new(AuxSerialHandle)))?;
    }

    info!("pins: /dev/gpio (0..27), /dev/i2c1, /dev/spi0, /dev/pwm0, /dev/ttyS1 ready");
    Ok(())
}

fn on_gpio_irq() {
    let Some(mgr) = GPIO_MGR.get() else { return };
    let pending = mgr.gpio.take_events_bank0(HEADER_MASK);
    if pending == 0 {
        return;
    }
    let levels = mgr.gpio.read_bank0();
    dispatch_gpio_events(mgr, pending, levels);
}

fn dispatch_gpio_events(mgr: &GpioManager, pending_mask: u32, levels: u32) {
    let ts = now_ns();
    // Collect (handle_id, GpioEvent) under owners lock without holding it across handle locks.
    let mut batch: [(u64, GpioEvent); GPIO_HEADER_PINS] =
        [(0, GpioEvent::default()); GPIO_HEADER_PINS];
    let mut count = 0usize;
    {
        let owners = mgr.owners.lock();
        let mut bits = pending_mask & HEADER_MASK;
        while bits != 0 {
            let pin = bits.trailing_zeros();
            bits &= bits - 1;
            let owner = owners[pin as usize];
            if owner.handle_id != 0 && owner.edge != 0 {
                let edge = if (levels >> pin) & 1 != 0 {
                    GPIO_EDGE_RISING
                } else {
                    GPIO_EDGE_FALLING
                };
                batch[count] = (
                    owner.handle_id,
                    GpioEvent {
                        timestamp_ns: ts,
                        pin,
                        edge,
                    },
                );
                count += 1;
            }
        }
    }
    if count == 0 {
        return;
    }
    let handles = mgr.handles.lock();
    for &(hid, ev) in &batch[..count] {
        if let Some((_, weak)) = handles.iter().find(|(id, _)| *id == hid)
            && let Some(inner) = weak.upgrade()
        {
            inner.push_event(ev);
        }
    }
}

fn on_aux_uart_irq() {
    let Some(st) = AUX_UART.get() else { return };
    let mut got = false;
    {
        let uart = st.uart.lock();
        let mut rx = st.rx.lock();
        for _ in 0..64 {
            let Some(b) = uart.try_recv() else { break };
            if rx.len() < SERIAL_BUF_CAP {
                rx.push_back(b);
                got = true;
            }
        }
    }
    if got {
        st.wait.wake_one();
    }
}

struct GpioHandleInner {
    id: u64,
    owned_mask: AtomicU32,
    events: SpinLock<VecDeque<GpioEvent>>,
    wait: WaitQueue,
}

impl GpioHandleInner {
    fn push_event(&self, ev: GpioEvent) {
        {
            let mut q = self.events.lock();
            if q.len() >= MAX_GPIO_EVENTS {
                let _ = q.pop_front();
            }
            q.push_back(ev);
        }
        self.wait.wake_one();
    }
}

struct GpioHandle {
    inner: Arc<GpioHandleInner>,
}

impl GpioHandle {
    fn open() -> Result<Self> {
        let mgr = GPIO_MGR.get().ok_or(Errno::ENODEV)?;
        let id = mgr.next_id.fetch_add(1, Ordering::Relaxed);
        let inner = Arc::new(GpioHandleInner {
            id,
            owned_mask: AtomicU32::new(0),
            events: SpinLock::new(VecDeque::new()),
            wait: WaitQueue::new(),
        });
        {
            let mut list = mgr.handles.lock();
            list.retain(|(_, w)| w.strong_count() > 0);
            list.push((id, Arc::downgrade(&inner)));
        }
        Ok(Self { inner })
    }

    fn claim_pin(&self, pin: u32, label: [u8; 24]) -> Result<()> {
        let idx = check_header_pin(pin)?;
        let mgr = GPIO_MGR.get().ok_or(Errno::ENODEV)?;
        let mut owners = mgr.owners.lock();
        let slot = &mut owners[idx];
        if slot.handle_id != 0 && slot.handle_id != self.inner.id {
            return Err(Errno::EBUSY);
        }
        slot.handle_id = self.inner.id;
        slot.pid = current_pid();
        slot.label = label;
        self.inner
            .owned_mask
            .fetch_or(1u32 << pin, Ordering::AcqRel);
        Ok(())
    }

    fn release_pin(&self, pin: u32) -> Result<()> {
        let idx = check_header_pin(pin)?;
        let mgr = GPIO_MGR.get().ok_or(Errno::ENODEV)?;
        {
            let mut owners = mgr.owners.lock();
            let slot = &mut owners[idx];
            if slot.handle_id != self.inner.id {
                return Err(Errno::EPERM);
            }
            *slot = PinOwner::EMPTY;
        }
        self.inner
            .owned_mask
            .fetch_and(!(1u32 << pin), Ordering::AcqRel);
        let _ = mgr.gpio.disable_edge_detect(pin);
        let _ = mgr.gpio.set_function(pin, Function::Input);
        Ok(())
    }

    fn configure_pin(&self, cfg: GpioConfig) -> Result<()> {
        let idx = check_header_pin(cfg.pin)?;
        let func = decode_function(cfg.function)?;
        let pull = decode_pull(cfg.pull)?;
        let edge = decode_edge(cfg.edge)?;
        let mgr = GPIO_MGR.get().ok_or(Errno::ENODEV)?;
        {
            let mut owners = mgr.owners.lock();
            if owners[idx].handle_id != self.inner.id {
                return Err(Errno::EPERM);
            }
            owners[idx].edge = edge as u8;
        }
        if func == Function::Output {
            let _ = mgr.gpio.write(cfg.pin, cfg.initial_level != 0);
        }
        mgr.gpio.set_function(cfg.pin, func).map_err(Errno::from)?;
        mgr.gpio.set_pull(cfg.pin, pull).map_err(Errno::from)?;
        mgr.gpio
            .set_edge_detect(cfg.pin, edge)
            .map_err(Errno::from)?;
        Ok(())
    }

    fn read_pin(&self, pin: u32) -> Result<usize> {
        let _ = check_header_pin(pin)?;
        let mgr = GPIO_MGR.get().ok_or(Errno::ENODEV)?;
        Ok(usize::from(mgr.gpio.read(pin).map_err(Errno::from)?))
    }

    fn write_pin(&self, pin: u32, high: bool) -> Result<()> {
        let idx = check_header_pin(pin)?;
        let mgr = GPIO_MGR.get().ok_or(Errno::ENODEV)?;
        {
            let owners = mgr.owners.lock();
            if owners[idx].handle_id != self.inner.id {
                return Err(Errno::EPERM);
            }
        }
        mgr.gpio.write(pin, high).map_err(Errno::from)
    }

    fn snapshot_all(&self) -> Result<[GpioPinInfo; GPIO_HEADER_PINS]> {
        let mgr = GPIO_MGR.get().ok_or(Errno::ENODEV)?;
        let owners = *mgr.owners.lock();
        let levels = mgr.gpio.read_bank0();
        let mut out = [GpioPinInfo::default(); GPIO_HEADER_PINS];
        for (i, slot) in out.iter_mut().enumerate() {
            let pin = i as u32;
            let func = mgr.gpio.function(pin).unwrap_or(Function::Input) as u8;
            let pull = mgr.gpio.pull(pin).unwrap_or(Pull::None) as u8;
            let level = ((levels >> pin) & 1) as u8;
            *slot = GpioPinInfo {
                pin: i as u8,
                function: func,
                pull,
                level,
                edge: owners[i].edge,
                _pad: [0; 3],
                owner_pid: owners[i].pid,
                owner_label: owners[i].label,
            };
        }
        Ok(out)
    }
}

impl Drop for GpioHandle {
    fn drop(&mut self) {
        let Some(mgr) = GPIO_MGR.get() else { return };
        let mask = self.inner.owned_mask.swap(0, Ordering::AcqRel);
        if mask != 0 {
            let mut released = 0u32;
            {
                let mut owners = mgr.owners.lock();
                for (pin, slot) in owners.iter_mut().enumerate() {
                    if slot.handle_id == self.inner.id {
                        *slot = PinOwner::EMPTY;
                        released |= 1u32 << pin;
                    }
                }
            }
            let mut bits = released;
            while bits != 0 {
                let pin = bits.trailing_zeros();
                bits &= bits - 1;
                let _ = mgr.gpio.disable_edge_detect(pin);
                let _ = mgr.gpio.set_function(pin, Function::Input);
            }
        }
        mgr.handles.lock().retain(|(id, _)| *id != self.inner.id);
    }
}

impl File for GpioHandle {
    fn stat(&self) -> Result<Stat> {
        Ok(Stat {
            kind: FileType::CharDev,
            mode: 0o660,
            gid: GID_GPIO,
            nlink: 1,
            ..Stat::default()
        })
    }

    fn read(&self, _at: &mut u64, buf: &mut [u8], how: Sleep) -> Result<usize> {
        let ev_size = size_of::<GpioEvent>();
        if buf.len() < ev_size {
            return Err(Errno::EINVAL);
        }
        let max_events = buf.len() / ev_size;
        let mut taken = Vec::new();
        self.inner.wait.wait_io(how, || {
            let mut q = self.inner.events.lock();
            if q.is_empty() {
                return None;
            }
            while taken.len() < max_events {
                let Some(ev) = q.pop_front() else { break };
                taken.push(ev);
            }
            Some(())
        })?;
        for (i, ev) in taken.iter().enumerate() {
            // SAFETY: `GpioEvent` is `#[repr(C)]` with no padding holes.
            let bytes = unsafe {
                core::slice::from_raw_parts((ev as *const GpioEvent).cast::<u8>(), ev_size)
            };
            buf[i * ev_size..(i + 1) * ev_size].copy_from_slice(bytes);
        }
        Ok(taken.len() * ev_size)
    }

    fn ioctl(
        &self,
        request: usize,
        argument: usize,
        space: &AddressSpace,
        _flags: u32,
    ) -> Result<usize> {
        match request {
            IOCTL_GPIO_GET_ALL => {
                let all = self.snapshot_all()?;
                space.put(argument, &all)?;
                Ok(0)
            }
            IOCTL_GPIO_CLAIM => {
                let req: GpioClaim = space.get(argument)?;
                self.claim_pin(req.pin, req.label)?;
                Ok(0)
            }
            IOCTL_GPIO_RELEASE => {
                self.release_pin(argument as u32)?;
                Ok(0)
            }
            IOCTL_GPIO_CONFIG => {
                let cfg: GpioConfig = space.get(argument)?;
                self.configure_pin(cfg)?;
                Ok(0)
            }
            IOCTL_GPIO_READ => self.read_pin(argument as u32),
            IOCTL_GPIO_WRITE => {
                let wr: GpioWrite = space.get(argument)?;
                self.write_pin(wr.pin, wr.level != 0)?;
                Ok(0)
            }
            _ => Err(Errno::ENOTTY),
        }
    }

    fn poll(&self) -> u16 {
        if self.inner.events.lock().is_empty() {
            0
        } else {
            POLLIN
        }
    }

    fn queues(&self) -> [Option<&WaitQueue>; 3] {
        [Some(&self.inner.wait), None, None]
    }
}

struct I2c1Handle;

impl File for I2c1Handle {
    fn stat(&self) -> Result<Stat> {
        Ok(Stat {
            kind: FileType::CharDev,
            mode: 0o660,
            gid: GID_GPIO,
            nlink: 1,
            ..Stat::default()
        })
    }

    fn ioctl(
        &self,
        request: usize,
        argument: usize,
        space: &AddressSpace,
        _flags: u32,
    ) -> Result<usize> {
        let bus = I2C1.get().ok_or(Errno::ENODEV)?;
        match request {
            IOCTL_I2C_SET_SPEED => {
                let hz = u32::try_from(argument).map_err(|_| Errno::EINVAL)?;
                bus.lock().set_speed(hz).map_err(Errno::from)?;
                Ok(0)
            }
            IOCTL_I2C_TRANSFER => {
                let xfer: I2cTransfer = space.get(argument)?;
                let tx_len = xfer.tx_len as usize;
                let rx_len = xfer.rx_len as usize;
                if tx_len > I2C_MAX_LEN || rx_len > I2C_MAX_LEN || (tx_len == 0 && rx_len == 0) {
                    return Err(Errno::EINVAL);
                }
                check_pins_unclaimed(&[2, 3])?;
                let mut tx = vec![0u8; tx_len];
                if tx_len > 0 {
                    space.read(xfer.tx_ptr as usize, &mut tx)?;
                }
                let mut rx = vec![0u8; rx_len];
                if let Some(mgr) = GPIO_MGR.get() {
                    let _ = mgr.gpio.set_function(2, Function::Alt0);
                    let _ = mgr.gpio.set_function(3, Function::Alt0);
                    let _ = mgr.gpio.set_pull(2, Pull::Up);
                    let _ = mgr.gpio.set_pull(3, Pull::Up);
                }
                bus.lock()
                    .transfer(xfer.addr, &tx, &mut rx)
                    .map_err(Errno::from)?;
                if rx_len > 0 {
                    space.write(xfer.rx_ptr as usize, &rx)?;
                }
                Ok(rx_len)
            }
            _ => Err(Errno::ENOTTY),
        }
    }
}

struct Spi0Handle;

impl File for Spi0Handle {
    fn stat(&self) -> Result<Stat> {
        Ok(Stat {
            kind: FileType::CharDev,
            mode: 0o660,
            gid: GID_GPIO,
            nlink: 1,
            ..Stat::default()
        })
    }

    fn ioctl(
        &self,
        request: usize,
        argument: usize,
        space: &AddressSpace,
        _flags: u32,
    ) -> Result<usize> {
        let spi = SPI0.get().ok_or(Errno::ENODEV)?;
        match request {
            IOCTL_SPI_CONFIG => {
                let cfg: SpiConfig = space.get(argument)?;
                if cfg.bits_per_word != 0 && cfg.bits_per_word != 8 {
                    return Err(Errno::EINVAL);
                }
                spi.lock()
                    .configure(Spi0Config {
                        speed_hz: cfg.speed_hz,
                        mode: cfg.mode,
                        cs: cfg.cs,
                    })
                    .map_err(Errno::from)?;
                Ok(0)
            }
            IOCTL_SPI_TRANSFER => {
                let xfer: SpiTransfer = space.get(argument)?;
                let len = xfer.len as usize;
                if len == 0 || len > SPI_MAX_LEN {
                    return Err(Errno::EINVAL);
                }
                check_pins_unclaimed(&[7, 8, 9, 10, 11])?;
                let tx = if xfer.tx_ptr != 0 {
                    let mut buf = vec![0u8; len];
                    space.read(xfer.tx_ptr as usize, &mut buf)?;
                    Some(buf)
                } else {
                    None
                };
                let mut rx = if xfer.rx_ptr != 0 {
                    Some(vec![0u8; len])
                } else {
                    None
                };
                if let Some(mgr) = GPIO_MGR.get() {
                    for p in [7, 8, 9, 10, 11] {
                        let _ = mgr.gpio.set_function(p, Function::Alt0);
                    }
                }
                spi.lock()
                    .transfer(tx.as_deref(), rx.as_deref_mut(), len)
                    .map_err(Errno::from)?;
                if let Some(rx_buf) = rx {
                    space.write(xfer.rx_ptr as usize, &rx_buf)?;
                }
                Ok(len)
            }
            _ => Err(Errno::ENOTTY),
        }
    }
}

struct Pwm0Handle;

impl File for Pwm0Handle {
    fn stat(&self) -> Result<Stat> {
        Ok(Stat {
            kind: FileType::CharDev,
            mode: 0o660,
            gid: GID_GPIO,
            nlink: 1,
            ..Stat::default()
        })
    }

    fn ioctl(
        &self,
        request: usize,
        argument: usize,
        space: &AddressSpace,
        _flags: u32,
    ) -> Result<usize> {
        let pwm = PWM0.get().ok_or(Errno::ENODEV)?;
        match request {
            IOCTL_PWM_CONFIG => {
                let cfg: PwmConfig = space.get(argument)?;
                if cfg.channel >= PWM_CHANNELS {
                    return Err(Errno::EINVAL);
                }
                pwm.lock()
                    .configure(cfg.channel, cfg.enabled != 0, cfg.period_ns, cfg.duty_ns)
                    .map_err(Errno::from)?;
                Ok(0)
            }
            IOCTL_PWM_STATUS => {
                let mut cfg: PwmConfig = space.get(argument)?;
                let st = pwm.lock().status(cfg.channel).map_err(Errno::from)?;
                cfg.enabled = u32::from(st.enabled);
                cfg.period_ns = st.period_ns;
                cfg.duty_ns = st.duty_ns;
                space.put(argument, &cfg)?;
                Ok(0)
            }
            _ => Err(Errno::ENOTTY),
        }
    }
}

struct AuxSerialHandle;

impl File for AuxSerialHandle {
    fn stat(&self) -> Result<Stat> {
        Ok(Stat {
            kind: FileType::CharDev,
            mode: 0o660,
            gid: GID_GPIO,
            nlink: 1,
            ..Stat::default()
        })
    }

    fn read(&self, _at: &mut u64, buf: &mut [u8], how: Sleep) -> Result<usize> {
        let st = AUX_UART.get().ok_or(Errno::ENODEV)?;
        if buf.is_empty() {
            return Ok(0);
        }
        st.wait.wait_io(how, || {
            let mut rx = st.rx.lock();
            let n = rx.len().min(buf.len());
            if n == 0 {
                return None;
            }
            for (dst, src) in buf.iter_mut().zip(rx.drain(..n)) {
                *dst = src;
            }
            Some(n)
        })
    }

    fn write(&self, _at: &mut u64, buf: &[u8], _how: Sleep) -> Result<usize> {
        let st = AUX_UART.get().ok_or(Errno::ENODEV)?;
        let uart = st.uart.lock();
        let mut sent = 0usize;
        for &b in buf {
            let mut tries = 0u32;
            while !uart.try_send(b) {
                tries += 1;
                if tries > 100_000 {
                    return if sent > 0 {
                        Ok(sent)
                    } else {
                        Err(Errno::ETIMEDOUT)
                    };
                }
                core::hint::spin_loop();
            }
            sent += 1;
        }
        Ok(sent)
    }

    fn ioctl(
        &self,
        request: usize,
        argument: usize,
        space: &AddressSpace,
        _flags: u32,
    ) -> Result<usize> {
        let st = AUX_UART.get().ok_or(Errno::ENODEV)?;
        match request {
            IOCTL_SERIAL_CONFIG => {
                let cfg: SerialConfig = space.get(argument)?;
                if cfg.parity != 0 || (cfg.stop_bits != 0 && cfg.stop_bits != 1) {
                    return Err(Errno::EINVAL);
                }
                let bits = if cfg.data_bits == 0 { 8 } else { cfg.data_bits };
                let mut uart = st.uart.lock();
                uart.configure(cfg.baud, bits).map_err(Errno::from)?;
                uart.enable_rx_irq(true);
                Ok(0)
            }
            _ => Err(Errno::ENOTTY),
        }
    }

    fn poll(&self) -> u16 {
        let Some(st) = AUX_UART.get() else { return 0 };
        let mut ev = POLLOUT;
        if !st.rx.lock().is_empty() {
            ev |= POLLIN;
        }
        ev
    }

    fn queues(&self) -> [Option<&WaitQueue>; 3] {
        match AUX_UART.get() {
            Some(st) => [Some(&st.wait), None, None],
            None => [None, None, None],
        }
    }
}

/// Selftest verifying header GPIO 0..27 bounds, single-owner enforcement, drop release,
/// edge event ring delivery, bus conflict detection, and bounded realtime scheduling.
pub(crate) fn selftest_pins_and_rt() {
    // Ensure manager is initialized when running under `selftest` before `start_programs`.
    if GPIO_MGR.get().is_none() {
        let desc = board::current();
        GPIO_MGR.set(GpioManager {
            gpio: Gpio::with_pull_mode(mmio(desc.gpio_phys), desc.gpio_pull_mode.into()),
            owners: SpinLock::new([PinOwner::EMPTY; GPIO_HEADER_PINS]),
            handles: SpinLock::new(Vec::new()),
            next_id: AtomicU64::new(1),
        });
    }
    let mgr = GPIO_MGR.get().expect("gpio mgr");

    let h1 = GpioHandle::open().expect("open h1");
    let h2 = GpioHandle::open().expect("open h2");

    // 1. Pins >= 28 must always be rejected with EINVAL.
    for forbidden in [28u32, 29, 42, 53, 57, 100] {
        assert_eq!(h1.claim_pin(forbidden, [0; 24]), Err(Errno::EINVAL));
        assert_eq!(h1.read_pin(forbidden), Err(Errno::EINVAL));
    }

    // 2. Exclusive ownership: h1 claims GPIO 17, h2 gets EBUSY, bus conflict check catches GPIO 2.
    let mut label = [0u8; 24];
    label[..4].copy_from_slice(b"test");
    h1.claim_pin(17, label).expect("claim 17");
    assert_eq!(h2.claim_pin(17, [0; 24]), Err(Errno::EBUSY));
    assert_eq!(h2.write_pin(17, true), Err(Errno::EPERM));
    assert_eq!(h2.release_pin(17), Err(Errno::EPERM));

    h1.claim_pin(2, label).expect("claim 2");
    assert_eq!(check_pins_unclaimed(&[2, 3]), Err(Errno::EBUSY));

    // 3. Configure pin 17 as input with rising edge detect, inject event, verify poll + read.
    h1.configure_pin(GpioConfig {
        pin: 17,
        function: GPIO_FUNC_INPUT,
        pull: GPIO_PULL_UP,
        edge: GPIO_EDGE_RISING,
        initial_level: 0,
    })
    .expect("config 17");
    assert_eq!(h1.poll(), 0);
    dispatch_gpio_events(mgr, 1u32 << 17, 1u32 << 17);
    assert_eq!(h1.poll(), POLLIN);
    let mut buf = [0u8; size_of::<GpioEvent>()];
    let mut off = 0u64;
    let n = h1.read(&mut off, &mut buf, Sleep::NOT).expect("read event");
    assert_eq!(n, size_of::<GpioEvent>());
    // SAFETY: `buf` is exact size of `GpioEvent`.
    let ev: GpioEvent = unsafe { core::ptr::read_unaligned(buf.as_ptr().cast()) };
    assert_eq!(ev.pin, 17);
    assert_eq!(ev.edge, GPIO_EDGE_RISING);
    assert_eq!(h1.poll(), 0);

    // 4. Snapshot reports owner label and pin count = 28.
    let snap = h1.snapshot_all().expect("snapshot");
    assert_eq!(snap.len(), 28);
    assert_eq!(&snap[17].owner_label[..4], b"test");

    // 5. Dropping h1 automatically releases pins 17 and 2 so h2 can claim them.
    drop(h1);
    assert!(check_pins_unclaimed(&[2, 3]).is_ok());
    h2.claim_pin(17, [0; 24]).expect("h2 claim after h1 drop");
    drop(h2);

    // 6. Bounded user realtime scheduling throttles once budget is consumed and restores on fair.
    let done = Arc::new(core::sync::atomic::AtomicBool::new(false));
    let done_c = done.clone();
    let worker = crate::sched::spawn("[rt-test]", crate::sched::Class::Fair, move || {
        // 2 ms budget per 20 ms period; spin 6 ms so budget is exceeded and thread throttles.
        let end = now_ns() + 6_000_000;
        while now_ns() < end {
            core::hint::spin_loop();
        }
        done_c.store(true, Ordering::Release);
    })
    .expect("spawn rt-test");
    crate::sched::set_user_sched(&worker, true, 2_000_000, 20_000_000);
    let (is_rt, _, _, budget) = crate::sched::user_sched_state(&worker);
    assert!(is_rt && budget == 2_000_000);
    let deadline = now_ns() + 2_000_000_000;
    while !done.load(Ordering::Acquire) && now_ns() < deadline {
        crate::sched::sleep_ns(1_000_000);
    }
    assert!(done.load(Ordering::Acquire), "rt-test worker timed out");
    let (_, throttled, used, _) = crate::sched::user_sched_state(&worker);
    assert!(
        throttled || used >= 2_000_000,
        "expected bounded RT worker to account >= 2 ms budget (throttled={throttled}, used={used})"
    );
    crate::sched::set_user_sched(&worker, false, 0, 0);
    let (is_rt_after, _, _, _) = crate::sched::user_sched_state(&worker);
    assert!(!is_rt_after);
}
