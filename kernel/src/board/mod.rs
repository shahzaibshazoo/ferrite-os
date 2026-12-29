//! Board hardware descriptors.
//!
//! Each supported Raspberry Pi model keeps its MMIO bases, interrupt lines, and
//! peripheral layout in one file here so drivers and core subsystems stay free
//! of hardcoded SoC addresses.

pub mod pi3bplus;
pub mod pi4;

use crate::boot::{BootInfo, Region};
use core::sync::atomic::{AtomicPtr, Ordering};
use fe_bcm::RngKind;
use fe_pcie::Window;

/// Supported Raspberry Pi board families.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BoardId {
    /// Raspberry Pi 4 Model B (BCM2711).
    Pi4,
    /// Raspberry Pi 3 Model B+ (BCM2837B0).
    Pi3BPlus,
}

/// Interrupt controller layout for a board.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InterruptController {
    /// ARM GIC-400 (GICv2) distributor and CPU interface physical addresses.
    GicV2 { gicd: u64, gicc: u64 },
    /// BCM2836 local per-core controller (`0x4000_0000`) + BCM2835 GPU IC (`0x3F00_B200`).
    Bcm2836Local { local_base: u64, ic_base: u64 },
}

/// Hardware pull-up/pull-down register convention of the GPIO block.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GpioPullMode {
    /// BCM2711 2-bit per-pin pull control registers (`GPIO_PUP_PDN_CNTRL_REG0..3` at 0xE4..0xF0).
    Bcm2711,
    /// BCM2835/BCM2837 `GPPUD` + `GPPUDCLK0/1` strobe sequence (at 0x94..0x9C).
    Bcm2835,
}

impl From<GpioPullMode> for fe_bcm::PullMode {
    fn from(mode: GpioPullMode) -> Self {
        match mode {
            GpioPullMode::Bcm2711 => fe_bcm::PullMode::Bcm2711,
            GpioPullMode::Bcm2835 => fe_bcm::PullMode::Bcm2835,
        }
    }
}

/// Static hardware layout of one board model.
#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub struct BoardDesc {
    pub id: BoardId,
    pub name: &'static str,
    pub soc: &'static str,
    pub compat: &'static str,
    /// Physical MMIO regions mapped as `KERNEL_DEVICE` in `mm::init`.
    pub device_regions: &'static [Region],
    pub intc: InterruptController,
    /// Physical address of the firmware secondary-core spin table.
    pub spin_table: u64,
    /// Primary PL011 console UART physical base, IRQ, and firmware clock in Hz.
    pub uart0_phys: u64,
    pub uart0_irq: u32,
    pub uart0_clock_hz: u32,
    /// Auxiliary mini UART (`/dev/ttyS1`) physical base and IRQ.
    pub uart1_phys: Option<u64>,
    pub uart1_irq: Option<u32>,
    /// GPIO controller physical base, bank IRQs, pull register model, and exposed header count.
    pub gpio_phys: u64,
    pub gpio_irqs: [u32; 4],
    pub gpio_pull_mode: GpioPullMode,
    pub header_gpio_count: u8,
    /// On-board green ACT LED GPIO pin, when wired directly to the GPIO block.
    pub act_led_pin: Option<u8>,
    /// VideoCore property mailbox physical base and IRQ.
    pub mailbox_phys: u64,
    pub mailbox_irq: u32,
    /// Hardware random number generator physical base and register model.
    pub rng_phys: u64,
    pub rng_kind: RngKind,
    /// SoC thermal sensor physical base (when readable directly via MMIO).
    pub thermal_phys: Option<u64>,
    /// Power manager / watchdog physical base.
    pub watchdog_phys: u64,
    /// Clock manager physical base (for hardware PWM/PCM clocks).
    pub cm_phys: u64,
    /// SD card host controllers: dedicated EMMC2 (Pi 4) and legacy Arasan EMMC.
    pub sd_emmc2_phys: Option<u64>,
    pub sd_arasan_phys: u64,
    pub sd_irq: u32,
    /// On-board Broadcom GENET Gigabit Ethernet controller (Pi 4).
    pub genet_phys: Option<u64>,
    pub genet_irq: Option<u32>,
    /// On-board PCIe root complex and outbound BAR window (Pi 4).
    pub pcie_phys: Option<u64>,
    pub pcie_window: Option<Window>,
    /// On-board Synopsys DWC2 USB host controller (Pi 3B+).
    pub dwc2_phys: Option<u64>,
    pub dwc2_irq: Option<u32>,
    /// User-facing 40-pin header bus controllers (I2C1, SPI0, PWM0).
    pub i2c1_phys: u64,
    pub i2c1_irq: u32,
    pub spi0_phys: u64,
    pub spi0_irq: u32,
    pub pwm0_phys: u64,
}

impl BoardDesc {
    /// Returns true if the 4 KiB page at `phys` falls inside a declared device region.
    pub fn contains_device_addr(&self, phys: u64) -> bool {
        self.device_regions
            .iter()
            .any(|r| phys >= r.start && phys < r.end)
    }
}

static CURRENT: AtomicPtr<BoardDesc> = AtomicPtr::new(&raw const pi4::BOARD as *mut BoardDesc);

/// Returns the active board descriptor. Safe from early boot, interrupts, and panics.
#[inline]
pub fn current() -> &'static BoardDesc {
    // SAFETY: `CURRENT` only ever points to a `'static BoardDesc`.
    unsafe { &*CURRENT.load(Ordering::Acquire) }
}

/// Picks the board descriptor from the root device tree `compatible` and `model` strings.
pub fn select(boot: &BootInfo) -> &'static BoardDesc {
    let selected = detect(boot.compatible.as_str(), boot.model.as_str());
    CURRENT.store(
        selected as *const BoardDesc as *mut BoardDesc,
        Ordering::Release,
    );
    selected
}

fn detect(compatible: &str, model: &str) -> &'static BoardDesc {
    if compatible.contains("3-model-b-plus")
        || compatible.contains("3-model-b")
        || compatible.contains("bcm2837")
        || model.contains("Pi 3")
    {
        return &pi3bplus::BOARD;
    }
    if compatible.contains("bcm2711") || compatible.contains("4-model-b") || model.contains("Pi 4")
    {
        return &pi4::BOARD;
    }
    // Default to Raspberry Pi 4B when no device tree or an unrecognised string is supplied.
    &pi4::BOARD
}

fn validate_desc(b: &BoardDesc) {
    assert_eq!(b.header_gpio_count, 28);
    assert!(!b.device_regions.is_empty());

    // Regions must be well-formed and non-overlapping.
    for (i, r) in b.device_regions.iter().enumerate() {
        assert!(r.start < r.end, "device region {i} is empty");
        for other in &b.device_regions[i + 1..] {
            assert!(
                r.end <= other.start || other.end <= r.start,
                "device regions overlap"
            );
        }
    }

    // Every peripheral base address must lie inside a mapped device region.
    let must_map = [
        b.uart0_phys,
        b.gpio_phys,
        b.mailbox_phys,
        b.rng_phys,
        b.watchdog_phys,
        b.cm_phys,
        b.sd_arasan_phys,
        b.i2c1_phys,
        b.spi0_phys,
        b.pwm0_phys,
    ];
    for addr in must_map {
        assert!(
            b.contains_device_addr(addr),
            "peripheral base {addr:#x} not covered by device_regions"
        );
    }
    match b.intc {
        InterruptController::GicV2 { gicd, gicc } => {
            assert!(b.contains_device_addr(gicd));
            assert!(b.contains_device_addr(gicc));
        }
        InterruptController::Bcm2836Local {
            local_base,
            ic_base,
        } => {
            assert!(b.contains_device_addr(local_base));
            assert!(b.contains_device_addr(ic_base));
        }
    }
    for addr in [
        b.uart1_phys,
        b.thermal_phys,
        b.sd_emmc2_phys,
        b.genet_phys,
        b.pcie_phys,
        b.dwc2_phys,
    ]
    .into_iter()
    .flatten()
    {
        assert!(
            b.contains_device_addr(addr),
            "optional peripheral base {addr:#x} not covered by device_regions"
        );
    }
    if let Some(win) = b.pcie_window {
        assert!(b.contains_device_addr(win.cpu_base));
        assert!(b.contains_device_addr(win.cpu_base + u64::from(win.size) - 1));
    }
}

/// Verifies board descriptor layout and device region invariants for all supported boards.
pub(crate) fn selftest_board_desc() {
    validate_desc(&pi4::BOARD);
    validate_desc(&pi3bplus::BOARD);
    validate_desc(current());

    assert_eq!(pi4::BOARD.act_led_pin, Some(42));
    assert_eq!(pi3bplus::BOARD.act_led_pin, Some(29));
    assert!(pi3bplus::BOARD.dwc2_phys.is_some());
    assert!(pi3bplus::BOARD.genet_phys.is_none());

    // Compatible string matching selects the right board descriptor.
    assert_eq!(
        detect(
            "raspberrypi,4-model-b brcm,bcm2711",
            "Raspberry Pi 4 Model B"
        )
        .id,
        BoardId::Pi4
    );
    assert_eq!(
        detect(
            "raspberrypi,3-model-b-plus brcm,bcm2837",
            "Raspberry Pi 3 Model B Plus Rev 1.3"
        )
        .id,
        BoardId::Pi3BPlus
    );
    assert_eq!(
        detect(
            "raspberrypi,3-model-b brcm,bcm2837",
            "Raspberry Pi 3 Model B"
        )
        .id,
        BoardId::Pi3BPlus
    );
    assert_eq!(detect("", "").id, BoardId::Pi4);
}
