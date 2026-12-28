//! What the caller has to do after an operation.

/// Most signals that one operation can ask for.
const SIGNALS: usize = 8;

/// A signal for a whole process group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Signal {
    /// Process group that gets the signal, never 0.
    pub group: i32,
    /// One of the numbers in `fe_abi::process`.
    pub signo: i32,
}

/// Signals to send and waiters to wake after an operation.
///
/// Act on it after the lock on the terminal has been released. The wake flags
/// say that something has changed which may let a waiter go on. A woken waiter
/// has to try again and may find that it must still wait.
///
/// For a [`Tty`](crate::Tty) without a master, "master" means the driver of the
/// device: `master_readable` says that there is output to send and
/// `master_writable` that there is room for more input.
#[must_use = "signals have to be sent and waiters woken"]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Effects {
    /// Programs waiting to read from the terminal.
    pub terminal_readable: bool,
    /// Programs waiting to write to the terminal.
    pub terminal_writable: bool,
    /// Whoever waits for output on the master.
    pub master_readable: bool,
    /// Whoever waits to write input on the master.
    pub master_writable: bool,
    signals: [Signal; SIGNALS],
    count: u8,
}

impl Effects {
    /// Nothing to do.
    pub fn new() -> Effects {
        Effects::default()
    }

    /// The signals to send, in the order in which they arose.
    pub fn signals(&self) -> &[Signal] {
        &self.signals[..usize::from(self.count)]
    }

    /// True when there is nothing to send and nobody to wake.
    pub fn is_empty(&self) -> bool {
        *self == Effects::default()
    }

    /// Adds what another operation asks for.
    pub fn merge(&mut self, other: Effects) {
        self.terminal_readable |= other.terminal_readable;
        self.terminal_writable |= other.terminal_writable;
        self.master_readable |= other.master_readable;
        self.master_writable |= other.master_writable;
        for s in other.signals() {
            self.signal(s.group, s.signo);
        }
    }

    pub(crate) fn wake_all(&mut self) {
        self.terminal_readable = true;
        self.terminal_writable = true;
        self.master_readable = true;
        self.master_writable = true;
    }

    /// Asks for a signal, once. Group 0 means that there is nobody to tell.
    pub(crate) fn signal(&mut self, group: i32, signo: i32) {
        let new = Signal { group, signo };
        if group <= 0 || self.signals().contains(&new) {
            return;
        }
        if let Some(slot) = self.signals.get_mut(usize::from(self.count)) {
            *slot = new;
            self.count += 1;
        }
    }
}

/// The result of an operation together with what has to happen next.
#[must_use = "signals have to be sent and waiters woken"]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome<T> {
    /// The result itself.
    pub value: T,
    /// Signals and wakeups.
    pub effects: Effects,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals_are_collected_once_and_never_for_nobody() {
        let mut a = Effects::new();
        a.signal(0, 2);
        a.signal(-4, 2);
        assert!(a.is_empty());
        a.signal(7, 2);
        a.signal(7, 2);
        let mut b = Effects::new();
        b.signal(7, 2);
        b.signal(8, 2);
        b.master_readable = true;
        a.merge(b);
        assert_eq!(
            a.signals(),
            [Signal { group: 7, signo: 2 }, Signal { group: 8, signo: 2 }]
        );
        assert!(a.master_readable && !a.terminal_readable);
    }

    #[test]
    fn too_many_signals_do_not_panic() {
        let mut a = Effects::new();
        for group in 1..100 {
            a.signal(group, 1);
        }
        assert_eq!(a.signals().len(), SIGNALS);
    }
}
