# Roadmap

Where oomtop is, what is not done yet, and what is undecided. This is a plan, not a promise: priorities change
with what users report. The detailed milestone table is [SPEC.md §18](../SPEC.md#18-milestones); open design
questions are [SPEC.md §19](../SPEC.md#19-open-questions). Ideas go to
[Discussions](https://github.com/iprajax/oomtop/discussions/categories/ideas); spec changes follow the RFC-lite
process in [GOVERNANCE.md](../GOVERNANCE.md#rfc-lite-changing-specmd-or-uxmd).

Last reviewed: 2026-12-22.

## Where we are: 0.3.0 (pre-1.0)

Milestones **M0 to M8 are implemented across macOS, Linux and Windows**, and **v0.3.0 is live on GitHub Releases,
Homebrew (`iprajax/homebrew-oomtop`), crates.io (`oomtop-cli`), `cargo-binstall`, PyPI (`uvx oomtop` across 7
platform wheels), and Docker/GHCR (`ghcr.io/iprajax/oomtop`)**, plus an interactive zero-install browser terminal at
[prajax.com/oomtop/#terminal](https://prajax.com/oomtop/#terminal).

Shipped capabilities include: true memory (`phys_footprint`, Linux `smaps_rollup` PSS/SwapPss, Windows
`WorkingSetPrivateSize` + Commit Charge + DXGI/NVML), attribution (including Browser/Electron helper sub-roles),
headroom & header-only model sizing (`GGUF`, `safetensors`, `MLX`, DeepSeek/Kimi MLA, hybrid SSM), cross-agent
memory reservations (`oomtop reserve` + MCP `reserve_memory`), OOM forecast + 15m post-mortem OOM flight recorder
(`why --last-oom`), pressure watchdog (`oomtop guard`), CCleaner-style Smart Clean (`oomtop clean` + TUI `9 Clean`),
in-TUI `0 Tools` hub, Startup Bloat Manager (`oomtop startup`), Smart Model Slimmer (`oomtop models --slim`), VM RAM
Shrinker, clickable `▲`/`▼` typed column sorting, MCP and `serve`, model-server and sandbox adapters (including local
Kubernetes over HTTPS and Windows Docker/Podman named pipes + WSL2), staleness, ports and Braille network graphs,
personalization, themes and the settings screen.

What is **not** yet done before `1.0`:

| Gap | Why it matters | Status |
|---|---|---|
| Secondary registry tokens (`npm`, `AUR`, MCP Registry) & upstream Scoop/WinGet buckets | `brew`, `cargo install`, `cargo binstall`, `uvx` (PyPI), `.deb`/`.rpm`, `install.sh`/`install.ps1` and GHCR are all live on `v0.3.0`; `npx oomtop` and `yay -S oomtop-bin` await one-time registry tokens | Per-channel status is in [INSTALL.md](INSTALL.md#channels-and-status) |
| macOS & Windows binaries not Developer ID / Authenticode signed | Gatekeeper / SmartScreen prompts on direct browser downloads (`brew`, `uvx`, `cargo` and `install.sh` work cleanly) | Needs Apple Developer ID + Windows signing certificates in release secrets |
| Acceptance #1 (a ~10 GB Metal model server shows ≈10 GB in its group) verified only on a synthetic snapshot | It is the motivating case | Capture an `m5-air-studio` fixture while the server runs |
| Acceptance #2 (reclaim gain within 15 % of the measured gain) not measured live | Gain estimates are labeled as estimates until then | Needs a run that actually stops the idle daemons |
| Acceptance #5 (`why` reports throttling under load, nothing when idle) shown on fixtures only | Throttle detection on real hardware | A hot fanless Mac run and an NVIDIA box |
| Real GPUs on Linux (NVML, amdgpu, i915), thermal zones/RAPL, systemd-oomd pressure | The VM has none of them | Needs contributor hardware or fixtures ([CONTRIBUTING.md](../CONTRIBUTING.md#fixtures-recorded-machines)) |
| Full third-party notice set for every Rust dependency | Required for clean binary redistribution | `cargo about` (or similar) before 1.0 |

## Next: 0.4 and on the way to 1.0 (M9)

M9 is final registry polish, hardware validation and 1.0. Concretely:

1. **Finish the remaining secondary registries.** Wire `NPM_TOKEN`, `AUR_SSH_PRIVATE_KEY` and
   `MCP_REGISTRY_PUBLISH=true`, and submit PRs to upstream `winget-pkgs` and Scoop `main` once version churn
   settles.
2. **Close the live acceptance gaps** above (#1, #2, #5), each with a recorded fixture so it stays covered in CI.
3. **Signed and notarized macOS and Windows builds.**
4. **More machines.** Recorded fixtures and ground-truth runs from NVIDIA, AMD and Intel GPU boxes, Linux
   laptops and Windows workstations.
5. **Compressor-space forecast on macOS** (jetsam's "compressor space shortage"), not forecast today.
6. **More channels after 1.0:** `.deb`/`.rpm` apt/dnf repositories, nixpkgs, conda-forge, and `homebrew-core`.

1.0 means: the public interface in [docs/RELEASING.md](RELEASING.md#what-semver-covers) is stable, every
acceptance test in SPEC §17 has been verified on real hardware, and macOS builds are signed and notarized.

## Open questions (SPEC §19)

| # | Question | Current thinking |
|---|---|---|
| 1 | **Cross-agent reservations.** `can_fit` is advisory; a `reserve({bytes, ttl})` lease shared through `oomtop-state` would stop two agents loading at once | **Shipped in `v0.3.0`:** `oomtop reserve`, MCP `reserve_memory` (`--allow-actions`), and TUI `0 Tools -> Reservations` (`5s`..`1h` TTL leases applied in `headroom` and `can_fit`) |
| 2 | **VM memory on macOS.** Footprint under-counts Virtualization.framework guests | Spike: configured size vs host compressor deltas vs task ports (with sudo); shown as a lower bound until then |
| 3 | **Per-process Metal split.** Can IOAccelerator user clients attribute GPU memory per pid without root? | Deferred; per-process Metal stays inside `phys_footprint`, which is correct for totals |
| 4 | **agtop NDJSON import** (tokens/cost alongside memory) | Not before 1.0; token/cost tracking itself stays a non-goal |
| 5 | **Guest agent** for per-process detail inside VMs | Not for v1 |
| - | **Private macOS APIs** (IOReport, `sandbox_check`) in distributed builds | Shipped, resolved at runtime, degrade to `unavailable`; revisit if a macOS release breaks them |

Resolved: license MIT; IOReport shipped behind a runtime check; suspend (SIGSTOP) is CPU/thermal relief only and
never counts as reclaim.

## Not planned

The v1 non-goals from SPEC §2, so nobody spends time on them by accident: token or cost tracking of cloud LLM
APIs (agtop does it), fleet or cluster monitoring (single machine only), kernel modules or eBPF as a
requirement, a background daemon or launch agent, and auto-killing or auto-suspending anything without explicit
confirmation.
