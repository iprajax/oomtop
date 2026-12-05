use super::*;
use crate::prober::Caches;
use oomtop_core::{Group, GroupTotals, Member};
use std::sync::{Arc, Mutex};

fn proc(pid: u32, ppid: u32, argv: &[&str]) -> Process {
    Process {
        id: ProcId::new(pid, pid as u64),
        ppid: Some(ppid),
        name: basename(argv[0]).to_string(),
        exe: argv[0].to_string(),
        cmdline: argv.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

type Handler = dyn Fn(&str, &str) -> (u16, String) + Send + Sync;

/// A loopback mock server answering by URL; records (url, body) of every request.
struct Mock {
    port: u16,
    log: Arc<Mutex<Vec<(String, String)>>>,
    _h: std::thread::JoinHandle<()>,
}

fn mock(handler: Box<Handler>) -> Mock {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let log = Arc::new(Mutex::new(Vec::new()));
    let log2 = log.clone();
    let h = std::thread::spawn(move || {
        while let Ok(Some(mut req)) = server.recv_timeout(Duration::from_secs(5)) {
            let mut body = String::new();
            let _ = req.as_reader().read_to_string(&mut body);
            let url = req.url().to_string();
            let (code, resp) = handler(&url, &body);
            log2.lock().unwrap().push((url, body));
            let _ = req.respond(tiny_http::Response::from_string(resp).with_status_code(code));
        }
    });
    Mock { port, log, _h: h }
}

fn live() -> ProbeOptions {
    ProbeOptions {
        timeout: Duration::from_secs(2),
        ..Default::default()
    }
}

fn run(
    s: &Snapshot,
    opts: &ProbeOptions,
    env: &HostEnv,
) -> (Vec<ModelServer>, BTreeMap<String, SourceStatus>) {
    let mut st = BTreeMap::new();
    let ms = detect(s, opts, &BTreeMap::new(), &mut Caches::default(), env, &mut st);
    (ms, st)
}

#[test]
fn argv_detection_offline() {
    let s = Snapshot {
        processes: vec![
            proc(
                10,
                1,
                &[
                    "/bin/sd-server",
                    "--listen-port",
                    "7861",
                    "--diffusion-model",
                    "/m/q.gguf",
                    "--vae=/m/v.safetensors",
                    "--llm",
                    "rel/llm.gguf",
                ],
            ),
            proc(20, 1, &["/usr/local/bin/ollama", "serve"]),
            proc(
                21,
                20,
                &[
                    "/usr/local/bin/ollama",
                    "runner",
                    "--model",
                    "/b/sha256-x",
                    "--port",
                    "5555",
                ],
            ),
            proc(22, 1, &["/usr/local/bin/ollama", "run", "llama3"]),
            proc(
                30,
                1,
                &[
                    "python3",
                    "-m",
                    "mlx_lm.server",
                    "--port",
                    "9000",
                    "--model",
                    "mlx-community/Qwen3-4B-4bit",
                ],
            ),
            proc(40, 1, &["/venv/bin/vllm", "chat"]),
            proc(
                41,
                1,
                &[
                    "/venv/bin/python",
                    "/venv/bin/vllm",
                    "serve",
                    "Qwen/Qwen3-8B",
                    "--port",
                    "8001",
                ],
            ),
            proc(
                50,
                1,
                &[
                    "/opt/homebrew/bin/llama-server",
                    "-m",
                    "/m/a.gguf",
                    "--host",
                    "192.168.1.5",
                ],
            ),
        ],
        ..Default::default()
    };
    let opts = ProbeOptions {
        http: false,
        ..Default::default()
    };
    let (ms, st) = run(&s, &opts, &HostEnv::default());
    let by = |k: ModelServerKind| ms.iter().find(|m| m.kind == k).unwrap();
    assert_eq!(ms.len(), 5, "{ms:#?}");
    let sd = by(ModelServerKind::SdCpp);
    assert_eq!(sd.endpoint.as_deref(), Some("http://127.0.0.1:7861"));
    assert_eq!(sd.models.len(), 3);
    assert!(
        sd.models.iter().all(|m| m.weights_bytes.value.is_none()),
        "offline → unavailable, never zero"
    );
    let ol = by(ModelServerKind::Ollama);
    assert_eq!(ol.pids.len(), 2, "runner joins serve; `ollama run` is a client");
    assert_eq!(ol.endpoint.as_deref(), Some("http://127.0.0.1:11434"));
    assert_eq!(
        by(ModelServerKind::Mlx).endpoint.as_deref(),
        Some("http://127.0.0.1:9000")
    );
    let v = by(ModelServerKind::Vllm);
    assert_eq!(v.pids[0].pid, 41, "`vllm chat` is a client");
    assert_eq!(v.endpoint.as_deref(), Some("http://127.0.0.1:8001"));
    let l = by(ModelServerKind::LlamaCpp);
    assert_eq!(l.endpoint, None, "non-loopback bind is never probed");
    assert!(matches!(&l.status, SourceStatus::Partial(r) if r.contains("192.168.1.5")));
    assert!(matches!(st.get("adapter.sd_cpp"), Some(SourceStatus::Partial(_))));
}

#[test]
fn relative_argv_paths_resolve_against_cwd() {
    let mut p = proc(10, 1, &["/bin/llama-server", "-m", "models/x.gguf"]);
    p.cwd = Some("/srv/llm".into());
    let s = Snapshot {
        processes: vec![p],
        ..Default::default()
    };
    let (ms, _) = run(
        &s,
        &ProbeOptions {
            http: false,
            ..Default::default()
        },
        &HostEnv::default(),
    );
    assert_eq!(ms[0].models[0].file.as_deref(), Some("/srv/llm/models/x.gguf"));
}

#[test]
fn ollama_ps_blob_mapping_and_unload() {
    const HEX: &str = "6a0746a1ec1aef3e7ec53868f220ff6e389f6f8ef87a01d77c96807de94ca2aa";
    let dir = tempfile::tempdir().unwrap();
    let models = dir.path().join("models");
    std::fs::create_dir_all(models.join("blobs")).unwrap();
    std::fs::create_dir_all(models.join("manifests/registry.ollama.ai/library/llama3")).unwrap();
    std::fs::File::create(models.join(format!("blobs/sha256-{HEX}")))
        .unwrap()
        .set_len(4_000)
        .unwrap();
    std::fs::write(
        models.join("manifests/registry.ollama.ai/library/llama3/8b"),
        format!(r#"{{"schemaVersion":2,"layers":[{{"mediaType":"application/vnd.ollama.image.model","digest":"sha256:{HEX}","size":4000}},{{"mediaType":"application/vnd.ollama.image.license","digest":"sha256:00"}}]}}"#),
    )
    .unwrap();
    let m = mock(Box::new(|url, _| {
        match url {
        "/api/ps" => (
            200,
            r#"{"models":[{"name":"llama3:8b","model":"llama3:8b","size":6000,"size_vram":6000,"digest":"abc","details":{"family":"llama","parameter_size":"8.0B","quantization_level":"Q4_0"},"expires_at":"2026-09-30T10:00:00Z","context_length":8192},
                          {"name":"qwen3:4b","size":3000,"size_vram":1000}]}"#
                .into(),
        ),
        "/api/generate" => (200, r#"{"done":true,"done_reason":"unload"}"#.into()),
        _ => (404, "not found".into()),
    }
    }));
    let s = Snapshot {
        processes: vec![proc(20, 1, &["/usr/local/bin/ollama", "serve"])],
        ..Default::default()
    };
    let mut opts = live();
    opts.ports.insert("ollama".into(), m.port);
    let env = HostEnv {
        ollama_models: Some(models.clone()),
        ..Default::default()
    };
    let (ms, st) = run(&s, &opts, &env);
    assert_eq!(ms[0].status, SourceStatus::Available);
    assert_eq!(st["adapter.ollama"], SourceStatus::Available);
    let l3 = &ms[0].models[0];
    assert_eq!(l3.name, "llama3:8b");
    assert_eq!(l3.device, Device::Gpu);
    assert_eq!(
        l3.weights_bytes,
        Measured::exact(4000, "ollama weights blob size")
    );
    assert_eq!(l3.kv_bytes.value, Some(2000));
    assert!(l3.file.as_deref().unwrap().ends_with(HEX));
    let q = &ms[0].models[1];
    assert_eq!(q.device, Device::Mixed);
    assert_eq!(q.weights_bytes.value, Some(3000));
    assert_eq!(q.weights_bytes.quality, oomtop_core::Quality::Estimate);

    let acts = gentle_actions(&ms[0]);
    assert_eq!(acts.len(), 2);
    assert_eq!(acts[0].describe(), "ollama: unload llama3:8b");
    execute_gentle(&acts[0], Duration::from_secs(2)).unwrap();
    let log = m.log.lock().unwrap().clone();
    let (url, body) = log.iter().find(|(u, _)| u == "/api/generate").unwrap();
    assert_eq!(url, "/api/generate");
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(body, serde_json::json!({"model": "llama3:8b", "keep_alive": 0}));
    // Pure parsers.
    let tags = parse_ollama_tags(
        &serde_json::json!({"models":[{"name":"llama3:8b","size":4661224676u64,"digest":"365c0bd3c000","modified_at":"2026-09-01T00:00:00Z","details":{"family":"llama","parameter_size":"8.0B","quantization_level":"Q4_0"}}]}),
    );
    assert_eq!(tags[0].size, Some(4661224676));
    assert_eq!(tags[0].quantization_level.as_deref(), Some("Q4_0"));
    assert_eq!(parse_ollama_ps(&serde_json::json!({})).len(), 0);
}

#[test]
fn ollama_manifest_paths() {
    use std::path::PathBuf;
    let d = Path::new("/m");
    let p = |n: &str| ollama::manifest_path(d, n);
    assert_eq!(
        p("llama3"),
        Some(PathBuf::from(
            "/m/manifests/registry.ollama.ai/library/llama3/latest"
        ))
    );
    assert_eq!(
        p("user/model:q4"),
        Some(PathBuf::from("/m/manifests/registry.ollama.ai/user/model/q4"))
    );
    assert_eq!(
        p("hf.co/org/repo:Q4_K_M"),
        Some(PathBuf::from("/m/manifests/hf.co/org/repo/Q4_K_M"))
    );
    assert_eq!(p("../../etc:passwd"), None);
    assert_eq!(ollama::blob_path(d, "sha256:zz"), None);
}

fn tiny_gguf_file(dir: &Path) -> String {
    fn kv_u32(out: &mut Vec<u8>, k: &str, v: u32) {
        out.extend_from_slice(&(k.len() as u64).to_le_bytes());
        out.extend_from_slice(k.as_bytes());
        out.extend_from_slice(&4u32.to_le_bytes());
        out.extend_from_slice(&v.to_le_bytes());
    }
    let mut b = b"GGUF".to_vec();
    b.extend_from_slice(&3u32.to_le_bytes());
    b.extend_from_slice(&0u64.to_le_bytes());
    b.extend_from_slice(&6u64.to_le_bytes());
    let arch = "general.architecture";
    b.extend_from_slice(&(arch.len() as u64).to_le_bytes());
    b.extend_from_slice(arch.as_bytes());
    b.extend_from_slice(&8u32.to_le_bytes());
    b.extend_from_slice(&5u64.to_le_bytes());
    b.extend_from_slice(b"llama");
    kv_u32(&mut b, "llama.block_count", 32);
    kv_u32(&mut b, "llama.attention.head_count", 32);
    kv_u32(&mut b, "llama.attention.head_count_kv", 8);
    kv_u32(&mut b, "llama.embedding_length", 4096);
    kv_u32(&mut b, "llama.context_length", 8192);
    b.resize(b.len() + 10_000, 0);
    let p = dir.join("llama-3-8b.Q4_K_M.gguf");
    std::fs::write(&p, &b).unwrap();
    p.display().to_string()
}

#[test]
fn llama_cpp_props_slots_metrics() {
    let dir = tempfile::tempdir().unwrap();
    let model = tiny_gguf_file(dir.path());
    let model2 = model.clone();
    let m = mock(Box::new(move |url, _| {
        match url {
        "/props" => (
            200,
            serde_json::json!({"default_generation_settings": {"n_ctx": 2048, "params": {}}, "total_slots": 2, "model_path": model2, "build_info": "b6000"}).to_string(),
        ),
        "/slots" => (200, r#"[{"id":0,"n_ctx":2048,"is_processing":true},{"id":1,"n_ctx":2048,"is_processing":false}]"#.into()),
        "/metrics" => (
            200,
            "# HELP x\nllamacpp:predicted_tokens_seconds 41.5\nllamacpp:requests_processing 1\nllamacpp:requests_deferred 3\n".into(),
        ),
        _ => (404, "".into()),
    }
    }));
    let port = m.port.to_string();
    let s = Snapshot {
        processes: vec![proc(
            10,
            1,
            &[
                "/opt/homebrew/bin/llama-server",
                "-m",
                &model,
                "--port",
                &port,
                "-ngl",
                "99",
                "--metrics",
            ],
        )],
        ..Default::default()
    };
    let (ms, _) = run(&s, &live(), &HostEnv::default());
    let l = &ms[0];
    assert_eq!(l.status, SourceStatus::Available, "{:?}", l.status);
    assert_eq!(l.busy, Measured::exact(true, "llama.cpp /slots (1/2 processing)"));
    assert_eq!(l.queue.value, Some(3));
    assert_eq!(l.tok_s.value, Some(41.5));
    assert_eq!(l.models.len(), 1, "argv and /props name the same file");
    let lm = &l.models[0];
    assert_eq!(lm.device, Device::Gpu);
    assert!(lm.weights_bytes.value.unwrap() > 0);
    // ctx 2048 × 2 slots = 4096 → 2 × 32 × 8 × 128 × 4096 × 2 B = 512 MiB
    assert_eq!(lm.kv_bytes.value, Some(512 * 1024 * 1024));
    assert_eq!(
        stop_guard(l),
        StopGuard::Busy("a request is running [llama.cpp /slots (1/2 processing)]".into())
    );
}

#[test]
fn llama_cpp_without_metrics_or_with_api_key() {
    let m = mock(Box::new(|url, _| match url {
        "/props" => (
            200,
            r#"{"default_generation_settings":{"n_ctx":4096},"total_slots":1}"#.into(),
        ),
        "/slots" => (
            501,
            r#"{"error":{"code":501,"message":"This server does not support slots endpoint."}}"#.into(),
        ),
        "/metrics" => (501, "This server does not support metrics endpoint.".into()),
        _ => (404, "".into()),
    }));
    let port = m.port.to_string();
    let mut p = proc(10, 1, &["/opt/homebrew/bin/llama-server", "--port", &port]);
    p.cpu_pct = Measured::exact(0.3, "t");
    let s = Snapshot {
        processes: vec![p],
        ..Default::default()
    };
    let (ms, _) = run(&s, &live(), &HostEnv::default());
    assert!(
        matches!(&ms[0].status, SourceStatus::Partial(r) if r.contains("--metrics") && r.contains("/slots")),
        "{:?}",
        ms[0].status
    );
    assert_eq!(ms[0].busy.value, Some(false), "cpu heuristic");
    assert_eq!(ms[0].busy.quality, oomtop_core::Quality::Estimate);

    let k = mock(Box::new(|_, _| (401, r#"{"error":"Invalid API Key"}"#.into())));
    let port = k.port.to_string();
    let s = Snapshot {
        processes: vec![proc(
            11,
            1,
            &[
                "/opt/homebrew/bin/llama-server",
                "--port",
                &port,
                "--api-key",
                "sekrit",
            ],
        )],
        ..Default::default()
    };
    let (ms, _) = run(&s, &live(), &HostEnv::default());
    assert!(matches!(&ms[0].status, SourceStatus::Partial(r) if r.contains("API key")));
    let log = k.log.lock().unwrap();
    assert_eq!(log.len(), 1, "stops after 401");
}

#[test]
fn sd_cpp_jobs_and_stop_guard() {
    let m = mock(Box::new(|url, _| {
        match url {
        "/sdcpp/v1/capabilities" => (200, r#"{"model":"qwen-image","samplers":["euler"]}"#.into()),
        "/sdcpp/v1/jobs" => (
            200,
            r#"{"jobs":[{"id":"a","status":"generating","step":7,"steps":20},{"id":"b","status":"queued","queue_position":1},{"id":"c","status":"completed"}]}"#.into(),
        ),
        _ => (404, "".into()),
    }
    }));
    let port = m.port.to_string();
    let s = Snapshot {
        processes: vec![proc(
            10,
            1,
            &["/x/sd-server", "--listen-ip", "127.0.0.1", "--listen-port", &port],
        )],
        ..Default::default()
    };
    let (ms, _) = run(&s, &live(), &HostEnv::default());
    let sd = &ms[0];
    assert_eq!(sd.status, SourceStatus::Available);
    assert_eq!(sd.busy.value, Some(true));
    assert_eq!(sd.queue.value, Some(1));
    assert_eq!(sd.progress.as_ref().map(|p| (p.done, p.total)), Some((7, 20)));
    match stop_guard(sd) {
        StopGuard::Busy(r) => assert!(r.contains("generation job") && r.contains("7/20"), "{r}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn sd_cpp_without_job_list_uses_cpu() {
    let m = mock(Box::new(|url, _| match url {
        "/sdcpp/v1/capabilities" => (200, "{}".into()),
        _ => (404, "".into()),
    }));
    let port = m.port.to_string();
    let p = proc(10, 1, &["/x/sd-server", "--listen-port", &port]);
    let id = p.id;
    let s = Snapshot {
        processes: vec![p],
        groups: vec![Group {
            id: "model:sd".into(),
            members: vec![Member {
                id,
                ..Default::default()
            }],
            totals: GroupTotals {
                cpu_pct: Measured::exact(180.0, "t"),
                ..Default::default()
            },
            ..Default::default()
        }],
        ..Default::default()
    };
    let (ms, _) = run(&s, &live(), &HostEnv::default());
    let sd = &ms[0];
    assert!(matches!(&sd.status, SourceStatus::Partial(r) if r.contains("job list")));
    assert_eq!(sd.busy.value, Some(true));
    assert_eq!(sd.busy.quality, oomtop_core::Quality::Estimate);
    assert_eq!(sd.group_id.as_deref(), Some("model:sd"));
    assert!(
        matches!(stop_guard(sd), StopGuard::Busy(_)),
        "conservative: heuristic busy still refuses"
    );
    // Server down: listed, unavailable, guard unknown.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let s = Snapshot {
        processes: vec![proc(11, 1, &["/x/sd-server", "--listen-port", &port.to_string()])],
        ..Default::default()
    };
    let (ms, st) = run(&s, &live(), &HostEnv::default());
    assert!(matches!(ms[0].status, SourceStatus::Unavailable(_)));
    assert!(matches!(st["adapter.sd_cpp"], SourceStatus::Unavailable(_)));
    assert!(matches!(stop_guard(&ms[0]), StopGuard::Unknown(_)));
}

#[test]
fn vllm_metrics_and_tok_rate() {
    let n = Arc::new(Mutex::new(0u32));
    let n2 = n.clone();
    let m = mock(Box::new(move |url, _| match url {
        "/metrics" => {
            let mut c = n2.lock().unwrap();
            *c += 1;
            let tokens = if *c == 1 { 1000 } else { 1600 };
            (
                200,
                format!(
                    "vllm:num_requests_running{{engine=\"0\",model_name=\"Qwen/Qwen3-8B\"}} 2.0\nvllm:num_requests_waiting{{engine=\"0\",model_name=\"Qwen/Qwen3-8B\"}} 5.0\nvllm:kv_cache_usage_perc{{model_name=\"Qwen/Qwen3-8B\"}} 0.42\nvllm:generation_tokens_total{{model_name=\"Qwen/Qwen3-8B\"}} {tokens}\n"
                ),
            )
        }
        _ => (404, "".into()),
    }));
    let port = m.port.to_string();
    let s = Snapshot {
        processes: vec![proc(
            41,
            1,
            &[
                "/venv/bin/python",
                "-m",
                "vllm.entrypoints.openai.api_server",
                "--model",
                "Qwen/Qwen3-8B",
                "--port",
                &port,
            ],
        )],
        ..Default::default()
    };
    let mut caches = Caches::default();
    let mut st = BTreeMap::new();
    let env = HostEnv::default();
    let ms1 = detect(&s, &live(), &BTreeMap::new(), &mut caches, &env, &mut st);
    assert_eq!(ms1[0].busy.value, Some(true));
    assert_eq!(ms1[0].queue.value, Some(5));
    assert!(ms1[0].tok_s.value.is_none(), "first sample has no rate");
    assert_eq!(ms1[0].models[0].name, "Qwen/Qwen3-8B");
    assert!(ms1[0].models[0]
        .kv_bytes
        .unavailable_reason()
        .unwrap()
        .contains("42%"));
    std::thread::sleep(Duration::from_millis(300));
    let ms2 = detect(&s, &live(), &BTreeMap::new(), &mut caches, &env, &mut st);
    let r = ms2[0].tok_s.value.unwrap();
    assert!(r > 100.0 && r < 2500.0, "{r}");
}

#[test]
fn lm_studio_models_and_unload_action() {
    let m = mock(Box::new(|url, _| {
        match url {
        "/api/v0/models" => (
            200,
            r#"{"object":"list","data":[
              {"id":"qwen2.5-7b-instruct","object":"model","type":"llm","publisher":"lmstudio-community","arch":"qwen2","compatibility_type":"gguf","quantization":"Q4_K_M","state":"loaded","max_context_length":32768,"loaded_context_length":4096},
              {"id":"text-embedding-nomic","type":"embeddings","state":"not-loaded"}]}"#
                .into(),
        ),
        _ => (404, "".into()),
    }
    }));
    let mut opts = live();
    opts.ports.insert("lm_studio".into(), m.port);
    let s = Snapshot {
        processes: vec![proc(
            70,
            1,
            &["/Applications/LM Studio.app/Contents/MacOS/LM Studio"],
        )],
        ..Default::default()
    };
    let (ms, _) = run(&s, &opts, &HostEnv::default());
    assert_eq!(ms[0].kind, ModelServerKind::LmStudio);
    assert_eq!(ms[0].status, SourceStatus::Available);
    assert_eq!(ms[0].models.len(), 1, "only loaded models");
    assert_eq!(ms[0].models[0].name, "qwen2.5-7b-instruct");
    let acts = gentle_actions(&ms[0]);
    assert_eq!(
        acts,
        vec![GentleAction::LmsUnload {
            model: "qwen2.5-7b-instruct".into()
        }]
    );
    assert_eq!(acts[0].describe(), "lms unload qwen2.5-7b-instruct");
    assert!(!lm_studio::valid_model_id("--all"));
    assert!(!lm_studio::valid_model_id("a\nb"));
    assert!(matches!(
        execute_gentle(
            &GentleAction::LmsUnload { model: "-rf".into() },
            Duration::from_millis(10)
        ),
        Err(AdapterError::Decode(_))
    ));
    // App running, local server off → partial, not an error.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let mut opts = live();
    opts.ports.insert("lm_studio".into(), port);
    let (ms, _) = run(&s, &opts, &HostEnv::default());
    assert!(
        matches!(&ms[0].status, SourceStatus::Partial(r) if r.contains("lms server start")),
        "{:?}",
        ms[0].status
    );
}

#[cfg(unix)]
#[test]
fn child_command_timeout_and_errors() {
    use std::process::Command;
    assert!(lm_studio::run_with_timeout(
        Command::new("/bin/sh").args(["-c", "exit 0"]),
        Duration::from_secs(5)
    )
    .is_ok());
    let e = lm_studio::run_with_timeout(
        Command::new("/bin/sh").args(["-c", "echo nope >&2; exit 3"]),
        Duration::from_secs(5),
    )
    .unwrap_err();
    assert!(e.to_string().contains("nope"), "{e}");
    let t = std::time::Instant::now();
    assert_eq!(
        lm_studio::run_with_timeout(Command::new("/bin/sleep").arg("5"), Duration::from_millis(100)),
        Err(AdapterError::Timeout)
    );
    assert!(t.elapsed() < Duration::from_secs(2));
}

#[test]
fn stop_guard_states() {
    let mut ms = ModelServer::default();
    assert!(matches!(stop_guard(&ms), StopGuard::Unknown(_)));
    ms.busy = Measured::exact(false, "t");
    assert_eq!(stop_guard(&ms), StopGuard::Allowed);
    ms.queue = Measured::exact(2, "q");
    assert!(matches!(stop_guard(&ms), StopGuard::Busy(r) if r.contains("2 queued")));
}

#[test]
fn classify_table() {
    let c = |argv: &[&str]| classify(&proc(1, 0, argv));
    assert_eq!(c(&["/x/ollama", "serve"]), Some(ModelServerKind::Ollama));
    assert_eq!(c(&["/x/ollama", "list"]), None);
    assert_eq!(c(&["/x/llamafile", "-m", "x"]), Some(ModelServerKind::LlamaCpp));
    assert_eq!(c(&["/x/mistral-7b.llamafile"]), Some(ModelServerKind::LlamaCpp));
    assert_eq!(
        c(&["python", "-m", "llama_cpp.server"]),
        Some(ModelServerKind::Generic)
    );
    assert_eq!(
        c(&["/x/python", "/src/ComfyUI/main.py"]),
        Some(ModelServerKind::Generic)
    );
    assert_eq!(
        c(&["/x/mlx_lm.server", "--model", "m"]),
        Some(ModelServerKind::Mlx)
    );
    assert_eq!(c(&["/usr/bin/node", "server.js"]), None);
    assert_eq!(
        argv_model_name(&["vllm".into(), "serve".into(), "Qwen/Qwen3-8B".into()]),
        Some("Qwen/Qwen3-8B".into())
    );
}

/// Without an API answer, `models` holds argv guesses (Ollama blob hashes): never offer them for unload.
#[test]
fn gentle_actions_need_an_api_answer() {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let blob = format!("/Users/u/.ollama/models/blobs/sha256-{}", "ab".repeat(32));
    let s = Snapshot {
        processes: vec![proc(20, 1, &["/usr/local/bin/ollama", "serve"]), {
            // Live, the blob arrives through the mapped-file scan of the runner.
            let mut r = proc(21, 20, &["/usr/local/bin/ollama", "runner", "--model", &blob]);
            r.model_files = vec![blob.clone()];
            r
        }],
        ..Default::default()
    };
    let mut opts = live();
    opts.ports.insert("ollama".into(), port);
    let (ms, _) = run(&s, &opts, &HostEnv::default());
    assert_eq!(ms.len(), 1, "runner folds into its server");
    assert!(matches!(ms[0].status, SourceStatus::Unavailable(_)));
    assert!(!ms[0].models.is_empty(), "the mapped blob is still listed");
    assert!(gentle_actions(&ms[0]).is_empty(), "{:?}", gentle_actions(&ms[0]));
    // Same for LM Studio with argv/mapped guesses.
    let lms = ModelServer {
        kind: ModelServerKind::LmStudio,
        status: SourceStatus::Partial("local server not running".into()),
        models: vec![LoadedModel {
            name: "qwen3-q4.gguf".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(gentle_actions(&lms).is_empty());
}

/// A CPU heuristic saying "idle" does not allow a stop: GPU-bound jobs can idle the CPU.
#[test]
fn heuristic_idle_is_not_confirmation() {
    let mut ms = ModelServer {
        kind: ModelServerKind::SdCpp,
        busy: Measured::estimate(false, "cpu 2% (heuristic ≥ 10%)"),
        ..Default::default()
    };
    match stop_guard(&ms) {
        StopGuard::Unknown(r) => assert!(r.contains("generation job") && r.contains("heuristic"), "{r}"),
        other => panic!("{other:?}"),
    }
    ms.busy = Measured::exact(false, "sd-server /sdcpp/v1/jobs");
    assert_eq!(stop_guard(&ms), StopGuard::Allowed);
    // End to end: sd-server without a job list and a quiet CPU.
    let m = mock(Box::new(|url, _| match url {
        "/sdcpp/v1/capabilities" => (200, "{}".into()),
        _ => (404, "".into()),
    }));
    let p = {
        let mut p = proc(10, 1, &["/x/sd-server", "--listen-port", &m.port.to_string()]);
        p.cpu_pct = Measured::exact(1.0, "t");
        p
    };
    let s = Snapshot {
        processes: vec![p],
        ..Default::default()
    };
    let (ms, _) = run(&s, &live(), &HostEnv::default());
    assert_eq!(ms[0].busy.value, Some(false));
    assert!(matches!(stop_guard(&ms[0]), StopGuard::Unknown(_)));
}

#[test]
fn ipv6_loopback_hosts_are_probed_on_v6() {
    let opts = ProbeOptions::default();
    let p = proc(1, 0, &["/x/llama-server", "--host", "::1", "--port", "9000"]);
    assert_eq!(
        endpoint_of(&p, ModelServerKind::LlamaCpp, &opts).as_deref(),
        Some("http://[::1]:9000")
    );
    let p = proc(1, 0, &["/x/llama-server", "--host", "0.0.0.0"]);
    assert_eq!(
        endpoint_of(&p, ModelServerKind::LlamaCpp, &opts).as_deref(),
        Some("http://127.0.0.1:8080")
    );
    let p = proc(1, 0, &["/x/llama-server", "--host", "192.168.1.5"]);
    assert_eq!(endpoint_of(&p, ModelServerKind::LlamaCpp, &opts), None);
    for ep in ["http://[::1]:9000", "http://127.0.0.1:8080"] {
        assert!(crate::ensure_loopback(ep).is_ok());
    }
}

/// tok/s is the generation speed since the last probe (counter deltas), not the lifetime average.
#[test]
fn llama_cpp_tok_s_from_counter_deltas() {
    let n = Arc::new(Mutex::new(0u32));
    let n2 = n.clone();
    let m = mock(Box::new(move |url, _| match url {
        "/props" => (200, r#"{"total_slots":1}"#.into()),
        "/slots" => (200, "[]".into()),
        "/metrics" => {
            let mut c = n2.lock().unwrap();
            *c += 1;
            // 1st: 1000 tokens / 50 s; 2nd: +300 tokens in +10 s → 30 tok/s; 3rd: idle.
            let (t, secs) = match *c {
                1 => (1000, 50.0),
                _ => (1300, 60.0),
            };
            (
                200,
                format!(
                    "llamacpp:predicted_tokens_seconds 20.0\nllamacpp:tokens_predicted_total {t}\nllamacpp:tokens_predicted_seconds_total {secs}\n"
                ),
            )
        }
        _ => (404, "".into()),
    }));
    let s = Snapshot {
        processes: vec![proc(
            10,
            1,
            &["/x/llama-server", "--port", &m.port.to_string(), "--metrics"],
        )],
        ..Default::default()
    };
    let mut caches = Caches::default();
    let mut st = BTreeMap::new();
    let env = HostEnv::default();
    let first = detect(&s, &live(), &BTreeMap::new(), &mut caches, &env, &mut st);
    assert_eq!(first[0].tok_s.value, Some(20.0), "first sample: lifetime average");
    let second = detect(&s, &live(), &BTreeMap::new(), &mut caches, &env, &mut st);
    assert_eq!(second[0].tok_s.value, Some(30.0));
    assert!(second[0].tok_s.source.starts_with("Δ"));
    let third = detect(&s, &live(), &BTreeMap::new(), &mut caches, &env, &mut st);
    assert_eq!(third[0].tok_s.value, Some(0.0), "idle → 0, not the stale average");
}

/// vLLM's weights: the on-disk size of `--model` in the HF cache (estimate), never a model name mix-up with
/// `--served-model-name`.
#[test]
fn vllm_weights_from_hf_cache() {
    const M: u64 = 1024 * 1024;
    let home = tempfile::tempdir().unwrap();
    let hub = home.path().join("hub");
    let snap = hub.join("models--Qwen--Qwen3-8B/snapshots/r1");
    std::fs::create_dir_all(&snap).unwrap();
    std::fs::File::create(snap.join("model.safetensors"))
        .unwrap()
        .set_len(64 * M)
        .unwrap();
    let m = mock(Box::new(|url, _| match url {
        "/metrics" => (200, "vllm:num_requests_running{model_name=\"qwen\"} 0\n".into()),
        _ => (404, "".into()),
    }));
    let port = m.port.to_string();
    let argv = [
        "/venv/bin/python",
        "/venv/bin/vllm",
        "serve",
        "--served-model-name",
        "qwen",
        "--model",
        "Qwen/Qwen3-8B",
        "--port",
        &port,
    ];
    assert_eq!(
        argv_model_source(&argv.iter().map(|s| s.to_string()).collect::<Vec<_>>()).as_deref(),
        Some("Qwen/Qwen3-8B")
    );
    let s = Snapshot {
        processes: vec![proc(41, 1, &argv)],
        ..Default::default()
    };
    let env = HostEnv {
        hf_hub_cache: Some(hub),
        ..Default::default()
    };
    let (ms, _) = run(&s, &live(), &env);
    let v = &ms[0];
    assert_eq!(v.kind, ModelServerKind::Vllm);
    assert_eq!(v.models[0].name, "qwen");
    assert_eq!(v.models[0].weights_bytes.value, Some(64 * M));
    assert_eq!(v.models[0].weights_bytes.quality, oomtop_core::Quality::Estimate);
    assert_eq!(v.busy.value, Some(false));
}

/// Model names taken from argv are redacted (URLs with credentials, tokens).
#[test]
fn argv_model_names_are_redacted() {
    let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let got = argv_model_name(&a(&[
        "mlx_lm.server",
        "--model",
        "https://user:hunter2hunter2@example.com/m",
    ]))
    .unwrap();
    assert!(!got.contains("hunter2"), "{got}");
    assert_eq!(
        argv_model_name(&a(&["mlx_lm.server", "--model", "mlx-community/Qwen3-4B-4bit"])).as_deref(),
        Some("mlx-community/Qwen3-4B-4bit")
    );
    assert_eq!(
        argv_model_name(&a(&["vllm", "serve", "--served-model-name", "x"])).as_deref(),
        Some("x")
    );
}

#[test]
fn ollama_tags_over_http() {
    let m = mock(Box::new(|url, _| {
        match url {
        "/api/tags" => (
            200,
            r#"{"models":[{"name":"llama3:8b","model":"llama3:8b","size":4661224676,"digest":"365c","details":{"family":"llama","parameter_size":"8.0B","quantization_level":"Q4_0"}},{"model":"qwen3:4b","size":2500000000}]}"#.into(),
        ),
        _ => (404, "".into()),
    }
    }));
    let ep = format!("http://127.0.0.1:{}", m.port);
    let tags = ollama::installed(&ep, Duration::from_secs(2)).unwrap();
    assert_eq!(tags.len(), 2);
    assert_eq!(tags[0].name, "llama3:8b");
    assert_eq!(tags[0].parameter_size.as_deref(), Some("8.0B"));
    assert_eq!(tags[1].name, "qwen3:4b", "`model` is the fallback name");
    assert!(matches!(
        ollama::installed(&format!("{ep}/nope"), Duration::from_secs(2)),
        Err(AdapterError::Status(404))
    ));
    assert!(matches!(
        ollama::installed("http://localhost:11434", Duration::from_secs(2)),
        Err(AdapterError::NotLoopback(_))
    ));
}

#[test]
fn lms_lookup_skips_relative_path_entries() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("lms"), "#!/bin/sh\n").unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join(".lmstudio/bin")).unwrap();
    std::fs::write(home.join(".lmstudio/bin/lms"), "#!/bin/sh\n").unwrap();
    let os = |s: &std::path::Path| Some(s.as_os_str().to_owned());
    assert_eq!(lm_studio::find_lms_in(os(&bin), None), Some(bin.join("lms")));
    // Relative entries never match, even if `bin/lms` exists relative to the cwd.
    assert_eq!(
        lm_studio::find_lms_in(Some(".:bin:".into()), os(&home)),
        Some(home.join(".lmstudio/bin/lms"))
    );
    assert_eq!(lm_studio::find_lms_in(Some(".".into()), Some("rel".into())), None);
}

// ----- regression tests for the 2026-12 audit ---------------------------------------------------------------

/// `/props` echoes `-m` as given: a relative path is resolved against the server's cwd, and never replaces
/// the argv entry with an unreadable one.
#[test]
fn llama_cpp_relative_props_path_resolves_against_server_cwd() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("models")).unwrap();
    let abs = tiny_gguf_file(&dir.path().join("models"));
    let rel = "models/llama-3-8b.Q4_K_M.gguf";
    let m = mock(Box::new(move |url, _| {
        match url {
        "/props" => (
            200,
            serde_json::json!({"default_generation_settings": {"n_ctx": 4096}, "total_slots": 1, "model_path": rel})
                .to_string(),
        ),
        "/slots" => (200, "[]".into()),
        "/metrics" => (200, "llamacpp:requests_processing 0\n".into()),
        _ => (404, "".into()),
    }
    }));
    let port = m.port.to_string();
    let check = |cwd: Option<String>, argv: &[&str], why: &str| {
        let mut p = proc(10, 1, argv);
        p.cwd = cwd;
        let s = Snapshot {
            processes: vec![p],
            ..Default::default()
        };
        let (ms, _) = run(&s, &live(), &HostEnv::default());
        assert_eq!(ms[0].status, SourceStatus::Available, "{why}");
        assert_eq!(ms[0].models.len(), 1, "{why}: {:#?}", ms[0].models);
        let lm = &ms[0].models[0];
        assert_eq!(lm.file.as_deref(), Some(abs.as_str()), "{why}");
        assert!(
            lm.weights_bytes.value.unwrap() > 0,
            "{why}: {:?}",
            lm.weights_bytes
        );
        assert_eq!(
            lm.kv_bytes.value,
            Some(512 * 1024 * 1024),
            "{why}: {:?}",
            lm.kv_bytes
        );
    };
    let cwd = Some(dir.path().display().to_string());
    check(
        cwd.clone(),
        &["/bin/llama-server", "-m", rel, "--port", &port],
        "relative -m, known cwd",
    );
    check(
        cwd,
        &["/bin/llama-server", "--port", &port],
        "model only known from /props",
    );
    // cwd unknown: /props cannot be resolved, so the absolute argv entry stays the one shown
    check(
        None,
        &["/bin/llama-server", "-m", &abs, "--port", &port],
        "absolute argv entry is kept",
    );
}

/// Python's `-m <module>` is not a model flag.
#[test]
fn python_module_flag_is_not_a_model() {
    let a = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<String>>();
    let src = |argv: &[&str]| argv_model_source(&a(argv));
    assert_eq!(
        src(&[
            "python",
            "-m",
            "vllm.entrypoints.openai.api_server",
            "--model",
            "Qwen/Qwen3-8B"
        ])
        .as_deref(),
        Some("Qwen/Qwen3-8B")
    );
    assert_eq!(
        src(&[
            "python3",
            "-m",
            "mlx_lm.server",
            "--port",
            "9000",
            "--model",
            "mlx-community/Qwen3-4B-4bit"
        ])
        .as_deref(),
        Some("mlx-community/Qwen3-4B-4bit")
    );
    assert_eq!(
        src(&["python3", "-m", "mlx_lm", "server"]),
        None,
        "no model named: none invented"
    );
    assert_eq!(
        src(&["vllm", "serve", "Qwen/Qwen3-8B"]).as_deref(),
        Some("Qwen/Qwen3-8B")
    );
    // weight files after `-m` are still found for binaries where it is the model flag
    assert_eq!(
        argv_model_files(&a(&["llama-server", "-m", "/m/x.gguf"])),
        vec!["/m/x.gguf".to_string()]
    );
    assert!(argv_model_files(&a(&["python", "-m", "llama_cpp.server"])).is_empty());

    // end to end: the classic vLLM launch finds its weights in the HF cache, MLX gets its real model name
    const M: u64 = 1024 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let hub = dir.path().join("hub");
    let snap = hub.join("models--Qwen--Qwen3-8B/snapshots/abc");
    std::fs::create_dir_all(&snap).unwrap();
    std::fs::create_dir_all(hub.join("models--Qwen--Qwen3-8B/refs")).unwrap();
    std::fs::write(hub.join("models--Qwen--Qwen3-8B/refs/main"), "abc").unwrap();
    std::fs::File::create(snap.join("model.safetensors"))
        .unwrap()
        .set_len(64 * M)
        .unwrap();
    let m = mock(Box::new(|url, _| match url {
        "/metrics" => (200, "vllm:num_requests_running{model_name=\"qwen\"} 0\n".into()),
        _ => (404, "".into()),
    }));
    let port = m.port.to_string();
    let s = Snapshot {
        processes: vec![
            proc(
                41,
                1,
                &[
                    "/venv/bin/python",
                    "-m",
                    "vllm.entrypoints.openai.api_server",
                    "--model",
                    "Qwen/Qwen3-8B",
                    "--port",
                    &port,
                ],
            ),
            proc(
                30,
                1,
                &["python3", "-m", "mlx_lm.server", "--model", "Qwen/Qwen3-8B"],
            ),
        ],
        ..Default::default()
    };
    let env = HostEnv {
        hf_hub_cache: Some(hub),
        ..Default::default()
    };
    let (ms, _) = run(&s, &live(), &env);
    let v = ms.iter().find(|m| m.kind == ModelServerKind::Vllm).unwrap();
    assert_eq!(v.models[0].weights_bytes.value, Some(64 * M), "{:?}", v.models[0]);
    let x = ms.iter().find(|m| m.kind == ModelServerKind::Mlx).unwrap();
    assert_eq!(x.models.len(), 1);
    assert_eq!(x.models[0].name, "Qwen/Qwen3-8B");
    assert_eq!(x.models[0].weights_bytes.value, Some(64 * M));
}

/// A listener that accepts and never answers.
fn black_hole() -> (u16, std::thread::JoinHandle<()>, Arc<Mutex<u32>>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    l.set_nonblocking(true).unwrap();
    let n = Arc::new(Mutex::new(0u32));
    let n2 = n.clone();
    let h = std::thread::spawn(move || {
        let mut held = Vec::new();
        let end = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < end {
            if let Ok((c, _)) = l.accept() {
                *n2.lock().unwrap() += 1;
                held.push(c);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    (port, h, n)
}

/// Probing is bounded per sample, and a server that failed is left alone before it is asked again.
#[test]
fn failing_servers_back_off_and_the_probe_is_budgeted() {
    let (port, _h, conns) = black_hole();
    let port_s = port.to_string();
    let s = Snapshot {
        processes: (0..4u32)
            .map(|i| proc(10 + i, 1, &["/x/llama-server", "--port", &port_s]))
            .collect(),
        ..Default::default()
    };
    let opts = ProbeOptions {
        timeout: Duration::from_millis(150),
        ..Default::default()
    };
    let mut caches = Caches::default();
    let env = HostEnv::default();
    let t = std::time::Instant::now();
    let first = detect(
        &s,
        &opts,
        &BTreeMap::new(),
        &mut caches,
        &env,
        &mut BTreeMap::new(),
    );
    let took = t.elapsed();
    // 4 servers × 150 ms would be 600 ms (× 3 endpoints before): the budget is 2 timeouts.
    assert!(took < Duration::from_millis(480), "{took:?}");
    assert!(took >= Duration::from_millis(250), "{took:?}");
    let timed_out = first
        .iter()
        .filter(|m| m.status == SourceStatus::Unavailable("timed out".into()))
        .count();
    let over_budget = first
        .iter()
        .filter(|m| matches!(&m.status, SourceStatus::Partial(r) if r.contains("budget")))
        .count();
    assert_eq!((timed_out, over_budget), (2, 2), "{first:#?}");
    assert_eq!(
        caches.backoff.len(),
        2,
        "only real failures back off, not budget skips"
    );
    let asked = *conns.lock().unwrap();

    // Next sample: the two that timed out are not asked again; the other two get their turn.
    let t = std::time::Instant::now();
    let second = detect(
        &s,
        &opts,
        &BTreeMap::new(),
        &mut caches,
        &env,
        &mut BTreeMap::new(),
    );
    assert!(t.elapsed() < Duration::from_millis(480));
    for (a, b) in first.iter().zip(&second).take(2) {
        assert_eq!(a.status, b.status, "status is stable while backing off");
    }
    assert_eq!(caches.backoff.len(), 4);
    assert_eq!(*conns.lock().unwrap(), asked + 2);

    // Third sample: everything is backing off → no I/O at all.
    let t = std::time::Instant::now();
    let third = detect(
        &s,
        &opts,
        &BTreeMap::new(),
        &mut caches,
        &env,
        &mut BTreeMap::new(),
    );
    assert!(t.elapsed() < Duration::from_millis(60), "{:?}", t.elapsed());
    assert!(third
        .iter()
        .all(|m| m.status == SourceStatus::Unavailable("timed out".into())));
    assert_eq!(*conns.lock().unwrap(), asked + 2);
    // the wait grows with consecutive failures and is capped
    let id = s.processes[0].id;
    for _ in 0..10 {
        crate::prober::note_failure(&mut caches.backoff, id, SourceStatus::Available);
    }
    let wait = caches.backoff[&id].until - std::time::Instant::now();
    assert!(
        wait <= crate::prober::BACKOFF_MAX && wait > crate::prober::BACKOFF_MAX / 2,
        "{wait:?}"
    );
}

/// A server that recovers is probed again once its wait is over, and success clears the back-off.
#[test]
fn backoff_ends_after_a_successful_probe() {
    let fail = Arc::new(Mutex::new(true));
    let fail2 = fail.clone();
    let m = mock(Box::new(move |url, _| match (url, *fail2.lock().unwrap()) {
        (_, true) => (500, "".into()),
        ("/api/ps", false) => (200, r#"{"models":[]}"#.into()),
        _ => (404, "".into()),
    }));
    let mut opts = live();
    opts.ports.insert("ollama".into(), m.port);
    let s = Snapshot {
        processes: vec![proc(20, 1, &["/usr/local/bin/ollama", "serve"])],
        ..Default::default()
    };
    let mut caches = Caches::default();
    let env = HostEnv::default();
    let go = |caches: &mut Caches| {
        detect(&s, &opts, &BTreeMap::new(), caches, &env, &mut BTreeMap::new()).remove(0)
    };
    assert_eq!(
        go(&mut caches).status,
        SourceStatus::Unavailable("HTTP status 500".into())
    );
    *fail.lock().unwrap() = false;
    assert_eq!(
        go(&mut caches).status,
        SourceStatus::Unavailable("HTTP status 500".into()),
        "still waiting"
    );
    assert_eq!(m.log.lock().unwrap().len(), 1);
    // wait over
    caches.backoff.get_mut(&s.processes[0].id).unwrap().until = std::time::Instant::now();
    assert_eq!(go(&mut caches).status, SourceStatus::Available);
    assert!(caches.backoff.is_empty());
    assert_eq!(go(&mut caches).status, SourceStatus::Available);
    assert_eq!(m.log.lock().unwrap().len(), 3);
}

/// `adapters.timeout_ms` is clamped: 0 must not disable probing, a huge value must not stall a refresh.
#[test]
fn timeout_is_clamped() {
    let t = |ms: u64| {
        ProbeOptions {
            timeout: Duration::from_millis(ms),
            ..Default::default()
        }
        .effective_timeout()
    };
    assert_eq!(t(0), crate::MIN_TIMEOUT);
    assert_eq!(t(200), Duration::from_millis(200));
    assert_eq!(t(600_000), crate::MAX_TIMEOUT);
}

/// `--host localhost` may be bound to `::1` only: both loopback literals are tried, nothing else.
#[test]
fn localhost_is_probed_on_both_loopback_families() {
    let Ok(server) = tiny_http::Server::http("[::1]:0") else {
        eprintln!("no IPv6 loopback here; skipped");
        return;
    };
    let port = server.server_addr().to_ip().unwrap().port();
    if std::net::TcpListener::bind(("127.0.0.1", port)).is_err() {
        eprintln!("port {port} is taken on 127.0.0.1; skipped");
        return;
    }
    let hits = Arc::new(Mutex::new(0u32));
    let hits2 = hits.clone();
    let _h = std::thread::spawn(move || {
        while let Ok(Some(req)) = server.recv_timeout(Duration::from_secs(3)) {
            *hits2.lock().unwrap() += 1;
            let body = match req.url() {
                "/props" => r#"{"total_slots":1}"#,
                "/slots" => "[]",
                _ => "llamacpp:requests_processing 0\n",
            };
            let _ = req.respond(tiny_http::Response::from_string(body));
        }
    });
    let port_s = port.to_string();
    let p = proc(
        10,
        1,
        &["/x/llama-server", "--host", "localhost", "--port", &port_s],
    );
    assert_eq!(
        localhost_alt(&p, ModelServerKind::LlamaCpp, &format!("http://127.0.0.1:{port}")),
        Some(format!("http://[::1]:{port}"))
    );
    let other = proc(
        11,
        1,
        &["/x/llama-server", "--host", "127.0.0.1", "--port", &port_s],
    );
    assert_eq!(
        localhost_alt(
            &other,
            ModelServerKind::LlamaCpp,
            &format!("http://127.0.0.1:{port}")
        ),
        None,
        "an explicit address is not second-guessed"
    );
    let s = Snapshot {
        processes: vec![p],
        ..Default::default()
    };
    let mut caches = Caches::default();
    let env = HostEnv::default();
    let ms = detect(
        &s,
        &live(),
        &BTreeMap::new(),
        &mut caches,
        &env,
        &mut BTreeMap::new(),
    );
    assert_eq!(ms[0].status, SourceStatus::Available, "{:?}", ms[0].status);
    assert_eq!(ms[0].endpoint, Some(format!("http://[::1]:{port}")));
    assert!(crate::ensure_loopback(ms[0].endpoint.as_deref().unwrap()).is_ok());
    assert!(
        caches.v6_localhost.contains(&s.processes[0].id),
        "remembered: tried first next time"
    );
    let before = *hits.lock().unwrap();
    let ms = detect(
        &s,
        &live(),
        &BTreeMap::new(),
        &mut caches,
        &env,
        &mut BTreeMap::new(),
    );
    assert_eq!(ms[0].status, SourceStatus::Available);
    assert_eq!(*hits.lock().unwrap(), before + 3, "props, slots, metrics");
}

/// A default port is attributed to one server only: a second server of the same kind without `--port`, or
/// any server whose default is another server's explicit port, is not probed against it.
#[test]
fn default_ports_are_not_attributed_twice() {
    let m = mock(Box::new(|url, _| match url {
        "/api/ps" => (
            200,
            r#"{"models":[{"name":"llama3:8b","model":"llama3:8b","size":100,"size_vram":100}]}"#.into(),
        ),
        _ => (404, "".into()),
    }));
    let mut opts = live();
    opts.ports.insert("ollama".into(), m.port);
    opts.ports.insert("lm_studio".into(), m.port);
    let port = m.port.to_string();
    let s = Snapshot {
        processes: vec![
            proc(20, 1, &["/usr/local/bin/ollama", "serve"]),
            proc(30, 1, &["/opt/ollama/bin/ollama", "serve"]),
            // sd-server names the port: LM Studio's default guess on the same port is not LM Studio's
            proc(40, 1, &["/bin/sd-server", "--listen-port", &port]),
            proc(70, 1, &["/Applications/LM Studio.app/Contents/MacOS/LM Studio"]),
        ],
        ..Default::default()
    };
    let (ms, _) = run(&s, &opts, &HostEnv::default());
    let by = |pid: u32| ms.iter().find(|m| m.pids[0].pid == pid).unwrap();
    assert!(
        matches!(&by(20).status, SourceStatus::Partial(r) if r.contains("sd_cpp:40")),
        "the explicit port wins over every default: {:?}",
        by(20).status
    );
    assert!(
        matches!(&by(70).status, SourceStatus::Partial(r) if r.contains("not probed") && r.contains("sd_cpp:40"))
    );
    assert!(
        m.log
            .lock()
            .unwrap()
            .iter()
            .all(|(u, _)| u.starts_with("/sdcpp/")),
        "{:?}",
        m.log.lock().unwrap()
    );

    // two Ollama servers, both on the default: one answer, one owner, one unload action
    let s = Snapshot {
        processes: s.processes[..2].to_vec(),
        ..Default::default()
    };
    let (ms, _) = run(&s, &opts, &HostEnv::default());
    assert_eq!(ms[0].status, SourceStatus::Available);
    assert_eq!(gentle_actions(&ms[0]).len(), 1);
    assert!(
        matches!(&ms[1].status, SourceStatus::Partial(r) if r.contains("not probed") && r.contains("ollama:20")),
        "{:?}",
        ms[1].status
    );
    assert!(ms[1].models.is_empty() && gentle_actions(&ms[1]).is_empty());
    let ps = m
        .log
        .lock()
        .unwrap()
        .iter()
        .filter(|(u, _)| u == "/api/ps")
        .count();
    assert_eq!(ps, 1);
    // an explicit port is always probed, whoever else guessed it
    let s = Snapshot {
        processes: vec![
            proc(50, 1, &["/x/llama-server", "--port", &port]),
            proc(51, 1, &["/x/llama-server", "--port", &port]),
        ],
        ..Default::default()
    };
    let (ms, _) = run(&s, &opts, &HostEnv::default());
    assert!(ms
        .iter()
        .all(|m| !matches!(&m.status, SourceStatus::Partial(r) if r.contains("not probed"))));
}
