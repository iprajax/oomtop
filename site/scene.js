/* oomtop site: the 3D "machine". A 24 GB tank built from data/snapshot.json (the recorded M5 Air).
   Scroll steps: 0 by memory class · 1 by owner · 2 what could be reclaimed · 3 will a model fit.
   three.js is loaded lazily from ./vendor (no CDN) and the scene renders only while something moves. */

const GiB = 1073741824;
const sec = document.getElementById("machine");
const stage = document.getElementById("stage");
const params = new URLSearchParams(location.search);
const reduce = window.matchMedia("(prefers-reduced-motion: reduce)");

if (sec && stage && window.oomtop) boot();

function webglOk() {
  try {
    const c = document.createElement("canvas");
    return !!(c.getContext("webgl2") || c.getContext("webgl"));
  } catch (e) { return false; }
}

async function boot() {
  if (!webglOk()) { sec.classList.add("no3d"); return; }
  // wait until the section is within one viewport of the screen
  await new Promise((res) => {
    if (!("IntersectionObserver" in window) || params.has("step") || params.has("og")) return res();
    const io = new IntersectionObserver((es) => {
      if (es.some((e) => e.isIntersecting)) { io.disconnect(); res(); }
    }, { rootMargin: "100% 0px" });
    io.observe(sec);
  });
  let THREE, d;
  try {
    [THREE, d] = await Promise.all([import("./vendor/three.module.min.js"), window.oomtop.snapshot]);
    start(THREE, d);
  } catch (e) {
    console.warn("oomtop: 3D scene unavailable", e);
    sec.classList.add("no3d");
  }
}

function start(THREE, d) {
  const fmt = window.oomtop.fmt;
  const U = 0.25;            // world units per GiB (the tank is 6 units tall for 24 GiB)
  const W = 3.2;             // tank floor edge
  const m = d.memory, T = m.total / GiB;
  const rec = d.headroom.reclaim.slice().sort((a, b) => b.gain - a.gain);
  const gainSum = rec.reduce((s, r) => s + r.gain, 0) / GiB;
  const avail = m.available / GiB, head = d.headroom.bytes / GiB, margin = Math.max(0, avail - head);
  const wired = m.wired / GiB, app = m.app / GiB, comp = m.compressed / GiB;
  const other = Math.max(0, T - avail - wired - app - comp);
  const appRest = Math.max(0, app - gainSum);

  /* ── page numbers that come from the recording ── */
  const facts = {
    total: Math.round(T) + " GB", groups: String(d.groups.length), reclaim: "≈" + fmt(gainSum * GiB),
    headroom: fmt(d.headroom.bytes), available: fmt(m.available), margin: fmt(margin * GiB),
    daemons: rec.map((r) => r.label).join(" and "), ndaemons: String(rec.length)
  };
  sec.querySelectorAll("[data-m]").forEach((el) => { if (facts[el.dataset.m] != null) el.textContent = facts[el.dataset.m]; });

  /* ── renderer ── */
  const renderer = new THREE.WebGLRenderer({ antialias: true, alpha: true, powerPreference: "low-power" });
  renderer.setClearColor(0x000000, 0);
  const canvas = renderer.domElement;
  canvas.setAttribute("aria-hidden", "true");
  stage.prepend(canvas);
  const scene = new THREE.Scene();
  const camera = new THREE.PerspectiveCamera(30, 1, 0.1, 100);
  const rig = new THREE.Group();   // everything; shifted left to leave room for labels
  scene.add(rig);
  const hemi = new THREE.HemisphereLight(0xffffff, 0x444444, 1.15);
  const sun = new THREE.DirectionalLight(0xffffff, 1.6);
  sun.position.set(4, 9, 6);
  scene.add(hemi, sun);

  /* ── theme colors (re-read on toggle) ── */
  const C = {};
  function readTheme() {
    const cs = getComputedStyle(document.documentElement);
    const v = (n) => new THREE.Color(cs.getPropertyValue(n).trim() || "#888");
    C.text = v("--text"); C.muted = v("--muted"); C.faint = v("--faint"); C.accent = v("--accent");
    C.bg = v("--bg"); C.surface = v("--surface-2");
    C.comp = C.accent.clone().lerp(C.muted, 0.55);
    C.apps = C.text.clone().lerp(C.muted, 0.35);
    C.dark = C.faint.clone().lerp(C.bg, 0.45);
  }
  readTheme();

  /* ── boxes that tween toward a target ── */
  const unit = new THREE.BoxGeometry(1, 1, 1);
  const unitEdges = new THREE.EdgesGeometry(unit);
  const objs = [];
  function box(info, edgeOpacity) {
    const mat = new THREE.MeshStandardMaterial({ roughness: 0.78, metalness: 0, transparent: true });
    const mesh = new THREE.Mesh(unit, mat);
    const lmat = new THREE.LineBasicMaterial({ transparent: true });
    const edges = new THREE.LineSegments(unitEdges, lmat);
    mesh.add(edges);
    mesh.userData.info = info || null;
    rig.add(mesh);
    const o = {
      mesh, mat, lmat, eo: edgeOpacity == null ? 0.35 : edgeOpacity,
      cur: { x: 0, y: 0, z: 0, sx: 0.001, sy: 0.001, sz: 0.001, o: 0 },
      tgt: { x: 0, y: 0, z: 0, sx: 0.001, sy: 0.001, sz: 0.001, o: 0 },
      col: new THREE.Color(), tcol: new THREE.Color(), ecol: new THREE.Color(), tecol: new THREE.Color(), wire: false
    };
    objs.push(o);
    return o;
  }
  function place(o, y0, h, opts) {
    opts = opts || {};
    const w = opts.w == null ? W : opts.w;
    o.tgt.x = opts.x || 0; o.tgt.z = opts.z || 0;
    o.tgt.y = y0 + h / 2; o.tgt.sx = w; o.tgt.sz = opts.d == null ? w : opts.d; o.tgt.sy = Math.max(0.001, h);
    o.tgt.o = h <= 0.0011 ? 0 : (opts.o == null ? 1 : opts.o);
    o.tcol.copy(opts.color || C.muted);
    o.tecol.copy(opts.edge || C.bg);
    o.wire = !!opts.wire;
  }
  function hide(o) { o.tgt.o = 0; o.tgt.sy = 0.001; }

  /* tank layers, bottom to top */
  const layers = [
    { id: "wired", name: "wired", v: wired, what: "Kernel memory that can't be paged out." },
    { id: "apps", name: "apps", v: appRest, what: "Process memory: footprint on macOS, PSS on Linux." }
  ];
  rec.slice().reverse().forEach((r) => layers.push({ id: "rec:" + r.label, name: r.label, v: r.gain / GiB, rec: true, what: "Build daemon. Stopping it frees about this much." }));
  layers.push({ id: "comp", name: "compressed", v: comp, what: "Pages the compressor is holding in RAM." });
  if (other > 0.05) layers.push({ id: "other", name: "other", v: other, what: "Speculative and unaccounted pages." });
  layers.forEach((l) => { l.o = box({ title: l.name, value: fmt(l.v * GiB), note: l.what }); });
  const cache = box({ title: "cache + free", value: fmt(m.available), note: "What the OS can hand out now." }, 0.2);
  const marginBox = box({ title: "safety margin", value: fmt(margin * GiB), note: "Kept free: max(1.5 GiB, 8 % of RAM)." }, 0.9);
  const model = box({ title: "your model", value: "", note: "" }, 0.9);
  const short = box({ title: "shortfall", value: "", note: "Doesn't fit, even after reclaim." }, 1);
  const floor = box(null, 0.25);

  /* owners skyline */
  const kinds = { build_daemon: "build daemon", agent_session: "agent session", app: "app", system: "system", model_server: "model server", sandbox: "sandbox", other: "other" };
  const top = d.groups.slice(0, 14).map((g) => ({ label: g.label, kind: g.kind, v: g.footprint / GiB, rec: !!g.reclaimable, gain: g.gain }));
  const rest = d.groups.slice(14);
  const sum = (a, k) => a.filter((g) => k(g)).reduce((s, g) => s + g.footprint, 0) / GiB;
  const nSys = rest.filter((g) => g.kind === "system").length, nOth = rest.length - nSys;
  if (nOth) top.push({ label: nOth + " more apps", kind: "app", v: sum(rest, (g) => g.kind !== "system"), agg: true });
  if (nSys) top.push({ label: nSys + " system groups", kind: "system", v: sum(rest, (g) => g.kind === "system"), agg: true });
  const cols = 4, cell = W / cols, BAR = 1.3;
  const bars = top.map((g, i) => {
    const o = box({ title: g.label, value: fmt(g.v * GiB), note: (kinds[g.kind] || g.kind) + (g.rec ? " · reclaimable ≈" + fmt(g.gain) : "") + " · footprint incl. compressed and swap" });
    o.g = g; o.gx = (i % cols - (cols - 1) / 2) * cell; o.gz = (Math.floor(i / cols) - 1.5) * cell;
    return o;
  });

  /* tank frame + ticks every 4 GiB */
  const frameMat = new THREE.LineBasicMaterial({ transparent: true });
  const frame = new THREE.LineSegments(new THREE.EdgesGeometry(new THREE.BoxGeometry(W, T * U, W)), frameMat);
  frame.position.y = T * U / 2;
  rig.add(frame);
  const tickPts = [];
  for (let g = 4; g < T; g += 4) {
    const y = g * U, a = W / 2;
    tickPts.push(-a, y, a, -a + 0.22, y, a, a, y, a, a - 0.22, y, a, -a, y, -a, -a + 0.22, y, -a, a, y, -a, a - 0.22, y, -a);
  }
  const tickGeo = new THREE.BufferGeometry();
  tickGeo.setAttribute("position", new THREE.Float32BufferAttribute(tickPts, 3));
  const ticks = new THREE.LineSegments(tickGeo, frameMat);
  rig.add(ticks);
  let frameO = 0.5, frameT = 0.5;

  /* ── labels (HTML, projected) ── */
  const labelBox = document.createElement("div");
  labelBox.className = "m-labels"; labelBox.setAttribute("aria-hidden", "true");
  stage.appendChild(labelBox);
  const labelEls = {};
  let labels = [];
  function setLabels(list) {
    labels = list;
    const keep = {};
    list.forEach((l) => {
      keep[l.id] = 1;
      let el = labelEls[l.id];
      if (!el) { el = labelEls[l.id] = document.createElement("div"); labelBox.appendChild(el); }
      el.className = "m-label " + (l.mode === "point" ? "pt " : "ax ") + (l.cls || "");
      const html = "<b></b><span></span>";
      if (el.innerHTML === "") el.innerHTML = html;
      el.firstChild.textContent = l.title; el.lastChild.textContent = l.value || "";
      el.style.opacity = "1";
    });
    Object.keys(labelEls).forEach((id) => { if (!keep[id]) labelEls[id].style.opacity = "0"; });
  }

  /* ── state → targets ── */
  let step = 0, need = 8;
  const hint = stage.querySelector(".m-hint");
  function answerFor(n) { return window.oomtop.answer(d, Math.round(n * GiB)); }

  function layout() {
    const L = [];
    const tankOn = step !== 1;
    const ans = step === 3 ? answerFor(need) : null;
    const removed = {};
    if (ans && ans.answer === "yes_after_reclaim") ans.reclaim.forEach((r) => { removed[r.label] = 1; });
    if (ans && ans.answer === "no") rec.forEach((r) => { removed[r.label] = 1; });

    let y = 0, usedG = 0, appsY0 = 0, appsY1 = 0;
    layers.forEach((l) => {
      const gone = l.rec && removed[l.name];
      const h = gone ? 0 : l.v * U;
      let color = C.muted, o = 1;
      if (l.id === "wired") color = C.faint;
      else if (l.id === "apps") color = C.apps;
      else if (l.id === "comp") color = C.comp;
      else if (l.id === "other") color = C.dark;
      else if (l.rec) color = step >= 2 ? C.accent : C.apps;
      const nudge = l.rec && step === 2 ? 0.34 : 0;
      if (tankOn) place(l.o, y, h, { color, o, x: nudge, edge: C.bg }); else { place(l.o, y, h, { color, o: 0 }); }
      if (l.id === "apps") appsY0 = y;
      if (l.id === "apps" || l.rec) appsY1 = y + h;
      const mid = y + h / 2;
      if (tankOn && h > 0) {
        if (step === 0) {
          if (l.id === "apps") { /* labelled once, across apps + daemons, below */ }
          else if (!l.rec && l.v >= 0.6) L.push({ id: l.id, y: mid, title: l.name, value: fmt(l.v * GiB) });
        } else if (l.rec) L.push({ id: l.id, y: mid, title: l.name, value: "idle · ≈" + fmt(l.v * GiB), cls: "acc" });
        else if (l.id === "apps" && step === 2) L.push({ id: "apps", y: mid, title: "apps in use", value: fmt(l.v * GiB) });
      }
      y += h; usedG += gone ? 0 : l.v;
    });
    if (tankOn && step === 0) L.push({ id: "apps", y: (appsY0 + appsY1) / 2, title: "apps", value: fmt(app * GiB) });

    const top = T * U, limit = top - margin * U;
    const free = Math.max(0, T - usedG);
    if (tankOn) {
      place(cache, y, free * U, { color: C.text, o: step === 0 ? 0.13 : 0.07, edge: C.text });
      if (step === 0) L.push({ id: "cache", y: y + free * U / 2, title: "cache + free", value: fmt(m.available) });
    } else hide(cache);

    if (step >= 2) {
      place(marginBox, limit, margin * U, { color: C.accent, o: 0.1, edge: C.accent, wire: true });
      L.push({ id: "margin", y: limit + margin * U / 2, title: "safety margin", value: fmt(margin * GiB), cls: "dim" });
    } else hide(marginBox);

    if (step === 2) L.push({ id: "head", y: (y + limit) / 2, title: "headroom now", value: fmt(d.headroom.bytes), cls: "big" });

    if (step === 3) {
      const room = Math.max(0, (limit - y) / U);            // GiB below the margin line
      const fitG = Math.min(need, room), shortG = Math.max(0, need - room);
      place(model, y, fitG * U, { w: W * 0.84, color: C.text, edge: C.accent });
      model.mesh.userData.info.value = need.toFixed(1) + " GiB";
      model.mesh.userData.info.note = ans.answer === "yes" ? "Fits now." : ans.answer === "no" ? "Doesn't fit." : "Fits after reclaim.";
      if (shortG > 0) {
        place(short, limit, shortG * U, { w: W * 0.84, color: C.accent, o: 0.18, edge: C.accent, wire: true });
        short.mesh.userData.info.value = fmt(ans.shortfall);
        L.push({ id: "short", y: limit + shortG * U, title: "short by", value: fmt(ans.shortfall), cls: "big acc" });
      } else hide(short);
      L.push({ id: "model", y: y + Math.max(0.3, fitG * U) / 2, title: "your model", value: need.toFixed(1) + " GiB", cls: "big" });
      const gone = rec.filter((r) => removed[r.label]);
      if (gone.length) L.push({ id: "stopped", y: Math.max(0.5, appsY1 - 0.35), title: "stopped", value: stage.clientWidth < 560 ? gone.length + (gone.length > 1 ? " daemons" : " daemon") : gone.map((r) => r.label.replace("Daemon", "")).join(", "), cls: "acc" });
      else rec.forEach((r) => { /* labelled above via l.rec */ });
    } else { hide(model); hide(short); }

    /* owners */
    place(floor, -0.07, 0.06, { w: W + 0.5, color: C.surface, o: step === 1 ? 1 : 0, edge: C.muted });
    bars.forEach((b, i) => {
      const h = Math.max(0.03, b.g.v * BAR);
      const color = b.g.rec ? C.accent : b.g.kind === "agent_session" ? C.text : b.g.kind === "system" ? C.faint : b.g.agg ? C.dark : C.apps;
      if (step === 1) {
        place(b, 0, h, { w: cell * 0.72, x: b.gx, z: b.gz, color, edge: C.bg });
        if (i < (stage.clientWidth < 560 ? 4 : 5) || stage.clientWidth >= 560 && b.g.kind === "agent_session" && i < 8)
          L.push({ id: "bar" + i, mode: "point", p: [b.gx, h + 0.12, b.gz], title: b.g.label, value: fmt(b.g.v * GiB), cls: b.g.rec ? "acc" : "" });
      } else place(b, 0, 0, { w: cell * 0.72, x: b.gx, z: b.gz, color });
    });

    frameT = tankOn ? 0.55 : 0;
    setLabels(L);
    kick(2.5);
  }

  /* ── camera ── */
  const view = { az: -0.62, pol: 1.16, taz: -0.62, tpol: 1.16, uaz: 0, upol: 0, dist: 20, shift: 0, r: 60 };
  const AZ = [-0.62, -0.5, -0.78, -0.62], POL = [1.2, 0.98, 1.2, 1.2];
  if (params.has("az")) view.uaz = parseFloat(params.get("az")) || 0;
  const target = new THREE.Vector3(0, 3.25, 0);
  function fit() {
    const w = stage.clientWidth, h = stage.clientHeight;
    if (!w || !h) return;
    renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
    renderer.setSize(w, h, false);
    camera.aspect = w / h;
    const t = Math.tan(camera.fov * Math.PI / 360);
    const narrow = w < 560;
    const needH = 9.0, needW = W * 1.42 + (narrow ? 4.4 : 5.4);   // tank diagonal + label room, in world units
    view.dist = Math.max(needH / 2 / t, needW / 2 / (t * camera.aspect));
    const visW = 2 * view.dist * t * camera.aspect;
    view.shift = Math.max(0, (visW - W * 1.42) / 2 - 0.5) * 0.62;   // push the tank left of center
    rig.position.x = -view.shift;
    camera.updateProjectionMatrix();
    kick(0.2);
  }

  /* ── render on demand ── */
  let raf = 0, last = 0, until = 0, dragging = false, inView = true;
  function kick(seconds) {
    until = Math.max(until, performance.now() + (seconds || 0.3) * 1000);
    if (!raf) { last = performance.now(); raf = requestAnimationFrame(frameFn); }
  }
  const v3 = new THREE.Vector3();
  function project(x, y, z) {
    v3.set(x, y, z).applyMatrix4(rig.matrixWorld).project(camera);
    return [(v3.x * 0.5 + 0.5) * stage.clientWidth, (-v3.y * 0.5 + 0.5) * stage.clientHeight];
  }
  function frameFn(now) {
    raf = 0;
    const dt = Math.min(0.05, (now - last) / 1000); last = now;
    const k = reduce.matches ? 1 : 1 - Math.exp(-dt * 7);
    let moving = false;
    objs.forEach((o) => {
      const c = o.cur, t = o.tgt;
      for (const key in c) { const dlt = t[key] - c[key]; if (Math.abs(dlt) > 0.0008) { c[key] += dlt * k; moving = true; } else c[key] = t[key]; }
      o.col.lerp(o.tcol, k); o.ecol.lerp(o.tecol, k);
      o.mesh.position.set(c.x, c.y, c.z); o.mesh.scale.set(c.sx, c.sy, c.sz);
      o.mesh.visible = c.o > 0.012;
      o.mat.color.copy(o.col); o.mat.opacity = o.wire ? Math.min(c.o, 0.18) : c.o;
      o.mat.depthWrite = c.o > 0.6 && !o.wire;
      o.lmat.color.copy(o.ecol); o.lmat.opacity = Math.min(1, c.o * 4) * o.eo;
    });
    frameO += (frameT - frameO) * k;
    frameMat.color.copy(C.muted); frameMat.opacity = frameO;

    view.taz = AZ[step] + view.uaz; view.tpol = Math.min(1.45, Math.max(0.55, POL[step] + view.upol));
    const sway = reduce.matches || dragging ? 0 : Math.sin(now / 2600) * 0.05;
    const da = view.taz - view.az, dp = view.tpol - view.pol;
    if (Math.abs(da) > 0.0008 || Math.abs(dp) > 0.0008) moving = true;
    view.az += da * k; view.pol += dp * k;
    const az = view.az + sway, sp = Math.sin(view.pol);
    camera.position.set(target.x + view.dist * sp * Math.sin(az), target.y + view.dist * Math.cos(view.pol), target.z + view.dist * sp * Math.cos(az));
    camera.lookAt(target);
    rig.updateMatrixWorld(true); camera.updateMatrixWorld(true);
    renderer.render(scene, camera);

    // labels: axis labels sit right of the tank at their height; point labels sit above their bar
    const c0 = project(0, target.y, 0), cz = project(W * 0.71, target.y, 0);
    const r = Math.hypot(cz[0] - c0[0], cz[1] - c0[1]) || 60;
    const lx = c0[0] + r * 1.1 + 16 + (step === 2 ? r * 0.34 / (W * 0.71) : 0);
    const ax = [], placed = [];
    labels.forEach((l) => {
      const el = labelEls[l.id];
      if (l.mode === "point") {
        const p = project(l.p[0], l.p[1], l.p[2]);
        const w = el.offsetWidth || 80, h = el.offsetHeight || 34;
        let y = p[1], lead = 0;
        for (let guard = 0; guard < 8; guard++) {
          const hit = placed.find((q) => Math.abs(q.x - p[0]) < (q.w + w) / 2 + 4 && Math.abs(q.y - h / 2 - (y - h / 2)) < (q.h + h) / 2 + 3);
          if (!hit) break;
          y = hit.y - hit.h - 6; lead = p[1] - y;
        }
        placed.push({ x: p[0], y, w, h });
        el.style.setProperty("--lead", lead.toFixed(0) + "px");
        el.style.transform = "translate(" + p[0].toFixed(1) + "px," + y.toFixed(1) + "px) translate(-50%,-100%)";
      } else ax.push({ l, el, y: project(0, l.y, 0)[1] });
    });
    ax.sort((a, b) => a.y - b.y);
    ax.forEach((a, i) => {
      if (i) { const gap = (ax[i - 1].el.offsetHeight || 34) / 2 + (a.el.offsetHeight || 34) / 2 + 4; if (a.y - ax[i - 1].y < gap) a.y = ax[i - 1].y + gap; }
      a.el.style.transform = "translate(" + lx.toFixed(1) + "px," + a.y.toFixed(1) + "px) translate(0,-50%)";
    });

    if ((moving || dragging || now < until) && inView && !document.hidden) raf = requestAnimationFrame(frameFn);
  }

  /* ── steps (scroll-driven) ── */
  const stepEls = Array.prototype.slice.call(sec.querySelectorAll(".step"));
  const dots = Array.prototype.slice.call(sec.querySelectorAll(".m-dots button"));
  function setStep(i, force) {
    i = Math.max(0, Math.min(3, i));
    if (i === step && !force) return;
    step = i;
    stepEls.forEach((el, j) => el.classList.toggle("on", j === i));
    dots.forEach((b, j) => b.setAttribute("aria-current", j === i ? "step" : "false"));
    stage.dataset.step = String(i);
    layout();
  }
  let ticking = false;
  function onScroll() {
    ticking = false;
    const vh = window.innerHeight;
    const stacked = window.matchMedia("(max-width: 900px)").matches;
    const ref = vh * (stacked ? 0.76 : 0.5);
    let best = 0, bd = Infinity;
    stepEls.forEach((el, j) => {
      const r = el.getBoundingClientRect();
      const dist = Math.abs((r.top + r.bottom) / 2 - ref);
      if (dist < bd) { bd = dist; best = j; }
    });
    const r = sec.getBoundingClientRect();
    inView = r.bottom > 0 && r.top < vh;
    setStep(best);
    if (inView) kick(0.3);
  }
  if (!params.has("step")) {
    window.addEventListener("scroll", () => { if (!ticking) { ticking = true; requestAnimationFrame(onScroll); } }, { passive: true });
  }
  dots.forEach((b, j) => b.addEventListener("click", () => {
    stepEls[j].scrollIntoView({ behavior: reduce.matches ? "auto" : "smooth", block: "center" });
  }));

  /* ── the slider in step 4, kept in sync with the calculator further down ── */
  const s3 = document.getElementById("need3d"), s0 = document.getElementById("need");
  const out3 = document.getElementById("need3d-out"), verdict3 = document.getElementById("m-verdict"),
        exit3 = document.getElementById("m-exit"), say3 = document.getElementById("m-say");
  function showNeed() {
    const ans = answerFor(need);
    if (out3) out3.textContent = need.toFixed(1) + " GiB";
    if (verdict3) {
      verdict3.className = "verdict " + (ans.answer === "yes" ? "v-yes" : ans.answer === "no" ? "v-no" : "v-after");
      verdict3.textContent = ans.answer === "yes" ? "Yes" : ans.answer === "no" ? "No" : "Yes, after reclaim";
    }
    if (exit3) exit3.textContent = ans.exit;
    if (say3) say3.textContent = window.oomtop.sentence(d, Math.round(need * GiB), ans);
    if (s3) { s3.style.setProperty("--p", ((need - s3.min) / (s3.max - s3.min) * 100) + "%"); s3.setAttribute("aria-valuetext", need.toFixed(1) + " GiB: " + (verdict3 ? verdict3.textContent : "") + ", exit " + ans.exit); }
    if (step === 3) layout();
  }
  function setNeed(v, from) {
    v = Math.round(parseFloat(v) * 10) / 10;
    if (!isFinite(v)) return;
    need = v;
    if (s3 && from !== s3 && parseFloat(s3.value) !== v) s3.value = v;
    if (s0 && from !== s0 && parseFloat(s0.value) !== v) { s0.value = v; s0.dispatchEvent(new Event("input", { bubbles: true })); }
    showNeed();
  }
  if (s3) s3.addEventListener("input", () => setNeed(s3.value, s3));
  if (s0) s0.addEventListener("input", () => { if (parseFloat(s0.value) !== need) setNeed(s0.value, s0); });
  sec.querySelectorAll("[data-need]").forEach((b) => b.addEventListener("click", () => setNeed(b.dataset.need)));

  /* ── drag to turn, hover/tap to inspect ── */
  const tip = document.createElement("div");
  tip.className = "m-tip"; tip.hidden = true;
  stage.appendChild(tip);
  const ray = new THREE.Raycaster(), ptr = new THREE.Vector2();
  function pick(e) {
    const r = canvas.getBoundingClientRect();
    ptr.set(((e.clientX - r.left) / r.width) * 2 - 1, -((e.clientY - r.top) / r.height) * 2 + 1);
    ray.setFromCamera(ptr, camera);
    const hits = ray.intersectObjects(objs.filter((o) => o.mesh.visible && o.mesh.userData.info && o.cur.o > 0.05).map((o) => o.mesh), false);
    if (!hits.length) { tip.hidden = true; canvas.style.cursor = "grab"; return; }
    const info = hits[0].object.userData.info;
    tip.innerHTML = "<b></b><i></i><span></span>";
    tip.children[0].textContent = info.title; tip.children[1].textContent = info.value; tip.children[2].textContent = info.note;
    tip.hidden = false;
    const x = Math.min(r.width - 12, Math.max(12, e.clientX - r.left)), y = e.clientY - r.top;
    tip.style.transform = "translate(" + x + "px," + y + "px) translate(-50%, calc(-100% - 14px))";
    canvas.style.cursor = "pointer";
  }
  let down = null;
  canvas.addEventListener("pointerdown", (e) => { down = { x: e.clientX, y: e.clientY, az: view.uaz, pol: view.upol, moved: false, id: e.pointerId }; });
  canvas.addEventListener("pointermove", (e) => {
    if (down && down.id === e.pointerId) {
      const dx = e.clientX - down.x, dy = e.clientY - down.y;
      if (!down.moved && Math.abs(dx) > 6 && Math.abs(dx) > Math.abs(dy)) { down.moved = true; dragging = true; try { canvas.setPointerCapture(e.pointerId); } catch (err) {} if (hint) hint.classList.add("gone"); }
      if (down.moved) {
        view.uaz = down.az - dx * 0.008;
        if (e.pointerType === "mouse") view.upol = Math.max(-0.5, Math.min(0.3, down.pol - dy * 0.005));
        tip.hidden = true; kick(0.4);
      }
    } else if (e.pointerType === "mouse") pick(e);
  });
  function up(e) {
    if (down && !down.moved) { pick(e); kick(0.2); if (e.pointerType !== "mouse") setTimeout(() => { tip.hidden = true; }, 2600); }
    down = null; dragging = false; kick(1.5);
  }
  canvas.addEventListener("pointerup", up);
  canvas.addEventListener("pointercancel", () => { down = null; dragging = false; });
  canvas.addEventListener("pointerleave", () => { tip.hidden = true; });

  /* ── lifecycle ── */
  if ("ResizeObserver" in window) new ResizeObserver(() => { fit(); layout(); }).observe(stage); else window.addEventListener("resize", () => { fit(); layout(); });
  new MutationObserver(() => { readTheme(); layout(); }).observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
  window.matchMedia("(prefers-color-scheme: light)").addEventListener("change", () => { readTheme(); layout(); });
  document.addEventListener("visibilitychange", () => { if (!document.hidden) kick(0.3); });

  fit();
  if (params.has("need")) need = parseFloat(params.get("need")) || need;
  if (s3) s3.value = need;
  showNeed();
  setStep(params.has("step") ? parseInt(params.get("step"), 10) || 0 : 0, true);
  // start settled, not flying in from zero
  objs.forEach((o) => { Object.assign(o.cur, o.tgt); o.col.copy(o.tcol); o.ecol.copy(o.tecol); });
  view.az = AZ[step] + view.uaz; view.pol = POL[step];
  frameO = frameT;
  sec.classList.add("ready");
  if (!params.has("step")) onScroll();
  kick(3);
}
