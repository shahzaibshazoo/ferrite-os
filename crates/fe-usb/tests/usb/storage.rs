//! Mass storage: data, errors, recovery and removal.

use crate::Rig;
use crate::bus::{At, HubSpec};
use crate::models::*;
use fe_hal::mock::RamDisk;
use fe_hal::{BlockDevice, BlockError};
use fe_usb::host::Speed;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const MIB: usize = 1024 * 1024;

/// A rig with one stick behind the hub of the Pi 4.
fn rig_with(stick: Stick) -> (Rig, Arc<Mutex<StickState>>, Arc<dyn BlockDevice>, usize) {
    let rig = Rig::new();
    let state = stick.state.clone();
    let hub = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
    rig.bus.plug(At::Hub(hub, 1), stick);
    rig.wait("disk", || rig.disks() == 1);
    let disk = rig.sink.disk();
    (rig, state, disk, hub)
}

fn simple() -> (Rig, Arc<Mutex<StickState>>, Arc<dyn BlockDevice>, usize) {
    rig_with(Stick::new(Speed::High, vec![Unit::new(4 * MIB)]))
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add((i >> 9) as u8) ^ seed)
        .collect()
}

#[test]
fn reads_writes_and_identity() {
    let (rig, state, disk, _) = simple();
    let info = rig
        .sink
        .0
        .lock()
        .unwrap()
        .disks
        .values()
        .next()
        .unwrap()
        .1
        .clone();
    assert_eq!(info.vendor, "Ferrite");
    assert_eq!(info.model, "Test stick");
    assert_eq!(info.serial, "0123456789AB");
    assert_eq!((info.blocks, info.physical_block_size), (8192, 512));
    assert!(!info.read_only && !info.removable);
    assert_eq!((disk.block_count(), disk.block_size()), (8192, 512));

    let data = pattern(300 * 1024, 1);
    disk.write_blocks(100, &data).unwrap();
    let mut back = vec![0; data.len()];
    disk.read_blocks(100, &mut back).unwrap();
    assert_eq!(back, data);
    // 300 KiB go in commands of at most 64 KiB.
    assert!(state.lock().unwrap().lengths.iter().all(|&n| n <= 128));
    assert!(state.lock().unwrap().lengths.contains(&128));
    let snapshot = state.lock().unwrap().units[0].disk.snapshot();
    assert_eq!(&snapshot[100 * 512..100 * 512 + data.len()], &data[..]);
    disk.flush().unwrap();
    assert_eq!(state.lock().unwrap().flushes, 1);

    disk.write_blocks(8191, &[1; 512]).unwrap();
    assert_eq!(
        disk.write_blocks(8192, &[1; 512]),
        Err(BlockError::OutOfRange)
    );
    assert_eq!(
        disk.read_blocks(8191, &mut [0; 1024]),
        Err(BlockError::OutOfRange)
    );
    assert_eq!(
        disk.read_blocks(u64::MAX, &mut [0; 512]),
        Err(BlockError::OutOfRange)
    );
    assert_eq!(
        disk.read_blocks(0, &mut [0; 100]),
        Err(BlockError::OutOfRange)
    );
    disk.read_blocks(0, &mut []).unwrap();
    rig.check();
}

#[test]
fn every_fault_is_recovered_from() {
    let (rig, state, disk, _) = simple();
    let data = pattern(64 * 1024, 7);
    disk.write_blocks(0, &data).unwrap();
    let faults = [
        Fault::StallCommand,
        Fault::StallData,
        Fault::StallStatusOnce,
        Fault::StallStatusAlways,
        Fault::BadSignature,
        Fault::BadTag,
        Fault::ShortStatus,
        Fault::PhaseError,
        Fault::ShortData,
        Fault::Silence,
        Fault::Dead,
        Fault::MediumError,
        Fault::UnitAttention,
        Fault::StatusInDataStage,
        Fault::EmptyPacketFirst,
    ];
    for (n, fault) in faults.into_iter().enumerate() {
        state.lock().unwrap().faults.push_back(fault);
        let mut back = vec![0; data.len()];
        assert_eq!(
            disk.read_blocks(0, &mut back),
            Ok(()),
            "read with {fault:?}"
        );
        assert_eq!(back, data, "read with {fault:?}");

        state.lock().unwrap().faults.push_back(fault);
        let new = pattern(8192, n as u8 + 20);
        assert_eq!(
            disk.write_blocks(2000, &new),
            Ok(()),
            "write with {fault:?}"
        );
        let mut back = vec![0; new.len()];
        disk.read_blocks(2000, &mut back).unwrap();
        assert_eq!(back, new, "write with {fault:?}");
        assert!(
            state.lock().unwrap().faults.is_empty(),
            "{fault:?} not used"
        );
    }
    let s = state.lock().unwrap();
    assert!(s.class_resets > 0, "reset recovery was never used");
    assert!(s.port_resets > 1, "the port was never reset");
    drop(s);
    // The disk was the same one all along.
    assert_eq!(rig.sink.disks_added(), 1);
    assert_eq!(rig.disks(), 1);
    rig.check();
}

#[test]
fn faults_on_every_attempt_end_in_an_error() {
    let (rig, state, disk, _) = simple();
    let mut buf = [0; 4096];
    for fault in [
        Fault::MediumError,
        Fault::PhaseError,
        Fault::ShortData,
        Fault::Dead,
    ] {
        state.lock().unwrap().faults.extend([fault; 8]);
        assert_eq!(
            disk.read_blocks(0, &mut buf),
            Err(BlockError::Io),
            "{fault:?}"
        );
        state.lock().unwrap().faults.clear();
        assert_eq!(disk.read_blocks(0, &mut buf), Ok(()), "after {fault:?}");
    }
    rig.check();
}

#[test]
fn write_protect_reported_by_a_command() {
    let (rig, state, disk, _) = simple();
    state
        .lock()
        .unwrap()
        .faults
        .push_back(Fault::WriteProtected);
    assert_eq!(disk.write_blocks(0, &[1; 512]), Err(BlockError::ReadOnly));
    assert!(disk.read_only());
    rig.check();
}

#[test]
fn a_device_that_lies_about_the_residue_still_works() {
    let stick = Stick::new(Speed::High, vec![Unit::new(MIB)]);
    stick.state.lock().unwrap().lying_residue = true;
    let (rig, _, disk, _) = rig_with(stick);
    let data = pattern(32 * 1024, 3);
    disk.write_blocks(8, &data).unwrap();
    let mut back = vec![0; data.len()];
    disk.read_blocks(8, &mut back).unwrap();
    assert_eq!(back, data);
    rig.check();
}

#[test]
fn blocks_of_4096_bytes_appear_as_512() {
    let mut unit = Unit::new(MIB);
    unit.block_size = 4096;
    let (rig, state, disk, _) = rig_with(Stick::new(Speed::High, vec![unit]));
    assert_eq!(disk.block_count(), 2048);
    let mut model = vec![0u8; MIB];
    let mut rng = crate::reports::Random(42);
    for round in 0..60 {
        let lba = rng.below(2000);
        let count = 1 + rng.below(40).min(2048 - lba - 1);
        let data = pattern(count * 512, round);
        disk.write_blocks(lba as u64, &data).unwrap();
        model[lba * 512..(lba + count) * 512].copy_from_slice(&data);
        let from = rng.below(2000);
        let mut back = vec![0; (1 + rng.below(47)) * 512];
        disk.read_blocks(from as u64, &mut back).unwrap();
        assert_eq!(
            back,
            model[from * 512..from * 512 + back.len()],
            "at {from}"
        );
    }
    assert_eq!(state.lock().unwrap().units[0].disk.snapshot(), model);
    rig.check();
}

#[test]
fn very_large_disks_use_the_long_commands() {
    let mut unit = Unit::new(MIB);
    unit.base = 1 << 33;
    let (rig, state, disk, _) = rig_with(Stick::new(Speed::High, vec![unit]));
    assert_eq!(disk.block_count(), (1 << 33) + 2048);
    let data = pattern(4096, 9);
    disk.write_blocks(1 << 33, &data).unwrap();
    let mut back = vec![0; 4096];
    disk.read_blocks(1 << 33, &mut back).unwrap();
    assert_eq!(back, data);
    let commands = state.lock().unwrap().commands.clone();
    assert!(commands.contains(&0x9E) && commands.contains(&0x8A) && commands.contains(&0x88));
    rig.check();
}

#[test]
fn superspeed_stick_on_a_root_port() {
    let rig = Rig::new();
    rig.bus.plug(
        At::Root(2),
        Stick::new(Speed::Super, vec![Unit::new(4 * MIB)]),
    );
    rig.wait("disk", || rig.disks() == 1);
    let disk = rig.sink.disk();
    let data = pattern(MIB, 5);
    disk.write_blocks(0, &data).unwrap();
    let mut back = vec![0; MIB];
    disk.read_blocks(0, &mut back).unwrap();
    assert_eq!(back, data);
    rig.check();
}

#[test]
fn slow_start_write_protection_and_no_cache_command() {
    let mut unit = Unit::new(MIB);
    unit.not_ready = 5;
    unit.needs_start = true;
    unit.write_protected = true;
    let mut stick = Stick::new(Speed::Full, vec![unit]);
    stick.no_max_lun = true;
    let (rig, state, disk, _) = rig_with(stick);
    assert!(disk.read_only());
    assert_eq!(disk.write_blocks(0, &[0; 512]), Err(BlockError::ReadOnly));
    disk.flush().unwrap();
    assert!(state.lock().unwrap().commands.contains(&0x1B));
    drop(disk);
    rig.bus.unplug(At::Root(1));
    rig.wait("gone", || rig.disks() == 0);

    let mut unit = Unit::new(MIB);
    unit.no_flush = true;
    rig.bus
        .plug(At::Root(1), Stick::new(Speed::High, vec![unit]));
    rig.wait("disk", || rig.disks() == 1);
    let disk = rig.sink.disk();
    disk.write_blocks(0, &[0; 512]).unwrap();
    assert_eq!(disk.flush(), Ok(()));
    assert_eq!(disk.flush(), Ok(()));
    rig.check();
}

#[test]
fn card_reader_with_two_slots() {
    let mut empty = Unit::new(MIB);
    empty.present = false;
    empty.removable = true;
    let mut full = Unit::new(2 * MIB);
    full.removable = true;
    let (rig, state, disk, _) = rig_with(Stick::new(Speed::High, vec![empty, full]));
    {
        let s = rig.sink.0.lock().unwrap();
        let info = &s.disks.values().next().unwrap().1;
        assert_eq!((info.lun, info.blocks, info.removable), (1, 4096, true));
    }
    // A card goes into the empty slot.
    state
        .lock()
        .unwrap()
        .set_medium(0, Some(Arc::new(RamDisk::new(MIB))));
    rig.wait("card", || rig.disks() == 2);
    // The other one is pulled and a different one put in.
    state.lock().unwrap().set_medium(1, None);
    rig.wait("card gone", || rig.disks() == 1);
    assert_eq!(disk.read_blocks(0, &mut [0; 512]), Err(BlockError::Gone));
    state
        .lock()
        .unwrap()
        .set_medium(1, Some(Arc::new(RamDisk::new(4 * MIB))));
    rig.wait("new card", || rig.disks() == 2);
    // The old handle stays dead.
    assert_eq!(disk.write_blocks(0, &[0; 512]), Err(BlockError::Gone));
    assert_eq!(rig.sink.disks_added(), 3);
    rig.check();
}

#[test]
fn removal_during_transfers() {
    for round in 0..6 {
        let (rig, state, disk, hub) = simple();
        let reader = {
            let disk = disk.clone();
            std::thread::spawn(move || {
                let mut buf = vec![0; 256 * 1024];
                loop {
                    if let Err(e) = disk.read_blocks(0, &mut buf) {
                        return e;
                    }
                    if let Err(e) = disk.write_blocks(0, &buf) {
                        return e;
                    }
                }
            })
        };
        // In some rounds the device also stops answering first.
        if round % 2 == 1 {
            state.lock().unwrap().faults.push_back(Fault::Silence);
        }
        rig.run_for(20 + round * 37);
        if round < 3 {
            rig.bus.unplug(At::Hub(hub, 1));
        } else {
            rig.bus.unplug(At::Root(1));
        }
        assert_eq!(reader.join().unwrap(), BlockError::Gone, "round {round}");
        rig.wait("disk removed", || rig.disks() == 0);
        assert_eq!(disk.flush(), Err(BlockError::Gone));
        rig.wait("slots free", || {
            rig.bus.slots_in_use() == usize::from(round < 3)
        });
        rig.check();
    }
}

#[test]
fn a_swapped_stick_is_not_taken_for_the_old_one() {
    let (rig, state, disk, _) = simple();
    // The serial number changes while the port is being reset.
    state.lock().unwrap().serial = "OTHER";
    state.lock().unwrap().faults.push_back(Fault::Dead);
    assert_eq!(disk.write_blocks(0, &[5; 512]), Err(BlockError::Gone));
    rig.wait("the new one", || {
        rig.disks() == 1 && rig.sink.disks_added() == 2
    });
    assert_eq!(disk.read_blocks(0, &mut [0; 512]), Err(BlockError::Gone));
    rig.sink.disk().read_blocks(0, &mut [0; 512]).unwrap();
    rig.check();
}

#[test]
fn two_disks_and_a_keyboard_do_not_block_each_other() {
    let rig = Rig::new();
    let hub = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
    let slow = Stick::new(Speed::High, vec![Unit::new(MIB)]);
    let slow_state = slow.state.clone();
    rig.bus.plug(At::Hub(hub, 1), slow);
    rig.wait("first disk", || rig.disks() == 1);
    let first = rig.sink.disk();
    rig.bus.plug(
        At::Hub(hub, 2),
        Stick::new(Speed::High, vec![Unit::new(MIB)]),
    );
    let keyboard = Hid::keyboard();
    let keys = keyboard.state.clone();
    rig.bus.plug(At::Hub(hub, 3), keyboard);
    rig.wait("all", || rig.disks() == 2 && rig.inputs() == 1);
    // The first disk hangs for the length of a data timeout.
    slow_state.lock().unwrap().faults.push_back(Fault::Silence);
    let hanging = std::thread::spawn(move || first.read_blocks(0, &mut [0; 512]));
    rig.run_for(500);
    report(&keys, 0, &[0, 0, 4, 0, 0, 0, 0, 0]);
    rig.wait("key while a disk hangs", || !rig.sink.keys().is_empty());
    let second = rig
        .sink
        .0
        .lock()
        .unwrap()
        .disks
        .values()
        .nth(1)
        .unwrap()
        .0
        .clone();
    second.read_blocks(0, &mut [0; 512]).unwrap();
    assert!(!hanging.is_finished());
    assert_eq!(hanging.join().unwrap(), Ok(()));
    rig.check();
}

#[test]
fn a_keyboard_on_the_same_device_survives_a_port_reset() {
    let rig = Rig::new();
    let device = Composite::new();
    let (stick, keys) = (device.stick.state.clone(), device.hid.state.clone());
    rig.bus.plug(At::Root(1), device);
    rig.wait("both", || rig.disks() == 1 && rig.inputs() == 1);
    let disk = rig.sink.disk();
    stick.lock().unwrap().faults.push_back(Fault::Dead);
    assert_eq!(disk.write_blocks(3, &[9; 512]), Ok(()));
    assert!(stick.lock().unwrap().port_resets >= 2);
    report(&keys, 2, &[0, 0, 4, 0, 0, 0, 0, 0]);
    rig.wait("key after the reset", || !rig.sink.keys().is_empty());
    assert_eq!((rig.disks(), rig.inputs()), (1, 1));
    rig.check();
}

#[test]
fn many_threads_on_one_disk() {
    let (rig, _, disk, _) = simple();
    let failed = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        for t in 0..4u64 {
            let (disk, failed) = (disk.clone(), &failed);
            scope.spawn(move || {
                for i in 0..20 {
                    let data = pattern(4096, (t * 20 + i) as u8);
                    let mut back = vec![0; 4096];
                    let lba = t * 1000 + i * 8;
                    if disk.write_blocks(lba, &data).is_err()
                        || disk.read_blocks(lba, &mut back).is_err()
                        || back != data
                    {
                        failed.store(true, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    assert!(!failed.load(Ordering::Relaxed));
    rig.check();
}

#[test]
fn a_stick_with_strings_in_another_language_survives_a_port_reset() {
    let mut stick = Stick::new(Speed::High, vec![Unit::new(MIB)]);
    stick.language = 0x0407;
    let (rig, state, disk, _) = rig_with(stick);
    state.lock().unwrap().faults.push_back(Fault::Dead);
    assert_eq!(disk.write_blocks(0, &[3; 512]), Ok(()));
    assert_eq!(rig.sink.disks_added(), 1);
    rig.check();
}

#[test]
fn a_failed_command_without_sense_data_is_not_a_success() {
    let (rig, state, disk, _) = simple();
    let data = pattern(8192, 11);
    state.lock().unwrap().faults.push_back(Fault::SenseLost);
    assert_eq!(disk.write_blocks(40, &data), Ok(()));
    let snapshot = state.lock().unwrap().units[0].disk.snapshot();
    assert_eq!(&snapshot[40 * 512..40 * 512 + data.len()], &data[..]);
    let mut back = vec![0; data.len()];
    state.lock().unwrap().faults.push_back(Fault::SenseLost);
    assert_eq!(disk.read_blocks(40, &mut back), Ok(()));
    assert_eq!(back, data);
    rig.check();
}

#[test]
fn a_fixed_disk_is_not_lost_to_a_medium_changed_report() {
    let (rig, state, disk, _) = simple();
    state.lock().unwrap().faults.push_back(Fault::MediumChanged);
    assert_eq!(disk.write_blocks(0, &[4; 512]), Ok(()));
    // The capacity cannot be read at once either.
    state.lock().unwrap().units[0].capacity_refused = true;
    state.lock().unwrap().faults.push_back(Fault::MediumChanged);
    assert_eq!(disk.write_blocks(1, &[4; 512]), Ok(()));
    assert!(!state.lock().unwrap().units[0].capacity_refused);
    rig.run_for(100);
    assert_eq!((rig.disks(), rig.sink.disks_added()), (1, 1));
    rig.check();
}

#[test]
fn a_broken_mode_sense_does_not_hide_the_disk() {
    let mut unit = Unit::new(MIB);
    unit.mode_sense_breaks = true;
    let (rig, _, disk, _) = rig_with(Stick::new(Speed::High, vec![unit]));
    assert!(!disk.read_only());
    disk.write_blocks(0, &[1; 512]).unwrap();
    rig.check();
}

#[test]
fn a_keyboard_in_boot_protocol_is_set_up_again_after_a_port_reset() {
    let rig = Rig::new();
    let mut device = Composite::new();
    device.hid.interfaces[1].no_descriptor = true;
    let (stick, keys) = (device.stick.state.clone(), device.hid.state.clone());
    rig.bus.plug(At::Root(1), device);
    rig.wait("both", || rig.disks() == 1 && rig.inputs() == 1);
    assert_eq!(keys.lock().unwrap().protocol, Some(0));
    // A key is held while the port is reset.
    report(&keys, 2, &[0, 0, 4, 0, 0, 0, 0, 0]);
    rig.wait("press", || !rig.sink.keys().is_empty());
    let disk = rig.sink.disk();
    stick.lock().unwrap().faults.push_back(Fault::Dead);
    assert_eq!(disk.write_blocks(3, &[9; 512]), Ok(()));
    rig.wait("boot protocol", || keys.lock().unwrap().protocol == Some(0));
    rig.wait("release", || {
        rig.sink.keys().last() == Some(&(fe_abi::input::KEY_A, 0))
    });
    rig.check();
}
