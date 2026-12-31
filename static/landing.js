(function () {
  "use strict";

  var root = document.documentElement;
  var themeButton = document.getElementById("themebtn");
  function paintTheme() {
    var dark = root.classList.contains("dark");
    themeButton.setAttribute("aria-pressed", String(dark));
    themeButton.setAttribute("aria-label", dark ? "切换浅色模式" : "切换深色模式");
    var themeColor = dark ? "#141619" : "#ffffff";
    document.querySelectorAll('meta[name="theme-color"]').forEach(function (m) { m.content = themeColor; });
  }
  themeButton.addEventListener("click", function () {
    var dark = root.classList.toggle("dark");
    try { localStorage.setItem("bitapi_theme", dark ? "dark" : "light"); } catch (e) {}
    paintTheme();
  });
  paintTheme();
  document.getElementById("year").textContent = new Date().getFullYear();

  var ORIGIN = location.origin;
  var endpoint = ORIGIN + "/v1";
  document.getElementById("api-endpoint").textContent = endpoint;
  var MODEL = { chat: "YOUR_MODEL_ID" };
  // Model names are quoted separately so a catalog entry cannot break sample syntax.
  var SAMPLES = {
    curl: [
      "# 流式对话 · OpenAI 兼容",
      "curl -i -N __ORIGIN__/v1/chat/completions \\",
      '  -H "Authorization: Bearer $BITAPI_KEY" \\',
      '  -H "Content-Type: application/json" \\',
      "  -d '__PAYLOAD__'"
    ].join("\n"),
    responses: [
      "# Responses · 非流式",
      "curl -i __ORIGIN__/v1/responses \\",
      '  -H "Authorization: Bearer $BITAPI_KEY" \\',
      '  -H "Content-Type: application/json" \\',
      "  -d '__RESPONSES__'"
    ].join("\n"),
    openai: [
      "// npm install openai",
      'import OpenAI from "openai";',
      "",
      "const client = new OpenAI({",
      "  apiKey: process.env.BITAPI_KEY,",
      '  baseURL: "__ORIGIN__/v1",',
      "});",
      "const stream = await client.chat.completions.create({",
      "  model: __CHAT__,",
      '  messages: [{ role: "user", content: "你好" }],',
      "  stream: true,",
      "});",
      "for await (const part of stream) {",
      '  process.stdout.write(part.choices[0]?.delta.content ?? "");',
      "}"
    ].join("\n"),
    claude: [
      "// npm install @anthropic-ai/sdk",
      'import Anthropic from "@anthropic-ai/sdk";',
      "",
      "const client = new Anthropic({",
      "  apiKey: process.env.BITAPI_KEY,",
      '  baseURL: "__ORIGIN__",',
      "});",
      "const msg = await client.messages.create({",
      "  model: __CHAT__,",
      "  max_tokens: 1024,",
      '  messages: [{ role: "user", content: "你好" }],',
      "});",
      'for (const part of msg.content) if (part.type === "text") console.log(part.text);'
    ].join("\n")
  };
  var pre = document.getElementById("code");
  var tabs = Array.from(document.querySelectorAll(".tab"));
  var active = "curl";
  function renderCode(key) {
    var payload = JSON.stringify({ model: MODEL.chat, stream: true,
      messages: [{ role: "user", content: "你好" }] }, null, 2);
    var replacements = { __ORIGIN__: ORIGIN, __CHAT__: JSON.stringify(MODEL.chat),
      __RESPONSES__: JSON.stringify({ model: MODEL.chat, input: "你好" }, null, 2).replace(/'/g, "'\\''"),
      __PAYLOAD__: payload.replace(/'/g, "'\\''") };
    var text = SAMPLES[key].replace(/__ORIGIN__|__CHAT__|__RESPONSES__|__PAYLOAD__/g,
      function (placeholder) { return replacements[placeholder]; });
    pre.textContent = "";
    text.split("\n").forEach(function (line, i) {
      if (i) pre.appendChild(document.createTextNode("\n"));
      if (/^\s*(?:#|\/\/)/.test(line)) {
        var comment = document.createElement("span");
        comment.className = "c";
        comment.textContent = line;
        pre.appendChild(comment);
      } else pre.appendChild(document.createTextNode(line));
    });
  }
  function selectTab(tab) {
    active = tab.dataset.tab;
    tabs.forEach(function (item) {
      item.setAttribute("aria-selected", String(item === tab));
      item.tabIndex = item === tab ? 0 : -1;
    });
    pre.setAttribute("aria-labelledby", tab.id);
    renderCode(active);
  }
  tabs.forEach(function (tab, index) {
    tab.addEventListener("click", function () { selectTab(tab); });
    tab.addEventListener("keydown", function (event) {
      var next;
      if (event.key === "ArrowRight") next = (index + 1) % tabs.length;
      else if (event.key === "ArrowLeft") next = (index + tabs.length - 1) % tabs.length;
      else if (event.key === "Home") next = 0;
      else if (event.key === "End") next = tabs.length - 1;
      else return;
      event.preventDefault();
      tabs[next].focus();
      tabs[next].click();
    });
  });
  renderCode(active);

  var status = document.getElementById("copy-status");
  var toastTimer;
  function notify(message) {
    clearTimeout(toastTimer);
    status.textContent = message;
    status.classList.add("visible");
    toastTimer = setTimeout(function () { status.classList.remove("visible"); }, 2600);
  }
  async function copy(text, success) {
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(text);
      } else {
        var previousFocus = document.activeElement;
        var input = document.createElement("textarea");
        input.value = text;
        input.style.position = "fixed";
        input.style.opacity = "0";
        document.body.appendChild(input);
        try {
          input.select();
          if (!document.execCommand("copy")) throw new Error("Copy unavailable");
        } finally {
          input.remove();
          if (previousFocus) previousFocus.focus();
        }
      }
      notify(success);
    } catch (e) { notify("复制失败，请选中内容手动复制"); }
  }
  document.getElementById("copybtn").addEventListener("click", function () {
    copy(pre.textContent, "代码已复制，请先设置 BITAPI_KEY 环境变量");
  });
  document.getElementById("endpoint-copy").addEventListener("click", function () {
    copy(endpoint, "API 端点已复制");
  });

  // Keep provider identification aligned with static/portal-shared.js.
  var PROV = [
    [/gpt|chatgpt|^o[134]-/, "OpenAI", "openai", 1],
    [/claude|anthropic|fable|opus|sonnet/, "Anthropic", "claude-color", 0],
    [/gemma/, "Gemma", "gemma-color", 0],
    [/gemini|learnlm/, "Google", "gemini-color", 0],
    [/veo-|nano-banana/, "Google", "google-color", 0],
      [/minimax|abab/, "MiniMax", "minimax-color", 0],
    [/deepseek/, "DeepSeek", "deepseek-color", 0],
    [/qwen|qwq/, "Qwen", "qwen-color", 0],
    [/glm|chatglm/, "Zhipu", "zhipu-color", 0],
    [/kimi|moonshot/, "Moonshot", "moonshot", 1],
    [/step-|stepfun/, "StepFun", "stepfun-color", 0],
    [/mercury|inception/, "Inception", "inception", 1],
    [/kling/, "Kling", "kling-color", 0],
    [/seedream|seedance/, "ByteDance", "bytedance-color", 0],
    [/\bwan-/, "Alibaba", "alibaba-color", 0],
    [/pixverse/, "PixVerse", "pixverse-color", 0],
      [/poolside|laguna/, "Poolside", "poolside", 1]
  ];
  function providerOf(model) {
    var match = PROV.find(function (p) { return p[0].test(String(model || "").toLowerCase()); });
    return match ? { name: match[1], icon: match[2], mono: !!match[3] } : null;
  }
  function money(value) {
    var s = value >= 1 ? value.toFixed(2) : value.toFixed(4);
    return "$" + s.replace(/(\.\d*?)0+$/, "$1").replace(/\.$/, "");
  }
  var canTry = false, canBrowse = true;
  var picker = document.getElementById("guide-model");
  function chooseModel() {
    var name = picker.value;
    MODEL.chat = name || "YOUR_MODEL_ID";
    var suffix = name ? "?model=" + encodeURIComponent(name) : "";
    var guide = document.getElementById("guide-try");
    guide.closest("li").hidden = !canBrowse && !(name && canTry);
    guide.href = name && canTry ? "/portal#/playground" + suffix : "/portal#/plaza";
    document.getElementById("guide-key").href = "/portal#/keys" + suffix;
    document.querySelector(".code-note").lastChild.textContent = name
      ? "仅使用环境变量中的密钥。流式请求收到结束帧后可查询用量。"
      : "请选择可用对话模型，或在本地替换 YOUR_MODEL_ID";
    renderCode(active);
  }
  picker.addEventListener("change", chooseModel);
  function set(id, value) { document.getElementById(id).textContent = value; }
  function renderModels(data) {
    if (!Array.isArray(data.data)) throw new Error("Invalid model catalog");
    var rows = data.data;
    var multiplier = Number.isFinite(data.rate_multiplier) ? data.rate_multiplier : 1;
    var channels = new Set();
    var providers = new Map();
    var lowest = null;
    rows.forEach(function (row) {
      if (row.channel) channels.add(row.channel);
      if (row.billing_mode === "token" && Number.isFinite(row.input_price) && row.input_price >= 0)
        lowest = lowest === null ? row.input_price : Math.min(lowest, row.input_price);
      var provider = providerOf(row.model);
      if (provider) providers.set(provider.name, provider);
    });
    set("n-models", rows.length);
    /* 渠道数不再对外展示 */
    set("n-price", lowest === null ? "—" : money(data.policy === "free" ? 0 : lowest * multiplier));
    var note = [data.group ? "按「" + data.group + "」分组显示价格。" : "按默认分组显示价格。"];
    if (multiplier !== 1) note.push("已含 ×" + multiplier + " 倍率。");
    if (data.policy === "free") note.push("该分组当前免费，不扣余额。");
    else if (data.policy === "quota") note.push("该分组按配额限制用量。");
    if (!rows.length) note.push(canBrowse ? "当前暂无可用模型，可稍后前往模型广场查看。" : "当前暂无可用模型。");
    if (data.price_access && data.price_access !== "visible") {
      document.getElementById("n-price").closest(".stat").hidden = true;
      note = [data.price_access === "login" && canBrowse ? "登录后可在模型广场查看价格。" : "当前展示可用模型。"];
    }
    set("statnote", note.join(""));
    var names = new Map();
    rows.forEach(function (row) {
      if (!row.chat) return;
      (row.variants && row.variants.length ? row.variants : [row]).forEach(function (item) {
        if (item.chat !== false) names.set(item.model, item.title || "");
      });
    });
    var requested = new URLSearchParams(location.search).get("model");
    picker.replaceChildren();
    if (!names.size || (requested && !names.has(requested))) {
      picker.add(new Option(!names.size ? "暂无可用对话模型" : "原型号不可用，请重选", ""));
    }
    names.forEach(function (title, name) { picker.add(new Option(title ? title + " · " + name : name, name)); });
    picker.disabled = !names.size;
    if (requested && names.has(requested)) picker.value = requested;
    if (!data.guest) {
      if (canTry) set("guide-note", "可直接试调，也可以选择密钥或订阅套餐");
      document.querySelector(".hero-actions a").href = "/portal#/dashboard";
    }
    chooseModel();
    var box = document.getElementById("vendrow");
    box.textContent = "";
    Array.from(providers.values()).slice(0, 12).forEach(function (provider) {
      var cell = document.createElement("div");
      cell.className = "provider";
      var icon = document.createElement("img");
      icon.src = "/static/model-icons/" + provider.icon + ".svg";
      icon.alt = "";
      icon.width = 24;
      icon.height = 24;
      icon.loading = "lazy";
      if (provider.mono) icon.className = "mono";
      var label = document.createElement("span");
      label.textContent = provider.name;
      cell.append(icon, label);
      box.appendChild(cell);
    });
  }
  function loadModels() {
    var promise = window.__bitapiModelsPromise || (window.__bitapiModelsPromise = fetch("/api/models", { headers: { accept: "application/json" } })
      .then(function (response) {
        if (!response.ok) throw new Error("HTTP " + response.status);
        return response.json();
      }));
    promise
    .then(renderModels)
    .catch(function () {
      picker.replaceChildren(new Option("模型目录加载失败，请刷新重试", ""));
      chooseModel();
      set("statnote", "模型目录暂时无法加载，请稍后重试。");
      document.querySelector(".code-note").lastChild.textContent = "请用可用对话模型的名称替换 YOUR_MODEL_ID";
    });
  }

  function ranking() {
    const el = id => document.getElementById(id);
    let page = 1, revision = 0;
    const prev = el("rank-prev"), next = el("rank-next"), list = el("rank-list");
    const metric = el("rank-metric"), period = el("rank-period");
    if (!prev || !next || !list || !metric || !period) return;
    const number = n => n.toLocaleString("zh-CN");
    async function load(target) {
      const version = ++revision;
      prev.disabled = next.disabled = true;
      set("rank-total", "读取中…");
      try {
        const query = new URLSearchParams({page:target, metric:metric.value, days:period.value});
        const res = await fetch("/api/site/ranking?" + query);
        if (!res.ok) throw Error();
        const data = await res.json();
        if (version !== revision) return;
        page = target;
        list.replaceChildren();
        data.rows.forEach(r => {
          const row = document.createElement("div");
          row.className = "public-rank";
          const position = document.createElement("strong");
          position.textContent = r.rank ? "#" + r.rank : "—";
          if (r.rank && r.rank <= 3) position.className = "top-rank";
          const amount = document.createElement("b");
          amount.textContent = number(r[metric.value]) + (metric.value === "requests" ? " 次" : " Token");
          const split = document.createElement("span");
          split.textContent = "输入 " + number(r.input_tokens) + " · 输出 " + number(r.output_tokens)
            + " · 总计 " + number(r.total_tokens) + " Token · " + number(r.requests) + " 次请求";
          row.append(position, amount, split);
          list.append(row);
        });
        set("rank-total", "共 " + number(data.total_users) + " 位 · 第 " + page + " 页");
        prev.disabled = page <= 1;
        next.disabled = page*20 >= data.total_users;
      } catch (_) {
        if (version !== revision) return;
        list.replaceChildren();
        set("rank-total", "榜单暂不可用，请稍后刷新。");
      }
    }
    prev.onclick = () => load(page-1);
    next.onclick = () => load(page+1);
    metric.onchange = period.onchange = () => load(1);
    load(1);
  }
  function publish(site) {
    if (site.api_endpoints?.length) {
      ORIGIN = site.api_endpoints[0].url;
      endpoint = ORIGIN + "/v1";
      document.getElementById("api-endpoint").textContent = endpoint;
      renderCode(active);
    }
    const flags = site.features;
    const hide = selector => document.querySelectorAll(selector).forEach(n => n.hidden=true);
    const show = selector => document.querySelectorAll(selector).forEach(n => n.hidden=false);
    document.title = site.name + " · 一个 API，连接多种模型";
    document.querySelectorAll(".brand").forEach(a => {
      a.setAttribute("aria-label",site.name+" 首页");
      a.querySelector("span").firstChild.textContent=site.name;
    });
    document.getElementById("year").nextSibling.textContent = " " + site.name;
    if (site.intro) document.querySelector(".hero-description").textContent = site.intro;
    if (site.mode === "compact") hide('#why,a[href="#why"],.statement-strip,.faq-section,.final-cta');
    if (flags.company) {
      show('#company,a[href="#company"]');
      set("company-name",site.company);
      set("company-contact",site.contact);
    }
    if (flags.public_ranking) {
      show('#ranking,a[href="#ranking"]');
      ranking();
    }
    const aside=document.getElementById("bulletins");
    for (const item of site.notices) {
      const details=document.createElement("details");
      const title=document.createElement("summary"), body=document.createElement("p");
      title.textContent=item.title;
      body.textContent=item.body;
      details.append(title,body);
      if (item.link) {
        const a=document.createElement("a");
        a.href=item.link;
        a.textContent="查看详情";
        a.rel="noopener noreferrer";
        details.append(a);
      }
      aside.append(details);
      aside.hidden=false;
    }
    canTry = flags.playground !== false;
    const signedIn = document.cookie.split("; ").some(item => /^bitapi_csrf=.+/.test(item));
    canBrowse = signedIn ? flags.plaza !== false : flags.public_models !== false;
    if (!canBrowse) {
      hide('a[href="/portal#/plaza"]:not(#guide-try),.faq-list details:nth-child(2)');
      document.getElementById("guide-try").closest("li").hidden = true;
      document.querySelector("#models .lead").textContent = "按量计费的模型以每百万 Token 的美元价格显示";
    }
    if (!canTry) {
      set("guide-try", "查看模型");
      set("guide-note", "先确认可用模型与价格，再使用密钥接入");
    }
    if (flags.public_models) loadModels();
    else {
      hide('#models,#hookup,.showcase,a[href="#models"],a[href="#hookup"]');
      document.querySelector(".faq-list details:nth-child(2) p").textContent="请先登录控制台，再查看所在分组的模型和价格。";
    }
    if (["#company","#ranking"].includes(location.hash)) document.querySelector(location.hash).scrollIntoView();
  }
  var sitePromise = window.__bitapiSitePromise || (window.__bitapiSitePromise = fetch("/api/site").then(function (r) { if (!r.ok) throw new Error("HTTP " + r.status); return r.json(); }));
  sitePromise.then(publish).catch(()=>{
    set("statnote","站点信息暂时无法加载，请刷新重试。");
  });
})();
