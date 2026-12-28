//! Signal handling and `trap` actions.
//!
//! Owned by Track 5. Trap registration and dispatch return explicit errors
//! until implemented.

use alloc::collections::BTreeMap;
use fe_ulib::prelude::*;

use crate::shell::{Exec, Shell};

/// Pseudo-signal number for the `EXIT` trap.
pub const TRAP_EXIT: i32 = 0;

/// Configured action for a signal or pseudo-signal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrapAction {
    /// Ignore the signal (`trap '' SIG`).
    Ignore,
    /// Execute the given shell command string when triggered.
    Run(String),
}

/// Active trap actions indexed by signal number (`TRAP_EXIT` = 0).
#[derive(Debug, Default, Clone)]
pub struct Traps {
    actions: BTreeMap<i32, TrapAction>,
}

impl Traps {
    /// True if no traps are installed.
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }

    /// Look up the configured action for `sig`.
    pub fn get(&self, sig: i32) -> Option<&TrapAction> {
        self.actions.get(&sig)
    }

    /// Iterate over all installed traps in signal order.
    pub fn iter(&self) -> impl Iterator<Item = (i32, &TrapAction)> {
        self.actions.iter().map(|(&sig, action)| (sig, action))
    }

    /// Return the canonical name for `sig` (`EXIT` for `0`, or the signal name
    /// without the `SIG` prefix).
    pub fn signal_name(sig: i32) -> Option<&'static str> {
        if sig == TRAP_EXIT {
            return Some("EXIT");
        }
        if sig > 0 && sig < fe_ulib::signal::NSIG {
            let name = fe_ulib::signal::signal_name(sig);
            if !name.is_empty() && name != "?" {
                return Some(name);
            }
        }
        None
    }

    /// Parse a signal specification such as `EXIT`, `0`, `INT`, `SIGINT`, or
    /// `TERM`.
    pub fn parse_signal(spec: &str) -> Option<i32> {
        let _ = spec;
        None
    }

    /// Install a trap action for `sig`.
    pub fn set(&mut self, sig: i32, action: TrapAction) -> Result<(), String> {
        let _ = (sig, action);
        Err("traps are not implemented yet".into())
    }

    /// Reset `sig` back to its default disposition.
    pub fn clear(&mut self, sig: i32) -> Result<(), String> {
        let _ = sig;
        Err("traps are not implemented yet".into())
    }
}

impl Shell {
    /// Install or clear a trap action and update OS signal disposition.
    pub fn set_trap(&mut self, sig: i32, action: Option<TrapAction>) -> Exec<()> {
        let _ = (sig, action);
        Err(self.fatal("trap: traps are not implemented yet", 1))
    }

    /// Check pending signals from `fe_ulib::signal::take` and run matching
    /// trap actions.
    pub fn run_pending_traps(&mut self) -> Exec<()> {
        Err(self.fatal("traps are not implemented yet", 1))
    }

    /// Run the `EXIT` trap before the shell terminates.
    pub fn run_exit_trap(&mut self) {
        if self.traps.get(TRAP_EXIT).is_some() {
            self.error("exit trap is not implemented yet");
        }
    }
}
