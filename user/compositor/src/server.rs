//! Poll-driven display server event loop bridging `fe-display` sockets,
//! `/dev/input` hardware devices, POSIX signals and [`Compositor`].

use fe_abi::input::InputEvent;
use fe_display::{
    ClientConn, ErrorCode, Listener, MAX_QUEUED_BYTES, MAX_QUEUED_MESSAGES, Request, STALL_LIMIT,
};
use fe_ulib::display::InputDevice;
use fe_ulib::poll::{self, AsFd, POLLERR, POLLHUP, POLLIN, POLLOUT, PollFd};
use fe_ulib::prelude::*;
use fe_ulib::signal::{self, SIGINT, SIGTERM};
use fe_ulib::time::Instant;
use fe_ulib::{Errno, Result};

use crate::compositor::{Compositor, req_kind};
use crate::config::CompositorConfig;

/// Maximum time a newly accepted socket may wait before completing `Hello`.
const PRE_HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum protocol requests processed from one peer per event-loop turn.
const MAX_REQUESTS_PER_TURN: usize = 64;
/// Connection slots reserved for session-owner and root clients.
const RESERVED_PRIVILEGED_SLOTS: usize = 4;

/// Connected socket paired with its optional compositor client id (assigned after `Hello`).
struct Peer {
    conn: ClientConn,
    client_id: Option<u32>,
    accepted_at: Instant,
    /// Approximate queued event count since the write queue was last empty.
    queued_msgs_since_empty: usize,
}

/// Runs the display server until `SIGINT`, `SIGTERM` or a privileged `Quit` request.
pub fn run_server(config: CompositorConfig) -> Result<()> {
    let listener = Listener::bind(&config.socket)?;
    let input_dev = if config.headless {
        None
    } else {
        match InputDevice::open() {
            Ok(dev) => {
                let _ = dev.set_nonblocking(true);
                Some(dev)
            }
            Err(Errno::ENODEV) => None,
            Err(e) => return Err(e),
        }
    };

    let _ = signal::notify(SIGINT);
    let _ = signal::notify(SIGTERM);

    let session_uid = config.session_uid;
    let max_clients = config.limits.max_clients;
    let max_clients_per_uid = config.limits.max_clients_per_uid;
    let max_unpriv_total = max_clients.saturating_sub(RESERVED_PRIVILEGED_SLOTS).max(1);
    let mut comp = Compositor::new(config)?;
    let mut peers: Vec<Peer> = Vec::new();
    let mut raw_events = [InputEvent::default(); 64];

    // Present the initial clean desktop frame immediately.
    let _ = comp.render_if_due(Instant::now(), true);

    loop {
        if comp.should_quit() || signal::take().is_some() {
            break;
        }

        let now = Instant::now();
        comp.tick(now);

        // Drain events produced by timers or previous work into peer write queues.
        drain_outboxes(&mut comp, &mut peers, session_uid, now);

        // Render if damaged and frame pacing allows.
        let _ = comp.render_if_due(now, false);
        drain_outboxes(&mut comp, &mut peers, session_uid, now);

        if comp.should_quit() {
            break;
        }

        // Drop clients that stalled past STALL_LIMIT or never completed Hello within 5 s.
        let mut idx = 0;
        while idx < peers.len() {
            let pre_hello_expired = peers[idx].client_id.is_none()
                && now.saturating_duration_since(peers[idx].accepted_at) >= PRE_HELLO_TIMEOUT;
            if pre_hello_expired || peers[idx].conn.stalled_for() > STALL_LIMIT {
                drop_peer(&mut comp, &mut peers, idx, now);
            } else {
                idx += 1;
            }
        }

        // Build poll set: listener, optional input device, and all client sockets.
        let mut fds: Vec<PollFd> = Vec::with_capacity(2 + peers.len());
        fds.push(poll::pollfd(&listener, POLLIN));
        let input_slot = if let Some(dev) = &input_dev {
            let slot = fds.len();
            fds.push(poll::pollfd(dev, POLLIN));
            Some(slot)
        } else {
            None
        };
        let peer_base = fds.len();
        let mut any_buffered_request = false;
        for peer in &peers {
            if peer.conn.has_request() {
                any_buffered_request = true;
            }
            fds.push(poll::pollfd(&peer.conn, peer.conn.poll_events()));
        }

        // Sleep with zero work when completely idle (timeout = None), unless
        // a peer still has buffered requests or an active pre-Hello / stall deadline.
        let timeout = if any_buffered_request {
            Some(Duration::ZERO)
        } else {
            let poll_now = Instant::now();
            let mut deadline = comp.next_wake(poll_now);
            let mut consider = |t: Instant| {
                deadline = Some(match deadline {
                    Some(cur) => cur.min(t),
                    None => t,
                });
            };
            for peer in &peers {
                if peer.client_id.is_none() {
                    consider(peer.accepted_at + PRE_HELLO_TIMEOUT);
                }
                if peer.conn.queued_bytes() > 0 {
                    let rem = STALL_LIMIT.saturating_sub(peer.conn.stalled_for());
                    consider(poll_now + rem);
                }
            }
            deadline.map(|d| d.saturating_duration_since(poll_now))
        };

        match poll::poll(&mut fds, timeout) {
            Ok(_) => {}
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e),
        }

        let now = Instant::now();

        // 1. Accept pending client connections.
        if fds[0].revents & POLLIN != 0 {
            loop {
                match listener.accept() {
                    Ok(Some(mut conn)) => {
                        let privileged = conn.may_manage(session_uid);
                        let uid = conn.peer_uid();
                        let over_global = peers.len() >= max_clients;
                        let over_unpriv = if !privileged {
                            let unpriv_total = peers
                                .iter()
                                .filter(|p| !p.conn.may_manage(session_uid))
                                .count();
                            let uid_count =
                                peers.iter().filter(|p| p.conn.peer_uid() == uid).count();
                            unpriv_total >= max_unpriv_total || uid_count >= max_clients_per_uid
                        } else {
                            false
                        };
                        if over_global || over_unpriv {
                            let _ = conn.send_error(
                                None,
                                ErrorCode::Limit,
                                req_kind::HELLO,
                                "too many connected clients",
                            );
                            let _ = conn.flush();
                            continue;
                        }
                        peers.push(Peer {
                            conn,
                            client_id: None,
                            accepted_at: now,
                            queued_msgs_since_empty: 0,
                        });
                    }
                    Ok(None) => break,
                    Err(Errno::EAGAIN | Errno::EINTR) => break,
                    Err(_) => break,
                }
            }
        }

        // 2. Read hardware input events.
        if let Some(slot) = input_slot
            && fds[slot].revents & POLLIN != 0
            && let Some(dev) = &input_dev
        {
            loop {
                match dev.read_events(&mut raw_events) {
                    Ok(0) => break,
                    Ok(n) => {
                        for &ev in &raw_events[..n] {
                            comp.handle_hardware_input(ev, now);
                        }
                    }
                    Err(Errno::EAGAIN | Errno::EINTR) => break,
                    Err(_) => break,
                }
            }
        }

        // 3. Service ready client sockets (iterate backwards so removal is safe).
        let polled_peers = fds.len().saturating_sub(peer_base);
        for i in (0..polled_peers).rev() {
            if i >= peers.len() {
                continue;
            }
            let revents = fds[peer_base + i].revents;
            let mut failed = false;

            if revents & POLLOUT != 0 {
                if peers[i].conn.flush().is_err() {
                    failed = true;
                } else if peers[i].conn.queued_bytes() == 0 {
                    peers[i].queued_msgs_since_empty = 0;
                }
            }

            let can_read = revents & (POLLIN | POLLHUP | POLLERR) != 0;
            if !failed && (can_read || peers[i].conn.has_request()) {
                if can_read && peers[i].conn.read().is_err() {
                    failed = true;
                } else {
                    let mut processed = 0;
                    while processed < MAX_REQUESTS_PER_TURN {
                        match peers[i].conn.next_request(session_uid) {
                            Ok(Some(Request::Hello { app_id, .. })) => {
                                processed += 1;
                                let uid = peers[i].conn.peer_uid();
                                match comp.add_client(uid, &app_id) {
                                    Ok(cid) => {
                                        peers[i].client_id = Some(cid);
                                    }
                                    Err(_) => {
                                        let _ = peers[i].conn.send_error(
                                            None,
                                            ErrorCode::Limit,
                                            req_kind::HELLO,
                                            "client quota exceeded",
                                        );
                                        let _ = peers[i].conn.flush();
                                        failed = true;
                                        break;
                                    }
                                }
                            }
                            Ok(Some(req)) => {
                                processed += 1;
                                if let Some(cid) = peers[i].client_id {
                                    comp.handle_request(cid, req, now);
                                }
                            }
                            Ok(None) => break,
                            Err(_) => {
                                failed = true;
                                break;
                            }
                        }
                    }
                }
            }

            if failed {
                drop_peer(&mut comp, &mut peers, i, now);
            }
        }

        drain_outboxes(&mut comp, &mut peers, session_uid, now);
    }

    Ok(())
}

fn drain_outboxes(comp: &mut Compositor, peers: &mut Vec<Peer>, session_uid: u32, now: Instant) {
    let priv_byte_cap = MAX_QUEUED_BYTES / 2;
    let priv_msg_cap = MAX_QUEUED_MESSAGES / 2;
    let mut i = 0;
    while i < peers.len() {
        let Some(cid) = peers[i].client_id else {
            i += 1;
            continue;
        };
        if peers[i].conn.queued_bytes() == 0 {
            peers[i].queued_msgs_since_empty = 0;
        }
        let privileged = peers[i].conn.may_manage(session_uid);
        let events = comp.take_events(cid);
        let mut failed = false;
        let mut deferred = Vec::new();

        for (ev_idx, ev) in events.iter().enumerate() {
            if privileged
                && (peers[i].conn.queued_bytes() >= priv_byte_cap
                    || peers[i].queued_msgs_since_empty >= priv_msg_cap)
            {
                if peers[i].conn.flush().is_err() {
                    failed = true;
                    break;
                }
                if peers[i].conn.queued_bytes() == 0 {
                    peers[i].queued_msgs_since_empty = 0;
                }
                if peers[i].conn.queued_bytes() >= priv_byte_cap
                    || peers[i].queued_msgs_since_empty >= priv_msg_cap
                {
                    deferred.extend_from_slice(&events[ev_idx..]);
                    break;
                }
            }
            match peers[i].conn.send(ev) {
                Ok(()) => {
                    if peers[i].conn.queued_bytes() == 0 {
                        peers[i].queued_msgs_since_empty = 0;
                    } else {
                        peers[i].queued_msgs_since_empty =
                            peers[i].queued_msgs_since_empty.saturating_add(1);
                    }
                }
                Err(Errno::EMSGSIZE | Errno::EINVAL) => {}
                Err(_) => {
                    failed = true;
                    break;
                }
            }
        }

        if !deferred.is_empty() && !failed {
            comp.requeue_events(cid, deferred);
        }
        if !failed && peers[i].conn.queued_bytes() > 0 {
            if peers[i].conn.flush().is_err() {
                failed = true;
            } else if peers[i].conn.queued_bytes() == 0 {
                peers[i].queued_msgs_since_empty = 0;
            }
        }
        if failed {
            drop_peer(comp, peers, i, now);
        } else {
            i += 1;
        }
    }
}

fn drop_peer(comp: &mut Compositor, peers: &mut Vec<Peer>, idx: usize, now: Instant) {
    let peer = peers.swap_remove(idx);
    if let Some(cid) = peer.client_id {
        comp.remove_client(cid, now);
    }
}

#[allow(dead_code)]
fn _as_fd_check<T: AsFd>(_: &T) {}
