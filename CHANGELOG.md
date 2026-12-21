# Changelog

All notable changes to oomtop are documented here. The format follows
[Keep a Changelog 1.1](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Before 1.0, a minor version (0.x.0) may break
compatibility; patch versions never do. What counts as the public interface is listed in
[docs/RELEASING.md](docs/RELEASING.md#what-semver-covers).

Each entry goes under `Unreleased` in the PR that makes the change, in one of: **Added**, **Changed**,
**Deprecated**, **Removed**, **Fixed**, **Security**.

## [Unreleased]

## [0.3.0] - 2026-12-21

### Added

- TUI clickable column sort headers & direction indicators (`▲` / `▼` in Unicode, `^` / `v` in `--ascii`):
  clicking any table column header across `1 Home` (`Ranked` + custom layouts), `2 Procs`, `3 Models`,
  `4 Sandboxes`, `8 Net` (`Ports`), and `9 Clean` (or running `:sort <col> [asc|desc]`) sorts by that column's
  underlying data type (numeric bytes, CPU %, staleness score, age, counts, PIDs, and port numbers vs
  case-insensitive strings, with missing/empty cells always sorted last) and toggles ascending/descending on
  repeat clicks.
- TUI `9 Clean` tab & unified `0 Tools` hub (`1`–`9`, `0` tabs + `Ctrl-K` / `:command` palette): every CLI
  subcommand and maintenance tool is now directly invocable inside `oomtop` without exiting to a shell —
  interactive `[✓]`/`[ ]` checkbox cleaner for RAM groups + Disk caches + idle VMs (`9 Clean`), plus `0 Tools`
  for Startup Manager, Smart Model Slimmer, VM & Browser/Electron helper breakdown, Post-Mortem Flight Recorder,
  Memory Reservations, Pressure Guard, Staleness/Leftovers, Ports, and Doctor.
- `oomtop startup` (and TUI `0 Tools -> Startup`): cross-platform Startup & Login Bloat Manager across macOS
  (`LaunchAgents`/`LaunchDaemons`), Linux (`systemd --user` & XDG `autostart`), and Windows (`Startup` folder &
  `HKCU\...\Run`), correlated with live RAM footprint, duty cycle, broken-binary detection, and safe user-item
  enable/disable.
- `oomtop reserve` & MCP `reserve_memory` (and TUI `0 Tools -> Reservations`): short-lived cross-agent
  memory/VRAM leases (`state.db`, `5s`..`1h` TTL) subtracted from `oomtop headroom` and MCP `get_headroom` /
  `can_fit` so parallel AI coding agents do not collide into OOM.
- `oomtop models --slim` (and TUI `0 Tools -> Model Slimmer`): exact duplicate weight detection across HF/Ollama/
  LM Studio/user folders, cold `>= 30d` unused model detection, safe unloaded model deletion, and hardware-budget
  context & quantization recommendations (`Q4_K_M`, `--kv-type q8_0`).
- VM RAM Shrinker & Browser/Electron helper sub-role attribution (`[GPU Process]`, `[Extension Host]`,
  `[Renderer]`, `[WebContent Tab]`, `[Network Service]`, `[Language Server]`): surfaces idle tab bloat and
  one-confirm VM shutdown/shrink (`colima`, `orbctl`, `rdctl`, `podman machine`, `limactl`, `docker desktop`,
  `wsl --shutdown`).
- `oomtop why --last-oom` (and TUI `0 Tools -> Flight Recorder`): rolling 15-minute `< 250 KiB` black-box ring
  buffer (`flight_frame` in `state.db`, 1 frame / 5 s) reconstructing memory spikes and vanished culprits leading
  up to an OOM/Jetsam event or lowest-available dip.
- `oomtop guard` (and live toggle inside TUI `0 Tools -> Pressure Guard`): native desktop notifications when OOM
  ETA `<= 3m` or `Critical` pressure hits, with optional `--auto-unload-models` gentle API-only idle model
  unloading.
- `oomtop clean` (and TUI `:clean` / `:clean analyze`): CCleaner-style "Smart Clean" Analyze → Confirm → Clean
  sweep across live RAM (orphaned processes, deleted-cwd/binary leftovers, suspended `Ctrl-Z` jobs, abandoned
  0-client local servers, idle model weights via gentle API unload, idle build daemons, plus `--aggressive`
  stale agent sessions and extra duplicate project instances) and unwanted developer/AI disk junk (incomplete
  Hugging Face / Ollama / LM Studio downloads, `uv` / `pip` / `npm` / `pnpm` / `Cargo` `.crate` / `Homebrew` /
  `NuGet` download caches, > 7 d user crash reports and dev temp files, `state.db` `VACUUM`, and `--containers`
  exited-container pruning) with strict `symlink_metadata` / freshness guards and measured before → after
  recovery.
- TUI: the details pane scrolls on its own, like a split pane. The mouse wheel over it moves the details and
  leaves the list where it is; `K`/`J` do the same from the keyboard. When the details do not fit, its rule
  says so (`↑ 2 more · ↓ 3 more`); before, the last lines (ports, actions) were cut off on a short terminal.
  Another row's details start at the top.
- TUI: `Ctrl-Z` hands the terminal back to the shell and `fg` returns, like vim or less. Before, raw mode
  swallowed it. A pending confirmation is cancelled, so a `y` after `fg` never answers a prompt from before.
- Keys: `Ctrl-D`/`Ctrl-U` page down/up in every preset (only the vim preset had them).
- TUI: `.` hides system groups and protected processes (kernel_task, WindowServer, launchd, Dock, …) from
  Home, Map and Processes, like htop's `K` for kernel threads, and saves it (`general.show_system`). Hidden
  is never silently gone: the list rule says "12 system hidden (4.2G, . shows)", host totals still count
  them, and a filter (`kind:system`) or a pin still shows them.
- TUI: the tab row takes the keyboard like a menu bar. `↑` on the first row (or off the top edge of the Map)
  moves onto the tabs, the open one shows its arrows (`◂7 Map▸`), `←`/`→` switch views there, and `↓`,
  `enter` or `esc` go back to the list. Any other key leaves the tabs and does what it always does.
- TUI, Network: a "Graph" panel draws who talks to whom as a node-link graph in Braille dots (D3-style force
  layout, deterministic): each group is a circle sized by its memory, a line is a live connection (double from
  3, `×n` at its middle), a dashed line from `▲ network` marks a port reachable from outside, and the selected
  port's owner is filled. It sits under the matrix from 160 columns and beside it from 100, so the empty space
  there is used. Braille works in Terminal.app, tmux and over SSH; with `--ascii` it is dots.
- TUI, Map: a group's tile shows its processes as nested boxes in Braille, sized by memory, with their names
  and sizes where they fit; same-named processes share a box (`Google Chrome Helper (Renderer) ×13`).

### Changed

- TUI: the view tabs stand out. In the default `terminal` theme every key you can press (the tabs, `? help`,
  `[x] stop` and the other action hints) is cyan, and the open view is starred and drawn inverted (`*7 Map`)
  instead of bracketed (`[7 Map]`), so it reads at a glance and still without color (`NO_COLOR`, `none`).
- TUI: the details overlay and the help screen page like `less`: `j`/`k`, `space`, `Ctrl-D`/`Ctrl-U`,
  `PgUp`/`PgDn`, `g`/`G`, `Home`/`End` and the wheel. In the details overlay, `j`/`k` now scroll it instead of
  moving the selection behind it.
- Windows end-to-end support (`x86_64` and `ARM64`): native Win32/NT collector (`NtQuerySystemInformation`
  per-process `WorkingSetPrivateSize`, system Commit Charge via `GetPerformanceInfo`, PEB command-line/cwd/env
  markers, MSIX package identity, runtime `dxgi.dll` `IDXGIAdapter3::QueryVideoMemoryInfo` + `nvml.dll`,
  `GetExtendedTcpTable`/`GetExtendedUdpTable`, `vmmemWSL`/`vmwp` + `%USERPROFILE%\.wslconfig` sandbox
  enrichment, Docker/Podman named pipes `\\.\pipe\docker_engine`, and TOCTOU-free HANDLE-verified
  `WM_CLOSE`/`TerminateProcess`/`NtSuspendProcess`/`NtResumeProcess`), plus `windows-latest` CI, `.zip` release
  archives, `install.ps1`, Scoop/WinGet manifests, npm `win32`, and PyPI `win_amd64`/`win_arm64` wheels.
- Docker image (`ghcr.io/iprajax/oomtop`) moved from static musl to `gcr.io/distroless/cc-debian12:nonroot`
  (glibc) so runtime `dlopen` of NVIDIA `libnvidia-ml.so.1` works out of the box with `--gpus all`.
- Model estimation (`oomtop headroom --model` and MCP `can_fit`): supports DeepSeek/Kimi MLA KV-cache
  dimensions, hybrid SSM/Mamba/DeltaNet `layer_types`, single-file `.safetensors` headers, sharded
  `model.safetensors.index.json` (avoiding `.safetensors` + `.bin` double-counting), diffusion
  `model_index.json` pipelines, discrete-GPU VRAM-only host charging, and multi-GPU tensor-parallel fallback.

### Fixed

- Reclaim safety: active IDE language servers (`rust-analyzer`, `tsserver`, `pyright`, `gopls`, `clangd`,
  `jdtls`, `watchman`) and build daemons under 60 s old are no longer flagged as reclaim candidates while active.
- Apple Silicon: Metal-default model servers (`Ollama`, `llama.cpp`, `sd.cpp`, `MLX`, `LM Studio`) credit unified
  GPU reclaim headroom even when HTTP endpoints omit weight byte counts; `MTLCreateSystemDefaultDevice`
  `recommendedMaxWorkingSetSize` provides exact GPU budgets when `iogpu.wired_limit_mb` is 0; `Mac17,*` (Apple
  M5) identifiers and `fanless_model` detection are updated; Intel Macs retain `IOAccelerator` GPU readings.
- Linux: `LinuxProcSource` caps Stage 1 `/proc` scanning at 65 % of its 50 ms budget so `smaps_rollup` PSS, `fd`
  and `maps` stages are never starved on many-process hosts; adds `/proc/cpuinfo` CPU brand, ARM64 heterogeneous
  `cpu_capacity` E/P core tags, and a PSI-disabled `MemAvailable` pressure fallback.
- Sandboxes: bare-byte `memory:` values in Lima / Rancher Desktop `lima.yaml` (e.g. `17179869184`) are no longer
  multiplied by `1 GiB` into `16777216.0 TiB`; Rancher Desktop on Lima is deduplicated as `rancher-desktop`;
  macOS `sandbox_check` is resolved via `dlsym` at runtime.
- Detection & copy: added Antigravity (`agy`) agent rule; fixed `cache.npz` false model-server detection;
  removed duplicate `"A model server model server"` phrasing in `ports` and contradictory `"Thermal throttling ·
  running at 100% speed"` in `why` (now `"High thermal pressure"` when clocks are not yet reduced).
- TUI: pressing `x` or `r` now plans adapter-native graceful unloads (e.g. Ollama `keep_alive=0`, `lms unload`,
  `docker stop`) before escalating to `SIGTERM` and `SIGKILL`; vim `k` at row 0 no longer focuses the tab bar
  and traps `h`/`l`; short `<= 24`-row terminals drop duplicate header rows cleanly; Map treemap omits stray
  1-dot Braille artifacts on tiny tiles; Network graph adds clean label and split-pane spacing; empty model
  servers no longer show a false idle-heuristic warning.

## [0.2.4] - 2026-12-06

### Changed

- TUI: tabs always keep a name. On a narrower terminal they used to shrink to bare numbers (`2 3 4 5 6 7 8`)
  to make room for the status badges, which told you nothing about what to press. Now they shorten instead
  (`2 Procs 4 Boxes 8 Net`, then `2 Proc 5 Free`), and on a very narrow screen the status badges move to a line
  under the tabs.

## [0.2.3] - 2026-12-06

### Fixed

- TUI: since 0.2.2 it drew over the shell's screen instead of a clean one, so text already in the terminal
  showed through (your prompt, earlier command output) and stayed after quitting. It uses the cleared alternate
  screen again and gives the shell's screen back on exit.

### Changed

- TUI: one bar. The F-key bar at the bottom is gone (F1–F10 still work; `?` lists every key); the tab row says
  what each view holds — `5 Reclaim 3.0G`, `4 Sandboxes 9`, `3 Models 1`, `8 Network ▲1` — and nothing when a
  view is empty. `? help` follows the tabs.
- TUI: `esc` is a back button. It closes what is open first, then returns to the previous view with the row
  you had selected, like a browser; it never quits.

## [0.2.2] - 2026-12-06

### Added

- Local Kubernetes over HTTPS: kind, k3d, minikube, Docker Desktop, OrbStack and Rancher Desktop clusters on
  `https://127.0.0.1:<port>` are now read (pods, limits, restarts, kubelet working sets) instead of showing
  "needs TLS". The kubeconfig's cluster CA is the only trusted root; client certificates and bearer tokens are
  used as configured; `insecure-skip-tls-verify` is honoured for loopback servers only and shown as "certificate
  not verified". The loopback-only, no-`exec`-plugin and GET-only rules are unchanged. TLS is rustls with the
  ring provider (no OpenSSL, no aws-lc, no bundled web roots).

### Fixed

- The sandbox list blinked: every other sample reported no Seatbelt sandboxes (in the TUI, `oomtop ndjson`,
  `oomtop json` streams and MCP), because once found, their processes left the agent session group that
  detection looks in. Sandboxes are now kept while their root process lives.

### Changed

- Lower CPU and fewer wakeups, measured side by side with 0.2.1 on a ~960-process Mac: the TUI uses 38 % fewer
  instructions (0.93 % of one core, was 1.22 %) and wakes 170 times a minute instead of 314; headless sampling
  uses 44 % fewer (0.66 %, was 0.98 %). Measured values no longer copy their source text per process, the
  sandbox fix above stops attribution running twice, the TUI no longer opens `/dev/tty` on every frame, and the
  idle loop wakes once a second instead of four times. Config edits apply within 1 s.
- TUI Map: the bucket of small items says what it holds — "269 smaller · 2.4G · each ≤ 70.8M" — instead of
  "269 more", which was often the biggest tile on a real machine and read like something to act on.
- TUI Network: rows in the same order as `oomtop ports` (exposed servers first, unix sockets last) and the same
  answer when nothing is exposed. Kubernetes sample data updated for HTTPS support.
- `tools/groundtruth/soak.py` reports steady-state instructions and wakeups per minute on macOS (CPU time on
  Apple Silicon moves 2× with battery and heat; instructions do not).
- `oomtop ports` answers first and reads like a table, like `oomtop stale`: "No dev server, model server or
  container is reachable from your network." (it said "none exposed" above a table of all-interface ports, which
  read as a contradiction), then which other ports are open to the network and who holds them. Columns PORT,
  OWNER, REACH (this machine / network), CLIENTS, UP, and ROLE only when a row has one; your servers before apps
  and the system. Tunnels already in the table are no longer repeated.

## [0.2.1] - 2026-12-05

### Fixed

- Release: the container image smoke test piped `/metrics` into `head`, which made curl exit 23 on arm64, so
  the 0.2.0 image was never pushed to GHCR. 0.2.1 is 0.2.0 with that fixed; there are no changes to the binary.

## [0.2.0] - 2026-12-05

New: staleness (`oomtop stale`), ports and local links (`oomtop ports`), sandbox limits, local Kubernetes and
namespaces (`oomtop sandboxes`, `oomtop ns`), and new TUI views (Map, Network, lifelines and strata). Plus fixes
from a full audit of v0.1.0. Details and reasons are in SPEC.md §21 and UX.md §14.

### Added

- Site: a scroll-driven tour of the recorded 24 GB machine (memory by class, by owner, what is reclaimable,
  and whether a model fits), an isometric SVG drawn with a vendored d3 (19 KB gzipped) that loads only when the
  section is near and draws nothing while idle. Falls back to plain cards without script. New sections: how it works, what is
  measured per OS, MCP tools with descriptions, FAQ. Small-screen menu.
- How long and how stale: per process and group age, CPU time, duty cycle (CPU time ÷ age) and idle rent
  (GiB-hours held while idle). Staleness evidence: working directory gone, binary replaced or deleted, stopped,
  orphaned, idle past a threshold, agent transcript quiet, listening with no clients. Cohorts of what an ended
  session left behind, duplicate instances per project. `oomtop stale`; query `age>1d duty<1% rent>10 stale`
  and `:sort age|duty|rent|stale`; settings `thresholds.stale_*`.
- Ports and connections: listening sockets with their owner, scope, clients and age; a finding when a model,
  MCP or dev server listens on all interfaces; idle listeners; port forwards and tunnels (kubectl, ssh, ngrok,
  cloudflared, tailscale); who talks to whom between groups. `oomtop ports [--exposed] [--links]`. Foreign
  addresses are never exported, only their class and port.
- Containers and local clusters: a forecast against each container or cgroup memory limit, recent OOM kills,
  a node → namespace → pod → container tree for local Kubernetes (loopback API servers only, never credential
  plugins), VM slack (memory an engine's VM holds that its containers don't use), stale containers, and Linux
  namespace sets. `oomtop sandboxes`, `oomtop ns`.
- TUI: `7` Map (treemap of groups: area is memory, hatching is staleness), `8` Network (ports, findings and a
  client × server matrix), Timeline modes `v` Lifelines and Strata (stacked memory with ceiling, margin,
  forecast and a brush; `s` for a streamgraph baseline), cluster trees with limit gauges in Sandboxes, `b`
  to group by owner, project, kind, sandbox or cohort, columns AGE, DUTY, RENT, STALE and HISTORY, and rows
  that glide to their new place on a re-sort (`appearance.motion`; off over SSH and with `TERM=dumb`).

### Changed

- Tagline: "Know before you run out of memory." (was "See the OOM coming."), in the CLI help, README, site and
  package descriptions: plainer for people who don't know the term OOM.
- `oomtop stale` answers first and reads like a table: one line when nothing is stale; otherwise WHAT / MEMORY /
  ALIVE / WHY, biggest first, then the next command. Ids, scores, duty, rent and weak signals moved to `--json`.
  "Listening with no clients" counts only for model servers, build daemons, loose dev servers and orphans, and
  apps the OS ships (under `/System`, `/usr/libexec`, `/usr/sbin`) are never scored.
- Site speed: demo recordings are MP4s with posters (1.6 MB instead of 4.8 MB of GIFs), loaded near the screen and
  playing only while visible; three.js (750 KB) replaced by d3 + SVG; no backdrop blur on the sticky header.
  Measured in Chrome on the M5 Air, one full scroll at 2x: 5.8 instead of 7.4 CPU-seconds, 2.4 instead of
  5.8 MB downloaded.

- A session's group id is now `agent:<rule-id>:<root pid>` and stays the same for the life of the session.
  `agent:<hash12>` remains as an alias. Ids saved from v0.1.0 output may differ.
- The safety margin uses oomtop's own cgroup `memory.max` when that is below physical RAM, so a 16 GiB container
  on a large host keeps 1.5 GiB instead of 8 % of the host.
- Unified memory is decided per GPU device: on a host with an iGPU and a discrete GPU, a VRAM need is no longer
  charged to host RAM, and a discrete device that fits is preferred.
- A config file with an out-of-range or unknown value is rejected as a whole, like a type error. A `--config` /
  `OOMTOP_CONFIG` file that does not exist is a usage error (exit 2). `host-*.toml` is reserved for per-machine
  files. Unknown top-level keys in a rules file are errors. Bounds: `format.decimals` 0–3,
  `adapters.timeout_ms` 10–2000, `headroom.margin_pct` 0–100, `headroom.pressure_boost_pct` 0–1000.
- `oomtop reclaim --json` prints one document with a `status` field on stdout (plan and progress go to stderr),
  and `reclaim` exits 1 when `--groups` names only groups that can't be reclaimed.
- `ndjson --replay` ends after the fixture's last frame; `--count 0` prints nothing; durations above 366 d are
  rejected.
- `oomtop serve` no longer depends on `tiny_http`: one request per connection, with 408, 431 and 503 answers.
- Entity fingerprints drop interpreter minor versions (`python3.12` → `python3`) and treat UUIDs and long hex
  strings as secrets. What was learned about affected entities starts over once.
- Linux `oom.recent_kills` lists kernel OOM kills only; kills by systemd-oomd or earlyoom are not attributed.
- Ollama's `/api/tags` is no longer probed on every sample; installed models come from the on-disk index.
- The lineage journal is bounded (30 days, 100 000 rows); the learning log follows
  `personalization.retention_days` and `log_max_mb`.
- All dependencies in `Cargo.lock` updated to their latest compatible versions.
- The minimum Rust version is now 1.89 (was 1.88), required by rusqlite 0.41.

### Added

- `oomtop serve --allow-host NAME` for requests that arrive under another host name, such as a reverse proxy's.
- TUI commands `:unpin NAME` and `:unmute NAME`; `:pin` and `:mute` set the state on the named entity.
- MCP `reclaim` reports each target's `state` (`exited`, `exiting`, `still_running`, `unloaded`, `failed`) and
  `waited_ms`.
- Linux compressed memory includes zram swap devices, next to zswap.

### Fixed

- The OOM forecast's 2-minute window now gets its full 2 minutes on live, jittered timestamps.
- A wall-clock step backwards no longer freezes history, sparklines and the forecast.
- The likely OOM victim is one rule in every frontend.
- `oomtop why` measures swap growth over the growing part of the history only.
- Slow sources back off (up to 60 s) and say so; values kept after a failed read are marked as carried over.
- Model-server probes share one time budget per sample, and a server that fails is left alone for 4–30 s.
- Container stats that did not fit the budget show the previous value as an estimate, and the VM sum says it is
  a lower bound.
- The TUI ranks with the anomaly, query-match and cold-start terms it documented.
- Pasted text is never read as keys, and it cancels a pending confirmation.
- The terminal is restored on SIGTERM, SIGHUP and SIGINT.
- With learning off, pinned, muted and renamed entities keep their display name.

### Security

- rusqlite 0.41 bundles SQLite 3.54, which fixes RUSTSEC-2026-0459 (CVE-2026-119375): a crafted database and
  `-wal` pair could make queries return stale process memory. oomtop only opens its own state database.
- Redaction also covers bare secret keys (`password=…`, `token=…`), comma lists (`-o username=u,password=…`),
  `--pass` / `--pwd` / `--key` flags, `sshpass -p`, and URL passwords that contain `@` or `/`.
- Group ids that embed a redacted label, a UUID or a long hex string are exported as `redacted-<8 hex>`; MCP
  `reclaim` and `oomtop reclaim --groups` accept that form back.
- `oomtop serve` checks the `Host` header on every bind, not only on loopback.
- A stop or reclaim confirmation in the TUI is re-validated on every sample and when `y` is pressed; a `y`
  within 150 ms of the prompt (800 ms after it changed) is ignored.
- The capture tool also redacts Linux login names and home directories in model-file paths.

## [0.1.0] - 2026-10-02

First public release: milestones M0 to M8 of [SPEC.md](https://github.com/iprajax/oomtop/blob/main/SPEC.md) §18. macOS (Apple Silicon first) and Linux
(x86_64, aarch64), no root required.

### Added

**Memory that tells the truth**
- Per-process memory from macOS `phys_footprint` (`proc_pid_rusage`, includes Metal allocations) and Linux
  PSS/SwapPss (`smaps_rollup`), plus GPU memory via NVML (loaded at runtime) and DRM fdinfo (AMD, Intel). RSS is
  never shown alone as "memory used", and every number carries its source and quality (`exact`, `estimate`,
  `unavailable(reason)`).
- Host memory split by what really holds RAM: apps, GPU/Metal, compressed, wired, cache; swap with the macOS
  swap ceiling (free space on the VM volume).
- Apple Silicon GPU, power and thermal data through IOReport and IOKit, without sudo, resolved at runtime so it
  degrades to `unavailable` if the API changes.

**Attribution: things, not PIDs**
- Every process is grouped into the agent session (Claude Code, Codex, Cursor, Aider, Gemini, Goose, ...), app,
  model server (Ollama, llama.cpp, sd.cpp, vLLM, LM Studio, MLX), sandbox (Virtualization.framework VMs,
  Docker/OrbStack/Podman, Firecracker, bubblewrap, Seatbelt) or build daemon that owns it, with a confidence
  per group. Uses cgroups, macOS responsible pid, session markers, ancestry, a lineage journal and user rules
  (`rules.d/*.toml`).
- Orphans (children that outlived their session) and idle groups (cost memory, do nothing) are flagged.

**Answers**
- `oomtop headroom --need SIZE | --model FILE.gguf`: can this load now? Exit code 0 (fits), 3 (fits after
  reclaim, naming what to stop), 4 (doesn't fit, with the shortfall). Checks the Metal GPU budget on Apple
  Silicon; `--model` estimates weights, KV cache and buffers from the GGUF header alone.
- `oomtop why`: ranked causes of slowness with evidence: swap storms, memory pressure / PSI, thermal pressure,
  Low Power Mode, battery, reduced clocks. Throttling is reported only under load.
- OOM forecast: when swap or available memory trends steadily toward a killer's threshold (kernel OOM,
  systemd-oomd, earlyoom, macOS jetsam) the headline gives an ETA and the likely victim; single spikes never
  trigger it.
- `oomtop reclaim [--dry-run]`: idle build daemons, orphans and idle model servers, largest estimated gain
  first. Model servers are unloaded through their own API first; then SIGTERM; SIGKILL only on a second explicit
  yes. Protected processes are never offered.
- `oomtop models`: model files on disk with size, last use, duplicates, and who has them loaded.

**Interfaces**
- TUI with htop-style per-core meters (E/P cores on Apple Silicon), `Mem`/`Swp` meters, an answer-first
  headline, Home / Processes / Models / Sandboxes / Reclaim / Timeline views, filter queries
  (`mem>2G kind:daemon idle>30m`), command palette, "why is this here?", pin, mute, rename, watch and compare.
  F1-F10 bar and four key presets (default, vim, emacs, htop).
- `oomtop mcp`: MCP server over stdio with read-only tools (`get_headroom`, `can_fit`, `top_consumers`,
  `list_groups`, `list_model_servers`, `list_sandboxes`, `explain_slowdown`, `suggest_reclaim`); `reclaim` only
  with `--allow-actions`, and only after the user accepts an MCP elicitation. Samples per call, so idle servers
  cost nothing.
- `oomtop serve`: HTTP JSON and Prometheus `/metrics` on 127.0.0.1:9469.
- `oomtop json` / `oomtop ndjson`: redacted, versioned (`schema_version` 1) snapshots for scripts.
- `oomtop doctor`: every source as ok / partial / unavailable with the reason, plus detected terminal
  capabilities.
- `--replay FIXTURE`: run the whole pipeline against a recorded machine; nothing is ever signalled.

**Make it yours**
- Layered TOML config (defaults, `/etc/oomtop`, user, drop-ins, per-host, `OOMTOP_*` environment, flags) with `oomtop config` commands,
  comment-preserving edits, a settings screen and a JSON Schema.
- Themes: the default `terminal` theme inherits your terminal's 16 colors and never paints a background;
  opt-in `mono`, `ember`, `mint`, `sand`, `coral`, `high-contrast`, `colorblind`, `none`; import from base16,
  iTerm2, Ghostty, Kitty and Alacritty; `theme check` enforces valid tokens, WCAG contrast and no blue/purple defaults.
  `NO_COLOR`, `--plain` (screen readers) and `--ascii` are honored.
- Local personalization (frecency, roles, ranking) in a local SQLite profile; `--no-learn` turns it off and
  `oomtop profile reset` forgets it.

**Packaging**
- Release workflow for Linux glibc 2.28 baseline and fully static musl builds (x86_64, aarch64), a macOS
  universal binary (codesigned and notarized when the secrets are configured), `.deb` and `.rpm`, `SHA256SUMS`,
  a checksum-verifying `install.sh`, and a Homebrew formula rendered from the checksums.
- Packaging for more channels: `cargo binstall` metadata, an npm package and PyPI wheels that carry the release
  binary (checked against `SHA256SUMS`), an AUR `oomtop-bin` package, a Nix flake, and a Docker/GHCR image. A
  publish workflow sends a release to each registry whose credential is configured; status per channel is in
  [docs/INSTALL.md](https://github.com/iprajax/oomtop/blob/main/docs/INSTALL.md).
- A landing page (GitHub Pages) with a headroom calculator driven by a recorded snapshot.
- Project governance: [CONTRIBUTING](CONTRIBUTING.md), [Code of Conduct](CODE_OF_CONDUCT.md),
  [security policy](SECURITY.md), [governance](GOVERNANCE.md), [maintainers](MAINTAINERS.md),
  [release process](docs/RELEASING.md) and [roadmap](docs/ROADMAP.md); issue forms and a PR template.
- CI: `cargo deny` (licenses, advisories, bans, sources) and `typos` jobs; Dependabot for Cargo and GitHub
  Actions.

### Security

- Command lines are redacted in every export; environments are read only for allowlisted session-marker keys,
  hashed, and never stored or exported. No telemetry; network calls go only to local adapter endpoints.
- Process identity (`pid` + start time) is re-verified immediately before any signal.

[Unreleased]: https://github.com/iprajax/oomtop/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/iprajax/oomtop/compare/v0.2.4...v0.3.0
[0.2.4]: https://github.com/iprajax/oomtop/compare/v0.2.3...v0.2.4
[0.2.3]: https://github.com/iprajax/oomtop/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/iprajax/oomtop/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/iprajax/oomtop/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/iprajax/oomtop/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/iprajax/oomtop/releases/tag/v0.1.0
