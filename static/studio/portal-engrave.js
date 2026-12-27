/* 账号页共用同一组品牌轮廓，窄屏只显示页眉和表单。 */
window.BitAPIAuthArt = function (canvas) {
  "use strict";
  const narrow = window.matchMedia("(max-width:860px)");
  let engine;
  function update() {
    if (narrow.matches) {
      engine?.destroy();
      engine = null;
    } else {
      engine = window.BitAPIParticles?.create(canvas, "bitapi", { hero:true });
    }
  }
  update();
  narrow.addEventListener("change", update);
  return {
    models: Object.values(window.BitAPIEngrave?.shapes || {}),
    destroy() {
      narrow.removeEventListener("change", update);
      engine?.destroy();
    }
  };
};
