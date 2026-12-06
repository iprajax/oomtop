//! The Kubernetes adapter over real TLS: a rustls API-server stand-in on 127.0.0.1 with a CA generated for
//! the test (rcgen). Proves the kubeconfig CA is the trust root, client certificates are presented, wrong
//! trust fails with a reason, and `insecure-skip-tls-verify` works on loopback only. Offline and fast.

use oomtop_adapters::k8s::{fetch, judge, kubeconfig_from_value, parse_yaml_subset, ContextVerdict, Verdict};
use oomtop_core::cluster::KubeTransport;
use oomtop_core::SourceStatus;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    KeyUsagePurpose, SanType,
};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Ca = CertifiedIssuer<'static, KeyPair>;

fn ca(name: &str) -> Ca {
    let mut p = CertificateParams::new(Vec::<String>::new()).unwrap();
    p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    p.distinguished_name.push(DnType::CommonName, name);
    p.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    CertifiedIssuer::self_signed(p, KeyPair::generate().unwrap()).unwrap()
}

/// (certificate PEM, key PEM) signed by `ca`: a server certificate for 127.0.0.1 / ::1 / localhost (what
/// kind and k3d issue), or a client certificate.
fn leaf(ca: &Ca, server: bool) -> (String, String) {
    let mut p = CertificateParams::new(vec!["localhost".to_string()]).unwrap();
    p.subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().unwrap()));
    p.subject_alt_names
        .push(SanType::IpAddress("::1".parse().unwrap()));
    p.distinguished_name.push(
        DnType::CommonName,
        if server {
            "kube-apiserver"
        } else {
            "kubernetes-admin"
        },
    );
    p.extended_key_usages = vec![if server {
        ExtendedKeyUsagePurpose::ServerAuth
    } else {
        ExtendedKeyUsagePurpose::ClientAuth
    }];
    let key = KeyPair::generate().unwrap();
    let cert = p.signed_by(&key, ca).unwrap();
    (cert.pem(), key.serialize_pem())
}

#[allow(deprecated)] // ring has no post-quantum KX; irrelevant for a loopback test server
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// A server certificate from `ca`; client certificates from `client_ca` are required when given.
fn server_config(ca: &Ca, client_ca: Option<&Ca>) -> Arc<rustls::ServerConfig> {
    let (cert, key) = leaf(ca, true);
    let b = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap();
    let b = match client_ca {
        Some(c) => {
            let mut roots = rustls::RootCertStore::empty();
            roots.add(c.der().clone()).unwrap();
            b.with_client_cert_verifier(
                rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider())
                    .build()
                    .unwrap(),
            )
        }
        None => b.with_no_client_auth(),
    };
    Arc::new(
        b.with_single_cert(
            vec![CertificateDer::from_pem_slice(cert.as_bytes()).unwrap()],
            PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap(),
        )
        .unwrap(),
    )
}

const PODS: &str = r#"{"items":[{"metadata":{"name":"web","namespace":"shop","uid":"u1"},
  "spec":{"nodeName":"dev-control-plane","containers":[{"name":"nginx","resources":{"limits":{"memory":"256Mi"}}}]},
  "status":{"phase":"Running"}}]}"#;
const SUMMARY: &str =
    r#"{"node":{"nodeName":"dev-control-plane","memory":{"workingSetBytes":1500000000}},"pods":[]}"#;

type Seen = Arc<Mutex<Vec<(String, String, Option<String>)>>>;

/// An HTTPS API-server stand-in on 127.0.0.1 (keep-alive, GET only). Returns the port and what it was asked.
fn serve(cfg: Arc<rustls::ServerConfig>) -> (u16, Seen) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen: Seen = Arc::default();
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for tcp in l.incoming().flatten() {
            let cfg = cfg.clone();
            let seen = s2.clone();
            std::thread::spawn(move || {
                tcp.set_read_timeout(Some(Duration::from_secs(3))).ok();
                let conn = rustls::ServerConnection::new(cfg).unwrap();
                let mut tls = rustls::StreamOwned::new(conn, tcp);
                loop {
                    let mut head = Vec::new();
                    let mut b = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        match tls.read(&mut b) {
                            Ok(1) => head.push(b[0]),
                            _ => return, // closed, or the handshake failed
                        }
                    }
                    let head = String::from_utf8_lossy(&head).to_string();
                    let mut first = head.lines().next().unwrap_or("").split(' ');
                    let method = first.next().unwrap_or("").to_string();
                    let path = first.next().unwrap_or("").to_string();
                    let auth = head
                        .lines()
                        .find_map(|l| {
                            l.strip_prefix("Authorization: ")
                                .or(l.strip_prefix("authorization: "))
                        })
                        .map(str::to_string);
                    let body = if path == "/api/v1/nodes" {
                        r#"{"items":[{"metadata":{"name":"dev-control-plane"}}]}"#
                    } else if path.starts_with("/api/v1/pods") {
                        PODS
                    } else {
                        SUMMARY
                    };
                    seen.lock().unwrap().push((method, path, auth));
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    if tls.write_all(resp.as_bytes()).and_then(|_| tls.flush()).is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, seen)
}

fn b64(s: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(s)
}

/// One context named `kind-dev`, as kind writes it (inline base64 data).
fn context(server: &str, cluster_extra: &str, user: &str) -> ContextVerdict {
    let yaml = format!(
        "apiVersion: v1\nclusters:\n- cluster:\n    server: {server}\n{cluster_extra}  name: kind-dev\n\
         contexts:\n- context:\n    cluster: kind-dev\n    user: kind-dev\n  name: kind-dev\n\
         current-context: kind-dev\nkind: Config\nusers:\n- name: kind-dev\n  user:\n{user}"
    );
    let cfg = kubeconfig_from_value(&parse_yaml_subset(&yaml).unwrap());
    judge(&cfg, &|_| None).remove(0)
}

fn ca_line(ca: &Ca) -> String {
    format!("    certificate-authority-data: {}\n", b64(&ca.pem()))
}

fn client_lines(cert: &(String, String)) -> String {
    format!(
        "    client-certificate-data: {}\n    client-key-data: {}\n",
        b64(&cert.0),
        b64(&cert.1)
    )
}

fn run(ctx: &ContextVerdict) -> oomtop_core::cluster::KubeApiData {
    assert!(
        matches!(ctx.verdict, Verdict::Live { tls: Some(_), .. }),
        "{:?}",
        ctx.verdict
    );
    fetch(ctx, Duration::from_secs(2), Duration::from_secs(5), 7)
}

fn reason(d: &oomtop_core::cluster::KubeApiData) -> String {
    match &d.status {
        SourceStatus::Unavailable(r) | SourceStatus::Partial(r) => {
            eprintln!("reason: {r}");
            r.clone()
        }
        SourceStatus::Available => panic!("expected a failure, got Available"),
    }
}

#[test]
fn verified_cluster_ca_with_client_certificate_and_token() {
    let cluster_ca = ca("kind-ca");
    let (port, seen) = serve(server_config(&cluster_ca, Some(&cluster_ca)));
    let ctx = context(
        &format!("https://127.0.0.1:{port}"),
        &ca_line(&cluster_ca),
        &format!("{}    token: t0k\n", client_lines(&leaf(&cluster_ca, false))),
    );
    assert_eq!(
        ctx.summary().verdict,
        "loopback https, CA from kubeconfig, client certificate, bearer token"
    );
    let d = run(&ctx);
    assert_eq!(d.status, SourceStatus::Available, "{:?}", d.status);
    assert_eq!(d.transport, Some(KubeTransport::HttpsVerified));
    assert_eq!((d.nodes.len(), d.pods.len()), (1, 1));
    assert_eq!(d.pods[0].containers[0].mem_limit, Some(256 << 20));
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert!(seen
        .iter()
        .all(|(m, _, a)| m == "GET" && a.as_deref() == Some("Bearer t0k")));
    assert_eq!(seen[2].1, "/api/v1/nodes/dev-control-plane/proxy/stats/summary");
}

#[test]
fn wrong_ca_fails_with_a_clear_reason() {
    let cluster_ca = ca("kind-ca");
    let (port, seen) = serve(server_config(&cluster_ca, None));
    let ctx = context(
        &format!("https://127.0.0.1:{port}"),
        &ca_line(&ca("some-other-ca")),
        "    token: t0k\n",
    );
    let d = run(&ctx);
    let r = reason(&d);
    assert!(
        r.contains("TLS handshake failed") && r.contains("not signed by the cluster CA"),
        "{r}"
    );
    assert!(
        seen.lock().unwrap().is_empty(),
        "no request (and no token) crossed an unverified link"
    );
}

#[test]
fn missing_or_foreign_client_certificate_is_reported_as_rejected() {
    let cluster_ca = ca("kind-ca");
    let (port, seen) = serve(server_config(&cluster_ca, Some(&cluster_ca)));
    let server = format!("https://127.0.0.1:{port}");
    for user in [
        "    token: t0k\n".to_string(),
        client_lines(&leaf(&ca("foreign-ca"), false)),
    ] {
        let d = run(&context(&server, &ca_line(&cluster_ca), &user));
        let r = reason(&d);
        assert!(r.contains("client certificate rejected"), "{r}");
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn insecure_skip_tls_verify_works_on_loopback_only() {
    let unknown_ca = ca("self-signed-dev");
    let (port, seen) = serve(server_config(&unknown_ca, None));
    let ctx = context(
        &format!("https://127.0.0.1:{port}"),
        "    insecure-skip-tls-verify: true\n",
        "    token: t0k\n",
    );
    assert!(
        ctx.summary().verdict.contains("certificate not verified"),
        "{}",
        ctx.summary().verdict
    );
    let d = run(&ctx);
    assert_eq!(d.status, SourceStatus::Available, "{:?}", d.status);
    assert_eq!(d.transport, Some(KubeTransport::HttpsUnverified));
    assert_eq!(seen.lock().unwrap().len(), 3);
    // The same flag on a non-loopback server: refused before anything is contacted.
    let remote = context(
        "https://192.0.2.10:6443",
        "    insecure-skip-tls-verify: true\n",
        "    token: t0k\n",
    );
    assert!(
        matches!(&remote.verdict, Verdict::Refused(r) if r.contains("not loopback")),
        "{:?}",
        remote.verdict
    );
}
