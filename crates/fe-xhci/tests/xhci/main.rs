//! The driver against a software model of an xHCI controller.

mod device;
mod env;
mod model;

use device::{Device, Fault, Kind};
use env::TestEnv;
use fe_hal::Env;
use fe_hal::mock::TestLock;
use fe_usb::host::{
    ControlData, DeviceId, EndpointConfig, EndpointKind, HostController, HubInfo, Setup, Speed,
    Topology, Translator, UsbError,
};
use fe_xhci::{Config, Xhci, XhciError};
use model::{Controller, Model, Options, WINDOW};
use std::sync::{Arc, Mutex};

type Driver = Xhci<Model, TestLock>;

const IN: u8 = 0x81;
const OUT: u8 = 0x02;
const POLLED: u8 = 0x83;
/// Generous, the clock of the test runs as fast as the threads sleep.
const LONG: u64 = 20_000_000;

struct Rig {
    env: &'static TestEnv,
    model: Model,
    x: &'static Driver,
}

fn model_on(env: &'static TestEnv, opt: Options) -> Model {
    let model = Model(Arc::new(Mutex::new(Controller::new(env, opt))));
    let m = model.clone();
    *env.step.lock().unwrap() = Some(Arc::new(move || m.lock().step()));
    model
}

fn rig(opt: Options) -> Rig {
    let env = TestEnv::leak();
    let model = model_on(env, opt);
    let x = Driver::new(env, model.clone(), Config::new(WINDOW)).expect("controller starts");
    let x: &'static Driver = Box::leak(Box::new(x));
    let m = model.clone();
    *env.interrupt.lock().unwrap() = Some(Arc::new(move || {
        if m.lock().line() {
            x.handle_interrupt();
            if m.lock().line() {
                // It may be a new event already, a second call must end it.
                x.handle_interrupt();
            }
        }
    }));
    Rig { env, model, x }
}

impl Rig {
    #[track_caller]
    fn clean(&self) {
        let v = self.env.violations.lock().unwrap();
        assert!(v.is_empty(), "the controller was misused: {v:#?}");
        assert_eq!(self.model.lock().dropped_events, 0);
    }

    /// Enumerates the device on a root port the way the USB core does.
    fn enumerate(&self, port: u8, device: Device, eps: &[EndpointConfig]) -> DeviceId {
        self.model.lock().plug(port, device);
        let speed = self.x.reset_port(port).expect("port reset");
        self.x.clear_port_changes(port);
        self.address(
            Topology {
                root_port: port,
                route: 0,
                speed,
                translator: None,
            },
            eps,
        )
    }

    fn address(&self, place: Topology, eps: &[EndpointConfig]) -> DeviceId {
        let id = self.x.attach(place).expect("attach");
        let mut head = [0; 8];
        assert_eq!(self.get_descriptor(id, &mut head), Ok(8));
        let packet = if place.speed >= Speed::Super {
            1 << head[7]
        } else {
            head[7] as u16
        };
        self.x.set_control_packet_size(id, packet).unwrap();
        self.x.configure(id, eps, None).unwrap();
        let set = Setup {
            request_type: 0,
            request: 9,
            value: 1,
            index: 0,
        };
        self.x.control(id, set, ControlData::None, LONG).unwrap();
        id
    }

    fn get_descriptor(&self, id: DeviceId, buf: &mut [u8]) -> Result<usize, UsbError> {
        let setup = Setup {
            request_type: 0x80,
            request: 6,
            value: 0x100,
            index: 0,
        };
        self.x.control(id, setup, ControlData::In(buf), LONG)
    }

    fn disk(&self, port: u8, kind: Kind) -> DeviceId {
        self.enumerate(port, Device::new(kind), &disk_endpoints(kind))
    }
}

fn endpoint(address: u8, kind: EndpointKind, max_packet: u16) -> EndpointConfig {
    EndpointConfig {
        address,
        kind,
        max_packet,
        extra_transactions: 0,
        interval: if kind == EndpointKind::Interrupt {
            8
        } else {
            0
        },
        max_burst: 0,
    }
}

fn disk_endpoints(kind: Kind) -> Vec<EndpointConfig> {
    let packet = match kind {
        Kind::Super => 1024,
        Kind::High => 512,
        _ => 64,
    };
    let mut e = vec![
        endpoint(IN, EndpointKind::Bulk, packet),
        endpoint(OUT, EndpointKind::Bulk, packet),
        endpoint(POLLED, EndpointKind::Interrupt, 8),
    ];
    if kind == Kind::Super {
        e[0].max_burst = 15;
        e[1].max_burst = 15;
    }
    e
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i % 251) as u8 ^ seed.wrapping_add((i >> 9) as u8))
        .collect()
}

fn feed(r: &Rig, port: u8, data: Vec<u8>) {
    r.model
        .lock()
        .device(port, 0)
        .pipe(IN)
        .input
        .push_back(data);
}

fn fault(r: &Rig, port: u8, address: u8, f: Fault) {
    r.model.lock().device(port, 0).pipe(address).fault = Some(f);
}

#[test]
fn starts_the_board_controller() {
    let r = rig(Options::board());
    let info = r.x.info();
    assert_eq!(info.version, 0x0100);
    assert_eq!((info.usb2_ports, info.usb3_ports), (1, 4));
    assert_eq!(info.scratchpads, 31);
    assert_eq!(r.x.port_count(), 5);
    for p in 1..=5 {
        assert!(r.model.lock().port_powered(p));
        assert!(!r.x.port_status(p).connected);
    }
    // The first wait returns at once, the next one sleeps.
    r.x.wait_event(LONG);
    let before = r.env.time();
    r.x.wait_event(300_000);
    assert!(r.env.time() - before >= 300_000);
    r.clean();
}

#[test]
fn missing_and_stuck_controllers_are_reported() {
    struct Ones;
    impl fe_hal::Mmio for Ones {
        fn read32(&self, _: usize) -> u32 {
            u32::MAX
        }
        fn write32(&self, _: usize, _: u32) {}
    }
    let env = TestEnv::leak();
    let r = Xhci::<Ones, TestLock>::new(env, Ones, Config::new(WINDOW));
    assert_eq!(r.err(), Some(XhciError::NotPresent));

    let model = model_on(env, Options::board());
    model.lock().never_ready = true;
    // Leaves "not ready" set for good after the first reset.
    fe_hal::Mmio::write32(&model, 0x20, 2);
    let before = env.time();
    let r = Driver::new(env, model.clone(), Config::new(WINDOW));
    assert_eq!(r.err(), Some(XhciError::ResetTimeout));
    assert!(env.time() - before < 10_000_000);

    let r = Driver::new(env, model, Config::new(0x100));
    assert_eq!(r.err(), Some(XhciError::BadRegisters));
    assert_eq!(env.live_areas(), 0);
}

#[test]
fn dropping_the_driver_stops_the_controller_first() {
    let env = TestEnv::leak();
    let model = model_on(env, Options::board());
    let x = Driver::new(env, model.clone(), Config::new(WINDOW)).unwrap();
    assert!(env.live_areas() > 30);
    drop(x);
    assert!(model.lock().halted());
    assert_eq!(env.live_areas(), 0);
    assert!(env.violations.lock().unwrap().is_empty());
}

#[test]
fn enumerates_on_every_kind_of_controller_and_port() {
    for (context64, emulator) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut opt = if emulator {
            Options::emulator()
        } else {
            Options::board()
        };
        opt.context64 = context64;
        let r = rig(opt);
        let (usb2, usb3) = if emulator { (5, 1) } else { (1, 2) };
        r.disk(usb2, Kind::High);
        let id = r.disk(usb3, Kind::Super);
        let mut all = [0; 64];
        assert_eq!(r.get_descriptor(id, &mut all), Ok(18));
        assert_eq!(all[8..12], [0x34, 0x12, 0x78, 0x56]);
        let status = r.x.port_status(usb3);
        assert!(status.connected && status.enabled);
        assert_eq!(status.speed, Some(Speed::Super));
        r.clean();
    }
}

#[test]
fn control_data_goes_both_ways_at_any_length() {
    let r = rig(Options::board());
    let id = r.disk(1, Kind::High);
    for len in [1, 63, 64, 65, 4096, 16384, 16385, 40000, 65535] {
        let out = pattern(len, 7);
        let set = Setup {
            request_type: 0x40,
            request: 1,
            value: 0,
            index: 0,
        };
        assert_eq!(
            r.x.control(id, set, ControlData::Out(&out), LONG),
            Ok(len),
            "{len}"
        );
        let get = Setup {
            request_type: 0xC0,
            request: 2,
            value: 0,
            index: 0,
        };
        let mut back = vec![0; len];
        assert_eq!(
            r.x.control(id, get, ControlData::In(&mut back), LONG),
            Ok(len)
        );
        assert_eq!(back, out);
    }
    r.clean();
}

#[test]
fn a_refused_control_request_leaves_the_endpoint_usable() {
    let r = rig(Options::board());
    let id = r.disk(1, Kind::High);
    let bad = Setup {
        request_type: 0x80,
        request: 0x55,
        value: 0,
        index: 0,
    };
    let mut b = [0; 4];
    for _ in 0..600 {
        // Enough to go round the ring of the control endpoint twice.
        assert_eq!(
            r.x.control(id, bad, ControlData::In(&mut b), LONG),
            Err(UsbError::Stall)
        );
    }
    assert_eq!(r.get_descriptor(id, &mut b), Ok(4));
    assert_eq!(
        r.x.control(id, bad, ControlData::Out(&[1]), LONG),
        Err(UsbError::Invalid)
    );
    r.clean();
}

#[test]
fn bulk_moves_large_amounts_round_the_rings() {
    let r = rig(Options::board());
    let id = r.disk(2, Kind::Super);
    // 700 TRBs per direction: several turns of a ring of 255.
    for round in 0..100u8 {
        let len = 7 * 16384 + round as usize;
        let data = pattern(len, round);
        assert_eq!(r.x.bulk_out(id, OUT, &data, LONG), Ok(len));
        assert_eq!(
            std::mem::take(&mut r.model.lock().device(2, 0).pipe(OUT).output),
            data
        );
        feed(&r, 2, data.clone());
        let mut back = vec![0; len + 1000];
        assert_eq!(r.x.bulk_in(id, IN, &mut back[1..], LONG), Ok(len));
        assert_eq!(back[1..=len], data[..]);
    }
    // More than one TD.
    let data = pattern(1_000_000, 3);
    assert_eq!(r.x.bulk_out(id, OUT, &data, LONG), Ok(data.len()));
    assert_eq!(r.model.lock().device(2, 0).pipe(OUT).output, data);
    r.clean();
}

#[test]
fn short_packets_give_the_right_length_wherever_they_fall() {
    for emulator in [false, true] {
        let opt = if emulator {
            Options::emulator()
        } else {
            Options::board()
        };
        let r = rig(opt);
        let id = r.disk(if emulator { 5 } else { 1 }, Kind::High);
        let port = if emulator { 5 } else { 1 };
        let mut buf = vec![0; 300_000];
        for len in [
            0, 1, 511, 512, 513, 16383, 16384, 16385, 32768, 40000, 49152, 131071, 131072, 131073,
            200_000,
        ] {
            let data = pattern(len, 9);
            feed(&r, port, data.clone());
            // A message that ends where a TD ends needs a zero length packet.
            if len > 0 && len % (128 * 1024) == 0 {
                feed(&r, port, Vec::new());
            }
            assert_eq!(r.x.bulk_in(id, IN, &mut buf, LONG), Ok(len), "{len}");
            assert_eq!(buf[..len], data[..]);
            // What follows is not disturbed by a late second event.
            feed(&r, port, vec![5; 33]);
            assert_eq!(r.x.bulk_in(id, IN, &mut buf[..512], LONG), Ok(33), "{len}");
        }
        // The buffer is full before the device is done.
        feed(&r, port, pattern(1536, 1));
        assert_eq!(r.x.bulk_in(id, IN, &mut buf[..1024], LONG), Ok(1024));
        assert_eq!(r.x.bulk_in(id, IN, &mut buf[..1024], LONG), Ok(512));
        assert_eq!(r.x.bulk_in(id, IN, &mut [], LONG), Ok(0));
        r.clean();
    }
}

#[test]
fn a_stalled_endpoint_stays_so_until_it_is_reset() {
    let r = rig(Options::board());
    let id = r.disk(1, Kind::High);
    fault(&r, 1, OUT, Fault::Stall);
    assert_eq!(r.x.bulk_out(id, OUT, &[1; 100], LONG), Err(UsbError::Stall));
    assert_eq!(r.x.bulk_out(id, OUT, &[1; 100], LONG), Err(UsbError::Stall));
    r.x.reset_endpoint(id, OUT).unwrap();
    assert_eq!(r.model.lock().slots[id as usize].eps[4].toggle, 0);
    let clear = Setup {
        request_type: 2,
        request: 1,
        value: 0,
        index: OUT as u16,
    };
    r.x.control(id, clear, ControlData::None, LONG).unwrap();
    assert_eq!(r.x.bulk_out(id, OUT, &[2; 100], LONG), Ok(100));
    assert_eq!(r.model.lock().device(1, 0).pipe(OUT).output, vec![2; 100]);
    r.clean();
}

#[test]
fn reset_endpoint_clears_the_toggle_of_a_healthy_endpoint() {
    let r = rig(Options::board());
    let id = r.disk(1, Kind::High);
    for _ in 0..3 {
        assert_eq!(r.x.bulk_out(id, OUT, &[1; 10], LONG), Ok(10));
    }
    assert_eq!(r.model.lock().slots[id as usize].eps[4].toggle, 3);
    r.x.reset_endpoint(id, OUT).unwrap();
    r.x.reset_endpoint(id, IN).unwrap();
    r.x.reset_endpoint(id, 0).unwrap();
    assert_eq!(r.model.lock().slots[id as usize].eps[4].toggle, 0);
    assert_eq!(r.x.bulk_out(id, OUT, &[1; 10], LONG), Ok(10));
    feed(&r, 1, vec![3; 10]);
    assert_eq!(r.x.bulk_in(id, IN, &mut [0; 512], LONG), Ok(10));
    r.clean();
}

#[test]
fn transfer_errors_are_retried_and_reported() {
    let r = rig(Options::board());
    let id = r.disk(1, Kind::High);
    fault(&r, 1, OUT, Fault::Errors(3));
    assert_eq!(r.x.bulk_out(id, OUT, &[4; 40000], LONG), Ok(40000));
    fault(&r, 1, OUT, Fault::Errors(20));
    assert_eq!(r.x.bulk_out(id, OUT, &[5; 10], LONG), Err(UsbError::Io));
    r.model.lock().device(1, 0).pipe(OUT).fault = None;
    assert_eq!(r.x.bulk_out(id, OUT, &[6; 10], LONG), Ok(10));
    fault(&r, 1, IN, Fault::Babble);
    assert_eq!(r.x.bulk_in(id, IN, &mut [0; 512], LONG), Err(UsbError::Io));
    feed(&r, 1, vec![1; 7]);
    assert_eq!(r.x.bulk_in(id, IN, &mut [0; 512], LONG), Ok(7));
    // A buffer that is not a multiple of the packet size and a longer message.
    feed(&r, 1, vec![1; 700]);
    assert_eq!(r.x.bulk_in(id, IN, &mut [0; 600], LONG), Err(UsbError::Io));
    fault(&r, 1, 0, Fault::Errors(2));
    assert_eq!(r.get_descriptor(id, &mut [0; 18]), Ok(18));
    r.clean();
}

#[test]
fn a_silent_device_times_out_and_the_endpoint_stays_usable() {
    let r = rig(Options::board());
    let id = r.disk(1, Kind::High);
    let mut buf = vec![0; 100_000];
    for silent_after in [0, 100, 16384, 20000, 65536] {
        feed(&r, 1, pattern(70_000, 2));
        fault(&r, 1, IN, Fault::Silent(silent_after));
        assert_eq!(
            r.x.bulk_in(id, IN, &mut buf, 200_000),
            Err(UsbError::Timeout),
            "{silent_after}"
        );
        r.model.lock().device(1, 0).pipe(IN).fault = None;
        r.model.lock().device(1, 0).pipe(IN).input.clear();
        feed(&r, 1, vec![8; 21]);
        assert_eq!(r.x.bulk_in(id, IN, &mut buf, LONG), Ok(21));
    }
    // Nothing to read at all.
    for _ in 0..300 {
        assert_eq!(
            r.x.bulk_in(id, IN, &mut buf[..100], 1_000),
            Err(UsbError::Timeout)
        );
    }
    fault(&r, 1, 0, Fault::Silent(0));
    let before = r.env.time();
    assert_eq!(
        r.x.control(
            id,
            Setup {
                request_type: 0x80,
                request: 0,
                value: 0,
                index: 0
            },
            ControlData::In(&mut buf[..2]),
            100_000
        ),
        Err(UsbError::Timeout)
    );
    assert!(r.env.time() - before < 2_000_000);
    r.model.lock().device(1, 0).pipe(0).fault = None;
    assert_eq!(r.get_descriptor(id, &mut buf[..18]), Ok(18));
    r.clean();
}

fn next_report(r: &Rig, id: DeviceId, buf: &mut [u8]) -> Option<usize> {
    for _ in 0..50 {
        if let Some(n) = r.x.interrupt_read(id, POLLED, buf).unwrap() {
            return Some(n);
        }
        r.x.wait_event(2_000);
    }
    None
}

fn report(r: &Rig, port: u8, data: &[u8]) {
    r.model
        .lock()
        .device(port, 0)
        .pipe(POLLED)
        .input
        .push_back(data.to_vec());
}

#[test]
fn interrupt_reports_arrive_in_order_for_a_long_time() {
    let r = rig(Options::board());
    let id = r.disk(1, Kind::High);
    r.x.interrupt_start(id, POLLED, 8).unwrap();
    r.x.interrupt_start(id, POLLED, 8).unwrap();
    let mut buf = [0; 8];
    assert_eq!(r.x.interrupt_read(id, POLLED, &mut buf), Ok(None));
    for i in 0..700u32 {
        report(&r, 1, &i.to_le_bytes());
        assert_eq!(next_report(&r, id, &mut buf), Some(4), "{i}");
        assert_eq!(buf[..4], i.to_le_bytes());
    }
    // Nobody reads: the oldest are dropped.
    for i in 0..100u8 {
        report(&r, 1, &[i; 8]);
    }
    for _ in 0..100 {
        r.env.sleep_us(1_000);
    }
    let mut seen = Vec::new();
    while let Some(n) = r.x.interrupt_read(id, POLLED, &mut buf).unwrap() {
        assert_eq!(n, 8);
        seen.push(buf[0]);
    }
    assert_eq!(seen, (84..100).collect::<Vec<_>>());
    // A shorter buffer than a report.
    report(&r, 1, &[9; 8]);
    assert_eq!(next_report(&r, id, &mut buf[..3]), Some(3));
    assert_eq!(
        r.x.bulk_in(id, POLLED, &mut buf, LONG),
        Err(UsbError::Invalid)
    );
    r.clean();
}

#[test]
fn an_interrupt_endpoint_is_restarted_after_an_error() {
    let r = rig(Options::board());
    let id = r.disk(1, Kind::High);
    r.x.interrupt_start(id, POLLED, 8).unwrap();
    let mut buf = [0; 8];
    for f in [Fault::Errors(1), Fault::Stall, Fault::Babble] {
        r.model.lock().device(1, 0).pipe(POLLED).input.clear();
        fault(&r, 1, POLLED, f);
        r.env.sleep_us(5_000);
        let want = if f == Fault::Stall {
            UsbError::Stall
        } else {
            UsbError::Io
        };
        assert_eq!(r.x.interrupt_read(id, POLLED, &mut buf), Err(want), "{f:?}");
        r.model.lock().device(1, 0).pipe(POLLED).halted = false;
        r.x.reset_endpoint(id, POLLED).unwrap();
        r.x.interrupt_start(id, POLLED, 8).unwrap();
        report(&r, 1, &[1, 2, 3]);
        assert_eq!(next_report(&r, id, &mut buf), Some(3), "{f:?}");
    }
    // A reset of a polled endpoint that is fine.
    r.x.reset_endpoint(id, POLLED).unwrap();
    r.x.interrupt_start(id, POLLED, 4).unwrap();
    report(&r, 1, &[4; 2]);
    assert_eq!(next_report(&r, id, &mut buf), Some(2));
    r.clean();
}

#[test]
fn lost_interrupts_only_cost_time() {
    let r = rig(Options::board());
    r.model.lock().lose_interrupts = true;
    let id = r.disk(1, Kind::High);
    assert_eq!(r.x.bulk_out(id, OUT, &[1; 100_000], LONG), Ok(100_000));
    r.x.interrupt_start(id, POLLED, 8).unwrap();
    report(&r, 1, &[7]);
    let before = r.env.time();
    r.x.wait_event(LONG);
    r.x.wait_event(LONG);
    assert!(r.env.time() - before < 2_000_000);
    assert_eq!(r.x.interrupt_read(id, POLLED, &mut [0; 8]), Ok(Some(1)));
    r.clean();
}

#[test]
fn a_shared_interrupt_line_is_not_claimed() {
    let r = rig(Options::board());
    while r.x.handle_interrupt() {}
    assert!(!r.x.handle_interrupt());
}

#[test]
fn threads_use_different_endpoints_at_the_same_time() {
    let r = rig(Options::board());
    let a = r.disk(1, Kind::High);
    let b = r.disk(3, Kind::Super);
    r.x.interrupt_start(a, POLLED, 8).unwrap();
    let data = pattern(50_000, 4);
    let forever = u64::MAX;
    std::thread::scope(|s| {
        s.spawn(|| {
            for _ in 0..40 {
                assert_eq!(r.x.bulk_out(a, OUT, &data, forever), Ok(data.len()));
            }
        });
        s.spawn(|| {
            let mut buf = vec![0; 60_000];
            for _ in 0..40 {
                feed(&r, 3, data.clone());
                assert_eq!(r.x.bulk_in(b, IN, &mut buf, forever), Ok(data.len()));
                assert_eq!(buf[..data.len()], data[..]);
            }
        });
        s.spawn(|| {
            let mut buf = vec![0; 60_000];
            for _ in 0..40 {
                assert_eq!(r.x.bulk_out(b, OUT, &data, forever), Ok(data.len()));
                assert_eq!(r.get_descriptor(a, &mut buf[..18]), Ok(18));
            }
        });
        s.spawn(|| {
            let mut buf = [0; 8];
            for i in 0..40u8 {
                report(&r, 1, &[i]);
                loop {
                    if r.x.interrupt_read(a, POLLED, &mut buf).unwrap() == Some(1) {
                        break;
                    }
                    r.x.wait_event(1_000);
                }
                assert_eq!(buf[0], i);
            }
        });
    });
    assert_eq!(
        r.model.lock().device(3, 0).pipe(OUT).output.len(),
        40 * 50_000
    );
    r.clean();
}

#[test]
fn detach_ends_the_transfers_of_the_device() {
    let r = rig(Options::board());
    let id = r.disk(1, Kind::High);
    r.x.interrupt_start(id, POLLED, 8).unwrap();
    std::thread::scope(|s| {
        let reader = s.spawn(|| r.x.bulk_in(id, IN, &mut [0; 100_000], u64::MAX));
        for _ in 0..50 {
            r.env.sleep_us(100);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        r.x.detach(id);
        assert_eq!(reader.join().unwrap(), Err(UsbError::Gone));
    });
    assert_eq!(r.x.bulk_out(id, OUT, &[0], LONG), Err(UsbError::Gone));
    assert_eq!(
        r.x.interrupt_read(id, POLLED, &mut [0; 8]),
        Err(UsbError::Gone)
    );
    r.x.detach(id);
    r.x.detach(0);
    r.x.detach(200);
    // The slot is used again.
    r.model.lock().unplug(1);
    assert_eq!(r.disk(1, Kind::High), id);
    r.clean();
}

#[test]
fn a_change_after_the_last_look_is_not_lost() {
    let r = rig(Options::board());
    r.model.lock().plug(2, Device::new(Kind::Super));
    r.x.wait_event(LONG);
    assert!(r.x.port_status(2).changed);
    // Unplugged between looking and acknowledging: no new event from the
    // controller, the old change bit is still set.
    r.model.lock().unplug(2);
    r.model.lock().link_changed(2);
    r.x.clear_port_changes(2);
    let before = r.env.time();
    r.x.wait_event(LONG);
    assert!(r.env.time() - before < 1_000_000);
    let s = r.x.port_status(2);
    assert!(s.changed && !s.connected, "{s:?}");
    r.clean();
}

#[test]
fn an_unplugged_device_is_seen_and_its_transfers_fail() {
    let r = rig(Options::board());
    let id = r.disk(2, Kind::Super);
    r.x.wait_event(LONG);
    r.x.clear_port_changes(2);
    r.model.lock().unplug(2);
    r.x.wait_event(LONG);
    let s = r.x.port_status(2);
    assert!(s.changed && !s.connected && !s.enabled);
    assert_eq!(r.x.bulk_out(id, OUT, &[0; 10], LONG), Err(UsbError::Io));
    r.x.detach(id);
    r.x.clear_port_changes(2);
    assert!(!r.x.port_status(2).changed);
    r.model.lock().plug(2, Device::new(Kind::Super));
    r.x.wait_event(LONG);
    assert!(r.x.port_status(2).changed);
    r.clean();
}

#[test]
fn a_hub_and_a_slow_device_behind_it() {
    let r = rig(Options::board());
    let mut hub = Device::new(Kind::High);
    hub.children.insert(3, Device::new(Kind::Full));
    let hub_eps = [endpoint(0x81, EndpointKind::Interrupt, 1)];
    let h = r.enumerate(1, hub, &hub_eps);
    let info = HubInfo {
        ports: 4,
        think_time: 2,
        per_port_translators: false,
    };
    r.x.configure(h, &hub_eps, Some(info)).unwrap();
    {
        let m = r.model.lock();
        let w = m.slots[h as usize].words;
        assert_eq!(w[0] >> 26 & 1, 1, "hub flag");
        assert_eq!(w[1] >> 24, 4, "ports");
        assert_eq!(w[2] >> 16 & 3, 2, "think time");
    }
    let place = Topology {
        root_port: 1,
        route: 3,
        speed: Speed::Full,
        translator: Some(Translator {
            hub: h,
            port: 3,
            per_port: false,
        }),
    };
    let id = r.address(place, &disk_endpoints(Kind::Full));
    assert_eq!(r.x.bulk_out(id, OUT, &[1; 200], LONG), Ok(200));
    assert!(r.model.lock().device(1, 0).tt_clears.is_empty());

    // Every failure of a control or bulk transfer clears the hub's buffer.
    r.model.lock().device(1, 3).pipe(OUT).fault = Some(Fault::Errors(1));
    assert_eq!(r.x.bulk_out(id, OUT, &[1; 200], LONG), Err(UsbError::Io));
    let address = id as u16 + 10;
    assert_eq!(
        r.model.lock().device(1, 0).tt_clears,
        [(2 | (address << 4) | (2 << 11), 1)]
    );
    r.model.lock().device(1, 0).tt_clears.clear();
    r.model.lock().device(1, 3).pipe(IN).fault = Some(Fault::Silent(0));
    assert_eq!(
        r.x.bulk_in(id, IN, &mut [0; 64], 50_000),
        Err(UsbError::Timeout)
    );
    assert_eq!(
        r.model.lock().device(1, 0).tt_clears,
        [(1 | (address << 4) | (2 << 11) | 0x8000, 1)]
    );
    r.model.lock().device(1, 0).tt_clears.clear();
    r.model.lock().device(1, 3).pipe(IN).fault = None;
    let bad = Setup {
        request_type: 0x80,
        request: 0x55,
        value: 0,
        index: 0,
    };
    assert_eq!(
        r.x.control(id, bad, ControlData::None, LONG),
        Err(UsbError::Stall)
    );
    assert_eq!(
        r.model.lock().device(1, 0).tt_clears,
        [(address << 4, 1), ((address << 4) | 0x8000, 1)]
    );
    r.clean();
}

#[test]
fn superspeed_out_behind_a_hub_does_not_burst() {
    let r = rig(Options::board());
    let mut hub = Device::new(Kind::Super);
    hub.children.insert(1, Device::new(Kind::Super));
    let h = r.enumerate(2, hub, &[]);
    r.x.configure(
        h,
        &[],
        Some(HubInfo {
            ports: 4,
            think_time: 0,
            per_port_translators: false,
        }),
    )
    .unwrap();
    let id = r.address(
        Topology {
            root_port: 2,
            route: 1,
            speed: Speed::Super,
            translator: None,
        },
        &disk_endpoints(Kind::Super),
    );
    let m = r.model.lock();
    assert_eq!(m.slots[id as usize].eps[3].burst, 15);
    assert_eq!(m.slots[id as usize].eps[4].burst, 0);
    // bInterval 8 at SuperSpeed means 2^7 microframes.
    assert_eq!(m.slots[id as usize].eps[7].interval, 7);
    drop(m);
    r.clean();
}

#[test]
fn intervals_follow_the_speed() {
    let r = rig(Options::board());
    let mut e = endpoint(0x83, EndpointKind::Interrupt, 8);
    for (kind, b_interval, want) in [
        (Kind::Low, 10, 6),
        (Kind::Full, 1, 3),
        (Kind::Full, 255, 10),
        (Kind::High, 4, 3),
    ] {
        e.interval = b_interval;
        let id = r.enumerate(1, Device::new(kind), &[e]);
        assert_eq!(r.model.lock().slots[id as usize].eps[7].interval, want);
        r.x.detach(id);
        r.model.lock().unplug(1);
    }
    r.clean();
}

#[test]
fn bad_arguments_are_refused() {
    let r = rig(Options::board());
    let id = r.disk(1, Kind::High);
    assert_eq!(r.x.reset_port(0), Err(UsbError::Invalid));
    assert_eq!(r.x.reset_port(6), Err(UsbError::Invalid));
    assert_eq!(r.x.reset_port(2), Err(UsbError::Gone));
    assert!(!r.x.port_status(99).connected);
    r.x.clear_port_changes(0);
    let mut b = [0; 4];
    for (dev, ep) in [(id, 0x80), (id, 0x91), (id, 0x85), (0, IN), (99, IN)] {
        assert!(r.x.bulk_in(dev, ep, &mut b, LONG).is_err(), "{dev} {ep:#x}");
    }
    assert_eq!(r.x.bulk_in(id, OUT, &mut b, LONG), Err(UsbError::Invalid));
    assert_eq!(r.x.bulk_out(id, IN, &b, LONG), Err(UsbError::Invalid));
    assert_eq!(
        r.x.interrupt_start(id, IN, 8),
        Err(UsbError::Invalid),
        "bulk endpoint"
    );
    assert_eq!(r.x.interrupt_start(id, POLLED, 0), Err(UsbError::Invalid));
    assert_eq!(
        r.x.interrupt_start(id, POLLED, 100_000),
        Err(UsbError::Invalid)
    );
    assert_eq!(
        r.x.interrupt_read(id, POLLED, &mut b),
        Err(UsbError::Invalid)
    );
    assert_eq!(r.x.set_control_packet_size(id, 100), Err(UsbError::Invalid));
    let twice = [endpoint(IN, EndpointKind::Bulk, 512); 2];
    assert_eq!(r.x.configure(id, &twice, None), Err(UsbError::Invalid));
    let huge = [endpoint(IN, EndpointKind::Bulk, 4000)];
    assert_eq!(r.x.configure(id, &huge, None), Err(UsbError::Invalid));
    // Isochronous endpoints are left out, the rest is configured.
    let audio = [
        endpoint(0x84, EndpointKind::Isochronous, 192),
        endpoint(IN, EndpointKind::Bulk, 512),
    ];
    r.x.configure(id, &audio, None).unwrap();
    assert_eq!(r.x.bulk_out(id, OUT, &b, LONG), Err(UsbError::Invalid));
    feed(&r, 1, vec![1; 3]);
    assert_eq!(r.x.bulk_in(id, IN, &mut b, LONG), Ok(3));
    r.clean();
}

#[test]
fn port_resets_that_fail_are_reported() {
    let r = rig(Options::board());
    r.model.lock().plug(1, Device::new(Kind::High));
    r.model.lock().hang_port_reset = true;
    let before = r.env.time();
    assert_eq!(r.x.reset_port(1), Err(UsbError::Timeout));
    assert!(r.env.time() - before < 2_000_000);
    r.model.lock().plug(2, Device::new(Kind::Super));
    assert_eq!(r.x.reset_port(2), Err(UsbError::Timeout));
    r.model.lock().hang_port_reset = false;
    assert_eq!(r.x.reset_port(1), Ok(Speed::High));
    assert_eq!(r.x.reset_port(2), Ok(Speed::Super));
    r.clean();
}

#[test]
fn hanging_links_and_lost_port_power_are_repaired() {
    let r = rig(Options::board());
    r.model.lock().plug(2, Device::new(Kind::Super));
    r.model.lock().hang_link(2);
    r.x.wait_event(LONG);
    for _ in 0..5 {
        r.x.wait_event(100_000);
    }
    let s = r.x.port_status(2);
    assert!(s.connected && s.enabled && s.changed, "{s:?}");

    r.model.lock().over_current(3);
    assert!(!r.model.lock().port_powered(3));
    for _ in 0..30 {
        r.x.wait_event(100_000);
    }
    assert!(r.model.lock().port_powered(3));
    r.clean();
}

#[test]
fn a_hanging_command_is_aborted() {
    let r = rig(Options::board());
    let id = r.disk(1, Kind::High);
    // Address Device never answers.
    r.model.lock().plug(2, Device::new(Kind::Super));
    r.x.reset_port(2).unwrap();
    r.model.lock().hang_command = Some(11);
    let before = r.env.time();
    let place = Topology {
        root_port: 2,
        route: 0,
        speed: Speed::Super,
        translator: None,
    };
    assert_eq!(r.x.attach(place), Err(UsbError::Timeout));
    assert!(r.env.time() - before < 12_000_000);
    r.model.lock().hang_command = None;
    let other = r.x.attach(place).unwrap();
    assert_ne!(other, id);
    assert_eq!(r.x.bulk_out(id, OUT, &[1], LONG), Ok(1));
    r.clean();
}

#[test]
fn a_dead_controller_is_found_and_restarted_once() {
    let r = rig(Options::board());
    let id = r.disk(1, Kind::High);
    r.x.interrupt_start(id, POLLED, 8).unwrap();
    r.x.wait_event(LONG);
    r.x.clear_port_changes(1);
    std::thread::scope(|s| {
        let reader = s.spawn(|| r.x.bulk_in(id, IN, &mut [0; 100_000], u64::MAX));
        for _ in 0..50 {
            r.env.sleep_us(100);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        r.model.lock().die();
        assert_eq!(reader.join().unwrap(), Err(UsbError::Gone));
    });
    assert!(!r.x.is_alive());
    assert_eq!(r.x.bulk_out(id, OUT, &[0], LONG), Err(UsbError::Gone));
    assert_eq!(
        r.x.interrupt_read(id, POLLED, &mut [0; 8]),
        Err(UsbError::Gone)
    );
    // The USB core sees the ports empty and drops its devices.
    r.x.wait_event(LONG);
    let s = r.x.port_status(1);
    assert!(s.changed && !s.connected);
    r.x.clear_port_changes(1);
    r.x.detach(id);
    let resets = r.model.lock().resets;
    r.x.wait_event(LONG);
    assert!(r.x.is_alive());
    assert_eq!(r.model.lock().resets, resets + 1);
    let s = r.x.port_status(1);
    assert!(s.changed && s.connected);
    assert_eq!(r.x.reset_port(1), Ok(Speed::High));
    let id = r.address(
        Topology {
            root_port: 1,
            route: 0,
            speed: Speed::High,
            translator: None,
        },
        &disk_endpoints(Kind::High),
    );
    assert_eq!(r.x.bulk_out(id, OUT, &[1; 99], LONG), Ok(99));

    // Dying again soon: no restart loop.
    r.model.lock().die();
    for _ in 0..4 {
        r.x.wait_event(10_000);
    }
    assert!(!r.x.is_alive());
    assert_eq!(r.model.lock().resets, resets + 1);
    r.clean();
}

#[test]
fn a_controller_that_ignores_the_abort_is_given_up_on() {
    let r = rig(Options::board());
    let id = r.disk(1, Kind::High);
    {
        let mut m = r.model.lock();
        m.hang_command = Some(15);
        m.abort_broken = true;
    }
    fault(&r, 1, IN, Fault::Silent(0));
    let before = r.env.time();
    assert_eq!(
        r.x.bulk_in(id, IN, &mut [0; 512], 100_000),
        Err(UsbError::Gone)
    );
    assert!(r.env.time() - before < 30_000_000);
    assert!(!r.x.is_alive());
    assert!(r.model.lock().halted());
    r.x.detach(id);
    r.clean();
}

#[test]
fn stop_ends_everything() {
    let r = rig(Options::board());
    let id = r.disk(1, Kind::High);
    r.x.stop();
    assert!(!r.x.is_alive());
    assert!(r.model.lock().halted());
    assert_eq!(r.x.bulk_out(id, OUT, &[0], LONG), Err(UsbError::Gone));
    let resets = r.model.lock().resets;
    for _ in 0..3 {
        r.x.wait_event(1_000);
    }
    assert_eq!(r.model.lock().resets, resets);
    r.clean();
}

/// With the registers of the board the driver is what `fe-usb` asks for.
#[allow(dead_code)]
fn usable_by_the_usb_core(x: Arc<Xhci<fe_hal::RawMmio, TestLock>>) -> Arc<dyn HostController> {
    x
}
