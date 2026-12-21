/* oomtop site: the machine, as an isometric SVG drawn with d3 (no WebGL, ~19 KB gzipped).
   A scaled RAM tank built from data/snapshot.json (a recorded dev snapshot). Scroll steps:
   0 by memory class · 1 by owner · 2 what could be reclaimed · 3 will a model fit.
   Nothing runs while idle: d3 transitions play only when the step or the slider changes. */

const GiB = 1073741824;
const sec = document.getElementById("machine");
const stage = document.getElementById("stage");
const params = new URLSearchParams(location.search);
const reduce = window.matchMedia("(prefers-reduced-motion: reduce)");

if (sec && stage && window.oomtop) boot();

async function boot() {
  // load when the section is within one viewport of the screen
  await new Promise((res) => {
    if (!("IntersectionObserver" in window) || params.has("step") || params.has("og")) return res();
    const io = new IntersectionObserver((es) => {
      if (es.some((e) => e.isIntersecting)) { io.disconnect(); res(); }
    }, { rootMargin: "200px 0px" });
    io.observe(sec);
  });
  try {
    const d3Url = new URL("./vendor/d3.min.js", import.meta.url);
    const selfVer = new URL(import.meta.url).searchParams.get("v");
    if (selfVer) d3Url.searchParams.set("v", selfVer);
    const [d3, d] = await Promise.all([import(d3Url.href), window.oomtop.snapshot]);
    start(d3, d);
  } catch (e) {
    console.warn("oomtop: machine drawing unavailable", e);
    sec.classList.add("no3d");
  }
}

/* isometric projection: world x (right-back), z (left-back), y (up) → screen */
const C30 = Math.cos(Math.PI / 6), S30 = 0.5;
const iso = (x, y, z) => [(x - z) * C30, (x + z) * S30 - y];

function start(d3, d) {
  const fmt = window.oomtop.fmt;
  const m = d.memory, T = m.total / GiB;
  const rec = d.headroom.reclaim.slice().sort((a, b) => b.gain - a.gain);
  const gainSum = rec.reduce((s, r) => s + r.gain, 0) / GiB;
  const avail = m.available / GiB, head = d.headroom.bytes / GiB, margin = Math.max(0, avail - head);
  const wired = m.wired / GiB, app = m.app / GiB, comp = m.compressed / GiB;
  const other = Math.max(0, T - avail - wired - app - comp);
  const appRest = Math.max(0, app - gainSum);

  /* numbers in the step text come from the recording */
  const facts = {
    total: "RAM", groups: String(d.groups.length), reclaim: "≈" + fmt(gainSum * GiB),
    headroom: fmt(d.headroom.bytes), available: fmt(m.available), margin: fmt(margin * GiB),
    daemons: rec.map((r) => r.label).join(" and "), ndaemons: String(rec.length)
  };
  sec.querySelectorAll("[data-m]").forEach((el) => { if (facts[el.dataset.m] != null) el.textContent = facts[el.dataset.m]; });

  /* geometry, in viewBox units: a 200 × 200 floor, 15 units per GiB */
  const W = 200, a = W / 2, U = 15, H = T * U;
  const VW = 560, VH = 640, OX = 190, OY = 120 + H;
  const svg = d3.select(stage).insert("svg", ":first-child")
    .attr("viewBox", `0 0 ${VW} ${VH}`).attr("preserveAspectRatio", "xMidYMid meet")
    .attr("class", "m-svg").attr("aria-hidden", "true");
  const root = svg.append("g").attr("transform", `translate(${OX},${OY})`);
  const back = root.append("g").attr("class", "m-frame");
  const boxesG = root.append("g");
  const front = root.append("g").attr("class", "m-frame");

  const P = (x, y, z) => iso(x, y, z).map((v) => v.toFixed(1)).join(",");
  const line = (g, pts, cls) => g.append("polyline").attr("points", pts.map((p) => P(...p)).join(" ")).attr("class", cls || null);
  // glass tank: back edges behind the contents, front edges over them, a tick every 4 GiB
  line(back, [[-a, 0, a], [-a, 0, -a], [a, 0, -a]]);
  line(back, [[-a, 0, -a], [-a, H, -a]]);
  line(front, [[-a, 0, a], [-a, H, a], [-a, H, -a], [a, H, -a], [a, 0, -a], [a, 0, a], [-a, 0, a]]);
  line(front, [[-a, H, a], [a, H, a], [a, H, -a]]);
  line(front, [[a, 0, a], [a, H, a]]);
  for (let g = 4; g < T; g += 4) line(front, [[a - 12, g * U, a], [a, g * U, a], [a, g * U, a - 12]], "tick");

  /* a box = an iso prism with its three visible faces; `cur` is drawn, `tgt` is where it is going */
  const boxes = [];
  function box(cls, info) {
    const g = boxesG.append("g").attr("class", "m-box " + cls);
    const faces = ["left", "right", "top"].map((f) => g.append("polygon").attr("class", f));
    const b = { g, faces, info, cur: { x: 0, z: 0, y: 0, h: 0, w: W, dd: W, o: 0 }, tgt: null };
    g.datum(b);
    boxes.push(b);
    return b;
  }
  function draw(b, s) {
    const hgt = Math.max(0, s.h), on = s.o > 0.01 && hgt > 0.05;
    b.g.attr("display", on ? null : "none");
    if (!on) return;
    b.g.attr("opacity", s.o < 0.999 ? s.o.toFixed(3) : null);
    const x0 = s.x - s.w / 2, x1 = s.x + s.w / 2, z0 = s.z - s.dd / 2, z1 = s.z + s.dd / 2, y0 = s.y, y1 = s.y + hgt;
    const poly = (pts) => pts.map((p) => P(...p)).join(" ");
    b.faces[0].attr("points", poly([[x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]])); // front-left
    b.faces[1].attr("points", poly([[x1, y0, z0], [x1, y0, z1], [x1, y1, z1], [x1, y1, z0]])); // front-right
    b.faces[2].attr("points", poly([[x0, y1, z0], [x1, y1, z0], [x1, y1, z1], [x0, y1, z1]])); // top
  }
  const place = (b, t) => { b.tgt = Object.assign({ x: 0, z: 0, w: W, dd: W, o: 1 }, t); };
  const hide = (b) => { b.tgt = Object.assign({}, b.cur, { o: 0 }); };

  /* owners: the biggest groups as towers on a 4 × 4 floor, drawn back to front */
  const kinds = { build_daemon: "build daemon", agent_session: "agent session", app: "app", system: "system", model_server: "model server", sandbox: "sandbox", other: "other" };
  const top = d.groups.slice(0, 14).map((g) => ({ label: g.label, kind: g.kind, v: g.footprint / GiB, rec: !!g.reclaimable, gain: g.gain }));
  const rest = d.groups.slice(14);
  const sumOf = (pred) => rest.filter(pred).reduce((s, g) => s + g.footprint, 0) / GiB;
  const nSys = rest.filter((g) => g.kind === "system").length, nOth = rest.length - nSys;
  if (nOth) top.push({ label: nOth + " more apps", kind: "app", v: sumOf((g) => g.kind !== "system"), agg: true });
  if (nSys) top.push({ label: nSys + " system groups", kind: "system", v: sumOf((g) => g.kind === "system"), agg: true });
  const cols = 4, cell = W / cols, vmax = Math.max(...top.map((g) => g.v));
  const TOWER = Math.min(48, (H * 0.9) / vmax);
  const bars = top.map((g, i) => {
    const cls = g.rec ? "k-rec" : g.kind === "agent_session" ? "k-agent" : g.kind === "system" ? "k-wired" : g.agg ? "k-other" : "k-apps";
    const b = box(cls, { title: g.label, value: fmt(g.v * GiB), note: (kinds[g.kind] || g.kind) + (g.rec ? " · reclaimable ≈" + fmt(g.gain) : "") });
    b.grp = g; b.gx = (i % cols - (cols - 1) / 2) * cell; b.gz = (Math.floor(i / cols) - 1.5) * cell;
    return b;
  });
  bars.slice().sort((p, q) => (p.gx + p.gz) - (q.gx + q.gz)).forEach((b) => b.g.raise());

  /* tank layers, bottom to top (drawn in that order, so upper layers overlap lower ones) */
  const layers = [
    { id: "wired", name: "wired", v: wired, cls: "k-wired", what: "Kernel memory that can't be paged out." },
    { id: "apps", name: "apps", v: appRest, cls: "k-apps", what: "Process memory: footprint on macOS, PSS on Linux." }
  ];
  rec.slice().reverse().forEach((r) => layers.push({ id: "rec:" + r.label, name: r.label, v: r.gain / GiB, rec: true, cls: "k-apps", what: "Idle build daemon. Stopping it frees about this much." }));
  layers.push({ id: "comp", name: "compressed", v: comp, cls: "k-comp", what: "Pages the compressor is holding in RAM." });
  if (other > 0.05) layers.push({ id: "other", name: "other", v: other, cls: "k-other", what: "Speculative and unaccounted pages." });
  layers.forEach((l) => { l.b = box(l.cls, { title: l.name, value: fmt(l.v * GiB), note: l.what }); });
  const model = box("k-model", { title: "your model", value: "", note: "" });
  const cache = box("k-cache glass", { title: "cache + free", value: fmt(m.available), note: "What the OS can hand out now." });
  const short = box("k-short glass", { title: "shortfall", value: "", note: "Doesn't fit, even after reclaim." });
  const marginB = box("k-margin glass", { title: "safety margin", value: fmt(margin * GiB), note: "Kept free: max(1.5 GiB, 8 % of RAM)." });

  /* labels are HTML, so they stay crisp and readable on phones */
  const labelBox = document.createElement("div");
  labelBox.className = "m-labels"; labelBox.setAttribute("aria-hidden", "true");
  stage.appendChild(labelBox);
  const labelEls = {};
  function toPx(x, y) { // viewBox → stage pixels (preserveAspectRatio meet, centred)
    const cw = stage.clientWidth, ch = stage.clientHeight, s = Math.min(cw / VW, ch / VH);
    return [(cw - VW * s) / 2 + (OX + x) * s, (ch - VH * s) / 2 + (OY + y) * s];
  }
  function setLabels(list) {
    const keep = {}, axis = [];
    list.forEach((l) => {
      keep[l.id] = 1;
      let el = labelEls[l.id];
      if (!el) { el = labelEls[l.id] = document.createElement("div"); el.innerHTML = "<b></b><span></span>"; labelBox.appendChild(el); }
      el.className = "m-label " + (l.pt ? "pt " : "ax ") + (l.cls || "");
      el.firstChild.textContent = l.title; el.lastChild.textContent = l.value || "";
      el.style.opacity = "1";
      if (l.pt) {
        const [px, py] = toPx(...iso(l.pt[0], l.pt[1], l.pt[2]));
        el.style.transform = `translate(${px.toFixed(1)}px,${py.toFixed(1)}px) translate(-50%,-100%)`;
      } else axis.push({ el, y: toPx(0, iso(a, l.y, -a)[1])[1] });
    });
    // axis labels sit right of the tank, pushed apart so none overlap
    const lx = toPx(2 * a * C30 + 16, 0)[0];
    axis.sort((p, q) => q.y - p.y); // bottom first; push upward
    axis.forEach((p, i) => {
      if (!i) return;
      const prev = axis[i - 1], gap = (prev.el.offsetHeight + p.el.offsetHeight) / 2 + 4;
      if (prev.y - p.y < gap) p.y = prev.y - gap;
    });
    axis.forEach((p) => { p.el.style.transform = `translate(${lx.toFixed(1)}px,${p.y.toFixed(1)}px) translate(0,-50%)`; });
    Object.keys(labelEls).forEach((id) => { if (!keep[id]) labelEls[id].style.opacity = "0"; });
  }

  /* state → targets */
  let step = 0, need = 8, instant = true;
  const answerFor = (n) => window.oomtop.answer(d, Math.round(n * GiB));

  function layout() {
    const narrow = stage.clientWidth < 560;
    const L = [], tankOn = step !== 1, ans = step === 3 ? answerFor(need) : null, removed = {};
    if (ans && ans.answer === "yes_after_reclaim") ans.reclaim.forEach((r) => { removed[r.label] = 1; });
    if (ans && ans.answer === "no") rec.forEach((r) => { removed[r.label] = 1; });

    let y = 0, used = 0, appsY0 = 0, appsY1 = 0;
    layers.forEach((l) => {
      const gone = l.rec && removed[l.name], h = gone ? 0 : l.v * U;
      l.b.g.classed("k-rec", !!l.rec && step >= 2).classed("k-apps", l.cls === "k-apps" && !(l.rec && step >= 2));
      if (tankOn) place(l.b, { y, h, o: gone ? 0 : 1 }); else place(l.b, { y, h, o: 0 });
      if (l.id === "apps") appsY0 = y;
      if (l.id === "apps" || l.rec) appsY1 = y + h;
      const mid = y + h / 2;
      if (tankOn && h > 0) {
        if (step === 0 && !l.rec && l.id !== "apps" && l.v >= 0.6) L.push({ id: l.id, y: mid, title: l.name, value: fmt(l.v * GiB) });
        if (step >= 2 && l.rec) L.push({ id: l.id, y: mid, title: narrow ? l.name.replace("Daemon", "") : l.name, value: "idle · ≈" + fmt(l.v * GiB), cls: "acc" });
        if (step === 2 && l.id === "apps") L.push({ id: "apps", y: mid, title: "apps in use", value: fmt(l.v * GiB) });
      }
      y += h; if (!gone) used += l.v;
    });
    if (tankOn && step === 0) L.push({ id: "apps", y: (appsY0 + appsY1) / 2, title: "apps", value: fmt(app * GiB) });

    const limit = H - margin * U, free = Math.max(0, T - used);
    if (tankOn && step !== 3) {
      place(cache, { y, h: free * U });
      if (step === 0) L.push({ id: "cache", y: y + free * U / 2, title: "cache + free", value: fmt(m.available) });
    } else hide(cache);
    if (tankOn && step >= 2) {
      place(marginB, { y: limit, h: margin * U });
      L.push({ id: "margin", y: limit + margin * U / 2, title: "safety margin", value: fmt(margin * GiB), cls: "dim" });
    } else hide(marginB);
    if (step === 2) L.push({ id: "head", y: (y + limit) / 2, title: "headroom now", value: fmt(d.headroom.bytes), cls: "big" });

    if (step === 3) {
      const room = Math.max(0, (limit - y) / U), fitG = Math.min(need, room), shortG = Math.max(0, need - room);
      place(model, { y, h: Math.max(0.1, fitG * U), w: W * 0.86, dd: W * 0.86 });
      model.info.value = need.toFixed(1) + " GiB";
      model.info.note = ans.answer === "yes" ? "Fits now." : ans.answer === "no" ? "Doesn't fit." : "Fits after reclaim.";
      if (shortG > 0) {
        place(short, { y: limit, h: shortG * U, w: W * 0.86, dd: W * 0.86 });
        short.info.value = fmt(ans.shortfall);
        L.push({ id: "short", y: limit + Math.min(shortG * U, 40) / 2, title: "short by", value: fmt(ans.shortfall), cls: "big acc" });
      } else hide(short);
      L.push({ id: "model", y: y + fitG * U / 2, title: "your model", value: need.toFixed(1) + " GiB", cls: "big" });
      const gone = rec.filter((r) => removed[r.label]);
      if (gone.length) L.push({
        id: "stopped", y: appsY1, title: "stopped", cls: "acc",
        value: stage.clientWidth < 560 ? gone.length + (gone.length > 1 ? " daemons" : " daemon") : gone.map((r) => r.label.replace("Daemon", "")).join(", ")
      });
    } else { hide(model); hide(short); }

    const nLab = stage.clientWidth < 560 ? 4 : 6;
    bars.forEach((b, i) => {
      const h = Math.max(2, b.grp.v * TOWER), t = { y: 0, h, x: b.gx, z: b.gz, w: cell * 0.7, dd: cell * 0.7 };
      if (step === 1) {
        place(b, t);
        if (i < nLab) L.push({ id: "bar" + i, pt: [b.gx, h + 4, b.gz], title: b.grp.label, value: fmt(b.grp.v * GiB), cls: b.grp.rec ? "acc" : "" });
      } else place(b, Object.assign(t, { h: 0, o: 0 }));
    });

    back.style("opacity", tankOn ? null : 0); front.style("opacity", tankOn ? null : 0);
    sec.classList.toggle("owners", step === 1);
    animate();
    setLabels(L);
  }

  /* one d3 transition per box, from where it is now to its target */
  function animate() {
    const dur = instant || reduce.matches ? 0 : 600;
    boxes.forEach((b) => {
      if (!b.tgt) return;
      const to = b.tgt;
      b.g.interrupt();
      if (!dur) { b.cur = Object.assign({}, to); draw(b, b.cur); return; }
      // grow from the target's footprint when appearing, instead of flying in from the origin
      const from = b.cur.o < 0.01 ? Object.assign({}, to, { h: 0, o: 0 }) : Object.assign({}, b.cur);
      const ip = d3.interpolate(from, to);
      b.g.transition().duration(dur).ease(d3.easeCubicOut).tween("box", () => (t) => { b.cur = ip(t); draw(b, b.cur); });
    });
  }

  /* steps, driven by scroll */
  const stepEls = Array.prototype.slice.call(sec.querySelectorAll(".step"));
  const dots = Array.prototype.slice.call(sec.querySelectorAll(".m-dots button"));
  const STEP_NAMES = ["true_memory", "attribution", "reclaim", "headroom"];
  function setStep(i, force, via) {
    i = Math.max(0, Math.min(3, i));
    if (i === step && !force) return;
    step = i;
    stepEls.forEach((el, j) => el.classList.toggle("on", j === i));
    dots.forEach((b, j) => b.setAttribute("aria-current", j === i ? "step" : "false"));
    stage.dataset.step = String(i);
    layout();
    if (!force && window.oomtop && typeof window.oomtop.track === "function") {
      window.oomtop.track("machine_step_view", {
        step_index: i,
        step_name: STEP_NAMES[i] || ("step_" + i),
        via: via || "scroll"
      });
    }
  }
  let ticking = false;
  function onScroll() {
    ticking = false;
    const stacked = window.matchMedia("(max-width: 900px)").matches;
    const ref = window.innerHeight * (stacked ? 0.76 : 0.5);
    let best = 0, bd = Infinity;
    stepEls.forEach((el, j) => {
      const r = el.getBoundingClientRect(), dist = Math.abs((r.top + r.bottom) / 2 - ref);
      if (dist < bd) { bd = dist; best = j; }
    });
    setStep(best, false, "scroll");
  }
  if (!params.has("step")) window.addEventListener("scroll", () => { if (!ticking) { ticking = true; requestAnimationFrame(onScroll); } }, { passive: true });
  dots.forEach((b, j) => b.addEventListener("click", () => {
    setStep(j, false, "dot_click");
    stepEls[j].scrollIntoView({ behavior: reduce.matches ? "auto" : "smooth", block: "center" });
  }));

  /* the slider in step 4, kept in sync with the calculator further down */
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

  /* hover or tap a block to read it */
  const tip = document.createElement("div");
  tip.className = "m-tip"; tip.hidden = true;
  stage.appendChild(tip);
  let tipTimer = 0, lastInspectKey = "";
  svg.on("pointermove pointerdown", (e) => {
    const g = e.target.closest && e.target.closest(".m-box");
    const b = g && d3.select(g).datum();
    if (!b || !b.info) { tip.hidden = true; return; }
    tip.innerHTML = "<b></b><i></i><span></span>";
    tip.children[0].textContent = b.info.title; tip.children[1].textContent = b.info.value; tip.children[2].textContent = b.info.note;
    const r = stage.getBoundingClientRect(), x = Math.min(r.width - 12, Math.max(12, e.clientX - r.left)), y = e.clientY - r.top;
    tip.style.transform = `translate(${x}px,${y}px) translate(-50%, calc(-100% - 14px))`;
    tip.hidden = false;
    const ikey = step + ":" + b.info.title;
    if (ikey !== lastInspectKey && window.oomtop && typeof window.oomtop.track === "function") {
      lastInspectKey = ikey;
      window.oomtop.track("machine_block_inspect", {
        block_title: b.info.title,
        block_value: b.info.value,
        step_index: step,
        pointer_type: e.pointerType || "mouse"
      });
    }
    clearTimeout(tipTimer);
    if (e.pointerType !== "mouse") tipTimer = setTimeout(() => { tip.hidden = true; }, 2600);
  });
  svg.on("pointerleave", () => { tip.hidden = true; });

  /* lifecycle: draw the first frame in place, then animate changes */
  let rs = 0;
  window.addEventListener("resize", () => { cancelAnimationFrame(rs); rs = requestAnimationFrame(() => { instant = true; layout(); instant = false; }); });
  if (params.has("need")) need = parseFloat(params.get("need")) || need;
  if (s3) s3.value = need;
  showNeed();
  setStep(params.has("step") ? parseInt(params.get("step"), 10) || 0 : 0, true);
  instant = false;
  sec.classList.add("ready");
  if (window.oomtop && typeof window.oomtop.track === "function") {
    window.oomtop.track("machine_3d_ready", { initial_step: step });
  }
  if (!params.has("step")) onScroll();
}
