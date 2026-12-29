//! Control socket server (`init`) matching `user/sysutils/src/system/control.rs`.
//!
//! Protocol: one text command per line (`list`, `status NAME`, `start NAME`,
//! `stop NAME`, `restart NAME`, `enable NAME`, `disable NAME`, `log NAME`,
//! `poweroff`, `reboot`, `halt`). Responses are zero or more data lines
//! followed by `ok`, or a single `error REASON` line.

#[cfg(test)]
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::time::Duration;

use fe_ulib::io::{Read, Write};
use fe_ulib::net::{LocalListener, LocalStream};
use fe_ulib::poll::{self, POLLIN, POLLOUT, PollFd};
use fe_ulib::sys::Power;
use fe_ulib::{Errno, Result};
use fe_users::Database;

use crate::log::InitLog;
use crate::service::{Supervisor, valid_service_name};
use crate::sys::System;

/// Default local socket name expected by `service`, `reboot`, `poweroff`, and `halt`.
pub const CONTROL_SOCKET: &str = "init";
/// Maximum incoming command line length in bytes.
const MAX_CMD_BYTES: usize = 256;
/// Maximum simultaneous client connections.
const MAX_CLIENTS: usize = 32;
/// Maximum simultaneous connections allowed for any single non-root UID.
const MAX_CLIENTS_PER_UID: usize = 8;
/// Maximum combined connections across all non-root UIDs (reserving 8 slots for root).
const MAX_NON_ROOT_CLIENTS: usize = 24;
/// Upper bound on rejected connections drained in one `serve` pass.
const MAX_REJECTS_PER_SERVE: usize = 16;
/// Maximum time a client may stay idle before being disconnected.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(15);

/// Power transition requested over the control socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlAction {
    /// Continue normal supervision.
    None,
    /// Begin clean shutdown and execute the requested power action.
    Power(Power),
}

/// Result of dispatching one text control command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DispatchOutcome {
    /// Immediate response ready to send back to the client.
    Reply {
        /// Encoded response bytes ending in `ok\n` or `error ...\n`.
        bytes: Vec<u8>,
        /// Optional power transition triggered by the command.
        action: ControlAction,
    },
    /// Waiting for an asynchronous service `stop` or `restart` to complete.
    WaitStop {
        /// Service currently in the `Stopping` state.
        service: String,
        /// Optional restart generation to report spawn failures after stop.
        restart_seq: Option<u64>,
    },
}

enum ClientPhase {
    Reading,
    WaitingStop {
        service: String,
        restart_seq: Option<u64>,
    },
    Writing {
        data: Vec<u8>,
        offset: usize,
    },
}

struct ClientConn {
    stream: LocalStream,
    uid: u32,
    read_buf: Vec<u8>,
    phase: ClientPhase,
    deadline: Duration,
}

/// Non-blocking control socket server embedded inside init's event loop.
pub struct ControlServer {
    listener: LocalListener,
    clients: Vec<ClientConn>,
    #[cfg(test)]
    peer_uid_override: VecDeque<u32>,
}

impl ControlServer {
    /// Binds and configures the non-blocking local control listener.
    pub fn bind(socket_name: &str) -> Result<Self> {
        let listener = LocalListener::bind(socket_name)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            clients: Vec::new(),
            #[cfg(test)]
            peer_uid_override: VecDeque::new(),
        })
    }

    /// Returns the shortest remaining deadline among active control clients, if any.
    pub fn next_wakeup(&self, now: Duration) -> Option<Duration> {
        self.clients
            .iter()
            .map(|c| c.deadline.saturating_sub(now))
            .min()
    }

    /// Appends `PollFd` entries for active client streams and, while below capacity, the listener.
    pub fn collect_poll_fds(&self, out: &mut Vec<PollFd>) {
        // Pause listener polling at MAX_CLIENTS so queued connections never cause a poll spin.
        if self.clients.len() < MAX_CLIENTS {
            out.push(poll::pollfd(&self.listener, POLLIN));
        }
        for client in &self.clients {
            match client.phase {
                ClientPhase::Reading => out.push(poll::pollfd(&client.stream, POLLIN)),
                ClientPhase::Writing { .. } => out.push(poll::pollfd(&client.stream, POLLOUT)),
                ClientPhase::WaitingStop { .. } => {}
            }
        }
    }

    fn allows_client_uid(&self, uid: u32) -> bool {
        if uid == 0 {
            return self.clients.len() < MAX_CLIENTS;
        }
        let same_uid = self.clients.iter().filter(|c| c.uid == uid).count();
        let non_root = self.clients.iter().filter(|c| c.uid != 0).count();
        same_uid < MAX_CLIENTS_PER_UID && non_root < MAX_NON_ROOT_CLIENTS
    }

    /// Accepts waiting clients, executes ready commands, and flushes pending replies.
    pub fn serve(
        &mut self,
        sup: &mut Supervisor,
        sys: &mut dyn System,
        log: &mut InitLog,
    ) -> ControlAction {
        let now = sys.now_monotonic();

        self.accept_pending(now, log);

        let mut action = ControlAction::None;
        let mut dropped_any = false;
        let mut idx = 0;
        while idx < self.clients.len() {
            let mut drop_client = false;

            if now >= self.clients[idx].deadline {
                drop_client = true;
            } else {
                match &mut self.clients[idx].phase {
                    ClientPhase::Reading => {
                        let mut buf = [0u8; 256];
                        let mut eof = false;
                        loop {
                            match self.clients[idx].stream.read(&mut buf) {
                                Ok(0) => {
                                    eof = true;
                                    break;
                                }
                                Ok(n) => {
                                    self.clients[idx].read_buf.extend_from_slice(&buf[..n]);
                                    if self.clients[idx].read_buf.len() > MAX_CMD_BYTES {
                                        break;
                                    }
                                    if self.clients[idx].read_buf.contains(&b'\n') {
                                        break;
                                    }
                                }
                                Err(Errno::EAGAIN | Errno::EINTR) => break,
                                Err(_) => {
                                    drop_client = true;
                                    break;
                                }
                            }
                        }

                        if !drop_client {
                            if self.clients[idx].read_buf.len() > MAX_CMD_BYTES {
                                self.clients[idx].phase = ClientPhase::Writing {
                                    data: format_error("command too long"),
                                    offset: 0,
                                };
                            } else if let Some(nl) =
                                self.clients[idx].read_buf.iter().position(|&b| b == b'\n')
                            {
                                let raw_line = self.clients[idx].read_buf[..nl].to_vec();
                                let uid = self.clients[idx].uid;
                                let outcome = match core::str::from_utf8(&raw_line) {
                                    Ok(line) => dispatch_command(uid, line, sup, sys, log),
                                    Err(_) => DispatchOutcome::Reply {
                                        bytes: format_error("invalid utf-8 command"),
                                        action: ControlAction::None,
                                    },
                                };
                                match outcome {
                                    DispatchOutcome::Reply { bytes, action: act } => {
                                        if act != ControlAction::None {
                                            action = act;
                                        }
                                        self.clients[idx].phase = ClientPhase::Writing {
                                            data: bytes,
                                            offset: 0,
                                        };
                                    }
                                    DispatchOutcome::WaitStop {
                                        service,
                                        restart_seq,
                                    } => {
                                        self.clients[idx].deadline = now + Duration::from_secs(10);
                                        self.clients[idx].phase = ClientPhase::WaitingStop {
                                            service,
                                            restart_seq,
                                        };
                                    }
                                }
                            } else if eof {
                                drop_client = true;
                            }
                        }
                    }
                    ClientPhase::WaitingStop {
                        service,
                        restart_seq,
                    } => {
                        if !sup.is_stopping(service) {
                            let data = if let Some(seq) = *restart_seq {
                                match sup.restart_result(service, seq) {
                                    Some(Ok(())) => b"ok\n".to_vec(),
                                    Some(Err(reason)) => format_error(&reason),
                                    None => format_error("service failed to restart"),
                                }
                            } else {
                                b"ok\n".to_vec()
                            };
                            self.clients[idx].phase = ClientPhase::Writing { data, offset: 0 };
                        }
                    }
                    ClientPhase::Writing { .. } => {}
                }

                if !drop_client {
                    let client = &mut self.clients[idx];
                    if let ClientPhase::Writing { data, offset } = &mut client.phase {
                        while *offset < data.len() {
                            match client.stream.write(&data[*offset..]) {
                                Ok(0) => {
                                    drop_client = true;
                                    break;
                                }
                                Ok(n) => *offset += n,
                                Err(Errno::EAGAIN | Errno::EINTR) => break,
                                Err(_) => {
                                    drop_client = true;
                                    break;
                                }
                            }
                        }
                        if *offset >= data.len() {
                            drop_client = true;
                        }
                    }
                }
            }

            if drop_client {
                self.clients.swap_remove(idx);
                dropped_any = true;
            } else {
                idx += 1;
            }
        }

        if dropped_any {
            self.accept_pending(now, log);
        }

        action
    }

    fn accept_pending(&mut self, now: Duration, log: &mut InitLog) {
        let mut rejected = 0usize;
        while self.clients.len() < MAX_CLIENTS && rejected < MAX_REJECTS_PER_SERVE {
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(true);
                    #[cfg(test)]
                    let uid = self
                        .peer_uid_override
                        .pop_front()
                        .unwrap_or_else(|| stream.peer_uid().unwrap_or(u32::MAX));
                    #[cfg(not(test))]
                    let uid = stream.peer_uid().unwrap_or(u32::MAX);

                    if !self.allows_client_uid(uid) {
                        let _ = stream.write(b"error too many connections\n");
                        rejected += 1;
                        continue;
                    }
                    self.clients.push(ClientConn {
                        stream,
                        uid,
                        read_buf: Vec::new(),
                        phase: ClientPhase::Reading,
                        deadline: now + CLIENT_TIMEOUT,
                    });
                }
                Err(Errno::EAGAIN | Errno::EINTR) => break,
                Err(e) => {
                    log.warn(now, &format!("Control accept failed: {e}"));
                    break;
                }
            }
        }
    }
}

/// Returns true when `uid` is root (`0`) or a member of the `admin` group.
pub fn is_authorized_admin(root: &str, uid: u32) -> bool {
    if uid == 0 {
        return true;
    }
    let db = Database::at(root);
    match db.user_by_id(uid) {
        Ok(Some(user)) => db.is_admin(&user).unwrap_or(false),
        _ => false,
    }
}

/// Parses, authorizes, and executes one single-line control command.
pub fn dispatch_command(
    uid: u32,
    raw_line: &str,
    sup: &mut Supervisor,
    sys: &mut dyn System,
    log: &mut InitLog,
) -> DispatchOutcome {
    let line = raw_line.trim_end_matches('\r').trim();
    if line.is_empty() {
        return reply_err("empty command");
    }
    let parts: Vec<&str> = line.split_whitespace().collect();
    let cmd = parts[0];
    let arg = parts.get(1).copied();
    if parts.len() > 2 {
        return reply_err("too many arguments");
    }

    match cmd {
        // Read-only commands: available to every user.
        "list" => {
            if arg.is_some() {
                return reply_err("list takes no arguments");
            }
            reply_ok(&sup.list_lines(sys.now_monotonic()))
        }
        "status" => {
            let Some(name) = arg else {
                return reply_err("status requires a service name");
            };
            if !valid_service_name(name) {
                return reply_err("invalid service name");
            }
            match sup.status_lines(name, sys.now_monotonic()) {
                Ok(lines) => reply_ok(&lines),
                Err(e) => reply_err(&e),
            }
        }
        "log" => {
            let Some(name) = arg else {
                return reply_err("log requires a service name");
            };
            if !valid_service_name(name) {
                return reply_err("invalid service name");
            }
            match sup.log_lines(sys, name) {
                Ok(lines) => reply_ok(&lines),
                Err(e) => reply_err(&e),
            }
        }

        // Mutating and power commands: root or admin group only.
        "start" | "stop" | "restart" | "enable" | "disable" => {
            if !is_authorized_admin(sys.root(), uid) {
                return reply_err("permission denied");
            }
            let Some(name) = arg else {
                return reply_err(&format!("{cmd} requires a service name"));
            };
            if !valid_service_name(name) {
                return reply_err("invalid service name");
            }
            match cmd {
                "start" => match sup.start_service(sys, name, log) {
                    Ok(()) => reply_ok(&[]),
                    Err(e) => reply_err(&e),
                },
                "stop" => match sup.stop_service(sys, name, log) {
                    Ok(true) => DispatchOutcome::WaitStop {
                        service: String::from(name),
                        restart_seq: None,
                    },
                    Ok(false) => reply_ok(&[]),
                    Err(e) => reply_err(&e),
                },
                "restart" => match sup.restart_service(sys, name, log) {
                    Ok(Some(seq)) => DispatchOutcome::WaitStop {
                        service: String::from(name),
                        restart_seq: Some(seq),
                    },
                    Ok(None) => reply_ok(&[]),
                    Err(e) => reply_err(&e),
                },
                "enable" => match sup.enable_service(sys, name, log) {
                    Ok(()) => reply_ok(&[]),
                    Err(e) => reply_err(&e),
                },
                "disable" => match sup.disable_service(sys, name, log) {
                    Ok(()) => reply_ok(&[]),
                    Err(e) => reply_err(&e),
                },
                _ => reply_err("unknown command"),
            }
        }
        "poweroff" | "reboot" | "halt" => {
            if !is_authorized_admin(sys.root(), uid) {
                return reply_err("permission denied");
            }
            if arg.is_some() {
                return reply_err(&format!("{cmd} takes no arguments"));
            }
            let power = match cmd {
                "poweroff" => Power::Off,
                "reboot" => Power::Reboot,
                "halt" => Power::Halt,
                _ => unreachable!(),
            };
            log.info(
                sys.now_monotonic(),
                &format!("Accepted '{cmd}' request from uid {uid}"),
            );
            DispatchOutcome::Reply {
                bytes: b"ok\n".to_vec(),
                action: ControlAction::Power(power),
            }
        }
        _ => reply_err(&format!("unknown command '{cmd}'")),
    }
}

fn reply_ok(lines: &[String]) -> DispatchOutcome {
    let mut out = Vec::new();
    for line in lines {
        out.extend_from_slice(line.as_bytes());
        out.push(b'\n');
    }
    out.extend_from_slice(b"ok\n");
    DispatchOutcome::Reply {
        bytes: out,
        action: ControlAction::None,
    }
}

fn format_error(reason: &str) -> Vec<u8> {
    let clean: String = reason
        .chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    format!("error {clean}\n").into_bytes()
}

fn reply_err(reason: &str) -> DispatchOutcome {
    DispatchOutcome::Reply {
        bytes: format_error(reason),
        action: ControlAction::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::{SERVICES_DIR, ServiceState, test_lock};
    use crate::setup::SystemSettings;
    use crate::sys::mock::MockSystem;
    use fe_ulib::fs;
    use fe_ulib::process;
    use fe_ulib::thread;
    use fe_users::NewUser;

    fn send_client_command(socket: &str, cmd: &str) -> String {
        let mut stream = LocalStream::connect(socket).unwrap();
        stream.write_all(format!("{cmd}\n").as_bytes()).unwrap();
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(Errno::EINTR) => continue,
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn enforces_root_and_admin_authorization_for_mutating_commands() {
        let mut sys = MockSystem::new("ctrl_auth");
        let mut log = InitLog::new(false);
        fs::create_dir_all(&sys.resolve("/etc")).unwrap();
        fs::create_dir_all(&sys.resolve("/home")).unwrap();
        fs::create_dir_all(&sys.resolve(SERVICES_DIR)).unwrap();
        fs::write(
            &sys.resolve("/etc/services/netd.conf"),
            "exec = /bin/netd\nrestart = always\n",
        )
        .unwrap();

        let db = Database::at(sys.root());
        db.init().unwrap();
        let mut admin_req = NewUser::new("alice");
        admin_req.admin = true;
        admin_req.create_home = false;
        let alice = db.add_user(&admin_req).unwrap().user;

        let mut user_req = NewUser::new("bob");
        user_req.admin = false;
        user_req.create_home = false;
        let bob = db.add_user(&user_req).unwrap().user;

        let mut sup = Supervisor::new(&SystemSettings::default());
        sup.load_services(&sys, &mut log);
        sup.start_enabled(&mut sys, &mut log);

        // Non-admin user can list, status, and log.
        for ro in ["list", "status netd", "log netd"] {
            let res = dispatch_command(bob.uid, ro, &mut sup, &mut sys, &mut log);
            match res {
                DispatchOutcome::Reply { bytes, action } => {
                    assert_eq!(action, ControlAction::None);
                    let text = core::str::from_utf8(&bytes).unwrap();
                    assert!(text.ends_with("ok\n"), "{ro} got {text:?}");
                }
                _ => panic!("expected immediate reply for {ro}"),
            }
        }

        // Non-admin user is denied on mutating and power commands.
        for denied in [
            "start netd",
            "stop netd",
            "restart netd",
            "enable netd",
            "disable netd",
            "poweroff",
            "reboot",
            "halt",
        ] {
            let res = dispatch_command(bob.uid, denied, &mut sup, &mut sys, &mut log);
            match res {
                DispatchOutcome::Reply { bytes, action } => {
                    assert_eq!(action, ControlAction::None);
                    assert_eq!(
                        core::str::from_utf8(&bytes).unwrap(),
                        "error permission denied\n"
                    );
                }
                _ => panic!("expected refusal for {denied}"),
            }
        }

        // Admin user and root can mutate and trigger power actions.
        let res = dispatch_command(alice.uid, "disable netd", &mut sup, &mut sys, &mut log);
        assert!(matches!(res, DispatchOutcome::Reply { ref bytes, .. } if bytes == b"ok\n"));

        let res = dispatch_command(alice.uid, "reboot", &mut sup, &mut sys, &mut log);
        assert_eq!(
            res,
            DispatchOutcome::Reply {
                bytes: b"ok\n".to_vec(),
                action: ControlAction::Power(Power::Reboot),
            }
        );

        let res = dispatch_command(0, "poweroff", &mut sup, &mut sys, &mut log);
        assert_eq!(
            res,
            DispatchOutcome::Reply {
                bytes: b"ok\n".to_vec(),
                action: ControlAction::Power(Power::Off),
            }
        );
    }

    #[test]
    fn restart_reports_error_when_post_stop_spawn_fails() {
        let mut sys = MockSystem::new("ctrl_restart_fail");
        let mut log = InitLog::new(false);
        fs::create_dir_all(&sys.resolve("/etc")).unwrap();
        fs::create_dir_all(&sys.resolve("/home")).unwrap();
        fs::create_dir_all(&sys.resolve(SERVICES_DIR)).unwrap();
        fs::write(
            &sys.resolve("/etc/services/demo.conf"),
            "exec = /bin/demo\nrestart = on-failure\n",
        )
        .unwrap();
        let db = Database::at(sys.root());
        db.init().unwrap();
        let cur_uid = process::getuid();
        if cur_uid != 0 {
            let mut req = NewUser::new("tester");
            req.uid = Some(cur_uid);
            req.create_home = false;
            req.admin = true;
            db.add_user(&req).unwrap();
        }

        let mut sup = Supervisor::new(&SystemSettings::default());
        sup.load_services(&sys, &mut log);
        sup.start_enabled(&mut sys, &mut log);
        assert_eq!(sup.state("demo"), Some(ServiceState::Running));

        // Break subsequent spawns so restart's post-stop start fails.
        sys.fail_spawns
            .insert(String::from("/bin/demo"), Errno::ENOENT);

        let sock_name = format!("init-ctrl-restart-fail-{}", process::id());
        let mut server = ControlServer::bind(&sock_name).unwrap();
        let mut client = LocalStream::connect(&sock_name).unwrap();
        client.set_nonblocking(true).unwrap();
        client.write_all(b"restart demo\n").unwrap();

        let mut reply = Vec::new();
        let mut buf = [0u8; 512];
        for _ in 0..20 {
            let _ = server.serve(&mut sup, &mut sys, &mut log);
            sys.sleep(Duration::from_millis(50));
            sup.tick(&mut sys, &mut log);
            let _ = server.serve(&mut sup, &mut sys, &mut log);
            loop {
                match client.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => reply.extend_from_slice(&buf[..n]),
                    Err(Errno::EAGAIN | Errno::EINTR) => break,
                    Err(_) => break,
                }
            }
            if !reply.is_empty() {
                break;
            }
        }
        let text = String::from_utf8_lossy(&reply);
        assert!(
            text.starts_with("error "),
            "restart must return an error when respawn fails, got: {text:?}"
        );
        assert_eq!(sup.state("demo"), Some(ServiceState::Failed));
    }

    #[test]
    fn pauses_listener_poll_at_max_clients_without_spinning() {
        let mut sys = MockSystem::new("ctrl_max_clients");
        let mut log = InitLog::new(false);
        let mut sup = Supervisor::new(&SystemSettings::default());
        let sock_name = format!("init-ctrl-max-{}", process::id());
        let mut server = ControlServer::bind(&sock_name).unwrap();

        // Fill all 32 slots (24 non-root across 3 UIDs + 8 root) and queue a 33rd connection.
        for uid in [1000u32, 1001, 1002] {
            for _ in 0..MAX_CLIENTS_PER_UID {
                server.peer_uid_override.push_back(uid);
            }
        }
        for _ in 0..=(MAX_CLIENTS - MAX_NON_ROOT_CLIENTS) {
            server.peer_uid_override.push_back(0);
        }

        let mut conns = Vec::new();
        for _ in 0..=MAX_CLIENTS {
            let s = LocalStream::connect(&sock_name).unwrap();
            s.set_nonblocking(true).unwrap();
            conns.push(s);
        }

        let _ = server.serve(&mut sup, &mut sys, &mut log);
        assert_eq!(server.clients.len(), MAX_CLIENTS);

        // With 32 active clients and the 33rd queued on the listener, poll_fds must NOT
        // include the listener, and polling must sleep rather than immediately returning POLLIN.
        let mut fds = Vec::new();
        server.collect_poll_fds(&mut fds);
        let listener_fd = poll::pollfd(&server.listener, POLLIN).fd;
        assert!(
            !fds.iter().any(|p| p.fd == listener_fd),
            "listener must be omitted from poll set when at MAX_CLIENTS"
        );
        let ready = poll::poll(&mut fds, Some(Duration::from_millis(25))).unwrap();
        assert_eq!(
            ready, 0,
            "poll must not spin immediately while at MAX_CLIENTS with a 33rd connection pending"
        );

        // Closing one active client re-enables listener polling and serves the 33rd connection.
        drop(conns.remove(0));
        for _ in 0..20 {
            let _ = server.serve(&mut sup, &mut sys, &mut log);
            if server.clients.len() == MAX_CLIENTS {
                break;
            }
            let _ = poll::poll(&mut [], Some(Duration::from_millis(5)));
        }
        assert_eq!(server.clients.len(), MAX_CLIENTS);
        conns.last_mut().unwrap().write_all(b"list\n").unwrap();
        let mut buf = [0u8; 64];
        let mut n = 0;
        for _ in 0..50 {
            let _ = server.serve(&mut sup, &mut sys, &mut log);
            match conns.last_mut().unwrap().read(&mut buf) {
                Ok(read) if read > 0 => {
                    n = read;
                    break;
                }
                Ok(_) => {}
                Err(fe_ulib::Errno::EAGAIN) => {
                    let _ = poll::poll(&mut [], Some(Duration::from_millis(5)));
                }
                Err(e) => panic!("unexpected read error on 33rd connection: {e:?}"),
            }
        }
        assert_eq!(&buf[..n], b"ok\n");
    }

    #[test]
    fn enforces_per_uid_connection_cap_and_reserves_slots_for_root() {
        let mut sys = MockSystem::new("ctrl_uid_cap");
        let mut log = InitLog::new(false);
        let mut sup = Supervisor::new(&SystemSettings::default());
        let sock_name = format!("init-ctrl-uidcap-{}", process::id());
        let mut server = ControlServer::bind(&sock_name).unwrap();

        // Single non-root UID 1000 can open up to MAX_CLIENTS_PER_UID (8) connections; 9th is rejected.
        let mut u1000 = Vec::new();
        for _ in 0..=MAX_CLIENTS_PER_UID {
            server.peer_uid_override.push_back(1000);
            let s = LocalStream::connect(&sock_name).unwrap();
            s.set_nonblocking(true).unwrap();
            u1000.push(s);
        }
        let _ = server.serve(&mut sup, &mut sys, &mut log);
        assert_eq!(server.clients.len(), MAX_CLIENTS_PER_UID);

        let mut buf = [0u8; 128];
        let n = u1000.last_mut().unwrap().read(&mut buf).unwrap();
        let rejected_msg = String::from_utf8_lossy(&buf[..n]);
        assert!(
            rejected_msg.contains("error too many connections"),
            "9th connection from same non-root UID must be rejected, got: {rejected_msg:?}"
        );

        // Fill remaining non-root slots with UIDs 1001 and 1002 (total 24 = MAX_NON_ROOT_CLIENTS).
        let mut others = Vec::new();
        for uid in [1001u32, 1002] {
            for _ in 0..MAX_CLIENTS_PER_UID {
                server.peer_uid_override.push_back(uid);
                let s = LocalStream::connect(&sock_name).unwrap();
                s.set_nonblocking(true).unwrap();
                others.push(s);
            }
        }
        let _ = server.serve(&mut sup, &mut sys, &mut log);
        assert_eq!(server.clients.len(), MAX_NON_ROOT_CLIENTS);

        // Another non-root UID 1003 is rejected because the remaining 8 slots are reserved for root.
        server.peer_uid_override.push_back(1003);
        let mut u1003 = LocalStream::connect(&sock_name).unwrap();
        u1003.set_nonblocking(true).unwrap();
        let _ = server.serve(&mut sup, &mut sys, &mut log);
        let n = u1003.read(&mut buf).unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).contains("error too many connections"));

        // Root (UID 0) can still connect and execute commands without starvation.
        server.peer_uid_override.push_back(0);
        let mut root_conn = LocalStream::connect(&sock_name).unwrap();
        root_conn.write_all(b"list\n").unwrap();
        let _ = server.serve(&mut sup, &mut sys, &mut log);
        let n = root_conn.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"ok\n");
    }

    #[test]
    fn control_socket_end_to_end_with_real_process_and_sysutils_protocol() {
        let _guard = test_lock::RealProcGuard::acquire();
        let mut sys = MockSystem::new("ctrl_e2e").with_real_processes();
        let mut log = InitLog::new(false);
        fs::create_dir_all(&sys.resolve("/etc")).unwrap();
        fs::create_dir_all(&sys.resolve(SERVICES_DIR)).unwrap();
        // Register current host UID as an admin user in our test root so peer_uid authorizes
        // and the supervised worker spawns under the current UID/GID without requiring root.
        let cur_uid = process::getuid();
        let cur_gid = process::getgid();
        let db = Database::at(sys.root());
        db.init().unwrap();
        let svc_user = if cur_uid == 0 {
            "root"
        } else {
            let mut req = NewUser::new("tester");
            req.admin = true;
            req.uid = Some(cur_uid);
            req.create_home = false;
            db.add_user(&req).unwrap();
            if cur_gid != cur_uid {
                let passwd_path = sys.resolve("/etc/passwd");
                let content = fs::read_to_string(&passwd_path).unwrap();
                let fixed = content.replace(
                    &format!("tester:x:{cur_uid}:{cur_uid}:"),
                    &format!("tester:x:{cur_uid}:{cur_gid}:"),
                );
                fs::write(&passwd_path, fixed).unwrap();
            }
            "tester"
        };
        fs::write(
            &sys.resolve("/etc/services/worker.conf"),
            format!(
                "exec = /bin/sh -c \"echo worker-started; sleep 30\"\nuser = {svc_user}\nrestart = on-failure\n"
            ),
        )
        .unwrap();

        let mut sup = Supervisor::new(&SystemSettings::default());
        sup.load_services(&sys, &mut log);
        sup.start_enabled(&mut sys, &mut log);

        let sock_name = format!("init-test-ctrl-{}", process::id());
        let mut server = ControlServer::bind(&sock_name).unwrap();

        // Helper closure driving the server loop while a background thread sends a request.
        let run_round = |server: &mut ControlServer,
                         sup: &mut Supervisor,
                         sys: &mut MockSystem,
                         log: &mut InitLog,
                         cmd: &'static str|
         -> (String, ControlAction) {
            let sname = sock_name.clone();
            let handle = thread::spawn(move || send_client_command(&sname, cmd));
            let mut got_action = ControlAction::None;
            for _ in 0..200 {
                sup.tick(sys, log);
                let act = server.serve(sup, sys, log);
                if act != ControlAction::None {
                    got_action = act;
                }
                if handle.is_finished() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            (handle.join().unwrap(), got_action)
        };

        // 1. list matches `name state pid restarts uptime` + `ok`.
        let (list_resp, _) = run_round(&mut server, &mut sup, &mut sys, &mut log, "list");
        let lines: Vec<&str> = list_resp.lines().collect();
        assert_eq!(lines.last(), Some(&"ok"));
        let fields: Vec<&str> = lines[0].split_whitespace().collect();
        assert_eq!(fields.len(), 5, "unexpected list line: {}", lines[0]);
        assert_eq!(fields[0], "worker");
        assert_eq!(fields[1], "running");
        let first_pid: u32 = fields[2].parse().unwrap();
        assert!(first_pid > 0);

        // 2. restart waits for real process to stop and spawns a fresh PID.
        let (restart_resp, _) =
            run_round(&mut server, &mut sup, &mut sys, &mut log, "restart worker");
        assert_eq!(restart_resp, "ok\n");
        let second_pid = sup.pid("worker").unwrap();
        assert_ne!(first_pid, second_pid);

        // 3. stop waits for real process to exit.
        let (stop_resp, _) = run_round(&mut server, &mut sup, &mut sys, &mut log, "stop worker");
        assert_eq!(stop_resp, "ok\n");
        assert_eq!(sup.state("worker"), Some(ServiceState::Stopped));

        // 4. log returns captured output from the real helper process.
        let (log_resp, _) = run_round(&mut server, &mut sup, &mut sys, &mut log, "log worker");
        assert!(log_resp.contains("worker-started"), "log was: {log_resp:?}");
        assert!(log_resp.ends_with("ok\n"));

        // 5. halt triggers ControlAction::Power(Power::Halt) and replies ok.
        let (halt_resp, act) = run_round(&mut server, &mut sup, &mut sys, &mut log, "halt");
        assert_eq!(halt_resp, "ok\n");
        assert_eq!(act, ControlAction::Power(Power::Halt));
    }
}
