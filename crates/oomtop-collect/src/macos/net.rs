//! `macos.net`: sockets of the current user's processes (SPEC §5 "Network").
//!
//! `proc_pidinfo(PROC_PIDLISTFDS)` lists a process's descriptors; for each socket descriptor
//! `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)` returns a `struct socket_fdinfo` (`<sys/proc_info.h>`), read
//! here at fixed offsets (verified with `offsetof` on macOS 26 / arm64 and checked by a size test). No root:
//! other users' processes refuse with EPERM and are only counted. Observation only: nothing is opened,
//! connected, resolved or probed.
//!
//! Budget (SPEC §6.2, §14): processes are read in pid order from where the previous read stopped until
//! [`READ_BUDGET`] is spent; processes not reached keep their previous read (marked stale by the decoder).

use crate::raw::{names, MacNetRaw, MacProcSocketsRaw, MacSocketRaw, RawPayload, RawSample};
use crate::{now_ms, Source, SourceError};
use libc::{c_int, c_void};
use std::collections::HashMap;
use std::mem::size_of;
use std::time::{Duration, Instant};

/// Most time one read may spend (the process tier allows more; sockets are not worth it).
pub const READ_BUDGET: Duration = Duration::from_millis(25);
/// Descriptors walked per process at most (a pathological process with 100k fds).
const MAX_FDS: usize = 16_384;

const PROC_PIDFDSOCKETINFO: c_int = 3;
const PROX_FDTYPE_SOCKET: u32 = 2;

// `struct socket_fdinfo` layout (sizeof 792; offsets from offsetof on macOS 26 / arm64 SDK).
pub(crate) const SOCKET_FDINFO_SIZE: usize = 792;
const SOI_PCB: usize = 168;
const SOI_TYPE: usize = 176;
const SOI_PROTOCOL: usize = 180;
const SOI_FAMILY: usize = 184;
const SOI_OPTIONS: usize = 188;
const SOI_STATE: usize = 192;
const SOI_KIND: usize = 256;
const INSI_FPORT: usize = 264;
const INSI_LPORT: usize = 268;
const INSI_VFLAG: usize = 288;
const INSI_FADDR: usize = 296;
const INSI_LADDR: usize = 312;
const TCPSI_STATE: usize = 344;
const UNSI_CONN_PCB: usize = 272;
const UNSI_ADDR_PATH: usize = 282;
const UNSI_CADDR_PATH: usize = 537;
const SUN_PATH_LEN: usize = 104;

const AF_UNIX: i32 = 1;
const AF_INET: i32 = 2;
const AF_INET6: i32 = 30;
const SOCKINFO_IN: i32 = 1;
const SOCKINFO_TCP: i32 = 2;
const SOCKINFO_UN: i32 = 3;
const INI_IPV4: u8 = 0x1;

fn i32_at(b: &[u8], o: usize) -> i32 {
    i32::from_ne_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn i16_at(b: &[u8], o: usize) -> i16 {
    i16::from_ne_bytes([b[o], b[o + 1]])
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_ne_bytes(a)
}
fn path_at(b: &[u8], o: usize) -> Option<String> {
    let s = &b[o..(o + SUN_PATH_LEN).min(b.len())];
    let end = s.iter().position(|c| *c == 0).unwrap_or(s.len());
    (end > 0).then(|| String::from_utf8_lossy(&s[..end]).into_owned())
}
/// `insi_[fl]addr`: `in4in6_addr` (IPv4 in the last 4 bytes) or `in6_addr`.
fn addr_at(b: &[u8], o: usize, v4: bool) -> String {
    if v4 {
        std::net::Ipv4Addr::new(b[o + 12], b[o + 13], b[o + 14], b[o + 15]).to_string()
    } else {
        let mut a = [0u8; 16];
        a.copy_from_slice(&b[o..o + 16]);
        std::net::Ipv6Addr::from(a).to_string()
    }
}

/// Decodes one `struct socket_fdinfo` buffer. Pure (tests feed it hand-made buffers).
pub fn parse_socket_fdinfo(fd: i32, b: &[u8]) -> Option<MacSocketRaw> {
    if b.len() < SOCKET_FDINFO_SIZE {
        return None;
    }
    let family = i32_at(b, SOI_FAMILY);
    let kind = i32_at(b, SOI_KIND);
    let mut r = MacSocketRaw {
        fd,
        family,
        sock_type: i32_at(b, SOI_TYPE),
        protocol: i32_at(b, SOI_PROTOCOL),
        kind,
        options: i16_at(b, SOI_OPTIONS) as u16 as i32,
        state: i16_at(b, SOI_STATE) as u16 as i32,
        pcb: u64_at(b, SOI_PCB),
        ..Default::default()
    };
    match (family, kind) {
        (AF_INET | AF_INET6, SOCKINFO_IN | SOCKINFO_TCP) => {
            let vflag = b[INSI_VFLAG];
            let v4 = family == AF_INET || vflag & INI_IPV4 != 0;
            r.vflag = vflag;
            // insi_[fl]port hold a network-order 16-bit port in an int.
            r.lport = u16::from_be(i32_at(b, INSI_LPORT) as u16);
            r.fport = u16::from_be(i32_at(b, INSI_FPORT) as u16);
            r.laddr = addr_at(b, INSI_LADDR, v4);
            r.faddr = addr_at(b, INSI_FADDR, v4);
            if kind == SOCKINFO_TCP {
                r.tcp_state = Some(i32_at(b, TCPSI_STATE));
            }
        }
        (AF_UNIX, SOCKINFO_UN) => {
            r.unix_path = path_at(b, UNSI_ADDR_PATH);
            r.unix_peer_path = path_at(b, UNSI_CADDR_PATH);
            r.unix_conn_pcb = u64_at(b, UNSI_CONN_PCB);
        }
        _ => return None, // kernel control / event / ndrv / vsock: not ports
    }
    Some(r)
}

fn errno_reason() -> String {
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::EPERM) | Some(libc::EACCES) => "permission denied".into(),
        Some(libc::ESRCH) => "exited".into(),
        _ => std::io::Error::last_os_error().to_string(),
    }
}

/// Socket descriptors of one process.
pub fn read_sockets(pid: i32, end: Instant) -> Result<Vec<MacSocketRaw>, String> {
    // SAFETY: size query with a null buffer.
    let needed = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return Err(errno_reason());
    }
    let cap = (needed as usize / size_of::<libc::proc_fdinfo>() + 32).min(MAX_FDS);
    let mut fds: Vec<libc::proc_fdinfo> = Vec::with_capacity(cap);
    // SAFETY: buffer of `cap` proc_fdinfo records.
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            fds.as_mut_ptr() as *mut c_void,
            (cap * size_of::<libc::proc_fdinfo>()) as c_int,
        )
    };
    if got <= 0 {
        return Err(errno_reason());
    }
    // SAFETY: the kernel initialized `got` bytes of whole records.
    unsafe { fds.set_len((got as usize / size_of::<libc::proc_fdinfo>()).min(cap)) };
    let mut out = Vec::new();
    let mut buf = [0u8; SOCKET_FDINFO_SIZE];
    for f in fds.iter().filter(|f| f.proc_fdtype == PROX_FDTYPE_SOCKET) {
        if Instant::now() > end {
            break;
        }
        // SAFETY: buffer of SOCKET_FDINFO_SIZE bytes; the kernel writes at most that.
        let n = unsafe {
            libc::proc_pidfdinfo(
                pid,
                f.proc_fd,
                PROC_PIDFDSOCKETINFO,
                buf.as_mut_ptr() as *mut c_void,
                SOCKET_FDINFO_SIZE as c_int,
            )
        };
        if n as usize == SOCKET_FDINFO_SIZE {
            out.extend(parse_socket_fdinfo(f.proc_fd, &buf));
        }
    }
    Ok(out)
}

/// The `macos.net` source.
#[derive(Default)]
pub struct MacNetSource {
    /// Last read per pid (start time checked so a reused pid never inherits sockets).
    cache: HashMap<u32, MacProcSocketsRaw>,
    resume_at: Option<i32>,
}

impl MacNetSource {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Source for MacNetSource {
    fn name(&self) -> &'static str {
        names::MACOS_NET
    }

    fn read(&mut self, budget: Duration) -> Result<RawSample, SourceError> {
        let start = Instant::now();
        let end = start + budget.min(READ_BUDGET);
        let taken = now_ms();
        // SAFETY: getuid never fails.
        let me = unsafe { libc::getuid() };
        let all = super::kinfo_all();
        if all.is_empty() {
            return Err(SourceError::Unavailable("sysctl(KERN_PROC_ALL) failed".into()));
        }
        let mut pids: Vec<i32> = Vec::new();
        let mut other_users = 0u32;
        for (pid, b) in &all {
            if b.uid == me && *pid > 0 {
                pids.push(*pid);
            } else {
                other_users += 1;
            }
        }
        pids.sort_unstable();
        let starts: HashMap<i32, (u64, u64)> = all
            .iter()
            .map(|(p, b)| (*p, (b.start_tvsec, b.start_tvusec)))
            .collect();
        // Forget exited processes and reused pids.
        self.cache
            .retain(|pid, c| starts.get(&(*pid as i32)) == Some(&(c.start_tvsec, c.start_tvusec)));
        if let Some(i) = self.resume_at.and_then(|p| pids.iter().position(|x| *x >= p)) {
            pids.rotate_left(i);
        }
        self.resume_at = None;
        let mut truncated = false;
        for pid in &pids {
            if Instant::now() > end {
                truncated = true;
                self.resume_at = Some(*pid);
                break;
            }
            let (sec, usec) = starts.get(pid).copied().unwrap_or((0, 0));
            let entry = match read_sockets(*pid, end) {
                Ok(sockets) => MacProcSocketsRaw {
                    pid: *pid as u32,
                    start_tvsec: sec,
                    start_tvusec: usec,
                    read_ms: taken,
                    sockets,
                    error: None,
                },
                Err(e) => MacProcSocketsRaw {
                    pid: *pid as u32,
                    start_tvsec: sec,
                    start_tvusec: usec,
                    read_ms: taken,
                    sockets: Vec::new(),
                    error: Some(e),
                },
            };
            self.cache.insert(*pid as u32, entry);
        }
        let mut procs: Vec<MacProcSocketsRaw> = self
            .cache
            .values()
            // A process that exited between the listing and the read is not a gap worth reporting.
            .filter(|p| p.error.as_deref() != Some("exited"))
            .cloned()
            .collect();
        procs.sort_by_key(|p| p.pid);
        Ok(RawSample {
            source: names::MACOS_NET.into(),
            taken_at_ms: taken,
            read_us: start.elapsed().as_micros() as u64,
            payload: RawPayload::MacNet(MacNetRaw {
                procs,
                procs_total: pids.len() as u32,
                other_users,
                truncated,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_matches_the_sdk() {
        // socket_fdinfo = proc_fileinfo (24) + socket_info (768).
        assert_eq!(SOCKET_FDINFO_SIZE, 792);
        assert_eq!(size_of::<libc::proc_fdinfo>(), 8);
    }

    #[test]
    fn parses_a_handmade_tcp_record() {
        let mut b = vec![0u8; SOCKET_FDINFO_SIZE];
        b[SOI_FAMILY..SOI_FAMILY + 4].copy_from_slice(&AF_INET.to_ne_bytes());
        b[SOI_KIND..SOI_KIND + 4].copy_from_slice(&SOCKINFO_TCP.to_ne_bytes());
        b[SOI_PCB..SOI_PCB + 8].copy_from_slice(&0xabcdu64.to_ne_bytes());
        b[INSI_VFLAG] = INI_IPV4;
        b[INSI_LPORT..INSI_LPORT + 4].copy_from_slice(&((11434u16.to_be()) as i32).to_ne_bytes());
        b[INSI_LADDR + 12..INSI_LADDR + 16].copy_from_slice(&[127, 0, 0, 1]);
        b[TCPSI_STATE..TCPSI_STATE + 4].copy_from_slice(&1i32.to_ne_bytes());
        let r = parse_socket_fdinfo(3, &b).unwrap();
        assert_eq!(
            (r.laddr.as_str(), r.lport, r.tcp_state, r.pcb),
            ("127.0.0.1", 11434, Some(1), 0xabcd)
        );
        assert_eq!(r.faddr, "0.0.0.0");
        // Unix record with a path.
        let mut u = vec![0u8; SOCKET_FDINFO_SIZE];
        u[SOI_FAMILY..SOI_FAMILY + 4].copy_from_slice(&AF_UNIX.to_ne_bytes());
        u[SOI_KIND..SOI_KIND + 4].copy_from_slice(&SOCKINFO_UN.to_ne_bytes());
        u[UNSI_ADDR_PATH..UNSI_ADDR_PATH + 4].copy_from_slice(b"/tmp");
        let r = parse_socket_fdinfo(4, &u).unwrap();
        assert_eq!(r.unix_path.as_deref(), Some("/tmp"));
        assert_eq!(r.unix_peer_path, None);
        // Kernel control sockets are skipped; short buffers are rejected.
        let mut k = vec![0u8; SOCKET_FDINFO_SIZE];
        k[SOI_FAMILY..SOI_FAMILY + 4].copy_from_slice(&32i32.to_ne_bytes());
        k[SOI_KIND..SOI_KIND + 4].copy_from_slice(&6i32.to_ne_bytes());
        assert!(parse_socket_fdinfo(5, &k).is_none());
        assert!(parse_socket_fdinfo(5, &b[..100]).is_none());
    }

    /// Opens a loopback listener and a client in this test process and finds both, paired.
    #[test]
    fn sees_its_own_loopback_listener_and_connection() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (_srv, _) = l.accept().unwrap();
        let cport = c.local_addr().unwrap().port();
        let me = std::process::id() as i32;
        let socks = read_sockets(me, Instant::now() + Duration::from_secs(2)).unwrap();
        let listen = socks
            .iter()
            .find(|s| s.lport == port && s.tcp_state == Some(1))
            .expect("listener");
        assert_eq!(listen.laddr, "127.0.0.1");
        assert!(socks
            .iter()
            .any(|s| s.lport == cport && s.fport == port && s.tcp_state == Some(4)));
        assert!(socks
            .iter()
            .any(|s| s.lport == port && s.fport == cport && s.tcp_state == Some(4)));
        // The source rotates within its budget: a few reads reach every process (debug builds are slow).
        let mut src = MacNetSource::new();
        let found = (0..50).any(|_| {
            let raw = src.read(Duration::from_millis(200)).unwrap();
            let RawPayload::MacNet(m) = &raw.payload else {
                panic!()
            };
            m.procs
                .iter()
                .any(|p| p.pid == me as u32 && !p.sockets.is_empty())
        });
        assert!(found);
    }

    /// Per-read cost on this machine (SPEC §14): `cargo test --release -p oomtop-collect --lib
    /// macos::net::tests::read_cost -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn read_cost() {
        let mut src = MacNetSource::new();
        let mut us: Vec<u64> = Vec::new();
        let mut last = None;
        for _ in 0..30 {
            let raw = src.read(Duration::from_millis(50)).unwrap();
            us.push(raw.read_us);
            last = Some(raw);
            std::thread::sleep(Duration::from_millis(20));
        }
        us.sort_unstable();
        let RawPayload::MacNet(m) = &last.unwrap().payload else {
            panic!()
        };
        let sockets: usize = m.procs.iter().map(|p| p.sockets.len()).sum();
        println!(
            "macos.net read: min {} µs, median {} µs, p90 {} µs, max {} µs; {} own processes, {} other users, {} sockets, truncated {}",
            us[0],
            us[us.len() / 2],
            us[us.len() * 9 / 10],
            us[us.len() - 1],
            m.procs_total,
            m.other_users,
            sockets,
            m.truncated
        );
    }
}
