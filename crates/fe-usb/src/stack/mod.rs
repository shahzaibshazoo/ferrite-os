//! The core: ports, enumeration and removal. Everything here runs in one thread.
//!
//! Delays are from the USB 2.0 specification: debounce 100 ms (7.1.7.3, TATTDB), reset
//! recovery 10 ms (7.1.7.5, TRSTRCY). After SET_ADDRESS the specification asks for 2 ms
//! (9.2.6.3), 10 ms are waited for devices that need more.

mod enumerate;
mod hub;
mod input;

use crate::desc::DeviceDescriptor;
use crate::hid::LedState;
use crate::host::*;
use crate::msc::{self, StorageWorker, bot::Transport};
use crate::{DeviceInfo, InputId, Sink};
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;
use core::sync::atomic::{AtomicU8, Ordering};
use fe_hal::{Env, Level, RawMutex};
use hub::Hub;
use input::HidPort;

const DEBOUNCE_US: u64 = 100_000;
const CONTROL_TIMEOUT_US: u64 = 1_000_000;
/// Attempts, each with a new reset, before a device is given up.
const ATTEMPTS: u8 = 4;
const RETRY_STEP_US: u64 = 100_000;
const OVERCURRENT_LIMIT: u8 = 3;
const OVERCURRENT_REST_US: u64 = 1_000_000;
/// Over current events further apart than this are not one lasting fault.
const OVERCURRENT_WINDOW_US: u64 = 10_000_000;
/// The protocol has 127 addresses.
const MAX_DEVICES: usize = 127;
/// Longest sleep of the run loop, so that requests from the storage threads are seen.
const IDLE_WAIT_US: u64 = 50_000;

/// Tunables of the stack.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    /// Time a key is held before it starts to repeat. 0 turns repeating off.
    pub key_repeat_delay_us: u64,
    pub key_repeat_period_us: u64,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            key_repeat_delay_us: 500_000,
            key_repeat_period_us: 33_000,
        }
    }
}

/// The lock lights, shared by all keyboards. A press of a lock key toggles its light,
/// and the kernel may set them from any thread.
#[derive(Default)]
pub struct Leds(AtomicU8);

impl Leds {
    pub fn get(&self) -> LedState {
        let b = self.0.load(Ordering::Relaxed);
        LedState {
            num: b & 1 != 0,
            caps: b & 2 != 0,
            scroll: b & 4 != 0,
        }
    }
    /// Takes effect on the next round of the run loop.
    pub fn set(&self, s: LedState) {
        self.0.store(
            u8::from(s.num) | u8::from(s.caps) << 1 | u8::from(s.scroll) << 2,
            Ordering::Relaxed,
        );
    }
    fn toggle(&self, bit: u8) {
        self.0.fetch_xor(bit, Ordering::Relaxed);
    }
}

/// Where a port is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Loc {
    Root(u8),
    /// Device slot of a hub and its port number.
    Hub(usize, u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PortState {
    Empty,
    /// Connected, stable since the given time.
    Debounce(u64),
    /// Another attempt is due at the given time.
    Retry(u64),
    Bound(usize),
    /// Given up until the device is unplugged.
    Failed,
    /// Over current, rests until the given time.
    Tripped(u64),
}

struct Port {
    state: PortState,
    attempts: u8,
    overcurrents: u8,
    /// Time of the last over current.
    tripped_at: u64,
    /// Times the hub behind this port had to be started again.
    restarts: u8,
    /// The status of a hub port wants reading.
    pending: bool,
}

impl Port {
    fn new() -> Port {
        Port {
            state: PortState::Empty,
            attempts: 0,
            overcurrents: 0,
            tripped_at: 0,
            restarts: 0,
            pending: true,
        }
    }

    fn due(&self) -> Option<u64> {
        match self.state {
            PortState::Debounce(since) => Some(since + DEBOUNCE_US),
            PortState::Retry(at) | PortState::Tripped(at) => Some(at),
            _ => None,
        }
    }
}

/// What a port looks like, for root and hub ports alike.
#[derive(Clone, Copy, Debug)]
struct View {
    connected: bool,
    enabled: bool,
    over_current: bool,
    /// Something was plugged in or out since the last look.
    changed: bool,
}

struct Device<L: RawMutex> {
    id: DeviceId,
    loc: Loc,
    place: Topology,
    info: DeviceInfo,
    descriptor: DeviceDescriptor,
    /// Language of the strings, as the device names it.
    language: u16,
    configuration: u8,
    endpoints: Vec<EndpointConfig>,
    /// Interfaces that need an alternate setting, as number and setting.
    alternates: Vec<(u8, u8)>,
    hub: Option<Box<Hub>>,
    hid: Vec<HidPort>,
    storage: Vec<Arc<Transport<L>>>,
    net_adapter: Option<(u8, u8)>,
}

/// The USB stack. See the crate documentation for the threads it needs.
pub struct UsbStack<L: RawMutex> {
    env: &'static dyn Env,
    host: Arc<dyn HostController>,
    sink: Arc<dyn Sink>,
    config: Config,
    leds: Arc<Leds>,
    roots: Vec<Port>,
    devices: Vec<Option<Box<Device<L>>>>,
    storage: Arc<msc::Shared<L>>,
    worker_taken: bool,
    next_input: InputId,
    changed: bool,
    started: bool,
}

impl<L: RawMutex + Send + Sync + 'static> UsbStack<L> {
    pub fn new(
        env: &'static dyn Env,
        host: Arc<dyn HostController>,
        sink: Arc<dyn Sink>,
    ) -> UsbStack<L> {
        UsbStack {
            env,
            host,
            storage: Arc::new(msc::Shared::new(env, sink.clone())),
            sink,
            config: Config::default(),
            leds: Arc::new(Leds::default()),
            roots: Vec::new(),
            devices: Vec::new(),
            worker_taken: false,
            next_input: 1,
            changed: false,
            started: false,
        }
    }

    pub fn set_config(&mut self, config: Config) {
        self.config = config;
    }

    pub fn leds(&self) -> Arc<Leds> {
        self.leds.clone()
    }

    /// The worker that serves disks. There is one, the second call returns `None`.
    pub fn storage_worker(&mut self) -> Option<StorageWorker<L>> {
        if self.worker_taken {
            return None;
        }
        self.worker_taken = true;
        Some(StorageWorker::new(self.storage.clone()))
    }

    /// The devices that are there now, ordered by their place.
    pub fn devices(&self) -> Vec<DeviceInfo> {
        let mut list: Vec<DeviceInfo> = self
            .devices
            .iter()
            .flatten()
            .map(|d| d.info.clone())
            .collect();
        list.sort_by(|a, b| a.path.cmp(&b.path));
        list
    }

    fn log(&self, level: Level, args: fmt::Arguments<'_>) {
        self.env.log(level, args);
    }

    /// Handles what has happened, and sleeps at most `timeout_us` when nothing has.
    /// Call it for ever from one thread.
    pub fn run_once(&mut self, timeout_us: u64) {
        if !self.started {
            self.started = true;
            self.roots = (0..self.host.port_count()).map(|_| Port::new()).collect();
        }
        let mut busy = self.service_input();
        busy |= self.service_hub_reports();
        busy |= self.scan_root_ports();
        busy |= self.scan_hub_ports();
        busy |= self.serve_reset_requests();
        busy |= self.run_port_timers();
        if self.changed {
            self.changed = false;
            let list = self.devices();
            self.sink.devices_changed(&list);
            busy = true;
        }
        if !busy {
            let wait = self
                .next_due()
                .saturating_sub(self.env.now_us())
                .min(timeout_us)
                .min(IDLE_WAIT_US);
            if wait > 0 {
                self.host.wait_event(wait);
            }
        }
    }

    fn next_due(&self) -> u64 {
        let now = self.env.now_us();
        let mut due = u64::MAX;
        for p in &self.roots {
            due = due.min(p.due().unwrap_or(u64::MAX));
        }
        for d in self.devices.iter().flatten() {
            if let Some(h) = &d.hub {
                if h.ready_at > now {
                    due = due.min(h.ready_at);
                    continue;
                }
                due = due.min(h.poll_at);
                for p in &h.ports {
                    due = due.min(p.due().unwrap_or(u64::MAX));
                }
            }
            for h in &d.hid {
                due = due.min(h.next_repeat().unwrap_or(u64::MAX));
            }
        }
        due
    }

    /// Waits while keyboards and pointers keep working.
    fn pause(&mut self, us: u64) {
        let end = self.env.now_us().saturating_add(us);
        loop {
            self.service_input();
            let now = self.env.now_us();
            if now >= end {
                break;
            }
            self.env.sleep_us((end - now).min(2_000));
        }
    }

    // Control transfers.

    fn control_in(
        &self,
        dev: DeviceId,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        buf: &mut [u8],
    ) -> UsbResult<usize> {
        let setup = Setup {
            request_type,
            request,
            value,
            index,
        };
        let len = buf.len();
        let n = self
            .host
            .control(dev, setup, ControlData::In(buf), CONTROL_TIMEOUT_US)?;
        Ok(n.min(len))
    }

    fn command(
        &self,
        dev: DeviceId,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
    ) -> UsbResult<()> {
        let setup = Setup {
            request_type,
            request,
            value,
            index,
        };
        self.host
            .control(dev, setup, ControlData::None, CONTROL_TIMEOUT_US)?;
        Ok(())
    }

    // Ports.

    fn port_mut(&mut self, loc: Loc) -> Option<&mut Port> {
        match loc {
            Loc::Root(p) => self.roots.get_mut((p as usize).checked_sub(1)?),
            Loc::Hub(d, p) => self
                .devices
                .get_mut(d)?
                .as_mut()?
                .hub
                .as_mut()?
                .ports
                .get_mut((p as usize).checked_sub(1)?),
        }
    }

    fn set_state(&mut self, loc: Loc, state: PortState) {
        if let Some(p) = self.port_mut(loc) {
            p.state = state;
            if state == PortState::Empty {
                p.attempts = 0;
            }
            // A port that was seen empty starts with a clean record.
            if state == PortState::Empty && p.restarts > hub::RESTART_LIMIT {
                p.restarts = 0;
            }
        }
    }

    fn path(&self, loc: Loc) -> alloc::string::String {
        match loc {
            Loc::Root(p) => alloc::format!("{p}"),
            Loc::Hub(d, p) => {
                let parent = self.devices.get(d).and_then(|d| d.as_ref());
                alloc::format!("{}.{p}", parent.map_or("?", |d| d.info.path.as_str()))
            }
        }
    }

    fn root_view(&self, port: u8) -> View {
        let s = self.host.port_status(port);
        if s.changed {
            self.host.clear_port_changes(port);
        }
        View {
            connected: s.connected,
            enabled: s.enabled,
            over_current: s.over_current,
            changed: s.changed,
        }
    }

    fn view(&self, loc: Loc) -> Option<View> {
        match loc {
            Loc::Root(p) => Some(self.root_view(p)),
            Loc::Hub(d, p) => self.hub_port_view(d, p).ok(),
        }
    }

    fn scan_root_ports(&mut self) -> bool {
        let mut busy = false;
        for p in 1..=self.roots.len() as u8 {
            let view = self.root_view(p);
            busy |= self.port_event(Loc::Root(p), view);
        }
        busy
    }

    /// A device that answers is still the one that was set up.
    fn answers(&self, slot: usize) -> bool {
        let Some(Some(d)) = self.devices.get(slot) else {
            return false;
        };
        let mut status = [0u8; 2];
        (0..2).any(|_| self.control_in(d.id, 0x80, 0, 0, 0, &mut status).is_ok())
    }

    /// Moves a port on according to what it shows now.
    fn port_event(&mut self, loc: Loc, view: View) -> bool {
        let now = self.env.now_us();
        let Some(port) = self.port_mut(loc) else {
            return false;
        };
        let state = port.state;
        if view.over_current && !matches!(state, PortState::Tripped(_) | PortState::Failed) {
            self.trip(loc);
            return true;
        }
        // The change flag of a root port also covers enable and reset changes.
        let replugged = view.changed && matches!(loc, Loc::Hub(..));
        match state {
            PortState::Bound(slot) => {
                let lost = !view.connected
                    || replugged
                    || (matches!(loc, Loc::Hub(..)) && !view.enabled)
                    || (view.changed && (!view.enabled || !self.answers(slot)));
                if !lost {
                    return false;
                }
                self.remove(slot);
                self.set_state(loc, PortState::Empty);
                if view.connected {
                    self.set_state(loc, PortState::Debounce(now));
                }
                true
            }
            PortState::Empty if view.connected && !view.over_current => {
                self.set_state(loc, PortState::Debounce(now));
                true
            }
            PortState::Debounce(_) if !view.connected => {
                self.set_state(loc, PortState::Empty);
                false
            }
            PortState::Debounce(_) if view.changed => {
                self.set_state(loc, PortState::Debounce(now));
                false
            }
            // A port that is over current has lost its power and shows nothing
            // connected. That is not the device going away.
            PortState::Retry(_) | PortState::Failed if !view.connected && !view.over_current => {
                self.set_state(loc, PortState::Empty);
                true
            }
            // On a root port a new device shows as a change with the port disabled. The
            // unplugging before it may have been too short to be seen.
            PortState::Failed
                if view.changed
                    && !view.enabled
                    && !view.over_current
                    && matches!(loc, Loc::Root(_)) =>
            {
                self.set_state(loc, PortState::Empty);
                self.set_state(loc, PortState::Debounce(now));
                true
            }
            PortState::Retry(_) | PortState::Failed if replugged && !view.over_current => {
                self.set_state(loc, PortState::Empty);
                self.set_state(loc, PortState::Debounce(now));
                true
            }
            _ => false,
        }
    }

    fn trip(&mut self, loc: Loc) {
        if let Some(PortState::Bound(slot)) = self.port_mut(loc).map(|p| p.state) {
            self.remove(slot);
        }
        let now = self.env.now_us();
        let until = now + OVERCURRENT_REST_US;
        let path = self.path(loc);
        let Some(port) = self.port_mut(loc) else {
            return;
        };
        if now.saturating_sub(port.tripped_at) > OVERCURRENT_WINDOW_US {
            port.overcurrents = 0;
        }
        port.tripped_at = now;
        port.overcurrents = port.overcurrents.saturating_add(1);
        let give_up = port.overcurrents > OVERCURRENT_LIMIT;
        port.state = if give_up {
            PortState::Failed
        } else {
            PortState::Tripped(until)
        };
        self.log(
            Level::Error,
            format_args!(
                "usb: port {path}: over current{}",
                if give_up { ", port stays off" } else { "" }
            ),
        );
    }

    fn due_port(&self, now: u64) -> Option<Loc> {
        let due = |p: &Port| p.due().is_some_and(|t| t <= now);
        if let Some(i) = self.roots.iter().position(due) {
            return Some(Loc::Root(i as u8 + 1));
        }
        for (slot, d) in self.devices.iter().enumerate() {
            let Some(h) = d.as_ref().and_then(|d| d.hub.as_ref()) else {
                continue;
            };
            if h.ready_at > now {
                continue;
            }
            if let Some(i) = h.ports.iter().position(due) {
                return Some(Loc::Hub(slot, i as u8 + 1));
            }
        }
        None
    }

    /// Acts on one port whose time has come.
    fn run_port_timers(&mut self) -> bool {
        let now = self.env.now_us();
        let Some(loc) = self.due_port(now) else {
            return false;
        };
        let Some(state) = self.port_mut(loc).map(|p| p.state) else {
            return false;
        };
        if let PortState::Tripped(_) = state {
            self.set_state(loc, PortState::Empty);
            self.repower(loc);
            return true;
        }
        let Some(view) = self.view(loc) else {
            // The hub does not answer. Its own port will tell what happened.
            self.set_state(loc, PortState::Empty);
            return true;
        };
        if !view.connected {
            self.set_state(loc, PortState::Empty);
        } else if view.over_current {
            self.trip(loc);
        } else if view.changed && matches!(state, PortState::Debounce(_)) {
            self.set_state(loc, PortState::Debounce(now));
        } else {
            self.enumerate(loc);
        }
        true
    }

    /// Takes a device away, with everything behind it.
    fn remove(&mut self, slot: usize) {
        let Some(mut d) = self.devices.get_mut(slot).and_then(Option::take) else {
            return;
        };
        if let Some(h) = &d.hub {
            for p in &h.ports {
                if let PortState::Bound(child) = p.state {
                    self.remove(child);
                }
            }
        }
        for t in &d.storage {
            t.kill();
        }
        if d.net_adapter.is_some() && d.id != 0 {
            self.sink.net_adapter_removed(d.id);
        }
        // 0 when the controller has forgotten the device already.
        if d.id != 0 {
            self.host.detach(d.id);
        }
        for t in &d.storage {
            t.wait_idle();
        }
        if !d.storage.is_empty() {
            self.storage.wake();
        }
        self.drop_inputs(&mut d.hid);
        self.changed = true;
        self.log(Level::Info, format_args!("usb: {}: removed", d.info.path));
    }
}
