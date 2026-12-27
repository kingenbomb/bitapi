/* 首屏、身份页和模型目录共用标志轮廓。仅在切换模型时绘制过渡帧。 */
(function () {
  "use strict";

  const root = document.documentElement;
  const reduce = matchMedia("(prefers-reduced-motion: reduce)");
  const inks = {
    bitapi: ["#195dc5", "#8db9ff"],
    gpt: ["#202938", "#e2e8f0"],
    claude: ["#b94e2f", "#f49b7e"],
    deepseek: ["#2853d4", "#82a5ff"],
    gemini: ["#3065c7", "#93bbff"]
  };
  const samples = new Map();

  // 每个像素对应一个网点。用覆盖率决定边缘网点的面积，缩放时轮廓不跳动。
  function sample(key, size) {
    const id = key + ":" + size;
    if (samples.has(id)) return samples.get(id);
    const mask = document.createElement("canvas");
    mask.width = mask.height = size;
    const ctx = mask.getContext("2d");
    if (!ctx) return null;
    ctx.translate(size / 2, size / 2);
    if (key === "bitapi") {
      // 与页头 40 × 40 的标志共用三条斜柱，按最外两柱的包围盒居中。
      const skew = Math.tan(-19 * Math.PI / 180);
      const scale = size * 0.88 / 40;
      ctx.scale(scale, scale);
      ctx.transform(1, 0, skew, 1, -20.25 - 23 * skew, -19.5);
      for (const [x, y] of [[5, 10], [16, 3], [27, 10]]) {
        ctx.roundRect(x, y, 8.5, 26, 3.4);
      }
      ctx.fill();
    } else {
      const shape = window.BitAPIEngrave?.shapes[key];
      if (!shape?.d) return null;
      const scale = size * 0.82 / 24;
      ctx.scale(scale, scale);
      ctx.translate(-12, -12);
      ctx.fill(new Path2D(shape.d));
    }
    const data = ctx.getImageData(0, 0, size, size).data;
    const radii = new Float32Array(size * size);
    for (let i = 0; i < radii.length; i++) {
      const tone = key === "bitapi" ? 0.29 + 0.2 * i / radii.length : 0.44;
      radii[i] = tone * Math.sqrt(data[i * 4 + 3] / 255);
    }
    samples.set(id, radii);
    return radii;
  }

  function createEngine(container, initialKey, { hero = false } = {}) {
    const embedded = container.tagName === "CANVAS";
    const host = embedded ? container.parentElement : container;
    const canvas = embedded ? container : document.createElement("canvas");
    const ctx = canvas.getContext("2d");
    const lite = root.dataset.lite === "1";
    const size = hero ? (lite ? 40 : 56) : 32;
    const normalize = key => key === "openai" ? "gpt" : key;
    let key = normalize(initialKey || "gpt");
    let target = sample(key, size);
    if (!ctx || !target) return null;
    if (!embedded) {
      canvas.className = "particle-canvas";
      canvas.setAttribute("aria-hidden", "true");
      host.prepend(canvas);
    }

    const radii = target.slice();
    let frame = 0;

    function draw() {
      const { width, height } = canvas;
      const pitch = Math.min(width, height) * (hero ? 0.96 : 0.88) / size;
      const left = (width - (size - 1) * pitch) / 2;
      const top = (height - (size - 1) * pitch) / 2;
      ctx.clearRect(0, 0, width, height);
      ctx.fillStyle = inks[key][root.classList.contains("dark") ? 1 : 0];
      ctx.beginPath();
      for (let i = 0; i < radii.length; i++) {
        const r = radii[i] * pitch;
        if (r < 0.25) continue;
        const x = left + (i % size) * pitch;
        const y = top + Math.floor(i / size) * pitch;
        ctx.moveTo(x + r, y);
        ctx.arc(x, y, r, 0, 2 * Math.PI);
      }
      ctx.fill();
    }

    function resize() {
      const { width, height } = host.getBoundingClientRect();
      if (!width || !height) return;
      const dpr = lite ? 1 : Math.min(window.devicePixelRatio || 1, 2);
      canvas.width = Math.round(width * dpr);
      canvas.height = Math.round(height * dpr);
      draw();
    }

    function finish() {
      cancelAnimationFrame(frame);
      frame = 0;
      radii.set(target);
      draw();
    }

    function setModel(value) {
      const next = normalize(value);
      if (next === key) return;
      const shape = sample(next, size);
      if (!shape) return;
      target = shape;
      key = next;
      if (reduce.matches || root.dataset.lite === "2" || document.hidden) return finish();

      // 快速连续切换从当前帧接续，网点位置固定，按列依次更新轮廓。
      cancelAnimationFrame(frame);
      const start = performance.now();
      const from = radii.slice();
      function step(now) {
        const elapsed = now - start;
        if (elapsed >= 280) return finish();
        for (let i = 0; i < radii.length; i++) {
          const delay = 80 * (i % size) / (size - 1);
          const progress = Math.min(1, Math.max(0, (elapsed - delay) / 200));
          radii[i] = target[i] + (from[i] - target[i]) * (1 - progress) ** 3;
        }
        draw();
        frame = requestAnimationFrame(step);
      }
      frame = requestAnimationFrame(step);
    }

    function settle() {
      if (frame && (reduce.matches || document.hidden)) finish();
    }
    const theme = new MutationObserver(draw);
    theme.observe(root, { attributes: true, attributeFilter: ["class"] });
    const bounds = new ResizeObserver(resize);
    bounds.observe(host);
    reduce.addEventListener("change", settle);
    document.addEventListener("visibilitychange", settle);
    return {
      setModel,
      destroy() {
        cancelAnimationFrame(frame);
        theme.disconnect();
        bounds.disconnect();
        reduce.removeEventListener("change", settle);
        document.removeEventListener("visibilitychange", settle);
        if (!embedded) canvas.remove();
      }
    };
  }

  function boot() {
    const canvas = document.getElementById("hero-particles");
    if (canvas && !canvas.__engine) {
      canvas.__engine = createEngine(canvas, "bitapi", { hero: true });
      window.BitAPIHeroParticles = canvas.__engine;
    }
    for (const stage of document.querySelectorAll(".model-stage")) {
      if (stage.__engine) continue;
      const key = stage.querySelector("[data-engrave]")?.dataset.engrave || stage.dataset.particleModel;
      if (key) stage.__engine = createEngine(stage, key);
    }
  }

  window.BitAPIParticles = { boot, create: createEngine };
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", boot);
  else boot();
})();
