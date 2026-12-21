<div align="center">

# oomtop

### Know before you run out of memory.

**See what's using it, what you can safely stop or clean, and whether the next model will fit.**

A terminal resource monitor and memory toolkit for local AI and developer workloads on **macOS, Linux and Windows** —
with true memory accounting (GPU/Metal/VRAM, compressed and swap/commit), every process attributed to the agent
session, app, sandbox or model server that owns it, clickable `▲`/`▼` typed column sorting, CCleaner-style Smart
Clean, a zero-subcommand `0 Tools` hub, and a straight answer to *"can I load this model right now?"*

[![CI](https://github.com/iprajax/oomtop/actions/workflows/ci.yml/badge.svg)](https://github.com/iprajax/oomtop/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/iprajax/oomtop?label=release)](https://github.com/iprajax/oomtop/releases/latest)
[![Crates.io](https://img.shields.io/crates/v/oomtop-cli.svg)](https://crates.io/crates/oomtop-cli)
[![PyPI](https://img.shields.io/pypi/v/oomtop.svg)](https://pypi.org/project/oomtop/)
![License: MIT](https://img.shields.io/badge/license-MIT-informational)
![Platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey)
![Rust](https://img.shields.io/badge/rust-1.89%2B-orange)
![No root](https://img.shields.io/badge/root-not%20required-success)

**[Website](https://prajax.com/oomtop/) · [Live Browser Terminal](https://prajax.com/oomtop/#terminal) · [Install](docs/INSTALL.md) · [CLI Reference](docs/cli.md) · [MCP Guide](docs/mcp.md) · [Configuration](docs/config.md) · [Themes](docs/themes.md) · [Changelog](CHANGELOG.md) · [Spec](SPEC.md)**

<img src="docs/media/hero.gif" alt="oomtop TUI: htop-style per-core meters, true-memory bar, answer-first headline, clickable column sort headers, and 10 views including 9 Clean and 0 Tools" width="100%">

<sub>Live TUI: per-core meters (E/P cores), a memory bar split by what really holds RAM, an answer-first headline, clickable <code>▲</code>/<code>▼</code> typed column sorting, owner-grouped processes, and built-in <code>9 Clean</code> &amp; <code>0 Tools</code> tabs. Try it right in your browser with zero install at <a href="https://prajax.com/oomtop/#terminal">prajax.com/oomtop/#terminal</a> (mirror: <a href="https://iprajax.github.io/oomtop/#terminal">iprajax.github.io/oomtop/#terminal</a>).</sub>

</div>

---

## Quick start (30 seconds)

Pick whichever package manager you already have — **no root, no daemon, no kernel module**:

```console
# Homebrew (macOS & Linux)
$ brew install iprajax/oomtop/oomtop

# Python / uv / pipx (prebuilt binary wheels for macOS, Linux glibc/musl, Windows x64/ARM64)
$ uvx oomtop                         # run immediately, or: uv tool install oomtop / pipx install oomtop

# Rust / Cargo (source or prebuilt release binary via cargo-binstall)
$ cargo install oomtop-cli --locked  # or: cargo binstall oomtop-cli

# Direct SHA-256-verified release installer (macOS & Linux, installs to ~/.local/bin, no sudo)
$ curl -fsSL https://github.com/iprajax/oomtop/releases/latest/download/install.sh | sh

# Direct SHA-256-verified release installer (Windows 10/11 x64 & ARM64, no admin)
PS> irm https://github.com/iprajax/oomtop/releases/latest/download/install.ps1 | iex
```

Then just run:

```console
$ oomtop
```

Every feature — ranked memory owners, clickable column sorting, Smart Clean (`9 Clean`), Startup Bloat Manager,
Smart Model Slimmer, VM & Browser/Electron helper breakdown, 15-minute Post-Mortem OOM Flight Recorder, Cross-Agent
Memory Reservations, Pressure Guard, Staleness, Ports, and Doctor (`0 Tools`) — works interactively inside `oomtop`
without memorizing a single subcommand, and every one also has a scriptable CLI + `--json` mode.

---

## Contents

1. [What `oomtop` answers](#1--what-oomtop-answers)
2. [Interactive TUI tour: all 10 views & clickable `▲`/`▼` column sorting](#2--interactive-tui-tour-all-10-views--clickable--column-sorting)
3. [True memory accounting & cross-platform measurement matrix](#3--true-memory-accounting--cross-platform-measurement-matrix)
4. [Process attribution & Browser / Electron sub-roles ("Things, not PIDs")](#4--process-attribution--browser--electron-sub-roles-things-not-pids)
5. [Headroom, model file sizing & cross-agent memory reservations](#5--headroom-model-file-sizing--cross-agent-memory-reservations)
6. [Safe reclaim, slowdown diagnosis (`why`), OOM forecast & 15m flight recorder](#6--safe-reclaim-slowdown-diagnosis-why-oom-forecast--15m-flight-recorder)
7. [Smart Clean (`9 Clean` & `oomtop clean`) — CCleaner-style RAM, cache & VM sweep](#7--smart-clean-9-clean--oomtop-clean--ccleaner-style-ram-cache--vm-sweep)
8. [Zero-subcommand `0 Tools` hub](#8--zero-subcommand-0-tools-hub)
9. [MCP server for AI coding agents (`oomtop mcp`)](#9--mcp-server-for-ai-coding-agents-oomtop-mcp)
10. [HTTP JSON API, Prometheus `/metrics` & scriptable snapshots](#10--http-json-api-prometheus-metrics--scriptable-snapshots)
11. [Installation & release channels (`v0.3.0`)](#11--installation--release-channels-v030)
12. [Complete CLI cheat-sheet & keyboard / mouse reference](#12--complete-cli-cheat-sheet--keyboard--mouse-reference)
13. [Diagnostics (`doctor`), themes & layered configuration](#13--diagnostics-doctor-themes--layered-configuration)
14. [Architecture, 10-crate workspace & performance budget](#14--architecture-10-crate-workspace--performance-budget)
15. [How it compares, safety & privacy, status & contributing](#15--how-it-compares-safety--privacy-status--contributing)

---

## 1 · What `oomtop` answers

Traditional monitors (`htop`, `btop`, `top`, Task Manager) dump hundreds of raw PIDs and `RSS` numbers that
double-count shared libraries while missing unified GPU/Metal buffers, compressed RAM, swap growth, or who spawned
a stray `node` / `python` worker. `oomtop` puts the verdict on the very first line, backed by exact provenance:

> *Tight on memory: 1.2 GiB headroom. sd-server holds 9.9 GiB; 2 idle build daemons could free 5.9 GiB.* `[r]`

| Question | Inside `oomtop` (TUI) | Scriptable CLI | What you get |
|---|---|---|---|
| What is *really* using my RAM & VRAM? | `1 Home` · `2 Processes` · `7 Map` | `oomtop json` | Footprint / PSS / private working set (never bare RSS), GPU/Metal/VRAM, compressed & swap, grouped by agent, app, model server, sandbox or daemon |
| Can I load this model right now? | Header headroom + `3 Models` | `oomtop headroom --need 13G` or `--model x.gguf` | `yes` (`0`) · `yes after reclaim` (`3`, naming what to stop) · `no` (`4`, with shortfall); honors cross-agent `reserve` leases |
| What can I safely stop right now? | `5 Reclaim` (`r`) | `oomtop reclaim --dry-run` | Idle build daemons, orphans from ended agent sessions, and idle model servers (unloaded via API first), largest RAM gain first |
| Clean RAM, orphans, caches & idle VMs? | `9 Clean` (`c` clean all, `a` Safe/All/None) | `oomtop clean --dry-run` | Interactive `[✓]` checkbox sweep across orphan processes, 0-client servers, stopped jobs, idle models/daemons, partial HF/Ollama/package caches & idle VMs |
| What slows login or wastes model disk? | `0 Tools` → `Startup` / `Model Slimmer` | `oomtop startup` · `oomtop models --slim` | Cross-OS login bloat audit + user toggle; duplicate & `≥30d` cold model finder + context/quantization fit advisor |
| Why is my machine slow — or what caused the last OOM? | `F7` / `0 Tools` → `Flight Recorder` | `oomtop why` · `oomtop why --last-oom` | Ranked evidence (swap storms, pressure/PSI, under-load thermal/GPU throttling, Low Power Mode) + rolling 15-minute post-mortem OOM culprit reconstruction |
| Which ports are exposed to my LAN? | `8 Network` | `oomtop ports --exposed --links` | Listener → PID → owner group, `0.0.0.0`/`::` exposure warnings, SSH/ngrok/cloudflared tunnels, and a Braille force-directed who-talks-to-whom graph |
| Keep parallel AI agents from colliding? | `0 Tools` → `Reservations` | `oomtop mcp` · `oomtop reserve --need 8G` | 10-tool stdio MCP server + short-lived SQLite RAM/VRAM leases deducted from `headroom` and `can_fit` |

The TUI automatically adapts its situational mode (`Calm`, `Pressure`, `Throttle`, `Working`, `Leftovers`, with
hysteresis so it never flickers) and badges tabs that have actionable findings — e.g. `5 Reclaim 5.8G`,
`3 Models 2`, `4 Sandboxes 4`, `8 Network ▲1`.

---

## 2 · Interactive TUI tour: all 10 views & clickable `▲`/`▼` column sorting

<img src="docs/media/tui-replay.gif" alt="oomtop process attribution across ranked groups, Reclaim, Sandboxes, Models and Processes views" width="100%">

<sub>Replay any recorded machine snapshot locally on macOS, Linux or Windows: <code>oomtop --replay fixtures/macos/m5-air-agents.json</code>.</sub>

### All 10 built-in views (`1`–`9` & `0`)

Switch views with number keys `1`–`9` and `0`, `Tab` / `Shift-Tab`, clicking a tab with the mouse, or pressing `↑`
from the top row to focus the tab bar (`←`/`→` to switch, `↓`/`Enter`/`Esc` to return). Press `Esc` anytime to go
back to your previous view and row like a browser back button (`Esc` never quits by accident).

| Key & Tab | Badge | What it shows | Sortable columns & key actions |
|---|---|---|---|
| **`1 Home`** | — | Situational ranked groups (`Ranked`), Your Things bar, per-core E/P CPU meters, split `Mem`/`Swp`/`GPU` bars, headline verdict, and scrollable split-pane group inspector | Click or `:sort` `NAME`, `KIND`, `STATE`, `MEM`, `CPU`, `AGE`, `STALE`, `BECAUSE` · `Enter` expand members · `i` explain rank · `x` stop · `z` suspend · `.` hide system |
| **`2 Processes`** | — | Every live OS process (flat table or `F5` / `t` parent-child tree) with owner attribution, Browser/Electron `[Sub-Role]` tags, footprint/PSS/private WS, GPU, swap, duty cycle, and idle rent | Click or `:sort` `PID`, `NAME`, `OWNER`, `KIND`, `MEM`, `GPU`, `SWAP`, `CPU`, `DUTY`, `RENT`, `AGE`, `STALE` · `/` query filter · `x` stop · `z` suspend |
| **`3 Models`** | Loaded count | Live model servers (Ollama, `llama.cpp`, `sd.cpp`, vLLM, LM Studio, MLX) + on-disk weight index (`GGUF`, `safetensors`, `MLX`), loaded status, quantization, context, active jobs, and duplicate sets | Click or `:sort` `NAME`, `FORMAT`, `SIZE`, `USED`, `LOADED`, `SERVER` · `x` gentle API unload (`keep_alive: 0` / `lms unload`) |
| **`4 Sandboxes`** | Active count | Container engines, VMs (Docker, OrbStack, Podman, Colima, Lima, Rancher Desktop, WSL2 `vmmemWSL`, Virtualization.framework, Firecracker, Seatbelt, bwrap), VM slack, cgroup limits + OOM ETAs, and loopback Kubernetes (`node → namespace → pod → container`) | Click or `:sort` `NAME`, `KIND`, `STATE`, `MEM`, `LIMIT`, `CPU`, `OOM` · inspect pod QoS, restarts & last termination reason |
| **`5 Reclaim`** | Est. GiB freeable | Ranked reclaim plan: idle build daemons, orphaned session leftovers, and idle model servers, showing estimated RAM freed (and swap freed separately) plus exact planned action | `r` / `x` confirm & reclaim · gentle unload first, then `SIGTERM` (second confirmation required for `SIGKILL`) |
| **`6 Timeline`** | — | Rolling 10-minute history in three sub-modes (`v` cycles): **List** sparklines, **Lifelines** (when each group lived and spiked), and **Strata** (stacked memory streamgraph with RAM ceiling, safety margin, OOM forecast trajectory, and time-brush; `s` toggles baseline) | `v` cycle List → Lifelines → Strata · `s` streamgraph baseline · `←`/`→` scrub history window |
| **`7 Map`** | — | Proportional 2D Braille treemap of memory: tile area = true RAM footprint, nested inner Braille boxes = member processes (e.g. `Chrome Helper (Renderer) ×13`), hatching density = staleness score, and small-tail summary (`"269 smaller · 2.4G · each ≤ 70.8M"`) | Click or arrow-navigate tiles · `Enter` inspect · `.` toggle system tiles · `b` re-bucket by owner/project/kind/sandbox |
| **`8 Network`** | `▲N` exposed | Listening TCP/UDP/Unix sockets mapped to PID + owner group, LAN exposure warnings (`0.0.0.0` / `::`), tunnels (`ssh -L`, `kubectl port-forward`, `ngrok`, `cloudflared`, `tailscale`), client × server matrix, and a deterministic D3-style Braille force-directed connection graph | Click or `:sort` `PORT`, `PROTO`, `OWNER`, `REACH`, `CLIENTS`, `UP`, `ROLE` · inspect live peer groups |
| **`9 Clean`** | — | CCleaner-style interactive `[✓]` / `[ ]` checkbox cleaner across **RAM** (orphans, 0-client servers, deleted-cwd/exe leftovers, stopped jobs, idle models/daemons), **Disk** (partial HF/Ollama shards, npm/pnpm/uv/pip/Cargo/Brew/NuGet caches, `>7d` crash/temp files, `state.db`), and **Idle VMs** | Click or `:sort` `SEL`, `AREA`, `TARGET`, `RECOVER`, `WHY SAFE / DETAILS` · `Space` toggle row · **`c` clean all** · **`a` cycle Safe → All → None** · **`A` toggle Safe / Aggressive** · `Enter`/`x` confirm & clean · `r` rescan |
| **`0 Tools`** | — | Zero-subcommand maintenance & diagnostic hub inside the TUI: **Startup Bloat Manager**, **Smart Model Slimmer**, **VM & Browser Sub-Roles**, **15m Post-Mortem Flight Recorder**, **Memory Reservations**, **Pressure Guard**, **Stale & Leftovers**, **Ports**, and **Doctor** | `1`–`9` or `↑`/`↓` + `Enter` to select tool · context actions (`d`/`e` toggle startup item, `x` delete cold/duplicate model or shrink idle VM, `+`/`-` manage reservations, `g` toggle Pressure Guard) |

### Clickable `▲` / `▼` data-type column sorting

Every tabular view (`1 Home`, `2 Processes`, `3 Models`, `4 Sandboxes`, `8 Network`, and `9 Clean`) supports
direct mouse-click sorting on column headers as well as keyboard sorting:

- **Click once** on any column header to sort by that column in its natural direction (largest-first `▼` for memory,
  CPU, duty, rent, staleness, age, counts and recoverable bytes; A→Z / lowest-first `▲` for names, kinds, PIDs and
  port numbers).
- **Click the active column again** to toggle ascending (`▲`, or `^` in `--ascii`) ↔ descending (`▼`, or `v` in
  `--ascii`).
- **True data-type comparators with `NULLS LAST`**: columns never sort numbers lexicographically (`10.5G` always
  sorts above `950M`, port `80` before `8080`, `PID 92` before `PID 1024`), strings sort case-insensitively with
  deterministic tie-breakers, and unavailable / empty cells (`n/a`, `—`) always sink to the bottom in both
  ascending and descending order.
- **Keyboard equivalents**: `:sort <column> [asc|desc]` (e.g. `:sort mem desc`, `:sort stale desc`, `:sort name asc`,
  `:sort default` to restore situational ranking) or `F6` (`SortBy`).

---

## 3 · True memory accounting & cross-platform measurement matrix

<table>
<tr>
<td width="50%" valign="top">

### Why `RSS` lies for local AI
- **Double-counts shared libraries**: twenty Electron/Python helpers sharing 300 MiB of frameworks look like 6 GiB of RSS.
- **Misses GPU / Metal unified memory**: a 10 GiB GGUF/MLX model mapped through Metal on Apple Silicon can report tiny RSS while holding 10 GiB of physical RAM.
- **Hides compressed & swapped pages**: when your laptop compresses 8 GiB or spills 6 GiB to swap, RSS drops even though those pages still belong to the process and count toward OOM/Jetsam.

</td>
<td width="50%" valign="top">

### How `oomtop` draws memory
The `Mem[…]` bar splits physical RAM by what truly holds it — using distinct glyphs so it reads even on monochrome terminals (`NO_COLOR` / `--ascii`):
- `|` **Apps** (anonymous + resident working set)
- `#` **GPU / Metal** (wired accelerator allocations)
- `*` **Compressed** (macOS VM compressor / Linux zswap & zram)
- `=` **Wired / Kernel** (non-pageable kernel memory)
- `.` **Cache** (reclaimable page/file cache)

Every metric carries `{ value, source, quality }` (`exact`, `estimate`, or `unavailable(reason)` — never a fake `0`).

</td>
</tr>
</table>

### Cross-platform collector matrix (macOS · Linux · Windows)

| Signal | macOS 11+ (Apple Silicon & Intel) | Linux (`x86_64` & `aarch64`, glibc ≥ 2.28 & musl) | Windows 10/11 (`x86_64` & `ARM64`) |
|---|---|---|---|
| **Per-process real memory** | `phys_footprint` via `proc_pid_rusage(RUSAGE_INFO_V4)` (includes Metal allocations & compressed pages; matches Activity Monitor / `top` within ~0.2 %) | `Pss` + `SwapPss` via `/proc/<pid>/smaps_rollup` (proportional share of shared mappings; budget-capped rotation on huge process tables) | `WorkingSetPrivateSize` + `PagefileUsage` via `NtQuerySystemInformation(SystemProcessInformation)` (matches Task Manager *Active private working set*) |
| **Host RAM, compressed & swap/commit** | `host_statistics64(HOST_VM_INFO64)`, `sysctl vm.swapusage`, plus APFS VM-volume free space as the real macOS dynamic swap ceiling | `/proc/meminfo` (`MemAvailable`, `Cached`, `Slab`), `/sys/module/zswap` + `/sys/block/zram*` compressed totals, `/proc/swaps`, cgroup v2 `memory.current`/`memory.max` | `GlobalMemoryStatusEx` + `GetPerformanceInfo` system **Commit Charge** (`CommitTotal` / `CommitLimit`) and pagefile utilization |
| **GPU, VRAM & unified budget** | Runtime-linked `IOReport` GPU active residency & watts + `MTLCreateSystemDefaultDevice` `recommendedMaxWorkingSetSize` (`sysctl iogpu.wired_limit_mb` override aware); `IOAccelerator` on Intel Macs | Runtime `dlopen("libnvidia-ml.so.1")` NVML (per-PID VRAM, utilization, clocks, watts, thermals on glibc) + `/proc/<pid>/fdinfo` DRM (`amdgpu`, `i915`, `xe`) | Runtime `dxgi.dll` (`IDXGIAdapter3::QueryVideoMemoryInfo` local VRAM usage & OS budget) + runtime `nvml.dll` per-process NVIDIA VRAM & thermals |
| **CPU topology & E/P cores** | Per-core `host_processor_info` tagged **E** / **P** via `hw.perflevel*` (`Mac17,*` M5 through M1 + Intel) | `/proc/stat` per-core utilization + ARM64 `cpu_capacity` heterogeneous **E** / **P** core tagging + `/proc/cpuinfo` brand | `NtQuerySystemInformation(SystemProcessorPerformanceInformation)` per-logical-core usage + heterogeneous efficiency class detection |
| **Pressure, thermals & power** | `kern.memorystatus_level`, `NSProcessInfo` thermal state, IOReport CPU/GPU/ANE package watts & P/E cluster clocks, `pmset` **Low Power Mode** & battery | PSI (`/proc/pressure/memory`, `cpu`, `io` `some`/`full` avg10/60) with `MemAvailable` fallback when `CONFIG_PSI=n`; `/sys/class/thermal`, `powercap` RAPL watts, battery | Commit-limit & available-RAM pressure grading, `GetSystemPowerStatus` AC/battery/saver state, NVML GPU thermals/clocks |
| **OOM thresholds & kill history** | macOS Jetsam pressure ceiling + VM swap ceiling + Jetsam diagnostic event scanner | Kernel OOM, `systemd-oomd`, `earlyoom`, cgroup `memory.events` (`oom_kill`), `dmesg`/journal kernel OOM parser | Windows system Commit Limit exhaustion trajectory + per-container Docker/WSL OOM exit state |
| **Process attribution & sandboxes** | `responsibility_get_pid_responsible_for_pid`, `.app` bundle IDs, `dlsym` `sandbox_check` (Seatbelt), Virtualization.framework, OrbStack/Colima/Lima/Rancher/Docker | cgroup v2 hierarchy, Linux namespaces (`/proc/<pid>/ns/*`), Docker/Podman sockets, Firecracker, `bubblewrap`, loopback Kubernetes | PEB command line / working directory / allowlisted env markers, MSIX package identity, `\\.\pipe\docker_engine`, `vmmemWSL` + `%USERPROFILE%\.wslconfig`, Hyper-V `vmwp` |
| **Listening ports & local links** | `proc_pidfdinfo` TCP/UDP listeners + connected peers + Unix domain socket peer attribution | `/proc/net/{tcp,tcp6,udp,udp6,unix}` inode-joined per network namespace | IP Helper `GetExtendedTcpTable` / `GetExtendedUdpTable` owner-PID socket mapping |
| **Startup & login items** | `~/Library/LaunchAgents`, `/Library/LaunchAgents`, `/Library/LaunchDaemons` | `~/.config/autostart`, `/etc/xdg/autostart`, `~/.config/systemd/user` | User `Startup` folder + `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` |
| **TOCTOU-safe stop / suspend** | Re-verifies `(pid, start_time_ms)` immediately before `SIGTERM` / `SIGKILL` / `SIGSTOP` / `SIGCONT` | Re-verifies `(pid, start_time_ms)` from `/proc/<pid>/stat` right before signaling | Holds `OpenProcess` `HANDLE`, verifies `GetProcessTimes` creation timestamp before `WM_CLOSE` / `TerminateProcess` / `NtSuspendProcess` |

---

## 4 · Process attribution & Browser / Electron sub-roles ("Things, not PIDs")

A modern developer workstation routinely runs 600–1,200 processes. `oomtop` attributes every single PID into
**exactly one owner group** with an explicit confidence (`high`, `medium`, `low`) and attribution trail (`i` in
the TUI shows why a group is ranked and how its members were grouped):

1. **AI Coding Agent Sessions (`agent_session`)**: Claude Code, Codex, Cursor Agent, Aider, Gemini CLI,
   Antigravity (`agy`), Goose, Windsurf, Cline, Continue, OpenHands, SWE-agent — grouped *per session* (`Claude Code #1`,
   `Claude Code #2`) using allowlisted session environment markers (hashed in memory, never stored raw), process
   ancestry, and a local 30-day SQLite lineage journal. If an agent session exits and leaves a stray `node`,
   `pytest`, `cargo` or MCP child behind (`ppid` re-parented to `1`), `oomtop` flags it as **`orphaned: left by the
   Claude Code session that ended 3h ago`**.
2. **Local Model Servers (`model_server`)**: Ollama, `llama.cpp` (`llama-server`, `llama-cli`),
   `stable-diffusion.cpp` (`sd-server`), vLLM, LM Studio, MLX (`mlx_lm.server`), TGI, ComfyUI. Loopback-only HTTP
   probes (`127.0.0.1`, ≤ 200 ms shared budget, disabled with `--offline`) enrich groups with loaded model names,
   quantization, context length, VRAM/RAM split, and whether an inference job is actively running.
3. **Sandboxes, VMs & Local Kubernetes (`sandbox`)**: Docker Desktop, OrbStack, Podman, Colima, Lima, Rancher
   Desktop, WSL2 (`vmmemWSL` correlated with `.wslconfig` memory caps), Apple `Virtualization.framework`,
   Firecracker, `bubblewrap`, macOS Seatbelt sandboxes, and local loopback Kubernetes clusters (`kind`, `k3d`,
   `minikube`, Docker Desktop, OrbStack, Rancher Desktop — queried strictly over loopback HTTP/HTTPS using only the
   kubeconfig's cluster CA, never executing `exec` auth plugins or touching remote clusters). Computes **VM slack**
   (RAM held by a guest VM that no container inside it is using).
4. **Build Daemons & Toolchains (`build_daemon`)**: `GradleDaemon`, `KotlinCompileDaemon`, Bazel, Buck2, `sccache`,
   `cargo`/`rustc`, Next.js / Vite / Webpack / Turbopack / Nx watchers. Active IDE language servers (`rust-analyzer`,
   `tsserver`, `pyright`, `gopls`, `clangd`, `jdtls`, `watchman`) and daemons under 60 s old are automatically
   protected from premature idle-reclaim suggestions.
5. **Browser & Electron Helper Sub-Roles (`app`)**: Inside multi-process browsers (Chrome, Arc, Brave, Edge,
   Firefox, Safari) and Electron apps (VS Code, Cursor, Slack, Discord, Notion, Obsidian), `oomtop` classifies
   child helpers into **`[GPU Process]`**, **`[Extension Host]`**, **`[Renderer]`**, **`[WebContent Tab]`**,
   **`[Network Service]`**, **`[Audio/Utility]`**, and **`[Language Server]`** so you can immediately tell whether
   an editor's 4 GiB is in one runaway extension host or twenty renderer tabs.

### Teach `oomtop` your own tools (`~/.config/oomtop/rules.d/*.toml`)

```toml
[[group]]
kind = "agent_session"                        # agent_session | app | model_server | sandbox | build_daemon | system | other
label = "My Internal Agent"
match.exe = ["my-agent"]
match.script = ["**/my-agent/dist/cli.js"]    # matches node/python wrapper launches
match.env = ["MY_AGENT_SESSION_ID"]           # must also be listed in privacy.marker_allowlist
session_key = "env:MY_AGENT_SESSION_ID"       # one group per live session (value is SHA-256 hashed)
priority = 10
protected = false
```

---

## 5 · Headroom, model file sizing & cross-agent memory reservations

<img src="docs/media/headroom.gif" alt="oomtop headroom --need 13G answers No (exit 4), 8G answers Yes after reclaiming two idle daemons (exit 3), 2G answers Yes (exit 0)" width="100%">

### How headroom is calculated

$$\text{headroom} = \text{available\_now} - \text{safety\_margin} - \text{active\_reservations}$$

- **`available_now`**: what the OS can actually hand to a new allocation right now without thrashing (macOS free +
  reclaimable file cache bounded by memorystatus pressure; Linux `MemAvailable` or cgroup v2 `memory.max -
  memory.current`; Windows available physical RAM bounded by remaining system Commit Limit).
- **`safety_margin`**: `max(1.5 GiB, 8% of RAM or cgroup limit)` by default (`headroom.min_margin`,
  `headroom.margin_pct`), boosted by `+50%` (`headroom.pressure_boost_pct`) whenever host memory pressure is elevated
  or swap is actively growing.
- **Accelerator budget check**: on unified-memory Apple Silicon, GPU-resident loads are also checked against Metal's
  `recommendedMaxWorkingSetSize` (`iogpu.wired_limit_mb`); on discrete NVIDIA/AMD/Intel GPUs, `--gpu SIZE` (or
  `--offload gpu`) checks per-device free VRAM without double-charging host RAM.

### Header-only model sizing (`--model PATH`)

Point `--model` at a `.gguf` file or a Hugging Face / safetensors / MLX directory. `oomtop` reads **only file
headers and `config.json` / `*.index.json`** (never multi-gigabyte weight tensors) to compute:

$$\text{need} = \text{weights} + \text{KV cache}(\text{layers}, \text{KV heads / MLA}, \text{ctx}, \text{kv\_type}, \text{parallel}) + \text{compute buffer overhead}$$

Supports GGUF v2/v3, single-file and sharded `model.safetensors.index.json` (without double-counting legacy `.bin`
files), MLX directories, DeepSeek/Kimi Multi-head Latent Attention (MLA) KV dimensions, hybrid SSM/Mamba/DeltaNet
`layer_types`, and diffusion `model_index.json` pipelines:

```sh
# Gate a server launch in shell scripts using deterministic exit codes:
oomtop headroom --model ~/models/qwen2.5-14b-q4_k_m.gguf --ctx 16384 --kv-type q8_0 && ./start-server.sh
```

| Exit code | Verdict | Meaning |
|---:|---|---|
| `0` | **`yes`** | Fits comfortably right now within both host RAM headroom and GPU/Metal budget |
| `3` | **`yes_after_reclaim`** | Fits if you stop the named idle candidates (prints exact groups and estimated GiB each frees) |
| `4` | **`no`** | Does not fit even after reclaiming all safe idle candidates (prints exact RAM/VRAM shortfall) |
| `1` / `2` | error / usage | Could not measure required source (`1`) or invalid CLI flag/argument (`2`) |

### Cross-agent memory reservations (`oomtop reserve` & MCP `reserve_memory`)

When two AI coding agents call `can_fit` at the same second, both might see `10 GiB` of headroom, both start loading
an `8 GiB` model, and together crash the machine into OOM. Short-lived reservations solve the race:

```console
$ oomtop reserve --need 8G --gpu 8G --ttl 90s --owner claude-code --note "loading qwen2.5-14b"
$ oomtop reserve --list
$ oomtop reserve --release claude-code
```

Leases live in `$XDG_STATE_HOME/oomtop/state.db`, are clamped to `5s..1h` so a crashed agent's lease auto-expires,
and are immediately deducted from `oomtop headroom`, the TUI header, and MCP `get_headroom` / `can_fit`.

---

## 6 · Safe reclaim, slowdown diagnosis (`why`), OOM forecast & 15m flight recorder

<img src="docs/media/reclaim.gif" alt="oomtop reclaim --dry-run lists GradleDaemon ≈3.0 GiB and KotlinCompileDaemon ≈2.7 GiB, total ≈5.8 GiB; oomtop why reports nothing wrong" width="100%">

### Gentle-first `oomtop reclaim` (`5 Reclaim`)

- **Targets only idle, regenerable work**: idle build daemons, orphaned children of ended agent sessions, and idle
  model servers — sorted largest estimated RAM gain first (swap freed is shown separately, never conflated with RAM).
- **Adapter-native unload before signals**: Ollama models unload via `POST /api/generate {"keep_alive": 0}`, LM
  Studio models via `lms unload`, keeping the server daemon alive while freeing gigabytes of weights.
- **Two-stage confirmation & TOCTOU protection**: `SIGTERM` (or Windows `WM_CLOSE`) is sent to the group root only
  after confirmation (or `--yes`) and after re-verifying `(pid, start_time)`. `SIGKILL` is **never** sent
  automatically — even `--yes` will not escalate to `SIGKILL` without a second interactive confirmation.
- **Hard-protected**: `oomtop` itself, your terminal/shell ancestry, the calling agent session, system processes,
  other users' processes, active IDE language servers, and every name in `protected.names`. (`z` / `SIGSTOP`
  suspends CPU only and is never counted as memory reclaim.)

### `oomtop why` & `oomtop why --last-oom` (15-minute black-box flight recorder)

- **`oomtop why`** ranks live causes of slowness or instability with concrete evidence and a one-line fix:
  1. **Imminent OOM forecast** (steady ≥ 2 min linear trend with $R^2 \ge 0.6$ and ETA < 30 min toward kernel OOM,
     `systemd-oomd`, `earlyoom`, macOS Jetsam, or Windows commit limit — naming the likely victim; single allocation
     spikes never false-alarm).
  2. **Swap storm** (sustained swap-out / page-in thrashing rate in MiB/min).
  3. **Memory pressure / PSI** (`Warn` / `Critical` memorystatus, Linux PSI `some`/`full` stall %, Windows commit saturation).
  4. **Thermal & GPU clock throttling under load** (reported *only* when cores/GPU are ≥ 50 % active and clocks drop
     below 80 % — idle power-saving down-clocks on Apple Silicon or modern laptops never trigger false warnings).
  5. **Low Power Mode / Battery Saver**, low battery adapter wattage, and sustained CPU saturation.
- **`oomtop why --last-oom`** reads `oomtop`'s rolling 15-minute `< 250 KiB` SQLite ring buffer (`flight_frame`,
  1 frame every 5 s while TUI/`serve`/`guard` runs) to reconstruct **post-mortem OOM culprits**: lowest available
  RAM timestamp, peak swap rate, kernel/Jetsam kill records, and the exact groups that spiked in memory or vanished
  right before the dip.
- **`oomtop guard`** runs a lightweight foreground watchdog (`--warn-eta 3m`) firing native desktop alerts (macOS
  Notification Center, Linux `notify-send`, Windows balloon notification) and, with `--auto-unload-models`, gently
  unloading idle Ollama / LM Studio weights on `Critical` pressure without killing any process.

---

## 7 · Smart Clean (`9 Clean` & `oomtop clean`) — CCleaner-style RAM, cache & VM sweep

<img src="docs/media/clean.gif" alt="Inside oomtop: 9 Clean interactive checkbox sweep across RAM orphans, disk caches and idle VMs, plus 0 Tools hub launching Startup Manager, Model Slimmer and OOM Flight Recorder without subcommands" width="100%">

Inspired by classic CCleaner — rebuilt safely for modern AI & developer machines without touching browser cookies,
personal documents, source code, or active builds.

### Interactive `9 Clean` in the TUI or `oomtop clean` on the CLI

```console
$ oomtop clean --dry-run                       # Analyze only: categorized RAM + Disk report, changes nothing
$ oomtop clean --ram                           # Clean orphan/abandoned RAM targets only (interactive [y/N])
$ oomtop clean --disk                          # Clean regenerable AI/dev disk caches only
$ oomtop clean --aggressive --containers       # Include >12h stale agent sessions, >14d build caches & exited containers
```

Inside **`9 Clean`**:
- **`Space`** toggles `[✓]` / `[ ]` on the selected target; header shows live `Checked: N items · ≈X GiB RAM + Y GiB Disk · Headroom: before → after`.
- **`c`** selects and prompts to **clean all** discovered items in one keystroke (`y` confirms, `n`/`Esc` cancels).
- **`a`** cycles selection presets: **`Safe` → `All` → `None`**.
- **`A`** toggles scan scope between **`Safe`** (default zero-disruption targets) and **`Aggressive`** (adds `>12h` idle agent sessions, extra duplicate project servers, and `>14d` IDE/build caches).
- **`Enter` / `x`** runs the checked plan after confirmation and reports measured **before → after** RAM and disk bytes recovered.

### What Smart Clean scans & safety invariants

| Area | Targets discovered | Default scope | Safety guard |
|---|---|---|---|
| **RAM: Orphans & Broken Leftovers** | Orphaned children of ended agent sessions; idle processes whose working directory (`cwd`) was deleted or whose binary was deleted/upgraded on disk; forgotten `Ctrl-Z` stopped (`T`) jobs | `Safe` `[✓]` | Protected/system/other-user/current-terminal processes excluded; `(pid, start_time)` re-verified |
| **RAM: 0-Client Local Servers** | Abandoned dev/model/MCP servers & stale SSH/kubectl tunnels listening ≥ 1 h with **zero** connected clients | `Safe` `[✓]` | Apps, live agent sessions, and sandboxes that listen idle by design are excluded |
| **RAM: Idle Model Weights & Build Daemons** | Loaded Ollama / LM Studio models with 0 active requests (unloaded gently via API); idle `GradleDaemon` / `KotlinCompileDaemon` / build workers | `Safe` `[✓]` | Active jobs & active LSPs (`rust-analyzer`, `tsserver`, `pyright`, `gopls`, `clangd`, `jdtls`) are skipped |
| **RAM: Stale Sessions & Duplicates** | Agent sessions with transcripts untouched `> 12 h`; duplicate dev servers running in the same git project | `Aggressive` | Never checked in default `Safe` mode; requires `--aggressive` or `A` in `9 Clean` |
| **Disk: Partial Model Shards** | Abandoned `.incomplete` / `.part` downloads in Hugging Face (`$HF_HUB_CACHE`), Ollama (`~/.ollama/models`), and LM Studio (`~/.lmstudio/models`) untouched `≥ 1 h` | `Safe` `[✓]` | Active downloads (`mtime < 1 h`) and complete model weights are never touched |
| **Disk: Package Download Caches** | Regenerable tarball/wheel HTTP caches for `npm` (`~/.npm/_cacache`), `pnpm`, `uv`, `pip`, `Cargo` (`.crate` archives), `Homebrew`, and `NuGet` | `Safe` `[✓]` | Installed packages (`node_modules`, `.venv`, `~/.cargo/bin`, Cellar) are untouched; lockfile freshness guard |
| **Disk: Old Crash Logs, Temp & DB** | User crash/hang logs `> 7 d`, stale AI/dev temp dirs in `$TMPDIR`/`%TEMP%` `> 7 d`, and `oomtop` SQLite `state.db` `VACUUM` | `Safe` `[✓]` | Strict `symlink_metadata` (never follows or deletes symlinks); current-user UID verified |
| **VMs & Containers** | Running container VMs (`Colima`, `OrbStack`, `Rancher Desktop`, `Podman Machine`, `Lima`, `WSL2`) holding RAM with **0 running containers**; exited Docker/Podman containers (`--containers`) | Unchecked / `--containers` | Uses native graceful CLI (`colima stop`, `orbctl stop`, `rdctl shutdown`, `wsl --shutdown`) |

---

## 8 · Zero-subcommand `0 Tools` hub

Press **`0`** inside `oomtop` (or open `Ctrl-K` / `:`) to run every specialized tool in-place without leaving the TUI:

1. **Startup & Login Bloat Manager (`oomtop startup`)**: Audits macOS `LaunchAgents`/`LaunchDaemons`, Linux
   `systemd --user` & XDG `autostart`, and Windows `Startup` folder & `HKCU\...\Run` entries. Joins each entry with
   its **live RAM footprint**, CPU duty cycle, and broken/uninstalled executable status, and lets you safely disable
   or re-enable user-owned login items (`d`/`e` in TUI, `--disable ID` / `--enable ID` on CLI) without touching OS
   system daemons.
2. **Smart Model Slimmer & Fit Advisor (`oomtop models --slim`)**: Indexes model weights across Hugging Face,
   Ollama, LM Studio, `llama.cpp` and `models.folders`; finds **exact byte-size + edge-hashed duplicate copies**
   across tools, flags **cold models** unused for `≥ 30` days (`--cold-days`), computes the maximum context length
   that fits your current RAM/Metal/VRAM budget, recommends quantizations (`Q4_K_M`, `--kv-type q8_0`) for oversized
   models, and safely deletes unloaded duplicates/cold weights after confirmation.
3. **VM RAM Shrinker & Browser / Electron Sub-Role Inspector**: Side-by-side breakdown of idle container VMs (and
   how much host RAM shutting down or shrinking each VM recovers) plus per-app Browser & Electron helper sub-role
   totals (`[GPU Process]`, `[Extension Host]`, `[Renderer]`, `[WebContent Tab]`, `[Language Server]`).
4. **15-Minute Post-Mortem OOM Flight Recorder (`oomtop why --last-oom`)**: Timeline and culprit table from the
   rolling `state.db` black-box ring buffer.
5. **Cross-Agent Memory Reservations (`oomtop reserve`)**: View, create (`+`), and release (`x`) active RAM/VRAM
   leases live inside the TUI.
6. **Memory Pressure Guard (`oomtop guard`)**: Toggle live desktop OOM ETA alerts and gentle idle-model
   auto-unloading directly from your session.
7. **Staleness & Session Leftovers (`oomtop stale`)**: Ranked table of abandoned groups (`score 0..1`, idle rent in
   `GiB·h`, deleted `cwd`/binary, ended-session cohorts, duplicate project instances).
8. **Listening Ports & Exposure Audit (`oomtop ports`)**: Quick security & conflict audit of `0.0.0.0`/`::` exposed
   dev/model/MCP servers, port conflicts, and public tunnels.
9. **System & Terminal Capability Doctor (`oomtop doctor`)**: Live inspection of every OS collector (`available`,
   `partial`, `unavailable(reason)`), terminal protocols (truecolor, Kitty keyboard, OSC 11, SGR mouse, DECRQM),
   active config layers, and SQLite state health.

---

## 9 · MCP server for AI coding agents (`oomtop mcp`)

<img src="docs/media/mcp.gif" alt="An MCP client calls can_fit for 13 GB and gets a structured 'no, short by 1.8 GiB even after reclaiming 5.8 GiB'; suggest_reclaim lists the two daemons" width="100%">

Let Claude Code, Codex, Cursor, Gemini CLI or Claude Desktop check memory *before* pulling a 14B model, spawning
four cargo/gradle builds, or launching a container cluster. `oomtop mcp` speaks JSON-RPC (`2025-06-18`) over stdio,
is **read-only by default**, and samples on demand (0 % CPU while idle).

### Connect in one command

```console
# Claude Code (project or user scope)
$ claude mcp add oomtop -- oomtop mcp
$ claude mcp add --scope user oomtop -- oomtop mcp
```

For **Cursor** (`.cursor/mcp.json`), **Claude Desktop** (`claude_desktop_config.json`), or **Gemini CLI**
(`settings.json`):

```json
{
  "mcpServers": {
    "oomtop": { "command": "oomtop", "args": ["mcp"] }
  }
}
```

For **Codex** (`~/.codex/config.toml`):

```toml
[mcp_servers.oomtop]
command = "oomtop"
args = ["mcp"]
```

### All 10 MCP tools

Every tool returns validated `structuredContent` (with a full `outputSchema`) plus human-readable text, with all
command-line secrets redacted and UUID/secret group IDs exported as `redacted-<8 hex>`:

| Tool | Mode | Arguments | Returns |
|---|---|---|---|
| `get_headroom` | Read-only | — | Available RAM, safety margin, active reservations, net headroom, GPU/Metal budget, pressure, swap trend, OOM forecast |
| `can_fit` | Read-only | `bytes` \| `size` (`"13G"`) \| `model_path`; optional `gpu_resident`, `label` | `yes` / `yes_after_reclaim` (exact groups & gain) / `no` (shortfall), `valid_for_s: 10`, `expires_at_ms` |
| `top_consumers` | Read-only | `by`: `footprint` \| `gpu` \| `cpu`; optional `n` | Top N memory, GPU/VRAM, or CPU owner groups |
| `list_groups` | Read-only | optional `kind`, `limit` | Attributed agent sessions, apps, model servers, sandboxes & build daemons with member counts and totals |
| `list_model_servers` | Read-only | — | Running model servers (Ollama, `llama.cpp`, `sd.cpp`, vLLM, LM Studio, MLX) and currently loaded models |
| `list_sandboxes` | Read-only | — | Containers, VMs, VM slack, cgroup limits, and local loopback Kubernetes pods |
| `explain_slowdown` | Read-only | — | Ranked slowdown/pressure causes with measured evidence and suggested fixes |
| `suggest_reclaim` | Read-only | — | Safe idle candidates (build daemons, orphans, idle model servers) and estimated RAM/swap gain; **zero side effects** |
| `reclaim` | `--allow-actions` | `group_ids` | Sends an **MCP elicitation prompt to the human user** listing exact PIDs & gains; executes gentle unload / `SIGTERM` (never `SIGKILL`) only if accepted, then re-measures outcomes |
| `reserve_memory` | `--allow-actions` | `size`/`bytes`, `gpu_size`/`gpu_bytes`, `ttl_s`?, `owner`?, `note`?, `release`?, `list`? | Acquires, lists, or releases short-lived (`5s`..`1h`) cross-agent RAM/VRAM leases in `state.db` |

Full MCP protocol details and JSON-RPC test snippets: [docs/mcp.md](docs/mcp.md).

---

## 10 · HTTP JSON API, Prometheus `/metrics` & scriptable snapshots

Need local Grafana/Prometheus dashboards or custom shell automation?

```console
$ oomtop serve                                 # binds 127.0.0.1:9469 (loopback-only by default, Host-header checked)
$ oomtop json --compact | jq '.memory'         # single redacted schema_version=1 snapshot
$ oomtop ndjson --interval 2s --count 30       # streaming newline-delimited JSON snapshots (min 250ms)
```

| `oomtop serve` route | Format | Description |
|---|---|---|
| `GET /healthz` | JSON | `200 OK` when sampler is fresh; `503 Service Unavailable` if sampling has stalled |
| `GET /api` | JSON | Index of available HTTP endpoints |
| `GET /api/snapshot` (`/snapshot`) | JSON | Redacted `schema_version: 1` full host + group + process + sandbox + model-server snapshot |
| `GET /api/headroom` (`/headroom`) | JSON | Live headroom, safety margin, active reservations, GPU budgets, and reclaimable total |
| `GET /api/why` (`/why`) | JSON | Ranked slowdown/pressure causes and evidence |
| `GET /metrics` | Prometheus | Host gauges + per-group series aggregated by `(kind, label)` (capped at ≤ 50 group series with `(other)` folding — never unbounded per-PID cardinality) |

---

## 11 · Installation & release channels (`v0.3.0`)

`oomtop` ships as a single self-contained native binary across **macOS 11+ (`universal2`: Apple Silicon `arm64` +
Intel `x86_64`)**, **Linux (`x86_64` & `aarch64`, both `glibc ≥ 2.28` with runtime NVML and fully static `musl`)**,
and **Windows 10/11 (`x86_64` & `ARM64`)**. Every release archive is covered by `SHA256SUMS` and signed GitHub SLSA
build-provenance attestations.

| Channel | Command | Status (`v0.3.0`) |
|---|---|---|
| **Homebrew** (macOS & Linux) | `brew install iprajax/oomtop/oomtop` | **Live (`0.3.0`)** |
| **PyPI / `uvx` / `pipx`** (7 binary wheels) | `uvx oomtop` · `uv tool install oomtop` · `pipx install oomtop` | **Live (`0.3.0`)** |
| **crates.io** | `cargo install oomtop-cli --locked` | **Live (`0.3.0`)** |
| **cargo-binstall** (prebuilt archive) | `cargo binstall oomtop-cli` | **Live (`0.3.0`)** |
| **Unix install script** (SHA-256 verified) | `curl -fsSL https://github.com/iprajax/oomtop/releases/latest/download/install.sh \| sh` | **Live (`v0.3.0`)** |
| **Windows install script** (SHA-256 verified) | `powershell -c "irm https://github.com/iprajax/oomtop/releases/latest/download/install.ps1 \| iex"` | **Live (`v0.3.0`)** |
| **Debian / Ubuntu `.deb`** (`amd64`, `arm64`) | `sudo apt install ./oomtop_0.3.0-1_amd64.deb` (from [GitHub Releases](https://github.com/iprajax/oomtop/releases/latest)) | **Live (`v0.3.0`)** |
| **Fedora / RHEL / Rocky `.rpm`** (`x86_64`, `aarch64`) | `sudo dnf install ./oomtop-0.3.0-1.x86_64.rpm` (from [GitHub Releases](https://github.com/iprajax/oomtop/releases/latest)) | **Live (`v0.3.0`)** |
| **Docker / GHCR** (`linux/amd64`, `linux/arm64`) | `docker run --rm --pid=host --gpus all ghcr.io/iprajax/oomtop:0.3.0 json` | **Live (`0.3.0` & `latest`)** |
| **Nix flake** | `nix run github:iprajax/oomtop` · `nix profile install github:iprajax/oomtop` | **Live** |
| **`mise` / `ubi` / `eget`** | `mise use -g github:iprajax/oomtop` · `eget iprajax/oomtop --to ~/.local/bin` | **Live (`v0.3.0`)** |
| **Scoop / WinGet manifests** | `scoop install https://raw.githubusercontent.com/iprajax/oomtop/main/packaging/scoop/oomtop.json` (`packaging/winget/` ready) | **Live manifest (`0.3.0`)** |
| **From source** (Rust ≥ 1.89) | `git clone https://github.com/iprajax/oomtop && cd oomtop && cargo install --path crates/oomtop-cli --locked` | **Live** |
| **Browser Live Terminal** (zero install) | Open [prajax.com/oomtop/#terminal](https://prajax.com/oomtop/#terminal) | **Live (`v0.3.0`)** |

Verify any downloaded release artifact or container image:

```console
$ shasum -a 256 -c --ignore-missing SHA256SUMS
$ gh attestation verify oomtop-0.3.0-universal-apple-darwin.tar.gz --repo iprajax/oomtop
$ gh attestation verify oci://ghcr.io/iprajax/oomtop:0.3.0 -R iprajax/oomtop
```

Linux `gnu` vs static `musl` guide, Docker `--pid=host` / `--gpus all` recipes, and upcoming registry status (`npm`,
`AUR`, MCP Registry): [docs/INSTALL.md](docs/INSTALL.md).

---

## 12 · Complete CLI cheat-sheet & keyboard / mouse reference

### CLI subcommands

```console
$ oomtop                                       # interactive 10-view TUI (or linear output with --plain / pipes)
$ oomtop headroom [--need 13G | --model PATH]  # fit verdict; exit 0 yes · 3 after reclaim · 4 no (flags: --ctx, --kv-type, --parallel, --offload, --gpu, --json)
$ oomtop why [--last-oom] [--json]             # ranked slowdown/pressure causes, or 15m post-mortem OOM flight recorder
$ oomtop clean [--dry-run] [--ram] [--disk]    # CCleaner-style Smart Clean (flags: --aggressive, --containers, --yes, --wait, --json)
$ oomtop reclaim [--dry-run] [--yes]           # stop/unload idle daemons, orphans & idle models (flags: --groups, --wait, --json)
$ oomtop startup [--disable ID | --enable ID]  # cross-OS login bloat audit & safe user-item toggle (flags: --user-only, --json)
$ oomtop models [--slim] [--cold-days 30]      # on-disk model index, duplicates, cold weights & quantization fit advisor (--no-hash, --json)
$ oomtop reserve [--need 8G] [--gpu 8G]        # cross-agent RAM/VRAM lease (--ttl 60s, --owner, --note, --list, --release, --json)
$ oomtop guard [--warn-eta 3m]                 # OOM ETA desktop notifications + optional --auto-unload-models (--interval, --once, --json)
$ oomtop stale [--limit 10] [--json]           # abandoned processes, ended-session cohorts & duplicate project servers
$ oomtop ports [--exposed] [--links] [--json]  # listening ports → PID → owner group, exposure warnings, tunnels & peer links
$ oomtop sandboxes [--json]                    # containers, VMs, VM slack, cgroup OOM ETAs & loopback Kubernetes tree
$ oomtop ns [--json]                           # Linux namespace sets compared against oomtop's own namespaces
$ oomtop json [--compact]                      # one redacted schema_version=1 snapshot
$ oomtop ndjson [--interval 2s] [--count N]    # stream of redacted snapshots
$ oomtop serve [--listen 127.0.0.1:9469]       # HTTP JSON + Prometheus /metrics (--allow-host NAME)
$ oomtop mcp [--allow-actions]                 # stdio MCP server for AI coding agents
$ oomtop doctor [--no-probe] [--json]          # collector availability, reasons, terminal capabilities & config check
$ oomtop config <init|edit|print|validate|set|unset|schema>
$ oomtop theme <list|preview|check|import|export>
$ oomtop keys list [--conflicts] [--preset default|vim|emacs|htop]
$ oomtop profile <show|export|reset|stats>
```

**Global flags** (accepted anywhere): `--config PATH` (`OOMTOP_CONFIG`), `--no-learn` (`OOMTOP_NO_LEARN=1`),
`--plain`, `--ascii`, `--theme NAME`, `--color auto|truecolor|256|16|none`, `--offline`, `--replay FIXTURE`,
`--set KEY=VALUE` (repeatable). Full flag-by-flag reference: [docs/cli.md](docs/cli.md).

### TUI keyboard & mouse shortcuts

Four built-in keymap presets (`default`, `vim`, `emacs`, `htop` via `keys.preset` or `,` settings) plus custom
remapping in `~/.config/oomtop/keymap.toml`:

| Action | Keys / Mouse |
|---|---|
| **htop F-keys** (all presets) | `F1` Help · `F2` Setup · `F3` Search · `F4` Filter · `F5` Tree · `F6` SortBy · `F7` Why · `F8` Reclaim · `F9` Stop · `F10` Quit *(on macOS use `fn`+F-key or the letter keys below)* |
| **Switch views (`1`–`9`, `0`)** | `1` Home · `2` Processes · `3` Models · `4` Sandboxes · `5` Reclaim · `6` Timeline · `7` Map · `8` Network · `9` Clean · `0` Tools · `Tab` / `Shift-Tab` · click any tab · `↑` from row 0 focuses tab bar (`←`/`→` switch, `↓` returns) |
| **Navigate & inspect** | `↑`/`↓` or `j`/`k` move · `Enter` expand group / open tool · `g`/`G` or `Home`/`End` top/bottom · `PgUp`/`PgDn` or `Ctrl-U`/`Ctrl-D` page · `J`/`K` or mouse wheel over details pane scrolls details independently · `i` explain why ranked here |
| **Sort columns (`▲` / `▼`)** | **Click any table column header** to sort by its data type (click again to flip `▲`/`▼`) · `:sort <col> [asc\|desc]` · `:sort default` · `F6` |
| **Filter, search & palette** | `/` filter query (`mem>2G kind:daemon idle>30m`, `age>1d duty<1% rent>10 stale`, `-kind:system`, `gpu hogs`, `claude`) · `:` command prompt · `Ctrl-K` command palette |
| **Declutter & re-group** | `.` hide/show system & protected processes (persisted; shows hidden count & GiB in rule) · `b` cycle grouping (`owner → project → kind → sandbox → cohort`) · `v` Timeline mode (`list → lifelines → strata`) · `s` streamgraph baseline |
| **Smart Clean (`9 Clean`)** | `Space` toggle `[✓]`/`[ ]` · **`c` clean all** · **`a` cycle Safe → All → None** · **`A` toggle Safe / Aggressive scope** · `Enter` / `x` confirm & clean · `r` rescan |
| **Stop / unload / suspend** | `x` stop or gentle API unload (always confirms; `SIGTERM` first) · `r` open Reclaim · `z` suspend/resume (`SIGSTOP`/`SIGCONT`, CPU relief only) |
| **Personalize** | `p` pin/unpin · `m` mute/unmute · `n` rename alias · `w` watch · `,` in-app settings screen · `?` scrollable help |
| **Back, background & quit** | `Esc` back (closes overlay/filter, then returns to previous view & selection; never quits) · `Ctrl-Z` suspend to shell (`fg` resumes cleanly, cancelling any stale prompt) · `q` quit |

---

## 13 · Diagnostics (`doctor`), themes & layered configuration

<table>
<tr>
<td width="50%" valign="top">

### Honest about what it can't see (`oomtop doctor`)

<img src="docs/media/doctor.gif" alt="oomtop doctor lists each data source as ok, partial or unavailable with the reason, and the detected terminal capabilities" width="100%">

`oomtop doctor` audits every OS data source (`available`, `partial`, `unavailable(reason)`), active privileges,
config/rule validation errors with `file:line`, and live terminal capabilities (24-bit DECRQSS read-back, OSC 11
dark/light background, Kitty keyboard protocol, synchronized output, SGR mouse, OSC 8 links — bounded to 200 ms).

</td>
<td width="50%" valign="top">

### Your terminal is the theme (`oomtop theme`)

<img src="docs/media/themes.gif" alt="oomtop theme list, then the TUI in the ember theme and in the monochrome none theme" width="100%">

The default `terminal` theme uses your terminal's 16 ANSI colors and **never paints a background**, preserving blur,
transparency, and automatic light/dark switching in Ghostty, iTerm2, Kitty, WezTerm, Alacritty, Windows Terminal,
Terminal.app, and tmux. Built-ins: `terminal`, `mono`, `ember`, `mint`, `sand`, `coral`, `high-contrast`,
`colorblind`, `none` (`NO_COLOR`). Import any base16/base24, iTerm2, Ghostty, Kitty or Alacritty color scheme with
`oomtop theme import <file>`.

</td>
</tr>
</table>

### Layered, live-reloaded configuration

Zero config required. When you want customization, `oomtop config init` writes a documented `config.toml` plus JSON
Schemas (for editor autocomplete via Taplo), live-reloaded within 200 ms on save:

```text
built-in defaults → /etc/oomtop/ → ~/.config/oomtop/config.toml → config.d/*.toml
  → config.d/host-<hostname>.toml → OOMTOP_* env vars → --set KEY=VALUE flags → runtime toggles
```

Comment-preserving CLI edits: `oomtop config set headroom.min_margin 2G`,
`oomtop config set protected.names '["postgres", "Docker"]'`, `oomtop config print --origin`. Guides:
[docs/config.md](docs/config.md) and [docs/themes.md](docs/themes.md).

---

## 14 · Architecture, 10-crate workspace & performance budget

```mermaid
flowchart LR
  subgraph OS["Your machine (no root, no daemon)"]
    A["macOS: proc_pid_rusage · sysctl · vm_statistics64 · IOReport · Metal"]
    B["Linux: /proc · smaps_rollup · cgroup v2 · PSI · NVML · DRM fdinfo"]
    W["Windows: NtQuerySystemInformation · Commit Charge · DXGI · NVML · IP Helper"]
  end
  A & B & W --> S["oomtop-collect<br/>Sources (bounded ≤ 50 ms)"]
  S --> R["RawSample<br/>(serializable fixture format)"]
  R --> D["Pure decoders<br/>(compile & replay on every OS)"]
  D --> P["oomtop-detect + oomtop-core<br/>rules · hashed markers · ancestry · lineage"]
  M["oomtop-adapters<br/>127.0.0.1 / named-pipe probes · disk caches · startup · slimmer"] --> P
  DB["oomtop-state (SQLite)<br/>frecency · lineage · leases · 15m flight recorder"] <--> P
  P --> C["oomtop-core (100% pure, zero I/O)<br/>headroom · can_fit · forecast · why · clean · ranking"]
  C --> T["oomtop-tui<br/>10 views + ▲/▼ sort"] & J["oomtop-cli<br/>json / ndjson / tools"] & H["oomtop-serve<br/>HTTP + Prometheus"] & X["oomtop-mcp<br/>stdio JSON-RPC"]
```

| Crate | Responsibility |
|---|---|
| `oomtop-core` | **100 % pure logic, zero I/O** (no filesystem, network, clock, env or process calls): frozen `Snapshot` model, units, attribution, Browser/Electron sub-roles, headroom, reservations, GGUF/safetensors/MLA model estimator, OOM linear-fit forecast, `why`, Smart Clean RAM analyzer, query parser, and situational ranking |
| `oomtop-collect` | Bounded-budget OS collectors for macOS, Linux and Windows, `RawSample` capture/replay fixtures, and TOCTOU-verified process signaling |
| `oomtop-detect` | Built-in (`builtin.toml`) and user (`rules.d/*.toml`) detection rules for agents, model servers, sandboxes, build daemons and apps |
| `oomtop-adapters` | Loopback-only (`127.0.0.1` / named pipe) model-server & container/Kubernetes probes, header-only on-disk model indexer, Smart Clean disk junk scanner (`symlink_metadata`-only), Startup Bloat Manager, Smart Model Slimmer, and VM Shrinker |
| `oomtop-config` | Layered TOML config loader, comment-preserving `toml_edit` writer, JSON Schema generator, semantic theme engine (WCAG contrast guard), keymap presets, and file watcher |
| `oomtop-state` | Local `0600` WAL SQLite store (`state.db`): frecency personalization, 30-day lineage journal, cross-agent memory reservations, and rolling 15-minute `< 250 KiB` OOM flight recorder |
| `oomtop-tui` | Terminal UI (`ratatui` + `crossterm`): views `1`–`9` & `0 Tools`, clickable `▲`/`▼` typed column sorting, Braille treemap & force-directed network graph, Strata streamgraph, and `--plain` screen-reader output |
| `oomtop-mcp` | On-demand stdio MCP server (`2025-06-18`) with 8 read-only tools + 2 `--allow-actions` tools (`reclaim` with user elicitation and `reserve_memory`) |
| `oomtop-serve` | Dependency-free std HTTP/1.1 JSON + bounded-cardinality Prometheus `/metrics` server |
| `oomtop-cli` | The `oomtop` binary wiring engine, subcommands, terminal capability prober, and signal actuator |

### Engineering invariants & measured cost

- **Zero daemon, zero async runtime**: synchronous Rust throughout (`tokio` is explicitly banned in `deny.toml`).
  Nothing runs in the background when you close `oomtop`; MCP samples only on tool invocation.
- **Cross-OS deterministic replay**: every OS collector emits a `RawSample` decoded by pure cross-platform Rust, so
  macOS Apple Silicon, Linux NVIDIA OOM, and Windows snapshots replay identically on every OS in CI.
- **Resource budget ([SPEC.md §14, §21](SPEC.md))**: capped under **1 % of one core** at the default 2 s refresh,
  **< 40 MB RSS** (jemalloc immediate dirty-page purge on macOS), and **< 300 ms** to first rendered frame. Measured
  on an Apple M5 test machine with ~960 live processes: **0.93 % of one core** in the TUI (~170 wakeups/min, < 40 MB
  RSS) and **0.66 %** headless (28 MB RSS).

---

## 15 · How it compares, safety & privacy, status & contributing

### How it compares

| Capability | `htop` / `btop` | Activity Monitor / Task Manager | `agtop` | `macmon` / `mactop` | **`oomtop`** |
|---|:-:|:-:|:-:|:-:|:-:|
| True memory: macOS `phys_footprint` / Linux `PSS` / Windows Private WS | – | OS-specific only | – | – | **✓** |
| Apple GPU/power, NVIDIA NVML, Linux DRM & Windows DXGI VRAM (no root) | partial | partial | NVIDIA only | macOS only | **✓** |
| Attribution to agent session, app, model server, sandbox & `[Sub-Role]` | – | – | agents only | – | **✓** |
| *"Can I load X GiB / `model.gguf`?"* + cross-agent leases + exit codes | – | – | – | – | **✓** |
| OOM ETA forecast + 15m post-mortem flight recorder (`why --last-oom`) | – | – | – | – | **✓** |
| Gentle model-API unload + CCleaner-style Smart Clean (RAM, caches, VMs) | kill only | quit only | – | – | **✓** |
| Built-in Startup Bloat Manager & Smart Model Slimmer (`0 Tools`) | – | – | – | – | **✓** |
| Clickable `▲`/`▼` typed column sorting across processes, models, ports & clean | partial | **✓** | – | – | **✓** |
| MCP server for AI coding agents + Prometheus `/metrics` | – | – | – | – | **✓** |
| Cloud LLM API token / dollar billing tracker | – | – | **✓** | – | non-goal |

### Safety & privacy guarantees

- **Never stops anything without explicit confirmation**: actions target attributed groups, unload model weights via
  native loopback APIs first, re-verify `(pid, start_time)` right before sending `SIGTERM`, and require a second
  explicit confirmation for `SIGKILL`. Smart Clean disk sweeps use `symlink_metadata` (never following or deleting
  symlinks) and skip active downloads/builds.
- **Redacted by default**: passwords, bearer tokens, API keys, URL credentials, `--key`/`--token`/`--pass` flags,
  UUIDs, and long hex strings are automatically scrubbed from every export (`json`, `ndjson`, `serve`, `mcp`,
  captures). Process environments are inspected *only* for allowlisted session-marker keys, SHA-256 hashed in
  memory, and never stored or exported. Foreign network peer IPs are never recorded (only address class and port).
- **100 % local, zero telemetry**: `oomtop` makes zero outbound internet connections. Adapter probes only ever talk
  to `127.0.0.1` / local Unix sockets / local Windows named pipes (and `--offline` disables even those). Local
  frecency learning lives in `0600` `$XDG_STATE_HOME/oomtop/state.db` (`--no-learn` disables it;
  `oomtop profile reset` wipes it).

### Status & roadmap

**`v0.3.0`** (pre-1.0) is live across GitHub Releases, Homebrew, `crates.io`, PyPI (`uvx`), and GHCR, with **1,039+
automated unit, golden, PTY, CLI and `insta` render snapshot tests** passing across macOS, Linux (`x86_64` &
`aarch64`) and Windows. Remaining items on the path to `1.0` (Developer ID notarization, `npm`/`AUR` registry tokens,
and additional multi-GPU hardware fixtures) are tracked in [docs/ROADMAP.md](docs/ROADMAP.md). Full system design:
[SPEC.md](SPEC.md) · Terminal UX specification: [UX.md](UX.md) · Crate contracts: [docs/CONTRACTS.md](docs/CONTRACTS.md).

### Contributing

```console
$ cargo fmt --all -- --check
$ cargo clippy --workspace --all-targets --locked -- -D warnings
$ cargo test --workspace --locked
$ vhs docs/tapes/hero.tape             # re-record any demo GIF/MP4 in docs/media/
```

Ground-truth verifiers against OS tools (`top`, `vm_stat`, `/proc`, `free`, Windows Working Set) live in
[tools/groundtruth](tools/groundtruth/README.md); disposable Linux VM tests from macOS live in
[tools/linux-vm](tools/README.md). Please read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a PR (commits use
DCO sign-off: `git commit -s`). Need help or found a discrepancy? See [SUPPORT.md](SUPPORT.md) and
[SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE)
