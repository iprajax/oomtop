//! # oomtop-adapters
//!
//! Local model-server & sandbox adapters (SPEC §10, §11). Adapters probe **127.0.0.1 and local unix sockets
//! only**, only when a matching process exists (no port scanning), with 200 ms timeouts, no proxies and no
//! redirects. Probing is bounded per sample ([`PROBE_BUDGET_TIMEOUTS`]) and a server whose API failed or
//! timed out is left alone for a growing interval (4 s … 30 s) before it is asked again. Gentle actions (Ollama unload, `lms unload`) come before signals (SPEC §13) and run only when
//! a caller executes them after explicit confirmation.
//!
//! | module | what |
//! |---|---|
//! | [`models`] | Ollama, llama.cpp, sd.cpp, vLLM, LM Studio, MLX, generic weight users; gentle actions; stop guard |
//! | [`sandboxes`] | VMs, microVMs, containers, process sandboxes; configured VM sizes |
//! | [`docker`] | Docker Engine API (Docker, Docker Desktop, OrbStack, Colima, Rancher Desktop, Podman) |
//! | [`k8s`] | kubeconfig safety filter, local Kubernetes API (loopback plain HTTP only), response decoders |
//! | [`weights`] | weight files open or mapped by a process (macOS `proc_pidinfo`, Linux `/proc`) |
//! | [`model_files`] | load estimates from headers (never the weights) |
//! | [`model_index`] | model files on disk: sizes, last used, duplicates, which server has them loaded |
//! | [`prober`] | caches and budgets; [`probe`] uses a shared default [`Prober`] |

pub mod docker;
pub mod env;
pub mod http;
pub mod junk;
pub mod k8s;
pub mod model_files;
pub mod model_index;
pub mod models;
pub mod prober;
pub mod prom;
pub mod sandboxes;
pub mod slimmer;
pub mod startup;
pub mod vm_shrink;
pub mod weights;

pub use env::HostEnv;
pub use http::ensure_loopback;
pub use model_files::estimate_model_file;
pub use model_index::{IndexOptions, ModelIndex};
pub use models::{detect_model_servers, execute_gentle, gentle_actions, stop_guard, GentleAction, StopGuard};
pub use prober::{Prober, ProberConfig};
pub use sandboxes::detect_sandboxes;

use oomtop_core::{ModelServer, ProcId, Sandbox, Snapshot, SourceStatus};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use thiserror::Error;

/// Default HTTP timeout for adapter endpoints.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(200);
/// Bounds applied to `ProbeOptions::timeout` (config `adapters.timeout_ms`): probes run inside the sampling
/// loop, so a mistyped value must neither disable them (0) nor stall a refresh for long.
pub const MIN_TIMEOUT: Duration = Duration::from_millis(10);
pub const MAX_TIMEOUT: Duration = Duration::from_secs(2);
/// All model-server HTTP in one probe shares a budget of this many timeouts (400 ms by default); servers
/// that do not fit are listed process-level for that sample.
pub const PROBE_BUDGET_TIMEOUTS: u32 = 2;

#[derive(Debug, Clone, PartialEq)]
pub struct ProbeOptions {
    pub timeout: Duration,
    /// When false, only process/argv-level detection runs: no HTTP, no sockets, no file reads (replay,
    /// tests and `--offline`).
    pub http: bool,
    /// Per-kind port overrides from config `[adapters]` (e.g. "ollama" → 11434). Host is always 127.0.0.1.
    pub ports: BTreeMap<String, u16>,
}

impl ProbeOptions {
    /// `timeout` clamped to [`MIN_TIMEOUT`]..=[`MAX_TIMEOUT`].
    pub fn effective_timeout(&self) -> Duration {
        self.timeout.clamp(MIN_TIMEOUT, MAX_TIMEOUT)
    }
}

impl Default for ProbeOptions {
    fn default() -> Self {
        ProbeOptions {
            timeout: DEFAULT_TIMEOUT,
            http: true,
            ports: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AdapterError {
    #[error("refusing non-loopback endpoint {0}")]
    NotLoopback(String),
    #[error("http: {0}")]
    Http(String),
    /// A TLS failure in words ("TLS handshake failed: …", "client certificate rejected …").
    #[error("{0}")]
    Tls(String),
    #[error("HTTP status {0}")]
    Status(u16),
    #[error("timed out")]
    Timeout,
    #[error("{0}")]
    Io(String),
    #[error("unexpected response: {0}")]
    Decode(String),
    #[error("not supported for this server")]
    Unsupported,
}

/// Result of one probe.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Probe {
    pub model_servers: Vec<ModelServer>,
    pub sandboxes: Vec<Sandbox>,
    /// "adapter.<kind>" → status.
    pub status: BTreeMap<String, SourceStatus>,
    /// Weight files found open or mapped per process (written to `Process::model_files` by [`apply`]).
    pub process_model_files: BTreeMap<ProcId, Vec<String>>,
    /// Every container the engines listed, running or not (→ `Snapshot::isolation.containers`).
    pub containers: Vec<oomtop_core::cluster::ContainerInfo>,
    /// kubeconfig contexts with their safety verdicts, and API data of the callable ones (SPEC §11, §13).
    pub kube_contexts: Vec<oomtop_core::cluster::KubeContextSummary>,
    pub kube: Vec<oomtop_core::cluster::KubeApiData>,
}

fn shared() -> &'static Mutex<Prober> {
    static P: OnceLock<Mutex<Prober>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(Prober::default()))
}

/// Probes model servers and sandboxes for the processes in `snapshot` (groups should already be attributed
/// so `group_id` / `started_by_group` can be filled). Uses a process-wide [`Prober`] (caches, budgets).
pub fn probe(snapshot: &Snapshot, opts: &ProbeOptions) -> Probe {
    let mut p = shared().lock().unwrap_or_else(|e| e.into_inner());
    p.probe(snapshot, opts)
}

/// Writes probe results into the snapshot: model servers, sandboxes, per-process weight files, source
/// status; groups holding VM processes become lower bounds and get the sandbox's configured memory.
pub fn apply(snapshot: &mut Snapshot, probe: Probe) {
    for sb in &probe.sandboxes {
        let limit = sb.configured_mem.value;
        if !sb.footprint_lower_bound && limit.is_none() {
            continue;
        }
        for g in &mut snapshot.groups {
            if g.members.iter().any(|m| sb.host_pids.contains(&m.id)) {
                if sb.footprint_lower_bound {
                    g.lower_bound = true;
                }
                if g.configured_mem.is_none() {
                    g.configured_mem = limit;
                }
            }
        }
    }
    for (id, files) in &probe.process_model_files {
        if let Some(p) = snapshot.processes.iter_mut().find(|p| p.id == *id) {
            for f in files {
                if !p.model_files.contains(f) {
                    p.model_files.push(f.clone());
                }
            }
        }
    }
    snapshot.model_servers = probe.model_servers;
    snapshot.sandboxes = probe.sandboxes;
    snapshot.isolation.containers = probe.containers;
    snapshot.isolation.kube_contexts = probe.kube_contexts;
    snapshot.isolation.kube = probe.kube;
    snapshot.source_status.extend(probe.status);
}
