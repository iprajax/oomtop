# oomtop command reference

`oomtop --help` and `oomtop <command> --help` print the same information from the binary itself.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | ok · for `headroom`: **yes**, it fits now |
| 1 | error (or `headroom`: couldn't measure; `config validate` / `theme check`: problems found) |
| 2 | usage error (bad flag or value, e.g. `--need banana`; a duration above `366d`; a `--config` / `OOMTOP_CONFIG` file that does not exist, except for `config init`, `edit` and `set`) |
| 3 | `headroom`: **yes after reclaim** — fits if the listed idle groups are stopped |
| 4 | `headroom`: **no** — doesn't fit even after reclaim |

## Global flags (any position)

| Flag | Effect |
|---|---|
| `--config PATH` | use PATH instead of `~/.config/oomtop/config.toml` (also `OOMTOP_CONFIG`); drop-ins, themes, keymap and rules are read from its directory |
| `--no-learn` | don't record learning signals or refresh the machine profile (also `OOMTOP_NO_LEARN=1`) |
| `--plain` | linear, screen-reader-friendly output instead of the TUI (automatic for `TERM=dumb` and pipes) |
| `--ascii` | ASCII glyphs only |
| `--theme NAME` | theme for this run |
| `--color auto\|truecolor\|256\|16\|none` | color depth for this run (`NO_COLOR` always wins) |
| `--offline` | no HTTP calls to local model-server APIs (process-level detection only) |
| `--replay FIXTURE` | run against a recorded machine (`fixtures/…json`); state is not written and nothing is ever signalled |
| `--set KEY=VALUE` | override any setting for this run (repeatable), e.g. `--set appearance.theme=none` |

## Commands

### `oomtop` — the TUI

Ranked groups (agent sessions, apps, model servers, sandboxes, build daemons), true-memory bar, swap trend and
forecast, pressure, thermal/throttle badge.

- **10 built-in views (`1`–`9` & `0`)**: `1 Home`, `2 Processes`, `3 Models`, `4 Sandboxes`, `5 Reclaim`,
  `6 Timeline` (`v` cycles List → Lifelines → Strata streamgraph; `s` toggles baseline), `7 Map` (2D Braille
  treemap with nested member boxes and staleness hatching), `8 Network` (ports, exposure findings, client × server
  matrix, and D3-style Braille force-directed connection graph), `9 Clean` (interactive `[✓]`/`[ ]` checkbox RAM +
  disk cache + idle VM cleaner: `Space` toggle, `c` clean all, `a` cycle Safe → All → None, `A` toggle Safe vs
  Aggressive scope, `Enter`/`x` confirm & clean, `r` rescan), and `0 Tools` (zero-subcommand in-TUI hub for
  Startup Bloat Manager, Smart Model Slimmer, VM & Browser/Electron `[Sub-Role]` breakdown, 15m Post-Mortem OOM
  Flight Recorder, Cross-Agent Memory Reservations, Pressure Guard, Stale & Leftovers, Ports, and Doctor).
- **Clickable `▲` / `▼` typed column sorting**: click any table column header across `1 Home`, `2 Processes`,
  `3 Models`, `4 Sandboxes`, `8 Network`, and `9 Clean` (or run `:sort <col> [asc|desc]` / `:sort default` / `F6`)
  to sort by its true data type (bytes, CPU %, duty %, idle rent, staleness score, age, counts, PIDs, port numbers
  vs case-insensitive strings, with missing/`n/a` values always sorted last) and click again to flip `▲`/`▼`
  (`^`/`v` in `--ascii`).
- **Quick controls**: `.` hide/show system processes, `b` group by owner/project/kind/sandbox/cohort, `/` filter,
  `:` or `Ctrl-K` command palette, `x` stop/unload, `z` suspend, `J`/`K` (or mouse wheel) scroll split details
  pane, `Esc` back to previous view, `Ctrl-Z` background to shell, `?` help, `,` settings.
See [UX.md](../UX.md) §7 for keys; `oomtop keys list` for the effective bindings.

### `oomtop headroom [--need SIZE | --model PATH] [--gpu SIZE] [--json]`

"Can I load this now?" Without a need, prints the budget: available memory, safety margin, headroom, GPU/Metal
budget, pressure, swap trend and forecast.

| Option | |
|---|---|
| `--need SIZE` | host RAM needed: `13G`, `500M`, `1.5GiB` (K/M/G/T and KiB… are 1024ⁿ; KB/MB/GB are 1000ⁿ) |
| `--model PATH` | a `.gguf` file or a safetensors/MLX directory; only headers and `config.json` are read |
| `--ctx N` | context length for the KV-cache estimate (default: the model's, capped at 8192) |
| `--kv-type TYPE` | KV cache element type: `f16` (default), `q8_0`, `q4_0`, … |
| `--parallel N` | parallel sequences (llama.cpp `-np`, `OLLAMA_NUM_PARALLEL`) |
| `--offload auto\|gpu\|cpu` | `auto`: GPU-resident on Apple Silicon with a Metal budget, host RAM otherwise |
| `--gpu SIZE` | memory that must also fit the GPU budget (discrete GPUs) |
| `--json` | the full answer: `fit` (`answer`: `yes` / `yes_after_reclaim` / `no`), `need`, `headroom`, `reason`, `notes`, `as_of_ms`, `valid_for_s`, `expires_at_ms`, and `estimate` for `--model` |

The answer is advisory and valid for about 10 s; the calling session is never proposed for reclaim.

### `oomtop why [--last-oom] [--json]`

Ranked causes of slowness or memory pressure with evidence and a fix: imminent OOM, swap storm, memory pressure, thermal
throttling and GPU throttling (only when something is busy), Low Power Mode, low battery, CPU saturation. Lists sources that couldn't
be measured. With `--last-oom`, reconstructs post-mortem culprits from the rolling 15-minute flight recorder (`flight_frame` in `state.db`), correlating lowest available memory, peak swap, OS OOM/Jetsam kills, and groups that spiked or vanished.

### `oomtop reclaim [--dry-run] [--yes] [--groups a,b] [--wait 5s] [--json]`

Idle build daemons, orphans and idle model servers, largest estimated gain first.

1. Lists each group, its estimated RAM gain (and swap freed, separately), idle time and the planned action:
   the model server's own unload (Ollama `keep_alive: 0`, `lms unload`) when available, otherwise SIGTERM to the
   group root.
2. Asks `[y/N]`. `--yes` confirms exactly the listed plan; without a terminal and without `--yes` it refuses.
3. Waits up to `--wait` for the groups to exit, then offers SIGKILL for survivors — only after a second,
   interactive confirmation (`--yes` never escalates).
4. Reports the memory actually freed.

`--groups` takes the ids printed by `oomtop reclaim` itself (raw ids) and also the exported ids that MCP, `json`
and `serve` print (`…redacted-<8 hex>…`); the command's own output keeps the raw id. When `--groups` names only
groups that can't be reclaimed, nothing is stopped and the exit code is 1, also with `--dry-run`. A model
server that is busy is skipped for a gentle unload too, unless named with `--groups`. `--dry-run` never creates
or writes the state store.

`--json` prints exactly one JSON document on stdout; the plan and progress go to stderr. Its `status` is one of
`dry_run`, `nothing_to_do`, `refused`, `cancelled`, `needs_confirmation`, `replay`, `done`, `still_running`,
`failed`.

Never targeted: oomtop itself, its terminal/shell ancestry, the calling agent's session, protected names
(`protected.names`), system groups, and anything owned by another user. Suspend is not reclaim.

### `oomtop clean [--dry-run | --analyze] [--ram] [--disk] [--aggressive] [--containers] [--yes] [--wait 5s] [--json]`

CCleaner-style "Smart Clean" (Analyze → Confirm → Clean) across live RAM and unwanted developer / AI disk caches.

1. **RAM & Unwanted Processes**: finds orphaned processes (including leftovers of ended agent sessions), idle
   processes whose working directory or executable was deleted, forgotten suspended (`Ctrl-Z`) jobs, abandoned
   local servers listening on a port with zero connected clients, idle model servers (unloaded gently via API
   first, e.g. Ollama `keep_alive: 0`, `lms unload`), and idle build daemons.
2. **Unwanted Caches & Disk Junk**: scans regenerable caches without following or deleting symlinks — incomplete
   Hugging Face / Ollama / LM Studio partial downloads (untouched ≥ 1 h), `uv` / `pip` / `npm` / `pnpm` /
   `Cargo` `.crate` / `Homebrew` / `NuGet` download caches, old user crash reports (> 7 d), stale dev/AI temp
   leftovers in `$TMPDIR` / `%TEMP%` (> 7 d), and compacts `oomtop`'s SQLite `state.db`.
3. Asks `[y/N]` after printing the categorized Analyze report (or exits immediately with `--dry-run` /
   `--analyze`). `--yes` confirms the listed plan non-interactively; `--aggressive` adds stale > 12 h idle agent
   sessions, extra duplicate project instances, and > 14 d IDE/build caches; `--containers` prunes exited Docker
   or Podman containers. Reports measured before → after RAM and disk bytes freed.

### `oomtop startup [--disable ID | --enable ID] [--user-only] [--json]`

Cross-platform Startup & Login Bloat Manager across macOS (`~/Library/LaunchAgents`, `/Library/LaunchAgents`, `/Library/LaunchDaemons`), Linux (`~/.config/autostart`, `/etc/xdg/autostart`, `~/.config/systemd/user`), and Windows (`Startup` folder and `HKCU\...\Run`). Correlates configured login items with live RAM footprint, process duty cycle, and broken/uninstalled binaries, and safely toggles user-owned login items (`--disable` / `--enable`) without touching system daemons.

### `oomtop reserve [--need SIZE] [--gpu SIZE] [--ttl 60s] [--owner NAME] [--note TEXT] [--release ID_OR_OWNER] [--list] [--json]`

Short-lived cross-agent memory/VRAM leases (`5s`..`1h` TTL, auto-expiring on crash) stored in `state.db` and subtracted from `oomtop headroom` and MCP `get_headroom` / `can_fit` so parallel AI coding agents do not simultaneously see free memory and collide into OOM.

### `oomtop guard [--warn-eta 3m] [--interval 5s] [--auto-unload-models] [--once] [--no-notify] [--json]`

Memory pressure watchdog that triggers native desktop notifications (macOS Notification Center, Linux `notify-send`, Windows balloon alert) when OOM forecast ETA drops at or below `--warn-eta` or host memory pressure hits `Critical`. With `--auto-unload-models`, gently unloads idle API-managed model weights (Ollama / LM Studio) without ever sending process kill signals.

### `oomtop stale [--json] [--limit N]`

What has been sitting around, and why it looks abandoned (SPEC §7 "Staleness"). The first line is the answer
("3 things are stale, holding 4.1 GiB." or "Nothing is stale."). When something is stale, an aligned table
follows, biggest first, up to `--limit` rows (default 10): WHAT (the group; a pid is added when two share a
name), MEMORY, ALIVE (age) and WHY (a few words per piece of evidence), then the next command to run. Ids,
scores (0–1), duty cycle, idle rent and groups with only weak evidence are in `--json`. The evidence:

- the working directory no longer exists;
- the executable was deleted, or replaced since the process started (it still runs the old version);
- a process is stopped (state T);
- orphaned (its agent session or tool is gone; names the session when the lineage journal knows it);
- idle longer than `thresholds.stale_idle_s` (default 4 h);
- an agent session whose transcript was not modified for `thresholds.stale_transcript_s` (default 12 h; only
  the file's modification time is read, never its content);
- listening on a port with nobody connected (only for model servers, build daemons, loose dev servers and
  orphans: apps, agent sessions and sandboxes listen idle by design).

A group is flagged stale when its score reaches `thresholds.stale_score` (default 0.5) and it is at least
`thresholds.stale_min_age_s` old. Then two sections when they apply: **Left behind by ended agent sessions**
and **Running more than once in the same project**. Protected, system and oomtop's own groups, and apps the OS
ships (anything under `/System`, `/usr/libexec`, `/usr/sbin`), are never scored. Bold and dim only on a
terminal and never with `NO_COLOR`; piped output is plain. Works with `--replay` (all frames are played, so idle times grow as in the
TUI). `--json` prints `{ schema_version, taken_at_ms, thresholds, stale_count, groups[], cohorts[], duplicates[] }`
(redacted like `oomtop json`). Nothing is ever stopped: use `oomtop reclaim` for that.

### `oomtop models [--slim] [--cold-days 30] [--json] [--no-hash]`

Model files on disk (SPEC §10): the Hugging Face cache (`$HF_HUB_CACHE`), Ollama (`$OLLAMA_MODELS`,
`~/.ollama/models`), LM Studio (`~/.lmstudio/models`), the llama.cpp cache and every folder in `models.folders`.
Largest first, with format, last use (atime, coarse on `noatime` mounts), duplicates (same size and the same hash
of the first and last MiB) with the space a single copy would save, and which model server or process has each
file loaded right now. With `--slim`, runs the Smart Model Slimmer & Fit Advisor: flags safe unloaded duplicate copies, cold models unused for `--cold-days`, maximum context length that fits now, and quantization recommendations (`Q4_K_M`, `--kv-type q8_0`) when weights exceed the host GPU/RAM budget. Only directory entries are read, plus 2 MiB of each duplicate candidate (`--no-hash` skips
that). `--json` prints the index with home-relative (`~/…`) paths.

### `oomtop ports [--json] [--exposed] [--links]`

Listening ports → process → group (SPEC §5 "Network"): bind address and scope (loopback · all interfaces ·
specific), protocol, age (the process's: a socket's own open time is not visible), connected clients, role
(model server, MCP server, dev server, tunnel, container port) and, for `docker-proxy`, the container port.
The first line is the answer: "6 ports listening. No dev server, model server or container is reachable from
your network." (followed by which other ports are open to the network and who holds them), or "1 of your servers
is reachable from your network." Then typed findings in words: `EXPOSED` (a model/MCP/dev server or tunnel on 0.0.0.0 / `::`, with
the fix: bind 127.0.0.1), `idle` (such a server listening ≥ 1 h with no client now), `stale tunnel`
(`kubectl port-forward`, `ssh -L/-D` ≥ 1 h old, no client), `public tunnel` (ngrok, cloudflared, tailscale
funnel) and `conflict` (one TCP port bound by several owners on overlapping addresses). Then one aligned table,
exposed servers first, then servers with a role, then what you run (agents, model servers, build daemons,
sandboxes), then apps and the system: PORT (`/udp` when not TCP), OWNER (group · process pid), REACH (`this
machine`, `network` or the bound address), CLIENTS, UP (process age) and ROLE (only when some row has one).
Bold and dim only on a terminal, never with `NO_COLOR`. `--exposed` keeps only all-interface listeners; `--links` adds who talks to whom: loopback TCP pairs and (macOS) unix-socket peers,
aggregated per group. `--json` prints listeners, tunnels, findings, conflicts, links (with `--links`: ordered
clients × servers with a count matrix) and per-group `clients_connected`, redacted like `json`. Works with
`--replay`.

Current user's processes only (other users' sockets need root and are counted, not listed); on Linux a process
in another network namespace is reported as such, not joined with the wrong tables. Observation only: oomtop
never connects, resolves names or probes ports. Foreign addresses are never stored or exported: only their
class (loopback, private, public, …) and port.

### `oomtop sandboxes [--json]`

Containers, VMs and local Kubernetes (SPEC §8.3, §11). The output lists, in order:

- **Limits**, most urgent first: one sentence each with usage, limit, percent, growth per minute, an ETA with
  confidence when the trend is real, and OOM kills (cgroup `memory.events`, or Docker's `OOMKilled` / the
  Kubernetes last termination reason). An ETA needs at least 2 min of readings, so a one-shot command usually
  shows none; the TUI, `serve` and `--replay` keep the history.
- **VM slack**: the memory an engine VM holds that its containers do not use ("held by the VM, not used by
  containers; restarting the engine returns it"). It is an estimate and never counted as reclaim.
- **Clusters**, as a node → namespace → pod → container tree, with QoS class, limits, restarts and the last
  exit reason.
- **Sandboxes**, with start time and a last OOM kill.
- **Stale containers**: running with about 0 CPU for ≥ 2 min, or stopped, with the writable layer when known.
- **Kubernetes contexts** with their safety verdict, and the relevant **source statuses**.

`--json` prints all of it (`limits`, `clusters`, `containers`, `vm_slack`, `stale_containers`, `namespaces`,
`kube_contexts`, `sandboxes`, `status`; empty lists are omitted), redacted like `json`.

Kubernetes is read only from loopback API servers (SPEC §13), over HTTP or HTTPS. For HTTPS the kubeconfig's
`certificate-authority(-data)` is the only trusted root (system roots are never used); client certificates
(`client-certificate(-data)` + `client-key(-data)`) and bearer tokens (`token`, `tokenFile`) are sent as
configured. `insecure-skip-tls-verify: true` is honoured for these loopback servers and shown as "certificate not
verified". Contexts with `exec` or `auth-provider` credentials, a `proxy-url`, or a non-loopback server are
refused with a reason; a loopback context whose CA or client certificate cannot be used is listed as local but
not callable, with the reason (for example "cluster CA could not be parsed"). Nothing is ever started, stopped
or removed.

### `oomtop ns [--json]`

Linux namespace sets (SPEC §11): the current user's processes, grouped by the namespaces they do not share with
oomtop. Each set shows its member count, memory total, which namespaces differ (`pid+net+mnt…`), the sandbox,
group and owner group it belongs to, and how many other users' processes were not inspected. On macOS it says
that namespaces do not exist there and points to `oomtop sandboxes`. `--json` includes `supported` and the
`linux.ns` status.

### `oomtop json [--compact]` · `oomtop ndjson [--interval 2s] [--count N]`

A snapshot (schema version 1) as JSON, or one per interval as newline-delimited JSON (minimum interval 250 ms).
`--count 0` prints nothing. With `--replay`, `ndjson` ends after the fixture's last frame even when `--count`
asks for more (`fixtures/linux/nvidia-oom-trend.json` gives 16 lines).
Every measured number is `{ "value", "source", "quality" }`; unavailable values are `null` with the reason,
never 0. Command lines are redacted; environments are never included.

Time and staleness fields (additive, schema version unchanged; left out of a snapshot that never computed them):
per process `age_s`, `cpu_time_s`, `duty_pct`, `idle_rent_gib_h`, `cwd_missing`, `exe_change`
(`deleted` / `replaced`), `project` (git root of the working directory, else the directory),
`transcript_mtime_ms` (agent session roots), `listening_no_clients` (reserved); per group `age_s` (root, else
oldest member), `cpu_time_s`, `duty_pct`, `longest_idle_s` / `longest_idle`, `idle_rent_gib_h`, `project`,
`cohort`, `staleness { score, stale, evidence[{ signal, weight, sentence, pid, members }] }`; on the snapshot
`cohorts[]` and `duplicates[]`. Paths and sentences are redacted like the cwd.

### `oomtop serve [--listen 127.0.0.1:9469] [--allow-host NAME]`

HTTP: `/api/snapshot` (redacted JSON), `/api/headroom`, `/api/why`, `/api` (the route list), `/metrics`
(Prometheus: host series and per-group series labelled by `kind` and `label`; no per-pid series), `/healthz`.
`/snapshot`, `/headroom` and `/why` without the prefix still answer as aliases. Binds loopback unless told
otherwise, with a warning. `--listen` takes `host:port` with an IP address or a host name.

The `Host` header is checked on every bind. Loopback names are always accepted; on a non-loopback bind so are IP
addresses and this host's name; `--allow-host NAME` (repeatable) adds another, such as a reverse proxy's public
name. One request is served per connection. Errors: 408 when a request takes too long to arrive, 431 when its
headers are too large, and `/healthz` answers 503 when sampling has stalled. Prometheus has at most 50 group
series per metric: the largest groups keep their own, the rest fold into `label="(other)"` per kind, and
those count toward the 50.

### `oomtop mcp [--allow-actions]`

MCP server over stdio for agents. See [mcp.md](mcp.md).

### `oomtop doctor [--json] [--no-probe]`

Host, every source's status (`available` / `partial` / `unavailable`) with the reason and a hint — plus
`missing` for a source this OS normally has that the running build didn't report at all — terminal capabilities
(truecolor, Kitty keyboard protocol, synchronized output, OSC 8 hyperlinks, OSC 11 background color, SGR mouse,
focus events), config files and errors, rules, state store, privileges. When run in a terminal it queries the
terminal directly (OSC 11, `CSI ? u`, DECRQM, a DECRQSS read-back of a 24-bit test color, then DA1; bounded to
200 ms, never on `TERM=dumb`/`linux`) and says which answers came from the terminal and which from the
environment.

### `oomtop config …`

`init [--force] [--print]` · `edit [--host]` · `print [--effective] [--origin] [KEY]` · `validate` ·
`set KEY VALUE [--layer user|host|dropin:NAME]` · `unset KEY [--layer …]` · `schema [KIND] [--write DIR]`.
See [config.md](config.md).

### `oomtop theme …`

`list` · `preview [NAME] [--variant dark|light]` · `check NAME` · `import FILE [--name N] [--force] [--print]` ·
`export NAME [-o FILE]`. See [themes.md](themes.md).

### `oomtop keys list [--conflicts] [--preset default|vim|emacs|htop]`

Effective key bindings per context (preset plus `keymap.toml`); `--conflicts` prints only conflicting bindings and
exits 1 if there are any, or one line — `no conflicts (preset default, 56 bindings checked)` — and exits 0.

### `oomtop profile show [--json] | export | reset [--yes] | stats [--json]`

The local profile (UX §6): machine facts, detected roles (local LLM, diffusion, agent-heavy, JVM/Android, web dev,
containers) and what they adapt, plus remembered entities with their frecency. `export` prints everything learned
as JSON (no command lines, no environments). `reset` forgets it (the lineage journal is kept). `stats` shows local
UX metrics (Hit@3, keystrokes to target, reformulation and dismiss rates). Stored in
`$XDG_STATE_HOME/oomtop/state.db`; nothing leaves the machine.
