//! The data path: ring 16 in both directions.
//!
//! Indices are 16 bit counters that wrap, `index % 256` is the descriptor and
//! buffer slot. The ring is empty when producer and consumer are equal and
//! holds `producer - consumer` frames (modulo 2^16).

use crate::regs::*;
use crate::{BUF_SIZE, Genet, MAX_FRAME, TSB_LEN};
use core::sync::atomic::Ordering::Relaxed;
use fe_hal::{DmaBuf, Mmio, NetError, RawMutex};

/// Status block plus alignment padding before a received frame.
const RX_HEADER: usize = TSB_LEN + 2;
/// Destination, source and type.
const ETH_HEADER: usize = 14;
/// Shortest frame on the wire without its check sequence.
const MIN_FRAME: usize = 60;
/// Longest frame accepted, without the check sequence.
const MAX_RX_FRAME: usize = 1536;
/// One slot stays free, as in the other drivers for this block.
const TX_LIMIT: u16 = DESC_COUNT as u16 - 1;
/// Slots one call may throw away before it hands the processor back.
const RX_BUDGET: usize = 2 * DESC_COUNT;
/// The hardware's discard counter is cleared before it can saturate (Linux does the same).
const DISCARD_CLEAR_AT: u16 = 0xC000;

pub(crate) struct RxRing {
    pub prod: u16,
    pub cons: u16,
    /// Set while the rings are rebuilt.
    pub stopped: bool,
    /// The hardware reported something impossible, poll rebuilds the rings.
    pub broken: bool,
    pub discards_seen: u16,
}

pub(crate) struct TxRing {
    pub prod: u16,
    pub cons: u16,
    pub stopped: bool,
    pub broken: bool,
}

impl TxRing {
    pub fn in_flight(&self) -> u16 {
        self.prod.wrapping_sub(self.cons)
    }
}

fn slot_offset(index: u16) -> usize {
    index as usize % DESC_COUNT * BUF_SIZE
}

/// Copies `frame` to the 8 byte aligned offset `at` in whole words and fills
/// with zeros up to `total` bytes (rounded up to a word).
fn copy_to_dma(dma: &DmaBuf, mut at: usize, frame: &[u8], total: usize) {
    let end = at + total;
    let (words, rest) = frame.as_chunks::<8>();
    for word in words {
        dma.write(at, u64::from_ne_bytes(*word));
        at += 8;
    }
    if !rest.is_empty() {
        let mut word = [0; 8];
        word[..rest.len()].copy_from_slice(rest);
        dma.write(at, u64::from_ne_bytes(word));
        at += 8;
    }
    while at < end {
        dma.write(at, 0u64);
        at += 8;
    }
}

impl<M: Mmio, L: RawMutex + Send + Sync> Genet<M, L> {
    /// Reads the producer index and the discard count.
    pub(crate) fn rx_refresh(&self, rx: &mut RxRing) {
        let raw = self.regs.read32(RX_PROD_INDEX);
        self.env.dma_rmb();
        let prod = raw as u16;

        let discards = (raw >> 16) as u16;
        if discards != rx.discards_seen {
            let new = discards.checked_sub(rx.discards_seen).unwrap_or(discards);
            self.stats.rx_errors.fetch_add(new as u64, Relaxed);
            rx.discards_seen = discards;
            if discards >= DISCARD_CLEAR_AT {
                // Linux writes 0 here, so the hardware cannot take the index
                // half. Writing the index back is right even if it can.
                self.regs.write32(RX_PROD_INDEX, prod as u32);
                rx.discards_seen = 0;
            }
        }

        if prod.wrapping_sub(rx.cons) as usize > DESC_COUNT {
            rx.broken = true;
            rx.cons = prod;
            self.regs.write32(RX_CONS_INDEX, prod as u32);
        }
        rx.prod = prod;
    }

    /// Copies the frame in the slot of `index`. `None` when it is dropped.
    fn rx_take(&self, index: u16, buf: &mut [u8]) -> Option<usize> {
        let dma: &DmaBuf = &self.rx_buffers;
        let at = slot_offset(index);
        // `poll` on another core may have been the one that read the index.
        self.env.dma_rmb();
        // The status block starts with the same word as the descriptor.
        let status: u32 = dma.read(at);
        let len = ((status >> LEN_SHIFT) & LEN_MASK) as usize;
        let whole = DESC_SOP | DESC_EOP;
        let n = len.wrapping_sub(RX_HEADER);
        if status & whole != whole
            || status & DESC_RX_ERRORS != 0
            || !(RX_HEADER + ETH_HEADER..=BUF_SIZE).contains(&len)
            || n > MAX_RX_FRAME
            || n > buf.len()
        {
            self.stats.rx_errors.fetch_add(1, Relaxed);
            return None;
        }
        // The first word behind the status block: 2 bytes of padding and the
        // destination address.
        let mut at = at + TSB_LEN;
        let first = dma.read::<u64>(at).to_ne_bytes();
        let destination = &first[2..];
        if destination[0] & 1 == 0 && destination != self.mac {
            return None;
        }
        buf[..6].copy_from_slice(destination);
        // Whole words first: a copy of fixed size needs no call to memcpy.
        let (words, rest) = buf[6..n].as_chunks_mut::<8>();
        for word in words {
            at += 8;
            *word = dma.read::<u64>(at).to_ne_bytes();
        }
        if !rest.is_empty() {
            let word = dma.read::<u64>(at + 8).to_ne_bytes();
            rest.copy_from_slice(&word[..rest.len()]);
        }
        Some(n)
    }

    /// Why no frame is lost between the last look and the sleep: the interrupt
    /// handler only masks, and only this function unmasks. It does so after it
    /// saw the ring empty, in this order: clear the status bit, unmask, read
    /// the producer index again. The hardware advances the index before it
    /// raises the status bit. A frame whose bit was cleared here was therefore
    /// visible to the second read. A later frame sets the bit after the clear
    /// and interrupts because the line is open.
    pub(crate) fn rx_next(&self, buf: &mut [u8]) -> Option<usize> {
        let mut rx = self.rx.lock();
        if rx.stopped {
            return None;
        }
        let mut budget = RX_BUDGET;
        loop {
            if rx.cons == rx.prod {
                self.rx_refresh(&mut rx);
                if rx.cons == rx.prod {
                    self.regs.write32(INTRL0_CLEAR, IRQ_RXDMA_DONE);
                    self.regs.write32(INTRL0_MASK_CLEAR, IRQ_RXDMA_DONE);
                    self.rx_refresh(&mut rx);
                    if rx.cons == rx.prod {
                        return None;
                    }
                    self.regs.write32(INTRL0_MASK_SET, IRQ_RXDMA_DONE);
                }
            }
            if budget == 0 {
                // Raise the interrupt ourselves so the rest is not forgotten.
                self.regs.write32(INTRL0_SET, IRQ_RXDMA_DONE);
                self.regs.write32(INTRL0_MASK_CLEAR, IRQ_RXDMA_DONE);
                return None;
            }
            budget -= 1;
            let taken = self.rx_take(rx.cons, buf);
            rx.cons = rx.cons.wrapping_add(1);
            // The copy must be done before the device may use the slot again.
            // The load barrier (`dmb ld`) also holds back the later store.
            self.env.dma_rmb();
            self.regs.write32(RX_CONS_INDEX, rx.cons as u32);
            if let Some(n) = taken {
                self.stats.rx_packets.fetch_add(1, Relaxed);
                self.stats.rx_bytes.fetch_add(n as u64, Relaxed);
                return Some(n);
            }
        }
    }

    /// Reads the consumer index. An index outside of what was queued is not believed.
    pub(crate) fn tx_reclaim(&self, tx: &mut TxRing) {
        let cons = self.regs.read32(TX_CONS_INDEX) as u16;
        if cons.wrapping_sub(tx.cons) <= tx.in_flight() {
            tx.cons = cons;
        } else {
            tx.broken = true;
        }
    }

    pub(crate) fn tx_send(&self, frame: &[u8]) -> Result<(), NetError> {
        if frame.len() > MAX_FRAME {
            return Err(NetError::TooLong);
        }
        if !self.link_up() {
            return Err(NetError::LinkDown);
        }
        let mut tx = self.tx.lock();
        if tx.stopped {
            return Err(NetError::Busy);
        }
        if tx.in_flight() >= TX_LIMIT {
            self.tx_reclaim(&mut tx);
            if tx.in_flight() >= TX_LIMIT {
                // Ask for an interrupt, then look once more so that a frame
                // that finished in between is not waited for.
                self.regs.write32(INTRL0_CLEAR, IRQ_TXDMA_DONE);
                self.regs.write32(INTRL0_MASK_CLEAR, IRQ_TXDMA_DONE);
                self.tx_reclaim(&mut tx);
                if tx.in_flight() >= TX_LIMIT {
                    return Err(NetError::Busy);
                }
            }
        }
        let len = frame.len().max(MIN_FRAME);
        // The status block in front of the frame stays zero from the
        // allocation on: no checksum offload.
        copy_to_dma(&self.tx_buffers, slot_offset(tx.prod) + TSB_LEN, frame, len);
        self.env.dma_wmb();
        let status = (((TSB_LEN + len) as u32) << LEN_SHIFT)
            | DESC_TX_QTAG
            | DESC_SOP
            | DESC_EOP
            | DESC_TX_APPEND_CRC;
        let desc = TDMA + tx.prod as usize % DESC_COUNT * DESC_BYTES;
        self.regs.write32(desc + DESC_STATUS, status);
        tx.prod = tx.prod.wrapping_add(1);
        self.regs.write32(TX_PROD_INDEX, tx.prod as u32);
        self.stats.tx_packets.fetch_add(1, Relaxed);
        self.stats.tx_bytes.fetch_add(len as u64, Relaxed);
        Ok(())
    }
}
