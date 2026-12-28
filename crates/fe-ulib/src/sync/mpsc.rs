//! Channels: many senders, one receiver. See `std::sync::mpsc`.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use core::fmt;
use core::time::Duration;

use super::{Condvar, Mutex, MutexGuard};
use crate::time::Instant;

struct State<T> {
    /// Each message with its number, counted from 1.
    queue: VecDeque<(u64, T)>,
    sent: u64,
    taken: u64,
    senders: usize,
    receiver: bool,
    receiver_waiting: bool,
}

struct Channel<T> {
    state: Mutex<State<T>>,
    /// The receiver sleeps here.
    arrived: Condvar,
    /// Senders that wait for room, or for their message to be taken.
    room: Condvar,
    /// `None` for a channel without limit.
    bound: Option<usize>,
}

impl<T> Channel<T> {
    fn new(bound: Option<usize>) -> Arc<Self> {
        Arc::new(Channel {
            state: Mutex::new(State {
                queue: VecDeque::new(),
                sent: 0,
                taken: 0,
                senders: 1,
                receiver: true,
                receiver_waiting: false,
            }),
            arrived: Condvar::new(),
            room: Condvar::new(),
            bound,
        })
    }

    fn state(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait_for_room<'a>(&self, state: MutexGuard<'a, State<T>>) -> MutexGuard<'a, State<T>> {
        self.room.wait(state).unwrap_or_else(|e| e.into_inner())
    }

    fn push(&self, state: &mut State<T>, value: T) -> u64 {
        state.sent += 1;
        let number = state.sent;
        state.queue.push_back((number, value));
        self.arrived.notify_one();
        number
    }

    fn pop(&self, state: &mut State<T>) -> Option<T> {
        let (number, value) = state.queue.pop_front()?;
        state.taken = number;
        if self.bound.is_some() {
            self.room.notify_all();
        }
        Some(value)
    }

    fn send(&self, value: T) -> core::result::Result<(), SendError<T>> {
        let mut state = self.state();
        if let Some(bound) = self.bound {
            while state.receiver && state.queue.len() >= bound.max(1) {
                state = self.wait_for_room(state);
            }
        }
        if !state.receiver {
            return Err(SendError(value));
        }
        let number = self.push(&mut state, value);
        if self.bound == Some(0) {
            // A channel without room hands the message over: wait until it is
            // taken, and take it back if the receiver goes away first.
            while state.taken < number && state.receiver {
                state = self.wait_for_room(state);
            }
            if state.taken < number
                && let Some(at) = state.queue.iter().position(|(n, _)| *n == number)
                && let Some((_, value)) = state.queue.remove(at)
            {
                return Err(SendError(value));
            }
        }
        Ok(())
    }

    fn try_send(&self, value: T) -> core::result::Result<(), TrySendError<T>> {
        let mut state = self.state();
        if !state.receiver {
            return Err(TrySendError::Disconnected(value));
        }
        let full = match self.bound {
            None => false,
            Some(0) => !(state.receiver_waiting && state.queue.is_empty()),
            Some(bound) => state.queue.len() >= bound,
        };
        if full {
            return Err(TrySendError::Full(value));
        }
        self.push(&mut state, value);
        Ok(())
    }

    fn receive(&self, deadline: Option<Instant>) -> core::result::Result<T, RecvTimeoutError> {
        let mut state = self.state();
        loop {
            if let Some(value) = self.pop(&mut state) {
                return Ok(value);
            }
            if state.senders == 0 {
                return Err(RecvTimeoutError::Disconnected);
            }
            let left = match deadline {
                None => None,
                Some(d) => {
                    let left = d.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(RecvTimeoutError::Timeout);
                    }
                    Some(left)
                }
            };
            state.receiver_waiting = true;
            state = match left {
                None => self.arrived.wait(state).unwrap_or_else(|e| e.into_inner()),
                Some(left) => {
                    self.arrived
                        .wait_timeout(state, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
            };
            state.receiver_waiting = false;
        }
    }
}

/// A channel that holds any number of messages.
pub fn channel<T>() -> (Sender<T>, Receiver<T>) {
    let c = Channel::new(None);
    (Sender { channel: c.clone() }, Receiver { channel: c })
}

/// A channel that holds at most `bound` messages. With a bound of 0 a send
/// returns only when the receiver has taken the message.
pub fn sync_channel<T>(bound: usize) -> (SyncSender<T>, Receiver<T>) {
    let c = Channel::new(Some(bound));
    (SyncSender { channel: c.clone() }, Receiver { channel: c })
}

macro_rules! sender_common {
    ($name:ident) => {
        impl<T> Clone for $name<T> {
            fn clone(&self) -> Self {
                self.channel.state().senders += 1;
                $name {
                    channel: self.channel.clone(),
                }
            }
        }

        impl<T> Drop for $name<T> {
            fn drop(&mut self) {
                let mut state = self.channel.state();
                state.senders -= 1;
                if state.senders == 0 {
                    self.channel.arrived.notify_all();
                }
            }
        }

        impl<T> fmt::Debug for $name<T> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(stringify!($name))
            }
        }
    };
}

/// The sending end of [`channel`].
pub struct Sender<T> {
    channel: Arc<Channel<T>>,
}
sender_common!(Sender);

impl<T> Sender<T> {
    /// Put a message into the channel. Fails only if the receiver is gone.
    pub fn send(&self, value: T) -> core::result::Result<(), SendError<T>> {
        self.channel.send(value)
    }
}

/// The sending end of [`sync_channel`].
pub struct SyncSender<T> {
    channel: Arc<Channel<T>>,
}
sender_common!(SyncSender);

impl<T> SyncSender<T> {
    /// Put a message into the channel, waiting for room.
    pub fn send(&self, value: T) -> core::result::Result<(), SendError<T>> {
        self.channel.send(value)
    }

    /// Put a message into the channel only if that needs no waiting.
    pub fn try_send(&self, value: T) -> core::result::Result<(), TrySendError<T>> {
        self.channel.try_send(value)
    }
}

/// The receiving end of a channel.
pub struct Receiver<T> {
    channel: Arc<Channel<T>>,
}

impl<T> Receiver<T> {
    /// Wait for a message. Fails when the channel is empty and every sender is
    /// gone.
    pub fn recv(&self) -> core::result::Result<T, RecvError> {
        self.channel.receive(None).map_err(|_| RecvError)
    }

    /// Wait for a message for at most `timeout`.
    pub fn recv_timeout(&self, timeout: Duration) -> core::result::Result<T, RecvTimeoutError> {
        self.channel.receive(Instant::now().checked_add(timeout))
    }

    /// A message if one is there.
    pub fn try_recv(&self) -> core::result::Result<T, TryRecvError> {
        let mut state = self.channel.state();
        match self.channel.pop(&mut state) {
            Some(value) => Ok(value),
            None if state.senders == 0 => Err(TryRecvError::Disconnected),
            None => Err(TryRecvError::Empty),
        }
    }

    /// Messages until every sender is gone.
    pub fn iter(&self) -> Iter<'_, T> {
        Iter { receiver: self }
    }

    /// The messages that are there now.
    pub fn try_iter(&self) -> TryIter<'_, T> {
        TryIter { receiver: self }
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        let mut state = self.channel.state();
        state.receiver = false;
        // Senders of a channel without room take their messages back.
        let unread = if self.channel.bound == Some(0) {
            VecDeque::new()
        } else {
            core::mem::take(&mut state.queue)
        };
        self.channel.room.notify_all();
        drop(state);
        // Messages may use this channel when they are dropped, so not under
        // the lock.
        drop(unread);
    }
}

impl<T> fmt::Debug for Receiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Receiver")
    }
}

/// See [`Receiver::iter`].
pub struct Iter<'a, T> {
    receiver: &'a Receiver<T>,
}

impl<T> Iterator for Iter<'_, T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        self.receiver.recv().ok()
    }
}

/// See [`Receiver::try_iter`].
pub struct TryIter<'a, T> {
    receiver: &'a Receiver<T>,
}

impl<T> Iterator for TryIter<'_, T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        self.receiver.try_recv().ok()
    }
}

impl<'a, T> IntoIterator for &'a Receiver<T> {
    type Item = T;
    type IntoIter = Iter<'a, T>;
    fn into_iter(self) -> Iter<'a, T> {
        self.iter()
    }
}

/// The receiving end as an iterator that owns it.
pub struct IntoIter<T> {
    receiver: Receiver<T>,
}

impl<T> Iterator for IntoIter<T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        self.receiver.recv().ok()
    }
}

impl<T> IntoIterator for Receiver<T> {
    type Item = T;
    type IntoIter = IntoIter<T>;
    fn into_iter(self) -> IntoIter<T> {
        IntoIter { receiver: self }
    }
}

/// The receiver is gone. The message comes back.
pub struct SendError<T>(pub T);

impl<T> fmt::Debug for SendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SendError")
    }
}

impl<T> fmt::Display for SendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the channel is closed")
    }
}

impl<T> core::error::Error for SendError<T> {}

/// Why [`SyncSender::try_send`] did not send.
pub enum TrySendError<T> {
    /// There is no room.
    Full(T),
    /// The receiver is gone.
    Disconnected(T),
}

impl<T> fmt::Debug for TrySendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TrySendError::Full(_) => f.write_str("Full"),
            TrySendError::Disconnected(_) => f.write_str("Disconnected"),
        }
    }
}

impl<T> fmt::Display for TrySendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TrySendError::Full(_) => f.write_str("the channel is full"),
            TrySendError::Disconnected(_) => f.write_str("the channel is closed"),
        }
    }
}

impl<T> core::error::Error for TrySendError<T> {}

/// Every sender is gone and nothing is left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecvError;

impl fmt::Display for RecvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the channel is closed")
    }
}

impl core::error::Error for RecvError {}

/// Why [`Receiver::try_recv`] got nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TryRecvError {
    /// Nothing yet.
    Empty,
    /// Every sender is gone.
    Disconnected,
}

impl fmt::Display for TryRecvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TryRecvError::Empty => f.write_str("the channel is empty"),
            TryRecvError::Disconnected => f.write_str("the channel is closed"),
        }
    }
}

impl core::error::Error for TryRecvError {}

/// Why [`Receiver::recv_timeout`] got nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecvTimeoutError {
    /// The time ran out.
    Timeout,
    /// Every sender is gone.
    Disconnected,
}

impl fmt::Display for RecvTimeoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecvTimeoutError::Timeout => f.write_str("timed out"),
            RecvTimeoutError::Disconnected => f.write_str("the channel is closed"),
        }
    }
}

impl core::error::Error for RecvTimeoutError {}
