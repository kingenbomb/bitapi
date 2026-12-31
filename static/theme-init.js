try {
  if (localStorage.getItem("bitapi_theme") === "dark") document.documentElement.classList.add("dark");
} catch (e) {}

// All segment groups (including lazy pages) move the highlight, never the label.
(() => {
  const active = ":scope > :is(button[aria-pressed=true],button[aria-selected=true],.n-radio-button--checked)";
  const motions = new WeakMap();
  function move(group, previous) {
    const item = group.querySelector(active);
    motions.get(group)?.cancel();
    if (!item || item === previous || !group.isConnected ||
        !window.KeyframeEffect || !("pseudoElement" in KeyframeEffect.prototype) ||
        matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    const from = previous.getBoundingClientRect();
    const to = item.getBoundingClientRect();
    if (!from.width || !to.width) return;
    const dx = from.left - to.left + (from.width - to.width) / 2;
    const dy = from.top - to.top + (from.height - to.height) / 2;
    const travel = Math.hypot(dx, dy);
    const stretch = 1 + Math.min(.52, travel / to.width * .29);
    const pill = item.animate([
      { transform: `translate(${dx}px,${dy}px) scale(${from.width / to.width},${from.height / to.height})` },
      { transform: `translate(${dx*.48}px,${dy*.48}px) scale(${stretch},.94)`, offset:.36 },
      { transform: "scale(.94,1.04)", offset:.79 },
      { transform: "none" },
    ], { pseudoElement:"::before", duration:330, easing:"cubic-bezier(.23,.78,.22,1)" });
    motions.set(group, pill);
  }

  // Commit-based selection also covers async route changes, browser history
  // and guarded navigation without animating a cancelled click.
  if (window.MutationObserver) new MutationObserver(changes => {
    for (const {target:item, oldValue} of changes) {
      if (oldValue === "true" && item.parentElement?.classList.contains("rubber-segment"))
        move(item.parentElement, item);
    }
  }).observe(document, {subtree:true, attributes:true, attributeOldValue:true,
    attributeFilter:["aria-pressed","aria-selected"]});

  // Naive UI radio buttons use a checked class instead of aria-pressed.
  document.addEventListener("click", event => {
    if (!event.target.matches("input[type=radio]")) return;
    const group = event.target.closest(".n-radio-group--button-group");
    const previous = group?.querySelector(active);
    if (previous) requestAnimationFrame(() => move(group, previous));
  }, true);

  document.addEventListener("keydown", event => {
    if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey ||
        !["ArrowLeft","ArrowRight","Home","End"].includes(event.key)) return;
    const item = event.target;
    if (!item.matches(".rubber-segment > button")) return;
    const buttons = [...item.parentElement.querySelectorAll(":scope > button:enabled")]
      .filter(el => el.getClientRects().length && el.getAttribute("aria-disabled") !== "true");
    const index = buttons.indexOf(item);
    if (index < 0) return;
    const next = event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1 :
      (index + (event.key === "ArrowRight" ? 1 : -1) + buttons.length) % buttons.length;
    event.preventDefault();
    buttons[next].focus();
    if (buttons[next] !== item) buttons[next].click();
  });
})();
