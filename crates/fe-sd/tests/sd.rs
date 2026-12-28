mod model;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use fe_hal::mock::TestLock;
use fe_hal::{BlockDevice, BlockError, Env, Level};
use fe_sd::{CardKind, Config, HostKind, SdCard, SdError};
use model::{Card, Kernel, Sim, Window, config};

type Driver = SdCard<Window, TestLock>;

/// 4 GB, so that the model card is a real high capacity card.
const BLOCKS: u64 = 8 * 1024 * 1024;

struct Bench {
    sim: Arc<Sim>,
    kernel: &'static Kernel,
}

fn bench(kind: HostKind, card: Option<Card>) -> Bench {
    let sim = Sim::new(kind, card);
    let kernel = Kernel::leak(&sim);
    Bench { sim, kernel }
}

impl Bench {
    fn open(&self, config: Config) -> Result<Arc<Driver>, SdError> {
        let driver = Arc::new(Driver::new(Window(self.sim.clone()), self.kernel, config)?);
        let handler = driver.clone();
        self.kernel.on_interrupt(move || handler.interrupt());
        Ok(driver)
    }

    fn ms(&self) -> u64 {
        self.kernel.now_us() / 1000
    }

    /// Run `f` and return the virtual time it took in milliseconds.
    fn time<R>(&self, f: impl FnOnce() -> R) -> (R, u64) {
        let start = self.ms();
        let r = f();
        (r, self.ms() - start)
    }
}

fn ready(kind: HostKind) -> (Bench, Arc<Driver>) {
    let b = bench(kind, Some(Card::new(BLOCKS)));
    let d = b.open(config(kind)).unwrap();
    b.sim.clear_commands();
    (b, d)
}

fn pattern(blocks: usize, seed: u8) -> Vec<u8> {
    (0..blocks * 512)
        .map(|i| (i / 512) as u8 ^ (i as u8).wrapping_mul(7) ^ seed)
        .collect()
}

#[track_caller]
fn round_trip(d: &Driver, lba: u64, blocks: usize, seed: u8) {
    let data = pattern(blocks, seed);
    d.write_blocks(lba, &data).unwrap();
    let mut back = vec![0; data.len()];
    d.read_blocks(lba, &mut back).unwrap();
    assert!(back == data, "data came back different");
}

#[test]
fn model_loses_quick_writes_like_the_arasan_block() {
    use fe_hal::Mmio;
    let sim = Sim::new(HostKind::Arasan, None);
    let window = Window(sim.clone());
    window.write32(0x08, 1);
    window.write32(0x08, 2);
    assert_eq!(window.read32(0x08), 1);
    assert_eq!(sim.lost_writes(), 1);
}

#[test]
fn starts_a_card_on_emmc2() {
    let b = bench(HostKind::Emmc2, Some(Card::new(BLOCKS)));
    let d = b.open(Config::emmc2(model::BASE_HZ)).unwrap();
    let info = d.info();
    assert_eq!(info.kind, CardKind::Sdhc);
    assert_eq!(info.blocks, BLOCKS);
    assert_eq!(d.block_count(), BLOCKS);
    assert_eq!(d.block_size(), 512);
    assert_eq!(info.name(), "SD32G");
    assert_eq!(&info.oem, b"SM");
    assert_eq!((info.manufacturer, info.serial), (0x1B, 0x1234_ABCD));
    assert_eq!((info.year, info.month), (2023, 11));
    assert_eq!((info.bus_width, info.clock_hz), (4, 50_000_000));
    assert!(info.high_speed && info.block_count_command && !info.write_protected);
    assert!(b.sim.high_speed_bit());
    assert_eq!(b.sim.sd_hz(), 50_000_000);
    let commands: Vec<u8> = b.sim.commands().iter().map(|c| c.0).collect();
    assert_eq!(commands[..5], [0, 8, 55, 41, 55]);
    b.sim.assert_well_behaved();
    assert!(b.kernel.messages(Level::Warn).is_empty());
}

#[test]
fn starts_a_card_on_the_arasan_block() {
    let (b, d) = ready(HostKind::Arasan);
    assert_eq!(d.info().clock_hz, 50_000_000);
    assert!(
        !b.sim.high_speed_bit(),
        "the Arasan block keeps the bit off"
    );
    round_trip(&d, 100, 20, 1);
    b.sim.assert_well_behaved();
}

#[test]
fn host_version_2_uses_power_of_two_dividers() {
    let b = bench(HostKind::Arasan, Some(Card::new(BLOCKS)));
    b.sim.version(1);
    let d = b.open(config(HostKind::Arasan)).unwrap();
    assert_eq!(d.info().clock_hz, 50_000_000);
    round_trip(&d, 0, 3, 2);
    b.sim.assert_well_behaved();
}

#[test]
fn standard_capacity_cards_are_byte_addressed() {
    for version2 in [false, true] {
        let b = bench(HostKind::Emmc2, Some(Card::standard(1 << 20, version2)));
        let d = b.open(config(HostKind::Emmc2)).unwrap();
        assert_eq!(d.info().kind, CardKind::Sdsc);
        assert_eq!(d.block_count(), 1 << 20);
        b.sim.clear_commands();
        round_trip(&d, 1000, 4, 3);
        round_trip(&d, (1 << 20) - 1, 1, 4);
        assert!(b.sim.commands().contains(&(25, 1000 * 512)));
        assert!(b.sim.commands().contains(&(24, ((1 << 20) - 1) * 512)));
        assert_eq!(b.sim.count(23), 0);
        b.sim.card(|c| assert!(c.store.contains_key(&1003)));
        b.sim.assert_well_behaved();
    }
}

#[test]
fn extended_capacity_and_high_addresses() {
    let blocks = 256 * 1024 * 1024 * 1024 / 512;
    let b = bench(HostKind::Emmc2, Some(Card::new(blocks)));
    let d = b.open(config(HostKind::Emmc2)).unwrap();
    assert_eq!(d.info().kind, CardKind::Sdxc);
    assert_eq!(d.block_count(), blocks);
    round_trip(&d, blocks - 5, 5, 5);
    // A multiple block read up to the end must not leave an error behind.
    round_trip(&d, 7, 2, 6);
    b.sim.assert_well_behaved();
    assert!(b.kernel.messages(Level::Warn).is_empty());
}

#[test]
fn single_and_multiple_blocks_with_cmd23() {
    let (b, d) = ready(HostKind::Emmc2);
    round_trip(&d, 10, 1, 7);
    assert_eq!(
        (b.sim.count(24), b.sim.count(17), b.sim.count(23)),
        (1, 1, 0)
    );
    b.sim.clear_commands();
    round_trip(&d, 20, 700, 8);
    // 700 blocks are three commands of at most 256.
    assert_eq!(
        (b.sim.count(25), b.sim.count(18), b.sim.count(23)),
        (3, 3, 6)
    );
    assert_eq!(b.sim.count(12), 0);
    b.sim.assert_well_behaved();
}

#[test]
fn multiple_blocks_with_automatic_cmd12() {
    let mut card = Card::new(BLOCKS);
    card.cmd23 = false;
    let b = bench(HostKind::Arasan, Some(card));
    let d = b.open(config(HostKind::Arasan)).unwrap();
    assert!(!d.info().block_count_command);
    b.sim.clear_commands();
    round_trip(&d, 20, 40, 9);
    assert_eq!((b.sim.count(23), b.sim.count(12)), (0, 2));
    b.sim.assert_well_behaved();
}

#[test]
fn a_broken_cmd23_falls_back_to_cmd12() {
    let (b, d) = ready(HostKind::Emmc2);
    b.sim.faults(|f| f.broken_cmd23 = true);
    // With CMD23 ignored the card keeps sending, so the next command fails.
    round_trip(&d, 30, 8, 10);
    round_trip(&d, 60, 8, 11);
}

#[test]
fn cards_without_high_speed_or_four_lines() {
    let mut card = Card::new(BLOCKS);
    card.can_switch = false;
    card.four_bit = false;
    let b = bench(HostKind::Emmc2, Some(card));
    let d = b.open(config(HostKind::Emmc2)).unwrap();
    let info = d.info();
    assert_eq!((info.bus_width, info.clock_hz), (1, 25_000_000));
    assert!(!info.high_speed);
    round_trip(&d, 1, 9, 12);
    b.sim.assert_well_behaved();
}

#[test]
fn a_zero_card_address_is_asked_again() {
    let mut card = Card::new(BLOCKS);
    card.addresses = vec![0, 0x0007];
    let b = bench(HostKind::Emmc2, Some(card));
    let d = b.open(config(HostKind::Emmc2)).unwrap();
    assert_eq!(b.sim.count(3), 2);
    round_trip(&d, 1, 1, 13);
}

#[test]
fn ranges_and_buffer_sizes_are_checked() {
    let (b, d) = ready(HostKind::Emmc2);
    let mut one = [0; 512];
    let mut odd = [0; 511];
    assert_eq!(d.read_blocks(BLOCKS, &mut one), Err(BlockError::OutOfRange));
    assert_eq!(
        d.read_blocks(u64::MAX, &mut one),
        Err(BlockError::OutOfRange)
    );
    assert_eq!(d.read_blocks(0, &mut odd), Err(BlockError::OutOfRange));
    assert_eq!(
        d.write_blocks(BLOCKS - 1, &[0; 1024]),
        Err(BlockError::OutOfRange)
    );
    assert_eq!(d.read_blocks(BLOCKS, &mut []), Ok(()));
    assert!(b.sim.commands().is_empty());
    d.read_blocks(BLOCKS - 1, &mut one).unwrap();
}

#[test]
fn write_protection() {
    // The switch of the slot.
    let b = bench(HostKind::Arasan, Some(Card::new(BLOCKS)));
    b.sim.write_protect();
    let d = b.open(config(HostKind::Arasan)).unwrap();
    assert!(d.read_only());
    assert_eq!(d.write_blocks(0, &[0; 512]), Err(BlockError::ReadOnly));
    d.read_blocks(0, &mut [0; 512]).unwrap();

    // EMMC2 has no switch, its pin means nothing.
    let b = bench(HostKind::Emmc2, Some(Card::new(BLOCKS)));
    b.sim.write_protect();
    assert!(!b.open(config(HostKind::Emmc2)).unwrap().read_only());

    // The flags in the card.
    let mut card = Card::new(BLOCKS);
    card.csd_protect = true;
    let b = bench(HostKind::Emmc2, Some(card));
    let d = b.open(config(HostKind::Emmc2)).unwrap();
    assert!(d.read_only());
    assert_eq!(d.write_blocks(0, &[0; 512]), Err(BlockError::ReadOnly));
    assert_eq!(b.sim.count(24), 0);
}

#[test]
fn a_locked_card_is_refused() {
    let mut card = Card::new(BLOCKS);
    card.locked = true;
    let b = bench(HostKind::Emmc2, Some(card));
    assert_eq!(b.open(config(HostKind::Emmc2)).err(), Some(SdError::Locked));
}

#[test]
fn an_empty_slot_is_given_up_quickly() {
    for kind in [HostKind::Emmc2, HostKind::Arasan] {
        let b = bench(kind, None);
        let (result, ms) = b.time(|| b.open(config(kind)).map(drop));
        assert_eq!(result, Err(SdError::NoCard));
        assert!(ms < 100, "took {ms} ms");
        b.sim.assert_well_behaved();
    }
}

#[test]
fn a_dead_controller_does_not_hang() {
    let b = bench(HostKind::Arasan, Some(Card::new(BLOCKS)));
    b.sim.faults(|f| f.dead_controller = true);
    let (result, ms) = b.time(|| b.open(config(HostKind::Arasan)).map(drop));
    assert_eq!(result, Err(SdError::Controller));
    assert!(ms < 500, "took {ms} ms");

    let b = bench(HostKind::Arasan, Some(Card::new(BLOCKS)));
    b.sim.faults(|f| f.deaf_controller = true);
    let (result, ms) = b.time(|| b.open(config(HostKind::Arasan)).map(drop));
    assert_eq!(result, Err(SdError::Io));
    assert!(ms < 2000, "took {ms} ms");
}

#[test]
fn a_window_without_a_controller_is_an_error() {
    struct Constant(u32);
    impl fe_hal::Mmio for Constant {
        fn read32(&self, _: usize) -> u32 {
            self.0
        }
        fn write32(&self, _: usize, _: u32) {}
    }
    for value in [0, u32::MAX] {
        let b = bench(HostKind::Emmc2, None);
        let r = SdCard::<Constant, TestLock>::new(
            Constant(value),
            b.kernel,
            Config::emmc2(model::BASE_HZ),
        );
        assert_eq!(r.err(), Some(SdError::Controller));
        assert!(b.ms() < 1000);
    }
    let b = bench(HostKind::Emmc2, Some(Card::new(BLOCKS)));
    assert_eq!(
        b.open(Config::emmc2(0)).err(),
        Some(SdError::Controller),
        "a base clock of zero"
    );
}

#[test]
fn a_card_that_never_powers_up() {
    let mut card = Card::new(BLOCKS);
    card.power_up_ns = u64::MAX;
    let b = bench(HostKind::Emmc2, Some(card));
    let (result, ms) = b.time(|| b.open(config(HostKind::Emmc2)).map(drop));
    assert_eq!(result, Err(SdError::NotReady));
    assert!((2000..3000).contains(&ms), "took {ms} ms");
}

#[test]
fn a_slow_power_up_is_waited_for() {
    let mut card = Card::new(BLOCKS);
    card.power_up_ns = 800_000_000;
    let b = bench(HostKind::Emmc2, Some(card));
    b.open(config(HostKind::Emmc2)).unwrap();
}

#[test]
fn one_bad_block_is_retried() {
    for kind in [HostKind::Emmc2, HostKind::Arasan] {
        let (b, d) = ready(kind);
        round_trip(&d, 5, 16, 14);
        b.sim.faults(|f| f.crc_blocks = 1);
        round_trip(&d, 50, 16, 15);
        b.sim.faults(|f| f.crc_blocks = 1);
        let mut back = vec![0; 512];
        d.read_blocks(5, &mut back).unwrap();
        assert_eq!(back, pattern(16, 14)[..512]);
        assert!(!b.kernel.messages(Level::Warn).is_empty());
        b.sim.assert_well_behaved();
    }
}

#[test]
fn a_bad_response_is_retried() {
    let (b, d) = ready(HostKind::Emmc2);
    b.sim.faults(|f| f.crc_responses = 1);
    round_trip(&d, 3, 4, 16);
    b.sim.assert_well_behaved();
}

#[test]
fn missing_data_is_retried() {
    let (b, d) = ready(HostKind::Emmc2);
    round_trip(&d, 3, 4, 17);
    b.sim.faults(|f| f.silent_reads = 1);
    let mut back = vec![0; 4 * 512];
    d.read_blocks(3, &mut back).unwrap();
    assert!(back == pattern(4, 17));
    b.sim.assert_well_behaved();
}

#[test]
fn bad_wiring_at_full_speed_leads_to_a_lower_clock() {
    let (b, d) = ready(HostKind::Emmc2);
    b.sim.faults(|f| f.max_clean_hz = Some(20_000_000));
    round_trip(&d, 40, 12, 18);
    assert!(d.info().clock_hz <= 20_000_000);
    assert!(b.sim.sd_hz() <= 20_000_000);
    // The lower speed stays.
    b.sim.clear_commands();
    round_trip(&d, 80, 12, 19);
    assert_eq!((b.sim.count(25), b.sim.count(18)), (1, 1));
    b.sim.assert_well_behaved();
}

#[test]
fn bad_wiring_at_high_speed_during_start_up() {
    let b = bench(HostKind::Emmc2, Some(Card::new(BLOCKS)));
    b.sim.faults(|f| f.max_clean_hz = Some(30_000_000));
    // Nothing moves data at 50 MHz while starting, the first read finds out.
    let d = b.open(config(HostKind::Emmc2)).unwrap();
    round_trip(&d, 0, 8, 20);
    assert!(d.info().clock_hz <= 30_000_000);
}

#[test]
fn lasting_errors_end_in_an_io_error() {
    let (b, d) = ready(HostKind::Emmc2);
    b.sim.faults(|f| f.crc_blocks = u32::MAX);
    let (result, ms) = b.time(|| d.read_blocks(0, &mut [0; 1024]));
    assert_eq!(result, Err(BlockError::Io));
    assert!(ms < 2000, "took {ms} ms");
    assert!(!d.is_gone());
    b.sim.faults(|f| f.crc_blocks = 0);
    round_trip(&d, 0, 2, 21);
}

#[test]
fn a_slow_card_is_waited_for() {
    let (b, d) = ready(HostKind::Emmc2);
    b.sim.timing(90_000_000, 400_000_000);
    let data = pattern(3, 22);
    let (result, ms) = b.time(|| d.write_blocks(9, &data));
    result.unwrap();
    assert!(ms >= 400, "returned while the card was busy, after {ms} ms");
    d.flush().unwrap();
    let mut back = vec![0; data.len()];
    d.read_blocks(9, &mut back).unwrap();
    assert!(back == data);
    assert!(b.kernel.messages(Level::Warn).is_empty());
    b.sim.assert_well_behaved();
}

#[test]
fn a_card_that_stays_busy_is_an_error() {
    let (b, d) = ready(HostKind::Emmc2);
    b.sim.timing(100_000, u64::MAX / 2);
    let (result, ms) = b.time(|| d.write_blocks(9, &pattern(1, 23)));
    assert!(matches!(result, Err(BlockError::Io | BlockError::Gone)));
    assert!(ms < 60_000, "took {ms} ms");
}

#[test]
fn a_removed_card_is_gone() {
    for kind in [HostKind::Emmc2, HostKind::Arasan] {
        let (b, d) = ready(kind);
        b.sim.remove();
        let mut one = [0; 512];
        let (result, ms) = b.time(|| d.read_blocks(0, &mut one));
        assert_eq!(result, Err(BlockError::Gone));
        assert!(ms < 500, "took {ms} ms");
        assert!(d.is_gone());
        let touched = b.sim.accesses();
        assert_eq!(d.read_blocks(0, &mut one), Err(BlockError::Gone));
        assert_eq!(d.write_blocks(0, &one), Err(BlockError::Gone));
        assert_eq!(d.flush(), Err(BlockError::Gone));
        assert!(!d.poll());
        assert!(!d.interrupt());
        assert_eq!(b.sim.accesses(), touched, "a gone card is left alone");
        b.sim.assert_well_behaved();
    }
}

#[test]
fn a_card_pulled_during_a_transfer() {
    for write in [false, true] {
        let (b, d) = ready(HostKind::Emmc2);
        b.sim.faults(|f| f.remove_after_blocks = Some(5));
        let result = if write {
            d.write_blocks(0, &pattern(64, 24))
        } else {
            d.read_blocks(0, &mut vec![0; 64 * 512])
        };
        assert_eq!(result, Err(BlockError::Gone));
        b.sim.assert_well_behaved();
    }
}

#[test]
fn polling_notices_removal() {
    let (b, d) = ready(HostKind::Emmc2);
    assert!(d.poll());
    b.sim.remove();
    assert!(!d.poll());
    assert_eq!(d.flush(), Err(BlockError::Gone));
    // A new object takes the card that was put back.
    b.sim.reinsert();
    let d = b.open(config(HostKind::Emmc2)).unwrap();
    round_trip(&d, 1, 2, 25);
    b.sim.assert_well_behaved();
}

#[test]
fn a_card_that_lost_its_state_is_started_again() {
    let (b, d) = ready(HostKind::Emmc2);
    round_trip(&d, 100, 4, 26);
    b.sim.card(Card::power_cycle);
    let mut back = vec![0; 4 * 512];
    d.read_blocks(100, &mut back).unwrap();
    assert!(back == pattern(4, 26));
    assert!(!d.is_gone());
    b.sim.assert_well_behaved();
}

#[test]
fn another_card_is_not_taken_for_the_first() {
    let (b, d) = ready(HostKind::Emmc2);
    let mut other = Card::new(BLOCKS);
    other.serial = 99;
    b.sim.insert(other);
    assert_eq!(d.write_blocks(0, &[1; 512]), Err(BlockError::Gone));
    b.sim
        .card(|c| assert!(c.store.is_empty(), "wrote to the wrong card"));
}

#[test]
fn transfers_use_interrupts() {
    let (b, d) = ready(HostKind::Emmc2);
    // Blocks slower than the short spin, so that the driver really sleeps.
    b.sim.timing(2_000_000, 500_000);
    for i in 0..5 {
        round_trip(&d, i * 10, 1, 27);
    }
    assert!(b.kernel.handled.load(Ordering::SeqCst) >= 5);
    assert!(b.kernel.messages(Level::Warn).is_empty());
    assert!(!d.interrupt(), "nothing was asked for now");
    b.sim.assert_well_behaved();
}

#[test]
fn works_without_interrupts_and_says_so_once() {
    for kind in [HostKind::Emmc2, HostKind::Arasan] {
        let (b, d) = ready(kind);
        b.kernel.irq_wired.store(false, Ordering::SeqCst);
        b.sim.timing(2_000_000, 500_000);
        let (_, ms) = b.time(|| {
            for i in 0..20 {
                round_trip(&d, i * 10, 2, 28);
            }
        });
        // Only the first waits cost a whole slice each.
        assert!(ms < 200, "took {ms} ms");
        let warnings = b.kernel.messages(Level::Warn);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("polling"));
        b.sim.assert_well_behaved();
    }
}

#[test]
fn interrupts_can_be_switched_off() {
    let b = bench(HostKind::Emmc2, Some(Card::new(BLOCKS)));
    let mut c = config(HostKind::Emmc2);
    c.use_interrupts = false;
    let d = b.open(c).unwrap();
    b.sim.timing(2_000_000, 500_000);
    round_trip(&d, 4, 4, 29);
    assert_eq!(b.kernel.handled.load(Ordering::SeqCst), 0);
    assert!(b.kernel.messages(Level::Warn).is_empty());
}

#[test]
fn threads_take_turns() {
    let (b, d) = ready(HostKind::Emmc2);
    let threads: Vec<_> = (0..4u8)
        .map(|n| {
            let d = d.clone();
            std::thread::spawn(move || {
                for i in 0..10u64 {
                    round_trip(&d, u64::from(n) * 1000 + i * 8, 3, n + 30);
                    assert!(d.poll());
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    b.sim.assert_well_behaved();
}

#[test]
fn errors_in_the_automatic_stop_answer_are_seen() {
    let mut card = Card::new(BLOCKS);
    card.cmd23 = false;
    let b = bench(HostKind::Arasan, Some(card));
    let d = b.open(config(HostKind::Arasan)).unwrap();
    // ERROR, a failure while programming the last blocks.
    b.sim.faults(|f| f.stop_errors = 1 << 19);
    b.sim.clear_commands();
    d.write_blocks(8, &pattern(4, 40)).unwrap();
    assert_eq!(b.sim.count(25), 2, "the write was done again");

    // A write protected area is reported as such.
    b.sim.faults(|f| f.stop_errors = 1 << 26);
    assert_eq!(
        d.write_blocks(8, &pattern(4, 41)),
        Err(BlockError::ReadOnly)
    );
    b.sim.assert_well_behaved();
}

#[test]
fn a_failed_restart_is_repeated_before_anything_is_written() {
    let (b, d) = ready(HostKind::Emmc2);
    b.sim.card(Card::power_cycle);
    b.sim.faults(|f| f.scr_failures = 100);
    assert_eq!(d.write_blocks(3, &[5; 512]), Err(BlockError::Io));
    assert!(!d.is_gone());
    // Another card now answers. It must not receive the data.
    let mut other = Card::new(BLOCKS);
    other.serial = 7;
    b.sim.insert(other);
    b.sim.faults(|f| f.scr_failures = 0);
    b.sim.clear_commands();
    assert_eq!(d.write_blocks(3, &[5; 512]), Err(BlockError::Gone));
    assert_eq!(b.sim.count(24), 0);
}

#[test]
fn a_restart_that_fails_once_recovers() {
    let (b, d) = ready(HostKind::Emmc2);
    b.sim.card(Card::power_cycle);
    // Both tries of the first restart fail, the second restart succeeds.
    b.sim.faults(|f| f.scr_failures = 2);
    d.write_blocks(3, &[5; 512]).unwrap();
    b.sim.card(|c| assert_eq!(c.store[&3], [5; 512]));
    b.sim.assert_well_behaved();
}

/// A lock and a register window that record how the interrupt handler behaves.
mod handler_spy {
    use std::cell::{Cell, RefCell};

    use fe_hal::mock::TestLock;
    use fe_hal::{Mmio, RawMutex};

    use crate::model::Window;

    thread_local! {
        pub static HELD: Cell<u32> = const { Cell::new(0) };
        /// Accesses of the handler now running: written, offset, lock held.
        pub static SEEN: RefCell<Option<Vec<(bool, usize, bool)>>> = const { RefCell::new(None) };
    }

    pub struct Lock(TestLock);

    // SAFETY: a `TestLock` with a counter beside it.
    unsafe impl RawMutex for Lock {
        #[allow(clippy::declare_interior_mutable_const)]
        const INIT: Lock = Lock(TestLock::INIT);
        type GuardMarker = <TestLock as RawMutex>::GuardMarker;
        fn lock(&self) {
            self.0.lock();
            HELD.set(HELD.get() + 1);
        }
        fn try_lock(&self) -> bool {
            let got = self.0.try_lock();
            if got {
                HELD.set(HELD.get() + 1);
            }
            got
        }
        unsafe fn unlock(&self) {
            HELD.set(HELD.get() - 1);
            // SAFETY: promised by the caller.
            unsafe { self.0.unlock() }
        }
    }

    pub struct Spy(pub Window);

    fn note(write: bool, offset: usize) {
        SEEN.with_borrow_mut(|s| {
            if let Some(s) = s {
                s.push((write, offset, HELD.get() > 0));
            }
        });
    }

    impl Mmio for Spy {
        fn read32(&self, offset: usize) -> u32 {
            note(false, offset);
            self.0.read32(offset)
        }
        fn write32(&self, offset: usize, value: u32) {
            note(true, offset);
            self.0.write32(offset, value);
        }
    }
}

#[test]
fn the_handler_masks_in_one_step_and_waits_for_the_write() {
    use handler_spy::{Lock, SEEN, Spy};
    const INT_STATUS: usize = 0x30;
    const INT_SIGNAL_ENABLE: usize = 0x38;

    let b = bench(HostKind::Emmc2, Some(Card::new(BLOCKS)));
    let d = Arc::new(
        SdCard::<Spy, Lock>::new(
            Spy(Window(b.sim.clone())),
            b.kernel,
            config(HostKind::Emmc2),
        )
        .unwrap(),
    );
    let handler = d.clone();
    let claimed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = claimed.clone();
    b.kernel.on_interrupt(move || {
        SEEN.set(Some(Vec::new()));
        let mine = handler.interrupt();
        let seen = SEEN.take().unwrap_or_default();
        if mine {
            record.lock().unwrap().push(seen);
        }
        mine
    });
    b.sim.timing(2_000_000, 500_000);
    d.write_blocks(0, &pattern(2, 50)).unwrap();
    d.read_blocks(0, &mut [0; 1024]).unwrap();

    let claimed = claimed.lock().unwrap();
    assert!(!claimed.is_empty());
    for accesses in claimed.iter() {
        assert_eq!(
            accesses[..],
            [
                (false, INT_SIGNAL_ENABLE, true),
                (false, INT_STATUS, true),
                (true, INT_SIGNAL_ENABLE, true),
                (false, INT_SIGNAL_ENABLE, true),
            ]
        );
    }
    b.sim.assert_well_behaved();
}

#[test]
fn a_bad_spot_on_the_card_does_not_slow_the_card_down() {
    for kind in [HostKind::Emmc2, HostKind::Arasan] {
        let (b, d) = ready(kind);
        // Every try of one read gets no data, with no checksum ever wrong.
        b.sim.faults(|f| f.silent_reads = 4);
        assert_eq!(d.read_blocks(7, &mut [0; 512]), Err(BlockError::Io));
        assert_eq!(d.info().clock_hz, 50_000_000);
        assert_eq!(b.sim.sd_hz(), 50_000_000);
        round_trip(&d, 100, 4, 51);
        assert_eq!(b.sim.sd_hz(), 50_000_000);
        b.sim.assert_well_behaved();
    }
}

#[test]
fn errors_reported_by_the_card_do_not_lower_the_clock() {
    let mut card = Card::new(BLOCKS);
    card.cmd23 = false;
    let b = bench(HostKind::Arasan, Some(card));
    let d = b.open(config(HostKind::Arasan)).unwrap();
    // CARD_ECC_FAILED in the answer to the stop command, two tries in a row.
    b.sim.faults(|f| {
        f.stop_errors = 1 << 21;
        f.stop_error_repeats = 1;
    });
    d.write_blocks(8, &pattern(4, 52)).unwrap();
    assert_eq!(b.sim.sd_hz(), 50_000_000);
}

#[test]
fn a_long_transfer_gives_the_controller_back_between_commands() {
    let b = bench(HostKind::Emmc2, Some(Card::new(BLOCKS)));
    let mut c = config(HostKind::Emmc2);
    // Without interrupts only the claim for the controller sleeps this way.
    c.use_interrupts = false;
    let d = b.open(c).unwrap();
    let claims = || b.kernel.sleeps.load(Ordering::SeqCst);
    let before = claims();
    d.read_blocks(0, &mut vec![0; 700 * 512]).unwrap();
    assert_eq!(claims() - before, 3);
    d.write_blocks(0, &pattern(700, 54)).unwrap();
    assert_eq!(claims() - before, 6);
}

#[test]
fn a_locked_or_unknown_card_in_the_slot_means_the_first_one_is_gone() {
    let mut locked = Card::new(BLOCKS);
    locked.locked = true;
    let mut lying = Card::new(2 * BLOCKS);
    lying.denies_block_addresses = true;
    for other in [locked, lying] {
        let (b, d) = ready(HostKind::Emmc2);
        b.sim.insert(other);
        assert_eq!(d.write_blocks(0, &[1; 512]), Err(BlockError::Gone));
        assert!(d.is_gone());
        b.sim
            .card(|c| assert!(c.store.is_empty(), "wrote to the wrong card"));
    }
}

#[test]
fn a_capacity_beyond_byte_addresses_is_refused() {
    // 8 GB in the CSD, but the card says it takes byte addresses.
    let mut card = Card::new(16 * 1024 * 1024);
    card.denies_block_addresses = true;
    let b = bench(HostKind::Emmc2, Some(card));
    assert_eq!(
        b.open(config(HostKind::Emmc2)).err(),
        Some(SdError::Unsupported)
    );
}
