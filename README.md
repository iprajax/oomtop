<div align="center">

# oomtop

### Know before you run out of memory.

**See what's using it, what you can safely stop, and whether the next model will fit.**

A terminal resource monitor for local AI work on **macOS, Linux and Windows**, with true memory accounting, every process
attributed to the agent, app, sandbox or model server that owns it, and a straight answer to
*"can I load this model right now?"*

[![CI](https://github.com/iprajax/oomtop/actions/workflows/ci.yml/badge.svg)](https://github.com/iprajax/oomtop/actions/workflows/ci.yml)
![License: MIT](https://img.shields.io/badge/license-MIT-informational)
![Platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey)
![Rust](https://img.shields.io/badge/rust-1.89%2B-orange)
![No root](https://img.shields.io/badge/root-not%20required-success)

**[Website](https://iprajax.github.io/oomtop/) · [Install](docs/INSTALL.md) · [Changelog](CHANGELOG.md) · [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md)**

<img src="docs/media/hero.gif" alt="oomtop TUI: htop-style per-core meters, true-memory bar, an answer-first headline, clickable column sort headers, 10 views including 9 Clean and 0 Tools" width="100%">

<sub>Live TUI: per-core meters (E/P cores), a memory bar split by what really holds RAM, a one-line verdict, clickable <code>▲</code>/<code>▼</code> column sorting, grouped processes, and built-in <code>9 Clean</code> &amp; <code>0 Tools</code> tabs.</sub>

</div>

---

## What it answers

| Question | Command | What you get |
|---|---|---|
| What's really using my memory? | `oomtop` | footprint/PSS (not RSS) incl. GPU/Metal, compressed and swap, grouped by agent / app / model server / sandbox, plus built-in `9 Clean` & `0 Tools` tabs |
| Will this model fit right now? | `oomtop headroom --need 13G` | yes · yes-after-reclaim · no, with the shortfall (honors cross-agent `oomtop reserve` leases); exit `0` / `3` / `4` for scripts |
| What can I safely stop? | `oomtop reclaim --dry-run` | idle build daemons, orphans from ended agent sessions, idle model servers, largest gain first |
| Clean RAM, orphans & junk (CCleaner-style)? | `oomtop` (`9 Clean`) or `oomtop clean --dry-run` | interactive checkbox cleaner for orphans, abandoned 0-client servers, broken/stopped processes, idle models/daemons, partial model/package caches & idle VMs |
| What bloats login or wastes model disk? | `oomtop` (`0 Tools`) / `oomtop startup` / `oomtop models --slim` | Startup & Login Bloat Manager, Smart Model Slimmer & quantization advisor, Browser/Electron helper breakdown, Pressure Guard & 15m OOM Flight Recorder |
| Why is it slow or what caused the last OOM? | `oomtop why` / `oomtop why --last-oom` | swap storms, pressure, thermal throttling, Low Power Mode, OOM forecast, and post-mortem flight-recorder culprit reconstruction |

The first line of the TUI is the answer, then the numbers:

> *Tight on memory: 1.2 GB headroom. sd-server holds 9.9 GB; 2 idle build daemons could free 5.9 GB.* `[r]`

---

## What you get

<table>
<tr>
<td width="50%" valign="top">

### 1 · An htop you already know how to read
Per-core bars (tagged **E**/**P** on Apple Silicon), `Mem[…]` and `Swp[…]` meters, Tasks · Load · Uptime, and
htop's **F1–F10** keys (Help, Setup, Search, Filter, Tree, SortBy, Why, Reclaim, Stop, Quit) in every key preset
(default, vim, emacs, htop). One bar of tabs says which views have something for you (`5 Reclaim 3.0G`,
`8 Network ▲1`), and `esc` goes back like a browser.

</td>
<td width="50%" valign="top">

### 2 · Memory that tells the truth
The `Mem` bar is split by what really holds RAM: **apps `|` · GPU/Metal `#` · compressed `*` · wired `=` ·
cache `.`**. The glyphs differ, so it reads without color. Per process: macOS `phys_footprint` (includes Metal),
Linux PSS/SwapPss + NVML/DRM GPU memory, Windows `WorkingSetPrivateSize` + Commit Charge + DXGI/NVML VRAM. Never RSS alone, and every number carries its source.

</td>
</tr>
</table>

### 3 · Things, not PIDs: every process has an owner

<img src="docs/media/tui-replay.gif" alt="oomtop process attribution across ranked groups, Reclaim, Sandboxes, Models and Processes views" width="100%">

oomtop groups ~800 processes into the **agent session** (Claude Code, Codex, Cursor, Aider, Gemini, Goose…),
**app**, **model server** (Ollama, llama.cpp, sd.cpp, vLLM, LM Studio, MLX), **sandbox** (Virtualization.framework
VMs, Docker/OrbStack/Podman, Firecracker, bubblewrap, Seatbelt…) or **build daemon** that owns them. It uses cgroups,
macOS responsible-pid, ancestry, session markers and rules, and shows a confidence for each group. Children that
outlive their session show up as **orphans**. Things that cost memory and do nothing show up as **idle**, sorted by
how much RAM you'd get back.

<sub>Replay of a recorded snapshot: <code>oomtop --replay fixtures/macos/m5-air-agents.json</code>.</sub>

### 4 · “Can I load this model now?”, answered in one command

<img src="docs/media/headroom.gif" alt="oomtop headroom --need 13G answers No (exit 4), 8G answers Yes after reclaiming the two daemons (exit 3), 2G answers Yes (exit 0)" width="100%">

Headroom = what the OS can give you now, minus a safety margin. On Apple Silicon it also checks the **Metal GPU
budget**. Give it bytes or a model file: `--model x.gguf` reads only the GGUF header (layers, KV heads, context)
to estimate weights + KV cache + buffers. The exit code is made for scripts:

| exit | meaning |
|---|---|
| `0` | fits now |
| `3` | fits **after reclaim**: it names exactly what to stop and how much that frees |
| `4` | doesn't fit, with the shortfall |
| `1` / `2` | couldn't measure / usage error |

```sh
oomtop headroom --model ~/models/qwen2.5-14b-q4_k_m.gguf --ctx 8192 && ./start-server.sh
```

### 5 · Reclaim safely, and know why it's slow

<img src="docs/media/reclaim.gif" alt="oomtop reclaim --dry-run lists GradleDaemon ≈3.0 GiB and KotlinCompileDaemon ≈2.7 GiB, total ≈5.8 GiB; oomtop why reports nothing wrong" width="100%">

- **Reclaim** lists idle build daemons, orphans and idle model servers, largest gain first, with the RAM you'd
  actually get back (an estimate, and labeled as one). Nothing is stopped without confirmation. Model servers are
  unloaded through their own API first (e.g. Ollama `keep_alive: 0`), then SIGTERM. SIGKILL needs a second, explicit
  yes. System processes, your terminal, other users' processes and the agent session asking are protected.
- **`oomtop why`** ranks causes with evidence: swap storms (+600 MB/min), memory pressure / PSI, thermal pressure,
  **Low Power Mode**, battery, GPU clocks. Throttling is only reported **under load**, since Apple Silicon also
  down-clocks when idle.
- **OOM forecast**: when swap or available memory trends steadily toward a killer's threshold (kernel OOM,
  systemd-oomd, earlyoom, macOS jetsam, Windows commit limit), the headline says *"Swap full in ~6 min at this rate"* and names the
  likely victim. A single spike never triggers it.

### 6 · Smart Clean (`9 Clean`) & `0 Tools` Hub — just run `oomtop`

<img src="docs/media/clean.gif" alt="Inside oomtop: 9 Clean interactive checkbox sweep across RAM orphans, disk caches and idle VMs, plus 0 Tools hub launching Startup Manager, Model Slimmer and OOM Flight Recorder without subcommands" width="100%">

No need to memorize subcommands: open **`9 Clean`** for a CCleaner-style `[✓]` checkbox sweep across orphaned
processes, abandoned 0-client servers, idle models/daemons, regenerable AI/dev disk caches and idle VMs (`c`
clean all, `a` Safe → All → None), or open **`0 Tools`** to run Startup Bloat Manager, Smart Model Slimmer, VM
& Browser/Electron sub-role breakdown, the 15-minute Post-Mortem OOM Flight Recorder, Cross-Agent Memory
Reservations, Pressure Guard, Staleness, Ports and Doctor right inside the TUI. Every table header across `Home`,
`Processes`, `Models`, `Sandboxes`, `Network` and `Clean` is clickable (`▲` / `▼`) and sorts by its true data type.

### 7 · Agents ask before they load (MCP)

<img src="docs/media/mcp.gif" alt="An MCP client calls can_fit for 13 GB and gets a structured 'no, short by 1.8 GiB even after reclaiming 5.8 GiB'; suggest_reclaim lists the two daemons" width="100%">

```console
$ claude mcp add oomtop -- oomtop mcp
```

Read-only tools: `get_headroom`, `can_fit`, `top_consumers`, `list_groups`, `list_model_servers`, `list_sandboxes`,
`explain_slowdown`, `suggest_reclaim`. With `--allow-actions` there are also `reclaim` (confirmed via MCP
elicitation before stopping anything) and `reserve_memory` (short-lived cross-agent RAM/VRAM leases deducted
from `get_headroom` and `can_fit`). It samples only when called, so four agents running four
MCP servers cost nothing while idle. Setup for Codex, Cursor and Claude Desktop: [docs/mcp.md](docs/mcp.md).

<table>
<tr>
<td width="50%" valign="top">

### 8 · Honest about what it can't see

<img src="docs/media/doctor.gif" alt="oomtop doctor lists each data source as ok, partial or unavailable with the reason, and the detected terminal capabilities" width="100%">

`oomtop doctor` lists every source as **ok / partial / unavailable (reason)** and every terminal capability it
detected. Missing data is shown as *n/a* with a reason, never as a silent zero.

</td>
<td width="50%" valign="top">

### 9 · Your terminal is the theme

<img src="docs/media/themes.gif" alt="oomtop theme list, then the TUI in the ember theme and in the monochrome none theme" width="100%">

The default `terminal` theme uses your terminal's own 16 colors and **never paints a background**. Opt-in themes:
`mono`, `ember`, `mint`, `sand`, `coral`, `high-contrast`, `colorblind`, `none`. You can also import base16, iTerm2,
Ghostty, Kitty or Alacritty themes. `NO_COLOR`, `--plain` (screen readers) and `--ascii` are supported.

</td>
</tr>
</table>

---

## Install

> **v0.2.4** was released on GitHub on 2026-12-06 (pre-1.0). Building from source always works. The
> other channels depend on the release assets and on registry accounts: status per channel in
> [docs/INSTALL.md](docs/INSTALL.md).

```console
$ git clone https://github.com/iprajax/oomtop && cd oomtop
$ cargo build --release -p oomtop-cli          # Rust 1.89+; binary at target/release/oomtop
$ ./target/release/oomtop                      # or: cargo install --path crates/oomtop-cli --locked
```

From the release:

```console
$ brew install iprajax/oomtop/oomtop
$ curl -fsSL https://github.com/iprajax/oomtop/releases/latest/download/install.sh | sh   # macOS / Linux (SHA-256)
$ powershell -c "irm https://github.com/iprajax/oomtop/releases/latest/download/install.ps1 | iex"   # Windows
$ cargo install oomtop-cli --locked
```

Every other channel (cargo-binstall, npm, PyPI, Scoop, WinGet, AUR, Nix, Docker/GHCR, mise, eget, ubi) and its status:
[docs/INSTALL.md](docs/INSTALL.md).

| Platform | Notes |
|---|---|
| macOS 11+, Apple Silicon & Intel | Apple Silicon GPU/power via IOReport + Metal `recommendedMaxWorkingSetSize` (resolved at runtime; degrades cleanly). Intel Macs report IOAccelerator GPU usage. Release binaries target macOS 11.0; tested through macOS 26 (Apple M5) |
| Linux x86_64 / aarch64, glibc ≥ 2.28 | NVIDIA via NVML (loaded at runtime), AMD/Intel via DRM fdinfo, PSI, cgroup v2, ARM64 heterogeneous E/P core capacity |
| Linux, fully static (musl) | everything except NVML |
| Windows 10/11 x86_64 / ARM64 | Private working set (`NtQuerySystemInformation`), system Commit Charge, DXGI 1.4 VRAM budget + NVML, Docker/Podman named pipes, `vmmemWSL` + `.wslconfig` enrichment, HANDLE-verified graceful/terminate/suspend actions |

## Use

```console
$ oomtop                          # live TUI (views 1–9 & 0 Tools, clickable ▲/▼ sort, Smart Clean)
$ oomtop headroom --need 13G      # exit 0 yes · 3 after reclaim · 4 no (honors reserve leases)
$ oomtop why [--last-oom]         # ranked slowdown causes, or 15m post-mortem OOM flight recorder
$ oomtop clean --dry-run          # CCleaner-style Analyze & Clean: orphans, abandoned servers, idle RAM + caches
$ oomtop reclaim --dry-run        # what's idle and what stopping it would free
$ oomtop startup                  # login & background bloat audit + safe user-item toggle
$ oomtop models [--slim]          # model files, duplicates, cold ≥30d weights & quantization/context fit advice
$ oomtop reserve --need 8G        # cross-agent RAM/VRAM lease so parallel loads don't collide
$ oomtop guard                    # desktop OOM ETA alerts + optional gentle idle model unload
$ oomtop ports | oomtop stale     # exposed listeners, network links & abandoned processes
$ oomtop json | oomtop ndjson     # redacted, versioned snapshots for scripts
$ oomtop serve                    # HTTP JSON + Prometheus /metrics on 127.0.0.1:9469
$ oomtop mcp                      # MCP server for agents
$ oomtop doctor                   # what was measured, what wasn't, and why
```

### Keys

| | |
|---|---|
| **F-keys** (htop) | `F1` Help · `F2` Setup · `F3` Search · `F4` Filter · `F5` Tree · `F6` SortBy · `F7` Why · `F8` Reclaim · `F9` Stop · `F10` Quit |
| Move | `↑↓` / `jk` · `enter` expand · `g`/`G` top/bottom · `PgUp`/`PgDn` or `Ctrl-U`/`Ctrl-D` page · `J`/`K` or the wheel over it scrolls the details pane |
| Declutter | `.` hides system and protected processes (saved); `b` groups by owner → project → kind → sandbox; `/` filters (`kind:app,agent`, `-kind:system`, `mem>1G`) |
| Views | `1` Home · `2` Processes · `3` Models · `4` Sandboxes · `5` Reclaim · `6` Timeline · `7` Map · `8` Network · `9` Clean (`c` clean all, `a` Safe/All/None, `A` scope) · `0` Tools (in-TUI hub for every command) · `tab` next · `↑` from the first row moves onto the tabs (`←`/`→` switch views, `↓` returns) |
| Sort & look around | **Click any table column header** (`▲` / `▼`, or `:sort <col> [asc\|desc]`) to sort by its true numeric/string data type · `b` group by owner → project → kind → sandbox → cohort · `v` timeline: list → lifelines → strata · `s` streamgraph baseline |
| Find | `/` filter (`mem>2G kind:daemon idle>30m`, `age>1d duty<1% rent>10 stale`, `gpu hogs`, `claude`) · `:` command · `Ctrl-K` palette |
| Act (always confirms) | `x` stop · `z` suspend (CPU relief only; frees no memory) |
| Make it yours | `p` pin · `m` mute · `n` rename · `i` why ranked here · `w` watch · `c` compare · `,` settings |
| Leave | `esc` back (closes what is open, then the previous view; never quits) · `q` quit · `Ctrl-Z` to the shell, `fg` returns |

<sub>On macOS the F-keys may control brightness/volume. Use <code>fn</code>+F-key, or the letter keys.</sub>

## How it works

```mermaid
flowchart LR
  subgraph OS["your machine (no root)"]
    A["macOS: proc_pid_rusage · sysctl · vm_statistics64 · IOReport · Metal"]
    B["Linux: /proc · smaps_rollup · cgroup v2 · PSI · NVML · DRM fdinfo"]
    W["Windows: NtQuerySystemInformation · Commit Charge · DXGI · NVML · IP Helper"]
  end
  A & B & W --> S["Sources<br/>(I/O, ≤ 50 ms each)"]
  S --> R["RawSample<br/>(what fixtures record)"]
  R --> D["decode (pure)"]
  D --> P["attribution<br/>rules · markers · ancestry · lineage"]
  M["model-server & sandbox adapters<br/>127.0.0.1 only"] --> P
  P --> C["oomtop-core (pure)<br/>headroom · forecast · why · ranking"]
  C --> T["TUI"] & J["json / ndjson"] & H["serve: HTTP + Prometheus"] & X["MCP (stdio)"]
```

- **No daemon.** The TUI and `serve` sample while they run. MCP samples per call (two samples 150 ms apart, or one when the previous call is under 30 s old).
- **Pure core, replayable collectors.** Every OS reading is recorded as a `RawSample` and decoded by pure code, so
  the whole pipeline replays on any OS in CI. `--replay` lets you run oomtop against someone else's machine.
- **Cheap.** Measured on the M5 Air with ~960 processes: TUI **0.93 % of one core, under 40 MB RSS**, about 3 wakeups a second; headless 0.66 %, 28 MB (SPEC §21).

## How it compares

| | htop / btop | Activity Monitor | agtop | macmon / mactop | **oomtop** |
|---|:-:|:-:|:-:|:-:|:-:|
| macOS footprint / Linux PSS / Windows private WS (not RSS) | – | macOS only | – | – | **✓** |
| Apple GPU / power, NVIDIA NVML, DRM & DXGI VRAM (no sudo) | partial | partial | NVIDIA only | macOS only | **✓** |
| Processes grouped by agent session / app / sandbox / model server | – | – | agents only | – | **✓** |
| "Can I load X GB?" + cross-agent reservations + exit codes | – | – | – | – | **✓** |
| OOM forecast + 15m post-mortem flight recorder (`--last-oom`) | – | – | – | – | **✓** |
| Safe reclaim + CCleaner-style Smart Clean (RAM, orphans, caches, VMs) | kill only | quit only | – | – | **✓** |
| Startup bloat manager & Smart Model Slimmer built into TUI | – | – | – | – | **✓** |
| MCP server for agents | – | – | – | – | **✓** |
| Token / cost tracking | – | – | **✓** | – | not a goal |

## Safety and privacy

- **Nothing is stopped without confirmation.** Actions target whole groups, with the identity re-checked
  (`pid` + start time) right before signalling. SIGTERM first; SIGKILL only on a second explicit yes.
- **Command lines are redacted** in every export. Environments are read only for an allowlist of session-marker
  keys (hashed, never stored).
- **Local only.** No telemetry. `serve` binds 127.0.0.1. Learning (what you open and pin) is local SQLite:
  `--no-learn` turns it off, `oomtop profile reset` forgets it. `general.other_users = false` hides other
  accounts' processes, like htop's user filter.

## Status

**v0.2.4** (released on GitHub 2026-12-06; pre-1.0). 1039 tests pass on macOS (4 ignored). On Linux (aarch64 and
x86_64, in a local VM), 1001 tests pass and 1 is skipped. Footprint matches `top` within 0.2 % on the M5 Air. Not
yet done: signed/notarized release builds, the registry channels that need the owner's accounts
([docs/INSTALL.md](docs/INSTALL.md)), and live tests of throttling on an NVIDIA box and of the 10 GB model-server
scenario (both covered by recorded fixtures today). Details: [SPEC.md](SPEC.md) (system design, §17 acceptance, §18 milestones) and
[UX.md](UX.md) (terminal UX).

## Contributing

```console
$ cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
$ vhs docs/tapes/headroom.tape     # re-record a README GIF (all tapes live in docs/tapes/)
```

The architecture contract is [docs/CONTRACTS.md](docs/CONTRACTS.md). Ground-truth checks against `top`,
`vm_stat`, `/proc` and `free` are in [tools/groundtruth](tools/groundtruth/README.md). Linux checks from a Mac run
via [tools/linux-vm](tools/README.md).

## License

[MIT](LICENSE)
