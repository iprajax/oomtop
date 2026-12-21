//! Staleness probes (SPEC §5 "Time and staleness", §7 "Staleness"): cheap filesystem *metadata* checks the
//! procs sources attach to each process as a [`ProcProbeRaw`]:
//!
//! - does the working directory still exist (macOS: `stat`; Linux: the `cwd` link's " (deleted)" suffix);
//! - was the executable deleted or replaced since the process started (macOS: `stat` → missing, or an
//!   mtime later than the start; Linux: the `exe` link's " (deleted)" suffix, then whether the path exists);
//! - the git root of the working directory (the "project");
//! - for agent session roots, the modification time of the session's transcript. Claude Code keeps
//!   `~/.claude/projects/<cwd with every non-alphanumeric character replaced by '-'>/<session id>.jsonl`;
//!   Codex keeps `~/.codex/sessions/YYYY/MM/DD/rollout-<time>-<session id>.jsonl`. Only directory
//!   listings and file metadata are read — **never a transcript's content**. A transcript is matched to the
//!   session by hashing the file's session id the same way session markers are hashed
//!   ([`oomtop_core::redact::hash_marker`]), so no raw id is kept; without a match Claude Code falls back
//!   to the newest transcript of the project (an estimate) and Codex reports unavailable with a reason.
//!
//! Everything is cached: per process (re-checked every [`RECHECK_MS`]), per executable path and per
//! directory ([`PATH_TTL_MS`]), per transcript directory ([`TRANSCRIPT_TTL_MS`]). The caller bounds the
//! work per read with its time budget (SPEC §14); processes not reached keep their last result.

use crate::raw::ProcProbeRaw;
use oomtop_core::redact::hash_marker;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// A process's checks are repeated this often.
pub const RECHECK_MS: u64 = 30_000;
/// Executable / directory metadata and git roots are shared by path for this long.
pub const PATH_TTL_MS: u64 = 30_000;
/// Transcript directory listings are reused for this long.
pub const TRANSCRIPT_TTL_MS: u64 = 30_000;
pub use crate::decode::stale::DELETED_SUFFIX;
/// Ancestors walked looking for `.git`.
const MAX_GIT_DEPTH: usize = 48;
/// Codex: day directories indexed (newest first).
const CODEX_DAYS: usize = 14;
/// Entries looked at per transcript directory listing.
const MAX_DIR_ENTRIES: usize = 2_000;

/// Agents whose transcripts we know how to find.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    ClaudeCode,
    Codex,
}

fn base(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Whether a process is an agent session root we can find a transcript for (mirrors the
/// `builtin:claude-code` / `builtin:codex` detection rules; the attribution itself happens later).
pub fn agent_kind(name: &str, exe: &str, argv: &[String]) -> Option<AgentKind> {
    let exe_base = base(exe);
    let script = argv.get(1).map(String::as_str).unwrap_or("");
    let exe_norm = exe.replace('\\', "/");
    let script_norm = script.replace('\\', "/");
    let claude_names = ["claude", "claude.exe"];
    if claude_names.contains(&name)
        || claude_names.contains(&exe_base)
        || exe_norm.contains("/@anthropic-ai/claude-code/")
        || exe_norm.contains("/.local/share/claude/versions/")
        || script_norm.contains("@anthropic-ai/claude-code")
        || script_norm.contains("claude-code/cli.")
    {
        return Some(AgentKind::ClaudeCode);
    }
    let helper = [
        "codex-code-mode-host",
        "codex-code-mode-host.exe",
        "codex-linux-sandbox",
    ]
    .contains(&exe_base);
    if !helper
        && (exe_base == "codex"
            || exe_base == "codex.exe"
            || name == "codex"
            || name == "codex.exe"
            || (exe_base.starts_with("codex-")
                && (exe_base.contains("darwin")
                    || exe_base.contains("linux")
                    || exe_base.contains("windows")))
            || exe_norm.contains("/@openai/codex/")
            || script_norm.contains("@openai/codex"))
    {
        return Some(AgentKind::Codex);
    }
    None
}

/// Claude Code's project directory name for a working directory.
pub fn claude_slug(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// What the caller knows about one process.
#[derive(Debug, Clone, Default)]
pub struct ProbeInput<'a> {
    pub pid: u32,
    pub start_ms: u64,
    /// Executable path, without a " (deleted)" suffix.
    pub exe: &'a str,
    /// Linux: the `exe` link ended in " (deleted)".
    pub exe_deleted_link: bool,
    /// Working directory, without a " (deleted)" suffix.
    pub cwd: Option<&'a str>,
    /// Linux: the `cwd` link ended in " (deleted)".
    pub cwd_deleted_link: bool,
    /// macOS: `stat` the cwd and the executable (Linux trusts the links: a path seen from another mount
    /// namespace may not exist in ours).
    pub stat_paths: bool,
    pub agent: Option<AgentKind>,
    /// Hashed session ids seen on the process and its direct children (Claude Code sets its session id in
    /// its children's environment).
    pub session_hashes: Vec<String>,
}

#[derive(Debug, Default, Clone)]
struct DirIndex {
    newest: Option<u64>,
    by_hash: HashMap<String, u64>,
    files: usize,
}

/// Cached staleness probes (see the module docs).
#[derive(Debug, Clone)]
pub struct FsProbe {
    claude_projects: Option<PathBuf>,
    codex_sessions: Option<PathBuf>,
    home: Option<String>,
    procs: HashMap<(u32, u64), ProcProbeRaw>,
    /// exe path → (checked, exists, mtime)
    exes: HashMap<String, (u64, Option<bool>, Option<u64>)>,
    /// dir → (checked, exists)
    dirs: HashMap<String, (u64, Option<bool>)>,
    /// cwd → (checked, git root)
    git: HashMap<String, (u64, Option<String>)>,
    transcripts: HashMap<PathBuf, (u64, Result<DirIndex, String>)>,
    codex: Option<(u64, Result<DirIndex, String>)>,
    /// false: only the caller's links are used (no git walk, no transcripts) — for fixture roots whose
    /// paths do not belong to this machine.
    host_paths: bool,
}

impl Default for FsProbe {
    fn default() -> Self {
        Self::new()
    }
}

fn mtime_ms(m: &std::fs::Metadata) -> Option<u64> {
    m.modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64)
}

impl FsProbe {
    /// Transcript roots under `$HOME` or `$USERPROFILE` (`~/.claude/projects`, `~/.codex/sessions`).
    pub fn new() -> Self {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .filter(|h| h.is_absolute());
        let mut p = Self::with_roots(
            home.as_ref().map(|h| h.join(".claude").join("projects")),
            home.as_ref().map(|h| h.join(".codex").join("sessions")),
        );
        p.home = home.map(|h| h.to_string_lossy().trim_end_matches(['/', '\\']).to_string());
        p
    }

    /// Explicit transcript roots (tests).
    pub fn with_roots(claude_projects: Option<PathBuf>, codex_sessions: Option<PathBuf>) -> Self {
        FsProbe {
            claude_projects,
            codex_sessions,
            home: None,
            procs: HashMap::new(),
            exes: HashMap::new(),
            dirs: HashMap::new(),
            git: HashMap::new(),
            transcripts: HashMap::new(),
            codex: None,
            host_paths: true,
        }
    }

    /// Links only: no `stat`, no git walk, no transcript lookup (a procfs tree recorded elsewhere).
    pub fn links_only() -> Self {
        FsProbe {
            host_paths: false,
            ..Self::with_roots(None, None)
        }
    }

    /// The last result for a process, if it was ever checked.
    pub fn cached(&self, pid: u32, start_ms: u64) -> Option<&ProcProbeRaw> {
        self.procs.get(&(pid, start_ms))
    }

    /// True when the process was never checked or its result is older than [`RECHECK_MS`].
    pub fn due(&self, pid: u32, start_ms: u64, now_ms: u64) -> bool {
        self.procs
            .get(&(pid, start_ms))
            .is_none_or(|p| now_ms.saturating_sub(p.checked_ms) >= RECHECK_MS)
    }

    /// Forgets processes that are gone and path caches past their TTL.
    pub fn retain(&mut self, seen: &HashSet<(u32, u64)>, now_ms: u64) {
        self.procs.retain(|k, _| seen.contains(k));
        let fresh = |t: u64| now_ms.saturating_sub(t) < PATH_TTL_MS * 4;
        self.exes.retain(|_, v| fresh(v.0));
        self.dirs.retain(|_, v| fresh(v.0));
        self.git.retain(|_, v| fresh(v.0));
        self.transcripts.retain(|_, v| fresh(v.0));
    }

    fn exe_meta(&mut self, exe: &str, now: u64) -> (Option<bool>, Option<u64>) {
        if let Some((t, e, m)) = self.exes.get(exe) {
            if now.saturating_sub(*t) < PATH_TTL_MS {
                return (*e, *m);
            }
        }
        let (e, m) = match std::fs::metadata(exe) {
            Ok(md) => (Some(true), mtime_ms(&md)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Some(false), None),
            Err(_) => (None, None),
        };
        self.exes.insert(exe.to_string(), (now, e, m));
        (e, m)
    }

    fn dir_exists(&mut self, dir: &str, now: u64) -> Option<bool> {
        if let Some((t, e)) = self.dirs.get(dir) {
            if now.saturating_sub(*t) < PATH_TTL_MS {
                return *e;
            }
        }
        let e = match std::fs::metadata(dir) {
            Ok(md) => Some(md.is_dir()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
            Err(_) => None,
        };
        self.dirs.insert(dir.to_string(), (now, e));
        e
    }

    /// Nearest ancestor of `cwd` (itself included) holding a `.git` entry; `/` and `$HOME` never count
    /// (a dotfiles repository in the home directory is not every process's project).
    fn git_root(&mut self, cwd: &str, now: u64) -> Option<String> {
        if let Some((t, g)) = self.git.get(cwd) {
            if now.saturating_sub(*t) < PATH_TTL_MS {
                return g.clone();
            }
        }
        let mut found = None;
        for dir in Path::new(cwd).ancestors().take(MAX_GIT_DEPTH) {
            let s = dir.to_string_lossy();
            let trimmed = s.trim_end_matches(['/', '\\']);
            if s == "/"
                || trimmed.is_empty()
                || (trimmed.len() == 2 && trimmed.ends_with(':'))
                || self.home.as_deref() == Some(trimmed)
            {
                break;
            }
            if std::fs::symlink_metadata(dir.join(".git")).is_ok() {
                found = Some(s.into_owned());
                break;
            }
        }
        self.git.insert(cwd.to_string(), (now, found.clone()));
        found
    }

    fn index_dir(dir: &Path, codex_files: bool) -> Result<DirIndex, String> {
        let rd = std::fs::read_dir(dir).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "no transcript directory for this session".to_string(),
            _ => format!("transcript directory unreadable: {e}"),
        })?;
        let mut ix = DirIndex::default();
        for e in rd.flatten().take(MAX_DIR_ENTRIES) {
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(stem) = name.strip_suffix(".jsonl") else {
                continue;
            };
            let id = if codex_files {
                // rollout-2026-12-05T10-11-12-<uuid>: the uuid is the last 36 characters
                if stem.len() < 36 || !stem.is_char_boundary(stem.len() - 36) {
                    continue;
                }
                &stem[stem.len() - 36..]
            } else {
                stem
            };
            let Some(m) = e.metadata().ok().as_ref().and_then(mtime_ms) else {
                continue;
            };
            ix.files += 1;
            ix.newest = ix.newest.max(Some(m));
            ix.by_hash.insert(hash_marker(id), m);
        }
        Ok(ix)
    }

    fn claude_index(&mut self, cwd: &str, now: u64) -> Result<DirIndex, String> {
        let Some(root) = self.claude_projects.clone() else {
            return Err("home directory unknown".into());
        };
        let dir = root.join(claude_slug(cwd));
        if let Some((t, ix)) = self.transcripts.get(&dir) {
            if now.saturating_sub(*t) < TRANSCRIPT_TTL_MS {
                return ix.clone();
            }
        }
        let ix = Self::index_dir(&dir, false).map_err(|e| {
            if e.starts_with("no transcript directory") {
                "no Claude Code transcript directory for this working directory".to_string()
            } else {
                e
            }
        });
        self.transcripts.insert(dir, (now, ix.clone()));
        ix
    }

    fn sorted_subdirs(dir: &Path) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                    .map(|e| e.path())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v.reverse();
        v
    }

    fn codex_index(&mut self, now: u64) -> Result<DirIndex, String> {
        if let Some((t, ix)) = &self.codex {
            if now.saturating_sub(*t) < TRANSCRIPT_TTL_MS {
                return ix.clone();
            }
        }
        let ix = match self.codex_sessions.clone() {
            None => Err("home directory unknown".to_string()),
            Some(root) if !root.is_dir() => Err("no Codex session directory".to_string()),
            Some(root) => {
                let mut all = DirIndex::default();
                let mut days = 0;
                'outer: for y in Self::sorted_subdirs(&root) {
                    for m in Self::sorted_subdirs(&y) {
                        for d in Self::sorted_subdirs(&m) {
                            if days >= CODEX_DAYS {
                                break 'outer;
                            }
                            days += 1;
                            if let Ok(ix) = Self::index_dir(&d, true) {
                                all.files += ix.files;
                                all.newest = all.newest.max(ix.newest);
                                for (k, v) in ix.by_hash {
                                    let e = all.by_hash.entry(k).or_insert(v);
                                    *e = (*e).max(v);
                                }
                            }
                        }
                    }
                }
                Ok(all)
            }
        };
        self.codex = Some((now, ix.clone()));
        ix
    }

    fn transcript(&mut self, input: &ProbeInput<'_>, now: u64, out: &mut ProcProbeRaw) {
        let Some(agent) = input.agent else { return };
        let ix = match agent {
            AgentKind::ClaudeCode => match input.cwd {
                Some(cwd) => self.claude_index(cwd, now),
                None => Err("working directory unknown".to_string()),
            },
            AgentKind::Codex => self.codex_index(now),
        };
        let ix = match ix {
            Ok(ix) => ix,
            Err(e) => {
                out.transcript_error = Some(e);
                return;
            }
        };
        if let Some(m) = input
            .session_hashes
            .iter()
            .filter_map(|h| ix.by_hash.get(h))
            .max()
        {
            out.transcript_mtime_ms = Some(*m);
            out.transcript_match = Some("session".into());
            return;
        }
        match (agent, ix.newest) {
            (AgentKind::ClaudeCode, Some(m)) => {
                out.transcript_mtime_ms = Some(m);
                out.transcript_match = Some("newest".into());
            }
            (AgentKind::ClaudeCode, None) => {
                out.transcript_error =
                    Some("no transcript files in the project's transcript directory".into())
            }
            (AgentKind::Codex, _) => {
                out.transcript_error = Some(
                    "Codex transcripts are not keyed by directory and this session's id is not known".into(),
                )
            }
        }
    }

    /// Runs (or reuses, per path) the checks for one process and caches the result.
    pub fn check(&mut self, input: &ProbeInput<'_>, now_ms: u64) -> ProcProbeRaw {
        let mut out = ProcProbeRaw {
            checked_ms: now_ms,
            // macOS has no other place for the cwd (Linux keeps its `cwd` link in the file map)
            cwd: input.cwd.filter(|_| input.stat_paths).map(str::to_string),
            ..Default::default()
        };
        // working directory
        if input.cwd_deleted_link {
            out.cwd_exists = Some(false);
        } else if let Some(cwd) = input.cwd.filter(|c| !c.is_empty()) {
            out.cwd_exists = if input.stat_paths {
                self.dir_exists(cwd, now_ms)
            } else {
                Some(true)
            };
        }
        // executable
        if !input.exe.is_empty() {
            if input.exe_deleted_link {
                out.exe_exists = self.host_paths.then(|| Path::new(input.exe).exists());
            } else if input.stat_paths && self.host_paths {
                let (e, m) = self.exe_meta(input.exe, now_ms);
                out.exe_exists = e;
                out.exe_mtime_ms = m;
            } else {
                out.exe_exists = Some(true);
            }
        }
        // project and transcript (only for a directory that still exists)
        if !self.host_paths {
            self.procs.insert((input.pid, input.start_ms), out.clone());
            return out;
        }
        if let Some(cwd) = input.cwd.filter(|_| out.cwd_exists == Some(true)) {
            out.git_root = self.git_root(cwd, now_ms);
        }
        self.transcript(input, now_ms, &mut out);
        self.procs.insert((input.pid, input.start_ms), out.clone());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, SystemTime};

    fn touch(p: &Path, at: SystemTime) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"{}\n").unwrap();
        fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    fn ms(t: SystemTime) -> u64 {
        t.duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
    }

    #[test]
    fn agent_kinds_follow_the_detection_rules() {
        let none: Vec<String> = Vec::new();
        assert_eq!(
            agent_kind("claude", "/x/claude", &none),
            Some(AgentKind::ClaudeCode)
        );
        let node = vec![
            "node".to_string(),
            "/n/lib/node_modules/@anthropic-ai/claude-code/cli.js".into(),
        ];
        assert_eq!(
            agent_kind("node", "/usr/bin/node", &node),
            Some(AgentKind::ClaudeCode)
        );
        assert_eq!(
            agent_kind("Claude", "/Applications/Claude.app/x/Claude", &none),
            None
        );
        assert_eq!(agent_kind("codex", "/a/codex", &none), Some(AgentKind::Codex));
        assert_eq!(
            agent_kind("codex-code-mode-host", "/a/codex-code-mode-host", &none),
            None
        );
        assert_eq!(agent_kind("node", "/usr/bin/node", &none), None);
    }

    #[test]
    fn claude_slug_matches_claude_code() {
        assert_eq!(claude_slug("/Users/me/w.x/my_proj"), "-Users-me-w-x-my-proj");
    }

    #[test]
    fn cwd_exe_and_git_root() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        let sub = repo.join("a/b");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();
        let exe = t.path().join("bin/tool");
        touch(&exe, SystemTime::now());
        let mut p = FsProbe::with_roots(None, None);
        let sub_s = sub.to_string_lossy().into_owned();
        let exe_s = exe.to_string_lossy().into_owned();
        let r = p.check(
            &ProbeInput {
                pid: 1,
                start_ms: 5,
                exe: &exe_s,
                cwd: Some(&sub_s),
                stat_paths: true,
                ..Default::default()
            },
            1_000,
        );
        assert_eq!(r.cwd_exists, Some(true));
        assert_eq!(r.exe_exists, Some(true));
        assert!(r.exe_mtime_ms.is_some());
        assert_eq!(r.git_root.as_deref(), Some(&*repo.to_string_lossy()));
        assert!(!p.due(1, 5, 1_000 + RECHECK_MS - 1));
        assert!(p.due(1, 5, 1_000 + RECHECK_MS));
        assert_eq!(p.cached(1, 5), Some(&r));

        // the directory and the executable go away; path caches expire after PATH_TTL_MS
        fs::remove_dir_all(&repo).unwrap();
        fs::remove_file(&exe).unwrap();
        let later = 1_000 + PATH_TTL_MS;
        let r = p.check(
            &ProbeInput {
                pid: 1,
                start_ms: 5,
                exe: &exe_s,
                cwd: Some(&sub_s),
                stat_paths: true,
                ..Default::default()
            },
            later,
        );
        assert_eq!(r.cwd_exists, Some(false));
        assert_eq!(r.exe_exists, Some(false));
        assert_eq!(r.git_root, None, "no project for a directory that is gone");
    }

    #[test]
    fn linux_links_are_trusted_without_stat() {
        let mut p = FsProbe::with_roots(None, None);
        let r = p.check(
            &ProbeInput {
                pid: 2,
                start_ms: 1,
                exe: "/definitely/not/here/bin",
                exe_deleted_link: true,
                cwd: Some("/gone/dir"),
                cwd_deleted_link: true,
                ..Default::default()
            },
            0,
        );
        assert_eq!(r.cwd_exists, Some(false));
        assert_eq!(
            r.exe_exists,
            Some(false),
            "deleted, not replaced: nothing at the path"
        );
        let r = p.check(
            &ProbeInput {
                pid: 3,
                start_ms: 1,
                exe: "/bin/sh",
                exe_deleted_link: true,
                cwd: Some("/some/other/namespace"),
                ..Default::default()
            },
            0,
        );
        assert_eq!(r.exe_exists, Some(true), "replaced: a new file sits at the path");
        assert_eq!(
            r.cwd_exists,
            Some(true),
            "the link had no (deleted) suffix: not stat'ed"
        );
    }

    #[test]
    fn claude_transcript_by_session_hash_then_newest() {
        let t = tempfile::tempdir().unwrap();
        let projects = t.path().join("projects");
        let cwd = "/w/app";
        let dir = projects.join(claude_slug(cwd));
        let now = SystemTime::now();
        let old = now - Duration::from_secs(5 * 3600);
        let sid = "5d2b19d7-800c-4917-a2e5-dbd621900556";
        touch(&dir.join(format!("{sid}.jsonl")), old);
        touch(&dir.join("other.jsonl"), now);
        touch(&dir.join("notes.txt"), now);
        let mut p = FsProbe::with_roots(Some(projects.clone()), None);
        let input = ProbeInput {
            pid: 9,
            start_ms: 1,
            cwd: Some(cwd),
            agent: Some(AgentKind::ClaudeCode),
            session_hashes: vec![hash_marker(sid)],
            ..Default::default()
        };
        let r = p.check(&input, 10);
        assert_eq!(r.transcript_mtime_ms, Some(ms(old)));
        assert_eq!(r.transcript_match.as_deref(), Some("session"));
        // unknown session: the project's newest transcript, marked as such
        let r = p.check(
            &ProbeInput {
                session_hashes: vec![],
                ..input.clone()
            },
            10,
        );
        assert_eq!(r.transcript_mtime_ms, Some(ms(now)));
        assert_eq!(r.transcript_match.as_deref(), Some("newest"));
        // no directory: a reason, no time
        let r = p.check(
            &ProbeInput {
                cwd: Some("/elsewhere"),
                ..input.clone()
            },
            10,
        );
        assert_eq!(r.transcript_mtime_ms, None);
        assert!(r
            .transcript_error
            .unwrap()
            .contains("no Claude Code transcript directory"));
        // not an agent: nothing at all
        let r = p.check(&ProbeInput { agent: None, ..input }, 10);
        assert_eq!((r.transcript_mtime_ms, r.transcript_error), (None, None));
    }

    #[test]
    fn codex_transcript_only_by_session_id() {
        let t = tempfile::tempdir().unwrap();
        let sessions = t.path().join("sessions");
        let sid = "0199aaaa-bbbb-7ccc-8ddd-eeeeffff0000";
        let at = SystemTime::now() - Duration::from_secs(3600);
        touch(
            &sessions.join(format!("2026/12/04/rollout-2026-12-04T10-00-00-{sid}.jsonl")),
            at,
        );
        let mut p = FsProbe::with_roots(None, Some(sessions));
        let input = ProbeInput {
            pid: 4,
            start_ms: 1,
            agent: Some(AgentKind::Codex),
            session_hashes: vec![hash_marker(sid)],
            ..Default::default()
        };
        let r = p.check(&input, 0);
        assert_eq!(r.transcript_mtime_ms, Some(ms(at)));
        let r = p.check(
            &ProbeInput {
                session_hashes: vec![],
                ..input
            },
            0,
        );
        assert_eq!(r.transcript_mtime_ms, None);
        assert!(r.transcript_error.unwrap().contains("not keyed by directory"));
    }
}
