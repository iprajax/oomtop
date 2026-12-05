//! `StateDb::session_entries`: what the lineage journal remembers about an agent session that has ended
//! (SPEC §7 cohorts). No schema change: the existing `lineage` table already has what is needed.

use oomtop_core::attribution::LineageEntry;
use oomtop_core::{GroupKind, ProcId};
use oomtop_state::StateDb;

fn entry(pid: u32, group: &str, kind: GroupKind, sid: Option<&str>, last_seen: u64) -> LineageEntry {
    LineageEntry {
        id: ProcId::new(pid, 1_000),
        ppid: Some(1),
        group_id: group.into(),
        group_kind: kind,
        group_label: if kind == GroupKind::AgentSession {
            "Claude Code".into()
        } else {
            "gradle".into()
        },
        session_id: sid.map(str::to_string),
        spawned_by_agent: true,
        first_seen_ms: 1,
        last_seen_ms: last_seen,
        ..Default::default()
    }
}

#[test]
fn by_group_id_and_by_session_alias_stored_and_queued() {
    let mut db = StateDb::open_in_memory().unwrap();
    let sid = "abcdef0123456789";
    db.record_lineage(&[
        entry(
            10,
            "agent:claude-code:10",
            GroupKind::AgentSession,
            Some(sid),
            5_000,
        ),
        entry(
            11,
            "agent:claude-code:10",
            GroupKind::BuildDaemon,
            Some(sid),
            9_000,
        ),
        entry(12, "app:other", GroupKind::App, None, 7_000),
    ])
    .unwrap();
    db.flush().unwrap();
    // queued, not yet flushed
    db.record_lineage(&[entry(13, "daemon:x:13", GroupKind::BuildDaemon, Some(sid), 6_000)])
        .unwrap();

    let by_id = db.session_entries("agent:claude-code:10", 100).unwrap();
    let pids: Vec<u32> = by_id.iter().map(|e| e.id.pid).collect();
    assert_eq!(pids, vec![11, 10], "newest first");

    let by_alias = db.session_entries("agent:abcdef012345", 100).unwrap();
    let pids: Vec<u32> = by_alias.iter().map(|e| e.id.pid).collect();
    assert_eq!(
        pids,
        vec![11, 13, 10],
        "stored and queued rows with that session id"
    );

    assert_eq!(db.session_entries("agent:abcdef012345", 1).unwrap().len(), 1);
    assert!(db.session_entries("agent:000000000000", 100).unwrap().is_empty());
    // a non-alias key never matches by session id
    assert!(db.session_entries("agent:nothing", 100).unwrap().is_empty());
}
