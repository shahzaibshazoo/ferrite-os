//! Pure-Rust RFC 4330 / RFC 5905 SNTPv4 client and clock adjustment engine.
//!
//! Queries multiple configured NTP servers, validates every reply as untrusted
//! network input (version, mode, stratum, Kiss-o'-Death, originate nonce,
//! root distance and sanity date bounds), selects the median or lowest-distance
//! sample, steps the clock immediately when off by more than the configured
//! threshold (default 1 second) and gently steps remaining small offsets
//! afterwards. Retries quickly at startup and polls hourly once synchronised.

use core::net::{Ipv4Addr, SocketAddrV4};

use fe_ulib::prelude::*;

use crate::config::{MAX_NTP_SERVERS, NtpSettings};
use crate::sys_if::NetSystem;

/// Standard SNTPv4 packet size in bytes.
pub const NTP_PACKET_LEN: usize = 48;
/// Maximum accepted NTP UDP payload size.
pub const MAX_NTP_LEN: usize = 1024;
/// Seconds between NTP epoch (1900-01-01) and Unix epoch (1970-01-01).
const NTP_UNIX_EPOCH_DELTA: i128 = 2_208_988_800;
const NS_PER_SEC: i128 = 1_000_000_000;
const NS_PER_SEC_U64: u64 = 1_000_000_000;
const NS_PER_MS: i128 = 1_000_000;

/// Lower sanity bound for wall clock time: 2025-01-01 00:00:00 UTC.
pub const MIN_VALID_UNIX_SECS: i64 = 1_735_689_600;
/// Upper sanity bound for wall clock time: 2100-01-01 00:00:00 UTC.
pub const MAX_VALID_UNIX_SECS: i64 = 4_102_444_800;

/// Maximum acceptable NTP root delay (1 second).
const MAX_ROOT_DELAY_NS: i128 = 1_000_000_000;
/// Maximum acceptable NTP root dispersion (1 second).
const MAX_ROOT_DISPERSION_NS: i128 = 1_000_000_000;
/// Maximum acceptable round-trip delay (2 seconds).
const MAX_RTT_NS: i128 = 2_000_000_000;
/// Smallest offset worth adjusting (10 ms deadband).
const DEADBAND_NS: i128 = 10 * NS_PER_MS;
/// Interval between gentle slew steps (2 seconds).
const SLEW_STEP_INTERVAL_NS: u64 = 2 * NS_PER_SEC_U64;
/// Per-round timeout waiting for NTP replies (3 seconds).
const ROUND_TIMEOUT_NS: u64 = 3 * NS_PER_SEC_U64;
/// Maximum concurrent queries issued in one SNTP round.
const MAX_QUERIES_PER_ROUND: usize = 3;

/// Convert a 64-bit NTP fixed-point timestamp into signed nanoseconds since
/// the Unix epoch (1970-01-01 UTC), handling the 2036 era rollover cleanly.
pub fn ntp_to_unix_ns(ntp: u64) -> i128 {
    let secs_raw = ntp >> 32;
    let frac = ntp & 0xFFFF_FFFF;
    // RFC 5905 era disambiguation: values with MSB 0 belong to era 1 (2036..2104),
    // values with MSB 1 belong to era 0 (1968..2036).
    let era_secs: i128 = if secs_raw < 0x8000_0000 {
        i128::from(secs_raw) + (1i128 << 32)
    } else {
        i128::from(secs_raw)
    };
    let unix_secs = era_secs - NTP_UNIX_EPOCH_DELTA;
    let subsec_ns = (i128::from(frac) * NS_PER_SEC) >> 32;
    unix_secs * NS_PER_SEC + subsec_ns
}

/// Convert signed Unix nanoseconds into a 64-bit NTP fixed-point timestamp.
pub fn unix_ns_to_ntp(unix_ns: i128) -> u64 {
    let unix_secs = unix_ns.div_euclid(NS_PER_SEC);
    let subsec_ns = unix_ns.rem_euclid(NS_PER_SEC);
    let ntp_secs = (unix_secs + NTP_UNIX_EPOCH_DELTA) as u32;
    let ntp_frac = (((subsec_ns << 32) + (NS_PER_SEC / 2)) / NS_PER_SEC) as u32;
    (u64::from(ntp_secs) << 32) | u64::from(ntp_frac)
}

/// Encode a 48-byte SNTPv4 client request carrying a random 64-bit transmit nonce.
pub fn encode_request(nonce: u64) -> [u8; NTP_PACKET_LEN] {
    let mut pkt = [0u8; NTP_PACKET_LEN];
    // LI = 0 (no warning), VN = 4, Mode = 3 (client).
    pkt[0] = (4 << 3) | 3;
    pkt[40..48].copy_from_slice(&nonce.to_be_bytes());
    pkt
}

/// Reason an untrusted NTP datagram was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NtpParseError {
    /// Packet shorter than 48 bytes or longer than 1024 bytes.
    BadLength,
    /// Version is neither 3 nor 4.
    BadVersion,
    /// Mode is not server (4).
    NotServerReply,
    /// Server reported alarm/unsynchronised leap indicator (`LI == 3`).
    Unsynchronized,
    /// Server sent a Kiss-o'-Death (`stratum == 0`) with its 4-byte ASCII code.
    KissOfDeath([u8; 4]),
    /// Stratum is out of range (`>= 16`).
    InvalidStratum,
    /// Root delay or root dispersion exceeds sanity bounds.
    ExcessiveRootDistance,
    /// Receive or transmit timestamp is zero or inverted.
    InvalidTimestamps,
    /// Server time falls outside the plausible Unix date window.
    ImplausibleDate,
}

/// Parsed and validated SNTPv4 server reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NtpReply {
    /// Leap indicator (`0..=2`).
    pub leap: u8,
    /// NTP version (`3` or `4`).
    pub version: u8,
    /// Server stratum (`1..=15`).
    pub stratum: u8,
    /// Root delay in nanoseconds.
    pub root_delay_ns: i128,
    /// Root dispersion in nanoseconds.
    pub root_dispersion_ns: i128,
    /// 4-byte reference identifier.
    pub ref_id: [u8; 4],
    /// Raw 64-bit originate timestamp echoed by the server.
    pub origin_ts: u64,
    /// Server receive timestamp in Unix nanoseconds.
    pub recv_unix_ns: i128,
    /// Server transmit timestamp in Unix nanoseconds.
    pub xmit_unix_ns: i128,
}

fn ntp_short_to_ns_signed(raw: i32) -> i128 {
    // 16-bit integer seconds + 16-bit fractional seconds.
    (i128::from(raw) * NS_PER_SEC) >> 16
}

fn ntp_short_to_ns_unsigned(raw: u32) -> i128 {
    (i128::from(raw) * NS_PER_SEC) >> 16
}

impl NtpReply {
    /// Parse and strictly validate an untrusted NTP server reply.
    pub fn parse(buf: &[u8]) -> Result<Self, NtpParseError> {
        if buf.len() < NTP_PACKET_LEN || buf.len() > MAX_NTP_LEN {
            return Err(NtpParseError::BadLength);
        }
        let li = (buf[0] >> 6) & 0x03;
        let version = (buf[0] >> 3) & 0x07;
        let mode = buf[0] & 0x07;
        if version != 3 && version != 4 {
            return Err(NtpParseError::BadVersion);
        }
        if mode != 4 {
            return Err(NtpParseError::NotServerReply);
        }

        let stratum = buf[1];
        let ref_id = [buf[12], buf[13], buf[14], buf[15]];
        if stratum == 0 {
            return Err(NtpParseError::KissOfDeath(ref_id));
        }
        if stratum >= 16 {
            return Err(NtpParseError::InvalidStratum);
        }
        if li == 3 {
            return Err(NtpParseError::Unsynchronized);
        }

        let root_delay_raw = i32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let root_disp_raw = u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]);
        let root_delay_ns = ntp_short_to_ns_signed(root_delay_raw);
        let root_dispersion_ns = ntp_short_to_ns_unsigned(root_disp_raw);
        if root_delay_ns < 0
            || root_delay_ns > MAX_ROOT_DELAY_NS
            || root_dispersion_ns > MAX_ROOT_DISPERSION_NS
        {
            return Err(NtpParseError::ExcessiveRootDistance);
        }

        let origin_ts = u64::from_be_bytes([
            buf[24], buf[25], buf[26], buf[27], buf[28], buf[29], buf[30], buf[31],
        ]);
        let recv_raw = u64::from_be_bytes([
            buf[32], buf[33], buf[34], buf[35], buf[36], buf[37], buf[38], buf[39],
        ]);
        let xmit_raw = u64::from_be_bytes([
            buf[40], buf[41], buf[42], buf[43], buf[44], buf[45], buf[46], buf[47],
        ]);
        if recv_raw == 0 || xmit_raw == 0 {
            return Err(NtpParseError::InvalidTimestamps);
        }

        let recv_unix_ns = ntp_to_unix_ns(recv_raw);
        let xmit_unix_ns = ntp_to_unix_ns(xmit_raw);
        let server_proc = xmit_unix_ns - recv_unix_ns;
        if !(0..=5 * NS_PER_SEC).contains(&server_proc) {
            return Err(NtpParseError::InvalidTimestamps);
        }

        let xmit_secs = xmit_unix_ns.div_euclid(NS_PER_SEC);
        if xmit_secs < i128::from(MIN_VALID_UNIX_SECS)
            || xmit_secs > i128::from(MAX_VALID_UNIX_SECS)
        {
            return Err(NtpParseError::ImplausibleDate);
        }

        Ok(Self {
            leap: li,
            version,
            stratum,
            root_delay_ns,
            root_dispersion_ns,
            ref_id,
            origin_ts,
            recv_unix_ns,
            xmit_unix_ns,
        })
    }
}

/// Validated time offset measurement from a single NTP server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NtpSample {
    /// Server socket address.
    pub server: SocketAddrV4,
    /// Server stratum.
    pub stratum: u8,
    /// Measured network round-trip delay in nanoseconds.
    pub delay_ns: i128,
    /// Clock offset to add to local wall time (nanoseconds).
    pub offset_ns: i128,
    /// Combined root distance metric for sample ranking.
    pub root_distance_ns: i128,
    /// Local monotonic timestamp when the reply arrived.
    pub received_mono_ns: u64,
}

/// In-flight NTP query awaiting a matching reply.
#[derive(Clone, Debug)]
struct PendingQuery {
    server_idx: usize,
    dest: SocketAddrV4,
    nonce: u64,
    sent_mono_ns: u64,
    sent_real_ns: i128,
}

/// Per-server health state.
#[derive(Clone, Debug)]
struct ServerState {
    host: String,
    denied: bool,
    rate_limited_until_ns: u64,
}

/// Summary of SNTP synchronisation status for reporting over IPC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SntpStatus {
    /// Whether SNTP is enabled.
    pub enabled: bool,
    /// True once at least one valid synchronisation has completed.
    pub synced: bool,
    /// Last server address that produced an accepted offset.
    pub last_server: Option<Ipv4Addr>,
    /// Last accepted server stratum.
    pub last_stratum: u8,
    /// Last measured clock offset in milliseconds.
    pub last_offset_ms: i64,
    /// Last measured round-trip delay in milliseconds.
    pub last_delay_ms: i64,
    /// Remaining gentle slew offset in milliseconds.
    pub pending_slew_ms: i64,
    /// Total completed clock adjustments (steps + gentle steps).
    pub adjustments: u64,
    /// Count of rejected/malformed replies.
    pub rejected_replies: u64,
    /// Consecutive failed rounds.
    pub consecutive_failures: u32,
}

/// Outbound UDP datagram requested by [`SntpClient`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SntpSend {
    /// Destination NTP server address and port.
    pub dest: SocketAddrV4,
    /// 48-byte NTPv4 request payload.
    pub payload: [u8; NTP_PACKET_LEN],
}

/// How the clock was adjusted after a sample was accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockAction {
    /// Clock stepped directly because offset exceeded threshold or first sync.
    Stepped {
        /// Applied offset in milliseconds.
        offset_ms: i64,
    },
    /// Clock nudged gently toward target time.
    Slewed {
        /// Step applied in this tick in milliseconds.
        step_ms: i64,
        /// Remaining offset in milliseconds.
        remaining_ms: i64,
    },
    /// Offset was within deadband, no write needed.
    InSync,
}

/// SNTP client state machine supporting multi-server selection and gentle stepping.
#[derive(Clone, Debug)]
pub struct SntpClient {
    settings: NtpSettings,
    servers: Vec<ServerState>,
    dhcp_servers: Vec<Ipv4Addr>,
    cursor: usize,
    pending: Vec<PendingQuery>,
    round_samples: Vec<NtpSample>,
    round_deadline_ns: Option<u64>,
    next_poll_ns: u64,
    next_slew_ns: Option<u64>,
    pending_slew_ns: i128,
    synced: bool,
    last_server: Option<Ipv4Addr>,
    last_stratum: u8,
    last_offset_ns: i128,
    last_delay_ns: i128,
    adjustments: u64,
    rejected_replies: u64,
    consecutive_failures: u32,
    last_clock_save_ns: u64,
}

impl SntpClient {
    /// Create a new SNTP client scheduled to probe soon after startup.
    pub fn new(settings: NtpSettings, now_ns: u64) -> Self {
        let servers = settings
            .servers
            .iter()
            .take(MAX_NTP_SERVERS)
            .map(|host| ServerState {
                host: host.clone(),
                denied: false,
                rate_limited_until_ns: 0,
            })
            .collect();
        Self {
            next_poll_ns: now_ns,
            settings,
            servers,
            dhcp_servers: Vec::new(),
            cursor: 0,
            pending: Vec::new(),
            round_samples: Vec::new(),
            round_deadline_ns: None,
            next_slew_ns: None,
            pending_slew_ns: 0,
            synced: false,
            last_server: None,
            last_stratum: 0,
            last_offset_ns: 0,
            last_delay_ns: 0,
            adjustments: 0,
            rejected_replies: 0,
            consecutive_failures: 0,
            last_clock_save_ns: 0,
        }
    }

    /// Update configuration after a reload.
    pub fn update_settings(&mut self, settings: NtpSettings, now_ns: u64) {
        self.servers = settings
            .servers
            .iter()
            .take(MAX_NTP_SERVERS)
            .map(|host| ServerState {
                host: host.clone(),
                denied: false,
                rate_limited_until_ns: 0,
            })
            .collect();
        self.settings = settings;
        self.cursor = 0;
        self.pending.clear();
        self.round_samples.clear();
        self.round_deadline_ns = None;
        if !self.synced {
            self.next_poll_ns = now_ns;
        }
    }

    /// Supply extra NTP server IPv4 addresses learned from DHCP option 42.
    pub fn set_dhcp_servers(&mut self, servers: Vec<Ipv4Addr>) {
        self.dhcp_servers = servers.into_iter().take(4).collect();
    }

    /// Notify that network connectivity came up: retry quickly if unsynced.
    pub fn on_link_up(&mut self, now_ns: u64) {
        if !self.settings.enabled {
            return;
        }
        if !self.synced {
            self.consecutive_failures = 0;
            self.next_poll_ns = now_ns.saturating_add(NS_PER_SEC_U64);
        }
    }

    /// Request an immediate sync round on the next tick.
    pub fn force_sync_now(&mut self, now_ns: u64) {
        if !self.settings.enabled {
            return;
        }
        self.pending.clear();
        self.round_samples.clear();
        self.round_deadline_ns = None;
        self.next_poll_ns = now_ns;
    }

    /// Snapshot of current synchronisation state.
    pub fn status(&self) -> SntpStatus {
        SntpStatus {
            enabled: self.settings.enabled,
            synced: self.synced,
            last_server: self.last_server,
            last_stratum: self.last_stratum,
            last_offset_ms: (self.last_offset_ns / NS_PER_MS) as i64,
            last_delay_ms: (self.last_delay_ns / NS_PER_MS) as i64,
            pending_slew_ms: (self.pending_slew_ns / NS_PER_MS) as i64,
            adjustments: self.adjustments,
            rejected_replies: self.rejected_replies,
            consecutive_failures: self.consecutive_failures,
        }
    }

    /// Earliest monotonic timestamp (ns) when [`Self::tick`] needs to run next.
    pub fn next_deadline_ns(&self) -> Option<u64> {
        if !self.settings.enabled {
            return None;
        }
        let mut earliest = self.next_poll_ns;
        if let Some(d) = self.round_deadline_ns {
            earliest = earliest.min(d);
        }
        if let Some(s) = self.next_slew_ns {
            earliest = earliest.min(s);
        }
        Some(earliest)
    }

    /// Advance timers: apply gentle slew steps, finalize expired query rounds,
    /// or start a new query round when due.
    pub fn tick(
        &mut self,
        sys: &mut impl NetSystem,
        has_network: bool,
    ) -> (Vec<SntpSend>, Option<ClockAction>) {
        if !self.settings.enabled {
            return (Vec::new(), None);
        }

        let now_ns = sys.monotonic_ns();
        let mut clock_action = None;

        // 1. Apply scheduled gentle slew step if due.
        if let Some(slew_at) = self.next_slew_ns
            && now_ns >= slew_at
        {
            clock_action = self.apply_slew_step(sys, now_ns);
        }

        // 2. Finalize an active round if its timeout elapsed.
        if let Some(deadline) = self.round_deadline_ns
            && now_ns >= deadline
        {
            let action = self.finish_round(sys, now_ns);
            if action.is_some() {
                clock_action = action;
            }
        }

        // 3. Start a new round if idle and poll timer is due.
        let mut sends = Vec::new();
        if self.round_deadline_ns.is_none() && now_ns >= self.next_poll_ns {
            if !has_network {
                self.next_poll_ns = self.compute_backoff_deadline(now_ns);
                return (sends, clock_action);
            }
            sends = self.start_round(sys, now_ns);
            if sends.is_empty() {
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                self.next_poll_ns = self.compute_backoff_deadline(now_ns);
            } else {
                self.round_deadline_ns = Some(now_ns.saturating_add(ROUND_TIMEOUT_NS));
            }
        }

        (sends, clock_action)
    }

    /// Process an incoming UDP datagram on the SNTP socket.
    pub fn handle_reply(
        &mut self,
        from: SocketAddrV4,
        buf: &[u8],
        sys: &mut impl NetSystem,
    ) -> Option<ClockAction> {
        let now_mono = sys.monotonic_ns();
        let reply = match NtpReply::parse(buf) {
            Ok(r) => r,
            Err(NtpParseError::KissOfDeath(code)) => {
                self.rejected_replies = self.rejected_replies.saturating_add(1);
                if let Some(pos) = self.pending.iter().position(|q| q.dest == from) {
                    let q = self.pending.remove(pos);
                    if let Some(srv) = self.servers.get_mut(q.server_idx) {
                        if &code == b"DENY" || &code == b"RSTR" {
                            srv.denied = true;
                        } else if &code == b"RATE" {
                            srv.rate_limited_until_ns =
                                now_mono.saturating_add(3600 * NS_PER_SEC_U64);
                        }
                    }
                }
                if self.pending.is_empty() && self.round_deadline_ns.is_some() {
                    return self.finish_round(sys, now_mono);
                }
                return None;
            }
            Err(_) => {
                self.rejected_replies = self.rejected_replies.saturating_add(1);
                return None;
            }
        };

        // Match reply against an in-flight query by both peer address and exact 64-bit nonce.
        let Some(pos) = self
            .pending
            .iter()
            .position(|q| q.dest == from && q.nonce == reply.origin_ts)
        else {
            self.rejected_replies = self.rejected_replies.saturating_add(1);
            return None;
        };
        let query = self.pending.remove(pos);

        let dt_ns = i128::from(now_mono.saturating_sub(query.sent_mono_ns));
        let t1 = query.sent_real_ns;
        let t2 = reply.recv_unix_ns;
        let t3 = reply.xmit_unix_ns;
        let t4 = t1 + dt_ns;
        let delay_ns = (t4 - t1) - (t3 - t2);
        if !(0..=MAX_RTT_NS).contains(&delay_ns) {
            self.rejected_replies = self.rejected_replies.saturating_add(1);
            if self.pending.is_empty() && self.round_deadline_ns.is_some() {
                return self.finish_round(sys, now_mono);
            }
            return None;
        }

        let offset_ns = ((t2 - t1) + (t3 - t4)) / 2;
        let root_distance_ns = reply.root_dispersion_ns + (reply.root_delay_ns + delay_ns) / 2;

        self.round_samples.push(NtpSample {
            server: from,
            stratum: reply.stratum,
            delay_ns,
            offset_ns,
            root_distance_ns,
            received_mono_ns: now_mono,
        });

        if self.pending.is_empty() {
            return self.finish_round(sys, now_mono);
        }
        None
    }

    fn start_round(&mut self, sys: &mut impl NetSystem, now_ns: u64) -> Vec<SntpSend> {
        self.pending.clear();
        self.round_samples.clear();

        let mut targets: Vec<(usize, Ipv4Addr)> = Vec::new();
        let total = self.servers.len();
        for offset in 0..total {
            if targets.len() >= MAX_QUERIES_PER_ROUND {
                break;
            }
            let idx = (self.cursor + offset) % total;
            let srv = &self.servers[idx];
            if srv.denied || now_ns < srv.rate_limited_until_ns {
                continue;
            }
            if let Ok(ips) = sys.lookup_host(&srv.host)
                && let Some(&ip) = ips.first()
                && !targets.iter().any(|(_, existing)| *existing == ip)
            {
                targets.push((idx, ip));
            }
        }
        if total > 0 {
            self.cursor = (self.cursor + 1) % total;
        }

        // Supplement with DHCP option 42 NTP servers if configured servers resolved fewer targets.
        for &ip in &self.dhcp_servers {
            if targets.len() >= MAX_QUERIES_PER_ROUND {
                break;
            }
            if !targets.iter().any(|(_, existing)| *existing == ip) {
                targets.push((usize::MAX, ip));
            }
        }

        let mut sends = Vec::new();
        let real_now = i128::from(sys.realtime_ns());
        for (server_idx, ip) in targets {
            let mut nonce = sys.random_u64();
            if nonce == 0 {
                nonce = 0x517C_C1B7_2722_0A95;
            }
            let dest = SocketAddrV4::new(ip, self.settings.port);
            let payload = encode_request(nonce);
            self.pending.push(PendingQuery {
                server_idx,
                dest,
                nonce,
                sent_mono_ns: now_ns,
                sent_real_ns: real_now,
            });
            sends.push(SntpSend { dest, payload });
        }
        sends
    }

    fn finish_round(&mut self, sys: &mut impl NetSystem, now_ns: u64) -> Option<ClockAction> {
        self.pending.clear();
        self.round_deadline_ns = None;

        let Some(chosen) = select_best_sample(&self.round_samples) else {
            self.round_samples.clear();
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
            self.next_poll_ns = self.compute_backoff_deadline(now_ns);
            return None;
        };
        self.round_samples.clear();

        self.consecutive_failures = 0;
        self.last_server = Some(*chosen.server.ip());
        self.last_stratum = chosen.stratum;
        self.last_offset_ns = chosen.offset_ns;
        self.last_delay_ns = chosen.delay_ns;

        let threshold_ns = i128::from(self.settings.step_threshold_ms) * NS_PER_MS;
        let abs_offset = chosen.offset_ns.abs();

        let action = if !self.synced || abs_offset > threshold_ns {
            let cur_real = i128::from(sys.realtime_ns());
            let target = cur_real + chosen.offset_ns;
            if let Ok(target_i64) = i64::try_from(target)
                && is_plausible_unix_ns(target_i64)
            {
                let _ = sys.set_realtime_ns(target_i64);
                self.save_clock(sys, target_i64, now_ns);
                self.adjustments = self.adjustments.saturating_add(1);
            }
            self.synced = true;
            self.pending_slew_ns = 0;
            self.next_slew_ns = None;
            ClockAction::Stepped {
                offset_ms: (chosen.offset_ns / NS_PER_MS) as i64,
            }
        } else if abs_offset > DEADBAND_NS {
            self.synced = true;
            self.pending_slew_ns = chosen.offset_ns;
            self.apply_slew_step(sys, now_ns)
                .unwrap_or(ClockAction::InSync)
        } else {
            self.synced = true;
            self.pending_slew_ns = 0;
            self.next_slew_ns = None;
            let cur_real = sys.realtime_ns();
            if is_plausible_unix_ns(cur_real)
                && now_ns.saturating_sub(self.last_clock_save_ns) >= 3600 * NS_PER_SEC_U64
            {
                self.save_clock(sys, cur_real, now_ns);
            }
            ClockAction::InSync
        };

        self.next_poll_ns = now_ns.saturating_add(
            self.settings
                .poll_interval_secs
                .saturating_mul(NS_PER_SEC_U64),
        );
        Some(action)
    }

    fn apply_slew_step(&mut self, sys: &mut impl NetSystem, now_ns: u64) -> Option<ClockAction> {
        if self.pending_slew_ns.abs() <= DEADBAND_NS {
            self.pending_slew_ns = 0;
            self.next_slew_ns = None;
            return None;
        }
        let max_step = i128::from(self.settings.max_slew_step_ms) * NS_PER_MS;
        let step = self.pending_slew_ns.clamp(-max_step, max_step);
        let cur_real = i128::from(sys.realtime_ns());
        let target = cur_real + step;
        if let Ok(target_i64) = i64::try_from(target)
            && is_plausible_unix_ns(target_i64)
        {
            let _ = sys.set_realtime_ns(target_i64);
            self.adjustments = self.adjustments.saturating_add(1);
        }
        self.pending_slew_ns -= step;
        if self.pending_slew_ns.abs() > DEADBAND_NS {
            self.next_slew_ns = Some(now_ns.saturating_add(SLEW_STEP_INTERVAL_NS));
        } else {
            self.pending_slew_ns = 0;
            self.next_slew_ns = None;
            let cur_real = sys.realtime_ns();
            if is_plausible_unix_ns(cur_real) {
                self.save_clock(sys, cur_real, now_ns);
            }
        }
        Some(ClockAction::Slewed {
            step_ms: (step / NS_PER_MS) as i64,
            remaining_ms: (self.pending_slew_ns / NS_PER_MS) as i64,
        })
    }

    fn save_clock(&mut self, sys: &mut impl NetSystem, unix_ns: i64, now_mono_ns: u64) {
        let secs = unix_ns.div_euclid(1_000_000_000);
        let payload = format!("{secs}\n");
        if sys
            .write_atomic(&self.settings.clock_file, payload.as_bytes())
            .is_ok()
        {
            self.last_clock_save_ns = now_mono_ns;
        }
    }

    fn compute_backoff_deadline(&self, now_ns: u64) -> u64 {
        let shift = self.consecutive_failures.min(8);
        let base = if self.synced {
            60u64
        } else {
            self.settings.initial_retry_secs
        };
        let delay_secs = base
            .saturating_mul(1u64 << shift)
            .min(self.settings.poll_interval_secs);
        now_ns.saturating_add(delay_secs.saturating_mul(NS_PER_SEC_U64))
    }
}

/// Select the best NTP sample from a round: median offset when 3 or more
/// servers answer (rejecting a single falseticker), otherwise lowest root distance.
pub fn select_best_sample(samples: &[NtpSample]) -> Option<NtpSample> {
    if samples.is_empty() {
        return None;
    }
    if samples.len() >= 3 {
        let mut by_offset: Vec<&NtpSample> = samples.iter().collect();
        by_offset.sort_by_key(|s| s.offset_ns);
        return Some(by_offset[by_offset.len() / 2].clone());
    }
    samples
        .iter()
        .min_by_key(|s| (s.root_distance_ns, s.delay_ns, s.stratum))
        .cloned()
}

fn is_plausible_unix_ns(unix_ns: i64) -> bool {
    let secs = unix_ns.div_euclid(1_000_000_000);
    (MIN_VALID_UNIX_SECS..=MAX_VALID_UNIX_SECS).contains(&secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::NetdConfig;
    use crate::sys_if::mock::MockSystem;

    fn make_ntp_reply(
        origin_ts: u64,
        recv_unix_ns: i128,
        xmit_unix_ns: i128,
        stratum: u8,
        li: u8,
    ) -> [u8; NTP_PACKET_LEN] {
        let mut pkt = [0u8; NTP_PACKET_LEN];
        pkt[0] = (li << 6) | (4 << 3) | 4;
        pkt[1] = stratum;
        pkt[4..8].copy_from_slice(&0x0000_0400u32.to_be_bytes()); // ~15 ms root delay
        pkt[8..12].copy_from_slice(&0x0000_0800u32.to_be_bytes()); // ~31 ms root disp
        pkt[12..16].copy_from_slice(b"GPS\0");
        pkt[24..32].copy_from_slice(&origin_ts.to_be_bytes());
        pkt[32..40].copy_from_slice(&unix_ns_to_ntp(recv_unix_ns).to_be_bytes());
        pkt[40..48].copy_from_slice(&unix_ns_to_ntp(xmit_unix_ns).to_be_bytes());
        pkt
    }

    #[test]
    fn ntp_timestamp_roundtrip_before_and_after_2036() {
        // 2026-12-28 12:34:56.250 UTC (era 0).
        let t2026: i128 = 1_798_461_296 * NS_PER_SEC + 250_000_000;
        let rt2026 = ntp_to_unix_ns(unix_ns_to_ntp(t2026));
        assert!((rt2026 - t2026).abs() <= 2);

        // 2040-06-15 00:00:00.750 UTC (era 1, after 2036 rollover).
        let t2040: i128 = 2_223_331_200 * NS_PER_SEC + 750_000_000;
        let rt2040 = ntp_to_unix_ns(unix_ns_to_ntp(t2040));
        assert!((rt2040 - t2040).abs() <= 2);
    }

    #[test]
    fn rejects_hostile_truncated_kod_and_implausible_ntp_packets() {
        assert_eq!(NtpReply::parse(&[0u8; 47]), Err(NtpParseError::BadLength));
        assert_eq!(
            NtpReply::parse(&vec![0u8; MAX_NTP_LEN + 1]),
            Err(NtpParseError::BadLength)
        );

        let now = 1_798_461_296 * NS_PER_SEC;
        let valid = make_ntp_reply(0xCAFE, now, now + NS_PER_MS, 2, 0);
        assert!(NtpReply::parse(&valid).is_ok());

        // Mode 3 (client) rejected.
        let mut bad_mode = valid;
        bad_mode[0] = (4 << 3) | 3;
        assert_eq!(
            NtpReply::parse(&bad_mode),
            Err(NtpParseError::NotServerReply)
        );

        // LI = 3 (unsynchronized) rejected.
        let unsync = make_ntp_reply(0xCAFE, now, now + NS_PER_MS, 2, 3);
        assert_eq!(NtpReply::parse(&unsync), Err(NtpParseError::Unsynchronized));

        // Stratum 0 Kiss-o'-Death.
        let mut kod = valid;
        kod[1] = 0;
        kod[12..16].copy_from_slice(b"RATE");
        assert_eq!(
            NtpReply::parse(&kod),
            Err(NtpParseError::KissOfDeath(*b"RATE"))
        );

        // Date in 1990 rejected.
        let old = make_ntp_reply(
            0xCAFE,
            631_152_000 * NS_PER_SEC,
            631_152_000 * NS_PER_SEC,
            2,
            0,
        );
        assert_eq!(NtpReply::parse(&old), Err(NtpParseError::ImplausibleDate));

        // Server transmit before receive rejected.
        let inverted = make_ntp_reply(0xCAFE, now + 10 * NS_PER_MS, now, 2, 0);
        assert_eq!(
            NtpReply::parse(&inverted),
            Err(NtpParseError::InvalidTimestamps)
        );
    }

    #[test]
    fn steps_on_large_offset_then_slews_gently_on_small_drift() {
        let mut cfg = NetdConfig::default().ntp;
        cfg.servers = vec![
            String::from("192.0.2.101"),
            String::from("192.0.2.102"),
            String::from("192.0.2.103"),
        ];
        cfg.step_threshold_ms = 1000;
        cfg.max_slew_step_ms = 50;

        let mut sys = MockSystem::default();
        // Local clock starts 10 seconds behind true time.
        let true_t0 = 1_798_461_296 * NS_PER_SEC;
        sys.real_ns = (true_t0 - 10 * NS_PER_SEC) as i64;

        let mut client = SntpClient::new(cfg, sys.monotonic_ns());
        let (sends, _) = client.tick(&mut sys, true);
        assert_eq!(sends.len(), 3);

        // Advance monotonic clock by 20 ms RTT. Server 3 is a falseticker (+500s),
        // servers 1 and 2 agree on +10s offset. Median filter must pick +10s!
        sys.advance_ns(20_000_000);
        let offsets = [
            10 * NS_PER_SEC,
            10 * NS_PER_SEC + 4 * NS_PER_MS,
            500 * NS_PER_SEC,
        ];
        let mut final_action = None;
        for (send, off) in sends.iter().zip(offsets) {
            let nonce = u64::from_be_bytes(send.payload[40..48].try_into().unwrap());
            let srv_t = (sys.real_ns as i128) - 10 * NS_PER_MS + off;
            let reply = make_ntp_reply(nonce, srv_t, srv_t + 2 * NS_PER_MS, 2, 0);
            if let Some(act) = client.handle_reply(send.dest, &reply, &mut sys) {
                final_action = Some(act);
            }
        }
        assert!(matches!(
            final_action,
            Some(ClockAction::Stepped { offset_ms }) if (9990..=10010).contains(&offset_ms)
        ));
        assert!(client.status().synced);
        assert_eq!(sys.clock_sets.len(), 1);
        assert!(sys.files.contains_key("/var/lib/clock"));

        // Now simulate a small 120 ms drift after an hour: must slew in <= 50 ms steps!
        sys.advance_secs(3600);
        let (sends, _) = client.tick(&mut sys, true);
        assert_eq!(sends.len(), 3);
        sys.advance_ns(10_000_000);
        let mut slew_action = None;
        for send in &sends {
            let nonce = u64::from_be_bytes(send.payload[40..48].try_into().unwrap());
            let srv_t = (sys.real_ns as i128) - 5 * NS_PER_MS + 120 * NS_PER_MS;
            let reply = make_ntp_reply(nonce, srv_t, srv_t + NS_PER_MS, 2, 0);
            if let Some(act) = client.handle_reply(send.dest, &reply, &mut sys) {
                slew_action = Some(act);
            }
        }
        assert!(matches!(
            slew_action,
            Some(ClockAction::Slewed { step_ms: 50, remaining_ms }) if (60..=80).contains(&remaining_ms)
        ));

        // Two more gentle slew ticks finish the 120 ms correction smoothly.
        sys.advance_secs(2);
        let (_, act2) = client.tick(&mut sys, true);
        assert!(matches!(
            act2,
            Some(ClockAction::Slewed { step_ms: 50, .. })
        ));
        sys.advance_secs(2);
        let (_, act3) = client.tick(&mut sys, true);
        assert!(matches!(
            act3,
            Some(ClockAction::Slewed {
                remaining_ms: 0,
                ..
            })
        ));
        assert_eq!(client.status().pending_slew_ms, 0);
    }

    #[test]
    fn rejects_spoofed_nonce_and_backs_off_on_failures() {
        let mut cfg = NetdConfig::default().ntp;
        cfg.servers = vec![String::from("192.0.2.101")];
        cfg.initial_retry_secs = 5;

        let mut sys = MockSystem::default();
        let mut client = SntpClient::new(cfg, sys.monotonic_ns());
        let (sends, _) = client.tick(&mut sys, true);
        assert_eq!(sends.len(), 1);

        // Forged reply with wrong originate nonce must be dropped.
        let now = sys.real_ns as i128;
        let forged = make_ntp_reply(0xBAD_0000, now, now + NS_PER_MS, 2, 0);
        assert_eq!(client.handle_reply(sends[0].dest, &forged, &mut sys), None);
        assert_eq!(client.status().rejected_replies, 1);
        assert!(!client.status().synced);
        assert!(sys.clock_sets.is_empty());

        // Round times out without reply -> schedules retry with backoff (no busy spinning).
        sys.advance_secs(4);
        let (sends2, _) = client.tick(&mut sys, true);
        assert!(sends2.is_empty());
        assert_eq!(client.status().consecutive_failures, 1);
        let d1 = client.next_deadline_ns().unwrap();
        assert!(d1 >= sys.monotonic_ns() + 10 * NS_PER_SEC_U64);
    }
}
