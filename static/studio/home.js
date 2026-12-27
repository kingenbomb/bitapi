/* 常用系列与快速接入共用模型目录请求 */
(function () {
  "use strict";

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
        empty.textContent = "暂无该系列模型";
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
          hint.textContent = "登录后查看价格";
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
      li.textContent = "暂时无法加载模型目录";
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
