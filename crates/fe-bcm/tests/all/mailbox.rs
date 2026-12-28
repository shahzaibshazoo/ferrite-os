use std::sync::Arc;
use std::sync::atomic::Ordering;

use fe_bcm::firmware::tags;
use fe_bcm::{
    BoardRevision, ClockId, Error, Firmware as _, FwGpio, GpioConfig, Mailbox, PowerDevice, Tag,
    VoltageId,
};
use fe_hal::Env;

use crate::env::TestEnv;
use crate::firmware::Firmware;

pub fn emulator() -> (&'static TestEnv, Firmware, Mailbox<Firmware>) {
    let env = TestEnv::leak();
    let fw = Firmware::new(env);
    let mb = Mailbox::new(fw.clone(), env).unwrap();
    (env, fw, mb)
}

pub fn board() -> (&'static TestEnv, Firmware, Mailbox<Firmware>) {
    let env = TestEnv::leak();
    let fw = Firmware::board(env);
    let mb = Mailbox::new(fw.clone(), env).unwrap();
    (env, fw, mb)
}

#[test]
fn identity_in_the_emulator() {
    let (_, _, mb) = emulator();
    let rev = BoardRevision(mb.board_revision().unwrap());
    assert_eq!(rev.model_name(), "Raspberry Pi 4 Model B");
    assert_eq!(rev.memory_mib(), Some(2048));
    assert_eq!(rev.processor(), 3);
    assert_eq!(rev.revision(), 5);
    assert_eq!(rev.manufacturer(), "Sony UK");
    assert_eq!(mb.firmware_revision(), Ok(346_337));
    assert_eq!(mb.board_serial(), Ok(0));
    assert_eq!(mb.mac_address(), Ok([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]));
    assert_eq!(mb.arm_memory(), Ok((0, 0x3C00_0000)));
    assert_eq!(mb.vc_memory(), Ok((0x3C00_0000, 0x0400_0000)));
    assert_eq!(mb.clock_rate(ClockId::Arm), Ok(700_000_000));
    assert_eq!(mb.clock_rate(ClockId::Core), Ok(350_000_000));
    assert_eq!(mb.max_clock_rate(ClockId::Uart), Ok(3_000_000));
    assert_eq!(mb.min_clock_rate(ClockId::Emmc), Ok(50_000_000));
    assert_eq!(mb.clock_is_on(ClockId::Emmc2), Ok(true));
    assert_eq!(mb.temperature(), Ok(25_000));
    assert_eq!(mb.max_temperature(), Ok(99_000));
    assert_eq!(mb.throttled(false).unwrap().0, 0);
    assert_eq!(mb.set_power(PowerDevice::SdCard, true), Ok(()));
    assert_eq!(mb.display_count(), Ok(1));
}

#[test]
fn what_the_emulator_lacks_is_reported_not_invented() {
    let (_, _, mb) = emulator();
    assert_eq!(mb.voltage(VoltageId::Core), Err(Error::Unsupported));
    assert_eq!(mb.edid_block(0), Err(Error::Unsupported));
    assert_eq!(mb.expander_get(FwGpio::PwrLed), Err(Error::Unsupported));
    assert_eq!(mb.expander_set(FwGpio::WlOn, true), Err(Error::Unsupported));
    assert_eq!(mb.set_domain(1, true), Err(Error::Unsupported));
    assert_eq!(mb.is_powered(PowerDevice::UsbHcd), Err(Error::Unsupported));
    // Notifications have no data, QEMU marks them answered and that is enough.
    assert_eq!(mb.notify_reboot(), Ok(()));
}

#[test]
fn the_board_answers_the_rest() {
    let (env, fw, mb) = board();
    assert_eq!(mb.board_serial(), Ok(0x1000_0000_1234_5678));
    assert_eq!(mb.voltage(VoltageId::Core), Ok(860_000));
    assert_eq!(mb.voltage(VoltageId::SdramI), Err(Error::NotPresent));
    let t = mb.throttled(false).unwrap();
    assert!(t.under_voltage_occurred() && t.throttling_occurred() && !t.throttled());
    assert_eq!(
        mb.clock_rate(ClockId::PixelBvb),
        Ok(700_000_000),
        "clock 14 exists"
    );

    assert_eq!(mb.expander_set(FwGpio::SdPwrOn, true), Ok(()));
    assert_eq!(mb.expander_get(FwGpio::SdPwrOn), Ok(true));
    assert_eq!(fw.state().gpio[6], 1);
    let cfg = mb.expander_config(FwGpio::CamGpio).unwrap();
    assert!(cfg.output && !cfg.active_low);
    let cfg = GpioConfig {
        output: true,
        ..cfg
    };
    assert_eq!(mb.expander_configure(FwGpio::CamGpio, cfg, true), Ok(()));
    assert_eq!(fw.state().gpio[5], 1);

    assert_eq!(mb.set_domain(1, true), Ok(()));
    assert_eq!(mb.notify_reboot(), Ok(()));
    assert!(fw.state().reboot_notified);
    let before = env.time();
    assert_eq!(mb.notify_xhci_reset(1, 0, 0), Ok(()));
    assert_eq!(fw.state().xhci_reset, Some(0x10_0000));
    assert!(env.time() - before >= 1000);
    assert_eq!(mb.notify_xhci_reset(1, 32, 0), Err(Error::InvalidArgument));
    // A tag the board does not know stays unanswered.
    assert_eq!(mb.is_powered(PowerDevice::UsbHcd), Err(Error::Unsupported));
}

#[test]
fn several_tags_travel_in_one_message() {
    let (_, fw, mb) = emulator();
    let spin = mb.spin();
    let mut rev = [0];
    let mut mac = [0; 2];
    let mut unknown = [7, 8, 9];
    let mut small = [0];
    let mut t = [
        Tag::new(tags::BOARD_REVISION, &mut rev),
        Tag::new(tags::MAC_ADDRESS, &mut mac),
        Tag::new(0x0003_7777, &mut unknown),
        // A buffer too small for the answer: cut, and the length says so.
        Tag::new(tags::ARM_MEMORY, &mut small),
    ];
    // The model insists on room for the whole answer, QEMU would overrun.
    spin.exchange(&mut t[..3]).unwrap();
    assert_eq!(fw.state().writes, 1);
    assert_eq!(t[0].response, Some(4));
    assert_eq!(t[1].response, Some(6));
    assert_eq!(t[2].require(4), Err(Error::Unsupported));
    assert_eq!(rev, [0x00B0_3115]);
}

#[test]
fn a_command_line_that_does_not_fit_is_an_error() {
    let (_, fw, mb) = emulator();
    let mut out = [0; 16];
    assert_eq!(mb.command_line(&mut out), Ok(0));
    fw.state().command_line = "root=/dev/sda quiet".into();
    assert_eq!(mb.command_line(&mut out), Ok(16));
    assert_eq!(&out, b"root=/dev/sda qu");
    fw.state().command_line = "x".repeat(3000);
    assert_eq!(mb.command_line(&mut out), Err(Error::NoMemory));
}

#[test]
fn a_late_answer_is_waited_for_before_the_buffer_is_reused() {
    let (env, fw, mb) = board();
    fw.state().hold_next = 1;
    let before = env.time();
    assert_eq!(mb.board_revision(), Err(Error::Timeout));
    let took = env.time() - before;
    assert!((1_000_000..1_200_000).contains(&took), "{took}");
    assert_eq!(fw.state().writes, 1);

    // Still with the firmware: nothing new may be written into the buffer.
    assert_eq!(mb.temperature(), Err(Error::Timeout));
    assert_eq!(fw.state().writes, 1);

    fw.state().release_held();
    assert_eq!(mb.temperature(), Ok(25_000));
    assert_eq!(fw.state().writes, 2);
}

#[test]
fn a_dead_firmware_only_costs_timeouts() {
    let (env, fw, mb) = emulator();
    fw.state().dead = true;
    for _ in 0..3 {
        assert_eq!(mb.board_revision(), Err(Error::Timeout));
    }
    assert_eq!(fw.state().writes, 1);
    assert_eq!(mb.spin().board_revision(), Err(Error::Timeout));
    drop(mb);
    // Both buffers are still with the firmware and must not be freed.
    assert_eq!(env.live.load(Ordering::SeqCst), 2);

    let (env, _, mb) = emulator();
    mb.board_revision().unwrap();
    drop(mb);
    assert_eq!(env.live.load(Ordering::SeqCst), 0);
}

#[test]
fn the_spinning_view_works_while_a_request_is_stuck() {
    let (_, fw, mb) = board();
    fw.state().hold_next = 1;
    assert_eq!(mb.board_revision(), Err(Error::Timeout));
    assert_eq!(mb.spin().temperature(), Ok(25_000));
    // The stuck answer now arrives while the other buffer is in use.
    fw.state().release_held();
    assert_eq!(mb.spin().temperature(), Ok(25_000));
    assert_eq!(mb.board_revision(), Ok(0x00B0_3115));
}

#[test]
fn errors_from_the_firmware_and_the_registers() {
    let (_, fw, mb) = emulator();
    fw.state().answer_code = Some(0x8000_0001);
    assert_eq!(mb.board_revision(), Err(Error::Rejected(0x8000_0001)));
    fw.state().answer_code = None;

    fw.state().corrupt_tag = true;
    assert_eq!(mb.board_revision(), Err(Error::BadResponse));
    fw.state().corrupt_tag = false;

    fw.state().no_write_back = true;
    assert_eq!(mb.board_revision(), Err(Error::BadResponse));
    fw.state().no_write_back = false;
    assert_eq!(mb.board_revision(), Ok(0x00B0_3115));

    fw.state().write_full = true;
    let writes = fw.state().writes;
    assert_eq!(mb.board_revision(), Err(Error::Timeout));
    assert_eq!(fw.state().writes, writes);
    fw.state().write_full = false;

    // Registers of a missing device: the FIFO never empties.
    fw.state().stuck_not_empty = true;
    assert_eq!(mb.board_revision(), Ok(0x00B0_3115));
    fw.state().dead = true;
    assert_eq!(mb.board_revision(), Err(Error::Timeout));
}

#[test]
fn old_and_foreign_words_in_the_fifo_are_thrown_away() {
    let (_, fw, mb) = emulator();
    fw.state()
        .fifo
        .extend([0x1234_5671, 0xC000_0008, 0x0000_0008]);
    assert_eq!(mb.board_revision(), Ok(0x00B0_3115));
    assert!(fw.state().fifo.is_empty());
}

#[test]
fn too_much_in_one_message_is_refused() {
    let (_, fw, mb) = emulator();
    let mut big = vec![0u32; 1100];
    let mut t = [Tag::new(1, &mut big)];
    assert_eq!(mb.exchange(&mut t), Err(Error::NoMemory));
    assert_eq!(fw.state().writes, 0);
}

#[test]
fn memory_the_firmware_cannot_reach_is_refused() {
    let env = TestEnv::leak_at(0x4000_0000);
    let fw = Firmware::new(env);
    assert_eq!(Mailbox::new(fw, env).err(), Some(Error::NoMemory));

    // Only the second buffer is out of reach: the first one is given back.
    let env = TestEnv::leak_at(0x3FFF_F000);
    let fw = Firmware::new(env);
    assert_eq!(Mailbox::new(fw, env).err(), Some(Error::NoMemory));
    assert_eq!(env.live.load(Ordering::SeqCst), 0);
}

fn with_interrupt() -> (&'static TestEnv, Firmware, Arc<Mailbox<Firmware>>) {
    let (env, fw, mb) = board();
    let mb = Arc::new(mb);
    mb.enable_interrupt();
    assert!(fw.state().irq_enabled);
    let (line, handler) = (fw.clone(), mb.clone());
    env.set_hook(move || {
        if line.irq_line() {
            handler.on_interrupt();
        }
    });
    (env, fw, mb)
}

#[test]
fn the_interrupt_wakes_the_sleeping_caller() {
    let (env, _, mb) = with_interrupt();
    let before = env.time();
    for _ in 0..20 {
        assert_eq!(mb.temperature(), Ok(25_000));
    }
    // 300 us per answer: far below the slice that hides a lost interrupt.
    assert!(env.time() - before < 20 * 2_000, "{}", env.time() - before);
}

#[test]
fn a_lost_interrupt_costs_one_slice_not_the_timeout() {
    let (env, fw, mb) = board();
    mb.enable_interrupt();
    let before = env.time();
    assert_eq!(mb.temperature(), Ok(25_000));
    let took = env.time() - before;
    assert!(took < 50_000, "{took}");
    mb.disable_interrupt();
    assert!(!fw.state().irq_enabled);
}

#[test]
fn a_fifo_that_never_empties_does_not_keep_interrupting() {
    let (env, fw, mb) = board();
    mb.enable_interrupt();
    fw.state().stuck_not_empty = true;
    mb.on_interrupt();
    assert!(!fw.state().irq_enabled);
    assert!(env.log.lock().unwrap()[0].contains("interrupt turned off"));
}

fn hammer(mb: Arc<Mailbox<Firmware>>) {
    let threads: Vec<_> = (0..4)
        .map(|n| {
            let mb = mb.clone();
            std::thread::spawn(move || {
                for _ in 0..100 {
                    match n % 3 {
                        0 => assert_eq!(mb.board_revision(), Ok(0x00B0_3115)),
                        1 => assert_eq!(mb.temperature(), Ok(25_000)),
                        _ => assert_eq!(mb.arm_memory(), Ok((0, 0x3C00_0000))),
                    }
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
}

#[test]
fn threads_share_the_mailbox() {
    let (env, fw, mb) = emulator();
    hammer(Arc::new(mb));
    assert_eq!(fw.state().writes, 400);
    env.delay_us(0);
}

#[test]
fn threads_share_the_mailbox_with_interrupts() {
    let (_, fw, mb) = with_interrupt();
    hammer(mb);
    assert_eq!(fw.state().writes, 400);
}
