//! Hardware description for the Raspberry Pi 3 Model B+ (BCM2837B0).
//!
//! Addresses are the ARM physical view from the BCM2835/BCM2837 ARM Peripherals
//! manual, QA7_rev3.4 (BCM2836 local peripherals), and `bcm2837-rpi-3-b-plus.dtb`.

use super::{BoardDesc, BoardId, GpioPullMode, InterruptController};
use crate::boot::Region;
use fe_bcm::RngKind;

/// MMIO regions mapped as Device-nGnRE in the kernel linear map.
const DEVICE_REGIONS: &[Region] = &[
    // BCM2837 ARM peripheral block (16 MiB).
    Region {
        start: 0x3F00_0000,
        end: 0x4000_0000,
    },
    // BCM2836 ARM local peripherals (core timers, mailboxes, GPU IRQ routing).
    Region {
        start: 0x4000_0000,
        end: 0x4000_1000,
    },
];

/// Complete board descriptor for Raspberry Pi 3 Model B+ (BCM2837B0).
///
/// Virtual IRQ numbering matches the BCM2836+BCM2835 layout in `arch/gic.rs`:
/// Basic IRQs 0..7 are offset by 64 (`mailbox_irq = 65`), and GPU IRQs 0..63
/// are offset by 96 (`dwc2_irq = 105`, `uart1_irq = 125`, `gpio_irqs = 145..148`,
/// `i2c1_irq = 149`, `spi0_irq = 150`, `uart0_irq = 153`, `sd_irq = 158`).
pub static BOARD: BoardDesc = BoardDesc {
    id: BoardId::Pi3BPlus,
    name: "Raspberry Pi 3 Model B+",
    soc: "BCM2837B0",
    compat: "raspberrypi,3-model-b-plus",
    device_regions: DEVICE_REGIONS,
    intc: InterruptController::Bcm2836Local {
        local_base: 0x4000_0000,
        ic_base: 0x3F00_B200,
    },
    spin_table: 0xD8,
    uart0_phys: 0x3F20_1000,
    uart0_irq: 153,
    uart0_clock_hz: 48_000_000,
    uart1_phys: Some(0x3F21_5040),
    uart1_irq: Some(125),
    gpio_phys: 0x3F20_0000,
    gpio_irqs: [145, 146, 147, 148],
    gpio_pull_mode: GpioPullMode::Bcm2835,
    header_gpio_count: 28,
    act_led_pin: Some(29),
    mailbox_phys: 0x3F00_B880,
    mailbox_irq: 65,
    rng_phys: 0x3F10_4000,
    rng_kind: RngKind::Bcm2835,
    thermal_phys: None,
    watchdog_phys: 0x3F10_0000,
    cm_phys: 0x3F10_1000,
    sd_emmc2_phys: None,
    sd_arasan_phys: 0x3F30_0000,
    sd_irq: 158,
    genet_phys: None,
    genet_irq: None,
    pcie_phys: None,
    pcie_window: None,
    dwc2_phys: Some(0x3F98_0000),
    dwc2_irq: Some(105),
    i2c1_phys: 0x3F80_4000,
    i2c1_irq: 149,
    spi0_phys: 0x3F20_4000,
    spi0_irq: 150,
    pwm0_phys: 0x3F20_C000,
};
