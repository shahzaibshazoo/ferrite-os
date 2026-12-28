//! Bringing the MAC and the DMA engines into a known state.
//!
//! The order of the reset steps follows EDK2 `GenetUtil.c` (`GenetReset`,
//! `GenetDisableTxRx`, `GenetDmaInitRings`) and FreeBSD `if_genet.c`
//! (`gen_reset`, `gen_init_txring`, `gen_init_rxring`).

use crate::phy::Negotiated;
use crate::regs::*;
use crate::{BUF_SIZE, RX_COALESCE_FRAMES, RX_COALESCE_TIMEOUT, TX_DONE_FRAMES};
use fe_hal::{DmaBuf, Env, Mmio, wait_until};

/// Linux `DMA_TIMEOUT_VAL` is 5 ms.
const DMA_STOP_TIMEOUT_US: u64 = 10_000;
/// EDK2 and FreeBSD hold each reset step for 10 us.
const RESET_STEP_US: u64 = 10;
/// The UniMAC stops at a frame boundary (Linux waits 1 to 2 ms).
const UMAC_STOP_US: u64 = 1000;

pub struct Mac<'a, M: Mmio> {
    pub regs: &'a M,
    pub env: &'static dyn Env,
}

impl<M: Mmio> Mac<'_, M> {
    fn modify(&self, offset: usize, clear: u32, set: u32) {
        self.regs
            .write32(offset, (self.regs.read32(offset) & !clear) | set);
    }

    pub fn mask_interrupts(&self) {
        for (mask, clear) in [
            (INTRL0_MASK_SET, INTRL0_CLEAR),
            (INTRL1_MASK_SET, INTRL1_CLEAR),
        ] {
            self.regs.write32(mask, u32::MAX);
            self.regs.write32(clear, u32::MAX);
        }
    }

    /// Takes the block out of a reset that an earlier owner may have left.
    pub fn release_reset(&self) {
        self.regs.write32(SYS_RBUF_FLUSH_CTRL, 0);
        self.env.delay_us(RESET_STEP_US);
    }

    /// Stops receiver, both DMA engines and transmitter. False when an engine
    /// did not report that it stopped.
    pub fn stop(&self) -> bool {
        self.modify(UMAC_CMD, CMD_RX_EN, 0);
        for dma in [TDMA, RDMA] {
            self.modify(dma + DMA_CTRL, DMA_EN | DMA_RING_BUF_EN_ALL, 0);
        }
        let stopped = wait_until(self.env, DMA_STOP_TIMEOUT_US, || {
            [TDMA, RDMA]
                .iter()
                .all(|dma| self.regs.read32(dma + DMA_STATUS) & DMA_STATUS_DISABLED != 0)
        });
        for dma in [TDMA, RDMA] {
            self.regs.write32(dma + DMA_RING_CFG, 0);
        }
        self.regs.write32(UMAC_TX_FLUSH, 1);
        self.env.delay_us(RESET_STEP_US);
        self.regs.write32(UMAC_TX_FLUSH, 0);
        self.modify(UMAC_CMD, CMD_TX_EN, 0);
        self.env.sleep_us(UMAC_STOP_US);
        stopped
    }

    /// Resets the UniMAC and flushes the receive buffer. Only with the DMA
    /// engines and the receiver stopped.
    pub fn reset(&self) {
        let flush = self.regs.read32(SYS_RBUF_FLUSH_CTRL);
        for value in [flush | RBUF_FLUSH_RESET, flush & !RBUF_FLUSH_RESET, 0] {
            self.regs.write32(SYS_RBUF_FLUSH_CTRL, value);
            self.env.delay_us(RESET_STEP_US);
        }
        // Local loopback gives the UniMAC a receive clock while it resets,
        // the PHY may not be sending one yet (EDK2 and FreeBSD do this).
        self.regs.write32(UMAC_CMD, 0);
        self.regs.write32(UMAC_CMD, CMD_SW_RESET | CMD_LCL_LOOP_EN);
        self.env.delay_us(RESET_STEP_US);
        self.regs.write32(UMAC_CMD, 0);
        self.env.delay_us(RESET_STEP_US);
        self.regs.write32(UMAC_MIB_CTRL, MIB_RESET_ALL);
        self.regs.write32(UMAC_MIB_CTRL, 0);
        // Frames that an earlier owner or a stuck ring left behind must not
        // show up in the new ring.
        for value in [RBUF_FLUSH_RX, 0] {
            self.regs.write32(SYS_RBUF_FLUSH_CTRL, value);
            self.env.delay_us(RESET_STEP_US);
        }
    }

    /// Everything but the rings. Leaves transmitter and receiver off, they
    /// start when the link comes up.
    pub fn configure(&self, mac: [u8; 6]) {
        self.regs.write32(SYS_PORT_CTRL, PORT_MODE_EXT_GPHY);
        // The PHY is spoken to in clause 22, whatever was selected before.
        self.modify(MDIO_CFG, 0, MDIO_CFG_C22);
        // ID_MODE_DISABLE clear: the MAC delays the transmit clock, see the
        // comment on the PHY's delays.
        self.modify(
            EXT_RGMII_OOB_CTRL,
            OOB_DISABLE | OOB_ID_MODE_DISABLE | OOB_RGMII_LINK,
            OOB_RGMII_MODE_EN,
        );
        self.regs.write32(UMAC_MAX_FRAME_LEN, MAX_FRAME_LEN_VALUE);
        // The status blocks stay on in both directions: QEMU always uses
        // them, and the receive one saves a register read per frame.
        self.modify(RBUF_CTRL, 0, RBUF_64B_EN | RBUF_ALIGN_2B);
        self.modify(RBUF_CHECK_CTRL, RBUF_RXCHK_EN, 0);
        self.modify(TBUF_CTRL, 0, TBUF_64B_EN);
        self.regs.write32(RBUF_TBUF_SIZE_CTRL, 1);
        self.modify(RBUF_ENERGY_CTRL, ENERGY_EEE_PM, 0);
        self.modify(TBUF_ENERGY_CTRL, ENERGY_EEE_PM, 0);
        self.modify(UMAC_EEE_CTRL, EEE_EN, 0);
        let [a, b, c, d, e, f] = mac;
        self.regs
            .write32(UMAC_MAC0, u32::from_be_bytes([a, b, c, d]));
        self.regs
            .write32(UMAC_MAC1, u32::from_be_bytes([0, 0, e, f]));
        // Promiscuous: any multicast group can be joined above the driver
        // and the trait has no call for filters. Other stations' unicast is
        // dropped in software.
        self.regs.write32(UMAC_MDF_CTRL, 0);
        // No filter of an earlier owner may steer frames away from ring 16.
        for offset in [HFB_CTRL, HFB_ENABLE_0, HFB_ENABLE_1] {
            self.regs.write32(offset, 0);
        }
        self.regs
            .write32(UMAC_CMD, CMD_PROMISC | (2 << CMD_SPEED_SHIFT));
    }

    fn set_addresses(&self, dma: usize, buffers: &DmaBuf) {
        for slot in 0..DESC_COUNT {
            let desc = dma + slot * DESC_BYTES;
            let addr = buffers.phys() + (slot * BUF_SIZE) as u64;
            self.regs.write32(desc + DESC_STATUS, 0);
            self.regs.write32(desc + DESC_ADDR_LO, addr as u32);
            self.regs.write32(desc + DESC_ADDR_HI, (addr >> 32) as u32);
        }
    }

    fn set_ring(&self, start: usize, end: usize, size: usize) {
        self.regs
            .write32(size, ((DESC_COUNT as u32) << 16) | BUF_SIZE as u32);
        self.regs.write32(start, 0);
        self.regs.write32(start + 4, 0);
        self.regs.write32(end, (DESC_COUNT * DESC_WORDS - 1) as u32);
        self.regs.write32(end + 4, 0);
    }

    fn enable_dma(&self, dma: usize) {
        self.regs.write32(dma + DMA_RING_CFG, 1 << RING);
        // The whole register: a leftover such as the status block byte swap
        // of bit 20 would turn every frame into an error.
        self.regs.write32(dma + DMA_CTRL, DMA_EN | DMA_RING_BUF_EN);
    }

    /// Sets up both rings while DMA is stopped and starts it. Returns the
    /// receive and transmit index to continue from. A block reset may or may
    /// not clear the indices (U-Boot `bcmgenet.c` notes that some cannot be
    /// written), so they are written, read back and adopted. The pointers are
    /// set to the matching descriptor, so index modulo 256 is the slot.
    pub fn start(&self, rx: &DmaBuf, tx: &DmaBuf) -> (u16, u16) {
        self.regs.write32(RDMA + DMA_SCB_BURST, SCB_BURST_BCM2711);
        self.regs.write32(TDMA + DMA_SCB_BURST, SCB_BURST_BCM2711);
        self.set_addresses(RDMA, rx);
        self.set_addresses(TDMA, tx);

        self.set_ring(RX_START, RX_END, RX_BUF_SIZE);
        self.regs.write32(RX_PROD_INDEX, 0);
        self.regs.write32(RX_CONS_INDEX, 0);
        let rx_index = self.regs.read32(RX_PROD_INDEX) as u16;
        let rx_word = (rx_index as usize % DESC_COUNT * DESC_WORDS) as u32;
        self.regs.write32(RX_CONS_INDEX, rx_index as u32);
        self.regs.write32(RX_WRITE_PTR, rx_word);
        self.regs.write32(RX_WRITE_PTR_HI, 0);
        self.regs.write32(RX_READ_PTR, rx_word);
        self.regs.write32(RX_READ_PTR_HI, 0);
        self.regs.write32(RX_MBUF_DONE, RX_COALESCE_FRAMES);
        self.regs.write32(RX_TIMEOUT, RX_COALESCE_TIMEOUT);
        self.regs.write32(RX_XON_XOFF, XON_XOFF_VALUE);

        self.set_ring(TX_START, TX_END, TX_BUF_SIZE);
        self.regs.write32(TX_CONS_INDEX, 0);
        self.regs.write32(TX_PROD_INDEX, 0);
        let tx_index = self.regs.read32(TX_CONS_INDEX) as u16;
        let tx_word = (tx_index as usize % DESC_COUNT * DESC_WORDS) as u32;
        self.regs.write32(TX_PROD_INDEX, tx_index as u32);
        self.regs.write32(TX_READ_PTR, tx_word);
        self.regs.write32(TX_READ_PTR_HI, 0);
        self.regs.write32(TX_WRITE_PTR, tx_word);
        self.regs.write32(TX_WRITE_PTR_HI, 0);
        self.regs.write32(TX_MBUF_DONE, TX_DONE_FRAMES);
        self.regs.write32(TX_FLOW_PERIOD, 0);

        self.env.dma_wmb();
        self.enable_dma(TDMA);
        self.enable_dma(RDMA);
        (rx_index, tx_index)
    }

    /// Follows the PHY (FreeBSD `gen_update_link_locked`, EDK2 `GenetPhyConfigure`).
    pub fn set_link(&self, link: Option<Negotiated>) {
        let oob_set = match link {
            Some(_) => OOB_RGMII_MODE_EN | OOB_RGMII_LINK,
            None => OOB_RGMII_MODE_EN,
        };
        self.modify(
            EXT_RGMII_OOB_CTRL,
            OOB_DISABLE | OOB_ID_MODE_DISABLE | OOB_RGMII_LINK,
            oob_set,
        );
        let Some(link) = link else { return };
        let speed = match link.mbps {
            1000 => 2,
            100 => 1,
            _ => 0,
        };
        let mut bits = (speed << CMD_SPEED_SHIFT) | CMD_TX_EN | CMD_RX_EN;
        if !link.full_duplex {
            bits |= CMD_HD_EN;
        }
        if !link.tx_pause {
            bits |= CMD_TX_PAUSE_IGNORE;
        }
        if !link.rx_pause {
            bits |= CMD_RX_PAUSE_IGNORE;
        }
        self.modify(
            UMAC_CMD,
            CMD_SPEED_MASK | CMD_HD_EN | CMD_TX_PAUSE_IGNORE | CMD_RX_PAUSE_IGNORE,
            bits,
        );
    }
}
