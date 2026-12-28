//! Takes the root complex from any state to a trained link.

use fe_hal::{Env, Level, Mmio, wait_until};

use crate::{PcieError, Window, config, regs};

/// PERST# stays asserted at least this long with the reference clock running.
/// The CEM specification asks for 100 microseconds (T_PERST-CLK), EDK2 waits
/// a millisecond.
const RESET_HOLD_US: u64 = 1000;
/// SerDes settle time after leaving IDDQ. EDK2 waits 1000 microseconds.
const SERDES_SETTLE_US: u64 = 1000;
/// Time between the end of reset and the first configuration request
/// (PCI Express Base specification, 6.6.1).
pub(crate) const RESET_TO_CONFIG_US: u64 = 100_000;
/// How much longer the link may take to train after that.
const LINK_TIMEOUT_US: u64 = 900_000;

/// Brings the controller up. Returns the time from which a device has a second
/// to become ready: the release of PERST#, or the moment the link appeared when
/// that took longer.
///
/// The boot firmware may leave the controller running, in reset, or never
/// touched. The reset register works in all three states, the other registers
/// may abort while the bridge is in reset, so it is the first thing written.
pub(crate) fn bring_up<M: Mmio>(
    env: &dyn Env,
    mmio: &M,
    window: &Window,
) -> Result<u64, PcieError> {
    // Reset the device first, so that it stops before the bridge goes away.
    mmio.modify32(
        regs::RGR1_SW_INIT_1,
        regs::SW_INIT_PERST,
        regs::SW_INIT_PERST,
    );
    env.sleep_us(RESET_HOLD_US);
    mmio.modify32(
        regs::RGR1_SW_INIT_1,
        regs::SW_INIT_BRIDGE,
        regs::SW_INIT_BRIDGE,
    );
    env.sleep_us(RESET_HOLD_US);
    mmio.modify32(regs::RGR1_SW_INIT_1, regs::SW_INIT_BRIDGE, 0);
    env.sleep_us(RESET_HOLD_US);

    // SerDes out of IDDQ. All CLKREQ modes stay off, so the reference clock
    // runs all the time. That is the mode that cannot stop the link.
    mmio.modify32(
        regs::HARD_DEBUG,
        regs::HARD_DEBUG_SERDES_IDDQ
            | regs::HARD_DEBUG_CLKREQ_DEBUG_ENABLE
            | regs::HARD_DEBUG_REFCLK_OVRD_ENABLE
            | regs::HARD_DEBUG_REFCLK_OVRD_OUT
            | regs::HARD_DEBUG_L1SS_ENABLE,
        0,
    );
    let _ = mmio.read32(regs::HARD_DEBUG);
    env.sleep_us(SERDES_SETTLE_US);

    mmio.modify32(
        regs::MISC_CTRL,
        regs::MISC_SCB_ACCESS_EN
            | regs::MISC_CFG_READ_UR_MODE
            | regs::MISC_MAX_BURST_SIZE
            | regs::MISC_RCB_64B_MODE
            | regs::MISC_RCB_MPS_MODE
            | regs::MISC_SCB0_SIZE,
        regs::MISC_SCB_ACCESS_EN
            | regs::MISC_CFG_READ_UR_MODE
            | regs::MISC_RCB_64B_MODE
            | regs::MISC_RCB_MPS_MODE
            | (regs::INBOUND_SIZE_4GIB << regs::MISC_SCB0_SIZE_SHIFT),
    );

    // Inbound: PCI address 0 is physical address 0. The window has to be a
    // power of two, so it is 4 GiB although only the first 3 GiB hold memory
    // a device may use (device tree `dma-ranges`).
    mmio.write32(regs::RC_BAR2_LO, regs::INBOUND_SIZE_4GIB);
    mmio.write32(regs::RC_BAR2_HI, 0);
    mmio.write32(regs::RC_BAR1_LO, 0);
    mmio.write32(regs::RC_BAR1_HI, 0);
    mmio.write32(regs::RC_BAR3_LO, 0);
    mmio.write32(regs::RC_BAR3_HI, 0);

    set_outbound(mmio, window);

    // MSI off, nothing pending, everything masked.
    mmio.write32(regs::MSI_BAR_CONFIG_LO, 0);
    mmio.write32(regs::INTR2_CPU_MASK_SET, u32::MAX);
    mmio.write32(regs::INTR2_CPU_CLR, u32::MAX);
    mmio.write32(regs::MSI_INTR2_MASK_SET, u32::MAX);
    mmio.write32(regs::MSI_INTR2_CLR, u32::MAX);

    mmio.modify32(regs::RC_VENDOR_SPECIFIC_REG1, regs::ENDIAN_MODE_BAR2, 0);
    // The controller does not call itself a bridge after reset.
    mmio.modify32(
        regs::RC_ID_VAL3,
        regs::CLASS_CODE_MASK,
        regs::CLASS_PCI_BRIDGE,
    );

    mmio.modify32(regs::RGR1_SW_INIT_1, regs::SW_INIT_PERST, 0);
    let mut ready_from = env.now_us();
    env.sleep_us(RESET_TO_CONFIG_US);

    let late = !config::link_up(mmio);
    if late {
        if !wait_until(env, LINK_TIMEOUT_US, || config::link_up(mmio)) {
            return Err(PcieError::LinkDown);
        }
        // Count the settle time from the moment the link appeared. A device
        // that trains this late may well need its full second after that.
        ready_from = env.now_us();
        env.sleep_us(RESET_TO_CONFIG_US);
        if !config::link_up(mmio) {
            return Err(PcieError::LinkDown);
        }
    }
    if mmio.read32(regs::PCIE_STATUS) & regs::STATUS_RC_MODE == 0 {
        return Err(PcieError::NotRootComplex);
    }
    env.log(
        Level::Debug,
        format_args!(
            "pcie: controller revision {:x}",
            mmio.read32(regs::REVISION) & 0xFFFF
        ),
    );
    Ok(ready_from)
}

/// Processor window onto PCI memory space. `window` has been checked.
fn set_outbound<M: Mmio>(mmio: &M, window: &Window) {
    let base_mib = window.cpu_base >> 20;
    let limit_mib = (window.cpu_base + u64::from(window.size) - 1) >> 20;
    mmio.write32(regs::WIN0_PCI_LO, window.pci_base);
    mmio.write32(regs::WIN0_PCI_HI, 0);
    mmio.write32(
        regs::WIN0_CPU_BASE_LIMIT,
        ((limit_mib as u32 & 0xFFF) << 20) | ((base_mib as u32 & 0xFFF) << 4),
    );
    mmio.write32(regs::WIN0_CPU_BASE_HI, (base_mib >> 12) as u32 & 0xFF);
    mmio.write32(regs::WIN0_CPU_LIMIT_HI, (limit_mib >> 12) as u32 & 0xFF);
}
