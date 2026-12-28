# fe-genet

Driver for the Gigabit Ethernet controller of the Raspberry Pi 4 (GENET v5 in the BCM2711) and its
external PHY (BCM54213PE, MDIO address 1, RGMII). It implements `fe_hal::NetDevice`.

## What it does

- Takes the block over from whatever state it is in: held in reset, DMA of an earlier owner still
  running, old frames in the receive buffer, other bits in the DMA control registers.
- Wakes a PHY that was left powered down (BMCR power down and the Broadcom IDDQ bits) and selects
  clause 22 on MDIO.
- Uses the default ring (16) in both directions with 256 descriptors and 2 KiB buffers from `dma_alloc`.
- Resets the PHY, sets the RGMII delays for `rgmii-rxid`, switches energy efficient Ethernet off and
  negotiates 10, 100 or 1000 Mbit/s, full or half duplex, with pause frames.
- Follows link changes in `poll` and sets MAC speed, duplex and pause to match.
- Runs promiscuous and drops unicast frames of other stations in software, so broadcast and every
  multicast group (mDNS included) arrive.
- Counts and drops bad frames, counts frames the hardware discarded, rebuilds a stalled ring.

## Setup in the kernel

| | |
|---|---|
| registers | `0xFD58_0000`, `0x1_0000` bytes, mapped as device memory (`fe_genet::BASE`, `SIZE`) |
| interrupt | GIC 189 (SPI 157), level, active high (`IRQ_DEFAULT`) |
| second interrupt | GIC 190 (SPI 158), not used, do not register it |
| DMA memory | two blocks of 512 KiB |
| MAC address | from the caller: device tree `local-mac-address`, or mailbox tag `0x00010003` |
| lock type | the interrupt masking spin lock, `sync::RawSpin` |

```rust
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, Ordering};
use fe_genet::Genet;
use fe_hal::{Env, NetDevice, RawMmio};

use crate::env::ENV;
use crate::sync::RawSpin;
use crate::{irq, mm, sched};

static WORK: AtomicBool = AtomicBool::new(false);

/// Call from a thread, it sleeps for up to about 0.6 s.
pub fn start(mac: [u8; 6]) {
    // SAFETY: the kernel maps the GENET window as device memory.
    let regs = unsafe { RawMmio::new(mm::phys_to_virt(fe_genet::BASE as u64)) };
    let nic = match Genet::<RawMmio, RawSpin>::new(regs, &ENV, mac) {
        Ok(nic) => Arc::new(nic),
        Err(e) => {
            warn!("genet: {e}");
            return;
        }
    };

    let handler = nic.clone();
    irq::register(fe_genet::IRQ_DEFAULT, 0, move || {
        if handler.interrupt() {
            WORK.store(true, Ordering::Release);
            ENV.notify(WORK.as_ptr() as usize);
        }
    });

    let rx = nic.clone();
    let network = sched::spawn("[net]", sched::Class::Fair, move || {
        let mut frame = [0; 1536];
        loop {
            ENV.block_on(WORK.as_ptr() as usize, 500_000, &mut || {
                WORK.swap(false, Ordering::Acquire)
            });
            // Read until `None`, that is what arms the receive interrupt again.
            while let Some(n) = rx.receive(&mut frame) {
                stack_input(&frame[..n]);
            }
            // Send here what `transmit` refused with `Busy`.
        }
    });
    let watch = sched::spawn("[link]", sched::Class::Fair, move || {
        loop {
            ENV.sleep_us(500_000);
            nic.poll();
        }
    });
    if network.is_err() || watch.is_err() {
        warn!("genet: cannot start the network threads");
    }
}
```

`stack_input` stands for the network stack. Rules for the caller:

- After `interrupt` returned true, call `receive` until it returns `None`. Until then the receive
  interrupt stays masked. To give up the processor in a flood, come back later without waiting.
- `transmit` returns `Busy` when the ring is full. It has then asked for an interrupt, after which
  `interrupt` returns true. `LinkDown` is returned while there is no link.
- `transmit` takes up to 1518 bytes without the check sequence and pads short frames to 60.
- `poll` must run about twice a second. Link changes are only seen there.
- `interrupt` takes no lock. `new`, `poll` and `drop` run in thread context.
- `Env::dma_rmb` must also keep later register writes behind earlier reads (`dmb ld` or `dsb ld`
  does, the kernel uses `dsb ld`).

## Why no receive interrupt gets lost

The handler only masks. Only `receive` unmasks, and only after it saw the ring empty, in this order:
clear the status bit, unmask, read the producer index again. The hardware advances the index before it
raises the status bit. A frame whose bit was cleared by that write was visible to the second read. A
later frame sets the bit again while the line is open.

## RGMII delays

Each clock needs its 2 ns delay exactly once. In `rgmii-rxid` the PHY delays the receive clock
(auxiliary control shadow 7, bit 8). The MAC delays the transmit clock (`ID_MODE_DISABLE` clear in
`EXT_RGMII_OOB_CTRL`), so the PHY's transmit delay is off (shadow `0x1C` register 3, bit 9). Wrong
delays give a link that is up and passes no frames.

## Link detection

By polling only. The PHY of the Pi 4 is external, and the link interrupts of the GENET are not a
dependable sign of its state, so they stay masked.

## QEMU and the board

One code path serves both. Differences that show:

- QEMU keeps the PHY reset bit set, so `new` waits the full 0.5 s and logs
  `warn: genet: PHY reset bit did not clear`. On the board this message means a fault.
- QEMU reports the link up at once. A real partner takes a few seconds to negotiate.
- QEMU does not model RGMII delays, clocks or speed. It holds frames back when the ring is full
  instead of dropping them.

## Interrupt rate

The receive interrupt comes after 128 frames or about 250 us after the first one. That is at most
about 4000 a second up to 500000 frames a second. A flood of minimum size frames at full line rate,
with a reader that keeps up, gives about 12000. The transmit interrupt is only open while the ring
is full.

## Limits

- One queue each way, no checksum offload, no scatter gather, no jumbo frames.
- No multicast filter in hardware: all multicast traffic reaches the processor.
- No pause, power saving or Wake on LAN controls. The PHY LEDs keep their reset setting.
- Frames are copied while a ring lock is held, so interrupts on that core are masked for the time of
  one copy.
- `drop` keeps the DMA buffers allocated if the engines do not report that they stopped.

## Not verified on hardware

Nothing here has run on a real board. The points most likely to matter:

- The receive clock delay bit. Linux names bit 8 (`0x0100`) of the misc shadow register, FreeBSD,
  NetBSD, OpenBSD and EDK2 name bit 9 (`0x0200`). The driver sets bit 8 and leaves bit 9 alone.
- How long the hardware takes to stop DMA, reset the PHY and answer on MDIO.
- Waking the PHY from the deep power down, flushing the receive buffer and the MDIO clause bit
  follow Linux and are only exercised against the software model.
- That 128 frames of headroom are right. The number trades interrupt rate against ring space.
- That the receive status block carries the same length and error bits as described.
- Ring recovery after a stall or a stuck receive buffer: only the software model can provoke it.

## Tests

`cargo test -p fe-genet` runs the driver against a model of the controller, PHY and cable in
`tests/model`. The model has its own copy of the register numbers, takes time for MDIO, DMA stop and
negotiation, loses frames with wrong delays and can hang or return nonsense.

Register offsets and sequences come from FreeBSD `if_genet.c` and `brgphy.c`, NetBSD and OpenBSD
`bcmgenet` and EDK2 `BcmGenetDxe`. Values only found in Linux sources are marked as such where they
are defined. No GPL code was copied.
