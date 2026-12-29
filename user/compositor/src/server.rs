//! Poll-driven display server event loop bridging `fe-display` sockets,
//! `/dev/input` hardware devices, POSIX signals and [`Compositor`].

use fe_abi::input::InputEvent;
use fe_display::{ClientConn, ErrorCode, Listener, Request, STALL_LIMIT};
use fe_ulib::display::InputDevice;
use fe_ulib::poll::{self, AsFd, POLLERR, POLLHUP, POLLIN, POLLOUT, PollFd};
use fe_ulib::prelude::*;
use fe_ulib::signal::{self, SIGINT, SIGTERM};
use fe_ulib::time::Instant;
use fe_ulib::{Errno, Result};

use crate::compositor::{Compositor, req_kind};
use crate::config::CompositorConfig;

/// Connected socket paired with its optional compositor client id (assigned after `Hello`).
struct Peer {
    conn: ClientConn,
    client_id: Option<u32>,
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
        drain_outboxes(&mut comp, &mut peers, now);

        // Render if damaged and frame pacing allows.
        let _ = comp.render_if_due(now, false);
        drain_outboxes(&mut comp, &mut peers, now);

        if comp.should_quit() {
            break;
        }

        // Drop clients that have been stalled for longer than STALL_LIMIT.
        let mut idx = 0;
        while idx < peers.len() {
            if peers[idx].conn.stalled_for() > STALL_LIMIT {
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
        for peer in &peers {
            fds.push(poll::pollfd(&peer.conn, peer.conn.poll_events()));
        }

        // Sleep with zero work when completely idle (timeout = None).
        let timeout = comp
            .next_wake(Instant::now())
            .map(|deadline| deadline.saturating_duration_since(Instant::now()));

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
                        if peers.len() >= max_clients {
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

            if revents & POLLOUT != 0 && peers[i].conn.flush().is_err() {
                failed = true;
            }

            if !failed && (revents & (POLLIN | POLLHUP | POLLERR) != 0) {
                if peers[i].conn.read().is_err() {
                    failed = true;
                } else {
                    loop {
                        match peers[i].conn.next_request(session_uid) {
                            Ok(Some(Request::Hello { app_id, .. })) => {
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

        drain_outboxes(&mut comp, &mut peers, now);
    }

    Ok(())
}

fn drain_outboxes(comp: &mut Compositor, peers: &mut Vec<Peer>, now: Instant) {
    let mut i = 0;
    while i < peers.len() {
        let Some(cid) = peers[i].client_id else {
            i += 1;
            continue;
        };
        let events = comp.take_events(cid);
        let mut failed = false;
        for ev in events {
            match peers[i].conn.send(&ev) {
                Ok(()) => {}
                Err(Errno::EMSGSIZE | Errno::EINVAL) => {}
                Err(_) => {
                    failed = true;
                    break;
                }
            }
        }
        if !failed && peers[i].conn.queued_bytes() > 0 && peers[i].conn.flush().is_err() {
            failed = true;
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
