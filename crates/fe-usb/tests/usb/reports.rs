//! Report descriptors and their decoding, without a bus.
//!
//! Sources of the descriptors are named at each constant. Those marked "typical layout" are
//! written by hand after what such devices commonly send and are not dumps of one product.

use crate::models::*;
use fe_abi::input as k;
use fe_usb::hid::report::{self, ParseError};
use fe_usb::hid::{BOOT_KEYBOARD, BOOT_MOUSE, Decoder, LedState};

fn decoder(d: &[u8]) -> Decoder {
    Decoder::new(&report::parse(d).unwrap())
}

fn run(d: &mut Decoder, report: &[u8]) -> Vec<(u16, u16, i32)> {
    let mut out = Vec::new();
    d.decode(report, &mut out);
    out.iter().map(|e| (e.kind, e.code, e.value)).collect()
}

const SYN: (u16, u16, i32) = (k::EV_SYN, 0, 0);
fn key(code: u16, value: i32) -> (u16, u16, i32) {
    (k::EV_KEY, code, value)
}

/// HID 1.11 appendix E.6, keyboard.
#[rustfmt::skip]
const SPEC_KEYBOARD: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x95, 0x01, 0x75, 0x08, 0x81, 0x01, 0x95, 0x05, 0x75, 0x01,
    0x05, 0x08, 0x19, 0x01, 0x29, 0x05, 0x91, 0x02, 0x95, 0x01, 0x75, 0x03, 0x91, 0x01, 0x95, 0x06,
    0x75, 0x08, 0x15, 0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81, 0x00, 0xC0,
];

/// TinyUSB `TUD_HID_REPORT_DESC_MOUSE` (MIT licence), report number 2.
#[rustfmt::skip]
const TINYUSB_MOUSE: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x85, 0x02, 0x09, 0x01, 0xA1, 0x00, 0x05, 0x09, 0x19, 0x01,
    0x29, 0x05, 0x15, 0x00, 0x25, 0x01, 0x95, 0x05, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x03,
    0x81, 0x01, 0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x81, 0x25, 0x7F, 0x95, 0x02, 0x75, 0x08,
    0x81, 0x06, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7F, 0x95, 0x01, 0x75, 0x08, 0x81, 0x06, 0x05, 0x0C,
    0x0A, 0x38, 0x02, 0x15, 0x81, 0x25, 0x7F, 0x95, 0x01, 0x75, 0x08, 0x81, 0x06, 0xC0, 0xC0,
];

/// TinyUSB `TUD_HID_REPORT_DESC_CONSUMER`, report number 3.
#[rustfmt::skip]
const TINYUSB_CONSUMER: &[u8] = &[
    0x05, 0x0C, 0x09, 0x01, 0xA1, 0x01, 0x85, 0x03, 0x15, 0x00, 0x26, 0xFF, 0x03, 0x19, 0x00, 0x2A,
    0xFF, 0x03, 0x95, 0x01, 0x75, 0x10, 0x81, 0x00, 0xC0,
];

/// TinyUSB `TUD_HID_REPORT_DESC_SYSTEM_CONTROL`, report number 4.
#[rustfmt::skip]
const TINYUSB_SYSTEM: &[u8] = &[
    0x05, 0x01, 0x09, 0x80, 0xA1, 0x01, 0x85, 0x04, 0x15, 0x01, 0x25, 0x03, 0x95, 0x01, 0x75, 0x02,
    0x09, 0x81, 0x09, 0x82, 0x09, 0x83, 0x81, 0x00, 0x95, 0x01, 0x75, 0x06, 0x81, 0x01, 0xC0,
];

/// Typical layout of a mouse with 16 buttons and 12 bit movement, as wireless receivers send.
#[rustfmt::skip]
const PACKED_MOUSE: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x85, 0x02, 0x09, 0x01, 0xA1, 0x00, 0x05, 0x09, 0x19, 0x01,
    0x29, 0x10, 0x15, 0x00, 0x25, 0x01, 0x95, 0x10, 0x75, 0x01, 0x81, 0x02, 0x05, 0x01, 0x16, 0x01,
    0xF8, 0x26, 0xFF, 0x07, 0x75, 0x0C, 0x95, 0x02, 0x09, 0x30, 0x09, 0x31, 0x81, 0x06, 0x15, 0x81,
    0x25, 0x7F, 0x75, 0x08, 0x95, 0x01, 0x09, 0x38, 0x81, 0x06, 0x05, 0x0C, 0x0A, 0x38, 0x02, 0x95,
    0x01, 0x81, 0x06, 0xC0, 0xC0,
];

/// Typical layout of an n-key rollover keyboard: modifiers and one bit per key.
#[rustfmt::skip]
const NKRO: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x85, 0x01, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00,
    0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x19, 0x04, 0x29, 0x73, 0x95, 0x70, 0x81, 0x02,
    0x05, 0x08, 0x19, 0x01, 0x29, 0x03, 0x95, 0x03, 0x91, 0x02, 0x95, 0x05, 0x91, 0x01, 0xC0,
];

/// Two finger parallel report of the sample touch screen descriptor in Microsoft's
/// "Windows hardware design" documentation, shortened to one finger collection per finger.
#[rustfmt::skip]
fn touch_screen() -> Vec<u8> {
    let finger: &[u8] = &[
        0x05, 0x0D, 0x09, 0x22, 0xA1, 0x02, 0x09, 0x42, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95,
        0x01, 0x81, 0x02, 0x95, 0x07, 0x81, 0x03, 0x75, 0x08, 0x09, 0x51, 0x95, 0x01, 0x81, 0x02,
        0x05, 0x01, 0x26, 0xFF, 0x0F, 0x75, 0x10, 0x55, 0x0E, 0x65, 0x13, 0x09, 0x30, 0x35, 0x00,
        0x46, 0xB5, 0x04, 0x95, 0x02, 0x81, 0x02, 0x46, 0x8A, 0x03, 0x09, 0x31, 0x81, 0x02, 0x05,
        0x0D, 0x09, 0x48, 0x09, 0x49, 0x81, 0x02, 0x95, 0x01, 0x55, 0x0C, 0x65, 0x12, 0x35, 0x00,
        0x47, 0x6F, 0xF5, 0x00, 0x00, 0x15, 0x00, 0x27, 0x6F, 0xF5, 0x00, 0x00, 0x09, 0x3F, 0x81,
        0x02, 0xC0,
    ];
    let mut d = vec![0x05, 0x0D, 0x09, 0x04, 0xA1, 0x01, 0x85, 0x01];
    d.extend_from_slice(finger);
    d.extend_from_slice(finger);
    d.extend_from_slice(&[
        0x05, 0x0D, 0x55, 0x0C, 0x66, 0x01, 0x10, 0x47, 0xFF, 0xFF, 0x00, 0x00, 0x27, 0xFF, 0xFF,
        0x00, 0x00, 0x75, 0x10, 0x95, 0x01, 0x09, 0x56, 0x81, 0x02, 0x09, 0x54, 0x25, 0x7F, 0x95,
        0x01, 0x75, 0x08, 0x81, 0x02, 0x85, 0x02, 0x09, 0x55, 0x95, 0x01, 0x25, 0x02, 0xB1, 0x02,
        0xC0,
    ]);
    d
}

#[test]
fn keyboards_boot_and_specification() {
    for d in [BOOT_KEYBOARD, SPEC_KEYBOARD, QEMU_KEYBOARD] {
        let parsed = report::parse(d).unwrap();
        assert_eq!(parsed.max_input_bytes(), 8);
        assert_eq!(parsed.output_bytes(0), 1);
        let mut dec = Decoder::new(&parsed);
        assert!(dec.caps().keyboard && !dec.caps().absolute && !dec.caps().relative);
        // Left shift and A. The modifier is pressed first.
        assert_eq!(
            run(&mut dec, &[2, 0, 4, 0, 0, 0, 0, 0]),
            [key(k::KEY_LEFTSHIFT, 1), key(k::KEY_A, 1), SYN]
        );
        assert_eq!(run(&mut dec, &[2, 0, 4, 0, 0, 0, 0, 0]), []);
        assert_eq!(
            run(&mut dec, &[0, 0, 5, 4, 0, 0, 0, 0]),
            [key(k::KEY_LEFTSHIFT, 0), key(k::KEY_B, 1), SYN]
        );
        // Too many keys at once: what is held stays held, modifiers still count.
        assert_eq!(
            run(&mut dec, &[1, 0, 1, 1, 1, 1, 1, 1]),
            [key(k::KEY_LEFTCTRL, 1), SYN]
        );
        assert_eq!(
            run(&mut dec, &[0; 8]),
            // Keys go up before the modifiers.
            [
                key(k::KEY_A, 0),
                key(k::KEY_B, 0),
                key(k::KEY_LEFTCTRL, 0),
                SYN
            ]
        );
        // Truncated reports release nothing by mistake.
        run(&mut dec, &[0, 0, 4, 0, 0, 0, 0, 0]);
        assert_eq!(run(&mut dec, &[0]), []);
        assert_eq!(run(&mut dec, &[]), []);
        let (id, lights) = dec
            .led_report(LedState {
                num: true,
                caps: true,
                scroll: false,
            })
            .unwrap();
        assert_eq!((id, lights), (0, vec![3]));
    }
}

#[test]
fn boot_mouse_with_and_without_wheel() {
    let mut d = decoder(BOOT_MOUSE);
    assert_eq!(
        run(&mut d, &[1, 5, 0xFB]),
        [
            (k::EV_REL, k::REL_X, 5),
            (k::EV_REL, k::REL_Y, -5),
            key(k::BTN_LEFT, 1),
            SYN
        ]
    );
    assert_eq!(
        run(&mut d, &[6, 0, 0, 0xFF]),
        [
            (k::EV_REL, k::REL_WHEEL, -1),
            key(k::BTN_LEFT, 0),
            key(k::BTN_RIGHT, 1),
            key(k::BTN_MIDDLE, 1),
            SYN
        ]
    );
}

#[test]
fn mice_with_report_numbers_wheels_and_extra_buttons() {
    let mut d = decoder(TINYUSB_MOUSE);
    assert!(d.caps().relative);
    assert_eq!(
        run(&mut d, &[2, 0x18, 1, 2, 0xFF, 3]),
        [
            (k::EV_REL, k::REL_X, 1),
            (k::EV_REL, k::REL_Y, 2),
            (k::EV_REL, k::REL_HWHEEL, 3),
            (k::EV_REL, k::REL_WHEEL, -1),
            key(k::BTN_SIDE, 1),
            key(k::BTN_EXTRA, 1),
            SYN
        ]
    );
    // Another report number is not for this collection.
    assert_eq!(run(&mut d, &[7, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]), []);

    let mut d = decoder(PACKED_MOUSE);
    // x = -2 (0xFFE), y = 2047 (0x7FF), packed into three bytes.
    assert_eq!(
        run(&mut d, &[2, 0x80, 0x00, 0xFE, 0xFF, 0x7F, 1, 0xFF]),
        [
            (k::EV_REL, k::REL_X, -2),
            (k::EV_REL, k::REL_Y, 2047),
            (k::EV_REL, k::REL_HWHEEL, -1),
            (k::EV_REL, k::REL_WHEEL, 1),
            key(k::BTN_LEFT + 7, 1),
            SYN
        ]
    );
}

#[test]
fn consumer_and_system_keys_share_a_descriptor() {
    let mut all = TINYUSB_CONSUMER.to_vec();
    all.extend_from_slice(TINYUSB_SYSTEM);
    let parsed = report::parse(&all).unwrap();
    assert_eq!(parsed.max_input_bytes(), 3);
    let mut d = Decoder::new(&parsed);
    assert!(d.caps().consumer && !d.caps().keyboard);
    assert_eq!(run(&mut d, &[3, 0xE9, 0]), [key(k::KEY_VOLUMEUP, 1), SYN]);
    // A key of the other report stays held.
    assert_eq!(run(&mut d, &[4, 1]), [key(k::KEY_POWER, 1), SYN]);
    assert_eq!(run(&mut d, &[3, 0, 0]), [key(k::KEY_VOLUMEUP, 0), SYN]);
    assert_eq!(run(&mut d, &[4, 0]), [key(k::KEY_POWER, 0), SYN]);
    // Play or pause, then a value outside the range.
    assert_eq!(run(&mut d, &[3, 0xCD, 0]), [key(164, 1), SYN]);
    assert_eq!(run(&mut d, &[3, 0xFF, 0xFF]), [key(164, 0), SYN]);
}

#[test]
fn n_key_rollover() {
    let mut d = decoder(NKRO);
    assert!(d.caps().keyboard);
    let mut r = vec![0u8; 16];
    r[0] = 1;
    // Ten keys at once: usages 4 to 13.
    r[2] = 0xFF;
    r[3] = 0x03;
    let events = run(&mut d, &r);
    assert_eq!(events.len(), 11);
    assert!(events.contains(&key(k::KEY_A, 1)) && events.contains(&key(k::KEY_J, 1)));
    r[2] = 0;
    r[3] = 0;
    assert_eq!(run(&mut d, &r).len(), 11);
    assert_eq!(
        d.led_report(LedState {
            num: false,
            caps: true,
            scroll: false
        }),
        Some((1, vec![1, 2]))
    );
}

#[test]
fn tablet_of_the_emulator() {
    let mut d = decoder(QEMU_TABLET);
    assert!(d.caps().absolute && !d.caps().touch && !d.caps().relative);
    assert_eq!(
        run(&mut d, &[1, 0xFF, 0x7F, 0x00, 0x00, 0]),
        [
            (k::EV_ABS, k::ABS_X, 32767),
            (k::EV_ABS, k::ABS_Y, 0),
            key(k::BTN_LEFT, 1),
            SYN
        ]
    );
    assert_eq!(
        run(&mut d, &[0, 0xFF, 0x7F, 0x00, 0x00, 1]),
        [(k::EV_REL, k::REL_WHEEL, 1), key(k::BTN_LEFT, 0), SYN]
    );
}

#[test]
fn touch_screen_follows_one_finger() {
    let parsed = report::parse(&touch_screen()).unwrap();
    let mut d = Decoder::new(&parsed);
    assert!(d.caps().touch && d.caps().absolute);
    // Per finger: tip, id, x twice, y twice (touch point and centre), width, height,
    // azimuth. Then scan time and count.
    let finger = |tip: u8, id: u8, x: u16, y: u16| {
        let mut f = vec![tip, id];
        for v in [x, 9, y, 9, 10, 10, 0] {
            f.extend(v.to_le_bytes());
        }
        f
    };
    let frame = |a: Vec<u8>, b: Vec<u8>, count: u8| {
        let mut r = vec![1];
        r.extend(a);
        r.extend(b);
        r.extend([0, 0, count]);
        r
    };
    let down = frame(finger(1, 3, 4095, 0), finger(0, 0, 0, 0), 1);
    assert_eq!(down.len(), parsed.max_input_bytes());
    assert_eq!(
        run(&mut d, &down),
        [
            (k::EV_ABS, k::ABS_X, 32767),
            (k::EV_ABS, k::ABS_Y, 0),
            key(k::BTN_TOUCH, 1),
            SYN
        ]
    );
    // A second finger does not move the pointer.
    assert_eq!(
        run(
            &mut d,
            &frame(finger(1, 3, 4095, 0), finger(1, 4, 100, 100), 2)
        ),
        []
    );
    // The first one lifts.
    assert_eq!(
        run(
            &mut d,
            &frame(finger(0, 3, 4095, 0), finger(1, 4, 100, 100), 2)
        ),
        [key(k::BTN_TOUCH, 0), SYN]
    );
    let events = run(&mut d, &frame(finger(1, 4, 0, 4095), finger(0, 0, 0, 0), 1));
    assert_eq!(
        events,
        [
            (k::EV_ABS, k::ABS_X, 0),
            (k::EV_ABS, k::ABS_Y, 32767),
            key(k::BTN_TOUCH, 1),
            SYN
        ]
    );
    let mut out = Vec::new();
    d.release_all(&mut out);
    assert_eq!(out.len(), 2);
    assert_eq!((out[0].code, out[0].value), (k::BTN_TOUCH, 0));
}

#[test]
fn game_pads_and_vendor_collections_are_left_alone() {
    let mut pad = QEMU_TABLET.to_vec();
    pad[3] = 0x05;
    assert!(!decoder(&pad).is_useful());
    let vendor = [
        0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95,
        0x40, 0x09, 0x01, 0x81, 0x02, 0x09, 0x02, 0x81, 0x00, 0xC0,
    ];
    assert!(!decoder(&vendor).is_useful());
}

#[test]
fn limits_of_the_parser() {
    assert_eq!(report::parse(&[0; 5000]), Err(ParseError::TooLong));
    // Collections and saved states without end.
    assert_eq!(
        report::parse(&[0xA1, 0x01].repeat(100)),
        Err(ParseError::TooDeep)
    );
    assert_eq!(report::parse(&[0xA4].repeat(100)), Err(ParseError::TooDeep));
    // A report of 4 billion fields of 4 billion bits.
    let huge = [
        0x77, 0xFF, 0xFF, 0xFF, 0xFF, 0x97, 0xFF, 0xFF, 0xFF, 0xFF, 0x81, 0x02,
    ];
    assert_eq!(report::parse(&huge), Err(ParseError::TooBig));
    let long = [0x75, 0x20, 0x96, 0x00, 0x10, 0x81, 0x02];
    assert_eq!(report::parse(&long), Err(ParseError::TooBig));
    let many = [0x05, 0x01, 0x09, 0x30, 0x75, 0x01, 0x95, 0x01];
    let mut d = many.to_vec();
    for _ in 0..400 {
        d.extend([0x09, 0x30, 0x81, 0x02]);
    }
    assert_eq!(report::parse(&d), Err(ParseError::TooBig));
    // Cut off items and stray ends are not errors.
    for n in 0..QEMU_TABLET.len() {
        report::parse(&QEMU_TABLET[..n]).unwrap();
    }
    report::parse(&[0xC0, 0xC0, 0xB4, 0xFE, 0xFF, 0x00, 0x26, 0xFF]).unwrap();
}

/// A small generator, the same numbers on every run.
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    /// Changes, cuts and extends bytes.
    pub fn mutate(&mut self, d: &[u8]) -> Vec<u8> {
        let mut d = d.to_vec();
        for _ in 0..1 + self.below(8) {
            let value = match self.below(4) {
                0 => 0,
                1 => 0xFF,
                _ => self.next() as u8,
            };
            match self.below(6) {
                0 if !d.is_empty() => {
                    let at = self.below(d.len());
                    d.truncate(at);
                }
                1 => d.insert(self.below(d.len() + 1), value),
                2 if !d.is_empty() => {
                    d.remove(self.below(d.len()));
                }
                3 => d.extend_from_within(..self.below(d.len() + 1)),
                _ if !d.is_empty() => {
                    let at = self.below(d.len());
                    d[at] = value;
                }
                _ => d.push(value),
            }
        }
        d
    }
}

#[test]
fn fuzzed_report_descriptors_and_reports() {
    let mut rng = Random(0x5EED_1234_ABCD);
    let touch = touch_screen();
    let seeds: [&[u8]; 6] = [
        QEMU_KEYBOARD,
        QEMU_TABLET,
        TINYUSB_MOUSE,
        NKRO,
        PACKED_MOUSE,
        &touch,
    ];
    let mut parsed = 0;
    for round in 0..30_000 {
        let d = if round % 10 == 0 {
            let n = rng.below(200);
            (0..n).map(|_| rng.next() as u8).collect()
        } else {
            let seed = rng.below(seeds.len());
            rng.mutate(seeds[seed])
        };
        let Ok(p) = report::parse(&d) else { continue };
        parsed += 1;
        let mut dec = Decoder::new(&p);
        let mut out = Vec::new();
        for _ in 0..4 {
            let n = rng.below(70);
            let r: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
            dec.decode(&r, &mut out);
        }
        let _ = dec.led_report(LedState {
            num: true,
            caps: true,
            scroll: true,
        });
        dec.release_all(&mut out);
        // Whatever was pressed has been released.
        let mut held = std::collections::BTreeSet::new();
        for e in out.iter().filter(|e| e.kind == k::EV_KEY) {
            match e.value {
                1 => assert!(held.insert(e.code), "pressed twice"),
                _ => assert!(held.remove(&e.code), "released without press"),
            }
        }
        assert!(held.is_empty());
        assert!(
            out.iter()
                .all(|e| e.kind != k::EV_ABS || (0..=k::ABS_MAX).contains(&e.value))
        );
    }
    assert!(parsed > 10_000);
}
