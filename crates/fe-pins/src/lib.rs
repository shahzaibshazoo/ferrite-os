//! Userspace Raspberry Pi 40-pin header and bus library (`fe-pins`).
//!
//! Wraps `/dev/gpio`, `/dev/i2c1`, `/dev/spi0`, `/dev/pwm0`, and `/dev/ttyS1`
//! behind [`PinTransport`] so applications and CLI tools work on live Ferrite
//! hardware and under deterministic host tests via [`MockPinTransport`].
#![no_std]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::fmt;
use fe_abi::Errno;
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
use fe_ulib::fs::{File, OpenOptions};
use fe_ulib::io::Read;
use fe_ulib::poll::AsFd;
use fe_ulib::process::ioctl_raw;

/// Physical role of one pin on the 40-pin Raspberry Pi header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderPinKind {
    Power3V3,
    Power5V,
    Ground,
    /// BCM GPIO 0..=27 (GPIO 0 and 1 are also HAT ID EEPROM lines).
    Gpio(u8),
}

/// Static description of one pin on the 40-pin Raspberry Pi header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeaderPin {
    /// Physical header pin number (`1..=40`).
    pub physical: u8,
    pub kind: HeaderPinKind,
    /// Primary short label (e.g. `"3V3"`, `"GND"`, `"GPIO17"`).
    pub name: &'static str,
    /// Primary alternate/bus role (e.g. `"SDA1"`, `"TXD0"`, `"PWM0"`), or `""`.
    pub alt0: &'static str,
}

/// All 40 pins of the Raspberry Pi Model B+ / 3B+ / 4B header in physical order (`1..=40`).
pub const HEADER_PINS: [HeaderPin; 40] = [
    HeaderPin {
        physical: 1,
        kind: HeaderPinKind::Power3V3,
        name: "3V3",
        alt0: "PWR",
    },
    HeaderPin {
        physical: 2,
        kind: HeaderPinKind::Power5V,
        name: "5V",
        alt0: "PWR",
    },
    HeaderPin {
        physical: 3,
        kind: HeaderPinKind::Gpio(2),
        name: "GPIO2",
        alt0: "SDA1",
    },
    HeaderPin {
        physical: 4,
        kind: HeaderPinKind::Power5V,
        name: "5V",
        alt0: "PWR",
    },
    HeaderPin {
        physical: 5,
        kind: HeaderPinKind::Gpio(3),
        name: "GPIO3",
        alt0: "SCL1",
    },
    HeaderPin {
        physical: 6,
        kind: HeaderPinKind::Ground,
        name: "GND",
        alt0: "",
    },
    HeaderPin {
        physical: 7,
        kind: HeaderPinKind::Gpio(4),
        name: "GPIO4",
        alt0: "GPCLK0",
    },
    HeaderPin {
        physical: 8,
        kind: HeaderPinKind::Gpio(14),
        name: "GPIO14",
        alt0: "TXD0",
    },
    HeaderPin {
        physical: 9,
        kind: HeaderPinKind::Ground,
        name: "GND",
        alt0: "",
    },
    HeaderPin {
        physical: 10,
        kind: HeaderPinKind::Gpio(15),
        name: "GPIO15",
        alt0: "RXD0",
    },
    HeaderPin {
        physical: 11,
        kind: HeaderPinKind::Gpio(17),
        name: "GPIO17",
        alt0: "",
    },
    HeaderPin {
        physical: 12,
        kind: HeaderPinKind::Gpio(18),
        name: "GPIO18",
        alt0: "PCM_CLK",
    },
    HeaderPin {
        physical: 13,
        kind: HeaderPinKind::Gpio(27),
        name: "GPIO27",
        alt0: "",
    },
    HeaderPin {
        physical: 14,
        kind: HeaderPinKind::Ground,
        name: "GND",
        alt0: "",
    },
    HeaderPin {
        physical: 15,
        kind: HeaderPinKind::Gpio(22),
        name: "GPIO22",
        alt0: "",
    },
    HeaderPin {
        physical: 16,
        kind: HeaderPinKind::Gpio(23),
        name: "GPIO23",
        alt0: "",
    },
    HeaderPin {
        physical: 17,
        kind: HeaderPinKind::Power3V3,
        name: "3V3",
        alt0: "PWR",
    },
    HeaderPin {
        physical: 18,
        kind: HeaderPinKind::Gpio(24),
        name: "GPIO24",
        alt0: "",
    },
    HeaderPin {
        physical: 19,
        kind: HeaderPinKind::Gpio(10),
        name: "GPIO10",
        alt0: "MOSI",
    },
    HeaderPin {
        physical: 20,
        kind: HeaderPinKind::Ground,
        name: "GND",
        alt0: "",
    },
    HeaderPin {
        physical: 21,
        kind: HeaderPinKind::Gpio(9),
        name: "GPIO9",
        alt0: "MISO",
    },
    HeaderPin {
        physical: 22,
        kind: HeaderPinKind::Gpio(25),
        name: "GPIO25",
        alt0: "",
    },
    HeaderPin {
        physical: 23,
        kind: HeaderPinKind::Gpio(11),
        name: "GPIO11",
        alt0: "SCLK",
    },
    HeaderPin {
        physical: 24,
        kind: HeaderPinKind::Gpio(8),
        name: "GPIO8",
        alt0: "CE0",
    },
    HeaderPin {
        physical: 25,
        kind: HeaderPinKind::Ground,
        name: "GND",
        alt0: "",
    },
    HeaderPin {
        physical: 26,
        kind: HeaderPinKind::Gpio(7),
        name: "GPIO7",
        alt0: "CE1",
    },
    HeaderPin {
        physical: 27,
        kind: HeaderPinKind::Gpio(0),
        name: "GPIO0",
        alt0: "ID_SD",
    },
    HeaderPin {
        physical: 28,
        kind: HeaderPinKind::Gpio(1),
        name: "GPIO1",
        alt0: "ID_SC",
    },
    HeaderPin {
        physical: 29,
        kind: HeaderPinKind::Gpio(5),
        name: "GPIO5",
        alt0: "",
    },
    HeaderPin {
        physical: 30,
        kind: HeaderPinKind::Ground,
        name: "GND",
        alt0: "",
    },
    HeaderPin {
        physical: 31,
        kind: HeaderPinKind::Gpio(6),
        name: "GPIO6",
        alt0: "",
    },
    HeaderPin {
        physical: 32,
        kind: HeaderPinKind::Gpio(12),
        name: "GPIO12",
        alt0: "PWM0",
    },
    HeaderPin {
        physical: 33,
        kind: HeaderPinKind::Gpio(13),
        name: "GPIO13",
        alt0: "PWM1",
    },
    HeaderPin {
        physical: 34,
        kind: HeaderPinKind::Ground,
        name: "GND",
        alt0: "",
    },
    HeaderPin {
        physical: 35,
        kind: HeaderPinKind::Gpio(19),
        name: "GPIO19",
        alt0: "PCM_FS",
    },
    HeaderPin {
        physical: 36,
        kind: HeaderPinKind::Gpio(16),
        name: "GPIO16",
        alt0: "",
    },
    HeaderPin {
        physical: 37,
        kind: HeaderPinKind::Gpio(26),
        name: "GPIO26",
        alt0: "",
    },
    HeaderPin {
        physical: 38,
        kind: HeaderPinKind::Gpio(20),
        name: "GPIO20",
        alt0: "PCM_DIN",
    },
    HeaderPin {
        physical: 39,
        kind: HeaderPinKind::Ground,
        name: "GND",
        alt0: "",
    },
    HeaderPin {
        physical: 40,
        kind: HeaderPinKind::Gpio(21),
        name: "GPIO21",
        alt0: "PCM_DOUT",
    },
];

/// Look up a physical header pin (`1..=40`).
pub fn header_pin(physical: u8) -> Option<&'static HeaderPin> {
    if (1..=40).contains(&physical) {
        Some(&HEADER_PINS[(physical - 1) as usize])
    } else {
        None
    }
}

/// Find the physical header pin (`1..=40`) carrying BCM GPIO `bcm` (`0..=27`).
pub fn gpio_to_header_pin(bcm: u8) -> Option<u8> {
    if usize::from(bcm) >= GPIO_HEADER_PINS {
        return None;
    }
    HEADER_PINS
        .iter()
        .find(|p| p.kind == HeaderPinKind::Gpio(bcm))
        .map(|p| p.physical)
}

/// Parse a pin specifier: `"17"`, `"gpio17"`, `"GPIO17"`, or physical `"pin11"` / `"p11"`.
/// Returns the BCM GPIO number (`0..=27`).
pub fn parse_pin_spec(spec: &str) -> Result<u8, Errno> {
    let s = spec.trim();
    if s.is_empty() {
        return Err(Errno::EINVAL);
    }
    let lower: String = s.chars().map(|c| c.to_ascii_lowercase()).collect();
    if let Some(rest) = lower
        .strip_prefix("pin")
        .or_else(|| lower.strip_prefix('p'))
    {
        let phys: u8 = rest.parse().map_err(|_| Errno::EINVAL)?;
        match header_pin(phys).map(|p| p.kind) {
            Some(HeaderPinKind::Gpio(bcm)) => Ok(bcm),
            _ => Err(Errno::EINVAL),
        }
    } else {
        let num_str = lower.strip_prefix("gpio").unwrap_or(&lower);
        let bcm: u8 = num_str.parse().map_err(|_| Errno::EINVAL)?;
        if usize::from(bcm) < GPIO_HEADER_PINS {
            Ok(bcm)
        } else {
            Err(Errno::EINVAL)
        }
    }
}

/// Human-readable name for a `GPIO_FUNC_*` code.
pub fn func_name(func: u32) -> &'static str {
    match func {
        GPIO_FUNC_INPUT => "IN",
        GPIO_FUNC_OUTPUT => "OUT",
        GPIO_FUNC_ALT0 => "ALT0",
        GPIO_FUNC_ALT1 => "ALT1",
        GPIO_FUNC_ALT2 => "ALT2",
        GPIO_FUNC_ALT3 => "ALT3",
        GPIO_FUNC_ALT4 => "ALT4",
        GPIO_FUNC_ALT5 => "ALT5",
        _ => "?",
    }
}

/// Parse a GPIO function name (`in`, `out`, `alt0`..`alt5`).
pub fn parse_func(s: &str) -> Result<u32, Errno> {
    match s.trim().to_ascii_lowercase().as_str() {
        "in" | "input" => Ok(GPIO_FUNC_INPUT),
        "out" | "output" => Ok(GPIO_FUNC_OUTPUT),
        "alt0" => Ok(GPIO_FUNC_ALT0),
        "alt1" => Ok(GPIO_FUNC_ALT1),
        "alt2" => Ok(GPIO_FUNC_ALT2),
        "alt3" => Ok(GPIO_FUNC_ALT3),
        "alt4" => Ok(GPIO_FUNC_ALT4),
        "alt5" => Ok(GPIO_FUNC_ALT5),
        _ => Err(Errno::EINVAL),
    }
}

/// Human-readable name for a `GPIO_PULL_*` code.
pub fn pull_name(pull: u32) -> &'static str {
    match pull {
        GPIO_PULL_NONE => "none",
        GPIO_PULL_UP => "up",
        GPIO_PULL_DOWN => "down",
        _ => "?",
    }
}

/// Parse a pull resistor mode (`none`, `off`, `up`, `down`).
pub fn parse_pull(s: &str) -> Result<u32, Errno> {
    match s.trim().to_ascii_lowercase().as_str() {
        "none" | "off" | "float" => Ok(GPIO_PULL_NONE),
        "up" | "pullup" => Ok(GPIO_PULL_UP),
        "down" | "pulldown" => Ok(GPIO_PULL_DOWN),
        _ => Err(Errno::EINVAL),
    }
}

/// Human-readable name for a `GPIO_EDGE_*` code.
pub fn edge_name(edge: u32) -> &'static str {
    match edge {
        GPIO_EDGE_NONE => "none",
        GPIO_EDGE_RISING => "rising",
        GPIO_EDGE_FALLING => "falling",
        GPIO_EDGE_BOTH => "both",
        _ => "?",
    }
}

/// Parse an edge detection mode (`none`, `rising`, `falling`, `both`).
pub fn parse_edge(s: &str) -> Result<u32, Errno> {
    match s.trim().to_ascii_lowercase().as_str() {
        "none" | "off" => Ok(GPIO_EDGE_NONE),
        "rising" | "rise" => Ok(GPIO_EDGE_RISING),
        "falling" | "fall" => Ok(GPIO_EDGE_FALLING),
        "both" => Ok(GPIO_EDGE_BOTH),
        _ => Err(Errno::EINVAL),
    }
}

/// Extract the UTF-8 owner label from a [`GpioPinInfo`].
pub fn owner_label_str(info: &GpioPinInfo) -> &str {
    let end = info
        .owner_label
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(info.owner_label.len());
    core::str::from_utf8(&info.owner_label[..end]).unwrap_or("")
}

/// Pack a short UTF-8 owner label into a 24-byte zero-padded buffer.
pub fn pack_label(label: &str) -> [u8; 24] {
    let mut buf = [0u8; 24];
    let bytes = label.as_bytes();
    let n = bytes.len().min(buf.len());
    buf[..n].copy_from_slice(&bytes[..n]);
    buf
}

/// Convert frequency in Hz and duty percentage (`0.0..=100.0`) into a [`PwmConfig`].
pub fn pwm_config_from_freq_duty(
    channel: u32,
    freq_hz: u32,
    duty_pct: f32,
) -> Result<PwmConfig, Errno> {
    if channel >= PWM_CHANNELS || freq_hz == 0 || freq_hz > 1_000_000 {
        return Err(Errno::EINVAL);
    }
    if !(0.0..=100.0).contains(&duty_pct) || duty_pct.is_nan() {
        return Err(Errno::EINVAL);
    }
    let period_ns = 1_000_000_000u64 / u64::from(freq_hz);
    if !(1_000..=1_000_000_000).contains(&period_ns) {
        return Err(Errno::EINVAL);
    }
    let duty_ns = ((period_ns as f64) * (f64::from(duty_pct) / 100.0) + 0.5) as u64;
    let duty_ns = duty_ns.min(period_ns);
    Ok(PwmConfig {
        channel,
        enabled: 1,
        period_ns,
        duty_ns,
    })
}

/// Error type returned by [`PinTransport`] operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinError(pub Errno);

impl From<Errno> for PinError {
    fn from(e: Errno) -> Self {
        Self(e)
    }
}

impl fmt::Display for PinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Hardware or mock transport backing all pin and bus operations.
pub trait PinTransport {
    fn gpio_snapshot(&self) -> Result<[GpioPinInfo; GPIO_HEADER_PINS], PinError>;
    fn gpio_claim(&self, pin: u8, label: &str) -> Result<(), PinError>;
    fn gpio_release(&self, pin: u8) -> Result<(), PinError>;
    fn gpio_configure(&self, cfg: GpioConfig) -> Result<(), PinError>;
    fn gpio_read(&self, pin: u8) -> Result<bool, PinError>;
    fn gpio_write(&self, pin: u8, high: bool) -> Result<(), PinError>;
    fn gpio_read_event(&self) -> Result<GpioEvent, PinError>;

    fn i2c_set_speed(&self, hz: u32) -> Result<(), PinError>;
    fn i2c_transfer(&self, addr: u8, tx: &[u8], rx: &mut [u8]) -> Result<(), PinError>;

    fn spi_configure(&self, cfg: SpiConfig) -> Result<(), PinError>;
    fn spi_transfer(&self, tx: &[u8], rx: &mut [u8]) -> Result<(), PinError>;

    fn pwm_configure(&self, cfg: PwmConfig) -> Result<(), PinError>;
    fn pwm_status(&self, channel: u32) -> Result<PwmConfig, PinError>;

    fn serial_configure(&self, cfg: SerialConfig) -> Result<(), PinError>;
}

/// Scan standard 7-bit I2C addresses (`0x03..=0x77`) and return responding devices.
pub fn i2c_scan(transport: &dyn PinTransport) -> Result<Vec<u8>, PinError> {
    let mut found = Vec::new();
    let mut probe = [0u8; 1];
    for addr in 0x03u8..=0x77 {
        match transport.i2c_transfer(addr, &[], &mut probe) {
            Ok(()) => found.push(addr),
            Err(PinError(Errno::ENODEV)) | Err(PinError(Errno::EIO)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(found)
}

/// Live Ferrite OS transport backed by `/dev/gpio`, `/dev/i2c1`, `/dev/spi0`, `/dev/pwm0`, `/dev/ttyS1`.
///
/// Keeps `/dev/gpio` open for the lifetime of the transport so claimed pins remain
/// owned until explicitly released or dropped.
pub struct DeviceTransport {
    gpio_fd: RefCell<Option<File>>,
}

impl DeviceTransport {
    pub fn new() -> Self {
        Self {
            gpio_fd: RefCell::new(None),
        }
    }

    fn with_gpio_fd<T>(&self, f: impl FnOnce(&File) -> Result<T, PinError>) -> Result<T, PinError> {
        let mut slot = self.gpio_fd.borrow_mut();
        if slot.is_none() {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/gpio")
                .map_err(PinError)?;
            *slot = Some(file);
        }
        f(slot.as_ref().unwrap())
    }

    fn open_dev(path: &str) -> Result<File, PinError> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(PinError)
    }
}

impl Default for DeviceTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl PinTransport for DeviceTransport {
    fn gpio_snapshot(&self) -> Result<[GpioPinInfo; GPIO_HEADER_PINS], PinError> {
        self.with_gpio_fd(|f| {
            let mut infos = [GpioPinInfo::default(); GPIO_HEADER_PINS];
            // SAFETY: infos matches kernel ABI layout for IOCTL_GPIO_GET_ALL.
            unsafe {
                ioctl_raw(
                    f.as_raw_fd(),
                    IOCTL_GPIO_GET_ALL,
                    infos.as_mut_ptr() as usize,
                )
            }
            .map_err(PinError)?;
            Ok(infos)
        })
    }

    fn gpio_claim(&self, pin: u8, label: &str) -> Result<(), PinError> {
        if usize::from(pin) >= GPIO_HEADER_PINS {
            return Err(PinError(Errno::EINVAL));
        }
        self.with_gpio_fd(|f| {
            let req = GpioClaim {
                pin: u32::from(pin),
                flags: 0,
                label: pack_label(label),
            };
            // SAFETY: req matches kernel ABI layout for IOCTL_GPIO_CLAIM.
            unsafe {
                ioctl_raw(
                    f.as_raw_fd(),
                    IOCTL_GPIO_CLAIM,
                    (&req as *const GpioClaim) as usize,
                )
            }
            .map_err(PinError)?;
            Ok(())
        })
    }

    fn gpio_release(&self, pin: u8) -> Result<(), PinError> {
        if usize::from(pin) >= GPIO_HEADER_PINS {
            return Err(PinError(Errno::EINVAL));
        }
        self.with_gpio_fd(|f| {
            // SAFETY: pin number passed by value per IOCTL_GPIO_RELEASE.
            unsafe { ioctl_raw(f.as_raw_fd(), IOCTL_GPIO_RELEASE, usize::from(pin)) }
                .map_err(PinError)?;
            Ok(())
        })
    }

    fn gpio_configure(&self, cfg: GpioConfig) -> Result<(), PinError> {
        if (cfg.pin as usize) >= GPIO_HEADER_PINS {
            return Err(PinError(Errno::EINVAL));
        }
        self.with_gpio_fd(|f| {
            // SAFETY: cfg matches kernel ABI layout for IOCTL_GPIO_CONFIG.
            unsafe {
                ioctl_raw(
                    f.as_raw_fd(),
                    IOCTL_GPIO_CONFIG,
                    (&cfg as *const GpioConfig) as usize,
                )
            }
            .map_err(PinError)?;
            Ok(())
        })
    }

    fn gpio_read(&self, pin: u8) -> Result<bool, PinError> {
        if usize::from(pin) >= GPIO_HEADER_PINS {
            return Err(PinError(Errno::EINVAL));
        }
        self.with_gpio_fd(|f| {
            // SAFETY: pin number passed by value per IOCTL_GPIO_READ.
            let v = unsafe { ioctl_raw(f.as_raw_fd(), IOCTL_GPIO_READ, usize::from(pin)) }
                .map_err(PinError)?;
            Ok(v != 0)
        })
    }

    fn gpio_write(&self, pin: u8, high: bool) -> Result<(), PinError> {
        if usize::from(pin) >= GPIO_HEADER_PINS {
            return Err(PinError(Errno::EINVAL));
        }
        self.with_gpio_fd(|f| {
            let req = GpioWrite {
                pin: u32::from(pin),
                level: u32::from(high),
            };
            // SAFETY: req matches kernel ABI layout for IOCTL_GPIO_WRITE.
            unsafe {
                ioctl_raw(
                    f.as_raw_fd(),
                    IOCTL_GPIO_WRITE,
                    (&req as *const GpioWrite) as usize,
                )
            }
            .map_err(PinError)?;
            Ok(())
        })
    }

    fn gpio_read_event(&self) -> Result<GpioEvent, PinError> {
        let mut slot = self.gpio_fd.borrow_mut();
        if slot.is_none() {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/gpio")
                .map_err(PinError)?;
            *slot = Some(file);
        }
        let file = slot.as_mut().unwrap();
        let mut raw = [0u8; core::mem::size_of::<GpioEvent>()];
        let n = file.read(&mut raw).map_err(PinError)?;
        if n < raw.len() {
            return Err(PinError(Errno::EIO));
        }
        // SAFETY: GpioEvent is repr(C) with explicit fields and no padding invariants.
        let ev = unsafe { core::ptr::read_unaligned(raw.as_ptr() as *const GpioEvent) };
        Ok(ev)
    }

    fn i2c_set_speed(&self, hz: u32) -> Result<(), PinError> {
        let f = Self::open_dev("/dev/i2c1")?;
        // SAFETY: hz passed by value per IOCTL_I2C_SET_SPEED.
        unsafe { ioctl_raw(f.as_raw_fd(), IOCTL_I2C_SET_SPEED, hz as usize) }.map_err(PinError)?;
        Ok(())
    }

    fn i2c_transfer(&self, addr: u8, tx: &[u8], rx: &mut [u8]) -> Result<(), PinError> {
        if !(0x03..=0x77).contains(&addr) || tx.len() > I2C_MAX_LEN || rx.len() > I2C_MAX_LEN {
            return Err(PinError(Errno::EINVAL));
        }
        let f = Self::open_dev("/dev/i2c1")?;
        let mut req = I2cTransfer {
            addr: u16::from(addr),
            flags: 0,
            tx_len: tx.len() as u32,
            rx_len: rx.len() as u32,
            _pad: 0,
            tx_ptr: if tx.is_empty() { 0 } else { tx.as_ptr() as u64 },
            rx_ptr: if rx.is_empty() {
                0
            } else {
                rx.as_mut_ptr() as u64
            },
        };
        // SAFETY: req and referenced buffers stay alive for the duration of the ioctl.
        unsafe {
            ioctl_raw(
                f.as_raw_fd(),
                IOCTL_I2C_TRANSFER,
                (&mut req as *mut I2cTransfer) as usize,
            )
        }
        .map_err(PinError)?;
        Ok(())
    }

    fn spi_configure(&self, cfg: SpiConfig) -> Result<(), PinError> {
        let f = Self::open_dev("/dev/spi0")?;
        // SAFETY: cfg matches kernel ABI layout for IOCTL_SPI_CONFIG.
        unsafe {
            ioctl_raw(
                f.as_raw_fd(),
                IOCTL_SPI_CONFIG,
                (&cfg as *const SpiConfig) as usize,
            )
        }
        .map_err(PinError)?;
        Ok(())
    }

    fn spi_transfer(&self, tx: &[u8], rx: &mut [u8]) -> Result<(), PinError> {
        let len = tx.len().max(rx.len());
        if len == 0 || len > SPI_MAX_LEN {
            return Err(PinError(Errno::EINVAL));
        }
        if !tx.is_empty() && !rx.is_empty() && tx.len() != rx.len() {
            return Err(PinError(Errno::EINVAL));
        }
        let f = Self::open_dev("/dev/spi0")?;
        let mut req = SpiTransfer {
            tx_ptr: if tx.is_empty() { 0 } else { tx.as_ptr() as u64 },
            rx_ptr: if rx.is_empty() {
                0
            } else {
                rx.as_mut_ptr() as u64
            },
            len: len as u32,
            flags: 0,
        };
        // SAFETY: req and buffers remain valid for the duration of the ioctl.
        unsafe {
            ioctl_raw(
                f.as_raw_fd(),
                IOCTL_SPI_TRANSFER,
                (&mut req as *mut SpiTransfer) as usize,
            )
        }
        .map_err(PinError)?;
        Ok(())
    }

    fn pwm_configure(&self, cfg: PwmConfig) -> Result<(), PinError> {
        let f = Self::open_dev("/dev/pwm0")?;
        // SAFETY: cfg matches kernel ABI layout for IOCTL_PWM_CONFIG.
        unsafe {
            ioctl_raw(
                f.as_raw_fd(),
                IOCTL_PWM_CONFIG,
                (&cfg as *const PwmConfig) as usize,
            )
        }
        .map_err(PinError)?;
        Ok(())
    }

    fn pwm_status(&self, channel: u32) -> Result<PwmConfig, PinError> {
        if channel >= PWM_CHANNELS {
            return Err(PinError(Errno::EINVAL));
        }
        let f = Self::open_dev("/dev/pwm0")?;
        let mut cfg = PwmConfig {
            channel,
            ..PwmConfig::default()
        };
        // SAFETY: cfg matches kernel ABI layout for IOCTL_PWM_STATUS.
        unsafe {
            ioctl_raw(
                f.as_raw_fd(),
                IOCTL_PWM_STATUS,
                (&mut cfg as *mut PwmConfig) as usize,
            )
        }
        .map_err(PinError)?;
        Ok(cfg)
    }

    fn serial_configure(&self, cfg: SerialConfig) -> Result<(), PinError> {
        let f = Self::open_dev("/dev/ttyS1")?;
        // SAFETY: cfg matches kernel ABI layout for IOCTL_SERIAL_CONFIG.
        unsafe {
            ioctl_raw(
                f.as_raw_fd(),
                IOCTL_SERIAL_CONFIG,
                (&cfg as *const SerialConfig) as usize,
            )
        }
        .map_err(PinError)?;
        Ok(())
    }
}

/// Deterministic in-memory mock transport for host unit and UI tests.
pub struct MockPinTransport {
    state: RefCell<MockState>,
}

struct MockState {
    caller_pid: i32,
    pins: [GpioPinInfo; GPIO_HEADER_PINS],
    events: Vec<GpioEvent>,
    i2c_speed_hz: u32,
    i2c_devices: Vec<(u8, Vec<u8>)>,
    i2c_tx_log: Vec<(u8, Vec<u8>)>,
    spi_cfg: SpiConfig,
    spi_xor_mask: u8,
    pwm: [PwmConfig; 2],
    serial: SerialConfig,
}

impl MockPinTransport {
    pub fn new() -> Self {
        let mut pins = [GpioPinInfo::default(); GPIO_HEADER_PINS];
        for (i, p) in pins.iter_mut().enumerate() {
            p.pin = i as u8;
            p.function = GPIO_FUNC_INPUT as u8;
        }
        Self {
            state: RefCell::new(MockState {
                caller_pid: 42,
                pins,
                events: Vec::new(),
                i2c_speed_hz: 100_000,
                i2c_devices: Vec::new(),
                i2c_tx_log: Vec::new(),
                spi_cfg: SpiConfig {
                    speed_hz: 1_000_000,
                    mode: 0,
                    cs: 0,
                    bits_per_word: 8,
                    _pad: 0,
                    flags: 0,
                    _reserved: 0,
                },
                spi_xor_mask: 0x00,
                pwm: [
                    PwmConfig {
                        channel: 0,
                        ..PwmConfig::default()
                    },
                    PwmConfig {
                        channel: 1,
                        ..PwmConfig::default()
                    },
                ],
                serial: SerialConfig {
                    baud: 115_200,
                    data_bits: 8,
                    parity: 0,
                    stop_bits: 1,
                    _pad: 0,
                    flags: 0,
                    _reserved: 0,
                },
            }),
        }
    }

    pub fn set_foreign_owner(&self, pin: u8, pid: i32, label: &str) {
        let mut st = self.state.borrow_mut();
        if let Some(p) = st.pins.get_mut(usize::from(pin)) {
            p.owner_pid = pid;
            p.owner_label = pack_label(label);
        }
    }

    pub fn set_input_level(&self, pin: u8, high: bool) {
        let mut st = self.state.borrow_mut();
        if let Some(p) = st.pins.get_mut(usize::from(pin)) {
            p.level = u8::from(high);
        }
    }

    pub fn push_event(&self, ev: GpioEvent) {
        self.state.borrow_mut().events.push(ev);
    }

    pub fn add_i2c_device(&self, addr: u8, response: &[u8]) {
        self.state
            .borrow_mut()
            .i2c_devices
            .push((addr, response.to_vec()));
    }

    pub fn i2c_tx_log(&self) -> Vec<(u8, Vec<u8>)> {
        self.state.borrow().i2c_tx_log.clone()
    }

    pub fn set_spi_xor_mask(&self, mask: u8) {
        self.state.borrow_mut().spi_xor_mask = mask;
    }

    pub fn i2c_speed_hz(&self) -> u32 {
        self.state.borrow().i2c_speed_hz
    }

    pub fn spi_config(&self) -> SpiConfig {
        self.state.borrow().spi_cfg
    }
}

impl Default for MockPinTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl PinTransport for MockPinTransport {
    fn gpio_snapshot(&self) -> Result<[GpioPinInfo; GPIO_HEADER_PINS], PinError> {
        Ok(self.state.borrow().pins)
    }

    fn gpio_claim(&self, pin: u8, label: &str) -> Result<(), PinError> {
        if usize::from(pin) >= GPIO_HEADER_PINS {
            return Err(PinError(Errno::EINVAL));
        }
        let mut st = self.state.borrow_mut();
        let pid = st.caller_pid;
        let info = &mut st.pins[usize::from(pin)];
        if info.owner_pid != 0 && info.owner_pid != pid {
            return Err(PinError(Errno::EBUSY));
        }
        info.owner_pid = pid;
        info.owner_label = pack_label(label);
        Ok(())
    }

    fn gpio_release(&self, pin: u8) -> Result<(), PinError> {
        if usize::from(pin) >= GPIO_HEADER_PINS {
            return Err(PinError(Errno::EINVAL));
        }
        let mut st = self.state.borrow_mut();
        let pid = st.caller_pid;
        let info = &mut st.pins[usize::from(pin)];
        if info.owner_pid != pid {
            return Err(PinError(Errno::EPERM));
        }
        info.owner_pid = 0;
        info.owner_label = [0; 24];
        info.function = GPIO_FUNC_INPUT as u8;
        info.edge = GPIO_EDGE_NONE as u8;
        Ok(())
    }

    fn gpio_configure(&self, cfg: GpioConfig) -> Result<(), PinError> {
        if (cfg.pin as usize) >= GPIO_HEADER_PINS {
            return Err(PinError(Errno::EINVAL));
        }
        if cfg.function > 7 || cfg.pull > GPIO_PULL_DOWN || cfg.edge > GPIO_EDGE_BOTH {
            return Err(PinError(Errno::EINVAL));
        }
        let mut st = self.state.borrow_mut();
        let pid = st.caller_pid;
        let info = &mut st.pins[cfg.pin as usize];
        if info.owner_pid != pid {
            return Err(PinError(Errno::EPERM));
        }
        info.function = cfg.function as u8;
        info.pull = cfg.pull as u8;
        info.edge = cfg.edge as u8;
        if cfg.function == GPIO_FUNC_OUTPUT {
            info.level = u8::from(cfg.initial_level != 0);
        }
        Ok(())
    }

    fn gpio_read(&self, pin: u8) -> Result<bool, PinError> {
        if usize::from(pin) >= GPIO_HEADER_PINS {
            return Err(PinError(Errno::EINVAL));
        }
        Ok(self.state.borrow().pins[usize::from(pin)].level != 0)
    }

    fn gpio_write(&self, pin: u8, high: bool) -> Result<(), PinError> {
        if usize::from(pin) >= GPIO_HEADER_PINS {
            return Err(PinError(Errno::EINVAL));
        }
        let mut st = self.state.borrow_mut();
        let pid = st.caller_pid;
        let info = &mut st.pins[usize::from(pin)];
        if info.owner_pid != pid {
            return Err(PinError(Errno::EPERM));
        }
        if u32::from(info.function) != GPIO_FUNC_OUTPUT {
            return Err(PinError(Errno::EINVAL));
        }
        info.level = u8::from(high);
        Ok(())
    }

    fn gpio_read_event(&self) -> Result<GpioEvent, PinError> {
        let mut st = self.state.borrow_mut();
        if st.events.is_empty() {
            return Err(PinError(Errno::EAGAIN));
        }
        Ok(st.events.remove(0))
    }

    fn i2c_set_speed(&self, hz: u32) -> Result<(), PinError> {
        if !(10_000..=400_000).contains(&hz) {
            return Err(PinError(Errno::EINVAL));
        }
        self.state.borrow_mut().i2c_speed_hz = hz;
        Ok(())
    }

    fn i2c_transfer(&self, addr: u8, tx: &[u8], rx: &mut [u8]) -> Result<(), PinError> {
        if !(0x03..=0x77).contains(&addr) || tx.len() > I2C_MAX_LEN || rx.len() > I2C_MAX_LEN {
            return Err(PinError(Errno::EINVAL));
        }
        let mut st = self.state.borrow_mut();
        let reply = st
            .i2c_devices
            .iter()
            .find(|(a, _)| *a == addr)
            .map(|(_, data)| data.clone())
            .ok_or(PinError(Errno::ENODEV))?;
        if !tx.is_empty() {
            st.i2c_tx_log.push((addr, tx.to_vec()));
        }
        for (i, b) in rx.iter_mut().enumerate() {
            *b = reply.get(i).copied().unwrap_or(0);
        }
        Ok(())
    }

    fn spi_configure(&self, cfg: SpiConfig) -> Result<(), PinError> {
        if !(10_000..=32_000_000).contains(&cfg.speed_hz)
            || cfg.mode > 3
            || cfg.cs > 1
            || cfg.bits_per_word != 8
        {
            return Err(PinError(Errno::EINVAL));
        }
        self.state.borrow_mut().spi_cfg = cfg;
        Ok(())
    }

    fn spi_transfer(&self, tx: &[u8], rx: &mut [u8]) -> Result<(), PinError> {
        let len = tx.len().max(rx.len());
        if len == 0 || len > SPI_MAX_LEN {
            return Err(PinError(Errno::EINVAL));
        }
        if !tx.is_empty() && !rx.is_empty() && tx.len() != rx.len() {
            return Err(PinError(Errno::EINVAL));
        }
        let mask = self.state.borrow().spi_xor_mask;
        for (i, dst) in rx.iter_mut().enumerate() {
            let src = tx.get(i).copied().unwrap_or(0);
            *dst = src ^ mask;
        }
        Ok(())
    }

    fn pwm_configure(&self, cfg: PwmConfig) -> Result<(), PinError> {
        if cfg.channel >= PWM_CHANNELS {
            return Err(PinError(Errno::EINVAL));
        }
        if cfg.enabled != 0
            && (!(1_000..=1_000_000_000).contains(&cfg.period_ns) || cfg.duty_ns > cfg.period_ns)
        {
            return Err(PinError(Errno::EINVAL));
        }
        self.state.borrow_mut().pwm[cfg.channel as usize] = cfg;
        Ok(())
    }

    fn pwm_status(&self, channel: u32) -> Result<PwmConfig, PinError> {
        if channel >= PWM_CHANNELS {
            return Err(PinError(Errno::EINVAL));
        }
        Ok(self.state.borrow().pwm[channel as usize])
    }

    fn serial_configure(&self, cfg: SerialConfig) -> Result<(), PinError> {
        if !(300..=921_600).contains(&cfg.baud)
            || (cfg.data_bits != 7 && cfg.data_bits != 8)
            || cfg.parity != 0
            || cfg.stop_bits != 1
        {
            return Err(PinError(Errno::EINVAL));
        }
        self.state.borrow_mut().serial = cfg;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_table_covers_all_40_pins_and_28_gpios() {
        let mut seen_gpio = [false; GPIO_HEADER_PINS];
        for (idx, pin) in HEADER_PINS.iter().enumerate() {
            assert_eq!(pin.physical as usize, idx + 1);
            if let HeaderPinKind::Gpio(bcm) = pin.kind {
                assert!(!seen_gpio[usize::from(bcm)], "duplicate GPIO {bcm}");
                seen_gpio[usize::from(bcm)] = true;
                assert_eq!(gpio_to_header_pin(bcm), Some(pin.physical));
            }
        }
        assert!(seen_gpio.iter().all(|&s| s));
        assert_eq!(gpio_to_header_pin(28), None);
        assert_eq!(header_pin(0), None);
        assert_eq!(header_pin(41), None);
    }

    #[test]
    fn pin_spec_parsing_handles_bcm_and_physical_pins() {
        assert_eq!(parse_pin_spec("17"), Ok(17));
        assert_eq!(parse_pin_spec("GPIO17"), Ok(17));
        assert_eq!(parse_pin_spec("pin11"), Ok(17));
        assert_eq!(parse_pin_spec("p3"), Ok(2));
        assert_eq!(parse_pin_spec("28"), Err(Errno::EINVAL));
        assert_eq!(parse_pin_spec("pin1"), Err(Errno::EINVAL)); // 3V3
        assert_eq!(parse_pin_spec("pin6"), Err(Errno::EINVAL)); // GND
    }

    #[test]
    fn mock_gpio_ownership_and_io() {
        let mock = MockPinTransport::new();
        mock.set_foreign_owner(4, 99, "sensor");
        assert_eq!(mock.gpio_claim(4, "me"), Err(PinError(Errno::EBUSY)));
        assert_eq!(mock.gpio_claim(28, "bad"), Err(PinError(Errno::EINVAL)));

        mock.gpio_claim(17, "led").unwrap();
        mock.gpio_configure(GpioConfig {
            pin: 17,
            function: GPIO_FUNC_OUTPUT,
            pull: GPIO_PULL_NONE,
            edge: GPIO_EDGE_NONE,
            initial_level: 1,
        })
        .unwrap();
        assert!(mock.gpio_read(17).unwrap());
        mock.gpio_write(17, false).unwrap();
        assert!(!mock.gpio_read(17).unwrap());

        let snap = mock.gpio_snapshot().unwrap();
        assert_eq!(owner_label_str(&snap[17]), "led");
        assert_eq!(snap[17].owner_pid, 42);

        mock.gpio_release(17).unwrap();
        let snap2 = mock.gpio_snapshot().unwrap();
        assert_eq!(snap2[17].owner_pid, 0);
        assert_eq!(u32::from(snap2[17].function), GPIO_FUNC_INPUT);
    }

    #[test]
    fn mock_i2c_spi_pwm_and_events() {
        let mock = MockPinTransport::new();
        mock.add_i2c_device(0x48, &[0x12, 0x34]);
        mock.add_i2c_device(0x68, &[0xAA]);
        mock.i2c_set_speed(400_000).unwrap();
        assert_eq!(i2c_scan(&mock).unwrap(), alloc::vec![0x48, 0x68]);

        let mut rx = [0u8; 2];
        mock.i2c_transfer(0x48, &[0x00], &mut rx).unwrap();
        assert_eq!(rx, [0x12, 0x34]);
        assert_eq!(mock.i2c_tx_log(), alloc::vec![(0x48, alloc::vec![0x00])]);

        mock.set_spi_xor_mask(0x55);
        mock.spi_configure(SpiConfig {
            speed_hz: 8_000_000,
            mode: 1,
            cs: 0,
            bits_per_word: 8,
            _pad: 0,
            flags: 0,
            _reserved: 0,
        })
        .unwrap();
        let mut spi_rx = [0u8; 3];
        mock.spi_transfer(&[0x10, 0x20, 0x30], &mut spi_rx).unwrap();
        assert_eq!(spi_rx, [0x45, 0x75, 0x65]);

        let cfg = pwm_config_from_freq_duty(0, 50, 7.5).unwrap();
        assert_eq!(cfg.period_ns, 20_000_000);
        assert_eq!(cfg.duty_ns, 1_500_000);
        mock.pwm_configure(cfg).unwrap();
        assert_eq!(mock.pwm_status(0).unwrap(), cfg);

        mock.push_event(GpioEvent {
            timestamp_ns: 123_456,
            pin: 17,
            edge: GPIO_EDGE_RISING,
        });
        assert_eq!(mock.gpio_read_event().unwrap().pin, 17);
    }
}
