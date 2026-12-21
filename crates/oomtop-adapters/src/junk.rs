//! Safe, bounded, cross-platform (macOS, Linux, Windows) unwanted cache & junk scanner and cleaner.
//!
//! Designed for local AI & developer workstations ("CCleaner-style" Analyze → Clean):
//! - **Incomplete model downloads**: Hugging Face `*.incomplete`, Ollama `blobs/*-partial*`, LM Studio
//!   `*.part` / `*.download` untouched for ≥ 1 hour.
//! - **Package & wheel download caches**: `uv`, `pip`, `npm/_cacache`, `pnpm/dlx`, `cargo/registry/cache`
//!   (`.crate` tarballs only), `Homebrew/downloads`, and `NuGet/v3-cache` untouched for ≥ 1 hour.
//! - **Old crash reports & dumps**: user crash logs (`~/Library/Logs/DiagnosticReports`,
//!   `%LOCALAPPDATA%\CrashDumps`, `~/.cache/apport`) untouched for ≥ 7 days.
//! - **Stale dev & AI temp files**: current-user entries in `$TMPDIR` / `%TEMP%` matching safe dev/AI temp
//!   prefixes (`pip-`, `uv-`, `npm-`, `v8-compile-cache`, `pytest-of-`, `rustc`, `playwright`,
//!   `torchinductor_`, `triton_`, `gradio`, `hf-`) untouched for ≥ 7 days.
//! - **Stale build caches** (`CleanScope::Aggressive`): Xcode `DerivedData` and Gradle `build-cache-1`
//!   untouched for ≥ 14 days.
//!
//! ## Safety Invariants
//! 1. **Zero `remove_dir_all`, zero symlink traversal**: every filesystem stat uses
//!    [`std::fs::symlink_metadata`]. Symlinks are never followed during scanning and never unlinked during
//!    cleaning. Only regular files (`file_type().is_file()`) are removed via [`std::fs::remove_file`],
//!    followed by bottom-up [`std::fs::remove_dir`] on empty subdirectories inside the cache root.
//! 2. **TOCTOU freshness re-check**: every candidate file's modification time is re-verified immediately
//!    before [`std::fs::remove_file`]; if a process touched the file after Analyze ran, it is skipped.
//! 3. **Current-user ownership on shared temp dirs**: on Unix, shared `/tmp` / `$TMPDIR` entries whose
//!    `uid != geteuid()` are ignored completely.
//! 4. **Bounded walk**: scanning stops cleanly once `budget` (default 500 ms) or `max_entries` (50,000) is
//!    reached, marking `truncated = true` instead of stalling the CLI.

use crate::env::HostEnv;
use oomtop_core::clean::CleanScope;
use oomtop_core::Bytes;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const HOUR: Duration = Duration::from_secs(3_600);
const SEVEN_DAYS: Duration = Duration::from_secs(7 * 86_400);
const FOURTEEN_DAYS: Duration = Duration::from_secs(14 * 86_400);

const SAFE_TEMP_PREFIXES: &[&str] = &[
    "pip-",
    "uv-",
    "npm-",
    "yarn-",
    "pnpm-",
    "v8-compile-cache",
    "pytest-of-",
    "rustc",
    "cargo-install",
    "playwright",
    "puppeteer_dev_",
    "torchinductor_",
    "triton_",
    "gradio",
    "hf-",
];

/// Disk / cache junk category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JunkCategory {
    IncompleteModels,
    PackageCaches,
    StaleTemp,
    CrashAndLogs,
    BuildCaches,
}

impl JunkCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            JunkCategory::IncompleteModels => "incomplete_models",
            JunkCategory::PackageCaches => "package_caches",
            JunkCategory::StaleTemp => "stale_temp",
            JunkCategory::CrashAndLogs => "crash_and_logs",
            JunkCategory::BuildCaches => "build_caches",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            JunkCategory::IncompleteModels => "Incomplete AI model downloads",
            JunkCategory::PackageCaches => "Package & wheel download caches",
            JunkCategory::StaleTemp => "Stale dev & AI temp files (>7d)",
            JunkCategory::CrashAndLogs => "Old crash dumps & diagnostic reports (>7d)",
            JunkCategory::BuildCaches => "Stale IDE & build caches (>14d)",
        }
    }
}

/// Options controlling the junk scan.
#[derive(Debug, Clone)]
pub struct JunkOptions {
    pub scope: CleanScope,
    pub budget: Duration,
    pub max_entries: usize,
    /// Reference "now" for deterministic tests (`SystemTime::now()` by default).
    pub now: SystemTime,
}

impl Default for JunkOptions {
    fn default() -> Self {
        JunkOptions {
            scope: CleanScope::Safe,
            budget: Duration::from_millis(1500),
            max_entries: 120_000,
            now: SystemTime::now(),
        }
    }
}

/// One verified regular file queued for safe removal (internal to the cleaner, never serialized with raw
/// user paths).
#[derive(Debug, Clone)]
pub struct JunkFile {
    pub path: PathBuf,
    pub bytes: Bytes,
    pub cutoff: SystemTime,
}

/// Summary of one scanned cache/temp bucket (e.g. "uv wheel cache", "npm cache", "Hugging Face incomplete").
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JunkBucket {
    pub id: String,
    pub category: JunkCategory,
    pub label: String,
    /// Home-masked display path (`~/.cache/uv`, `%LOCALAPPDATA%\uv\cache`, `$TMPDIR`).
    pub display_path: String,
    pub file_count: usize,
    pub bytes: Bytes,
    pub safety_note: String,
    #[serde(skip)]
    pub root_dir: PathBuf,
    #[serde(skip)]
    pub files: Vec<JunkFile>,
    #[serde(skip)]
    pub dirs_visited: Vec<PathBuf>,
}

/// Category-level summary for JSON and CLI tables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JunkCategorySummary {
    pub category: JunkCategory,
    pub title: String,
    pub bucket_count: usize,
    pub file_count: usize,
    pub bytes: Bytes,
}

/// Full read-only Analyze report over disk/cache locations.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JunkScanReport {
    pub buckets: Vec<JunkBucket>,
    pub categories: Vec<JunkCategorySummary>,
    pub total_files: usize,
    pub total_bytes: Bytes,
    pub truncated: bool,
}

/// Outcome of cleaning a [`JunkScanReport`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JunkCleanOutcome {
    pub deleted_files: usize,
    pub freed_bytes: Bytes,
    pub skipped_files: usize,
    pub errors: Vec<String>,
}

#[derive(Clone, Copy)]
enum FileRule {
    AllFiles,
    Extensions(&'static [&'static str]),
    OllamaPartial,
}

impl FileRule {
    fn matches(self, path: &Path) -> bool {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        match self {
            FileRule::AllFiles => true,
            FileRule::Extensions(exts) => exts.iter().any(|ext| {
                name.len() > ext.len() && name[name.len() - ext.len()..].eq_ignore_ascii_case(ext)
            }),
            FileRule::OllamaPartial => name.contains("-partial"),
        }
    }
}

struct RootSpec {
    id: &'static str,
    category: JunkCategory,
    label: &'static str,
    root: PathBuf,
    min_age: Duration,
    rule: FileRule,
    note: &'static str,
    shared_temp: bool,
}

fn mask_home(path: &Path, home: Option<&Path>) -> String {
    if let Some(h) = home {
        if let Ok(rel) = path.strip_prefix(h) {
            let sep = if cfg!(windows) { '\\' } else { '/' };
            let rel_s = rel.display().to_string();
            return if rel_s.is_empty() {
                "~".into()
            } else {
                format!("~{sep}{rel_s}")
            };
        }
    }
    path.display().to_string()
}

#[cfg(unix)]
fn owned_by_current_user(md: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid is always safe and side-effect free.
    let me = unsafe { libc::geteuid() };
    md.uid() == me
}

#[cfg(not(unix))]
fn owned_by_current_user(_md: &std::fs::Metadata) -> bool {
    true
}

fn candidate_roots(env: &HostEnv, scope: CleanScope) -> Vec<RootSpec> {
    let mut specs = Vec::new();
    let home = env.home.clone();
    let xdg_cache = env
        .xdg_cache_home
        .clone()
        .filter(|p| p.is_absolute())
        .or_else(|| home.as_ref().map(|h| h.join(".cache")));
    let local_app = env
        .local_app_data
        .clone()
        .filter(|p| p.is_absolute())
        .or_else(|| home.as_ref().map(|h| h.join("AppData").join("Local")));
    let mac_caches = home
        .as_ref()
        .map(|h| h.join("Library").join("Caches"))
        .filter(|p| p.is_dir());

    let mut push_unique = |spec: RootSpec| {
        if spec.root.is_absolute()
            && !specs
                .iter()
                .any(|s: &RootSpec| s.root == spec.root && s.id == spec.id)
        {
            specs.push(spec);
        }
    };

    // 1. Incomplete AI model downloads
    let mut hf_dirs: Vec<PathBuf> = env.hf_hub_cache.iter().cloned().collect();
    if let Some(h) = &home {
        hf_dirs.push(h.join(".cache").join("huggingface").join("hub"));
    }
    hf_dirs.dedup();
    for hf in hf_dirs {
        push_unique(RootSpec {
            id: "hf-incomplete",
            category: JunkCategory::IncompleteModels,
            label: "Hugging Face incomplete downloads",
            root: hf,
            min_age: HOUR,
            rule: FileRule::Extensions(&[".incomplete", ".tmp"]),
            note: "abandoned partial downloads (untouched ≥1h); finished models kept",
            shared_temp: false,
        });
    }
    for ol in env.ollama_dirs() {
        push_unique(RootSpec {
            id: "ollama-partial",
            category: JunkCategory::IncompleteModels,
            label: "Ollama partial blobs",
            root: ol.join("blobs"),
            min_age: HOUR,
            rule: FileRule::OllamaPartial,
            note: "interrupted blob pulls (untouched ≥1h); finished models kept",
            shared_temp: false,
        });
    }
    for lms in env.lm_studio_dirs() {
        push_unique(RootSpec {
            id: "lmstudio-partial",
            category: JunkCategory::IncompleteModels,
            label: "LM Studio partial downloads",
            root: lms,
            min_age: HOUR,
            rule: FileRule::Extensions(&[".part", ".download"]),
            note: "interrupted downloads (untouched ≥1h); finished models kept",
            shared_temp: false,
        });
    }

    // 2. Package & wheel download caches
    if let Some(c) = &xdg_cache {
        push_unique(RootSpec {
            id: "uv-cache",
            category: JunkCategory::PackageCaches,
            label: "uv package cache",
            root: c.join("uv"),
            min_age: HOUR,
            rule: FileRule::Extensions(&[".whl", ".tar.gz", ".zip", ".http"]),
            note: "downloaded wheel/archive cache (venv & installed tools untouched)",
            shared_temp: false,
        });
        push_unique(RootSpec {
            id: "pip-cache-xdg",
            category: JunkCategory::PackageCaches,
            label: "pip HTTP/wheel cache",
            root: c.join("pip"),
            min_age: HOUR,
            rule: FileRule::AllFiles,
            note: "regenerable pip download cache",
            shared_temp: false,
        });
        push_unique(RootSpec {
            id: "pnpm-dlx-xdg",
            category: JunkCategory::PackageCaches,
            label: "pnpm dlx cache",
            root: c.join("pnpm").join("dlx"),
            min_age: HOUR,
            rule: FileRule::AllFiles,
            note: "ephemeral pnpm dlx cache",
            shared_temp: false,
        });
        push_unique(RootSpec {
            id: "brew-downloads-xdg",
            category: JunkCategory::PackageCaches,
            label: "Homebrew bottle downloads",
            root: c.join("Homebrew").join("downloads"),
            min_age: HOUR,
            rule: FileRule::AllFiles,
            note: "already-installed bottle tarballs",
            shared_temp: false,
        });
    }
    if let Some(mc) = &mac_caches {
        push_unique(RootSpec {
            id: "uv-cache-mac",
            category: JunkCategory::PackageCaches,
            label: "uv package cache",
            root: mc.join("uv"),
            min_age: HOUR,
            rule: FileRule::Extensions(&[".whl", ".tar.gz", ".zip", ".http"]),
            note: "downloaded wheel/archive cache",
            shared_temp: false,
        });
        push_unique(RootSpec {
            id: "pip-cache-mac",
            category: JunkCategory::PackageCaches,
            label: "pip HTTP/wheel cache",
            root: mc.join("pip"),
            min_age: HOUR,
            rule: FileRule::AllFiles,
            note: "regenerable pip download cache",
            shared_temp: false,
        });
        push_unique(RootSpec {
            id: "pnpm-dlx-mac",
            category: JunkCategory::PackageCaches,
            label: "pnpm dlx cache",
            root: mc.join("pnpm").join("dlx"),
            min_age: HOUR,
            rule: FileRule::AllFiles,
            note: "ephemeral pnpm dlx cache",
            shared_temp: false,
        });
        push_unique(RootSpec {
            id: "brew-downloads-mac",
            category: JunkCategory::PackageCaches,
            label: "Homebrew bottle downloads",
            root: mc.join("Homebrew").join("downloads"),
            min_age: HOUR,
            rule: FileRule::AllFiles,
            note: "already-installed bottle tarballs",
            shared_temp: false,
        });
    }
    if let Some(h) = &home {
        push_unique(RootSpec {
            id: "npm-cacache",
            category: JunkCategory::PackageCaches,
            label: "npm tarball cache",
            root: h.join(".npm").join("_cacache"),
            min_age: HOUR,
            rule: FileRule::AllFiles,
            note: "regenerable npm HTTP cache (node_modules untouched)",
            shared_temp: false,
        });
        push_unique(RootSpec {
            id: "cargo-crate-cache",
            category: JunkCategory::PackageCaches,
            label: "Cargo .crate tarball cache",
            root: h.join(".cargo").join("registry").join("cache"),
            min_age: HOUR,
            rule: FileRule::Extensions(&[".crate"]),
            note: "compressed .crate archives (~/.cargo/bin untouched)",
            shared_temp: false,
        });
    }
    if let Some(la) = &local_app {
        push_unique(RootSpec {
            id: "uv-cache-win",
            category: JunkCategory::PackageCaches,
            label: "uv package cache",
            root: la.join("uv").join("cache"),
            min_age: HOUR,
            rule: FileRule::Extensions(&[".whl", ".tar.gz", ".zip", ".http"]),
            note: "downloaded wheel/archive cache",
            shared_temp: false,
        });
        push_unique(RootSpec {
            id: "pip-cache-win",
            category: JunkCategory::PackageCaches,
            label: "pip HTTP/wheel cache",
            root: la.join("pip").join("Cache"),
            min_age: HOUR,
            rule: FileRule::AllFiles,
            note: "regenerable pip download cache",
            shared_temp: false,
        });
        push_unique(RootSpec {
            id: "npm-cacache-win",
            category: JunkCategory::PackageCaches,
            label: "npm tarball cache",
            root: la.join("npm-cache").join("_cacache"),
            min_age: HOUR,
            rule: FileRule::AllFiles,
            note: "regenerable npm HTTP cache",
            shared_temp: false,
        });
        push_unique(RootSpec {
            id: "nuget-cache-win",
            category: JunkCategory::PackageCaches,
            label: "NuGet HTTP cache",
            root: la.join("NuGet").join("v3-cache"),
            min_age: HOUR,
            rule: FileRule::AllFiles,
            note: "regenerable NuGet HTTP response cache",
            shared_temp: false,
        });
    }

    // 3. Old user crash dumps & diagnostic reports (>7d)
    if let Some(h) = &home {
        push_unique(RootSpec {
            id: "macos-crash-reports",
            category: JunkCategory::CrashAndLogs,
            label: "macOS user crash reports",
            root: h.join("Library").join("Logs").join("DiagnosticReports"),
            min_age: SEVEN_DAYS,
            rule: FileRule::Extensions(&[".ips", ".crash", ".diag", ".spin"]),
            note: "user crash/hang logs older than 7 days",
            shared_temp: false,
        });
    }
    if let Some(la) = &local_app {
        push_unique(RootSpec {
            id: "windows-crash-dumps",
            category: JunkCategory::CrashAndLogs,
            label: "Windows user crash dumps",
            root: la.join("CrashDumps"),
            min_age: SEVEN_DAYS,
            rule: FileRule::Extensions(&[".dmp"]),
            note: "crash dump files older than 7 days",
            shared_temp: false,
        });
    }
    if let Some(c) = &xdg_cache {
        push_unique(RootSpec {
            id: "linux-apport",
            category: JunkCategory::CrashAndLogs,
            label: "Linux user crash cache",
            root: c.join("apport"),
            min_age: SEVEN_DAYS,
            rule: FileRule::AllFiles,
            note: "cached crash reports older than 7 days",
            shared_temp: false,
        });
    }

    // 4. Stale dev/AI temp leftovers (>7d)
    let tmp = env
        .tmpdir
        .clone()
        .filter(|p| p.is_absolute())
        .unwrap_or_else(std::env::temp_dir);
    if tmp.is_absolute() {
        push_unique(RootSpec {
            id: "stale-dev-temp",
            category: JunkCategory::StaleTemp,
            label: "Stale dev & AI temp leftovers",
            root: tmp,
            min_age: SEVEN_DAYS,
            rule: FileRule::AllFiles,
            note: "pip/uv/npm/pytest/rustc/torch/playwright temp files older than 7 days",
            shared_temp: true,
        });
    }

    // 5. Aggressive scope: stale build caches (>14d)
    if scope == CleanScope::Aggressive {
        if let Some(h) = &home {
            push_unique(RootSpec {
                id: "xcode-derived-data",
                category: JunkCategory::BuildCaches,
                label: "Xcode DerivedData (>14d)",
                root: h
                    .join("Library")
                    .join("Developer")
                    .join("Xcode")
                    .join("DerivedData"),
                min_age: FOURTEEN_DAYS,
                rule: FileRule::AllFiles,
                note: "Xcode build intermediates untouched for ≥14 days",
                shared_temp: false,
            });
            push_unique(RootSpec {
                id: "gradle-build-cache",
                category: JunkCategory::BuildCaches,
                label: "Gradle build cache (>14d)",
                root: h.join(".gradle").join("caches").join("build-cache-1"),
                min_age: FOURTEEN_DAYS,
                rule: FileRule::AllFiles,
                note: "Gradle task output cache untouched for ≥14 days",
                shared_temp: false,
            });
        }
    }

    specs
}

#[allow(clippy::too_many_arguments)]
fn walk_dir_bounded(
    bucket_id: &str,
    dir: &Path,
    is_root: bool,
    shared_temp: bool,
    rule: FileRule,
    cutoff: SystemTime,
    deadline: Instant,
    visited: &mut usize,
    max_entries: usize,
    truncated: &mut bool,
    files: &mut Vec<JunkFile>,
    subdirs: &mut Vec<PathBuf>,
) {
    if Instant::now() >= deadline || *visited >= max_entries {
        *truncated = true;
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        if Instant::now() >= deadline || *visited >= max_entries {
            *truncated = true;
            return;
        }
        *visited += 1;
        let path = entry.path();
        if is_root {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if shared_temp && !SAFE_TEMP_PREFIXES.iter().any(|p| name.starts_with(p)) {
                    continue;
                }
                if bucket_id.starts_with("uv-cache")
                    && (name.starts_with("archive-")
                        || name.starts_with("builds-")
                        || name.starts_with("interpreter-"))
                {
                    continue;
                }
            } else if shared_temp {
                continue;
            }
        }
        let Ok(md) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let ft = md.file_type();
        // NEVER follow or delete symlinks.
        if ft.is_symlink() {
            continue;
        }
        if shared_temp && !owned_by_current_user(&md) {
            continue;
        }
        if ft.is_dir() {
            subdirs.push(path.clone());
            walk_dir_bounded(
                bucket_id,
                &path,
                false,
                shared_temp,
                rule,
                cutoff,
                deadline,
                visited,
                max_entries,
                truncated,
                files,
                subdirs,
            );
        } else if ft.is_file() && rule.matches(&path) {
            let old_enough = md.modified().map(|m| m <= cutoff).unwrap_or(false);
            let len = md.len();
            if old_enough && len > 0 {
                files.push(JunkFile {
                    path,
                    bytes: len,
                    cutoff,
                });
            }
        }
    }
}

/// Scans well-known user cache & leftover locations read-only within `opts.budget`.
pub fn scan_junk(env: &HostEnv, opts: &JunkOptions) -> JunkScanReport {
    let deadline = Instant::now() + opts.budget;
    let mut visited = 0usize;
    let mut truncated = false;
    let mut buckets = Vec::new();
    let home = env.home.as_deref();

    for spec in candidate_roots(env, opts.scope) {
        if Instant::now() >= deadline || visited >= opts.max_entries {
            truncated = true;
            break;
        }
        let Ok(root_md) = std::fs::symlink_metadata(&spec.root) else {
            continue;
        };
        // Refuse symlinked cache roots so a symlink never redirects outside the expected directory.
        if root_md.file_type().is_symlink() || !root_md.file_type().is_dir() {
            continue;
        }
        let cutoff = opts
            .now
            .checked_sub(spec.min_age)
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let bucket_deadline = (Instant::now() + Duration::from_millis(300)).min(deadline);
        let bucket_cap = visited.saturating_add(15_000).min(opts.max_entries);
        let mut bucket_trunc = false;
        let mut files = Vec::new();
        let mut dirs_visited = Vec::new();
        walk_dir_bounded(
            spec.id,
            &spec.root,
            true,
            spec.shared_temp,
            spec.rule,
            cutoff,
            bucket_deadline,
            &mut visited,
            bucket_cap,
            &mut bucket_trunc,
            &mut files,
            &mut dirs_visited,
        );
        truncated |= bucket_trunc;
        if files.is_empty() {
            continue;
        }
        let bytes: Bytes = files.iter().map(|f| f.bytes).fold(0, u64::saturating_add);
        buckets.push(JunkBucket {
            id: spec.id.to_string(),
            category: spec.category,
            label: spec.label.to_string(),
            display_path: mask_home(&spec.root, home),
            file_count: files.len(),
            bytes,
            safety_note: spec.note.to_string(),
            root_dir: spec.root,
            files,
            dirs_visited,
        });
    }

    buckets.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.id.cmp(&b.id)));

    let mut by_cat: BTreeMap<JunkCategory, (usize, usize, Bytes)> = BTreeMap::new();
    let mut total_files = 0usize;
    let mut total_bytes: Bytes = 0;
    for b in &buckets {
        let e = by_cat.entry(b.category).or_insert((0, 0, 0));
        e.0 += 1;
        e.1 += b.file_count;
        e.2 = e.2.saturating_add(b.bytes);
        total_files += b.file_count;
        total_bytes = total_bytes.saturating_add(b.bytes);
    }

    let mut categories: Vec<JunkCategorySummary> = by_cat
        .into_iter()
        .map(
            |(category, (bucket_count, file_count, bytes))| JunkCategorySummary {
                category,
                title: category.title().to_string(),
                bucket_count,
                file_count,
                bytes,
            },
        )
        .collect();
    categories.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.category.cmp(&b.category)));

    JunkScanReport {
        buckets,
        categories,
        total_files,
        total_bytes,
        truncated,
    }
}

/// Safely deletes the analyzed regular files in `report` (re-verifying `symlink_metadata`, regular-file
/// status, root containment, and modification cutoff right before unlinking each file), then prunes empty
/// leaf subdirectories inside each bucket's root.
pub fn clean_junk(report: &JunkScanReport) -> JunkCleanOutcome {
    let mut out = JunkCleanOutcome::default();

    for bucket in &report.buckets {
        // Re-verify the bucket root itself has not been replaced with a symlink.
        let Ok(root_md) = std::fs::symlink_metadata(&bucket.root_dir) else {
            continue;
        };
        if root_md.file_type().is_symlink() || !root_md.file_type().is_dir() {
            out.skipped_files += bucket.files.len();
            continue;
        }
        for jf in &bucket.files {
            if !jf.path.starts_with(&bucket.root_dir) {
                out.skipped_files += 1;
                continue;
            }
            let Ok(md) = std::fs::symlink_metadata(&jf.path) else {
                // Already gone.
                continue;
            };
            let ft = md.file_type();
            if ft.is_symlink() || !ft.is_file() {
                out.skipped_files += 1;
                continue;
            }
            let still_stale = md.modified().map(|m| m <= jf.cutoff).unwrap_or(false);
            if !still_stale {
                out.skipped_files += 1;
                continue;
            }
            let actual_len = md.len();
            match std::fs::remove_file(&jf.path) {
                Ok(()) => {
                    out.deleted_files += 1;
                    out.freed_bytes = out.freed_bytes.saturating_add(actual_len);
                }
                Err(e) => {
                    out.skipped_files += 1;
                    if out.errors.len() < 8 {
                        out.errors.push(format!("{}: {e}", bucket.label));
                    }
                }
            }
        }
        // Prune now-empty subdirectories deepest-first (never removes the cache root itself, never removes
        // non-empty directories).
        let mut dirs = bucket.dirs_visited.clone();
        dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        for d in dirs {
            if d.starts_with(&bucket.root_dir) && d != bucket.root_dir {
                if let Ok(md) = std::fs::symlink_metadata(&d) {
                    if !md.file_type().is_symlink() && md.file_type().is_dir() {
                        let _ = std::fs::remove_dir(&d);
                    }
                }
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_and_cleans_stale_caches_while_skipping_fresh_files_and_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let tmpdir = tmp.path().join("tmp");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&tmpdir).unwrap();

        // 1. Hugging Face incomplete model download + a finished .safetensors weight file (must NEVER be touched!)
        let hf_blobs = home.join(".cache/huggingface/hub/models--qwen/blobs");
        std::fs::create_dir_all(&hf_blobs).unwrap();
        let incomplete = hf_blobs.join("abc123.incomplete");
        let finished = hf_blobs.join("model.safetensors");
        std::fs::write(&incomplete, vec![b'x'; 4096]).unwrap();
        std::fs::write(&finished, vec![b'w'; 8192]).unwrap();

        // 2. npm cache file
        let npm_dir = home.join(".npm/_cacache/content-v2/sha512");
        std::fs::create_dir_all(&npm_dir).unwrap();
        let npm_blob = npm_dir.join("deadbeef");
        std::fs::write(&npm_blob, vec![b'n'; 2048]).unwrap();

        // 3. Stale temp file matching safe prefix vs unrelated user file in tmpdir (must NEVER be touched!)
        let pip_tmp = tmpdir.join("pip-unpack-12345");
        std::fs::create_dir_all(&pip_tmp).unwrap();
        let pip_file = pip_tmp.join("pkg.whl");
        std::fs::write(&pip_file, vec![b'p'; 1024]).unwrap();
        let user_notes = tmpdir.join("my-important-notes.txt");
        std::fs::write(&user_notes, b"keep me").unwrap();

        #[cfg(unix)]
        {
            let target = tmp.path().join("outside-secret.txt");
            std::fs::write(&target, b"secret").unwrap();
            std::os::unix::fs::symlink(&target, npm_dir.join("sym")).unwrap();
        }

        let env = HostEnv {
            home: Some(home.clone()),
            xdg_cache_home: Some(home.join(".cache")),
            tmpdir: Some(tmpdir.clone()),
            ..Default::default()
        };

        // At `now = SystemTime::now()`, everything was just created (< 1h / < 7d old) → nothing is flagged!
        let fresh_rep = scan_junk(&env, &JunkOptions::default());
        assert_eq!(
            fresh_rep.total_files, 0,
            "fresh active downloads/caches must never be touched"
        );

        // Simulate 8 days later → incomplete HF download, npm cache, and pip-unpack temp are flagged, while
        // finished `model.safetensors`, `my-important-notes.txt`, and symlinks are untouched!
        let future = JunkOptions {
            now: SystemTime::now() + Duration::from_secs(8 * 86_400),
            ..Default::default()
        };
        let rep = scan_junk(&env, &future);
        assert_eq!(rep.total_files, 3, "{:?}", rep.buckets);
        assert_eq!(rep.total_bytes, 4096 + 2048 + 1024);

        let cleaned = clean_junk(&rep);
        assert_eq!(cleaned.deleted_files, 3);
        assert_eq!(cleaned.freed_bytes, 4096 + 2048 + 1024);
        assert!(!incomplete.exists());
        assert!(finished.exists(), "finished model weights must stay untouched");
        assert!(!npm_blob.exists());
        assert!(!pip_file.exists());
        assert!(user_notes.exists(), "non-cache temp files must stay untouched");
        #[cfg(unix)]
        assert!(
            tmp.path().join("outside-secret.txt").exists(),
            "symlink target untouched"
        );
    }
}
