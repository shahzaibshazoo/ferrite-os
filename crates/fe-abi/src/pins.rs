//! Contract for `/dev/gpio`, `/dev/i2c1`, `/dev/spi0`, `/dev/pwm0`, and `/dev/ttyS1`.
//!
//! Only GPIO 0 to 27 (the 40-pin Raspberry Pi header) are exposed to userspace.
//! Every struct is `#[repr(C)]` with explicit padding and no hidden holes.

/// Number of user-accessible GPIO lines (GPIO 0..=27 on the 40-pin header).
pub const GPIO_HEADER_PINS: usize = 28;

// GPIO function codes (matching BCM2711/BCM2837 FSEL 3-bit hardware encoding).
pub const GPIO_FUNC_INPUT: u32 = 0b000;
pub const GPIO_FUNC_OUTPUT: u32 = 0b001;
pub const GPIO_FUNC_ALT0: u32 = 0b100;
pub const GPIO_FUNC_ALT1: u32 = 0b101;
pub const GPIO_FUNC_ALT2: u32 = 0b110;
pub const GPIO_FUNC_ALT3: u32 = 0b111;
pub const GPIO_FUNC_ALT4: u32 = 0b011;
pub const GPIO_FUNC_ALT5: u32 = 0b010;

// Internal pull resistor configuration.
pub const GPIO_PULL_NONE: u32 = 0;
pub const GPIO_PULL_UP: u32 = 1;
pub const GPIO_PULL_DOWN: u32 = 2;

// Edge interrupt detection flags.
pub const GPIO_EDGE_NONE: u32 = 0;
pub const GPIO_EDGE_RISING: u32 = 1;
pub const GPIO_EDGE_FALLING: u32 = 2;
pub const GPIO_EDGE_BOTH: u32 = 3;

// `/dev/gpio` IOCTL requests.
/// Argument: `*mut [GpioPinInfo; GPIO_HEADER_PINS]`. Snapshot of all 28 header pins.
pub const IOCTL_GPIO_GET_ALL: usize = 0x100;
/// Argument: `*const GpioClaim`. Claims exclusive ownership of one pin until release or close.
pub const IOCTL_GPIO_CLAIM: usize = 0x101;
/// Argument: pin number (`0..28`) passed by value. Releases ownership of a claimed pin.
pub const IOCTL_GPIO_RELEASE: usize = 0x102;
/// Argument: `*const GpioConfig`. Configures function, pull, edge detect, and output level.
pub const IOCTL_GPIO_CONFIG: usize = 0x103;
/// Argument: pin number (`0..28`) passed by value. Return value is 0 (low) or 1 (high).
pub const IOCTL_GPIO_READ: usize = 0x104;
/// Argument: `*const GpioWrite`. Drives a claimed output pin low (0) or high (1).
pub const IOCTL_GPIO_WRITE: usize = 0x105;

// `/dev/i2c1` IOCTL requests.
/// Argument: bus clock speed in Hz (`10_000..=400_000`) passed by value.
pub const IOCTL_I2C_SET_SPEED: usize = 0x200;
/// Argument: `*mut I2cTransfer`. Performs a write, read, or write-then-read transaction.
pub const IOCTL_I2C_TRANSFER: usize = 0x201;

/// Maximum single I2C TX or RX payload length in bytes.
pub const I2C_MAX_LEN: usize = 4096;

// `/dev/spi0` IOCTL requests.
/// Argument: `*const SpiConfig`. Configures SPI0 clock, mode, chip select, and word size.
pub const IOCTL_SPI_CONFIG: usize = 0x300;
/// Argument: `*mut SpiTransfer`. Performs a synchronous full-duplex SPI0 transfer.
pub const IOCTL_SPI_TRANSFER: usize = 0x301;

/// Maximum single SPI transfer length in bytes.
pub const SPI_MAX_LEN: usize = 65536;

// `/dev/pwm0` IOCTL requests.
/// Argument: `*const PwmConfig`. Configures PWM0 channel 0 or 1.
pub const IOCTL_PWM_CONFIG: usize = 0x400;
/// Argument: `*mut PwmConfig` (channel in input field). Reads back active PWM0 channel config.
pub const IOCTL_PWM_STATUS: usize = 0x401;

/// Number of hardware PWM0 channels exposed on the header.
pub const PWM_CHANNELS: u32 = 2;

// `/dev/ttyS1` IOCTL requests.
/// Argument: `*const SerialConfig`. Configures baud rate and framing on `/dev/ttyS1`.
pub const IOCTL_SERIAL_CONFIG: usize = 0x500;

/// Live status of one BCM header pin (GPIO 0..=27).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct GpioPinInfo {
    pub pin: u8,
    pub function: u8,
    pub pull: u8,
    pub level: u8,
    pub edge: u8,
    pub _pad: [u8; 3],
    /// PID holding the pin, or 0 if unclaimed.
    pub owner_pid: i32,
    /// UTF-8 zero-padded owner label set at claim time.
    pub owner_label: [u8; 24],
}

/// Request to claim exclusive ownership of a header GPIO pin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct GpioClaim {
    pub pin: u32,
    pub flags: u32,
    pub label: [u8; 24],
}

/// Configuration applied to a claimed header GPIO pin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct GpioConfig {
    pub pin: u32,
    pub function: u32,
    pub pull: u32,
    pub edge: u32,
    /// Initial output level when `function == GPIO_FUNC_OUTPUT` (0 = low, non-zero = high).
    pub initial_level: u32,
}

/// Output write request for a claimed GPIO pin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct GpioWrite {
    pub pin: u32,
    pub level: u32,
}

/// Edge event delivered by `read()` on `/dev/gpio`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct GpioEvent {
    /// Monotonic kernel timestamp in nanoseconds.
    pub timestamp_ns: u64,
    pub pin: u32,
    /// `GPIO_EDGE_RISING` or `GPIO_EDGE_FALLING`.
    pub edge: u32,
}

/// Single I2C transaction (write, read, or write followed by repeated-start read).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct I2cTransfer {
    /// 7-bit target address (`0x03..=0x77`).
    pub addr: u16,
    pub flags: u16,
    pub tx_len: u32,
    pub rx_len: u32,
    pub _pad: u32,
    pub tx_ptr: u64,
    pub rx_ptr: u64,
}

/// SPI0 bus configuration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct SpiConfig {
    /// Bus clock in Hz (`10_000..=32_000_000`).
    pub speed_hz: u32,
    /// SPI mode `0..=3` (bit 0 = CPHA, bit 1 = CPOL).
    pub mode: u8,
    /// Chip select line `0` (CE0) or `1` (CE1).
    pub cs: u8,
    /// Bits per word (currently `8`).
    pub bits_per_word: u8,
    pub _pad: u8,
    pub flags: u32,
    pub _reserved: u32,
}

/// Full-duplex SPI0 transfer descriptor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct SpiTransfer {
    /// Pointer to transmit buffer, or 0 to send zeroes.
    pub tx_ptr: u64,
    /// Pointer to receive buffer, or 0 to discard incoming bytes.
    pub rx_ptr: u64,
    pub len: u32,
    pub flags: u32,
}

/// Hardware PWM0 channel configuration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct PwmConfig {
    /// Channel index: `0` (GPIO 12/18) or `1` (GPIO 13/19).
    pub channel: u32,
    /// Non-zero to enable output, 0 to disable.
    pub enabled: u32,
    /// Period in nanoseconds (`1_000..=1_000_000_000`).
    pub period_ns: u64,
    /// Active duty cycle in nanoseconds (`0..=period_ns`).
    pub duty_ns: u64,
}

/// Auxiliary UART (`/dev/ttyS1`) configuration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct SerialConfig {
    /// Baud rate (`300..=921_600`, default `115_200`).
    pub baud: u32,
    /// Data bits (`7` or `8`, default `8`).
    pub data_bits: u8,
    /// Parity (`0` = none).
    pub parity: u8,
    /// Stop bits (`1`).
    pub stop_bits: u8,
    pub _pad: u8,
    pub flags: u32,
    pub _reserved: u32,
}
