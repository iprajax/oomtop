//! Local Kubernetes (SPEC §11 "Local Kubernetes", §13 kube safety rules): kubeconfig contexts, a safety
//! verdict on each, and — only where every rule allows it — read-only calls to a **local** API server for
//! pod names, limits, restarts, last termination reasons and kubelet working sets
//! (`/api/v1/nodes/<node>/proxy/stats/summary`).
//!
//! **Safety rules, enforced here and tested:**
//! - Only contexts whose server host is loopback *as written*: a literal 127.0.0.0/8 or ::1 address,
//!   `localhost`, or a `*.localhost` name (RFC 6761 reserves them for loopback). No DNS or `/etc/hosts`
//!   lookup decides anything; `localhost` is contacted as 127.0.0.1. A context with `proxy-url` is refused.
//! - `exec` credential plugins and `auth-provider` helpers are **never run**: a context whose user has one
//!   is refused outright.
//! - Only `GET`, only on loopback, no redirects, no proxy, bodies capped ([`crate::http::MAX_BODY_BYTES`]).
//! - Nothing at all with `--offline` (the prober does not call this module then).
//! - The adapter runs only when a Kubernetes-shaped process or container exists (kubelet, k3s, microk8s,
//!   kind / k3d / minikube node containers, the desktop apps that ship Kubernetes).
//!
//! **What is not possible yet:** the workspace has no TLS stack (`ureq` is built without TLS to keep
//! rustls/ring out), and every local distribution serves its API over HTTPS with client certificates or
//! tokens. So the live call is made only for plain-HTTP loopback servers (an insecure local port, or a
//! context pointed at `kubectl proxy`'s `http://127.0.0.1:8001`); every HTTPS context is reported as
//! "local, but needs TLS" in `oomtop doctor`. Kubeconfig parsing, the filter and the response decoders
//! are complete and tested against recorded API responses.

use crate::http::{ensure_loopback, MAX_BODY_BYTES};
use crate::AdapterError;
use oomtop_core::attribution::QosClass;
use oomtop_core::cluster::{
    parse_k8s_quantity, parse_rfc3339_ms, KubeApiData, KubeContainerSpec, KubeContainerStats,
    KubeContextSummary, KubeDistro, KubeNodeStats, KubePodInfo, KubePodStats,
};
use oomtop_core::{Snapshot, SourceStatus};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Largest kubeconfig file read.
pub const MAX_KUBECONFIG_BYTES: u64 = 1 << 20;
/// Largest token file read.
pub const MAX_TOKEN_BYTES: u64 = 16 * 1024;
/// Nodes whose summary is read per refresh.
pub const MAX_NODES: usize = 8;
/// Live contexts called per refresh.
pub const MAX_LIVE_CONTEXTS: usize = 2;

// ---------------------------------------------------------------------------------------------------------
// A YAML subset (what kubectl, kind, k3d, minikube and the desktop apps write)
// ---------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Line {
    indent: usize,
    text: String,
}

fn strip_comment(s: &str) -> &str {
    let mut in_s = false;
    let mut in_d = false;
    let b = s.as_bytes();
    for (i, c) in s.char_indices() {
        match c {
            '\'' if !in_d => in_s = !in_s,
            '"' if !in_s => in_d = !in_d,
            '#' if !in_s && !in_d && (i == 0 || b[i - 1] == b' ' || b[i - 1] == b'\t') => return &s[..i],
            _ => {}
        }
    }
    s
}

fn scalar(raw: &str) -> Value {
    let t = raw.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let inner = &t[1..t.len() - 1];
        return Value::String(
            inner
                .replace("\\\"", "\"")
                .replace("\\n", "\n")
                .replace("\\t", "\t")
                .replace("\\\\", "\\"),
        );
    }
    if t.len() >= 2 && t.starts_with('\'') && t.ends_with('\'') {
        return Value::String(t[1..t.len() - 1].replace("''", "'"));
    }
    match t {
        "" | "~" | "null" | "Null" | "NULL" => Value::Null,
        "true" | "True" | "TRUE" => Value::Bool(true),
        "false" | "False" | "FALSE" => Value::Bool(false),
        "{}" => Value::Object(Map::new()),
        "[]" => Value::Array(Vec::new()),
        _ if t.starts_with('[') && t.ends_with(']') => Value::Array(
            t[1..t.len() - 1]
                .split(',')
                .map(scalar)
                .filter(|v| !v.is_null())
                .collect(),
        ),
        _ => match t.parse::<i64>() {
            Ok(n) if !t.starts_with('0') || t == "0" => Value::from(n),
            _ => Value::String(t.to_string()),
        },
    }
}

/// `key: value` / `key:` (key may be quoted) → (key, rest after the colon).
fn split_key(text: &str) -> Option<(String, &str)> {
    let (key, rest) = if let Some(q) = text.strip_prefix('"') {
        let end = q.find('"')?;
        (q[..end].to_string(), q[end + 1..].strip_prefix(':')?)
    } else if let Some(q) = text.strip_prefix('\'') {
        let end = q.find('\'')?;
        (q[..end].to_string(), q[end + 1..].strip_prefix(':')?)
    } else {
        let i = text
            .find(": ")
            .or_else(|| text.strip_suffix(':').map(|t| t.len()))?;
        (text[..i].trim().to_string(), &text[(i + 1).min(text.len())..])
    };
    (!key.is_empty()).then_some((key, rest))
}

struct Parser {
    lines: Vec<Line>,
    i: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Line> {
        self.lines.get(self.i)
    }

    fn block(&mut self, indent: usize) -> Value {
        match self.peek() {
            Some(l) if l.indent == indent && (l.text == "-" || l.text.starts_with("- ")) => self.seq(indent),
            Some(l) if l.indent == indent => self.map(indent),
            _ => Value::Null,
        }
    }

    fn seq(&mut self, indent: usize) -> Value {
        let mut out = Vec::new();
        while let Some(l) = self.peek().cloned() {
            if l.indent != indent || !(l.text == "-" || l.text.starts_with("- ")) {
                break;
            }
            let rest = l.text[1..].trim_start();
            if rest.is_empty() {
                self.i += 1;
                let next = self.peek().map(|n| n.indent).filter(|n| *n > indent);
                out.push(next.map(|n| self.block(n)).unwrap_or(Value::Null));
            } else if split_key(rest).is_some() {
                // "- key: value" opens a mapping whose keys sit at the column after "- ".
                let col = indent + (l.text.len() - rest.len());
                self.lines[self.i] = Line {
                    indent: col,
                    text: rest.to_string(),
                };
                out.push(self.map(col));
            } else {
                self.i += 1;
                out.push(scalar(rest));
            }
        }
        Value::Array(out)
    }

    fn map(&mut self, indent: usize) -> Value {
        let mut m = Map::new();
        while let Some(l) = self.peek().cloned() {
            if l.indent != indent || l.text.starts_with("- ") || l.text == "-" {
                break;
            }
            let Some((key, rest)) = split_key(&l.text) else {
                self.i += 1;
                continue;
            };
            let rest = rest.trim();
            self.i += 1;
            let v = if rest == "|" || rest == ">" || rest.starts_with("|-") || rest.starts_with(">-") {
                let mut parts = Vec::new();
                while let Some(n) = self.peek() {
                    if n.indent <= indent {
                        break;
                    }
                    parts.push(n.text.clone());
                    self.i += 1;
                }
                Value::String(parts.join(if rest.starts_with('|') { "\n" } else { " " }))
            } else if rest.is_empty() {
                match self.peek() {
                    Some(n) if n.indent > indent => {
                        let ni = n.indent;
                        self.block(ni)
                    }
                    Some(n) if n.indent == indent && (n.text == "-" || n.text.starts_with("- ")) => {
                        self.seq(indent)
                    }
                    _ => Value::Null,
                }
            } else {
                scalar(rest)
            };
            m.insert(key, v);
        }
        Value::Object(m)
    }
}

/// Parses a kubeconfig: JSON, or the YAML subset kubeconfig writers use (block mappings and sequences,
/// plain / quoted scalars, `{}` / `[]`, simple flow sequences, block scalars). Only the first document.
pub fn parse_yaml_subset(text: &str) -> Result<Value, String> {
    let t = text.trim_start_matches('\u{feff}');
    if t.trim_start().starts_with('{') {
        return serde_json::from_str(t).map_err(|e| e.to_string());
    }
    let mut lines = Vec::new();
    let mut started = false;
    for raw in t.lines() {
        let l = strip_comment(raw.trim_end_matches('\r')).trim_end();
        if l.trim().is_empty() {
            continue;
        }
        if l.starts_with("---") {
            if started {
                break;
            }
            continue;
        }
        if l[..l.len() - l.trim_start().len()].contains('\t') {
            return Err("tabs in indentation".into());
        }
        started = true;
        let indent = l.len() - l.trim_start().len();
        lines.push(Line {
            indent,
            text: l.trim_start().to_string(),
        });
    }
    let first = lines.first().map(|l| l.indent).unwrap_or(0);
    let mut p = Parser { lines, i: 0 };
    let v = p.block(first);
    if p.i < p.lines.len() {
        return Err(format!("unexpected indentation at line {}", p.i + 1));
    }
    Ok(v)
}

// ---------------------------------------------------------------------------------------------------------
// kubeconfig
// ---------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Default)]
pub struct KubeCluster {
    pub name: String,
    pub server: String,
    pub proxy_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct KubeUser {
    pub name: String,
    pub token: Option<String>,
    pub token_file: Option<String>,
    pub has_exec: bool,
    pub has_auth_provider: bool,
    pub has_client_cert: bool,
    pub has_basic: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct KubeContext {
    pub name: String,
    pub cluster: String,
    pub user: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct KubeConfig {
    pub current_context: Option<String>,
    pub clusters: Vec<KubeCluster>,
    pub users: Vec<KubeUser>,
    pub contexts: Vec<KubeContext>,
}

fn named<'a>(v: &'a Value, list: &str, inner: &str) -> Vec<(String, &'a Value)> {
    v.get(list)
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|e| {
                    let name = e.get("name")?.as_str()?.to_string();
                    Some((name, e.get(inner).unwrap_or(&Value::Null)))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn str_of(v: &Value, k: &str) -> Option<String> {
    v.get(k)
        .and_then(|x| x.as_str())
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

/// Builds a [`KubeConfig`] from a parsed document.
pub fn kubeconfig_from_value(v: &Value) -> KubeConfig {
    KubeConfig {
        current_context: str_of(v, "current-context"),
        clusters: named(v, "clusters", "cluster")
            .into_iter()
            .map(|(name, c)| KubeCluster {
                name,
                server: str_of(c, "server").unwrap_or_default(),
                proxy_url: str_of(c, "proxy-url"),
            })
            .collect(),
        users: named(v, "users", "user")
            .into_iter()
            .map(|(name, u)| KubeUser {
                name,
                token: str_of(u, "token"),
                token_file: str_of(u, "tokenFile"),
                has_exec: u.get("exec").is_some_and(|x| !x.is_null()),
                has_auth_provider: u.get("auth-provider").is_some_and(|x| !x.is_null()),
                has_client_cert: u.get("client-certificate-data").is_some()
                    || u.get("client-certificate").is_some(),
                has_basic: u.get("username").is_some() || u.get("password").is_some(),
            })
            .collect(),
        contexts: named(v, "contexts", "context")
            .into_iter()
            .map(|(name, c)| KubeContext {
                name,
                cluster: str_of(c, "cluster").unwrap_or_default(),
                user: str_of(c, "user").unwrap_or_default(),
            })
            .collect(),
    }
}

/// Merges kubeconfig files like kubectl (`KUBECONFIG=a:b`): the first file to define a name wins, the
/// first `current-context` wins.
pub fn merge(configs: Vec<KubeConfig>) -> KubeConfig {
    let mut out = KubeConfig::default();
    for c in configs {
        if out.current_context.is_none() {
            out.current_context = c.current_context;
        }
        for x in c.clusters {
            if !out.clusters.iter().any(|y| y.name == x.name) {
                out.clusters.push(x);
            }
        }
        for x in c.users {
            if !out.users.iter().any(|y| y.name == x.name) {
                out.users.push(x);
            }
        }
        for x in c.contexts {
            if !out.contexts.iter().any(|y| y.name == x.name) {
                out.contexts.push(x);
            }
        }
    }
    out
}

/// `$KUBECONFIG` (colon-separated) or `~/.kube/config`.
pub fn kubeconfig_paths(kubeconfig_var: Option<&str>, home: Option<&Path>) -> Vec<PathBuf> {
    match kubeconfig_var.filter(|v| !v.is_empty()) {
        Some(v) => std::env::split_paths(v)
            .filter(|p| !p.as_os_str().is_empty())
            .collect(),
        None => home.map(|h| vec![h.join(".kube/config")]).unwrap_or_default(),
    }
}

fn read_bounded(p: &Path, max: u64) -> Option<String> {
    use std::io::Read;
    let f = std::fs::File::open(p).ok()?;
    let mut s = String::new();
    f.take(max).read_to_string(&mut s).ok()?;
    Some(s)
}

/// Reads and merges the kubeconfig files (missing / unparsable files are skipped with a note).
pub fn load_kubeconfig(paths: &[PathBuf]) -> (KubeConfig, Vec<String>) {
    let mut cfgs = Vec::new();
    let mut notes = Vec::new();
    for p in paths {
        let Some(text) = read_bounded(p, MAX_KUBECONFIG_BYTES) else {
            continue;
        };
        match parse_yaml_subset(&text) {
            Ok(v) => cfgs.push(kubeconfig_from_value(&v)),
            Err(e) => notes.push(format!("{}: not parsed ({e})", p.display())),
        }
    }
    (merge(cfgs), notes)
}

// ---------------------------------------------------------------------------------------------------------
// The safety filter
// ---------------------------------------------------------------------------------------------------------

/// What oomtop may do with one context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Loopback plain HTTP: `base` is `http://127.0.0.1:<port>` (or `[::1]`); `token` from the kubeconfig.
    Live {
        base: String,
        token: Option<String>,
    },
    /// Loopback, but HTTPS: needs TLS, which oomtop does not have.
    LocalNeedsTls,
    Refused(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ContextVerdict {
    pub name: String,
    pub current: bool,
    pub distro: Option<KubeDistro>,
    pub verdict: Verdict,
}

impl ContextVerdict {
    /// The exported form (no URL for refused contexts; no token ever).
    pub fn summary(&self) -> KubeContextSummary {
        let (local, live, verdict) = match &self.verdict {
            Verdict::Live { token, .. } => (
                true,
                true,
                format!(
                    "loopback http{}",
                    if token.is_some() { ", bearer token" } else { "" }
                ),
            ),
            Verdict::LocalNeedsTls => (
                true,
                false,
                "loopback https: needs TLS, which oomtop does not include (run `kubectl proxy` and point a \
                 context at http://127.0.0.1:8001 to enable it)"
                    .to_string(),
            ),
            Verdict::Refused(r) => (false, false, format!("refused: {r}")),
        };
        KubeContextSummary {
            name: self.name.clone(),
            current: self.current,
            distro: self.distro,
            local,
            live,
            verdict,
        }
    }
}

/// Loopback by name or literal only (module docs): `127.0.0.0/8`, `::1`, `localhost`, `*.localhost`.
pub fn loopback_host(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") {
        return true;
    }
    let h = h.trim_start_matches('[').trim_end_matches(']');
    h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// `scheme://host[:port][/path]` → (scheme, host, port). Userinfo is refused.
pub fn split_server(url: &str) -> Option<(String, String, Option<u16>)> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.contains('@') || authority.is_empty() {
        return None;
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let end = v6.find(']')?;
        let after = &v6[end + 1..];
        let port = match after.strip_prefix(':') {
            Some(p) => Some(p.parse().ok()?),
            None if after.is_empty() => None,
            None => return None,
        };
        (format!("[{}]", &v6[..end]), port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), Some(p.parse().ok()?)),
            None => (authority.to_string(), None),
        }
    };
    Some((scheme.to_ascii_lowercase(), host, port))
}

/// Judges every context (SPEC §13). `read_token_file` is only called for a context that is otherwise
/// allowed to be called.
pub fn judge(cfg: &KubeConfig, read_token_file: &dyn Fn(&str) -> Option<String>) -> Vec<ContextVerdict> {
    cfg.contexts
        .iter()
        .map(|ctx| {
            let verdict = (|| {
                let Some(cl) = cfg.clusters.iter().find(|c| c.name == ctx.cluster) else {
                    return Verdict::Refused("its cluster is not defined".into());
                };
                let user = cfg.users.iter().find(|u| u.name == ctx.user);
                if user.is_some_and(|u| u.has_exec) {
                    return Verdict::Refused(
                        "exec credential plugin (oomtop never runs credential helpers)".into(),
                    );
                }
                if user.is_some_and(|u| u.has_auth_provider) {
                    return Verdict::Refused(
                        "auth-provider helper (oomtop never runs credential helpers)".into(),
                    );
                }
                if cl.proxy_url.is_some() {
                    return Verdict::Refused("proxy-url set (requests would leave this machine)".into());
                }
                let Some((scheme, host, port)) = split_server(&cl.server) else {
                    return Verdict::Refused("server URL not understood".into());
                };
                if !loopback_host(&host) {
                    return Verdict::Refused(
                        "server is not loopback (no DNS or hosts-file lookup is made)".into(),
                    );
                }
                match scheme.as_str() {
                    "https" => Verdict::LocalNeedsTls,
                    "http" => {
                        let ip = if host.starts_with('[') {
                            "[::1]".to_string()
                        } else if host.parse::<std::net::Ipv4Addr>().is_ok() {
                            host.clone()
                        } else {
                            "127.0.0.1".to_string()
                        };
                        let base = format!("http://{ip}:{}", port.unwrap_or(80));
                        if ensure_loopback(&format!("{base}/")).is_err() {
                            return Verdict::Refused("server is not loopback".into());
                        }
                        let token = user.and_then(|u| {
                            u.token
                                .clone()
                                .or_else(|| u.token_file.as_deref().and_then(read_token_file))
                                .map(|t| t.trim().to_string())
                                .filter(|t| !t.is_empty())
                        });
                        Verdict::Live { base, token }
                    }
                    _ => Verdict::Refused(format!("unsupported scheme {scheme}")),
                }
            })();
            ContextVerdict {
                name: ctx.name.clone(),
                current: cfg.current_context.as_deref() == Some(ctx.name.as_str()),
                distro: KubeDistro::from_context(&ctx.name),
                verdict,
            }
        })
        .collect()
}

/// Token files are read only when absolute and small.
pub fn read_token_file(path: &str) -> Option<String> {
    let p = Path::new(path);
    if !p.is_absolute() {
        return None;
    }
    read_bounded(p, MAX_TOKEN_BYTES)
}

// ---------------------------------------------------------------------------------------------------------
// Response decoders
// ---------------------------------------------------------------------------------------------------------

fn u64_at(v: &Value, path: &[&str]) -> Option<u64> {
    path.iter().try_fold(v, |v, k| v.get(*k))?.as_u64()
}

fn str_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    path.iter().try_fold(v, |v, k| v.get(*k))?.as_str()
}

/// `GET /api/v1/nodes` → node names.
pub fn decode_node_names(v: &Value) -> Vec<String> {
    v.get("items")
        .and_then(|i| i.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|n| str_at(n, &["metadata", "name"]).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Kubelet `stats/summary` → node and per-pod/container working sets.
pub fn decode_summary(v: &Value) -> KubeNodeStats {
    let node = v.get("node").unwrap_or(&Value::Null);
    KubeNodeStats {
        name: str_at(node, &["nodeName"]).unwrap_or_default().to_string(),
        working_set: u64_at(node, &["memory", "workingSetBytes"]),
        available: u64_at(node, &["memory", "availableBytes"]),
        pods: v
            .get("pods")
            .and_then(|p| p.as_array())
            .map(|a| {
                a.iter()
                    .map(|p| KubePodStats {
                        namespace: str_at(p, &["podRef", "namespace"]).unwrap_or_default().into(),
                        name: str_at(p, &["podRef", "name"]).unwrap_or_default().into(),
                        uid: str_at(p, &["podRef", "uid"]).unwrap_or_default().into(),
                        working_set: u64_at(p, &["memory", "workingSetBytes"]),
                        containers: p
                            .get("containers")
                            .and_then(|c| c.as_array())
                            .map(|a| {
                                a.iter()
                                    .map(|c| KubeContainerStats {
                                        name: str_at(c, &["name"]).unwrap_or_default().into(),
                                        working_set: u64_at(c, &["memory", "workingSetBytes"]),
                                        usage: u64_at(c, &["memory", "usageBytes"]),
                                        available: u64_at(c, &["memory", "availableBytes"]),
                                        start_ms: str_at(c, &["startTime"]).and_then(parse_rfc3339_ms),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// `GET /api/v1/pods` → pods with limits, restarts and last termination reasons.
pub fn decode_pods(v: &Value) -> Vec<KubePodInfo> {
    let Some(items) = v.get("items").and_then(|i| i.as_array()) else {
        return Vec::new();
    };
    items
        .iter()
        .map(|p| {
            let statuses: Vec<&Value> = p
                .get("status")
                .and_then(|s| s.get("containerStatuses"))
                .and_then(|c| c.as_array())
                .map(|a| a.iter().collect())
                .unwrap_or_default();
            let containers = p
                .get("spec")
                .and_then(|s| s.get("containers"))
                .and_then(|c| c.as_array())
                .map(|a| {
                    a.iter()
                        .map(|c| {
                            let name = str_at(c, &["name"]).unwrap_or_default().to_string();
                            let st = statuses
                                .iter()
                                .find(|s| str_at(s, &["name"]) == Some(name.as_str()));
                            let (runtime, id) = st
                                .and_then(|s| str_at(s, &["containerID"]))
                                .and_then(|id| id.split_once("://"))
                                .map(|(r, id)| {
                                    let r = match r {
                                        "cri-o" | "crio" => "cri-o",
                                        "docker" => "docker",
                                        _ => "containerd",
                                    };
                                    (Some(r.to_string()), Some(id.to_string()))
                                })
                                .unwrap_or((None, None));
                            let term = st
                                .and_then(|s| s.get("lastState"))
                                .and_then(|l| l.get("terminated"));
                            KubeContainerSpec {
                                name,
                                id,
                                runtime,
                                mem_limit: str_at(c, &["resources", "limits", "memory"])
                                    .and_then(parse_k8s_quantity),
                                mem_request: str_at(c, &["resources", "requests", "memory"])
                                    .and_then(parse_k8s_quantity),
                                restarts: st
                                    .and_then(|s| s.get("restartCount"))
                                    .and_then(|x| x.as_u64())
                                    .map(|n| n.min(u32::MAX as u64) as u32),
                                state: st
                                    .and_then(|s| s.get("state"))
                                    .and_then(|s| s.as_object())
                                    .and_then(|m| m.keys().next().cloned()),
                                last_termination_reason: term
                                    .and_then(|t| t.get("reason"))
                                    .and_then(|x| x.as_str())
                                    .map(str::to_string),
                                last_termination_ms: term
                                    .and_then(|t| t.get("finishedAt"))
                                    .and_then(|x| x.as_str())
                                    .and_then(parse_rfc3339_ms),
                                last_exit_code: term.and_then(|t| t.get("exitCode")).and_then(|x| x.as_i64()),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            KubePodInfo {
                namespace: str_at(p, &["metadata", "namespace"]).unwrap_or_default().into(),
                name: str_at(p, &["metadata", "name"]).unwrap_or_default().into(),
                uid: str_at(p, &["metadata", "uid"]).unwrap_or_default().into(),
                node: str_at(p, &["spec", "nodeName"]).map(str::to_string),
                phase: str_at(p, &["status", "phase"]).map(str::to_string),
                qos: str_at(p, &["status", "qosClass"]).and_then(QosClass::parse),
                created_ms: str_at(p, &["metadata", "creationTimestamp"]).and_then(parse_rfc3339_ms),
                containers,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------------------
// Gating and the live call
// ---------------------------------------------------------------------------------------------------------

/// Whether anything Kubernetes-shaped runs here (the adapter does nothing otherwise). `containers` = what
/// the container engines listed in this probe.
pub fn wanted(s: &Snapshot, containers: &[oomtop_core::cluster::ContainerInfo]) -> bool {
    let base = |p: &oomtop_core::Process| p.exe.rsplit('/').next().unwrap_or(&p.exe).to_string();
    s.processes.iter().any(|p| {
        let b = base(p);
        matches!(
            p.name.as_str(),
            "kubelet" | "k3s" | "kubelite" | "kube-apiserver" | "minikube" | "k3d" | "kind"
        ) || matches!(b.as_str(), "kubelet" | "k3s" | "kube-apiserver")
            || p.exe.contains("/Docker.app/")
            || p.exe.contains("/OrbStack.app/")
            || p.exe.contains("/Rancher Desktop.app/")
            || p.name == "colima"
            || p.cmdline.iter().any(|a| a.contains("/.minikube/machines/"))
    }) || containers.iter().any(|c| {
        c.labels.keys().any(|k| {
            k.starts_with("io.kubernetes.")
                || k.starts_with("io.x-k8s.kind.")
                || k.starts_with("k3d.")
                || k.contains("minikube.sigs.k8s.io")
        })
    })
}

/// DNS-1123 names only go into request paths.
pub fn valid_node_name(n: &str) -> bool {
    (1..=253).contains(&n.len())
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .proxy(None)
        .max_redirects(0)
        .user_agent(format!("oomtop/{}", oomtop_core::VERSION))
        .build()
        .into()
}

/// One read-only `GET` on a loopback URL with an optional bearer token.
pub fn get_json(url: &str, token: Option<&str>, timeout: Duration) -> Result<Value, AdapterError> {
    ensure_loopback(url)?;
    let mut req = agent(timeout).get(url).header("Accept", "application/json");
    if let Some(t) = token {
        req = req.header("Authorization", &format!("Bearer {t}"));
    }
    let mut resp = req.call().map_err(|e| match e {
        ureq::Error::Timeout(_) => AdapterError::Timeout,
        other => AdapterError::Http(other.to_string()),
    })?;
    let status = resp.status().as_u16();
    let body = resp
        .body_mut()
        .with_config()
        .limit(MAX_BODY_BYTES)
        .read_to_string()
        .map_err(|e| AdapterError::Http(e.to_string()))?;
    crate::http::HttpResponse { status, body }.json()
}

/// Reads nodes, pods and each node's kubelet summary from a [`Verdict::Live`] context within `budget`.
pub fn fetch(ctx: &ContextVerdict, timeout: Duration, budget: Duration, now_ms: u64) -> KubeApiData {
    let mut d = KubeApiData {
        context: ctx.name.clone(),
        distro: ctx.distro,
        at_ms: now_ms,
        ..Default::default()
    };
    let Verdict::Live { base, token } = &ctx.verdict else {
        d.status = SourceStatus::Unavailable("context not callable".into());
        return d;
    };
    let end = Instant::now() + budget;
    let left = || end.saturating_duration_since(Instant::now()).min(timeout);
    let tok = token.as_deref();
    let nodes = match get_json(&format!("{base}/api/v1/nodes"), tok, left()) {
        Ok(v) => decode_node_names(&v),
        Err(e) => {
            d.status = SourceStatus::Unavailable(format!("GET /api/v1/nodes: {e}"));
            return d;
        }
    };
    let mut problems = Vec::new();
    match get_json(&format!("{base}/api/v1/pods?limit=500"), tok, left()) {
        Ok(v) => d.pods = decode_pods(&v),
        Err(e) => problems.push(format!("pods: {e}")),
    }
    for n in nodes.iter().filter(|n| valid_node_name(n)).take(MAX_NODES) {
        if left().is_zero() {
            problems.push("time budget: some node summaries not read".into());
            break;
        }
        match get_json(
            &format!("{base}/api/v1/nodes/{n}/proxy/stats/summary"),
            tok,
            left(),
        ) {
            Ok(v) => {
                let mut st = decode_summary(&v);
                if st.name.is_empty() {
                    st.name = n.clone();
                }
                d.nodes.push(st);
            }
            Err(e) => problems.push(format!("summary of {n}: {e}")),
        }
    }
    d.status = if problems.is_empty() {
        SourceStatus::Available
    } else {
        SourceStatus::Partial(problems.join("; "))
    };
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    /// kind / minikube / k3d / Docker Desktop / a remote cloud cluster / an exec plugin user / kubectl
    /// proxy, in one merged kubeconfig as kubectl writes it.
    const KUBECONFIG: &str = r#"apiVersion: v1
clusters:
- cluster:
    certificate-authority-data: LS0tLS1CRUdJTi...
    server: https://127.0.0.1:52011
  name: kind-dev
- cluster:
    certificate-authority: /Users/u/.minikube/ca.crt
    extensions:
    - extension:
        last-update: Fri, 04 Dec 2026 10:00:00 UTC
        provider: minikube.sigs.k8s.io
        version: v1.36.0
      name: cluster_info
    server: https://192.168.49.2:8443
  name: minikube
- cluster:
    server: https://kubernetes.docker.internal:6443
  name: docker-desktop
- cluster:
    server: https://prod.example.com
  name: prod
- cluster:
    server: http://localhost:8001
  name: proxied
- cluster:
    server: "http://127.0.0.1:8080"   # insecure local port
    proxy-url: http://10.0.0.1:3128
  name: via-proxy
- cluster:
    server: http://[::1]:8002
  name: v6
contexts:
- context:
    cluster: kind-dev
    user: kind-dev
  name: kind-dev
- context:
    cluster: minikube
    namespace: default
    user: minikube
  name: minikube
- context:
    cluster: docker-desktop
    user: docker-desktop
  name: docker-desktop
- context:
    cluster: prod
    user: prod-sso
  name: prod
- context:
    cluster: proxied
    user: ""
  name: proxy
- context:
    cluster: proxied
    user: local-exec
  name: proxy-with-exec
- context:
    cluster: via-proxy
    user: tok
  name: via-proxy
- context:
    cluster: v6
    user: tok
  name: v6
current-context: kind-dev
kind: Config
preferences: {}
users:
- name: kind-dev
  user:
    client-certificate-data: LS0t...
    client-key-data: LS0t...
- name: minikube
  user:
    client-certificate: /Users/u/.minikube/profiles/minikube/client.crt
    client-key: /Users/u/.minikube/profiles/minikube/client.key
- name: prod-sso
  user:
    exec:
      apiVersion: client.authentication.k8s.io/v1beta1
      command: aws
      args:
      - eks
      - get-token
- name: local-exec
  user:
    exec:
      command: /usr/local/bin/steal-everything
- name: tok
  user:
    token: 'abc''123'
"#;

    fn verdicts() -> Vec<ContextVerdict> {
        let v = parse_yaml_subset(KUBECONFIG).unwrap();
        let cfg = kubeconfig_from_value(&v);
        judge(&cfg, &|_| panic!("no token file in this config"))
    }

    fn by<'a>(v: &'a [ContextVerdict], n: &str) -> &'a ContextVerdict {
        v.iter().find(|c| c.name == n).unwrap()
    }

    #[test]
    fn yaml_subset_parses_kubeconfig_shapes() {
        let v = parse_yaml_subset(KUBECONFIG).unwrap();
        assert_eq!(v["current-context"], "kind-dev");
        assert_eq!(v["clusters"].as_array().unwrap().len(), 7);
        assert_eq!(
            v["clusters"][1]["cluster"]["extensions"][0]["name"],
            "cluster_info"
        );
        assert_eq!(v["clusters"][5]["cluster"]["server"], "http://127.0.0.1:8080");
        assert_eq!(v["users"][2]["user"]["exec"]["args"][1], "get-token");
        assert_eq!(v["users"][4]["user"]["token"], "abc'123");
        assert_eq!(v["preferences"], serde_json::json!({}));
        // JSON kubeconfigs, block scalars, comments, flow sequences.
        let j = parse_yaml_subset(r#"{"current-context":"x","contexts":[]}"#).unwrap();
        assert_eq!(j["current-context"], "x");
        let y = parse_yaml_subset("# c\na: |\n  line1\n  line2\nb: [x, 'y']\nc: \"q # not a comment\"\n")
            .unwrap();
        assert_eq!(y["a"], "line1\nline2");
        assert_eq!(y["b"], serde_json::json!(["x", "y"]));
        assert_eq!(y["c"], "q # not a comment");
        assert!(parse_yaml_subset("a: 1\n   b: 2\n  c: 3\n").is_err());
    }

    /// SPEC §13: loopback only, exec / auth-provider refused, proxies refused, https needs TLS.
    #[test]
    fn safety_filter() {
        let v = verdicts();
        assert_eq!(v.len(), 8);
        let kind = by(&v, "kind-dev");
        assert_eq!(kind.verdict, Verdict::LocalNeedsTls);
        assert!(kind.current);
        assert_eq!(kind.distro, Some(KubeDistro::Kind));
        assert!(matches!(&by(&v, "minikube").verdict, Verdict::Refused(r) if r.contains("not loopback")));
        // Docker Desktop's name maps to 127.0.0.1 only through /etc/hosts: refused, no lookup.
        assert!(matches!(&by(&v, "docker-desktop").verdict, Verdict::Refused(r) if r.contains("no DNS")));
        assert!(matches!(&by(&v, "prod").verdict, Verdict::Refused(r) if r.contains("exec")));
        // Loopback, plain http, but an exec plugin on the user: refused (the plugin is never run).
        assert!(matches!(&by(&v, "proxy-with-exec").verdict, Verdict::Refused(r) if r.contains("exec")));
        assert!(matches!(&by(&v, "via-proxy").verdict, Verdict::Refused(r) if r.contains("proxy-url")));
        assert_eq!(
            by(&v, "proxy").verdict,
            Verdict::Live {
                base: "http://127.0.0.1:8001".into(),
                token: None
            },
            "localhost is contacted as 127.0.0.1"
        );
        assert_eq!(
            by(&v, "v6").verdict,
            Verdict::Live {
                base: "http://[::1]:8002".into(),
                token: Some("abc'123".into())
            }
        );
        // Exported summaries never carry the server URL or the token.
        for c in &v {
            let s = c.summary();
            assert!(
                !s.verdict.contains("example.com") && !s.verdict.contains("192.168"),
                "{}",
                s.verdict
            );
            assert!(!s.verdict.contains("abc"), "{}", s.verdict);
        }
        assert!(by(&v, "v6").summary().verdict.contains("bearer token"));
    }

    #[test]
    fn loopback_rules() {
        for h in [
            "127.0.0.1",
            "127.3.4.5",
            "[::1]",
            "::1",
            "localhost",
            "LOCALHOST.",
            "api.localhost",
        ] {
            assert!(loopback_host(h), "{h}");
        }
        for h in [
            "10.0.0.1",
            "192.168.49.2",
            "kubernetes.docker.internal",
            "localhost.example.com",
            "k8s.orb.local",
            "0.0.0.0",
            "[::]",
            "notlocalhost",
        ] {
            assert!(!loopback_host(h), "{h}");
        }
        assert_eq!(
            split_server("http://user:pw@127.0.0.1:1/"),
            None,
            "userinfo refused"
        );
        assert_eq!(
            split_server("https://[::1]:6443/x"),
            Some(("https".into(), "[::1]".into(), Some(6443)))
        );
    }

    #[test]
    fn token_files_only_for_allowed_contexts() {
        let cfg = KubeConfig {
            clusters: vec![
                KubeCluster {
                    name: "l".into(),
                    server: "http://127.0.0.1:8001".into(),
                    proxy_url: None,
                },
                KubeCluster {
                    name: "r".into(),
                    server: "http://10.1.1.1:8001".into(),
                    proxy_url: None,
                },
            ],
            users: vec![KubeUser {
                name: "u".into(),
                token_file: Some("/t".into()),
                ..Default::default()
            }],
            contexts: vec![
                KubeContext {
                    name: "local".into(),
                    cluster: "l".into(),
                    user: "u".into(),
                },
                KubeContext {
                    name: "remote".into(),
                    cluster: "r".into(),
                    user: "u".into(),
                },
            ],
            ..Default::default()
        };
        let reads = std::cell::Cell::new(0);
        let v = judge(&cfg, &|p| {
            reads.set(reads.get() + 1);
            assert_eq!(p, "/t");
            Some("tok\n".into())
        });
        assert_eq!(reads.get(), 1, "the remote context's token file is never read");
        assert_eq!(
            v[0].verdict,
            Verdict::Live {
                base: "http://127.0.0.1:8001".into(),
                token: Some("tok".into())
            }
        );
        assert!(read_token_file("relative/path").is_none());
    }

    #[test]
    fn merge_first_wins_and_paths() {
        let a = KubeConfig {
            current_context: Some("a".into()),
            contexts: vec![KubeContext {
                name: "x".into(),
                cluster: "a".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let b = KubeConfig {
            current_context: Some("b".into()),
            contexts: vec![KubeContext {
                name: "x".into(),
                cluster: "b".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let m = merge(vec![a, b]);
        assert_eq!(m.current_context.as_deref(), Some("a"));
        assert_eq!(m.contexts[0].cluster, "a");
        let home = Path::new("/home/u");
        assert_eq!(
            kubeconfig_paths(None, Some(home)),
            vec![home.join(".kube/config")]
        );
        assert_eq!(
            kubeconfig_paths(Some("/a:/b"), Some(home)),
            vec![PathBuf::from("/a"), PathBuf::from("/b")]
        );
    }

    /// Recorded from a kind v0.29 node (Kubernetes 1.33), trimmed to the fields used.
    const SUMMARY: &str = r#"{
      "node": {"nodeName": "dev-control-plane", "startTime": "2026-12-05T09:00:00Z",
               "memory": {"time": "2026-12-05T10:00:00Z", "availableBytes": 6000000000, "usageBytes": 2100000000,
                          "workingSetBytes": 1500000000, "rssBytes": 900000000}},
      "pods": [
        {"podRef": {"name": "web-7d9f", "namespace": "shop", "uid": "8f6c1c3e-3b5a-4b8e-9d55-0a1b2c3d4e5f"},
         "startTime": "2026-12-05T09:10:00Z",
         "containers": [
           {"name": "nginx", "startTime": "2026-12-05T09:10:02Z",
            "memory": {"time": "2026-12-05T10:00:00Z", "availableBytes": 60000000, "usageBytes": 230000000,
                       "workingSetBytes": 208435456, "rssBytes": 150000000}}],
         "memory": {"workingSetBytes": 210000000, "usageBytes": 232000000}},
        {"podRef": {"name": "coredns-abc", "namespace": "kube-system", "uid": "u2"},
         "containers": [{"name": "coredns", "memory": {"workingSetBytes": 15000000}}]}
      ]}"#;

    const PODS: &str = r#"{"kind":"PodList","items":[
      {"metadata":{"name":"web-7d9f","namespace":"shop","uid":"8f6c1c3e-3b5a-4b8e-9d55-0a1b2c3d4e5f",
                   "creationTimestamp":"2026-12-05T09:09:58Z"},
       "spec":{"nodeName":"dev-control-plane","containers":[
         {"name":"nginx","resources":{"limits":{"memory":"256Mi","cpu":"500m"},"requests":{"memory":"128Mi"}}},
         {"name":"sidecar","resources":{}}]},
       "status":{"phase":"Running","qosClass":"Burstable","containerStatuses":[
         {"name":"nginx","containerID":"containerd://0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
          "restartCount":3,"state":{"running":{"startedAt":"2026-12-05T09:50:00Z"}},
          "lastState":{"terminated":{"reason":"OOMKilled","exitCode":137,"finishedAt":"2026-12-05T09:49:58Z"}}},
         {"name":"sidecar","containerID":"cri-o://fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
          "restartCount":0,"state":{"waiting":{"reason":"ContainerCreating"}}}]}}]}"#;

    #[test]
    fn decodes_recorded_responses() {
        let s = decode_summary(&serde_json::from_str(SUMMARY).unwrap());
        assert_eq!(s.name, "dev-control-plane");
        assert_eq!(s.working_set, Some(1_500_000_000));
        assert_eq!(s.pods.len(), 2);
        let web = &s.pods[0];
        assert_eq!((web.namespace.as_str(), web.name.as_str()), ("shop", "web-7d9f"));
        assert_eq!(web.containers[0].working_set, Some(208_435_456));
        assert_eq!(web.containers[0].available, Some(60_000_000));
        assert!(web.containers[0].start_ms.is_some());
        let pods = decode_pods(&serde_json::from_str(PODS).unwrap());
        assert_eq!(pods.len(), 1);
        let p = &pods[0];
        assert_eq!(p.qos, Some(QosClass::Burstable));
        assert_eq!(p.node.as_deref(), Some("dev-control-plane"));
        let n = &p.containers[0];
        assert_eq!(n.mem_limit, Some(256 << 20));
        assert_eq!(n.mem_request, Some(128 << 20));
        assert_eq!(n.restarts, Some(3));
        assert_eq!(n.runtime.as_deref(), Some("containerd"));
        assert_eq!(n.id.as_deref().map(str::len), Some(64));
        assert_eq!(n.last_termination_reason.as_deref(), Some("OOMKilled"));
        assert_eq!(n.last_exit_code, Some(137));
        assert_eq!(n.state.as_deref(), Some("running"));
        let sc = &p.containers[1];
        assert_eq!((sc.mem_limit, sc.runtime.as_deref()), (None, Some("cri-o")));
        assert_eq!(sc.state.as_deref(), Some("waiting"));
        assert_eq!(
            decode_node_names(&serde_json::json!({"items":[{"metadata":{"name":"n1"}}]})),
            vec!["n1"]
        );
        assert!(decode_pods(&serde_json::json!({})).is_empty());
        assert!(valid_node_name("dev-control-plane"));
        assert!(!valid_node_name("../../secrets"));
    }

    /// The live path against a mock plain-HTTP API server on loopback: only GETs on the expected paths,
    /// with the bearer token; nothing else.
    #[test]
    fn live_fetch_against_a_mock_api_server() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let h = std::thread::spawn(move || {
            let mut seen = Vec::new();
            while let Ok(Some(req)) = server.recv_timeout(Duration::from_secs(3)) {
                let url = req.url().to_string();
                let auth = req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Authorization"))
                    .map(|h| h.value.to_string());
                seen.push((req.method().to_string(), url.clone(), auth));
                let body = if url == "/api/v1/nodes" {
                    r#"{"items":[{"metadata":{"name":"dev-control-plane"}}]}"#.to_string()
                } else if url.starts_with("/api/v1/pods") {
                    PODS.to_string()
                } else {
                    SUMMARY.to_string()
                };
                let _ = req.respond(tiny_http::Response::from_string(body));
                if seen.len() == 3 {
                    break;
                }
            }
            seen
        });
        let ctx = ContextVerdict {
            name: "proxy".into(),
            current: true,
            distro: None,
            verdict: Verdict::Live {
                base: format!("http://127.0.0.1:{port}"),
                token: Some("t0k".into()),
            },
        };
        let d = fetch(&ctx, Duration::from_secs(2), Duration::from_secs(5), 42);
        let seen = h.join().unwrap();
        assert_eq!(d.status, SourceStatus::Available, "{:?}", d.status);
        assert_eq!(d.nodes.len(), 1);
        assert_eq!(d.pods.len(), 1);
        assert_eq!(d.at_ms, 42);
        assert!(seen
            .iter()
            .all(|(m, _, a)| m == "GET" && a.as_deref() == Some("Bearer t0k")));
        assert_eq!(seen[2].1, "/api/v1/nodes/dev-control-plane/proxy/stats/summary");
        // A refused context is never fetched.
        let refused = ContextVerdict {
            verdict: Verdict::Refused("x".into()),
            ..ctx
        };
        assert!(matches!(
            fetch(&refused, Duration::from_millis(10), Duration::from_millis(10), 0).status,
            SourceStatus::Unavailable(_)
        ));
        // And a non-loopback base is refused by the request layer itself.
        assert!(matches!(
            get_json(
                "http://10.0.0.1:8001/api/v1/nodes",
                None,
                Duration::from_millis(10)
            ),
            Err(AdapterError::NotLoopback(_))
        ));
    }
}
