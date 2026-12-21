//! Ports and "who talks to whom" (SPEC §5 "Network", §13). Pure: everything here is computed from the
//! sockets the collectors recorded (`Snapshot::net.sockets`) plus the attributed groups.
//!
//! - **Listeners**: listening TCP sockets, bound UDP sockets on non-ephemeral ports and listening unix
//!   sockets → owning process → group, with bind scope, process age, connected clients and (for
//!   `docker-proxy`) the published container port.
//! - **Findings** (typed, never color alone): a model / MCP / dev server or tunnel listening on all
//!   interfaces, idle helper listeners, stale tunnels, publicly published tunnels, port conflicts.
//! - **Tunnels**: `kubectl port-forward`, `ssh -L/-R/-D`, ngrok, cloudflared, tailscale funnel/serve,
//!   recognised from the process's argv.
//! - **Links**: loopback TCP pairs (local port of one socket = foreign port of the other) and unix-socket
//!   peers (where the OS exposes them: macOS) aggregated into client group → server group edges, plus a
//!   matrix (ordered clients × ordered servers) and per-group connected clients.
//!
//! Privacy: remote (foreign) addresses are never stored in a [`Socket`]: only their class
//! ([`AddrClass`]) and port. Local bind addresses of listeners are kept (they are this machine's own).
//! No connection, DNS or port probe ever happens anywhere in oomtop for this data.

use crate::model::{GroupKind, Measured, ProcId, Quality, Snapshot};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::IpAddr;

/// A listener (or tunnel) older than this with no clients is reported as idle / stale.
pub const STALE_AFTER_S: u64 = 3600;
/// Process start times of the socket record and the process list may differ by this much and still be the
/// same process (they come from two sources read a few ms apart).
const START_SLACK_MS: u64 = 1500;

// ---------------------------------------------------------------------------------------------------------
// Sockets (collector output)
// ---------------------------------------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[serde(rename_all = "snake_case")]
pub enum Proto {
    #[default]
    Tcp,
    Udp,
    Unix,
}

impl Proto {
    pub fn as_str(self) -> &'static str {
        match self {
            Proto::Tcp => "tcp",
            Proto::Udp => "udp",
            Proto::Unix => "unix",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[serde(rename_all = "snake_case")]
pub enum Family {
    #[default]
    Ipv4,
    Ipv6,
    Unix,
}

/// Coarse socket state. TCP states are folded; UDP/unix use `bound` / `connected`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum SockState {
    Listen,
    Established,
    /// SYN sent / received.
    Opening,
    /// FIN_WAIT_*, CLOSE_WAIT, CLOSING, LAST_ACK, TIME_WAIT.
    Closing,
    Closed,
    /// UDP / unix: bound, not connected.
    Bound,
    /// UDP / unix: connected to a peer.
    Connected,
    #[default]
    Unknown,
}

/// Class of an IP address. Exports carry the class of a foreign address, never the address.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[serde(rename_all = "snake_case")]
pub enum AddrClass {
    /// Wildcard (0.0.0.0 / ::).
    Any,
    Loopback,
    /// RFC 1918, CGNAT 100.64/10 (Tailscale), IPv6 ULA fc00::/7.
    Private,
    LinkLocal,
    Multicast,
    Public,
    #[default]
    Unknown,
}

impl AddrClass {
    pub fn as_str(self) -> &'static str {
        match self {
            AddrClass::Any => "any",
            AddrClass::Loopback => "loopback",
            AddrClass::Private => "private",
            AddrClass::LinkLocal => "link_local",
            AddrClass::Multicast => "multicast",
            AddrClass::Public => "public",
            AddrClass::Unknown => "unknown",
        }
    }
}

/// Classifies an address (IPv4-mapped IPv6 addresses are classified as IPv4).
pub fn classify_ip(ip: IpAddr) -> AddrClass {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            if v.is_unspecified() {
                AddrClass::Any
            } else if v.is_loopback() {
                AddrClass::Loopback
            } else if v.is_private() || (o[0] == 100 && (o[1] & 0xc0) == 64) {
                AddrClass::Private
            } else if v.is_link_local() {
                AddrClass::LinkLocal
            } else if v.is_multicast() || v.is_broadcast() {
                AddrClass::Multicast
            } else {
                AddrClass::Public
            }
        }
        IpAddr::V6(v) => {
            if let Some(m) = v.to_ipv4_mapped() {
                return classify_ip(IpAddr::V4(m));
            }
            let s = v.segments();
            if v.is_unspecified() {
                AddrClass::Any
            } else if v.is_loopback() {
                AddrClass::Loopback
            } else if (s[0] & 0xfe00) == 0xfc00 {
                AddrClass::Private
            } else if (s[0] & 0xffc0) == 0xfe80 {
                AddrClass::LinkLocal
            } else if v.is_multicast() {
                AddrClass::Multicast
            } else {
                AddrClass::Public
            }
        }
    }
}

/// Classifies an address given as text; `Unknown` when it does not parse.
pub fn classify_text(addr: &str) -> AddrClass {
    addr.trim_matches(|c| c == '[' || c == ']')
        .parse::<IpAddr>()
        .map(classify_ip)
        .unwrap_or(AddrClass::Unknown)
}

/// This machine's end of a socket.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Endpoint {
    /// Address text ("127.0.0.1", "::", "192.168.1.20"): this machine's own address.
    pub addr: String,
    pub port: u16,
    pub class: AddrClass,
}

/// The foreign end of a socket: class and port only (no address, SPEC §13).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Peer {
    pub port: u16,
    pub class: AddrClass,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// One socket held by a process (current user's processes, own network namespace).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Socket {
    pub owner: ProcId,
    pub proto: Proto,
    pub family: Family,
    pub state: SockState,
    pub local: Option<Endpoint>,
    pub remote: Option<Peer>,
    /// Unix: the bound path (or abstract name, prefixed `@`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Unix: path of the socket this one is connected to (macOS).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_path: Option<String>,
    /// Opaque kernel handle (macOS pcb, Linux inode), for de-duplicating a socket shared by several
    /// processes and for unix peer matching. Never exported.
    #[serde(skip_serializing)]
    pub handle: Option<u64>,
    /// Opaque kernel handle of the connected peer (macOS unix sockets). Never exported.
    #[serde(skip_serializing)]
    pub peer_handle: Option<u64>,
    /// Read in an earlier sample of the rotation (SPEC §6.2), not this one.
    #[serde(skip_serializing_if = "is_false")]
    pub stale: bool,
}

/// A process whose sockets could not be read, and why.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct NetGap {
    pub pid: u32,
    pub reason: String,
}

// ---------------------------------------------------------------------------------------------------------
// Derived views
// ---------------------------------------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[serde(rename_all = "snake_case")]
pub enum BindScope {
    Loopback,
    /// 0.0.0.0 / :: — reachable from every network the machine is on.
    AllInterfaces,
    /// One specific non-loopback address.
    #[default]
    Specific,
}

impl BindScope {
    pub fn as_str(self) -> &'static str {
        match self {
            BindScope::Loopback => "loopback",
            BindScope::AllInterfaces => "all interfaces",
            BindScope::Specific => "specific",
        }
    }
}

/// What kind of server holds a listener (from the group kind, the model-server adapters and argv).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[serde(rename_all = "snake_case")]
pub enum ServerRole {
    ModelServer,
    McpServer,
    DevServer,
    Tunnel,
    /// Container port publisher (docker-proxy, Docker Desktop, vpnkit, gvproxy).
    Container,
    #[default]
    Other,
}

impl ServerRole {
    pub fn as_str(self) -> &'static str {
        match self {
            ServerRole::ModelServer => "model server",
            ServerRole::McpServer => "MCP server",
            ServerRole::DevServer => "dev server",
            ServerRole::Tunnel => "tunnel",
            ServerRole::Container => "container port",
            ServerRole::Other => "other",
        }
    }
}

/// A container port published on the host (from `docker-proxy` argv).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Published {
    /// e.g. "docker-proxy".
    pub runtime: String,
    pub host_port: u16,
    pub container_port: Option<u16>,
}

/// A listening socket and what it serves.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Listener {
    pub owner: ProcId,
    /// Process name.
    pub process: String,
    pub group_id: Option<String>,
    pub group_label: Option<String>,
    pub group_kind: Option<GroupKind>,
    pub proto: Proto,
    /// 0 for unix sockets.
    pub port: u16,
    /// Unix sockets: the path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Bind addresses (one per family when dual-stack), e.g. ["0.0.0.0", "::"].
    pub addrs: Vec<String>,
    pub scope: BindScope,
    pub role: ServerRole,
    /// How long it has existed: the process age (the socket's own open time is not visible), estimate.
    pub age_s: Measured<u64>,
    /// Connections currently accepted on this port by the owning process / group (TCP; unix on macOS).
    pub clients: Measured<u32>,
    /// Groups connected over loopback / unix (ids), excluding the listener's own group.
    pub client_groups: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published: Option<Published>,
    /// Read in an earlier sample of the rotation.
    #[serde(skip_serializing_if = "is_false")]
    pub stale: bool,
}

impl Listener {
    /// A model, MCP or dev server or a container port bound to every interface: reachable from the
    /// network, the exposure the findings are about.
    pub fn is_exposed_server(&self) -> bool {
        self.scope == BindScope::AllInterfaces
            && matches!(
                self.role,
                ServerRole::ModelServer
                    | ServerRole::McpServer
                    | ServerRole::DevServer
                    | ServerRole::Container
            )
    }

    /// Display order shared by `oomtop ports` and the TUI Network view, answer first: exposed servers, then
    /// servers with a known role, then what you run (agents, model servers, build daemons, sandboxes, loose
    /// programs), then apps, then the system, then unix sockets (local IPC, not ports); by port within each.
    pub fn display_rank(&self) -> (u8, u16) {
        let tier = if self.proto == Proto::Unix {
            5
        } else if self.is_exposed_server() {
            0
        } else if self.role != ServerRole::Other {
            1
        } else {
            match self.group_kind {
                Some(GroupKind::App) => 3,
                Some(GroupKind::System) | None => 4,
                Some(_) => 2,
            }
        };
        (tier, self.port)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[serde(rename_all = "snake_case")]
pub enum TunnelKind {
    #[default]
    KubectlPortForward,
    /// `ssh -L`: local port forwarded to a remote target.
    SshLocal,
    /// `ssh -R`: remote port forwarded back to this machine.
    SshRemote,
    /// `ssh -D`: SOCKS proxy.
    SshDynamic,
    Ngrok,
    Cloudflared,
    TailscaleFunnel,
    TailscaleServe,
}

impl TunnelKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TunnelKind::KubectlPortForward => "kubectl port-forward",
            TunnelKind::SshLocal => "ssh -L",
            TunnelKind::SshRemote => "ssh -R",
            TunnelKind::SshDynamic => "ssh -D",
            TunnelKind::Ngrok => "ngrok",
            TunnelKind::Cloudflared => "cloudflared",
            TunnelKind::TailscaleFunnel => "tailscale funnel",
            TunnelKind::TailscaleServe => "tailscale serve",
        }
    }

    /// Publishes a local port to the internet (not just to one remote peer).
    pub fn is_public(self) -> bool {
        matches!(
            self,
            TunnelKind::Ngrok | TunnelKind::Cloudflared | TunnelKind::TailscaleFunnel
        )
    }
}

/// A port forward or tunnel recognised from a process's argv. Host names are never kept: ports only.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Tunnel {
    pub owner: ProcId,
    pub process: String,
    pub group_id: Option<String>,
    pub group_label: Option<String>,
    pub kind: TunnelKind,
    /// Local ports it listens on (argv and/or sockets).
    pub listen_ports: Vec<u16>,
    /// Local port being published (ngrok/cloudflared/tailscale/ssh -R) or the remote target port (-L,
    /// kubectl), when the argv says.
    pub target_port: Option<u16>,
    pub age_s: Measured<u64>,
    /// Clients on its local listeners; unavailable when the other side is remote (-R, ngrok, …).
    pub clients: Measured<u32>,
    /// Age ≥ [`STALE_AFTER_S`] and no clients.
    pub stale: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    /// A model / MCP / dev server or tunnel listening on all interfaces.
    #[default]
    Exposed,
    /// A dev / model / MCP server listening for ≥ 1 h with no client connected now.
    IdleListener,
    /// A tunnel / port forward ≥ 1 h old with no client connected now.
    StaleTunnel,
    /// ngrok / cloudflared / tailscale funnel publishing a local port to the internet.
    PublicTunnel,
    /// The same port bound by several owners on overlapping addresses.
    PortConflict,
}

/// A typed network finding with a plain sentence and, where there is one, the fix.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct NetFinding {
    pub kind: FindingKind,
    pub owner: Option<ProcId>,
    pub group_id: Option<String>,
    /// Group label, else the process name.
    pub label: String,
    pub proto: Proto,
    pub port: Option<u16>,
    pub sentence: String,
    pub fix: Option<String>,
}

/// One owner of a conflicting port.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct ConflictOwner {
    pub owner: ProcId,
    pub process: String,
    pub group_id: Option<String>,
    pub addr: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct PortConflict {
    pub proto: Proto,
    pub port: u16,
    pub owners: Vec<ConflictOwner>,
}

/// A row or column of the link matrix. `group_id: None` = the other end is not visible (another user's
/// process, another network namespace, or not read yet).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct LinkNode {
    pub group_id: Option<String>,
    pub label: String,
    pub kind: Option<GroupKind>,
}

/// Aggregated connections from one client group to one server group over one port / unix path.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Link {
    /// Index into [`LinkMatrix::clients`].
    pub client: usize,
    /// Index into [`LinkMatrix::servers`].
    pub server: usize,
    pub via: Proto,
    /// TCP: the server port.
    pub port: Option<u16>,
    /// Unix: the server's socket path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub connections: u32,
}

/// Client × server matrix: `counts[c][s]` = connections from `clients[c]` to `servers[s]` (all ports).
/// Rows and columns are ordered by total connections, descending, then label.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct LinkMatrix {
    pub clients: Vec<LinkNode>,
    pub servers: Vec<LinkNode>,
    pub counts: Vec<Vec<u32>>,
    pub links: Vec<Link>,
}

/// Network view of a snapshot. `sockets`/`gaps`/`collected`/`source`/`quality`/`unix_peers` come from the
/// collector; everything else is computed by [`analyze`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Net {
    /// A socket source ran (false: no data; everything below is empty and must not be read as "none").
    pub collected: bool,
    /// e.g. "proc_pidfdinfo(PROC_PIDFDSOCKETINFO)", "/proc/<pid>/fd + /proc/net/{tcp,tcp6,udp,udp6,unix}".
    pub source: String,
    /// `exact` when every process was read this sample; `estimate` when some come from earlier reads of the
    /// rotation; `unavailable(reason)` when nothing could be read.
    pub quality: Quality,
    /// Unix-socket peers are determinable on this OS (macOS yes; Linux procfs no).
    pub unix_peers: bool,
    pub sockets: Vec<Socket>,
    /// Processes of the current user whose sockets could not be read (other network namespace, exited).
    pub gaps: Vec<NetGap>,
    /// Other users' processes, whose sockets are not readable without root (not listed in `gaps`).
    pub other_users: u32,
    pub listeners: Vec<Listener>,
    pub tunnels: Vec<Tunnel>,
    pub findings: Vec<NetFinding>,
    pub conflicts: Vec<PortConflict>,
    pub links: LinkMatrix,
    /// Group id → client connections it serves from outside the group (remote, or other local groups).
    pub clients_connected: BTreeMap<String, u32>,
}

impl Net {
    /// Not collected: left out of JSON.
    pub fn is_empty(&self) -> bool {
        !self.collected && self.sockets.is_empty() && self.gaps.is_empty()
    }
}

/// Clients a group currently serves (reclaim safety: "N clients connected"). `None` when socket data was
/// not collected; `Some(0)` when it was and nobody is connected.
pub fn clients_connected(s: &Snapshot, group_id: &str) -> Option<u32> {
    if !s.net.collected {
        return None;
    }
    Some(s.net.clients_connected.get(group_id).copied().unwrap_or(0))
}

// ---------------------------------------------------------------------------------------------------------
// Tunnel / role recognition (argv)
// ---------------------------------------------------------------------------------------------------------

fn base(s: &str) -> &str {
    s.rsplit('/').next().unwrap_or(s)
}

fn parse_port(s: &str) -> Option<u16> {
    s.parse::<u16>().ok().filter(|p| *p > 0)
}

/// Parses an ssh forward spec (`[bind:]port[:host:hostport]`, IPv6 in brackets) into
/// `(first port, last port)`; host names are discarded.
fn ssh_spec_ports(spec: &str) -> (Option<u16>, Option<u16>) {
    let mut parts: Vec<&str> = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    for (i, c) in spec.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            ':' | '/' if depth == 0 => {
                parts.push(&spec[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&spec[start..]);
    let ports: Vec<u16> = parts.iter().filter_map(|p| parse_port(p)).collect();
    (
        ports.first().copied(),
        ports.last().copied().filter(|_| ports.len() > 1),
    )
}

/// Recognises a tunnel / port forward from argv: `(kind, local listen ports, target port)`. One process
/// can hold several forwards; the first kind wins and all ports are collected.
pub fn recognise_tunnel(argv: &[String], name: &str) -> Option<(TunnelKind, Vec<u16>, Option<u16>)> {
    let exe = argv.first().map(|a| base(a)).unwrap_or(name);
    let exe = if exe.is_empty() { base(name) } else { exe };
    let args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    let has = |w: &str| args.contains(&w);
    match exe {
        "kubectl" | "oc" if has("port-forward") => {
            let mut listen = Vec::new();
            let mut target = None;
            let pf = args.iter().position(|a| *a == "port-forward").unwrap_or(0);
            for a in args.iter().skip(pf + 1).filter(|a| !a.starts_with('-')) {
                // "8080:80", ":80", "8080"
                if a.chars().all(|c| c.is_ascii_digit() || c == ':') && !a.is_empty() {
                    let (l, r) = a.split_once(':').unwrap_or((a, a));
                    if let Some(p) = parse_port(l) {
                        listen.push(p);
                    }
                    if target.is_none() {
                        target = parse_port(r);
                    }
                }
            }
            Some((TunnelKind::KubectlPortForward, listen, target))
        }
        "ssh" | "autossh" => {
            let mut kind = None;
            let mut listen = Vec::new();
            let mut target = None;
            let mut i = 0;
            while i < args.len() {
                let a = args[i];
                for (flag, k) in [
                    ("-L", TunnelKind::SshLocal),
                    ("-R", TunnelKind::SshRemote),
                    ("-D", TunnelKind::SshDynamic),
                ] {
                    let spec = if a == flag {
                        i += 1;
                        args.get(i).copied()
                    } else if a.starts_with(flag) && a.len() > 2 {
                        Some(&a[2..])
                    } else {
                        None
                    };
                    let Some(spec) = spec else { continue };
                    kind.get_or_insert(k);
                    let (first, last) = ssh_spec_ports(spec);
                    match k {
                        TunnelKind::SshRemote => {
                            // remote port : local host : local port — this machine's side is the target.
                            if target.is_none() {
                                target = last;
                            }
                        }
                        _ => {
                            if let Some(p) = first {
                                listen.push(p);
                            }
                            if target.is_none() {
                                target = last;
                            }
                        }
                    }
                    break;
                }
                i += 1;
            }
            kind.map(|k| (k, listen, target))
        }
        "ngrok" => {
            let target = args
                .iter()
                .rev()
                .find_map(|a| parse_port(a).or_else(|| a.rsplit(':').next().and_then(parse_port)));
            Some((TunnelKind::Ngrok, Vec::new(), target))
        }
        "cloudflared" if has("tunnel") || has("access") => {
            let url = args
                .iter()
                .enumerate()
                .find_map(|(i, a)| match a.strip_prefix("--url=") {
                    Some(v) => Some(v),
                    None if *a == "--url" => args.get(i + 1).copied(),
                    None => None,
                });
            let target = url.and_then(|v| v.trim_end_matches('/').rsplit(':').next().and_then(parse_port));
            Some((TunnelKind::Cloudflared, Vec::new(), target))
        }
        "tailscale" if has("funnel") || has("serve") => {
            let kind = if has("funnel") {
                TunnelKind::TailscaleFunnel
            } else {
                TunnelKind::TailscaleServe
            };
            let target = args.iter().rev().find_map(|a| {
                parse_port(a).or_else(|| {
                    a.rsplit(':')
                        .next()
                        .and_then(|p| parse_port(p.trim_end_matches('/')))
                })
            });
            Some((kind, Vec::new(), target))
        }
        _ => None,
    }
}

fn lower_argv(argv: &[String], name: &str) -> String {
    let mut s = name.to_ascii_lowercase();
    for a in argv.iter().take(16) {
        s.push(' ');
        s.push_str(&a.to_ascii_lowercase());
    }
    s
}

/// Dev servers recognised from argv (lower-cased, space-joined: name + argv).
fn is_dev_server(cmd: &str) -> bool {
    const PATTERNS: &[&str] = &[
        "vite",
        "next dev",
        "next-server",
        "webpack serve",
        "webpack-dev-server",
        "react-scripts start",
        "http.server",
        "simplehttpserver",
        "flask run",
        "uvicorn",
        "gunicorn",
        "hypercorn",
        "runserver",
        "rails server",
        "rails s",
        "puma",
        "jupyter",
        "ipykernel",
        "streamlit",
        "gradio",
        "hugo server",
        "jekyll serve",
        "mkdocs serve",
        "php -s",
        "live-server",
        "http-server",
        "storybook",
        "parcel",
        "astro dev",
        "nuxt dev",
        "esbuild --serve",
        "npm run dev",
        "pnpm dev",
        "pnpm run dev",
        "yarn dev",
        "bun run dev",
        "bun --hot",
        "deno task dev",
        "nodemon",
        "air ",
    ];
    PATTERNS.iter().any(|p| cmd.contains(p))
}

fn is_mcp_server(cmd: &str) -> bool {
    cmd.contains("mcp-server")
        || cmd.contains("mcp_server")
        || cmd.contains("server-mcp")
        || cmd.contains("@modelcontextprotocol")
        || cmd.contains("fastmcp")
        || cmd.contains("mcp-proxy")
        || cmd.contains("mcp serve")
        || cmd
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| w == "mcp")
}

fn is_container_publisher(name: &str, cmd: &str) -> bool {
    matches!(
        base(name),
        "docker-proxy" | "com.docker.backend" | "com.docker.vpnkit" | "vpnkit" | "gvproxy" | "rootlessport"
    ) || cmd.contains("docker-proxy")
}

/// `docker-proxy -proto tcp -host-ip 0.0.0.0 -host-port 8080 -container-ip … -container-port 80`.
fn docker_proxy_mapping(argv: &[String]) -> Option<Published> {
    if !argv.first().is_some_and(|a| base(a) == "docker-proxy") {
        return None;
    }
    let get = |flag: &str| {
        argv.iter()
            .position(|a| a == flag || a.trim_start_matches('-') == flag.trim_start_matches('-'))
            .and_then(|i| argv.get(i + 1))
            .and_then(|v| parse_port(v))
    };
    Some(Published {
        runtime: "docker-proxy".into(),
        host_port: get("-host-port")?,
        container_port: get("-container-port"),
    })
}

// ---------------------------------------------------------------------------------------------------------
// analyze
// ---------------------------------------------------------------------------------------------------------

struct Owner<'a> {
    id: ProcId,
    name: &'a str,
    argv: &'a [String],
    group: Option<usize>,
    model_server: bool,
}

fn scope_of(class: AddrClass) -> BindScope {
    match class {
        AddrClass::Any => BindScope::AllInterfaces,
        AddrClass::Loopback => BindScope::Loopback,
        _ => BindScope::Specific,
    }
}

fn ephemeral(os: crate::model::OsKind, port: u16) -> bool {
    match os {
        crate::model::OsKind::Linux => (32768..=60999).contains(&port),
        _ => port >= 49152,
    }
}

fn human_age(s: u64) -> String {
    if s >= 86_400 {
        format!("{} d", s / 86_400)
    } else if s >= 3600 {
        format!("{} h", s / 3600)
    } else if s >= 60 {
        format!("{} min", s / 60)
    } else {
        format!("{s} s")
    }
}

/// Computes listeners, tunnels, findings, conflicts, links and per-group clients from `s.net.sockets`
/// and the attributed groups, and sets `Process::listening_no_clients`. Pure; run after attribution.
pub fn analyze(s: &mut Snapshot) {
    let net = std::mem::take(&mut s.net);
    let mut net = analyze_net(s, net);
    // Processes: listening (TCP/UDP) with no clients.
    let mut listening: HashMap<ProcId, bool> = HashMap::new();
    for l in net.listeners.iter().filter(|l| l.proto == Proto::Tcp) {
        let has = l.clients.value.unwrap_or(0) > 0;
        let e = listening.entry(l.owner).or_insert(false);
        *e |= has;
    }
    for p in &mut s.processes {
        p.listening_no_clients = if net.collected {
            listening.get(&p.id).map(|has| !*has)
        } else {
            p.listening_no_clients
        };
    }
    net.sockets.shrink_to_fit();
    s.net = net;
}

fn analyze_net(s: &Snapshot, mut net: Net) -> Net {
    net.listeners.clear();
    net.tunnels.clear();
    net.findings.clear();
    net.conflicts.clear();
    net.links = LinkMatrix::default();
    net.clients_connected.clear();
    if !net.collected {
        return net;
    }
    let now = s.taken_at_ms;

    // Group of every process, model-server pids.
    let mut group_of: HashMap<ProcId, usize> = HashMap::new();
    for (gi, g) in s.groups.iter().enumerate() {
        for m in &g.members {
            group_of.insert(m.id, gi);
        }
    }
    let model_pids: HashSet<ProcId> = s
        .model_servers
        .iter()
        .flat_map(|m| m.pids.iter().copied())
        .collect();
    let by_pid: HashMap<u32, usize> = s
        .processes
        .iter()
        .enumerate()
        .map(|(i, p)| (p.id.pid, i))
        .collect();
    // Resolve socket owners to the process list's identities (same pid, start within the slack).
    let resolve = |id: ProcId| -> Option<Owner> {
        let p = &s.processes[*by_pid.get(&id.pid)?];
        if id.start_time != 0
            && p.id.start_time != 0
            && p.id.start_time.abs_diff(id.start_time) > START_SLACK_MS
        {
            return None; // pid reused
        }
        Some(Owner {
            id: p.id,
            name: &p.name,
            argv: &p.cmdline,
            group: group_of.get(&p.id).copied(),
            model_server: model_pids.contains(&p.id),
        })
    };
    let mut sockets = std::mem::take(&mut net.sockets);
    sockets.retain_mut(|sk| match resolve(sk.owner) {
        Some(o) => {
            sk.owner = o.id;
            true
        }
        None => false,
    });
    let owner = |id: ProcId| resolve(id);
    let age_of = |id: ProcId| -> Measured<u64> {
        if id.start_time == 0 || now == 0 {
            Measured::unavailable("process start time", "unknown")
        } else {
            Measured::estimate(
                now.saturating_sub(id.start_time) / 1000,
                "process age (the socket's own open time is not visible)",
            )
        }
    };
    let group_id = |g: Option<usize>| g.map(|i| s.groups[i].id.clone());
    let group_label = |g: Option<usize>| g.map(|i| s.groups[i].label.clone());
    let group_kind = |g: Option<usize>| g.map(|i| s.groups[i].kind);
    let same_owner =
        |a: &Owner, b: ProcId, bg: Option<usize>| a.id == b || (a.group.is_some() && a.group == bg);

    // De-duplicate sockets shared by several processes (inherited fds): first owner wins for listeners.
    let mut seen_handles: HashSet<(Proto, u64)> = HashSet::new();
    let unique: Vec<&Socket> = sockets
        .iter()
        .filter(|sk| match sk.handle {
            Some(h) => seen_handles.insert((sk.proto, h)),
            None => true,
        })
        .collect();

    // ---- listeners ----
    // key: (owner, proto, port or path, scope) → listener index
    let mut lkey: HashMap<(ProcId, Proto, u16, Option<String>, BindScope), usize> = HashMap::new();
    let mut listeners: Vec<Listener> = Vec::new();
    for sk in &unique {
        let is_listener = match sk.proto {
            Proto::Tcp => sk.state == SockState::Listen,
            Proto::Udp => {
                sk.state == SockState::Bound
                    && sk.remote.is_none()
                    && sk.local.as_ref().is_some_and(|l| {
                        l.port != 0 && !ephemeral(s.host.os, l.port) && l.class != AddrClass::Multicast
                    })
            }
            Proto::Unix => sk.state == SockState::Listen && sk.path.is_some(),
        };
        if !is_listener {
            continue;
        }
        let Some(o) = owner(sk.owner) else { continue };
        let (port, addr, class) = match &sk.local {
            Some(l) => (l.port, l.addr.clone(), l.class),
            None => (0, String::new(), AddrClass::Unknown),
        };
        let scope = if sk.proto == Proto::Unix {
            BindScope::Loopback
        } else {
            scope_of(class)
        };
        let key = (o.id, sk.proto, port, sk.path.clone(), scope);
        if let Some(&i) = lkey.get(&key) {
            let l: &mut Listener = &mut listeners[i];
            if !addr.is_empty() && !l.addrs.contains(&addr) {
                l.addrs.push(addr);
            }
            l.stale &= sk.stale;
            continue;
        }
        let cmd = lower_argv(o.argv, o.name);
        let tunnel = recognise_tunnel(o.argv, o.name).is_some();
        let role = if o.model_server || group_kind(o.group) == Some(GroupKind::ModelServer) {
            ServerRole::ModelServer
        } else if tunnel {
            ServerRole::Tunnel
        } else if is_container_publisher(o.name, &cmd) {
            ServerRole::Container
        } else if is_mcp_server(&cmd) {
            ServerRole::McpServer
        } else if is_dev_server(&cmd) {
            ServerRole::DevServer
        } else {
            ServerRole::Other
        };
        let published = docker_proxy_mapping(o.argv).filter(|p| p.host_port == port);
        lkey.insert(key, listeners.len());
        listeners.push(Listener {
            owner: o.id,
            process: o.name.to_string(),
            group_id: group_id(o.group),
            group_label: group_label(o.group),
            group_kind: group_kind(o.group),
            proto: sk.proto,
            port,
            path: sk.path.clone(),
            addrs: if addr.is_empty() { Vec::new() } else { vec![addr] },
            scope,
            role,
            age_s: age_of(o.id),
            clients: Measured::default(),
            client_groups: Vec::new(),
            published,
            stale: sk.stale,
        });
    }

    // ---- loopback / unix links and per-listener clients ----
    let tcp_listen_ports: HashSet<u16> = listeners
        .iter()
        .filter(|l| l.proto == Proto::Tcp)
        .map(|l| l.port)
        .collect();
    // Server-side accepted sockets: established TCP whose local port is a listening port.
    // Client-side loopback sockets: established TCP to a loopback listening port.
    let mut server_side: HashMap<(u16, u16), ProcId> = HashMap::new(); // (server port, client port) → owner
    let mut client_side: HashMap<(u16, u16), ProcId> = HashMap::new();
    let mut accepted: Vec<(&Socket, u16)> = Vec::new(); // established server-side sockets with their port
    let mut any_stale = false;
    for sk in &unique {
        any_stale |= sk.stale;
        if sk.proto != Proto::Tcp || sk.state != SockState::Established {
            continue;
        }
        let (Some(l), Some(r)) = (&sk.local, &sk.remote) else {
            continue;
        };
        if tcp_listen_ports.contains(&l.port) {
            accepted.push((sk, l.port));
            if r.class == AddrClass::Loopback {
                server_side.insert((l.port, r.port), sk.owner);
            }
        } else if r.class == AddrClass::Loopback {
            client_side.insert((r.port, l.port), sk.owner);
        }
    }
    let quality_note = if any_stale {
        (
            Quality::Estimate,
            "accepted connections on the port (some processes from an earlier read)",
        )
    } else {
        (Quality::Exact, "accepted connections on the port")
    };
    // Per listener: accepted connections owned by the listener's process or group on that port.
    let mut served: BTreeMap<String, u32> = BTreeMap::new();
    for l in listeners.iter_mut() {
        if l.proto != Proto::Tcp {
            continue;
        }
        let lg = l.group_id.clone();
        let o_group = lg
            .as_ref()
            .and_then(|id| s.groups.iter().position(|g| &g.id == id));
        let lo = Owner {
            id: l.owner,
            name: "",
            argv: &[],
            group: o_group,
            model_server: false,
        };
        let mut n = 0u32;
        let mut outside = 0u32;
        for (sk, port) in &accepted {
            if *port != l.port || !same_owner(&lo, sk.owner, group_of.get(&sk.owner).copied()) {
                continue;
            }
            // the address must be compatible with the bind (a specific bind only accepts on that address)
            if l.scope != BindScope::AllInterfaces {
                if let Some(loc) = &sk.local {
                    if !l.addrs.iter().any(|a| a == &loc.addr) && !l.addrs.is_empty() {
                        let mapped = loc.addr.strip_prefix("::ffff:").unwrap_or(&loc.addr);
                        if !l.addrs.iter().any(|a| a == mapped) {
                            continue;
                        }
                    }
                }
            }
            n += 1;
            let r = sk.remote.unwrap_or_default();
            let client_group = if r.class == AddrClass::Loopback {
                client_side
                    .get(&(l.port, r.port))
                    .and_then(|c| group_of.get(c).copied())
            } else {
                None
            };
            let same_group = client_group.is_some() && client_group == o_group;
            if !same_group {
                outside += 1;
            }
            if let Some(cg) = client_group.filter(|_| !same_group) {
                let id = s.groups[cg].id.clone();
                if !l.client_groups.contains(&id) {
                    l.client_groups.push(id);
                }
            }
        }
        l.clients = Measured {
            value: Some(n),
            source: quality_note.1.into(),
            quality: if l.stale {
                Quality::Estimate
            } else {
                quality_note.0.clone()
            },
        };
        if let Some(id) = lg {
            *served.entry(id).or_insert(0) += outside;
        }
    }
    // Unix listeners (macOS: peers known): clients = connected sockets whose peer path is this path.
    if net.unix_peers {
        for l in listeners.iter_mut().filter(|l| l.proto == Proto::Unix) {
            let n = unique
                .iter()
                .filter(|sk| sk.proto == Proto::Unix && sk.peer_path.is_some() && sk.peer_path == l.path)
                .count() as u32;
            l.clients = Measured::exact(n, "unix sockets connected to the path");
        }
    } else {
        for l in listeners.iter_mut().filter(|l| l.proto == Proto::Unix) {
            l.clients = Measured::unavailable("/proc/net/unix", "unix peers are not visible in procfs");
        }
    }
    for l in listeners.iter_mut().filter(|l| l.proto == Proto::Udp) {
        l.clients = Measured::unavailable("udp", "connectionless");
    }

    // Link aggregation (group → group).
    let node_of = |pid: Option<ProcId>| -> LinkNode {
        match pid.and_then(owner) {
            Some(o) => match o.group {
                Some(g) => LinkNode {
                    group_id: Some(s.groups[g].id.clone()),
                    label: s.groups[g].label.clone(),
                    kind: Some(s.groups[g].kind),
                },
                None => LinkNode {
                    group_id: None,
                    label: format!("{} (pid {})", o.name, o.id.pid),
                    kind: None,
                },
            },
            None => LinkNode {
                group_id: None,
                label: "not visible".into(),
                kind: None,
            },
        }
    };
    // (client node label key, server node key, via, port, path) → count
    type AggKey = (String, String, Proto, Option<u16>, Option<String>);
    let mut agg: BTreeMap<AggKey, (LinkNode, LinkNode, u32)> = BTreeMap::new();
    let mut add = |c: LinkNode, sv: LinkNode, via: Proto, port: Option<u16>, path: Option<String>| {
        if c.group_id.is_some() && c.group_id == sv.group_id {
            return; // inside one group
        }
        let ck = c.group_id.clone().unwrap_or_else(|| format!("~{}", c.label));
        let sk = sv.group_id.clone().unwrap_or_else(|| format!("~{}", sv.label));
        let e = agg.entry((ck, sk, via, port, path)).or_insert((c, sv, 0));
        e.2 += 1;
    };
    let mut keys: BTreeSet<(u16, u16)> = server_side.keys().copied().collect();
    keys.extend(client_side.keys().copied());
    for k in keys {
        let c = client_side.get(&k).copied();
        let sv = server_side.get(&k).copied();
        let sv_node = match sv {
            Some(_) => node_of(sv),
            None => {
                // client visible, server not: name the port's listener if we know it, else "not visible"
                let l = listeners.iter().find(|l| l.proto == Proto::Tcp && l.port == k.0);
                match l {
                    Some(l) => LinkNode {
                        group_id: l.group_id.clone(),
                        label: l.group_label.clone().unwrap_or_else(|| l.process.clone()),
                        kind: l.group_kind,
                    },
                    None => LinkNode {
                        group_id: None,
                        label: format!("port {} (not visible)", k.0),
                        kind: None,
                    },
                }
            }
        };
        add(node_of(c), sv_node, Proto::Tcp, Some(k.0), None);
    }
    if net.unix_peers {
        let by_handle: HashMap<u64, &Socket> = unique
            .iter()
            .filter(|sk| sk.proto == Proto::Unix)
            .filter_map(|sk| sk.handle.map(|h| (h, *sk)))
            .collect();
        for sk in unique.iter().filter(|sk| sk.proto == Proto::Unix) {
            // Client side: connected to a named path, with no name of its own.
            let (Some(pp), None) = (&sk.peer_path, &sk.path) else {
                continue;
            };
            let server = sk.peer_handle.and_then(|h| by_handle.get(&h)).map(|p| p.owner);
            let sv_node = match server {
                Some(_) => node_of(server),
                None => match listeners
                    .iter()
                    .find(|l| l.proto == Proto::Unix && l.path.as_ref() == Some(pp))
                {
                    Some(l) => LinkNode {
                        group_id: l.group_id.clone(),
                        label: l.group_label.clone().unwrap_or_else(|| l.process.clone()),
                        kind: l.group_kind,
                    },
                    // A system daemon's socket (syslog, mDNSResponder, …) owned by another user: every app
                    // talks to those; as links they would only bury the ones between your groups.
                    None => continue,
                },
            };
            add(
                node_of(Some(sk.owner)),
                sv_node,
                Proto::Unix,
                None,
                Some(pp.clone()),
            );
            if let Some(g) = server.and_then(|p| group_of.get(&p)) {
                let cg = group_of.get(&sk.owner);
                if cg != Some(g) {
                    *served.entry(s.groups[*g].id.clone()).or_insert(0) += 1;
                }
            }
        }
        // Unix client groups on unix listeners.
        for l in listeners.iter_mut().filter(|l| l.proto == Proto::Unix) {
            for sk in unique
                .iter()
                .filter(|sk| sk.proto == Proto::Unix && sk.peer_path.is_some() && sk.peer_path == l.path)
            {
                if let Some(g) = group_of.get(&sk.owner) {
                    let id = &s.groups[*g].id;
                    if Some(id) != l.group_id.as_ref() && !l.client_groups.contains(id) {
                        l.client_groups.push(id.clone());
                    }
                }
            }
        }
    }
    net.links = build_matrix(
        agg.into_iter()
            .map(|((_, _, via, port, path), (c, sv, n))| (c, sv, via, port, path, n))
            .collect(),
    );

    // ---- tunnels ----
    let mut seen_tunnel: HashSet<ProcId> = HashSet::new();
    for p in &s.processes {
        let Some((kind, mut ports, target)) = recognise_tunnel(&p.cmdline, &p.name) else {
            continue;
        };
        if !seen_tunnel.insert(p.id) {
            continue;
        }
        let g = group_of.get(&p.id).copied();
        for l in listeners
            .iter()
            .filter(|l| l.owner == p.id && l.proto == Proto::Tcp)
        {
            if !ports.contains(&l.port) {
                ports.push(l.port);
            }
        }
        ports.sort_unstable();
        ports.dedup();
        let own: Vec<&Listener> = listeners
            .iter()
            .filter(|l| l.owner == p.id && l.proto == Proto::Tcp)
            .collect();
        let clients = match kind {
            TunnelKind::SshRemote
            | TunnelKind::Ngrok
            | TunnelKind::Cloudflared
            | TunnelKind::TailscaleFunnel
            | TunnelKind::TailscaleServe => Measured::unavailable(
                "tunnel",
                "the listening side is remote; its clients are not visible here",
            ),
            _ if own.is_empty() => Measured::unavailable("tunnel", "no local listener seen (not read yet?)"),
            _ => {
                let n: u32 = own.iter().filter_map(|l| l.clients.value).sum();
                let q = own
                    .iter()
                    .fold(Quality::Exact, |q, l| q.worst(l.clients.quality.clone()));
                Measured {
                    value: Some(n),
                    source: "accepted connections on its local ports".into(),
                    quality: q,
                }
            }
        };
        let age = age_of(p.id);
        let stale = clients.value == Some(0) && age.value.unwrap_or(0) >= STALE_AFTER_S;
        net.tunnels.push(Tunnel {
            owner: p.id,
            process: p.name.clone(),
            group_id: group_id(g),
            group_label: group_label(g),
            kind,
            listen_ports: ports,
            target_port: target,
            age_s: age,
            clients,
            stale,
        });
    }

    // ---- findings ----
    let label_of = |l: &Listener| l.group_label.clone().unwrap_or_else(|| l.process.clone());
    let subject_of = |role: ServerRole, label: &str| {
        if label.eq_ignore_ascii_case(role.as_str()) {
            article(role.as_str())
        } else {
            format!("{} {label}", article(role.as_str()))
        }
    };
    for l in &listeners {
        let exposed_role = matches!(
            l.role,
            ServerRole::ModelServer | ServerRole::McpServer | ServerRole::DevServer | ServerRole::Tunnel
        );
        if l.scope == BindScope::AllInterfaces && exposed_role && l.proto != Proto::Unix {
            let label = label_of(l);
            let addr = l.addrs.first().cloned().unwrap_or_else(|| "0.0.0.0".into());
            let fix = match (l.role, l.process.to_ascii_lowercase().as_str()) {
                (_, n) if n.contains("ollama") => {
                    "bind 127.0.0.1 (set OLLAMA_HOST=127.0.0.1 and restart ollama)".to_string()
                }
                (ServerRole::Tunnel, _) => {
                    "bind 127.0.0.1 (drop -g, or put 127.0.0.1:PORT in the forward spec)".into()
                }
                _ => "bind 127.0.0.1 (e.g. --host 127.0.0.1) unless other machines must reach it".into(),
            };
            net.findings.push(NetFinding {
                kind: FindingKind::Exposed,
                owner: Some(l.owner),
                group_id: l.group_id.clone(),
                label: label.clone(),
                proto: l.proto,
                port: Some(l.port),
                sentence: format!(
                    "{} listens on all interfaces ({addr} port {}): any machine on your networks can reach it.",
                    subject_of(l.role, &label),
                    l.port
                ),
                fix: Some(fix),
            });
        }
        let idle_role = matches!(
            l.role,
            ServerRole::ModelServer | ServerRole::McpServer | ServerRole::DevServer
        );
        if idle_role
            && l.proto == Proto::Tcp
            && l.clients.value == Some(0)
            && l.age_s.value.unwrap_or(0) >= STALE_AFTER_S
        {
            let label = label_of(l);
            net.findings.push(NetFinding {
                kind: FindingKind::IdleListener,
                owner: Some(l.owner),
                group_id: l.group_id.clone(),
                label: label.clone(),
                proto: l.proto,
                port: Some(l.port),
                sentence: format!(
                    "{} has listened on port {} for {} and has no client connected now.",
                    subject_of(l.role, &label),
                    l.port,
                    human_age(l.age_s.value.unwrap_or(0))
                ),
                fix: Some("stop it if you are done with it".into()),
            });
        }
    }
    for t in &net.tunnels {
        let label = t.group_label.clone().unwrap_or_else(|| t.process.clone());
        let age = t.age_s.value.unwrap_or(0);
        if t.stale {
            net.findings.push(NetFinding {
                kind: FindingKind::StaleTunnel,
                owner: Some(t.owner),
                group_id: t.group_id.clone(),
                label: label.clone(),
                proto: Proto::Tcp,
                port: t.listen_ports.first().copied(),
                sentence: format!(
                    "{} ({}) has been open for {} with no client connected now.",
                    t.kind.as_str(),
                    t.process,
                    human_age(age)
                ),
                fix: Some("close the forward if you are done with it".into()),
            });
        }
        if t.kind.is_public() {
            let what = t
                .target_port
                .map(|p| format!("local port {p}"))
                .unwrap_or_else(|| "a local service".into());
            net.findings.push(NetFinding {
                kind: FindingKind::PublicTunnel,
                owner: Some(t.owner),
                group_id: t.group_id.clone(),
                label,
                proto: Proto::Tcp,
                port: t.target_port,
                sentence: format!(
                    "{} publishes {what} to the internet (open for {}).",
                    t.kind.as_str(),
                    human_age(age)
                ),
                fix: Some("stop the tunnel when you no longer need it public".into()),
            });
        }
    }

    // ---- conflicts: one TCP port, several owners (different groups), overlapping addresses ----
    let mut by_port: BTreeMap<u16, Vec<&Listener>> = BTreeMap::new();
    for l in listeners.iter().filter(|l| l.proto == Proto::Tcp && l.port != 0) {
        by_port.entry(l.port).or_default().push(l);
    }
    for (port, ls) in by_port {
        let mut owners: Vec<&Listener> = Vec::new();
        for l in &ls {
            let overlaps = ls.iter().any(|o| {
                !std::ptr::eq(*o, *l)
                    && o.owner != l.owner
                    && (o.group_id.is_none() || o.group_id != l.group_id)
                    && addrs_overlap(&o.addrs, &l.addrs)
            });
            if overlaps {
                owners.push(l);
            }
        }
        if owners.len() < 2 {
            continue;
        }
        let names: Vec<String> = owners.iter().map(|l| label_of(l)).collect();
        net.findings.push(NetFinding {
            kind: FindingKind::PortConflict,
            owner: owners.first().map(|l| l.owner),
            group_id: owners.first().and_then(|l| l.group_id.clone()),
            label: names.join(", "),
            proto: Proto::Tcp,
            port: Some(port),
            sentence: format!(
                "Port {port} is bound by {} owners ({}): which one answers depends on the address used.",
                owners.len(),
                names.join(", ")
            ),
            fix: Some("move one of them to another port".into()),
        });
        net.conflicts.push(PortConflict {
            proto: Proto::Tcp,
            port,
            owners: owners
                .iter()
                .map(|l| ConflictOwner {
                    owner: l.owner,
                    process: l.process.clone(),
                    group_id: l.group_id.clone(),
                    addr: l.addrs.join(", "),
                })
                .collect(),
        });
    }

    listeners.sort_by(|a, b| {
        (a.proto, a.port, &a.path, a.owner.pid).cmp(&(b.proto, b.port, &b.path, b.owner.pid))
    });
    net.findings.sort_by_key(|f| f.kind);
    net.listeners = listeners;
    net.clients_connected = served;
    net.sockets = sockets;
    net
}

fn article(role: &str) -> String {
    let r = if role == "other" { "server" } else { role };
    let first = r.chars().next().unwrap_or('x').to_ascii_lowercase();
    let a = if "aeiou".contains(first) || r.starts_with("MCP") {
        "An"
    } else {
        "A"
    };
    format!("{a} {r}")
}

fn addrs_overlap(a: &[String], b: &[String]) -> bool {
    let any = |v: &[String]| v.iter().any(|x| classify_text(x) == AddrClass::Any) || v.is_empty();
    if any(a) || any(b) {
        return true;
    }
    let norm = |x: &String| x.strip_prefix("::ffff:").unwrap_or(x).to_string();
    a.iter().any(|x| b.iter().any(|y| norm(x) == norm(y)))
}

type Edge = (LinkNode, LinkNode, Proto, Option<u16>, Option<String>, u32);

fn build_matrix(edges: Vec<Edge>) -> LinkMatrix {
    let key = |n: &LinkNode| n.group_id.clone().unwrap_or_else(|| format!("~{}", n.label));
    let mut ctot: HashMap<String, (LinkNode, u32)> = HashMap::new();
    let mut stot: HashMap<String, (LinkNode, u32)> = HashMap::new();
    for (c, s, _, _, _, n) in &edges {
        ctot.entry(key(c)).or_insert((c.clone(), 0)).1 += n;
        stot.entry(key(s)).or_insert((s.clone(), 0)).1 += n;
    }
    let order = |m: HashMap<String, (LinkNode, u32)>| {
        let mut v: Vec<(String, LinkNode, u32)> = m.into_iter().map(|(k, (n, c))| (k, n, c)).collect();
        v.sort_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| a.1.label.cmp(&b.1.label))
                .then_with(|| a.0.cmp(&b.0))
        });
        v
    };
    let clients = order(ctot);
    let servers = order(stot);
    let ci: HashMap<&String, usize> = clients.iter().enumerate().map(|(i, c)| (&c.0, i)).collect();
    let si: HashMap<&String, usize> = servers.iter().enumerate().map(|(i, c)| (&c.0, i)).collect();
    let mut counts = vec![vec![0u32; servers.len()]; clients.len()];
    let mut links: Vec<Link> = Vec::with_capacity(edges.len());
    for (c, s, via, port, path, n) in &edges {
        let (i, j) = (ci[&key(c)], si[&key(s)]);
        counts[i][j] += n;
        links.push(Link {
            client: i,
            server: j,
            via: *via,
            port: *port,
            path: path.clone(),
            connections: *n,
        });
    }
    links.sort_by(|a, b| {
        b.connections
            .cmp(&a.connections)
            .then_with(|| (a.client, a.server, a.port).cmp(&(b.client, b.server, b.port)))
    });
    LinkMatrix {
        clients: clients.into_iter().map(|c| c.1).collect(),
        servers: servers.into_iter().map(|s| s.1).collect(),
        counts,
        links,
    }
}

/// Redacts labels and unix paths in an exported copy (SPEC §13); `rename` maps group ids the same way the
/// rest of the snapshot's redaction does. Remote addresses are never stored, so there is nothing to drop.
pub fn redact(net: &mut Net, rename: &dyn Fn(&mut Option<String>)) {
    use crate::redact::redact_text;
    let path = |p: &mut Option<String>| {
        if let Some(x) = p {
            *x = redact_text(x);
        }
    };
    for sk in &mut net.sockets {
        path(&mut sk.path);
        path(&mut sk.peer_path);
    }
    for l in &mut net.listeners {
        l.process = redact_text(&l.process);
        rename(&mut l.group_id);
        if let Some(x) = &mut l.group_label {
            *x = redact_text(x);
        }
        path(&mut l.path);
        for g in &mut l.client_groups {
            let mut o = Some(std::mem::take(g));
            rename(&mut o);
            *g = o.unwrap_or_default();
        }
    }
    for t in &mut net.tunnels {
        t.process = redact_text(&t.process);
        rename(&mut t.group_id);
        if let Some(x) = &mut t.group_label {
            *x = redact_text(x);
        }
    }
    for f in &mut net.findings {
        rename(&mut f.group_id);
        let old = std::mem::take(&mut f.label);
        let new = redact_text(&old);
        f.sentence = f.sentence.replace(&old, &new);
        f.sentence = redact_text(&f.sentence);
        f.label = new;
    }
    for c in &mut net.conflicts {
        for o in &mut c.owners {
            o.process = redact_text(&o.process);
            rename(&mut o.group_id);
        }
    }
    for n in net.links.clients.iter_mut().chain(net.links.servers.iter_mut()) {
        rename(&mut n.group_id);
        n.label = redact_text(&n.label);
    }
    for l in &mut net.links.links {
        path(&mut l.path);
    }
    let served = std::mem::take(&mut net.clients_connected);
    for (k, v) in served {
        let mut o = Some(k);
        rename(&mut o);
        if let Some(k) = o {
            *net.clients_connected.entry(k).or_insert(0) += v;
        }
    }
}

#[cfg(test)]
mod tests {
    /// One order for `oomtop ports` and the TUI: exposed servers, known roles, your processes, apps, the
    /// system, unix sockets.
    #[test]
    fn display_rank_puts_the_answer_first_and_unix_sockets_last() {
        let l =
            |port: u16, proto: Proto, scope: BindScope, role: ServerRole, kind: Option<GroupKind>| Listener {
                port,
                proto,
                scope,
                role,
                group_kind: kind,
                ..Default::default()
            };
        let (tcp, all, lo) = (Proto::Tcp, BindScope::AllInterfaces, BindScope::Loopback);
        let mut ls = [
            l(
                0,
                Proto::Unix,
                lo,
                ServerRole::Other,
                Some(GroupKind::AgentSession),
            ),
            l(5000, tcp, all, ServerRole::Other, Some(GroupKind::System)),
            l(8080, tcp, lo, ServerRole::Other, Some(GroupKind::App)),
            l(7870, tcp, lo, ServerRole::Other, Some(GroupKind::AgentSession)),
            l(5173, tcp, lo, ServerRole::DevServer, None),
            l(
                11434,
                tcp,
                all,
                ServerRole::ModelServer,
                Some(GroupKind::ModelServer),
            ),
        ];
        assert!(ls[5].is_exposed_server() && !ls[1].is_exposed_server() && !ls[4].is_exposed_server());
        ls.sort_by_key(Listener::display_rank);
        let ports: Vec<u16> = ls.iter().map(|l| l.port).collect();
        assert_eq!(ports, vec![11434, 5173, 7870, 8080, 5000, 0]);
    }

    use super::*;
    use crate::model::{Group, Member, ModelServer, OsKind, Process};

    const NOW: u64 = 1_700_010_000_000;
    const H: u64 = 3_600_000;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn proc(pid: u32, age_ms: u64, name: &str, argv: &[&str]) -> Process {
        Process {
            id: ProcId::new(pid, NOW - age_ms),
            name: name.into(),
            cmdline: v(argv),
            uid: Some(501),
            ..Default::default()
        }
    }

    fn group(id: &str, kind: GroupKind, label: &str, pids: &[&Process]) -> Group {
        Group {
            id: id.into(),
            kind,
            label: label.into(),
            root: pids.first().map(|p| p.id),
            members: pids
                .iter()
                .map(|p| Member {
                    id: p.id,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn ep(addr: &str, port: u16) -> Option<Endpoint> {
        Some(Endpoint {
            addr: addr.into(),
            port,
            class: classify_text(addr),
        })
    }

    fn listen(owner: &Process, addr: &str, port: u16, h: u64) -> Socket {
        Socket {
            owner: owner.id,
            proto: Proto::Tcp,
            state: SockState::Listen,
            local: ep(addr, port),
            handle: Some(h),
            ..Default::default()
        }
    }

    fn conn(owner: &Process, l: (&str, u16), r: (AddrClass, u16), h: u64) -> Socket {
        Socket {
            owner: owner.id,
            proto: Proto::Tcp,
            state: SockState::Established,
            local: ep(l.0, l.1),
            remote: Some(Peer {
                port: r.1,
                class: r.0,
            }),
            handle: Some(h),
            ..Default::default()
        }
    }

    /// ollama (exposed, 2 clients: claude over loopback + a LAN client, plus claude over its unix socket),
    /// an idle vite, a stale `ssh -L`, an ngrok tunnel, and two owners of port 8080.
    fn scene() -> Snapshot {
        let ollama = proc(100, 5 * H, "ollama", &["/usr/local/bin/ollama", "serve"]);
        let claude = proc(200, H, "claude", &["claude"]);
        let vite = proc(
            300,
            2 * H,
            "node",
            &["node", "/w/node_modules/.bin/vite", "--port", "5173"],
        );
        let ssh = proc(
            400,
            3 * H,
            "ssh",
            &["ssh", "-N", "-L", "5433:db.internal:5432", "bastion"],
        );
        let ngrok = proc(500, 6 * H, "ngrok", &["ngrok", "http", "3000"]);
        let nginx = proc(700, H, "nginx", &["nginx"]);
        let node = proc(800, H, "node", &["node", "server.js"]);
        let mut s = Snapshot {
            taken_at_ms: NOW,
            ..Default::default()
        };
        s.host.os = OsKind::Macos;
        s.groups = vec![
            group("model:ollama", GroupKind::ModelServer, "Ollama", &[&ollama]),
            group("agent:claude:200", GroupKind::AgentSession, "claude", &[&claude]),
            group("other:vite:300", GroupKind::Other, "vite", &[&vite]),
            group("other:ssh:400", GroupKind::Other, "ssh", &[&ssh]),
            group("other:ngrok:500", GroupKind::Other, "ngrok", &[&ngrok]),
            group("app:nginx", GroupKind::App, "nginx", &[&nginx]),
            group("other:node:800", GroupKind::Other, "node", &[&node]),
        ];
        s.model_servers = vec![ModelServer {
            id: "ollama".into(),
            pids: vec![ollama.id],
            ..Default::default()
        }];
        s.net = Net {
            collected: true,
            source: "test".into(),
            quality: Quality::Exact,
            unix_peers: true,
            sockets: vec![
                listen(&ollama, "0.0.0.0", 11434, 1),
                listen(&ollama, "::", 11434, 2),
                conn(&ollama, ("127.0.0.1", 11434), (AddrClass::Loopback, 50001), 3),
                conn(&claude, ("127.0.0.1", 50001), (AddrClass::Loopback, 11434), 4),
                conn(&ollama, ("192.168.1.20", 11434), (AddrClass::Private, 60000), 5),
                // claude → a public API (not a link)
                conn(&claude, ("192.168.1.20", 50100), (AddrClass::Public, 443), 6),
                listen(&vite, "127.0.0.1", 5173, 7),
                listen(&ssh, "127.0.0.1", 5433, 8),
                listen(&nginx, "0.0.0.0", 8080, 9),
                listen(&node, "127.0.0.1", 8080, 10),
                Socket {
                    owner: ollama.id,
                    proto: Proto::Unix,
                    family: Family::Unix,
                    state: SockState::Listen,
                    path: Some("/tmp/ollama.sock".into()),
                    handle: Some(20),
                    ..Default::default()
                },
                Socket {
                    owner: ollama.id,
                    proto: Proto::Unix,
                    family: Family::Unix,
                    state: SockState::Connected,
                    path: Some("/tmp/ollama.sock".into()),
                    handle: Some(21),
                    peer_handle: Some(22),
                    ..Default::default()
                },
                Socket {
                    owner: claude.id,
                    proto: Proto::Unix,
                    family: Family::Unix,
                    state: SockState::Connected,
                    peer_path: Some("/tmp/ollama.sock".into()),
                    handle: Some(22),
                    peer_handle: Some(21),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        s.processes = vec![ollama, claude, vite, ssh, ngrok, nginx, node];
        s
    }

    fn listener(s: &Snapshot, port: u16) -> &Listener {
        s.net
            .listeners
            .iter()
            .find(|l| l.port == port && l.proto == Proto::Tcp)
            .unwrap()
    }

    #[test]
    fn listeners_scope_clients_and_age() {
        let mut s = scene();
        analyze(&mut s);
        let o = listener(&s, 11434);
        assert_eq!(o.addrs, v(&["0.0.0.0", "::"]), "dual-stack folded into one row");
        assert_eq!(o.scope, BindScope::AllInterfaces);
        assert_eq!(o.role, ServerRole::ModelServer);
        assert_eq!(o.group_id.as_deref(), Some("model:ollama"));
        assert_eq!(o.clients.value, Some(2), "loopback + LAN client");
        assert_eq!(o.clients.quality, Quality::Exact);
        assert_eq!(o.client_groups, v(&["agent:claude:200"]));
        assert_eq!(o.age_s.value, Some(5 * 3600));
        assert_eq!(o.age_s.quality, Quality::Estimate);
        let vite = listener(&s, 5173);
        assert_eq!(
            (vite.scope, vite.role),
            (BindScope::Loopback, ServerRole::DevServer)
        );
        assert_eq!(vite.clients.value, Some(0));
        let u = s.net.listeners.iter().find(|l| l.proto == Proto::Unix).unwrap();
        assert_eq!(u.clients.value, Some(1));
        assert_eq!(u.client_groups, v(&["agent:claude:200"]));
        // processes: listening with / without clients
        let p = |pid: u32| s.process_by_pid(pid).unwrap().listening_no_clients;
        assert_eq!(p(100), Some(false));
        assert_eq!(p(300), Some(true));
        assert_eq!(p(200), None, "not listening");
        // reclaim hook
        assert_eq!(
            clients_connected(&s, "model:ollama"),
            Some(3),
            "2 TCP + 1 unix from outside the group"
        );
        assert_eq!(clients_connected(&s, "other:vite:300"), Some(0));
        assert_eq!(clients_connected(&Snapshot::default(), "model:ollama"), None);
    }

    #[test]
    fn loopback_and_unix_pairs_become_group_links() {
        let mut s = scene();
        analyze(&mut s);
        let m = &s.net.links;
        assert_eq!(m.clients.len(), 1);
        assert_eq!(m.clients[0].group_id.as_deref(), Some("agent:claude:200"));
        assert_eq!(m.servers.len(), 1);
        assert_eq!(m.servers[0].group_id.as_deref(), Some("model:ollama"));
        assert_eq!(m.counts, vec![vec![2]]);
        assert_eq!(m.links.len(), 2);
        let tcp = m.links.iter().find(|l| l.via == Proto::Tcp).unwrap();
        assert_eq!((tcp.port, tcp.connections), (Some(11434), 1));
        let unix = m.links.iter().find(|l| l.via == Proto::Unix).unwrap();
        assert_eq!(unix.path.as_deref(), Some("/tmp/ollama.sock"));
    }

    #[test]
    fn a_server_side_without_a_visible_client_is_still_a_link() {
        let mut s = scene();
        s.net.sockets.retain(|k| k.handle != Some(4)); // claude's TCP end not read (other user / not yet)
        analyze(&mut s);
        let m = &s.net.links;
        let unknown = m.clients.iter().position(|c| c.group_id.is_none()).unwrap();
        assert_eq!(m.clients[unknown].label, "not visible");
        assert_eq!(
            listener(&s, 11434).clients.value,
            Some(2),
            "still counted on the server"
        );
    }

    #[test]
    fn findings_are_typed_with_sentences_and_fixes() {
        let mut s = scene();
        analyze(&mut s);
        let of = |k: FindingKind| s.net.findings.iter().filter(move |f| f.kind == k);
        let exposed: Vec<_> = of(FindingKind::Exposed).collect();
        assert_eq!(exposed.len(), 1, "nginx on 0.0.0.0 is not a model/MCP/dev server");
        let e = exposed[0];
        assert_eq!(e.port, Some(11434));
        assert!(e.sentence.contains("listens on all interfaces"), "{}", e.sentence);
        assert!(e.fix.as_deref().unwrap().contains("OLLAMA_HOST=127.0.0.1"));
        let idle: Vec<_> = of(FindingKind::IdleListener).collect();
        assert_eq!(idle.len(), 1);
        assert_eq!(idle[0].port, Some(5173));
        assert!(idle[0].sentence.contains("2 h"), "{}", idle[0].sentence);
        let stale: Vec<_> = of(FindingKind::StaleTunnel).collect();
        assert_eq!(stale.len(), 1);
        assert!(stale[0].sentence.starts_with("ssh -L"), "{}", stale[0].sentence);
        let public: Vec<_> = of(FindingKind::PublicTunnel).collect();
        assert_eq!(public.len(), 1);
        assert!(
            public[0].sentence.contains("local port 3000"),
            "{}",
            public[0].sentence
        );
        let c: Vec<_> = of(FindingKind::PortConflict).collect();
        assert_eq!(c.len(), 1);
        assert_eq!(s.net.conflicts.len(), 1);
        assert_eq!(s.net.conflicts[0].port, 8080);
        assert_eq!(s.net.conflicts[0].owners.len(), 2);
    }

    #[test]
    fn tunnels_are_recognised_from_argv() {
        let t = |a: &[&str]| recognise_tunnel(&v(a), a[0]);
        assert_eq!(
            t(&["kubectl", "port-forward", "svc/db", "5432:5432", ":8080"]),
            Some((TunnelKind::KubectlPortForward, vec![5432], Some(5432)))
        );
        assert_eq!(
            t(&[
                "/usr/bin/ssh",
                "-fN",
                "-L8080:localhost:80",
                "-L",
                "[::1]:9000:h:90",
                "host"
            ]),
            Some((TunnelKind::SshLocal, vec![8080, 9000], Some(80)))
        );
        assert_eq!(
            t(&["ssh", "-R", "9000:localhost:3000", "host"]),
            Some((TunnelKind::SshRemote, vec![], Some(3000)))
        );
        assert_eq!(
            t(&["ssh", "-D", "1080", "host"]),
            Some((TunnelKind::SshDynamic, vec![1080], None))
        );
        assert_eq!(t(&["ssh", "host"]), None, "a plain ssh session is not a tunnel");
        assert_eq!(
            t(&["ngrok", "http", "8000"]),
            Some((TunnelKind::Ngrok, vec![], Some(8000)))
        );
        assert_eq!(
            t(&["cloudflared", "tunnel", "--url", "http://localhost:7860"]),
            Some((TunnelKind::Cloudflared, vec![], Some(7860)))
        );
        assert_eq!(
            t(&["tailscale", "funnel", "3000"]),
            Some((TunnelKind::TailscaleFunnel, vec![], Some(3000)))
        );
        assert_eq!(
            t(&["tailscale", "serve", "--bg", "http://127.0.0.1:8188"]),
            Some((TunnelKind::TailscaleServe, vec![], Some(8188)))
        );
        assert_eq!(t(&["tailscale", "status"]), None);
        assert_eq!(t(&["kubectl", "get", "pods"]), None);
    }

    #[test]
    fn docker_proxy_argv_gives_the_published_mapping() {
        let mut s = scene();
        let dp = proc(
            900,
            H,
            "docker-proxy",
            &[
                "/usr/bin/docker-proxy",
                "-proto",
                "tcp",
                "-host-ip",
                "0.0.0.0",
                "-host-port",
                "8443",
                "-container-ip",
                "172.17.0.2",
                "-container-port",
                "443",
            ],
        );
        s.net.sockets.push(listen(&dp, "0.0.0.0", 8443, 99));
        s.processes.push(dp);
        analyze(&mut s);
        let l = listener(&s, 8443);
        assert_eq!(l.role, ServerRole::Container);
        assert_eq!(
            l.published,
            Some(Published {
                runtime: "docker-proxy".into(),
                host_port: 8443,
                container_port: Some(443)
            })
        );
    }

    #[test]
    fn a_reused_pid_does_not_inherit_sockets() {
        let mut s = scene();
        // vite's socket was recorded for an older process with the same pid
        for k in &mut s.net.sockets {
            if k.handle == Some(7) {
                k.owner.start_time -= 10 * H;
            }
        }
        analyze(&mut s);
        assert!(!s.net.listeners.iter().any(|l| l.port == 5173));
    }

    #[test]
    fn exports_never_carry_foreign_addresses_or_handles() {
        let mut s = scene();
        analyze(&mut s);
        let red = crate::redact::redact_snapshot(&s);
        let json = serde_json::to_string(&red.net).unwrap();
        assert!(
            !json.contains("\"handle\""),
            "kernel handles are never serialized"
        );
        assert!(!json.contains("db.internal") && !json.contains("bastion"));
        // a foreign end is class + port only
        let back: Net = serde_json::from_str(&json).unwrap();
        let public = back
            .sockets
            .iter()
            .find(|k| k.remote.is_some_and(|r| r.port == 443))
            .unwrap();
        assert_eq!(public.remote.unwrap().class, AddrClass::Public);
        assert_eq!(
            serde_json::to_value(public.remote.unwrap()).unwrap(),
            serde_json::json!({"port": 443, "class": "public"})
        );
        // not collected → left out of the snapshot JSON entirely
        let plain = serde_json::to_value(Snapshot::default()).unwrap();
        assert!(plain.get("net").is_none());
    }

    #[test]
    fn classifies_addresses() {
        let c = classify_text;
        assert_eq!(c("0.0.0.0"), AddrClass::Any);
        assert_eq!(c("::"), AddrClass::Any);
        assert_eq!(c("127.0.0.1"), AddrClass::Loopback);
        assert_eq!(c("::1"), AddrClass::Loopback);
        assert_eq!(c("::ffff:127.0.0.1"), AddrClass::Loopback);
        assert_eq!(c("10.2.3.4"), AddrClass::Private);
        assert_eq!(c("100.101.102.103"), AddrClass::Private, "CGNAT / Tailscale");
        assert_eq!(c("fd7a:115c:a1e0::1"), AddrClass::Private);
        assert_eq!(c("fe80::1"), AddrClass::LinkLocal);
        assert_eq!(c("169.254.1.1"), AddrClass::LinkLocal);
        assert_eq!(c("224.0.0.251"), AddrClass::Multicast);
        assert_eq!(c("140.82.112.3"), AddrClass::Public);
        assert_eq!(c("nope"), AddrClass::Unknown);
    }
}
