/* 首页滚动、入场动效和模型目录。选中状态和接入示例由 ui/home.js 统一更新。 */
(function () {
  "use strict";

  var root = document.documentElement;
  var reduced = matchMedia("(prefers-reduced-motion: reduce)");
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
  root.setAttribute("data-lite", String(startTier()));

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

  // Lenis 随页面发布。低动态偏好或组件不可用时沿用原生滚动。
  var lenis = null;
  if (!reduced.matches && window.Lenis) {
    lenis = new window.Lenis({ duration: 1.05, smoothWheel: true, touchMultiplier: 1.4, autoRaf: true });
    root.classList.add("has-lenis");
  }

  /* 站内锚点：有 Lenis 走 lenis.scrollTo，没有就走原生平滑滚动 */
  document.addEventListener("click", function (e) {
    var t = e.target instanceof Element ? e.target : null;
    var a = t && t.closest('a[href^="#"]');
    if (!a) return;
    var href = a.getAttribute("href");
    if (!href || href.length < 2) return;
    var target = document.getElementById(href.slice(1));
    if (!target) return;
    e.preventDefault();
    if (lenis) lenis.scrollTo(target, { offset: -60 });
    else target.scrollIntoView({ behavior: reduced.matches ? "auto" : "smooth", block: "start" });
  });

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
          if (free || row.billing_mode === "free") {
            price.textContent = "免费";
          } else if (row.billing_mode === "token" && Number.isFinite(row.input_price) && row.input_price >= 0) {
            price.textContent = "输入 " + money(row.input_price * multiplier) + " / 1M";
          } else if (row.billing_mode === "per_request") {
            price.textContent = Number.isFinite(row.per_request_price) ? money(row.per_request_price * multiplier) + " / 次" : "按次计费";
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

})();
