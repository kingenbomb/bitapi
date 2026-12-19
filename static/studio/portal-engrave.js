/* =====================================================================
   控制台 · 四模型官方刻印挂载（无侵入、零定时器风暴、合法语义容器）
   只挂载在登录页 .auth-scene / .auth-sky / .authwrap 等非交互容器里，
   绝不向 <button> 或 <ul> 内部插入 <div>。
   ===================================================================== */
(function () {
  "use strict";

  var MODELS = [
    { key: "gpt", name: "GPT" },
    { key: "claude", name: "Claude" },
    { key: "deepseek", name: "DeepSeek" },
    { key: "gemini", name: "Gemini" }
  ];

  var scanTimer = 0;
  var activeStageEngine = null;

  function cleanupStage() {
    if (activeStageEngine && typeof activeStageEngine.destroy === "function") {
      try { activeStageEngine.destroy(); } catch (_) {}
      activeStageEngine = null;
    }
  }

  function isLoginRoute() {
    var h = (location.hash || "").toLowerCase();
    if (h && h !== "#/" && h !== "#") {
      return h.indexOf("#/login") === 0 || h.indexOf("#/register") === 0;
    }
    return !!document.querySelector(".authwrap");
  }

  function strip() {
    var box = document.createElement("div");
    box.className = "studio-engrave-strip";
    box.setAttribute("aria-hidden", "true");
    MODELS.forEach(function (model) {
      var cell = document.createElement("div");
      cell.className = "engrave";
      cell.setAttribute("data-engrave", model.key);
      cell.setAttribute("data-auto", "manual");
      cell.setAttribute("data-duration", "1400");
      box.appendChild(cell);
    });
    return box;
  }

  function mountNode(host, position) {
    if (!host) return false;
    if (host.querySelector(":scope > .studio-engrave-strip")) return true;
    /* 在 .auth-sky 原 C 位挂载 bit-api 官方纯粒子雕塑，填补留白重心 */
    var sky = host.querySelector(".auth-sky") || host;
    if (!sky.querySelector(":scope > .auth-particle-stage")) {
      var stage = document.createElement("div");
      stage.className = "auth-particle-stage";
      stage.setAttribute("aria-hidden", "true");
      sky.appendChild(stage);
      if (window.BitAPIParticles && typeof window.BitAPIParticles.create === "function") {
        cleanupStage();
        activeStageEngine = window.BitAPIParticles.create(stage, "bitapi", { hero: true, phaseOffset: 0 });
        stage.__engine = activeStageEngine;
      }
    }
    var box = strip();
    if (position === "prepend") host.insertBefore(box, host.firstChild);
    else host.appendChild(box);
    if (window.BitAPIEngrave && typeof window.BitAPIEngrave.boot === "function") {
      window.BitAPIEngrave.boot(box);
      var cells = box.querySelectorAll("[data-engrave]");
      requestAnimationFrame(function () {
        var t0 = performance.now();
        Array.prototype.forEach.call(cells, function (cell) {
          window.BitAPIEngrave.play(cell, { duration: 1400, startTime: t0, sync: true });
        });
      });
    }
    return true;
  }

  function mountLogin() {
    var wrap = document.querySelector(".authwrap");
    if (!wrap) return false;
    var scene = wrap.querySelector(".auth-scene") || wrap.querySelector(".auth-sky");
    if (scene) return mountNode(scene, "append");
    return mountNode(wrap, "prepend");
  }

  function scan() {
    scanTimer = 0;
    if (!isLoginRoute()) {
      cleanupStage();
      return;
    }
    mountLogin();
  }

  function scheduleScan(delay) {
    if (scanTimer) return;
    scanTimer = window.setTimeout(scan, typeof delay === "number" ? delay : 180);
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", function () { scheduleScan(60); });
  } else {
    scheduleScan(60);
  }

  if ("MutationObserver" in window) {
    var root = document.getElementById("app") || document.body;
    var mo = new MutationObserver(function () {
      if (!isLoginRoute()) {
        if (activeStageEngine) cleanupStage();
        return;
      }
      if (!document.querySelector(".studio-engrave-strip")) scheduleScan(160);
    });
    mo.observe(root, { childList: true, subtree: true });
  }

  window.addEventListener("hashchange", function () { scheduleScan(160); });
})();
