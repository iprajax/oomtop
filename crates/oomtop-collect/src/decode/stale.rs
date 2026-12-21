//! Pure decoding of the staleness inputs (SPEC §5 "Time and staleness"): a [`ProcProbeRaw`] and the Linux
//! `exe` / `cwd` links become `Process::{cwd_missing, exe_change, project, transcript_mtime_ms}`. CPU time
//! is decoded by each OS decoder (it comes with the rusage / stat it already parses).

use crate::raw::ProcProbeRaw;
use oomtop_core::staleness::ExeChange;
use oomtop_core::{Measured, Process};

/// An executable replaced less than this after the process started is not called "replaced" (an install
/// that finished while the process was starting).
pub const EXE_REPLACED_SLACK_MS: u64 = 2_000;

/// Linux `exe` / `cwd` links of deleted files end in this.
pub const DELETED_SUFFIX: &str = " (deleted)";

/// Splits a `/proc/<pid>/{exe,cwd}` link target into (path, deleted).
pub fn strip_deleted(link: &str) -> (&str, bool) {
    match link.strip_suffix(DELETED_SUFFIX) {
        Some(p) => (p, true),
        None => (link, false),
    }
}

/// Directories that are nobody's project: `/`, `C:\`, a home directory (`/Users/<name>`, `/home/<name>`,
/// `C:\Users\<name>`, `/root`, `/var/root`), or a Windows system directory (`C:\Windows*`). Daemons and
/// apps run there; grouping them by it says nothing.
pub fn is_nobodys_project(dir: &str) -> bool {
    let d = dir.trim_end_matches(['/', '\\']);
    if d.is_empty() || d == "/root" || d == "/var/root" {
        return true;
    }
    // Bare Windows drive root (`C:` after trimming trailing `\`).
    if d.len() == 2 && d.as_bytes()[0].is_ascii_alphabetic() && d.as_bytes()[1] == b':' {
        return true;
    }
    let parts: Vec<&str> = d
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && !(s.len() == 2 && s.ends_with(':')))
        .collect();
    if matches!(parts.first(), Some(first) if first.eq_ignore_ascii_case("Windows")) {
        return true;
    }
    matches!(parts.as_slice(), [u, _] if u.eq_ignore_ascii_case("Users") || *u == "home")
}

/// Source label of transcript times.
pub const SOURCE_TRANSCRIPT: &str = "agent transcript mtime (content never read)";

/// Applies a probe to a decoded process. `linux_links`: `Some((exe_deleted, cwd_deleted))` on Linux, where
/// the links (already stripped into `p.exe` / `p.cwd`) are the evidence; `None` on macOS, where the probe's
/// `stat` results are.
pub fn apply_probe(p: &mut Process, probe: Option<&ProcProbeRaw>, linux_links: Option<(bool, bool)>) {
    match linux_links {
        Some((exe_deleted, cwd_deleted)) => {
            if p.cwd.is_some() {
                p.cwd_missing = Some(cwd_deleted);
            }
            if exe_deleted {
                // Something at the path again: replaced (an upgrade renamed a new file over it).
                p.exe_change = Some(match probe.and_then(|x| x.exe_exists) {
                    Some(true) => ExeChange::Replaced,
                    _ => ExeChange::Deleted,
                });
            }
        }
        None => {
            if let Some(x) = probe {
                if p.cwd.is_none() {
                    p.cwd = x.cwd.clone();
                }
                p.cwd_missing = x.cwd_exists.map(|e| !e);
                p.exe_change = match (x.exe_exists, x.exe_mtime_ms) {
                    (Some(false), _) => Some(ExeChange::Deleted),
                    (Some(true), Some(m))
                        if p.id.start_time > 0 && m > p.id.start_time + EXE_REPLACED_SLACK_MS =>
                    {
                        Some(ExeChange::Replaced)
                    }
                    _ => None,
                };
            }
        }
    }
    let cwd_project = || {
        p.cwd
            .clone()
            .filter(|c| p.cwd_missing == Some(false) && !is_nobodys_project(c))
    };
    let Some(x) = probe else {
        p.project = cwd_project();
        return;
    };
    p.project = x.git_root.clone().or_else(cwd_project);
    p.transcript_mtime_ms = match (x.transcript_mtime_ms, x.transcript_match.as_deref()) {
        (Some(t), Some("session")) => Measured::exact(t, SOURCE_TRANSCRIPT),
        (Some(t), _) => Measured::estimate(
            t,
            "newest transcript of the session's project (session not identified; content never read)",
        ),
        (None, _) => match &x.transcript_error {
            Some(e) => Measured::unavailable(SOURCE_TRANSCRIPT, e.clone()),
            None => Measured::default(),
        },
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use oomtop_core::{ProcId, Quality};

    fn proc(start: u64) -> Process {
        Process {
            id: ProcId::new(1, start),
            exe: "/bin/x".into(),
            ..Default::default()
        }
    }

    #[test]
    fn root_and_home_are_nobodys_project() {
        for d in ["/", "/Users/me", "/home/me/", "/root", "/var/root"] {
            assert!(is_nobodys_project(d), "{d}");
        }
        for d in ["/Users/me/w/app", "/home/me/src", "/opt/svc", "/tmp"] {
            assert!(!is_nobodys_project(d), "{d}");
        }
        let mut p = proc(5);
        p.cwd = Some("/".into());
        apply_probe(&mut p, Some(&ProcProbeRaw::default()), Some((false, false)));
        assert_eq!(p.project, None);
    }

    #[test]
    fn strip() {
        assert_eq!(strip_deleted("/usr/bin/x (deleted)"), ("/usr/bin/x", true));
        assert_eq!(strip_deleted("/usr/bin/x"), ("/usr/bin/x", false));
    }

    #[test]
    fn macos_exe_and_cwd_table() {
        let start = 1_000_000;
        // (exists, mtime, expected)
        for (exists, mtime, want) in [
            (Some(false), None, Some(ExeChange::Deleted)),
            (Some(true), Some(start + 60_000), Some(ExeChange::Replaced)),
            (Some(true), Some(start + 1_000), None),
            (Some(true), Some(start - 5_000), None),
            (None, None, None),
        ] {
            let mut p = proc(start);
            let x = ProcProbeRaw {
                cwd: Some("/w/app/sub".into()),
                cwd_exists: Some(true),
                exe_exists: exists,
                exe_mtime_ms: mtime,
                git_root: Some("/w/app".into()),
                ..Default::default()
            };
            apply_probe(&mut p, Some(&x), None);
            assert_eq!(p.exe_change, want, "{exists:?} {mtime:?}");
            assert_eq!(p.cwd.as_deref(), Some("/w/app/sub"));
            assert_eq!(p.cwd_missing, Some(false));
            assert_eq!(p.project.as_deref(), Some("/w/app"));
        }
        let mut p = proc(start);
        let x = ProcProbeRaw {
            cwd: Some("/w/gone".into()),
            cwd_exists: Some(false),
            ..Default::default()
        };
        apply_probe(&mut p, Some(&x), None);
        assert_eq!(p.cwd_missing, Some(true));
        assert_eq!(p.project, None, "a missing directory is nobody's project");
        // no probe at all (older fixtures): nothing is claimed
        let mut p = proc(start);
        apply_probe(&mut p, None, None);
        assert_eq!(
            (p.cwd_missing, p.exe_change, p.project.clone()),
            (None, None, None)
        );
    }

    #[test]
    fn linux_links_table() {
        for (exe_del, cwd_del, exists, exe_want, cwd_want) in [
            (false, false, None, None, Some(false)),
            (true, false, Some(false), Some(ExeChange::Deleted), Some(false)),
            (true, false, Some(true), Some(ExeChange::Replaced), Some(false)),
            (true, true, None, Some(ExeChange::Deleted), Some(true)),
        ] {
            let mut p = proc(5);
            p.cwd = Some("/w/x".into());
            let x = ProcProbeRaw {
                exe_exists: exists,
                ..Default::default()
            };
            apply_probe(&mut p, Some(&x), Some((exe_del, cwd_del)));
            assert_eq!(p.exe_change, exe_want);
            assert_eq!(p.cwd_missing, cwd_want);
            assert_eq!(p.project.is_some(), !cwd_del, "cwd as project unless deleted");
        }
    }

    #[test]
    fn transcript_quality_follows_the_match() {
        let mut p = proc(5);
        let mut x = ProcProbeRaw {
            transcript_mtime_ms: Some(42),
            transcript_match: Some("session".into()),
            ..Default::default()
        };
        apply_probe(&mut p, Some(&x), None);
        assert_eq!(p.transcript_mtime_ms.value, Some(42));
        assert_eq!(p.transcript_mtime_ms.quality, Quality::Exact);
        x.transcript_match = Some("newest".into());
        apply_probe(&mut p, Some(&x), None);
        assert_eq!(p.transcript_mtime_ms.quality, Quality::Estimate);
        x.transcript_mtime_ms = None;
        x.transcript_error = Some("no Codex session directory".into());
        apply_probe(&mut p, Some(&x), None);
        assert_eq!(
            p.transcript_mtime_ms.unavailable_reason(),
            Some("no Codex session directory")
        );
    }
}
