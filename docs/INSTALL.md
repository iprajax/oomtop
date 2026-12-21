# Installing oomtop

oomtop is one self-contained binary for **Linux (`x86_64`, `aarch64`)**, **macOS (`universal2`, macOS 11+)** and
**Windows 10/11 (`x86_64`, `ARM64`)**. Every channel below ships the same SHA-256-verified release binary or builds it
from the same tagged source. Pick whichever your machine already uses — or preview the full 10-view TUI with zero
install in your browser at **[prajax.com/oomtop/#terminal](https://prajax.com/oomtop/#terminal)**.

```console
$ brew install iprajax/oomtop/oomtop                                                      # macOS, Linux
$ uvx oomtop                                                                              # or: uv tool install oomtop / pipx install oomtop
$ cargo binstall oomtop-cli                                                               # prebuilt; or: cargo install oomtop-cli --locked
$ curl -fsSL https://github.com/iprajax/oomtop/releases/latest/download/install.sh | sh   # macOS, Linux (SHA-256 verified, no sudo)
$ powershell -c "irm https://github.com/iprajax/oomtop/releases/latest/download/install.ps1 | iex"   # Windows x64 / ARM64 (SHA-256 verified)
$ nix run github:iprajax/oomtop
$ docker run --rm --pid=host ghcr.io/iprajax/oomtop:0.3.0 json
$ mise use -g github:iprajax/oomtop
```

Then run `oomtop doctor` to see which sources this machine can measure, and why any unavailable sources are absent.

## Channels and status

Status as of **v0.3.0** (tagged and published on 2026-12-21). **live**: verified and installable right now. **needs
owner account**: packaging and automated `publish.yml` jobs are wired and tested, awaiting a one-time registry token
in GitHub Actions secrets (see [Maintainers](#maintainers-publishing-a-release)).

| Channel | Command | Ships | Status |
|---|---|---|---|
| Homebrew | `brew install iprajax/oomtop/oomtop` | release archive via tap `iprajax/homebrew-oomtop` (macOS universal + Linux x64/ARM64) | **live (`0.3.0`)** |
| PyPI (`uvx` / `pipx`) | `uvx oomtop`, `uv tool install oomtop`, `pipx install oomtop` | 7 native binary wheels (`macosx_11_0_universal2`, `manylinux_2_28` x64/arm64, `musllinux_1_2` x64/arm64, `win_amd64`, `win_arm64`) | **live (`0.3.0`)** |
| crates.io | `cargo install oomtop-cli --locked` | builds `oomtop` from published crates.io workspace crates | **live (`0.3.0`)** |
| cargo-binstall | `cargo binstall oomtop-cli` | prebuilt release archive (`[package.metadata.binstall]`, `.tar.gz` on Unix, `.zip` on Windows), falls back to building | **live (`0.3.0`)** |
| GitHub Releases | [releases page](https://github.com/iprajax/oomtop/releases/latest) | `oomtop-0.3.0-<target>.tar.gz`, `.zip` (Windows), `.deb`, `.rpm`, `install.sh`, `install.ps1`, `SHA256SUMS` + SLSA provenance | **live (`v0.3.0`)** |
| install script (Unix) | `curl -fsSL https://github.com/iprajax/oomtop/releases/latest/download/install.sh \| sh` | picks `gnu`/`musl` by glibc version, verifies SHA-256, installs to `~/.local/bin` (no sudo) | **live (`v0.3.0`)** |
| install script (Windows) | `powershell -c "irm https://github.com/iprajax/oomtop/releases/latest/download/install.ps1 \| iex"` | picks `x64`/`ARM64` `.zip`, verifies SHA-256, installs to `~/.local/bin` (no admin) | **live (`v0.3.0`)** |
| .deb / .rpm | `sudo apt install ./oomtop_0.3.0-1_amd64.deb`, `sudo dnf install ./oomtop-0.3.0-1.x86_64.rpm` (also `arm64` / `aarch64`) | glibc 2.28+ build | **live (`v0.3.0`)** |
| Docker / GHCR | `docker pull ghcr.io/iprajax/oomtop:0.3.0` (`:latest`) | Debian 12 distroless cc image (glibc, so NVIDIA NVML works with `--gpus all`), `linux/amd64` + `linux/arm64`, build provenance attested | **live (`0.3.0`)** |
| Nix flake | `nix run github:iprajax/oomtop`, `nix profile install github:iprajax/oomtop` | builds from `flake.nix` with `rustPlatform.buildRustPackage`; `nix develop` opens the dev shell | **live** |
| mise | `mise use -g github:iprajax/oomtop` (or `ubi:iprajax/oomtop`) | release archive | **live (`v0.3.0`)** |
| ubi | `ubi --project iprajax/oomtop --in ~/.local/bin` | release archive; add `--matching gnu` for the NVML build | **live (`v0.3.0`)** |
| eget | `eget iprajax/oomtop --to ~/.local/bin` | release archive; `--asset gnu` / `--asset musl` to choose | **live (`v0.3.0`)** |
| Scoop / WinGet | `scoop install https://raw.githubusercontent.com/iprajax/oomtop/main/packaging/scoop/oomtop.json`; WinGet manifest in `packaging/winget/iprajax.oomtop.yaml` | Windows x64 + ARM64 `.zip` release archives (SHA-256 verified) | **live manifests (`0.3.0`)** |
| Source | `cargo build --release -p oomtop-cli` | build from the repo (Rust ≥ 1.89) | **live** |
| npm | `npx oomtop`, `npm i -g oomtop` | downloads the release `.tar.gz` / `.zip`, verifies it against `SHA256SUMS` | needs owner account (`NPM_TOKEN`) |
| AUR | `yay -S oomtop-bin` | glibc release binary | needs owner account (`AUR_SSH_PRIVATE_KEY`) |
| MCP Registry | `io.github.iprajax/oomtop` | lists the npm + PyPI packages as `oomtop mcp` (stdio) | after npm (`MCP_REGISTRY_PUBLISH=true`) |
| aqua | needs an entry in [aquaproj/aqua-registry](https://github.com/aquaproj/aqua-registry) | release archive | not started |

Not planned: Snap/Flatpak (sandboxing hides the host `/proc` and other processes' memory, which defeats the
tool). Candidates after 1.0: homebrew-core, winget-pkgs, scoop main bucket, nixpkgs, Debian/Ubuntu and Fedora
repositories, conda-forge.

### Which Linux build?

| Build | Use when | GPU |
|---|---|---|
| `*-unknown-linux-gnu` (default) | glibc ≥ 2.28: RHEL/Rocky 8+, Debian 10+, Ubuntu 18.10+, Arch, Fedora | NVIDIA via NVML (`dlopen`ed from the driver at runtime), drm fdinfo |
| `*-unknown-linux-musl` | Alpine, older glibc, containers, anywhere | drm fdinfo only. Static musl can't load NVML, so NVIDIA shows as `unavailable` |

The install script and the npm package pick gnu when glibc is new enough; `cargo binstall` tries gnu, then musl. `OOMTOP_FLAVOR=musl`
(or `--musl`) forces the static build.

### Verifying a download

Every release archive is listed in the release's `SHA256SUMS`. The install scripts, the npm package, the PyPI
wheel builder and the AUR/Homebrew renderers all check it and refuse to continue on a mismatch. To check a
download by hand:

```console
$ sha256sum -c --ignore-missing SHA256SUMS        # macOS: shasum -a 256 -c --ignore-missing SHA256SUMS
$ gh attestation verify oomtop-0.3.0-universal-apple-darwin.tar.gz --repo iprajax/oomtop
```

The container image carries a GitHub build-provenance attestation:
`gh attestation verify oci://ghcr.io/iprajax/oomtop:0.3.0 -R iprajax/oomtop`.

## Docker

The image uses `gcr.io/distroless/cc-debian12:nonroot` (nonroot, no shell, minimal glibc runtime) so runtime
`dlopen` of `libnvidia-ml.so.1` works automatically when launched with `--gpus all` (NVIDIA Container Toolkit). It
runs `oomtop serve` by default; any non-interactive command works too.

```console
# /metrics (Prometheus), /api/snapshot, /api/headroom, /api/why, /healthz on the host's loopback only
$ docker run -d --name oomtop --pid=host -p 127.0.0.1:9469:9469 ghcr.io/iprajax/oomtop:0.3.0

# with NVIDIA GPU telemetry (exposes libnvidia-ml.so.1 from the host driver)
$ docker run -d --name oomtop --gpus all --pid=host -p 127.0.0.1:9469:9469 ghcr.io/iprajax/oomtop:0.3.0

# one snapshot / a stream
$ docker run --rm --pid=host ghcr.io/iprajax/oomtop:0.3.0 json --compact
$ docker run --rm --pid=host ghcr.io/iprajax/oomtop:0.3.0 ndjson --interval 5s

# full per-process PSS/SwapPss for every user's processes
$ docker run -d --pid=host --user 0 --cap-add SYS_PTRACE -p 127.0.0.1:9469:9469 ghcr.io/iprajax/oomtop:0.3.0
```

| Flag | Why |
|---|---|
| `--pid=host` | without it, oomtop sees only the container's own processes. Host-wide memory, swap and PSI are visible either way |
| `--user 0 --cap-add SYS_PTRACE` | needed to read `/proc/<pid>/smaps_rollup` of processes owned by other users. Without it those processes get only their world-readable files, and each value is labelled with its source |
| `-p 127.0.0.1:9469:9469` | inside the container `serve` listens on `0.0.0.0` (with a warning) so the port can be published. Keep the host side on loopback unless the network is trusted |
| `--network host` | lets the model-server adapters reach Ollama / llama.cpp / LM Studio on the host's `localhost` (otherwise pass `--offline`) |

The image is for Linux hosts. On macOS, Docker runs inside a VM, so a container would measure the VM, not the Mac.
Use the native binary there.

## Maintainers: publishing a release

`release.yml` builds everything on a `vX.Y.Z` tag, publishes the GitHub Release and then dispatches `publish.yml`,
which sends that version to crates.io, npm, PyPI, the AUR and the MCP Registry. `docker.yml` pushes the image on
the same tag. Full checklist: [RELEASING.md](RELEASING.md). A channel whose credential isn't configured is skipped with a notice. A version that's
already published is skipped, so re-running is safe. A manual run (`gh workflow run publish.yml -f tag=v0.3.0`)
is a dry run by default (`-f publish=true` performs live registry publishing).

| Channel | Credential (repository settings → Secrets and variables → Actions) |
|---|---|
| crates.io | secret `CARGO_REGISTRY_TOKEN`: <https://crates.io/settings/tokens>, scopes `publish-new` + `publish-update` (**configured & live**) |
| PyPI | variable `PYPI_TRUSTED_PUBLISHING=true`, with trusted publisher on PyPI (project `oomtop`, owner `iprajax`, repo `oomtop`, workflow `publish.yml`, environment `pypi`) (**configured & live**) |
| GHCR | none (`GITHUB_TOKEN`). Package `ghcr.io/iprajax/oomtop` (**configured & live**) |
| npm | secret `NPM_TOKEN`: npmjs.com → Access Tokens → Granular, read/write. Provenance is signed via OIDC |
| AUR | secret `AUR_SSH_PRIVATE_KEY`: a key added to the AUR account (<https://aur.archlinux.org/register>) |
| MCP Registry | variable `MCP_REGISTRY_PUBLISH=true`. Auth is GitHub OIDC, no secret needed (enable once npm is live) |

crates.io publish order (each crate's internal dependencies are published before it):

```
oomtop-core
oomtop-adapters  oomtop-collect  oomtop-config  oomtop-detect  oomtop-serve  oomtop-state   (need core)
oomtop-mcp (core, adapters)      oomtop-tui (core, config, state)
oomtop-cli (all of the above)    → binary `oomtop`
```

`cargo publish --workspace` (Cargo ≥ 1.90) does this ordering itself. `cargo publish --workspace --dry-run`
verifies all ten crates against a local overlay registry before anything is on crates.io.

Local checks for each channel's packaging, none of which publish anything:

```console
$ cargo publish --workspace --dry-run --allow-dirty
$ (cd packaging/npm && npm pack --dry-run)
$ uv run packaging/pypi/build_wheels.py --dist <dir with release archives + SHA256SUMS> --version 0.3.0 --out /tmp/wheels
$ uv run packaging/aur/render.py --version 0.3.0 --sums SHA256SUMS --out /tmp/aur
$ hadolint Dockerfile && actionlint
```
