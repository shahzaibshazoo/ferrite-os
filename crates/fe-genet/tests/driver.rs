//! The driver against the software model of the controller, PHY and cable.

mod model;

use fe_genet::GenetError;
use fe_hal::{Env, LinkState, NetDevice, NetError};
use model::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const INT_CLEAR: usize = 0x208;
const INT_MASK_STATUS: usize = 0x20C;
const INT_MASK_CLEAR: usize = 0x214;
const OOB: usize = 0x08C;
const UMAC_CMD: usize = 0x808;
const IRQ_RX: u32 = 1 << 13;
const IRQ_TX: u32 = 1 << 16;

#[test]
fn takes_over_a_block_that_the_firmware_left_running() {
    let model = Model::new(Some(Partner::GIGABIT));
    model.leave_dirty(0xFFF0, 0x1234);
    model.with(|s| s.sticky_indices = true);
    let nic = open(&model).unwrap();
    assert_eq!(nic.mac(), MAC);
    assert_eq!(nic.phy_id(), 0x600D_84A2);
    assert!(!nic.link().up, "negotiation is not over yet");
    assert_eq!(nic.transmit(&frame(0, 100)), Err(NetError::LinkDown));
    run(&model, &nic, 3_500_000);
    assert!(nic.link().up);

    // Interrupts: receive open, everything else shut.
    assert_eq!(model.reg(INT_MASK_STATUS), !IRQ_RX);
    assert_eq!(model.reg(0x004), 3, "external gigabit PHY");
    assert_eq!(model.reg(0x814), 1536);
    assert_eq!(model.reg(0x300) & 7, 3, "status block and alignment");
    assert_eq!(model.reg(0x600) & 1, 1);
    assert_eq!(model.reg(0x80C), 0xDCA6_3212);
    assert_eq!(model.reg(0x810), 0x3456);
    model.with(|s| {
        assert_eq!(s.phy.resets, 1);
        assert_ne!(s.phy.aux_misc & 0x0100, 0, "PHY delays the receive clock");
        assert_eq!(s.phy.aux_misc & 0x0080, 0x0080, "other bits survive");
        assert_eq!(s.phy.clk_ctrl & 0x0200, 0, "PHY does not delay transmit");
        assert_eq!(s.phy.mmd[&(7, 0x3C)], 0, "EEE not advertised");
        assert_eq!(s.phy.mmd[&(7, 0x803D)] & 0xC000, 0);
        assert_eq!(s.phy.advertise, 0x0DE1);
        assert_eq!(s.phy.ctrl1000, 0x0300);
    });

    // Both directions work, from indices that could not be reset.
    for i in 0..600 {
        model.inject(&frame(i, 200));
        assert_eq!(drain(&nic), [frame(i, 200)], "frame {i}");
        nic.transmit(&frame(i, 200)).unwrap();
        model.env.delay_us(5);
        assert_eq!(model.sent(), [frame(i, 200)], "frame {i}");
    }
    model.with(|s| assert_eq!((s.stray_dma, s.tx_garbled, s.rx_garbled), (0, 0, 0)));
}

#[test]
fn works_with_the_shortcuts_of_qemu() {
    let model = Model::qemu();
    let nic = open(&model).unwrap();
    assert_eq!(
        nic.link(),
        LinkState {
            up: true,
            mbps: 1000,
            full_duplex: true
        }
    );
    assert!(model.env.logged("reset bit did not clear"));
    for i in 0..1000 {
        model.inject(&frame(i, 60 + i as usize % 1400));
        assert!(model.irq());
        assert!(nic.interrupt());
        assert!(!model.irq());
        assert_eq!(drain(&nic), [frame(i, 60 + i as usize % 1400)]);
        nic.transmit(&frame(i, 300)).unwrap();
        assert_eq!(model.sent(), [frame(i, 300)]);
    }
    model.with(|s| assert_eq!(s.stray_dma, 0));
    assert_eq!(nic.stats().rx_errors, 0);
}

#[test]
fn refuses_what_is_not_there() {
    let model = Model::new(None);
    for revision in [0, u32::MAX, 0x0500_0000] {
        model.with(|s| s.regs.insert(0, revision));
        assert_eq!(
            open(&model).err(),
            Some(GenetError::NotPresent { revision })
        );
    }
    let model = Model::new(None);
    for mac in [[0; 6], [1, 0, 0x5E, 0, 0, 1]] {
        let err = Nic::new(Bus(model.clone()), model.env, mac).err();
        assert_eq!(err, Some(GenetError::BadMac));
    }
}

#[test]
fn a_phy_that_does_not_answer_ends_in_an_error() {
    for (fault, error) in [
        (PhyFault::Absent, GenetError::NoPhy),
        (PhyFault::Hang, GenetError::Mdio),
    ] {
        let model = Model::new(Some(Partner::GIGABIT));
        model.with(|s| s.phy.fault = fault);
        let start = model.env.now_us();
        assert_eq!(open(&model).err(), Some(error), "{fault:?}");
        assert!(model.env.now_us() - start < 500_000, "bounded");
        assert_eq!(model.env.live_dma(), 0);
        assert_eq!(model.reg(INT_MASK_STATUS), u32::MAX);
        assert_eq!(model.reg(UMAC_CMD) & 3, 0);
    }
}

#[test]
fn a_phy_that_goes_silent_takes_the_link_down() {
    let (model, nic) = up(Partner::GIGABIT);
    for fault in [PhyFault::Hang, PhyFault::Absent] {
        model.with(|s| s.phy.fault = fault);
        let start = model.env.now_us();
        nic.poll();
        assert!(model.env.now_us() - start < 100_000);
        assert!(!nic.link().up);
        assert_eq!(nic.transmit(&frame(0, 100)), Err(NetError::LinkDown));
        model.with(|s| s.phy.fault = PhyFault::None);
        run(&model, &nic, 1_000_000);
        assert!(nic.link().up);
    }
}

#[test]
fn out_of_dma_memory_leaves_nothing_running() {
    for allowed in [0, 1] {
        let model = Model::new(Some(Partner::GIGABIT));
        *model.env.allocations_left.lock().unwrap() = allowed;
        assert_eq!(open(&model).err(), Some(GenetError::NoMemory));
        assert_eq!(model.env.live_dma(), 0);
        assert_eq!(model.reg(0x2000 + 0x1044) & 1, 0);
    }
}

#[test]
fn drop_stops_the_engines_before_it_frees() {
    let (model, nic) = up(Partner::GIGABIT);
    assert_eq!(model.env.live_dma(), 2);
    drop(nic);
    assert_eq!(model.env.live_dma(), 0);
    assert_eq!(model.reg(0x2000 + 0x1044) & 1, 0);
    assert_eq!(model.reg(0x4000 + 0x1044) & 1, 0);
    assert_eq!(model.reg(INT_MASK_STATUS), u32::MAX);

    // An engine that never reports stopped keeps its memory.
    let (model, nic) = up(Partner::GIGABIT);
    model.with(|s| s.dma_never_stops = true);
    drop(nic);
    assert_eq!(model.env.live_dma(), 2);
    assert!(model.env.logged("not freed"));
}

#[test]
fn receives_through_every_wrap_of_ring_and_index() {
    let model = Model::new(Some(Partner::GIGABIT));
    model.leave_dirty(0xFF00, 0);
    model.with(|s| s.sticky_indices = true);
    let nic = open(&model).unwrap();
    run(&model, &nic, 3_500_000);
    let mut buf = [0; 1536];
    let mut seq = 0;
    // More than 2^16 frames in bursts of changing size and length.
    while seq < 70_000 {
        let burst = 1 + seq % 251;
        for i in 0..burst {
            model.inject(&frame(seq + i, 60 + (seq + i) as usize % 97));
        }
        for i in 0..burst {
            let n = nic.receive(&mut buf).expect("frame");
            assert_eq!(buf[..n], frame(seq + i, 60 + (seq + i) as usize % 97));
        }
        assert_eq!(nic.receive(&mut buf), None);
        seq += burst;
    }
    let stats = nic.stats();
    assert_eq!((stats.rx_packets, stats.rx_errors), (seq as u64, 0));
    model.with(|s| assert_eq!(s.stray_dma, 0));
}

#[test]
fn every_length_arrives_unchanged() {
    let (model, nic) = up(Partner::GIGABIT);
    for len in 14..=1536 {
        model.inject(&frame(len as u32, len));
        assert_eq!(drain(&nic), [frame(len as u32, len)], "length {len}");
    }
    // Nothing of the buffer past the frame is written.
    let mut buf = [0xEE; 1600];
    model.inject(&frame(1, 61));
    assert_eq!(nic.receive(&mut buf), Some(61));
    assert!(buf[61..].iter().all(|&b| b == 0xEE));
}

#[test]
fn a_burst_larger_than_the_ring_drops_the_rest_and_recovers() {
    let (model, nic) = up(Partner::GIGABIT);
    for round in 0..3 {
        for i in 0..600 {
            model.inject(&frame(i, 100));
        }
        let got = drain(&nic);
        assert_eq!(got.len(), 256, "round {round}");
        assert_eq!(got[255], frame(255, 100));
        assert_eq!(nic.stats().rx_errors, 344 * (round + 1));
        model.inject(&frame(9999, 100));
        assert_eq!(drain(&nic), [frame(9999, 100)]);
    }
}

#[test]
fn the_discard_counter_is_cleared_without_losing_the_ring_position() {
    // With an index that can be written and with one that cannot.
    for sticky in [false, true] {
        let (model, nic) = up(Partner::GIGABIT);
        model.with(|s| s.sticky_indices = sticky);
        let resets = model.with(|s| s.mac_resets);
        // An odd frame first, so that the index is not a multiple of the
        // ring size when the counter is cleared.
        model.inject(&frame(0, 60));
        assert_eq!(drain(&nic).len(), 1);
        for round in 0..200 {
            for i in 0..600 {
                model.inject(&frame(round + i, 60));
            }
            let got = drain(&nic);
            assert_eq!(got.len(), 256, "round {round}, sticky {sticky}");
            for (i, f) in got.iter().enumerate() {
                assert_eq!(*f, frame(round + i as u32, 60), "round {round}");
            }
        }
        // 68800 discards are more than the 16 bit counter holds.
        assert_eq!(nic.stats().rx_errors, 344 * 200);
        run(&model, &nic, 3_000_000);
        assert_eq!(model.with(|s| s.mac_resets), resets, "no rebuild needed");
    }
}

#[test]
fn bad_frames_are_counted_and_skipped() {
    let (model, nic) = up(Partner::GIGABIT);
    let bad = [
        // CRC error, overrun, receive error, odd number of nibbles, too long.
        (SOP_EOP | 0x02, None),
        (SOP_EOP | 0x01, None),
        (SOP_EOP | 0x04, None),
        (SOP_EOP | 0x08, None),
        (SOP_EOP | 0x10, None),
        // Fragments of a frame larger than a buffer.
        (0x2000, None),
        (0x4000, None),
        (0, None),
        // Lengths that cannot be.
        (SOP_EOP, Some(0)),
        (SOP_EOP, Some(65)),
        (SOP_EOP, Some(79)),
        (SOP_EOP, Some(2049)),
        (SOP_EOP, Some(0xFFF)),
        (SOP_EOP, Some(66 + 1537)),
    ];
    for (i, &(flags, length)) in bad.iter().enumerate() {
        model.wire(WireFrame {
            data: frame(i as u32, 100),
            flags,
            length,
        });
        model.inject(&frame(i as u32, 100));
        assert_eq!(drain(&nic), [frame(i as u32, 100)], "case {i}");
        assert_eq!(nic.stats().rx_errors, i as u64 + 1, "case {i}");
    }
    // A flood of nothing but errors hands the processor back and interrupts again.
    model.with(|s| s.immediate_rx_irq = true);
    for _ in 0..256 {
        model.wire(WireFrame {
            data: frame(0, 100),
            flags: SOP_EOP | 2,
            length: None,
        });
    }
    assert_eq!(drain(&nic).len(), 0);
    model.inject(&frame(5, 100));
    assert_eq!(drain(&nic), [frame(5, 100)]);
}

#[test]
fn keeps_multicast_and_broadcast_and_drops_other_stations() {
    let (model, nic) = up(Partner::GIGABIT);
    let to = |dst: [u8; 6]| {
        let mut f = frame(1, 100);
        f[..6].copy_from_slice(&dst);
        f
    };
    let mdns = to([0x01, 0x00, 0x5E, 0x00, 0x00, 0xFB]);
    let v6 = to([0x33, 0x33, 0, 0, 0, 1]);
    let all = to([0xFF; 6]);
    let other = to([0xDC, 0xA6, 0x32, 0x12, 0x34, 0x57]);
    for f in [&mdns, &v6, &other, &all] {
        model.inject(f);
    }
    assert_eq!(drain(&nic), [mdns, v6, all]);
    assert_eq!(nic.stats().rx_errors, 0);
}

#[test]
fn a_frame_that_arrives_while_the_ring_is_rearmed_is_not_lost() {
    for immediate in [true, false] {
        for trigger in [
            Trigger::BeforeWrite(INT_CLEAR, IRQ_RX),
            Trigger::AfterWrite(INT_CLEAR, IRQ_RX),
            Trigger::BeforeWrite(INT_MASK_CLEAR, IRQ_RX),
            Trigger::AfterWrite(INT_MASK_CLEAR, IRQ_RX),
        ] {
            let (model, nic) = up(Partner::GIGABIT);
            model.with(|s| s.immediate_rx_irq = immediate);
            model.inject(&frame(1, 100));
            model.env.delay_us(300);
            assert!(model.irq());
            assert!(nic.interrupt());
            assert!(!model.irq());
            let late = WireFrame {
                data: frame(2, 100),
                flags: SOP_EOP,
                length: None,
            };
            model.with(|s| s.hooks.push((trigger, late)));
            let mut got = drain(&nic);
            model.with(|s| assert!(s.hooks.is_empty()));
            // Either it came out already, or the line asks again.
            if got.len() < 2 {
                model.env.delay_us(300);
                assert!(model.irq(), "a frame is stranded");
                assert!(nic.interrupt());
                got.extend(drain(&nic));
            }
            assert_eq!(got, [frame(1, 100), frame(2, 100)]);
            // And the line is armed for the next one.
            model.env.delay_us(300);
            nic.interrupt();
            assert_eq!(drain(&nic).len(), 0);
            model.inject(&frame(3, 100));
            model.env.delay_us(300);
            assert!(model.irq());
        }
    }
}

#[test]
fn nothing_is_lost_with_interrupts_and_traffic_on_two_threads() {
    let (model, nic) = up(Partner::GIGABIT);
    let nic = Arc::new(nic);
    const COUNT: u32 = 20_000;
    let done = Arc::new(AtomicBool::new(false));
    let producer = {
        let (model, done) = (model.clone(), done.clone());
        std::thread::spawn(move || {
            let mut sent = 0;
            while sent < COUNT && !done.load(Ordering::Relaxed) {
                if model.rx_free() > 0 {
                    model.inject(&frame(sent, 64));
                    sent += 1;
                } else {
                    std::thread::yield_now();
                }
            }
        })
    };
    let mut next = 0;
    let mut idle = 0;
    let mut buf = [0; 1536];
    // Only an interrupt wakes this loop, as in the kernel.
    while next < COUNT && idle < 2_000_000 {
        if model.irq() && nic.interrupt() {
            while let Some(n) = nic.receive(&mut buf) {
                assert_eq!(buf[..n], frame(next, 64));
                next += 1;
            }
            idle = 0;
        } else {
            model.env.delay_us(1);
            idle += 1;
            std::thread::yield_now();
        }
    }
    done.store(true, Ordering::Relaxed);
    producer.join().unwrap();
    assert_eq!(next, COUNT);
}

#[test]
fn load_causes_few_interrupts_and_few_register_reads() {
    let (model, nic) = up(Partner::GIGABIT);
    model.with(|s| s.counts = Counts::default());
    let mut buf = [0; 1536];
    let (mut interrupts, mut received) = (0u64, 0u64);
    let start = model.env.now_us();
    // One full size frame every 12 us is a gigabit of traffic. The thread
    // is faster than the wire, which is the worst case for interrupts.
    for i in 0..20_000 {
        model.env.delay_us(12);
        model.inject(&frame(i, 1514));
        if model.irq() && nic.interrupt() {
            interrupts += 1;
            while nic.receive(&mut buf).is_some() {
                received += 1;
            }
        }
    }
    let seconds_millis = (model.env.now_us() - start) / 1000;
    received += drain(&nic).len() as u64;
    assert_eq!(received, 20_000);
    let per_second = interrupts * 1000 / seconds_millis;
    assert!(per_second < 5_000, "{per_second} interrupts per second");
    model.with(|s| {
        assert_eq!(s.counts.descriptor_reads, 0);
        let per_frame = s.counts.reads as f64 / 20_000.0;
        assert!(per_frame < 0.4, "{per_frame} register reads per frame");
        println!(
            "{per_second} interrupts/s, {:.2} reads and {:.2} writes per frame",
            per_frame,
            s.counts.writes as f64 / 20_000.0
        );
    });
}

#[test]
fn a_stream_of_small_frames_causes_few_interrupts() {
    let (model, nic) = up(Partner::GIGABIT);
    let mut buf = [0; 1536];
    let (mut interrupts, mut received) = (0u64, 0u64);
    let start = model.env.now_us();
    // Small frames a few microseconds apart, each taken as soon as it is there.
    for i in 0..40_000 {
        model.env.delay_us(1);
        model.inject(&frame(i, 60));
        if model.irq() && nic.interrupt() {
            interrupts += 1;
            while nic.receive(&mut buf).is_some() {
                received += 1;
            }
        }
    }
    let millis = (model.env.now_us() - start) / 1000;
    received += drain(&nic).len() as u64;
    assert_eq!(received, 40_000);
    let per_second = interrupts * 1000 / millis;
    println!(
        "{per_second} interrupts/s at {} frames/s",
        40_000 * 1000 / millis
    );
    assert!(per_second < 5_000, "{per_second} interrupts per second");
}

#[test]
fn a_single_frame_interrupts_after_the_coalescing_timeout() {
    let (model, nic) = up(Partner::GIGABIT);
    model.inject(&frame(1, 64));
    let start = model.env.now_us();
    while !model.irq() {
        model.env.delay_us(1);
        assert!(model.env.now_us() - start < 1000);
    }
    let waited = model.env.now_us() - start;
    assert!((200..300).contains(&waited), "{waited} us");
    assert!(nic.interrupt());
    assert!(!nic.interrupt(), "nothing left that is not masked");
}

#[test]
fn link_loss_and_return_at_other_speeds() {
    let (model, nic) = up(Partner::GIGABIT);
    let check = |speed: u32, full: bool, code: u32| {
        assert_eq!(
            nic.link(),
            LinkState {
                up: true,
                mbps: speed,
                full_duplex: full
            }
        );
        let cmd = model.reg(UMAC_CMD);
        assert_eq!((cmd >> 2) & 3, code);
        assert_eq!(cmd & (1 << 10) != 0, !full, "half duplex bit");
        assert_eq!(cmd & 3, 3);
        assert_ne!(model.reg(OOB) & (1 << 4), 0);
        model.inject(&frame(speed, 100));
        assert_eq!(drain(&nic), [frame(speed, 100)]);
        nic.transmit(&frame(speed, 100)).unwrap();
        model.env.delay_us(200);
        assert_eq!(model.sent(), [frame(speed, 100)]);
    };
    let unplug = |to: Partner| {
        model.with(|s| s.phy.partner = None);
        nic.poll();
        assert_eq!(nic.link(), LinkState::default());
        assert_eq!(model.reg(OOB) & (1 << 4), 0);
        assert_eq!(nic.transmit(&frame(0, 100)), Err(NetError::LinkDown));
        model.with(|s| s.phy.partner = Some(to));
        run(&model, &nic, 1_000_000);
    };
    check(1000, true, 2);
    // Pause frames as negotiated.
    assert_eq!(model.reg(UMAC_CMD) & ((1 << 8) | (1 << 28)), 0);
    unplug(Partner::FAST);
    check(100, true, 1);
    assert_ne!(model.reg(UMAC_CMD) & (1 << 28), 0, "partner has no pause");
    unplug(Partner::TEN_HALF);
    check(10, false, 0);
    unplug(Partner::GIGABIT);
    check(1000, true, 2);
    // A cable that only carries 100 Mbit/s although both ends offer 1000.
    unplug(Partner {
        cable_mbps: 100,
        ..Partner::GIGABIT
    });
    check(100, true, 1);
    // A change between two polls, without a poll that saw the link down.
    model.with(|s| s.phy.partner = Some(Partner::GIGABIT));
    nic.poll();
    check(1000, true, 2);
}

#[test]
fn wrong_rgmii_delays_would_lose_every_frame() {
    // Guards the model itself: these are the failures the delays prevent.
    let (model, nic) = up(Partner::GIGABIT);
    model.with(|s| s.phy.aux_misc &= !0x0100);
    model.inject(&frame(1, 100));
    assert!(drain(&nic).is_empty());
    model.with(|s| s.phy.clk_ctrl |= 0x0200);
    nic.transmit(&frame(1, 100)).unwrap();
    model.env.delay_us(100);
    assert!(model.sent().is_empty());
    model.with(|s| assert_eq!((s.rx_garbled, s.tx_garbled), (1, 1)));
}

#[test]
fn transmits_through_every_wrap() {
    let model = Model::new(Some(Partner::GIGABIT));
    model.leave_dirty(0, 0xFFC0);
    model.with(|s| s.sticky_indices = true);
    let nic = open(&model).unwrap();
    run(&model, &nic, 3_500_000);
    let mut seq = 0;
    while seq < 70_000 {
        let burst = 1 + seq % 199;
        for i in 0..burst {
            nic.transmit(&frame(seq + i, 60 + (seq + i) as usize % 101))
                .unwrap();
        }
        model.env.delay_us(burst as u64 * 2);
        let sent = model.sent();
        assert_eq!(sent.len(), burst as usize);
        for (i, f) in sent.iter().enumerate() {
            let s = seq + i as u32;
            assert_eq!(*f, frame(s, 60 + s as usize % 101));
        }
        seq += burst;
    }
    assert_eq!(nic.stats().tx_packets, seq as u64);
    assert_eq!(nic.stats().tx_errors, 0);
}

#[test]
fn short_frames_are_padded_with_zeros_and_long_ones_refused() {
    let (model, nic) = up(Partner::GIGABIT);
    // Fill every buffer with something that must not leak out again.
    for _ in 0..256 {
        nic.transmit(&[0xFF; 1518]).unwrap();
    }
    model.env.delay_us(10_000);
    assert_eq!(model.sent().len(), 256);
    for len in 14..70 {
        let f = frame(3, len);
        nic.transmit(&f).unwrap();
        model.env.delay_us(5);
        let sent = model.sent().pop().unwrap();
        assert_eq!(sent.len(), len.max(60));
        assert_eq!(sent[..len], f);
        assert!(sent[len..].iter().all(|&b| b == 0), "length {len}");
    }
    for len in [1513, 1514, 1518] {
        nic.transmit(&frame(4, len)).unwrap();
        model.env.delay_us(20);
        assert_eq!(model.sent(), [frame(4, len)]);
    }
    assert_eq!(nic.transmit(&frame(4, 1519)), Err(NetError::TooLong));
}

#[test]
fn a_full_ring_is_busy_until_the_interrupt() {
    let (model, nic) = up(Partner::TEN_HALF);
    let mut queued = 0;
    while nic.transmit(&frame(queued, 1514)).is_ok() {
        queued += 1;
        assert!(queued < 300);
    }
    assert!((255..260).contains(&queued), "{queued}");
    assert_eq!(
        model.reg(INT_MASK_STATUS) & IRQ_TX,
        0,
        "interrupt asked for"
    );
    let start = model.env.now_us();
    while !model.irq() {
        model.env.delay_us(100);
        assert!(model.env.now_us() - start < 200_000);
    }
    assert!(nic.interrupt());
    assert_ne!(model.reg(INT_MASK_STATUS) & IRQ_TX, 0, "masked again");
    nic.transmit(&frame(queued, 1514)).unwrap();
    queued += 1;
    run(&model, &nic, 1_000_000);
    let sent = model.sent();
    assert_eq!(sent.len(), queued as usize);
    assert_eq!(sent[queued as usize - 1], frame(queued - 1, 1514));
    assert_eq!(nic.stats().tx_errors, 0);
}

#[test]
fn a_stalled_transmit_ring_is_rebuilt() {
    for qemu in [false, true] {
        let (model, nic) = if qemu {
            let model = Model::qemu();
            let nic = open(&model).unwrap();
            (model, nic)
        } else {
            up(Partner::GIGABIT)
        };
        let resets = model.with(|s| {
            s.tx_hang = true;
            s.sticky_indices = !s.qemu;
            s.mac_resets
        });
        while nic.transmit(&frame(1, 500)).is_ok() {}
        run(&model, &nic, 1_000_000);
        assert_eq!(model.with(|s| s.mac_resets), resets, "not too early");
        model.with(|s| s.tx_hang = false);
        model.with(|s| s.tx_hang = true);
        run(&model, &nic, 2_000_000);
        model.with(|s| s.tx_hang = false);
        assert!(model.with(|s| s.mac_resets) > resets);
        assert!(model.env.logged("rings stuck"));
        assert_eq!(nic.stats().tx_errors, 255);
        // The sender that saw Busy gets an interrupt.
        assert!(model.irq() && nic.interrupt());
        let _ = model.sent();
        run(&model, &nic, 1_000_000);
        for i in 0..600 {
            nic.transmit(&frame(i, 500)).unwrap();
            model.env.delay_us(10);
            assert_eq!(model.sent(), [frame(i, 500)], "qemu {qemu} frame {i}");
            model.inject(&frame(i, 500));
            assert_eq!(drain(&nic), [frame(i, 500)], "qemu {qemu} frame {i}");
        }
        model.with(|s| assert_eq!(s.stray_dma, 0));
    }
}

#[test]
fn an_idle_or_slow_ring_is_not_taken_for_stalled() {
    let (model, nic) = up(Partner::TEN_HALF);
    let resets = model.with(|s| s.mac_resets);
    run(&model, &nic, 10_000_000);
    for round in 0..20 {
        for i in 0..10 {
            nic.transmit(&frame(i, 1000)).unwrap();
        }
        run(&model, &nic, 500_000 + round * 100_000);
    }
    // The link drops with frames queued.
    model.with(|s| s.tx_hang = true);
    nic.transmit(&frame(0, 100)).unwrap();
    model.with(|s| s.phy.partner = None);
    run(&model, &nic, 10_000_000);
    assert_eq!(model.with(|s| s.mac_resets), resets);
}

#[test]
fn a_stuck_receive_path_is_rebuilt() {
    let (model, nic) = up(Partner::GIGABIT);
    let resets = model.with(|s| s.mac_resets);
    // Overflows with traffic still arriving are not a reason.
    for _ in 0..10 {
        for i in 0..300 {
            model.inject(&frame(i, 100));
        }
        drain(&nic);
        run(&model, &nic, 500_000);
    }
    assert_eq!(model.with(|s| s.mac_resets), resets);
    model.with(|s| s.rx_wedged = true);
    for _ in 0..6 {
        model.inject(&frame(0, 100));
        run(&model, &nic, 500_000);
    }
    assert!(model.with(|s| s.mac_resets) > resets);
    model.with(|s| s.rx_wedged = false);
    model.inject(&frame(8, 100));
    assert_eq!(drain(&nic), [frame(8, 100)]);
}

#[test]
fn nonsense_indices_from_the_hardware_do_no_harm() {
    let (model, nic) = up(Partner::GIGABIT);
    nic.transmit(&frame(0, 100)).unwrap();
    // A consumer index ahead of anything queued, a producer index far ahead.
    model.with(|s| {
        s.tx_hang = true;
        s.regs.insert(0x4000 + 0x1000 + 0x08, 0x8000);
        s.regs.insert(0x2000 + 0x1000 + 0x08, 0x7000);
    });
    assert!(drain(&nic).is_empty());
    let resets = model.with(|s| s.mac_resets);
    run(&model, &nic, 1_000_000);
    assert!(model.with(|s| s.mac_resets) > resets);
    model.with(|s| s.tx_hang = false);
    model.inject(&frame(1, 100));
    assert_eq!(drain(&nic), [frame(1, 100)]);
    let _ = model.sent();
    nic.transmit(&frame(2, 100)).unwrap();
    model.env.delay_us(10);
    assert_eq!(model.sent(), [frame(2, 100)]);
}

#[test]
fn a_phy_left_powered_down_by_an_earlier_owner_comes_up() {
    // What a system that suspends the PHY before a reboot leaves behind.
    let model = Model::new(Some(Partner::GIGABIT));
    model.with(|s| {
        s.phy.bmcr = 0x0800;
        s.phy.iddq = IDDQ_BITS | 0x0004;
    });
    let nic = open(&model).unwrap();
    run(&model, &nic, 3_500_000);
    assert!(nic.link().up);
    // Only the two bits that hold the PHY down are touched.
    model.with(|s| assert_eq!(s.phy.iddq, 0x0004));
    model.inject(&frame(1, 100));
    assert_eq!(drain(&nic), [frame(1, 100)]);
}

#[test]
fn mdio_works_whatever_mode_the_earlier_owner_left() {
    let model = Model::new(Some(Partner::GIGABIT));
    model.with(|s| s.regs.insert(0xE18, 0x0180));
    let nic = open(&model).unwrap();
    assert_eq!(model.reg(0xE18), 0x0181, "clause 22, clock divider kept");
    assert_eq!(nic.phy_id(), 0x600D_84A2);
}

#[test]
fn nothing_of_an_earlier_owner_reaches_the_new_one() {
    let model = Model::new(Some(Partner::GIGABIT));
    model.leave_dirty(0x0123, 0);
    model.with(|s| {
        // Frames in the receive buffer and a byte swapping status block.
        s.rx_fifo.extend([frame(1, 100), frame(2, 100)]);
        for base in [0x2000, 0x4000] {
            *s.regs.get_mut(&(base + 0x1044)).unwrap() |= 1 << 20;
        }
    });
    let nic = open(&model).unwrap();
    run(&model, &nic, 3_500_000);
    assert!(drain(&nic).is_empty(), "stale frames were flushed");
    model.inject(&frame(3, 100));
    assert_eq!(drain(&nic), [frame(3, 100)]);
    assert_eq!(nic.stats().rx_errors, 0);
}

#[test]
fn a_wedge_that_needs_a_flush_is_cleared_by_the_rebuild() {
    let (model, nic) = up(Partner::GIGABIT);
    model.with(|s| {
        s.wedge_needs_flush = true;
        s.rx_wedged = true;
    });
    for _ in 0..6 {
        model.inject(&frame(0, 100));
        run(&model, &nic, 500_000);
    }
    // What arrived after the rebuild.
    let _ = drain(&nic);
    model.inject(&frame(8, 100));
    assert_eq!(drain(&nic), [frame(8, 100)]);
}
