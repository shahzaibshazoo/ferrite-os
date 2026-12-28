//! Turns input reports into events.

use super::report::{Field, ReportDescriptor};
use super::usage::{self, PAGE_BUTTON, PAGE_DIGITIZER, PAGE_KEYBOARD, PAGE_LED};
use crate::InputCaps;
use alloc::vec::Vec;
use fe_abi::input::{self as k, InputEvent};

/// Controls of one device that are looked at.
const MAX_ITEMS: usize = 1024;
/// Report numbers whose key state is remembered.
const MAX_REPORTS: usize = 32;
/// Simultaneous contacts read from one report.
const MAX_FINGERS: usize = 10;
/// Elements of one array field that are looked at.
const MAX_ARRAY: u16 = 64;

const X: u32 = 0x0001_0030;
const Y: u32 = 0x0001_0031;
const WHEEL: u32 = 0x0001_0038;
const AC_PAN: u32 = 0x000C_0238;
/// Joysticks, game pads and multi axis controllers. Their sticks are not a pointer.
const APP_GAME: [u32; 3] = [0x0001_0004, 0x0001_0005, 0x0001_0008];
const APP_PEN: u32 = 0x000D_0002;
const APP_DIGITIZER: u32 = 0x000D_0001;
const APP_TOUCH_SCREEN: u32 = 0x000D_0004;
const APP_TOUCH_PAD: u32 = 0x000D_0005;

/// Lock lights of a keyboard.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct LedState {
    pub num: bool,
    pub caps: bool,
    pub scroll: bool,
}

/// A set of key codes below 768.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Keys([u64; 12]);

impl Keys {
    fn set(&mut self, code: u16) {
        if let Some(w) = self.0.get_mut(code as usize / 64) {
            *w |= 1 << (code % 64);
        }
    }
    fn has(&self, code: u16) -> bool {
        self.0
            .get(code as usize / 64)
            .is_some_and(|w| w & 1 << (code % 64) != 0)
    }
    fn union(&mut self, other: &Keys) {
        for (a, b) in self.0.iter_mut().zip(other.0) {
            *a |= b;
        }
    }
    fn codes(&self) -> impl Iterator<Item = u16> + '_ {
        self.0.iter().enumerate().flat_map(|(i, &w)| {
            let mut w = w;
            core::iter::from_fn(move || {
                (w != 0).then(|| {
                    let bit = w.trailing_zeros();
                    w &= w - 1;
                    (i as u32 * 64 + bit) as u16
                })
            })
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Tip,
    InRange,
    Id,
    X,
    Y,
}

enum Kind {
    Key(u16),
    Rel(u16),
    Abs(u16),
    Finger(u8, Part),
    ContactCount,
    /// Index into the descriptor's field list kept in `arrays`.
    Array(u16),
}

struct Item {
    report: u8,
    bit: u32,
    size: u8,
    min: i32,
    max: i32,
    kind: Kind,
}

#[derive(Default)]
struct ReportKeys {
    id: u8,
    single: Keys,
    array: Keys,
}

#[derive(Clone, Copy, Default)]
struct Finger {
    seen: bool,
    tip: bool,
    in_range: bool,
    id: Option<u32>,
    x: Option<i32>,
    y: Option<i32>,
}

/// State of one HID interface.
pub struct Decoder {
    items: Vec<Item>,
    arrays: Vec<Field>,
    has_ids: bool,
    reports: Vec<ReportKeys>,
    /// Contact state of a digitizer, added to the keys.
    touch: Keys,
    down: Keys,
    position: [Option<i32>; 2],
    /// Contact that moves the pointer.
    primary: Option<u32>,
    /// Report number, bit position and light (0 num, 1 caps, 2 scroll).
    leds: Vec<(u8, u32, u8)>,
    led_bytes: Vec<(u8, usize)>,
    caps: InputCaps,
}

fn extract(data: &[u8], bit: u32, size: u8) -> Option<u32> {
    let end = bit.checked_add(size as u32)?;
    if size == 0 || size > 32 || end as usize > data.len() * 8 {
        return None;
    }
    let first = (bit / 8) as usize;
    let mut v = 0u64;
    for (i, &b) in data[first..(end as usize).div_ceil(8)].iter().enumerate() {
        v |= (b as u64) << (8 * i);
    }
    let v = v >> (bit % 8);
    Some((v & ((1u64 << size) - 1)) as u32)
}

/// The value of a field, signed when its range says so.
fn number(raw: u32, size: u8, min: i32) -> i32 {
    if min < 0 {
        let shift = 32u32.saturating_sub(size as u32);
        ((raw << shift) as i32) >> shift
    } else {
        raw.min(i32::MAX as u32) as i32
    }
}

/// Position scaled to `0..=ABS_MAX`.
fn scale(v: i32, min: i32, max: i32) -> Option<i32> {
    if max <= min {
        return None;
    }
    let v = v.clamp(min, max) as i64 - min as i64;
    Some((v * k::ABS_MAX as i64 / (max as i64 - min as i64)) as i32)
}

fn event(kind: u16, code: u16, value: i32) -> InputEvent {
    InputEvent {
        time_ns: 0,
        kind,
        code,
        value,
    }
}

impl Decoder {
    pub fn new(d: &ReportDescriptor) -> Decoder {
        let mut s = Decoder {
            items: Vec::new(),
            arrays: Vec::new(),
            has_ids: d.has_report_ids,
            reports: Vec::new(),
            touch: Keys::default(),
            down: Keys::default(),
            position: [None; 2],
            primary: None,
            leds: Vec::new(),
            led_bytes: Vec::new(),
            caps: InputCaps::default(),
        };
        for f in &d.inputs {
            // A touch pad that was not switched to its touch mode reports as a mouse in
            // another collection. Its absolute finger data must not move the pointer.
            if f.application == APP_TOUCH_PAD || APP_GAME.contains(&f.application) {
                continue;
            }
            s.add(f);
        }
        for f in &d.outputs {
            if !f.variable {
                continue;
            }
            for i in 0..f.count.min(32) {
                let Some(u) = f.usage_at(i as u32) else { break };
                if (u >> 16) as u16 == PAGE_LED && (1..=3).contains(&(u as u16)) && s.leds.len() < 8
                {
                    let bit = f.bit_offset + i as u32 * f.bit_size as u32;
                    s.leds.push((f.report_id, bit, (u as u16 - 1) as u8));
                    if !s.led_bytes.iter().any(|x| x.0 == f.report_id) {
                        s.led_bytes.push((f.report_id, d.output_bytes(f.report_id)));
                    }
                }
            }
        }
        s
    }

    fn push(&mut self, f: &Field, element: u32, kind: Kind) {
        if self.items.len() >= MAX_ITEMS {
            return;
        }
        match kind {
            // A wheel alone does not make a mouse.
            Kind::Rel(k::REL_X | k::REL_Y) => self.caps.relative = true,
            Kind::Abs(_) => self.caps.absolute = true,
            Kind::Finger(_, Part::X) => {
                self.caps.absolute = true;
                self.caps.touch = true;
            }
            _ => {}
        }
        self.items.push(Item {
            report: f.report_id,
            bit: f.bit_offset + element * f.bit_size as u32,
            size: f.bit_size,
            min: f.logical_min,
            max: f.logical_max,
            kind,
        });
    }

    /// Records what kind of key a usage is, by the page it comes from.
    fn note_key(&mut self, usage: u32) {
        match (usage::key(usage), (usage >> 16) as u16) {
            (0, _) | (_, PAGE_BUTTON) => {}
            (_, PAGE_KEYBOARD) => self.caps.keyboard = true,
            _ => self.caps.consumer = true,
        }
    }

    fn add(&mut self, f: &Field) {
        if !f.variable {
            if self.arrays.len() < 64 && self.items.len() < MAX_ITEMS {
                // Judge the capabilities from the first and last usage of each range.
                for &(lo, hi) in &f.usages {
                    let span = (hi - lo).min(255);
                    for u in lo..=lo + span {
                        self.note_key(u);
                    }
                }
                let n = self.arrays.len() as u16;
                self.arrays.push(f.clone());
                self.push(f, 0, Kind::Array(n));
            }
            return;
        }
        let digitizer = matches!(f.application, APP_PEN | APP_DIGITIZER | APP_TOUCH_SCREEN);
        let finger = f.finger.unwrap_or(0).min(MAX_FINGERS as u8 - 1);
        for i in 0..f.count as u32 {
            if self.items.len() >= MAX_ITEMS {
                break;
            }
            let Some(u) = f.usage_at(i) else { break };
            let kind = if digitizer {
                match u {
                    0x000D_0042 => Kind::Finger(finger, Part::Tip),
                    0x000D_0032 => Kind::Finger(finger, Part::InRange),
                    0x000D_0051 => Kind::Finger(finger, Part::Id),
                    0x000D_0054 => Kind::ContactCount,
                    // Barrel button of a pen.
                    0x000D_0044 => Kind::Key(k::BTN_RIGHT),
                    X => Kind::Finger(finger, Part::X),
                    Y => Kind::Finger(finger, Part::Y),
                    _ if (u >> 16) as u16 == PAGE_DIGITIZER => continue,
                    _ => match usage::key(u) {
                        0 => continue,
                        c => {
                            self.note_key(u);
                            Kind::Key(c)
                        }
                    },
                }
            } else {
                match u {
                    X if f.relative => Kind::Rel(k::REL_X),
                    Y if f.relative => Kind::Rel(k::REL_Y),
                    X => Kind::Abs(k::ABS_X),
                    Y => Kind::Abs(k::ABS_Y),
                    WHEEL if f.relative => Kind::Rel(k::REL_WHEEL),
                    AC_PAN if f.relative => Kind::Rel(k::REL_HWHEEL),
                    _ => match usage::key(u) {
                        0 => continue,
                        c => {
                            self.note_key(u);
                            Kind::Key(c)
                        }
                    },
                }
            };
            self.push(f, i, kind);
        }
    }

    /// False when the descriptor has nothing that produces events, as with vendor interfaces.
    pub fn is_useful(&self) -> bool {
        self.caps != InputCaps::default()
            || self
                .items
                .iter()
                .any(|i| matches!(i.kind, Kind::Key(_) | Kind::Rel(_)))
    }

    pub fn caps(&self) -> InputCaps {
        self.caps
    }

    /// The output report that sets the lock lights: report number and bytes to send,
    /// including the report number byte when there is one.
    pub fn led_report(&self, state: LedState) -> Option<(u8, Vec<u8>)> {
        let &(id, len) = self.led_bytes.first()?;
        if len == 0 || len > 64 {
            return None;
        }
        let mut data = alloc::vec![0u8; len];
        let skip = usize::from(self.has_ids);
        if self.has_ids {
            data[0] = id;
        }
        let lit = [state.num, state.caps, state.scroll];
        for &(report, bit, led) in &self.leds {
            if report == id
                && lit[led as usize]
                && let Some(b) = data.get_mut(skip + bit as usize / 8)
            {
                *b |= 1 << (bit % 8);
            }
        }
        Some((id, data))
    }

    /// Appends the events of one input report, ended by `EV_SYN` when there are any.
    pub fn decode(&mut self, report: &[u8], out: &mut Vec<InputEvent>) {
        let (id, data) = match (self.has_ids, report.split_first()) {
            (true, Some((&id, rest))) => (id, rest),
            (false, Some(_)) => (0, report),
            (_, None) => return,
        };
        let start = out.len();
        let mut single = Keys::default();
        let mut array = Keys::default();
        let mut has_keys = false;
        // Set when the list of held keys cannot be taken from this report.
        let mut keep_list = false;
        let mut rel = [0i32; 9];
        let mut absolute = [None; 2];
        let mut fingers = [Finger::default(); MAX_FINGERS];
        let mut contacts = None;
        let mut has_fingers = false;
        for item in self.items.iter().filter(|i| i.report == id) {
            if let Kind::Array(n) = item.kind {
                let f = &self.arrays[n as usize];
                for element in 0..f.count.min(MAX_ARRAY) as u32 {
                    let bit = item.bit + element * item.size as u32;
                    let Some(raw) = extract(data, bit, item.size) else {
                        // A report too short to hold the list leaves it as it was.
                        keep_list = true;
                        break;
                    };
                    has_keys = true;
                    let v = number(raw, item.size, item.min);
                    if v < item.min || v > item.max {
                        continue;
                    }
                    let Some(u) = f.usage_nth(v.wrapping_sub(item.min) as u32) else {
                        continue;
                    };
                    if u == usage::ROLLOVER {
                        // Too many keys down: the list is meaningless.
                        keep_list = true;
                    } else {
                        array.set(usage::key(u));
                    }
                }
                continue;
            }
            let Some(raw) = extract(data, item.bit, item.size) else {
                continue;
            };
            let v = number(raw, item.size, item.min);
            match item.kind {
                Kind::Key(c) => {
                    has_keys = true;
                    if raw != 0 {
                        single.set(c);
                    }
                }
                Kind::Rel(axis) => {
                    if let Some(r) = rel.get_mut(axis as usize) {
                        *r = r.saturating_add(v);
                    }
                }
                Kind::Abs(axis) => {
                    if let Some(a) = absolute.get_mut(axis as usize) {
                        *a = scale(v, item.min, item.max);
                    }
                }
                Kind::Finger(n, part) => {
                    has_fingers = true;
                    let f = &mut fingers[n as usize % MAX_FINGERS];
                    f.seen = true;
                    match part {
                        Part::Tip => f.tip = raw != 0,
                        Part::InRange => f.in_range = raw != 0,
                        Part::Id => f.id = Some(raw),
                        // A second coordinate of a contact is its centre, the first
                        // one is the point that touches.
                        Part::X => f.x = f.x.or_else(|| scale(v, item.min, item.max)),
                        Part::Y => f.y = f.y.or_else(|| scale(v, item.min, item.max)),
                    }
                }
                Kind::ContactCount => contacts = Some(raw),
                Kind::Array(_) => {}
            }
        }
        if has_fingers {
            self.touch_frame(&fingers, contacts, &mut absolute);
        }

        for (axis, v) in absolute.into_iter().enumerate() {
            if let Some(v) = v
                && self.position[axis] != Some(v)
            {
                self.position[axis] = Some(v);
                out.push(event(k::EV_ABS, axis as u16, v));
            }
        }
        for code in [k::REL_X, k::REL_Y, k::REL_HWHEEL, k::REL_WHEEL] {
            let v = rel[code as usize];
            if v != 0 {
                out.push(event(k::EV_REL, code, v));
            }
        }

        if has_keys {
            let index = match self.reports.iter().position(|r| r.id == id) {
                Some(i) => Some(i),
                None if self.reports.len() < MAX_REPORTS => {
                    self.reports.push(ReportKeys {
                        id,
                        ..ReportKeys::default()
                    });
                    Some(self.reports.len() - 1)
                }
                None => None,
            };
            if let Some(i) = index {
                let r = &mut self.reports[i];
                r.single = single;
                if !keep_list {
                    r.array = array;
                }
            }
        }
        self.key_changes(out);
        if out.len() > start {
            out.push(event(k::EV_SYN, 0, 0));
        }
    }

    fn touch_frame(
        &mut self,
        fingers: &[Finger; MAX_FINGERS],
        contacts: Option<u32>,
        absolute: &mut [Option<i32>; 2],
    ) {
        // In parallel mode only the first `contacts` slots are valid. A count of 0 marks a
        // follow-up report of one frame in hybrid mode, then every slot counts.
        let valid = match contacts {
            Some(n) if n > 0 => (n as usize).min(MAX_FINGERS),
            _ => MAX_FINGERS,
        };
        let live = fingers
            .iter()
            .enumerate()
            .take(valid)
            // A count of 0 comes with zeroed slots, which are not contacts.
            .filter(|(_, f)| {
                f.seen
                    && (contacts != Some(0)
                        || f.tip
                        || f.in_range
                        || f.x.unwrap_or(0) != 0
                        || f.y.unwrap_or(0) != 0)
            })
            .map(|(i, f)| (f.id.unwrap_or(i as u32), f));
        let mut chosen = None;
        match self.primary {
            Some(id) => chosen = live.clone().find(|(n, _)| *n == id),
            None => {
                if let Some(c) = live.clone().find(|(_, f)| f.tip || f.in_range) {
                    self.primary = Some(c.0);
                    chosen = Some(c);
                }
            }
        }
        let Some((_, f)) = chosen else { return };
        self.touch = Keys::default();
        if f.tip {
            self.touch.set(k::BTN_TOUCH);
        }
        if f.tip || f.in_range {
            *absolute = [f.x, f.y];
        } else {
            self.primary = None;
        }
    }

    fn key_changes(&mut self, out: &mut Vec<InputEvent>) {
        let mut now = self.touch;
        for r in &self.reports {
            now.union(&r.single);
            now.union(&r.array);
        }
        // Code 0 stands for "no key".
        now.0[0] &= !1;
        if now == self.down {
            return;
        }
        // Releases first, modifiers last. Presses then, modifiers first.
        for modifiers in [false, true] {
            for c in self.down.codes() {
                if !now.has(c) && usage::is_modifier(c) == modifiers {
                    out.push(event(k::EV_KEY, c, 0));
                }
            }
        }
        for modifiers in [true, false] {
            for c in now.codes() {
                if !self.down.has(c) && usage::is_modifier(c) == modifiers {
                    out.push(event(k::EV_KEY, c, 1));
                }
            }
        }
        self.down = now;
    }

    /// Releases everything that is held, for a device that goes away.
    pub fn release_all(&mut self, out: &mut Vec<InputEvent>) {
        let start = out.len();
        self.reports.clear();
        self.touch = Keys::default();
        self.primary = None;
        self.key_changes(out);
        if out.len() > start {
            out.push(event(k::EV_SYN, 0, 0));
        }
    }

    pub fn is_down(&self, code: u16) -> bool {
        self.down.has(code)
    }
}
