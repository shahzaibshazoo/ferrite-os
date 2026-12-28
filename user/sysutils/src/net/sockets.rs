//! `netstat` and `ss`: active and listening sockets.

use fe_ulib::abi::net::{AF_LOCAL, SOCK_DGRAM, SOCK_PING, SOCK_STREAM};
use fe_ulib::collections::BTreeMap;
use fe_ulib::net::{self, Ipv4Addr, SockAddr, SocketInfo, TcpState};
use fe_ulib::prelude::*;
use fe_util::args::Command;

use crate::common::{self, Table};
use crate::proc;

/// Protocol filter and display options shared by `netstat` and `ss`.
#[derive(Clone, Copy, Debug)]
struct Filter {
    tcp: bool,
    udp: bool,
    raw: bool,
    listening: bool,
    all: bool,
    programs: bool,
    no_header: bool,
}

impl Filter {
    fn want_kind(self, kind: u32) -> bool {
        if !self.tcp && !self.udp && !self.raw {
            return true;
        }
        (self.tcp && kind == SOCK_STREAM)
            || (self.udp && kind == SOCK_DGRAM)
            || (self.raw && kind == SOCK_PING)
    }

    fn want_socket(self, sock: &SocketInfo) -> bool {
        if !self.want_kind(sock.kind) {
            return false;
        }
        if self.all {
            return true;
        }
        let is_listen = match sock.kind {
            SOCK_STREAM => sock.state == TcpState::Listen,
            SOCK_DGRAM | SOCK_PING => sock.remote.port == 0 && sock.remote.ip == [0; 4],
            _ => false,
        };
        if self.listening {
            is_listen
        } else {
            !is_listen
        }
    }
}

fn format_endpoint(addr: &SockAddr, is_remote: bool) -> String {
    if addr.family as u32 == AF_LOCAL {
        let name = common::sanitize(addr.local_name());
        return if name.is_empty() {
            "*".into()
        } else {
            format!("local:{name}")
        };
    }
    let ip = Ipv4Addr::from(addr.ip);
    if addr.port == 0 {
        if is_remote && ip.is_unspecified() {
            "0.0.0.0:*".into()
        } else {
            format!("{ip}:*")
        }
    } else {
        format!("{ip}:{}", addr.port)
    }
}

fn netstat_proto(kind: u32) -> &'static str {
    match kind {
        SOCK_STREAM => "tcp",
        SOCK_DGRAM => "udp",
        SOCK_PING => "icmp",
        _ => "other",
    }
}

fn netstat_state(sock: &SocketInfo) -> &'static str {
    if sock.kind != SOCK_STREAM {
        return "";
    }
    match sock.state {
        TcpState::Closed => "CLOSE",
        TcpState::Listen => "LISTEN",
        TcpState::SynSent => "SYN_SENT",
        TcpState::SynReceived => "SYN_RECV",
        TcpState::Established => "ESTABLISHED",
        TcpState::FinWait1 => "FIN_WAIT1",
        TcpState::FinWait2 => "FIN_WAIT2",
        TcpState::CloseWait => "CLOSE_WAIT",
        TcpState::Closing => "CLOSING",
        TcpState::LastAck => "LAST_ACK",
        TcpState::TimeWait => "TIME_WAIT",
    }
}

fn ss_state(sock: &SocketInfo) -> &'static str {
    if sock.kind != SOCK_STREAM {
        return if sock.remote.port == 0 && sock.remote.ip == [0; 4] {
            "UNCONN"
        } else {
            "ESTAB"
        };
    }
    match sock.state {
        TcpState::Closed => "CLOSE",
        TcpState::Listen => "LISTEN",
        TcpState::SynSent => "SYN-SENT",
        TcpState::SynReceived => "SYN-RECV",
        TcpState::Established => "ESTAB",
        TcpState::FinWait1 => "FIN-WAIT-1",
        TcpState::FinWait2 => "FIN-WAIT-2",
        TcpState::CloseWait => "CLOSE-WAIT",
        TcpState::Closing => "CLOSING",
        TcpState::LastAck => "LAST-ACK",
        TcpState::TimeWait => "TIME-WAIT",
    }
}

fn process_names() -> BTreeMap<i32, String> {
    let mut map = BTreeMap::new();
    if let Ok(procs) = proc::list() {
        for p in procs {
            map.insert(p.pid, p.name);
        }
    }
    map
}

fn netstat_table(
    sockets: &[SocketInfo],
    filter: Filter,
    names: &BTreeMap<i32, String>,
) -> Vec<String> {
    let mut table = if filter.programs {
        Table::new(&[false, false, false, false, false])
    } else {
        Table::new(&[false, false, false, false])
    };
    if !filter.no_header {
        if filter.programs {
            table.row([
                "Proto",
                "Local Address",
                "Foreign Address",
                "State",
                "PID/Program",
            ]);
        } else {
            table.row(["Proto", "Local Address", "Foreign Address", "State"]);
        }
    }
    for sock in sockets.iter().filter(|s| filter.want_socket(s)) {
        let proto = netstat_proto(sock.kind);
        let local = format_endpoint(&sock.local, false);
        let remote = format_endpoint(&sock.remote, true);
        let state = netstat_state(sock);
        if filter.programs {
            let owner = if sock.pid <= 0 {
                "-".into()
            } else if let Some(name) = names.get(&sock.pid) {
                format!("{}/{name}", sock.pid)
            } else {
                sock.pid.to_string()
            };
            table.row([proto, &local, &remote, state, &owner]);
        } else {
            table.row([proto, &local, &remote, state]);
        }
    }
    table.lines()
}

fn ss_table(sockets: &[SocketInfo], filter: Filter, names: &BTreeMap<i32, String>) -> Vec<String> {
    let mut table = if filter.programs {
        Table::new(&[false, false, false, false, false])
    } else {
        Table::new(&[false, false, false, false])
    };
    if !filter.no_header {
        if filter.programs {
            table.row([
                "Netid",
                "State",
                "Local Address:Port",
                "Peer Address:Port",
                "Process",
            ]);
        } else {
            table.row(["Netid", "State", "Local Address:Port", "Peer Address:Port"]);
        }
    }
    for sock in sockets.iter().filter(|s| filter.want_socket(s)) {
        let proto = netstat_proto(sock.kind);
        let state = ss_state(sock);
        let local = format_endpoint(&sock.local, false);
        let remote = format_endpoint(&sock.remote, true);
        if filter.programs {
            let owner = if sock.pid <= 0 {
                String::new()
            } else if let Some(name) = names.get(&sock.pid) {
                format!("users:((\"{name}\",pid={}))", sock.pid)
            } else {
                format!("pid={}", sock.pid)
            };
            table.row([proto, state, &local, &remote, &owner]);
        } else {
            table.row([proto, state, &local, &remote]);
        }
    }
    table.lines()
}

pub fn netstat(args: &[String]) -> i32 {
    let command = Command::new("netstat")
        .about("Show open network sockets.")
        .flag('t', "tcp", "TCP sockets")
        .flag('u', "udp", "UDP sockets")
        .flag('w', "raw", "ICMP ping sockets")
        .flag('l', "listening", "Only listening sockets")
        .flag('a', "all", "Both listening and connected sockets")
        .flag('p', "programs", "Show the owning process")
        .flag('n', "numeric", "Show numeric addresses and ports");
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let filter = Filter {
        tcp: m.flag("tcp"),
        udp: m.flag("udp"),
        raw: m.flag("raw"),
        listening: m.flag("listening"),
        all: m.flag("all"),
        programs: m.flag("programs"),
        no_header: false,
    };
    let sockets = match net::socket_list() {
        Ok(list) => list,
        Err(e) => return common::fail("netstat", "cannot list sockets", e),
    };
    let names = if filter.programs {
        process_names()
    } else {
        BTreeMap::new()
    };
    for line in netstat_table(&sockets, filter, &names) {
        println!("{line}");
    }
    0
}

pub fn ss(args: &[String]) -> i32 {
    let command = Command::new("ss")
        .about("Show socket state and endpoints.")
        .flag('t', "tcp", "TCP sockets")
        .flag('u', "udp", "UDP sockets")
        .flag('w', "raw", "ICMP ping sockets")
        .flag('l', "listening", "Only listening sockets")
        .flag('a', "all", "Both listening and connected sockets")
        .flag('p', "processes", "Show the owning process")
        .flag('n', "numeric", "Show numeric addresses and ports")
        .flag('H', "no-header", "Omit the header line");
    let m = match common::parse(&command, args) {
        Ok(m) => m,
        Err(code) => return code,
    };
    let filter = Filter {
        tcp: m.flag("tcp"),
        udp: m.flag("udp"),
        raw: m.flag("raw"),
        listening: m.flag("listening"),
        all: m.flag("all"),
        programs: m.flag("processes"),
        no_header: m.flag("no-header"),
    };
    let sockets = match net::socket_list() {
        Ok(list) => list,
        Err(e) => return common::fail("ss", "cannot list sockets", e),
    };
    let names = if filter.programs {
        process_names()
    } else {
        BTreeMap::new()
    };
    for line in ss_table(&sockets, filter, &names) {
        println!("{line}");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_ulib::net::TcpListener;

    fn sample_sockets() -> Vec<SocketInfo> {
        vec![
            SocketInfo {
                local: SockAddr::inet([0, 0, 0, 0], 22),
                remote: SockAddr::inet([0, 0, 0, 0], 0),
                kind: SOCK_STREAM,
                pid: 42,
                state: TcpState::Listen,
                _pad: [0; 7],
            },
            SocketInfo {
                local: SockAddr::inet([127, 0, 0, 1], 8080),
                remote: SockAddr::inet([127, 0, 0, 1], 51234),
                kind: SOCK_STREAM,
                pid: 99,
                state: TcpState::Established,
                _pad: [0; 7],
            },
            SocketInfo {
                local: SockAddr::inet([0, 0, 0, 0], 5353),
                remote: SockAddr::inet([0, 0, 0, 0], 0),
                kind: SOCK_DGRAM,
                pid: 7,
                state: TcpState::Closed,
                _pad: [0; 7],
            },
        ]
    }

    #[test]
    fn netstat_tulpn_and_ss_filter_properly() {
        let socks = sample_sockets();
        let mut names = BTreeMap::new();
        names.insert(42, "sshd".into());
        names.insert(7, "mdns".into());
        let filter = Filter {
            tcp: true,
            udp: true,
            raw: false,
            listening: true,
            all: false,
            programs: true,
            no_header: false,
        };
        let lines = netstat_table(&socks, filter, &names);
        assert_eq!(lines.len(), 3);
        assert!(
            lines[1].contains("0.0.0.0:22")
                && lines[1].contains("LISTEN")
                && lines[1].contains("42/sshd")
        );
        assert!(lines[2].contains("0.0.0.0:5353") && lines[2].contains("7/mdns"));

        let ss_lines = ss_table(
            &socks,
            Filter {
                no_header: true,
                ..filter
            },
            &names,
        );
        assert_eq!(ss_lines.len(), 2);
        assert!(ss_lines[0].contains("LISTEN") && ss_lines[0].contains("pid=42"));
        assert!(ss_lines[1].contains("UNCONN") && ss_lines[1].contains("pid=7"));
    }

    #[test]
    fn lists_real_local_listener() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let list = net::socket_list().unwrap();
        let filter = Filter {
            tcp: true,
            udp: false,
            raw: false,
            listening: true,
            all: false,
            programs: false,
            no_header: false,
        };
        let rendered = netstat_table(&list, filter, &BTreeMap::new()).join("\n");
        assert!(rendered.contains(&format!("127.0.0.1:{port}")));
        assert_eq!(netstat(&["-tulpn".into()]), 0);
        assert_eq!(ss(&["-tuln".into()]), 0);
    }
}
