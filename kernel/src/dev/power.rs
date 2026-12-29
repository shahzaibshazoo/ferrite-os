//! Switching off and starting again.

use super::board;
use crate::file::tree;
use crate::user::calls::Call;
use crate::{panic, sched};
use fe_abi::sys::{POWER_HALT, POWER_OFF, POWER_REBOOT};
use fe_abi::{Errno, Result};
use fe_bcm::Firmware;

/// POWER
pub fn system_call(c: &Call) -> Result<usize> {
    c.need_root()?;
    let mode = c.args[0];
    if ![POWER_OFF, POWER_REBOOT, POWER_HALT].contains(&mode) {
        return Err(Errno::EINVAL);
    }
    if let Err(e) = tree::vfs().sync() {
        error!("power: not everything could be written: {}", e.message());
    }
    super::usb::stop();
    info!(
        "power: {}",
        if mode == POWER_REBOOT {
            "restarting"
        } else {
            "switching off"
        }
    );
    // Time for the last messages to get out.
    super::tty::drain();
    sched::sleep_ns(200_000_000);
    if let Some(m) = board::mailbox() {
        let _ = m.notify_reboot();
    }
    if mode != POWER_REBOOT
        && let Some(w) = board::watchdog()
    {
        // The board cannot cut its own power. The firmware puts it to sleep instead.
        w.power_off();
        sched::sleep_ns(2_000_000_000);
    }
    panic::reset()
}
