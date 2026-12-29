//! The card slot.

use super::{block, board};
use crate::env::ENV;
use crate::mm::phys_to_virt;
use crate::sync::{RawSpin, SpinLock};
use crate::{irq, sched};
use alloc::format;
use alloc::sync::Arc;
use fe_bcm::{ClockId, Firmware};
use fe_hal::RawMmio;
use fe_sd::{Config, SdCard};

/// Both controllers share this line.
const IRQ: u32 = 158;
const EMMC2: u64 = 0xFE34_0000;
const ARASAN: u64 = 0xFE30_0000;

type Card = SdCard<RawMmio, RawSpin>;

static CARD: SpinLock<Option<Arc<Card>>> = SpinLock::new(None);

fn clock(id: ClockId, default: u32) -> u32 {
    board::mailbox()
        .and_then(|m| m.clock_rate(id).ok())
        .unwrap_or(default)
}

fn open(base: u64, config: Config) -> Option<Arc<Card>> {
    // SAFETY: all peripherals are in the linear map as device memory.
    let regs = unsafe { RawMmio::new(phys_to_virt(base)) };
    match Card::new(regs, &ENV, config) {
        Ok(c) => Some(Arc::new(c)),
        Err(e) => {
            debug!("sd: {e}");
            None
        }
    }
}

fn find() -> Option<Arc<Card>> {
    // The emulator puts the card on the older controller. On the board that one belongs to the Wi-Fi chip.
    if board::is_emulated() {
        open(ARASAN, Config::arasan(clock(ClockId::Emmc, 50_000_000)))
    } else {
        open(EMMC2, Config::emmc2(clock(ClockId::Emmc2, 100_000_000)))
    }
}

fn watch() {
    loop {
        let Some(card) = find() else {
            sched::sleep_ns(3_000_000_000);
            continue;
        };
        *CARD.lock() = Some(card.clone());
        let info = card.info();
        let text = format!("an SD card \"{}\"", info.name());
        let name = match block::add_disk("sd", card.clone(), &text) {
            Ok(n) => n,
            Err(e) => {
                error!("sd: {}", e.message());
                let old = CARD.lock().take();
                drop(old);
                sched::sleep_ns(3_000_000_000);
                continue;
            }
        };
        while card.poll() {
            sched::sleep_ns(1_000_000_000);
        }
        block::remove_disk(&name);
        let old = CARD.lock().take();
        drop(old);
    }
}

pub fn init() {
    irq::register(IRQ, 0, || {
        if let Some(c) = &*CARD.lock() {
            c.interrupt();
        }
    });
    if sched::spawn("[sd]", sched::Class::Fair, watch).is_err() {
        error!("sd: no memory for the thread");
    }
}
