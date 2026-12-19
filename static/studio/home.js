/* =====================================================================
   bit-api 首页 · Studio UI
   滚动：Lenis（CDN 失败即退回原生滚动）。
   动效：进场揭示 + 路由枢纽光点（全页唯一循环动效）。
   性能：startTier() / makeTierWatch() 三档降级，档位写入 data-lite。
   ===================================================================== */
(function () {
  "use strict";

  var root = document.documentElement;
  var reduced = matchMedia("(prefers-reduced-motion: reduce)");
  var art = document.querySelector(".hero-art");
  var hub = document.getElementById("hub");
  var meta = document.getElementById("route-meta");
  var flow = document.getElementById("flow");

  /* ---------------- 性能分档 ---------------- */
  function startTier() {
    try {
      var c = document.createElement("canvas");
      var gl = c.getContext("webgl") || c.getContext("experimental-webgl");
      if (!gl) return 1;
      var ext = gl.getExtension("WEBGL_debug_renderer_info");
      var r = ext ? String(gl.getParameter(ext.UNMASKED_RENDERER_WEBGL)) : "";
      var lose = gl.getExtension("WEBGL_lose_context");
      if (lose) lose.loseContext();
      if (/swiftshader|llvmpipe|basic render|software/i.test(r)) return 1;
    } catch (e) { return 1; }
    if ((navigator.hardwareConcurrency || 8) <= 2) return 1;
    if ((navigator.deviceMemory || 8) <= 2) return 1;
    if (matchMedia("(prefers-reduced-motion: reduce)").matches) return 2;
    return 0;
  }
  /* 取帧间隔中位数，只降不升；可见性切换时重置 last 避免假掉帧 */
  var watchLast = 0;
  function makeTierWatch(getTier, setTier) {
    var buf = []; var warm = performance.now() + 1000;
    return function onFrame(now) {
      if (watchLast && now > warm) {
        buf.push(now - watchLast);
        if (buf.length >= 40) {
          var m = buf.sort(function (a, b) { return a - b; })[20]; buf.length = 0;
          var t = getTier();
          if (t === 0 && m > 24) setTier(1);
          else if (t === 1 && m > 45) setTier(2);
        }
      }
      watchLast = now;
    };
  }
  document.addEventListener("visibilitychange", function () { watchLast = 0; });

  var tier = startTier();
  function applyTier(next) {
    if (next === tier) return;
    tier = next;
    root.setAttribute("data-lite", String(tier));
    if (hub) hub.setAttribute("data-lite", String(tier));
    if (tier === 2) { flowOn = false; if (flow) flow.classList.remove("on"); }
  }
  root.setAttribute("data-lite", String(tier));
  if (hub) hub.setAttribute("data-lite", String(tier));

  /* ---------------- 进场揭示 ----------------
     只有 JS 确认要播时才加 .js-reveal；脚本不执行或中途出错，内容永远可见。 */
  root.classList.add("js-reveal");
  var reveals = Array.prototype.slice.call(document.querySelectorAll(".rv"));
  function revealAll() {
    reveals.forEach(function (el) { el.classList.add("in"); });
  }
  if (!("IntersectionObserver" in window) || reduced.matches) {
    revealAll();
  } else {
    var io = new IntersectionObserver(function (entries) {
      entries.forEach(function (en) {
        if (en.isIntersecting) { en.target.classList.add("in"); io.unobserve(en.target); }
      });
    }, { rootMargin: "0px 0px 40px 0px", threshold: 0.01 });
    reveals.forEach(function (el) { io.observe(el); });
    /* 兜底：观察器失效或快速滚动时，滚过的位置绝不会停在空白 */
    var onScrollFallback = function () {
      var h = window.innerHeight;
      var left = 0;
      reveals.forEach(function (el) {
        if (el.classList.contains("in")) return;
        var r = el.getBoundingClientRect();
        if (r.top < h + 60 && r.bottom > -60) { el.classList.add("in"); io.unobserve(el); }
        else left++;
      });
      if (!left) window.removeEventListener("scroll", onScrollFallback);
    };
    window.addEventListener("scroll", onScrollFallback, { passive: true });
    window.setTimeout(onScrollFallback, 80);
  }

  /* ---------------- Lenis 惯性滚动 ----------------
     CDN 失败不阻塞任何内容，只是没有惯性。 */
  var lenis = null;
  var lenisTimer = 0;
  function initLenis() {
    if (lenis || reduced.matches || !window.Lenis) return;
    try {
      lenis = new window.Lenis({ duration: 1.05, smoothWheel: true, touchMultiplier: 1.4 });
      root.classList.add("has-lenis");
      if (lenisTimer) { clearTimeout(lenisTimer); lenisTimer = 0; }
      ensureLoop();
    } catch (e) { lenis = null; }
  }
  initLenis();
  window.addEventListener("load", initLenis);
  lenisTimer = window.setTimeout(initLenis, 1600);

  /* 站内锚点：有 Lenis 走 lenis.scrollTo，没有就走原生平滑滚动 */
  document.addEventListener("click", function (e) {
    var t = e.target instanceof Element ? e.target : null;
    var a = t && t.closest('a[href^="#"]');
    if (!a) return;
    var href = a.getAttribute("href");
    if (!href || href.length < 2) return;
    var target = document.querySelector(href);
    if (!target) return;
    e.preventDefault();
    if (lenis) lenis.scrollTo(target, { offset: -60 });
    else target.scrollIntoView({ behavior: reduced.matches ? "auto" : "smooth", block: "start" });
  });

  /* ---------------- 路由枢纽 ---------------- */
  var MODELS = {
    bitapi: { name: "bit-api", proto: "OpenAI / Anthropic 双协议" },
    openai: { name: "OpenAI", proto: "OpenAI 兼容" },
    claude: { name: "Claude", proto: "Anthropic 兼容" },
    gemini: { name: "Gemini", proto: "OpenAI 兼容" },
    deepseek: { name: "DeepSeek", proto: "OpenAI 兼容" }
  };
  var livePaths = {};
  Array.prototype.forEach.call(document.querySelectorAll(".wire-live"), function (p) {
    livePaths[p.getAttribute("data-model")] = p;
  });
  var flowOn = false;
  var path = null;
  var length = 0;
  var activeModel = null;

  var vendorFirstId = {};
  function setMeta(key) {
    if (!meta) return;
    meta.textContent = "";
    if (!key || !MODELS[key]) {
      meta.textContent = "点左侧切换模型，或点击画布扩散粒子。";
      return;
    }
    var m = MODELS[key];
    var example = document.getElementById("example-model");
    var fallbackId = (example && example.textContent.trim()) || "YOUR_MODEL_ID";
    var modelId = vendorFirstId[key] || fallbackId;
    var b = document.createElement("b");
    b.textContent = m.name;
    meta.appendChild(b);
    meta.appendChild(document.createTextNode(" · 协议 " + m.proto + " · Base URL "));
    var c1 = document.createElement("code");
    c1.textContent = location.origin + "/v1";
    meta.appendChild(c1);
    meta.appendChild(document.createTextNode(" · 模型 ID "));
    var c2 = document.createElement("code");
    c2.textContent = modelId;
    meta.appendChild(c2);
  }

  function select(model) {
    activeModel = model || null;
    Object.keys(livePaths).forEach(function (key) {
      livePaths[key].classList.toggle("on", key === model);
    });
    setMeta(model);
    if (model && window.BitAPIHeroParticles && typeof window.BitAPIHeroParticles.setModel === "function") {
      window.BitAPIHeroParticles.setModel(model);
    }
    if (model && flow && livePaths[model]) {
      path = livePaths[model];
      try { length = path.getTotalLength(); } catch (e) { length = 0; }
      flowOn = tier !== 2 && length > 0;
      flow.classList.toggle("on", flowOn);
      if (flowOn) ensureLoop();
    } else {
      flowOn = false;
      if (flow) flow.classList.remove("on");
    }
  }

  /* 监听 #example-model 异步变化，避免路由状态栏永久停留在 YOUR_MODEL_ID */
  var exampleNode = document.getElementById("example-model");
  if (exampleNode && "MutationObserver" in window) {
    new MutationObserver(function () {
      if (activeModel) setMeta(activeModel);
    }).observe(exampleNode, { childList: true, characterData: true, subtree: true });
  }

  /* 节点按钮的 aria-pressed 由 ui/home.js 维护，这里跟随最终状态同步粒子舞台与状态行。 */
  var nodes = Array.prototype.slice.call(document.querySelectorAll(".node[data-model]"));
  nodes.forEach(function (node) {
    node.addEventListener("click", function () {
      var model = node.getAttribute("data-model");
      queueMicrotask(function () {
        var pressed = node.getAttribute("aria-pressed") === "true";
        select(pressed ? model : null);
      });
    });
  });
  setMeta("bitapi");

  /* ---------------- 四个模型：目录里的真实型号与单价 ---------------- */
  var VENDORS = {
    openai: /openai|gpt|chatgpt|(?:^|\/)o[134](?:-|$)/i,
    claude: /claude|anthropic|opus|sonnet|haiku/i,
    deepseek: /deepseek/i,
    gemini: /gemini|learnlm/i
  };
  function money(value) {
    var s = value >= 1 ? value.toFixed(2) : value.toFixed(4);
    return "$" + s.replace(/(\.\d*?)0+$/, "$1").replace(/\.$/, "");
  }
  function fillModelLists(data) {
    if (!data || !Array.isArray(data.data)) {
      throw new Error("Invalid /api/models payload");
    }
    var rows = data.data;
    var multiplier = Number.isFinite(data.rate_multiplier) ? data.rate_multiplier : 1;
    var free = data.policy === "free";
    var priceVisible = !data.price_access || data.price_access === "visible";
    Array.prototype.forEach.call(document.querySelectorAll(".model-card"), function (card) {
      var vendor = card.getAttribute("data-vendor");
      var re = VENDORS[vendor];
      var list = card.querySelector(".model-list");
      if (!list || !re) return;
      var hits = rows.filter(function (row) {
        if (!row || row.chat === false) return false;
        var variants = row.variants && row.variants.length ? row.variants : [row];
        return variants.some(function (v) { return v && v.chat !== false && re.test(String(v.model || "")); });
      }).slice(0, 3);
      if (hits.length) {
        vendorFirstId[vendor] = hits[0].model || (hits[0].variants && hits[0].variants[0] && hits[0].variants[0].model) || "";
        if (activeModel === vendor) setMeta(vendor);
      }
      list.textContent = "";
      if (!hits.length) {
        var empty = document.createElement("li");
        empty.className = "caption";
        empty.textContent = "目录里暂时没有这个系列";
        list.appendChild(empty);
        return;
      }
      hits.forEach(function (row) {
        var li = document.createElement("li");
        var name = document.createElement("span");
        name.textContent = row.title || row.model;
        li.appendChild(name);
        if (priceVisible) {
          var price = document.createElement("b");
          if (row.billing_mode === "token" && Number.isFinite(row.input_price) && row.input_price >= 0) {
            price.textContent = money(free ? 0 : row.input_price * multiplier) + " / 1M";
          } else if (row.billing_mode === "request") {
            price.textContent = "按次计费";
          } else {
            price.textContent = "—";
          }
          li.appendChild(price);
        } else if (data.price_access === "login") {
          var hint = document.createElement("b");
          hint.textContent = "登录看价";
          li.appendChild(hint);
        }
        list.appendChild(li);
      });
    });
  }
  function modelListsFailed(err) {
    if (err && typeof console !== "undefined" && console.warn) {
      console.warn("[studio] /api/models failed:", err);
    }
    Array.prototype.forEach.call(document.querySelectorAll(".model-list"), function (list) {
      list.textContent = "";
      var li = document.createElement("li");
      li.className = "caption";
      li.textContent = "目录暂时读不到";
      list.appendChild(li);
    });
  }
  var sitePromise = window.__bitapiSitePromise || fetch("/api/site", { headers: { accept: "application/json" } })
    .then(function (r) { return r.ok ? r.json() : null; });
  sitePromise
    .then(function (site) {
      if (site && site.features && site.features.public_models === false) {
        var sc = document.querySelector(".showcase");
        if (sc) sc.hidden = true;
        return null;
      }
      var modelsPromise = window.__bitapiModelsPromise || (window.__bitapiModelsPromise = fetch("/api/models", { headers: { accept: "application/json" } })
        .then(function (response) {
          if (!response.ok) throw new Error("HTTP " + response.status);
          return response.json();
        }));
      return modelsPromise.then(fillModelLists);
    })
    .catch(modelListsFailed);

  /* ---------------- 主循环（按需运行，空闲停帧） ---------------- */
  var inView = true;
  var mainRaf = 0;
  var hubVisible = !!(hub && hub.getBoundingClientRect().width > 2 && getComputedStyle(hub).opacity !== "0");
  function needsLoop() {
    if (document.hidden || tier === 2) return false;
    return !!lenis || (inView && hubVisible && flowOn && path && flow && length > 0);
  }
  function ensureLoop() {
    if (!mainRaf && needsLoop()) {
      mainRaf = requestAnimationFrame(frame);
    }
  }
  if (art && "IntersectionObserver" in window) {
    new IntersectionObserver(function (entries) {
      inView = entries[0].isIntersecting;
      if (inView) ensureLoop();
    }, { threshold: 0 }).observe(art);
  }
  document.addEventListener("visibilitychange", function () {
    if (!document.hidden) ensureLoop();
  });
  var tierWatch = makeTierWatch(function () { return tier; }, applyTier);
  var lastFrame = 0;
  function frame(now) {
    mainRaf = 0;
    if (document.hidden) return;
    if (lenis) lenis.raf(now);
    if (inView && hubVisible && tier !== 2 && flowOn && path && flow && length > 0) {
      /* 先采样真实帧间隔，再做一档 30fps 节流，避免人为限速污染降级阈值 */
      tierWatch(now);
      if (!(tier === 1 && now - lastFrame < 32)) {
        lastFrame = now;
        var t = (now / 2600) % 1;
        var pt = path.getPointAtLength(t * length);
        flow.setAttribute("cx", pt.x);
        flow.setAttribute("cy", pt.y);
      }
    }
    if (needsLoop()) mainRaf = requestAnimationFrame(frame);
  }
  ensureLoop();
})();
