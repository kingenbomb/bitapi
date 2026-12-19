/* =====================================================================
   BitAPI Pure Particle Sculpture Engine v2
   - 100% 纯粒子构成 GPT / Claude / DeepSeek / Gemini 官方 SVG 精确轮廓（无实心图标遮挡）
   - 支持：首屏 Morphing 跨模型星云变形 + 周期性径向扩散波 + 鼠标透视倾斜与柔和斥力 + 点击大扩散
   - 严守性能规范：离屏 IntersectionObserver + visibilitychange 彻底停帧 + data-lite 三档降级
   ===================================================================== */
(function () {
  "use strict";

  var reduce = window.matchMedia("(prefers-reduced-motion: reduce)");

  var PALETTES_DARK = {
    bitapi:   ["#f4f7ff", "#a9c5ff", "#4f8cff", "#dce8ff"],
    openai:   ["#f4f7ff", "#cdd8f0", "#8eaaff", "#ffffff"],
    gpt:      ["#f4f7ff", "#cdd8f0", "#8eaaff", "#ffffff"],
    claude:   ["#d97757", "#f09c6d", "#ffd8b2", "#e8845a"],
    deepseek: ["#4d6bfe", "#73adff", "#a8e0ff", "#3f7cff"],
    gemini:   ["#4b8eff", "#8db8ff", "#c49bff", "#dce8ff"]
  };
  var PALETTES_LIGHT = {
    bitapi:   ["#0d111a", "#1e4fd6", "#2f62d8", "#111827"],
    openai:   ["#0f141e", "#1e2736", "#334155", "#090d14"],
    gpt:      ["#0f141e", "#1e2736", "#334155", "#090d14"],
    claude:   ["#b84418", "#cc5528", "#9a3412", "#d96b43"],
    deepseek: ["#143cd6", "#2557ee", "#0d2ea8", "#3b72ff"],
    gemini:   ["#1d4ed8", "#6d28d9", "#2563eb", "#4f46e5"]
  };
  function isDark() {
    return document.documentElement.classList.contains("dark");
  }
  function getPalette(k) {
    var map = isDark() ? PALETTES_DARK : PALETTES_LIGHT;
    return map[k] || map.gpt;
  }

  function normKey(k) {
    if (k === "openai") return "gpt";
    return k;
  }

  function getTier() {
    if (reduce.matches) return 2;
    var attr = Number(document.documentElement.getAttribute("data-lite"));
    return isNaN(attr) ? 0 : attr;
  }

  function getShapePath(key) {
    var k = normKey(key);
    if (k === "bitapi") {
      return "BITAPI_LOGO";
    }
    var shapes = window.BitAPIEngrave && window.BitAPIEngrave.shapes;
    return shapes && shapes[k] ? shapes[k].d : null;
  }

  function hexToRgb(hex) {
    var clean = hex.replace("#", "");
    var n = parseInt(clean, 16);
    return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
  }

  /* 从官方 SVG Path 离屏高精采样归一化点 [{x, y, nx, ny, edge}] (中心为 0,0，范围约 -0.5..0.5) */
  function samplePoints(d, targetCount, edgeRatio) {
    if (!d || (d !== "BITAPI_LOGO" && !window.Path2D)) return [];
    var off = document.createElement("canvas");
    var size = 200;
    off.width = size;
    off.height = size;
    var octx = off.getContext("2d", { willReadFrequently: true });
    if (!octx) return [];

    octx.clearRect(0, 0, size, size);
    if (d === "BITAPI_LOGO") {
      octx.save();
      var bScale = (size - 28) / 40;
      octx.translate(14 + (20 - 19.33) * bScale, 14 + (20 - 19.5) * bScale);
      octx.scale(bScale, bScale);
      octx.translate(7, 0);
      octx.transform(1, 0, Math.tan(-19 * Math.PI / 180), 1, 0, 0);
      octx.fillStyle = "#ffffff";
      function rRect(x, y, rw, rh, rr) {
        octx.beginPath();
        octx.moveTo(x + rr, y);
        octx.arcTo(x + rw, y, x + rw, y + rh, rr);
        octx.arcTo(x + rw, y + rh, x, y + rh, rr);
        octx.arcTo(x, y + rh, x, y, rr);
        octx.arcTo(x, y, x + rw, y, rr);
        octx.closePath();
        octx.fill();
      }
      rRect(5, 10, 8.5, 26, 3.4);
      rRect(16, 3, 8.5, 26, 3.4);
      rRect(27, 10, 8.5, 26, 3.4);
      octx.restore();
    } else {
      var pad = 18;
      var scale = (size - pad * 2) / 24;
      octx.save();
      octx.translate(pad, pad);
      octx.scale(scale, scale);
      var p2d = new Path2D(d);
      octx.fillStyle = "#ffffff";
      octx.fill(p2d);
      octx.lineWidth = 0.45;
      octx.strokeStyle = "#ffffff";
      octx.stroke(p2d);
      octx.restore();
    }

    var data = octx.getImageData(0, 0, size, size).data;
    var edgePts = [];
    var innerPts = [];
    var step = 2;

    for (var y = step; y < size - step; y += step) {
      for (var x = step; x < size - step; x += step) {
        var a = data[(y * size + x) * 4 + 3];
        if (a < 120) continue;
        var isEdge =
          data[((y - step) * size + x) * 4 + 3] < 90 ||
          data[((y + step) * size + x) * 4 + 3] < 90 ||
          data[(y * size + (x - step)) * 4 + 3] < 90 ||
          data[(y * size + (x + step)) * 4 + 3] < 90;
        var rx = x / size - 0.5;
        var ry = y / size - 0.5;
        var dist = Math.sqrt(rx * rx + ry * ry) || 0.0001;
        var pt = { x: rx, y: ry, nx: rx / dist, ny: ry / dist, r: dist, edge: isEdge };
        if (isEdge) edgePts.push(pt);
        else innerPts.push(pt);
      }
    }

    function spreadPick(arr, count) {
      var out = [];
      if (!arr.length || count <= 0) return out;
      if (arr.length <= count) return arr.slice();
      var stride = arr.length / count;
      for (var i = 0; i < count; i++) {
        out.push(arr[Math.floor(i * stride)]);
      }
      return out;
    }

    var eCount = Math.min(edgePts.length, Math.round(targetCount * (edgeRatio || 0.62)));
    var iCount = Math.min(innerPts.length, targetCount - eCount);
    var res = spreadPick(edgePts, eCount).concat(spreadPick(innerPts, iCount));
    if (res.length < targetCount && edgePts.length > eCount) {
      res = res.concat(spreadPick(edgePts, targetCount - res.length));
    }
    return res;
  }

  /* 通用纯粒子雕塑引擎（isHero=true 开启多模型 Morphing 与更高密度） */
  function createEngine(container, initialKey, opts) {
    opts = opts || {};
    var isHero = !!opts.hero;
    var tier = getTier();
    var phaseOffset = opts.phaseOffset || 0;

    var canvas = container.tagName === "CANVAS" ? container : document.createElement("canvas");
    if (container.tagName !== "CANVAS") {
      canvas.className = "particle-canvas";
      canvas.setAttribute("aria-hidden", "true");
      container.insertBefore(canvas, container.firstChild);
    }
    canvas.dataset.lite = String(tier);

    var ctx = canvas.getContext("2d");
    if (!ctx) return null;

    var currentKey = normKey(initialKey || "gpt");
    var count = isHero
      ? (tier === 1 ? 460 : 960)
      : (tier === 1 ? 260 : 540);
    var dustCount = isHero ? (tier === 1 ? 18 : 42) : (tier === 1 ? 8 : 18);

    /* 模块级缓存采样点；hero 预加载全部形状，卡片仅采样自身形状 */
    var sharedSamples = window.__bitapiSampleCache || (window.__bitapiSampleCache = {});
    var edgeRatio = isHero ? 0.64 : 0.66;
    var cache = {};
    var keysToLoad = isHero ? ["bitapi", "gpt", "claude", "deepseek", "gemini"] : [currentKey];
    keysToLoad.forEach(function (k) {
      var d = getShapePath(k);
      if (d) {
        var sk = k + ":" + count + ":" + edgeRatio;
        var pts = sharedSamples[sk] || (sharedSamples[sk] = samplePoints(d, count, edgeRatio));
        cache[k] = {
          pts: pts,
          rgb: getPalette(k).map(hexToRgb)
        };
      }
    });

    if (!cache[currentKey] || !cache[currentKey].pts.length) {
      if (container.tagName !== "CANVAS") canvas.remove();
      return null;
    }

    var w = 0, h = 0, dpr = 1, box = 200;
    var particles = [];
    var dust = [];
    var waves = []; /* { started, speed, maxR, amp, color } */
    var pointer = { x: -9999, y: -9999, tx: 0, ty: 0, sx: 0, sy: 0, active: false };
    var visible = false;
    var raf = 0;
    var lastFrame = 0;
    var lastWaveAt = 0;
    var autoWaveGap = isHero ? 3600 : 4200;

    function spawnWave(amp, maxRScale, strengthBurst) {
      var pal = getPalette(currentKey);
      waves.push({
        started: performance.now(),
        speed: isHero ? 0.28 : 0.22,
        maxR: box * (maxRScale || 0.92),
        amp: amp || (isHero ? 14 : 9),
        rgb: hexToRgb(pal[0])
      });
      if (waves.length > 3) waves.shift();

      if (strengthBurst) {
        var cx = w * 0.5, cy = h * 0.5;
        for (var i = 0; i < particles.length; i++) {
          var p = particles[i];
          var dx = p.x - cx;
          var dy = p.y - cy;
          var ang = Math.atan2(dy, dx) + (Math.random() - 0.5) * 0.45;
          var f = strengthBurst * (0.55 + Math.random() * 0.95);
          p.vx += Math.cos(ang) * f;
          p.vy += Math.sin(ang) * f;
        }
      }
    }

    function applyColors(key) {
      var entry = cache[key];
      if (!entry || !entry.rgb.length) return;
      var rgbList = entry.rgb;
      for (var i = 0; i < particles.length; i++) {
        var col = rgbList[i % rgbList.length];
        particles[i].tr = col[0];
        particles[i].tg = col[1];
        particles[i].tb = col[2];
      }
      for (var j = 0; j < dust.length; j++) {
        var dcol = rgbList[j % rgbList.length];
        dust[j].tr = dcol[0];
        dust[j].tg = dcol[1];
        dust[j].tb = dcol[2];
      }
    }

    function applyTargets(key, withBurst) {
      var entry = cache[key];
      if (!entry || !entry.pts.length) return;
      var pts = entry.pts;
      var rgbList = entry.rgb;
      for (var i = 0; i < particles.length; i++) {
        var p = particles[i];
        var t = pts[i % pts.length];
        p.tx = t.x;
        p.ty = t.y;
        p.nx = t.nx;
        p.ny = t.ny;
        p.edge = t.edge;
        var col = rgbList[i % rgbList.length];
        p.tr = col[0]; p.tg = col[1]; p.tb = col[2];
        p.tSize = t.edge
          ? (isHero ? 1.35 + Math.random() * 0.95 : 1.05 + Math.random() * 0.72)
          : (isHero ? 0.95 + Math.random() * 0.75 : 0.75 + Math.random() * 0.6);
        p.tAlpha = t.edge ? (0.76 + Math.random() * 0.24) : (0.34 + Math.random() * 0.36);
      }
      if (withBurst) {
        spawnWave(isHero ? 26 : 16, 1.15, isHero ? 11.5 : 7.5);
      }
    }

    function initParticles() {
      var entry = cache[currentKey];
      var pts = entry.pts;
      var rgbList = entry.rgb;
      particles = [];
      for (var i = 0; i < count; i++) {
        var t = pts[i % pts.length];
        var col = rgbList[i % rgbList.length];
        var ang = Math.random() * Math.PI * 2;
        var spread = box * (0.48 + Math.random() * 0.78);
        particles.push({
          x: w * 0.5 + Math.cos(ang) * spread,
          y: h * 0.5 + Math.sin(ang) * spread,
          vx: (Math.random() - 0.5) * 1.4,
          vy: (Math.random() - 0.5) * 1.4,
          tx: t.x, ty: t.y, nx: t.nx, ny: t.ny, edge: t.edge,
          r: col[0], g: col[1], b: col[2],
          tr: col[0], tg: col[1], tb: col[2],
          size: t.edge ? (isHero ? 1.4 : 1.1) : (isHero ? 1.0 : 0.8),
          tSize: t.edge
            ? (isHero ? 1.35 + Math.random() * 0.95 : 1.05 + Math.random() * 0.72)
            : (isHero ? 0.95 + Math.random() * 0.75 : 0.75 + Math.random() * 0.6),
          alpha: 0.25,
          tAlpha: t.edge ? (0.76 + Math.random() * 0.24) : (0.34 + Math.random() * 0.36),
          phase: Math.random() * Math.PI * 2,
          speed: 0.85 + Math.random() * 0.95
        });
      }
      dust = [];
      for (var j = 0; j < dustCount; j++) {
        var dcol = rgbList[j % rgbList.length];
        dust.push({
          x: Math.random() * w,
          y: Math.random() * h,
          vx: (Math.random() - 0.5) * 0.16,
          vy: -(0.06 + Math.random() * 0.18),
          size: 0.55 + Math.random() * 1.25,
          alpha: 0.08 + Math.random() * 0.22,
          r: dcol[0], g: dcol[1], b: dcol[2],
          tr: dcol[0], tg: dcol[1], tb: dcol[2],
          phase: Math.random() * Math.PI * 2
        });
      }
    }

    function resize() {
      var rect = (container.tagName === "CANVAS" ? container.parentElement || container : container).getBoundingClientRect();
      if (rect.width < 12 || rect.height < 12) return;
      w = rect.width;
      h = rect.height;
      dpr = getTier() === 1 ? 1 : Math.min(window.devicePixelRatio || 1, 2);
      canvas.width = Math.round(w * dpr);
      canvas.height = Math.round(h * dpr);
      canvas.style.width = w + "px";
      canvas.style.height = h + "px";
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      box = Math.min(w, h) * (isHero ? 0.94 : 0.74);
      if (!particles.length) initParticles();
      else if (getTier() >= 2) drawStaticFallback();
    }

    function drawStaticFallback() {
      if (!w || !h) resize();
      if (!w || !h) return;
      ctx.clearRect(0, 0, w, h);
      var entry = cache[currentKey];
      if (!entry) return;
      var cx = w * 0.5, cy = h * 0.5;
      var sDark = isDark();
      for (var i = 0; i < entry.pts.length; i++) {
        var pt = entry.pts[i];
        var col = entry.rgb[i % entry.rgb.length];
        ctx.fillStyle = "rgba(" + col[0] + "," + col[1] + "," + col[2] + "," + (pt.edge ? (sDark ? 0.85 : 0.96) : (sDark ? 0.42 : 0.68)) + ")";
        ctx.beginPath();
        ctx.arc(cx + pt.x * box, cy + pt.y * box, pt.edge ? (sDark ? 1.5 : 2.1) : (sDark ? 1.0 : 1.45), 0, Math.PI * 2);
        ctx.fill();
      }
    }

    function draw(now) {
      raf = 0;
      if (!visible || document.hidden) return;
      var curTier = getTier();
      if (curTier >= 2) { drawStaticFallback(); return; }

      var minGap = curTier === 1 ? 30 : 14;
      if (now - lastFrame < minGap) {
        raf = requestAnimationFrame(draw);
        return;
      }
      var dt = Math.min(32, now - (lastFrame || now)) / 16.67;
      lastFrame = now;

      if (!w || !h) resize();
      ctx.clearRect(0, 0, w, h);

      var time = now * 0.001 + phaseOffset;
      var cx = w * 0.5;
      var cy = h * 0.5;

      /* 自动周期性扩散呼吸波 */
      if (now - lastWaveAt > autoWaveGap) {
        lastWaveAt = now;
        spawnWave(isHero ? 15 : 10, 0.88, 0);
      }

      /* 鼠标平滑微倾斜（让图标“活”起来） */
      pointer.sx += (pointer.tx - pointer.sx) * 0.06;
      pointer.sy += (pointer.ty - pointer.sy) * 0.06;
      var tiltScaleX = 1 - Math.abs(pointer.sx) * 0.065;
      var rot = Math.sin(time * 0.45) * 0.032 + pointer.sx * 0.075;
      var cosR = Math.cos(rot), sinR = Math.sin(rot);
      var breath = 1 + Math.sin(time * 1.15) * 0.028;

      /* 背景深空微尘 */
      for (var j = 0; j < dust.length; j++) {
        var d = dust[j];
        d.x += d.vx * dt;
        d.y += d.vy * dt;
        if (d.y < -10) { d.y = h + 10; d.x = Math.random() * w; }
        if (d.x < -10) d.x = w + 10;
        if (d.x > w + 10) d.x = -10;
        var tw = 0.5 + 0.5 * Math.sin(time * 1.7 + d.phase);
        if (typeof d.tr === "number") {
          d.r += (d.tr - d.r) * 0.08 * dt;
          d.g += (d.tg - d.g) * 0.08 * dt;
          d.b += (d.tb - d.b) * 0.08 * dt;
        }
        ctx.fillStyle = "rgba(" + (d.r | 0) + "," + (d.g | 0) + "," + (d.b | 0) + "," + (d.alpha * tw).toFixed(3) + ")";
        ctx.beginPath();
        ctx.arc(d.x, d.y, Math.max(0.25, d.size), 0, Math.PI * 2);
        ctx.fill();
      }

      /* 绘制扩散波纹光环（极其克制、丝滑扩散） */
      var activeWaves = [];
      for (var wi = 0; wi < waves.length; wi++) {
        var wv = waves[wi];
        var age = now - wv.started;
        if (age < 0) age = 0;
        var wr = age * wv.speed;
        if (wr > 0.5 && wr < wv.maxR) {
          var progress = wr / wv.maxR;
          var wa = (1 - progress) * (1 - progress) * 0.28;
          ctx.strokeStyle = "rgba(" + wv.rgb[0] + "," + wv.rgb[1] + "," + wv.rgb[2] + "," + wa.toFixed(3) + ")";
          ctx.lineWidth = isHero ? 1.25 : 0.9;
          ctx.beginPath();
          ctx.arc(cx, cy, wr, 0, Math.PI * 2);
          ctx.stroke();
          activeWaves.push({ r: wr, amp: wv.amp * (1 - progress * 0.55) });
        }
      }
      waves = waves.filter(function (wv) { return (now - wv.started) * wv.speed < wv.maxR; });

      /* 粒子主雕塑 */
      var spring = 0.088 * dt;
      var damp = Math.pow(0.835, dt);
      var repulseR = isHero ? 92 : 68;
      var repulseR2 = repulseR * repulseR;
      var colorLerp = Math.min(1, 0.09 * dt);

      var dark = isDark();
      for (var i = 0; i < particles.length; i++) {
        var p = particles[i];

        /* 旋转 + 呼吸 + 微视差 */
        var lx = p.tx * box * breath * tiltScaleX;
        var ly = p.ty * box * breath;
        var gx = cx + lx * cosR - ly * sinR + pointer.sx * 10;
        var gy = cy + lx * sinR + ly * cosR + pointer.sy * 8;

        /* 柔美浮游漂移 */
        gx += Math.cos(time * p.speed + p.phase) * (p.edge ? 1.15 : 2.1);
        gy += Math.sin(time * p.speed * 1.15 + p.phase) * (p.edge ? 1.15 : 2.1);

        /* 扩散波径向推动 + 高光闪烁 */
        var boost = 0;
        if (activeWaves.length) {
          var pdx = gx - cx, pdy = gy - cy;
          var pdist = Math.sqrt(pdx * pdx + pdy * pdy) || 1;
          for (var ai = 0; ai < activeWaves.length; ai++) {
            var aw = activeWaves[ai];
            var diff = Math.abs(pdist - aw.r);
            if (diff < 28) {
              var k = 1 - diff / 28;
              gx += (pdx / pdist) * aw.amp * k;
              gy += (pdy / pdist) * aw.amp * k;
              boost = Math.max(boost, k * 0.42);
            }
          }
        }

        p.vx += (gx - p.x) * spring;
        p.vy += (gy - p.y) * spring;

        /* 鼠标流体拨开 + 微微旋涡 */
        if (pointer.active) {
          var mdx = p.x - pointer.x;
          var mdy = p.y - pointer.y;
          var md2 = mdx * mdx + mdy * mdy;
          if (md2 < repulseR2 && md2 > 0.1) {
            var md = Math.sqrt(md2);
            var f = (1 - md / repulseR) * (isHero ? 3.2 : 2.5) * dt;
            p.vx += (mdx / md) * f - (mdy / md) * f * 0.22;
            p.vy += (mdy / md) * f + (mdx / md) * f * 0.22;
            boost = Math.max(boost, (1 - md / repulseR) * 0.38);
          }
        }

        p.vx *= damp;
        p.vy *= damp;
        p.x += p.vx;
        p.y += p.vy;

        p.r += (p.tr - p.r) * colorLerp;
        p.g += (p.tg - p.g) * colorLerp;
        p.b += (p.tb - p.b) * colorLerp;
        p.size += (p.tSize - p.size) * colorLerp;
        p.alpha += (p.tAlpha - p.alpha) * colorLerp;

        var twk = dark ? (0.78 + 0.22 * Math.sin(time * 2.4 + p.phase)) : (0.9 + 0.1 * Math.sin(time * 2.4 + p.phase));
        var fa = Math.min(1, (dark ? p.alpha : Math.max(p.alpha * 1.45, p.edge ? 0.92 : 0.62)) * twk + boost);
        var fs = p.size + (dark ? 0 : (p.edge ? 0.62 : 0.45)) + boost * 1.1;

        ctx.fillStyle = "rgba(" + (p.r | 0) + "," + (p.g | 0) + "," + (p.b | 0) + "," + fa.toFixed(3) + ")";
        ctx.beginPath();
        ctx.arc(p.x, p.y, Math.max(0.25, fs), 0, Math.PI * 2);
        ctx.fill();
      }

      raf = requestAnimationFrame(draw);
    }

    function start() {
      if (!raf && visible && !document.hidden) {
        lastFrame = performance.now();
        if (!lastWaveAt) lastWaveAt = lastFrame - autoWaveGap + 900;
        raf = requestAnimationFrame(draw);
      }
    }
    function stop() {
      if (raf) {
        cancelAnimationFrame(raf);
        raf = 0;
      }
    }

    var host = container.tagName === "CANVAS" ? container.parentElement || container : container;
    function onMove(ev) {
      var rect = host.getBoundingClientRect();
      if (rect.width < 1 || rect.height < 1) return;
      pointer.x = ev.clientX - rect.left;
      pointer.y = ev.clientY - rect.top;
      pointer.tx = ((pointer.x / rect.width) - 0.5) * 2;
      pointer.ty = ((pointer.y / rect.height) - 0.5) * 2;
      pointer.active = true;
    }
    function onLeave() {
      pointer.active = false;
      pointer.tx = 0;
      pointer.ty = 0;
      pointer.x = -9999;
      pointer.y = -9999;
    }
    function onClick() {
      spawnWave(isHero ? 28 : 18, 1.22, isHero ? 12 : 8);
    }

    host.addEventListener("pointermove", onMove, { passive: true });
    host.addEventListener("pointerleave", onLeave, { passive: true });
    host.addEventListener("click", onClick);

    var ro = "ResizeObserver" in window ? new ResizeObserver(function () { resize(); }) : null;
    if (ro) ro.observe(host);

    var io = "IntersectionObserver" in window ? new IntersectionObserver(function (entries) {
      entries.forEach(function (en) {
        visible = en.isIntersecting;
        if (visible) {
          resize();
          if (getTier() >= 2) drawStaticFallback();
          else start();
        } else {
          stop();
        }
      });
    }, { threshold: 0.08 }) : null;
    if (io) io.observe(host);
    else { visible = true; resize(); start(); }

    var onVis = function () {
      if (document.hidden) stop();
      else start();
    };
    document.addEventListener("visibilitychange", onVis);

    var lastDark = isDark();
    var themeMo = "MutationObserver" in window ? new MutationObserver(function () {
      var nowDark = isDark();
      if (nowDark === lastDark) return;
      lastDark = nowDark;
      ["bitapi", "gpt", "claude", "deepseek", "gemini"].forEach(function (k) {
        if (cache[k]) cache[k].rgb = getPalette(k).map(hexToRgb);
      });
      applyColors(currentKey);
      if (getTier() >= 2) drawStaticFallback();
    }) : null;
    if (themeMo) themeMo.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });

    var api = {
      setModel: function (nextKey) {
        var nk = normKey(nextKey);
        if (!cache[nk]) return;
        var changed = nk !== currentKey;
        currentKey = nk;
        applyTargets(nk, true);
        if (changed && dust.length) {
          var drgb = cache[nk].rgb;
          for (var j = 0; j < dust.length; j++) {
            var c = drgb[j % drgb.length];
            dust[j].r = c[0]; dust[j].g = c[1]; dust[j].b = c[2];
          }
        }
        if (getTier() >= 2) drawStaticFallback();
      },
      burst: function () { onClick(); },
      destroy: function () {
        stop();
        host.removeEventListener("pointermove", onMove);
        host.removeEventListener("pointerleave", onLeave);
        host.removeEventListener("click", onClick);
        document.removeEventListener("visibilitychange", onVis);
        if (ro) ro.disconnect();
        if (io) io.disconnect();
        if (themeMo) themeMo.disconnect();
      }
    };
    return api;
  }

  function boot() {
    /* 1. 首屏全景纯粒子 Morphing 主舞台 */
    var heroCanvas = document.getElementById("hero-particles");
    if (heroCanvas && !heroCanvas.__engine) {
      heroCanvas.__engine = createEngine(heroCanvas, "bitapi", { hero: true, phaseOffset: 0 });
      window.BitAPIHeroParticles = heroCanvas.__engine;
    }

    /* 2. 四模型纯粒子卡片画廊（完全隐藏静态图标） */
    var stages = document.querySelectorAll(".model-stage");
    Array.prototype.forEach.call(stages, function (stage, idx) {
      if (stage.__engine) return;
      var eng = stage.querySelector("[data-engrave]");
      var key = (eng && eng.getAttribute("data-engrave")) || stage.getAttribute("data-particle-model");
      if (!key) return;
      stage.__engine = createEngine(stage, key, { hero: false, phaseOffset: idx * 1.35 });
    });
  }

  window.BitAPIParticles = { boot: boot, create: createEngine };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", boot);
  } else {
    boot();
  }
})();
