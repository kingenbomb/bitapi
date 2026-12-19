(() => {
  "use strict";

  const header = document.querySelector(".site-head");
  const menu = document.getElementById("menu");
  const navigation = document.getElementById("navigation");
  const faq = document.getElementById("faq");
  const art = document.querySelector(".hero-art");
  const reduced = matchMedia("(prefers-reduced-motion: reduce)");

  function toggleMenu(open) {
    menu.setAttribute("aria-expanded", String(open));
    menu.setAttribute("aria-label", open ? "关闭导航" : "打开导航");
    navigation.classList.toggle("open", open);
  }
  menu.addEventListener("click", e => {
    const open = !navigation.classList.contains("open");
    toggleMenu(open);
    if (open && !e.detail) navigation.querySelector("a:not([hidden])").focus();
  });
  header.addEventListener("focusout", e => {
    if (e.relatedTarget && !header.contains(e.relatedTarget)) toggleMenu(false);
  });
  document.addEventListener("click", e => {
    if (!header.contains(e.target) || e.target.closest("a")) toggleMenu(false);
  });
  document.addEventListener("keydown", e => {
    if (e.key === "Escape" && navigation.classList.contains("open")) {
      toggleMenu(false);
      menu.focus();
    }
  });
  matchMedia("(max-width: 900px)").addEventListener("change", () => toggleMenu(false));

  // The core hides sections after it receives the published site settings.
  const links = [...navigation.querySelectorAll('a[href^="#"]')];
  const sections = links.map(link => document.querySelector(link.hash));
  function activeLink() {
    header.classList.toggle("scrolled", window.scrollY > 4);
    const atEnd = window.scrollY + window.innerHeight >= document.documentElement.scrollHeight - 2;
    const edge = atEnd ? window.innerHeight : header.offsetHeight + 100;
    let current = 0;
    let closest = -Infinity;
    sections.forEach((section, i) => {
      if (section.hidden) return;
      const { top } = section.getBoundingClientRect();
      if (top <= edge && top > closest) {
        closest = top;
        current = i;
      }
    });
    if (!links[current].hasAttribute("aria-current")) {
      links.forEach(link => link.removeAttribute("aria-current"));
      links[current].setAttribute("aria-current", "location");
    }
  }
  function syncSections() {
    navigation.querySelector('[href="#faq"]').hidden = faq.hidden;
    menu.hidden = navigation.querySelectorAll("a:not([hidden])").length < 2;
    activeLink();
  }
  const visibility = new MutationObserver(syncSections);
  sections.forEach(section => visibility.observe(section, { attributes:true, attributeFilter:["hidden"] }));
  syncSections();
  window.addEventListener("scroll", activeLink, {passive:true});

  const nodes = [...document.querySelectorAll(".node[data-model]")];
  const info = art.querySelector(".route-info");
  const picker = document.getElementById("guide-model");
  const example = document.getElementById("example-model");
  const hookup = document.getElementById("hookup");
  const families = {
    openai: ["OpenAI", /gpt|openai|(?:^|\/)o[134](?:-|$)/i],
    claude: ["Claude", /claude|anthropic|opus|sonnet|haiku/i],
    deepseek: ["DeepSeek", /deepseek/i],
    gemini: ["Gemini", /gemini|learnlm/i]
  };
  const defaultNode = nodes.find(node => node.dataset.model === "bitapi");
  let activeNode;

  // Select only a chat model the server actually included in the SDK picker.
  // Dispatch the same event as a manual choice so the key and trial links stay in sync.
  function updateGuide() {
    if (!activeNode) return;
    const pair = families[activeNode.dataset.model];
    if (!pair) return;
    const [name, family] = pair;
    const match = !hookup.hidden && [...picker.options].find(option => family.test(option.value));
    info.querySelector("a").hidden = !match;
    if (match) {
      info.querySelector("span").textContent = match.value;
      picker.value = match.value;
      picker.dispatchEvent(new Event("change", { bubbles:true }));
    } else {
      const reason = hookup.hidden ? "模型目录未公开" : picker.disabled ? picker.options[0].text : "当前目录无匹配的对话模型";
      info.querySelector("span").textContent = name + " 路由演示 · " + reason;
    }
  }
  function selectNode(node) {
    activeNode = node === defaultNode ? null : node;
    for (const item of nodes) {
      const selected = item === (activeNode || defaultNode);
      item.setAttribute("aria-pressed", String(selected));
      const pulseEl = art.querySelector(".pulses ." + item.dataset.model);
      if (pulseEl) pulseEl.classList.toggle("on", selected);
    }
    info.hidden = !activeNode;
    window.BitAPIHeroParticles?.setModel(activeNode?.dataset.model || "bitapi");
    if (!activeNode) return;
    updateGuide();
    if (!reduced.matches) {
      art.querySelector(".crown").animate(
        [{transform:"translateY(0)"},{transform:"translateY(-18px)"},{transform:"translateY(0)"}],
        {duration:550,easing:"ease-in-out"}
      );
    }
  }
  nodes.forEach(node => node.addEventListener("click", () => {
    selectNode(node === activeNode ? null : node);
  }));
  info.querySelector("button").addEventListener("click", () => {
    activeNode.focus({preventScroll:true});
    selectNode(null);
  });

  function syncExample() {
    example.textContent = picker.value || "YOUR_MODEL_ID";
  }
  picker.addEventListener("change", e => {
    if (e.isTrusted && activeNode) selectNode(null);
    syncExample();
  });
  function syncCatalog() {
    if (hookup.hidden) {
      // The public endpoint is still copyable when the catalog is private.
      document.querySelector(".hero-copy").append(document.querySelector(".endpoint"));
    }
    updateGuide();
    syncExample();
  }
  const catalog = new MutationObserver(syncCatalog);
  catalog.observe(picker, {childList:true});
  catalog.observe(hookup, {attributes:true, attributeFilter:["hidden"]});
  syncCatalog();

  function rest() {
    art.style.removeProperty("--mx");
    art.style.removeProperty("--my");
  }
  art.addEventListener("pointermove", e => {
    if (reduced.matches || e.pointerType !== "mouse") return;
    const rect = art.getBoundingClientRect();
    art.style.setProperty("--mx", ((e.clientX - rect.left) / rect.width - .5) * 22 + "px");
    art.style.setProperty("--my", ((e.clientY - rect.top) / rect.height - .5) * 20 + "px");
  });
  art.addEventListener("pointerleave", rest);
  art.addEventListener("pointercancel", rest);
  reduced.addEventListener("change", rest);
})();
