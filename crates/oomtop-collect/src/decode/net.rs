//! Pure decoders for the socket sources (`macos.net`, `linux.net`) → [`oomtop_core::net::Net`]
//! (sockets only; listeners, links and findings are computed later by `oomtop_core::net::analyze`, after
//! attribution). Compiled on every OS so fixtures replay anywhere.
//!
//! Linux table formats (kernel `Documentation/networking/proc_net_tcp.rst`, `man 5 proc`):
//! - `/proc/net/{tcp,udp}`: `sl local_address rem_address st tx_queue:rx_queue tr:tm->when retrnsmt uid
//!   timeout inode …`; addresses are `%08X:%04X` — the 32-bit address word printed in the *host's* byte
//!   order, the port in host order. IPv6 (`tcp6`, `udp6`): four such words, `%08X%08X%08X%08X`.
//!   States (`include/net/tcp_states.h`): 01 ESTABLISHED, 02 SYN_SENT, 03 SYN_RECV, 04 FIN_WAIT1,
//!   05 FIN_WAIT2, 06 TIME_WAIT, 07 CLOSE, 08 CLOSE_WAIT, 09 LAST_ACK, 0A LISTEN, 0B CLOSING,
//!   0C NEW_SYN_RECV. UDP uses 07 for unconnected and 01 for connected sockets.
//! - `/proc/net/unix`: `Num RefCount Protocol Flags Type St Inode Path`; `Flags` bit 16
//!   (`__SO_ACCEPTCON`) = listening, `St` 03 = connected; abstract names start with `@`. Peers are not in
//!   procfs (that needs `sock_diag` netlink), so unix links are Linux-unavailable.

use super::PartialSnapshot;
use crate::raw::{LinuxNetRaw, MacNetRaw, MacSocketRaw, RawPayload, RawSample};
use oomtop_core::net::{classify_ip, Endpoint, Family, Net, NetGap, Peer, Proto, SockState, Socket};
use oomtop_core::{ProcId, Quality, SourceStatus};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub const MAC_SOURCE: &str = "proc_pidfdinfo(PROC_PIDFDSOCKETINFO)";
pub const LINUX_SOURCE: &str = "/proc/<pid>/fd + /proc/net/{tcp,tcp6,udp,udp6,unix}";

// <sys/socket.h>, <sys/proc_info.h> (macOS values; decoded on any OS).
const MAC_AF_UNIX: i32 = 1;
const MAC_AF_INET: i32 = 2;
const MAC_AF_INET6: i32 = 30;
const MAC_SOCK_DGRAM: i32 = 2;
const SOCKINFO_IN: i32 = 1;
const SOCKINFO_TCP: i32 = 2;
const SOCKINFO_UN: i32 = 3;
const SO_ACCEPTCONN: i32 = 0x2;
const INI_IPV6: u8 = 0x2;

fn mac_tcp_state(s: i32) -> SockState {
    match s {
        0 => SockState::Closed,
        1 => SockState::Listen,
        2 | 3 => SockState::Opening,
        4 => SockState::Established,
        5..=10 => SockState::Closing,
        _ => SockState::Unknown,
    }
}

fn endpoint(addr: &str, port: u16) -> Option<(Endpoint, Family)> {
    let ip: IpAddr = addr.parse().ok()?;
    let fam = match ip {
        IpAddr::V4(_) => Family::Ipv4,
        IpAddr::V6(v) if v.to_ipv4_mapped().is_some() => Family::Ipv4,
        IpAddr::V6(_) => Family::Ipv6,
    };
    let text = match ip {
        IpAddr::V6(v) => v
            .to_ipv4_mapped()
            .map(|m| m.to_string())
            .unwrap_or_else(|| v.to_string()),
        IpAddr::V4(v) => v.to_string(),
    };
    Some((
        Endpoint {
            addr: text,
            port,
            class: classify_ip(ip),
        },
        fam,
    ))
}

fn peer(addr: &str, port: u16) -> Option<Peer> {
    let ip: IpAddr = addr.parse().ok()?;
    if ip.is_unspecified() && port == 0 {
        return None;
    }
    Some(Peer {
        port,
        class: classify_ip(ip),
    })
}

/// One macOS socket record → [`Socket`] (None for kinds that are not IP/unix: kernel control, ndrv, …).
pub fn mac_socket(owner: ProcId, r: &MacSocketRaw, stale: bool) -> Option<Socket> {
    let mut sk = Socket {
        owner,
        handle: (r.pcb != 0).then_some(r.pcb),
        stale,
        ..Default::default()
    };
    match (r.family, r.kind) {
        (MAC_AF_INET | MAC_AF_INET6, SOCKINFO_TCP | SOCKINFO_IN) => {
            sk.proto = if r.kind == SOCKINFO_TCP {
                Proto::Tcp
            } else if r.sock_type == MAC_SOCK_DGRAM {
                Proto::Udp
            } else {
                return None;
            };
            let (local, fam) = endpoint(&r.laddr, r.lport)?;
            sk.family = if r.vflag & INI_IPV6 != 0 && r.family == MAC_AF_INET6 {
                fam
            } else {
                Family::Ipv4
            };
            sk.local = Some(local);
            sk.remote = peer(&r.faddr, r.fport).filter(|p| p.port != 0);
            sk.state = match sk.proto {
                Proto::Tcp => mac_tcp_state(r.tcp_state.unwrap_or(-1)),
                _ if sk.remote.is_some() => SockState::Connected,
                _ => SockState::Bound,
            };
        }
        (MAC_AF_UNIX, SOCKINFO_UN) => {
            sk.proto = Proto::Unix;
            sk.family = Family::Unix;
            sk.path = r.unix_path.clone().filter(|p| !p.is_empty());
            sk.peer_path = r.unix_peer_path.clone().filter(|p| !p.is_empty());
            sk.peer_handle = (r.unix_conn_pcb != 0).then_some(r.unix_conn_pcb);
            sk.state = if r.options & SO_ACCEPTCONN != 0 {
                SockState::Listen
            } else if r.unix_conn_pcb != 0 {
                SockState::Connected
            } else {
                SockState::Bound
            };
        }
        _ => return None,
    }
    Some(sk)
}

fn status_for(truncated: bool, read: usize, total: usize, gaps: usize) -> (SourceStatus, Quality) {
    if truncated {
        (
            SourceStatus::Partial(format!(
                "{read} of {total} processes read this sample within the time budget; the rest carry their \
                 previous read (rotating)"
            )),
            Quality::Estimate,
        )
    } else if total > 0 && gaps >= total {
        (
            SourceStatus::Unavailable("no process's sockets were readable".into()),
            Quality::Unavailable("no process's sockets were readable".into()),
        )
    } else {
        (SourceStatus::Available, Quality::Exact)
    }
}

fn finish(source: &str, mut net: Net, status: SourceStatus) -> PartialSnapshot {
    net.collected = true;
    let mut st = BTreeMap::new();
    st.insert(source.to_string(), status);
    PartialSnapshot {
        net: Some(net),
        status: st,
        ..Default::default()
    }
}

/// `macos.net` → sockets.
pub fn decode_mac(source: &str, raw: &MacNetRaw, taken_at_ms: u64) -> PartialSnapshot {
    let mut net = Net {
        source: MAC_SOURCE.into(),
        unix_peers: true,
        other_users: raw.other_users,
        ..Default::default()
    };
    let mut fresh = 0usize;
    for p in &raw.procs {
        let owner = ProcId::new(p.pid, p.start_tvsec * 1000 + p.start_tvusec / 1000);
        if let Some(e) = &p.error {
            net.gaps.push(NetGap {
                pid: p.pid,
                reason: e.clone(),
            });
            continue;
        }
        let stale = p.read_ms + 1 < taken_at_ms && raw.truncated;
        if !stale {
            fresh += 1;
        }
        net.sockets
            .extend(p.sockets.iter().filter_map(|r| mac_socket(owner, r, stale)));
    }
    let (status, q) = status_for(raw.truncated, fresh, raw.procs.len(), net.gaps.len());
    net.quality = q;
    finish(source, net, status)
}

// ---------------------------------------------------------------------------------------------------------
// Linux
// ---------------------------------------------------------------------------------------------------------

/// One row of `/proc/net/{tcp,tcp6,udp,udp6}`.
#[derive(Debug, Clone, PartialEq)]
pub struct InetRow {
    pub local: (IpAddr, u16),
    pub remote: (IpAddr, u16),
    pub state: u8,
    pub uid: u32,
    pub inode: u64,
}

fn hex_word(s: &str, big_endian: bool) -> Option<[u8; 4]> {
    let w = u32::from_str_radix(s, 16).ok()?;
    Some(if big_endian {
        w.to_be_bytes()
    } else {
        w.to_le_bytes()
    })
}

/// `0100007F:0CEA` → (127.0.0.1, 3306) on a little-endian recorder; IPv6 takes 32 hex digits.
pub fn parse_hex_addr(s: &str, big_endian: bool) -> Option<(IpAddr, u16)> {
    let (a, p) = s.split_once(':')?;
    let port = u16::from_str_radix(p, 16).ok()?;
    let ip = match a.len() {
        8 => IpAddr::V4(Ipv4Addr::from(hex_word(a, big_endian)?)),
        32 => {
            let mut b = [0u8; 16];
            for i in 0..4 {
                b[i * 4..i * 4 + 4].copy_from_slice(&hex_word(a.get(i * 8..i * 8 + 8)?, big_endian)?);
            }
            IpAddr::V6(Ipv6Addr::from(b))
        }
        _ => return None,
    };
    Some((ip, port))
}

/// Parses `/proc/net/{tcp,tcp6,udp,udp6}`. Malformed lines are skipped.
pub fn parse_inet_table(text: &str, big_endian: bool) -> Vec<InetRow> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 10 {
                return None;
            }
            Some(InetRow {
                local: parse_hex_addr(f[1], big_endian)?,
                remote: parse_hex_addr(f[2], big_endian)?,
                state: u8::from_str_radix(f[3], 16).ok()?,
                uid: f[7].parse().ok()?,
                inode: f[9].parse().ok()?,
            })
        })
        .collect()
}

/// One row of `/proc/net/unix`.
#[derive(Debug, Clone, PartialEq)]
pub struct UnixRow {
    pub flags: u32,
    pub sock_type: u16,
    pub st: u8,
    pub inode: u64,
    pub path: Option<String>,
}

/// `__SO_ACCEPTCON` in `/proc/net/unix` Flags.
pub const UNIX_ACCEPTCON: u32 = 1 << 16;

pub fn parse_unix_table(text: &str) -> Vec<UnixRow> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            // Seven fixed fields, then the path (which may contain spaces) or nothing.
            let mut rest = l.trim_start();
            let mut head: Vec<&str> = Vec::with_capacity(7);
            for _ in 0..7 {
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                if end == 0 {
                    return None;
                }
                head.push(&rest[..end]);
                rest = rest[end..].trim_start();
            }
            let path = rest.trim_end();
            Some(UnixRow {
                flags: u32::from_str_radix(head[3], 16).ok()?,
                sock_type: u16::from_str_radix(head[4], 16).ok()?,
                st: u8::from_str_radix(head[5], 16).ok()?,
                inode: head[6].parse().ok()?,
                path: (!path.is_empty()).then(|| path.to_string()),
            })
        })
        .collect()
}

fn linux_tcp_state(st: u8) -> SockState {
    match st {
        0x01 => SockState::Established,
        0x02 | 0x03 | 0x0C => SockState::Opening,
        0x04 | 0x05 | 0x06 | 0x08 | 0x09 | 0x0B => SockState::Closing,
        0x07 => SockState::Closed,
        0x0A => SockState::Listen,
        _ => SockState::Unknown,
    }
}

fn inet_socket(owner: ProcId, row: &InetRow, proto: Proto, stale: bool) -> Option<Socket> {
    let (local, family) = endpoint(&row.local.0.to_string(), row.local.1)?;
    let remote = peer(&row.remote.0.to_string(), row.remote.1).filter(|p| p.port != 0);
    let state = match proto {
        Proto::Tcp => linux_tcp_state(row.state),
        _ if remote.is_some() => SockState::Connected,
        _ => SockState::Bound,
    };
    Some(Socket {
        owner,
        proto,
        family,
        state,
        local: Some(local),
        remote,
        handle: Some(row.inode),
        stale,
        ..Default::default()
    })
}

/// `linux.net` → sockets: every table row whose inode one of the read processes holds.
pub fn decode_linux(source: &str, raw: &LinuxNetRaw, taken_at_ms: u64) -> PartialSnapshot {
    let mut net = Net {
        source: LINUX_SOURCE.into(),
        unix_peers: false,
        ..Default::default()
    };
    if raw.tables.is_empty() {
        let reason = raw
            .missing
            .values()
            .next()
            .cloned()
            .unwrap_or_else(|| "no /proc/net tables".into());
        let mut st = BTreeMap::new();
        st.insert(source.to_string(), SourceStatus::Unavailable(reason.clone()));
        net.quality = Quality::Unavailable(reason.into());
        return PartialSnapshot {
            net: Some(Net {
                collected: true,
                ..net
            }),
            status: st,
            ..Default::default()
        };
    }
    let clk = raw.clk_tck.max(1);
    // inode → owners (a socket can be shared by several processes)
    let mut owners: HashMap<u64, Vec<(ProcId, bool)>> = HashMap::new();
    let mut fresh = 0usize;
    for p in &raw.procs {
        if let Some(e) = &p.error {
            if e.contains("permission") {
                net.other_users += 1;
            } else {
                net.gaps.push(NetGap {
                    pid: p.pid,
                    reason: e.clone(),
                });
            }
            continue;
        }
        let start = raw
            .btime_s
            .map(|b| crate::decode::linux::start_time_ms(b, p.start_ticks, clk))
            .unwrap_or(0);
        let id = ProcId::new(p.pid, start);
        let stale = raw.truncated && p.read_ms + 1 < taken_at_ms;
        if !stale {
            fresh += 1;
        }
        for i in &p.inodes {
            owners.entry(*i).or_default().push((id, stale));
        }
    }
    for (name, proto) in [
        ("tcp", Proto::Tcp),
        ("tcp6", Proto::Tcp),
        ("udp", Proto::Udp),
        ("udp6", Proto::Udp),
    ] {
        let Some(text) = raw.tables.get(name) else {
            continue;
        };
        for row in parse_inet_table(text, raw.big_endian) {
            if row.inode == 0 {
                continue; // TIME_WAIT and friends: no owner
            }
            if let Some(os) = owners.get(&row.inode) {
                for (id, stale) in os {
                    net.sockets.extend(inet_socket(*id, &row, proto, *stale));
                }
            }
        }
    }
    if let Some(text) = raw.tables.get("unix") {
        for row in parse_unix_table(text) {
            let Some(os) = owners.get(&row.inode) else {
                continue;
            };
            for (id, stale) in os {
                net.sockets.push(Socket {
                    owner: *id,
                    proto: Proto::Unix,
                    family: Family::Unix,
                    state: if row.flags & UNIX_ACCEPTCON != 0 {
                        SockState::Listen
                    } else if row.st == 3 {
                        SockState::Connected
                    } else {
                        SockState::Bound
                    },
                    path: row.path.clone(),
                    handle: Some(row.inode),
                    stale: *stale,
                    ..Default::default()
                });
            }
        }
    }
    let readable = raw.procs.len().saturating_sub(net.other_users as usize);
    let (status, q) = status_for(raw.truncated, fresh, readable, net.gaps.len());
    let status = match (status, raw.missing.is_empty()) {
        (SourceStatus::Available, false) => SourceStatus::Partial(format!(
            "not readable: {}",
            raw.missing
                .iter()
                .map(|(k, v)| format!("/proc/net/{k} ({v})"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
        (s, _) => s,
    };
    net.quality = q;
    finish(source, net, status)
}

/// Decodes either socket payload; `None` for other payloads.
pub fn decode(raw: &RawSample) -> Option<PartialSnapshot> {
    match &raw.payload {
        RawPayload::MacNet(m) => Some(decode_mac(&raw.source, m, raw.taken_at_ms)),
        RawPayload::LinuxNet(l) => Some(decode_linux(&raw.source, l, raw.taken_at_ms)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------------------
// Fixture redaction (tools/capture)
// ---------------------------------------------------------------------------------------------------------

/// Replaces foreign addresses in a recorded socket sample by documentation addresses of the same class
/// (public → 203.0.113.1 / 2001:db8::1, private → 10.0.0.1 / fd00::1; loopback, wildcard and link-local
/// are kept), so fixtures never carry who this machine talked to. Ports are kept.
pub fn redact_raw(raw: &mut RawSample) {
    use oomtop_core::net::AddrClass;
    let swap = |ip: IpAddr| -> IpAddr {
        match (classify_ip(ip), ip) {
            (AddrClass::Public | AddrClass::Multicast | AddrClass::Unknown, IpAddr::V4(_)) => {
                IpAddr::V4(Ipv4Addr::new(203, 0, 113, 1))
            }
            (AddrClass::Public | AddrClass::Multicast | AddrClass::Unknown, IpAddr::V6(v)) => {
                if v.to_ipv4_mapped().is_some() {
                    IpAddr::V6(Ipv4Addr::new(203, 0, 113, 1).to_ipv6_mapped())
                } else {
                    IpAddr::V6("2001:db8::1".parse().expect("literal"))
                }
            }
            (AddrClass::Private, IpAddr::V4(_)) => IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            (AddrClass::Private, IpAddr::V6(v)) => {
                if v.to_ipv4_mapped().is_some() {
                    IpAddr::V6(Ipv4Addr::new(10, 0, 0, 1).to_ipv6_mapped())
                } else {
                    IpAddr::V6("fd00::1".parse().expect("literal"))
                }
            }
            _ => ip,
        }
    };
    match &mut raw.payload {
        RawPayload::MacNet(m) => {
            for p in &mut m.procs {
                for s in &mut p.sockets {
                    if let Ok(ip) = s.faddr.parse::<IpAddr>() {
                        s.faddr = swap(ip).to_string();
                    }
                }
            }
        }
        RawPayload::WindowsNet(w) => {
            for s in &mut w.sockets {
                if let Ok(ip) = s.faddr.parse::<IpAddr>() {
                    s.faddr = swap(ip).to_string();
                }
            }
        }
        RawPayload::LinuxNet(l) => {
            let be = l.big_endian;
            for (name, text) in l.tables.iter_mut() {
                if name == "unix" {
                    continue;
                }
                let mut out = String::with_capacity(text.len());
                for (i, line) in text.lines().enumerate() {
                    let f: Vec<&str> = line.split_whitespace().collect();
                    if i == 0 || f.len() < 3 {
                        out.push_str(line);
                        out.push('\n');
                        continue;
                    }
                    let rem = f[2];
                    let new = parse_hex_addr(rem, be).map(|(ip, port)| format_hex_addr(swap(ip), port, be));
                    match new {
                        Some(n) => out.push_str(&line.replacen(rem, &n, 1)),
                        None => out.push_str(line),
                    }
                    out.push('\n');
                }
                *text = out;
            }
        }
        _ => {}
    }
}

/// Inverse of [`parse_hex_addr`] (for redaction and test vectors).
pub fn format_hex_addr(ip: IpAddr, port: u16, big_endian: bool) -> String {
    let word = |b: &[u8]| {
        let a = [b[0], b[1], b[2], b[3]];
        if big_endian {
            u32::from_be_bytes(a)
        } else {
            u32::from_le_bytes(a)
        }
    };
    match ip {
        IpAddr::V4(v) => format!("{:08X}:{port:04X}", word(&v.octets())),
        IpAddr::V6(v) => {
            let o = v.octets();
            format!(
                "{:08X}{:08X}{:08X}{:08X}:{port:04X}",
                word(&o[0..4]),
                word(&o[4..8]),
                word(&o[8..12]),
                word(&o[12..16])
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::{LinuxProcSocketsRaw, MacProcSocketsRaw};

    #[test]
    fn hex_addresses_round_trip_little_endian() {
        // Documentation example: 0100007F:0CEA = 127.0.0.1:3306 on x86 / aarch64.
        assert_eq!(
            parse_hex_addr("0100007F:0CEA", false),
            Some(("127.0.0.1".parse().unwrap(), 3306))
        );
        assert_eq!(
            parse_hex_addr("00000000000000000000000001000000:1F90", false),
            Some(("::1".parse().unwrap(), 8080))
        );
        assert_eq!(
            parse_hex_addr("0000000000000000FFFF00000100007F:0016", false),
            Some(("::ffff:127.0.0.1".parse().unwrap(), 22))
        );
        for ip in ["10.1.2.3", "::1", "2001:db8::42", "::ffff:192.168.1.9"] {
            let ip: IpAddr = ip.parse().unwrap();
            for be in [false, true] {
                assert_eq!(parse_hex_addr(&format_hex_addr(ip, 443, be), be), Some((ip, 443)));
            }
        }
        assert_eq!(parse_hex_addr("zz:00", false), None);
    }

    const TCP: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:2CAA 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1001 1 0000000000000000 100 0 0 10 0
   1: 00000000:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1002 1 0000000000000000 100 0 0 10 0
   2: 0100007F:2CAA 0100007F:D431 01 00000000:00000000 00:00000000 00000000  1000        0 1003 1 0000000000000000 20 4 30 10 -1
   3: 0100007F:D431 0100007F:2CAA 01 00000000:00000000 00:00000000 00000000  1000        0 1004 1 0000000000000000 20 4 30 10 -1
   4: 0100007F:D432 0100007F:2CAB 06 00000000:00000000 03:00000F1C 00000000     0        0 0 3 0000000000000000
   5: 0A00020F:C350 08080808:01BB 01 00000000:00000000 00:00000000 00000000  1000        0 1005 1 0000000000000000 20 4 30 10 -1
";
    const TCP6: &str = "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000000000000000000000000000:2BCB 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 2001 1 0000000000000000 100 0 0 10 0
";
    const UDP: &str = "   sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops
  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1000        0 3001 2 0000000000000000 0
";
    const UNIX: &str = "Num       RefCount Protocol Flags    Type St Inode Path
0000000000000000: 00000002 00000000 00010000 0001 01 4001 /run/user/1000/app.sock
0000000000000000: 00000003 00000000 00000000 0001 03 4002
0000000000000000: 00000002 00000000 00010000 0001 01 4003 @abstract name
";

    fn linux_raw() -> LinuxNetRaw {
        let mut tables = BTreeMap::new();
        tables.insert("tcp".into(), TCP.into());
        tables.insert("tcp6".into(), TCP6.into());
        tables.insert("udp".into(), UDP.into());
        tables.insert("unix".into(), UNIX.into());
        LinuxNetRaw {
            tables,
            procs: vec![
                LinuxProcSocketsRaw {
                    pid: 100,
                    start_ticks: 500,
                    read_ms: 10_000,
                    inodes: vec![1001, 1003, 2001, 3001, 4001],
                    error: None,
                },
                LinuxProcSocketsRaw {
                    pid: 200,
                    start_ticks: 900,
                    read_ms: 10_000,
                    inodes: vec![1002, 1004, 1005, 4002, 4003],
                    error: None,
                },
                LinuxProcSocketsRaw {
                    pid: 300,
                    error: Some("other network namespace (net:[4026532000])".into()),
                    ..Default::default()
                },
                LinuxProcSocketsRaw {
                    pid: 1,
                    error: Some("permission denied".into()),
                    ..Default::default()
                },
            ],
            btime_s: Some(1_700_000_000),
            clk_tck: 100,
            big_endian: false,
            procs_total: 4,
            truncated: false,
            missing: BTreeMap::new(),
        }
    }

    #[test]
    fn linux_tables_join_on_inodes() {
        let part = decode_linux("linux.net", &linux_raw(), 10_000);
        assert_eq!(part.status.get("linux.net"), Some(&SourceStatus::Available));
        let net = part.net.unwrap();
        assert!(net.collected && !net.unix_peers);
        assert_eq!(net.quality, Quality::Exact);
        assert_eq!(net.other_users, 1);
        assert_eq!(net.gaps.len(), 1);
        assert!(net.gaps[0].reason.contains("network namespace"));
        let p100 = ProcId::new(100, 1_700_000_000_000 + 5_000);
        let of = |pid: u32| net.sockets.iter().filter(move |s| s.owner.pid == pid);
        let listen: Vec<_> = of(100).filter(|s| s.state == SockState::Listen).collect();
        assert_eq!(
            listen.len(),
            3,
            "tcp 127.0.0.1:11434, tcp6 :::11211, unix app.sock"
        );
        let l = listen
            .iter()
            .find(|s| s.proto == Proto::Tcp && s.family == Family::Ipv4)
            .unwrap();
        assert_eq!(l.owner, p100);
        let le = l.local.as_ref().unwrap();
        assert_eq!((le.addr.as_str(), le.port), ("127.0.0.1", 11434));
        assert_eq!(le.class, oomtop_core::net::AddrClass::Loopback);
        let v6 = listen.iter().find(|s| s.family == Family::Ipv6).unwrap();
        assert_eq!(v6.local.as_ref().unwrap().class, oomtop_core::net::AddrClass::Any);
        // UDP 0.0.0.0:5353 bound
        let udp = of(100).find(|s| s.proto == Proto::Udp).unwrap();
        assert_eq!(udp.state, SockState::Bound);
        assert_eq!(udp.local.as_ref().unwrap().port, 5353);
        // the client side of the loopback pair and a public connection, address dropped (class only)
        let public = of(200).find(|s| s.remote.is_some_and(|r| r.port == 443)).unwrap();
        assert_eq!(public.remote.unwrap().class, oomtop_core::net::AddrClass::Public);
        // the TIME_WAIT row (inode 0) has no owner
        assert!(!net.sockets.iter().any(|s| s.state == SockState::Closing));
        // unix: abstract name and connected
        assert!(of(200).any(|s| s.path.as_deref() == Some("@abstract name")));
        assert!(of(200).any(|s| s.proto == Proto::Unix && s.state == SockState::Connected));
        // serialized sockets carry no foreign address text and no kernel handles
        let json = serde_json::to_string(&net).unwrap();
        assert!(!json.contains("8.8.8.8") && !json.contains("handle"), "{json}");
    }

    #[test]
    fn linux_truncated_reads_are_estimates() {
        let mut raw = linux_raw();
        raw.truncated = true;
        raw.procs[1].read_ms = 6_000;
        let part = decode_linux("linux.net", &raw, 10_000);
        assert!(matches!(
            part.status.get("linux.net"),
            Some(SourceStatus::Partial(_))
        ));
        let net = part.net.unwrap();
        assert_eq!(net.quality, Quality::Estimate);
        assert!(net.sockets.iter().filter(|s| s.owner.pid == 200).all(|s| s.stale));
        assert!(net
            .sockets
            .iter()
            .filter(|s| s.owner.pid == 100)
            .all(|s| !s.stale));
    }

    #[test]
    fn linux_missing_tables_are_unavailable() {
        let raw = LinuxNetRaw {
            missing: [("tcp".to_string(), "permission denied".to_string())].into(),
            ..Default::default()
        };
        let part = decode_linux("linux.net", &raw, 1);
        assert!(matches!(
            part.status.get("linux.net"),
            Some(SourceStatus::Unavailable(_))
        ));
        assert!(part.net.unwrap().sockets.is_empty());
    }

    fn mac_tcp(fd: i32, pcb: u64, state: i32, l: (&str, u16), f: (&str, u16)) -> MacSocketRaw {
        MacSocketRaw {
            fd,
            family: MAC_AF_INET,
            sock_type: 1,
            protocol: 6,
            kind: SOCKINFO_TCP,
            pcb,
            tcp_state: Some(state),
            vflag: 1,
            laddr: l.0.into(),
            lport: l.1,
            faddr: f.0.into(),
            fport: f.1,
            ..Default::default()
        }
    }

    pub fn mac_raw() -> MacNetRaw {
        MacNetRaw {
            procs: vec![
                MacProcSocketsRaw {
                    pid: 100,
                    start_tvsec: 1_700_000_000,
                    start_tvusec: 0,
                    read_ms: 10_000,
                    sockets: vec![
                        mac_tcp(3, 0xa1, 1, ("0.0.0.0", 11434), ("0.0.0.0", 0)),
                        mac_tcp(4, 0xa2, 4, ("127.0.0.1", 11434), ("127.0.0.1", 50001)),
                        MacSocketRaw {
                            fd: 5,
                            family: MAC_AF_UNIX,
                            sock_type: 1,
                            kind: SOCKINFO_UN,
                            options: SO_ACCEPTCONN,
                            pcb: 0xb1,
                            unix_path: Some("/tmp/srv.sock".into()),
                            ..Default::default()
                        },
                        MacSocketRaw {
                            fd: 6,
                            family: MAC_AF_UNIX,
                            sock_type: 1,
                            kind: SOCKINFO_UN,
                            pcb: 0xb2,
                            unix_path: Some("/tmp/srv.sock".into()),
                            unix_conn_pcb: 0xc1,
                            ..Default::default()
                        },
                        // kernel control socket: ignored
                        MacSocketRaw {
                            fd: 7,
                            family: 32,
                            kind: 6,
                            ..Default::default()
                        },
                    ],
                    error: None,
                },
                MacProcSocketsRaw {
                    pid: 200,
                    start_tvsec: 1_700_000_100,
                    start_tvusec: 0,
                    read_ms: 10_000,
                    sockets: vec![
                        mac_tcp(9, 0xa3, 4, ("127.0.0.1", 50001), ("127.0.0.1", 11434)),
                        mac_tcp(10, 0xa4, 4, ("192.168.1.20", 50100), ("140.82.112.3", 443)),
                        MacSocketRaw {
                            fd: 11,
                            family: MAC_AF_UNIX,
                            sock_type: 1,
                            kind: SOCKINFO_UN,
                            pcb: 0xc1,
                            unix_peer_path: Some("/tmp/srv.sock".into()),
                            unix_conn_pcb: 0xb2,
                            ..Default::default()
                        },
                        MacSocketRaw {
                            fd: 12,
                            family: MAC_AF_INET6,
                            sock_type: MAC_SOCK_DGRAM,
                            protocol: 17,
                            kind: SOCKINFO_IN,
                            pcb: 0xd1,
                            vflag: INI_IPV6,
                            laddr: "::".into(),
                            lport: 5353,
                            faddr: "::".into(),
                            ..Default::default()
                        },
                    ],
                    error: None,
                },
                MacProcSocketsRaw {
                    pid: 300,
                    error: Some("exited".into()),
                    ..Default::default()
                },
            ],
            procs_total: 3,
            other_users: 412,
            truncated: false,
        }
    }

    #[test]
    fn mac_records_decode_to_sockets() {
        let part = decode_mac("macos.net", &mac_raw(), 10_000);
        assert_eq!(part.status.get("macos.net"), Some(&SourceStatus::Available));
        let net = part.net.unwrap();
        assert!(net.unix_peers);
        assert_eq!(net.other_users, 412);
        assert_eq!(
            net.gaps,
            vec![NetGap {
                pid: 300,
                reason: "exited".into()
            }]
        );
        assert_eq!(net.sockets.len(), 8, "the kernel-control socket is skipped");
        let l = &net.sockets[0];
        assert_eq!((l.proto, l.state), (Proto::Tcp, SockState::Listen));
        assert_eq!(l.owner, ProcId::new(100, 1_700_000_000_000));
        assert_eq!(l.local.as_ref().unwrap().class, oomtop_core::net::AddrClass::Any);
        assert!(l.remote.is_none());
        let u = net
            .sockets
            .iter()
            .find(|s| s.state == SockState::Listen && s.proto == Proto::Unix);
        assert_eq!(u.unwrap().path.as_deref(), Some("/tmp/srv.sock"));
        let c = net.sockets.iter().find(|s| s.peer_path.is_some()).unwrap();
        assert_eq!((c.state, c.peer_handle), (SockState::Connected, Some(0xb2)));
        let udp = net.sockets.iter().find(|s| s.proto == Proto::Udp).unwrap();
        assert_eq!((udp.family, udp.state), (Family::Ipv6, SockState::Bound));
    }

    #[test]
    fn capture_redaction_keeps_class_and_port_only() {
        let mut raw = RawSample {
            source: "macos.net".into(),
            taken_at_ms: 1,
            read_us: 0,
            payload: RawPayload::MacNet(mac_raw()),
        };
        redact_raw(&mut raw);
        let RawPayload::MacNet(m) = &raw.payload else {
            unreachable!()
        };
        let s = &m.procs[1].sockets[1];
        assert_eq!((s.faddr.as_str(), s.fport), ("203.0.113.1", 443));
        assert_eq!(m.procs[1].sockets[0].faddr, "127.0.0.1", "loopback kept");

        let mut raw = RawSample {
            source: "linux.net".into(),
            taken_at_ms: 1,
            read_us: 0,
            payload: RawPayload::LinuxNet(linux_raw()),
        };
        redact_raw(&mut raw);
        let RawPayload::LinuxNet(l) = &raw.payload else {
            unreachable!()
        };
        let tcp = &l.tables["tcp"];
        assert!(!tcp.contains("08080808"), "{tcp}");
        assert!(tcp.contains(&format_hex_addr("203.0.113.1".parse().unwrap(), 443, false)));
        assert!(tcp.contains("0100007F:D431"), "loopback kept");
        assert_eq!(parse_inet_table(tcp, false).len(), 6, "still parses");
    }
}
