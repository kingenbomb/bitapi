try {
  if (localStorage.getItem("bitapi_theme") === "dark") document.documentElement.classList.add("dark");
} catch (e) {}

// 事件委托也覆盖延迟载入的控制台页面。原生 radio 的方向键会派发 click。
document.addEventListener("click", event => {
  const item = event.target.closest("button, label.n-radio-button");
  const group = item?.parentElement;
  if (!group?.matches(".rubber-segment,.n-radio-group--button-group") ||
      (item.tagName === "LABEL" && event.target.tagName !== "INPUT") ||
      !window.KeyframeEffect || !("pseudoElement" in KeyframeEffect.prototype) ||
      matchMedia("(prefers-reduced-motion: reduce)").matches) return;
  const active = ":scope > :is([aria-pressed=true],[aria-selected=true],.n-radio-button--checked)";
  const previous = group.querySelector(active);
  if (!previous || previous === item) return;
  const from = previous.getBoundingClientRect();
  requestAnimationFrame(() => {
    if (!group.isConnected || group.querySelector(active) !== item) return;
    const to = item.getBoundingClientRect();
    if (!to.width || !from.width) return;
    const dx = from.left - to.left + (from.width - to.width) / 2;
    const dy = from.top - to.top;
    const stretch = dy ? 1 : 1 + Math.min(.55, Math.abs(dx) / to.width * .4);
    item.animate([
      { transform: "translate(" + dx + "px," + dy + "px) scaleX(" + from.width / to.width + ")" },
      { transform: "translate(" + dx * .42 + "px," + dy * .42 + "px) scaleX(" + stretch + ")", offset:.35 },
      { transform: "scaleX(.97)", offset:.8 },
      { transform: "none" },
    ], { pseudoElement:"::before", duration:280, easing:"cubic-bezier(.22,1,.36,1)" });
  });
}, true);
