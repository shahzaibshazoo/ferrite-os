//! Hubs, ports, speeds, attach and removal.

use crate::Rig;
use crate::bus::{At, HubSpec};
use crate::models::*;
use fe_hal::Env;
use fe_usb::host::Speed;

#[test]
fn the_tree_of_a_pi_4() {
    let rig = Rig::new();
    let hub = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
    let keyboard = rig.bus.plug(At::Hub(hub, 3), Hid::keyboard());
    let stick = rig.bus.plug(
        At::Hub(hub, 4),
        Stick::new(Speed::High, vec![Unit::new(1 << 20)]),
    );
    rig.wait("devices", || {
        rig.inputs() == 1 && rig.disks() == 1 && rig.devices() == 3
    });
    let info = rig.bus.hub_info(hub).unwrap();
    assert_eq!(
        (info.ports, info.think_time, info.per_port_translators),
        (4, 3, false)
    );
    let k = rig.bus.place(keyboard).unwrap();
    assert_eq!((k.root_port, k.route, k.speed), (1, 3, Speed::Full));
    assert_eq!(k.translator.map(|t| t.port), Some(3));
    let s = rig.bus.place(stick).unwrap();
    assert_eq!((s.route, s.speed, s.translator), (4, Speed::High, None));

    let devices = rig.sink.0.lock().unwrap().devices.clone();
    let paths: Vec<&str> = devices.iter().map(|d| d.path.as_str()).collect();
    assert_eq!(paths, ["1", "1.3", "1.4"]);
    let mut text = String::new();
    fe_usb::write_device_list(&mut text, &devices).unwrap();
    assert!(
        text.contains("2109:3431") && text.contains("[hub]"),
        "{text}"
    );
    assert!(text.contains("Ferrite Test stick  [storage]"), "{text}");
    assert!(
        text.contains("QEMU QEMU USB Keyboard  [keyboard]"),
        "{text}"
    );
    rig.check();
}

#[test]
fn five_levels_of_hubs_and_no_sixth() {
    let rig = Rig::new();
    let mut hub = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
    let mut hubs = vec![hub];
    for port in 2..=4 {
        hub = rig.bus.plug_hub(At::Hub(hub, port), HubSpec::vl805());
        hubs.push(hub);
    }
    // The fifth is a full speed hub with a keyboard behind it.
    let fifth = rig.bus.plug_hub(At::Hub(hub, 1), HubSpec::qemu());
    let keyboard = rig.bus.plug(At::Hub(fifth, 8), Hid::keyboard());
    let sixth = rig.bus.plug_hub(At::Hub(fifth, 2), HubSpec::qemu());
    rig.bus.plug(At::Hub(sixth, 1), Hid::mouse());
    rig.wait("keyboard", || rig.inputs() == 1 && rig.devices() == 7);
    rig.run_for(1_000);
    assert_eq!(rig.inputs(), 1, "the device behind the sixth hub appeared");
    assert_eq!(rig.env.lines("nested too deeply"), 1);
    let place = rig.bus.place(keyboard).unwrap();
    assert_eq!(place.route, 0x8_1432);
    // Its translator is in the fourth hub, the last high speed one.
    assert_eq!(place.translator.map(|t| t.port), Some(1));

    // Pulling the second hub takes everything behind it.
    rig.bus.unplug(At::Hub(hubs[0], 2));
    rig.wait("all gone", || rig.inputs() == 0 && rig.devices() == 1);
    assert_eq!(rig.bus.slots_in_use(), 1);
    rig.check();
}

#[test]
fn hubs_with_several_translators_and_superspeed() {
    let rig = Rig::new();
    let mut spec = HubSpec::vl805();
    spec.multi_tt = true;
    spec.ports = 7;
    let multi = rig.bus.plug_hub(At::Root(1), spec);
    let keyboard = rig.bus.plug(At::Hub(multi, 7), Hid::keyboard());
    let mut spec = HubSpec::vl805();
    spec.speed = Speed::Super;
    spec.ports = 4;
    let ss = rig.bus.plug_hub(At::Root(2), spec);
    let inner = {
        let mut spec = HubSpec::vl805();
        spec.speed = Speed::Super;
        rig.bus.plug_hub(At::Hub(ss, 2), spec)
    };
    let stick = rig.bus.plug(
        At::Hub(inner, 3),
        Stick::new(Speed::Super, vec![Unit::new(1 << 20)]),
    );
    rig.wait("devices", || rig.inputs() == 1 && rig.disks() == 1);
    assert!(rig.bus.hub_info(multi).unwrap().per_port_translators);
    let t = rig.bus.place(keyboard).unwrap().translator.unwrap();
    assert_eq!((t.port, t.per_port), (7, true));
    assert_eq!(rig.bus.hub_depth(ss), Some(0));
    assert_eq!(rig.bus.hub_depth(inner), Some(1));
    assert_eq!(rig.bus.place(stick).unwrap().route, 0x32);
    rig.bus.unplug(At::Hub(ss, 2));
    rig.wait("gone", || rig.disks() == 0);
    rig.check();
}

#[test]
fn plugging_and_pulling_at_any_moment() {
    let rig = Rig::new();
    let hub = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
    rig.wait("hub", || rig.devices() == 1);
    let mut rng = crate::reports::Random(7);
    for _ in 0..25 {
        match rng.below(3) {
            0 => {
                rig.bus.plug(At::Hub(hub, 2), Hid::keyboard());
            }
            1 => {
                rig.bus.plug(
                    At::Hub(hub, 2),
                    Stick::new(Speed::High, vec![Unit::new(1 << 20)]),
                );
            }
            _ => {
                let inner = rig.bus.plug_hub(At::Hub(hub, 2), HubSpec::qemu());
                rig.bus.plug(At::Hub(inner, 1), Hid::mouse());
            }
        }
        // Anywhere from in the middle of the debounce to well after the drivers started.
        rig.run_for(rng.below(700) as u64);
        rig.bus.unplug(At::Hub(hub, 2));
        rig.run_for(rng.below(60) as u64);
    }
    rig.wait("quiet", || {
        rig.devices() == 1 && rig.inputs() == 0 && rig.disks() == 0
    });
    rig.wait("slots", || rig.bus.slots_in_use() == 1);
    // And it still works.
    rig.bus.plug(At::Hub(hub, 2), Hid::keyboard());
    rig.wait("keyboard", || rig.inputs() == 1);
    rig.check();
}

#[test]
fn pulling_the_root_hub_port_in_the_middle() {
    let rig = Rig::new();
    let mut rng = crate::reports::Random(99);
    for _ in 0..12 {
        let hub = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
        rig.bus.plug(At::Hub(hub, 1), Hid::keyboard());
        rig.bus.plug(
            At::Hub(hub, 2),
            Stick::new(Speed::High, vec![Unit::new(1 << 20)]),
        );
        rig.run_for(rng.below(900) as u64);
        rig.bus.unplug(At::Root(1));
        rig.wait("empty", || {
            rig.bus.slots_in_use() == 0 && rig.inputs() == 0 && rig.disks() == 0
        });
    }
    rig.check();
}

#[test]
fn a_device_that_never_answers() {
    let rig = Rig::new();
    let hub = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
    rig.wait("hub", || rig.devices() == 1);
    rig.bus.plug(At::Hub(hub, 1), Broken::silent());
    rig.wait("give up", || rig.env.lines("giving up") == 1);
    assert_eq!(rig.bus.attaches(), 1 + 4);
    assert_eq!(rig.bus.slots_in_use(), 1);
    assert!(
        rig.bus.tt_resets(hub) == 0,
        "no translator for a high speed device"
    );
    // Others still work, and the port works again after unplugging.
    rig.bus.plug(At::Hub(hub, 2), Hid::keyboard());
    rig.wait("keyboard", || rig.inputs() == 1);
    rig.run_for(3_000);
    assert_eq!(rig.env.lines("giving up"), 1);
    rig.bus.unplug(At::Hub(hub, 1));
    rig.run_for(100);
    rig.bus.plug(At::Hub(hub, 1), Hid::mouse());
    rig.wait("mouse", || rig.inputs() == 2);
    rig.check();
}

#[test]
fn devices_that_work_at_the_third_attempt() {
    let rig = Rig::new();
    let hub = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
    rig.bus
        .plug(At::Hub(hub, 1), Broken::flaky(Hid::keyboard(), 2));
    rig.bus.plug(At::Root(2), Broken::flaky(Hid::mouse(), 3));
    rig.wait("both", || rig.inputs() == 2);
    assert_eq!(rig.env.lines("giving up"), 0);
    // A full speed device behind the high speed hub: its translator is cleared.
    assert!(rig.bus.tt_resets(hub) >= 1);
    rig.check();
}

#[test]
fn over_current() {
    let rig = Rig::new();
    let hub = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
    rig.bus.plug(At::Hub(hub, 1), Hid::keyboard());
    rig.wait("keyboard", || rig.inputs() == 1);
    rig.bus.over_current(At::Hub(hub, 1), true);
    rig.wait("removed", || rig.inputs() == 0);
    rig.bus.over_current(At::Hub(hub, 1), false);
    rig.wait("back", || rig.inputs() == 1);
    assert!(rig.env.lines("over current") >= 1);
    rig.bus.over_current(At::Root(2), true);
    rig.run_for(6_000);
    assert!(rig.env.lines("port stays off") >= 1);
    rig.check();
}

#[test]
fn a_hub_that_stops_answering_is_started_again() {
    let rig = Rig::new();
    let outer = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
    let hung = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    rig.bus.plug(At::Hub(outer, 1), Broken::hub(hung.clone()));
    rig.wait("hub", || rig.devices() == 2);
    hung.store(true, std::sync::atomic::Ordering::Relaxed);
    rig.wait("noticed", || rig.env.lines("hub does not answer") >= 1);
    rig.wait("again", || rig.devices() == 2);
    // One that keeps hanging is given up in the end.
    for _ in 0..3 {
        rig.wait("hub", || rig.devices() == 2);
        hung.store(true, std::sync::atomic::Ordering::Relaxed);
        rig.wait("removed", || rig.devices() == 1);
    }
    rig.wait("give up", || {
        rig.env.lines("hub does not answer, giving up") == 1
    });
    rig.run_for(1_000);
    assert_eq!(rig.devices(), 1);
    rig.check();
}

#[test]
fn a_hub_without_a_working_status_endpoint_is_polled() {
    let rig = Rig::new();
    let hub = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
    rig.bus.break_hub_status(hub);
    rig.wait("hub", || rig.env.lines("polling instead") == 1);
    rig.bus.plug(At::Hub(hub, 1), Hid::keyboard());
    rig.wait("keyboard", || rig.inputs() == 1);
    rig.bus.unplug(At::Hub(hub, 1));
    rig.wait("gone", || rig.inputs() == 0);
    rig.check();
}

#[test]
fn keys_keep_working_while_a_broken_device_is_retried() {
    let rig = Rig::new();
    let hub = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
    let keyboard = Hid::keyboard();
    let keys = keyboard.state.clone();
    rig.bus.plug(At::Hub(hub, 1), keyboard);
    rig.wait("keyboard", || rig.inputs() == 1);
    rig.bus.plug(At::Hub(hub, 2), Broken::silent());
    rig.run_for(400);
    report(&keys, 0, &[0, 0, 4, 0, 0, 0, 0, 0]);
    rig.wait("key", || !rig.sink.keys().is_empty());
    assert_eq!(rig.env.lines("giving up"), 0);
    rig.wait("give up", || rig.env.lines("giving up") == 1);
    rig.check();
}

#[test]
fn an_idle_loop_returns() {
    let env = crate::env::TestEnv::leak();
    let bus = crate::bus::Bus::new(env, 2);
    let sink = std::sync::Arc::new(crate::env::TestSink::default());
    let mut stack = fe_usb::UsbStack::<fe_hal::mock::TestLock>::new(env, bus.clone(), sink.clone());
    let mut worker = stack.storage_worker().unwrap();
    let start = env.now_us();
    for _ in 0..50 {
        stack.run_once(1_000);
        worker.run_once(1_000);
    }
    assert!(env.now_us() - start < 3_000_000);
    assert!(stack.devices().is_empty());
}

#[test]
fn a_port_given_up_for_over_current_stays_quiet() {
    let rig = Rig::new();
    let hub = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
    rig.wait("hub", || rig.devices() == 1);
    // Nothing is connected: the power is off.
    rig.bus.over_current(At::Root(2), true);
    rig.wait("given up", || rig.env.lines("port stays off") >= 1);
    rig.run_for(2_000);
    assert_eq!(rig.env.lines("port 2: over current"), 4);
    // The same on a hub port that keeps reporting it.
    rig.bus.over_current(At::Hub(hub, 3), true);
    rig.wait("given up", || {
        rig.env.lines("port 1.3: over current, port stays off") >= 1
    });
    rig.run_for(5_000);
    assert_eq!(rig.env.lines("port 1.3: over current"), 4);
    // Once the condition is gone the port can be used again.
    rig.bus.over_current(At::Root(2), false);
    rig.run_for(100);
    rig.bus.plug(At::Root(2), Hid::keyboard());
    rig.wait("keyboard", || rig.inputs() == 1);
    rig.check();
}

#[test]
fn rare_over_current_events_do_not_add_up() {
    let rig = Rig::new();
    let hub = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
    rig.bus.plug(At::Hub(hub, 1), Hid::keyboard());
    for _ in 0..5 {
        rig.wait("keyboard", || rig.inputs() == 1);
        rig.run_for(11_000);
        rig.bus.over_current(At::Hub(hub, 1), true);
        rig.wait("removed", || rig.inputs() == 0);
        rig.bus.over_current(At::Hub(hub, 1), false);
    }
    rig.wait("still works", || rig.inputs() == 1);
    assert_eq!(rig.env.lines("port stays off"), 0);
    rig.check();
}

#[test]
fn the_end_of_a_hub_over_current_is_not_another_one() {
    let rig = Rig::new();
    let hub = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
    rig.bus.plug(At::Hub(hub, 2), Hid::keyboard());
    rig.wait("keyboard", || rig.inputs() == 1);
    rig.bus.hub_over_current(hub, true);
    rig.wait("removed", || rig.inputs() == 0);
    rig.bus.hub_over_current(hub, false);
    rig.wait("back", || rig.inputs() == 1);
    rig.run_for(2_000);
    // One line for each of the four ports.
    assert_eq!(rig.env.lines("over current"), 4);
    assert_eq!(rig.inputs(), 1);
    rig.check();
}
