//! Hardware description for the Raspberry Pi 4 Model B (BCM2711).
//!
//! Addresses are the ARM physical view from `third_party/firmware/bcm2711-rpi-4-b.dtb`
//! and the BCM2711 ARM Peripherals manual.

use super::{BoardDesc, BoardId, GpioPullMode, InterruptController};
use crate::boot::Region;
use fe_bcm::RngKind;

/// MMIO regions mapped as Device-nGnRE in the kernel linear map.
const DEVICE_REGIONS: &[Region] = &[
    // Main BCM2711 peripheral block (0xFC00_0000..0xFF80_0000) and GIC-400 (0xFF84_0000).
    Region {
        start: 0xFC00_0000,
        end: 0x1_0000_0000,
    },
    // PCIe outbound memory window for VL805 xHCI BARs.
    Region {
        start: 0x6_0000_0000,
        end: 0x6_4000_0000,
    },
];

/// Complete board descriptor for Raspberry Pi 4 Model B (BCM2711).
pub static BOARD: BoardDesc = BoardDesc {
    id: BoardId::Pi4,
    name: "Raspberry Pi 4 Model B",
    soc: "BCM2711",
    compat: "raspberrypi,4-model-b",
    device_regions: DEVICE_REGIONS,
    intc: InterruptController::GicV2 {
        gicd: 0xFF84_1000,
        gicc: 0xFF84_2000,
    },
    spin_table: 0xD8,
    uart0_phys: 0xFE20_1000,
    uart0_irq: 153,
    uart0_clock_hz: 48_000_000,
    uart1_phys: Some(0xFE21_5040),
    uart1_irq: Some(125),
    gpio_phys: 0xFE20_0000,
    gpio_irqs: [145, 146, 147, 148],
    gpio_pull_mode: GpioPullMode::Bcm2711,
    header_gpio_count: 28,
    act_led_pin: Some(42),
    mailbox_phys: 0xFE00_B880,
    mailbox_irq: 65,
    rng_phys: 0xFE10_4000,
    rng_kind: RngKind::Rng200,
    thermal_phys: Some(0xFD5D_2000),
    watchdog_phys: 0xFE10_0000,
    cm_phys: 0xFE10_1000,
    sd_emmc2_phys: Some(0xFE34_0000),
    sd_arasan_phys: 0xFE30_0000,
    sd_irq: 158,
    genet_phys: Some(fe_genet::BASE as u64),
    genet_irq: Some(fe_genet::IRQ_DEFAULT),
    pcie_phys: Some(fe_pcie::REGISTERS_PHYS),
    pcie_window: Some(fe_pcie::Window::BCM2711),
    dwc2_phys: None,
    dwc2_irq: None,
    i2c1_phys: 0xFE80_4000,
    i2c1_irq: 149,
    spi0_phys: 0xFE20_4000,
    spi0_irq: 150,
    pwm0_phys: 0xFE20_C000,
};
