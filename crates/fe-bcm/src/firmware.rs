//! Typed calls of the firmware property interface.
//!
//! Tag numbers and layouts: raspberrypi/firmware wiki "Mailbox property
//! interface". Tags the wiki does not describe (GPIO expander, throttling,
//! notify reboot, notify xHCI reset, power domains) have their numbers
//! confirmed against the Raspberry Pi Linux header raspberrypi-firmware.h and
//! FreeBSD sys/arm/broadcom/bcm2835.

use fe_hal::Mmio;

use crate::Error;
use crate::mailbox::{Mailbox, Spin, Tag};

/// Tag numbers, named as in the firmware wiki.
#[allow(missing_docs)]
pub mod tags {
    pub const FIRMWARE_REVISION: u32 = 0x0000_0001;
    pub const BOARD_MODEL: u32 = 0x0001_0001;
    pub const BOARD_REVISION: u32 = 0x0001_0002;
    pub const MAC_ADDRESS: u32 = 0x0001_0003;
    pub const BOARD_SERIAL: u32 = 0x0001_0004;
    pub const ARM_MEMORY: u32 = 0x0001_0005;
    pub const VC_MEMORY: u32 = 0x0001_0006;
    pub const GET_POWER_STATE: u32 = 0x0002_0001;
    pub const SET_POWER_STATE: u32 = 0x0002_8001;
    pub const GET_CLOCK_STATE: u32 = 0x0003_0001;
    pub const SET_CLOCK_STATE: u32 = 0x0003_8001;
    pub const GET_CLOCK_RATE: u32 = 0x0003_0002;
    pub const SET_CLOCK_RATE: u32 = 0x0003_8002;
    pub const GET_VOLTAGE: u32 = 0x0003_0003;
    pub const GET_MAX_CLOCK_RATE: u32 = 0x0003_0004;
    pub const GET_TEMPERATURE: u32 = 0x0003_0006;
    pub const GET_MIN_CLOCK_RATE: u32 = 0x0003_0007;
    pub const GET_MAX_TEMPERATURE: u32 = 0x0003_000A;
    pub const GET_EDID_BLOCK: u32 = 0x0003_0020;
    pub const GET_DOMAIN_STATE: u32 = 0x0003_0030;
    pub const SET_DOMAIN_STATE: u32 = 0x0003_8030;
    pub const GET_GPIO_STATE: u32 = 0x0003_0041;
    pub const SET_GPIO_STATE: u32 = 0x0003_8041;
    pub const GET_GPIO_CONFIG: u32 = 0x0003_0043;
    pub const SET_GPIO_CONFIG: u32 = 0x0003_8043;
    pub const GET_THROTTLED: u32 = 0x0003_0046;
    pub const GET_CLOCK_MEASURED: u32 = 0x0003_0047;
    pub const NOTIFY_REBOOT: u32 = 0x0003_0048;
    pub const NOTIFY_XHCI_RESET: u32 = 0x0003_0058;
    pub const FB_ALLOCATE: u32 = 0x0004_0001;
    pub const FB_BLANK: u32 = 0x0004_0002;
    pub const FB_GET_PHYSICAL_SIZE: u32 = 0x0004_0003;
    pub const FB_GET_PITCH: u32 = 0x0004_0008;
    pub const FB_GET_NUM_DISPLAYS: u32 = 0x0004_0013;
    pub const FB_RELEASE: u32 = 0x0004_8001;
    pub const FB_SET_PHYSICAL_SIZE: u32 = 0x0004_8003;
    pub const FB_SET_VIRTUAL_SIZE: u32 = 0x0004_8004;
    pub const FB_SET_DEPTH: u32 = 0x0004_8005;
    pub const FB_SET_PIXEL_ORDER: u32 = 0x0004_8006;
    pub const FB_SET_ALPHA_MODE: u32 = 0x0004_8007;
    pub const FB_SET_VIRTUAL_OFFSET: u32 = 0x0004_8009;
    pub const FB_SET_OVERSCAN: u32 = 0x0004_800A;
    pub const GET_COMMAND_LINE: u32 = 0x0005_0001;
}

/// Clock numbers of the firmware.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ClockId {
    /// The old EMMC controller.
    Emmc = 1,
    Uart = 2,
    Arm = 3,
    Core = 4,
    V3d = 5,
    H264 = 6,
    Isp = 7,
    Sdram = 8,
    Pixel = 9,
    Pwm = 10,
    Hevc = 11,
    /// The SD card controller of the board.
    Emmc2 = 12,
    M2mc = 13,
    PixelBvb = 14,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
/// Voltage rails for [`Firmware::voltage`].
pub enum VoltageId {
    Core = 1,
    SdramC = 2,
    SdramP = 3,
    SdramI = 4,
}

/// Devices for the power state calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum PowerDevice {
    SdCard = 0,
    Uart0 = 1,
    Uart1 = 2,
    UsbHcd = 3,
    I2c0 = 4,
    I2c1 = 5,
    I2c2 = 6,
    Spi = 7,
}

/// Pins behind the firmware GPIO expander. The firmware numbers them from 128.
/// Names from the device tree node "firmware/gpio" of the Pi 4.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum FwGpio {
    BtOn = 128,
    WlOn = 129,
    /// The red power LED. Active low: high turns it off.
    PwrLed = 130,
    GlobalReset = 131,
    VddSdIoSel = 132,
    CamGpio = 133,
    SdPwrOn = 134,
    /// Over current input of the SD card supply.
    SdOcN = 135,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
/// Set up of a pin behind the firmware GPIO expander.
pub struct GpioConfig {
    pub output: bool,
    /// The firmware inverts the level.
    pub active_low: bool,
    pub pull_enabled: bool,
    pub pull_up: bool,
}

/// Bits of the throttling state. The high ones stay set since boot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Throttled(pub u32);

impl Throttled {
    pub fn under_voltage(self) -> bool {
        self.0 & 1 != 0
    }
    pub fn frequency_capped(self) -> bool {
        self.0 & 2 != 0
    }
    pub fn throttled(self) -> bool {
        self.0 & 4 != 0
    }
    pub fn soft_temperature_limit(self) -> bool {
        self.0 & 8 != 0
    }
    pub fn under_voltage_occurred(self) -> bool {
        self.0 & (1 << 16) != 0
    }
    pub fn throttling_occurred(self) -> bool {
        self.0 & (1 << 18) != 0
    }
}

fn query<F: Firmware + ?Sized>(
    fw: &F,
    id: u32,
    value: &mut [u32],
    bytes: u32,
) -> Result<(), Error> {
    let mut tags = [Tag::new(id, value)];
    fw.exchange(&mut tags)?;
    tags[0].require(bytes)
}

/// The firmware puts 0 into the pin number when a GPIO call worked. The answer
/// bit of these tags is not reliable (FreeBSD bcm2835_mbox.c notes this).
fn gpio_query<F: Firmware + ?Sized>(fw: &F, id: u32, value: &mut [u32]) -> Result<(), Error> {
    let pin = value[0];
    let mut tags = [Tag::new(id, value)];
    fw.exchange(&mut tags)?;
    let response = tags[0].response;
    match tags[0].value[0] {
        0 => Ok(()),
        // Nothing was changed: the tag is not known.
        v if v == pin && matches!(response, None | Some(0)) => Err(Error::Unsupported),
        _ => Err(Error::Refused),
    }
}

/// Calls of the property interface. Implemented by [`Mailbox`], which sleeps,
/// and by [`Spin`], which only spins.
pub trait Firmware {
    /// Sends the tags in one message. Check each answer with [`Tag::require`].
    fn exchange(&self, tags: &mut [Tag<'_>]) -> Result<(), Error>;

    /// Waits the way this implementation waits.
    fn pause_us(&self, us: u64);

    /// A tag without arguments that answers one word.
    fn word(&self, id: u32) -> Result<u32, Error> {
        let mut v = [0];
        query(self, id, &mut v, 4)?;
        Ok(v[0])
    }

    /// Build number of the firmware.
    fn firmware_revision(&self) -> Result<u32, Error> {
        self.word(tags::FIRMWARE_REVISION)
    }

    /// Always 0 on the board, the revision says more.
    fn board_model(&self) -> Result<u32, Error> {
        self.word(tags::BOARD_MODEL)
    }

    /// Revision code, decode it with [`BoardRevision`](crate::BoardRevision).
    fn board_revision(&self) -> Result<u32, Error> {
        self.word(tags::BOARD_REVISION)
    }

    /// Serial number of the board.
    fn board_serial(&self) -> Result<u64, Error> {
        let mut v = [0; 2];
        query(self, tags::BOARD_SERIAL, &mut v, 8)?;
        Ok(u64::from(v[0]) | u64::from(v[1]) << 32)
    }

    /// Address of the Ethernet port.
    fn mac_address(&self) -> Result<[u8; 6], Error> {
        let mut v = [0; 2];
        query(self, tags::MAC_ADDRESS, &mut v, 6)?;
        let [a, b, c, d] = v[0].to_le_bytes();
        let [e, f, ..] = v[1].to_le_bytes();
        let mac = [a, b, c, d, e, f];
        if mac == [0; 6] || mac == [0xFF; 6] {
            return Err(Error::BadResponse);
        }
        Ok(mac)
    }

    /// Base and size in bytes of the memory that belongs to the processor,
    /// below the first gigabyte.
    fn arm_memory(&self) -> Result<(u32, u32), Error> {
        let mut v = [0; 2];
        query(self, tags::ARM_MEMORY, &mut v, 8)?;
        Ok((v[0], v[1]))
    }

    /// Base and size in bytes of the memory of the video processor.
    fn vc_memory(&self) -> Result<(u32, u32), Error> {
        let mut v = [0; 2];
        query(self, tags::VC_MEMORY, &mut v, 8)?;
        Ok((v[0], v[1]))
    }

    /// One of the clock rate tags. A rate of 0 means there is no such clock.
    fn clock_query(&self, tag: u32, clock: ClockId) -> Result<u32, Error> {
        let mut v = [clock as u32, 0];
        query(self, tag, &mut v, 8)?;
        match v[1] {
            0 => Err(Error::NotPresent),
            hz => Ok(hz),
        }
    }

    /// The rate that was asked for last, in Hz.
    fn clock_rate(&self, clock: ClockId) -> Result<u32, Error> {
        self.clock_query(tags::GET_CLOCK_RATE, clock)
    }

    /// Highest rate the firmware allows.
    fn max_clock_rate(&self, clock: ClockId) -> Result<u32, Error> {
        self.clock_query(tags::GET_MAX_CLOCK_RATE, clock)
    }

    /// Lowest rate the firmware allows.
    fn min_clock_rate(&self, clock: ClockId) -> Result<u32, Error> {
        self.clock_query(tags::GET_MIN_CLOCK_RATE, clock)
    }

    /// The rate the clock really runs at, after throttling.
    fn measured_clock_rate(&self, clock: ClockId) -> Result<u32, Error> {
        self.clock_query(tags::GET_CLOCK_MEASURED, clock)
    }

    /// Returns the rate the firmware chose. Voltage and turbo settings follow
    /// the processor clock ("skip setting turbo" is 0).
    fn set_clock_rate(&self, clock: ClockId, hz: u32) -> Result<u32, Error> {
        let mut v = [clock as u32, hz, 0];
        query(self, tags::SET_CLOCK_RATE, &mut v, 8)?;
        match v[1] {
            0 => Err(Error::NotPresent),
            hz => Ok(hz),
        }
    }

    /// One of the state tags: bit 0 is on, bit 1 says it does not exist.
    fn state_query(&self, tag: u32, id: u32, state: u32) -> Result<bool, Error> {
        let mut v = [id, state];
        query(self, tag, &mut v, 8)?;
        if v[1] & 2 != 0 {
            return Err(Error::NotPresent);
        }
        Ok(v[1] & 1 != 0)
    }

    /// Whether the clock runs.
    fn clock_is_on(&self, clock: ClockId) -> Result<bool, Error> {
        self.state_query(tags::GET_CLOCK_STATE, clock as u32, 0)
    }

    /// Starts or stops a clock, returns the new state.
    fn set_clock_on(&self, clock: ClockId, on: bool) -> Result<bool, Error> {
        self.state_query(tags::SET_CLOCK_STATE, clock as u32, u32::from(on))
    }

    /// Whether the device has power.
    fn is_powered(&self, device: PowerDevice) -> Result<bool, Error> {
        self.state_query(tags::GET_POWER_STATE, device as u32, 0)
    }

    /// Switches a device and waits until its power is stable.
    fn set_power(&self, device: PowerDevice, on: bool) -> Result<(), Error> {
        let state = u32::from(on) | 2;
        match self.state_query(tags::SET_POWER_STATE, device as u32, state)? {
            now if now == on => Ok(()),
            _ => Err(Error::Refused),
        }
    }

    /// Power domains have the numbers of the Linux device tree binding plus 1.
    fn domain_is_on(&self, domain: u32) -> Result<bool, Error> {
        let mut v = [domain, 0];
        query(self, tags::GET_DOMAIN_STATE, &mut v, 8)?;
        Ok(v[1] & 1 != 0)
    }

    /// Switches a power domain.
    fn set_domain(&self, domain: u32, on: bool) -> Result<(), Error> {
        let mut v = [domain, u32::from(on)];
        query(self, tags::SET_DOMAIN_STATE, &mut v, 8)
    }

    /// Voltage in microvolts.
    fn voltage(&self, id: VoltageId) -> Result<u32, Error> {
        let mut v = [id as u32, 0];
        query(self, tags::GET_VOLTAGE, &mut v, 8)?;
        match v[1] {
            0x8000_0000 => Err(Error::NotPresent),
            uv => Ok(uv),
        }
    }

    /// `clear_history` resets the bits that remember past events.
    fn throttled(&self, clear_history: bool) -> Result<Throttled, Error> {
        let mut v = [if clear_history { 0xFFFF } else { 0 }];
        query(self, tags::GET_THROTTLED, &mut v, 4)?;
        Ok(Throttled(v[0]))
    }

    /// One of the temperature tags.
    fn temperature_query(&self, tag: u32) -> Result<i32, Error> {
        let mut v = [0, 0];
        query(self, tag, &mut v, 8)?;
        i32::try_from(v[1]).map_err(|_| Error::BadResponse)
    }

    /// Thousandths of a degree Celsius.
    fn temperature(&self) -> Result<i32, Error> {
        self.temperature_query(tags::GET_TEMPERATURE)
    }

    /// The temperature the firmware considers the highest safe one.
    fn max_temperature(&self) -> Result<i32, Error> {
        self.temperature_query(tags::GET_MAX_TEMPERATURE)
    }

    /// Level of a pin behind the firmware GPIO expander.
    fn expander_get(&self, pin: FwGpio) -> Result<bool, Error> {
        let mut v = [pin as u32, 0];
        gpio_query(self, tags::GET_GPIO_STATE, &mut v)?;
        Ok(v[1] != 0)
    }

    /// Drives a pin behind the firmware GPIO expander.
    fn expander_set(&self, pin: FwGpio, high: bool) -> Result<(), Error> {
        let mut v = [pin as u32, u32::from(high)];
        gpio_query(self, tags::SET_GPIO_STATE, &mut v)
    }

    /// How a pin behind the expander is set up.
    fn expander_config(&self, pin: FwGpio) -> Result<GpioConfig, Error> {
        let mut v = [pin as u32, 0, 0, 0, 0];
        gpio_query(self, tags::GET_GPIO_CONFIG, &mut v)?;
        Ok(GpioConfig {
            output: v[1] != 0,
            active_low: v[2] != 0,
            pull_enabled: v[3] != 0,
            pull_up: v[4] != 0,
        })
    }

    /// `high` is the level an output starts with.
    fn expander_configure(&self, pin: FwGpio, cfg: GpioConfig, high: bool) -> Result<(), Error> {
        let mut v = [
            pin as u32,
            u32::from(cfg.output),
            u32::from(cfg.active_low),
            u32::from(cfg.pull_enabled),
            u32::from(cfg.pull_up),
            u32::from(high),
        ];
        gpio_query(self, tags::SET_GPIO_CONFIG, &mut v)
    }

    /// One 128 byte block of the EDID of the screen.
    fn edid_block(&self, number: u32) -> Result<[u8; 128], Error> {
        // Block number, status and the block itself: 136 bytes.
        let mut v = [0u32; 34];
        v[0] = number;
        query(self, tags::GET_EDID_BLOCK, &mut v, 136)?;
        if v[1] != 0 {
            return Err(Error::NotPresent);
        }
        let mut block = [0; 128];
        for (chunk, word) in block.as_chunks_mut::<4>().0.iter_mut().zip(&v[2..]) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        Ok(block)
    }

    /// Number of screens the firmware sees.
    fn display_count(&self) -> Result<u32, Error> {
        self.word(tags::FB_GET_NUM_DISPLAYS)
    }

    /// The kernel command line the firmware built. Returns the number of bytes
    /// written to `out`, without a terminating zero.
    fn command_line(&self, out: &mut [u8]) -> Result<usize, Error> {
        let mut v = alloc::vec![0u32; 512];
        let mut tags = [Tag::new(tags::GET_COMMAND_LINE, &mut v)];
        self.exchange(&mut tags)?;
        let len = tags[0].response.ok_or(Error::Unsupported)? as usize;
        // QEMU copies nothing when the line does not fit.
        if len > 2048 {
            return Err(Error::NoMemory);
        }
        let n = len.min(out.len());
        for (i, byte) in out[..n].iter_mut().enumerate() {
            *byte = v[i / 4].to_le_bytes()[i % 4];
        }
        Ok(n)
    }

    /// Tell the firmware that a restart follows. Send before
    /// [`Watchdog::restart`](crate::Watchdog::restart).
    fn notify_reboot(&self) -> Result<(), Error> {
        query(self, tags::NOTIFY_REBOOT, &mut [], 0)
    }

    /// Makes the firmware load the VL805 USB controller again after its PCIe
    /// link was reset. Boards without a flash chip for the VL805 need this.
    /// Call it once PCIe is up again, the arguments are its PCI address
    /// (bus 1, device 0, function 0 on the Pi 4).
    fn notify_xhci_reset(&self, bus: u8, device: u8, function: u8) -> Result<(), Error> {
        if device > 31 || function > 7 {
            return Err(Error::InvalidArgument);
        }
        let mut v = [u32::from(bus) << 20 | u32::from(device) << 15 | u32::from(function) << 12];
        query(self, tags::NOTIFY_XHCI_RESET, &mut v, 0)?;
        // The controller needs 200 to 1000 microseconds to start
        // (Linux reset-raspberrypi.c).
        self.pause_us(1000);
        Ok(())
    }
}

impl<M: Mmio> Firmware for Mailbox<M> {
    fn exchange(&self, tags: &mut [Tag<'_>]) -> Result<(), Error> {
        self.call(tags)
    }

    fn pause_us(&self, us: u64) {
        self.env().sleep_us(us);
    }
}

impl<M: Mmio> Firmware for Spin<'_, M> {
    fn exchange(&self, tags: &mut [Tag<'_>]) -> Result<(), Error> {
        self.call(tags)
    }

    fn pause_us(&self, us: u64) {
        self.env().delay_us(us);
    }
}
