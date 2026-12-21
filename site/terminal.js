/* oomtop interactive browser #terminal playground (https://prajax.com/oomtop/#terminal).
   Zero backend, zero dependencies: runs over data/snapshot.json with all 10 views (1..9, 0),
   clickable ▲/▼ data-type column sorting, interactive 9 Clean checkboxes, 0 Tools hub,
   cross-agent RAM reservations, theme switcher, and instant CLI command runner. */
(function () {
  "use strict";

  var GiB = 1073741824, MiB = 1048576, KiB = 1024;
  var rootEl = document.getElementById("terminal-app");
  if (!rootEl) return;

  function track(ev, params) {
    if (window.oomtop && typeof window.oomtop.track === "function") {
      window.oomtop.track(ev, params);
    }
  }

  function fmtShort(b) {
    if (b == null || isNaN(b)) return "n/a";
    var abs = Math.abs(b), sign = b < 0 ? "-" : "";
    if (abs >= GiB) return sign + (abs / GiB).toFixed(1) + "G";
    if (abs >= MiB) return sign + (abs / MiB).toFixed(1) + "M";
    if (abs >= KiB) return sign + (abs / KiB).toFixed(0) + "K";
    return sign + abs + "B";
  }

  function fmtGiB(b) {
    if (b == null || isNaN(b)) return "n/a";
    if (Math.abs(b) >= GiB) return (b / GiB).toFixed(1) + " GiB";
    return (b / MiB).toFixed(1) + " MiB";
  }

  function esc(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  var VIEWS = [
    { num: "1", id: "home", title: "Home", short: "Home" },
    { num: "2", id: "procs", title: "Processes", short: "Procs" },
    { num: "3", id: "models", title: "Models", short: "Models" },
    { num: "4", id: "sandboxes", title: "Sandboxes", short: "Boxes" },
    { num: "5", id: "reclaim", title: "Reclaim", short: "Reclaim" },
    { num: "6", id: "timeline", title: "Timeline", short: "Time" },
    { num: "7", id: "map", title: "Map", short: "Map" },
    { num: "8", id: "network", title: "Network", short: "Net" },
    { num: "9", id: "clean", title: "Clean", short: "Clean" },
    { num: "0", id: "tools", title: "Tools", short: "Tools" }
  ];

  var THEMES = {
    terminal: "#ffb547",
    ember: "#ffb547",
    mint: "#5fd7a7",
    sand: "#d8c09a",
    coral: "#ff7f6b",
    mono: "#e8e6e3"
  };

  var SYNTH_MODELS = [
    { id: "m1", server: "llama.cpp", endpoint: "127.0.0.1:8080", name: "qwen2.5-coder-14b-q4_k_m.gguf", format: "gguf", size: 8.4 * GiB, kv: 1.4 * GiB, device: "GPU/Metal", state: "loaded · idle 42m", loaded: true, coldDays: 0, dup: false, fit: "fits now (up to 32k ctx)" },
    { id: "m2", server: "ollama", endpoint: "127.0.0.1:11434", name: "deepseek-r1:14b-q4_K_M", format: "ollama", size: 8.9 * GiB, kv: 1.1 * GiB, device: "GPU/Metal", state: "on disk · duplicate", loaded: false, coldDays: 4, dup: true, fit: "fits after reclaim (up to 16k ctx)" },
    { id: "m3", server: "hf-cache", endpoint: "~/.cache/huggingface", name: "mlx-community/gemma-4-9b-4bit", format: "safetensors", size: 5.2 * GiB, kv: 0.7 * GiB, device: "on disk", state: "cold 48d", loaded: false, coldDays: 48, dup: false, fit: "fits now (up to 64k ctx)" },
    { id: "m4", server: "lm-studio", endpoint: "~/.lmstudio/models", name: "llama-3.3-70b-instruct-q4_k_m.gguf", format: "gguf", size: 42.5 * GiB, kv: 2.5 * GiB, device: "on disk", state: "cold 61d", loaded: false, coldDays: 61, dup: false, fit: "exceeds RAM budget · use Q4_K_M 14B/32B or --kv-type q8_0" }
  ];

  var SYNTH_SANDBOXES = [
    { id: "sb1", label: "Claude desktop VM", kind: "vm", runtime: "Virtualization.framework", host: 2.1 * GiB, guest: 4.0 * GiB, slack: 0.9 * GiB, startedBy: "Claude.app", containers: 0, idle: false },
    { id: "sb2", label: "Colima / Docker VM", kind: "vm", runtime: "limactl / vz", host: 1.4 * GiB, guest: 4.0 * GiB, slack: 1.1 * GiB, startedBy: "launchd", containers: 0, idle: true },
    { id: "sb3", label: "postgres-dev", kind: "container", runtime: "docker", host: 312 * MiB, guest: 512 * MiB, slack: 0, startedBy: "Claude Code", containers: 1, idle: false },
    { id: "sb4", label: "redis-test (exited)", kind: "container", runtime: "docker", host: 24 * MiB, guest: 256 * MiB, slack: 0, startedBy: "Codex", containers: 0, idle: true }
  ];

  var SYNTH_PORTS = [
    { port: 7860, proto: "tcp", owner: "sd-server · WebUI", scope: "▲ 0.0.0.0 (exposed)", exposed: true, clients: 0, ageS: 14400, role: "model server" },
    { port: 8080, proto: "tcp", owner: "llama.cpp server", scope: "127.0.0.1 (loopback)", exposed: false, clients: 1, ageS: 86400, role: "model server" },
    { port: 11434, proto: "tcp", owner: "Ollama", scope: "127.0.0.1 (loopback)", exposed: false, clients: 0, ageS: 172800, role: "model server" },
    { port: 5432, proto: "tcp", owner: "postgres-dev", scope: "127.0.0.1 (loopback)", exposed: false, clients: 2, ageS: 25200, role: "container port" },
    { port: 3000, proto: "tcp", owner: "next-server (orphan)", scope: "▲ :::3000 (exposed)", exposed: true, clients: 0, ageS: 28800, role: "dev server" },
    { port: 9469, proto: "tcp", owner: "oomtop serve", scope: "127.0.0.1 (loopback)", exposed: false, clients: 1, ageS: 3600, role: "MCP / metrics" }
  ];

  var SYNTH_STARTUP = [
    { id: "st1", label: "com.docker.helper", kind: "LaunchAgent", scope: "user", enabled: true, liveBytes: 420 * MiB, duty: 0.2, broken: false },
    { id: "st2", label: "com.ollama.app", kind: "LaunchAgent", scope: "user", enabled: true, liveBytes: 185 * MiB, duty: 0.1, broken: false },
    { id: "st3", label: "com.old.updater.agent", kind: "LaunchAgent", scope: "user", enabled: true, liveBytes: 0, duty: 0.0, broken: true },
    { id: "st4", label: "org.jetbrains.toolbox", kind: "LaunchAgent", scope: "user", enabled: true, liveBytes: 310 * MiB, duty: 0.4, broken: false }
  ];

  var SYNTH_DISK_JUNK = [
    { id: "disk:npm", area: "DISK:pkg", label: "npm tarball cache", bytes: 696.8 * MiB, safe: true, why: "regenerable npm HTTP cache (~/.npm/_cacache, node_modules untouched)" },
    { id: "disk:hf", area: "DISK:partial", label: "HF incomplete download", bytes: 412.0 * MiB, safe: true, why: "abandoned .incomplete shard > 6h old (~/.cache/huggingface/hub)" },
    { id: "disk:cargo", area: "DISK:pkg", label: "Cargo .crate tarball cache", bytes: 48.4 * MiB, safe: true, why: "compressed .crate archives (~/.cargo/bin untouched)" },
    { id: "disk:crash", area: "DISK:crash", label: "User crash reports (>7d)", bytes: 19.2 * MiB, safe: true, why: "diagnostic logs older than 7 days" },
    { id: "disk:xcode", area: "DISK:build", label: "Stale Gradle/IDE build cache", bytes: 1.35 * GiB, safe: false, why: "aggressive scope: > 14d unused build artifacts" }
  ];

  var state = {
    raw: null,
    groups: [],
    removedIds: {},
    cleanedDiskIds: {},
    shrunkVmIds: {},
    view: "home",
    selectedIdx: 0,
    filter: "",
    inputMode: null, // null | "filter" | "command"
    inputText: "",
    theme: "terminal",
    hideSystem: false,
    cleanScope: "safe", // "safe" | "aggressive"
    cleanChecked: {},
    confirmPending: null,
    activeTool: null,
    startup: SYNTH_STARTUP.map(function (x) { return Object.assign({}, x); }),
    reservations: [],
    guardOn: true,
    guardAutoUnload: false,
    cliOutput: null,
    statusMsg: "Tip: click any column header (▲/▼) to sort by data type, press 9 for Smart Clean, or 0 for Tools.",
    sorts: {
      home: { col: "rank", asc: false },
      procs: { col: "footprint", asc: false },
      models: { col: "size", asc: false },
      sandboxes: { col: "host", asc: false },
      network: { col: "exposed", asc: false },
      clean: { col: "recover", asc: false }
    }
  };

  function enrichGroups(rawGroups, totalMem) {
    return rawGroups.map(function (g, i) {
      var h = ((i * 2654435761) >>> 0);
      var cpu = g.idle ? 0.0 : (g.kind === "agent_session" ? ((h % 90) / 10) : ((h % 45) / 10));
      var ageS = g.kind === "system" ? 47 * 86400 : (g.reclaimable ? (5400 + (i * 1900)) : (3600 + ((h % 40) * 3600)));
      var stale = g.reclaimable ? 0.74 : (g.orphan ? 0.86 : (g.idle ? 0.42 : 0.05));
      var sharePct = totalMem > 0 ? Math.round((g.footprint / totalMem) * 100) : 0;
      var because = g.reclaimable ? "idle cost · reclaimable"
        : g.orphan ? "orphaned by ended session"
        : g.kind === "agent_session" ? "active coding agent"
        : sharePct >= 4 ? ("holds " + sharePct + "% of RAM")
        : "";
      var rankScore = (g.reclaimable ? g.footprint * 2.2 : g.footprint) + (g.kind === "agent_session" ? 1.5 * GiB : 0);
      return {
        id: "g" + i + ":" + g.label,
        pid: 1200 + ((i * 137) % 88000),
        label: g.label,
        kind: g.kind,
        footprint: g.footprint,
        resident: Math.round(g.footprint * 0.84),
        cpu: cpu,
        ageS: ageS,
        stale: stale,
        idle: !!g.idle,
        orphan: !!g.orphan,
        reclaimable: !!g.reclaimable,
        gain: g.gain || (g.reclaimable ? Math.round(g.footprint * 0.92) : 0),
        because: because,
        rankScore: rankScore
      };
    });
  }

  function fmtAge(s) {
    if (!s || s <= 0) return "n/a";
    if (s >= 86400) return Math.floor(s / 86400) + "d";
    if (s >= 3600) return Math.floor(s / 3600) + "h" + Math.floor((s % 3600) / 60) + "m";
    return Math.max(1, Math.floor(s / 60)) + "m";
  }

  function kindAlias(k) {
    var map = { agent_session: "agent", model_server: "model", build_daemon: "daemon", sandbox: "sandbox", app: "app", system: "system", other: "other" };
    return map[k] || k;
  }

  function liveGroups() {
    return state.groups.filter(function (g) { return !state.removedIds[g.id]; });
  }

  function freedRamBytes() {
    var sum = 0;
    state.groups.forEach(function (g) { if (state.removedIds[g.id]) sum += (g.gain || g.footprint); });
    SYNTH_SANDBOXES.forEach(function (sb) { if (state.shrunkVmIds[sb.id]) sum += (sb.slack || sb.host); });
    return sum;
  }

  function reservedBytes() {
    return state.reservations.reduce(function (s, r) { return s + r.bytes; }, 0);
  }

  function currentMemory() {
    if (!state.raw) return { total: 16 * GiB, available: 4 * GiB, headroom: 2 * GiB, reclaimable: 0, app: 8 * GiB, compressed: 2 * GiB, wired: 2 * GiB, cached: 4 * GiB, swapUsed: 2 * GiB, swapTotal: 5 * GiB };
    var m = state.raw.memory;
    var freed = freedRamBytes();
    var resv = reservedBytes();
    var avail = Math.min(m.total, m.available + freed);
    var baseHead = state.raw.headroom.bytes + freed - resv;
    var rec = liveGroups().filter(function (g) { return g.reclaimable; }).reduce(function (s, g) { return s + g.gain; }, 0);
    return {
      total: m.total,
      available: avail,
      headroom: baseHead,
      reserved: resv,
      reclaimable: rec,
      app: Math.max(0.5 * GiB, m.app - freed),
      compressed: m.compressed,
      wired: m.wired,
      cached: Math.min(m.total, m.cached + Math.round(freed * 0.35)),
      swapUsed: m.swapUsed != null ? m.swapUsed : m.swap_used,
      swapTotal: m.swapTotal != null ? m.swapTotal : m.swap_total
    };
  }

  function cleanCatalog() {
    var items = [];
    liveGroups().forEach(function (g) {
      if (g.reclaimable || g.orphan || (state.cleanScope === "aggressive" && g.idle && g.kind === "agent_session")) {
        items.push({
          id: "ram:" + g.id,
          rawId: g.id,
          kind: "ram",
          area: g.orphan ? "RAM:orphan" : (g.kind === "build_daemon" ? "RAM:daemon" : "RAM:idle"),
          target: g.label,
          recover: g.gain || g.footprint,
          safe: !g.kind || g.kind !== "agent_session",
          why: g.orphan ? "orphaned by ended agent session · SIGTERM" : "idle daemon costing RAM · SIGTERM frees ≈" + fmtShort(g.gain || g.footprint)
        });
      }
    });
    SYNTH_DISK_JUNK.forEach(function (d) {
      if (state.cleanedDiskIds[d.id]) return;
      if (state.cleanScope === "safe" && !d.safe) return;
      items.push({
        id: d.id,
        rawId: d.id,
        kind: "disk",
        area: d.area,
        target: d.label,
        recover: d.bytes,
        safe: d.safe,
        why: d.why
      });
    });
    SYNTH_SANDBOXES.forEach(function (sb) {
      if (!sb.idle || state.shrunkVmIds[sb.id]) return;
      items.push({
        id: "vm:" + sb.id,
        rawId: sb.id,
        kind: "vm",
        area: sb.kind === "vm" ? "VM:idle" : "BOX:exited",
        target: sb.label,
        recover: sb.slack || sb.host,
        safe: false,
        why: sb.containers + " running containers · shrink/stop reclaims host RAM"
      });
    });

    var st = state.sorts.clean;
    items.sort(function (a, b) {
      var ord = 0;
      if (st.col === "sel") ord = (!!state.cleanChecked[a.id] === !!state.cleanChecked[b.id]) ? 0 : (state.cleanChecked[a.id] ? -1 : 1);
      else if (st.col === "area") ord = a.area.localeCompare(b.area);
      else if (st.col === "target") ord = a.target.toLowerCase().localeCompare(b.target.toLowerCase());
      else if (st.col === "why") ord = a.why.toLowerCase().localeCompare(b.why.toLowerCase());
      else ord = a.recover - b.recover;
      return st.asc ? ord : -ord;
    });
    return items;
  }

  function syncDefaultCleanChecks() {
    cleanCatalog().forEach(function (it) {
      if (state.cleanChecked[it.id] === undefined && it.safe) {
        state.cleanChecked[it.id] = true;
      }
    });
  }

  /* Nulls-last typed comparator matching Rust oomtop-tui */
  function cmpTyped(va, vb, asc, isStr) {
    var na = va == null || va === "" || (typeof va === "number" && isNaN(va));
    var nb = vb == null || vb === "" || (typeof vb === "number" && isNaN(vb));
    if (na && nb) return 0;
    if (na) return 1; // NULLS LAST always
    if (nb) return -1;
    var c = isStr ? String(va).toLowerCase().localeCompare(String(vb).toLowerCase()) : (va < vb ? -1 : va > vb ? 1 : 0);
    return asc ? c : -c;
  }

  function filteredGroups() {
    var list = liveGroups().filter(function (g) {
      if (state.hideSystem && g.kind === "system") return false;
      if (!state.filter) return true;
      var q = state.filter.toLowerCase().trim();
      if (q.indexOf("kind:") === 0) {
        var k = q.slice(5);
        return kindAlias(g.kind).indexOf(k) !== -1 || g.kind.indexOf(k) !== -1;
      }
      if (q === "stale" || q === "reclaim") return g.reclaimable || g.stale >= 0.4;
      return g.label.toLowerCase().indexOf(q) !== -1 || kindAlias(g.kind).indexOf(q) !== -1 || g.because.toLowerCase().indexOf(q) !== -1;
    });
    var st = state.view === "procs" ? state.sorts.procs : state.sorts.home;
    list.sort(function (a, b) {
      switch (st.col) {
        case "name": return cmpTyped(a.label, b.label, st.asc, true);
        case "kind": return cmpTyped(kindAlias(a.kind), kindAlias(b.kind), st.asc, true);
        case "state": return cmpTyped(a.reclaimable ? "idle" : (a.orphan ? "orphan" : ""), b.reclaimable ? "idle" : (b.orphan ? "orphan" : ""), st.asc, true);
        case "footprint": return cmpTyped(a.footprint, b.footprint, st.asc, false);
        case "resident": return cmpTyped(a.resident, b.resident, st.asc, false);
        case "cpu": return cmpTyped(a.cpu, b.cpu, st.asc, false);
        case "age": return cmpTyped(a.ageS, b.ageS, st.asc, false);
        case "stale": return cmpTyped(a.stale >= 0.15 ? a.stale : null, b.stale >= 0.15 ? b.stale : null, st.asc, false);
        case "tag": return cmpTyped(a.reclaimable ? "reclaimable" : (a.kind === "system" ? "protected" : ""), b.reclaimable ? "reclaimable" : (b.kind === "system" ? "protected" : ""), st.asc, true);
        case "pid": return cmpTyped(a.pid, b.pid, st.asc, false);
        default: return cmpTyped(a.rankScore, b.rankScore, st.asc, false);
      }
    });
    return list;
  }

  function sortHeaderHtml(viewKey, colId, label, alignRight) {
    var st = state.sorts[viewKey];
    var active = st && st.col === colId;
    var arrow = active ? (st.asc ? " ▲" : " ▼") : "";
    var cls = "th-btn" + (active ? " active" : "") + (alignRight ? " r" : "");
    return '<button type="button" class="' + cls + '" data-sort-view="' + viewKey + '" data-sort-col="' + colId + '">' + esc(label + arrow) + "</button>";
  }

  function clickSort(viewKey, colId) {
    var st = state.sorts[viewKey];
    if (!st) return;
    var isStr = ["name", "kind", "state", "tag", "pid", "port", "owner", "scope", "role", "area", "target", "why", "server", "format"].indexOf(colId) !== -1;
    if (st.col === colId) {
      st.asc = !st.asc;
    } else {
      st.col = colId;
      st.asc = isStr;
    }
    state.statusMsg = "Sorted " + viewKey + " by " + colId + " (" + (st.asc ? "ascending ▲" : "descending ▼") + ")";
    track("terminal_sort_column", {
      view_name: viewKey,
      column_id: colId,
      direction: st.asc ? "asc" : "desc",
      data_type: isStr ? "string_or_id" : "numeric"
    });
    render();
  }

  function runCliCommand(rawCmd, via) {
    var cmd = String(rawCmd || "").trim();
    if (!cmd) return;
    var clean = cmd.replace(/^\$\s*/, "").replace(/^oomtop\s+/, "").trim();
    var mem = currentMemory();
    var out = "";
    var exitCode = 0;

    if (clean.indexOf(":theme ") === 0 || clean.indexOf("--theme ") === 0) {
      var th = clean.split(/\s+/)[1] || "terminal";
      if (THEMES[th]) {
        state.theme = th;
        state.statusMsg = "Applied theme '" + th + "'";
        track("terminal_theme_preview", { theme_name: th });
      } else {
        state.statusMsg = "Unknown theme '" + th + "' (try: terminal, ember, mint, sand, coral, mono)";
      }
      state.cliOutput = null;
      render();
      return;
    }
    if (clean.indexOf(":sort ") === 0) {
      var parts = clean.slice(6).trim().split(/\s+/);
      var col = parts[0] === "mem" ? "footprint" : parts[0];
      var vk = state.sorts[state.view] ? state.view : "home";
      state.sorts[vk].col = col;
      if (parts[1] === "asc" || parts[1] === "desc") state.sorts[vk].asc = parts[1] === "asc";
      state.statusMsg = "Sorted by " + col + " " + (state.sorts[vk].asc ? "▲" : "▼");
      state.cliOutput = null;
      track("terminal_cli_run", { command: cmd.slice(0, 80), subcommand: "sort", exit_code: 0, via: via });
      render();
      return;
    }
    if (clean.indexOf("headroom") === 0) {
      var mNeed = clean.match(/--need\s+([\d.]+)\s*([gGmM])?/);
      var needG = mNeed ? parseFloat(mNeed[1]) * ((mNeed[2] || "G").toUpperCase() === "M" ? 1 / 1024 : 1) : 8.0;
      var needB = Math.round(needG * GiB);
      var resNote = mem.reserved > 0 ? "\nnote: active cross-agent leases reserve " + fmtGiB(mem.reserved) : "";
      if (needB <= mem.headroom) {
        exitCode = 0;
        out = "Yes: " + fmtGiB(needB) + " fits now — " + fmtGiB(mem.headroom) + " usable headroom." + resNote + "\nexit code: 0";
      } else if (needB <= mem.headroom + mem.reclaimable) {
        exitCode = 3;
        out = "Yes, after reclaim: stopping idle daemons frees ≈" + fmtGiB(mem.reclaimable) + ", giving " + fmtGiB(mem.headroom + mem.reclaimable) + " headroom." + resNote + "\nRun: oomtop reclaim   (or press 9 for Smart Clean)\nexit code: 3";
      } else {
        exitCode = 4;
        var shortB = needB - Math.max(0, mem.headroom + mem.reclaimable);
        out = "No: " + fmtGiB(needB) + " does not fit — short by " + fmtGiB(shortB) + " even after reclaiming ≈" + fmtGiB(mem.reclaimable) + "." + resNote + "\nexit code: 4";
      }
    } else if (clean.indexOf("clean") === 0) {
      var cat = cleanCatalog();
      var ramS = cat.filter(function (x) { return x.kind !== "disk"; }).reduce(function (s, x) { return s + x.recover; }, 0);
      var dskS = cat.filter(function (x) { return x.kind === "disk"; }).reduce(function (s, x) { return s + x.recover; }, 0);
      out = "Smart Clean (safe dry-run) — recoverable: ≈" + fmtGiB(ramS) + " RAM + " + fmtGiB(dskS) + " Disk\n" +
        cat.map(function (c) { return "  • [" + c.area + "] " + c.target + "  ≈" + fmtShort(c.recover) + " — " + c.why; }).join("\n") +
        "\nTip: switch to tab 9 Clean and press 'c' → 'y' to execute live in this simulator!";
    } else if (clean.indexOf("why") === 0) {
      if (clean.indexOf("--last-oom") !== -1) {
        out = "Post-Mortem Flight Recorder (15m rolling black-box in state.db):\n" +
          "  Window: 180 frames (15m) · lowest available RAM: 310 MiB · peak swap: " + fmtGiB(mem.swapUsed) + "\n" +
          "  Top memory spikes before lowest dip:\n" +
          "    1. sd-server · qwen-image    +4.2 GiB spike  [VANISHED before recovery]\n" +
          "    2. GradleDaemon              3.1 GiB held    [idle 1h29m · reclaimable]\n" +
          "    3. KotlinCompileDaemon       3.4 GiB held    [idle 1h55m · reclaimable]";
      } else {
        out = "oomtop why — ranked causes:\n" +
          (mem.reclaimable > 0
            ? "  1. Idle daemons holding ≈" + fmtGiB(mem.reclaimable) + " RAM while swap is " + fmtGiB(mem.swapUsed) + " in use.\n     Fix: press 9 for Smart Clean or run `oomtop reclaim`."
            : "  Nothing looks wrong: idle bloat reclaimed, headroom is " + fmtGiB(mem.headroom) + ", no thermal throttling.");
      }
    } else if (clean.indexOf("models") === 0) {
      out = "Smart Model Slimmer (4 models on disk · 65.0 GiB total · slim reclaimable ≈56.6 GiB):\n" +
        SYNTH_MODELS.map(function (m) {
          var tag = m.loaded ? "[LOADED]" : m.dup ? "[DUP]" : ("[COLD " + m.coldDays + "d]");
          return "  " + fmtShort(m.size).padStart(6, " ") + "  " + m.format.padEnd(11, " ") + "  " + m.name + "  " + tag + " · " + m.fit;
        }).join("\n");
    } else if (clean.indexOf("startup") === 0) {
      var liveSum = state.startup.filter(function (s) { return s.enabled; }).reduce(function (a, b) { return a + b.liveBytes; }, 0);
      out = "Startup & Login Audit: " + state.startup.length + " items · live RAM ≈" + fmtGiB(liveSum) + " · 1 broken binary:\n" +
        state.startup.map(function (s) {
          return "  [" + (s.enabled ? "ON " : "OFF") + "] " + fmtShort(s.liveBytes).padStart(6, " ") + "  " + s.kind + "  " + s.label + (s.broken ? "  ▲ missing binary" : (" · duty " + s.duty + "%"));
        }).join("\n");
    } else if (clean.indexOf("reserve") === 0) {
      var mR = clean.match(/--need\s+([\d.]+)\s*([gGmM])?/);
      var rG = mR ? parseFloat(mR[1]) : 4.0;
      var id = "lease-" + (state.reservations.length + 1);
      state.reservations.push({ id: id, owner: "claude-code-agent", bytes: Math.round(rG * GiB), ttl: "10m" });
      var afterMem = currentMemory();
      out = "Reserved " + rG.toFixed(1) + " GiB for claude-code-agent (id: " + id + ", TTL 10m).\n" +
        "Usable headroom for other agents is now " + fmtGiB(afterMem.headroom) + ".";
    } else if (clean.indexOf("doctor") === 0) {
      out = "oomtop 0.2.4 — doctor (interactive browser preview)\n" +
        "  ok   host.memory     true physical footprint / PSS / WorkingSetPrivateSize\n" +
        "  ok   host.gpu        Metal budget · NVIDIA NVML · Linux DRM · Windows DXGI 1.4\n" +
        "  ok   host.net        per-process listening ports & loopback client × server matrix\n" +
        "  ok   state.sqlite    lineage, personalization, reservations & 15m OOM flight recorder";
    } else {
      out = "Executed `oomtop " + clean + "` — try: `headroom --need 8G`, `clean --dry-run`, `why --last-oom`, `models --slim`, `startup`, `reserve --need 4G`, `doctor`, or `:theme ember`.";
    }

    state.cliOutput = { cmd: "oomtop " + clean, out: out, exitCode: exitCode };
    track("terminal_cli_run", {
      command: clean.slice(0, 80),
      subcommand: clean.split(/\s+/)[0] || "other",
      exit_code: exitCode,
      via: via || "input"
    });
    render();
  }

  function executeCleanChecked() {
    var cat = cleanCatalog();
    var checked = cat.filter(function (c) { return !!state.cleanChecked[c.id]; });
    if (!checked.length) {
      state.statusMsg = "Nothing checked — press 'a' to check all or click [ ] rows first.";
      state.confirmPending = null;
      render();
      return;
    }
    var ramF = 0, diskF = 0;
    checked.forEach(function (c) {
      if (c.kind === "ram") { state.removedIds[c.rawId] = true; ramF += c.recover; }
      else if (c.kind === "disk") { state.cleanedDiskIds[c.rawId] = true; diskF += c.recover; }
      else if (c.kind === "vm") { state.shrunkVmIds[c.rawId] = true; ramF += c.recover; }
      delete state.cleanChecked[c.id];
    });
    state.confirmPending = null;
    state.statusMsg = "Smart Clean complete: freed ≈" + fmtGiB(ramF) + " RAM + " + fmtGiB(diskF) + " Disk! Headroom is now " + fmtGiB(currentMemory().headroom) + ".";
    track("terminal_clean_action", {
      action: "clean_executed",
      checked_count: checked.length,
      freed_ram_mib: Math.round(ramF / MiB),
      freed_disk_mib: Math.round(diskF / MiB)
    });
    render();
  }

  function barChars(val, max, width, ch) {
    var filled = max > 0 ? Math.max(0, Math.min(width, Math.round((val / max) * width))) : 0;
    return new Array(filled + 1).join(ch) + new Array(width - filled + 1).join(" ");
  }

  function renderMeters(mem) {
    var vw = window.innerWidth || 1024;
    var compact = vw <= 640;
    var w = vw <= 380 ? 13 : vw <= 480 ? 17 : compact ? 22 : 34;
    var nApp = Math.round((mem.app / mem.total) * w);
    var nComp = Math.round((mem.compressed / mem.total) * w);
    var nWire = Math.round((mem.wired / mem.total) * w);
    var nCache = Math.max(0, Math.min(w - nApp - nComp - nWire, Math.round((mem.cached / mem.total) * w)));
    var nFree = Math.max(0, w - nApp - nComp - nWire - nCache);
    var memSegs =
      '<span class="g-app">' + new Array(nApp + 1).join("|") + "</span>" +
      '<span class="g-comp">' + new Array(nComp + 1).join("*") + "</span>" +
      '<span class="g-wired">' + new Array(nWire + 1).join("=") + "</span>" +
      '<span class="g-cache">' + new Array(nCache + 1).join(".") + "</span>" +
      "<span>" + new Array(nFree + 1).join(" ") + "</span>";
    var usedPct = Math.round(((mem.total - mem.available) / mem.total) * 100);
    var swBar = barChars(mem.swapUsed, Math.max(mem.swapTotal, 1), w, "|");
    var swPct = mem.swapTotal > 0 ? Math.round((mem.swapUsed / mem.swapTotal) * 100) : 0;

    var headline = mem.reclaimable > 0
      ? "Tight / idle bloat — " + fmtGiB(mem.headroom) + " headroom" + (mem.reserved > 0 ? " (" + fmtGiB(mem.reserved) + " reserved)" : "") + ". Idle daemons free ≈" + fmtGiB(mem.reclaimable) + ". [9 Clean]"
      : "All good — " + fmtGiB(mem.available) + " available (" + fmtGiB(mem.headroom) + " headroom" + (mem.reserved > 0 ? ", " + fmtGiB(mem.reserved) + " reserved" : "") + "). Idle bloat cleaned.";

    var coresHtml = compact
      ? '<div class="sim-cores-compact"><span>CPU[<b class="c-ok">||||      </b> 27%] 4P+6E</span><span>' + liveGroups().length + " groups · Load 1.42</span></div>"
      : '<div class="sim-cores">' +
          '<span>E0[<b class="c-ok">|||       </b> 18.2%]</span>' +
          '<span>E1[<b class="c-ok">||        </b> 12.4%]</span>' +
          '<span>P2[<b class="c-warn">||||||    </b> 54.1%]</span>' +
          '<span>P3[<b class="c-ok">|||       </b> 24.8%]</span>' +
        "</div>";

    return (
      '<div class="sim-meters mono">' +
        coresHtml +
        '<div class="sim-bars-row">' +
          '<div class="sim-bar-line">Mem[' + memSegs + '<span class="sim-mval">' + usedPct + '%</span>]</div>' +
          (compact ? "" : '<div class="sim-meta">Tasks: ' + liveGroups().length + ' groups · Load: 1.42 1.28 1.19</div>') +
        "</div>" +
        '<div class="sim-bars-row">' +
          '<div class="sim-bar-line">Swp[<span class="c-warn">' + swBar + '</span><span class="sim-mval">' + swPct + '%</span>]</div>' +
          '<div class="sim-meta">Headroom: <b class="c-acc">' + fmtGiB(mem.headroom) + '</b> · Reclaim: <b>≈' + fmtGiB(mem.reclaimable) + "</b></div>" +
        "</div>" +
        '<div class="sim-headline">' + esc(headline) + "</div>" +
      "</div>"
    );
  }

  function renderTabs(mem) {
    var cleanCount = cleanCatalog().length;
    return (
      '<div class="sim-tabbar mono" role="tablist" aria-label="oomtop views">' +
        '<span class="sim-brand">oomtop</span>' +
        VIEWS.map(function (v) {
          var on = state.view === v.id;
          var badge = "";
          if (v.id === "reclaim" && mem.reclaimable > 0) badge = ' <em class="tb-ok">' + fmtShort(mem.reclaimable) + "</em>";
          else if (v.id === "network") badge = ' <em class="tb-warn">▲2</em>';
          else if (v.id === "clean" && cleanCount > 0) badge = ' <em class="tb-acc">' + cleanCount + "</em>";
          return (
            '<button type="button" role="tab" aria-selected="' + (on ? "true" : "false") + '" class="sim-tab' + (on ? " on" : "") + '" data-view="' + v.id + '">' +
              (on ? "*" : "") + v.num + " " + v.short + badge +
            "</button>"
          );
        }).join("") +
        '<button type="button" class="sim-tab sim-sys-btn' + (state.hideSystem ? " on" : "") + '" data-act="toggle-system" title="Shortcut: .">' +
          (state.hideSystem ? ". show sys" : ". hide sys") +
        "</button>" +
      "</div>"
    );
  }

  function renderBody(mem) {
    if (state.view === "home" || state.view === "procs") {
      var vk = state.view === "procs" ? "procs" : "home";
      var rows = filteredGroups();
      if (state.selectedIdx >= rows.length) state.selectedIdx = Math.max(0, rows.length - 1);
      var sel = rows[state.selectedIdx];
      return (
        '<div class="sim-rule mono"><span>─ ' + (vk === "procs" ? "Processes" : "Ranked Groups") + " (" + rows.length + ') · tap header ▲/▼</span><span class="hide-xs">/ filter · : command · 9 clean</span></div>' +
        '<div class="sim-table-wrap">' +
          '<table class="sim-table mono">' +
            "<thead><tr>" +
              (vk === "procs" ? "<th>" + sortHeaderHtml("procs", "pid", "PID", true) + "</th>" : "") +
              "<th>" + sortHeaderHtml(vk, "name", "NAME", false) + "</th>" +
              '<th class="r">' + sortHeaderHtml(vk, "footprint", "MEM", true) + "</th>" +
              "<th>" + sortHeaderHtml(vk, "tag", "TAG", false) + "</th>" +
              "<th>" + sortHeaderHtml(vk, "kind", "KIND", false) + "</th>" +
              "<th>" + sortHeaderHtml(vk, "state", "STATE", false) + "</th>" +
              '<th class="r">' + sortHeaderHtml(vk, "cpu", "CPU", true) + "</th>" +
              '<th class="r">' + sortHeaderHtml(vk, "age", "AGE", true) + "</th>" +
              "<th>" + sortHeaderHtml(vk, "stale", "STALE", false) + "</th>" +
              "<th>" + sortHeaderHtml(vk, "rank", "BECAUSE", false) + "</th>" +
            "</tr></thead>" +
            "<tbody>" +
              rows.slice(0, 18).map(function (g, idx) {
                var isSel = idx === state.selectedIdx;
                var stTxt = g.orphan ? "▲ orphan" : (g.reclaimable ? "idle " + fmtAge(g.ageS) : "");
                var tagTxt = g.reclaimable ? "● reclaimable" : (g.kind === "system" ? "protected" : "");
                var staleTxt = g.stale >= 0.15 ? ("▒ " + g.stale.toFixed(2)) : "";
                return (
                  '<tr class="' + (isSel ? "sel" : "") + '" data-row-idx="' + idx + '">' +
                    (vk === "procs" ? '<td class="r muted">' + g.pid + "</td>" : "") +
                    '<td class="k-' + esc(kindAlias(g.kind)) + '">' + (isSel ? "▸ " : "  ") + esc(g.label) + "</td>" +
                    '<td class="r num">' + fmtShort(g.footprint) + "</td>" +
                    '<td class="' + (g.reclaimable ? "c-ok" : "muted") + '">' + esc(tagTxt || stTxt) + "</td>" +
                    '<td class="muted">' + esc(kindAlias(g.kind)) + "</td>" +
                    '<td class="' + (g.orphan ? "c-warn" : "muted") + '">' + esc(stTxt) + "</td>" +
                    '<td class="r num">' + g.cpu.toFixed(0) + "%</td>" +
                    '<td class="r muted">' + fmtAge(g.ageS) + "</td>" +
                    '<td class="muted">' + staleTxt + "</td>" +
                    '<td class="muted">' + esc(g.because ? "because: " + g.because : "") + "</td>" +
                  "</tr>"
                );
              }).join("") +
            "</tbody>" +
          "</table>" +
        "</div>" +
        (sel ? (
          '<div class="sim-details mono">' +
            "<div><b>" + esc(sel.label) + "</b> · kind <code>" + esc(kindAlias(sel.kind)) + "</code> · footprint <b>" + fmtGiB(sel.footprint) + "</b> · resident " + fmtGiB(sel.resident) + " · age " + fmtAge(sel.ageS) + "</div>" +
            '<div class="sim-detail-actions">' +
              (sel.reclaimable || sel.orphan
                ? '<button type="button" class="sim-act-btn" data-reclaim-one="' + esc(sel.id) + '">[x] stop &amp; reclaim ≈' + fmtShort(sel.gain || sel.footprint) + "</button>"
                : '<span class="muted">active / protected group (open 9 Clean for safe candidates)</span>') +
              '<button type="button" class="sim-act-btn" data-view="clean">[9] open Smart Clean</button>' +
              '<button type="button" class="sim-act-btn" data-view="tools">[0] open Tools Hub</button>' +
            "</div>" +
          "</div>"
        ) : "")
      );
    }

    if (state.view === "clean") {
      syncDefaultCleanChecks();
      var cat = cleanCatalog();
      var chk = cat.filter(function (c) { return !!state.cleanChecked[c.id]; });
      var chkRam = chk.filter(function (c) { return c.kind !== "disk"; }).reduce(function (s, c) { return s + c.recover; }, 0);
      var chkDisk = chk.filter(function (c) { return c.kind === "disk"; }).reduce(function (s, c) { return s + c.recover; }, 0);
      return (
        '<div class="sim-rule mono">' +
          "<span>─ Smart Clean (" + state.cleanScope + ") ─── interactive RAM, orphan, cache &amp; VM sweep</span>" +
          "<span>click [✓] · a all · c clean all · A scope</span>" +
        "</div>" +
        '<div class="sim-clean-bar mono">' +
          '<span>Checked: <b>' + chk.length + "</b> items · <b>≈" + fmtGiB(chkRam) + "</b> RAM + <b>" + fmtGiB(chkDisk) + "</b> Disk · Headroom: " + fmtGiB(mem.headroom) + " → <b class=\"c-ok\">" + fmtGiB(mem.headroom + chkRam) + "</b></span>" +
          '<div class="sim-clean-btns">' +
            '<button type="button" class="sim-act-btn" data-clean-act="cycle-all">[a] Safe / All / None</button>' +
            '<button type="button" class="sim-act-btn acc" data-clean-act="clean-all">[c] Clean All</button>' +
            '<button type="button" class="sim-act-btn" data-clean-act="toggle-scope">[A] Scope: ' + state.cleanScope + "</button>" +
            '<button type="button" class="sim-act-btn" data-clean-act="run-checked">[Enter] Clean Checked</button>' +
            ((Object.keys(state.removedIds).length || Object.keys(state.cleanedDiskIds).length || Object.keys(state.shrunkVmIds).length)
              ? '<button type="button" class="sim-act-btn" data-clean-act="reset">↺ Reset Demo</button>' : "") +
          "</div>" +
        "</div>" +
        (state.confirmPending ? (
          '<div class="sim-confirm mono">' +
            "<span>▲ Confirm Smart Clean: free ≈" + fmtGiB(chkRam) + " RAM + " + fmtGiB(chkDisk) + " Disk across " + chk.length + " checked item(s)?</span>" +
            '<div><button type="button" class="sim-act-btn acc" data-clean-act="confirm-yes">[y] Yes, clean now</button> <button type="button" class="sim-act-btn" data-clean-act="confirm-no">[n] Cancel</button></div>' +
          "</div>"
        ) : "") +
        (cat.length === 0 ? (
          '<div class="sim-empty mono">✓ Everything clean! Freed ≈' + fmtGiB(freedRamBytes()) + ' RAM in this session. Click "↺ Reset Demo" or press A for aggressive scope.</div>'
        ) : (
          '<div class="sim-table-wrap"><table class="sim-table mono">' +
            "<thead><tr>" +
              "<th>" + sortHeaderHtml("clean", "sel", "SEL", false) + "</th>" +
              "<th>" + sortHeaderHtml("clean", "target", "TARGET", false) + "</th>" +
              '<th class="r">' + sortHeaderHtml("clean", "recover", "RECOVER", true) + "</th>" +
              "<th>" + sortHeaderHtml("clean", "area", "AREA", false) + "</th>" +
              "<th>" + sortHeaderHtml("clean", "why", "WHY SAFE / DETAILS", false) + "</th>" +
            "</tr></thead>" +
            "<tbody>" +
              cat.map(function (c) {
                var on = !!state.cleanChecked[c.id];
                return (
                  '<tr class="' + (on ? "sel" : "") + '" data-clean-toggle="' + esc(c.id) + '">' +
                    '<td class="c-acc"><b>' + (on ? "[✓]" : "[ ]") + "</b></td>" +
                    "<td><b>" + esc(c.target) + "</b></td>" +
                    '<td class="r num c-ok">≈' + fmtShort(c.recover) + "</td>" +
                    '<td class="muted">' + esc(c.area) + "</td>" +
                    '<td class="muted">' + esc(c.why) + "</td>" +
                  "</tr>"
                );
              }).join("") +
            "</tbody></table></div>"
        ))
      );
    }

    if (state.view === "tools") {
      var tools = [
        { id: "startup", title: "Startup & Login Bloat Manager", badge: state.startup.filter(function (s) { return s.enabled; }).length + " enabled · 1 broken", desc: "macOS LaunchAgents/Daemons, Linux systemd/autostart & Windows Startup/Run correlated with live RAM." },
        { id: "slimmer", title: "Smart Model Slimmer & Fit Advisor", badge: "4 models · ≈56.6G cold/dup", desc: "Finds duplicate & ≥30d cold weights across HF/Ollama/LM Studio with context & Q4_K_M quantization advice." },
        { id: "vms_browsers", title: "VM Shrinker & Browser Sub-Roles", badge: "Colima 1.1G slack · Chrome ×41", desc: "Splits Chromium/Electron helpers into [GPU Process], [Extension Host], [Renderer] & shrinks idle VMs." },
        { id: "flight_recorder", title: "15m Post-Mortem OOM Flight Recorder", badge: "180 frames (<250 KiB)", desc: "Black-box ring buffer in state.db reconstructing spikes and [VANISHED] culprits before an OOM." },
        { id: "reservations", title: "Cross-Agent Memory Reservations", badge: state.reservations.length + " active lease(s)", desc: "Short-lived TTL RAM/VRAM leases subtracted from headroom & MCP can_fit so parallel agents don't collide." },
        { id: "guard", title: "Pressure Guard Watchdog", badge: state.guardOn ? "ON" : "OFF", desc: "Native desktop notifications when OOM ETA ≤ 3m + optional gentle API-only idle model unload." }
      ];
      var cur = state.activeTool || "startup";
      var detailHtml = "";
      if (cur === "startup") {
        detailHtml = '<div class="sim-tool-detail mono"><h4>Startup &amp; Login Items (click to toggle user items)</h4>' +
          state.startup.map(function (s, idx) {
            return '<div class="sim-tool-row"><span><button type="button" class="sim-act-btn" data-toggle-startup="' + idx + '">' + (s.enabled ? "[ON]" : "[OFF]") + "</button> <b>" + esc(s.label) + "</b> (" + s.kind + ")</span><span>" + fmtShort(s.liveBytes) + (s.broken ? ' · <b class="c-warn">▲ missing binary</b>' : " · duty " + s.duty + "%") + "</span></div>";
          }).join("") + "</div>";
      } else if (cur === "slimmer") {
        detailHtml = '<div class="sim-tool-detail mono"><h4>On-Disk Models &amp; Hardware Fit Advisor</h4>' +
          SYNTH_MODELS.map(function (m) {
            var badge = m.loaded ? '<b class="c-ok">[LOADED]</b>' : m.dup ? '<b class="c-warn">[DUP]</b>' : '<b class="c-acc">[COLD ' + m.coldDays + "d]</b>";
            return '<div class="sim-tool-row"><span>' + badge + " <b>" + esc(m.name) + "</b> (" + m.format + ")</span><span>" + fmtShort(m.size) + " · " + esc(m.fit) + "</span></div>";
          }).join("") + "</div>";
      } else if (cur === "vms_browsers") {
        detailHtml = '<div class="sim-tool-detail mono"><h4>Browser / Electron Helper Sub-Roles &amp; Idle VMs</h4>' +
          '<div class="sim-tool-row"><span><b>Google Chrome (41 helpers)</b> · 1.9 GiB</span><span>[Renderer ×28: 1.2G] [GPU Process: 410M] [Network: 140M]</span></div>' +
          '<div class="sim-tool-row"><span><b>Cursor / VS Code (14 helpers)</b> · 1.1 GiB</span><span>[Extension Host: 520M] [Language Server: 390M] [GPU: 190M]</span></div>' +
          SYNTH_SANDBOXES.filter(function (s) { return s.kind === "vm"; }).map(function (vm) {
            var shrunk = !!state.shrunkVmIds[vm.id];
            return '<div class="sim-tool-row"><span><b>' + esc(vm.label) + "</b> (" + vm.runtime + ")</span><span>" + (shrunk ? '<b class="c-ok">✓ stopped / reclaimed</b>' : ("host " + fmtShort(vm.host) + " · slack " + fmtShort(vm.slack) + (vm.idle ? ' <button type="button" class="sim-act-btn acc" data-shrink-vm="' + vm.id + '">Shrink / Stop VM</button>' : ""))) + "</span></div>";
          }).join("") + "</div>";
      } else if (cur === "flight_recorder") {
        detailHtml = '<div class="sim-tool-detail mono"><h4>15-Minute Post-Mortem Flight Recorder (<code>oomtop why --last-oom</code>)</h4>' +
          '<div class="sim-tool-row"><span>Lowest available RAM dip</span><span><b>310 MiB</b> (peak swap ' + fmtGiB(mem.swapUsed) + ")</span></div>" +
          '<div class="sim-tool-row"><span>1. <b>sd-server · qwen-image</b> <b class="c-warn">[VANISHED]</b></span><span>spiked +4.2 GiB → exited at dip</span></div>' +
          '<div class="sim-tool-row"><span>2. <b>KotlinCompileDaemon</b></span><span>held 3.4 GiB throughout window (0% CPU)</span></div>' +
          '<div class="sim-tool-row"><span>3. <b>GradleDaemon</b></span><span>held 3.1 GiB throughout window (0% CPU)</span></div></div>';
      } else if (cur === "reservations") {
        detailHtml = '<div class="sim-tool-detail mono"><h4>Cross-Agent Memory Leases (<code>oomtop reserve</code> / MCP <code>reserve_memory</code>)</h4>' +
          '<div class="sim-tool-row"><span>Usable headroom after leases: <b class="c-acc">' + fmtGiB(mem.headroom) + "</b></span>" +
          '<span><button type="button" class="sim-act-btn acc" data-resv-act="add">+ Lease 4.0 GiB (Claude Code)</button> ' +
          (state.reservations.length ? '<button type="button" class="sim-act-btn" data-resv-act="clear">Release All</button>' : "") + "</span></div>" +
          (state.reservations.length === 0
            ? '<div class="muted">No active leases. Click "+ Lease 4.0 GiB" to see live headroom &amp; `can_fit` deduct it immediately.</div>'
            : state.reservations.map(function (r) {
                return '<div class="sim-tool-row"><span><b>' + esc(r.id) + "</b> · owner <code>" + esc(r.owner) + "</code></span><span>" + fmtGiB(r.bytes) + " · TTL " + r.ttl + "</span></div>";
              }).join("")) + "</div>";
      } else {
        detailHtml = '<div class="sim-tool-detail mono"><h4>Pressure Guard Watchdog (<code>oomtop guard</code>)</h4>' +
          '<div class="sim-tool-row"><span>Desktop alert when OOM ETA ≤ 3m or Critical pressure</span><button type="button" class="sim-act-btn acc" data-guard-act="toggle">' + (state.guardOn ? "[ON] Enabled" : "[OFF] Disabled") + "</button></div>" +
          '<div class="sim-tool-row"><span>Gentle API-only idle model unload (Ollama / LM Studio; never kills PIDs)</span><button type="button" class="sim-act-btn" data-guard-act="auto">' + (state.guardAutoUnload ? "[ON] Auto-unload" : "[OFF] Manual") + "</button></div></div>";
      }
      return (
        '<div class="sim-rule mono"><span>─ 0 Tools Hub ─── invoke every command inside oomtop without subcommands</span><span>click a tool below</span></div>' +
        '<div class="sim-tools-grid mono">' +
          tools.map(function (t) {
            return (
              '<button type="button" class="sim-tool-card' + (cur === t.id ? " on" : "") + '" data-open-tool="' + t.id + '">' +
                '<div class="stc-top"><b>' + esc(t.title) + '</b><span class="c-acc">' + esc(t.badge) + "</span></div>" +
                "<p>" + esc(t.desc) + "</p>" +
              "</button>"
            );
          }).join("") +
        "</div>" +
        detailHtml
      );
    }

    if (state.view === "models") {
      var ms = SYNTH_MODELS.slice();
      var mst = state.sorts.models;
      ms.sort(function (a, b) {
        if (mst.col === "name") return cmpTyped(a.name, b.name, mst.asc, true);
        if (mst.col === "server") return cmpTyped(a.server, b.server, mst.asc, true);
        if (mst.col === "format") return cmpTyped(a.format, b.format, mst.asc, true);
        return cmpTyped(a.size, b.size, mst.asc, false);
      });
      return (
        '<div class="sim-rule mono"><span>─ 3 Models (live servers &amp; on-disk weights)</span><span>click headers to sort ▲/▼</span></div>' +
        '<div class="sim-table-wrap"><table class="sim-table mono"><thead><tr>' +
          "<th>" + sortHeaderHtml("models", "server", "SOURCE", false) + "</th>" +
          "<th>" + sortHeaderHtml("models", "name", "MODEL", false) + "</th>" +
          "<th>" + sortHeaderHtml("models", "format", "FORMAT", false) + "</th>" +
          '<th class="r">' + sortHeaderHtml("models", "size", "MEM / SIZE", true) + "</th>" +
          "<th>FIT &amp; SLIMMER ADVICE</th>" +
        "</tr></thead><tbody>" +
          ms.map(function (m) {
            return "<tr><td class=\"muted\">" + esc(m.server) + "</td><td><b>" + esc(m.name) + "</b></td><td class=\"muted\">" + esc(m.format) + '</td><td class="r num">' + fmtShort(m.size) + '</td><td class="' + (m.dup ? "c-warn" : "muted") + '">' + esc(m.state + " · " + m.fit) + "</td></tr>";
          }).join("") +
        "</tbody></table></div>"
      );
    }

    if (state.view === "sandboxes") {
      var sbs = SYNTH_SANDBOXES.slice();
      var sst = state.sorts.sandboxes;
      sbs.sort(function (a, b) {
        if (sst.col === "label") return cmpTyped(a.label, b.label, sst.asc, true);
        if (sst.col === "kind") return cmpTyped(a.kind, b.kind, sst.asc, true);
        return cmpTyped(a.host, b.host, sst.asc, false);
      });
      return (
        '<div class="sim-rule mono"><span>─ 4 Sandboxes (VMs, containers &amp; VM slack)</span><span>click headers to sort ▲/▼</span></div>' +
        '<div class="sim-table-wrap"><table class="sim-table mono"><thead><tr>' +
          "<th>" + sortHeaderHtml("sandboxes", "label", "LABEL", false) + "</th>" +
          "<th>" + sortHeaderHtml("sandboxes", "kind", "KIND", false) + "</th>" +
          "<th>RUNTIME</th>" +
          '<th class="r">' + sortHeaderHtml("sandboxes", "host", "HOST RAM", true) + "</th>" +
          '<th class="r">CONFIGURED</th>' +
          "<th>STARTED BY / SLACK</th>" +
        "</tr></thead><tbody>" +
          sbs.map(function (s) {
            var shrunk = !!state.shrunkVmIds[s.id];
            return "<tr><td><b>" + esc(s.label) + "</b></td><td class=\"muted\">" + esc(s.kind) + "</td><td class=\"muted\">" + esc(s.runtime) + '</td><td class="r num">' + (shrunk ? "0B" : fmtShort(s.host)) + '</td><td class="r muted">' + fmtShort(s.guest) + '</td><td class="muted">' + esc(s.startedBy) + (s.slack && !shrunk ? " · slack ≈" + fmtShort(s.slack) : "") + "</td></tr>";
          }).join("") +
        "</tbody></table></div>"
      );
    }

    if (state.view === "reclaim") {
      var cands = liveGroups().filter(function (g) { return g.reclaimable || g.orphan; });
      return (
        '<div class="sim-rule mono"><span>─ 5 Reclaim ─── idle daemons &amp; orphans, largest RAM gain first</span><span>always confirms</span></div>' +
        (cands.length === 0
          ? '<div class="sim-empty mono">✓ No idle reclaim candidates remain (' + fmtGiB(freedRamBytes()) + " already reclaimed).</div>"
          : '<div class="sim-table-wrap"><table class="sim-table mono"><thead><tr><th>TARGET</th><th>KIND</th><th class="r">EST. RAM GAIN</th><th>PLANNED ACTION</th><th></th></tr></thead><tbody>' +
            cands.map(function (g) {
              return "<tr><td><b>" + esc(g.label) + "</b></td><td class=\"muted\">" + esc(kindAlias(g.kind)) + '</td><td class="r c-ok"><b>≈' + fmtShort(g.gain || g.footprint) + '</b></td><td class="muted">SIGTERM pid ' + g.pid + '</td><td class="r"><button type="button" class="sim-act-btn acc" data-reclaim-one="' + esc(g.id) + '">Reclaim</button></td></tr>';
            }).join("") +
          "</tbody></table></div>")
      );
    }

    if (state.view === "network") {
      var ps = SYNTH_PORTS.slice();
      var nst = state.sorts.network;
      ps.sort(function (a, b) {
        if (nst.col === "port") return cmpTyped(a.port, b.port, nst.asc, false);
        if (nst.col === "owner") return cmpTyped(a.owner, b.owner, nst.asc, true);
        if (nst.col === "clients") return cmpTyped(a.clients, b.clients, nst.asc, false);
        if (nst.col === "role") return cmpTyped(a.role, b.role, nst.asc, true);
        return cmpTyped(a.exposed ? 1 : 0, b.exposed ? 1 : 0, nst.asc, false);
      });
      return (
        '<div class="sim-rule mono"><span>─ 8 Network ─── ▲ 2 servers reachable from your network (bind 127.0.0.1 to restrict)</span><span>click headers to sort ▲/▼</span></div>' +
        '<div class="sim-table-wrap"><table class="sim-table mono"><thead><tr>' +
          '<th class="r">' + sortHeaderHtml("network", "port", "PORT", true) + "</th>" +
          "<th>" + sortHeaderHtml("network", "owner", "OWNER", false) + "</th>" +
          "<th>" + sortHeaderHtml("network", "exposed", "SCOPE", false) + "</th>" +
          '<th class="r">' + sortHeaderHtml("network", "clients", "CLIENTS", true) + "</th>" +
          "<th>" + sortHeaderHtml("network", "role", "ROLE", false) + "</th>" +
        "</tr></thead><tbody>" +
          ps.map(function (p) {
            return '<tr><td class="r num">' + p.port + "</td><td><b>" + esc(p.owner) + '</b></td><td class="' + (p.exposed ? "c-warn" : "muted") + '">' + esc(p.scope) + '</td><td class="r num">' + p.clients + '</td><td class="muted">' + esc(p.role) + "</td></tr>";
          }).join("") +
        "</tbody></table></div>"
      );
    }

    if (state.view === "map") {
      var topG = liveGroups().filter(function (g) { return !state.hideSystem || g.kind !== "system"; }).slice(0, 10);
      var sumFp = topG.reduce(function (s, g) { return s + g.footprint; }, 0) || 1;
      return (
        '<div class="sim-rule mono"><span>─ 7 Map ─── area = true memory footprint · accent = reclaimable</span><span>click a tile to inspect</span></div>' +
        '<div class="sim-treemap mono">' +
          topG.map(function (g) {
            var pct = Math.max(8, Math.round((g.footprint / sumFp) * 100));
            return (
              '<button type="button" class="sim-tile' + (g.reclaimable ? " rec" : "") + '" style="flex: ' + pct + ' 1 ' + Math.max(130, pct * 3) + 'px" data-map-pick="' + esc(g.label) + '">' +
                "<b>" + esc(g.label) + "</b>" +
                "<span>" + fmtGiB(g.footprint) + (g.reclaimable ? " · ● reclaimable" : "") + "</span>" +
                "<small>" + esc(kindAlias(g.kind)) + " · age " + fmtAge(g.ageS) + "</small>" +
              "</button>"
            );
          }).join("") +
        "</div>"
      );
    }

    // 6 Timeline
    return (
      '<div class="sim-rule mono"><span>─ 6 Timeline (last 10m strata &amp; markers)</span><span>swap trend + forecast</span></div>' +
      '<div class="sim-tool-detail mono">' +
        '<div class="sim-tool-row"><span><b>Now</b> · Headroom ' + fmtGiB(mem.headroom) + '</span><span class="c-ok">forecast stable</span></div>' +
        '<div class="sim-tool-row"><span><b>-3m</b> · KotlinCompileDaemon went idle (3.4 GiB)</span><span class="c-acc">marked ● reclaimable</span></div>' +
        '<div class="sim-tool-row"><span><b>-6m</b> · GradleDaemon finished build, stayed resident (3.1 GiB)</span><span class="c-acc">marked ● reclaimable</span></div>' +
        '<div class="sim-tool-row"><span><b>-9m</b> · 3 Claude Code + Codex agent sessions active</span><span class="muted">attributed by session markers</span></div>' +
      "</div>"
    );
  }

  function render() {
    var mem = currentMemory();
    var accent = THEMES[state.theme] || "#ffb547";
    rootEl.style.setProperty("--sim-acc", accent);

    var presets = [
      { label: "9 Clean", view: "clean" },
      { label: "0 Tools", view: "tools" },
      { label: "headroom --need 8G", cmd: "oomtop headroom --need 8G" },
      { label: "headroom --need 13G", cmd: "oomtop headroom --need 13G" },
      { label: "why --last-oom", cmd: "oomtop why --last-oom" },
      { label: "models --slim", cmd: "oomtop models --slim" },
      { label: "startup", cmd: "oomtop startup" },
      { label: "reserve --need 4G", cmd: "oomtop reserve --need 4G" },
      { label: "theme: mint", cmd: ":theme mint" },
      { label: "theme: coral", cmd: ":theme coral" },
      { label: "theme: terminal", cmd: ":theme terminal" }
    ];

    rootEl.innerHTML =
      '<div class="sim-shell">' +
        '<div class="sim-topbar">' +
          '<button type="button" class="sim-back" data-act="exit-terminal">← Overview</button>' +
          '<div class="sim-title mono"><b>oomtop</b> <span class="sim-title-sub">· Live Terminal</span> <span class="sim-pill">zero-install preview</span></div>' +
          '<div class="sim-top-right">' +
            '<code class="sim-install-mini">brew install iprajax/oomtop/oomtop</code>' +
            '<button type="button" class="copy" data-copy="brew install iprajax/oomtop/oomtop" data-copy-section="terminal">Copy</button>' +
          "</div>" +
        "</div>" +
        '<div class="sim-win">' +
          renderMeters(mem) +
          renderTabs(mem) +
          '<div class="sim-body">' + renderBody(mem) + "</div>" +
          (state.cliOutput ? (
            '<div class="sim-cli-out mono">' +
              '<div class="sco-head"><span><b class="c-acc">$ ' + esc(state.cliOutput.cmd) + "</b> (exit " + state.cliOutput.exitCode + ')</span><button type="button" class="sim-act-btn" data-act="close-cli">× close</button></div>' +
              "<pre>" + esc(state.cliOutput.out) + "</pre>" +
            "</div>"
          ) : "") +
          '<div class="sim-cmdbar mono">' +
            '<form id="sim-form" class="sim-form">' +
              '<span class="c-acc">$</span>' +
              '<input id="sim-input" type="text" autocomplete="off" spellcheck="false" placeholder="Command (headroom --need 8G) or /filter…" value="' + esc(state.inputText) + '">' +
              (state.filter ? '<button type="button" class="sim-act-btn" data-act="clear-filter">filter: ' + esc(state.filter) + " ×</button>" : "") +
              '<button type="submit" class="sim-act-btn acc">Run</button>' +
            "</form>" +
            '<div class="sim-chips">' +
              presets.map(function (p) {
                return p.view
                  ? '<button type="button" class="sim-chip" data-view="' + p.view + '">' + esc(p.label) + "</button>"
                  : '<button type="button" class="sim-chip" data-run-cmd="' + esc(p.cmd) + '">' + esc(p.label) + "</button>";
              }).join("") +
            "</div>" +
            '<div class="sim-status">' + esc(state.statusMsg) + "</div>" +
          "</div>" +
        "</div>" +
      "</div>";

    var activeTab = rootEl.querySelector(".sim-tabbar .sim-tab.on");
    if (activeTab) {
      var bar = activeTab.parentElement;
      if (bar && bar.scrollWidth > bar.clientWidth) {
        var targetLeft = activeTab.offsetLeft - (bar.clientWidth / 2) + (activeTab.offsetWidth / 2);
        bar.scrollLeft = Math.max(0, targetLeft);
      }
    }
  }

  var resizeT = 0;
  window.addEventListener("resize", function () {
    if (!document.body.classList.contains("mode-terminal")) return;
    clearTimeout(resizeT);
    resizeT = setTimeout(render, 140);
  });

  rootEl.addEventListener("click", function (e) {
    var t = e.target;
    if (!t || !t.closest) return;

    var exitBtn = t.closest('[data-act="exit-terminal"]');
    if (exitBtn) {
      if (window.oomtop && window.oomtop.setMode) window.oomtop.setMode("landing", "back_btn");
      return;
    }
    if (t.closest('[data-act="close-cli"]')) { state.cliOutput = null; render(); return; }
    if (t.closest('[data-act="clear-filter"]')) { state.filter = ""; render(); return; }
    if (t.closest('[data-act="toggle-system"]')) {
      state.hideSystem = !state.hideSystem;
      state.statusMsg = state.hideSystem ? "Hidden system groups (. brings them back)" : "Showing system groups";
      track("terminal_filter_change", { query: state.hideSystem ? "-kind:system" : "all", matches_count: filteredGroups().length, view_name: state.view });
      render();
      return;
    }

    var sortBtn = t.closest("[data-sort-col]");
    if (sortBtn) {
      clickSort(sortBtn.getAttribute("data-sort-view"), sortBtn.getAttribute("data-sort-col"));
      return;
    }

    var viewBtn = t.closest("[data-view]");
    if (viewBtn) {
      var nextV = viewBtn.getAttribute("data-view");
      state.view = nextV;
      state.selectedIdx = 0;
      state.confirmPending = null;
      track("terminal_view_switch", { view_name: nextV, via: "tab_click" });
      render();
      return;
    }

    var rowTr = t.closest("[data-row-idx]");
    if (rowTr) {
      state.selectedIdx = parseInt(rowTr.getAttribute("data-row-idx"), 10) || 0;
      var g = filteredGroups()[state.selectedIdx];
      if (g) track("terminal_row_inspect", { view_name: state.view, label: g.label, kind: g.kind, footprint_mib: Math.round(g.footprint / MiB) });
      render();
      return;
    }

    var recOne = t.closest("[data-reclaim-one]");
    if (recOne) {
      var gid = recOne.getAttribute("data-reclaim-one");
      var grp = state.groups.find(function (x) { return x.id === gid; });
      if (grp) {
        state.removedIds[gid] = true;
        state.statusMsg = "Stopped " + grp.label + " — reclaimed ≈" + fmtGiB(grp.gain || grp.footprint) + " RAM!";
        track("terminal_clean_action", { action: "reclaim_single", checked_count: 1, freed_ram_mib: Math.round((grp.gain || grp.footprint) / MiB), freed_disk_mib: 0 });
      }
      render();
      return;
    }

    var cleanTog = t.closest("[data-clean-toggle]");
    if (cleanTog) {
      var cid = cleanTog.getAttribute("data-clean-toggle");
      state.cleanChecked[cid] = !state.cleanChecked[cid];
      track("terminal_clean_action", { action: "toggle_item", item_id: cid, checked: !!state.cleanChecked[cid] });
      render();
      return;
    }

    var cleanAct = t.closest("[data-clean-act]");
    if (cleanAct) {
      var act = cleanAct.getAttribute("data-clean-act");
      var cat = cleanCatalog();
      if (act === "cycle-all") {
        var allSafe = cat.filter(function (c) { return c.safe; }).every(function (c) { return !!state.cleanChecked[c.id]; });
        var allChk = cat.every(function (c) { return !!state.cleanChecked[c.id]; });
        if (allChk) {
          state.cleanChecked = {};
          state.statusMsg = "Unchecked all items";
        } else if (!allSafe) {
          cat.forEach(function (c) { if (c.safe) state.cleanChecked[c.id] = true; });
          state.statusMsg = "Checked all safe RAM & Disk items (press [a] again to include idle VMs)";
        } else {
          cat.forEach(function (c) { state.cleanChecked[c.id] = true; });
          state.statusMsg = "Checked all items (including idle VMs)";
        }
        track("terminal_clean_action", { action: "cycle_all" });
      } else if (act === "clean-all") {
        cat.forEach(function (c) { state.cleanChecked[c.id] = true; });
        state.confirmPending = true;
        track("terminal_clean_action", { action: "clean_confirm_open", checked_count: cat.length });
      } else if (act === "run-checked") {
        state.confirmPending = true;
        track("terminal_clean_action", { action: "clean_confirm_open" });
      } else if (act === "confirm-yes") {
        executeCleanChecked();
        return;
      } else if (act === "confirm-no") {
        state.confirmPending = null;
        state.statusMsg = "Cancelled — nothing was stopped or deleted.";
      } else if (act === "toggle-scope") {
        state.cleanScope = state.cleanScope === "safe" ? "aggressive" : "safe";
        state.statusMsg = "Smart Clean scope: " + state.cleanScope;
        track("terminal_clean_action", { action: "scope_toggle", scope: state.cleanScope });
      } else if (act === "reset") {
        state.removedIds = {};
        state.cleanedDiskIds = {};
        state.shrunkVmIds = {};
        state.cleanChecked = {};
        state.confirmPending = null;
        state.statusMsg = "Demo snapshot restored.";
        track("terminal_clean_action", { action: "reset_demo" });
      }
      render();
      return;
    }

    var toolCard = t.closest("[data-open-tool]");
    if (toolCard) {
      state.activeTool = toolCard.getAttribute("data-open-tool");
      track("terminal_tool_interact", { tool_id: state.activeTool, action: "open" });
      render();
      return;
    }

    var stBtn = t.closest("[data-toggle-startup]");
    if (stBtn) {
      var sIdx = parseInt(stBtn.getAttribute("data-toggle-startup"), 10) || 0;
      if (state.startup[sIdx]) {
        state.startup[sIdx].enabled = !state.startup[sIdx].enabled;
        state.statusMsg = (state.startup[sIdx].enabled ? "Enabled " : "Disabled ") + state.startup[sIdx].label;
        track("terminal_tool_interact", { tool_id: "startup", action: "toggle_item", item: state.startup[sIdx].label });
      }
      render();
      return;
    }

    var vmBtn = t.closest("[data-shrink-vm]");
    if (vmBtn) {
      var vid = vmBtn.getAttribute("data-shrink-vm");
      state.shrunkVmIds[vid] = true;
      state.statusMsg = "Stopped idle VM — host RAM reclaimed!";
      track("terminal_tool_interact", { tool_id: "vms_browsers", action: "shrink_vm", vm_id: vid });
      render();
      return;
    }

    var resvBtn = t.closest("[data-resv-act]");
    if (resvBtn) {
      if (resvBtn.getAttribute("data-resv-act") === "add") {
        state.reservations.push({ id: "lease-" + (state.reservations.length + 1), owner: "claude-code", bytes: 4 * GiB, ttl: "10m" });
        state.statusMsg = "Reserved 4.0 GiB lease — usable headroom updated live.";
        track("terminal_tool_interact", { tool_id: "reservations", action: "add_lease" });
      } else {
        state.reservations = [];
        state.statusMsg = "Released all cross-agent memory reservations.";
        track("terminal_tool_interact", { tool_id: "reservations", action: "release_all" });
      }
      render();
      return;
    }

    var guardBtn = t.closest("[data-guard-act]");
    if (guardBtn) {
      if (guardBtn.getAttribute("data-guard-act") === "toggle") state.guardOn = !state.guardOn;
      else state.guardAutoUnload = !state.guardAutoUnload;
      track("terminal_tool_interact", { tool_id: "guard", action: "toggle", enabled: state.guardOn, auto_unload: state.guardAutoUnload });
      render();
      return;
    }

    var mapTile = t.closest("[data-map-pick]");
    if (mapTile) {
      state.filter = mapTile.getAttribute("data-map-pick");
      state.view = "home";
      track("terminal_view_switch", { view_name: "home", via: "treemap_tile" });
      render();
      return;
    }

    var cmdChip = t.closest("[data-run-cmd]");
    if (cmdChip) {
      runCliCommand(cmdChip.getAttribute("data-run-cmd"), "preset_chip");
      return;
    }
  });

  rootEl.addEventListener("submit", function (e) {
    if (e.target && e.target.id === "sim-form") {
      e.preventDefault();
      var inp = document.getElementById("sim-input");
      var val = inp ? inp.value.trim() : "";
      state.inputText = "";
      if (!val) return;
      if (val.charAt(0) === "/") {
        state.filter = val.slice(1).trim();
        if (state.view !== "home" && state.view !== "procs") state.view = "home";
        state.statusMsg = state.filter ? ("Filter active: " + state.filter) : "Filter cleared";
        track("terminal_filter_change", { query: state.filter, matches_count: filteredGroups().length, view_name: state.view });
        render();
      } else {
        runCliCommand(val, "input");
      }
    }
  });

  document.addEventListener("keydown", function (e) {
    if (!document.body.classList.contains("mode-terminal")) return;
    if (document.activeElement && document.activeElement.tagName === "INPUT") {
      if (e.key === "Escape") document.activeElement.blur();
      return;
    }
    if (state.confirmPending && (e.key === "y" || e.key === "Y")) { e.preventDefault(); executeCleanChecked(); return; }
    if (state.confirmPending && (e.key === "n" || e.key === "N" || e.key === "Escape")) { e.preventDefault(); state.confirmPending = null; render(); return; }

    var vMatch = VIEWS.find(function (v) { return v.num === e.key; });
    if (vMatch && !e.metaKey && !e.ctrlKey && !e.altKey) {
      e.preventDefault();
      state.view = vMatch.id;
      state.selectedIdx = 0;
      track("terminal_view_switch", { view_name: vMatch.id, via: "kbd" });
      render();
      return;
    }
    if (e.key === "." && !e.metaKey && !e.ctrlKey) {
      e.preventDefault();
      state.hideSystem = !state.hideSystem;
      render();
      return;
    }
    if ((e.key === "/" || e.key === ":") && !e.metaKey && !e.ctrlKey) {
      e.preventDefault();
      var inp = document.getElementById("sim-input");
      if (inp) { inp.value = e.key === "/" ? "/" : ":"; inp.focus(); }
      return;
    }
    if (state.view === "clean" && (e.key === "c" || e.key === "a" || e.key === "A")) {
      e.preventDefault();
      var mapAct = { c: "clean-all", a: "cycle-all", A: "toggle-scope" }[e.key];
      var btn = rootEl.querySelector('[data-clean-act="' + mapAct + '"]');
      if (btn) btn.click();
      return;
    }
    if (e.key === "ArrowDown" || e.key === "j") {
      e.preventDefault();
      state.selectedIdx = Math.min(17, state.selectedIdx + 1);
      render();
    } else if (e.key === "ArrowUp" || e.key === "k") {
      e.preventDefault();
      state.selectedIdx = Math.max(0, state.selectedIdx - 1);
      render();
    } else if (e.key === "Escape") {
      if (state.cliOutput) { state.cliOutput = null; render(); }
      else if (state.filter) { state.filter = ""; render(); }
      else if (window.oomtop && window.oomtop.setMode) window.oomtop.setMode("landing", "esc");
    }
  });

  function initWithData(d) {
    state.raw = d;
    state.groups = enrichGroups(d.groups || [], (d.memory && d.memory.total) || 16 * GiB);
    syncDefaultCleanChecks();
    render();
  }

  if (window.__OOMTOP_SNAPSHOT__) {
    initWithData(window.__OOMTOP_SNAPSHOT__);
  } else if (window.oomtop && window.oomtop.snapshot) {
    window.oomtop.snapshot.then(initWithData).catch(function () { render(); });
  } else {
    fetch("data/snapshot.json").then(function (r) { return r.json(); }).then(initWithData).catch(function () { render(); });
  }

  window.oomtopTerminal = {
    openWith: function (opts) {
      if (opts && opts.view) state.view = opts.view;
      if (opts && opts.tool) { state.view = "tools"; state.activeTool = opts.tool; }
      if (opts && opts.cmd) runCliCommand(opts.cmd, "deep_link");
      else render();
    }
  };
})();
