//! `oomtop ports` end to end on the hand-made `fixtures/macos/net-ports.json` (any OS), plus `json` carrying
//! the redacted network view. Private config/state directories; nothing is sampled live except where named.

use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn fixture() -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/macos/net-ports.json")
        .to_string_lossy()
        .into_owned()
}

fn run(args: &[&str]) -> (i32, String) {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_oomtop"))
        .env("XDG_CONFIG_HOME", dir.path().join("config"))
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .env_remove("OOMTOP_CONFIG")
        .stdin(Stdio::null())
        .args(["--replay", &fixture(), "--offline"])
        .args(args)
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn ports_answer_first_with_typed_findings() {
    let (code, text) = run(&["ports", "--links"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(
        text.lines().next().unwrap(),
        "1 of your servers is reachable from your network."
    );
    // a scannable table: exposed server first, roles named, reach in words
    let rows: Vec<&str> = text
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("PORT"))
        .skip(1)
        .take_while(|l| !l.trim().is_empty())
        .collect();
    assert_eq!(rows.len(), 3, "{text}");
    assert!(
        rows[0].trim_start().starts_with("11434")
            && rows[0].contains("network")
            && rows[0].contains("model server"),
        "{text}"
    );
    assert!(
        text.contains("EXPOSED: A model server Ollama listens on all interfaces"),
        "{text}"
    );
    assert!(text.contains("OLLAMA_HOST=127.0.0.1"), "{text}");
    assert!(
        text.contains("stale tunnel: ssh -L (ssh) has been open for 3 h"),
        "{text}"
    );
    assert!(text.contains("via tcp :11434  (1 connection)"), "{text}");
    assert!(
        text.contains("via unix /tmp/ollama.sock  (1 connection)"),
        "{text}"
    );
}

#[test]
fn ports_exposed_flag_keeps_the_answer_line() {
    // --exposed keeps only the exposed rows; the answer line is the same
    let (_, text) = run(&["ports", "--exposed"]);
    assert!(text.starts_with("1 of your servers is reachable"), "{text}");
}

#[test]
fn ports_exposed_and_json() {
    let (_, text) = run(&["ports", "--exposed"]);
    assert!(text.contains("11434") && !text.contains("5173"), "{text}");
    let (code, out) = run(&["ports", "--json", "--links"]);
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["collected"], true);
    // JSON lists every listener, unix sockets included; the text summary counts network ports only.
    let listeners = v["listeners"].as_array().unwrap();
    assert_eq!(listeners.len(), 4);
    assert_eq!(listeners.iter().filter(|l| l["proto"] != "unix").count(), 3);
    let m = &v["links"];
    assert_eq!(m["counts"], serde_json::json!([[2]]));
    let model = m["servers"][0]["group_id"].as_str().unwrap();
    assert_eq!(v["clients_connected"][model], 2);
    assert!(!out.contains("203.0.113.1"), "foreign addresses never exported");
}

#[test]
fn json_snapshot_carries_the_network_view_without_foreign_addresses() {
    let (code, out) = run(&["json"]);
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    let net = &v["net"];
    assert_eq!(net["collected"], true);
    assert!(!net["listeners"].as_array().unwrap().is_empty());
    assert!(!out.contains("203.0.113.1") && !out.contains("\"handle\""));
    let public = net["sockets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["remote"]["port"] == 443)
        .unwrap();
    assert_eq!(
        public["remote"],
        serde_json::json!({"port": 443, "class": "public"})
    );
}
