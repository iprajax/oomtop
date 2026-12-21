/* oomtop site: page interactions, #terminal SPA router, AdSense health & exhaustive GA4 telemetry (no framework, no build step). */
(function () {
  "use strict";

  var GiB = 1073741824, MiB = 1048576;
  var bootT0 = (window.performance && performance.now) ? performance.now() : Date.now();
  var searchParams = new URLSearchParams(window.location.search || "");
  var debugGa = searchParams.get("debug_ga") === "1";
  var debugAds = searchParams.get("debug_ads") === "1";
  var explicitAdSlot = searchParams.get("ad_slot") || window.OOMTOP_AD_SLOT || "";

  // Same units as oomtop's default format.memory_units (IEC, one decimal).
  function fmt(b) {
    if (b == null || isNaN(b)) return "n/a";
    if (Math.abs(b) >= GiB) return (b / GiB).toFixed(1) + " GiB";
    return (b / MiB).toFixed(1) + " MiB";
  }

  /* ── theme helper ── */
  var root = document.documentElement;
  var toggle = document.getElementById("theme-toggle");
  var reduce = window.matchMedia("(prefers-reduced-motion: reduce)");
  var lightMedia = window.matchMedia("(prefers-color-scheme: light)");

  function currentTheme() {
    if (root.dataset.theme) return root.dataset.theme;
    return lightMedia.matches ? "light" : "dark";
  }

  function deviceLayout() {
    var w = window.innerWidth || 1280;
    if (w <= 600) return "mobile";
    if (w <= 960) return "tablet";
    return "desktop";
  }

  /* ── PII-scrubbed, rich GA4 telemetry engine ── */
  var currentMode = (location.hash === "#terminal" || location.hash === "#app") ? "terminal" : "landing";
  var currentSection = "hero";
  var interactionsCount = 0;
  window.__OOMTOP_GA_EVENTS__ = window.__OOMTOP_GA_EVENTS__ || [];

  function scrubValue(val) {
    if (val == null) return "";
    if (typeof val === "number") return isFinite(val) ? Math.round(val * 1000) / 1000 : 0;
    if (typeof val === "boolean") return val;
    var s = String(val)
      .replace(/[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}/gi, "[email]")
      .replace(/\b\d{7,}\b/g, "[num]")
      .replace(/\s+/g, " ")
      .trim();
    return s.length > 96 ? s.slice(0, 93) + "..." : s;
  }

  function track(eventName, params) {
    if (!eventName) return;
    var payload = {
      app: "oomtop",
      app_version: "0.3.0",
      view_mode: currentMode,
      spa_route: currentMode === "terminal" ? "#terminal" : "landing",
      device_layout: deviceLayout(),
      theme: currentTheme(),
      reduced_motion: !!reduce.matches,
      host_domain: location.hostname || "local"
    };
    if (params && typeof params === "object") {
      Object.keys(params).forEach(function (k) {
        if (params[k] !== undefined) payload[k] = scrubValue(params[k]);
      });
    }
    var entry = { event: eventName, params: payload, ts: Date.now() };
    window.__OOMTOP_GA_EVENTS__.push(entry);
    if (window.__OOMTOP_GA_EVENTS__.length > 250) window.__OOMTOP_GA_EVENTS__.shift();
    if (debugGa && window.console && console.debug) {
      console.debug("[oomtop:ga]", eventName, payload);
    }
    try {
      if (typeof window.gtag === "function") {
        window.gtag("event", eventName, payload);
      }
    } catch (e) {}
  }

  function nearestSectionId(el) {
    if (!el || !el.closest) return currentSection || "unknown";
    if (document.body.classList.contains("mode-terminal")) return "terminal";
    var sec = el.closest("section[id], header[id], footer");
    if (!sec) return currentSection || "page";
    return sec.id || (sec.tagName === "FOOTER" ? "footer" : "page");
  }

  /* ── #terminal SPA mode router (matches prajax.com/quantonedge/#terminal) ── */
  function syncModeBody(mode) {
    document.body.classList.toggle("mode-terminal", mode === "terminal");
  }
  syncModeBody(currentMode);

  function setMode(nextMode, via, termOpts) {
    var target = nextMode === "terminal" ? "terminal" : "landing";
    var prev = currentMode;
    currentMode = target;
    syncModeBody(target);

    var wantHash = target === "terminal" ? "#terminal" : "";
    var curUrl = location.pathname + location.search + wantHash;
    if ((target === "terminal" && location.hash !== "#terminal") ||
        (target === "landing" && (location.hash === "#terminal" || location.hash === "#app"))) {
      try { history.pushState(null, "", curUrl); } catch (e) {}
    }

    if (target === "terminal") {
      window.scrollTo(0, 0);
      if (window.oomtopTerminal && typeof window.oomtopTerminal.openWith === "function") {
        window.oomtopTerminal.openWith(termOpts || {});
      }
    } else if (typeof startVideoObserver === "function") {
      startVideoObserver();
    }

    if (prev !== target || via === "init_terminal") {
      track("terminal_mode_toggle", {
        from_mode: prev,
        to_mode: target,
        via: via || "direct",
        initial_view: (termOpts && termOpts.view) || (target === "terminal" ? "home" : "")
      });
      track("page_view", {
        page_title: target === "terminal" ? "oomtop · Live Interactive Terminal" : document.title,
        page_location: location.origin + curUrl,
        page_path: location.pathname + wantHash,
        spa_view: target
      });
    }
  }

  window.addEventListener("hashchange", function () {
    var isTerm = location.hash === "#terminal" || location.hash === "#app";
    if (isTerm && currentMode !== "terminal") setMode("terminal", "hashchange");
    else if (!isTerm && currentMode === "terminal") setMode("landing", "hashchange");
  });

  window.addEventListener("popstate", function () {
    var isTerm = location.hash === "#terminal" || location.hash === "#app";
    if (isTerm && currentMode !== "terminal") setMode("terminal", "popstate");
    else if (!isTerm && currentMode === "terminal") setMode("landing", "popstate");
  });

  /* ── snapshot load (pre-bundled edge-cached snapshot.js first; JSON fallback) ── */
  var snapT0 = (window.performance && performance.now) ? performance.now() : Date.now();
  var snapshot = (window.__OOMTOP_SNAPSHOT__
    ? Promise.resolve(window.__OOMTOP_SNAPSHOT__)
    : fetch("data/snapshot.json").then(function (r) {
        if (!r.ok) throw new Error("snapshot " + r.status);
        return r.json();
      })
  ).then(function (d) {
    var dt = Math.round(((window.performance && performance.now) ? performance.now() : Date.now()) - snapT0);
    track("snapshot_loaded", {
      fetch_ms: dt,
      source: window.__OOMTOP_SNAPSHOT__ ? "snapshot_js_cached" : "snapshot_json_fetch",
      groups_count: (d.groups && d.groups.length) || 0,
      headroom_mib: d.headroom ? Math.round(d.headroom.bytes / MiB) : 0,
      reclaimable_mib: (d.headroom && d.headroom.reclaim)
        ? Math.round(d.headroom.reclaim.reduce(function (s, x) { return s + x.gain; }, 0) / MiB) : 0,
      total_ram_gib: d.memory ? Math.round((d.memory.total / GiB) * 10) / 10 : 0
    });
    return d;
  });

  /* ── theme toggle (manual override; default follows prefers-color-scheme) ── */
  function labelToggle() {
    if (!toggle) return;
    toggle.setAttribute("aria-label", currentTheme() === "dark" ? "Switch to light theme" : "Switch to dark theme");
  }
  if (toggle) {
    labelToggle();
    toggle.addEventListener("click", function () {
      interactionsCount++;
      var prev = currentTheme();
      var next = prev === "dark" ? "light" : "dark";
      root.dataset.theme = next;
      try { localStorage.setItem("oomtop-theme", next); } catch (e) {}
      labelToggle();
      track("theme_switch", { from_theme: prev, to_theme: next, trigger: "toggle_btn" });
    });
    lightMedia.addEventListener("change", function () {
      labelToggle();
      if (!root.dataset.theme) {
        track("theme_switch", { from_theme: lightMedia.matches ? "dark" : "light", to_theme: currentTheme(), trigger: "os_media" });
      }
    });
  }

  /* ── hero window: tilted back, flattens as you scroll ── */
  var heroWin = document.getElementById("hero-win");
  if (heroWin && !reduce.matches) {
    var ticking = false;
    var tilt = function () {
      ticking = false;
      var p = Math.min(1, Math.max(0, window.scrollY / (window.innerHeight * 0.55)));
      heroWin.style.setProperty("--tilt", (1 - p).toFixed(3));
    };
    window.addEventListener("scroll", function () { if (!ticking) { ticking = true; requestAnimationFrame(tilt); } }, { passive: true });
    tilt();
  }

  /* ── navigation, CTAs, outbound links, and smooth in-page anchors ── */
  document.addEventListener("click", function (e) {
    if (!e.target || !e.target.closest) return;
    var a = e.target.closest("a[href]");
    if (!a) return;
    interactionsCount++;

    var href = a.getAttribute("href") || "";
    var cta = a.getAttribute("data-cta");
    var secId = nearestSectionId(a);
    var label = (a.textContent || a.getAttribute("aria-label") || "").trim();

    if (cta) {
      track("landing_cta_click", {
        cta_id: cta,
        cta_label: label,
        target_href: href,
        section_id: secId
      });
    }

    var tile = a.closest(".bento .tile");
    if (tile) {
      var h3 = tile.querySelector("h3");
      var idx = Array.prototype.indexOf.call(tile.parentNode.children, tile);
      track("bento_tile_click", {
        tile_target: href,
        tile_title: h3 ? h3.textContent : label,
        tile_index: idx
      });
    }

    var inHeaderNav = !!a.closest("header.nav .nav-links");
    var inMobileMenu = !!a.closest("#nav-menu ul");
    var inFooter = !!a.closest("footer.footer");
    var inHeroAlt = !!a.closest(".hero-alt");
    if (inHeaderNav || inMobileMenu || inFooter || inHeroAlt) {
      track("nav_click", {
        nav_target: href,
        nav_location: inMobileMenu ? "mobile_menu" : inHeaderNav ? "header" : inFooter ? "footer" : "hero_alt",
        label: label
      });
    }

    // Intercept #terminal / #app SPA route links
    if (href === "#terminal" || href === "#app") {
      e.preventDefault();
      var termView = a.getAttribute("data-term-view") || "";
      var termCmd = a.getAttribute("data-term-cmd") || "";
      setMode("terminal", cta || "link_click", {
        view: termView || undefined,
        cmd: termCmd || undefined
      });
      return;
    }

    // Outbound HTTP(S) click tracking
    if (/^https?:\/\//i.test(href)) {
      var dom = "";
      try { dom = new URL(href).hostname; } catch (err) {}
      track("outbound_click", {
        url: href,
        link_domain: dom,
        link_text: label,
        section_id: secId,
        is_github_release: href.indexOf("/releases") !== -1,
        is_github_doc: href.indexOf("/blob/main/") !== -1
      });
      return;
    }

    // Smooth in-page anchors
    if (href.charAt(0) === "#" && href.length >= 2) {
      var t = document.getElementById(href.slice(1));
      if (!t) return;
      e.preventDefault();
      if (currentMode === "terminal") setMode("landing", "anchor_jump");
      t.scrollIntoView({ behavior: reduce.matches ? "auto" : "smooth", block: "start" });
      history.pushState(null, "", href);
      if (t.id !== "top") { t.setAttribute("tabindex", "-1"); t.focus({ preventScroll: true }); }
    }
  });

  /* ── scroll reveal ── */
  var revs = document.querySelectorAll(".reveal");
  if ("IntersectionObserver" in window && !reduce.matches) {
    var io = new IntersectionObserver(function (es) {
      es.forEach(function (e) { if (e.isIntersecting) { e.target.classList.add("in"); io.unobserve(e.target); } });
    }, { rootMargin: "0px 0px -8% 0px", threshold: 0.05 });
    revs.forEach(function (el) {
      if (el.closest(".bento")) el.style.transitionDelay = (Array.prototype.indexOf.call(el.parentNode.children, el) * 45) + "ms";
      io.observe(el);
    });
  } else {
    revs.forEach(function (el) { el.classList.add("in"); });
  }

  /* ── tabs (WAI-ARIA tabs pattern) + install_tab_switch telemetry ── */
  document.querySelectorAll("[data-tabs]").forEach(function (box) {
    var tabs = Array.prototype.slice.call(box.querySelectorAll('[role="tab"]'));
    function select(tab, focus, via) {
      tabs.forEach(function (t) {
        var on = t === tab;
        t.setAttribute("aria-selected", on ? "true" : "false");
        t.tabIndex = on ? 0 : -1;
        var p = document.getElementById(t.getAttribute("aria-controls"));
        if (p) p.hidden = !on;
      });
      if (focus) tab.focus();
      if (via) {
        interactionsCount++;
        track("install_tab_switch", {
          channel_id: (tab.id || "").replace(/^t-/, ""),
          channel_label: (tab.textContent || "").trim(),
          via: via
        });
      }
    }
    tabs.forEach(function (t, i) {
      t.addEventListener("click", function () { select(t, false, "click"); });
      t.addEventListener("keydown", function (e) {
        var j = null;
        if (e.key === "ArrowRight") j = (i + 1) % tabs.length;
        else if (e.key === "ArrowLeft") j = (i - 1 + tabs.length) % tabs.length;
        else if (e.key === "Home") j = 0;
        else if (e.key === "End") j = tabs.length - 1;
        if (j !== null) { e.preventDefault(); select(tabs[j], true, "keyboard"); }
      });
    });
  });

  /* ── copy buttons & manual text copy telemetry ── */
  function copyText(text) {
    if (navigator.clipboard && window.isSecureContext) return navigator.clipboard.writeText(text);
    return new Promise(function (res, rej) {
      var ta = document.createElement("textarea");
      ta.value = text; ta.setAttribute("readonly", ""); ta.style.position = "fixed"; ta.style.opacity = "0";
      document.body.appendChild(ta); ta.select();
      try { document.execCommand("copy") ? res() : rej(); } catch (e) { rej(e); }
      document.body.removeChild(ta);
    });
  }
  document.addEventListener("click", function (e) {
    var b = e.target.closest && e.target.closest("[data-copy]");
    if (!b) return;
    interactionsCount++;
    var cmdText = b.getAttribute("data-copy") || "";
    var panel = b.closest('[role="tabpanel"]');
    var sec = b.getAttribute("data-copy-section") || (panel ? panel.id.replace(/^p-/, "install_") : nearestSectionId(b));
    copyText(cmdText).then(function () {
      b.textContent = "Copied"; b.classList.add("done");
      setTimeout(function () { b.textContent = "Copy"; b.classList.remove("done"); }, 1600);
      track("install_copy", {
        command_snippet: cmdText,
        channel_or_section: sec,
        copy_success: true
      });
    }, function () {
      b.textContent = "Select";
      track("install_copy", {
        command_snippet: cmdText,
        channel_or_section: sec,
        copy_success: false
      });
    });
  });

  document.addEventListener("copy", function (e) {
    var sel = window.getSelection ? String(window.getSelection() || "").trim() : "";
    if (!sel) return;
    var anchorNode = window.getSelection && window.getSelection().anchorNode;
    var el = anchorNode && (anchorNode.nodeType === 1 ? anchorNode : anchorNode.parentElement);
    var inCode = !!(el && el.closest && el.closest("code, pre, .sim-win"));
    track("text_copy", {
      selected_kind: inCode ? "code" : "prose",
      section_id: nearestSectionId(el),
      char_length: sel.length
    });
  });

  /* ── data-driven bits ── */
  snapshot.then(function (d) {
    document.querySelectorAll('[data-fmt="headroom"]').forEach(function (el) {
      el.textContent = fmt(d.headroom.bytes);
    });
    memBar(d);
    calc(d);
  }).catch(function (err) {
    console.warn("oomtop: snapshot unavailable", err);
    track("snapshot_error", { message: err && err.message ? err.message : "fetch_failed" });
  });

  /* Mem[…] bar, with the TUI's glyphs: apps | · compressed * · wired = · cache . */
  function memBar(d) {
    var bar = document.getElementById("membar-bar");
    if (!bar) return;
    var m = d.memory, total = m.total;
    var parts = [
      { k: "app", g: "|", cls: "g-app", label: "apps", v: m.app },
      { k: "compressed", g: "*", cls: "g-comp", label: "compressed", v: m.compressed },
      { k: "wired", g: "=", cls: "g-wired", label: "wired", v: m.wired },
      { k: "cached", g: ".", cls: "g-cache", label: "cache", v: m.cached }
    ];
    var used = parts.reduce(function (s, p) { return s + p.v; }, 0);
    var free = Math.max(0, total - used);
    parts.push({ k: "free", g: " ", cls: "g-free", label: "free / other", v: free });
    function draw() {
      var probe = document.createElement("span"); probe.textContent = "||||||||||"; probe.style.visibility = "hidden";
      bar.textContent = ""; bar.appendChild(probe);
      var cw = probe.getBoundingClientRect().width / 10 || 8;
      var n = Math.max(20, Math.floor(bar.getBoundingClientRect().width / cw) - 1);
      bar.textContent = "";
      var acc = 0, drawn = 0;
      parts.forEach(function (p) {
        acc += p.v;
        var upto = Math.round(acc / total * n);
        var cnt = Math.max(0, upto - drawn); drawn = upto;
        var s = document.createElement("span"); s.className = p.cls;
        s.textContent = new Array(cnt + 1).join(p.g);
        bar.appendChild(s);
      });
    }
    draw();
    var t; window.addEventListener("resize", function () { clearTimeout(t); t = setTimeout(draw, 120); });
    var pctUsed = Math.round((total - m.available) / total * 100);
    document.getElementById("membar-total").textContent = pctUsed + "% of RAM in use · " + fmt(m.available) + " available right now";
    var lg = document.getElementById("membar-legend");
    parts.forEach(function (p) {
      var pct = Math.round(p.v / total * 100);
      var li = document.createElement("li");
      li.innerHTML = '<span class="glyph ' + p.cls + '">' + (p.g === " " ? "&nbsp;" : p.g) + '</span><span class="v">' + pct + '% <small class="muted">(' + fmt(p.v) + ')</small></span><span class="lbl">' + p.label + "</span>";
      lg.appendChild(li);
    });
    var li2 = document.createElement("li");
    var swPct = m.swap_total > 0 ? Math.round(m.swap_used / m.swap_total * 100) + "% " : "";
    li2.innerHTML = '<span class="glyph g-wired">~</span><span class="v">' + swPct + '<small class="muted">(' + fmt(m.swap_used) + ')</small></span><span class="lbl">swap in use</span>';
    lg.appendChild(li2);
  }

  /* ── headroom calculator: same rule as `oomtop headroom` (greedy reclaim, largest gain first) ── */
  function headroomAnswer(d, need) {
    var h = d.headroom.bytes;
    if (need <= h) return { answer: "yes", exit: 0, reclaim: [], gain: 0, shortfall: 0 };
    var plan = [], gain = 0;
    var cands = d.headroom.reclaim.slice().sort(function (a, b) { return b.gain - a.gain; });
    for (var i = 0; i < cands.length; i++) {
      plan.push(cands[i]); gain += cands[i].gain;
      if (h + gain >= need) return { answer: "yes_after_reclaim", exit: 3, reclaim: plan, gain: gain, shortfall: 0 };
    }
    return { answer: "no", exit: 4, reclaim: [], gain: gain, shortfall: need - h - gain };
  }

  function listJoin(a) {
    if (a.length <= 1) return a.join("");
    return a.slice(0, -1).join(", ") + " and " + a[a.length - 1];
  }
  function sentence(d, need, r) {
    var n = fmt(need);
    if (r.answer === "yes") return "Yes: " + n + " fits — " + fmt(d.headroom.bytes) + " headroom.";
    if (r.answer === "yes_after_reclaim") {
      var names = r.reclaim.map(function (c) { return c.label + " (≈" + fmt(c.gain) + ")"; });
      return "Yes, after reclaim: stopping " + listJoin(names) + " frees ≈" + fmt(r.gain) + ", then " + n + " fits.";
    }
    return "No: " + n + " doesn't fit — short by " + fmt(r.shortfall) + " even after reclaiming ≈" + fmt(r.gain) + ".";
  }

  function calc(d) {
    var input = document.getElementById("need");
    if (!input) return;
    var out = document.getElementById("need-out"), cmd = document.getElementById("calc-cmd"),
        res = document.getElementById("calc-out"), verdict = document.getElementById("calc-verdict"),
        exit = document.getElementById("calc-exit");
    var segH = document.getElementById("cb-head"), segs = [document.getElementById("cb-r1"), document.getElementById("cb-r2")],
        needMark = document.getElementById("cb-need");
    var max = parseFloat(input.max) * GiB;
    var cands = d.headroom.reclaim.slice().sort(function (a, b) { return b.gain - a.gain; });
    segH.style.width = (d.headroom.bytes / max * 100) + "%";
    segs.forEach(function (s, i) {
      if (cands[i]) { s.style.width = (cands[i].gain / max * 100) + "%"; s.title = cands[i].label + " ≈" + fmt(cands[i].gain); }
      else s.style.display = "none";
    });
    var calcTimer = 0;
    function update(isUser) {
      var g = parseFloat(input.value);
      var need = Math.round(g * GiB);
      var r = headroomAnswer(d, need);
      out.textContent = g.toFixed(1) + " GiB";
      cmd.textContent = "oomtop headroom --need " + g.toFixed(1) + "G";
      var lines = sentence(d, need, r);
      res.innerHTML = "";
      res.appendChild(document.createTextNode(lines));
      if (r.answer === "yes_after_reclaim") {
        var run = document.createElement("div"); run.textContent = "Run: oomtop reclaim --groups …"; res.appendChild(run);
      }
      var note = document.createElement("div"); note.className = "dim";
      note.textContent = "note: advisory: another process may take this memory before you load";
      res.appendChild(note);
      verdict.className = "verdict " + (r.answer === "yes" ? "v-yes" : r.answer === "no" ? "v-no" : "v-after");
      verdict.textContent = r.answer === "yes" ? "Yes" : r.answer === "no" ? "No" : "Yes, after reclaim";
      exit.textContent = r.exit;
      input.style.setProperty("--p", ((g - input.min) / (input.max - input.min) * 100) + "%");
      needMark.style.left = "calc(" + Math.min(100, need / max * 100) + "% - 1px)";
      input.setAttribute("aria-valuetext", g.toFixed(1) + " GiB: " + verdict.textContent + ", exit " + r.exit);
      if (isUser && isUser.isTrusted) {
        interactionsCount++;
        clearTimeout(calcTimer);
        calcTimer = setTimeout(function () {
          track("headroom_calc_interact", {
            source_widget: "headroom_section",
            need_gib: g,
            verdict: r.answer,
            exit_code: r.exit
          });
        }, 320);
      }
    }
    input.addEventListener("input", update);
    update(null);

    // Also track step 4 slider & preset buttons in #machine
    var s3 = document.getElementById("need3d");
    var s3Timer = 0;
    if (s3) {
      s3.addEventListener("input", function (ev) {
        if (!ev || !ev.isTrusted) return;
        interactionsCount++;
        clearTimeout(s3Timer);
        s3Timer = setTimeout(function () {
          var g3 = parseFloat(s3.value);
          var r3 = headroomAnswer(d, Math.round(g3 * GiB));
          track("headroom_calc_interact", {
            source_widget: "machine_step4_slider",
            need_gib: g3,
            verdict: r3.answer,
            exit_code: r3.exit
          });
        }, 320);
      });
    }
    document.querySelectorAll("[data-need]").forEach(function (btn) {
      btn.addEventListener("click", function () {
        interactionsCount++;
        var gp = parseFloat(btn.getAttribute("data-need")) || 8;
        var rp = headroomAnswer(d, Math.round(gp * GiB));
        track("headroom_calc_interact", {
          source_widget: "machine_preset_btn",
          need_gib: gp,
          verdict: rp.answer,
          exit_code: rp.exit
        });
      });
    });
  }

  /* shared with scene.js and terminal.js */
  window.oomtop = {
    fmt: fmt,
    snapshot: snapshot,
    answer: headroomAnswer,
    sentence: sentence,
    track: track,
    setMode: setMode
  };

  /* ── small-screen menu closes after a choice or an outside click ── */
  var menu = document.getElementById("nav-menu");
  if (menu) {
    menu.addEventListener("toggle", function () {
      track("mobile_menu_toggle", { open: !!menu.open });
    });
    document.addEventListener("click", function (e) {
      if (!menu.open) return;
      if (!menu.contains(e.target) || (e.target.closest && e.target.closest("a"))) menu.open = false;
    });
    document.addEventListener("keydown", function (e) { if (e.key === "Escape") menu.open = false; });
  }

  /* ── FAQ: one open at a time + faq_toggle telemetry ── */
  var faqs = Array.prototype.slice.call(document.querySelectorAll(".faq details"));
  var faqReady = false;
  setTimeout(function () { faqReady = true; }, 120);
  faqs.forEach(function (dt, idx) {
    dt.addEventListener("toggle", function () {
      if (dt.open) faqs.forEach(function (o) { if (o !== dt) o.open = false; });
      if (!faqReady) return;
      interactionsCount++;
      var sum = dt.querySelector("summary");
      track("faq_toggle", {
        question: sum ? sum.textContent : ("faq_" + idx),
        open: !!dt.open,
        faq_index: idx
      });
    });
  });

  /* ── keyboard map + keymap_lookup telemetry ── */
  var FKEYS = [
    ["F1", "Help", "Help: the key reference (also ?), read from the active keymap, so a remapped key shows its new action.", "Help"],
    ["F2", "Setup", "Setup: the settings screen (also ,). Edits are written to config.toml with your comments preserved.", "Set"],
    ["F3", "Search", "Search: the command palette (also Ctrl-K).", "Find"],
    ["F4", "Filter", "Filter the list: mem>2G kind:daemon idle>30m, gpu hogs, claude.", "Filt"],
    ["F5", "Tree", "Tree: in Processes, a parent/child tree with ├─ / └─ branches; on Home, expand or collapse every group.", "Tree"],
    ["F6", "SortBy", "SortBy: a picker listing this view's sort keys, the current one preselected. ↑↓ + enter applies.", "Sort"],
    ["F7", "Why", "Why: why this row is ranked here, with the evidence (also i).", "Why"],
    ["F8", "Reclaim", "Reclaim: jump to view 5, idle build daemons, orphans and idle model servers, largest gain first.", "Recl"],
    ["F9", "Stop", "Stop the selected group. Always confirms inline, like x. SIGTERM first; SIGKILL only on a second yes.", "Stop"],
    ["F10", "Quit", "Quit (also q). esc never quits: it goes back.", "Quit"]
  ];
  var GROUPS = [
    ["Move", [["↑↓ / jk", "move", "Move the selection (click any column header ▲/▼ to sort by its data type)."], ["enter", "expand", "Expand a group to its members, or drill into a tool in 0 Tools."], ["g / G", "top / bottom", "Jump to the top or bottom of the list."], ["J / K", "details", "Scroll the details split pane independently (mouse wheel over details does the same)."], ["esc", "back", "Back, like a browser: closes what is open, then returns to the previous view with the row you had selected."]]],
    ["Views", [["1", "Home", "Home: answer-first headline and groups ranked by what matters, with clickable ▲/▼ column headers."], ["2", "Processes", "Processes: every process, htop-style, with F5 tree and typed column sorting."], ["3", "Models", "Models: live model servers, then model files on disk with duplicate detection."], ["4", "Sandboxes", "Sandboxes: VMs, containers and local Kubernetes limits with host cost and VM slack."], ["5", "Reclaim", "Reclaim: what's idle and what stopping it would free."], ["6", "Timeline", "Timeline: scrubbable 10-minute history, plus v for lifelines and strata."], ["7", "Map", "Map: squarified Braille treemap of memory by owner and process."], ["8", "Network", "Network: exposed ports, tunnels, client × server matrix and Braille node-link graph."], ["9", "Clean", "Smart Clean: interactive [✓] sweep across RAM orphans, disk caches & idle VMs (c = clean all, a = Safe/All/None)."], ["0", "Tools", "Tools hub: invoke Startup Manager, Model Slimmer, VM/Browser breakdown, OOM Flight Recorder, Reservations, Guard & Doctor in-TUI."]]],
    ["Find & Declutter", [[".", "hide system", "Hide or show system and protected processes on Home, Map and Processes (saved)."], ["b", "group by", "Pivot Home and Map by owner → project → kind → sandbox → cohort."], ["/", "filter", "Filter: mem>2G kind:daemon idle>30m, age>1d duty<1%, gpu hogs, claude."], [":", "command", "Command bar: :clean, :tools, :startup, :slim, :last-oom, :reserve 8G, :guard on, :sort mem asc."], ["Ctrl-K", "palette", "The command palette."]]],
    ["Act (always confirms)", [["x", "stop", "Stop the selected group: the row turns into “Stop GradleDaemon? y / n”."], ["z", "suspend", "Suspend/resume: CPU relief only; frees no memory."], ["Ctrl-Z", "shell", "Background oomtop to the shell like vim or less; fg returns cleanly."]]],
    ["Make it yours", [["p", "pin", "Pin: keep this entity in the “Your things” strip."], ["m", "mute", "Mute: rank rows like this lower (an explicit signal that decays slowly)."], ["n", "rename", "Rename a group."], ["i", "why ranked here", "Why this row is ranked here."], ["w", "watch", "Focus mode: one entity full-screen with its memory over time."], ["c", "compare / clean all", "Compare two entities (or check & clean all items in 9 Clean)."], [",", "settings", "Settings."]]]
  ];
  var fbar = document.getElementById("fbar"), groupsEl = document.getElementById("key-groups"),
      detail = document.getElementById("key-detail"), keymap = document.getElementById("keymap");
  var allButtons = [];
  var keymapBooted = false;
  var keyVia = "click";
  function show(btn, key, label, text, group) {
    allButtons.forEach(function (b) { b.setAttribute("aria-pressed", b === btn ? "true" : "false"); });
    detail.innerHTML = "";
    var k = document.createElement("div"); k.className = "kd-key";
    k.textContent = key + " · " + label;
    var sm = document.createElement("small"); sm.textContent = group; k.appendChild(sm);
    var p = document.createElement("p"); p.textContent = text;
    detail.appendChild(k); detail.appendChild(p);
    if (keymapBooted) {
      interactionsCount++;
      track("keymap_lookup", {
        key_name: key,
        key_action: label,
        key_group: group,
        via: keyVia
      });
    }
  }
  if (fbar) {
    var byKey = {};
    FKEYS.forEach(function (f) {
      var b = document.createElement("button");
      b.type = "button"; b.className = "fkey"; b.setAttribute("aria-pressed", "false");
      b.innerHTML = '<span class="fk">' + f[0] + '</span><span class="fl"><span class="fl-long">' + f[1] + '</span><span class="fs">' + f[3] + "</span></span>";
      b.addEventListener("click", function () { show(b, f[0], f[1], f[2], "function key"); keyVia = "click"; });
      fbar.appendChild(b); allButtons.push(b);
      byKey[f[0].toLowerCase()] = b;
    });
    GROUPS.forEach(function (g) {
      var box = document.createElement("div"); box.className = "kg";
      var h = document.createElement("h3"); h.textContent = g[0]; box.appendChild(h);
      var keys = document.createElement("div"); keys.className = "kg-keys";
      g[1].forEach(function (k) {
        var b = document.createElement("button");
        b.type = "button"; b.className = "kcap"; b.setAttribute("aria-pressed", "false");
        b.innerHTML = "<b></b><span></span>";
        b.firstChild.textContent = k[0]; b.lastChild.textContent = k[1];
        b.addEventListener("click", function () { show(b, k[0], k[1], k[2], g[0]); keyVia = "click"; });
        keys.appendChild(b); allButtons.push(b);
        k[0].split(" / ").forEach(function (part) {
          if (part === "↑↓") { byKey.arrowup = b; byKey.arrowdown = b; }
          else if (part === "jk") { byKey.j = b; byKey.k = b; }
          else if (part === "g") { byKey.g = b; }
          else if (part === "G") { byKey["shift+g"] = b; }
          else if (part === "Ctrl-K") { byKey["ctrl+k"] = b; }
          else byKey[part.toLowerCase()] = b;
        });
      });
      box.appendChild(keys); groupsEl.appendChild(box);
    });
    var hint = document.createElement("p"); hint.className = "note";
    hint.textContent = "Focus this panel and press a key to look it up. Presets: default, vim, emacs, htop (k also means stop).";
    keymap.appendChild(hint);
    allButtons[0].click();
    keymapBooted = true;
    keymap.addEventListener("keydown", function (e) {
      var k = e.key.toLowerCase();
      if (e.ctrlKey && k === "k") k = "ctrl+k";
      else if (e.shiftKey && k === "g") k = "shift+g";
      if (k === "enter" && document.activeElement !== keymap) return;
      var b = byKey[k];
      if (!b) return;
      if (/^f\d+$/.test(k) || k === "ctrl+k" || k === "/" || k.indexOf("arrow") === 0) e.preventDefault();
      keyVia = "physical_keyboard";
      b.click();
    });
  }

  /* ── egress-frugal demo recordings + video_engagement telemetry ── */
  var vids = Array.prototype.slice.call(document.querySelectorAll("video.demo[data-src]"));
  var conn = navigator.connection || navigator.mozConnection || navigator.webkitConnection;
  var saveData = !!(conn && (conn.saveData || /(^|-)2g$/i.test(conn.effectiveType || "")));
  var vioStarted = false;
  var dwellTimers = new WeakMap();

  function videoIdFor(v) {
    var src = (v.getAttribute("data-src") || v.getAttribute("src") || "").split("?")[0];
    return src.replace(/^media\//, "").replace(/\.[a-z0-9]+$/i, "") || "demo";
  }
  function loadPoster(v) {
    if (!v.poster && v.dataset.poster) v.poster = v.dataset.poster;
  }
  function load(v) { loadPoster(v); if (!v.src) { v.src = v.dataset.src; v.load(); } }
  function play(v, force) {
    loadPoster(v);
    if (!force && (reduce.matches || saveData || currentMode === "terminal")) return;
    load(v);
    var p = v.play();
    if (p && p.catch) p.catch(function () {});
  }

  vids.forEach(function (v) {
    var vid = videoIdFor(v);
    var st = { started: false, playAt: 0, totalMs: 0, reportedWatch: false };
    v.addEventListener("click", function () {
      if (v.paused) play(v, true);
      else v.pause();
    });
    v.addEventListener("play", function () {
      st.playAt = Date.now();
      if (!st.started) {
        st.started = true;
        track("video_engagement", { video_id: vid, action: "first_play", section_id: nearestSectionId(v) });
      }
    });
    v.addEventListener("pause", function () {
      if (st.playAt) {
        st.totalMs += Date.now() - st.playAt;
        st.playAt = 0;
        if (!st.reportedWatch && st.totalMs >= 4000) {
          st.reportedWatch = true;
          track("video_engagement", { video_id: vid, action: "watched_4s", visible_watch_ms: st.totalMs, section_id: nearestSectionId(v) });
        }
      }
    });
  });

  function startVideoObserver() {
    if (vioStarted || currentMode === "terminal") return;
    vioStarted = true;
    if ("IntersectionObserver" in window) {
      var pio = new IntersectionObserver(function (es) {
        es.forEach(function (e) {
          if (e.isIntersecting) { loadPoster(e.target); pio.unobserve(e.target); }
        });
      }, { rootMargin: "360px 0px" });
      vids.forEach(function (v) { if (v.dataset.poster) pio.observe(v); });

      var vio = new IntersectionObserver(function (es) {
        es.forEach(function (e) {
          var v = e.target;
          clearTimeout(dwellTimers.get(v));
          if (e.isIntersecting) {
            // Wait 160ms before fetching MP4 so fast flick-scrolls don't waste egress on mid-page videos
            dwellTimers.set(v, setTimeout(function () { play(v, false); }, 160));
          } else if (!v.paused) {
            v.pause();
          }
        });
      }, { rootMargin: "40px 0px", threshold: 0.12 });
      vids.forEach(function (v) { vio.observe(v); });
      document.addEventListener("visibilitychange", function () {
        if (document.hidden) vids.forEach(function (v) { if (!v.paused) v.pause(); });
      });
    } else {
      vids.forEach(function (v) { play(v, false); });
    }
  }
  if (currentMode !== "terminal") startVideoObserver();

  /* ── scroll depth, section_view, section_dwell, active time_on_app & visibility telemetry ── */
  var scrollMilestones = [10, 25, 50, 75, 90, 100];
  var seenScroll = {};
  var maxScrollPx = 0;
  var scrollTimer = 0;
  window.addEventListener("scroll", function () {
    if (currentMode === "terminal") return;
    if (scrollTimer) return;
    scrollTimer = setTimeout(function () {
      scrollTimer = 0;
      var docEl = document.documentElement;
      var maxScroll = Math.max(1, (docEl.scrollHeight || 1) - (window.innerHeight || 1));
      var y = Math.max(0, window.scrollY || window.pageYOffset || 0);
      if (y > maxScrollPx) maxScrollPx = Math.round(y);
      var pct = Math.min(100, Math.round((y / maxScroll) * 100));
      scrollMilestones.forEach(function (m) {
        if (!seenScroll[m] && pct >= m) {
          seenScroll[m] = true;
          track("landing_scroll", { percent_scrolled: m, max_scroll_px: maxScrollPx });
        }
      });
    }, 180);
  }, { passive: true });

  if ("IntersectionObserver" in window) {
    var secSeen = {};
    var secEnterAt = {};
    var secDwellSent = {};
    var secNodes = Array.prototype.slice.call(document.querySelectorAll("main section[id], main section.specs, main section.hero"));
    var sio = new IntersectionObserver(function (entries) {
      if (currentMode === "terminal") return;
      entries.forEach(function (entry) {
        var el = entry.target;
        var sid = el.id || (el.classList.contains("hero") ? "hero" : el.classList.contains("specs") ? "specs" : "section");
        var idx = secNodes.indexOf(el);
        if (entry.isIntersecting) {
          currentSection = sid;
          secEnterAt[sid] = Date.now();
          if (!secSeen[sid]) {
            secSeen[sid] = true;
            track("section_view", { section_id: sid, section_index: idx });
          }
        } else if (secEnterAt[sid]) {
          var dwell = Date.now() - secEnterAt[sid];
          secEnterAt[sid] = 0;
          if (dwell >= 2000 && !secDwellSent[sid]) {
            secDwellSent[sid] = true;
            track("section_dwell", { section_id: sid, dwell_ms: dwell });
          }
        }
      });
    }, { threshold: 0.3 });
    secNodes.forEach(function (n) { sio.observe(n); });
  }

  // Active visible engagement clock (15s, 30s, 60s, 120s, 300s, 600s)
  var activeSec = 0;
  var timeMilestones = { 15: 1, 30: 1, 60: 1, 120: 1, 300: 1, 600: 1 };
  setInterval(function () {
    if (document.hidden) return;
    activeSec++;
    if (timeMilestones[activeSec]) {
      track("time_on_app", {
        active_seconds: activeSec,
        current_mode: currentMode,
        current_section: currentMode === "terminal" ? "terminal" : currentSection,
        interactions_count: interactionsCount
      });
    }
  }, 1000);

  document.addEventListener("visibilitychange", function () {
    track("visibility_change", {
      visibility_state: document.hidden ? "hidden" : "visible",
      active_seconds_so_far: activeSec
    });
  });

  /* ── Google AdSense activation & ads_status health telemetry ── */
  var onPrajax = /(^|\.)prajax\.com$/i.test(location.hostname || "");
  var manualWraps = Array.prototype.slice.call(document.querySelectorAll("[data-ad-slot-wrap]"));
  if ((onPrajax && explicitAdSlot) || debugAds) {
    manualWraps.forEach(function (wrap) {
      var ins = wrap.querySelector("ins.adsbygoogle");
      if (ins && explicitAdSlot) ins.setAttribute("data-ad-slot", explicitAdSlot);
      wrap.hidden = false;
      if (debugAds && ins && !onPrajax) {
        ins.style.border = "1px dashed rgba(255,181,71,.35)";
      }
      try { (window.adsbygoogle = window.adsbygoogle || []).push({}); } catch (e) {}
    });
  }

  function reportAdsStatus(probeLabel) {
    var allIns = Array.prototype.slice.call(document.querySelectorAll("ins.adsbygoogle"));
    var autoPlaced = document.querySelectorAll(".google-auto-placed, ins.adsbygoogle[data-adsbygoogle-status]").length;
    var filled = allIns.filter(function (el) { return el.getAttribute("data-ad-status") === "filled"; }).length;
    var unfilled = allIns.filter(function (el) { return el.getAttribute("data-ad-status") === "unfilled"; }).length;
    // Collapse any unfilled manual ad wraps cleanly so empty whitespace never lingers
    manualWraps.forEach(function (w) {
      var ins = w.querySelector("ins.adsbygoogle");
      if (ins && ins.getAttribute("data-ad-status") === "unfilled" && !debugAds) w.hidden = true;
    });
    var abLoaded = !!(window.adsbygoogle && window.adsbygoogle.loaded);
    track("ads_status", {
      probe: probeLabel,
      adsense_client: "ca-pub-9338664150963158",
      on_prajax: onPrajax,
      adsbygoogle_loaded: abLoaded,
      auto_placed_count: autoPlaced,
      manual_slots_active: manualWraps.filter(function (w) { return !w.hidden; }).length,
      filled_count: filled,
      unfilled_count: unfilled,
      likely_adblock: onPrajax ? !abLoaded : false
    });
  }
  setTimeout(function () { reportAdsStatus("4s"); }, 4000);

  /* ── JS runtime error telemetry ── */
  window.addEventListener("error", function (e) {
    if (!e) return;
    track("js_error", {
      error_kind: "error",
      message: e.message || "unknown_error",
      source_file: (e.filename || "").split("/").pop(),
      line: e.lineno || 0
    });
  });
  window.addEventListener("unhandledrejection", function (e) {
    var reason = e && e.reason;
    track("js_error", {
      error_kind: "unhandledrejection",
      message: reason && reason.message ? reason.message : String(reason || "promise_rejection")
    });
  });

  /* ── Initial boot & direct #terminal route telemetry ── */
  var refDom = "direct";
  if (document.referrer) {
    try { refDom = new URL(document.referrer).hostname || "direct"; } catch (e) { refDom = "other"; }
  }
  track("app_boot_ready", {
    boot_ms: Math.round(((window.performance && performance.now) ? performance.now() : Date.now()) - bootT0),
    initial_mode: currentMode,
    referrer_domain: refDom,
    viewport_w: window.innerWidth || 0,
    viewport_h: window.innerHeight || 0,
    dpr: window.devicePixelRatio || 1
  });
  if (currentMode === "terminal") {
    setMode("terminal", "init_terminal");
  }
})();
