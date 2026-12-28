//! Keyboards and pointers on the bus.

use crate::Rig;
use crate::bus::{At, HubSpec};
use crate::models::*;
use fe_abi::input as k;
use fe_usb::hid::LedState;
use fe_usb::host::Speed;

fn key(code: u16, value: i32) -> (u16, i32) {
    (code, value)
}

#[test]
fn keyboard_keys_lights_and_repeat() {
    let rig = Rig::new();
    let hid = Hid::keyboard();
    let state = hid.state.clone();
    rig.bus.plug(At::Root(1), hid);
    rig.wait("keyboard", || rig.inputs() == 1);
    let info = rig
        .sink
        .0
        .lock()
        .unwrap()
        .inputs
        .values()
        .next()
        .unwrap()
        .clone();
    assert_eq!(info.name, "QEMU USB Keyboard");
    assert!(info.caps.keyboard);
    assert_eq!((info.vendor, info.product), (0x0627, 1));
    // The boot interface was put into report protocol.
    assert_eq!(state.lock().unwrap().protocol, Some(1));
    rig.wait("lights off", || state.lock().unwrap().lights == [[0]]);

    report(&state, 0, &[0, 0, 4, 0, 0, 0, 0, 0]);
    rig.wait("press", || !rig.sink.keys().is_empty());
    rig.wait("repeats", || {
        rig.sink.keys().iter().filter(|e| e.1 == 2).count() >= 4
    });
    report(&state, 0, &[0; 8]);
    rig.wait("release", || rig.sink.keys().contains(&key(k::KEY_A, 0)));
    let keys = rig.sink.keys();
    assert_eq!(keys.first(), Some(&key(k::KEY_A, 1)));
    assert_eq!(keys.last(), Some(&key(k::KEY_A, 0)));
    assert!(
        keys[1..keys.len() - 1]
            .iter()
            .all(|&e| e == key(k::KEY_A, 2))
    );
    rig.sink.clear_events();
    rig.run_for(1_000);
    assert!(rig.sink.keys().is_empty(), "a released key kept repeating");

    // Caps lock toggles its light, a second press turns it off again.
    for expected in [2u8, 0] {
        report(&state, 0, &[0, 0, 0x39, 0, 0, 0, 0, 0]);
        report(&state, 0, &[0; 8]);
        rig.wait("caps light", || {
            state.lock().unwrap().lights.last() == Some(&vec![expected])
        });
    }
    report(&state, 0, &[0, 0, 0x53, 0, 0, 0, 0, 0]);
    report(&state, 0, &[0; 8]);
    rig.wait("num light", || {
        state.lock().unwrap().lights.last() == Some(&vec![1])
    });
    assert!(rig.leds.get().num);
    // The kernel can set them too.
    rig.leds.set(LedState {
        num: true,
        caps: true,
        scroll: true,
    });
    rig.wait("set lights", || {
        state.lock().unwrap().lights.last() == Some(&vec![7])
    });
    rig.check();
}

#[test]
fn keys_are_released_when_the_keyboard_is_pulled() {
    let rig = Rig::new();
    let hub = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
    let hid = Hid::keyboard();
    let state = hid.state.clone();
    rig.bus.plug(At::Hub(hub, 2), hid);
    rig.wait("keyboard", || rig.inputs() == 1);
    report(&state, 0, &[5, 0, 4, 5, 0, 0, 0, 0]);
    rig.wait("presses", || {
        rig.sink.keys().iter().filter(|e| e.1 == 1).count() == 4
    });
    rig.bus.unplug(At::Hub(hub, 2));
    rig.wait("removal", || rig.inputs() == 0);
    let keys = rig.sink.keys();
    for code in [k::KEY_LEFTCTRL, k::KEY_LEFTALT, k::KEY_A, k::KEY_B] {
        assert!(
            keys.contains(&key(code, 0)),
            "key {code} stays down: {keys:?}"
        );
    }
    rig.check();
}

#[test]
fn mouse_and_tablet_behind_hubs() {
    let rig = Rig::new();
    let hub = rig.bus.plug_hub(At::Root(1), HubSpec::vl805());
    let inner = rig.bus.plug_hub(At::Hub(hub, 1), HubSpec::qemu());
    let mouse = Hid::mouse();
    let tablet = Hid::tablet();
    let (m, t) = (mouse.state.clone(), tablet.state.clone());
    let mouse_node = rig.bus.plug(At::Hub(inner, 3), mouse);
    rig.bus.plug(At::Hub(hub, 4), tablet);
    rig.wait("both", || rig.inputs() == 2);
    // The translator of the low speed mouse is in the high speed hub.
    let place = rig.bus.place(mouse_node).unwrap();
    assert_eq!(place.speed, Speed::Low);
    assert_eq!(place.route, 0x31);
    assert_eq!(
        place.translator.map(|t| (t.port, t.per_port)),
        Some((1, false))
    );

    report(&m, 0, &[1, 10, 0xF6, 1]);
    report(&t, 0, &[0, 0x00, 0x40, 0xFF, 0x7F, 0]);
    rig.wait("events", || rig.sink.events().len() >= 8);
    let events = rig.sink.events();
    for wanted in [
        (k::EV_REL, k::REL_X, 10),
        (k::EV_REL, k::REL_Y, -10),
        (k::EV_REL, k::REL_WHEEL, 1),
        (k::EV_KEY, k::BTN_LEFT, 1),
        (k::EV_ABS, k::ABS_X, 0x4000),
        (k::EV_ABS, k::ABS_Y, 0x7FFF),
    ] {
        assert!(events.contains(&wanted), "{wanted:?} missing in {events:?}");
    }
    let times: Vec<u64> = rig
        .sink
        .0
        .lock()
        .unwrap()
        .events
        .iter()
        .map(|e| e.1.time_ns)
        .collect();
    assert!(times.iter().all(|&t| t > 0));
    rig.check();
}

#[test]
fn boot_protocol_when_the_descriptor_is_useless() {
    let rig = Rig::new();
    let mut keyboard = Hid::keyboard();
    keyboard.interfaces[0].no_descriptor = true;
    let mut mouse = Hid::mouse();
    mouse.interfaces[0].report_descriptor = vec![0xC0; 20];
    let (kb, ms) = (keyboard.state.clone(), mouse.state.clone());
    rig.bus.plug(At::Root(1), keyboard);
    rig.bus.plug(At::Root(2), mouse);
    rig.wait("both", || rig.inputs() == 2);
    assert_eq!(kb.lock().unwrap().protocol, Some(0));
    assert_eq!(ms.lock().unwrap().protocol, Some(0));
    report(&kb, 0, &[0, 0, 0x2C, 0, 0, 0, 0, 0]);
    report(&ms, 0, &[2, 1, 1]);
    rig.wait("events", || rig.sink.keys().len() >= 2);
    let keys = rig.sink.keys();
    assert!(keys.contains(&key(k::KEY_SPACE, 1)) && keys.contains(&key(k::BTN_RIGHT, 1)));
    rig.check();
}

#[test]
fn several_interfaces_and_a_useless_one() {
    let rig = Rig::new();
    let mut hid = Hid::keyboard();
    hid.speed = Speed::High;
    // Consumer keys on a second interface, a vendor one on a third.
    hid.interfaces.push(HidInterface {
        subclass: 0,
        protocol: 0,
        report_descriptor: vec![
            0x05, 0x0C, 0x09, 0x01, 0xA1, 0x01, 0x15, 0x00, 0x26, 0xFF, 0x03, 0x19, 0x00, 0x2A,
            0xFF, 0x03, 0x95, 0x01, 0x75, 0x10, 0x81, 0x00, 0xC0,
        ],
        packet: 16,
        no_descriptor: false,
    });
    hid.interfaces.push(HidInterface {
        subclass: 0,
        protocol: 0,
        report_descriptor: vec![0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0xC0],
        packet: 64,
        no_descriptor: false,
    });
    let state = hid.state.clone();
    rig.bus.plug(At::Root(1), hid);
    rig.wait("two input devices", || {
        rig.inputs() == 2 && rig.devices() == 1
    });
    assert_eq!(
        rig.sink.0.lock().unwrap().devices[0].driver,
        "keyboard,media keys"
    );
    report(&state, 1, &[0xEA, 0]);
    report(&state, 0, &[0, 0, 7, 0, 0, 0, 0, 0]);
    rig.wait("both keys", || rig.sink.keys().len() >= 2);
    let keys = rig.sink.keys();
    assert!(keys.contains(&key(k::KEY_VOLUMEDOWN, 1)) && keys.contains(&key(k::KEY_D, 1)));
    rig.check();
}

#[test]
fn a_stalled_report_endpoint_recovers() {
    let rig = Rig::new();
    let hid = Hid::keyboard();
    let state = hid.state.clone();
    rig.bus.plug(At::Root(1), hid);
    rig.wait("keyboard", || rig.inputs() == 1);
    for n in 0..5 {
        state.lock().unwrap().stall_next_report = true;
        report(&state, 0, &[0, 0, 4 + n, 0, 0, 0, 0, 0]);
        rig.wait("key after stall", || {
            rig.sink
                .keys()
                .contains(&key([30, 48, 46, 32, 18][n as usize], 1))
        });
    }
    rig.check();
}
