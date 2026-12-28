//! GENET v5 registers, as byte offsets from 0xFD58_0000.
//!
//! Broadcom publishes no register manual for this block. Unless a line says
//! otherwise, offsets and bits follow FreeBSD `sys/arm64/broadcom/genet/if_genetreg.h`
//! (derived from NetBSD `bcmgenetreg.h`). "Linux" marks values that were only
//! compared with `drivers/net/ethernet/broadcom/genet/bcmgenet.h` and
//! `unimac.h`, no code was taken from there.

// System block.
pub const SYS_REV_CTRL: usize = 0x000;
pub const REV_MAJOR_SHIFT: u32 = 24;
/// FreeBSD `REV_MAJOR_V5`. The hardware reports 6 for GENET v5.
pub const REV_MAJOR_V5: u32 = 6;
pub const SYS_PORT_CTRL: usize = 0x004;
pub const PORT_MODE_EXT_GPHY: u32 = 3;
pub const SYS_RBUF_FLUSH_CTRL: usize = 0x008;
/// Linux treats this register as two controls: bit 0 flushes the receive
/// buffer (`bcmgenet_init_dma`), bit 1 resets the UniMAC.
pub const RBUF_FLUSH_RX: u32 = 1 << 0;
pub const RBUF_FLUSH_RESET: u32 = 1 << 1;

// External interface block.
pub const EXT_RGMII_OOB_CTRL: usize = 0x08C;
pub const OOB_RGMII_LINK: u32 = 1 << 4;
pub const OOB_DISABLE: u32 = 1 << 5;
pub const OOB_RGMII_MODE_EN: u32 = 1 << 6;
/// Set: the MAC does not delay its transmit clock.
pub const OOB_ID_MODE_DISABLE: u32 = 1 << 16;

// Level 2 interrupt controller 0: the default ring, on the first interrupt line.
pub const INTRL0_STAT: usize = 0x200;
pub const INTRL0_SET: usize = 0x204;
pub const INTRL0_CLEAR: usize = 0x208;
pub const INTRL0_MASK_STATUS: usize = 0x20C;
pub const INTRL0_MASK_SET: usize = 0x210;
pub const INTRL0_MASK_CLEAR: usize = 0x214;
// Controller 1: rings 0 to 15, on the second line. Not used, kept masked.
pub const INTRL1_CLEAR: usize = 0x248;
pub const INTRL1_MASK_SET: usize = 0x250;

/// Linux `UMAC_IRQ_RBUF_OVERFLOW`.
pub const IRQ_RBUF_OVERFLOW: u32 = 1 << 9;
pub const IRQ_RXDMA_DONE: u32 = 1 << 13;
pub const IRQ_TXDMA_DONE: u32 = 1 << 16;

// Receive and transmit buffer blocks.
pub const RBUF_CTRL: usize = 0x300;
/// A 64 byte status block precedes every received frame.
pub const RBUF_64B_EN: u32 = 1 << 0;
/// Two bytes of padding before the frame.
pub const RBUF_ALIGN_2B: u32 = 1 << 1;
pub const RBUF_CHECK_CTRL: usize = 0x314;
pub const RBUF_RXCHK_EN: u32 = 1 << 0;
/// Linux `RBUF_ENERGY_CTRL`: bit 0 EEE, bit 1 power management.
pub const RBUF_ENERGY_CTRL: usize = 0x39C;
pub const RBUF_TBUF_SIZE_CTRL: usize = 0x3B4;
pub const TBUF_CTRL: usize = 0x600;
/// A 64 byte status block precedes every frame to send.
pub const TBUF_64B_EN: u32 = 1 << 0;
/// Linux `TBUF_ENERGY_CTRL`: bit 0 EEE, bit 1 power management.
pub const TBUF_ENERGY_CTRL: usize = 0x614;
pub const ENERGY_EEE_PM: u32 = 3;

// UniMAC.
pub const UMAC_CMD: usize = 0x808;
pub const CMD_TX_EN: u32 = 1 << 0;
pub const CMD_RX_EN: u32 = 1 << 1;
pub const CMD_SPEED_SHIFT: u32 = 2;
pub const CMD_SPEED_MASK: u32 = 3 << 2;
pub const CMD_PROMISC: u32 = 1 << 4;
/// Linux `CMD_RX_PAUSE_IGNORE`.
pub const CMD_RX_PAUSE_IGNORE: u32 = 1 << 8;
/// Linux `CMD_HD_EN`, also EDK2 `GENET_UMAC_CMD_HD_EN`.
pub const CMD_HD_EN: u32 = 1 << 10;
pub const CMD_SW_RESET: u32 = 1 << 13;
pub const CMD_LCL_LOOP_EN: u32 = 1 << 15;
/// Linux `CMD_TX_PAUSE_IGNORE`.
pub const CMD_TX_PAUSE_IGNORE: u32 = 1 << 28;
pub const UMAC_MAC0: usize = 0x80C;
pub const UMAC_MAC1: usize = 0x810;
pub const UMAC_MAX_FRAME_LEN: usize = 0x814;
/// EDK2 `GENET_MAX_PACKET_SIZE` and FreeBSD use 1536.
pub const MAX_FRAME_LEN_VALUE: u32 = 1536;
/// Linux `UMAC_EEE_CTRL` (UniMAC offset 0x064), bit 3 `EEE_EN`.
pub const UMAC_EEE_CTRL: usize = 0x864;
pub const EEE_EN: u32 = 1 << 3;
pub const UMAC_TX_FLUSH: usize = 0xB34;
pub const UMAC_MIB_CTRL: usize = 0xD80;
/// Reset the receive, runt and transmit counters.
pub const MIB_RESET_ALL: u32 = 7;
pub const MDIO_CMD: usize = 0xE14;
pub const MDIO_START_BUSY: u32 = 1 << 29;
pub const MDIO_READ_FAILED: u32 = 1 << 28;
pub const MDIO_READ: u32 = 1 << 27;
pub const MDIO_WRITE: u32 = 1 << 26;
pub const MDIO_PHY_SHIFT: u32 = 21;
pub const MDIO_REG_SHIFT: u32 = 16;
/// Linux `mdio-bcm-unimac.c` `MDIO_CFG`: bit 0 selects clause 22 frames, the
/// rest (clock divider) keeps its value.
pub const MDIO_CFG: usize = 0xE18;
pub const MDIO_CFG_C22: u32 = 1 << 0;
pub const UMAC_MDF_CTRL: usize = 0xE50;

// Hardware filter block, which can steer frames into other rings. Linux
// `HFB_CTRL` and `HFB_FLT_ENABLE_V3PLUS` behind 0xFC00, the same place as in
// QEMU's register layout.
pub const HFB_CTRL: usize = 0xFC00;
pub const HFB_ENABLE_0: usize = 0xFC04;
pub const HFB_ENABLE_1: usize = 0xFC08;

// DMA engines. 256 descriptors of 3 words, then 17 rings, then shared registers.
pub const RDMA: usize = 0x2000;
pub const TDMA: usize = 0x4000;
pub const DESC_COUNT: usize = 256;
pub const DESC_WORDS: usize = 3;
pub const DESC_BYTES: usize = DESC_WORDS * 4;
pub const DESC_STATUS: usize = 0x0;
pub const DESC_ADDR_LO: usize = 0x4;
pub const DESC_ADDR_HI: usize = 0x8;

/// Ring 16, the default ring.
pub const RING: usize = 16;
const RING_REGS: usize = 0xC00 + 0x40 * RING;
pub const RX_WRITE_PTR: usize = RDMA + RING_REGS;
pub const RX_WRITE_PTR_HI: usize = RDMA + RING_REGS + 0x04;
pub const RX_PROD_INDEX: usize = RDMA + RING_REGS + 0x08;
pub const RX_CONS_INDEX: usize = RDMA + RING_REGS + 0x0C;
pub const RX_BUF_SIZE: usize = RDMA + RING_REGS + 0x10;
pub const RX_START: usize = RDMA + RING_REGS + 0x14;
pub const RX_END: usize = RDMA + RING_REGS + 0x1C;
pub const RX_MBUF_DONE: usize = RDMA + RING_REGS + 0x24;
pub const RX_XON_XOFF: usize = RDMA + RING_REGS + 0x28;
pub const RX_READ_PTR: usize = RDMA + RING_REGS + 0x2C;
pub const RX_READ_PTR_HI: usize = RDMA + RING_REGS + 0x30;
pub const TX_READ_PTR: usize = TDMA + RING_REGS;
pub const TX_READ_PTR_HI: usize = TDMA + RING_REGS + 0x04;
pub const TX_CONS_INDEX: usize = TDMA + RING_REGS + 0x08;
pub const TX_PROD_INDEX: usize = TDMA + RING_REGS + 0x0C;
pub const TX_BUF_SIZE: usize = TDMA + RING_REGS + 0x10;
pub const TX_START: usize = TDMA + RING_REGS + 0x14;
pub const TX_END: usize = TDMA + RING_REGS + 0x1C;
pub const TX_MBUF_DONE: usize = TDMA + RING_REGS + 0x24;
pub const TX_FLOW_PERIOD: usize = TDMA + RING_REGS + 0x28;
pub const TX_WRITE_PTR: usize = TDMA + RING_REGS + 0x2C;
pub const TX_WRITE_PTR_HI: usize = TDMA + RING_REGS + 0x30;

pub const DMA_RING_CFG: usize = 0x1040;
pub const DMA_CTRL: usize = 0x1044;
pub const DMA_STATUS: usize = 0x1048;
pub const DMA_SCB_BURST: usize = 0x104C;
/// Receive coalescing timeout of ring 16. Linux `DMA_RING0_TIMEOUT` is 0x2C
/// behind the shared registers, one word per ring.
pub const RX_TIMEOUT: usize = RDMA + 0x1040 + 0x2C + 4 * RING;
pub const DMA_EN: u32 = 1 << 0;
/// Ring enable bits start at bit 1, one for each of the 17 rings.
pub const DMA_RING_BUF_EN_ALL: u32 = 0x1FFFF << 1;
pub const DMA_RING_BUF_EN: u32 = 1 << (RING + 1);
/// Linux `DMA_DISABLED`.
pub const DMA_STATUS_DISABLED: u32 = 1 << 0;
/// Linux uses 8 instead of 16 on the BCM2711, FreeBSD and EDK2 write 8 too.
pub const SCB_BURST_BCM2711: u32 = 8;
/// Pause thresholds in descriptors, low in the upper half (Linux
/// `DMA_FC_THRESH_LO` 5 and `DMA_FC_THRESH_HI` 256 / 16, EDK2 the same).
pub const XON_XOFF_VALUE: u32 = (5 << 16) | (DESC_COUNT as u32 / 16);

// Descriptor and status block word.
pub const LEN_SHIFT: u32 = 16;
pub const LEN_MASK: u32 = 0xFFF;
pub const DESC_EOP: u32 = 1 << 14;
pub const DESC_SOP: u32 = 1 << 13;
/// Transmit queue tag, all six bits set (FreeBSD `GENET_TX_DESC_STATUS_QTAG_MASK`).
pub const DESC_TX_QTAG: u32 = 0x3F << 7;
/// The MAC appends the frame check sequence.
pub const DESC_TX_APPEND_CRC: u32 = 1 << 6;
/// Linux `DMA_RX_OV`, `_CRC_ERROR`, `_RXER`, `_NO` and `_LG`: bits 0 to 4.
pub const DESC_RX_ERRORS: u32 = 0x1F;
