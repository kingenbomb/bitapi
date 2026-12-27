(function () {
  "use strict";

  document.querySelectorAll("code").forEach((node) => {
    if (node.textContent.includes("https://YOUR_BITAPI_HOST/")) {
      node.textContent = node.textContent.replaceAll("https://YOUR_BITAPI_HOST/", location.origin + "/");
    }
  });

  const root = document.documentElement;
  const themeButton = document.getElementById("theme-toggle");
  const systemDark = window.matchMedia("(prefers-color-scheme: dark)");
  let savedTheme = null;
  try { savedTheme = localStorage.getItem("bitapi_theme"); } catch (_) { /* 私密模式仍可阅读。 */ }
  function applyTheme(dark) {
    root.classList.toggle("dark", dark);
    themeButton.setAttribute("aria-pressed", String(dark));
    themeButton.title = dark ? "切换浅色模式" : "切换深色模式";
  }
  applyTheme(savedTheme ? savedTheme === "dark" : systemDark.matches);
  themeButton.hidden = false;
  themeButton.addEventListener("click", () => {
    const dark = !root.classList.contains("dark");
    savedTheme = dark ? "dark" : "light";
    applyTheme(dark);
    try { localStorage.setItem("bitapi_theme", savedTheme); } catch (_) { /* 保留当前页选择。 */ }
  });
  systemDark.addEventListener("change", (event) => {
    if (!savedTheme) applyTheme(event.matches);
  });

  // 目录跟随正文，定位与原生锚点共用页头留出的距离。折叠说明也会改变章节位置。
  const chapters = Array.from(document.querySelectorAll(".guide-aside a"), link =>
    ({link, section: document.querySelector(link.hash)}));
  let current;
  function markChapter() {
    const offset = parseFloat(getComputedStyle(root).scrollPaddingTop) + 1;
    let next = chapters.findLast(({section}) => section.getBoundingClientRect().top <= offset);
    if (window.scrollY + window.innerHeight >= root.scrollHeight - 1) {
      // 页尾章节可能不足一屏，点击链接后优先保留仍可见的目标。
      next = chapters.find(({link, section}) =>
        link.hash === location.hash && section.getBoundingClientRect().top >= offset - 2) || chapters.at(-1);
    }
    if (next === current) return;
    current?.link.removeAttribute("aria-current");
    next?.link.setAttribute("aria-current", "location");
    current = next;
  }
  window.addEventListener("scroll", markChapter, {passive:true});
  window.addEventListener("hashchange", markChapter);
  window.addEventListener("resize", markChapter);
  document.addEventListener("toggle", markChapter, true);
  markChapter();

  // 匿名用户登录后回到密钥页；已登录用户直接进入密钥页。
  let hasToken = false;
  hasToken = document.cookie.split("; ").some((value) => value.startsWith("bitapi_csrf="));
  document.querySelectorAll("[data-key-link]").forEach((link) => {
    link.href = hasToken ? "/portal#/keys" : "/portal#/login?next=keys";
  });

  const status = document.getElementById("copy-status");
  let statusTimer;
  document.querySelectorAll("[data-copy]").forEach((button) => {
    button.hidden = false;
    const label = button.textContent;
    let buttonTimer;
    button.addEventListener("click", async () => {
      const target = document.getElementById(button.dataset.copy);
      if (!target) return;
      const content = target.textContent.trim();
      clearTimeout(statusTimer);
      clearTimeout(buttonTimer);
      try {
        if (navigator.clipboard && window.isSecureContext) {
          await navigator.clipboard.writeText(content);
        } else {
          const area = document.createElement("textarea");
          area.value = content;
          area.setAttribute("readonly", "");
          area.style.position = "fixed";
          area.style.opacity = "0";
          document.body.appendChild(area);
          try {
            area.select();
            if (!document.execCommand("copy")) throw new Error("copy failed");
          } finally {
            area.remove();
            button.focus({ preventScroll: true });
          }
        }
        button.textContent = "已复制";
        button.classList.add("is-copied");
        status.textContent = button.getAttribute("aria-label") + "：已复制";
        status.classList.add("visible");
      } catch (_) {
        button.textContent = label;
        button.classList.remove("is-copied");
        status.textContent = "浏览器未允许复制，请选中对应内容手动复制。";
        status.classList.add("visible");
      }
      buttonTimer = setTimeout(() => {
        button.textContent = label;
        button.classList.remove("is-copied");
      }, 2000);
      statusTimer = setTimeout(() => { status.classList.remove("visible"); status.textContent = ""; }, 3500);
    });
  });
})();
