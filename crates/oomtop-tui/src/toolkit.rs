//! Pure host-toolkit bridge for the `9 Clean` tab and `0 Tools` hub inside `oomtop-tui`.
//!
//! Keeps `oomtop-tui` 100% pure and deterministic in headless tests (`toolkit: None`), while allowing
//! `oomtop-cli` to plug in live Disk Cache Clean, VM Shrink, Startup Manager, Smart Model Slimmer,
//! Post-Mortem Flight Recorder, Cross-Agent Reservations, Pressure Guard, and Doctor diagnostics.

use oomtop_core::can_fit::ActiveReservation;
use oomtop_core::{Bytes, Snapshot};
use oomtop_state::FlightReport;

/// Sub-tools available inside `0 Tools` (`View::Tools`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolKind {
    SmartClean,
    Startup,
    ModelSlimmer,
    VmsAndBrowsers,
    FlightRecorder,
    Reservations,
    PressureGuard,
    Stale,
    Ports,
    Doctor,
}

impl ToolKind {
    pub const ALL: [ToolKind; 10] = [
        ToolKind::SmartClean,
        ToolKind::Startup,
        ToolKind::ModelSlimmer,
        ToolKind::VmsAndBrowsers,
        ToolKind::FlightRecorder,
        ToolKind::Reservations,
        ToolKind::PressureGuard,
        ToolKind::Stale,
        ToolKind::Ports,
        ToolKind::Doctor,
    ];

    pub fn id(self) -> &'static str {
        match self {
            ToolKind::SmartClean => "clean",
            ToolKind::Startup => "startup",
            ToolKind::ModelSlimmer => "slim",
            ToolKind::VmsAndBrowsers => "vms",
            ToolKind::FlightRecorder => "last-oom",
            ToolKind::Reservations => "reserve",
            ToolKind::PressureGuard => "guard",
            ToolKind::Stale => "stale",
            ToolKind::Ports => "ports",
            ToolKind::Doctor => "doctor",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            ToolKind::SmartClean => "Smart Clean (RAM + Disk + VMs)",
            ToolKind::Startup => "Startup & Login Bloat Manager",
            ToolKind::ModelSlimmer => "Smart Model Slimmer & Fit Advisor",
            ToolKind::VmsAndBrowsers => "VMs & Browser/Electron Breakdown",
            ToolKind::FlightRecorder => "Post-Mortem OOM Flight Recorder",
            ToolKind::Reservations => "Cross-Agent Memory Reservations",
            ToolKind::PressureGuard => "Pressure Guard / Watchdog",
            ToolKind::Stale => "Staleness, Leftovers & Duplicates",
            ToolKind::Ports => "Ports, Tunnels & Network Exposure",
            ToolKind::Doctor => "System & Source Doctor",
        }
    }

    pub fn cli_equiv(self) -> &'static str {
        match self {
            ToolKind::SmartClean => "oomtop clean",
            ToolKind::Startup => "oomtop startup",
            ToolKind::ModelSlimmer => "oomtop models --slim",
            ToolKind::VmsAndBrowsers => "oomtop sandboxes",
            ToolKind::FlightRecorder => "oomtop why --last-oom",
            ToolKind::Reservations => "oomtop reserve",
            ToolKind::PressureGuard => "oomtop guard",
            ToolKind::Stale => "oomtop stale",
            ToolKind::Ports => "oomtop ports",
            ToolKind::Doctor => "oomtop doctor",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskCleanItem {
    pub id: String,
    pub label: String,
    pub category: String,
    pub path: String,
    pub bytes: Bytes,
    pub files: usize,
    pub safe_default: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmCleanItem {
    pub action_id: String,
    pub label: String,
    pub host_footprint: Bytes,
    pub slack_bytes: Bytes,
    pub running_containers: u32,
    pub idle: bool,
    pub command_preview: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StartupRow {
    pub id: String,
    pub label: String,
    pub kind_title: String,
    pub user_scope: bool,
    pub enabled: bool,
    pub keep_alive: bool,
    pub broken_target: bool,
    pub user_toggleable: bool,
    pub live_bytes: Bytes,
    pub duty_pct: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SlimModelRow {
    pub id: String,
    pub name: String,
    pub path: String,
    pub format: String,
    pub size: Bytes,
    pub loaded: bool,
    pub tag: String,
    pub fit_summary: String,
    pub safe_to_delete: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolkitData {
    pub populated: bool,
    pub disk_items: Vec<DiskCleanItem>,
    pub vm_items: Vec<VmCleanItem>,
    pub startup_items: Vec<StartupRow>,
    pub slim_models: Vec<SlimModelRow>,
    pub slim_reclaimable: Bytes,
    pub reservations: Vec<ActiveReservation>,
    pub flight: FlightReport,
    pub doctor_lines: Vec<String>,
    pub guard_enabled: bool,
    pub guard_auto_unload: bool,
    pub guard_last_alert: Option<String>,
}

/// Commands emitted by `App` for `Session` to execute against [`HostToolkit`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolkitCmd {
    /// Rescan disk caches, startup items, models, VMs, reservations and flight recorder.
    Rescan { aggressive: bool },
    /// Toggle a user-owned startup item.
    ToggleStartup { id: String, enable: bool },
    /// Delete a confirmed unloaded duplicate/cold model file.
    DeleteModel { id: String },
    /// Execute a confirmed VM shrink/stop command.
    ShrinkVm { action_id: String },
    /// Acquire a cross-agent memory reservation.
    Reserve {
        owner: String,
        bytes: u64,
        gpu_bytes: u64,
        ttl_s: u64,
        note: String,
    },
    /// Release active reservation(s) matching id, owner, or `"all"`.
    ReleaseReservation { key: String },
    /// Update live Pressure Guard settings inside the TUI session.
    SetGuard { enabled: bool, auto_unload: bool },
}

pub trait HostToolkit: Send {
    fn refresh(&mut self, s: &Snapshot, full_scan: bool, aggressive: bool) -> ToolkitData;
    fn clean_disk(&mut self, ids: &[String], aggressive: bool) -> Result<(u64, usize, String), String>;
    fn shrink_vms(&mut self, action_ids: &[String]) -> Result<String, String>;
    fn toggle_startup(&mut self, id: &str, enable: bool, s: &Snapshot) -> Result<String, String>;
    fn delete_model(&mut self, id: &str, s: &Snapshot) -> Result<String, String>;
    fn reserve_memory(
        &mut self,
        owner: &str,
        bytes: u64,
        gpu_bytes: u64,
        ttl_s: u64,
        note: &str,
    ) -> Result<String, String>;
    fn release_reservation(&mut self, id_or_all: &str) -> Result<String, String>;
    fn set_guard(&mut self, enabled: bool, auto_unload: bool);
    fn tick_guard(&mut self, s: &Snapshot) -> Option<String>;
}
