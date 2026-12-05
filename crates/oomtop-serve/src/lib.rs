//! # oomtop-serve
//!
//! HTTP JSON + Prometheus `/metrics` (SPEC §12.2). Binds `127.0.0.1:9469` unless `--listen` says otherwise
//! (SPEC §13). A background thread samples on the refresh cadence; requests read the latest snapshot, and
//! every snapshot leaves redacted.
//!
//! Endpoints (GET/HEAD): `/api/snapshot` (versioned, redacted), `/api/headroom`, `/api/why`, `/metrics`
//! (Prometheus text: host series plus per-group series labeled by `kind` and `label`; no per-pid series),
//! `/healthz` (503 when sampling has stalled), `/api` (index). `/snapshot`, `/headroom` and `/why` are
//! aliases kept from M0.
//!
//! Hardening:
//! - `Host` is validated on every bind (DNS rebinding). Loopback bind: a loopback name only. Other binds: an
//!   IP literal, `localhost`, this machine's host name, or a name passed in [`ServeExtras::allowed_hosts`]
//!   (`oomtop serve --allow-host NAME`) — a rebinding page always sends the attacker's DNS name.
//! - No CORS headers are sent; responses are `Cache-Control: no-store`.
//! - One request per connection (`Connection: close`), served by a small bounded pool
//!   ([`ServeLimits::workers`]). The request head and the response each have a total deadline
//!   ([`ServeLimits::read_timeout`], [`ServeLimits::write_timeout`]) and the head a size limit, so a client
//!   that never sends or never reads holds one worker for a bounded time and never blocks the others.

mod export;
mod metrics;
mod routes;

pub use export::export_snapshot;
pub use metrics::{escape_label, prometheus_text, MAX_GROUP_SERIES, OTHER_LABEL};
pub use routes::{headroom_json, normalize_path, route, route_with, why_json, ENDPOINTS};

use oomtop_core::headroom::HeadroomConfig;
use oomtop_core::provider::SnapshotProvider;
use oomtop_core::why::{explain, Cause};
use oomtop_core::Snapshot;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, TcpListener, TcpStream};
use std::sync::mpsc::{self, RecvTimeoutError, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;

pub const DEFAULT_LISTEN: &str = "127.0.0.1:9469";
/// Fastest sampling cadence accepted.
pub const MIN_REFRESH: Duration = Duration::from_millis(250);
/// Accepted connections waiting for a worker; beyond this, new connections are closed at once.
const MAX_QUEUED: usize = 64;

#[derive(Debug, Error)]
pub enum ServeError {
    #[error("cannot listen on {addr}: {msg}")]
    Bind { addr: String, msg: String },
}

pub struct ServeOptions {
    pub listen: String,
    pub provider: Box<dyn SnapshotProvider>,
    pub refresh: Duration,
    /// Stop after this many requests (tests); `None` = forever.
    pub max_requests: Option<usize>,
    /// Called with the bound address once listening (tests use port 0).
    pub on_ready: Option<Box<dyn FnOnce(std::net::SocketAddr) + Send>>,
}

/// Per-connection limits. A connection costs one worker for at most `read_timeout + write_timeout`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServeLimits {
    /// Worker threads writing responses (≥ 1).
    pub workers: usize,
    /// Total time allowed to receive the request head.
    pub read_timeout: Duration,
    /// Total time allowed to send one response (a 2 MB snapshot to a slow reader included).
    pub write_timeout: Duration,
    /// Largest request head accepted (request line + headers).
    pub max_head_bytes: usize,
}

impl Default for ServeLimits {
    fn default() -> Self {
        ServeLimits {
            workers: 8,
            read_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(10),
            max_head_bytes: 16 * 1024,
        }
    }
}

/// Optional settings for [`serve_http_with`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServeExtras {
    /// Extra `Host` names accepted besides the built-in ones (a reverse proxy's public name, say).
    pub allowed_hosts: Vec<String>,
    pub limits: ServeLimits,
}

struct Latest {
    snap: Snapshot,
    causes: Vec<Cause>,
    at: Instant,
}

/// The name part of a `Host` header: no port, no IPv6 brackets, no trailing dot.
fn host_name(host: &str) -> &str {
    let h = host.trim();
    let name = if let Some(rest) = h.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else if h.matches(':').count() > 1 {
        h // bare IPv6 without port
    } else {
        h.rsplit_once(':').map(|(a, _)| a).unwrap_or(h)
    };
    name.trim_end_matches('.')
}

/// True when a `Host` header names this machine's loopback (`localhost`, `127.0.0.0/8`, `::1`), any port.
pub fn host_is_loopback(host: &str) -> bool {
    let name = host_name(host);
    name.eq_ignore_ascii_case("localhost")
        || name.parse::<IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false)
}

/// Whether a request with this `Host` header is served (DNS-rebinding guard, every bind).
///
/// - No `Host` at all (HTTP/1.0 tools): served — a browser always sends one.
/// - Loopback bind: a loopback name, or one of `allowed`.
/// - Any other bind: an IP literal (a rebinding page can only present its DNS name), `localhost`, or one of
///   `allowed` (the machine's host name and `--allow-host` names; compared without port, case-insensitive).
pub fn host_allowed(host: Option<&str>, bound_loopback: bool, allowed: &[String]) -> bool {
    let Some(host) = host else { return true };
    let name = host_name(host);
    if name.is_empty() {
        return false;
    }
    if allowed
        .iter()
        .any(|a| !a.is_empty() && host_name(a).eq_ignore_ascii_case(name))
    {
        return true;
    }
    if bound_loopback {
        return host_is_loopback(host);
    }
    name.eq_ignore_ascii_case("localhost") || name.parse::<IpAddr>().is_ok()
}

/// Names this machine answers to, from its host name: as reported, its first label, and `<label>.local`.
fn machine_names(hostname: &str) -> Vec<String> {
    let h = hostname.trim().trim_end_matches('.');
    let ok = !h.is_empty()
        && h.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_');
    if !ok {
        return Vec::new();
    }
    let short = h.split('.').next().unwrap_or(h);
    let mut v = vec![h.to_string(), short.to_string(), format!("{short}.local")];
    v.sort();
    v.dedup();
    v
}

/// How long without a fresh sample before `/healthz` reports 503.
fn stale_after(refresh: Duration) -> Duration {
    (refresh * 3).max(Duration::from_secs(10))
}

fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

/// A parsed request head.
#[derive(Debug, PartialEq, Eq)]
struct Head {
    method: String,
    target: String,
    host: Option<String>,
}

/// Parses `METHOD target HTTP/1.x` and the `Host` header. `None` = not HTTP/1.x.
fn parse_head(head: &[u8]) -> Option<Head> {
    let text = String::from_utf8_lossy(head);
    let mut lines = text.split('\n').map(|l| l.trim_end_matches('\r'));
    let mut first = lines.next()?.split_ascii_whitespace();
    let (method, target, version) = (first.next()?, first.next()?, first.next()?);
    if first.next().is_some() || !version.starts_with("HTTP/1.") {
        return None;
    }
    let mut host = None;
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            if k.trim().eq_ignore_ascii_case("host") && host.is_none() {
                host = Some(v.trim().to_string());
            }
        }
    }
    Some(Head {
        method: method.to_string(),
        target: target.to_string(),
        host,
    })
}

fn head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .or_else(|| buf.windows(2).position(|w| w == b"\n\n").map(|i| i + 2))
}

/// Reads the request head within `limits`. `Err(0)`: the client went away (no response); `Err(code)`: answer
/// with that status.
fn read_head(stream: &mut TcpStream, limits: &ServeLimits) -> Result<Vec<u8>, u16> {
    let deadline = Instant::now() + limits.read_timeout;
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(end) = head_end(&buf) {
            buf.truncate(end);
            return Ok(buf);
        }
        if buf.len() > limits.max_head_bytes {
            return Err(431);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || stream.set_read_timeout(Some(remaining)).is_err() {
            return Err(408);
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(0),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Err(408),
            Err(_) => return Err(0),
        }
    }
}

/// `write_all` with a total deadline: a reader that stops reading costs at most the time left.
fn write_all_by(stream: &mut TcpStream, bytes: &[u8], deadline: Instant) -> std::io::Result<()> {
    let mut off = 0;
    while off < bytes.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        stream.set_write_timeout(Some(remaining))?;
        let end = (off + 64 * 1024).min(bytes.len());
        match stream.write(&bytes[off..end]) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => off += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// What every worker needs to answer a request.
struct Shared {
    latest: Arc<Mutex<Arc<Latest>>>,
    hcfg: HeadroomConfig,
    refresh: Duration,
    loopback: bool,
    allowed: Vec<String>,
    limits: ServeLimits,
}

impl Shared {
    /// (status, content type, body) for a parsed request.
    fn answer(&self, head: &Head) -> (u16, &'static str, String) {
        if !matches!(head.method.as_str(), "GET" | "HEAD") {
            return (405, routes::TEXT, "GET or HEAD only\n".into());
        }
        if !host_allowed(head.host.as_deref(), self.loopback, &self.allowed) {
            let msg = if self.loopback {
                "forbidden: Host must be a loopback name\n"
            } else {
                "forbidden: Host must be an IP address, localhost, this machine's host name or a name \
                 allowed with `oomtop serve --allow-host NAME`\n"
            };
            return (403, routes::TEXT, msg.into());
        }
        let cur = self.latest.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let age = cur.at.elapsed();
        // The same normalisation as the router: `/healthz/` and `/healthz?x` are the health check too.
        if normalize_path(&head.target) == "/healthz" && age > stale_after(self.refresh) {
            return (
                503,
                routes::TEXT,
                format!("stale: last sample {} s ago\n", age.as_secs()),
            );
        }
        route_with(&head.target, &cur.snap, &self.hcfg, Some(&cur.causes))
    }

    /// Serves one connection: one request, one response, close.
    fn serve(&self, mut stream: TcpStream) {
        let _ = stream.set_nodelay(true);
        let (head, code, ctype, body) = match read_head(&mut stream, &self.limits) {
            Err(0) => return,
            Err(code) => (None, code, routes::TEXT, format!("{}\n", reason(code))),
            Ok(raw) => match parse_head(&raw) {
                None => (None, 400, routes::TEXT, "bad request\n".to_string()),
                Some(h) => {
                    let (code, ctype, body) = self.answer(&h);
                    (Some(h), code, ctype, body)
                }
            },
        };
        let is_head = head.as_ref().is_some_and(|h| h.method == "HEAD");
        let mut out = format!(
            "HTTP/1.1 {code} {}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
             X-Content-Type-Options: nosniff\r\nConnection: close\r\n",
            reason(code),
            body.len()
        );
        if code == 405 {
            out.push_str("Allow: GET, HEAD\r\n");
        }
        out.push_str("\r\n");
        let deadline = Instant::now() + self.limits.write_timeout;
        let sent = write_all_by(&mut stream, out.as_bytes(), deadline)
            .and_then(|_| {
                if is_head {
                    Ok(())
                } else {
                    write_all_by(&mut stream, body.as_bytes(), deadline)
                }
            })
            .is_ok();
        if sent {
            // Close our side, then let the client close its side: closing with unread request bytes (a POST
            // body) would reset the connection before the client has read the answer. Bounded and short.
            let _ = stream.shutdown(Shutdown::Write);
            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
            let mut sink = [0u8; 1024];
            let mut drained = 0usize;
            while drained < 64 * 1024 {
                match stream.read(&mut sink) {
                    Ok(n) if n > 0 => drained += n,
                    _ => break,
                }
            }
        }
        let _ = stream.shutdown(Shutdown::Both);
    }
}

/// Serves until `max_requests` (if set) is reached, with default [`ServeExtras`].
pub fn serve_http(opts: ServeOptions) -> Result<(), ServeError> {
    serve_http_with(opts, ServeExtras::default())
}

/// Like [`serve_http`], with extra allowed `Host` names and explicit limits.
pub fn serve_http_with(opts: ServeOptions, extras: ServeExtras) -> Result<(), ServeError> {
    let listener = TcpListener::bind(&opts.listen).map_err(|e| ServeError::Bind {
        addr: opts.listen.clone(),
        msg: e.to_string(),
    })?;
    let bound = listener.local_addr().ok();
    let loopback = bound.map(|a| a.ip().is_loopback()).unwrap_or(false);
    if !loopback {
        eprintln!(
            "oomtop serve: warning: listening on {} (not loopback) — anyone who can reach it can read \
             memory and process data",
            opts.listen
        );
    }

    let mut provider = opts.provider;
    let hcfg = provider.headroom_config();
    let refresh = opts.refresh.max(MIN_REFRESH);
    let raw_first = provider.snapshot();
    let mut allowed = extras.allowed_hosts.clone();
    if !loopback {
        allowed.extend(machine_names(&raw_first.host.hostname));
    }
    // The shared state only ever holds the export view: every endpoint reads redacted data.
    let first = export_snapshot(&raw_first);
    drop(raw_first);
    let causes = explain(&first, provider.history());
    let latest = Arc::new(Mutex::new(Arc::new(Latest {
        snap: first,
        causes,
        at: Instant::now(),
    })));
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let l2 = latest.clone();
    let sampler = std::thread::Builder::new()
        .name("oomtop-serve-sampler".into())
        .spawn(move || {
            // Sleep one refresh; any message or a dropped sender (server done) stops the sampler.
            while let Err(RecvTimeoutError::Timeout) = stop_rx.recv_timeout(refresh) {
                let snap = export_snapshot(&provider.snapshot());
                let causes = explain(&snap, provider.history());
                let next = Arc::new(Latest {
                    snap,
                    causes,
                    at: Instant::now(),
                });
                *l2.lock().unwrap_or_else(|e| e.into_inner()) = next;
            }
        })
        .ok();

    let mut limits = extras.limits;
    limits.workers = limits.workers.max(1);
    let shared = Arc::new(Shared {
        latest,
        hcfg,
        refresh,
        loopback,
        allowed,
        limits: limits.clone(),
    });
    let (conn_tx, conn_rx) = mpsc::sync_channel::<TcpStream>(MAX_QUEUED);
    let conn_rx = Arc::new(Mutex::new(conn_rx));
    let mut workers = Vec::new();
    for i in 0..limits.workers {
        let rx = conn_rx.clone();
        let sh = shared.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("oomtop-serve-{i}"))
            .spawn(move || loop {
                // Hold the lock only while waiting for the next connection, never while serving it.
                let next = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                match next {
                    Ok(stream) => sh.serve(stream),
                    Err(_) => break,
                }
            });
        if let Ok(h) = spawned {
            workers.push(h);
        }
    }

    if let (Some(cb), Some(addr)) = (opts.on_ready, bound) {
        cb(addr);
    }

    let mut accepted = 0usize;
    if !workers.is_empty() && opts.max_requests != Some(0) {
        for conn in listener.incoming() {
            let stream = match conn {
                Ok(s) => s,
                Err(_) => {
                    // Out of file descriptors or a connection reset before accept: don't spin.
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
            };
            match conn_tx.try_send(stream) {
                Ok(()) => accepted += 1,
                // Every worker busy and the queue full: shed the connection instead of waiting.
                Err(TrySendError::Full(s)) => drop(s),
                Err(TrySendError::Disconnected(_)) => break,
            }
            if opts.max_requests.is_some_and(|m| accepted >= m) {
                break;
            }
        }
    }
    drop(conn_tx);
    for w in workers {
        let _ = w.join();
    }
    drop(stop_tx);
    if let Some(s) = sampler {
        let _ = s.join();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_hosts() {
        for h in [
            "localhost",
            "localhost:9469",
            "LOCALHOST.",
            "127.0.0.1:9469",
            "127.1.2.3",
            "[::1]:9469",
            "::1",
        ] {
            assert!(host_is_loopback(h), "{h}");
        }
        for h in [
            "evil.example",
            "evil.example:9469",
            "10.0.0.2:9469",
            "[fe80::1]",
            "",
            "localhost.evil.example",
        ] {
            assert!(!host_is_loopback(h), "{h}");
        }
    }

    #[test]
    fn staleness_window() {
        assert_eq!(stale_after(Duration::from_secs(2)), Duration::from_secs(10));
        assert_eq!(stale_after(Duration::from_secs(5)), Duration::from_secs(15));
    }

    #[test]
    fn host_validation_on_every_bind() {
        let names = vec!["Studio-Mac".to_string(), "metrics.example.org:443".to_string()];
        // Loopback bind: loopback names, plus explicitly allowed ones.
        assert!(host_allowed(None, true, &[]));
        assert!(host_allowed(Some("localhost:9469"), true, &[]));
        assert!(!host_allowed(Some("10.0.0.2:9469"), true, &[]));
        assert!(!host_allowed(Some("evil.example"), true, &names));
        assert!(host_allowed(Some("metrics.example.org"), true, &names));
        // Other binds: IP literals, localhost and allowed names — never an arbitrary DNS name.
        for h in [
            "192.168.1.20:9469",
            "[fe80::1]:9469",
            "localhost",
            "studio-mac:9469",
            "127.0.0.1",
        ] {
            assert!(host_allowed(Some(h), false, &names), "{h}");
        }
        for h in [
            "evil.example:9469",
            "192.168.1.20.evil.example",
            "",
            "studio-mac.evil.example",
        ] {
            assert!(!host_allowed(Some(h), false, &names), "{h}");
        }
        assert_eq!(
            machine_names("Studio-Mac.lan"),
            vec!["Studio-Mac", "Studio-Mac.lan", "Studio-Mac.local"]
        );
        assert!(machine_names("<host>").is_empty());
    }

    #[test]
    fn request_heads() {
        let h =
            parse_head(b"GET /healthz/?x=1 HTTP/1.1\r\nhOsT:  localhost:1 \r\nAccept: */*\r\n\r\n").unwrap();
        assert_eq!(
            (h.method.as_str(), h.target.as_str(), h.host.as_deref()),
            ("GET", "/healthz/?x=1", Some("localhost:1"))
        );
        assert_eq!(parse_head(b"GET / HTTP/1.0\r\n\r\n").unwrap().host, None);
        assert!(parse_head(b"GET /\r\n\r\n").is_none());
        assert!(parse_head(b"\x16\x03\x01 tls hello\r\n\r\n").is_none());
        assert_eq!(head_end(b"GET / HTTP/1.1\r\n\r\nrest"), Some(18));
        assert_eq!(head_end(b"GET / HTTP/1.1\r\nHost: x\r\n"), None);
    }

    /// `/healthz/` and `/healthz?probe` are the health check too: a stale sampler answers 503 for each
    /// (the trailing-slash form used to skip the staleness check and say "ok").
    #[test]
    fn stale_health_check_for_every_spelling() {
        let at = Instant::now().checked_sub(Duration::from_secs(120));
        let Some(at) = at else { return }; // a machine up for under two minutes
        let sh = Shared {
            latest: Arc::new(Mutex::new(Arc::new(Latest {
                snap: Snapshot::default(),
                causes: Vec::new(),
                at,
            }))),
            hcfg: HeadroomConfig::default(),
            refresh: Duration::from_secs(2),
            loopback: true,
            allowed: Vec::new(),
            limits: ServeLimits::default(),
        };
        let get = |target: &str| {
            sh.answer(&Head {
                method: "GET".into(),
                target: target.into(),
                host: Some("localhost".into()),
            })
            .0
        };
        for t in [
            "/healthz",
            "/healthz/",
            "/healthz?probe=1",
            "/healthz/?x",
            "/healthz//",
        ] {
            assert_eq!(get(t), 503, "{t}");
        }
        assert_eq!(get("/api"), 200, "other endpoints still serve the last sample");
        assert_eq!(normalize_path("/"), "/");
        assert_eq!(normalize_path("//"), "/");
        assert_eq!(normalize_path("/api/why/?a#b"), "/api/why");
    }
}
