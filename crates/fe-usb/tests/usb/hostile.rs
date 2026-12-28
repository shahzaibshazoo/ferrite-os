//! Descriptors that lie, through the parser and through the whole stack.

use crate::Rig;
use crate::bus::{Answer, At, Function};
use crate::models::*;
use crate::reports::Random;
use fe_usb::desc;
use fe_usb::host::{Setup, Speed};

#[test]
fn fuzzed_descriptors() {
    let hid = Hid::keyboard();
    let stick = Stick::new(Speed::High, vec![Unit::new(4096)]);
    let seeds = [
        hid.configuration(0).unwrap(),
        stick.configuration(0).unwrap(),
        hid.device_descriptor(),
        hid.string(2).unwrap(),
        vec![9, 0x29, 4, 0xE0, 0, 50, 100, 0, 0xFF],
    ];
    let mut rng = Random(0xD15EA5E);
    let speeds = [Speed::Low, Speed::Full, Speed::High, Speed::Super];
    for round in 0..100_000 {
        let d = if round % 8 == 0 {
            let n = rng.below(80);
            (0..n).map(|_| rng.next() as u8).collect()
        } else {
            let seed = rng.below(seeds.len());
            rng.mutate(&seeds[seed])
        };
        let _ = desc::parse_device(&d);
        let _ = desc::parse_string(&d);
        let _ = desc::parse_hub(&d, false);
        let _ = desc::parse_hub(&d, true);
        if let Some(c) = desc::parse_configuration(&d) {
            assert!(c.interfaces.len() <= 48);
            for e in c.interfaces.iter().flat_map(|i| &i.endpoints) {
                for speed in speeds {
                    if let Some(x) = desc::endpoint_config(e, speed) {
                        assert!(x.max_packet > 0 && x.max_packet <= 1024);
                        assert!(x.address & 0x0F != 0 && x.extra_transactions <= 2);
                    }
                }
            }
        }
    }
}

/// A device whose descriptors are damaged.
struct Liar {
    inner: Box<dyn Function>,
    seed: u64,
    what: usize,
}

impl Liar {
    fn damage(&self, kind: usize, d: Vec<u8>) -> Vec<u8> {
        if self.what == kind || self.what == 4 {
            Random(self.seed ^ kind as u64 | 1).mutate(&d)
        } else {
            d
        }
    }
}

impl Function for Liar {
    fn speed(&self) -> Speed {
        self.inner.speed()
    }
    fn device_descriptor(&self) -> Vec<u8> {
        self.damage(0, self.inner.device_descriptor())
    }
    fn configuration(&self, index: u8) -> Option<Vec<u8>> {
        self.inner.configuration(index).map(|d| self.damage(1, d))
    }
    fn string(&self, index: u8) -> Option<Vec<u8>> {
        self.inner.string(index).map(|d| self.damage(2, d))
    }
    fn control(&mut self, setup: Setup, out: &[u8]) -> Answer {
        match self.inner.control(setup, out) {
            Answer::Data(d) if setup.request_type & 0x80 != 0 => Answer::Data(self.damage(3, d)),
            other => other,
        }
    }
    fn interrupt_in(&mut self, endpoint: u8) -> Option<Answer> {
        self.inner.interrupt_in(endpoint)
    }
    fn bulk_in(&mut self, endpoint: u8, max: usize) -> Answer {
        match self.inner.bulk_in(endpoint, max) {
            Answer::Data(d) => {
                let mut d = self.damage(3, d);
                d.truncate(max);
                Answer::Data(d)
            }
            other => other,
        }
    }
    fn bulk_out(&mut self, endpoint: u8, data: &[u8]) -> Answer {
        self.inner.bulk_out(endpoint, data)
    }
    fn bus_reset(&mut self) {
        self.inner.bus_reset();
    }
}

#[test]
fn damaged_devices_do_not_disturb_the_rest() {
    let rig = Rig::new();
    let hub = rig.bus.plug_hub(At::Root(1), crate::bus::HubSpec::vl805());
    let keyboard = Hid::keyboard();
    let keys = keyboard.state.clone();
    rig.bus.plug(At::Hub(hub, 4), keyboard);
    rig.wait("keyboard", || rig.inputs() == 1);
    let mut rng = Random(0xBADBADBAD);
    for round in 0..45 {
        let inner: Box<dyn Function> = match rng.below(3) {
            0 => Box::new(Hid::tablet()),
            1 => Box::new(Hid::mouse()),
            _ => Box::new(Stick::new(Speed::High, vec![Unit::new(1 << 16)])),
        };
        let liar = Liar {
            inner,
            seed: rng.next(),
            what: round % 5,
        };
        let port = 1 + (round % 3) as u8;
        rig.bus.plug(At::Hub(hub, port), liar);
        rig.run_for(150 + rng.below(500) as u64);
        rig.bus.unplug(At::Hub(hub, port));
        rig.run_for(20);
    }
    rig.wait("only the keyboard", || {
        rig.inputs() == 1 && rig.disks() == 0
    });
    rig.wait("devices", || {
        rig.devices() == 2 && rig.bus.slots_in_use() == 2
    });
    report(&keys, 0, &[0, 0, 4, 0, 0, 0, 0, 0]);
    rig.wait("key", || !rig.sink.keys().is_empty());
    // Damaged endpoint descriptors may make the stack configure something the device
    // does not have. The timing and order rules must still hold.
    let breaches: Vec<String> = rig
        .bus
        .violations()
        .into_iter()
        .filter(|v| !v.contains("was not configured") && !v.contains("speed"))
        .collect();
    assert!(breaches.is_empty(), "{breaches:#?}");
}

/// A device that says it is a hub and answers every hub request with noise.
struct MadHub(Random);

impl MadHub {
    fn noise(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.0.next() as u8).collect()
    }
}

impl Function for MadHub {
    fn speed(&self) -> Speed {
        Speed::High
    }
    fn device_descriptor(&self) -> Vec<u8> {
        vec![18, 1, 0, 2, 9, 0, 2, 64, 1, 0, 2, 0, 0, 1, 0, 0, 0, 1]
    }
    fn configuration(&self, _index: u8) -> Option<Vec<u8>> {
        let mut c = vec![9, 2, 25, 0, 1, 1, 0, 0xE0, 50];
        c.extend([9, 4, 0, 0, 1, 9, 0, 0, 0, 7, 5, 0x81, 3, 0xFF, 0xFF, 0]);
        Some(c)
    }
    fn intercept(&mut self, setup: Setup) -> Option<Answer> {
        let answer = match (setup.request_type, setup.request) {
            (0xA0, 6) => {
                let ports = self.0.next() as u8;
                let good = self.0.next() as u8;
                Answer::Data(vec![9, 0x29, ports, 0xFF, 0xFF, good, 0, 0, 0xFF])
            }
            (0xA0 | 0xA3, 0) => match self.0.below(20) {
                0 => Answer::Stall,
                1 => Answer::Error,
                2 => Answer::Data(self.noise(3)),
                _ => Answer::Data(self.noise(4)),
            },
            (0x20 | 0x23, _) if self.0.below(10) == 0 => Answer::Stall,
            (0x20 | 0x23, _) => Answer::Data(vec![]),
            _ => return None,
        };
        Some(answer)
    }
    fn interrupt_in(&mut self, _endpoint: u8) -> Option<Answer> {
        match self.0.below(30) {
            0 => Some(Answer::Stall),
            1..=5 => {
                let n = self.0.below(70);
                Some(Answer::Data(self.noise(n)))
            }
            _ => None,
        }
    }
}

#[test]
fn a_hub_that_talks_nonsense() {
    let rig = Rig::new();
    let keyboard = Hid::keyboard();
    let keys = keyboard.state.clone();
    rig.bus.plug(At::Root(2), keyboard);
    rig.wait("keyboard", || rig.inputs() == 1);
    for round in 1..=8u64 {
        rig.bus
            .plug(At::Root(1), MadHub(Random((round * 0x9E37_79B9) | 1)));
        rig.run_for(1_500);
        rig.bus.unplug(At::Root(1));
        rig.wait("only the keyboard", || {
            rig.devices() == 1 && rig.bus.slots_in_use() == 1
        });
    }
    report(&keys, 0, &[0, 0, 4, 0, 0, 0, 0, 0]);
    rig.wait("key", || !rig.sink.keys().is_empty());
    let breaches: Vec<String> = rig
        .bus
        .violations()
        .into_iter()
        .filter(|v| !v.contains("was not configured") && !v.contains("longer than the buffer"))
        .collect();
    assert!(breaches.is_empty(), "{breaches:#?}");
}
