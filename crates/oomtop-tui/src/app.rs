//! TUI state machine (UX §2–§9): snapshot → headroom → mode → ranking → served rows; keys/mouse → effects.
//! Pure — no terminal or file I/O — so every behaviour is unit-testable with fixture snapshots; `lib.rs` owns
//! the event loop and performs [`Effect`]s (signals via the `Actuator`, learning via `oomtop-state`, config
//! writes via `oomtop-config`).
//!
//! Safety rules implemented here (SPEC §7, §13): actions target group roots only; every stop/suspend is an
//! inline confirmation naming the target and its estimated gain; SIGTERM first, SIGKILL only after a second
//! explicit confirmation on a target that ignored SIGTERM; `(pid, start_time)` is re-verified against the
//! latest snapshot before a plan is released (and again by the actuator right before signalling); protected
//! groups, oomtop itself and its ancestors are refused.

use crate::format::{ordinal, Fmt};
use crate::layout::{contains, HitTarget, LayoutClass, Regions};
use crate::settings::{SettingsCmd, SettingsModel, SettingsState};
use crate::timeline::{Frame, FrameRow, Marker, Timeline};
use oomtop_config::keymap::Keymap;
use oomtop_config::model::{Motion, SavedView, Sparklines};
use oomtop_config::Config;
use oomtop_core::actions::{
    is_protected_process, plan_group, ActionKind, ActionOutcome, ActionPlan, ActionTarget, ProtectContext,
};
use oomtop_core::can_fit::{can_fit, reclaim_candidates, Fit, Need};
use oomtop_core::headline::{input_from, render as render_headline, Headline};
use oomtop_core::headroom::{compute, is_reclaim_candidate, Headroom, HeadroomConfig};
use oomtop_core::history::History;
use oomtop_core::modes::{signals, Mode, ModeMachine};
use oomtop_core::pivot::{pivot, PivotBucket, PivotKey};
use oomtop_core::query::{
    eval, link_entities, parse_filter, understand, EntityView, Expr, Intent, Metric, TimeMetric, VocabEntity,
    Vocabulary,
};
use oomtop_core::ranking::{
    explain_rank, group_anomaly_score, group_candidates_with, query_scores, rank, ColdStartPriors,
    RankContext, RankState, RankWeights, RankedRow, ScoreParts,
};
use oomtop_core::units::parse_bytes;
use oomtop_core::why::{explain, Cause};
use oomtop_core::{Group, GroupKind, ProcId, ProcState, Process, Quality, Snapshot};
use ratatui::layout::Rect;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};

// ---------------------------------------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum View {
    Home,
    Processes,
    Models,
    Sandboxes,
    Reclaim,
    Timeline,
    /// Treemap of groups (area = footprint, hatching = staleness, accent = reclaimable).
    Map,
    /// Ports, tunnels, findings and the client × server matrix (SPEC §5 "Network").
    Network,
    /// CCleaner-style interactive checkbox cleaner for RAM, Disk caches, and idle VMs.
    Clean,
    /// Unified interactive hub for Startup, Model Slimmer, VMs/Browsers, Flight Recorder, Reservations, Guard, Stale & Doctor.
    Tools,
}

impl View {
    pub const ALL: [View; 10] = [
        View::Home,
        View::Processes,
        View::Models,
        View::Sandboxes,
        View::Reclaim,
        View::Timeline,
        View::Map,
        View::Network,
        View::Clean,
        View::Tools,
    ];
    pub fn title(self) -> &'static str {
        match self {
            View::Home => "Home",
            View::Processes => "Processes",
            View::Models => "Models",
            View::Sandboxes => "Sandboxes",
            View::Reclaim => "Reclaim",
            View::Timeline => "Timeline",
            View::Map => "Map",
            View::Network => "Network",
            View::Clean => "Clean",
            View::Tools => "Tools",
        }
    }
    pub fn from_action(a: &str) -> Option<View> {
        Some(match a {
            "view:home" | "view:groups" => View::Home,
            "view:processes" => View::Processes,
            "view:models" => View::Models,
            "view:sandboxes" => View::Sandboxes,
            "view:reclaim" => View::Reclaim,
            "view:timeline" => View::Timeline,
            "view:map" => View::Map,
            "view:network" | "view:ports" => View::Network,
            "view:clean" => View::Clean,
            "view:tools" => View::Tools,
            _ => return None,
        })
    }
    fn from_query(v: oomtop_core::query::View) -> View {
        use oomtop_core::query::View as Q;
        match v {
            Q::Home => View::Home,
            Q::Processes => View::Processes,
            Q::Models => View::Models,
            Q::Sandboxes => View::Sandboxes,
            Q::Reclaim => View::Reclaim,
            Q::Timeline => View::Timeline,
        }
    }
}

/// Side effects the event loop performs.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Quit,
    /// Ctrl-Z: hand the terminal back to the shell (job control, like vim or less); `fg` returns.
    Background,
    /// Execute a plan the user just confirmed (targets re-verified against the latest snapshot).
    Execute(ActionPlan),
    Pin {
        fingerprint: String,
        pinned: bool,
    },
    Mute {
        fingerprint: String,
        until_ms: Option<u64>,
    },
    Less {
        fingerprint: String,
    },
    Rename {
        fingerprint: String,
        alias: Option<String>,
    },
    /// The user selected/expanded an entity (learning signal; `searched` = after a query).
    Selected {
        fingerprint: String,
        searched: bool,
    },
    /// A query the user ran (learned completion).
    Query(String),
    /// Open the settings screen (the loop builds the model from the config layers).
    OpenSettings,
    Settings(SettingsCmd),
    /// Persist a saved query as an alias (`:save name`).
    SaveAlias {
        name: String,
        query: String,
    },
    /// Write one setting to the user config file (a toggle that should outlive the session).
    SaveSetting {
        key: String,
        value: String,
    },
    /// Open a path (cwd, model file) with the OS opener.
    Open(String),
    /// Sample now instead of waiting for the refresh interval (`ctrl-l`).
    Refresh,
    /// Switch to a named layout (`:layout NAME`, or a saved view's `layout`); the loop reads the file.
    Layout(String),
    /// Execute a confirmed `9 Clean` multi-domain sweep (RAM groups + Disk cache buckets + VM shrinkers).
    CleanSweep {
        plan: ActionPlan,
        disk_ids: Vec<String>,
        vm_ids: Vec<String>,
        aggressive: bool,
    },
    /// Execute a host toolkit command (Startup toggle, Model Slimmer delete, VM shrink, Reservation, Guard, Rescan).
    Toolkit(crate::toolkit::ToolkitCmd),
}

/// What the input line is collecting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Filter(String),
    Command(String),
    Palette(String),
    Rename(String),
}

impl Input {
    pub fn buffer(&self) -> &str {
        match self {
            Input::Filter(b) | Input::Command(b) | Input::Palette(b) | Input::Rename(b) => b,
        }
    }
    fn buffer_mut(&mut self) -> &mut String {
        match self {
            Input::Filter(b) | Input::Command(b) | Input::Palette(b) | Input::Rename(b) => b,
        }
    }
}

/// Identity of a list row; survives refreshes and reorders.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RowKey {
    Group(String),
    Member(String, ProcId),
    Proc(ProcId),
    Model(String),
    Sandbox(String),
    /// "All reclaim candidates" row in the Reclaim view.
    ReclaimAll,
    /// A row of the scrubbed timeline frame (informational).
    Past(String),
    /// A pivot bucket on Home (`b`): owner / project / kind / sandbox / cohort key.
    Bucket(String),
    /// A listening socket in the Network view: `proto/port/pid/path`.
    Listener(String),
    /// One checkbox item in `9 Clean` (`ram:<group_id>`, `disk:<id>`, `vm:<action_id>`).
    CleanItem(String),
    /// One tool entry in the `0 Tools` hub index.
    ToolHub(crate::toolkit::ToolKind),
    /// One interactive row inside an opened `0 Tools` sub-tool.
    ToolItem(String),
}

/// One row of the `9 Clean` catalog (RAM group, Disk cache bucket, or shrinkable VM).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanRowInfo {
    pub id: String,
    pub area: &'static str,
    pub area_badge: String,
    pub label: String,
    pub bytes: u64,
    pub safe_default: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub key: RowKey,
    pub depth: u8,
    pub moved: bool,
}

/// Overlays drawn over the body.
#[derive(Debug, Clone, PartialEq)]
pub enum Overlay {
    Help,
    Details,
    /// "Why is this here?" for the selected row.
    WhyRank,
    /// `:why` — ranked causes of slowness / pressure.
    WhySlow,
    /// A computed answer (e.g. `:headroom 13G`), one line per entry.
    Answer(String, Vec<String>),
}

/// What a confirmation was opened for, so it can be rebuilt from a newer snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmOrigin {
    /// Stop the group of `Confirm::row` (SIGTERM, or the SIGKILL offer after an ignored SIGTERM).
    Stop,
    /// Suspend / resume the group of `Confirm::row`.
    Suspend,
    /// Stop every reclaim candidate.
    ReclaimAll,
    /// CCleaner-style Smart Clean across orphans, abandoned servers, broken/stopped processes, idle models and daemons.
    CleanRam(oomtop_core::clean::CleanScope),
    /// Confirmed checkbox sweep from the `9 Clean` tab (RAM + Disk + VMs).
    CleanChecked,
    /// Confirmed deletion of an unloaded duplicate/cold model from `0 Tools -> Model Slimmer`.
    DeleteSlimModel(usize),
    /// Confirmed stop/shrink of a container/Linux VM from `0 Tools -> VMs & Browsers`.
    ShrinkVm(usize),
}

/// Where the last frame put the confirmation prompt in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ConfirmInline {
    /// The row it names was not drawn (scrolled away, another view, an overlay).
    #[default]
    NotDrawn,
    /// Drawn, but the row was too narrow for the whole prompt.
    Clipped,
    /// The whole prompt is on the row.
    Full,
}

/// What the message line shows when no input line or confirmation is up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice<'a> {
    /// An insight (auto-expiring).
    Toast(&'a str),
    /// The result of the last key, command or action.
    Status(&'a str),
}

/// Result of re-validating a pending confirmation against the current snapshot.
#[derive(Debug, Clone, PartialEq)]
enum Recheck {
    /// Same targets, signals and warnings.
    Same,
    /// The prompt was replaced with what applies now; the user has not agreed to it yet.
    Changed,
    /// A target's process is gone (exited or pid reused): the message says so.
    Exited(String),
    /// Nothing can be offered any more (no candidates left, now protected): the reason.
    Refused(String),
}

/// An inline confirmation. `prompt` is the whole text (`question` + `tail`); the renderer may wrap it but
/// never drops the tail (warnings and "y / n").
#[derive(Debug, Clone, PartialEq)]
pub struct Confirm {
    pub plan: ActionPlan,
    pub prompt: String,
    /// What is stopped, with which signal, for which gain.
    pub question: String,
    /// Warnings the user must read before `y`, then "y / n".
    pub tail: String,
    pub row: Option<RowKey>,
    pub origin: ConfirmOrigin,
    /// `y` arrived before the prompt could have been read (a paste, type-ahead) and was ignored.
    pub too_soon: bool,
    /// Input clock when the prompt (or its last material change) appeared.
    opened_ms: Option<u64>,
    /// `y` is ignored for this long after `opened_ms`.
    hold_ms: u64,
}

impl Confirm {
    fn new(
        plan: ActionPlan,
        question: String,
        warnings: &str,
        row: Option<RowKey>,
        origin: ConfirmOrigin,
    ) -> Confirm {
        let w = warnings.trim();
        let tail = if w.is_empty() {
            "y / n".to_string()
        } else {
            format!("{w} y / n")
        };
        Confirm {
            plan,
            prompt: format!("{question} {tail}"),
            question,
            tail,
            row,
            origin,
            too_soon: false,
            opened_ms: None,
            hold_ms: CONFIRM_HOLD_MS,
        }
    }

    /// What the user agreed to, minus numbers that drift between samples: targets, signals, warnings.
    fn material(&self) -> (Vec<(&str, ProcId, ActionKind)>, &str) {
        (
            self.plan
                .targets
                .iter()
                .map(|t| (t.group_id.as_str(), t.root, t.kind))
                .collect(),
            self.tail.as_str(),
        )
    }

    fn mark_changed(&mut self, now: Option<u64>) {
        self.question = format!("{UPDATED}{}", self.question);
        self.prompt = format!("{} {}", self.question, self.tail);
        self.opened_ms = now;
        self.hold_ms = CONFIRM_CHANGED_HOLD_MS;
        self.too_soon = false;
    }
}

/// A signal that was sent and is being followed up (SIGKILL offer, measured gain).
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub target: ActionTarget,
    pub sent_ms: u64,
    pub available_before: Option<u64>,
    pub nagged: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum Undo {
    Pin(String, bool),
    Mute(String, bool),
    Rename(String, Option<String>),
    Less(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeSort {
    Rank,
    Footprint,
    Resident,
    Cpu,
    Name,
    Kind,
    State,
    Tag,
    Members,
    Gpu,
    Swapped,
    Idle,
    Reclaim,
    /// Time and staleness (SPEC §5): oldest, least-used (duty ascending), most idle rent, most stale first.
    Age,
    Duty,
    Rent,
    Stale,
}

impl HomeSort {
    /// Parses a sort key (`:sort`, layout `sort`, or column header id).
    pub fn parse(s: &str) -> Option<HomeSort> {
        Some(match s.to_lowercase().as_str() {
            "rank" | "because" => HomeSort::Rank,
            "footprint" | "mem" | "memory" => HomeSort::Footprint,
            "resident" | "res" | "rss" => HomeSort::Resident,
            "cpu" => HomeSort::Cpu,
            "name" => HomeSort::Name,
            "kind" => HomeSort::Kind,
            "state" => HomeSort::State,
            "tag" => HomeSort::Tag,
            "members" | "procs" => HomeSort::Members,
            "gpu" => HomeSort::Gpu,
            "swapped" | "swap" => HomeSort::Swapped,
            "idle" => HomeSort::Idle,
            "reclaim" => HomeSort::Reclaim,
            other => match oomtop_core::query::TimeMetric::parse(other)? {
                TimeMetric::Age => HomeSort::Age,
                TimeMetric::Duty => HomeSort::Duty,
                TimeMetric::Rent => HomeSort::Rent,
                TimeMetric::Stale => HomeSort::Stale,
            },
        })
    }

    /// Natural initial direction by column data type: `true` = Ascending (▲) for strings/categories/duty,
    /// `false` = Descending (▼) for numeric byte/CPU/rank/age/staleness magnitudes.
    pub fn default_asc(self) -> bool {
        matches!(
            self,
            HomeSort::Name | HomeSort::Kind | HomeSort::State | HomeSort::Tag | HomeSort::Duty
        )
    }

    /// Canonical column header id highlighted on `1 Home`.
    pub fn col_id(self) -> &'static str {
        match self {
            HomeSort::Rank => "because",
            HomeSort::Footprint => "footprint",
            HomeSort::Resident => "resident",
            HomeSort::Cpu => "cpu",
            HomeSort::Name => "name",
            HomeSort::Kind => "kind",
            HomeSort::State => "state",
            HomeSort::Tag => "tag",
            HomeSort::Members => "members",
            HomeSort::Gpu => "gpu",
            HomeSort::Swapped => "swapped",
            HomeSort::Idle => "idle",
            HomeSort::Reclaim => "reclaim",
            HomeSort::Age => "age",
            HomeSort::Duty => "duty",
            HomeSort::Rent => "rent",
            HomeSort::Stale => "stale",
        }
    }

    /// The time metric of a time sort.
    pub fn time_metric(self) -> Option<TimeMetric> {
        Some(match self {
            HomeSort::Age => TimeMetric::Age,
            HomeSort::Duty => TimeMetric::Duty,
            HomeSort::Rent => TimeMetric::Rent,
            HomeSort::Stale => TimeMetric::Stale,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            HomeSort::Rank => "rank",
            HomeSort::Footprint => "memory",
            HomeSort::Resident => "resident",
            HomeSort::Cpu => "cpu",
            HomeSort::Name => "name",
            HomeSort::Kind => "kind",
            HomeSort::State => "state",
            HomeSort::Tag => "tag",
            HomeSort::Members => "members",
            HomeSort::Gpu => "gpu",
            HomeSort::Swapped => "swapped",
            HomeSort::Idle => "idle",
            HomeSort::Reclaim => "reclaim",
            HomeSort::Age => "age",
            HomeSort::Duty => "duty",
            HomeSort::Rent => "rent",
            HomeSort::Stale => "stale",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcSort {
    Footprint,
    Resident,
    NonResident,
    Gpu,
    Swapped,
    Cpu,
    Pid,
    Name,
    Group,
    State,
    Idle,
    /// Oldest first.
    Age,
    /// Least CPU time per hour of life first.
    Duty,
    /// Most idle rent (GiB-hours) first.
    Rent,
    User,
    Cmdline,
}

impl ProcSort {
    pub fn parse(s: &str) -> Option<ProcSort> {
        Some(match s.to_lowercase().as_str() {
            "footprint" | "mem" | "memory" => ProcSort::Footprint,
            "resident" | "res" | "rss" => ProcSort::Resident,
            "non_resident" | "non-res" | "nonres" => ProcSort::NonResident,
            "gpu" => ProcSort::Gpu,
            "swapped" | "swap" => ProcSort::Swapped,
            "cpu" => ProcSort::Cpu,
            "pid" => ProcSort::Pid,
            "name" => ProcSort::Name,
            "group" => ProcSort::Group,
            "state" => ProcSort::State,
            "idle" => ProcSort::Idle,
            "age" | "uptime" | "oldest" => ProcSort::Age,
            "duty" | "duty-cycle" => ProcSort::Duty,
            "rent" | "idle-rent" => ProcSort::Rent,
            "user" => ProcSort::User,
            "cmdline" | "command" => ProcSort::Cmdline,
            _ => return None,
        })
    }

    pub fn default_asc(self) -> bool {
        matches!(
            self,
            ProcSort::Pid
                | ProcSort::Name
                | ProcSort::Group
                | ProcSort::State
                | ProcSort::Duty
                | ProcSort::User
                | ProcSort::Cmdline
        )
    }

    pub fn col_id(self) -> &'static str {
        match self {
            ProcSort::Footprint => "footprint",
            ProcSort::Resident => "resident",
            ProcSort::NonResident => "non_resident",
            ProcSort::Gpu => "gpu",
            ProcSort::Swapped => "swapped",
            ProcSort::Cpu => "cpu",
            ProcSort::Pid => "pid",
            ProcSort::Name => "name",
            ProcSort::Group => "group",
            ProcSort::State => "state",
            ProcSort::Idle => "idle",
            ProcSort::Age => "age",
            ProcSort::Duty => "duty",
            ProcSort::Rent => "rent",
            ProcSort::User => "user",
            ProcSort::Cmdline => "cmdline",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ProcSort::Footprint => "footprint",
            ProcSort::Resident => "resident",
            ProcSort::NonResident => "non-res",
            ProcSort::Gpu => "gpu",
            ProcSort::Swapped => "swapped",
            ProcSort::Cpu => "cpu",
            ProcSort::Pid => "pid",
            ProcSort::Name => "name",
            ProcSort::Group => "group",
            ProcSort::State => "state",
            ProcSort::Idle => "idle",
            ProcSort::Age => "age",
            ProcSort::Duty => "duty",
            ProcSort::Rent => "rent",
            ProcSort::User => "user",
            ProcSort::Cmdline => "command",
        }
    }
}

/// What the Timeline view draws (`v` cycles): the scrubbable ranked list, lifelines, or memory strata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimelineMode {
    #[default]
    List,
    Lifelines,
    Strata,
}

impl TimelineMode {
    pub fn as_str(self) -> &'static str {
        match self {
            TimelineMode::List => "list",
            TimelineMode::Lifelines => "lifelines",
            TimelineMode::Strata => "strata",
        }
    }
}

/// Where the arrow keys go in the Network view: the ports table or the client × server matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetFocus {
    #[default]
    Ports,
    Matrix,
}

/// A row-order transition in flight (UX §8 motion): rows glide from their old place for ~150 ms.
#[derive(Debug, Clone, PartialEq)]
pub struct Glide {
    pub motion: crate::viz::motion::RowMotion,
    /// Input clock when the re-sort happened.
    pub started_ms: u64,
}

/// The treemap as last drawn: tile layout and the row each input item stands for (arrow-key navigation).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MapNav {
    pub layout: crate::viz::treemap::TreemapLayout,
    pub keys: Vec<RowKey>,
}

/// A "Your things" chip (UX §5.5): pinned + top-affinity running entities, aggregated by fingerprint.
#[derive(Debug, Clone, PartialEq)]
pub struct Chip {
    pub fingerprint: String,
    pub label: String,
    pub count: usize,
    pub footprint: Option<u64>,
    pub status: String,
    pub pinned: bool,
    pub running: bool,
    pub group_id: Option<String>,
}

/// A palette suggestion.
#[derive(Debug, Clone, PartialEq)]
pub struct Suggestion {
    pub label: String,
    pub detail: String,
    pub action: PaletteAction,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PaletteAction {
    Select(String),
    Filter(String),
    Command(String),
    Action(String),
    View(View),
}

/// Mouse input, already decoded from crossterm (`at_ms` from a monotonic clock, for double clicks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseKind {
    Down,
    Drag,
    ScrollUp,
    ScrollDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseInput {
    pub kind: MouseKind,
    pub col: u16,
    pub row: u16,
    pub at_ms: u64,
}

/// Commands accepted by `:` (and listed by the palette).
pub const COMMANDS: &[(&str, &str)] = &[
    ("reclaim", "show reclaim candidates"),
    ("headroom", "can I load SIZE now? e.g. :headroom 13G"),
    ("why", "why is it slow / under pressure"),
    ("pin", "pin an entity: :pin sd-server"),
    ("clean", "open 9 Clean checkbox cleaner (or :clean [analyze | aggressive])"),
    ("tools", "open 0 Tools hub (Startup, Model Slimmer, Flight Recorder, Guard, Doctor…)"),
    ("startup", "open Startup & Login Bloat Manager inside TUI"),
    ("slim", "open Smart Model Slimmer & Hardware Fit Advisor"),
    ("vms", "open VM RAM Shrinker & Browser/Electron Helper Breakdown"),
    ("browsers", "open Browser & Electron Helper Sub-Role Breakdown"),
    ("last-oom", "open Post-Mortem 15m OOM Flight Recorder"),
    ("reserve", "manage cross-agent memory leases: :reserve [8G | release ID | clear]"),
    ("guard", "toggle Pressure Guard watchdog: :guard [on | off | auto]"),
    ("stale", "open Staleness, Leftovers & Duplicates inspector"),
    ("doctor", "open System & Source Doctor inside TUI"),
    ("mute", "mute an entity: :mute chrome"),
    ("rename", "rename the selected entity"),
    ("mode", "pin a mode: :mode pressure | auto"),
    (
        "sort",
        "sort: rank | footprint | gpu | cpu | name | idle | reclaim | age | duty | rent | stale | pid | resident",
    ),
    ("layout", "switch layout: :layout llm-dev | adaptive"),
    ("pivot", "group Home by: :pivot owner | project | kind | sandbox | cohort | off"),
    ("map", "treemap of groups (area = memory)"),
    ("network", "ports, tunnels and who talks to whom"),
    ("filter", "apply a filter: :filter kind:daemon"),
    ("clear", "clear the filter"),
    ("save", "save the current filter as an alias: :save gpu-work"),
    ("view", "apply a saved view: :view gpu-work"),
    ("stop", "stop the selected group (confirms)"),
    ("suspend", "suspend/resume the selected group (confirms)"),
    ("unpin", "unpin an entity: :unpin sd-server"),
    ("unmute", "unmute an entity: :unmute chrome"),
    ("settings", "open settings"),
    ("help", "show keys"),
    ("quit", "quit"),
];

/// Short tag telling same-named groups apart: the root pid (session ids are `agent:<rule-id>:<pid>`); an id
/// that still ends in a session hash (`agent:3f2a…`, older recordings) shows its first four characters. A
/// decimal tail is a pid, never a hash.
pub fn disambiguator(g: &Group) -> String {
    let tail = g.id.rsplit(':').next().unwrap_or(&g.id);
    let hash = tail.len() >= 6
        && tail.chars().all(|c| c.is_ascii_hexdigit())
        && !tail.chars().all(|c| c.is_ascii_digit());
    if hash {
        tail.chars().take(4).collect()
    } else if let Some(r) = g.root {
        format!("pid {}", r.pid)
    } else {
        tail.chars().take(8).collect()
    }
}

/// Keymap key string → the short form shown in hints: `ctrl-k` → `^K`, `space` → `space`, `x` → `x`.
pub fn display_key(k: &str) -> String {
    match k.strip_prefix("ctrl-") {
        Some(rest) if rest.chars().count() == 1 => format!("^{}", rest.to_uppercase()),
        _ => match k {
            "pageup" => "pgup".into(),
            "pagedown" => "pgdn".into(),
            _ => k.to_string(),
        },
    }
}

/// Actions bound (global context) to F1..F10, in order; `None` for an unbound key.
pub fn fkey_actions(km: &Keymap) -> Vec<Option<String>> {
    (1..=10)
        .map(|n| km.action("global", &format!("F{n}")).map(str::to_string))
        .collect()
}

/// Short htop-style label for an action on the function-key bar ("Help", "Setup", "SortBy"…).
pub fn fkey_label(action: &str) -> &'static str {
    match action {
        "help" => "Help",
        "settings" => "Setup",
        "palette" => "Search",
        "filter" => "Filter",
        "tree" => "Tree",
        "sort-by" => "SortBy",
        "sort" => "Sort",
        "why" => "Why",
        "view:reclaim" => "Reclaim",
        "stop" => "Stop",
        "suspend" => "Pause",
        "quit" => "Quit",
        "command" => "Cmd",
        "watch" => "Watch",
        "compare" => "Compare",
        "pin" => "Pin",
        "mute" => "Mute",
        "refresh" => "Refresh",
        "view:home" => "Home",
        "view:processes" => "Procs",
        "view:models" => "Models",
        "view:sandboxes" => "Sandbox",
        "view:timeline" => "Timeline",
        "view:map" => "Map",
        "view:network" => "Net",
        "view:clean" => "Clean",
        "view:tools" => "Tools",
        "pivot" => "GroupBy",
        "timeline-mode" => "Mode",
        "headline-action" => "Action",
        _ => "",
    }
}

/// Short (≤ 4 chars) function-key label for narrow terminals; empty → the long label is truncated.
pub fn fkey_short(action: &str) -> &'static str {
    match action {
        "help" => "Help",
        "settings" => "Set",
        "palette" => "Find",
        "filter" => "Filt",
        "tree" => "Tree",
        "sort-by" | "sort" => "Sort",
        "why" => "Why",
        "view:reclaim" => "Recl",
        "stop" => "Stop",
        "quit" => "Quit",
        _ => "",
    }
}

/// Sort keys offered by the F6 "SortBy" picker for a view (first = the view's default).
pub fn sort_choices(view: View) -> &'static [(&'static str, &'static str)] {
    match view {
        View::Processes => &[
            ("footprint", "true memory"),
            ("cpu", "CPU %"),
            ("resident", "resident (RSS)"),
            ("pid", "process id"),
            ("name", "name"),
            ("age", "age (oldest first)"),
            ("duty", "duty cycle (least used first)"),
            ("rent", "idle rent, GiB-hours"),
        ],
        _ => &[
            ("rank", "personalized rank (default)"),
            ("footprint", "true memory"),
            ("cpu", "CPU %"),
            ("gpu", "GPU memory"),
            ("idle", "idle time"),
            ("reclaim", "reclaimable memory"),
            ("name", "name"),
            ("age", "age (oldest first)"),
            ("duty", "duty cycle (least used first)"),
            ("rent", "idle rent, GiB-hours"),
            ("stale", "staleness (most stale first)"),
        ],
    }
}

/// Keys of the default preset, for hints when no keymap was handed over.
const DEFAULT_HINTS: &[(&str, &str)] = &[
    ("headline-action", "r"),
    ("stop", "x"),
    ("suspend", "z"),
    ("filter", "/"),
    ("command", ":"),
    ("palette", "^K"),
    ("pin", "p"),
    ("mute", "m"),
    ("watch", "w"),
    ("compare", "c"),
    ("why", "i"),
    ("settings", ","),
    ("help", "?"),
    ("quit", "q"),
    ("sort-by", "F6"),
    ("tree", "F5"),
    ("collapse", "h"),
    ("expand", "l"),
    ("move:page-up", "pgup"),
    ("move:page-down", "pgdn"),
    ("move:top", "g"),
    ("move:bottom", "G"),
    ("less", "-"),
    ("undo", "u"),
    ("pin-mode", "M"),
    ("view:reclaim", "5"),
    ("view:map", "7"),
    ("view:network", "8"),
    ("pivot", "b"),
    ("timeline-mode", "v"),
    ("stream", "s"),
    ("details:down", "J"),
    ("details:up", "K"),
];

/// Double-click window.
const DOUBLE_CLICK_MS: u64 = 400;

/// Status line while the tab row has the keyboard.
const TABS_HINT: &str = "tabs: ← → switch views · ↓ or enter back to the list";
/// After this long without exiting, a SIGTERM target gets the SIGKILL offer hint.
const KILL_OFFER_AFTER_MS: u64 = 5_000;
/// Sparkline points kept per group.
pub const SPARK_POINTS: usize = 40;
/// Mute duration for `m` (30 days).
pub const MUTE_MS: u64 = 30 * 86_400_000;
/// Toast lifetime.
const TOAST_MS: u64 = 6_000;
/// A `y` this soon after the prompt appeared cannot be an answer to it (pasted text, type-ahead): ignored.
pub const CONFIRM_HOLD_MS: u64 = 150;
/// The same guard after the prompt changed under the user (a new warning, a different target list).
pub const CONFIRM_CHANGED_HOLD_MS: u64 = 800;
/// Upper bound for the correction of the snapshot clock in [`App::on_outcomes`].
const MAX_SNAPSHOT_LAG_MS: u64 = 10_000;
/// Prefix of a confirmation that changed after it was first shown.
const UPDATED: &str = "Updated: ";
/// Longest pasted text accepted into an input line.
const PASTE_MAX: usize = 512;
/// Names listed in the reclaim-all prompt before "+N more" (the rows below list every candidate).
const RECLAIM_NAMES: usize = 4;

// ---------------------------------------------------------------------------------------------------------
// App
// ---------------------------------------------------------------------------------------------------------

/// A model file on disk (SPEC §10), from the CLI's model index; shown under the Models view.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiskModel {
    /// Display name (`org/repo/file`, `model:tag`, file name).
    pub name: String,
    /// Path as found and with symlinks resolved; either may match a process's mapped weight file.
    pub path: String,
    pub real_path: String,
    pub size: u64,
    /// `gguf`, `safetensors`, `ollama`, …
    pub format: String,
    /// Last access or modification, ms since the epoch.
    pub last_used_ms: Option<u64>,
    /// Another file has the same size and partial hash.
    pub duplicate: bool,
}

impl DiskModel {
    /// Who has this file loaded in `s`: the model server's label, else the process name.
    pub fn loaded_by(&self, s: &Snapshot) -> Option<String> {
        let hit = |f: &str| f == self.path || f == self.real_path;
        for ms in &s.model_servers {
            if ms.models.iter().any(|m| m.file.as_deref().is_some_and(hit)) {
                return Some(ms.id.clone());
            }
        }
        s.processes
            .iter()
            .find(|p| p.model_files.iter().any(|f| hit(f)))
            .map(|p| p.name.clone())
    }
}

fn plural(n: u32) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// "tcp 11434 (all interfaces)" / "unix /tmp/ollama.sock".
pub fn listener_where(l: &oomtop_core::net::Listener) -> String {
    match l.path.as_deref() {
        Some(p) if l.proto == oomtop_core::net::Proto::Unix => format!("unix {p}"),
        _ => format!("{} {} ({})", l.proto.as_str(), l.port, l.scope.as_str()),
    }
}

/// Duty cycle as text: "<0.1%", "0.4%", "12%".
pub fn duty_text(d: f64) -> String {
    if !d.is_finite() {
        "n/a".into()
    } else if d < 0.1 {
        "<0.1%".into()
    } else if d < 10.0 {
        format!("{d:.1}%")
    } else {
        format!("{d:.0}%")
    }
}

/// Stable identity of a listener row: `proto/port/pid/path`.
pub fn listener_key(l: &oomtop_core::net::Listener) -> String {
    format!(
        "{}/{}/{}/{}",
        l.proto.as_str(),
        l.port,
        l.owner.pid,
        l.path.as_deref().unwrap_or("")
    )
}

/// Typed option comparator with `None` always last (`NULLS LAST`) regardless of direction.
fn cmp_opt_ord<T: Ord>(a: Option<T>, b: Option<T>, asc: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Some(x), Some(y)) => {
            if asc {
                x.cmp(&y)
            } else {
                y.cmp(&x)
            }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// Typed `f64` comparator with `None` / NaN always last (`NULLS LAST`).
fn cmp_opt_f64(a: Option<f64>, b: Option<f64>, asc: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let clean = |v: Option<f64>| v.filter(|x| x.is_finite());
    match (clean(a), clean(b)) {
        (Some(x), Some(y)) => {
            let o = x.partial_cmp(&y).unwrap_or(Ordering::Equal);
            if asc {
                o
            } else {
                o.reverse()
            }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// Case-insensitive string comparator with empty / `"-"` values always last (`NULLS LAST`).
fn cmp_nonempty_str(a: &str, b: &str, asc: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let norm = |s: &str| {
        let t = s.trim();
        (!t.is_empty() && t != "-").then(|| t.to_lowercase())
    };
    match (norm(a), norm(b)) {
        (Some(x), Some(y)) => {
            if asc {
                x.cmp(&y)
            } else {
                y.cmp(&x)
            }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// Order of two time-metric values (SPEC §5): larger first except `duty` (least used first); unknown last.
pub fn cmp_time(m: TimeMetric, x: Option<f64>, y: Option<f64>) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (x, y) {
        (Some(x), Some(y)) => {
            let o = x.partial_cmp(&y).unwrap_or(Ordering::Equal);
            if m.descending() {
                o.reverse()
            } else {
                o
            }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// A process's time metric (age, duty, rent; processes have no staleness score of their own).
pub fn process_time(p: &Process, m: TimeMetric) -> Option<f64> {
    match m {
        TimeMetric::Age => p.age_s.value.map(|a| a as f64),
        TimeMetric::Duty => p.duty_pct.value,
        TimeMetric::Rent => p.idle_rent_gib_h.value,
        TimeMetric::Stale => None,
    }
}

/// Adds the time metrics of a process to a hand-built [`EntityView`] so `age>1d duty<1% rent>10` filter the
/// Processes view too.
trait WithProcessTimes {
    fn with_process_times(self, p: &Process) -> Self;
}

impl WithProcessTimes for EntityView {
    fn with_process_times(mut self, p: &Process) -> Self {
        for m in [TimeMetric::Age, TimeMetric::Duty, TimeMetric::Rent] {
            self.set_time_value(m, process_time(p, m));
        }
        self
    }
}

/// Parent → child order for the Processes tree (F5), keeping the current sort among siblings. A process whose
/// parent is not in `procs` (filtered out, exited, pid 1) is a root. Depth is capped so a deep chain stays
/// readable; cycles (pid reuse races) cannot loop because every process is placed once.
pub fn process_tree(procs: &[&Process]) -> Vec<(u8, ProcId)> {
    const MAX_DEPTH: u8 = 16;
    let present: HashSet<u32> = procs.iter().map(|p| p.id.pid).collect();
    let mut children: HashMap<u32, Vec<usize>> = HashMap::new();
    let mut roots = Vec::new();
    for (i, p) in procs.iter().enumerate() {
        match p.ppid {
            Some(pp) if pp != p.id.pid && present.contains(&pp) => children.entry(pp).or_default().push(i),
            _ => roots.push(i),
        }
    }
    let mut out = Vec::with_capacity(procs.len());
    let mut placed = vec![false; procs.len()];
    let mut stack: Vec<(usize, u8)> = roots.into_iter().rev().map(|i| (i, 0)).collect();
    while let Some((i, d)) = stack.pop() {
        if std::mem::replace(&mut placed[i], true) {
            continue;
        }
        out.push((d, procs[i].id));
        if let Some(kids) = children.get(&procs[i].id.pid) {
            for &k in kids.iter().rev() {
                stack.push((k, (d + 1).min(MAX_DEPTH)));
            }
        }
    }
    // Anything left (a parent cycle) is appended flat.
    for (i, p) in procs.iter().enumerate() {
        if !placed[i] {
            out.push((0, p.id));
        }
    }
    out
}

/// Views remembered for `esc` (back).
const BACK_DEPTH: usize = 16;

#[derive(Debug)]
pub struct App {
    pub snapshot: Snapshot,
    /// Model files on disk (Models view, "On disk" section); empty until the CLI's index arrives.
    pub disk_models: Vec<DiskModel>,
    /// A snapshot was shown before this one (insights compare against it). Only the flag is kept: the
    /// previous snapshot itself is dropped after `update` so the TUI never holds two full snapshots
    /// (~700 processes each; SPEC §14 RSS budget).
    had_prev: bool,
    pub headroom: Headroom,
    pub headline: Headline,
    pub modes: ModeMachine,
    pub mode: Mode,
    pub causes: Vec<Cause>,

    // config
    pub fmt: Fmt,
    pub weights: RankWeights,
    pub protect: ProtectContext,
    pub headroom_cfg: HeadroomConfig,
    pub motion: Motion,
    pub sparklines: Sparklines,
    pub compact_density: bool,
    pub header_rows: Vec<String>,
    pub aliases: BTreeMap<String, String>,
    pub views: Vec<SavedView>,
    pub ascii: bool,

    // personalization (loaded by the loop; never persisted from here)
    pub affinity: HashMap<String, f64>,
    pub frecency: HashMap<String, f64>,
    pub pinned: HashSet<String>,
    pub muted: HashSet<String>,
    pub less: HashMap<String, u32>,
    pub renames: HashMap<String, String>,
    pub entity_names: HashMap<String, String>,
    pub past_queries: Vec<String>,

    // ranking
    rank_state: RankState,
    /// Home ranking as served (after filter), stable order.
    pub ranked: Vec<RankedRow>,
    pub parts: HashMap<String, ScoreParts>,
    pub home_sort: HomeSort,
    pub home_sort_asc: bool,
    pub proc_sort: ProcSort,
    pub proc_sort_asc: bool,
    pub model_sort: Option<(String, bool)>,
    pub sandbox_sort: Option<(String, bool)>,
    pub net_sort: Option<(String, bool)>,
    pub clean_sort: (String, bool),
    group_idx: HashMap<String, usize>,
    proc_idx: HashMap<ProcId, usize>,
    first_seen: HashMap<String, u64>,
    pub sparks: HashMap<String, Vec<u64>>,
    pub swap_series: Vec<u64>,
    pub avail_series: Vec<u64>,
    pub cpu_series: Vec<f64>,
    /// Groups whose numbers changed noticeably this refresh (one-refresh bold marker).
    pub changed: HashSet<String>,
    pub chips: Vec<Chip>,
    dup_labels: HashSet<String>,
    /// Time of the first snapshot (novelty applies to entities seen later).
    boot_ms: Option<u64>,

    // list
    pub rows: Vec<Row>,
    pub selected: usize,
    selected_key: Option<RowKey>,
    /// Views left by switching, most recent last, with the row selected there: `esc`, once nothing is left to
    /// close on screen, goes back like a browser's back button (bounded by [`BACK_DEPTH`]).
    back: Vec<(View, Option<RowKey>)>,
    pub expanded: HashSet<String>,
    pub list_offset: Cell<usize>,
    pub regions: RefCell<Regions>,
    pub area: Rect,

    // modes of interaction
    pub view: View,
    pub overlay: Option<Overlay>,
    pub help_scroll: usize,
    /// Last scroll position that still shows new help rows (set by the renderer from the wrapped text).
    pub help_max_scroll: Cell<usize>,
    /// Details scroll position (pane in wide layouts, overlay otherwise) and the row it belongs to: another
    /// selected row starts at the top again.
    pub details_scroll: usize,
    pub details_scroll_row: Option<RowKey>,
    /// Last scroll position that still shows new details rows (set by the renderer).
    pub details_max_scroll: Cell<usize>,
    /// The tab row has the keyboard (up from the first row): left/right switch views, down returns.
    pub tabs_focus: bool,
    /// `general.show_system`: system groups and protected processes are listed (`.` toggles).
    pub show_system: bool,
    pub focus: Option<RowKey>,
    pub compare: Option<(RowKey, Option<RowKey>)>,
    pub input: Option<Input>,
    /// Fingerprint the rename line was opened for (the selection may change while typing).
    rename_target: Option<String>,
    /// Monotonic time of the input event being handled, set by the event loop; `None` (tests, headless)
    /// disables the "answered too fast" guard of confirmations.
    pub input_clock_ms: Option<u64>,
    /// Smoothed anomaly score per group id, recomputed once per sample (see `anomaly_from`).
    anomaly: HashMap<String, f64>,
    /// When the profile first saw each entity (fingerprint → ms), for the novelty term.
    profile_first_seen: HashMap<String, u64>,
    /// How the last frame drew the pending confirmation in the list (set by the renderer).
    pub(crate) confirm_inline: Cell<ConfirmInline>,
    /// The status text a toast may cover: the one that was showing when the insight arrived. A status set
    /// later (an action's outcome, an error) is newer than the toast and is shown instead.
    toast_covers: Option<Option<String>>,
    /// `input_clock_ms` when the current snapshot arrived: how stale the snapshot clock is at any moment.
    snapshot_clock_ms: Option<u64>,
    pub palette: Vec<Suggestion>,
    pub palette_sel: usize,
    pub filter: Option<String>,
    filter_expr: Option<Expr>,
    pub filter_error: Option<String>,
    filter_before_edit: Option<String>,
    pub status: Option<String>,
    pub toast: Option<(String, u64)>,
    pub confirm: Option<Confirm>,
    pub pending: Vec<Pending>,
    undo: Vec<Undo>,
    pub timeline: Timeline,
    pub settings: Option<SettingsState>,
    last_click: Option<(u64, u16, u16)>,
    /// Keystrokes since the last selection (UX §5.6 metric).
    pub keystrokes: u32,
    /// First key(s) of a chord being typed (e.g. `g` of vim's `g g`).
    pub pending_chord: Option<String>,
    typed_since_select: bool,
    /// The headline action key triggers this (e.g. 'r' → reclaim).
    pub help_lines_cache: Vec<(String, String)>,
    /// First key bound to each action in the active keymap (footer and details hints, UX §7).
    pub key_hints: HashMap<String, String>,
    /// A named layout from `layouts/<name>.toml` (UX §12.6); `None` = built-in adaptive layout.
    pub layout: Option<crate::columns::ActiveLayout>,
    /// Action bound to F1..F10 in the active keymap (the htop-style function-key bar, UX §7).
    pub fkeys: Vec<Option<String>>,
    /// Processes view as a parent → child tree (F5), like htop's tree mode.
    pub proc_tree: bool,
    /// Home grouped by a pivot key (`b` cycles owner → project → kind → sandbox → cohort → off).
    pub pivot: Option<PivotKey>,
    /// Pivot buckets of the last rebuild (Home, Map) holding only the groups that pass the filter.
    pub buckets: Vec<PivotBucket>,
    /// Buckets opened on Home (closed buckets show their totals only).
    pub open_buckets: HashSet<String>,
    /// What the Timeline view draws (`v`).
    pub timeline_mode: TimelineMode,
    /// Strata drawn as a streamgraph (`s`); off = stacked from zero (the default).
    pub stream: bool,
    /// The Map is zoomed into this group's processes (enter), `esc` zooms out.
    pub map_zoom: Option<String>,
    /// The treemap as last drawn, for arrow-key navigation between rectangles.
    pub map_nav: RefCell<Option<MapNav>>,
    /// Network view: arrows move in the ports table or in the matrix.
    pub net_focus: NetFocus,
    /// The client × server matrix as last drawn (slot order for the arrow keys, mouse hit-testing).
    pub net_matrix: RefCell<Option<crate::viz::matrix::MatrixLayout>>,
    /// Selected matrix cell, (client, server) indexes into `snapshot.net.links`.
    pub matrix_sel: Option<(usize, usize)>,
    /// Per group: active (CPU ≥ 1 % of a core) in each history point, oldest first (Lifelines).
    pub activity: HashMap<String, Vec<bool>>,
    /// Seconds the activity bitmaps span.
    pub activity_span_s: f64,
    /// Footprint of each group over the whole history window (Strata), oldest first; 0 where absent.
    pub history_series: HashMap<String, Vec<u64>>,
    /// Timestamps of the history points behind [`App::history_series`].
    pub history_t: Vec<u64>,
    /// Memory in use (total − available) at each history point; NaN where unknown.
    pub history_used: Vec<f64>,
    /// Strata brush: `(start, end)` history-point indexes; `None` = the last quarter of the window.
    pub brush: Option<(usize, usize)>,
    /// Rows may glide on a re-sort (set by the event loop: `appearance.motion = auto`, not over SSH, not on
    /// `TERM=dumb`). Off in tests and headless renders.
    pub glide_allowed: bool,
    /// The re-sort transition in flight, if any.
    pub glide: Option<Glide>,
    /// Clock of the frame being drawn (input clock ms), set by the loop before each draw.
    pub frame_ms: Cell<Option<u64>>,
    /// Adapter-native graceful actions per group id (e.g. Ollama unload, Docker stop).
    graceful: HashMap<String, Vec<String>>,
    /// True when the key currently handled by `on_key` is the literal Up arrow (`"up"`), so `k` at row 0
    /// does not accidentally focus the tab bar and hijack `h`/`l`.
    last_key_is_up: bool,
    /// Host toolkit snapshot (Disk caches, VMs, Startup items, Slimmer, Flight Recorder, Reservations, Guard, Doctor).
    pub toolkit_data: crate::toolkit::ToolkitData,
    /// Checked item IDs (`ram:...`, `disk:...`, `vm:...`) in `9 Clean`.
    pub clean_checked: HashSet<String>,
    /// Item IDs already seen once by `9 Clean` (so newly discovered safe items auto-check once without overriding user unchecks).
    clean_seen: HashSet<String>,
    /// Active scope in `9 Clean` (`Safe` vs `Aggressive`).
    pub clean_scope: oomtop_core::clean::CleanScope,
    /// Currently opened tool inside `0 Tools` (`None` = hub index).
    pub active_tool: Option<crate::toolkit::ToolKind>,
}

impl App {
    pub fn new(cfg: &Config) -> Self {
        let mut app = App {
            snapshot: Snapshot::default(),
            disk_models: Vec::new(),
            had_prev: false,
            headroom: Headroom::default(),
            headline: render_headline(&Default::default()),
            modes: ModeMachine::new(),
            mode: Mode::Calm,
            causes: Vec::new(),
            fmt: Fmt::default(),
            weights: RankWeights::default(),
            protect: ProtectContext::default(),
            headroom_cfg: HeadroomConfig::default(),
            motion: Motion::Auto,
            sparklines: Sparklines::Braille,
            compact_density: false,
            header_rows: Vec::new(),
            aliases: BTreeMap::new(),
            views: Vec::new(),
            ascii: false,
            affinity: HashMap::new(),
            frecency: HashMap::new(),
            pinned: HashSet::new(),
            muted: HashSet::new(),
            less: HashMap::new(),
            renames: HashMap::new(),
            entity_names: HashMap::new(),
            past_queries: Vec::new(),
            rank_state: RankState::new(),
            ranked: Vec::new(),
            parts: HashMap::new(),
            home_sort: HomeSort::Rank,
            home_sort_asc: false,
            proc_sort: ProcSort::Footprint,
            proc_sort_asc: false,
            model_sort: None,
            sandbox_sort: None,
            net_sort: None,
            clean_sort: ("recover".into(), false),
            group_idx: HashMap::new(),
            proc_idx: HashMap::new(),
            first_seen: HashMap::new(),
            sparks: HashMap::new(),
            swap_series: Vec::new(),
            avail_series: Vec::new(),
            cpu_series: Vec::new(),
            changed: HashSet::new(),
            chips: Vec::new(),
            dup_labels: HashSet::new(),
            boot_ms: None,
            rows: Vec::new(),
            selected: 0,
            selected_key: None,
            back: Vec::new(),
            expanded: HashSet::new(),
            list_offset: Cell::new(0),
            regions: RefCell::new(Regions::default()),
            area: Rect::new(0, 0, 120, 40),
            view: View::Home,
            overlay: None,
            help_scroll: 0,
            help_max_scroll: Cell::new(usize::MAX),
            details_scroll: 0,
            details_scroll_row: None,
            details_max_scroll: Cell::new(0),
            tabs_focus: false,
            show_system: true,
            focus: None,
            compare: None,
            input: None,
            rename_target: None,
            input_clock_ms: None,
            anomaly: HashMap::new(),
            profile_first_seen: HashMap::new(),
            confirm_inline: Cell::new(ConfirmInline::NotDrawn),
            toast_covers: None,
            snapshot_clock_ms: None,
            palette: Vec::new(),
            palette_sel: 0,
            filter: None,
            filter_expr: None,
            filter_error: None,
            filter_before_edit: None,
            status: None,
            toast: None,
            confirm: None,
            pending: Vec::new(),
            undo: Vec::new(),
            timeline: Timeline::default(),
            settings: None,
            last_click: None,
            keystrokes: 0,
            pending_chord: None,
            typed_since_select: false,
            help_lines_cache: Vec::new(),
            key_hints: HashMap::new(),
            layout: None,
            fkeys: fkey_actions(&oomtop_config::keymap::preset("default").unwrap_or_default()),
            proc_tree: false,
            pivot: None,
            buckets: Vec::new(),
            open_buckets: HashSet::new(),
            timeline_mode: TimelineMode::List,
            stream: false,
            map_zoom: None,
            map_nav: RefCell::new(None),
            net_focus: NetFocus::Ports,
            net_matrix: RefCell::new(None),
            matrix_sel: None,
            activity: HashMap::new(),
            activity_span_s: 0.0,
            history_series: HashMap::new(),
            history_t: Vec::new(),
            history_used: Vec::new(),
            brush: None,
            glide_allowed: false,
            glide: None,
            frame_ms: Cell::new(None),
            graceful: HashMap::new(),
            last_key_is_up: false,
            toolkit_data: crate::toolkit::ToolkitData::default(),
            clean_checked: HashSet::new(),
            clean_seen: HashSet::new(),
            clean_scope: oomtop_core::clean::CleanScope::Safe,
            active_tool: None,
        };
        app.apply_config(cfg);
        app
    }

    /// Applies (re)loaded config values that the state machine uses.
    pub fn apply_config(&mut self, cfg: &Config) {
        self.fmt = Fmt::from_config(&cfg.format, self.snapshot.host.cores_logical);
        self.weights = cfg.personalization.weights.to_core();
        self.headroom_cfg = cfg.headroom_config();
        self.motion = cfg.appearance.motion;
        self.sparklines = cfg.appearance.sparklines;
        self.compact_density = cfg.appearance.density == oomtop_config::model::Density::Compact;
        if self.show_system != cfg.general.show_system {
            self.show_system = cfg.general.show_system;
            self.rank_home();
            self.rebuild_rows();
        }
        self.header_rows = cfg.appearance.header.clone();
        self.aliases = cfg.aliases.clone();
        self.views = cfg.views.clone();
        self.ascii = cfg.appearance.glyphs == oomtop_config::model::Glyphs::Ascii;
        for n in &cfg.protected.names {
            if !self.protect.protected_names.contains(n) {
                self.protect.protected_names.push(n.clone());
            }
        }
    }

    /// Sets the protect context (from the CLI), keeping config-protected names.
    pub fn set_protect(&mut self, ctx: ProtectContext) {
        let extra = std::mem::take(&mut self.protect.protected_names);
        self.protect = ctx;
        for n in extra {
            if !self.protect.protected_names.contains(&n) {
                self.protect.protected_names.push(n);
            }
        }
    }

    /// Updates the adapter-native graceful actions available per group id (e.g. Ollama unload, Docker stop).
    pub fn set_graceful(&mut self, map: HashMap<String, Vec<String>>) {
        self.graceful = map;
    }

    /// Adopts the active keymap: the `?` help lines and the key shown next to each action in the footer and
    /// the details hints (so a remapped or htop keymap never advertises a key that does something else).
    pub fn set_keymap(&mut self, km: &Keymap) {
        self.help_lines_cache = crate::help_pairs(km);
        self.fkeys = fkey_actions(km);
        self.key_hints.clear();
        for action in oomtop_config::keymap::ACTIONS {
            let keys = km.keys_for(action);
            // Prefer a single key over a chord, and a short key over a long one.
            if let Some(k) = keys
                .iter()
                .filter(|k| !k.contains(' '))
                .min_by_key(|k| (k.chars().count() > 1, k.len()))
                .or(keys.first())
            {
                self.key_hints.insert(action.to_string(), display_key(k));
            }
        }
    }

    /// Display form of the key bound to `action` ("x", "^K", "F9"); `None` when the action is unbound.
    pub fn key_for(&self, action: &str) -> Option<String> {
        if self.key_hints.is_empty() {
            // No keymap handed over (tests, headless renders): the default preset's keys.
            return DEFAULT_HINTS
                .iter()
                .find(|(a, _)| *a == action)
                .map(|(_, k)| k.to_string());
        }
        self.key_hints.get(action).cloned()
    }

    /// The key bound to `action`, or `fallback` (a `:command`, a word) when it is unbound, for texts that
    /// name a key.
    pub fn key_or(&self, action: &str, fallback: &str) -> String {
        self.key_for(action).unwrap_or_else(|| fallback.to_string())
    }

    /// The one notice for the message line. A toast only covers the status that was already showing when it
    /// arrived; anything reported since (an action outcome, an error) is shown instead of waiting 6 s behind
    /// the toast.
    pub fn notice(&self) -> Option<Notice<'_>> {
        match (&self.toast, &self.status) {
            (Some((t, _)), None) => Some(Notice::Toast(t)),
            (Some((t, _)), Some(s)) => Some(if self.toast_covers.as_ref() == Some(&self.status) {
                Notice::Toast(t)
            } else {
                Notice::Status(s)
            }),
            (None, Some(s)) => Some(Notice::Status(s)),
            (None, None) => None,
        }
    }

    /// Switches the layout (UX §12.6). A layout's `[columns.groups] sort` / `[columns.processes] sort` becomes
    /// the default sort; `None` returns to the built-in adaptive layout.
    pub fn set_layout(&mut self, layout: Option<crate::columns::ActiveLayout>) {
        if let Some(l) = &layout {
            if let Some(sort) = l
                .group_columns()
                .and_then(|c| c.sort.as_deref())
                .and_then(HomeSort::parse)
            {
                self.home_sort = sort;
                self.home_sort_asc = sort.default_asc();
            }
            if let Some(sort) = l
                .process_columns()
                .and_then(|c| c.sort.as_deref())
                .and_then(ProcSort::parse)
            {
                self.proc_sort = sort;
                self.proc_sort_asc = sort.default_asc();
            }
        }
        self.layout = layout;
        self.rank_state = RankState::new();
        self.rank_home();
        self.rebuild_rows();
    }

    /// Layout class for the last known terminal size.
    pub fn layout(&self) -> LayoutClass {
        LayoutClass::for_width(self.area.width)
    }

    pub fn now_ms(&self) -> u64 {
        self.snapshot.taken_at_ms
    }

    // -----------------------------------------------------------------------------------------------------
    // Lookups
    // -----------------------------------------------------------------------------------------------------

    pub fn group(&self, id: &str) -> Option<&Group> {
        self.group_idx.get(id).and_then(|i| self.snapshot.groups.get(*i))
    }

    pub fn process(&self, id: ProcId) -> Option<&Process> {
        self.proc_idx
            .get(&id)
            .and_then(|i| self.snapshot.processes.get(*i))
    }

    /// User rename, else the group label.
    pub fn base_label(&self, g: &Group) -> String {
        self.renames
            .get(&g.fingerprint)
            .cloned()
            .unwrap_or_else(|| g.label.clone())
    }

    /// Display label: [`Self::base_label`], disambiguated with a short id when several groups share it (four
    /// "Claude Code" sessions); oomtop's own group is marked.
    pub fn label(&self, g: &Group) -> String {
        let base = self.base_label(g);
        if g.is_self && !base.contains("this") {
            return format!("{base} (this)");
        }
        if self.dup_labels.contains(&base) {
            return format!("{base} · {}", disambiguator(g));
        }
        base
    }

    fn compute_dup_labels(&mut self) {
        let mut seen: HashMap<String, u32> = HashMap::new();
        for g in &self.snapshot.groups {
            *seen.entry(self.base_label(g)).or_insert(0) += 1;
        }
        self.dup_labels = seen.into_iter().filter(|(_, n)| *n > 1).map(|(k, _)| k).collect();
    }

    /// The group a row refers to (members/processes → their group; models/sandboxes → their host group).
    pub fn group_for_key(&self, key: &RowKey) -> Option<&Group> {
        match key {
            RowKey::Group(id) | RowKey::Member(id, _) | RowKey::Past(id) => self.group(id),
            RowKey::Proc(pid) => self.snapshot.group_of(*pid),
            RowKey::Model(id) => {
                let m = self.snapshot.model_servers.iter().find(|m| m.id == *id)?;
                m.group_id
                    .as_deref()
                    .and_then(|g| self.group(g))
                    .or_else(|| m.pids.first().and_then(|p| self.snapshot.group_of(*p)))
            }
            RowKey::Sandbox(id) => {
                let sb = self.snapshot.sandboxes.iter().find(|s| s.id == *id)?;
                sb.host_pids.first().and_then(|p| self.snapshot.group_of(*p))
            }
            RowKey::ReclaimAll | RowKey::Bucket(_) | RowKey::ToolHub(_) | RowKey::ToolItem(_) => None,
            RowKey::CleanItem(id) => id.strip_prefix("ram:").and_then(|gid| self.group(gid)),
            RowKey::Listener(k) => self
                .listener(k)
                .and_then(|l| l.group_id.as_deref())
                .and_then(|g| self.group(g))
                .or_else(|| self.listener(k).and_then(|l| self.snapshot.group_of(l.owner))),
        }
    }

    pub fn selected_row(&self) -> Option<&Row> {
        self.rows.get(self.selected)
    }

    pub fn selected_group(&self) -> Option<&Group> {
        self.selected_row().and_then(|r| self.group_for_key(&r.key))
    }

    /// Fingerprints of the Home list as served (top 10), for impressions.
    pub fn served_fingerprints(&self) -> Vec<String> {
        self.ranked
            .iter()
            .take(10)
            .filter_map(|r| self.group(&r.id).map(|g| g.fingerprint.clone()))
            .collect()
    }

    /// Builds an impression for the learning log (UX §5.6) and resets the keystroke counter.
    pub fn take_impression(&mut self, selected_fp: &str) -> oomtop_state::Impression {
        let imp = oomtop_state::Impression {
            at_ms: self.now_ms(),
            served: self.served_fingerprints(),
            selected: Some(selected_fp.to_string()),
            keystrokes: self.keystrokes,
            typed: self.typed_since_select,
            reformulated: false,
            dismissed: false,
        };
        self.keystrokes = 0;
        self.typed_since_select = false;
        imp
    }

    // -----------------------------------------------------------------------------------------------------
    // Update pipeline
    // -----------------------------------------------------------------------------------------------------

    /// Ingests a new snapshot and recomputes headroom, mode, ranking, headline, timeline and rows.
    pub fn update(&mut self, snapshot: Snapshot, history: &History) {
        let now = snapshot.taken_at_ms;
        if self.boot_ms.is_none() {
            self.boot_ms = Some(now);
        }
        self.snapshot_clock_ms = self.input_clock_ms;
        self.fmt.cores = snapshot.host.cores_logical.max(1);
        self.headroom = compute(&snapshot, &self.headroom_cfg);
        let sig = signals(&snapshot, &self.headroom);
        let before = self.mode;
        let had_snapshot = self.had_prev || !self.snapshot.groups.is_empty() || self.snapshot.taken_at_ms > 0;
        self.mode = self.modes.update(now, &sig);
        let mode_change = (had_snapshot && self.mode != before).then(|| self.mode.as_str());

        // One-refresh change markers: compared against the previous snapshot (old index still in place).
        self.changed.clear();
        if self.motion != Motion::None && had_snapshot && self.snapshot.taken_at_ms != now {
            for g in &snapshot.groups {
                let (Some(cur), Some(p)) = (
                    g.totals.footprint.value,
                    self.group(&g.id).and_then(|pg| pg.totals.footprint.value),
                ) else {
                    continue;
                };
                if cur.abs_diff(p) >= (256u64 << 20).max(p / 10) {
                    self.changed.insert(g.id.clone());
                }
            }
        }
        for g in &snapshot.groups {
            self.first_seen.entry(g.id.clone()).or_insert(now);
        }
        let live: HashSet<&str> = snapshot.groups.iter().map(|g| g.id.as_str()).collect();
        self.first_seen.retain(|k, _| live.contains(k.as_str()));

        let mut old = std::mem::replace(&mut self.snapshot, snapshot);
        // Insights compare groups and the forecast only: free the old processes (the bulk of a snapshot)
        // now, before this update allocates the new rows and indices — the TUI's heap peak, and so its RSS,
        // is set by how many full snapshots are alive at once (SPEC §14).
        old.processes = Vec::new();
        let prev_for_insights = if had_snapshot { Some(old) } else { None };
        self.group_idx = self
            .snapshot
            .groups
            .iter()
            .enumerate()
            .map(|(i, g)| (g.id.clone(), i))
            .collect();
        self.proc_idx = self
            .snapshot
            .processes
            .iter()
            .enumerate()
            .map(|(i, p)| (p.id, i))
            .collect();

        self.compute_dup_labels();
        self.series_from(history);
        self.activity_from(history);
        self.anomaly_from(history);
        self.causes = explain(&self.snapshot, history);
        self.rank_home();
        self.build_chips();
        let mut hin = input_from(&self.snapshot, &self.headroom, self.mode);
        hin.your_things = self.chip_summaries();
        hin.units = Some(self.fmt.units.as_str().to_string());
        self.headline = render_headline(&hin);
        let status_before = self.status.clone();
        self.follow_pending();
        // an action's outcome reported by this sample ("exited — freed …", "still running") outranks any
        // insight of the same sample
        let outcome = self.status != status_before;

        // insights → markers/toasts
        let mut markers: Vec<Marker> =
            self.timeline
                .insights(prev_for_insights.as_ref(), &self.snapshot, mode_change);
        for m in markers.drain(..) {
            let yours = m
                .fingerprint
                .as_ref()
                .map(|fp| self.pinned.contains(fp) || self.chips.iter().any(|c| &c.fingerprint == fp))
                .unwrap_or(false);
            let text = m.text.clone();
            if self.timeline.mark(m, yours) {
                self.toast = Some((text, now + TOAST_MS));
                self.toast_covers = (!outcome).then(|| self.status.clone());
            }
        }
        if self
            .toast
            .as_ref()
            .map(|(_, until)| now >= *until)
            .unwrap_or(false)
        {
            self.toast = None;
        }
        self.push_frame();
        self.had_prev = prev_for_insights.is_some();
        drop(prev_for_insights);
        self.rebuild_rows();
        // A pending confirmation follows the data: a target that became busy, left the candidate list or is
        // now protected changes the prompt (or closes it) before the user answers.
        if let Recheck::Refused(why) = self.recheck_confirm() {
            self.confirm = None;
            self.status = Some(format!("{why} — nothing was sent"));
        }
    }

    fn series_from(&mut self, history: &History) {
        let pts: Vec<_> = history.iter().collect();
        let start = pts.len().saturating_sub(SPARK_POINTS);
        let tail = &pts[start..];
        self.swap_series = tail.iter().filter_map(|p| p.swap_used).collect();
        self.avail_series = tail.iter().filter_map(|p| p.available).collect();
        self.cpu_series = tail.iter().filter_map(|p| p.cpu_total_pct).collect();
        let mut sparks: HashMap<String, Vec<u64>> = HashMap::with_capacity(self.snapshot.groups.len());
        for g in &self.snapshot.groups {
            // History stores group keys (see `history::group_key`); points where the group is absent are 0.
            let key = oomtop_core::history::group_key(&g.id);
            let mut seen = false;
            let mut series: Vec<u64> = Vec::with_capacity(tail.len());
            for p in tail {
                match p.group_keys.binary_search_by_key(&key, |(k, _)| *k) {
                    Ok(i) => {
                        seen = true;
                        series.push(p.group_keys[i].1);
                    }
                    // Before the group first appeared the series is padded with zeros, like a gap.
                    Err(_) => series.push(0),
                }
            }
            if !seen {
                series = g.totals.footprint.value.into_iter().collect();
            }
            sparks.insert(g.id.clone(), series);
        }
        self.sparks = sparks;
        // Strata: the whole window for the groups that can be stacked (the largest by footprint now).
        self.history_t = pts.iter().map(|p| p.t_ms).collect();
        let total = self.snapshot.memory.total.value;
        self.history_used = pts
            .iter()
            .map(|p| match (total, p.available) {
                (Some(t), Some(a)) => t.saturating_sub(a) as f64,
                _ => f64::NAN,
            })
            .collect();
        let mut big: Vec<&Group> = self.snapshot.groups.iter().collect();
        big.sort_by_key(|g| std::cmp::Reverse(g.totals.footprint.value.unwrap_or(0)));
        self.history_series.clear();
        for g in big.into_iter().take(24) {
            let key = oomtop_core::history::group_key(&g.id);
            let series: Vec<u64> = pts
                .iter()
                .map(|p| {
                    p.group_keys
                        .binary_search_by_key(&key, |(k, _)| *k)
                        .map(|i| p.group_keys[i].1)
                        .unwrap_or(0)
                })
                .collect();
            self.history_series.insert(g.id.clone(), series);
        }
        if let Some((a, b)) = self.brush {
            let n = self.history_t.len();
            if b >= n || a >= b {
                self.brush = None;
            }
        }
    }

    /// The Strata brush as `(start, end)` history indexes (defaults to the last quarter of the window).
    pub fn brush_range(&self) -> Option<(usize, usize)> {
        let n = self.history_t.len();
        if n < 2 {
            return None;
        }
        Some(self.brush.unwrap_or_else(|| {
            let w = (n / 4).max(1);
            (n - 1 - w, n - 1)
        }))
    }

    /// Moves the Strata brush by `delta` history points, keeping its width.
    fn move_brush(&mut self, delta: isize) {
        let n = self.history_t.len();
        let Some((a, b)) = self.brush_range() else { return };
        let w = b - a;
        let na = (a as isize + delta).clamp(0, (n - 1 - w) as isize) as usize;
        self.brush = Some((na, na + w));
    }

    /// Widens (`+`) or narrows (`-`) the Strata brush around its end.
    fn resize_brush(&mut self, delta: isize) {
        let n = self.history_t.len();
        let Some((a, b)) = self.brush_range() else { return };
        let w = ((b - a) as isize + delta).clamp(1, n as isize - 1) as usize;
        let a = b.saturating_sub(w);
        self.brush = Some((a, a + w.min(n - 1)));
    }

    /// Per-group activity over the history window (Lifelines): a history point counts as active for a group
    /// when one of its processes among the recorded top processes used ≥ 1 % of a core. Once per sample.
    fn activity_from(&mut self, history: &History) {
        self.activity.clear();
        self.activity_span_s = 0.0;
        let n = history.len();
        let (Some(first), Some(last)) = (history.iter().next(), history.last()) else {
            return;
        };
        if n < 2 {
            return;
        }
        self.activity_span_s = last.t_ms.saturating_sub(first.t_ms) as f64 / 1000.0;
        let mut owner: HashMap<ProcId, usize> = HashMap::new();
        for (gi, g) in self.snapshot.groups.iter().enumerate() {
            for m in &g.members {
                owner.insert(m.id, gi);
            }
        }
        let mut bits: HashMap<usize, Vec<bool>> = HashMap::new();
        for (i, p) in history.iter().enumerate() {
            for pp in p.procs.iter().filter(|pp| pp.cpu_permille >= 10) {
                if let Some(gi) = owner.get(&ProcId::new(pp.pid, pp.start_time)) {
                    bits.entry(*gi).or_insert_with(|| vec![false; n])[i] = true;
                }
            }
        }
        for (gi, b) in bits {
            if let Some(g) = self.snapshot.groups.get(gi) {
                self.activity.insert(g.id.clone(), b);
            }
        }
    }

    fn entity_view(&self, g: &Group) -> EntityView {
        let mut v = EntityView::from_group(g, &self.snapshot);
        if let Some(a) = self.renames.get(&g.fingerprint) {
            v.aliases.push(a.clone());
        }
        if self.pinned.contains(&g.fingerprint) {
            v.state.push("pinned".into());
        }
        if self.muted.contains(&g.fingerprint) {
            v.state.push("muted".into());
        }
        if is_reclaim_candidate(g) {
            v.state.push("reclaimable".into());
        }
        v
    }

    fn process_view(&self, p: &Process) -> EntityView {
        let g = self.snapshot.group_of(p.id);
        let mut state = Vec::new();
        match p.state {
            ProcState::Running => state.push("running".to_string()),
            ProcState::Stopped => state.push("stopped".to_string()),
            ProcState::Zombie => state.push("zombie".to_string()),
            _ => {}
        }
        if p.idle_for_s.value.unwrap_or(0) >= 1800 {
            state.push("idle".into());
        }
        EntityView {
            id: format!("{}", p.id.pid),
            kind: g.map(|g| g.kind).unwrap_or_default(),
            name: p.name.clone(),
            aliases: g.map(|g| vec![g.label.clone()]).unwrap_or_default(),
            owner: g.map(|g| g.label.clone()),
            mem: p.mem.footprint_or_pss.value,
            gpu: p.mem.gpu.value,
            cpu: p.cpu_pct.value,
            idle_s: p.idle_for_s.value,
            state,
            sandbox: None,
        }
        .with_process_times(p)
    }

    /// Hidden by `general.show_system = false`: system groups and protected processes. A filter shows what
    /// it matches regardless (`kind:system` must not come back empty), and a pinned group always shows.
    pub fn hidden_as_system(&self, g: &Group) -> bool {
        !self.show_system
            && self.filter_expr.is_none()
            && (g.kind == GroupKind::System || g.protected)
            && !self.pinned.contains(&g.fingerprint)
    }

    /// Groups hidden as system and the memory they hold (for the list rule: hidden, not gone).
    pub fn hidden_system(&self) -> (usize, u64) {
        self.snapshot
            .groups
            .iter()
            .filter(|g| self.hidden_as_system(g))
            .fold((0, 0), |(n, b), g| {
                (n + 1, b + g.totals.footprint.value.unwrap_or(0))
            })
    }

    fn matches_filter_group(&self, g: &Group) -> bool {
        match &self.filter_expr {
            Some(e) => eval(e, &self.entity_view(g)),
            None => true,
        }
    }

    /// Query match per group id for the active query (the filter being typed, else the committed one):
    /// `ranking::query_scores` over the understood text. Empty without a query.
    fn active_query_scores(&self) -> HashMap<String, f64> {
        let text = match &self.input {
            Some(Input::Filter(b)) => Some(b.as_str()),
            _ => self.filter.as_deref(),
        };
        let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) else {
            return HashMap::new();
        };
        let text = self.expand_alias(text).unwrap_or_else(|_| text.to_string());
        query_scores(&understand(&text, &self.vocabulary()), &self.snapshot)
    }

    /// Per-sample anomaly of every group's footprint history (UX §5.4), smoothed: a spike counts fully in
    /// its sample and then halves each sample, so a row lifted by a jump settles back instead of dropping
    /// at once (no reshuffling on a single noisy delta). Runs once per sample, never per frame.
    fn anomaly_from(&mut self, history: &History) {
        let mut next: HashMap<String, f64> = HashMap::new();
        for g in &self.snapshot.groups {
            let fresh = group_anomaly_score(&history.group_series(&g.id));
            let carried = self.anomaly.get(&g.id).copied().unwrap_or(0.0) * 0.5;
            let a = fresh.max(carried);
            if a >= 0.05 {
                next.insert(g.id.clone(), a);
            }
        }
        self.anomaly = next;
    }

    fn rank_home(&mut self) {
        let query = self.active_query_scores();
        let s = &self.snapshot;
        // The full ranking context (UX §5.4): affinity, pins, mutes, profile first-seen (novelty), the
        // query match and the cold-start priors. The anomaly term is added below from the per-sample map
        // (`anomaly_from`), because this also runs between samples (filter, pin, sort) without a history.
        let ctx = RankContext {
            mode: self.mode,
            affinity: Some(&self.affinity),
            muted: Some(&self.muted),
            pinned: Some(&self.pinned),
            first_seen_ms: Some(&self.profile_first_seen),
            query: (!query.is_empty()).then_some(&query),
            priors: ColdStartPriors::detect(s),
            ..Default::default()
        };
        let mut cands = group_candidates_with(s, &ctx);
        let now = s.taken_at_ms;
        for c in cands.iter_mut() {
            let Some(g) = self.group_idx.get(&c.id).and_then(|i| s.groups.get(*i)) else {
                continue;
            };
            if let Some(n) = self.less.get(&g.fingerprint) {
                c.noise += 0.25 * *n as f64;
            }
            // same formula as `group_candidates_with` uses when it is handed the history
            if let Some(a) = self.anomaly.get(&c.id) {
                c.salience = (c.salience + 0.5 * a).min(1.5);
            }
            // Novelty is for entities that matter: a group holding < 1 % of RAM and < 1 % of the CPUs gets none,
            // so a 2 MB helper that just started never outranks a 450 MB app (UX §5.3 "new large process").
            let total = s.memory.total.value.unwrap_or(s.host.mem_total).max(1) as f64;
            let share = g.totals.footprint.value.unwrap_or(0) as f64 / total;
            let cpu_share =
                g.totals.cpu_pct.value.unwrap_or(0.0) / (100.0 * s.host.cores_logical.max(1) as f64);
            if share < 0.01 && cpu_share < 0.01 {
                c.novelty = 0.0;
            }
            // Exploration: a small, decaying novelty boost for entities first seen in the last minute.
            if let Some(t0) = self.first_seen.get(&c.id) {
                let age = now.saturating_sub(*t0) as f64 / 1000.0;
                // Only entities that appeared after oomtop started count as new.
                if self.boot_ms.map(|b| *t0 > b).unwrap_or(false) && age < 60.0 {
                    c.novelty = c.novelty.max(0.1 * (1.0 - age / 60.0));
                }
            }
        }
        let ranked = rank(&cands, &self.weights, 0.15);
        self.parts = ranked.iter().map(|(id, p)| (id.clone(), p.clone())).collect();
        let mut scored: Vec<(String, f64)> = ranked
            .into_iter()
            .filter(|(id, _)| {
                self.group(id)
                    .map(|g| self.matches_filter_group(g) && !self.hidden_as_system(g))
                    .unwrap_or(false)
            })
            .map(|(id, p)| (id, p.total))
            .collect();
        let asc = self.home_sort_asc;
        match self.home_sort {
            HomeSort::Rank if !asc => {
                let sel_group = self.selected_key.as_ref().and_then(|k| match k {
                    RowKey::Group(id) | RowKey::Member(id, _) => Some(id.clone()),
                    _ => None,
                });
                self.ranked = self.rank_state.apply(&scored, sel_group.as_deref(), 0.05);
                if self.motion == Motion::None {
                    for r in self.ranked.iter_mut() {
                        r.moved = false;
                    }
                }
            }
            HomeSort::Rank => {
                scored.sort_by(|(a, sa), (b, sb)| {
                    cmp_opt_f64(Some(*sa), Some(*sb), true).then_with(|| a.cmp(b))
                });
                self.ranked = scored
                    .into_iter()
                    .map(|(id, score)| RankedRow {
                        id,
                        score,
                        moved: false,
                    })
                    .collect();
            }
            other if other.time_metric().is_some() => {
                let m = other.time_metric().unwrap_or(TimeMetric::Age);
                let val = |id: &str| {
                    self.group(id).and_then(|g| {
                        let v = m.of_group(g)?;
                        if m == TimeMetric::Stale && v <= 0.0 {
                            None
                        } else {
                            Some(v)
                        }
                    })
                };
                scored.sort_by(|(a, _), (b, _)| cmp_opt_f64(val(a), val(b), asc).then_with(|| a.cmp(b)));
                self.ranked = scored
                    .into_iter()
                    .map(|(id, score)| RankedRow {
                        id,
                        score,
                        moved: false,
                    })
                    .collect();
            }
            other => {
                scored.sort_by(|(a, _), (b, _)| {
                    let ga = self.group(a);
                    let gb = self.group(b);
                    let ord = match other {
                        HomeSort::Footprint => cmp_opt_ord(
                            ga.and_then(|g| g.totals.footprint.value),
                            gb.and_then(|g| g.totals.footprint.value),
                            asc,
                        ),
                        HomeSort::Resident => cmp_opt_ord(
                            ga.and_then(|g| g.totals.resident.value),
                            gb.and_then(|g| g.totals.resident.value),
                            asc,
                        ),
                        HomeSort::Cpu => cmp_opt_f64(
                            ga.and_then(|g| g.totals.cpu_pct.value),
                            gb.and_then(|g| g.totals.cpu_pct.value),
                            asc,
                        ),
                        HomeSort::Gpu => cmp_opt_ord(
                            ga.and_then(|g| g.totals.gpu.value),
                            gb.and_then(|g| g.totals.gpu.value),
                            asc,
                        ),
                        HomeSort::Swapped => cmp_opt_ord(
                            ga.and_then(|g| g.totals.swapped.value),
                            gb.and_then(|g| g.totals.swapped.value),
                            asc,
                        ),
                        HomeSort::Idle => {
                            cmp_opt_ord(ga.and_then(|g| g.idle_for_s), gb.and_then(|g| g.idle_for_s), asc)
                        }
                        HomeSort::Reclaim => cmp_opt_ord(
                            ga.and_then(|g| g.reclaim_gain.value),
                            gb.and_then(|g| g.reclaim_gain.value),
                            asc,
                        ),
                        HomeSort::Members => cmp_opt_ord(
                            ga.map(|g| g.totals.process_count),
                            gb.map(|g| g.totals.process_count),
                            asc,
                        ),
                        HomeSort::Kind => cmp_nonempty_str(
                            ga.map(|g| g.kind.alias()).unwrap_or(""),
                            gb.map(|g| g.kind.alias()).unwrap_or(""),
                            asc,
                        ),
                        HomeSort::State => cmp_opt_ord(
                            ga.and_then(|g| self.group_state_sort_key(g)),
                            gb.and_then(|g| self.group_state_sort_key(g)),
                            asc,
                        ),
                        HomeSort::Tag => cmp_opt_ord(
                            ga.and_then(|g| self.group_tag_sort_key(g)),
                            gb.and_then(|g| self.group_tag_sort_key(g)),
                            asc,
                        ),
                        _ => {
                            let la = ga.map(|g| self.label(g)).unwrap_or_default();
                            let lb = gb.map(|g| self.label(g)).unwrap_or_default();
                            cmp_nonempty_str(&la, &lb, asc)
                        }
                    };
                    ord.then_with(|| a.cmp(b))
                });
                self.ranked = scored
                    .into_iter()
                    .map(|(id, score)| RankedRow {
                        id,
                        score,
                        moved: false,
                    })
                    .collect();
            }
        }
    }

    fn model_status(&self, g: &Group) -> Option<String> {
        let m = self
            .snapshot
            .model_servers
            .iter()
            .find(|m| m.group_id.as_deref() == Some(g.id.as_str()))?;
        if m.busy.value == Some(true) {
            let mut s = m
                .progress
                .as_ref()
                .map(|p| {
                    format!(
                        "{} {}/{}",
                        if p.label.is_empty() { "busy" } else { &p.label },
                        p.done,
                        p.total
                    )
                })
                .unwrap_or_else(|| "busy".into());
            if let Some(sps) = m.s_per_step.value {
                s.push_str(&format!(" · {sps:.1} s/step"));
            } else if let Some(t) = m.tok_s.value {
                s.push_str(&format!(" · {t:.0} tok/s"));
            }
            Some(s)
        } else {
            Some("idle".into())
        }
    }

    fn build_chips(&mut self) {
        let mut by_fp: Vec<Chip> = Vec::new();
        for g in &self.snapshot.groups {
            if g.fingerprint.is_empty() || g.is_self {
                continue;
            }
            if let Some(c) = by_fp.iter_mut().find(|c| c.fingerprint == g.fingerprint) {
                c.count += 1;
                c.footprint = Some(c.footprint.unwrap_or(0) + g.totals.footprint.value.unwrap_or(0));
                continue;
            }
            let status = self.model_status(g).unwrap_or_else(|| {
                if g.orphan {
                    "orphan".into()
                } else if g.idle {
                    format!(
                        "idle {}",
                        g.idle_for_s.map(|s| self.fmt.duration(s)).unwrap_or_default()
                    )
                } else {
                    String::new()
                }
            });
            by_fp.push(Chip {
                fingerprint: g.fingerprint.clone(),
                label: self.base_label(g),
                count: 1,
                footprint: g.totals.footprint.value,
                status,
                pinned: self.pinned.contains(&g.fingerprint),
                running: true,
                group_id: Some(g.id.clone()),
            });
        }
        let mut chips: Vec<Chip> = Vec::new();
        let mut pinned: Vec<&String> = self.pinned.iter().collect();
        pinned.sort();
        for fp in pinned {
            if let Some(c) = by_fp.iter().find(|c| &c.fingerprint == fp) {
                chips.push(c.clone());
            } else {
                chips.push(Chip {
                    fingerprint: fp.clone(),
                    label: self
                        .renames
                        .get(fp)
                        .or_else(|| self.entity_names.get(fp))
                        .cloned()
                        .unwrap_or_else(|| fp.chars().take(12).collect()),
                    count: 0,
                    footprint: None,
                    status: "not running".into(),
                    pinned: true,
                    running: false,
                    group_id: None,
                });
            }
        }
        let mut aff: Vec<(&Chip, f64)> = by_fp
            .iter()
            .filter(|c| !c.pinned && !self.muted.contains(&c.fingerprint))
            .filter_map(|c| {
                let a = self.affinity.get(&c.fingerprint).copied().unwrap_or(0.0);
                (a > 0.05).then_some((c, a))
            })
            .collect();
        aff.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.0.label.cmp(&b.0.label))
        });
        for (c, _) in aff.into_iter().take(3) {
            if chips.len() >= 4 {
                break;
            }
            chips.push(c.clone());
        }
        // Cold-start priors: model servers and agent sessions on a machine where they're detected.
        if chips.len() < 4 {
            let mut priors: Vec<&Chip> = by_fp
                .iter()
                .filter(|c| !chips.iter().any(|x| x.fingerprint == c.fingerprint))
                .filter(|c| !self.muted.contains(&c.fingerprint))
                .filter(|c| {
                    c.group_id
                        .as_deref()
                        .and_then(|id| self.group(id))
                        .map(|g| matches!(g.kind, GroupKind::ModelServer | GroupKind::AgentSession))
                        .unwrap_or(false)
                })
                .collect();
            priors.sort_by_key(|c| std::cmp::Reverse(c.footprint.unwrap_or(0)));
            for c in priors {
                if chips.len() >= 4 {
                    break;
                }
                chips.push(c.clone());
            }
        }
        chips.truncate(4);
        self.chips = chips;
    }

    fn chip_summaries(&self) -> Vec<String> {
        self.chips
            .iter()
            .filter(|c| c.running)
            .map(|c| {
                if c.count > 1 {
                    format!("{} {} sessions", c.count, c.label)
                } else if c.status.is_empty() {
                    c.label.clone()
                } else {
                    let short = c.status.split(" · ").next().unwrap_or("");
                    format!("{} {}", c.label.split(" · ").next().unwrap_or(&c.label), short)
                }
            })
            .collect()
    }

    fn push_frame(&mut self) {
        let picked: Vec<(String, String, GroupKind, Option<u64>, bool)> = self
            .ranked
            .iter()
            .take(crate::timeline::ROWS_PER_FRAME)
            .filter_map(|r| {
                let g = self.group(&r.id)?;
                Some((
                    g.id.clone(),
                    self.label(g),
                    g.kind,
                    g.totals.footprint.value,
                    is_reclaim_candidate(g),
                ))
            })
            .collect();
        let rows: Vec<FrameRow> = picked
            .into_iter()
            .map(|(id, label, kind, footprint, reclaimable)| FrameRow {
                id: self.timeline.intern(&id),
                label: self.timeline.intern(&label),
                kind,
                footprint,
                reclaimable,
            })
            .collect();
        let m = &self.snapshot.memory;
        self.timeline.push(Frame {
            t_ms: self.snapshot.taken_at_ms,
            available: m.available.value,
            total: m.total.value,
            swap_used: m.swap_used.value,
            swap_total: m.swap_total.value,
            cpu_pct: self.snapshot.cpu.total_pct.value,
            pressure: m.pressure.value,
            mode: self.mode.as_str(),
            rows,
        });
    }

    fn follow_pending(&mut self) {
        let now = self.now_ms();
        let avail = self.headroom.available_now.value;
        let mut msgs = Vec::new();
        let proc_idx = &self.proc_idx;
        let graceful = &self.graceful;
        let fmt = self.fmt.clone();
        let again = match self.key_for("stop") {
            Some(k) => format!("press {k} again"),
            None => "run :stop again".to_string(),
        };
        self.pending.retain_mut(|p| {
            if !proc_idx.contains_key(&p.target.root) {
                let freed = match (p.available_before, avail) {
                    (Some(b), Some(a)) if a > b => Some(a - b),
                    _ => None,
                };
                let est = p.target.expected_gain.map(|g| format!("est. {}", fmt.bytes(g)));
                msgs.push(match (freed, est) {
                    (Some(f), Some(e)) => format!("{} exited — freed {} ({e})", p.target.label, fmt.bytes(f)),
                    (None, Some(e)) => {
                        format!("{} exited ({e}; freed memory not yet visible)", p.target.label)
                    }
                    _ => format!("{} exited", p.target.label),
                });
                false
            } else if p.target.kind == ActionKind::Graceful
                && now > p.sent_ms
                && !graceful.contains_key(&p.target.group_id)
            {
                let freed = match (p.available_before, avail) {
                    (Some(b), Some(a)) if a > b => Some(a - b),
                    _ => None,
                };
                msgs.push(match freed {
                    Some(f) => format!("{} unloaded — freed {}", p.target.label, fmt.bytes(f)),
                    None => format!("{} unloaded", p.target.label),
                });
                false
            } else {
                if !p.nagged
                    && now.saturating_sub(p.sent_ms) >= KILL_OFFER_AFTER_MS
                    && p.target.kind == ActionKind::Terminate
                {
                    p.nagged = true;
                    msgs.push(format!(
                        "{} is still running {}s after SIGTERM — {again} to force kill (SIGKILL)",
                        p.target.label,
                        now.saturating_sub(p.sent_ms) / 1000
                    ));
                }
                true
            }
        });
        if let Some(m) = msgs.pop() {
            self.status = Some(m);
        }
    }

    /// Rebuilds the flattened list for the current view, restoring the selection by identity.
    pub fn rebuild_rows(&mut self) {
        let key = self
            .selected_key
            .clone()
            .or_else(|| self.rows.get(self.selected).map(|r| r.key.clone()));
        let mut rows: Vec<Row> = Vec::new();
        if self.view == View::Home || self.view == View::Map {
            self.rebuild_buckets();
        }
        if self.map_zoom.as_ref().is_some_and(|z| self.group(z).is_none()) {
            self.map_zoom = None;
        }
        let member_rows = |app: &App, gid: &str, depth: u8, rows: &mut Vec<Row>| {
            let Some(g) = app.group(gid) else { return };
            let mut members: Vec<&Process> = g.members.iter().filter_map(|m| app.process(m.id)).collect();
            members.sort_by_key(|p| std::cmp::Reverse(p.mem.footprint_or_pss.value.unwrap_or(0)));
            for p in members {
                rows.push(Row {
                    key: RowKey::Member(gid.to_string(), p.id),
                    depth,
                    moved: false,
                });
            }
        };
        match self.view {
            View::Home if self.pivot.is_some() => {
                for b in &self.buckets {
                    rows.push(Row {
                        key: RowKey::Bucket(b.key.clone()),
                        depth: 0,
                        moved: false,
                    });
                    if !self.open_buckets.contains(&b.key) {
                        continue;
                    }
                    for gid in &b.group_ids {
                        rows.push(Row {
                            key: RowKey::Group(gid.clone()),
                            depth: 1,
                            moved: false,
                        });
                        if self.expanded.contains(gid) {
                            member_rows(self, gid, 2, &mut rows);
                        }
                    }
                }
            }
            View::Home => {
                for r in &self.ranked {
                    let Some(g) = self.group(&r.id) else { continue };
                    rows.push(Row {
                        key: RowKey::Group(r.id.clone()),
                        depth: 0,
                        moved: r.moved,
                    });
                    if self.expanded.contains(&r.id) {
                        let mut members: Vec<&Process> =
                            g.members.iter().filter_map(|m| self.process(m.id)).collect();
                        members.sort_by_key(|p| std::cmp::Reverse(p.mem.footprint_or_pss.value.unwrap_or(0)));
                        for p in members {
                            rows.push(Row {
                                key: RowKey::Member(r.id.clone(), p.id),
                                depth: 1,
                                moved: false,
                            });
                        }
                    }
                }
            }
            View::Processes => {
                let mut procs: Vec<&Process> = self
                    .snapshot
                    .processes
                    .iter()
                    .filter(|p| match &self.filter_expr {
                        Some(e) => eval(e, &self.process_view(p)),
                        None => true,
                    })
                    .filter(|p| {
                        !self
                            .snapshot
                            .group_of(p.id)
                            .is_some_and(|g| self.hidden_as_system(g))
                    })
                    .collect();
                let asc = self.proc_sort_asc;
                let ps = self.proc_sort;
                procs.sort_by(|a, b| {
                    let ord = match ps {
                        ProcSort::Footprint => {
                            cmp_opt_ord(a.mem.footprint_or_pss.value, b.mem.footprint_or_pss.value, asc)
                        }
                        ProcSort::Resident => cmp_opt_ord(a.mem.resident.value, b.mem.resident.value, asc),
                        ProcSort::NonResident => {
                            cmp_opt_ord(a.mem.non_resident_est.value, b.mem.non_resident_est.value, asc)
                        }
                        ProcSort::Gpu => cmp_opt_ord(a.mem.gpu.value, b.mem.gpu.value, asc),
                        ProcSort::Swapped => cmp_opt_ord(a.mem.swapped.value, b.mem.swapped.value, asc),
                        ProcSort::Cpu => cmp_opt_f64(a.cpu_pct.value, b.cpu_pct.value, asc),
                        ProcSort::Pid => {
                            if asc {
                                a.id.pid.cmp(&b.id.pid)
                            } else {
                                b.id.pid.cmp(&a.id.pid)
                            }
                        }
                        ProcSort::Name => cmp_nonempty_str(&a.name, &b.name, asc),
                        ProcSort::Group => {
                            let ga = self
                                .snapshot
                                .group_of(a.id)
                                .map(|g| self.label(g))
                                .unwrap_or_default();
                            let gb = self
                                .snapshot
                                .group_of(b.id)
                                .map(|g| self.label(g))
                                .unwrap_or_default();
                            cmp_nonempty_str(&ga, &gb, asc)
                        }
                        ProcSort::State => {
                            let sw = |s: ProcState| match s {
                                ProcState::Running => "running",
                                ProcState::Sleeping => "sleeping",
                                ProcState::Idle => "idle",
                                ProcState::Stopped => "suspended",
                                ProcState::Zombie => "zombie",
                                ProcState::Unknown => "",
                            };
                            cmp_nonempty_str(sw(a.state), sw(b.state), asc)
                        }
                        ProcSort::Idle => cmp_opt_ord(
                            a.idle_for_s.value.filter(|&s| s >= 60),
                            b.idle_for_s.value.filter(|&s| s >= 60),
                            asc,
                        ),
                        ProcSort::Age => cmp_opt_f64(
                            process_time(a, TimeMetric::Age),
                            process_time(b, TimeMetric::Age),
                            asc,
                        ),
                        ProcSort::Duty => cmp_opt_f64(
                            process_time(a, TimeMetric::Duty),
                            process_time(b, TimeMetric::Duty),
                            asc,
                        ),
                        ProcSort::Rent => cmp_opt_f64(
                            process_time(a, TimeMetric::Rent),
                            process_time(b, TimeMetric::Rent),
                            asc,
                        ),
                        ProcSort::User => {
                            let ua = a.user.as_deref().unwrap_or("");
                            let ub = b.user.as_deref().unwrap_or("");
                            cmp_nonempty_str(ua, ub, asc)
                        }
                        ProcSort::Cmdline => {
                            let ca = a.cmdline.join(" ");
                            let cb = b.cmdline.join(" ");
                            cmp_nonempty_str(&ca, &cb, asc)
                        }
                    };
                    ord.then_with(|| a.id.pid.cmp(&b.id.pid))
                });
                if self.proc_tree {
                    rows.extend(process_tree(&procs).into_iter().map(|(depth, id)| Row {
                        key: RowKey::Proc(id),
                        depth,
                        moved: false,
                    }));
                } else {
                    rows.extend(procs.into_iter().map(|p| Row {
                        key: RowKey::Proc(p.id),
                        depth: 0,
                        moved: false,
                    }));
                }
            }
            View::Models => {
                let mut models: Vec<&oomtop_core::ModelServer> = self.snapshot.model_servers.iter().collect();
                if let Some((col, asc)) = &self.model_sort {
                    let asc = *asc;
                    models.sort_by(|a, b| {
                        let mem_of = |m: &oomtop_core::ModelServer| {
                            m.group_id
                                .as_deref()
                                .and_then(|gid| self.group(gid))
                                .and_then(|g| g.totals.footprint.value)
                        };
                        let weights_of = |m: &oomtop_core::ModelServer| -> Option<u64> {
                            let sum: u64 = m.models.iter().filter_map(|x| x.weights_bytes.value).sum();
                            (sum > 0).then_some(sum)
                        };
                        let kv_of = |m: &oomtop_core::ModelServer| -> Option<u64> {
                            let v: Vec<u64> = m.models.iter().filter_map(|x| x.kv_bytes.value).collect();
                            (!v.is_empty()).then(|| v.iter().sum())
                        };
                        let ord = match col.as_str() {
                            "kind" => {
                                cmp_nonempty_str(&format!("{:?}", a.kind), &format!("{:?}", b.kind), asc)
                            }
                            "endpoint" => cmp_nonempty_str(
                                a.endpoint.as_deref().unwrap_or(""),
                                b.endpoint.as_deref().unwrap_or(""),
                                asc,
                            ),
                            "models" => {
                                let ma: Vec<&str> = a.models.iter().map(|x| x.name.as_str()).collect();
                                let mb: Vec<&str> = b.models.iter().map(|x| x.name.as_str()).collect();
                                cmp_nonempty_str(&ma.join(", "), &mb.join(", "), asc)
                            }
                            "weights" => cmp_opt_ord(weights_of(a), weights_of(b), asc),
                            "kv" => cmp_opt_ord(kv_of(a), kv_of(b), asc),
                            "device" => {
                                let da = a
                                    .models
                                    .first()
                                    .map(|x| format!("{:?}", x.device))
                                    .unwrap_or_default();
                                let db = b
                                    .models
                                    .first()
                                    .map(|x| format!("{:?}", x.device))
                                    .unwrap_or_default();
                                cmp_nonempty_str(&da, &db, asc)
                            }
                            "speed" => cmp_opt_f64(a.tok_s.value, b.tok_s.value, asc),
                            "job" => {
                                let ja = match (&a.progress, a.busy.value) {
                                    (Some(p), _) => p.label.as_str(),
                                    (None, Some(true)) => "busy",
                                    (None, Some(false)) => "idle",
                                    _ => "",
                                };
                                let jb = match (&b.progress, b.busy.value) {
                                    (Some(p), _) => p.label.as_str(),
                                    (None, Some(true)) => "busy",
                                    (None, Some(false)) => "idle",
                                    _ => "",
                                };
                                cmp_nonempty_str(ja, jb, asc)
                            }
                            _ => cmp_opt_ord(mem_of(a), mem_of(b), asc),
                        };
                        ord.then_with(|| a.id.cmp(&b.id))
                    });
                }
                rows.extend(models.into_iter().map(|m| Row {
                    key: RowKey::Model(m.id.clone()),
                    depth: 0,
                    moved: false,
                }));
            }
            View::Sandboxes => {
                let mut boxes: Vec<&oomtop_core::Sandbox> = self.snapshot.sandboxes.iter().collect();
                if let Some((col, asc)) = &self.sandbox_sort {
                    let asc = *asc;
                    boxes.sort_by(|a, b| {
                        let host_of = |sb: &oomtop_core::Sandbox| -> Option<u64> {
                            let vals: Vec<u64> = sb
                                .host_pids
                                .iter()
                                .filter_map(|p| self.process(*p))
                                .filter_map(|p| p.mem.footprint_or_pss.value)
                                .collect();
                            (!vals.is_empty()).then(|| vals.iter().sum())
                        };
                        let owner_of = |sb: &oomtop_core::Sandbox| -> String {
                            sb.started_by_group
                                .as_deref()
                                .and_then(|gid| self.group(gid))
                                .map(|g| self.label(g))
                                .unwrap_or_default()
                        };
                        let ord = match col.as_str() {
                            "kind" => {
                                cmp_nonempty_str(&format!("{:?}", a.kind), &format!("{:?}", b.kind), asc)
                            }
                            "runtime" => cmp_nonempty_str(&a.runtime, &b.runtime, asc),
                            "label" => cmp_nonempty_str(&a.label, &b.label, asc),
                            "config" => cmp_opt_ord(a.configured_mem.value, b.configured_mem.value, asc),
                            "guest" => cmp_opt_ord(a.guest_mem.value, b.guest_mem.value, asc),
                            "started_by" => cmp_nonempty_str(&owner_of(a), &owner_of(b), asc),
                            _ => cmp_opt_ord(host_of(a), host_of(b), asc),
                        };
                        ord.then_with(|| a.id.cmp(&b.id))
                    });
                }
                rows.extend(boxes.into_iter().map(|s| Row {
                    key: RowKey::Sandbox(s.id.clone()),
                    depth: 0,
                    moved: false,
                }));
            }
            View::Reclaim => {
                let cands: Vec<String> = reclaim_candidates(&self.snapshot)
                    .into_iter()
                    .filter(|c| self.protect.caller_group.as_deref() != Some(c.group_id.as_str()))
                    .filter(|c| {
                        self.group(&c.group_id)
                            .map(|g| self.matches_filter_group(g))
                            .unwrap_or(false)
                    })
                    .map(|c| c.group_id)
                    .collect();
                if cands.len() >= 2 {
                    rows.push(Row {
                        key: RowKey::ReclaimAll,
                        depth: 0,
                        moved: false,
                    });
                }
                rows.extend(cands.into_iter().map(|id| Row {
                    key: RowKey::Group(id),
                    depth: 0,
                    moved: false,
                }));
            }
            View::Timeline => match self.timeline_mode {
                TimelineMode::List => {
                    if let Some(f) = self.timeline.current() {
                        rows.extend(f.rows.iter().map(|r| Row {
                            key: RowKey::Past(r.id.to_string()),
                            depth: 0,
                            moved: false,
                        }));
                    }
                }
                TimelineMode::Lifelines => {
                    // Your things first, the OS's own daemons after them (they all started at boot and would
                    // otherwise fill the screen); within each, oldest first. Unknown ages last.
                    let mut ids: Vec<&str> = self.ranked.iter().map(|r| r.id.as_str()).collect();
                    let age = |id: &str| self.group(id).and_then(|g| TimeMetric::Age.of_group(g));
                    let system = |id: &str| {
                        self.group(id)
                            .is_some_and(|g| g.kind == oomtop_core::model::GroupKind::System)
                    };
                    ids.sort_by(|a, b| {
                        system(a)
                            .cmp(&system(b))
                            .then_with(|| cmp_time(TimeMetric::Age, age(a), age(b)))
                    });
                    rows.extend(ids.into_iter().map(|id| Row {
                        key: RowKey::Group(id.to_string()),
                        depth: 0,
                        moved: false,
                    }));
                }
                TimelineMode::Strata => {
                    rows.extend(self.strata_groups().into_iter().map(|id| Row {
                        key: RowKey::Group(id),
                        depth: 0,
                        moved: false,
                    }));
                }
            },
            View::Map => match self.map_zoom.clone() {
                Some(gid) => member_rows(self, &gid, 1, &mut rows),
                None => rows.extend(self.map_groups().into_iter().map(|id| Row {
                    key: RowKey::Group(id),
                    depth: 0,
                    moved: false,
                })),
            },
            View::Network => {
                rows.extend(self.listener_order().into_iter().map(|k| Row {
                    key: RowKey::Listener(k),
                    depth: 0,
                    moved: false,
                }));
            }
            View::Clean => {
                self.sync_clean_checks();
                for item in self.clean_catalog() {
                    rows.push(Row {
                        key: RowKey::CleanItem(item.id),
                        depth: 0,
                        moved: false,
                    });
                }
            }
            View::Tools => match self.active_tool {
                None => {
                    for kind in crate::toolkit::ToolKind::ALL {
                        rows.push(Row {
                            key: RowKey::ToolHub(kind),
                            depth: 0,
                            moved: false,
                        });
                    }
                }
                Some(tool) => {
                    let count = self.tool_display_rows(tool).len();
                    for idx in 0..count {
                        rows.push(Row {
                            key: RowKey::ToolItem(format!("{}:{idx}", tool.id())),
                            depth: 0,
                            moved: false,
                        });
                    }
                }
            },
        }
        self.start_glide(&rows);
        self.rows = rows;
        let restored = key.as_ref().and_then(|k| {
            self.rows.iter().position(|r| &r.key == k).or_else(|| match k {
                // a member that vanished → its group
                RowKey::Member(g, _) => self.rows.iter().position(|r| r.key == RowKey::Group(g.clone())),
                _ => None,
            })
        });
        if let Some(i) = restored {
            self.selected = i;
        }
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.selected_key = self.rows.get(self.selected).map(|r| r.key.clone());
    }

    /// `b`: off → owner → project → kind → sandbox → cohort → off.
    fn cycle_pivot(&mut self) {
        let next = match self.pivot {
            None => Some(PivotKey::ALL[0]),
            Some(k) => {
                let i = PivotKey::ALL.iter().position(|x| *x == k).unwrap_or(0);
                PivotKey::ALL.get(i + 1).copied()
            }
        };
        self.set_pivot(next);
    }

    pub fn set_pivot(&mut self, key: Option<PivotKey>) {
        self.pivot = key;
        self.open_buckets.clear();
        self.map_zoom = None;
        if !matches!(self.view, View::Home | View::Map) {
            self.set_view(View::Home);
        }
        self.rows.clear();
        self.selected = 0;
        self.selected_key = None;
        self.rebuild_rows();
        let k = self.key_or("pivot", ":pivot");
        self.status = Some(match key {
            Some(p) => format!(
                "grouped by {} — {} buckets, enter opens one ({k} for the next grouping)",
                p.as_str(),
                self.buckets.len()
            ),
            None => format!("grouping off ({k} groups by owner, project, kind, sandbox, cohort)"),
        });
    }

    /// Pivot buckets for the current key (`b`), holding only groups that pass the filter, largest first.
    fn rebuild_buckets(&mut self) {
        let Some(key) = self.pivot else {
            self.buckets.clear();
            return;
        };
        let visible: HashSet<&str> = self.ranked.iter().map(|r| r.id.as_str()).collect();
        let mut out = pivot(&self.snapshot, key);
        for b in out.iter_mut() {
            b.group_ids.retain(|id| visible.contains(id.as_str()));
        }
        out.retain(|b| !b.group_ids.is_empty());
        let size = |b: &PivotBucket| -> u64 {
            b.group_ids
                .iter()
                .filter_map(|id| self.group(id))
                .filter_map(|g| g.totals.footprint.value)
                .sum()
        };
        out.sort_by_cached_key(|b| (std::cmp::Reverse(size(b)), b.label.clone()));
        self.buckets = out;
    }

    /// Bucket of a group under the active pivot.
    pub fn bucket_of(&self, gid: &str) -> Option<&PivotBucket> {
        self.buckets.iter().find(|b| b.group_ids.iter().any(|g| g == gid))
    }

    /// Groups on the Map, largest first (by bucket when a pivot is active); groups without a measured
    /// footprint have no area and are left out.
    pub fn map_groups(&self) -> Vec<String> {
        let has_mem = |id: &str| {
            self.group(id)
                .and_then(|g| g.totals.footprint.value)
                .is_some_and(|v| v > 0)
        };
        if self.pivot.is_some() {
            return self
                .buckets
                .iter()
                .flat_map(|b| b.group_ids.iter())
                .filter(|id| has_mem(id))
                .cloned()
                .collect();
        }
        let mut ids: Vec<&str> = self
            .ranked
            .iter()
            .map(|r| r.id.as_str())
            .filter(|id| has_mem(id))
            .collect();
        ids.sort_by_key(|id| {
            (
                std::cmp::Reverse(self.group(id).and_then(|g| g.totals.footprint.value).unwrap_or(0)),
                id.to_string(),
            )
        });
        ids.into_iter().map(str::to_string).collect()
    }

    /// The groups the Strata chart stacks: the largest by footprint now (filter applied), at most 6.
    pub fn strata_groups(&self) -> Vec<String> {
        let mut ids = self.map_groups();
        if self.pivot.is_some() {
            ids.sort_by_key(|id| {
                std::cmp::Reverse(self.group(id).and_then(|g| g.totals.footprint.value).unwrap_or(0))
            });
        }
        ids.truncate(6);
        ids
    }

    /// Listeners in display order: reachable from other machines first (all interfaces, then a specific
    /// address), then loopback; by port within each. Keys as in [`listener_key`].
    pub fn listener_order(&self) -> Vec<String> {
        let mut ls: Vec<&oomtop_core::net::Listener> = self.snapshot.net.listeners.iter().collect();
        if let Some((col, asc)) = &self.net_sort {
            let asc = *asc;
            ls.sort_by(|a, b| {
                let port_of = |l: &oomtop_core::net::Listener| -> Option<u16> {
                    (l.proto != oomtop_core::net::Proto::Unix).then_some(l.port)
                };
                let owner_of = |l: &oomtop_core::net::Listener| -> String {
                    l.group_id
                        .as_deref()
                        .and_then(|gid| self.group(gid))
                        .map(|g| self.label(g))
                        .or_else(|| self.process(l.owner).map(|p| p.name.clone()))
                        .unwrap_or_default()
                };
                let age_of = |l: &oomtop_core::net::Listener| -> Option<u64> {
                    self.process(l.owner).and_then(|p| p.age_s.value)
                };
                let ord = match col.as_str() {
                    "port" => cmp_opt_ord(port_of(a), port_of(b), asc),
                    "proto" => cmp_nonempty_str(a.proto.as_str(), b.proto.as_str(), asc),
                    "owner" => cmp_nonempty_str(&owner_of(a), &owner_of(b), asc),
                    "scope" => cmp_nonempty_str(&format!("{:?}", a.scope), &format!("{:?}", b.scope), asc),
                    "clients" => cmp_opt_ord(a.clients.value, b.clients.value, asc),
                    "age" => cmp_opt_ord(age_of(a), age_of(b), asc),
                    "role" => {
                        let role_str = |r: oomtop_core::net::ServerRole| {
                            if r == oomtop_core::net::ServerRole::Other {
                                ""
                            } else {
                                r.as_str()
                            }
                        };
                        cmp_nonempty_str(role_str(a.role), role_str(b.role), asc)
                    }
                    _ => a.display_rank().cmp(&b.display_rank()),
                };
                ord.then_with(|| a.owner.pid.cmp(&b.owner.pid))
                    .then_with(|| a.port.cmp(&b.port))
            });
        } else {
            // The order `oomtop ports` prints (core): exposed servers first, unix sockets last.
            ls.sort_by_key(|l| {
                (
                    l.display_rank(),
                    l.proto != oomtop_core::net::Proto::Tcp,
                    l.owner.pid,
                )
            });
        }
        ls.into_iter().map(listener_key).collect()
    }

    /// The listener a [`RowKey::Listener`] names.
    pub fn listener(&self, key: &str) -> Option<&oomtop_core::net::Listener> {
        self.snapshot
            .net
            .listeners
            .iter()
            .find(|l| listener_key(l) == key)
    }

    /// Starts a glide when the rows are a re-ordering of the ones on screen (a re-sort), never on a view
    /// change, an expand or a filter edit (rows appear or vanish there). Only with `appearance.motion = auto`
    /// and when the loop allows it (not over SSH, not on `TERM=dumb`, see [`App::glide_allowed`]).
    fn start_glide(&mut self, next: &[Row]) {
        let Some(now) = self.input_clock_ms else {
            return;
        };
        if self.motion != Motion::Auto
            || !self.glide_allowed
            || next.len() != self.rows.len()
            || next.len() < 2
        {
            return;
        }
        let old: Vec<&RowKey> = self.rows.iter().map(|r| &r.key).collect();
        let new: Vec<&RowKey> = next.iter().map(|r| &r.key).collect();
        if old == new {
            return;
        }
        let set: HashSet<&RowKey> = old.iter().copied().collect();
        if !new.iter().all(|k| set.contains(k)) {
            return;
        }
        let motion = crate::viz::motion::RowMotion::new(&old, &new);
        self.glide = Some(Glide {
            motion,
            started_ms: now,
        });
    }

    /// Offsets (in rows, positive = still below the final place) of every row at `now`, while a glide runs.
    pub fn glide_offsets(&self, now: u64) -> Option<Vec<f64>> {
        let g = self.glide.as_ref()?;
        let elapsed = std::time::Duration::from_millis(now.saturating_sub(g.started_ms));
        if g.motion.done(elapsed) || g.motion.len() != self.rows.len() {
            return None;
        }
        Some(g.motion.offsets(elapsed))
    }

    /// The screen row each row is drawn on at `now` while a glide runs (see [`RowMotion::rows`]).
    pub fn glide_rows(&self, now: u64) -> Option<Vec<i32>> {
        let g = self.glide.as_ref()?;
        let elapsed = std::time::Duration::from_millis(now.saturating_sub(g.started_ms));
        if g.motion.done(elapsed) || g.motion.len() != self.rows.len() {
            return None;
        }
        Some(g.motion.rows(elapsed))
    }

    /// A glide still needs frames at `now` (the loop redraws at ~60 Hz only while this is true).
    pub fn animating(&self, now: u64) -> bool {
        self.glide_offsets(now).is_some()
    }

    fn select(&mut self, i: usize) {
        if self.rows.is_empty() {
            self.selected = 0;
            self.selected_key = None;
            return;
        }
        self.selected = i.min(self.rows.len() - 1);
        self.selected_key = self.rows.get(self.selected).map(|r| r.key.clone());
    }

    pub fn select_key(&mut self, key: RowKey) {
        if let Some(i) = self.rows.iter().position(|r| r.key == key) {
            self.select(i);
        }
    }

    // -----------------------------------------------------------------------------------------------------
    // Explanations
    // -----------------------------------------------------------------------------------------------------

    /// Short "because …" hint for the wide layout (UX §2).
    pub fn because(&self, g: &Group) -> String {
        let mut out: Vec<String> = Vec::new();
        let parts = self.parts.get(&g.id);
        if self.pinned.contains(&g.fingerprint) {
            out.push("pinned".into());
        }
        if g.orphan {
            let owner = g
                .owner_group
                .as_deref()
                .and_then(|o| self.group(o))
                .map(|o| self.label(o));
            out.push(match owner {
                Some(o) => format!("orphan of {o}"),
                None => "orphan".into(),
            });
        }
        if parts.map(|p| p.actionability > 0.02).unwrap_or(false) {
            out.push(if g.idle {
                "idle cost".into()
            } else {
                "reclaimable".into()
            });
            if self.mode == Mode::Pressure {
                out.push("pressure".into());
            }
        }
        if g.kind == GroupKind::Sandbox {
            if let Some(o) = g.owner_group.as_deref().and_then(|o| self.group(o)) {
                out.push(format!("sandbox · started by {}", self.label(o)));
            }
        }
        if parts.map(|p| p.affinity > 0.1).unwrap_or(false) && !self.pinned.contains(&g.fingerprint) {
            out.push("you open it often".into());
        }
        if self.filter_expr.is_some() {
            out.push("matches filter".into());
        }
        if self.muted.contains(&g.fingerprint) {
            out.push("muted".into());
        }
        if out.is_empty() {
            let total = self
                .snapshot
                .memory
                .total
                .value
                .unwrap_or(self.snapshot.host.mem_total)
                .max(1);
            if let Some(f) = g.totals.footprint.value {
                let pct = f as f64 * 100.0 / total as f64;
                if pct >= 5.0 {
                    out.push(format!("holds {pct:.0}% of RAM"));
                }
            }
        }
        out.truncate(2);
        out.join(" · ")
    }

    /// "Why ranked here" lines (UX §9): position, top contributions in plain words, and the raw parts.
    pub fn why_lines(&self) -> Vec<String> {
        let Some(g) = self.selected_group() else {
            return vec!["Nothing selected.".into()];
        };
        let pos = self.ranked.iter().position(|r| r.id == g.id).map(|p| p + 1);
        let Some(parts) = self.parts.get(&g.id) else {
            return vec![format!("{} is not ranked in this view.", self.label(g))];
        };
        let mut words: Vec<String> = Vec::new();
        if let Some(f) = g.totals.footprint.value {
            let total = self
                .snapshot
                .memory
                .total
                .value
                .unwrap_or(self.snapshot.host.mem_total)
                .max(1);
            words.push(format!(
                "holds {} ({:.0}% of RAM) (salience {:+.2})",
                self.fmt.bytes(f),
                f as f64 * 100.0 / total as f64,
                parts.salience
            ));
        }
        if parts.affinity.abs() > 1e-6 {
            let why = if self.pinned.contains(&g.fingerprint) {
                "you pinned it".to_string()
            } else if self.affinity.contains_key(&g.fingerprint) {
                "you open it often".to_string()
            } else {
                "model servers and agents start with a boost on this machine".to_string()
            };
            words.push(format!("{why} (affinity {:+.2})", parts.affinity));
        }
        if parts.actionability.abs() > 1e-6 {
            words.push(format!(
                "could free {} (actionability {:+.2})",
                self.fmt.opt_bytes(g.reclaim_gain.value),
                parts.actionability
            ));
        }
        if parts.noise.abs() > 1e-6 {
            let why = if self.muted.contains(&g.fingerprint) {
                "muted"
            } else if self.less.contains_key(&g.fingerprint) {
                "you asked for less like this"
            } else {
                "system noise prior"
            };
            words.push(format!("{why} (noise {:+.2})", parts.noise));
        }
        if parts.novelty.abs() > 1e-6 {
            words.push(format!("new entity (novelty {:+.2})", parts.novelty));
        }
        if g.totals.process_count > 1 {
            words.push(format!("{} processes grouped", g.totals.process_count));
        }
        let head = match pos {
            Some(p) => format!("{}: {}", ordinal(p), self.label(g)),
            None => self.label(g),
        };
        let mut out = vec![head, explain_rank(pos.unwrap_or(0).max(1), parts)];
        out.extend(words.into_iter().map(|w| format!("  {w}")));
        out.push(format!(
            "  score {:.2} in {} mode",
            parts.total,
            self.mode.as_str()
        ));
        if let Some(m) = &g.matched_by {
            out.push(format!("  grouped by {m} ({:?} confidence)", g.confidence).to_lowercase());
        }
        let extra = self.time_place(g, usize::MAX);
        if !extra.is_empty() {
            out.push("Time and place".into());
            out.extend(extra.into_iter().map(|l| format!("  {l}")));
        }
        out
    }

    /// Time and place of a group in sentences (SPEC §5): age / duty / idle rent, the staleness evidence
    /// (`max_evidence` sentences), the cohort it was left in, duplicates, its listening ports with the
    /// clients connected now, and the servers it talks to. Only what was collected; empty otherwise.
    pub fn time_place(&self, g: &Group, max_evidence: usize) -> Vec<String> {
        let f = &self.fmt;
        let s = &self.snapshot;
        let mut out = Vec::new();
        let mut time: Vec<String> = Vec::new();
        if let Some(a) = g.age_s.value {
            time.push(format!("age {}", f.duration(a)));
        }
        if let Some(d) = g.duty_pct.value {
            time.push(format!("duty {}", duty_text(d)));
        }
        if let Some(r) = g.idle_rent_gib_h.value.filter(|r| *r >= 0.05) {
            time.push(format!("idle rent {r:.1} GiB·h"));
        }
        if !oomtop_core::staleness::not_collected(&g.age_s) && g.staleness.score >= 0.15 {
            time.push(format!(
                "stale {:.2}{}",
                g.staleness.score,
                if g.staleness.stale { " (stale)" } else { "" }
            ));
        }
        if !time.is_empty() {
            out.push(time.join(" · "));
        }
        for e in g.staleness.evidence.iter().take(max_evidence) {
            out.push(format!("{} (weight {:.2})", e.sentence, e.weight));
        }
        // The cohort, unless the evidence already says it ("orphaned: left by …").
        if let Some(c) = s.cohorts.iter().find(|c| c.group_ids.contains(&g.id)) {
            if !g
                .staleness
                .evidence
                .iter()
                .any(|e| e.sentence.contains(&c.sentence))
            {
                out.push(c.sentence.clone());
            }
        }
        if let Some(d) = s.duplicates.iter().find(|d| d.group_ids.contains(&g.id)) {
            out.push(format!(
                "one of {} copies of {}{} — the extra copies hold {}",
                d.group_ids.len(),
                d.label,
                if d.project.is_empty() {
                    String::new()
                } else {
                    format!(" in {}", d.project)
                },
                f.opt_bytes(d.extra_footprint.value)
            ));
        }
        if s.net.collected {
            let ls: Vec<&oomtop_core::net::Listener> = s
                .net
                .listeners
                .iter()
                .filter(|l| l.group_id.as_deref() == Some(g.id.as_str()))
                .collect();
            if !ls.is_empty() {
                let ports: Vec<String> = ls.iter().map(|l| listener_where(l)).collect();
                let mut clients: Vec<String> = ls
                    .iter()
                    .flat_map(|l| l.client_groups.iter())
                    .filter_map(|id| self.group(id).map(|c| self.label(c)))
                    .collect();
                clients.sort();
                clients.dedup();
                let n = oomtop_core::net::clients_connected(s, &g.id).unwrap_or(0);
                out.push(format!(
                    "listens on {} · {}",
                    ports.join(", "),
                    match n {
                        0 => "no client connected now".to_string(),
                        _ if clients.is_empty() => format!("{n} connection{} now", plural(n)),
                        _ => format!("{n} connection{} now from {}", plural(n), clients.join(", ")),
                    }
                ));
            }
            let lm = &s.net.links;
            if let Some(ci) = lm
                .clients
                .iter()
                .position(|c| c.group_id.as_deref() == Some(g.id.as_str()))
            {
                let mut to: Vec<String> = lm
                    .links
                    .iter()
                    .filter(|l| l.client == ci)
                    .filter_map(|l| {
                        let srv = lm.servers.get(l.server)?;
                        Some(match (l.port, l.path.as_deref()) {
                            (Some(p), _) => format!("{} ({} {p})", srv.label, l.via.as_str()),
                            (None, Some(path)) => format!("{} ({path})", srv.label),
                            _ => srv.label.clone(),
                        })
                    })
                    .collect();
                to.dedup();
                if !to.is_empty() {
                    out.push(format!("talks to {}", to.join(", ")));
                }
            }
        }
        out
    }

    // -----------------------------------------------------------------------------------------------------
    // Keys
    // -----------------------------------------------------------------------------------------------------

    /// Keymap context for the current state ("details" when a details overlay or focus mode is open).
    pub fn key_context(&self) -> &'static str {
        if matches!(self.overlay, Some(Overlay::Details)) || self.focus.is_some() {
            "details"
        } else {
            "global"
        }
    }

    /// One key through raw handling, then the keymap, then the headline action key.
    pub fn on_key(&mut self, key: &str, km: &Keymap) -> Option<Effect> {
        self.keystrokes = self.keystrokes.saturating_add(1);
        self.last_key_is_up = key == "up";
        let (consumed, eff) = self.on_raw_key(key);
        if consumed {
            return eff;
        }
        let ctx = self.key_context();
        let full = match self.pending_chord.take() {
            Some(prefix) => format!("{prefix} {key}"),
            None => key.to_string(),
        };
        if let Some(a) = km.action(ctx, &full).map(str::to_string) {
            return self.on_action(&a);
        }
        if km.is_chord_prefix(ctx, &full) {
            self.status = Some(format!("{full} …"));
            self.pending_chord = Some(full);
            return None;
        }
        if full != key {
            // An unfinished chord followed by an unbound key: drop the chord (vim behaviour).
            self.status = None;
            return None;
        }
        None
    }

    /// The headline's one best action (UX §9): `r` → reclaim all candidates (one keypress + confirm).
    pub fn headline_action(&mut self) -> Option<Effect> {
        self.set_view(View::Reclaim);
        if let Some(i) = self.rows.iter().position(|r| r.key == RowKey::ReclaimAll) {
            self.select(i);
        }
        self.begin_stop();
        None
    }

    /// Handles a raw key while a modal state (settings, confirmation, input line, overlay) is active.
    /// Returns `(consumed, effect)`.
    pub fn on_raw_key(&mut self, key: &str) -> (bool, Option<Effect>) {
        if let Some(st) = self.settings.as_mut() {
            let cmd = st.on_key(key);
            if matches!(cmd, Some(SettingsCmd::Revert) | Some(SettingsCmd::Apply)) {
                self.settings = None;
            }
            return (true, cmd.map(Effect::Settings));
        }
        if self.confirm.is_some() {
            return (true, self.on_confirm_key(key));
        }
        if self.input.is_some() {
            return (true, self.on_input_key(key));
        }
        match &self.overlay {
            Some(Overlay::Help) => {
                match Self::pager_step(key, 10) {
                    Some(step) => self.scroll_help(step),
                    None => {
                        self.overlay = None;
                        self.help_scroll = 0;
                    }
                }
                return (true, None);
            }
            Some(Overlay::WhyRank) | Some(Overlay::WhySlow) | Some(Overlay::Answer(..)) => {
                if matches!(key, "esc" | "enter" | "q" | "i") {
                    self.overlay = None;
                    return (true, None);
                }
            }
            Some(Overlay::Details) => {
                if matches!(key, "esc" | "q") {
                    self.overlay = None;
                    return (true, None);
                }
                // Scrolls the overlay like a pager, not the list behind it.
                if let Some(step) = Self::pager_step(key, 10) {
                    self.scroll_details(step);
                    return (true, None);
                }
            }
            None => {}
        }
        if self.tabs_focus {
            if self.overlay.is_some() {
                self.tabs_focus = false;
            } else {
                match key {
                    "left" | "h" | "backtab" => {
                        self.on_action("view:prev");
                        self.tabs_focus = true;
                        self.status = Some(TABS_HINT.into());
                        return (true, None);
                    }
                    "right" | "l" | "tab" => {
                        self.on_action("view:next");
                        self.tabs_focus = true;
                        self.status = Some(TABS_HINT.into());
                        return (true, None);
                    }
                    "up" | "k" => return (true, None),
                    "down" | "j" | "enter" | "esc" => {
                        self.tabs_focus = false;
                        self.status = None;
                        return (true, None);
                    }
                    // any other key leaves the tab row and does what it always does
                    _ => {
                        self.tabs_focus = false;
                        self.status = None;
                    }
                }
            }
        }
        if self.overlay.is_none() && self.focus.is_none() {
            let handled = match self.view {
                View::Timeline if self.timeline_mode == TimelineMode::Strata => match key {
                    "left" | "h" => {
                        self.move_brush(-1);
                        Some(None)
                    }
                    "right" | "l" => {
                        self.move_brush(1);
                        Some(None)
                    }
                    "<" => {
                        self.resize_brush(-1);
                        Some(None)
                    }
                    ">" => {
                        self.resize_brush(1);
                        Some(None)
                    }
                    _ => None,
                },
                View::Map => self.map_key(key),
                View::Network => self.net_key(key),
                View::Clean => self.clean_key(key),
                View::Tools => self.tools_key(key),
                _ => None,
            };
            if let Some(eff) = handled {
                return (true, eff);
            }
        }
        if key == "esc" {
            if self.compare.is_some() {
                self.compare = None;
            } else if self.focus.is_some() {
                self.focus = None;
            } else if self.filter.is_some() {
                self.set_filter(None);
                self.status = Some("filter cleared".into());
            } else if self.view == View::Timeline && self.timeline.scrub.is_some() {
                self.timeline.live();
                self.rebuild_rows();
            } else if let Some((prev, key)) = self.back.pop() {
                // Back, like a browser: the previous view with the row that was selected there.
                self.set_view(prev); // `prev` was popped, so the view being left is recorded: forward trail
                self.back.pop(); // … which back does not keep (no forward button)
                if key.is_some() {
                    self.selected_key = key;
                    self.rebuild_rows();
                }
                self.status = Some(if self.back.is_empty() {
                    format!("back to {}", prev.title())
                } else {
                    format!("back to {} · esc again goes further back", prev.title())
                });
            } else {
                self.status = None;
            }
            return (true, None);
        }
        (false, None)
    }

    /// Map view keys: arrows move between rectangles, enter zooms into a group, esc zooms out. `None` = not
    /// handled here (falls through to the keymap).
    fn map_key(&mut self, key: &str) -> Option<Option<Effect>> {
        use crate::viz::treemap::Dir;
        let dir = match key {
            "left" => Some(Dir::Left),
            "right" => Some(Dir::Right),
            "up" => Some(Dir::Up),
            "down" => Some(Dir::Down),
            _ => None,
        };
        if let Some(d) = dir {
            self.map_move(d);
            return Some(None);
        }
        match key {
            "enter" => Some(self.map_zoom_in()),
            "esc" if self.map_zoom.is_some() => {
                self.map_zoom_out();
                Some(None)
            }
            _ => None,
        }
    }

    /// Moves the Map selection to the rectangle next to the selected one (as last drawn).
    fn map_move(&mut self, d: crate::viz::treemap::Dir) {
        use crate::viz::treemap::Dir;
        let target = {
            let nav = self.map_nav.borrow();
            let cur = self.selected_row().map(|r| r.key.clone());
            nav.as_ref().and_then(|n| {
                let item = cur.and_then(|k| n.keys.iter().position(|x| *x == k))?;
                let tile = n.layout.tile_of(item)?;
                let next = n.layout.neighbor(tile, d)?;
                let first = *n.layout.tiles.get(next)?.items.first()?;
                n.keys.get(first).cloned()
            })
        };
        match target {
            Some(k) => self.select_key(k),
            // Not drawn yet, or at the edge: up/down still step through the list order; up off the top edge
            // goes to the tab row.
            None => match d {
                Dir::Up if self.map_nav.borrow().is_none() => self.move_sel(-1),
                Dir::Up if self.last_key_is_up => self.focus_tabs(),
                Dir::Down if self.map_nav.borrow().is_none() => self.move_sel(1),
                _ => {}
            },
        }
    }

    fn map_zoom_in(&mut self) -> Option<Effect> {
        let key = self.selected_row()?.key.clone();
        match key {
            RowKey::Group(id) if self.map_zoom.is_none() => {
                let label = self.group(&id).map(|g| self.label(g))?;
                let n = self.group(&id).map(|g| g.members.len()).unwrap_or(0);
                self.map_zoom = Some(id.clone());
                self.rows.clear();
                self.selected = 0;
                self.selected_key = None;
                self.rebuild_rows();
                self.status = Some(format!(
                    "{label}: {n} process{} by memory — esc zooms out",
                    if n == 1 { "" } else { "es" }
                ));
                let fp = self.group(&id)?.fingerprint.clone();
                Some(Effect::Selected {
                    fingerprint: fp,
                    searched: self.filter.is_some(),
                })
            }
            _ => {
                self.overlay = Some(Overlay::Details);
                None
            }
        }
    }

    fn map_zoom_out(&mut self) {
        if let Some(id) = self.map_zoom.take() {
            self.rows.clear();
            self.rebuild_rows();
            self.select_key(RowKey::Group(id));
            self.status = None;
        }
    }

    /// Network view keys: enter moves the arrows into the client × server matrix (and back), arrows move
    /// between its cells there, esc leaves it.
    fn net_key(&mut self, key: &str) -> Option<Option<Effect>> {
        let has_links = !self.snapshot.net.links.links.is_empty();
        match (self.net_focus, key) {
            (NetFocus::Ports, "enter") if has_links => {
                self.net_focus = NetFocus::Matrix;
                if self.matrix_sel.is_none() {
                    self.matrix_sel = self
                        .snapshot
                        .net
                        .links
                        .links
                        .first()
                        .map(|l| (l.client, l.server));
                }
                self.status =
                    Some("matrix: arrows move between cells — enter or esc returns to ports".into());
                Some(None)
            }
            (NetFocus::Matrix, "enter" | "esc") => {
                self.net_focus = NetFocus::Ports;
                self.status = None;
                Some(None)
            }
            (NetFocus::Matrix, "left" | "right" | "up" | "down" | "h" | "j" | "k" | "l") => {
                let (dr, dc) = match key {
                    "left" | "h" => (0, -1),
                    "right" | "l" => (0, 1),
                    "up" | "k" => (-1, 0),
                    _ => (1, 0),
                };
                self.matrix_step(dr, dc);
                Some(None)
            }
            _ => None,
        }
    }

    /// Moves the matrix selection one slot, in the order the matrix was drawn (sorted by total).
    fn matrix_step(&mut self, dr: isize, dc: isize) {
        let next = {
            let m = self.net_matrix.borrow();
            let Some(m) = m.as_ref() else { return };
            if m.rows.is_empty() || m.cols.is_empty() {
                return;
            }
            let (r, c) = self
                .matrix_sel
                .and_then(|(r, c)| Some((m.row_slot(r)?, m.col_slot(c)?)))
                .unwrap_or((0, 0));
            let r = (r as isize + dr).clamp(0, m.rows.len() as isize - 1) as usize;
            let c = (c as isize + dc).clamp(0, m.cols.len() as isize - 1) as usize;
            m.rows[r]
                .members
                .first()
                .copied()
                .zip(m.cols[c].members.first().copied())
        };
        if next.is_some() {
            self.matrix_sel = next;
        }
    }

    /// The selected matrix cell in words: "Claude Code → Ollama: 2 connections (tcp 11434, unix
    /// /tmp/ollama.sock)", or that the two do not talk.
    pub fn matrix_sentence(&self) -> Option<String> {
        let (r, c) = self.matrix_sel?;
        let lm = &self.snapshot.net.links;
        let client = lm.clients.get(r)?;
        let server = lm.servers.get(c)?;
        let links: Vec<&oomtop_core::net::Link> = lm
            .links
            .iter()
            .filter(|l| l.client == r && l.server == c)
            .collect();
        if links.is_empty() {
            return Some(format!("{} → {}: no connection now", client.label, server.label));
        }
        let n: u32 = links.iter().map(|l| l.connections).sum();
        let via: Vec<String> = links
            .iter()
            .map(|l| match (l.port, l.path.as_deref()) {
                (Some(p), _) => format!("{} port {p}", l.via.as_str()),
                (None, Some(path)) => format!("{} {path}", l.via.as_str()),
                _ => l.via.as_str().to_string(),
            })
            .collect();
        Some(format!(
            "{} → {}: {n} connection{} ({})",
            client.label,
            server.label,
            if n == 1 { "" } else { "s" },
            via.join(", ")
        ))
    }

    /// Moves the help text, never past its last row (the renderer reports the wrapped height).
    fn scroll_help(&mut self, delta: isize) {
        let max = self.help_max_scroll.get();
        self.help_scroll = self.help_scroll.saturating_add_signed(delta).min(max);
    }

    /// First details line shown for the selected row: the saved position only while that row stays
    /// selected, so another row's details always start at the top.
    pub fn details_offset(&self) -> usize {
        let row = self.selected_row().map(|r| &r.key);
        if row.is_some() && row == self.details_scroll_row.as_ref() {
            self.details_scroll.min(self.details_max_scroll.get())
        } else {
            0
        }
    }

    /// Scrolls the details of the selected row, never past the last line (the renderer reports it).
    fn scroll_details(&mut self, delta: isize) {
        let start = self.details_offset();
        self.details_scroll_row = self.selected_row().map(|r| r.key.clone());
        self.details_scroll = start
            .saturating_add_signed(delta)
            .min(self.details_max_scroll.get());
    }

    /// The scroll step of a pager key (`less`/vim habits), or `None` for any other key. `page` is the
    /// visible height.
    fn pager_step(key: &str, page: usize) -> Option<isize> {
        let page = page.max(1) as isize;
        Some(match key {
            "down" | "j" => 1,
            "up" | "k" => -1,
            "pagedown" | "space" | "ctrl-f" => page,
            "pageup" | "ctrl-b" => -page,
            "ctrl-d" => (page / 2).max(1),
            "ctrl-u" => -(page / 2).max(1),
            "end" | "G" => isize::MAX / 2,
            "home" | "g" => isize::MIN / 2,
            _ => return None,
        })
    }

    /// Pasted text (bracketed paste). It only ever becomes text in an open input line or settings edit
    /// buffer — first line, no control characters, never submitted. Anywhere else it is dropped, so pasted
    /// characters can never run as keys; a pending confirmation is cancelled.
    pub fn on_paste(&mut self, text: &str) -> Option<Effect> {
        self.pending_chord = None;
        if self.confirm.take().is_some() {
            self.status = Some("paste cancelled the confirmation — nothing was sent".into());
            return None;
        }
        if let Some(st) = self.settings.as_mut() {
            st.paste(text);
            return None;
        }
        let Some(input) = self.input.as_mut() else {
            self.status = Some(format!(
                "paste ignored — {} filters, {} runs a command",
                self.key_or("filter", "filter"),
                self.key_or("command", "command")
            ));
            return None;
        };
        let line = text.split(['\n', '\r']).next().unwrap_or("");
        input
            .buffer_mut()
            .extend(line.chars().filter(|c| !c.is_control()).take(PASTE_MAX));
        self.after_input_edit();
        None
    }

    /// Rebuilds the pending confirmation from the current snapshot and compares it with what is on screen.
    fn recheck_confirm(&mut self) -> Recheck {
        let Some(c) = self.confirm.as_ref() else {
            return Recheck::Same;
        };
        // Identity first: the exact (pid, start_time) of every target must still be there.
        let gone: Vec<&str> = c
            .plan
            .targets
            .iter()
            .filter(|t| self.process(t.root).is_none())
            .map(|t| t.label.as_str())
            .collect();
        if !gone.is_empty() {
            return Recheck::Exited(format!(
                "{} changed (exited or pid reused) — nothing was sent",
                gone.join(", ")
            ));
        }
        let mut new = match self.build_confirm(c.origin, c.row.as_ref()) {
            Ok(n) => n,
            Err(why) => return Recheck::Refused(why),
        };
        if new.material() == c.material() {
            // Same targets, signals and warnings: only estimates moved. Keep the prompt's age.
            new.opened_ms = c.opened_ms;
            new.hold_ms = c.hold_ms;
            new.too_soon = c.too_soon;
            if c.question.starts_with(UPDATED) {
                new.question = format!("{UPDATED}{}", new.question);
                new.prompt = format!("{} {}", new.question, new.tail);
            }
            self.confirm = Some(new);
            return Recheck::Same;
        }
        new.mark_changed(self.input_clock_ms);
        self.confirm = Some(new);
        Recheck::Changed
    }

    fn on_confirm_key(&mut self, key: &str) -> Option<Effect> {
        if !matches!(key, "y" | "Y") {
            self.confirm = None;
            self.status = Some("cancelled — nothing was sent".into());
            return None;
        }
        // A `y` that arrived before the prompt could be read is not an answer to it.
        if let (Some(now), Some(c)) = (self.input_clock_ms, self.confirm.as_mut()) {
            if c.opened_ms.is_some_and(|t| now.saturating_sub(t) < c.hold_ms) {
                c.too_soon = true;
                return None;
            }
        }
        // Re-validate against the latest snapshot: what is sent is what the prompt on screen says.
        match self.recheck_confirm() {
            Recheck::Same => {}
            // re-prompted with the new text; this `y` answered the old one
            Recheck::Changed => return None,
            Recheck::Exited(msg) => {
                self.confirm = None;
                self.status = Some(msg);
                return None;
            }
            Recheck::Refused(why) => {
                self.confirm = None;
                self.status = Some(format!("{why} — nothing was sent"));
                return None;
            }
        }
        let c = self.confirm.take()?;
        match c.origin {
            ConfirmOrigin::CleanChecked => {
                let (mut plan, disk_ids, vm_ids) = self.build_clean_checked_parts();
                plan.confirmed = true;
                return Some(Effect::CleanSweep {
                    plan,
                    disk_ids,
                    vm_ids,
                    aggressive: self.clean_scope == oomtop_core::clean::CleanScope::Aggressive,
                });
            }
            ConfirmOrigin::DeleteSlimModel(idx) => {
                if let Some(m) = self.toolkit_data.slim_models.get(idx) {
                    return Some(Effect::Toolkit(crate::toolkit::ToolkitCmd::DeleteModel {
                        id: m.id.clone(),
                    }));
                }
                return None;
            }
            ConfirmOrigin::ShrinkVm(idx) => {
                if let Some(vm) = self.toolkit_data.vm_items.get(idx) {
                    return Some(Effect::Toolkit(crate::toolkit::ToolkitCmd::ShrinkVm {
                        action_id: vm.action_id.clone(),
                    }));
                }
                return None;
            }
            _ => {}
        }
        let mut plan = c.plan;
        plan.confirmed = true;
        plan.confirmed_kill = plan.targets.iter().any(|t| t.kind == ActionKind::Kill);
        Some(Effect::Execute(plan))
    }

    fn on_input_key(&mut self, key: &str) -> Option<Effect> {
        let input = self.input.as_mut()?;
        match key {
            "esc" => {
                let was = self.input.take();
                if let Some(Input::Filter(_)) = was {
                    let before = self.filter_before_edit.take();
                    self.set_filter(before);
                }
                self.rename_target = None;
                self.palette.clear();
                None
            }
            "enter" => {
                let done = self.input.take()?;
                self.typed_since_select = true;
                self.submit_input(done)
            }
            "backspace" => {
                input.buffer_mut().pop();
                self.after_input_edit();
                None
            }
            "ctrl-u" => {
                input.buffer_mut().clear();
                self.after_input_edit();
                None
            }
            "up" | "ctrl-p" => {
                self.palette_sel = self.palette_sel.saturating_sub(1);
                None
            }
            "down" | "ctrl-n" | "tab" => {
                if !self.palette.is_empty() {
                    self.palette_sel = (self.palette_sel + 1).min(self.palette.len() - 1);
                }
                None
            }
            "space" => {
                input.buffer_mut().push(' ');
                self.after_input_edit();
                None
            }
            k if k.chars().count() == 1 => {
                input.buffer_mut().push_str(k);
                self.after_input_edit();
                None
            }
            _ => None,
        }
    }

    fn after_input_edit(&mut self) {
        match self.input.clone() {
            Some(Input::Filter(b)) => self.live_filter(&b),
            Some(Input::Palette(b)) | Some(Input::Command(b)) => {
                let text = if matches!(self.input, Some(Input::Command(_))) {
                    format!(":{b}")
                } else {
                    b
                };
                self.palette = self.suggestions(&text);
                self.palette_sel = 0;
            }
            _ => {}
        }
    }

    /// Expands filter aliases (recursively, with cycle detection — `oomtop_config::views::expand`), so
    /// `llm gpu>1G` and `-llm` work; a cycle or a command alias used inside a filter is an error.
    fn expand_alias(&self, text: &str) -> Result<String, String> {
        match oomtop_config::views::expand(text, &self.aliases)? {
            oomtop_config::views::Expanded::Filter(f) => Ok(f),
            oomtop_config::views::Expanded::Command(c) => Err(format!("{c} is a command — run it with :")),
        }
    }

    /// Applies a filter as the user types; an invalid prefix keeps the previous valid filter.
    fn live_filter(&mut self, text: &str) {
        let t = match self.expand_alias(text) {
            Ok(t) => t,
            Err(e) => {
                self.filter_error = Some(e);
                return;
            }
        };
        if t.trim().is_empty() {
            self.filter_error = None;
            self.filter_expr = None;
            self.rank_state = RankState::new();
            self.rank_home();
            self.rebuild_rows();
            return;
        }
        match parse_filter(&t) {
            Ok(e) => {
                self.filter_error = None;
                self.filter_expr = Some(e);
                self.rank_state = RankState::new();
                self.rank_home();
                self.rebuild_rows();
            }
            Err(e) => self.filter_error = Some(e.to_string()),
        }
    }

    /// Sets (or clears) the committed filter.
    pub fn set_filter(&mut self, f: Option<String>) {
        let f = f.filter(|s| !s.trim().is_empty());
        self.filter_expr = f
            .as_deref()
            .and_then(|t| self.expand_alias(t).ok())
            .and_then(|t| parse_filter(&t).ok());
        self.filter_error = None;
        self.filter = if self.filter_expr.is_some() { f } else { None };
        self.rank_state = RankState::new();
        self.rank_home();
        self.rebuild_rows();
    }

    fn vocabulary(&self) -> Vocabulary {
        let mut seen: HashSet<&str> = HashSet::new();
        let priors = oomtop_core::ranking::ColdStartPriors::detect(&self.snapshot);
        Vocabulary {
            entities: self
                .snapshot
                .groups
                .iter()
                .filter(|g| seen.insert(g.id.as_str()))
                .map(|g| VocabEntity {
                    id: g.id.clone(),
                    name: g.label.clone(),
                    aliases: self.renames.get(&g.fingerprint).cloned().into_iter().collect(),
                    prior: priors.map(|p| p.for_kind(g.kind)).unwrap_or(0.0),
                    frecency: self.frecency.get(&g.fingerprint).copied().unwrap_or(0.0).max(0.0)
                        + if self.pinned.contains(&g.fingerprint) {
                            3.0
                        } else {
                            0.0
                        },
                })
                .collect(),
        }
    }

    fn submit_input(&mut self, done: Input) -> Option<Effect> {
        match done {
            Input::Filter(f) => {
                self.filter_before_edit = None;
                let text = f.trim().to_string();
                let alias = self.aliases.get(&text).cloned();
                if let Some(cmd) = alias.as_deref().and_then(|a| a.strip_prefix(':')) {
                    let cmd = cmd.to_string();
                    return self.run_command(&cmd);
                }
                let expanded = match self.expand_alias(&text) {
                    Ok(t) => t,
                    Err(e) => {
                        self.status = Some(format!("filter: {e} (kept the previous filter)"));
                        return None;
                    }
                };
                match parse_filter(&expanded) {
                    Ok(_) | Err(oomtop_core::query::QueryError::Empty) => {}
                    Err(e) => {
                        self.status = Some(format!("filter: {e} (kept the previous filter)"));
                        return None;
                    }
                }
                self.set_filter(Some(text.clone()));
                // Entity linking: move the cursor to the best frecency-boosted match (`cl` → your Claude Code).
                let words: Vec<String> = text.split_whitespace().map(|w| w.to_lowercase()).collect();
                let targets = link_entities(&words, &self.vocabulary());
                if let Some((id, _)) = targets.first() {
                    if self.view == View::Home || self.view == View::Reclaim {
                        self.select_key(RowKey::Group(id.clone()));
                    }
                }
                if text.is_empty() {
                    None
                } else {
                    Some(Effect::Query(text))
                }
            }
            Input::Command(c) => {
                // A highlighted suggestion completes the command when the user moved the highlight or the typed
                // command still waits for its argument (`sort ` from the F6 picker); otherwise what was typed runs.
                let picked = self.palette.get(self.palette_sel).and_then(|s| match &s.action {
                    PaletteAction::Command(full)
                        if (self.palette_sel > 0 || c.ends_with(' '))
                            && full.starts_with(c.trim())
                            && full.trim() != c.trim() =>
                    {
                        Some(full.clone())
                    }
                    _ => None,
                });
                self.palette.clear();
                let c = picked.unwrap_or(c);
                let eff = self.run_command(&c);
                if eff.is_none() && !c.trim().is_empty() {
                    return Some(Effect::Query(format!(":{}", c.trim())));
                }
                eff
            }
            Input::Palette(p) => {
                let sel = self.palette.get(self.palette_sel).cloned();
                self.palette.clear();
                let eff = match sel {
                    Some(s) => self.run_palette(s.action),
                    None if !p.trim().is_empty() => self.run_understanding(&p),
                    None => None,
                };
                if eff.is_none() && !p.trim().is_empty() {
                    return Some(Effect::Query(p.trim().to_string()));
                }
                eff
            }
            Input::Rename(name) => {
                // the entity the rename line was opened for, not whatever is selected at submit
                let fp = match self.rename_target.take() {
                    Some(fp) => fp,
                    None => self.selected_group()?.fingerprint.clone(),
                };
                let old = self.renames.get(&fp).cloned();
                let alias = Some(name.trim().to_string()).filter(|s| !s.is_empty());
                match &alias {
                    Some(a) => self.renames.insert(fp.clone(), a.clone()),
                    None => self.renames.remove(&fp),
                };
                self.undo.push(Undo::Rename(fp.clone(), old));
                self.status = Some(match &alias {
                    Some(a) => match self.key_for("undo") {
                        Some(k) => format!("renamed to {a} (usable in queries; {k} to undo)"),
                        None => format!("renamed to {a} (usable in queries)"),
                    },
                    None => "rename cleared".into(),
                });
                self.build_chips();
                Some(Effect::Rename {
                    fingerprint: fp,
                    alias,
                })
            }
        }
    }

    // -----------------------------------------------------------------------------------------------------
    // Commands & palette
    // -----------------------------------------------------------------------------------------------------

    /// Palette suggestions for `text` (UX §5.2): interpretation, entities, commands, past queries.
    pub fn suggestions(&self, text: &str) -> Vec<Suggestion> {
        let mut out: Vec<Suggestion> = Vec::new();
        let t = text.trim();
        if let Some(cmd) = t.strip_prefix(':') {
            let head = cmd.split_whitespace().next().unwrap_or("");
            // `:sort <key>`: the F6 "SortBy" picker — every sort key of this view, filtered by what is typed.
            if head == "sort" && (cmd.len() > 4 || text.ends_with(' ')) {
                let arg = cmd.get(4..).unwrap_or("").trim().to_lowercase();
                let current = match self.view {
                    View::Processes => format!("{:?}", self.proc_sort).to_lowercase(),
                    _ => self.home_sort.as_str().replace("memory", "footprint"),
                };
                for (key, doc) in sort_choices(self.view) {
                    if arg.is_empty() || key.starts_with(&arg) {
                        let mark = if *key == current { " (current)" } else { "" };
                        out.push(Suggestion {
                            label: format!(":sort {key}"),
                            detail: format!("{doc}{mark}"),
                            action: PaletteAction::Command(format!("sort {key}")),
                        });
                    }
                }
                return out;
            }
            for (name, doc) in COMMANDS {
                if name.starts_with(head) || oomtop_core::query::fuzzy_score(head, name).is_some() {
                    let full = if cmd.starts_with(name) {
                        cmd.to_string()
                    } else {
                        name.to_string()
                    };
                    out.push(Suggestion {
                        label: format!(":{full}"),
                        detail: doc.to_string(),
                        action: PaletteAction::Command(full),
                    });
                }
            }
            return out.into_iter().take(8).collect();
        }
        if t.is_empty() {
            for q in self.past_queries.iter().take(4) {
                out.push(Suggestion {
                    label: q.clone(),
                    detail: "recent query".into(),
                    action: if let Some(c) = q.strip_prefix(':') {
                        PaletteAction::Command(c.to_string())
                    } else {
                        PaletteAction::Filter(q.clone())
                    },
                });
            }
            for c in &self.chips {
                if let Some(id) = &c.group_id {
                    out.push(Suggestion {
                        label: c.label.clone(),
                        detail: "your thing".into(),
                        action: PaletteAction::Select(id.clone()),
                    });
                }
            }
            // Insights: the latest timeline markers, one keypress to see them in context.
            for m in self.timeline.markers.iter().rev().take(2) {
                out.push(Suggestion {
                    label: m.text.clone(),
                    detail: format!("insight {}", self.fmt.at(m.t_ms, self.now_ms())),
                    action: PaletteAction::View(View::Timeline),
                });
            }
            for (name, doc) in COMMANDS.iter().take(4) {
                out.push(Suggestion {
                    label: format!(":{name}"),
                    detail: doc.to_string(),
                    action: PaletteAction::Command(name.to_string()),
                });
            }
            return out.into_iter().take(8).collect();
        }
        let u = understand(t, &self.vocabulary());
        let intent_suggestion = |i: &Intent| -> Option<Suggestion> {
            Some(match i {
                Intent::RankBy(m) => Suggestion {
                    label: format!(
                        "Rank by {}",
                        match m {
                            Metric::Mem => "memory",
                            Metric::Gpu => "GPU memory",
                            Metric::Cpu => "CPU",
                            Metric::Idle => "idle time",
                        }
                    ),
                    detail: "sort the Home list".into(),
                    action: PaletteAction::Command(
                        match m {
                            Metric::Mem => "sort footprint",
                            Metric::Gpu => "sort gpu",
                            Metric::Cpu => "sort cpu",
                            Metric::Idle => "sort idle",
                        }
                        .into(),
                    ),
                },
                Intent::Explain => Suggestion {
                    label: "Why is it slow?".into(),
                    detail: "ranked causes with evidence".into(),
                    action: PaletteAction::Command("why".into()),
                },
                Intent::Headroom => Suggestion {
                    label: match u.need_bytes {
                        Some(b) => format!("Can I load {}?", self.fmt.bytes(b)),
                        None => "Headroom".into(),
                    },
                    detail: "headroom + can_fit".into(),
                    action: PaletteAction::Command(match u.need_bytes {
                        Some(b) => format!("headroom {b}"),
                        None => "headroom".into(),
                    }),
                },
                Intent::Reclaim => Suggestion {
                    label: "Show reclaim candidates".into(),
                    detail: "idle daemons, orphans, idle model servers".into(),
                    action: PaletteAction::View(View::Reclaim),
                },
                Intent::Navigate(v) => {
                    let v = View::from_query(*v);
                    Suggestion {
                        label: format!("Go to {}", v.title()),
                        detail: "view".into(),
                        action: PaletteAction::View(v),
                    }
                }
                Intent::Find => return None,
            })
        };
        if let Some(f) = &u.filter {
            let _ = f;
            out.push(Suggestion {
                label: format!("Filter: {t}"),
                detail: "structured filter".into(),
                action: PaletteAction::Filter(t.to_string()),
            });
        }
        if u.confidence >= 0.5 {
            if let Some(s) = intent_suggestion(&u.intent) {
                out.push(s);
            }
        }
        for (id, _) in u.targets.iter().take(5) {
            if let Some(g) = self.group(id) {
                out.push(Suggestion {
                    label: self.label(g),
                    detail: format!(
                        "{} · {}",
                        g.kind.alias(),
                        self.fmt.opt_bytes(g.totals.footprint.value)
                    ),
                    action: PaletteAction::Select(id.clone()),
                });
            }
        }
        if u.confidence < 0.5 {
            for alt in u.alternatives.iter().take(3) {
                if let Some(s) = intent_suggestion(alt) {
                    out.push(s);
                }
            }
        }
        for q in &self.past_queries {
            if q != t && oomtop_core::query::fuzzy_score(t, q).is_some() {
                out.push(Suggestion {
                    label: q.clone(),
                    detail: "recent query".into(),
                    // a recorded `:command` runs as a command again, never as a filter text
                    action: match q.strip_prefix(':') {
                        Some(c) => PaletteAction::Command(c.to_string()),
                        None => PaletteAction::Filter(q.clone()),
                    },
                });
            }
        }
        if out.is_empty() {
            out.push(Suggestion {
                label: format!("Filter: {t}"),
                detail: "name contains".into(),
                action: PaletteAction::Filter(t.to_string()),
            });
        }
        out.truncate(8);
        out
    }

    fn run_palette(&mut self, a: PaletteAction) -> Option<Effect> {
        match a {
            PaletteAction::Select(id) => {
                if self.view != View::Home {
                    self.set_view(View::Home);
                }
                if !self.rows.iter().any(|r| r.key == RowKey::Group(id.clone())) {
                    self.set_filter(None);
                }
                self.select_key(RowKey::Group(id.clone()));
                let fp = self.group(&id)?.fingerprint.clone();
                Some(Effect::Selected {
                    fingerprint: fp,
                    searched: true,
                })
            }
            PaletteAction::Filter(f) => {
                self.input = Some(Input::Filter(f));
                let done = self.input.take()?;
                self.submit_input(done)
            }
            PaletteAction::Command(c) => self.run_command(&c),
            PaletteAction::Action(a) => self.on_action(&a),
            PaletteAction::View(v) => {
                self.set_view(v);
                None
            }
        }
    }

    fn run_understanding(&mut self, text: &str) -> Option<Effect> {
        let s = self.suggestions(text);
        let first = s.into_iter().next()?;
        self.run_palette(first.action)
    }

    fn find_group_by_name(&self, name: &str) -> Option<String> {
        let words: Vec<String> = name.split_whitespace().map(|w| w.to_lowercase()).collect();
        link_entities(&words, &self.vocabulary())
            .first()
            .map(|(id, _)| id.clone())
    }

    /// Runs a `:` command (without the colon).
    pub fn run_command(&mut self, cmd: &str) -> Option<Effect> {
        let mut parts = cmd.split_whitespace();
        let name = parts.next().unwrap_or("").to_lowercase();
        let args: Vec<&str> = parts.collect();
        let rest = args.join(" ");
        match name.as_str() {
            "" => None,
            "clean" | "clean?" => {
                let first = args.first().copied().unwrap_or("");
                if name == "clean?" || matches!(first, "analyze" | "dry-run" | "?") {
                    let scope = if args.contains(&"aggressive") {
                        oomtop_core::clean::CleanScope::Aggressive
                    } else {
                        oomtop_core::clean::CleanScope::Safe
                    };
                    let lines = self.clean_analyze_lines(scope);
                    self.overlay = Some(Overlay::Answer("Smart Clean — RAM Analysis".into(), lines));
                } else {
                    let scope = if matches!(first, "aggressive" | "all") {
                        oomtop_core::clean::CleanScope::Aggressive
                    } else {
                        oomtop_core::clean::CleanScope::Safe
                    };
                    self.begin_clean_ram(scope);
                }
                None
            }
            "reclaim" => {
                self.set_view(View::Reclaim);
                None
            }
            "why" => {
                self.overlay = Some(Overlay::WhySlow);
                None
            }
            "headroom" | "fit" => {
                let lines = self.headroom_answer(args.first().copied());
                self.overlay = Some(Overlay::Answer("Headroom".into(), lines));
                None
            }
            "pin" | "mute" | "unpin" | "unmute" => {
                let on = !name.starts_with("un");
                let pin = name.ends_with("pin");
                if rest.is_empty() {
                    // no name: the selected row — `:pin` / `:mute` toggle like their keys, `:un…` only clears
                    let id = self.selected_group()?.id.clone();
                    let want = if on { None } else { Some(false) };
                    return if pin {
                        self.set_pin(&id, want)
                    } else {
                        self.set_mute(&id, want)
                    };
                }
                // A name acts on that entity whatever is selected or filtered, and sets the state (naming an
                // already pinned entity never unpins it).
                let Some(id) = self.find_group_by_name(&rest) else {
                    self.status = Some(format!("no entity matches {rest:?}"));
                    return None;
                };
                let eff = if pin {
                    self.set_pin(&id, Some(on))
                } else {
                    self.set_mute(&id, Some(on))
                };
                // show it when it is on screen; the user's filter and view stay as they are
                self.select_key(RowKey::Group(id));
                eff
            }
            "rename" => {
                if rest.is_empty() {
                    return self.on_action("rename");
                }
                self.input = Some(Input::Rename(rest));
                let done = self.input.take()?;
                self.submit_input(done)
            }
            "mode" => {
                match args.first().copied() {
                    None | Some("auto") | Some("unpin") => {
                        self.modes.pin(None);
                        self.status = Some("mode follows the situation".into());
                    }
                    Some(m) => match Mode::parse(m) {
                        Some(mode) => {
                            self.modes.pin(Some(mode));
                            self.mode = mode;
                            self.status = Some(format!("mode pinned: {m} (:mode auto to unpin)"));
                            self.rank_home();
                            self.rebuild_rows();
                        }
                        None => {
                            self.status = Some(format!(
                                "unknown mode {m:?} (calm, pressure, throttle, working, leftovers)"
                            ))
                        }
                    },
                }
                None
            }
            "sort" => {
                let what = args.first().copied().unwrap_or("rank");
                self.apply_sort(what);
                None
            }
            "filter" => {
                self.set_filter(Some(rest.clone()));
                if self.filter.is_none() && !rest.is_empty() {
                    if let Err(e) = parse_filter(&rest) {
                        self.status = Some(format!("filter: {e}"));
                    }
                }
                None
            }
            "clear" => {
                self.set_filter(None);
                None
            }
            "save" => {
                let Some(n) = args.first() else {
                    self.status = Some(":save NAME saves the current filter as an alias".into());
                    return None;
                };
                let Some(q) = self.filter.clone() else {
                    self.status = Some("no filter to save — type / first".into());
                    return None;
                };
                // Alias names are single words usable inside queries: no filter keys or grammar words
                // (`kind`, `or`, …), nothing that would nest a TOML table.
                let valid = n
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                    && !oomtop_config::views::RESERVED.contains(&n.to_lowercase().as_str())
                    && !COMMANDS.iter().any(|(c, _)| c == n);
                if !valid {
                    self.status = Some(format!(
                        "can't save as {n:?}: use letters, digits, - or _, not a filter key or command name"
                    ));
                    return None;
                }
                self.aliases.insert(n.to_string(), q.clone());
                Some(Effect::SaveAlias {
                    name: n.to_string(),
                    query: q,
                })
            }
            "view" => {
                let Some(n) = args.first() else {
                    let names: Vec<&str> = self.views.iter().map(|v| v.name.as_str()).collect();
                    self.status = Some(if names.is_empty() {
                        "no saved views ([[views]] in config.toml)".into()
                    } else {
                        format!("views: {}", names.join(", "))
                    });
                    return None;
                };
                if let Some(v) = self.views.iter().find(|v| v.name == *n).cloned() {
                    self.set_filter(Some(v.query.clone()));
                    self.status = Some(format!("view {}: {}", v.name, v.query));
                    if !v.layout.is_empty() {
                        return Some(Effect::Layout(v.layout));
                    }
                } else if let Some(a) = self.aliases.get(*n).cloned() {
                    self.set_filter(Some(a));
                } else {
                    self.status = Some(format!("no saved view {n:?}"));
                }
                None
            }
            "layout" => match args.first() {
                Some(n) => Some(Effect::Layout(n.to_string())),
                None => {
                    self.status = Some(format!(
                        "layout: {} (:layout NAME, :layout adaptive)",
                        self.layout
                            .as_ref()
                            .map(|l| l.name.as_str())
                            .unwrap_or("adaptive")
                    ));
                    None
                }
            },
            "stop" => self.on_action("stop"),
            "suspend" => self.on_action("suspend"),
            "settings" => self.on_action("settings"),
            "help" => self.on_action("help"),
            "quit" | "q" => Some(Effect::Quit),
            "home" | "processes" | "models" | "sandboxes" | "timeline" | "map" | "network" | "ports"
            | "tools" => {
                if name == "tools" {
                    self.active_tool = None;
                }
                if let Some(v) = View::from_action(&format!("view:{name}")) {
                    self.set_view(v);
                }
                if name == "tools" {
                    return Some(Effect::Toolkit(crate::toolkit::ToolkitCmd::Rescan {
                        aggressive: self.clean_scope == oomtop_core::clean::CleanScope::Aggressive,
                    }));
                }
                None
            }
            "startup" => self.open_tool(crate::toolkit::ToolKind::Startup),
            "slim" => self.open_tool(crate::toolkit::ToolKind::ModelSlimmer),
            "vms" | "browsers" => self.open_tool(crate::toolkit::ToolKind::VmsAndBrowsers),
            "last-oom" | "flight" => self.open_tool(crate::toolkit::ToolKind::FlightRecorder),
            "stale" => self.open_tool(crate::toolkit::ToolKind::Stale),
            "doctor" => self.open_tool(crate::toolkit::ToolKind::Doctor),
            "reserve" => {
                let sub = rest.trim();
                if sub.is_empty() || sub == "list" {
                    return self.open_tool(crate::toolkit::ToolKind::Reservations);
                }
                if sub == "clear" || sub == "release all" {
                    return Some(Effect::Toolkit(crate::toolkit::ToolkitCmd::ReleaseReservation {
                        key: "all".into(),
                    }));
                }
                if let Some(id) = sub.strip_prefix("release ") {
                    return Some(Effect::Toolkit(crate::toolkit::ToolkitCmd::ReleaseReservation {
                        key: id.trim().to_string(),
                    }));
                }
                match parse_bytes(sub) {
                    Ok(bytes) if bytes > 0 => Some(Effect::Toolkit(crate::toolkit::ToolkitCmd::Reserve {
                        owner: "oomtop-tui".into(),
                        bytes,
                        gpu_bytes: if self.headroom.unified_memory { bytes } else { 0 },
                        ttl_s: 120,
                        note: "reserved from TUI".into(),
                    })),
                    _ => {
                        self.status = Some("usage: :reserve [8G | release <id> | clear]".into());
                        None
                    }
                }
            }
            "guard" => match rest.trim() {
                "" => self.open_tool(crate::toolkit::ToolKind::PressureGuard),
                "on" => {
                    self.status = Some("Pressure Guard ON (desktop alerts armed)".into());
                    Some(Effect::Toolkit(crate::toolkit::ToolkitCmd::SetGuard {
                        enabled: true,
                        auto_unload: self.toolkit_data.guard_auto_unload,
                    }))
                }
                "auto" => {
                    self.status = Some("Pressure Guard ON + gentle auto-unload of idle models".into());
                    Some(Effect::Toolkit(crate::toolkit::ToolkitCmd::SetGuard {
                        enabled: true,
                        auto_unload: true,
                    }))
                }
                "off" => {
                    self.status = Some("Pressure Guard OFF".into());
                    Some(Effect::Toolkit(crate::toolkit::ToolkitCmd::SetGuard {
                        enabled: false,
                        auto_unload: false,
                    }))
                }
                _ => {
                    self.status = Some("usage: :guard [on | auto | off]".into());
                    None
                }
            },
            "pivot" | "group-by" => {
                match rest.trim() {
                    "" => self.cycle_pivot(),
                    "off" | "none" => self.set_pivot(None),
                    k => match PivotKey::parse(k) {
                        Some(p) => self.set_pivot(Some(p)),
                        None => {
                            self.status = Some(format!(
                                "unknown grouping {k:?}: owner | project | kind | sandbox | cohort | off"
                            ))
                        }
                    },
                }
                None
            }
            "lifelines" | "strata" => {
                self.timeline_mode = if name == "lifelines" {
                    TimelineMode::Lifelines
                } else {
                    TimelineMode::Strata
                };
                self.set_view(View::Timeline);
                self.rows.clear();
                self.rebuild_rows();
                None
            }
            other => {
                if let Some(a) = self.aliases.get(other).cloned() {
                    if let Some(c) = a.strip_prefix(':') {
                        let c = c.to_string();
                        return self.run_command(&c);
                    }
                    self.set_filter(Some(a));
                    return None;
                }
                self.status = Some(match self.key_for("palette") {
                    Some(k) => format!("unknown command :{other} (try {k})"),
                    None => format!("unknown command :{other}"),
                });
                None
            }
        }
    }

    fn apply_sort(&mut self, what: &str) {
        let parts: Vec<String> = what.split_whitespace().map(|s| s.to_lowercase()).collect();
        let Some(w) = parts.first().map(String::as_str) else {
            return;
        };
        let explicit_dir = match parts.get(1).map(String::as_str) {
            Some("asc" | "up") => Some(true),
            Some("desc" | "down") => Some(false),
            Some(bad) => {
                self.status = Some(format!("unknown sort direction {bad:?}: use asc or desc"));
                return;
            }
            None => None,
        };
        if self.view == View::Processes {
            if let Some(ps) = ProcSort::parse(w) {
                self.proc_sort = ps;
                self.proc_sort_asc = explicit_dir.unwrap_or_else(|| ps.default_asc());
                self.status = Some(format!(
                    "sorted by {} ({})",
                    ps.as_str(),
                    if self.proc_sort_asc { "asc" } else { "desc" }
                ));
                self.rebuild_rows();
                return;
            }
        } else if let Some(hs) = HomeSort::parse(w) {
            self.home_sort = hs;
            self.home_sort_asc = explicit_dir.unwrap_or_else(|| hs.default_asc());
            self.status = Some(format!(
                "sorted by {} ({})",
                hs.as_str(),
                if self.home_sort_asc { "asc" } else { "desc" }
            ));
            self.rank_state = RankState::new();
            self.rank_home();
            self.rebuild_rows();
            return;
        }
        // Fallback when e.g. `:sort pid` is typed on Home or `:sort rank` on Processes:
        if let Some(ps) = ProcSort::parse(w) {
            self.proc_sort = ps;
            self.proc_sort_asc = explicit_dir.unwrap_or_else(|| ps.default_asc());
            self.status = Some(format!("sorted by {w}"));
        } else if let Some(hs) = HomeSort::parse(w) {
            self.home_sort = hs;
            self.home_sort_asc = explicit_dir.unwrap_or_else(|| hs.default_asc());
            self.status = Some(format!("sorted by {w}"));
        } else {
            self.status = Some(format!("unknown sort {what:?}"));
            return;
        }
        self.rank_state = RankState::new();
        self.rank_home();
        self.rebuild_rows();
    }

    /// `:headroom [SIZE]` answer lines (can_fit is advisory, SPEC §8.2).
    pub fn headroom_answer(&self, size: Option<&str>) -> Vec<String> {
        let h = &self.headroom;
        let f = &self.fmt;
        let mut out = vec![match h.headroom {
            Some(x) => format!(
                "Headroom {} = available {} − safety margin {}",
                f.signed(x),
                f.opt_bytes(h.available_now.value),
                f.bytes(h.safety_margin)
            ),
            None => "Headroom unavailable (no available-memory reading)".into(),
        }];
        for g in &h.gpu {
            out.push(format!(
                "GPU {}: budget {} · in use {} · free {}",
                g.accelerator_id,
                f.opt_bytes(g.budget.value),
                f.opt_bytes(g.in_use.value),
                f.opt_bytes(g.free.value)
            ));
        }
        let Some(size) = size else {
            out.push(format!("Reclaimable {}", f.opt_bytes(h.reclaimable.value)));
            return out;
        };
        let bytes = match parse_bytes(size) {
            Ok(b) => b,
            Err(e) => {
                out.push(format!("{size:?}: {e}"));
                return out;
            }
        };
        let need = Need {
            bytes,
            gpu_bytes: None,
            label: None,
        };
        let a = can_fit(&need, h, &reclaim_candidates(&self.snapshot));
        out.push(match &a.fit {
            Fit::Yes => format!("{}: yes — fits now", f.bytes(bytes)),
            // Names where to do it, not a key: the headline key stops *every* candidate (and only exists
            // in some modes), while this answer needs just the ones listed.
            Fit::YesAfterReclaim { reclaim, gain } => format!(
                "{}: yes after stopping {} (≈{} freed) — stop them in the Reclaim view ({})",
                f.bytes(bytes),
                reclaim
                    .iter()
                    .map(|c| c.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                f.bytes(*gain),
                self.key_or("view:reclaim", ":reclaim")
            ),
            Fit::No { shortfall } => {
                if a.reason.is_empty() {
                    format!(
                        "{}: no — short by {} even after reclaim",
                        f.bytes(bytes),
                        f.bytes(*shortfall)
                    )
                } else {
                    // The core's reason in the TUI's own units, so the line never mixes "13.0G" and "GiB".
                    let reason = oomtop_core::can_fit::reason_with(&a, &|b| f.bytes(b));
                    format!("{}: no — {reason}", f.bytes(bytes))
                }
            }
        });
        if !a.reason.is_empty() && !matches!(a.fit, Fit::No { .. }) {
            out.push(oomtop_core::can_fit::reason_with(&a, &|b| f.bytes(b)));
        }
        out.extend(a.notes.iter().cloned());
        out.push(format!(
            "valid for {} s — advisory (another process may load first)",
            a.valid_for_s
        ));
        out
    }

    // -----------------------------------------------------------------------------------------------------
    // Actions
    // -----------------------------------------------------------------------------------------------------

    /// Whether `esc` would go back to another view now (nothing else left to close).
    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    fn set_view(&mut self, v: View) {
        if self.view != v {
            let here = (self.view, self.selected_row().map(|r| r.key.clone()));
            // Coming back to a view drops the trail after it, so `esc` never cycles between two views.
            if let Some(i) = self.back.iter().position(|(bv, _)| *bv == v) {
                self.back.truncate(i);
            } else {
                self.back.push(here);
            }
            if self.back.len() > BACK_DEPTH {
                self.back.remove(0);
            }
            self.view = v;
            self.map_zoom = None;
            self.net_focus = NetFocus::Ports;
            self.glide = None;
            self.selected = 0;
            self.selected_key = None;
            // The old view's rows must not restore a selection into the new view.
            self.rows.clear();
            self.list_offset.set(0);
        }
        self.overlay = None;
        self.focus = None;
        if v == View::Timeline {
            self.timeline.live();
        }
        self.rebuild_rows();
    }

    /// Gives the tab row the keyboard (up from the first row, like leaving a page for the browser's tabs).
    fn focus_tabs(&mut self) {
        self.tabs_focus = true;
        self.status = Some(TABS_HINT.into());
    }

    fn move_sel(&mut self, delta: isize) {
        if self.rows.is_empty() {
            return;
        }
        let n = self.rows.len() as isize;
        let i = (self.selected as isize + delta).clamp(0, n - 1) as usize;
        self.select(i);
    }

    /// One page = the rows the list showed in the last frame (so the row after a page-down was not on screen
    /// before); the old estimate from the terminal height is only used before the first frame.
    fn page(&self) -> isize {
        match self.regions.borrow().list {
            Some((r, _)) if r.height > 0 => r.height as isize,
            _ => (self.area.height as isize - 12).max(5),
        }
    }

    /// Handles a keymap action.
    pub fn on_action(&mut self, action: &str) -> Option<Effect> {
        if let Some(v) = View::from_action(action) {
            self.set_view(v);
            return None;
        }
        let timeline =
            self.view == View::Timeline && self.focus.is_none() && self.timeline_mode == TimelineMode::List;
        let map = self.view == View::Map && self.focus.is_none();
        match action {
            "move:up" if map => self.map_move(crate::viz::treemap::Dir::Up),
            "move:down" if map => self.map_move(crate::viz::treemap::Dir::Down),
            "expand" if map => return self.map_zoom_in(),
            "collapse" if map && self.overlay.is_none() && self.map_zoom.is_some() => self.map_zoom_out(),
            "pivot" => self.cycle_pivot(),
            "timeline-mode" => {
                self.timeline_mode = match self.timeline_mode {
                    TimelineMode::List => TimelineMode::Lifelines,
                    TimelineMode::Lifelines => TimelineMode::Strata,
                    TimelineMode::Strata => TimelineMode::List,
                };
                if self.view != View::Timeline {
                    self.view = View::Timeline;
                    self.focus = None;
                    self.overlay = None;
                }
                self.timeline.live();
                self.rows.clear();
                self.selected = 0;
                self.selected_key = None;
                self.brush = None;
                self.status = Some(format!(
                    "timeline: {} ({} cycles list → lifelines → strata)",
                    self.timeline_mode.as_str(),
                    self.key_or("timeline-mode", ":timeline-mode")
                ));
                self.rebuild_rows();
            }
            "stream" => {
                self.stream = !self.stream;
                self.status = Some(if self.stream {
                    "strata: streamgraph baseline (wiggle) — layers centred, read the shapes not the floor"
                        .into()
                } else {
                    "strata: stacked from zero".into()
                });
            }
            "quit" => {
                if self.overlay.is_some() || self.focus.is_some() || self.compare.is_some() {
                    self.overlay = None;
                    self.focus = None;
                    self.compare = None;
                    return None;
                }
                return Some(Effect::Quit);
            }
            "help" => {
                self.overlay = if self.overlay == Some(Overlay::Help) {
                    None
                } else {
                    Some(Overlay::Help)
                };
                self.help_scroll = 0;
            }
            "move:up"
                if self.last_key_is_up
                    && self.selected == 0
                    && self.overlay.is_none()
                    && self.focus.is_none() =>
            {
                self.focus_tabs()
            }
            "move:up" => self.move_sel(-1),
            "move:down" => self.move_sel(1),
            "move:page-up" if timeline => {
                self.timeline.scrub_by(-30);
                self.rebuild_rows();
            }
            "move:page-down" if timeline => {
                self.timeline.scrub_by(30);
                self.rebuild_rows();
            }
            "details:down" => self.scroll_details(1),
            "details:up" => self.scroll_details(-1),
            "move:page-up" => self.move_sel(-self.page()),
            "move:page-down" => self.move_sel(self.page()),
            "move:top" if timeline => {
                self.timeline.oldest();
                self.rebuild_rows();
            }
            "move:bottom" if timeline => {
                self.timeline.live();
                self.rebuild_rows();
            }
            "move:top" => self.select(0),
            "move:bottom" => self.select(self.rows.len().saturating_sub(1)),
            "view:prev" => {
                let i = View::ALL.iter().position(|v| *v == self.view).unwrap_or(0);
                self.set_view(View::ALL[(i + View::ALL.len() - 1) % View::ALL.len()]);
            }
            "refresh" => return Some(Effect::Refresh),
            "headline-action" => {
                if self.headline.action_key.is_some() {
                    return self.headline_action();
                }
                self.status = Some("The headline has no action right now.".into());
                return None;
            }
            "open:model" => {
                let key = self.selected_row()?.key.clone();
                let file = match key {
                    RowKey::Model(id) => self
                        .snapshot
                        .model_servers
                        .iter()
                        .find(|m| m.id == id)
                        .and_then(|m| m.models.iter().find_map(|x| x.file.clone())),
                    RowKey::Proc(id) | RowKey::Member(_, id) => {
                        self.process(id).and_then(|p| p.model_files.first().cloned())
                    }
                    _ => self.selected_group().and_then(|g| {
                        g.members
                            .iter()
                            .filter_map(|m| self.process(m.id))
                            .find_map(|p| p.model_files.first().cloned())
                    }),
                };
                match file {
                    Some(f) => return Some(Effect::Open(f)),
                    None => self.status = Some("no model file known for this row".into()),
                }
            }
            "open:log" => {
                self.status =
                    Some("no log file is known for this entity (adapters report logs from M5)".into());
            }
            "view:next" => {
                let i = View::ALL.iter().position(|v| *v == self.view).unwrap_or(0);
                self.set_view(View::ALL[(i + 1) % View::ALL.len()]);
            }
            "filter" => {
                self.filter_before_edit = self.filter.clone();
                self.input = Some(Input::Filter(self.filter.clone().unwrap_or_default()));
            }
            "command" => {
                self.input = Some(Input::Command(String::new()));
                self.palette = self.suggestions(":");
                self.palette_sel = 0;
            }
            "palette" => {
                self.input = Some(Input::Palette(String::new()));
                self.palette = self.suggestions("");
                self.palette_sel = 0;
            }
            "expand" if timeline => {
                self.timeline.scrub_by(1);
                self.rebuild_rows();
            }
            "collapse" if timeline => {
                self.timeline.scrub_by(-1);
                self.rebuild_rows();
            }
            "expand" => return self.expand(),
            "collapse" => self.collapse(),
            "stop" => self.begin_stop(),
            "suspend" => self.begin_suspend(),
            "pin" => return self.toggle_pin(),
            "mute" => return self.toggle_mute(),
            "less" => {
                let g = self.selected_group()?;
                let fp = g.fingerprint.clone();
                let label = self.label(g);
                *self.less.entry(fp.clone()).or_insert(0) += 1;
                self.undo.push(Undo::Less(fp.clone()));
                self.status = Some(format!("showing less like {label}{}", self.undo_hint()));
                self.rank_home();
                self.rebuild_rows();
                return Some(Effect::Less { fingerprint: fp });
            }
            "rename" => {
                let g = self.selected_group()?;
                let fp = g.fingerprint.clone();
                let cur = self.renames.get(&fp).cloned().unwrap_or_default();
                self.rename_target = Some(fp);
                self.input = Some(Input::Rename(cur));
            }
            "undo" => return self.undo_last(),
            "toggle-system" => {
                self.show_system = !self.show_system;
                self.rank_home();
                self.rebuild_rows();
                let key = self.key_or("toggle-system", ":toggle-system");
                self.status = Some(if self.show_system {
                    format!("showing system groups and protected processes ({key} hides them, saved)")
                } else {
                    let (n, b) = self.hidden_system();
                    format!(
                        "hid {n} system group{} ({}) — {key} shows them, saved; host totals still count them",
                        if n == 1 { "" } else { "s" },
                        self.fmt.bytes(b)
                    )
                });
                return Some(Effect::SaveSetting {
                    key: "general.show_system".into(),
                    value: self.show_system.to_string(),
                });
            }
            "pin-mode" => {
                if self.modes.is_pinned() {
                    self.modes.pin(None);
                    self.status = Some("mode follows the situation again".into());
                } else {
                    self.modes.pin(Some(self.mode));
                    self.status = Some(format!(
                        "mode pinned: {} ({} to unpin)",
                        self.mode.as_str(),
                        self.key_or("pin-mode", ":mode auto")
                    ));
                }
            }
            "why" => {
                self.overlay = if self.overlay == Some(Overlay::WhyRank) {
                    None
                } else {
                    Some(Overlay::WhyRank)
                };
            }
            "watch" => {
                if self.focus.is_some() {
                    self.focus = None;
                } else if let Some(r) = self.selected_row() {
                    let key = match &r.key {
                        RowKey::Member(g, _) | RowKey::Past(g) => RowKey::Group(g.clone()),
                        RowKey::ReclaimAll => return None,
                        k => k.clone(),
                    };
                    self.focus = Some(key);
                    self.overlay = None;
                }
            }
            "compare" => self.compare_step(),
            "settings" => return Some(Effect::OpenSettings),
            "sort-by" => {
                // htop F6: choose the sort column (a picker over the command palette).
                self.input = Some(Input::Command("sort ".into()));
                self.palette = self.suggestions(":sort ");
                let cur = self.palette.iter().position(|s| s.detail.ends_with("(current)"));
                self.palette_sel = cur.unwrap_or(0);
            }
            "tree" => match self.view {
                View::Processes => {
                    self.proc_tree = !self.proc_tree;
                    let k = self.key_or("tree", "the tree action");
                    self.status = Some(if self.proc_tree {
                        format!("tree: processes nested under their parents ({k} for a flat list)")
                    } else {
                        format!("flat list ({k} for the process tree)")
                    });
                    self.rebuild_rows();
                }
                View::Home | View::Reclaim => {
                    let ids: Vec<String> = self.ranked.iter().map(|r| r.id.clone()).collect();
                    if ids.iter().any(|id| self.expanded.contains(id)) {
                        self.expanded.clear();
                        self.status = Some("collapsed all groups".into());
                    } else {
                        self.expanded.extend(ids);
                        self.status = Some(format!(
                            "expanded all groups ({} to collapse)",
                            self.key_or("tree", "the tree action")
                        ));
                    }
                    if self.view != View::Home {
                        self.set_view(View::Home);
                    }
                    self.rebuild_rows();
                }
                _ => self.status = Some("tree applies to Home and Processes".into()),
            },
            "sort" => {
                if self.view == View::Processes {
                    self.proc_sort = match self.proc_sort {
                        ProcSort::Footprint => ProcSort::Cpu,
                        ProcSort::Cpu => ProcSort::Resident,
                        ProcSort::Resident => ProcSort::Pid,
                        ProcSort::Pid => ProcSort::Name,
                        _ => ProcSort::Footprint,
                    };
                    self.proc_sort_asc = self.proc_sort.default_asc();
                    self.status = Some(format!("sorted by {}", self.proc_sort.as_str()));
                } else {
                    self.home_sort = match self.home_sort {
                        HomeSort::Rank => HomeSort::Footprint,
                        HomeSort::Footprint => HomeSort::Cpu,
                        HomeSort::Cpu => HomeSort::Name,
                        _ => HomeSort::Rank,
                    };
                    self.home_sort_asc = self.home_sort.default_asc();
                    self.status = Some(format!("sorted by {}", self.home_sort.as_str()));
                    self.rank_state = RankState::new();
                    self.rank_home();
                }
                self.rebuild_rows();
            }
            "open:cwd" => {
                let key = self.selected_row()?.key.clone();
                let path = match key {
                    RowKey::Proc(id) | RowKey::Member(_, id) => self.process(id).and_then(|p| p.cwd.clone()),
                    RowKey::Model(id) => self
                        .snapshot
                        .model_servers
                        .iter()
                        .find(|m| m.id == id)
                        .and_then(|m| m.models.first().and_then(|x| x.file.clone())),
                    _ => self
                        .selected_group()
                        .and_then(|g| g.root)
                        .and_then(|r| self.process(r))
                        .and_then(|p| p.cwd.clone()),
                };
                match path {
                    Some(p) => return Some(Effect::Open(p)),
                    None => self.status = Some("no cwd or file known for this row".into()),
                }
            }
            _ => {}
        }
        None
    }

    fn expand(&mut self) -> Option<Effect> {
        let row = self.selected_row()?.clone();
        match &row.key {
            RowKey::Bucket(b) => {
                if !self.open_buckets.insert(b.clone()) {
                    self.open_buckets.remove(b);
                }
                self.rebuild_rows();
                return None;
            }
            RowKey::Group(id) if self.view == View::Home => {
                if self.expanded.contains(id) {
                    if self.layout() != LayoutClass::Wide {
                        self.overlay = Some(Overlay::Details);
                    }
                } else {
                    self.expanded.insert(id.clone());
                    self.rebuild_rows();
                }
            }
            RowKey::ReclaimAll => {
                self.begin_stop();
                return None;
            }
            RowKey::Past(_) => return None,
            _ => {
                if self.layout() != LayoutClass::Wide || self.view != View::Home {
                    self.overlay = Some(Overlay::Details);
                }
            }
        }
        let g = self.group_for_key(&row.key)?;
        Some(Effect::Selected {
            fingerprint: g.fingerprint.clone(),
            searched: self.filter.is_some(),
        })
    }

    fn collapse(&mut self) {
        if self.overlay.is_some() {
            self.overlay = None;
            return;
        }
        let Some(row) = self.selected_row().cloned() else {
            return;
        };
        match row.key {
            RowKey::Member(g, _) => {
                self.expanded.remove(&g);
                self.rebuild_rows();
                self.select_key(RowKey::Group(g));
            }
            RowKey::Group(g) if self.expanded.remove(&g) => self.rebuild_rows(),
            RowKey::Group(g) if self.pivot.is_some() => {
                if let Some(b) = self.bucket_of(&g).map(|b| b.key.clone()) {
                    self.open_buckets.remove(&b);
                    self.rebuild_rows();
                    self.select_key(RowKey::Bucket(b));
                }
            }
            RowKey::Bucket(b) if self.open_buckets.remove(&b) => self.rebuild_rows(),
            _ => {}
        }
    }

    fn compare_step(&mut self) {
        let Some(key) = self.selected_row().map(|r| match &r.key {
            RowKey::Member(g, _) | RowKey::Past(g) => RowKey::Group(g.clone()),
            k => k.clone(),
        }) else {
            return;
        };
        if key == RowKey::ReclaimAll {
            return;
        }
        match self.compare.take() {
            None => {
                self.compare = Some((key, None));
                self.status = Some("compare: select a second entity and press c".into());
            }
            Some((a, None)) if a != key => {
                self.compare = Some((a, Some(key)));
                self.status = None;
            }
            Some((a, None)) => {
                self.compare = Some((a, None));
                self.status = Some("compare: pick a different entity".into());
            }
            Some((_, Some(_))) => {
                self.compare = None;
            }
        }
    }

    /// " (u to undo)" with the bound key, or nothing when undo is unbound.
    fn undo_hint(&self) -> String {
        self.key_for("undo")
            .map(|k| format!(" ({k} to undo)"))
            .unwrap_or_default()
    }

    fn toggle_pin(&mut self) -> Option<Effect> {
        let id = self.selected_group()?.id.clone();
        self.set_pin(&id, None)
    }

    fn toggle_mute(&mut self) -> Option<Effect> {
        let id = self.selected_group()?.id.clone();
        self.set_mute(&id, None)
    }

    /// Pins (`Some(true)`), unpins (`Some(false)`) or toggles (`None`) the group `id` — by identity, so it
    /// works for an entity the current filter hides.
    fn set_pin(&mut self, id: &str, want: Option<bool>) -> Option<Effect> {
        let g = self.group(id)?;
        let fp = g.fingerprint.clone();
        let label = self.label(g);
        let was = self.pinned.contains(&fp);
        let on = want.unwrap_or(!was);
        if on == was {
            self.status = Some(format!(
                "{label} is {} — nothing changed",
                if was { "already pinned" } else { "not pinned" }
            ));
            return None;
        }
        if on {
            self.pinned.insert(fp.clone());
            self.entity_names.insert(fp.clone(), label.clone());
        } else {
            self.pinned.remove(&fp);
        }
        self.undo.push(Undo::Pin(fp.clone(), was));
        self.status = Some(format!(
            "{} {label}{}",
            if on { "pinned" } else { "unpinned" },
            self.undo_hint()
        ));
        self.build_chips();
        self.rank_home();
        self.rebuild_rows();
        Some(Effect::Pin {
            fingerprint: fp,
            pinned: on,
        })
    }

    /// Mutes, unmutes or toggles the group `id` (see [`App::set_pin`]).
    fn set_mute(&mut self, id: &str, want: Option<bool>) -> Option<Effect> {
        let g = self.group(id)?;
        let fp = g.fingerprint.clone();
        let label = self.label(g);
        let was = self.muted.contains(&fp);
        let on = want.unwrap_or(!was);
        if on == was {
            self.status = Some(format!(
                "{label} is {} — nothing changed",
                if was { "already muted" } else { "not muted" }
            ));
            return None;
        }
        if on {
            self.muted.insert(fp.clone());
        } else {
            self.muted.remove(&fp);
        }
        self.undo.push(Undo::Mute(fp.clone(), was));
        self.status = Some(if on {
            format!(
                "muted {label} for 30 days — ranked lower, never hidden{}",
                self.undo_hint()
            )
        } else {
            format!("unmuted {label}")
        });
        self.build_chips();
        self.rank_home();
        self.rebuild_rows();
        Some(Effect::Mute {
            fingerprint: fp,
            until_ms: on.then(|| self.now_ms() + MUTE_MS),
        })
    }

    fn undo_last(&mut self) -> Option<Effect> {
        let Some(u) = self.undo.pop() else {
            self.status = Some("nothing to undo (stops are never undoable — they always confirm)".into());
            return None;
        };
        let eff = match u {
            Undo::Pin(fp, was) => {
                if was {
                    self.pinned.insert(fp.clone());
                } else {
                    self.pinned.remove(&fp);
                }
                self.status = Some(format!(
                    "undone: {}",
                    if was { "pin restored" } else { "unpinned" }
                ));
                Effect::Pin {
                    fingerprint: fp,
                    pinned: was,
                }
            }
            Undo::Mute(fp, was) => {
                if was {
                    self.muted.insert(fp.clone());
                } else {
                    self.muted.remove(&fp);
                }
                self.status = Some(format!("undone: {}", if was { "muted again" } else { "unmuted" }));
                Effect::Mute {
                    fingerprint: fp,
                    until_ms: was.then(|| self.now_ms() + MUTE_MS),
                }
            }
            Undo::Rename(fp, old) => {
                match &old {
                    Some(a) => self.renames.insert(fp.clone(), a.clone()),
                    None => self.renames.remove(&fp),
                };
                self.status = Some("undone: rename".into());
                Effect::Rename {
                    fingerprint: fp,
                    alias: old,
                }
            }
            Undo::Less(fp) => {
                if let Some(n) = self.less.get_mut(&fp) {
                    *n = n.saturating_sub(1);
                    if *n == 0 {
                        self.less.remove(&fp);
                    }
                }
                self.status = Some("undone: show less".into());
                self.rank_home();
                self.rebuild_rows();
                // "Less" events are append-only in the profile; the in-session penalty is reverted.
                return None;
            }
        };
        self.build_chips();
        self.rank_home();
        self.rebuild_rows();
        Some(eff)
    }

    /// Checks the root process of a target against the protect rules (belt and braces over `plan_group`).
    fn protected_root(&self, t: &ActionTarget) -> Option<String> {
        let p = self.process(t.root)?;
        is_protected_process(p, &self.snapshot, &self.protect).then(|| format!("{} is protected", t.label))
    }

    fn plan_for(&self, g: &Group, kind: ActionKind) -> Result<ActionTarget, String> {
        let mut t = plan_group(g, kind, &self.protect).map_err(|r| r.to_string())?;
        if let Some(msg) = self.protected_root(&t) {
            return Err(msg);
        }
        t.label = self.label(g);
        Ok(t)
    }

    /// The model-server caveat for stopping `group_id`. Same rule as the adapters' stop guard (SPEC §10): say
    /// when a job runs, and when "idle" is only a CPU heuristic (a GPU-bound job can run with an idle CPU).
    fn server_warning(&self, group_id: &str) -> Option<&'static str> {
        let m = self
            .snapshot
            .model_servers
            .iter()
            .find(|m| m.group_id.as_deref() == Some(group_id))?;
        if m.busy.value == Some(true) {
            Some("A job is running.")
        } else if m.queue.value.unwrap_or(0) > 0 {
            Some("Requests are queued.")
        } else if matches!(
            m.kind,
            oomtop_core::ModelServerKind::Ollama | oomtop_core::ModelServerKind::LmStudio
        ) && m.status == oomtop_core::SourceStatus::Available
            && m.models.is_empty()
        {
            None
        } else if m.busy.quality != Quality::Exact {
            Some("Idle state not confirmed by the server.")
        } else {
            None
        }
    }

    /// Builds the confirmation for `origin` from the current snapshot. Used to open it and to re-validate
    /// it, so the prompt and the plan always come from the same data. `Err` is the reason nothing can be
    /// offered.
    fn build_confirm(&self, origin: ConfirmOrigin, row: Option<&RowKey>) -> Result<Confirm, String> {
        match origin {
            ConfirmOrigin::ReclaimAll => self.build_reclaim_all(),
            ConfirmOrigin::CleanRam(scope) => self.build_clean_ram(scope),
            ConfirmOrigin::CleanChecked => self.build_clean_checked(),
            ConfirmOrigin::DeleteSlimModel(idx) => self.build_delete_slim_model(idx),
            ConfirmOrigin::ShrinkVm(idx) => self.build_shrink_vm(idx),
            ConfirmOrigin::Stop => self.build_stop(row.ok_or("nothing selected")?),
            ConfirmOrigin::Suspend => self.build_suspend(row.ok_or("nothing selected")?),
        }
    }

    pub fn clean_ram_targets(
        &self,
        scope: oomtop_core::clean::CleanScope,
    ) -> (
        Vec<ActionTarget>,
        Vec<String>,
        oomtop_core::clean::RamCleanAnalysis,
    ) {
        let analysis = oomtop_core::clean::analyze_ram(&self.snapshot, &self.protect, scope);
        let mut targets = Vec::new();
        let mut refused = Vec::new();
        for item in &analysis.items {
            let Some(g) = self.group(&item.group_id) else {
                continue;
            };
            if !self.matches_filter_group(g) {
                continue;
            }
            let graceful = self
                .graceful
                .get(&g.id)
                .filter(|a| !a.is_empty())
                .map(|a| a.join("; "));
            let kind = if graceful.is_some() {
                ActionKind::Graceful
            } else {
                ActionKind::Terminate
            };
            match self.plan_for(g, kind) {
                Ok(mut t) => {
                    t.graceful = graceful;
                    t.expected_gain = Some(item.gain);
                    targets.push(t);
                }
                Err(e) => refused.push(e),
            }
        }
        (targets, refused, analysis)
    }

    pub fn clean_analyze_lines(&self, scope: oomtop_core::clean::CleanScope) -> Vec<String> {
        let (targets, _, analysis) = self.clean_ram_targets(scope);
        let f = &self.fmt;
        let tag = match scope {
            oomtop_core::clean::CleanScope::Safe => "safe sweep",
            oomtop_core::clean::CleanScope::Aggressive => "aggressive sweep",
        };
        if targets.is_empty() {
            return vec![
                format!("Smart Clean ({tag}): RAM is already clean — no orphans, abandoned servers or idle daemons."),
                "Run `oomtop clean` in a terminal to also scan and clean unwanted disk caches & partial model downloads.".into(),
            ];
        }
        let gain: u64 = targets.iter().filter_map(|t| t.expected_gain).sum();
        let mut lines = vec![format!(
            "Smart Clean ({tag}): ≈{} recoverable across {} process group{}",
            f.bytes(gain),
            targets.len(),
            if targets.len() == 1 { "" } else { "s" }
        )];
        for cat in &analysis.categories {
            lines.push(format!(
                "[{}] {} — {} · ≈{}",
                cat.category.as_str(),
                cat.title,
                cat.count,
                f.bytes(cat.gain)
            ));
            for it in analysis
                .items
                .iter()
                .filter(|i| i.category == cat.category && targets.iter().any(|t| t.group_id == i.group_id))
            {
                lines.push(format!(
                    "  • {} (≈{}) — {}",
                    it.label,
                    f.bytes(it.gain),
                    it.reason
                ));
            }
        }
        lines.push(
            "Run `:clean` to confirm & clean RAM now, or `oomtop clean` in your shell for RAM + Disk caches."
                .into(),
        );
        lines
    }

    fn build_clean_ram(&self, scope: oomtop_core::clean::CleanScope) -> Result<Confirm, String> {
        let (targets, refused, _) = self.clean_ram_targets(scope);
        if targets.is_empty() {
            return Err(if refused.is_empty() {
                "Smart Clean: RAM is already clean (run `oomtop clean` in a terminal for disk caches)".into()
            } else {
                refused.join("; ")
            });
        }
        let gain: u64 = targets.iter().filter_map(|t| t.expected_gain).sum();
        let mut names: Vec<&str> = targets
            .iter()
            .take(RECLAIM_NAMES)
            .map(|t| t.label.as_str())
            .collect();
        let more = targets.len().saturating_sub(RECLAIM_NAMES);
        let more_text = format!("+{more} more");
        if more > 0 {
            names.push(&more_text);
        }
        let question = format!(
            "Smart Clean {} RAM group{} ({}; ≈{} freed)?",
            targets.len(),
            if targets.len() == 1 { "" } else { "s" },
            names.join(", "),
            self.fmt.bytes(gain)
        );
        let warnings: Vec<String> = targets
            .iter()
            .filter_map(|t| {
                self.server_warning(&t.group_id)
                    .map(|w| format!("{}: {w}", t.label))
            })
            .collect();
        Ok(Confirm::new(
            ActionPlan {
                targets,
                ..Default::default()
            },
            question,
            &warnings.join(" "),
            self.selected_row().map(|r| r.key.clone()),
            ConfirmOrigin::CleanRam(scope),
        ))
    }

    fn begin_clean_ram(&mut self, scope: oomtop_core::clean::CleanScope) {
        self.set_view(View::Clean);
        let row = self.selected_row().map(|r| r.key.clone());
        match self.build_confirm(ConfirmOrigin::CleanRam(scope), row.as_ref()) {
            Ok(mut c) => {
                c.opened_ms = self.input_clock_ms;
                self.overlay = None;
                self.input = None;
                self.rename_target = None;
                self.palette.clear();
                self.pending_chord = None;
                self.confirm = Some(c);
            }
            Err(why) => self.status = Some(why),
        }
    }

    // -----------------------------------------------------------------------------------------------------
    // 9 Clean & 0 Tools Hub
    // -----------------------------------------------------------------------------------------------------

    /// Updates host toolkit state (Disk caches, VMs, Startup items, Slimmer, Flight Recorder, Reservations,
    /// Guard, Doctor) and refreshes rows when viewing `Clean` or `Tools`.
    pub fn set_toolkit_data(&mut self, data: crate::toolkit::ToolkitData) {
        self.toolkit_data = data;
        self.sync_clean_checks();
        if matches!(self.view, View::Clean | View::Tools) {
            self.rebuild_rows();
        }
    }

    /// Unified catalog of cleanable RAM groups, Disk cache buckets, and shrinkable VMs for `9 Clean`.
    pub fn clean_catalog(&self) -> Vec<CleanRowInfo> {
        let mut out = Vec::new();
        let (_, _, ram_analysis) = self.clean_ram_targets(self.clean_scope);
        for it in &ram_analysis.items {
            let safe_default = !matches!(
                it.category,
                oomtop_core::clean::RamCategory::StaleAgent
                    | oomtop_core::clean::RamCategory::DuplicateInstance
            );
            let badge = match it.category {
                oomtop_core::clean::RamCategory::Orphan => "RAM:orphan",
                oomtop_core::clean::RamCategory::BrokenProcess => "RAM:broken",
                oomtop_core::clean::RamCategory::Stopped => "RAM:frozen",
                oomtop_core::clean::RamCategory::AbandonedServer => "RAM:server",
                oomtop_core::clean::RamCategory::IdleModel => "RAM:model",
                oomtop_core::clean::RamCategory::IdleDaemon => "RAM:daemon",
                oomtop_core::clean::RamCategory::StaleAgent => "RAM:agent",
                oomtop_core::clean::RamCategory::DuplicateInstance => "RAM:dup",
            };
            out.push(CleanRowInfo {
                id: format!("ram:{}", it.group_id),
                area: "RAM",
                area_badge: badge.into(),
                label: it.label.clone(),
                bytes: it.gain,
                safe_default,
                reason: it.reason.clone(),
            });
        }
        for d in &self.toolkit_data.disk_items {
            if self.clean_scope == oomtop_core::clean::CleanScope::Safe && !d.safe_default {
                continue;
            }
            out.push(CleanRowInfo {
                id: format!("disk:{}", d.id),
                area: "DISK",
                area_badge: format!("DISK:{}", d.category),
                label: d.label.clone(),
                bytes: d.bytes,
                safe_default: d.safe_default,
                reason: format!("{} ({} files)", d.reason, d.files),
            });
        }
        for vm in &self.toolkit_data.vm_items {
            let gain = if vm.slack_bytes > 0 {
                vm.slack_bytes
            } else {
                vm.host_footprint
            };
            out.push(CleanRowInfo {
                id: format!("vm:{}", vm.action_id),
                area: "VM",
                area_badge: if vm.idle {
                    "VM:idle".into()
                } else {
                    "VM:active".into()
                },
                label: vm.label.clone(),
                bytes: gain,
                safe_default: false,
                reason: vm.reason.clone(),
            });
        }
        let (col, asc) = (&self.clean_sort.0, self.clean_sort.1);
        out.sort_by(|a, b| {
            let ord = match col.as_str() {
                "sel" => {
                    let ca = self.clean_checked.contains(&a.id);
                    let cb = self.clean_checked.contains(&b.id);
                    if asc {
                        ca.cmp(&cb)
                    } else {
                        cb.cmp(&ca)
                    }
                }
                "area" => cmp_nonempty_str(&a.area_badge, &b.area_badge, asc),
                "target" => cmp_nonempty_str(&a.label, &b.label, asc),
                "why" => cmp_nonempty_str(&a.reason, &b.reason, asc),
                _ => cmp_opt_ord(Some(a.bytes), Some(b.bytes), asc),
            };
            ord.then_with(|| a.id.cmp(&b.id))
        });
        out
    }

    fn group_state_sort_key(&self, g: &Group) -> Option<(u8, u64)> {
        if let Some(m) = self
            .snapshot
            .model_servers
            .iter()
            .find(|m| m.group_id.as_deref() == Some(g.id.as_str()))
        {
            if m.busy.value == Some(true) {
                return Some((0, 0));
            }
        }
        if g.root
            .and_then(|r| self.process(r))
            .is_some_and(|p| p.state == ProcState::Stopped)
        {
            return Some((1, 0));
        }
        if g.orphan {
            return Some((2, 0));
        }
        if g.idle {
            return Some((3, u64::MAX - g.idle_for_s.unwrap_or(0)));
        }
        None
    }

    fn group_tag_sort_key(&self, g: &Group) -> Option<&'static str> {
        if is_reclaim_candidate(g) {
            Some("reclaimable")
        } else if g.kind == GroupKind::Sandbox {
            Some("sandbox")
        } else if g.protected || g.kind == GroupKind::System {
            Some("protected")
        } else if g.is_self {
            Some("this")
        } else {
            None
        }
    }

    /// Returns `Some(ascending)` when `col_id` is currently the active sort column on `self.view`.
    pub fn active_sort_for_col(&self, col_id: &str) -> Option<bool> {
        match self.view {
            View::Home => (self.home_sort.col_id() == col_id).then_some(self.home_sort_asc),
            View::Processes => (self.proc_sort.col_id() == col_id).then_some(self.proc_sort_asc),
            View::Models => self
                .model_sort
                .as_ref()
                .filter(|(c, _)| c == col_id)
                .map(|(_, asc)| *asc),
            View::Sandboxes => self
                .sandbox_sort
                .as_ref()
                .filter(|(c, _)| c == col_id)
                .map(|(_, asc)| *asc),
            View::Network => self
                .net_sort
                .as_ref()
                .filter(|(c, _)| c == col_id)
                .map(|(_, asc)| *asc),
            View::Clean => (self.clean_sort.0 == col_id).then_some(self.clean_sort.1),
            _ => None,
        }
    }

    /// Clicks a column header on the active view: selects that column's typed sort (or flips asc/desc on repeat click).
    pub fn click_sort_column(&mut self, col_id: &str) {
        let dir_word = |asc: bool, ascii: bool| match (asc, ascii) {
            (true, true) => "ascending ^",
            (true, false) => "ascending ▲",
            (false, true) => "descending v",
            (false, false) => "descending ▼",
        };
        let ascii = self.ascii;
        match self.view {
            View::Home => {
                if let Some(hs) = HomeSort::parse(col_id) {
                    if self.home_sort == hs {
                        self.home_sort_asc = !self.home_sort_asc;
                    } else {
                        self.home_sort = hs;
                        self.home_sort_asc = hs.default_asc();
                    }
                    self.status = Some(format!(
                        "sorted by {} ({})",
                        hs.as_str(),
                        dir_word(self.home_sort_asc, ascii)
                    ));
                    self.rank_state = RankState::new();
                    self.rank_home();
                    self.rebuild_rows();
                }
            }
            View::Processes => {
                if let Some(ps) = ProcSort::parse(col_id) {
                    if self.proc_sort == ps {
                        self.proc_sort_asc = !self.proc_sort_asc;
                    } else {
                        self.proc_sort = ps;
                        self.proc_sort_asc = ps.default_asc();
                    }
                    self.status = Some(format!(
                        "sorted by {} ({})",
                        ps.as_str(),
                        dir_word(self.proc_sort_asc, ascii)
                    ));
                    self.rebuild_rows();
                }
            }
            View::Models => {
                let default_asc = matches!(col_id, "kind" | "endpoint" | "models" | "device" | "job");
                let next_asc = match &self.model_sort {
                    Some((cur, asc)) if cur == col_id => !*asc,
                    _ => default_asc,
                };
                self.model_sort = Some((col_id.to_string(), next_asc));
                self.status = Some(format!(
                    "sorted models by {col_id} ({})",
                    dir_word(next_asc, ascii)
                ));
                self.rebuild_rows();
            }
            View::Sandboxes => {
                let default_asc = matches!(col_id, "kind" | "runtime" | "label" | "started_by");
                let next_asc = match &self.sandbox_sort {
                    Some((cur, asc)) if cur == col_id => !*asc,
                    _ => default_asc,
                };
                self.sandbox_sort = Some((col_id.to_string(), next_asc));
                self.status = Some(format!(
                    "sorted sandboxes by {col_id} ({})",
                    dir_word(next_asc, ascii)
                ));
                self.rebuild_rows();
            }
            View::Network => {
                let default_asc = matches!(col_id, "port" | "proto" | "owner" | "scope" | "role");
                let next_asc = match &self.net_sort {
                    Some((cur, asc)) if cur == col_id => !*asc,
                    _ => default_asc,
                };
                self.net_sort = Some((col_id.to_string(), next_asc));
                self.status = Some(format!(
                    "sorted ports by {col_id} ({})",
                    dir_word(next_asc, ascii)
                ));
                self.rebuild_rows();
            }
            View::Clean => {
                let default_asc = matches!(col_id, "area" | "target" | "why");
                let next_asc = if self.clean_sort.0 == col_id {
                    !self.clean_sort.1
                } else {
                    default_asc
                };
                self.clean_sort = (col_id.to_string(), next_asc);
                self.status = Some(format!(
                    "sorted clean items by {col_id} ({})",
                    dir_word(next_asc, ascii)
                ));
                self.rebuild_rows();
            }
            _ => {}
        }
    }

    /// Auto-checks newly discovered `safe_default` items once without re-checking items the user unchecked.
    pub fn sync_clean_checks(&mut self) {
        let catalog = self.clean_catalog();
        let active_ids: HashSet<String> = catalog.iter().map(|c| c.id.clone()).collect();
        self.clean_checked.retain(|id| active_ids.contains(id));
        self.clean_seen.retain(|id| active_ids.contains(id));
        for c in catalog {
            if self.clean_seen.insert(c.id.clone()) && c.safe_default {
                self.clean_checked.insert(c.id);
            }
        }
    }

    /// `(checked_count, checked_ram_plus_vm_bytes, checked_disk_bytes)`.
    pub fn clean_checked_totals(&self, catalog: &[CleanRowInfo]) -> (usize, u64, u64) {
        let mut n = 0usize;
        let mut ram = 0u64;
        let mut disk = 0u64;
        for c in catalog {
            if self.clean_checked.contains(&c.id) {
                n += 1;
                if c.area == "DISK" {
                    disk = disk.saturating_add(c.bytes);
                } else {
                    ram = ram.saturating_add(c.bytes);
                }
            }
        }
        (n, ram, disk)
    }

    fn build_clean_checked_parts(&self) -> (ActionPlan, Vec<String>, Vec<String>) {
        let (all_ram, _, _) = self.clean_ram_targets(self.clean_scope);
        let targets: Vec<ActionTarget> = all_ram
            .into_iter()
            .filter(|t| self.clean_checked.contains(&format!("ram:{}", t.group_id)))
            .collect();
        let disk_ids: Vec<String> = self
            .toolkit_data
            .disk_items
            .iter()
            .filter(|d| self.clean_checked.contains(&format!("disk:{}", d.id)))
            .map(|d| d.id.clone())
            .collect();
        let vm_ids: Vec<String> = self
            .toolkit_data
            .vm_items
            .iter()
            .filter(|v| self.clean_checked.contains(&format!("vm:{}", v.action_id)))
            .map(|v| v.action_id.clone())
            .collect();
        (
            ActionPlan {
                targets,
                ..Default::default()
            },
            disk_ids,
            vm_ids,
        )
    }

    fn build_clean_checked(&self) -> Result<Confirm, String> {
        let catalog = self.clean_catalog();
        let (count, ram_bytes, disk_bytes) = self.clean_checked_totals(&catalog);
        if count == 0 {
            return Err("nothing checked — press space to check items or a to select safe defaults".into());
        }
        let (plan, disk_ids, vm_ids) = self.build_clean_checked_parts();
        if plan.targets.is_empty() && disk_ids.is_empty() && vm_ids.is_empty() {
            return Err("checked items are no longer present".into());
        }
        let mut parts = Vec::new();
        if !plan.targets.is_empty() {
            parts.push(format!(
                "{} RAM group{}",
                plan.targets.len(),
                if plan.targets.len() == 1 { "" } else { "s" }
            ));
        }
        if !disk_ids.is_empty() {
            parts.push(format!(
                "{} cache bucket{} ({})",
                disk_ids.len(),
                if disk_ids.len() == 1 { "" } else { "s" },
                self.fmt.bytes(disk_bytes)
            ));
        }
        if !vm_ids.is_empty() {
            parts.push(format!(
                "{} VM{}",
                vm_ids.len(),
                if vm_ids.len() == 1 { "" } else { "s" }
            ));
        }
        let ram_note = if ram_bytes > 0 {
            format!("; ≈{} RAM freed", self.fmt.bytes(ram_bytes))
        } else {
            String::new()
        };
        let question = format!("Smart Clean {}{}?", parts.join(" + "), ram_note);
        let warnings: Vec<String> = plan
            .targets
            .iter()
            .filter_map(|t| {
                self.server_warning(&t.group_id)
                    .map(|w| format!("{}: {w}", t.label))
            })
            .collect();
        Ok(Confirm::new(
            plan,
            question,
            &warnings.join(" "),
            self.selected_row().map(|r| r.key.clone()),
            ConfirmOrigin::CleanChecked,
        ))
    }

    fn build_delete_slim_model(&self, idx: usize) -> Result<Confirm, String> {
        let m = self
            .toolkit_data
            .slim_models
            .get(idx)
            .ok_or_else(|| "model no longer listed".to_string())?;
        if !m.safe_to_delete {
            return Err(format!(
                "refusing to delete '{}': only unloaded duplicate or cold models are deletable here",
                m.name
            ));
        }
        let question = format!(
            "Delete {} ({}, {}) from disk?",
            m.name,
            self.fmt.bytes(m.size),
            m.tag
        );
        Ok(Confirm::new(
            ActionPlan::default(),
            question,
            "",
            self.selected_row().map(|r| r.key.clone()),
            ConfirmOrigin::DeleteSlimModel(idx),
        ))
    }

    fn build_shrink_vm(&self, idx: usize) -> Result<Confirm, String> {
        let vm = self
            .toolkit_data
            .vm_items
            .get(idx)
            .ok_or_else(|| "VM no longer listed".to_string())?;
        let warn = if vm.running_containers > 0 {
            format!("stops {} running container(s).", vm.running_containers)
        } else {
            String::new()
        };
        let question = format!(
            "Stop {} (`{}`, ≈{} RAM)?",
            vm.label,
            vm.command_preview,
            self.fmt.bytes(vm.host_footprint.max(vm.slack_bytes))
        );
        Ok(Confirm::new(
            ActionPlan::default(),
            question,
            &warn,
            self.selected_row().map(|r| r.key.clone()),
            ConfirmOrigin::ShrinkVm(idx),
        ))
    }

    fn open_custom_confirm(&mut self, origin: ConfirmOrigin) {
        let row = self.selected_row().map(|r| r.key.clone());
        match self.build_confirm(origin, row.as_ref()) {
            Ok(mut c) => {
                c.opened_ms = self.input_clock_ms;
                self.overlay = None;
                self.input = None;
                self.rename_target = None;
                self.palette.clear();
                self.pending_chord = None;
                self.confirm = Some(c);
            }
            Err(why) => self.status = Some(why),
        }
    }

    fn clean_key(&mut self, key: &str) -> Option<Option<Effect>> {
        match key {
            "space" => {
                if let Some(RowKey::CleanItem(id)) = self.selected_row().map(|r| r.key.clone()) {
                    if !self.clean_checked.remove(&id) {
                        self.clean_checked.insert(id);
                    }
                }
                Some(None)
            }
            "a" => {
                let catalog = self.clean_catalog();
                if catalog.is_empty() {
                    self.status = Some("nothing to select".into());
                    return Some(None);
                }
                let has_safe = catalog.iter().any(|c| c.safe_default);
                let all_safe_checked = has_safe
                    && catalog
                        .iter()
                        .filter(|c| c.safe_default)
                        .all(|c| self.clean_checked.contains(&c.id));
                let all_checked = catalog.iter().all(|c| self.clean_checked.contains(&c.id));
                if all_checked {
                    self.clean_checked.clear();
                    self.status = Some("unchecked all items".into());
                } else if !all_safe_checked && has_safe {
                    for c in catalog.iter().filter(|c| c.safe_default) {
                        self.clean_checked.insert(c.id.clone());
                    }
                    let has_extra = catalog.iter().any(|c| !c.safe_default);
                    self.status = Some(if has_extra {
                        "checked all safe RAM & Disk items (press a again to include VMs/all)".into()
                    } else {
                        "checked all items".into()
                    });
                } else {
                    for c in catalog {
                        self.clean_checked.insert(c.id);
                    }
                    self.status = Some("checked all items (including VMs)".into());
                }
                Some(None)
            }
            "c" => {
                let catalog = self.clean_catalog();
                for c in catalog {
                    self.clean_checked.insert(c.id);
                }
                self.open_custom_confirm(ConfirmOrigin::CleanChecked);
                Some(None)
            }
            "A" => {
                self.clean_scope = match self.clean_scope {
                    oomtop_core::clean::CleanScope::Safe => oomtop_core::clean::CleanScope::Aggressive,
                    oomtop_core::clean::CleanScope::Aggressive => oomtop_core::clean::CleanScope::Safe,
                };
                self.rebuild_rows();
                let aggressive = self.clean_scope == oomtop_core::clean::CleanScope::Aggressive;
                self.status = Some(format!(
                    "Smart Clean scope: {}",
                    if aggressive { "aggressive" } else { "safe" }
                ));
                Some(Some(Effect::Toolkit(crate::toolkit::ToolkitCmd::Rescan {
                    aggressive,
                })))
            }
            "r" => {
                self.status = Some("rescanning RAM, disk caches & VMs…".into());
                Some(Some(Effect::Toolkit(crate::toolkit::ToolkitCmd::Rescan {
                    aggressive: self.clean_scope == oomtop_core::clean::CleanScope::Aggressive,
                })))
            }
            "enter" | "x" => {
                self.open_custom_confirm(ConfirmOrigin::CleanChecked);
                Some(None)
            }
            _ => None,
        }
    }

    pub fn open_tool(&mut self, kind: crate::toolkit::ToolKind) -> Option<Effect> {
        match kind {
            crate::toolkit::ToolKind::SmartClean => {
                self.set_view(View::Clean);
            }
            crate::toolkit::ToolKind::Ports => {
                self.set_view(View::Network);
                return None;
            }
            other => {
                if self.view != View::Tools {
                    self.set_view(View::Tools);
                }
                self.active_tool = Some(other);
                self.selected = 0;
                self.selected_key = None;
                self.list_offset.set(0);
                self.rebuild_rows();
            }
        }
        Some(Effect::Toolkit(crate::toolkit::ToolkitCmd::Rescan {
            aggressive: self.clean_scope == oomtop_core::clean::CleanScope::Aggressive,
        }))
    }

    fn tools_key(&mut self, key: &str) -> Option<Option<Effect>> {
        use crate::toolkit::{ToolKind, ToolkitCmd};
        match self.active_tool {
            None => match key {
                "enter" | "right" | "l" => {
                    if let Some(RowKey::ToolHub(kind)) = self.selected_row().map(|r| r.key.clone()) {
                        return Some(self.open_tool(kind));
                    }
                    Some(None)
                }
                "r" => {
                    self.status = Some("refreshing tools…".into());
                    Some(Some(Effect::Toolkit(ToolkitCmd::Rescan {
                        aggressive: self.clean_scope == oomtop_core::clean::CleanScope::Aggressive,
                    })))
                }
                _ => None,
            },
            Some(tool) => match key {
                "esc" | "backspace" | "left" | "h" => {
                    self.active_tool = None;
                    self.selected = ToolKind::ALL.iter().position(|t| *t == tool).unwrap_or(0);
                    self.selected_key = None;
                    self.list_offset.set(0);
                    self.rebuild_rows();
                    self.status = Some("returned to Tools hub".into());
                    Some(None)
                }
                "r" => {
                    self.status = Some("refreshing…".into());
                    Some(Some(Effect::Toolkit(ToolkitCmd::Rescan {
                        aggressive: self.clean_scope == oomtop_core::clean::CleanScope::Aggressive,
                    })))
                }
                "space" | "x" | "enter" if tool == ToolKind::Startup => {
                    if let Some(st) = self.toolkit_data.startup_items.get(self.selected) {
                        if !st.user_toggleable {
                            self.status = Some(
                                "system startup item cannot be modified without admin privileges".into(),
                            );
                            return Some(None);
                        }
                        return Some(Some(Effect::Toolkit(ToolkitCmd::ToggleStartup {
                            id: st.id.clone(),
                            enable: !st.enabled,
                        })));
                    }
                    Some(None)
                }
                "x" | "enter" if tool == ToolKind::ModelSlimmer => {
                    if self.selected < self.toolkit_data.slim_models.len() {
                        self.open_custom_confirm(ConfirmOrigin::DeleteSlimModel(self.selected));
                    }
                    Some(None)
                }
                "x" if tool == ToolKind::VmsAndBrowsers => {
                    if self.selected < self.toolkit_data.vm_items.len() {
                        self.open_custom_confirm(ConfirmOrigin::ShrinkVm(self.selected));
                    } else {
                        self.status = Some("select a VM row at the top to stop/shrink it".into());
                    }
                    Some(None)
                }
                "n" | "enter" if tool == ToolKind::Reservations => {
                    let bytes = 4 * oomtop_core::units::GIB;
                    Some(Some(Effect::Toolkit(ToolkitCmd::Reserve {
                        owner: "oomtop-tui".into(),
                        bytes,
                        gpu_bytes: if self.headroom.unified_memory { bytes } else { 0 },
                        ttl_s: 120,
                        note: "quick 4 GiB TUI lease".into(),
                    })))
                }
                "x" if tool == ToolKind::Reservations => {
                    if let Some(res) = self.toolkit_data.reservations.get(self.selected) {
                        return Some(Some(Effect::Toolkit(ToolkitCmd::ReleaseReservation {
                            key: res.id.clone(),
                        })));
                    }
                    Some(None)
                }
                "c" if tool == ToolKind::Reservations => {
                    Some(Some(Effect::Toolkit(ToolkitCmd::ReleaseReservation {
                        key: "all".into(),
                    })))
                }
                "space" | "enter" if tool == ToolKind::PressureGuard => {
                    let next = !self.toolkit_data.guard_enabled;
                    let auto = self.toolkit_data.guard_auto_unload;
                    self.toolkit_data.guard_enabled = next;
                    self.status = Some(format!("Pressure Guard {}", if next { "ON" } else { "OFF" }));
                    Some(Some(Effect::Toolkit(ToolkitCmd::SetGuard {
                        enabled: next,
                        auto_unload: auto,
                    })))
                }
                "a" if tool == ToolKind::PressureGuard => {
                    let next_auto = !self.toolkit_data.guard_auto_unload;
                    self.toolkit_data.guard_enabled = true;
                    self.toolkit_data.guard_auto_unload = next_auto;
                    self.status = Some(format!(
                        "Pressure Guard auto-unload idle models: {}",
                        if next_auto { "ON" } else { "OFF" }
                    ));
                    Some(Some(Effect::Toolkit(ToolkitCmd::SetGuard {
                        enabled: true,
                        auto_unload: next_auto,
                    })))
                }
                "enter" if tool == ToolKind::Stale => {
                    let stale_ids = self.stale_group_ids();
                    if let Some(gid) = stale_ids.get(self.selected).cloned() {
                        self.set_view(View::Home);
                        self.select_key(RowKey::Group(gid));
                    }
                    Some(None)
                }
                _ => None,
            },
        }
    }

    fn stale_group_ids(&self) -> Vec<String> {
        let mut groups: Vec<&Group> = self
            .snapshot
            .groups
            .iter()
            .filter(|g| !g.is_self && !g.protected && g.staleness.score > 0.0)
            .collect();
        groups.sort_by(|a, b| {
            b.staleness
                .stale
                .cmp(&a.staleness.stale)
                .then_with(|| {
                    b.staleness
                        .score
                        .partial_cmp(&a.staleness.score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| b.totals.footprint.value.cmp(&a.totals.footprint.value))
        });
        groups.into_iter().take(30).map(|g| g.id.clone()).collect()
    }

    pub fn tool_subtitle(&self, tool: crate::toolkit::ToolKind) -> String {
        use crate::toolkit::ToolKind;
        let f = &self.fmt;
        match tool {
            ToolKind::Startup => {
                let en = self
                    .toolkit_data
                    .startup_items
                    .iter()
                    .filter(|s| s.enabled)
                    .count();
                let ram: u64 = self
                    .toolkit_data
                    .startup_items
                    .iter()
                    .filter(|s| s.enabled)
                    .map(|s| s.live_bytes)
                    .sum();
                format!(
                    "{} startup items ({} enabled) · live RAM footprint ≈{}",
                    self.toolkit_data.startup_items.len(),
                    en,
                    f.bytes(ram)
                )
            }
            ToolKind::ModelSlimmer => format!(
                "{} models indexed · slim reclaimable ≈{} (duplicates + cold >30d)",
                self.toolkit_data.slim_models.len(),
                f.bytes(self.toolkit_data.slim_reclaimable)
            ),
            ToolKind::VmsAndBrowsers => {
                let apps = oomtop_core::browser::browser_breakdowns(&self.snapshot);
                let idle_tabs: u64 = apps.iter().map(|a| a.idle_renderer_bytes).sum();
                format!(
                    "{} shrinkable VMs · {} multi-process browser/Electron apps (idle tabs ≈{})",
                    self.toolkit_data.vm_items.len(),
                    apps.len(),
                    f.bytes(idle_tabs)
                )
            }
            ToolKind::FlightRecorder => self.toolkit_data.flight.summary.clone(),
            ToolKind::Reservations => {
                let sum: u64 = self.toolkit_data.reservations.iter().map(|r| r.bytes).sum();
                format!(
                    "{} active lease(s) reserving {} · use :reserve 8G for custom sizes",
                    self.toolkit_data.reservations.len(),
                    f.bytes(sum)
                )
            }
            ToolKind::PressureGuard => format!(
                "Watchdog: {} · Gentle idle model auto-unload: {}{}",
                if self.toolkit_data.guard_enabled {
                    "ON"
                } else {
                    "OFF"
                },
                if self.toolkit_data.guard_auto_unload {
                    "ON"
                } else {
                    "OFF"
                },
                self.toolkit_data
                    .guard_last_alert
                    .as_ref()
                    .map(|a| format!(" · last alert: {a}"))
                    .unwrap_or_default()
            ),
            ToolKind::Stale => format!(
                "{} ended-session cohorts · {} duplicate sets",
                self.snapshot.cohorts.len(),
                self.snapshot.duplicates.len()
            ),
            ToolKind::Doctor => format!(
                "{} · {} processes · {} groups",
                oomtop_core::machine::display_name(&self.snapshot.host),
                self.snapshot.processes.len(),
                self.snapshot.groups.len()
            ),
            ToolKind::SmartClean | ToolKind::Ports => String::new(),
        }
    }

    /// Structured display rows `(badge, badge_token, title, right_metric, detail)` for an open `ToolKind`.
    pub fn tool_display_rows(
        &self,
        tool: crate::toolkit::ToolKind,
    ) -> Vec<(String, &'static str, String, String, String)> {
        use crate::toolkit::ToolKind;
        let f = &self.fmt;
        let mut out = Vec::new();
        match tool {
            ToolKind::Startup => {
                for st in &self.toolkit_data.startup_items {
                    let badge = if st.enabled { "[ON] " } else { "[OFF]" }.to_string();
                    let tok = if st.broken_target {
                        "state.warn"
                    } else if st.enabled {
                        "state.ok"
                    } else {
                        "ui.muted"
                    };
                    let right = if st.live_bytes > 0 {
                        f.bytes(st.live_bytes)
                    } else {
                        "-".into()
                    };
                    let mut notes = vec![
                        if st.user_scope { "user" } else { "system" }.to_string(),
                        st.kind_title.clone(),
                    ];
                    if st.keep_alive {
                        notes.push("keep-alive".into());
                    }
                    if st.broken_target {
                        notes.push("BROKEN BINARY".into());
                    }
                    if let Some(d) = st.duty_pct {
                        notes.push(format!("duty {d:.1}%"));
                    }
                    out.push((badge, tok, st.label.clone(), right, notes.join(" · ")));
                }
            }
            ToolKind::ModelSlimmer => {
                for m in &self.toolkit_data.slim_models {
                    let tok = if m.loaded {
                        "state.info"
                    } else if m.safe_to_delete {
                        "state.warn"
                    } else {
                        "state.ok"
                    };
                    out.push((
                        m.tag.clone(),
                        tok,
                        m.name.clone(),
                        f.bytes(m.size),
                        format!("{} · {}", m.format, m.fit_summary),
                    ));
                }
            }
            ToolKind::VmsAndBrowsers => {
                for vm in &self.toolkit_data.vm_items {
                    let badge = if vm.idle { "[VM:IDLE]" } else { "[VM:BUSY]" }.to_string();
                    let tok = if vm.idle { "state.warn" } else { "kind.sandbox" };
                    out.push((
                        badge,
                        tok,
                        vm.label.clone(),
                        f.bytes(vm.host_footprint.max(vm.slack_bytes)),
                        vm.reason.clone(),
                    ));
                }
                for app in oomtop_core::browser::browser_breakdowns(&self.snapshot) {
                    let roles: Vec<String> = app
                        .roles
                        .iter()
                        .take(4)
                        .map(|r| format!("{} {} ({})", r.role, f.bytes(r.bytes), r.processes))
                        .collect();
                    let idle_note = if app.idle_renderer_count > 0 {
                        format!(
                            " · {} idle tabs ({})",
                            app.idle_renderer_count,
                            f.bytes(app.idle_renderer_bytes)
                        )
                    } else {
                        String::new()
                    };
                    out.push((
                        "[APP]".into(),
                        "kind.app",
                        format!("{} ({} procs)", app.label, app.process_count),
                        f.bytes(app.total_bytes),
                        format!("{}{idle_note}", roles.join(", ")),
                    ));
                }
            }
            ToolKind::FlightRecorder => {
                for k in &self.toolkit_data.flight.recent_kills {
                    let who = k.victim_name.as_deref().unwrap_or("unknown");
                    out.push((
                        "[OOM KILL]".into(),
                        "state.warn",
                        format!("{:?} killed {}", k.killer, who),
                        k.victim_pid.map(|p| format!("pid {p}")).unwrap_or_default(),
                        k.source.clone(),
                    ));
                }
                for c in &self.toolkit_data.flight.culprits {
                    let badge = if c.vanished {
                        "[VANISHED]"
                    } else if c.growth_bytes > 0 {
                        "[SPIKE]"
                    } else {
                        "[PEAK]"
                    }
                    .to_string();
                    let tok = if c.vanished || c.growth_bytes > 0 {
                        "state.warn"
                    } else {
                        "ui.muted"
                    };
                    let detail = if c.growth_bytes > 0 {
                        format!(
                            "[{}] grew +{} from {}",
                            c.kind.alias(),
                            f.bytes(c.growth_bytes as u64),
                            f.bytes(c.start_bytes)
                        )
                    } else {
                        format!("[{}] steady peak consumer", c.kind.alias())
                    };
                    out.push((badge, tok, c.label.clone(), f.bytes(c.peak_bytes), detail));
                }
            }
            ToolKind::Reservations => {
                let now = self.snapshot.taken_at_ms;
                for r in &self.toolkit_data.reservations {
                    let left_s = r.expires_ms.saturating_sub(now).div_ceil(1000);
                    out.push((
                        "[LEASE]".into(),
                        "state.info",
                        format!("{} ({})", r.owner, r.id),
                        f.bytes(r.bytes.max(r.gpu_bytes)),
                        format!("{left_s}s left · {}", r.note),
                    ));
                }
                if out.is_empty() {
                    out.push((
                        "[READY]".into(),
                        "state.ok",
                        "Press n (or enter) to reserve 4 GiB, or :reserve 12G".into(),
                        "-".into(),
                        "Prevents parallel coding agents from colliding into OOM".into(),
                    ));
                }
            }
            ToolKind::PressureGuard => {
                out.push((
                    if self.toolkit_data.guard_enabled {
                        "[ON]".into()
                    } else {
                        "[OFF]".into()
                    },
                    if self.toolkit_data.guard_enabled {
                        "state.ok"
                    } else {
                        "ui.muted"
                    },
                    "Desktop Memory Pressure Notifications".into(),
                    "space".into(),
                    "Alerts when OOM ETA <= 3m or Critical pressure hits".into(),
                ));
                out.push((
                    if self.toolkit_data.guard_auto_unload {
                        "[ON]".into()
                    } else {
                        "[OFF]".into()
                    },
                    if self.toolkit_data.guard_auto_unload {
                        "state.ok"
                    } else {
                        "ui.muted"
                    },
                    "Gentle Idle Model Auto-Unload on Critical Pressure".into(),
                    "a".into(),
                    "Unloads idle Ollama / LM Studio weights via API (never kills processes)".into(),
                ));
            }
            ToolKind::Stale => {
                for gid in self.stale_group_ids() {
                    if let Some(g) = self.group(&gid) {
                        let badge = if g.staleness.stale {
                            format!("[STALE {:.0}%]", g.staleness.score * 100.0)
                        } else {
                            format!("[{:.0}%]", g.staleness.score * 100.0)
                        };
                        let tok = if g.staleness.stale {
                            "state.warn"
                        } else {
                            "ui.muted"
                        };
                        let ev: Vec<&str> = g
                            .staleness
                            .evidence
                            .iter()
                            .take(2)
                            .map(|e| e.sentence.as_str())
                            .collect();
                        out.push((
                            badge,
                            tok,
                            self.label(g),
                            f.opt_bytes(g.totals.footprint.value),
                            ev.join(" · "),
                        ));
                    }
                }
            }
            ToolKind::Doctor => {
                for (name, st) in &self.snapshot.source_status {
                    let (badge, tok, detail) = match st {
                        oomtop_core::SourceStatus::Available => {
                            ("[OK]".into(), "state.ok", "available".into())
                        }
                        oomtop_core::SourceStatus::Partial(why) => {
                            ("[PARTIAL]".into(), "state.warn", why.clone())
                        }
                        oomtop_core::SourceStatus::Unavailable(why) => {
                            ("[UNAVAIL]".into(), "ui.muted", why.clone())
                        }
                    };
                    out.push((badge, tok, name.clone(), String::new(), detail));
                }
                for line in &self.toolkit_data.doctor_lines {
                    out.push((
                        "[INFO]".into(),
                        "ui.accent",
                        line.clone(),
                        String::new(),
                        String::new(),
                    ));
                }
            }
            ToolKind::SmartClean | ToolKind::Ports => {}
        }
        out
    }

    fn build_reclaim_all(&self) -> Result<Confirm, String> {
        let (targets, refused) = self.reclaim_all_targets();
        if targets.is_empty() {
            return Err(if refused.is_empty() {
                "nothing to reclaim".into()
            } else {
                refused.join("; ")
            });
        }
        let gain: u64 = targets.iter().filter_map(|t| t.expected_gain).sum();
        let mut names: Vec<&str> = targets
            .iter()
            .take(RECLAIM_NAMES)
            .map(|t| t.label.as_str())
            .collect();
        let more = targets.len().saturating_sub(RECLAIM_NAMES);
        let more_text = format!("+{more} more");
        if more > 0 {
            names.push(&more_text);
        }
        let has_graceful = targets.iter().any(|t| t.kind == ActionKind::Graceful);
        let question = if has_graceful {
            format!(
                "Reclaim {} group{} ({}; ≈{} freed)?",
                targets.len(),
                if targets.len() == 1 { "" } else { "s" },
                names.join(", "),
                self.fmt.bytes(gain)
            )
        } else {
            format!(
                "Stop {} group{} ({}; ≈{} freed) with SIGTERM?",
                targets.len(),
                if targets.len() == 1 { "" } else { "s" },
                names.join(", "),
                self.fmt.bytes(gain)
            )
        };
        // every model server in the list gets the caveat the single stop shows, with its name
        let warnings: Vec<String> = targets
            .iter()
            .filter_map(|t| {
                self.server_warning(&t.group_id)
                    .map(|w| format!("{}: {w}", t.label))
            })
            .collect();
        Ok(Confirm::new(
            ActionPlan {
                targets,
                ..Default::default()
            },
            question,
            &warnings.join(" "),
            Some(RowKey::ReclaimAll),
            ConfirmOrigin::ReclaimAll,
        ))
    }

    fn build_stop(&self, key: &RowKey) -> Result<Confirm, String> {
        let f = &self.fmt;
        let Some(g) = self.group_for_key(key) else {
            return Err("this row has no group to act on".into());
        };
        let label = self.label(g);
        let one = |t: ActionTarget, question: String, warn: &str| {
            Confirm::new(
                ActionPlan {
                    targets: vec![t],
                    ..Default::default()
                },
                question,
                warn,
                Some(key.clone()),
                ConfirmOrigin::Stop,
            )
        };
        // Stop on a target that ignored SIGTERM → SIGKILL offer (second explicit confirmation).
        let pending_term = self
            .pending
            .iter()
            .find(|p| Some(p.target.root) == g.root && p.target.kind == ActionKind::Terminate);
        if let Some(p) = pending_term.filter(|p| self.process(p.target.root).is_some()) {
            // "Ignored SIGTERM" needs evidence: a sample taken after the signal still shows the process.
            if self.now_ms() <= p.sent_ms {
                return Err(format!(
                    "{label}: SIGTERM sent — waiting for the next sample before SIGKILL can be offered"
                ));
            }
            let mut t = p.target.clone();
            t.kind = ActionKind::Kill;
            let secs = self.now_ms().saturating_sub(p.sent_ms) / 1000;
            let question = format!(
                "{label} ignored SIGTERM ({secs}s ago). Force kill with SIGKILL (≈{} freed, no cleanup)?",
                f.opt_bytes(t.expected_gain)
            );
            return Ok(one(t, question, ""));
        }
        let had_graceful = self
            .pending
            .iter()
            .any(|p| Some(p.target.root) == g.root && p.target.kind == ActionKind::Graceful);
        if !had_graceful {
            if let Some(acts) = self.graceful.get(&g.id).filter(|a| !a.is_empty()) {
                let mut t = self
                    .plan_for(g, ActionKind::Graceful)
                    .map_err(|e| format!("can't stop: {e}"))?;
                let desc = acts.join("; ");
                t.graceful = Some(desc.clone());
                let gain = match t.expected_gain {
                    Some(b) => format!("≈{} freed", f.bytes(b)),
                    None => "gain unknown".into(),
                };
                let warn = self.server_warning(&g.id).unwrap_or("");
                return Ok(one(t, format!("Unload {label} ({desc}; {gain})?"), warn));
            }
        }
        let t = self
            .plan_for(g, ActionKind::Terminate)
            .map_err(|e| format!("can't stop: {e}"))?;
        let helper = matches!(key, RowKey::Member(_, id) | RowKey::Proc(id) if *id != t.root);
        let scope = if helper {
            format!(
                " — acts on the group root ({} process{})",
                g.totals.process_count,
                if g.totals.process_count == 1 { "" } else { "es" }
            )
        } else if g.totals.process_count > 1 {
            format!(", {} processes", g.totals.process_count)
        } else {
            String::new()
        };
        let gain = match t.expected_gain {
            Some(b) => format!("≈{} freed", f.bytes(b)),
            None => "gain unknown".into(),
        };
        let warn = self.server_warning(&g.id).unwrap_or("");
        Ok(one(t, format!("Stop {label} (SIGTERM, {gain}{scope})?"), warn))
    }

    fn build_suspend(&self, key: &RowKey) -> Result<Confirm, String> {
        if *key == RowKey::ReclaimAll {
            return Err("suspend frees no memory, so it is never part of reclaim".into());
        }
        let Some(g) = self.group_for_key(key) else {
            return Err("this row has no group to act on".into());
        };
        let label = self.label(g);
        let stopped = g
            .root
            .and_then(|r| self.process(r))
            .map(|p| p.state == ProcState::Stopped)
            .unwrap_or(false);
        let kind = if stopped {
            ActionKind::Resume
        } else {
            ActionKind::Suspend
        };
        let t = self
            .plan_for(g, kind)
            .map_err(|e| format!("can't suspend: {e}"))?;
        let (question, warn) = if stopped {
            (format!("Resume {label} (SIGCONT)?"), "")
        } else {
            // Suspend's gain is CPU (and heat), never memory: name it so the confirmation shows what it buys.
            let cpu = g
                .totals
                .cpu_pct
                .value
                .map(|c| format!("≈{} CPU", self.fmt.cpu(c)))
                .unwrap_or_else(|| "CPU n/a".into());
            (
                format!("Suspend {label} (SIGSTOP, {cpu} relief)?"),
                "CPU/thermal relief only — frees no memory.",
            )
        };
        Ok(Confirm::new(
            ActionPlan {
                targets: vec![t],
                ..Default::default()
            },
            question,
            warn,
            Some(key.clone()),
            ConfirmOrigin::Suspend,
        ))
    }

    /// Opens a confirmation. It is the only modal while it is up: any half-typed input line is closed, so
    /// the prompt can never sit hidden behind another line that also takes keys.
    fn open_confirm(&mut self, origin: ConfirmOrigin) {
        let Some(key) = self.selected_row().map(|r| r.key.clone()) else {
            self.status = Some("nothing selected".into());
            return;
        };
        let origin = if key == RowKey::ReclaimAll && origin == ConfirmOrigin::Stop {
            ConfirmOrigin::ReclaimAll
        } else {
            origin
        };
        match self.build_confirm(origin, Some(&key)) {
            Ok(mut c) => {
                c.opened_ms = self.input_clock_ms;
                self.input = None;
                self.rename_target = None;
                self.palette.clear();
                self.pending_chord = None;
                self.confirm = Some(c);
            }
            Err(why) => self.status = Some(why),
        }
    }

    fn begin_stop(&mut self) {
        self.open_confirm(ConfirmOrigin::Stop);
    }

    /// Targets of "reclaim all" (the Reclaim view's first row and the headline key): every reclaim candidate
    /// that matches the filter, minus the calling agent's session, planned against the protect rules. The row,
    /// the view summary and the confirmation all use this list, so what is shown is what is sent.
    pub fn reclaim_all_targets(&self) -> (Vec<ActionTarget>, Vec<String>) {
        let mut targets = Vec::new();
        let mut refused = Vec::new();
        for c in reclaim_candidates(&self.snapshot) {
            if self.protect.caller_group.as_deref() == Some(c.group_id.as_str()) {
                continue;
            }
            let Some(g) = self.group(&c.group_id) else {
                continue;
            };
            if !self.matches_filter_group(g) {
                continue;
            }
            let server_busy = self.snapshot.model_servers.iter().any(|m| {
                m.group_id.as_deref() == Some(g.id.as_str())
                    && (m.busy.value == Some(true) || m.queue.value.unwrap_or(0) > 0)
            });
            if server_busy {
                refused.push(format!("{}: a job is running or queued", self.label(g)));
                continue;
            }
            let graceful = self
                .graceful
                .get(&g.id)
                .filter(|a| !a.is_empty())
                .map(|a| a.join("; "));
            let kind = if graceful.is_some() {
                ActionKind::Graceful
            } else {
                ActionKind::Terminate
            };
            match self.plan_for(g, kind) {
                Ok(mut t) => {
                    t.graceful = graceful;
                    // The candidate's gain is the one can_fit and the headline use.
                    t.expected_gain = t.expected_gain.or(Some(c.gain));
                    targets.push(t)
                }
                Err(e) => refused.push(e),
            }
        }
        (targets, refused)
    }

    fn begin_suspend(&mut self) {
        self.open_confirm(ConfirmOrigin::Suspend);
    }

    /// Records the actuator's outcomes: status line + follow-up for SIGTERM (kill offer, measured gain).
    pub fn on_outcomes(&mut self, outcomes: &[ActionOutcome]) {
        // The signal goes out now, but the snapshot clock stopped at the last sample: add the time since it
        // arrived, so "ignored SIGTERM (Ns ago)" and the force-kill hint count from the signal, not from a
        // sample taken up to one refresh earlier.
        let lag = match (self.input_clock_ms, self.snapshot_clock_ms) {
            (Some(now), Some(at)) => now.saturating_sub(at).min(MAX_SNAPSHOT_LAG_MS),
            _ => 0,
        };
        let now = self.now_ms() + lag;
        let avail = self.headroom.available_now.value;
        let mut msgs = Vec::new();
        for o in outcomes {
            msgs.push(format!("{}: {}", o.target.label, o.message));
            if o.ok
                && matches!(
                    o.target.kind,
                    ActionKind::Graceful | ActionKind::Terminate | ActionKind::Kill
                )
            {
                self.pending.retain(|p| p.target.root != o.target.root);
                self.pending.push(Pending {
                    target: o.target.clone(),
                    sent_ms: now,
                    available_before: avail,
                    nagged: false,
                });
            }
        }
        if !msgs.is_empty() {
            self.status = Some(msgs.join("; "));
        }
    }

    // -----------------------------------------------------------------------------------------------------
    // Settings & personalization inputs from the loop
    // -----------------------------------------------------------------------------------------------------

    pub fn show_settings(&mut self, model: SettingsModel) {
        self.settings = Some(SettingsState::new(model));
        self.overlay = None;
        // one modal at a time: the settings screen takes every key
        self.confirm = None;
        self.input = None;
        self.rename_target = None;
        self.palette.clear();
    }

    /// Loads personalization state (from `oomtop-state`): frecency → affinity, pins, mutes, renames.
    pub fn set_profile(
        &mut self,
        frecency: HashMap<String, f64>,
        entities: &[oomtop_state::EntityRecord],
        past_queries: Vec<String>,
    ) {
        self.affinity = frecency
            .iter()
            .map(|(k, v)| (k.clone(), oomtop_core::ranking::affinity_from_frecency(*v)))
            .filter(|(_, a)| *a > 0.0)
            .collect();
        self.frecency = frecency;
        let now = self.now_ms();
        for e in entities {
            self.entity_names
                .insert(e.fingerprint.clone(), e.display_name.clone());
            if e.first_seen_ms > 0 {
                self.profile_first_seen
                    .insert(e.fingerprint.clone(), e.first_seen_ms);
            }
            if e.pinned {
                self.pinned.insert(e.fingerprint.clone());
            }
            if e.muted_until_ms.map(|u| u > now).unwrap_or(false) {
                self.muted.insert(e.fingerprint.clone());
            }
            if let Some(a) = &e.alias {
                self.renames.insert(e.fingerprint.clone(), a.clone());
            }
        }
        self.past_queries = past_queries;
        self.build_chips();
        self.rank_home();
        self.rebuild_rows();
    }

    // -----------------------------------------------------------------------------------------------------
    // Mouse
    // -----------------------------------------------------------------------------------------------------

    pub fn on_mouse(&mut self, m: MouseInput) -> Option<Effect> {
        if m.kind == MouseKind::Down && self.tabs_focus {
            self.tabs_focus = false;
            self.status = None;
        }
        // A pending confirmation only accepts `y` from the keyboard: a click cancels it (like any other key)
        // and scrolling is ignored, so the row it names never slides away under the prompt.
        if self.confirm.is_some() {
            if m.kind == MouseKind::Down {
                self.confirm = None;
                self.status = Some("cancelled — nothing was sent".into());
            }
            return None;
        }
        // An open input line (filter, command, palette, rename) or a settings edit buffer owns the session
        // until it is submitted or cancelled: the mouse cannot start an action, change the selection the
        // text will be applied to, or open a second modal behind it.
        if self.input.is_some() || self.settings.as_ref().is_some_and(|s| s.editing.is_some()) {
            return None;
        }
        let regions = self.regions.borrow().clone();
        // The wheel scrolls what is under the pointer: the details pane has its own position, like a
        // split pane. The details overlay covers the body, so it takes the wheel wherever it turns.
        let wheel = match m.kind {
            MouseKind::ScrollUp => Some(-3),
            MouseKind::ScrollDown => Some(3),
            _ => None,
        };
        if let Some(step) = wheel.filter(|_| self.settings.is_none()) {
            let over_pane =
                self.overlay.is_none() && regions.details.is_some_and(|r| contains(r, m.col, m.row));
            if over_pane || self.overlay == Some(Overlay::Details) {
                self.scroll_details(step);
                return None;
            }
        }
        match m.kind {
            MouseKind::ScrollUp => {
                if let Some(st) = self.settings.as_mut() {
                    st.move_by(-3);
                } else if self.overlay == Some(Overlay::Help) {
                    self.scroll_help(-3);
                } else {
                    self.move_sel(-3);
                }
                None
            }
            MouseKind::ScrollDown => {
                if let Some(st) = self.settings.as_mut() {
                    st.move_by(3);
                } else if self.overlay == Some(Overlay::Help) {
                    self.scroll_help(3);
                } else {
                    self.move_sel(3);
                }
                None
            }
            MouseKind::Drag => {
                if let Some(r) = regions.timeline.filter(|r| r.width > 1) {
                    if self.view == View::Timeline && m.col >= r.x {
                        let frac = (m.col - r.x) as f64 / (r.width - 1) as f64;
                        self.timeline.scrub_to_fraction(frac);
                        self.rebuild_rows();
                    }
                }
                None
            }
            MouseKind::Down => {
                if self.settings.is_some() {
                    if let Some(i) = regions.settings_index(m.col, m.row) {
                        if let Some(st) = self.settings.as_mut() {
                            if i < st.model.rows.len() {
                                if st.selected == i {
                                    return st.cycle(1).map(Effect::Settings);
                                }
                                st.selected = i;
                            }
                        }
                    }
                    return None;
                }
                // An overlay covers the list and the bars: a click closes it (like a key would) and does
                // nothing else, so it can never start an action on something the overlay hides.
                if self.overlay.is_some() {
                    self.overlay = None;
                    self.help_scroll = 0;
                    self.last_click = None;
                    return None;
                }
                if let Some(t) = regions.hit(m.col, m.row).cloned() {
                    self.last_click = None;
                    return match t {
                        HitTarget::View(v) => {
                            self.set_view(v);
                            None
                        }
                        HitTarget::WhySlow => {
                            self.overlay = Some(Overlay::WhySlow);
                            None
                        }
                        HitTarget::Help => self.on_action("help"),
                        HitTarget::Action(a) => self.on_action(&a),
                        HitTarget::SortColumn(col) => {
                            self.click_sort_column(&col);
                            None
                        }
                        HitTarget::Chip(id) => {
                            if self.view != View::Home {
                                self.set_view(View::Home);
                            }
                            self.select_key(RowKey::Group(id.clone()));
                            let fp = self.group(&id).map(|g| g.fingerprint.clone())?;
                            Some(Effect::Selected {
                                fingerprint: fp,
                                searched: false,
                            })
                        }
                    };
                }
                if self.view == View::Map {
                    let hit = self.map_nav.borrow().as_ref().and_then(|n| {
                        let t = n.layout.hit(m.col, m.row)?;
                        let first = *n.layout.tiles.get(t)?.items.first()?;
                        n.keys.get(first).cloned()
                    });
                    if let Some(k) = hit {
                        let was = self.selected_row().map(|r| r.key == k).unwrap_or(false);
                        self.select_key(k);
                        if was {
                            return self.map_zoom_in();
                        }
                        return None;
                    }
                }
                if self.view == View::Network {
                    let cell = self.net_matrix.borrow().as_ref().and_then(|ml| {
                        let (r, c) = ml.hit(m.col, m.row)?;
                        let r = *ml.rows.get(r)?.members.first()?;
                        let c = *ml.cols.get(c)?.members.first()?;
                        Some((r, c))
                    });
                    if let Some(sel) = cell {
                        self.net_focus = NetFocus::Matrix;
                        self.matrix_sel = Some(sel);
                        self.status = self.matrix_sentence();
                        return None;
                    }
                }
                if self.view == View::Timeline {
                    if let Some(r) = regions
                        .timeline
                        .filter(|r| crate::layout::contains(*r, m.col, m.row) && r.width > 1)
                    {
                        let frac = (m.col - r.x) as f64 / (r.width - 1) as f64;
                        self.timeline.scrub_to_fraction(frac);
                        self.rebuild_rows();
                        return None;
                    }
                }
                if let Some(i) = regions.list_index(m.col, m.row) {
                    if i >= self.rows.len() {
                        return None;
                    }
                    let double = self
                        .last_click
                        .map(|(t, c, r)| {
                            m.at_ms.saturating_sub(t) <= DOUBLE_CLICK_MS
                                && r == m.row
                                && c.abs_diff(m.col) <= 2
                        })
                        .unwrap_or(false);
                    self.last_click = Some((m.at_ms, m.col, m.row));
                    let was_selected = self.selected == i;
                    self.select(i);
                    if let Some(RowKey::CleanItem(id)) = self.rows.get(i).map(|r| r.key.clone()) {
                        if m.col < 8 || was_selected {
                            if !self.clean_checked.remove(&id) {
                                self.clean_checked.insert(id);
                            }
                            return None;
                        }
                    }
                    if double {
                        self.last_click = None;
                        self.overlay = Some(Overlay::Details);
                        return None;
                    }
                    if was_selected {
                        return self.expand();
                    }
                }
                None
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::fixtures;

    pub(crate) fn fixture() -> Snapshot {
        fixtures::motivating()
    }

    pub(crate) fn app_with(s: Snapshot) -> App {
        let mut app = App::new(&Config::default());
        app.set_protect(fixtures::protect());
        let h = fixtures::history_for(&s, 30);
        app.update(s, &h);
        app
    }

    fn km() -> Keymap {
        oomtop_config::keymap::preset("default").unwrap()
    }

    fn press(app: &mut App, keys: &[&str]) -> Vec<Effect> {
        let k = km();
        keys.iter().filter_map(|key| app.on_key(key, &k)).collect()
    }

    fn select_group(app: &mut App, id: &str) {
        let i = app
            .rows
            .iter()
            .position(|r| r.key == RowKey::Group(id.into()))
            .unwrap();
        app.select(i);
    }

    fn wheel(app: &mut App, kind: MouseKind, col: u16, row: u16) {
        app.on_mouse(MouseInput {
            kind,
            col,
            row,
            at_ms: 1_000,
        });
    }

    /// The wheel scrolls what is under the pointer: over the details pane it moves the details and leaves
    /// the list alone; over the list it moves the list. Another row's details start at the top.
    #[test]
    fn wheel_over_details_pane_scrolls_only_the_details() {
        let mut app = app_with(fixture());
        app.regions.borrow_mut().list = Some((Rect::new(0, 10, 200, 20), 0));
        app.regions.borrow_mut().details = Some(Rect::new(0, 33, 200, 7));
        app.details_max_scroll.set(5);
        let sel = app.selected;
        wheel(&mut app, MouseKind::ScrollDown, 40, 35);
        assert_eq!(app.selected, sel, "the list did not move");
        assert_eq!(app.details_offset(), 3);
        wheel(&mut app, MouseKind::ScrollDown, 40, 35);
        assert_eq!(app.details_offset(), 5, "never past the last line");
        wheel(&mut app, MouseKind::ScrollUp, 40, 35);
        assert_eq!(app.details_offset(), 2);

        wheel(&mut app, MouseKind::ScrollDown, 40, 12);
        assert_eq!(
            app.selected,
            sel + 3,
            "over the list the wheel moves the selection"
        );
        assert_eq!(app.details_offset(), 0, "another row's details start at the top");
    }

    /// J / K scroll the details from the keyboard; the overlay scrolls with pager keys instead of moving
    /// the selection behind it, and esc still closes it.
    #[test]
    fn details_scroll_keys_and_pager_overlay() {
        let mut app = app_with(fixture());
        app.details_max_scroll.set(4);
        let sel = app.selected;
        press(&mut app, &["J", "J", "K"]);
        assert_eq!(app.details_offset(), 1);
        assert_eq!(app.selected, sel);

        app.overlay = Some(Overlay::Details);
        press(&mut app, &["j", "j", "space"]);
        assert_eq!(app.selected, sel, "j scrolls the overlay, not the list");
        assert_eq!(app.details_offset(), 4);
        press(&mut app, &["g"]);
        assert_eq!(app.details_offset(), 0);
        press(&mut app, &["G"]);
        assert_eq!(app.details_offset(), 4);
        wheel(&mut app, MouseKind::ScrollUp, 0, 0);
        assert_eq!(app.details_offset(), 1, "the wheel scrolls the overlay anywhere");
        press(&mut app, &["esc"]);
        assert_eq!(app.overlay, None);
    }

    /// Help pages like less: space / ctrl-d / ctrl-u / g / G move, any other key closes.
    #[test]
    fn help_scrolls_with_pager_keys() {
        let mut app = app_with(fixture());
        app.help_max_scroll.set(30);
        press(&mut app, &["?", "space"]);
        assert_eq!(app.help_scroll, 10);
        press(&mut app, &["ctrl-u"]);
        assert_eq!(app.help_scroll, 5);
        press(&mut app, &["G"]);
        assert_eq!(app.help_scroll, 30);
        press(&mut app, &["home"]);
        assert_eq!(app.help_scroll, 0);
        assert_eq!(app.overlay, Some(Overlay::Help));
        press(&mut app, &["x"]);
        assert_eq!(app.overlay, None, "any other key closes, and starts nothing");
        assert!(app.confirm.is_none());
    }

    /// `.` hides system groups and protected processes from Home, Map and Processes (saved to the config),
    /// says how many and how much; a filter or a pin still shows them; `.` again brings them back.
    #[test]
    fn dot_hides_system_and_protected_groups() {
        let mut app = app_with(fixture());
        let sys = |app: &App| {
            app.rows
                .iter()
                .filter_map(|r| match &r.key {
                    RowKey::Group(id) => app.group(id),
                    _ => None,
                })
                .filter(|g| g.kind == GroupKind::System || g.protected)
                .count()
        };
        assert!(sys(&app) > 0, "the fixture lists system groups");
        let before = app.rows.len();
        let eff = press(&mut app, &["."]);
        assert_eq!(
            eff,
            vec![Effect::SaveSetting {
                key: "general.show_system".into(),
                value: "false".into()
            }]
        );
        assert_eq!(sys(&app), 0);
        assert!(app.rows.len() < before);
        let (n, b) = app.hidden_system();
        assert!(n > 0 && b > 0);
        assert!(
            app.status.as_deref().unwrap().contains("hid "),
            "{:?}",
            app.status
        );
        // Processes: their processes go too
        press(&mut app, &["2"]);
        assert!(app.rows.iter().all(|r| match &r.key {
            RowKey::Proc(pid) => !app
                .snapshot
                .group_of(*pid)
                .is_some_and(|g| g.kind == GroupKind::System || g.protected),
            _ => true,
        }));
        // an explicit filter shows what it matches
        press(&mut app, &["1"]);
        app.set_filter(Some("kind:system".into()));
        assert!(!app.rows.is_empty(), "kind:system must not come back empty");
        app.set_filter(None);
        assert_eq!(sys(&app), 0);
        // back
        let eff = press(&mut app, &["."]);
        assert!(matches!(&eff[..], [Effect::SaveSetting { value, .. }] if value == "true"));
        assert_eq!(app.rows.len(), before);
        assert_eq!(app.hidden_system(), (0, 0));
    }

    /// Up from the first row gives the tab row the keyboard: left/right switch views there (wrapping), down,
    /// enter or esc return to the list, any other key leaves it and does its usual job.
    #[test]
    fn up_from_the_top_row_moves_into_the_tabs() {
        let mut app = app_with(fixture());
        press(&mut app, &["down", "up"]);
        assert!(!app.tabs_focus, "up inside the list moves the selection");
        assert_eq!(app.selected, 0);
        press(&mut app, &["up"]);
        assert!(app.tabs_focus);
        assert!(app.status.as_deref().unwrap_or("").contains("switch views"));
        press(&mut app, &["right"]);
        assert_eq!(app.view, View::Processes);
        assert!(app.tabs_focus, "the tab row keeps the keyboard");
        press(&mut app, &["left", "left"]);
        assert_eq!(app.view, View::Tools, "wraps around");
        press(&mut app, &["l", "h"]);
        assert_eq!(app.view, View::Tools);
        press(&mut app, &["down"]);
        assert!(!app.tabs_focus);
        assert_eq!(app.view, View::Tools);
        press(&mut app, &["down"]);
        assert!(!app.tabs_focus);
        // any other key leaves the tabs and works as usual
        press(&mut app, &["1", "up", "up", "?"]);
        assert!(!app.tabs_focus);
        assert_eq!(app.overlay, Some(Overlay::Help));
        press(&mut app, &["esc"]);
        // left/right in the list keep collapsing and expanding rows
        press(&mut app, &["right"]);
        assert_eq!(app.view, View::Home);
    }

    /// `esc` is a back button: it closes what is open first, then returns to the previous view with the row
    /// that was selected there, and never cycles between two views.
    #[test]
    fn esc_goes_back_like_a_browser() {
        let mut app = app_with(fixture());
        assert!(!app.can_go_back());
        press(&mut app, &["down", "down"]);
        let home_sel = app.selected_row().map(|r| r.key.clone());
        press(&mut app, &["5", "8"]);
        assert_eq!(app.view, View::Network);
        // something open on screen closes first, the view stays
        press(&mut app, &["?"]);
        assert!(app.overlay.is_some());
        press(&mut app, &["esc"]);
        assert!(app.overlay.is_none());
        assert_eq!(app.view, View::Network);
        press(&mut app, &["esc"]);
        assert_eq!(app.view, View::Reclaim);
        assert!(app.status.as_deref().unwrap().contains("back to Reclaim"));
        press(&mut app, &["esc"]);
        assert_eq!(app.view, View::Home);
        assert_eq!(
            app.selected_row().map(|r| r.key.clone()),
            home_sel,
            "the row selected before"
        );
        press(&mut app, &["esc"]);
        assert_eq!(app.view, View::Home, "nothing further back: stay");
        // revisiting a view trims the trail: Home → 2 → 3 → 2, then back goes to Home, not to 3
        press(&mut app, &["2", "3", "2", "esc"]);
        assert_eq!(app.view, View::Home);
        assert!(!app.can_go_back());
    }

    #[test]
    fn first_sample_is_pressure_mode_with_headline() {
        let app = app_with(fixture());
        assert_eq!(app.mode, Mode::Pressure);
        assert!(
            app.headline.text.starts_with("Tight on memory"),
            "{}",
            app.headline.text
        );
        assert_eq!(app.headline.action_key, Some('r'));
        assert!(!app.rows.is_empty());
    }

    #[test]
    fn headline_action_is_a_keymap_action() {
        // Default preset: `r` runs the headline's action and the hint says [r].
        let mut app = app_with(fixture());
        app.set_keymap(&km());
        assert_eq!(app.key_for("headline-action").as_deref(), Some("r"));
        press(&mut app, &["r"]);
        assert!(app.confirm.is_some(), "r opens the reclaim confirmation");
        // A user who binds `r` to refresh gets refresh, and the hint follows the rebinding.
        let (binds, errs) = oomtop_config::keymap::parse_keymap_file(
            "[global]\n\"r\" = \"refresh\"\n\"R\" = \"headline-action\"\n",
            std::path::Path::new("keymap.toml"),
        );
        assert!(errs.is_empty(), "{errs:?}");
        let mut user = km();
        user.apply_user(&binds);
        let mut app = app_with(fixture());
        app.set_keymap(&user);
        assert_eq!(app.key_for("headline-action").as_deref(), Some("R"));
        assert_eq!(app.on_key("r", &user), Some(Effect::Refresh));
        assert!(app.confirm.is_none());
    }

    #[test]
    fn stop_needs_confirmation_and_names_target_and_gain() {
        let mut app = app_with(fixture());
        select_group(&mut app, "daemon:gradle");
        assert!(press(&mut app, &["x"]).is_empty());
        let c = app.confirm.clone().unwrap();
        assert!(
            c.prompt.starts_with("Stop GradleDaemon 9.8 (SIGTERM, ≈"),
            "{}",
            c.prompt
        );
        assert!(c.prompt.contains("freed"));
        assert_eq!(press(&mut app, &["n"]), vec![]);
        assert!(app.confirm.is_none());
        assert_eq!(app.status.as_deref(), Some("cancelled — nothing was sent"));
        let eff = press(&mut app, &["x", "y"]);
        match &eff[..] {
            [Effect::Execute(p)] => {
                assert!(p.confirmed && !p.confirmed_kill);
                assert_eq!(p.targets[0].kind, ActionKind::Terminate);
                assert_eq!(p.targets[0].root.pid, 5100);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn sigkill_only_on_second_confirmation_after_sigterm() {
        let mut app = app_with(fixture());
        select_group(&mut app, "daemon:gradle");
        let eff = press(&mut app, &["x", "y"]);
        let Effect::Execute(plan) = &eff[0] else { panic!() };
        app.on_outcomes(&[ActionOutcome {
            target: plan.targets[0].clone(),
            ok: true,
            message: "sent SIGTERM".into(),
            measured_gain: None,
        }]);
        // Still alive 6 s later → hint, then x offers SIGKILL.
        let mut s = fixture();
        s.taken_at_ms += 6_000;
        app.update(s, &History::default());
        assert!(app
            .status
            .as_deref()
            .unwrap()
            .contains("press x again to force kill"));
        select_group(&mut app, "daemon:gradle");
        press(&mut app, &["x"]);
        assert!(app.confirm.as_ref().unwrap().prompt.contains("SIGKILL"));
        let eff = press(&mut app, &["y"]);
        match &eff[..] {
            [Effect::Execute(p)] => {
                assert!(p.confirmed && p.confirmed_kill);
                assert_eq!(p.targets[0].kind, ActionKind::Kill);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn reverify_identity_before_release() {
        let mut app = app_with(fixture());
        select_group(&mut app, "daemon:gradle");
        press(&mut app, &["x"]);
        // pid reused: same pid, different start time.
        let mut s = fixture();
        s.taken_at_ms += 2000;
        for p in s.processes.iter_mut() {
            if p.id.pid == 5100 {
                p.id.start_time += 1;
            }
        }
        for g in s.groups.iter_mut() {
            for m in g.members.iter_mut() {
                if m.id.pid == 5100 {
                    m.id.start_time += 1;
                }
            }
            if g.root.map(|r| r.pid) == Some(5100) {
                g.root = Some(ProcId::new(5100, g.root.unwrap().start_time + 1));
            }
        }
        app.update(s, &History::default());
        assert!(app.confirm.is_some(), "confirmation survives a refresh");
        assert_eq!(press(&mut app, &["y"]), vec![]);
        assert!(app.status.as_deref().unwrap().contains("nothing was sent"));
    }

    #[test]
    fn protected_self_and_system_are_refused() {
        let mut app = app_with(fixture());
        app.set_filter(Some("WindowServer or oomtop".into()));
        for id in ["system:windowserver", "self:oomtop"] {
            select_group(&mut app, id);
            press(&mut app, &["x"]);
            assert!(app.confirm.is_none(), "{id}");
            assert!(
                app.status.as_deref().unwrap().starts_with("can't stop"),
                "{:?}",
                app.status
            );
        }
    }

    #[test]
    fn suspend_is_relief_only_and_resume_when_stopped() {
        let mut app = app_with(fixture());
        select_group(&mut app, "model:sd-server");
        press(&mut app, &["z"]);
        let c = app.confirm.clone().unwrap();
        assert!(c.prompt.contains("frees no memory"));
        assert_eq!(c.plan.targets[0].expected_gain, None);
        press(&mut app, &["esc"]);
        let mut s = fixture();
        s.taken_at_ms += 2000;
        for p in s.processes.iter_mut() {
            if p.id.pid == 4242 {
                p.state = ProcState::Stopped;
            }
        }
        app.update(s, &History::default());
        select_group(&mut app, "model:sd-server");
        press(&mut app, &["z"]);
        assert!(app.confirm.as_ref().unwrap().prompt.starts_with("Resume"));
    }

    #[test]
    fn headline_key_reclaims_all_with_one_confirmation() {
        let mut app = app_with(fixture());
        press(&mut app, &["r"]);
        assert_eq!(app.view, View::Reclaim);
        let c = app.confirm.clone().unwrap();
        assert!(c.prompt.starts_with("Stop 3 groups"), "{}", c.prompt);
        let eff = press(&mut app, &["y"]);
        let [Effect::Execute(p)] = &eff[..] else {
            panic!("{eff:?}")
        };
        let pids: Vec<u32> = p.targets.iter().map(|t| t.root.pid).collect();
        assert!(
            pids.contains(&5100) && pids.contains(&5200) && pids.contains(&6100),
            "{pids:?}"
        );
    }

    #[test]
    fn views_filter_and_keys() {
        let mut app = app_with(fixture());
        press(
            &mut app,
            &["/", "k", "i", "n", "d", ":", "d", "a", "e", "m", "o", "n"],
        );
        assert_eq!(app.rows.len(), 2, "live filter while typing");
        let eff = press(&mut app, &["enter"]);
        assert_eq!(eff, vec![Effect::Query("kind:daemon".into())]);
        assert_eq!(app.filter.as_deref(), Some("kind:daemon"));
        press(&mut app, &["esc"]);
        assert!(app.filter.is_none());
        press(&mut app, &["5"]);
        assert_eq!(app.view, View::Reclaim);
        assert_eq!(app.rows[0].key, RowKey::ReclaimAll);
        press(&mut app, &["tab"]);
        assert_eq!(app.view, View::Timeline);
        press(&mut app, &["2"]);
        assert_eq!(app.view, View::Processes);
        assert_eq!(app.rows.len(), app.snapshot.processes.len());
        press(&mut app, &["1", "G"]);
        assert_eq!(app.selected, app.rows.len() - 1);
        press(&mut app, &["g", "j", "j", "k"]);
        assert_eq!(app.selected, 1);
        assert_eq!(press(&mut app, &["q"]), vec![Effect::Quit]);
    }

    #[test]
    fn invalid_filter_keeps_previous() {
        let mut app = app_with(fixture());
        app.set_filter(Some("kind:daemon".into()));
        press(&mut app, &["/", "ctrl-u", "m", "e", "m", ">"]);
        assert!(app.filter_error.is_some());
        press(&mut app, &["enter"]);
        assert_eq!(app.filter.as_deref(), Some("kind:daemon"));
        assert!(app
            .status
            .as_deref()
            .unwrap()
            .contains("kept the previous filter"));
    }

    #[test]
    fn typing_cl_selects_your_claude_code_not_clang() {
        let mut app = app_with(fixture());
        let mut f = HashMap::new();
        f.insert("fp-claude-code".to_string(), 6.0);
        app.set_profile(f, &[], vec![]);
        press(&mut app, &["/", "c", "l", "enter"]);
        let g = app.selected_group().unwrap();
        assert_eq!(g.label, "Claude Code", "selected {}", g.id);
    }

    #[test]
    fn typing_cl_cold_start_prefers_the_detected_agent_over_clang() {
        // No history at all (UX §5.4 cold start): the detected Claude Code session outranks `clang`.
        let mut app = app_with(fixture());
        press(&mut app, &["/", "c", "l", "enter"]);
        let g = app.selected_group().unwrap();
        assert_eq!(g.kind, GroupKind::AgentSession, "selected {} ({})", g.id, g.label);
    }

    #[test]
    fn expand_nests_members_and_collapse_returns() {
        let mut app = app_with(fixture());
        app.area = Rect::new(0, 0, 160, 50);
        select_group(&mut app, "app:google-chrome");
        let eff = press(&mut app, &["enter"]);
        assert!(matches!(&eff[..], [Effect::Selected { fingerprint, .. }] if fingerprint == "fp-chrome"));
        let n = app
            .rows
            .iter()
            .filter(|r| matches!(&r.key, RowKey::Member(g, _) if g == "app:google-chrome"))
            .count();
        assert_eq!(n, 14);
        press(&mut app, &["j", "j"]);
        assert!(matches!(app.selected_row().unwrap().key, RowKey::Member(..)));
        // x on a helper acts on the group root.
        press(&mut app, &["x"]);
        let c = app.confirm.clone().unwrap();
        assert_eq!(c.plan.targets[0].root.pid, 800);
        assert!(c.prompt.contains("acts on the group root"), "{}", c.prompt);
        press(&mut app, &["n", "h"]);
        assert_eq!(
            app.selected_row().unwrap().key,
            RowKey::Group("app:google-chrome".into())
        );
        assert!(!app.rows.iter().any(|r| matches!(r.key, RowKey::Member(..))));
    }

    #[test]
    fn pin_mute_rename_undo() {
        let mut app = app_with(fixture());
        select_group(&mut app, "app:google-chrome");
        let eff = press(&mut app, &["p"]);
        assert_eq!(
            eff,
            vec![Effect::Pin {
                fingerprint: "fp-chrome".into(),
                pinned: true
            }]
        );
        assert!(app.chips.iter().any(|c| c.fingerprint == "fp-chrome" && c.pinned));
        let eff = press(&mut app, &["u"]);
        assert_eq!(
            eff,
            vec![Effect::Pin {
                fingerprint: "fp-chrome".into(),
                pinned: false
            }]
        );
        select_group(&mut app, "app:google-chrome");
        let eff = press(&mut app, &["m"]);
        assert!(matches!(
            &eff[..],
            [Effect::Mute {
                until_ms: Some(_),
                ..
            }]
        ));
        assert!(app.muted.contains("fp-chrome"));
        press(&mut app, &["u"]);
        assert!(!app.muted.contains("fp-chrome"));
        select_group(&mut app, "app:google-chrome");
        press(&mut app, &["n", "ctrl-u", "b", "r", "o", "w", "s", "e", "r"]);
        let eff = press(&mut app, &["enter"]);
        assert_eq!(
            eff,
            vec![Effect::Rename {
                fingerprint: "fp-chrome".into(),
                alias: Some("browser".into())
            }]
        );
        assert_eq!(app.label(app.group("app:google-chrome").unwrap()), "browser");
        // renames are usable in queries
        app.set_filter(Some("name:browser".into()));
        assert_eq!(app.rows.len(), 1);
        app.set_filter(None);
        press(&mut app, &["u"]);
        assert_eq!(
            app.label(app.group("app:google-chrome").unwrap()),
            "Google Chrome"
        );
        let eff = press(&mut app, &["-"]);
        assert!(matches!(&eff[..], [Effect::Less { .. }]));
        press(&mut app, &["u", "u"]);
        assert!(app.status.as_deref().unwrap().starts_with("nothing to undo"));
    }

    #[test]
    fn overlays_focus_compare_mode_pin() {
        let mut app = app_with(fixture());
        press(&mut app, &["?"]);
        assert_eq!(app.overlay, Some(Overlay::Help));
        press(&mut app, &["j", "esc"]);
        assert_eq!(app.overlay, None);
        select_group(&mut app, "daemon:gradle");
        press(&mut app, &["i"]);
        assert_eq!(app.overlay, Some(Overlay::WhyRank));
        let why = app.why_lines();
        assert!(why[0].contains("GradleDaemon"), "{why:?}");
        assert!(why.iter().any(|l| l.contains("could free")), "{why:?}");
        press(&mut app, &["i"]);
        press(&mut app, &["w"]);
        assert_eq!(app.focus, Some(RowKey::Group("daemon:gradle".into())));
        assert_eq!(app.key_context(), "details");
        press(&mut app, &["w"]);
        assert!(app.focus.is_none());
        press(&mut app, &["c"]);
        select_group(&mut app, "daemon:kotlin");
        press(&mut app, &["c"]);
        assert_eq!(
            app.compare,
            Some((
                RowKey::Group("daemon:gradle".into()),
                Some(RowKey::Group("daemon:kotlin".into()))
            ))
        );
        press(&mut app, &["esc"]);
        assert!(app.compare.is_none());
        press(&mut app, &["M"]);
        assert!(app.modes.is_pinned());
        press(&mut app, &["M"]);
        assert!(!app.modes.is_pinned());
        assert_eq!(press(&mut app, &[","]), vec![Effect::OpenSettings]);
    }

    #[test]
    fn command_bar_and_palette() {
        let mut app = app_with(fixture());
        press(&mut app, &[":"]);
        for c in "headroom 13G".chars() {
            press(&mut app, &[&c.to_string()]);
        }
        press(&mut app, &["enter"]);
        match &app.overlay {
            Some(Overlay::Answer(_, lines)) => {
                assert!(lines.iter().any(|l| l.starts_with("13.0G: ")), "{lines:?}")
            }
            other => panic!("{other:?}"),
        }
        press(&mut app, &["esc"]);
        press(&mut app, &[":", "w", "h", "y", "enter"]);
        assert_eq!(app.overlay, Some(Overlay::WhySlow));
        press(&mut app, &["esc", ":"]);
        for c in "mode throttle".chars() {
            press(&mut app, &[&c.to_string()]);
        }
        press(&mut app, &["enter"]);
        assert_eq!(app.mode, Mode::Throttle);
        assert!(app.modes.is_pinned());
        press(&mut app, &["ctrl-k"]);
        assert!(matches!(app.input, Some(Input::Palette(_))));
        for c in "gpu hogs".chars() {
            press(&mut app, &[&c.to_string()]);
        }
        assert_eq!(app.palette[0].label, "Rank by GPU memory");
        press(&mut app, &["enter"]);
        assert_eq!(
            app.home_sort,
            HomeSort::Gpu,
            "GPU ranking sorts by GPU memory, not footprint"
        );
        press(&mut app, &["ctrl-k", "m", "o", "d", "e", "l", "s", "enter"]);
        assert_eq!(app.view, View::Models);
    }

    #[test]
    fn timeline_scrub() {
        let mut app = app_with(fixture());
        for i in 1..5u64 {
            let mut s = fixture();
            s.taken_at_ms += i * 2000;
            app.update(s, &History::default());
        }
        press(&mut app, &["6"]);
        assert_eq!(app.timeline.len(), 5);
        press(&mut app, &["h", "h"]);
        assert_eq!(app.timeline.scrub, Some(2));
        assert!(matches!(app.rows[0].key, RowKey::Past(_)));
        press(&mut app, &["g"]);
        assert_eq!(app.timeline.scrub, Some(0));
        press(&mut app, &["G"]);
        assert_eq!(app.timeline.scrub, None);
    }

    #[test]
    fn htop_preset_k_stops() {
        let mut app = app_with(fixture());
        select_group(&mut app, "daemon:gradle");
        let km = oomtop_config::keymap::preset("htop").unwrap();
        app.on_key("k", &km);
        assert!(app.confirm.is_some());
        app.on_key("n", &km);
        app.on_key("F9", &km);
        assert!(app.confirm.is_some());
    }

    #[test]
    fn stable_rows_under_cursor() {
        let mut app = app_with(fixture());
        select_group(&mut app, "app:claude");
        let before = app.selected;
        // Claude app suddenly balloons; the selected row must not move.
        for i in 1..4u64 {
            let mut s = fixture();
            s.taken_at_ms += i * 2000;
            for g in s.groups.iter_mut() {
                if g.id == "app:claude" {
                    g.totals.footprint = oomtop_core::Measured::exact(12 << 30, "t");
                }
            }
            app.update(s, &History::default());
            assert_eq!(app.selected, before, "refresh {i}");
            assert_eq!(
                app.selected_row().unwrap().key,
                RowKey::Group("app:claude".into())
            );
        }
    }

    #[test]
    fn mouse_select_expand_double_click() {
        let mut app = app_with(fixture());
        app.regions.borrow_mut().list = Some((Rect::new(0, 10, 100, 10), 0));
        app.on_mouse(MouseInput {
            kind: MouseKind::Down,
            col: 5,
            row: 12,
            at_ms: 1000,
        });
        assert_eq!(app.selected, 2);
        app.on_mouse(MouseInput {
            kind: MouseKind::Down,
            col: 5,
            row: 12,
            at_ms: 1200,
        });
        assert_eq!(app.overlay, Some(Overlay::Details));
        app.overlay = None;
        app.on_mouse(MouseInput {
            kind: MouseKind::ScrollDown,
            col: 5,
            row: 12,
            at_ms: 5000,
        });
        assert_eq!(app.selected, 5);
        app.regions
            .borrow_mut()
            .hits
            .push((Rect::new(0, 30, 10, 1), HitTarget::View(View::Models)));
        app.on_mouse(MouseInput {
            kind: MouseKind::Down,
            col: 3,
            row: 30,
            at_ms: 9000,
        });
        assert_eq!(app.view, View::Models);
    }

    #[test]
    fn your_things_cold_start_and_affinity() {
        let app = app_with(fixture());
        let labels: Vec<&str> = app.chips.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            ["sd-server · qwen-image-studio", "Claude Code"],
            "cold-start priors"
        );
        assert_eq!(app.chips[1].count, 4);
        let mut app = app_with(fixture());
        let mut f = HashMap::new();
        f.insert("fp-chrome".to_string(), 9.0);
        app.set_profile(
            f,
            &[oomtop_state::EntityRecord {
                fingerprint: "fp-gone".into(),
                display_name: "ollama".into(),
                pinned: true,
                ..Default::default()
            }],
            vec!["kind:daemon".into()],
        );
        let labels: Vec<&str> = app.chips.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels[0], "ollama", "pinned first (not running, dimmed)");
        assert!(!app.chips[0].running);
        assert_eq!(labels[1], "Google Chrome");
    }

    /// "Ignored SIGTERM" needs a sample taken after the signal: x right after y does not offer SIGKILL.
    #[test]
    fn sigkill_is_not_offered_before_a_fresh_sample() {
        let mut app = app_with(fixture());
        select_group(&mut app, "daemon:gradle");
        let eff = press(&mut app, &["x", "y"]);
        let Effect::Execute(plan) = &eff[0] else { panic!() };
        app.on_outcomes(&[ActionOutcome {
            target: plan.targets[0].clone(),
            ok: true,
            message: "sent SIGTERM".into(),
            measured_gain: None,
        }]);
        press(&mut app, &["x"]);
        assert!(app.confirm.is_none(), "no SIGKILL offer on the same sample");
        assert!(
            app.status
                .as_deref()
                .unwrap()
                .contains("waiting for the next sample"),
            "{:?}",
            app.status
        );
        let mut s = fixture();
        s.taken_at_ms += 2_000;
        app.update(s, &History::default());
        select_group(&mut app, "daemon:gradle");
        press(&mut app, &["x"]);
        assert!(app.confirm.as_ref().unwrap().prompt.contains("SIGKILL"));
    }

    /// A click while a confirmation is pending cancels it (nothing sent); scrolling does not move the row away.
    #[test]
    fn mouse_cancels_a_pending_confirmation() {
        let mut app = app_with(fixture());
        select_group(&mut app, "daemon:gradle");
        press(&mut app, &["x"]);
        let sel = app.selected;
        let scroll = MouseInput {
            kind: MouseKind::ScrollDown,
            col: 5,
            row: 20,
            at_ms: 1,
        };
        assert_eq!(app.on_mouse(scroll), None);
        assert_eq!(app.selected, sel, "scroll ignored while confirming");
        assert!(app.confirm.is_some());
        let click = MouseInput {
            kind: MouseKind::Down,
            col: 5,
            row: 20,
            at_ms: 2,
        };
        assert_eq!(app.on_mouse(click), None);
        assert!(app.confirm.is_none());
        assert_eq!(app.status.as_deref(), Some("cancelled — nothing was sent"));
        assert!(press(&mut app, &["y"]).is_empty(), "a later y sends nothing");
    }

    #[test]
    fn suspend_confirmation_names_the_cpu_relief() {
        let mut app = app_with(fixture());
        select_group(&mut app, "model:sd-server");
        press(&mut app, &["z"]);
        let p = app.confirm.clone().unwrap().prompt;
        assert!(p.starts_with("Suspend sd-server"), "{p}");
        assert!(p.contains("% CPU relief"), "{p}");
        assert!(p.contains("frees no memory"), "{p}");
    }

    /// The Reclaim-all row, the view summary and the confirmation use one target list: the calling agent's
    /// session and filtered-out groups are never in it.
    #[test]
    fn reclaim_all_targets_match_the_confirmation() {
        let mut app = app_with(fixture());
        let (all, _) = app.reclaim_all_targets();
        assert_eq!(all.len(), 3);
        let caller = all[0].group_id.clone();
        let mut ctx = fixtures::protect();
        ctx.caller_group = Some(caller.clone());
        app.set_protect(ctx);
        let (t, _) = app.reclaim_all_targets();
        assert_eq!(t.len(), 2);
        assert!(t.iter().all(|x| x.group_id != caller));
        press(&mut app, &["r"]);
        let c = app.confirm.clone().unwrap();
        assert_eq!(c.plan.targets, t, "what is shown is what is sent");
        assert!(c.prompt.starts_with("Stop 2 groups"), "{}", c.prompt);
        press(&mut app, &["n"]);
        app.set_filter(Some("kind:daemon".into()));
        let (t, _) = app.reclaim_all_targets();
        assert!(t.iter().all(|x| x.group_id.starts_with("daemon:")), "{t:?}");
    }

    #[test]
    fn key_hints_follow_the_keymap() {
        let mut app = app_with(fixture());
        assert_eq!(
            app.key_for("palette").as_deref(),
            Some("^K"),
            "default hints without a keymap"
        );
        let mut km = oomtop_config::keymap::preset("htop").unwrap();
        app.set_keymap(&km);
        assert_eq!(app.key_for("stop").as_deref(), Some("x"));
        assert_eq!(app.key_for("help").as_deref(), Some("?"));
        // Unbinding x leaves the htop keys; the hint follows.
        for binds in km.contexts.values_mut() {
            binds.retain(|(k, _)| k != "x");
        }
        app.set_keymap(&km);
        assert_eq!(app.key_for("stop").as_deref(), Some("k"));
        assert!(app
            .help_lines_cache
            .iter()
            .any(|(k, d)| k.contains("F9") && d.starts_with("stop")));
        assert_eq!(display_key("ctrl-k"), "^K");
        assert_eq!(display_key("F9"), "F9");
    }

    /// Filter aliases expand recursively (config `views::expand`); a cycle is an error, never a silent filter.
    #[test]
    fn aliases_expand_recursively_and_cycles_are_errors() {
        let mut app = app_with(fixture());
        app.aliases.insert("daemons".into(), "kind:daemon".into());
        app.aliases.insert("bigdaemons".into(), "daemons mem>2G".into());
        app.set_filter(Some("bigdaemons".into()));
        assert_eq!(app.filter.as_deref(), Some("bigdaemons"));
        let ids: Vec<String> = app.ranked.iter().map(|r| r.id.clone()).collect();
        assert!(
            !ids.is_empty() && ids.iter().all(|i| i.starts_with("daemon:")),
            "{ids:?}"
        );
        app.set_filter(None);
        app.aliases.insert("a".into(), "b".into());
        app.aliases.insert("b".into(), "a".into());
        press(&mut app, &["/", "a", "enter"]);
        assert!(app.filter.is_none());
        assert!(
            app.status.as_deref().unwrap().contains("cycle"),
            "{:?}",
            app.status
        );
    }

    #[test]
    fn layout_commands_and_layout_sort() {
        let mut app = app_with(fixture());
        assert_eq!(
            app.run_command("layout llm-dev"),
            Some(Effect::Layout("llm-dev".into()))
        );
        app.views.push(oomtop_config::model::SavedView {
            name: "gpu-work".into(),
            query: "kind:model".into(),
            layout: "llm-dev".into(),
        });
        assert_eq!(
            app.run_command("view gpu-work"),
            Some(Effect::Layout("llm-dev".into()))
        );
        assert_eq!(app.filter.as_deref(), Some("kind:model"));
        app.set_filter(None);
        app.set_layout(Some(crate::columns::tests::llm_dev()));
        assert_eq!(app.home_sort, HomeSort::Footprint, "layout sort = footprint");
        let fps: Vec<u64> = app
            .ranked
            .iter()
            .filter_map(|r| app.group(&r.id).and_then(|g| g.totals.footprint.value))
            .collect();
        assert!(fps.windows(2).all(|w| w[0] >= w[1]), "{fps:?}");
        app.set_layout(None);
        assert!(app.layout.is_none());
    }

    #[test]
    fn sort_by_gpu_idle_and_reclaim() {
        let mut app = app_with(fixture());
        for (what, expect) in [
            ("reclaim", HomeSort::Reclaim),
            ("idle", HomeSort::Idle),
            ("gpu", HomeSort::Gpu),
        ] {
            app.run_command(&format!("sort {what}"));
            assert_eq!(app.home_sort, expect);
        }
        app.run_command("sort reclaim");
        let gains: Vec<u64> = app
            .ranked
            .iter()
            .map(|r| app.group(&r.id).and_then(|g| g.reclaim_gain.value).unwrap_or(0))
            .collect();
        assert!(gains.windows(2).all(|w| w[0] >= w[1]), "{gains:?}");
        app.run_command("sort idle");
        let idle: Vec<u64> = app
            .ranked
            .iter()
            .map(|r| app.group(&r.id).and_then(|g| g.idle_for_s).unwrap_or(0))
            .collect();
        assert!(idle.windows(2).all(|w| w[0] >= w[1]), "{idle:?}");
        assert_eq!(HomeSort::parse("MEM"), Some(HomeSort::Footprint));
        assert_eq!(HomeSort::parse("nope"), None);
    }

    #[test]
    fn save_rejects_bad_alias_names() {
        let mut app = app_with(fixture());
        app.set_filter(Some("kind:daemon".into()));
        for bad in ["kind", "or", "a.b", "reclaim", "x/y"] {
            assert_eq!(app.run_command(&format!("save {bad}")), None, "{bad}");
            assert!(app.status.as_deref().unwrap().starts_with("can't save"), "{bad}");
            assert!(!app.aliases.contains_key(bad));
        }
        assert_eq!(
            app.run_command("save my-daemons"),
            Some(Effect::SaveAlias {
                name: "my-daemons".into(),
                query: "kind:daemon".into()
            })
        );
    }

    // ---------------------------------------------------------------------------------------------------
    // Regression tests for the TUI audit (paste, modals, re-validation, hints, sorts, …)
    // ---------------------------------------------------------------------------------------------------

    fn idle_server(s: &mut Snapshot, exact: bool) {
        for m in s.model_servers.iter_mut() {
            m.queue = oomtop_core::Measured::exact(0, "test");
            m.busy = if exact {
                oomtop_core::Measured::exact(false, "test")
            } else {
                oomtop_core::Measured::estimate(false, "cpu heuristic")
            };
        }
    }

    fn click(app: &mut App, col: u16, row: u16) -> Option<Effect> {
        app.on_mouse(MouseInput {
            kind: MouseKind::Down,
            col,
            row,
            at_ms: 10_000,
        })
    }

    /// Pasted text never runs as keys: "x\ny" neither opens nor answers a confirmation, a paste cancels a
    /// pending one, and only an open input line receives text (first line, never submitted).
    #[test]
    fn paste_is_text_for_inputs_and_nothing_else() {
        let mut app = app_with(fixture());
        select_group(&mut app, "daemon:gradle");
        assert_eq!(app.on_paste("x\ny\n"), None);
        assert!(app.confirm.is_none(), "pasted x opens nothing");
        assert!(app.status.as_deref().unwrap().starts_with("paste ignored"));
        assert!(app.input.is_none() && app.overlay.is_none());

        press(&mut app, &["x"]);
        assert!(app.confirm.is_some());
        assert_eq!(app.on_paste("y"), None, "pasted y confirms nothing");
        assert!(app.confirm.is_none(), "and the confirmation is cancelled");
        assert!(app.status.as_deref().unwrap().contains("nothing was sent"));
        assert!(press(&mut app, &["y"]).is_empty());

        press(&mut app, &["/"]);
        assert_eq!(app.on_paste("kind:daemon\r:quit\ny"), None);
        assert_eq!(
            app.input,
            Some(Input::Filter("kind:daemon".into())),
            "first line only, not submitted"
        );
        app.on_paste("\u{1b}[31m\u{7}");
        assert_eq!(
            app.input.as_ref().unwrap().buffer(),
            "kind:daemon[31m",
            "no control characters"
        );
        press(&mut app, &["esc", ":"]);
        assert_eq!(app.on_paste("quit\n"), None, "a pasted command is not run");
        assert_eq!(app.input, Some(Input::Command("quit".into())));
    }

    /// A `y` in the same burst as the key that opened the prompt (a paste on a terminal without bracketed
    /// paste, type-ahead) is not an answer.
    #[test]
    fn y_right_after_the_prompt_appeared_is_ignored() {
        let mut app = app_with(fixture());
        select_group(&mut app, "daemon:gradle");
        app.input_clock_ms = Some(5_000);
        press(&mut app, &["x"]);
        app.input_clock_ms = Some(5_000 + CONFIRM_HOLD_MS - 1);
        assert!(press(&mut app, &["y"]).is_empty());
        assert!(app.confirm.as_ref().unwrap().too_soon, "still asking");
        app.input_clock_ms = Some(5_000 + CONFIRM_HOLD_MS);
        assert!(matches!(&press(&mut app, &["y"])[..], [Effect::Execute(_)]));
    }

    /// Finding 4: a click on the footer's stop item while an input line is open must not open a
    /// confirmation behind it; an overlay swallows the click; settings close every other modal.
    #[test]
    fn mouse_respects_modals_and_only_one_is_open() {
        let mut app = app_with(fixture());
        select_group(&mut app, "daemon:gradle");
        app.regions
            .borrow_mut()
            .hits
            .push((Rect::new(0, 29, 8, 1), HitTarget::Action("stop".into())));
        let sel = app.selected;
        for open in ["ctrl-k", ":", "/", "n"] {
            press(&mut app, &[open]);
            assert!(app.input.is_some(), "{open}");
            assert_eq!(click(&mut app, 2, 29), None);
            assert!(app.confirm.is_none(), "{open}: no hidden confirmation");
            app.on_mouse(MouseInput {
                kind: MouseKind::ScrollDown,
                col: 5,
                row: 12,
                at_ms: 1,
            });
            assert_eq!(
                app.selected, sel,
                "{open}: the wheel cannot move the selection under the input"
            );
            press(&mut app, &["esc"]);
        }
        press(&mut app, &["?"]);
        assert_eq!(click(&mut app, 2, 29), None);
        assert!(
            app.overlay.is_none() && app.confirm.is_none(),
            "the click only closed help"
        );
        // without a modal the same click asks
        assert_eq!(click(&mut app, 2, 29), None);
        assert!(app.confirm.is_some());
        // a confirmation closes a half-typed line; settings close the confirmation
        press(&mut app, &["n", "/"]);
        app.run_command("stop");
        assert!(app.confirm.is_some() && app.input.is_none() && app.palette.is_empty());
        app.show_settings(SettingsModel::from_entries(vec![], vec![]));
        assert!(app.confirm.is_none() && app.input.is_none());
    }

    /// Finding 5: the prompt follows the data. A server that got busy changes the prompt before `y` counts.
    #[test]
    fn confirmation_is_revalidated_when_the_target_gets_busy() {
        let mut s = fixture();
        idle_server(&mut s, true);
        let mut app = app_with(s.clone());
        select_group(&mut app, "model:sd-server");
        press(&mut app, &["x"]);
        let before = app.confirm.clone().unwrap();
        assert_eq!(before.tail, "y / n", "{}", before.prompt);
        // the data changes under the prompt (as a sample would): `y` answers the old text → not sent
        for m in app.snapshot.model_servers.iter_mut() {
            m.busy = oomtop_core::Measured::exact(true, "test");
        }
        assert!(
            press(&mut app, &["y"]).is_empty(),
            "nothing sent on the stale prompt"
        );
        let c = app.confirm.clone().unwrap();
        assert!(c.prompt.starts_with("Updated: Stop sd-server"), "{}", c.prompt);
        assert!(c.prompt.ends_with("A job is running. y / n"), "{}", c.prompt);
        assert!(
            matches!(&press(&mut app, &["y"])[..], [Effect::Execute(_)]),
            "the new text can be confirmed"
        );

        // through a sample: the prompt is rewritten at once, and a `y` already under way does not count
        let mut app = app_with(s.clone());
        select_group(&mut app, "model:sd-server");
        app.input_clock_ms = Some(1_000);
        press(&mut app, &["x"]);
        let mut busy = fixture();
        busy.taken_at_ms += 2_000;
        app.input_clock_ms = Some(3_000);
        app.update(busy, &History::default());
        let c = app.confirm.clone().unwrap();
        assert!(
            c.prompt.starts_with("Updated: ") && c.tail.starts_with("A job is running."),
            "{}",
            c.prompt
        );
        app.input_clock_ms = Some(3_000 + CONFIRM_CHANGED_HOLD_MS - 1);
        assert!(press(&mut app, &["y"]).is_empty());
        assert!(app.confirm.is_some());
        app.input_clock_ms = Some(3_000 + CONFIRM_CHANGED_HOLD_MS);
        assert!(matches!(&press(&mut app, &["y"])[..], [Effect::Execute(_)]));

        // an unchanged sample keeps the prompt as it is (no "Updated", no new hold)
        let mut app = app_with(s.clone());
        select_group(&mut app, "model:sd-server");
        press(&mut app, &["x"]);
        let mut same = s.clone();
        same.taken_at_ms += 2_000;
        app.update(same, &History::default());
        assert_eq!(app.confirm.as_ref().unwrap().prompt, before.prompt);
    }

    /// Finding 5: reclaim-all names the model servers whose idle state is a guess, and a candidate that
    /// stopped being one is not signalled on the old confirmation.
    #[test]
    fn reclaim_all_warns_about_model_servers_and_drops_stale_targets() {
        let mut s = fixture();
        idle_server(&mut s, false);
        // the server is an idle candidate, but "idle" is only the CPU heuristic
        for g in s.groups.iter_mut().filter(|g| g.id == "model:sd-server") {
            g.idle = true;
        }
        let mut app = app_with(s.clone());
        let (targets, _) = app.reclaim_all_targets();
        assert!(
            targets.iter().any(|t| t.group_id == "model:sd-server"),
            "{targets:?}"
        );
        app.on_action("view:reclaim");
        app.on_action("move:top");
        app.on_action("stop");
        let c = app.confirm.clone().unwrap();
        assert_eq!(c.origin, ConfirmOrigin::ReclaimAll);
        assert!(
            c.tail.contains("sd-server") && c.tail.contains("Idle state not confirmed by the server."),
            "{}",
            c.prompt
        );
        press(&mut app, &["n"]);
        let mut app = app_with(fixture());
        press(&mut app, &["r"]);
        let c = app.confirm.clone().unwrap();
        assert_eq!(c.plan.targets.len(), 3);
        let gone = c.plan.targets[0].group_id.clone();
        // that group stops being a candidate (protected as the caller's own session) while the prompt is up
        let mut ctx = fixtures::protect();
        ctx.caller_group = Some(gone.clone());
        app.set_protect(ctx);
        assert!(press(&mut app, &["y"]).is_empty(), "the old list is not sent");
        let c = app.confirm.clone().unwrap();
        assert!(c.prompt.starts_with("Updated: Stop 2 groups"), "{}", c.prompt);
        assert!(c.plan.targets.iter().all(|t| t.group_id != gone));
        match &press(&mut app, &["y"])[..] {
            [Effect::Execute(p)] => assert_eq!(p.targets.len(), 2),
            other => panic!("{other:?}"),
        }
        // nothing left to stop: the prompt closes by itself and says why
        let mut app = app_with(fixture());
        press(&mut app, &["r"]);
        app.set_filter(Some("name:no-such-thing".into()));
        assert!(press(&mut app, &["y"]).is_empty());
        assert!(app.confirm.is_none());
        assert!(
            app.status.as_deref().unwrap().ends_with("nothing was sent"),
            "{:?}",
            app.status
        );
    }

    /// Finding 6: `:pin NAME` / `:mute NAME` act on the named entity even when a filter hides it, set the
    /// state instead of toggling, and leave the filter and the selection alone.
    #[test]
    fn pin_and_mute_by_name_act_on_the_named_entity() {
        let mut app = app_with(fixture());
        app.set_filter(Some("kind:daemon".into()));
        select_group(&mut app, "daemon:gradle");
        let eff = app.run_command("pin chrome");
        assert_eq!(
            eff,
            Some(Effect::Pin {
                fingerprint: "fp-chrome".into(),
                pinned: true
            })
        );
        assert!(app.pinned.contains("fp-chrome"));
        let gradle_fp = app.group("daemon:gradle").unwrap().fingerprint.clone();
        assert!(
            !app.pinned.contains(&gradle_fp),
            "the selected row was not touched"
        );
        assert_eq!(app.filter.as_deref(), Some("kind:daemon"), "filter kept");
        assert_eq!(
            app.selected_group().unwrap().id,
            "daemon:gradle",
            "selection kept"
        );
        // naming it again does not unpin it
        assert_eq!(app.run_command("pin chrome"), None);
        assert!(app.pinned.contains("fp-chrome"));
        assert!(app.status.as_deref().unwrap().contains("already pinned"));
        assert_eq!(
            app.run_command("unpin chrome"),
            Some(Effect::Pin {
                fingerprint: "fp-chrome".into(),
                pinned: false
            })
        );
        assert!(matches!(
            app.run_command("mute chrome"),
            Some(Effect::Mute {
                until_ms: Some(_),
                ..
            })
        ));
        assert_eq!(app.run_command("mute chrome"), None);
        assert!(app.muted.contains("fp-chrome"));
        assert!(matches!(
            app.run_command("unmute chrome"),
            Some(Effect::Mute { until_ms: None, .. })
        ));
        assert_eq!(app.run_command("pin no-such-entity"), None);
        // without a name: the selected row, toggling like the key
        assert!(app.run_command("pin").is_some());
        assert!(app.pinned.contains(&gradle_fp));
        assert!(app.run_command("pin").is_some());
        assert!(!app.pinned.contains(&gradle_fp));
    }

    /// Finding 8: every "rank by" intent sorts by its own metric.
    #[test]
    fn rank_by_intents_sort_by_their_metric() {
        let app = app_with(fixture());
        for (label, cmd) in [
            ("Rank by GPU memory", "sort gpu"),
            ("Rank by idle time", "sort idle"),
            ("Rank by CPU", "sort cpu"),
            ("Rank by memory", "sort footprint"),
        ] {
            let found = [
                "gpu hogs",
                "idle stuff",
                "cpu hogs",
                "what's eating memory",
                "most idle",
                "top cpu",
            ]
            .iter()
            .flat_map(|q| app.suggestions(q))
            .find(|s| s.label == label);
            if let Some(s) = found {
                assert_eq!(s.action, PaletteAction::Command(cmd.into()), "{label}");
            } else {
                assert_ne!(
                    label, "Rank by GPU memory",
                    "the GPU query must produce its suggestion"
                );
            }
        }
    }

    /// Finding 9: the rename goes to the entity the line was opened for.
    #[test]
    fn rename_keeps_its_target_when_the_selection_moves() {
        let mut app = app_with(fixture());
        select_group(&mut app, "app:google-chrome");
        press(&mut app, &["n", "w", "e", "b"]);
        // rows reorder / the selection moves while typing (a sample, a programmatic select)
        select_group(&mut app, "daemon:gradle");
        let eff = press(&mut app, &["enter"]);
        assert_eq!(
            eff,
            vec![Effect::Rename {
                fingerprint: "fp-chrome".into(),
                alias: Some("web".into())
            }]
        );
        assert_eq!(app.label(app.group("daemon:gradle").unwrap()), "GradleDaemon 9.8");
    }

    /// Finding 11: the help scroll position stops at the limit the renderer reported.
    #[test]
    fn help_scroll_is_clamped() {
        let mut app = app_with(fixture());
        press(&mut app, &["?"]);
        app.help_max_scroll.set(7);
        for _ in 0..50 {
            press(&mut app, &["pagedown"]);
        }
        assert_eq!(app.help_scroll, 7);
        app.on_mouse(MouseInput {
            kind: MouseKind::ScrollDown,
            col: 1,
            row: 1,
            at_ms: 1,
        });
        assert_eq!(app.help_scroll, 7);
        press(&mut app, &["k"]);
        assert_eq!(app.help_scroll, 6, "one key back up moves at once");
    }

    /// Finding 12: texts name the key of the active keymap, and `:headroom` does not promise the headline
    /// key (which stops every candidate, and only exists in some modes).
    #[test]
    fn hints_name_the_active_keys() {
        let mut app = app_with(fixture());
        let mut km = oomtop_config::keymap::preset("htop").unwrap();
        for binds in km.contexts.values_mut() {
            binds.retain(|(k, _)| k != "x" && k != "u" && k != "M");
        }
        app.set_keymap(&km);
        let stop = app.key_for("stop").unwrap();
        assert_ne!(stop, "x");
        select_group(&mut app, "daemon:gradle");
        let k = km.clone();
        let eff: Vec<Effect> = [stop.as_str(), "y"]
            .iter()
            .filter_map(|key| app.on_key(key, &k))
            .collect();
        let Effect::Execute(plan) = &eff[0] else {
            panic!("{eff:?}")
        };
        app.on_outcomes(&[ActionOutcome {
            target: plan.targets[0].clone(),
            ok: true,
            message: "sent SIGTERM".into(),
            measured_gain: None,
        }]);
        let mut s = fixture();
        s.taken_at_ms += 6_000;
        app.update(s, &History::default());
        let st = app.status.clone().unwrap();
        assert!(st.contains(&format!("press {stop} again to force kill")), "{st}");
        // unbound undo: no "(u to undo)"
        select_group(&mut app, "app:google-chrome");
        app.run_command("pin");
        let st = app.status.clone().unwrap();
        assert_eq!(app.key_for("undo"), None);
        assert!(!st.contains("to undo"), "{st}");
        app.on_action("pin-mode");
        let st = app.status.clone().unwrap();
        assert!(st.ends_with("(:mode auto to unpin)"), "{st}");

        let app = app_with(fixture());
        let lines = app.headroom_answer(Some("13G"));
        assert!(lines.iter().all(|l| !l.contains("press r")), "{lines:?}");
        if let Some(l) = lines.iter().find(|l| l.contains("yes after stopping")) {
            assert!(l.ends_with("stop them in the Reclaim view (5)"), "{l}");
        }
    }

    /// Finding 15: an insight toast does not sit on top of something reported after it.
    #[test]
    fn a_newer_status_beats_the_toast() {
        let mut app = app_with(fixture());
        app.status = Some("old status".into());
        app.toast = Some(("Chrome grew 1.2G".into(), u64::MAX));
        app.toast_covers = Some(app.status.clone());
        assert_eq!(
            app.notice(),
            Some(Notice::Toast("Chrome grew 1.2G")),
            "the insight covers the old status"
        );
        app.status = Some("GradleDaemon 9.8: sent SIGTERM".into());
        assert_eq!(
            app.notice(),
            Some(Notice::Status("GradleDaemon 9.8: sent SIGTERM")),
            "an action outcome is never hidden behind the toast"
        );
        app.status = None;
        assert_eq!(app.notice(), Some(Notice::Toast("Chrome grew 1.2G")));
        app.toast = None;
        assert_eq!(app.notice(), None);
    }

    /// Finding 16: page size, the clock of "ignored SIGTERM", recent commands, per-view sort.
    #[test]
    fn smaller_fixes() {
        // a page is what the list showed, not a guess from the terminal height
        let mut app = app_with(fixtures::large(200));
        app.area = Rect::new(0, 0, 120, 60);
        app.regions.borrow_mut().list = Some((Rect::new(0, 20, 120, 9), 0));
        app.on_action("move:page-down");
        assert_eq!(app.selected, 9);

        // the signal's time counts from when it was sent, not from the sample before it
        let mut app = app_with(fixture());
        select_group(&mut app, "daemon:gradle");
        app.input_clock_ms = Some(100);
        let mut s = fixture();
        s.taken_at_ms += 2_000;
        app.update(s, &History::default());
        select_group(&mut app, "daemon:gradle");
        press(&mut app, &["x"]);
        app.input_clock_ms = Some(1_900); // 1.8 s after that sample arrived
        let eff = press(&mut app, &["y"]);
        let Effect::Execute(plan) = &eff[0] else {
            panic!("{eff:?}")
        };
        app.on_outcomes(&[ActionOutcome {
            target: plan.targets[0].clone(),
            ok: true,
            message: "sent SIGTERM".into(),
            measured_gain: None,
        }]);
        assert_eq!(app.pending[0].sent_ms, app.now_ms() + 1_800);

        // a recorded `:command` is suggested as a command when typed again, never as a filter
        let mut app = app_with(fixture());
        app.past_queries = vec![":sort cpu".into(), "kind:daemon".into()];
        let s = app.suggestions("sort");
        let recent = s.iter().find(|x| x.label == ":sort cpu").unwrap();
        assert_eq!(recent.action, PaletteAction::Command("sort cpu".into()));

        // :sort on one view leaves the other view's order alone
        app.run_command("sort cpu");
        assert_eq!(
            (app.home_sort, app.proc_sort),
            (HomeSort::Cpu, ProcSort::Footprint)
        );
        app.on_action("view:processes");
        app.run_command("sort name");
        assert_eq!((app.home_sort, app.proc_sort), (HomeSort::Cpu, ProcSort::Name));
    }

    fn flat_history(s: &Snapshot, points: usize, last: impl Fn(&str, u64) -> u64) -> History {
        let mut h = History::default();
        for k in (0..points).rev() {
            h.push(oomtop_core::history::HistoryPoint {
                t_ms: s.taken_at_ms.saturating_sub(k as u64 * 2000),
                groups: s
                    .groups
                    .iter()
                    .filter_map(|g| {
                        let v = g.totals.footprint.value?;
                        Some((g.id.clone(), if k == 0 { v } else { last(&g.id, v) }))
                    })
                    .collect(),
                ..Default::default()
            });
        }
        h
    }

    /// UX §5.4 anomaly: a group whose footprint just jumped gets more salience than on a flat history, the
    /// boost halves per sample instead of vanishing (rows settle, they do not flap), and it is computed in
    /// `update` — re-ranking between samples (a filter, a pin) reuses it.
    #[test]
    fn anomaly_term_runs_and_decays() {
        let s = fixture();
        let mut calm = App::new(&Config::default());
        calm.set_protect(fixtures::protect());
        calm.update(s.clone(), &flat_history(&s, 12, |_, v| v));
        assert!(calm.anomaly.is_empty(), "flat history: {:?}", calm.anomaly);
        let base = calm.parts["other:clang"].salience;
        let pos = |a: &App| a.ranked.iter().position(|r| r.id == "other:clang").unwrap();
        let calm_pos = pos(&calm);

        // clang sat 60 MiB lower until the latest sample
        let spike = flat_history(
            &s,
            12,
            |id, v| if id == "other:clang" { v - (60 << 20) } else { v },
        );
        let mut app = App::new(&Config::default());
        app.set_protect(fixtures::protect());
        app.update(s.clone(), &spike);
        let a0 = app.anomaly["other:clang"];
        assert!(a0 > 0.5, "{a0}");
        assert_eq!(
            app.anomaly.len(),
            1,
            "only the group that jumped: {:?}",
            app.anomaly
        );
        assert!(app.parts["other:clang"].salience > base, "salience grew");
        assert!(pos(&app) <= calm_pos, "never ranked lower for it");
        // between samples: the same boost, no recomputation needed
        let lifted = app.parts["other:clang"].salience;
        app.set_filter(Some("kind:other".into()));
        app.set_filter(None);
        assert_eq!(app.parts["other:clang"].salience, lifted);
        // next samples are flat again: halves, then is dropped
        let mut seen = vec![a0];
        for i in 1..=6u64 {
            let mut n = s.clone();
            n.taken_at_ms += i * 2000;
            app.update(n.clone(), &flat_history(&n, 12, |_, v| v));
            seen.push(app.anomaly.get("other:clang").copied().unwrap_or(0.0));
        }
        assert!((seen[1] - a0 / 2.0).abs() < 1e-9 && seen[2] < seen[1], "{seen:?}");
        assert_eq!(*seen.last().unwrap(), 0.0, "{seen:?}");
        assert_eq!(app.parts["other:clang"].salience, base);
        // a group that only just appeared is not an anomaly (leading zeros are not measurements)
        let young = flat_history(&s, 12, |id, v| if id == "other:clang" { 0 } else { v });
        let mut app = App::new(&Config::default());
        app.update(s.clone(), &young);
        assert!(!app.anomaly.contains_key("other:clang"), "{:?}", app.anomaly);
    }

    /// UX §5.4 query match and the rest of the context reach the ranker: the active query (committed or
    /// being typed) scores its matches, pins use the core's pinned affinity, cold-start priors apply to
    /// model servers and agents, and the profile's first-seen feeds novelty.
    #[test]
    fn ranking_uses_the_full_context() {
        let mut app = app_with(fixture());
        assert!(
            app.parts.values().all(|p| p.query == 0.0),
            "no query, no query term"
        );
        assert!(app.parts["model:sd-server"].prior > 0.0 && app.parts["agent:3f2a9c01a1b2"].prior > 0.0);
        assert_eq!(app.parts["app:google-chrome"].prior, 0.0);
        app.set_filter(Some("chrome".into()));
        assert!(app.parts["app:google-chrome"].query > 0.0);
        assert_eq!(app.parts["daemon:gradle"].query, 0.0);
        app.set_filter(None);
        // while typing, before enter
        press(&mut app, &["/", "g", "r", "a", "d"]);
        assert!(app.parts["daemon:gradle"].query > 0.0);
        assert_eq!(app.parts["app:google-chrome"].query, 0.0);
        press(&mut app, &["esc"]);
        assert!(app.parts.values().all(|p| p.query == 0.0));

        // a pin: learned affinity replaces the prior
        let before = app.parts["app:google-chrome"].affinity;
        app.run_command("pin chrome");
        assert!(app.parts["app:google-chrome"].affinity > before);

        // an entity the profile has known for weeks is not "new", whatever its process start time says
        let mut s = fixture();
        let now = s.taken_at_ms;
        for g in s.groups.iter_mut().filter(|g| g.id == "app:google-chrome") {
            g.root = g.root.map(|r| ProcId::new(r.pid, now.saturating_sub(1_000)));
        }
        for p in s.processes.iter_mut() {
            if s.groups
                .iter()
                .any(|g| g.id == "app:google-chrome" && g.root.map(|r| r.pid) == Some(p.id.pid))
            {
                p.id.start_time = now.saturating_sub(1_000);
            }
        }
        let fresh = app_with(s.clone());
        let known = {
            let mut a = App::new(&Config::default());
            a.set_protect(fixtures::protect());
            a.set_profile(
                HashMap::new(),
                &[oomtop_state::EntityRecord {
                    fingerprint: "fp-chrome".into(),
                    display_name: "Google Chrome".into(),
                    alias: None,
                    pinned: false,
                    muted_until_ms: None,
                    first_seen_ms: now.saturating_sub(30 * 86_400_000),
                    last_seen_ms: now,
                }],
                Vec::new(),
            );
            a.update(s.clone(), &fixtures::history_for(&s, 30));
            a
        };
        assert!(
            known.parts["app:google-chrome"].novelty < fresh.parts["app:google-chrome"].novelty,
            "{} vs {}",
            known.parts["app:google-chrome"].novelty,
            fresh.parts["app:google-chrome"].novelty
        );
    }

    /// Session ids are `agent:<rule-id>:<pid>`: the tag is the pid in full, never four digits cut out of
    /// it; an id that still ends in a hash keeps the short hash.
    #[test]
    fn disambiguator_handles_both_id_forms() {
        let g = |id: &str, pid: u32| Group {
            id: id.into(),
            root: Some(ProcId::new(pid, 1)),
            ..Default::default()
        };
        assert_eq!(
            disambiguator(&g("agent:claude-code:123456", 123456)),
            "pid 123456"
        );
        assert_eq!(disambiguator(&g("agent:claude-code:812", 812)), "pid 812");
        assert_eq!(disambiguator(&g("agent:3f2a9c01a1b2", 7)), "3f2a");
        assert_eq!(disambiguator(&g("app:google-chrome", 900)), "pid 900");
        // selection is by the whole id, whatever its form
        let mut s = fixture();
        for grp in s.groups.iter_mut().filter(|x| x.id == "agent:3f2a9c01a1b2") {
            grp.id = "agent:claude-code:4242".into();
        }
        let mut app = app_with(s.clone());
        select_group(&mut app, "agent:claude-code:4242");
        let mut n = s.clone();
        n.taken_at_ms += 2000;
        app.update(n, &History::default());
        assert_eq!(app.selected_group().unwrap().id, "agent:claude-code:4242");
    }

    #[test]
    fn vim_k_at_top_row_never_traps_hl_in_tabs() {
        let mut app = app_with(fixture());
        assert_eq!(app.selected, 0);
        press(&mut app, &["k"]);
        assert!(
            !app.tabs_focus,
            "vim k at row 0 must stay in the list so h/l collapse and expand"
        );
        press(&mut app, &["l"]);
        assert_eq!(app.view, View::Home);
        // Up arrow still moves into the tab bar when pressed at row 0.
        press(&mut app, &["h", "up"]);
        assert!(app.tabs_focus);
    }

    #[test]
    fn graceful_unload_comes_before_sigterm_and_empty_servers_omit_warning() {
        let mut s = fixture();
        idle_server(&mut s, false);
        let mut app = app_with(s.clone());
        let mut gmap = HashMap::new();
        gmap.insert(
            "model:sd-server".to_string(),
            vec!["unload qwen-image-Q4_K".to_string()],
        );
        app.set_graceful(gmap);
        select_group(&mut app, "model:sd-server");
        press(&mut app, &["x"]);
        let c = app.confirm.clone().unwrap();
        assert!(c.prompt.starts_with("Unload sd-server"), "{}", c.prompt);
        assert_eq!(c.plan.targets[0].kind, ActionKind::Graceful);
        let eff = press(&mut app, &["y"]);
        let [Effect::Execute(plan)] = &eff[..] else {
            panic!("{eff:?}");
        };
        app.on_outcomes(&[ActionOutcome {
            target: plan.targets[0].clone(),
            ok: true,
            message: "unloading".into(),
            measured_gain: None,
        }]);
        // Pressing x again while the process is still running escalates to SIGTERM.
        press(&mut app, &["x"]);
        let c2 = app.confirm.clone().unwrap();
        assert!(c2.prompt.starts_with("Stop sd-server"), "{}", c2.prompt);
        assert_eq!(c2.plan.targets[0].kind, ActionKind::Terminate);
        press(&mut app, &["n"]);

        // An available Ollama server with zero loaded models has no false idle-heuristic warning.
        for m in s.model_servers.iter_mut() {
            m.kind = oomtop_core::ModelServerKind::Ollama;
            m.models.clear();
        }
        let app_empty = app_with(s);
        assert_eq!(app_empty.server_warning("model:sd-server"), None);
    }

    #[test]
    fn smart_clean_command_analyzes_and_confirms_orphans_and_idle_ram() {
        let mut app = app_with(fixture());
        app.run_command("clean analyze");
        match &app.overlay {
            Some(Overlay::Answer(title, lines)) => {
                assert!(title.contains("Smart Clean"));
                assert!(lines
                    .iter()
                    .any(|l| l.contains("GradleDaemon") || l.contains("chrome-headless")));
            }
            other => panic!("{other:?}"),
        }
        app.run_command("clean");
        let c = app.confirm.clone().unwrap();
        assert!(c.prompt.starts_with("Smart Clean "), "{}", c.prompt);
        assert!(matches!(
            c.origin,
            ConfirmOrigin::CleanRam(oomtop_core::clean::CleanScope::Safe)
        ));
    }

    #[test]
    fn clean_tab_checkboxes_and_tools_hub_work_in_tui() {
        let mut app = app_with(fixture());
        press(&mut app, &["9"]);
        assert_eq!(app.view, View::Clean);
        assert!(!app.rows.is_empty(), "fixture has safe RAM clean items");
        let initial_checked = app.clean_checked.len();
        assert!(initial_checked > 0);
        // Space unchecks selected item
        press(&mut app, &["space"]);
        assert_eq!(app.clean_checked.len(), initial_checked - 1);
        // Space checks it back
        press(&mut app, &["space"]);
        assert_eq!(app.clean_checked.len(), initial_checked);
        // Enter opens confirmation for checked items
        press(&mut app, &["enter"]);
        assert_eq!(
            app.confirm.as_ref().map(|c| c.origin),
            Some(ConfirmOrigin::CleanChecked)
        );
        let eff = press(&mut app, &["y"]);
        assert!(matches!(&eff[..], [Effect::CleanSweep { .. }]), "{eff:?}");

        // 0 opens Tools hub, Enter drills into Startup, Esc returns to Tools hub
        press(&mut app, &["0"]);
        assert_eq!(app.view, View::Tools);
        assert_eq!(app.active_tool, None);
        press(&mut app, &["down", "enter"]);
        assert_eq!(app.active_tool, Some(crate::toolkit::ToolKind::Startup));
        press(&mut app, &["esc"]);
        assert_eq!(app.active_tool, None);
        assert_eq!(app.view, View::Tools);
    }
}
