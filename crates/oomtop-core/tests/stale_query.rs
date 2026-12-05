//! Query keys and sort keys for time and staleness (SPEC §7 "Staleness", query.rs docs), and the export
//! view of the new fields (SPEC §13).

use oomtop_core::model::{GroupTotals, MemBreakdown, Member};
use oomtop_core::query::{
    eval, parse_filter, sort_groups_by_time, understand, EntityView, Term, TimeMetric, Vocabulary,
};
use oomtop_core::staleness::{apply, EndedSession, StalenessConfig};
use oomtop_core::{Group, GroupKind, Measured, ProcId, Process, Snapshot};
use std::collections::BTreeMap;

const NOW: u64 = 2_000_000_000_000;
const H: u64 = 3600;

/// (id, age h, cpu s, idle h, footprint GiB, cwd missing)
fn snap(rows: &[(&str, u64, f64, u64, u64, bool)]) -> Snapshot {
    let mut s = Snapshot {
        taken_at_ms: NOW,
        ..Default::default()
    };
    for (i, (id, age_h, cpu, idle_h, gib, gone)) in rows.iter().enumerate() {
        let p = Process {
            id: ProcId::new(100 + i as u32, NOW - age_h * H * 1000),
            name: format!("{id}-proc"),
            cwd: Some(format!("/w/{id}")),
            cwd_missing: Some(*gone),
            project: Some("/w/secret-project-token-ghp_abcdefghijklmnopqrstuvwxyz0123456789".into()),
            cpu_time_s: Measured::exact(*cpu, "test"),
            idle_for_s: Measured::estimate(idle_h * H, "test"),
            mem: MemBreakdown {
                footprint_or_pss: Measured::exact(gib << 30, "test"),
                ..Default::default()
            },
            ..Default::default()
        };
        s.groups.push(Group {
            id: id.to_string(),
            kind: GroupKind::BuildDaemon,
            label: id.to_string(),
            fingerprint: "fp".into(),
            root: Some(p.id),
            members: vec![Member {
                id: p.id,
                ..Default::default()
            }],
            idle_for_s: Some(idle_h * H),
            totals: GroupTotals {
                footprint: Measured::exact(gib << 30, "test"),
                process_count: 1,
                ..Default::default()
            },
            ..Default::default()
        });
        s.processes.push(p);
    }
    apply(&mut s, &StalenessConfig::default(), &BTreeMap::new());
    s
}

fn matching(s: &Snapshot, q: &str) -> Vec<String> {
    let e = parse_filter(q).unwrap_or_else(|err| panic!("{q}: {err}"));
    s.groups
        .iter()
        .filter(|g| eval(&e, &EntityView::from_group(g, s)))
        .map(|g| g.id.clone())
        .collect()
}

fn fixture() -> Snapshot {
    snap(&[
        // 2 days old, 1 s of CPU (duty ~0.0006 %), idle 40 h, 3 GiB, cwd gone
        ("old", 48, 1.0, 40, 3, true),
        // 2 h old, busy (duty 50 %), not idle
        ("busy", 2, 3600.0, 0, 1, false),
        // 30 h old, idle 5 h, 1 GiB (rent 5 GiB·h)
        ("mid", 30, 10.0, 5, 1, false),
    ])
}

/// Table: query → matching group ids.
#[test]
fn time_filters_table() {
    let s = fixture();
    for (q, want) in [
        ("age>1d", vec!["old", "mid"]),
        ("age > 1d", vec!["old", "mid"]),
        ("age:>36h", vec!["old"]),
        ("age<3h", vec!["busy"]),
        ("duty<1%", vec!["old", "mid"]),
        ("duty>=10", vec!["busy"]),
        ("rent>10", vec!["old"]),
        ("rent>=5gh", vec!["old", "mid"]),
        ("stale", vec!["old"]),
        ("state:stale", vec!["old"]),
        ("-stale", vec!["busy", "mid"]),
        ("stale>0.5", vec!["old"]),
        ("staleness>=50%", vec!["old"]),
        ("age>1d duty<1% -stale", vec!["mid"]),
        ("rent>1000 or age<3h", vec!["busy"]),
        // `state:*` globs never see the hidden value entries
        ("state:time*", vec![]),
    ] {
        assert_eq!(matching(&s, q), want, "{q}");
    }
}

#[test]
fn unknown_values_never_match_and_bad_values_are_errors() {
    // a view built by hand without time values: comparisons are unknown, not zero
    let v = EntityView {
        name: "x".into(),
        ..Default::default()
    };
    assert!(!eval(&parse_filter("age<1d").unwrap(), &v));
    assert!(!eval(&parse_filter("rent<1").unwrap(), &v));
    let mut v = v;
    v.set_time_value(TimeMetric::Age, Some(10.0));
    assert!(eval(&parse_filter("age<1m").unwrap(), &v));
    assert_eq!(v.time_value(TimeMetric::Age), Some(10.0));
    v.set_time_value(TimeMetric::Age, None);
    assert_eq!(v.time_value(TimeMetric::Age), None);

    for bad in [
        "age>soon",
        "duty<lots",
        "rent>-1",
        "stale>2",
        "age:1d",
        "stale:yes",
    ] {
        assert!(parse_filter(bad).is_err(), "{bad} must be an error");
    }
}

#[test]
fn canonical_form_round_trips() {
    for q in ["age>1d", "duty<1", "rent>10.5", "stale>=0.5", "age>90m"] {
        let e = parse_filter(q).unwrap();
        let back = parse_filter(&e.to_string()).unwrap();
        assert_eq!(e, back, "{q} → {e}");
        assert!(matches!(e, oomtop_core::query::Expr::Term(Term::TimeCmp { .. })));
    }
    assert_eq!(parse_filter("age>1d").unwrap().to_string(), "age>1d");
}

#[test]
fn sort_keys() {
    let s = fixture();
    let order = |m: TimeMetric| {
        let mut gs: Vec<&Group> = s.groups.iter().collect();
        sort_groups_by_time(&mut gs, m);
        gs.iter().map(|g| g.id.clone()).collect::<Vec<_>>()
    };
    assert_eq!(order(TimeMetric::Age), ["old", "mid", "busy"], "oldest first");
    assert_eq!(
        order(TimeMetric::Duty),
        ["old", "mid", "busy"],
        "least used first"
    );
    assert_eq!(order(TimeMetric::Rent), ["old", "mid", "busy"], "most rent first");
    assert_eq!(order(TimeMetric::Stale)[0], "old");
    // `:sort age` is understood
    let u = understand(":sort age", &Vocabulary::default());
    assert_eq!(u.sort_time, Some(TimeMetric::Age));
    assert_eq!(u.sort, None);
    let u = understand(":sort gpu", &Vocabulary::default());
    assert_eq!(u.sort_time, None);
    assert!(u.sort.is_some());
}

#[test]
fn exports_redact_projects_sentences_and_cohort_ids() {
    let mut s = fixture();
    // a leftover of a dead session whose id is secret-shaped
    s.groups[0].owner_group = Some("agent:deadbeef0001".into());
    s.groups[0].label = "ghp_abcdefghijklmnopqrstuvwxyz0123456789".into();
    let mut ended = BTreeMap::new();
    ended.insert(
        "agent:deadbeef0001".to_string(),
        EndedSession {
            label: "Claude Code".into(),
            last_seen_ms: Some(NOW - H * 1000),
        },
    );
    apply(&mut s, &StalenessConfig::default(), &ended);
    assert_eq!(s.cohorts.len(), 1);
    let r = oomtop_core::redact::redact_snapshot(&s);
    let text = serde_json::to_string(&r).unwrap();
    assert!(
        !text.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
        "secrets in project paths, labels and evidence are redacted"
    );
    // cohort group lists follow the renamed group ids
    let gid = &r.groups[0].id;
    assert_eq!(&r.cohorts[0].group_ids[0], gid);
    assert_eq!(r.groups[0].cohort.as_deref(), Some(r.cohorts[0].id.as_str()));
}
