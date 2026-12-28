# fe-genet, Gigabit Ethernet

* State on 29 December 2026: **written and reviewed**
* Paths: `crates/fe-genet`

## Task

GENET v5 at 0xFD580000 (size 0x10000), interrupts SPI 157 and 158 (GIC 189 and 190), PHY BCM54213PE at MDIO address 1, phy-mode "rgmii-rxid". Implement fe_hal::NetDevice. FreeBSD (sys/arm64/broadcom/genet), OpenBSD and NetBSD (bcmgenet) and EDK2 (BcmGenetDxe) have permissively licensed drivers with register names.
- Do not rely on anything the boot firmware set up: when the board boots from USB, the Ethernet block is in reset state or in an unknown state. Reset of the MAC and the buffer flush, stop of all DMA that may still run from an earlier owner, port control for the external gigabit PHY, RGMII out of band control with the right delay setting for rgmii-rxid (who adds the transmit delay and who the receive delay: work it out carefully and explain it in a comment, wrong delays mean that the link is up but no packet arrives), MAC address from the caller, maximum frame length, 64 byte status blocks switched off or handled, 2 byte alignment padding, broadcast and multicast reception (promiscuous or multicast filter, mDNS needs 224.0.0.251), checksum offload not needed.
- MDIO access with time limits, PHY identification, reset, auto-negotiation for 10, 100 and 1000 full and half duplex, RGMII delay settings in the PHY's shadow registers, link status by polling from NetDevice::poll and by interrupt when that is reliable, MAC speed and duplex follow the PHY. Energy efficient Ethernet off, it causes trouble.
- Default ring (16) for receive and transmit with 256 descriptors in the register space, 2 KiB receive buffers in DMA memory, receive with index handling that is right at the 16 bit wrap-around, error frames counted and dropped, overflow recovery, interrupt coalescing with modest values (low latency for interactive SSH, not more than a few thousand interrupts per second under load). Transmit copies into preallocated buffers, reclaims finished descriptors when sending and in poll, returns Busy when the ring is full, recovers a stalled ring.
- interrupt() acknowledges and masks receive until receive() has emptied the ring, then receive() unmasks it again without losing a frame that arrived in between (NAPI style). Explain why there is no race.
- Cost per packet matters: copy with whole words from uncached memory, look at as few uncached descriptor words as possible.
- The emulator model is hw_net_bcm2838_genet.c with include_hw_net_bcm2838_genet.h. Read it fully and make sure that your driver only depends on what it implements, but do everything the hardware needs.
Tests with a model of the controller and the PHY: rings over several wrap-arounds, bursts larger than the ring, error frames, link loss and return at another speed, a PHY that does not answer, transmit stall.

## Notes for users of this module

Create from a thread (sleeps, worst case about 0.6 s, does not wait for the link):
`fe_genet::Genet::<RawMmio, sync::RawSpin>::new(regs, &ENV, mac) -> Result<Self, GenetError>`
- regs: `RawMmio::new(mm::phys_to_virt(fe_genet::BASE as u64))`, BASE 0xFD58_0000, SIZE 0x10000, device memory. L: RawMutex + Send + Sync.
- mac: `boot_info().mac` (local-mac-address) or mailbox tag 0x00010003. Zero or group address gives BadMac.
- Errors (NotPresent{revision}, BadMac, NoMemory, Mdio, NoPhy): log and boot without network.
- DMA memory: two 512 KiB blocks.

Interrupt: `fe_genet::IRQ_DEFAULT` = 189, level high. Handler: `if nic.interrupt() { set flag; ENV.notify(key) }`. Do not register 190.

Threads (the driver starts none):
- Network thread: after interrupt() returned true, call receive(&mut [u8; 1536]) until None, then retry any Busy transmit.
- Call poll() about every 500 ms from a thread. Link changes and stalled rings are only handled there.

NetDevice: mac, link, receive -> Option<usize>, transmit(&[u8]) -> Result<(), NetError> (up to 1518 bytes, padded to 60, Busy/TooLong/LinkDown), interrupt, poll, stats. Extra: phy_id(). Constants: BASE, SIZE, IRQ_DEFAULT, IRQ_PRIORITY, MAX_FRAME, PHY_ADDRESS.

Pitfalls:
- Stopping receive() before None leaves the receive interrupt masked, so come back without waiting.
- On the board link().up stays false for a few seconds after new().
- All multicast is delivered, the stack must filter it.
- No checksum offload: the stack computes and verifies checksums.
- In QEMU every boot logs "warn: genet: PHY reset bit did not clear" and new() takes 0.5 s. That is expected there only.

README.md has a full kernel setup example. It type-checks against stand-ins with the current kernel signatures, not against the kernel itself.

## Known gaps

* No hardware multicast filter: the MAC runs promiscuous and other stations' unicast is dropped in software
* Link changes are found by polling only, no link interrupt
* No checksum offload, jumbo frames, scatter gather, extra queues, Wake on LAN, pause settings or PHY LED configuration
* Frames are copied under the ring spin lock, so interrupts on that core are masked for one frame copy
* The QEMU harness is not part of the repository. It is in the genet target directory under tmp/qemu-harness if the integrator wants it in xtask
* No public register manual for GENET exists and the PHY datasheet was not used: values rest on the BSD, EDK2 and Linux-checked sources

## Not checked on hardware

* Nothing has run on a real Raspberry Pi 4
* Which misc shadow bit is the PHY receive clock delay: Linux says bit 8, the BSDs and EDK2 say bit 9. Bit 8 is set, bit 9 is left at its reset value. If the link is up but no frame arrives, look here first
* Real timing of DMA stop, PHY reset, MDIO transactions and negotiation
* MDIO works with the reset default clock divider (MDIO_CFG is not written)
* The PHY is out of hardware reset at boot. No reset GPIO is driven, and a held PHY would give NoPhy
* Receive status block error bits and length behave on silicon as described
* Recovery from a stalled transmit ring or stuck receive path, and overflow discard counting: only the software model provokes them, QEMU cannot
* Pause frame behaviour and the XON/XOFF thresholds
* PHY LEDs behave acceptably with their reset settings (the device tree led-modes are not programmed)

## Remarks on the contract

* Env::dma_rmb is documented only as ordering later reads after a register read. The driver also needs it to keep a later register write behind earlier DMA buffer reads before it frees a slot. The kernel's dsb ld does this, please keep it at least dmb ld and ideally say so in the trait
* NetDevice has no call to join multicast groups, so a hardware filter cannot be offered and the driver is promiscuous
* QEMU note, not a contract change: its model reads MAC1 bytes 4 and 5 swapped, which only changes what 'info network' shows

## Remarks of the review

* Nothing has run on a real Raspberry Pi 4
* PHY receive clock delay bit: Linux brcmphy.h says 0x0100 (used here), FreeBSD, NetBSD, OpenBSD and EDK2 use 0x0200, which Linux names force auto MDIX. If the link is up but no frame arrives, check this first
* The PHY wake from IDDQ, the receive buffer flush and the MDIO clause 22 bit are exercised only against the software model. QEMU accepts the writes but does not model them
* Real timing of DMA stop, PHY reset, MDIO and negotiation, the 128 frame coalescing headroom, pause thresholds and PHY LED behaviour are unverified
* Interrupt rate can reach about 12000/s in a line rate flood of minimum size frames if the reader keeps up
* Gaps: no hardware multicast filter (promiscuous, filtered in software), link changes by polling only, no checksum offload, one queue each way, MDIO clock divider left as found, no PHY LED setup
* Contract: Env::dma_rmb must also order later register writes after earlier buffer reads. The kernel uses dsb ld, which does, but the trait doc does not say so
* Contract: NetDevice has no call to join multicast groups, so a hardware filter cannot be offered
* The QEMU harness is not part of the repository. It is in $FERRITE_BUILD/target/genet/tmp/qemu-harness if xtask should take it over
* The README kernel example was checked against the kernel's names and signatures by reading, I did not compile it
