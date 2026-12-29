//! Root hub ports (4.3, 4.19), waiting for changes and restarting a dead controller.

use crate::init;
use crate::regs::*;
use crate::{Slot, Xhci};
use alloc::boxed::Box;
use alloc::vec::Vec;
use fe_hal::{Level, Mmio, RawMutex, wait_until};
use fe_usb::host::{PortStatus, Speed, UsbError, UsbResult};

/// Software waits 20 ms after it switches port power on, 5.4.8.
const POWER_GOOD_US: u64 = 20_000;
/// The controller times the reset itself (50 ms on a root port, USB 2.0 7.1.7.5,
/// about 100 ms for a warm reset, USB 3.2 6.9.3). This is when we give up.
const RESET_TIMEOUT_US: u64 = 500_000;
/// Reset recovery, USB 2.0 7.1.7.5.
const RESET_RECOVERY_US: u64 = 10_000;
/// How often the ports are looked after while nothing happens.
const TEND_EVERY_US: u64 = 100_000;
const WARM_RESET_TRIES: u8 = 3;
const POWER_TRIES: u8 = 5;
const RESTART_APART_US: u64 = 60_000_000;

impl<M: Mmio, L: RawMutex + Send + Sync> Xhci<M, L> {
    fn portsc_at(&self, index: usize) -> usize {
        self.hw.op + PORTSC + PORT_STRIDE * index
    }

    fn portsc(&self, index: usize) -> u32 {
        self.regs.read32(self.portsc_at(index))
    }

    /// Writes action or acknowledge bits and nothing else.
    fn portsc_write(&self, index: usize, bits: u32) {
        let value = self.portsc(index);
        if value != u32::MAX {
            self.regs
                .write32(self.portsc_at(index), (value & PORT_KEEP) | bits);
        }
    }

    fn port_index(&self, port: u8) -> Option<usize> {
        (port as usize)
            .checked_sub(1)
            .filter(|i| *i < self.hw.ports.len())
    }

    pub(crate) fn power_ports(&self) {
        if self.hw.power_control {
            for i in 0..self.hw.ports.len() {
                if self.portsc(i) & PORT_PP == 0 {
                    self.portsc_write(i, PORT_PP);
                }
            }
        }
        self.env.sleep_us(POWER_GOOD_US);
    }

    pub(crate) fn root_port_status(&self, port: u8) -> PortStatus {
        let Some(i) = self.port_index(port) else {
            return PortStatus::default();
        };
        let mut st = self.state.lock();
        let mut status = PortStatus {
            changed: st.ports[i].changed,
            ..PortStatus::default()
        };
        if st.dead {
            return status;
        }
        let v = self.portsc(i);
        if v == u32::MAX {
            st.log_death = Some(v);
            self.mark_dead(&mut st);
            self.unlock_and_notify(st);
            status.changed = true;
            return status;
        }
        status.connected = v & PORT_CCS != 0;
        status.enabled = v & PORT_PED != 0;
        status.over_current = v & PORT_OCA != 0;
        status.changed |= v & PORT_CHANGES != 0;
        st.ports[i].reported = Some(v & PORT_CHANGES);
        st.ports[i].noticed = v & PORT_CHANGES;
        if status.connected {
            status.speed = self.hw.ports[i].speeds[((v >> PORT_SPEED_SHIFT) & 0xF) as usize];
        }
        status
    }

    pub(crate) fn root_port_clear(&self, port: u8) {
        let Some(i) = self.port_index(port) else {
            return;
        };
        let mut st = self.state.lock();
        st.ports[i].changed = false;
        // A change that came after the caller looked stays for the next look.
        let seen = st.ports[i].reported.take().unwrap_or(PORT_CHANGES);
        st.ports[i].noticed = 0;
        if !st.dead {
            let v = self.portsc(i);
            self.portsc_write(i, v & PORT_CHANGES & seen);
        }
    }

    pub(crate) fn root_port_reset(&self, port: u8) -> UsbResult<Speed> {
        let i = self.port_index(port).ok_or(UsbError::Invalid)?;
        let usb3 = self.hw.ports[i].usb3;
        if self.state.lock().dead {
            return Err(UsbError::Gone);
        }
        if self.hw.power_control && self.portsc(i) & PORT_PP == 0 {
            self.portsc_write(i, PORT_PP);
            self.env.sleep_us(POWER_GOOD_US);
        }
        let v = self.portsc(i);
        if v == u32::MAX {
            return Err(UsbError::Gone);
        }
        // A SuperSpeed link that fell into one of these states only comes back
        // with a warm reset, 4.19.5.1.
        let pls = (v >> PORT_PLS_SHIFT) & 0xF;
        let mut warm = usb3 && matches!(pls, PLS_INACTIVE | PLS_COMPLIANCE);
        if v & PORT_CCS == 0 && !warm {
            return Err(UsbError::Gone);
        }
        let failed = loop {
            self.portsc_write(i, PORT_PRC | PORT_WRC);
            self.portsc_write(i, if warm { PORT_WPR } else { PORT_PR });
            let finished = if warm { PORT_WRC } else { PORT_PRC };
            let ended = wait_until(self.env, RESET_TIMEOUT_US, || {
                let v = self.portsc(i);
                v & finished != 0 || (!usb3 && v & PORT_CCS == 0)
            });
            let v = self.portsc(i);
            if v == u32::MAX {
                return Err(UsbError::Gone);
            }
            if ended && v & (PORT_CCS | PORT_PED) == PORT_CCS | PORT_PED {
                break None;
            }
            if !usb3 && v & PORT_CCS == 0 {
                break Some(UsbError::Gone);
            }
            if usb3 && !warm {
                warm = true;
                continue;
            }
            break Some(if ended {
                UsbError::Io
            } else {
                UsbError::Timeout
            });
        };
        self.portsc_write(i, PORT_PRC | PORT_WRC | PORT_PEC | PORT_PLC);
        if let Some(e) = failed {
            self.env.log(
                Level::Warn,
                format_args!("xhci: port {port}: reset failed ({e:?})"),
            );
            return Err(e);
        }
        self.env.sleep_us(RESET_RECOVERY_US);
        // The events of this reset are not news. Real changes stay in PORTSC.
        self.service(false);
        self.state.lock().ports[i].changed = false;
        let v = self.portsc(i);
        if v & PORT_CCS == 0 {
            return Err(UsbError::Gone);
        }
        if v & PORT_PED == 0 {
            return Err(UsbError::Io);
        }
        self.hw.ports[i].speeds[((v >> PORT_SPEED_SHIFT) & 0xF) as usize].ok_or(UsbError::Io)
    }

    /// Repairs what nobody else would: hanging SuperSpeed links and ports that
    /// lost their power to an over current.
    fn tend_ports(&self) {
        let now = self.env.now_us();
        let mut st = self.state.lock();
        if st.dead {
            return;
        }
        for i in 0..self.hw.ports.len() {
            let v = self.portsc(i);
            if v == u32::MAX {
                return;
            }
            // A change that arrives while another is not yet acknowledged raises
            // no event (4.19.2), so the bits are looked at as well.
            let new = v & PORT_CHANGES & !st.ports[i].noticed;
            if new != 0 {
                st.ports[i].noticed |= new;
                st.event_count += 1;
            }
            let pls = (v >> PORT_PLS_SHIFT) & 0xF;
            let usb3 = self.hw.ports[i].usb3;
            let p = &mut st.ports[i];
            if usb3 && matches!(pls, PLS_INACTIVE | PLS_COMPLIANCE) {
                if p.warm_resets < WARM_RESET_TRIES && now >= p.retry_at {
                    p.warm_resets += 1;
                    p.retry_at = now + RESET_TIMEOUT_US;
                    self.portsc_write(i, PORT_WPR);
                }
            } else if v & PORT_CCS != 0 {
                p.warm_resets = 0;
            }
            if self.hw.power_control && v & (PORT_PP | PORT_OCA) == 0 {
                if p.power_cycles < POWER_TRIES && now >= p.retry_at {
                    p.power_cycles += 1;
                    p.retry_at = now + 1_000_000;
                    self.portsc_write(i, PORT_PP);
                }
            } else if v & PORT_CCS != 0 {
                p.power_cycles = 0;
            }
        }
    }

    pub(crate) fn wait_change(&self, timeout_us: u64) {
        let start = self.env.now_us();
        // Only once the caller has seen that everything is gone.
        let revive = {
            let st = self.state.lock();
            st.dead
                && !st.stopped
                && st.seen_count == st.event_count
                && st
                    .last_restart
                    .is_none_or(|t| start.saturating_sub(t) >= RESTART_APART_US)
        };
        if revive {
            self.restart();
        }
        loop {
            self.tend_ports();
            let left = timeout_us.saturating_sub(self.env.now_us().saturating_sub(start));
            let news = self
                .env
                .block_on(self.event_key(), left.min(TEND_EVERY_US), &mut || {
                    let st = self.state.lock();
                    st.event_count != st.seen_count
                });
            if news || self.env.now_us().saturating_sub(start) >= timeout_us {
                break;
            }
            self.service(false);
        }
        let mut st = self.state.lock();
        st.seen_count = st.event_count;
    }

    /// One attempt to bring a dead controller back. All devices are gone, their
    /// ports report a change so that they are found again.
    fn restart(&self) {
        {
            let mut st = self.state.lock();
            if !st.dead || st.stopped || st.restarting {
                return;
            }
            st.restarting = true;
            st.last_restart = Some(self.env.now_us());
        }
        if self.lock_commands().is_err() {
            self.state.lock().restarting = false;
            return;
        }
        self.env
            .log(Level::Warn, format_args!("xhci: restarting the controller"));
        let mut old: Vec<Option<Box<Slot>>> = Vec::new();
        old.resize_with(self.hw.max_slots as usize + 1, || None);
        let mut running = false;
        if init::reset(self.env, &self.regs, &self.hw).is_ok() {
            // The reset has stopped all DMA, everything can be used again.
            let (commands, events) = {
                let mut st = self.state.lock();
                core::mem::swap(&mut old, &mut st.slots);
                for id in 1..=self.hw.max_slots as usize {
                    self.mem.dcbaa.write::<u64>(id * 8, 0);
                }
                st.commands.reset();
                st.events.reset();
                st.cmd.pending = None;
                st.cmd.result = None;
                (st.commands.dequeue_value(), st.events.phys())
            };
            running = init::start(
                self.env,
                &self.regs,
                &self.hw,
                &self.mem,
                commands,
                events,
                self.config.moderation,
            )
            .is_ok();
        }
        drop(old);
        if running {
            let mut aborted_by_stop = false;
            {
                let mut st = self.state.lock();
                if st.stopped {
                    let _ = init::reset(self.env, &self.regs, &self.hw);
                    aborted_by_stop = true;
                } else {
                    st.dead = false;
                    for p in st.ports.iter_mut() {
                        *p = Default::default();
                        p.changed = true;
                    }
                    st.event_count += 1;
                    init::enable_interrupts(&self.regs, &self.hw);
                }
            }
            if !aborted_by_stop {
                self.power_ports();
            }
        } else {
            self.env.log(
                Level::Error,
                format_args!("xhci: the controller stays dead"),
            );
        }
        self.state.lock().restarting = false;
        self.unlock_commands();
    }
}
