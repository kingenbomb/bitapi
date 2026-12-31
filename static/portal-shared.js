/* bit-api 控制台共用层:主题、请求、格式化、图标与小组件。 */
(function () {
  "use strict";
  const { h, ref, computed, watch, watchEffect, onMounted, onUnmounted } = Vue;

  /* API 基址。原先无条件 replace,只在 /portal 结尾时才对 —— 反代把 /login、
     /register、/ 也指到这份 HTML 之后,pathname 是 /login,replace 没匹配上,
     BASE 就成了 "/login",于是登录请求打到 /login/api/login → Not Found。
     只有 pathname 真的以 /portal 结尾时才剥离(那是子路径反代的情形),
     否则一律按根路径算。 */
  const BASE = /\/portal\/?$/.test(location.pathname)
    ? location.pathname.replace(/\/portal\/?$/, "")
    : "";
  const TOKEN_KEY = "bitapi_token";
  const THEME_KEY = "bitapi_theme";

  localStorage.removeItem(TOKEN_KEY);
  let clearedCsrf = "";
  const csrf = () => (document.cookie.split("; ").find((v) => v.startsWith("bitapi_csrf=")) || "").split("=").slice(1).join("=");
  const sessionId = () => {
    const id = csrf();
    return id === clearedCsrf ? "" : id;
  };
  const token = () => sessionId() ? "cookie" : "";
  // 退出会立即清除本地状态，服务端清理 Cookie 的响应可能尚未到达。
  const captureSession = () => {
    const owner = sessionId();
    return () => sessionId() === owner;
  };
  // 页面可能先于换号事件收到响应。写回和外部操作都要在执行时重新核对归属。
  function usePageSession(onDispose) {
    const shell = Vue.inject("portalSession", null);
    const owns = shell ? shell.check : captureSession();
    const controller = new AbortController(), { signal } = controller;
    function dispose() {
      if (signal.aborted) return;
      controller.abort();
      onDispose?.();
    }
    if (shell) watch(shell.version, dispose, { flush: "sync" });
    onUnmounted(dispose);
    function currentSession() {
      if (signal.aborted) return false;
      if (owns()) return true;
      dispose();
      return false;
    }
    return { signal, currentSession };
  }
  const setToken = () => { clearedCsrf = ""; };
  const authHeaders = () => ({ "X-Bitapi-Session": "cookie", "X-CSRF-Token": csrf() });
  const clearToken = () => {
    const headers = authHeaders();
    // 只屏蔽正在退出的会话，另一标签页随后登录的新账号仍可被识别。
    clearedCsrf = headers["X-CSRF-Token"];
    return fetch(BASE + "/api/logout", { method: "POST", headers, credentials: "same-origin" }).catch(() => {});
  };

  // 只在服务器要求验证时加载。令牌仅用于当前请求，取消、过期或失败后销毁组件。
  let challengeScript;
  const loadChallenge = () => {
    if (window.turnstile) return Promise.resolve(window.turnstile);
    if (!challengeScript) challengeScript = new Promise((resolve, reject) => {
      const script = document.createElement("script");
      const fail = () => {
        clearTimeout(timer);
        script.remove();
        challengeScript = null;
        reject(Error("人机验证组件加载失败，请检查网络后重试"));
      };
      const timer = setTimeout(fail, 15000);
      script.src = "https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit";
      script.async = true;
      script.onload = () => { clearTimeout(timer); window.turnstile ? resolve(window.turnstile) : fail(); };
      script.onerror = fail;
      document.head.appendChild(script);
    });
    return challengeScript;
  };
  async function solveChallenge(challenge, signal) {
    const widget = await loadChallenge();
    signal.throwIfAborted();
    return new Promise((resolve,reject) => {
      const dialog = document.createElement("dialog");
      dialog.className = "auth-challenge";
      dialog.setAttribute("aria-label", "人机验证");
      const title = document.createElement("strong"), cancel = document.createElement("button");
      title.textContent = "人机验证";
      cancel.textContent = "取消";
      const box = document.createElement("div");
      dialog.append(title,cancel,box);
      document.body.appendChild(dialog);
      let id, closed = false;
      const finish = (token,reason) => {
        if (closed) return;
        closed = true;
        window.removeEventListener("hashchange",abort);
        signal.removeEventListener("abort",abort);
        if (id != null) widget.remove(id);
        dialog.close();
        dialog.remove();
        token ? resolve(token) : reject(Error(reason));
      };
      const abort = () => finish("", "已取消人机验证");
      cancel.onclick = dialog.oncancel = abort;
      window.addEventListener("hashchange",abort);
      signal.addEventListener("abort",abort,{once:true});
      try {
        dialog.showModal();
        id = widget.render(box, {sitekey:challenge.site_key, action:challenge.action, size:"flexible",
          callback:token => finish(token), "error-callback":() => { finish("", "人机验证失败，请重试"); return true; },
          "expired-callback":() => finish("", "人机验证已过期，请重试"),
          "timeout-callback":() => finish("", "人机验证超时，请重试")});
      } catch { finish("", "无法启动人机验证，请检查站点配置"); }
    });
  }

  // 记录传输中断的来源，保留调用方收到的原始错误及 HTTP 状态。
  const transportErrors = new WeakSet();
  /* 只清理发出请求的会话，避免另一标签页重新登录后被旧响应登出。 */
  function api(method, path, body, { timeout = 0, timeoutMessage, challengeToken, signal, reportBodyInterruptions = false } = {}) {
    const opts = { method: method, headers: authHeaders(), credentials: "same-origin", signal };
    const controller = timeout ? new AbortController() : null;
    let expired = false;
    const timeoutError = () => {
      const error = new Error(timeoutMessage || "测试请求等待超时，请稍后重试；可在测试记录中查看结果");
      transportErrors.add(error);
      return error;
    };
    if (challengeToken) opts.headers["X-Bitapi-Turnstile"] = challengeToken;
    if (body instanceof Blob) {
      opts.headers["Content-Type"] = "application/octet-stream";
      opts.body = body;
    } else if (body !== undefined) {
      opts.headers["Content-Type"] = "application/json";
      opts.body = JSON.stringify(body);
    }
    const cancel = () => controller.abort(signal.reason);
    if (controller) {
      opts.signal = controller.signal;
      if (signal?.aborted) cancel();
      else signal?.addEventListener("abort", cancel, { once: true });
    }
    const timer = controller ? setTimeout(() => { expired = true; controller.abort(); }, timeout) : null;
    return fetch(BASE + "/api" + path, opts).then((r) =>
      r.json().catch(error => {
        // 已收到明确的 HTTP 失败状态，错误正文未读完也要继续处理该状态。
        if (reportBodyInterruptions && !r.ok) return {};
        if (expired) throw timeoutError();
        // 只为需要核对传输结果的调用方报告正文断流，保留空响应和 JSON 解析失败的原行为。
        if (reportBodyInterruptions && !opts.signal?.aborted &&
            (error?.name === "TypeError" || error?.name === "NetworkError")) {
          transportErrors.add(error);
          throw error;
        }
        return {};
      }).then((j) => {
        if (!r.ok) {
          const d = j && j.detail;
          if (!challengeToken && r.status === 403 && d?.code === "turnstile_required") {
            if (timer !== null) clearTimeout(timer);
            const scope = signal || sessionSignal();
            const check = () => {
              scope.throwIfAborted();
              if (opts.headers["X-CSRF-Token"] !== csrf()) throw Error("登录会话已变更，请重新操作");
            };
            check();
            return solveChallenge(d, scope).then(value => {
              check();
              return api(method, path, body, {timeout,timeoutMessage,signal,challengeToken:value,reportBodyInterruptions});
            });
          }
          const msg = d && typeof d === "object"
            ? d.message || JSON.stringify(d) : d || r.status;
          if (r.status === 401 && token() && opts.headers["X-CSRF-Token"] === csrf()) {
            clearToken();
            location.hash = "#/login";
          }
          throw Object.assign(new Error(msg), { status:r.status, code:j?.code });
        }
        if (j?.authenticated) setToken();
        if (path.startsWith("/admin/pool") || path.startsWith("/admin/channels") || path.startsWith("/admin/gpt/import") ||
            path.startsWith("/admin/groups/accounts") || path.startsWith("/admin/proxy-pool") || path.startsWith("/ops/proxies"))
          restorePoolIds(path.split("?")[0], j);
        return j;
      }), error => {
        if (expired) throw timeoutError();
        if (!opts.signal?.aborted && error && typeof error === "object" && error.name !== "AbortError" && !error.status)
          transportErrors.add(error);
        throw error;
      })
      .finally(() => {
        if (timer !== null) clearTimeout(timer);
        if (controller) signal?.removeEventListener("abort", cancel);
      });
  }

  /* 下拉框的 "all" 表示不限。搜索文字和请求 ID 始终按原值传递。 */
  function qs(params, { keepAll = false } = {}) {
    const p = new URLSearchParams();
    Object.keys(params || {}).forEach((k) => {
      const v = params[k];
      if (v === null || v === undefined || v === "") return;
      if (v === "all" && !keepAll && !["request_id", "q", "query"].includes(k)) return;
      p.set(k, Array.isArray(v) ? v.join(",") : String(v));
    });
    const s = p.toString();
    return s ? "?" + s : "";
  }

  /* 下载完成时再核对会话，避免账号切换后交付旧账号的文件。 */
  function download(path, fallbackName, { signal = sessionSignal() } = {}) {
    if (!token()) return Promise.reject(new Error("请先登录再下载"));
    const currentSession = captureSession();
    const opts = { headers: authHeaders(), credentials: "same-origin", signal };
    return fetch(BASE + "/api" + path, opts).then((r) => {
      if (!currentSession() || signal?.aborted) {
        r.body?.cancel().catch(() => {});
        throw new Error("登录会话已变更，请重新下载");
      }
      if (!r.ok) return r.json().catch(() => ({})).then((j) => {
        const d = j && j.detail;
        throw new Error(d && typeof d === "object" ? d.message || JSON.stringify(d)
          : d || r.status);
      });
      const cd = r.headers.get("content-disposition") || "";
      const m = /filename="?([^";]+)"?/.exec(cd);
      return r.blob().then((b) => {
        if (!currentSession() || signal?.aborted) throw new Error("登录会话已变更，请重新下载");
        const url = URL.createObjectURL(b);
        const a = document.createElement("a");
        a.href = url;
        a.download = (m && m[1]) || fallbackName || "download";
        document.body.appendChild(a);
        a.click();
        a.remove();
        setTimeout(() => URL.revokeObjectURL(url), 1000);
      });
    });
  }

  // 两个主题保留独立的对象引用，具体颜色由 ui/shared.js 从当前 CSS 变量读取。
  const makeOverrides = () => ({
    common: { borderRadius:"8px", borderRadiusSmall:"6px", fontSize:"14px", fontFamilyMono:"var(--mono)" },
    Card: { titleFontSizeSmall:"16px" },
    Button: { heightSmall:"32px" },
    Input: {}, DataTable: {}, Layout: {},
    Menu: { itemHeight:"36px", borderRadius:"8px" },
  });
  const overrides = makeOverrides(), overridesDark = makeOverrides();
  /* 主题只有一个来源:这个 ref。html.dark 供页面级 CSS 用,localStorage 供刷新前置脚本用。 */
  const dark = ref(localStorage.getItem(THEME_KEY) === "dark");
  watchEffect(() => {
    localStorage.setItem(THEME_KEY, dark.value ? "dark" : "light");
    document.documentElement.classList.toggle("dark", dark.value);
  });
  const theme = computed(() => (dark.value ? naive.darkTheme : null));
  const themeOverrides = computed(() => (dark.value ? overridesDark : overrides));

  /* 窄屏(手机)只有一个来源:这个 ref。外壳拿它把侧栏改成抽屉,页面拿它决定
     那些「桌面上刚好、手机上挤爆」的控件换什么形态(比如 segment 页签在 390px
     上七个标签会糊成一条、点不到后面几个,得换成能横滑的 line)。
     断点与 portal.html 里那条 media query 必须同一个值,否则会出现「CSS 已经
     按窄屏排、JS 还当宽屏」的错位。 */
  const NARROW_MQ = window.matchMedia("(max-width: 860px)");
  const narrow = ref(NARROW_MQ.matches);
  NARROW_MQ.addEventListener("change", (e) => { narrow.value = e.matches; });

  /* 离散 API:模块级也能弹提示,省掉 message/dialog provider 的嵌套。 */
  const discrete = naive.createDiscreteApi(
    ["message", "dialog", "notification"],
    { configProviderProps: computed(() => ({
        theme: theme.value, themeOverrides: themeOverrides.value,
        locale: naive.zhCN, dateLocale: naive.dateZhCN })) });
  const msg = discrete.message;
  let sessionController = new AbortController();
  const sessionSignal = () => sessionController.signal;
  function resetSessionUI() {
    sessionController.abort();
    sessionController = new AbortController();
    discrete.dialog.destroyAll();
  }
  // 离散对话框在路由组件之外。关闭动画期间也不能借用新账号执行旧确认。
  const sessionDialog = method => options => {
    const owns = captureSession(), signal = sessionSignal();
    const confirm = options.onPositiveClick;
    return discrete.dialog[method]({ ...options,
      onPositiveClick: confirm && ((...args) => !signal.aborted && owns() ? confirm(...args) : undefined) });
  };
  const dlg = {
    ...discrete.dialog,
    // 默认对话框的图标和确认按钮都沿用主色，危险操作由调用方指定 error。
    confirm: sessionDialog("create"),
    warning: sessionDialog("warning"),
  };

  function copy(text, label, owns = captureSession()) {
    if (!owns()) return Promise.resolve(false);
    const done = () => { if (!owns()) return false; msg.success(label || "已复制"); return true; };
    if (navigator.clipboard && location.protocol === "https:") {
      return navigator.clipboard.writeText(text).then(done, () => owns() && fallback(text, done));
    }
    return Promise.resolve(fallback(text, done));
  }
  function fallback(text, done) {
    const previousFocus = document.activeElement;
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.style.cssText = "position:fixed;top:-9999px";
    document.body.appendChild(ta);
    ta.select();
    try {
      if (!document.execCommand("copy")) throw new Error("copy rejected");
      return done();
    } catch (e) { msg.error("复制失败,请手动选中"); return false; }
    finally {
      document.body.removeChild(ta);
      previousFocus?.focus({ preventScroll: true });
    }
  }

  const nf = (n) => Number(n || 0).toLocaleString("en-US");
  const usd = (v) => ((v || 0) < 0 ? "-$" : "$") + Math.abs(v || 0).toFixed(4);
  /* 数量摘要统一使用十进制 K / M / B；明细仍用 nf 保留完整计量。
     最多两位小数，舍入到 1000 时再进一档，避免 1000K / 1000M。 */
  function kf(n) {
    if (n == null || n === "") return "—";
    const value = Number(n);
    if (!Number.isFinite(value)) return "—";
    const magnitude = Math.abs(value);
    if (magnitude < 1000) return String(value);
    const units = ["K", "M", "B"];
    let unit = 0, scale = 1000;
    while (unit < units.length - 1 && magnitude >= scale * 1000) {
      unit += 1; scale *= 1000;
    }
    let rounded = Math.round(magnitude / (scale / 100)) / 100;
    if (rounded >= 1000 && unit < units.length - 1) {
      unit += 1; scale *= 1000;
      rounded = Math.round(magnitude / (scale / 100)) / 100;
    }
    return (value < 0 ? "-" : "") + rounded + units[unit];
  }
  /* 显式精度仍由调用方指定。微额用量、扣款和余额不能被六位小数舍为零。 */
  const fmt = (n, digits) => {
    const v = Number(n || 0);
    if (v === 0) return (0).toFixed(digits == null ? 2 : digits);
    if (digits != null) return v.toFixed(digits);
    if (Math.abs(v) < 0.000001) return chargeDigits(v);
    return Math.abs(v) < 0.01 ? v.toFixed(6) : v.toFixed(2);
  };
  // 概览会把缺失的缓存合计补为 0，须先核对有数据的条数。
  function cacheSummary(row) {
    const n = row.cache_rows || 0, all = row.requests || 0;
    if (!n || row.cache_tokens == null) return { rate:"—", note:all ? "缓存未提供" : "缓存 0" };
    const cached = Number(row.cache_tokens), input = Number(row.input_tokens || 0) + cached;
    return {
      rate:input ? fmt(cached / input * 100, 1) + "%" : "—",
      note:"缓存 " + nf(cached) + (n < all ? "（" + nf(n) + "/" + nf(all) + " 条可算）" : ""),
    };
  }
  /* 等宽栈直接取 overrides 里的那一份:Naive 只在少数组件内部生成
     --n-font-family-mono,普通 div/td 上取不到,写 var() 会静默回落成无衬线。 */
  const MONO = { fontFamily: overrides.common.fontFamilyMono,
    fontVariantNumeric: "tabular-nums" };
  const SUBSTY = Object.assign({ fontSize: "11px", lineHeight: "1.25" }, MONO);
  const pad = (n) => (n < 10 ? "0" + n : String(n));
  function absTime(ts) {
    if (!ts) return "—";
    const d = new Date(ts * 1000);
    return d.getFullYear() + "-" + pad(d.getMonth() + 1) + "-" + pad(d.getDate()) +
      " " + pad(d.getHours()) + ":" + pad(d.getMinutes()) + ":" + pad(d.getSeconds());
  }
  const dayTime = (ts) => (ts ? absTime(ts).slice(5) : "—");
  function relTime(ts) {
    if (!ts) return "从未";
    const s = Math.floor(Date.now() / 1000) - ts;
    if (s < 60) return "刚刚";
    if (s < 3600) return Math.floor(s / 60) + " 分钟前";
    if (s < 86400) return Math.floor(s / 3600) + " 小时前";
    if (s < 30 * 86400) return Math.floor(s / 86400) + " 天前";
    return absTime(ts).slice(0, 10);
  }

  const ST = {
    active: ["success", "启用"], disabled: ["error", "已禁用"],
    expired: ["warning", "已过期"], completed: ["success", "已完成"],
    unused: ["success", "未使用"], used: ["default", "已使用"],
    pending: ["warning", "待支付"], paid: ["info", "已支付"],
    recharging: ["info", "到账中"], failed: ["error", "失败"],
  };
  const st = (s) => ST[s] || ["default", s || "—"];

  const POLICY = { subscription:"订阅额度", balance: "余额扣费", quota: "额度限额", free: "免费" };
  const MODE = { token: "按 Token", per_request: "按次", free: "免费", unmetered: "未计量" };
  /* 公告级别:后端只存 info/success/warning/error 四种,与 Naive 的 type 同名,
     所以一个映射同时供 n-tag、n-alert 和铃铛圆点用。 */
  const ANN_LEVEL = { info: "通知", success: "好消息", warning: "注意",
    error: "重要" };
  const ANN_MODE = { silent: "仅铃铛", popup: "登录弹窗" };

  /* 流水来源:core 里 reason 是自由字符串,认识的给中文,不认识的原样显示。
     用户端与管理台共用一份,免得同一笔流水两处显示成两种词。 */
  const REASON = { refund:["info","原路退款"], chargeback:["warning","拒付扣回"], usage_correction:["success","计费更正"],
    rebate_reversal:["warning","返利冲正"], subscription:["info","订阅扣款"], recharge: ["info", "充值到账"], redeem: ["success", "兑换码"],
    offline_recharge: ["info", "线下充值"], admin_gift: ["success", "赠送额度"],
    affiliate: ["warning", "邀请返利"], admin: ["error", "管理员调整"],
    grant:["success","赠款发放"], grant_expiry:["default","赠款到期"], compensate:["info","补偿"],
    adjust:["warning","复核调账"], plan:["default","购买套餐"], signup:["success","注册奖励"],
    share_key: ["success", "共享 Key 奖励"], checkin: ["success", "每日签到"], usage: ["default", "调用消费"] };
  const reasonOf = (r) => REASON[r] || ["default", r || "—"];

  const tag = (t, txt) => h(naive.NTag,
    { size: "small", round: true, bordered: false, type: t }, () => txt);
  /* 金额不锁 2 位:一笔 $0.000107 的消费流水在两位小数下会显示成 -$0.00,
     看着像没扣钱。走 fmt 的自适应精度,小额自动给 6 位。 */
  /* 内联语义色。naive 的 successColor 之类只覆盖组件内部,写在 style 里的颜色
     得自己按主题选一档:#15803d 压在近黑底上只有 2.5:1,小字读不出来。
     深色档与 overridesDark 里的语义色取同一组值,免得同一个「成功」在标签里
     一个绿、在流水数字上另一个绿。 */
  const SEM = { success: ["#087c68", "#51d8b4"], warning: ["#976000", "#ffca79"],
    error: ["#c23e51", "#ff8999"] };
  const sem = (k) => (SEM[k] || SEM.success)[dark.value ? 1 : 0];
  /* 调用方传进来的那些低饱和 hex 也是按白底挑的,深色下同样偏暗。这里用 filter
     整体提亮一档,而不是给每个调用点再维护一套深色 hex —— 卡片图标与强调数字
     加起来十几个调用点各传各的色,两套表迟早歪成一深一浅。 */
  const litUp = () => (dark.value
    ? { filter: "brightness(1.5) saturate(1.05)" } : null);
  const money = (v) => h("span", { style: { color: v >= 0 ? sem("success") : "inherit",
    fontVariantNumeric: "tabular-nums", fontWeight: 550 } },
    (v >= 0 ? "+$" : "-$") + fmt(Math.abs(v)));

  /* 供应商识别:模型名 → [正则, 主色, 名称, 字母, 图标文件, 是否单色]。
     图标是 @lobehub/icons-static-svg(MIT)里挑出来的官方品牌图,已落到
     static/model-icons/,不走 CDN。没有对应图标的落回字母牌。
     单色图(用 fill="currentColor" 的图标)在 <img> 里会解析成黑,
     深色主题下要反色才看得见 —— 见 provIcon。
     顺序即优先级,第一个命中的胜出。 */
  const PROV = [
    [/gpt|chatgpt|^o[134]-/, "#10a37f", "OpenAI", "O", "openai", 1],
    /* Claude 系模型对外可能被叫成 mp-fable-5 / mp-opus-4.8 / mp-sonnet-5 这类
       绰号,名字里没有 claude,单靠 /claude/ 会全部漏成「自建」。 */
    [/claude|anthropic|fable|opus|sonnet/, "#d97757", "Anthropic", "A",
     "claude-color"],
    [/gemma/, "#4285f4", "Gemma", "G", "gemma-color"],
    [/gemini|learnlm/, "#4285f4", "Google", "G", "gemini-color"],
    /* veo / nano-banana 是 Google 的视频与图像模型,名字里不带 gemini。 */
    [/veo-|nano-banana/, "#4285f4", "Google", "G", "google-color"],
        [/minimax|abab/, "#f43f5e", "MiniMax", "M", "minimax-color"],
    [/deepseek/, "#4d6bfe", "DeepSeek", "D", "deepseek-color"],
    [/qwen|qwq/, "#7c5cff", "Qwen", "Q", "qwen-color"],
    [/glm|chatglm/, "#3859ff", "Zhipu", "Z", "zhipu-color"],
    /* 用 Moonshot 的公司标而不是 kimi-color:后者是蓝底白字的应用图标,
       主体是白的,放在浅色卡片上只剩一个蓝点。 */
    [/kimi|moonshot/, "#0f172a", "Moonshot", "K", "moonshot", 1],
    [/step-|stepfun/, "#005ce7", "StepFun", "S", "stepfun-color"],
    [/mercury|inception/, "#18181b", "Inception", "I", "inception", 1],
    [/kling/, "#0d1f3c", "Kling", "K", "kling-color"],
    [/seedream|seedance/, "#325ab4", "ByteDance", "B", "bytedance-color"],
    [/\bwan-/, "#ff6a00", "Alibaba", "W", "alibaba-color"],
    [/pixverse/, "#7b3aed", "PixVerse", "P", "pixverse-color"],
      /* 取单色版:poolside-color 是「蓝底白字」的应用图标,主体是白的,
       压在浅色卡片上只剩个角标(kimi-color 同款毛病)。 */
    [/poolside|laguna/, "#4137ff", "Poolside", "P", "poolside", 1],
  ];
  const prov = (m) => {
    const s = String(m || "").toLowerCase();
    for (let k = 0; k < PROV.length; k++)
      if (PROV[k][0].test(s))
        return { c: PROV[k][1], n: PROV[k][2], l: PROV[k][3],
                 i: PROV[k][4], mono: !!PROV[k][5] };
    return { c: "#94a3b8", n: "自建",
      l: (s.replace(/[^a-z0-9]/g, "")[0] || "?").toUpperCase() };
  };
  /* 供应商图标方块:有官方图用图,没有就用主色字母牌。两条路尺寸一致,
     混排时不会一格高一格低。 */
  const provIcon = (m, size) => {
    const p = typeof m === "string" ? prov(m) : m;
    const px = (size || 15) + "px";
    if (p.i)
      return h("img", { src: "/static/model-icons/" + p.i + ".svg",
        alt: p.n, title: p.n, style: { width: px, height: px,
          borderRadius: "3px", flex: "0 0 auto", objectFit: "contain",
          filter: p.mono && dark.value ? "invert(1)" : null } });
    return h("span", { title: p.n, style: { display: "grid",
      placeItems: "center", width: px, height: px, borderRadius: "4px",
      flex: "0 0 auto", background: p.c, color: "#fff",
      fontSize: Math.round((size || 15) * 0.63) + "px", fontWeight: 800,
      lineHeight: 1 } }, p.l);
  };
  /* 内联 SVG:一个名字一条 path,零依赖零额外请求,专供「图 + 文字」并排。 */
  const ICONS = {
    compose: "M18 13v5a2.5 2.5 0 0 1-2.5 2.5H6a2.5 2.5 0 0 1-2.5-2.5V8A2.5 2.5 0 0 1 6 5.5h5M9 15l.7-3.6L18 3a2 2 0 0 1 3 3l-8.4 8.3Z",
    spark: "M10 4q.8 8 8 9-7.2.8-8 8-.9-7.2-8-8 7.1-1 8-9ZM18 2v6m-3-3h6m-2 12v4m-2-2h4",
    halt: "M7 4h10q3 0 3 3v10q0 3-3 3H7q-3 0-3-3V7q0-3 3-3Z",
    list: "M4 5.5h.6m4.4 0h11M4 12h.6M9 12h11M4 18.5h.6m4.4 0h11",
    puzzle: "M4 5h5a3 3 0 1 1 6 0h5v5a3 3 0 1 0 0 6v4h-5a3 3 0 1 0-6 0H4v-5a3 3 0 0 0 0-6Z",
    exportFile: "M12 2.5v12M7.5 10l4.5 4.5 4.5-4.5M3 14v3.5A3 3 0 0 0 6 20.5h12a3 3 0 0 0 3-3V14",
    info: "M21.25 12a9.25 9.25 0 1 1-18.5 0 9.25 9.25 0 1 1 18.5 0ZM11.2 11H12v5h1m-1-8.5v.2",
    calendar: "M6 5h12q3 0 3 3v10q0 3-3 3H6q-3 0-3-3V8q0-3 3-3ZM8 2.5v5m8-5v5M3 10h18M8 14h.2m3.8 0h.2m3.8 0h.2M8 17.5h.2m3.8 0h.2",
    chat: "M8 18.5 4 21v-5a8 8 0 0 1-1.5-5c0-5 4-8 9.5-8s9.5 3 9.5 8-4 8-9.5 8q-2 0-4-.5ZM8 10h8m-8 3.5h5",
    headset: "M3 13v-2a9 9 0 0 1 18 0v4q0 5-5 5h-3M3 12q0-1 1-1h3v6H5a2 2 0 0 1-2-2ZM21 12q0-1-1-1h-3v6h3M11 20h3",
    layers: "M2.5 7.5 12 2l9.5 5.5L12 13ZM2.5 12 12 17.5l9.5-5.5m-19 4.5L12 22l9.5-5.5",
    terminal: "M5 4h14q2 0 2 2v12q0 2-2 2H5q-2 0-2-2V6q0-2 2-2ZM7 9l3 3-3 3m6 0h4",
    arrowUpRight: "M5 19 19 5M7.5 5H19v11.5",
    plug: "M8 3v5m8-5v5M5 8h14v3a7 7 0 0 1-14 0ZM12 18v4",
    pulse: "M2 12h5l3-9 4 18 3-9h5",
    monitor: "M3 8V6q0-3 3-3h3m6 0h3q3 0 3 3v2M3 16v2q0 3 3 3h3m6 0h3q3 0 3-3v-2M3 12h5l2-5 4 10 2-5h5",
    server: "M5.5 3.5h13A2.5 2.5 0 0 1 21 6v2a2.5 2.5 0 0 1-2.5 2.5h-13A2.5 2.5 0 0 1 3 8V6a2.5 2.5 0 0 1 2.5-2.5Zm0 10h13A2.5 2.5 0 0 1 21 16v2a2.5 2.5 0 0 1-2.5 2.5h-13A2.5 2.5 0 0 1 3 18v-2a2.5 2.5 0 0 1 2.5-2.5ZM7 7h.2m7.8 0h2M7 17h.2m7.8 0h2",
    network: "M9 3h6v5H9ZM2 16h6v5H2Zm14 0h6v5h-6ZM5 16v-4h14v4m-7-4V8",
    users: "M13.5 8a4 4 0 1 1-8 0 4 4 0 0 1 8 0ZM2.5 20c0-7.6 14-7.6 14 0M17 4.5c4 .8 4 6.3 0 7m1.5 3.5c2 .7 3 2.4 3 5",
    ticket: "M3 6q0-1 1-1h16q1 0 1 1v3a3 3 0 0 0 0 6v3q0 1-1 1H4q-1 0-1-1v-3a3 3 0 0 0 0-6ZM15 5v2m0 4v2m0 4v2",
    invoice: "M5 21V5.5A2.5 2.5 0 0 1 7.5 3h9A2.5 2.5 0 0 1 19 5.5V21l-3.5-2-3.5 2-3.5-2ZM9 8h6m-6 4h4.5",
    subscription: "M5 8h14q2 0 2 2v9q0 2-2 2H5q-2 0-2-2v-9q0-2 2-2Zm1-4h12M3 12h18m-14 5h4",
    arrowRight: "M3.5 12h17m-7-7 7 7-7 7",
    cacheRead: "M20 6c0 4-16 4-16 0s16-4 16 0Zm0 0v5M4 6v11c0 2 3 3 6 3M4 11.5q1 2.5 7 2.5m11 3h-8m3-3-3 3 3 3",
    cacheWrite: "M20 6c0 4-16 4-16 0s16-4 16 0Zm0 0v5M4 6v11c0 2 3 3 6 3M4 11.5q1 2.5 7 2.5m3 3h8m-3-3 3 3-3 3",
    clock: "M21.3 12a9.3 9.3 0 1 1-18.6 0 9.3 9.3 0 1 1 18.6 0ZM12 6.5v6l3.7 2.1",
    swap: "M3 8h17l-4.5-4.5M21 16H4l4.5 4.5",
    plus: "M12 4v16M4 12h16",
    broom: "M9 10V3h6v7M5 10h14v4H5zM6 14l-2 7h16l-2-7M10 17l-1 4M14 17l1 4",
    refresh: "M20.5 9A9 9 0 0 0 5 6.5L3.5 9m0-5v5h5m-5 6A9 9 0 0 0 19 17.5l1.5-2.5m0 5v-5h-5",
    bolt: "M14 2 4 14h7l-1 8 10-12h-7Z",
    dollar: "M17 7q-1-2-5-2-5 0-5 3.5c0 5 10 2 10 7q0 3.5-5 3.5-4 0-5.5-2.5M12 2v20",
    cube: "m12 2 9 5v10l-9 5-9-5V7Zm-9 5 9 5 9-5m-9 5v10M7.5 4.5l9 5",
    doc: "M5 5q0-2 2-2h7l5 5v11q0 2-2 2H7q-2 0-2-2ZM14 3v5h5M9 12h6m-6 4h4",
    fire: "M12 2c1 4-6 5-4 11-2-1-2.5-3-2.5-4C1 17 7 22 12 22s10-4 7-12q-1 2-3 2 1-6-4-10Zm0 20q-5-3 0-8 5 5 0 8Z",
    xCircle: "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0ZM9 9l6 6m0-6-6 6",
    alert: "M10.25 4a2 2 0 0 1 3.5 0L22 18a2 2 0 0 1-1.75 3H3.75A2 2 0 0 1 2 18ZM12 9v4.5m0 3.2v.1",
    tag: "M3 5q0-2 2-2h7l9 9-9 9-9-9Zm6 2.5a1.5 1.5 0 1 1-3 0 1.5 1.5 0 0 1 3 0Z",
    key: "M9 10a6.5 6.5 0 1 1 5 5l-2 2H9v3H6v2H2.5v-5.5ZM16 7.5h.5",
    user: "M16.5 7.5a4.5 4.5 0 1 1-9 0 4.5 4.5 0 0 1 9 0ZM4 20.5c0-7.6 16-7.6 16 0Z",
    gift: "M3 8h18v4H3ZM5 12v8.5h14V12m-7-4v12M12 8c-8 0-8-5.5-4.5-5.5C10 2.5 12 8 12 8Zm0 0c8 0 8-5.5 4.5-5.5C14 2.5 12 8 12 8Z",
    gear: "M10 2.5h4l.6 2.6 2 .9L19 4.8l2 3.5L19 10v4l2 1.7-2 3.5-2.4-1.2-2 .9-.6 2.6h-4l-.6-2.6-2-.9L5 19.2l-2-3.5L5 14v-4L3 8.3l2-3.5L7.4 6l2-.9ZM15.4 12a3.4 3.4 0 1 1-6.8 0 3.4 3.4 0 1 1 6.8 0Z",
    grid: "M3 4h7v7H3Zm11 0h7v7h-7ZM3 15h7v6H3Zm11 0h7v6h-7Z",
    overview: "M3 5q0-2 2-2h5v10H3Zm11-2h5q2 0 2 2v4h-7ZM3 17h7v4H5q-2 0-2-2Zm11-4h7v6q0 2-2 2h-5Z",
    history: "M4 5v5h5M4.2 10a8.6 8.6 0 1 1 .3 6M12.5 7.5V13l3.5 2",
    link: "m9 15 6-6m-4 8-2 2a4.25 4.25 0 0 1-6-6l3-3a4 4 0 0 1 5-.6M13 7l2-2a4.25 4.25 0 0 1 6 6l-3 3a4 4 0 0 1-5 .6",
    share: "M8 12a3 3 0 1 1-6 0 3 3 0 1 1 6 0Zm13-7a3 3 0 1 1-6 0 3 3 0 1 1 6 0Zm0 14a3 3 0 1 1-6 0 3 3 0 1 1 6 0ZM8 10.5l7-4M8 13.5l7 4",
    wallet: "M20 8V6q0-2-2-2L5 6q-2 .4-2 2.5V18q0 2 2 2h14q2 0 2-2V10q0-2-2-2H4m17 4h-5a2 2 0 0 0 0 4h5",
    copy: "M9 8h9a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H9a2 2 0 0 1-2-2v-9a2 2 0 0 1 2-2Zm-6 7V5q0-2 2-2h10",
    pencil: "M3 21l1.4-5.6L16.7 3.1a2 2 0 0 1 2.8 0l1.4 1.4a2 2 0 0 1 0 2.8L8.6 19.6ZM14 6l4 4",
    trash: "M3 6h18m-12 0V3h6v3M5 6l1 13q.2 2 2.2 2h7.6q2 0 2.2-2l1-13m-9 4v7m4-7v7",
    ban: "M21.2 12a9.2 9.2 0 1 1-18.4 0 9.2 9.2 0 1 1 18.4 0ZM5.6 5.6l12.8 12.8",
    check: "m3.5 12.5 5.6 5.6L20.5 6.5",
    circleCheck: "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0Zm-13 .4 2.6 2.6 5.7-6",
    arrowDown: "M12 3.5v17m-7-7 7 7 7-7",
    arrowUp: "M12 20.5v-17m-7 7 7-7 7 7",
    database: "M20 6a8 3.5 0 1 1-16 0 8 3.5 0 1 1 16 0ZM4 6v12a8 3.5 0 0 0 16 0V6M4 12a8 3.5 0 0 0 16 0",
    stream: "M2.5 10v4M7 6v12m5-15v18m5-15v12m4.5-8v4",
    response: "M8 5 2.5 10.5 8 16m-5.5-5.5h13q5 0 5 5V20",
    eye: "M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12Zm13 0a3 3 0 1 1-6 0 3 3 0 1 1 6 0Z",
    chevronUp: "M5.5 15.5 12 9l6.5 6.5",
    chevronDown: "M5.5 8.5 12 15l6.5-6.5",
    chevronRight: "M9 5.5l6.5 6.5L9 18.5",
    moreHorizontal: "M4 12a.65.65 0 1 1 1.3 0 .65.65 0 1 1-1.3 0Zm7.35 0a.65.65 0 1 1 1.3 0 .65.65 0 1 1-1.3 0Zm7.35 0a.65.65 0 1 1 1.3 0 .65.65 0 1 1-1.3 0Z",
    minusCircle: "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0ZM8 12h8",
    sun: "M16.5 12a4.5 4.5 0 1 1-9 0 4.5 4.5 0 1 1 9 0ZM12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.4 1.4m11.2 11.2L19 19M5 19l1.4-1.4M17.6 6.4 19 5",
    moon: "M20.5 14.2a9 9 0 0 1-10.7-10.7 9 9 0 1 0 10.7 10.7ZM17 3v5m-2.5-2.5h5",
    logout: "M11 3H6a3 3 0 0 0-3 3v12a3 3 0 0 0 3 3h5M9 12h12m-5-5 5 5-5 5",
    bars: "M3 20v-9h5v9Zm5 0V4h8v16Zm8 0v-6h5v6Z",
    bell: "M5.5 10a6.5 6.5 0 1 1 13 0c0 4 2 5 2 7H3.5c0-2 2-3 2-7ZM10 20a2.4 2.4 0 0 0 4 0M12 2v1",
    gauge: "M3 18a10 10 0 1 1 18 0ZM12 15l5-6M6 13h.5M8 8l.4.5M12 6v.7",
    coins: "M13 13a5.5 5.5 0 1 1-11 0 5.5 5.5 0 0 1 11 0ZM10 5a7 7 0 1 1 6 12M7.5 11v4M16 7v4",
    mail: "M6 4.5h12a3 3 0 0 1 3 3v9a3 3 0 0 1-3 3H6a3 3 0 0 1-3-3v-9a3 3 0 0 1 3-3ZM3 7l9 6 9-6",
    image: "M6 3h12q3 0 3 3v12q0 3-3 3H6q-3 0-3-3V6q0-3 3-3Zm-3 14 5-5 3.5 3.5 5-5L21 15M14.5 7.5a1.5 1.5 0 1 1-3 0 1.5 1.5 0 1 1 3 0Z",
    shield: "M12 2q4 3 8 3v6q0 7-8 11-8-4-8-11V5q4 0 8-3ZM8.5 12l2.5 2.5 4.5-5",
    search: "M18 10.5a7.5 7.5 0 1 1-15 0 7.5 7.5 0 0 1 15 0ZM16 16l5 5",
    sliders: "M3 7h3m5 0h10M3 17h10m5 0h3M11 7a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0Zm7 10a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0Z",
    menu: "M3 5.5h18M3 12h14M3 18.5h18",
    percent: "M5 19 19 5M9 6.5a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0Zm11 11a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0Z",
    laptop: "M4 16V6q0-2 2-2h12q2 0 2 2v10M4 16h16l2 4H2Zm7 0h2",
    play: "M6 4.5q0-1.7 1.5-1l13 7.5q1.5 1 0 2l-13 7.5q-1.5.7-1.5-1Z",
    pause: "M6 4h3v16H6Zm9 0h3v16h-3Z",
  };
  ICONS.databaseWrite = ICONS.cacheWrite;
  ICONS.databaseRead = ICONS.cacheRead;
  ICONS.circleX = ICONS.xCircle;
  const ic = (name, size, color, sw) => h("svg", { viewBox: "0 0 24 24",
    class: "console-icon", "aria-hidden": "true", focusable: "false",
    width: size || 16, height: size || 16, fill: "none", stroke: "currentColor",
    "stroke-width": sw || 1.7, "stroke-linecap": "round", "stroke-linejoin": "round",
    style: { color: color, flex: "0 0 auto", display: "block" } },
    h("path", { d: ICONS[name] }));
  const Ic = { props: ["name", "size", "color", "sw"],
    render() { return ic(this.name, this.size, this.color, this.sw); } };
  /* 六个通道色:表格用中间档,浮层(CT)用浅一档 —— 浮层底色恒深,不跟主题走。
     刻意保留可区分的色相:全压成灰阶之后,堆叠柱与环形图相邻色块就只能靠
     tooltip 读,那是拿数据可读性换观感。饱和度统一压低让它们退到背景里,
     但亮度必须卡在中间档 —— 表格这一份要同时压在白底和近黑底上,
     再往深走一档(接近正文色那种深度)在深色主题里就糊得看不见了。
     cost 跟强调色同族(赭石):消费是这个站最常看的一列,让它和主按钮一个色系。
     cw 从琥珀挪到橄榄黄、err 往正红收:强调色换成赭石之后,原来那两个色
     跟它都只差一二十度色相,同一张堆叠图里「缓存写」「失败」「消费」会连成一片。 */
  const C = { in: "#5b8a6b", out: "#7d6da6", cr: "#4d7fa0", cw: "#97882f",
    cost: "#285abb", ctx: "#5b80b5", err: "#bf4038" };
  const CT = { in: "#7fae90", out: "#9d8fc4", cr: "#79a3c0", cw: "#bfae5c",
    cost: "#94baff", ctx: "#8fadd6", err: "#ef8080" };

  const tipRow = (label, value, color, top) => h("div", { style: Object.assign(
    { display: "flex", justifyContent: "space-between", gap: "20px" },
    top ? { borderTop: "1px solid rgba(255,255,255,.22)", marginTop: "3px",
      paddingTop: "4px" } : null) }, [
    h("span", { style: { opacity: 0.62 } }, label),
    h("span", { style: Object.assign({ fontWeight: 650, color: color }, MONO) },
      value)]);

  /* 悬浮明细挂在已有文字上,不再额外摆一个 info 圆点占位。 */
  const wrapTip = (node, rows, place) => h(naive.NTooltip,
    { placement: place || "left" }, {
    trigger: () => node,
    default: () => h("div", { style: { display: "flex", flexDirection: "column",
      gap: "3px", fontSize: "11.5px", minWidth: "182px" } }, rows),
  });

  const subline = (c) => (typeof c === "string"
    ? h(naive.NText, { depth: 3, style: SUBSTY }, () => c) : c);
  const stack = (top, bottom, align) => h("div", { style: { display: "flex",
    flexDirection: "column", alignItems: align || "flex-start", gap: "2px" } },
    [top, bottom == null ? null : subline(bottom)]);

  /* 统一描边小方块:模型 / 密钥 / 费用共用一种视觉,避免每列各造一套。 */
  const box = (kids, extra) => h("span", { style: Object.assign({
    display: "inline-flex", alignItems: "center", gap: "5px", height: "21px",
    padding: "0 7px", borderRadius: "6px", fontSize: "12px", fontWeight: 600,
    border: "1px solid rgba(127,127,127,.22)",
    background: "rgba(127,127,127,.08)" }, MONO, extra) }, kids);

  const modelChip = (m) => box([
    provIcon(m),
    h("span", { style: { whiteSpace: "nowrap" } }, m),
  ], { paddingLeft: "4px" });

  /* 费用只留一枚描边胶囊:数字本身就是重点,不用图标再抢一次注意力。 */
  const costChip = (txt, color) => box([
    color ? null : h("span", { style: { opacity: 0.5, fontWeight: 600 } }, "$"),
    h("span", null, txt),
  ], { fontSize: "12.5px", fontWeight: 700, padding: "0 8px", color: color,
    borderColor: color ? color + "55" : undefined,
    background: color ? color + "18" : undefined });

  /* 耗时两行各配一条 2px 竖条,颜色逐行判定,比并排两枚彩色 chip 安静得多。 */
  const timeRow = (label, val, lv) => h("div", { style: { display: "flex",
    alignItems: "center", gap: "6px" } }, [
    h("span", { style: { width: "2px", height: "11px", borderRadius: "99px",
      flex: "0 0 auto",
      background: SEM[lv] ? sem(lv) : "rgba(127,127,127,.4)" } }),
    h("span", { style: { fontSize: "11px", opacity: 0.56 } }, label),
    h("span", { style: Object.assign({ fontSize: "12px", fontWeight: 650,
      color: SEM[lv] ? sem(lv) : undefined }, MONO) }, val)]);

  /* 统计胶囊:一条竖色条 + 标签 + 数值,不放图标,把注意力留给上方大卡片。 */
  const pill = (label, value, color) => h("span", { style: {
    display: "inline-flex", alignItems: "center", gap: "6px", height: "24px",
    padding: "0 9px", borderRadius: "7px", fontSize: "11.5px",
    border: "1px solid rgba(127,127,127,.2)",
    background: "rgba(127,127,127,.06)" } }, [
    h("span", { style: { width: "2px", height: "12px", borderRadius: "99px",
      flex: "0 0 auto", background: color } }),
    h("span", { style: { opacity: 0.6 } }, label),
    h("span", { style: Object.assign({ fontWeight: 650, fontSize: "12px" },
      MONO) }, value)]);
  const Pills = { props: ["items"], render() {
    return h(naive.NSpace, { size: 6, wrap: true, align: "center" },
      () => this.items.map((x) => pill(x[0], x[1], x[2])));
  } };

  /* 指标的层级固定为名称、数值、口径,与各页面共用一套视觉。
     value2 给「今日 / 累计」这种主副双值:副值同色系但降饱和,不抢主值。
     rows 给需要两行指标的卡(如 RPM / TPM),此时不显示 value。 */
  const PageTitle = {
    props: ["text"],
    render() { return h("span", { class: "console-title" }, this.text); },
  };

  /* 默认只拆分展示，保留原始精度。只有明确 opt-in 的非金额统计才动：
     首次进入视区短促递增，真实更新翻动变化的位数，重渲染/滚动不重播。 */
  const MetricValue = {
    props: { value: [String, Number], animate: Boolean },
    setup(props) {
      const root = ref(null), intermediate = ref(null), previous = ref(""), changed = ref(false);
      const text = computed(() => String(props.value == null ? "—" : props.value));
      const parts = computed(() => /^([+\-]?[$¥]?)([\d,]+(?:\.\d+)?)(.*)$/.exec(text.value));
      // 白名单仅允许计数与缩写数量；金额、百分比、时长均保持稳定。
      const eligible = computed(() => props.animate && /^(?:\d[\d,]*)(?:\.\d+)?(?:[KMB]| 项模型)?$/.test(text.value));
      const media = window.matchMedia("(prefers-reduced-motion: reduce)");
      const reduced = ref(media.matches);
      let observer, frame = 0, timer = 0, visible = false, entered = false;
      const stop = () => {
        cancelAnimationFrame(frame); clearTimeout(timer);
        intermediate.value = null; changed.value = false;
      };
      const enter = () => {
        if (entered) return;
        entered = true;
        if (!eligible.value || reduced.value || !parts.value) return;
        const final = parts.value[2], amount = Number(final.replace(/,/g, ""));
        if (!Number.isFinite(amount) || amount === 0) return;
        const decimals = (final.split(".")[1] || "").length;
        const formatter = new Intl.NumberFormat("en-US", { useGrouping: final.includes(","),
          minimumFractionDigits: decimals, maximumFractionDigits: decimals });
        const start = performance.now();
        intermediate.value = formatter.format(0);
        const tick = (now) => {
          const progress = Math.min(1, (now - start) / 280);
          intermediate.value = progress < 1 ? formatter.format(amount * (1 - Math.pow(1 - progress, 3))) : null;
          if (progress < 1) frame = requestAnimationFrame(tick);
        };
        frame = requestAnimationFrame(tick);
      };
      const onMotion = (event) => { reduced.value = event.matches; if (event.matches) stop(); };
      onMounted(() => {
        media.addEventListener("change", onMotion);
        if (!props.animate) return;
        observer = new IntersectionObserver((entries) => {
          visible = entries[0].isIntersecting;
          if (visible) enter(); else stop();
        });
        observer.observe(root.value);
      });
      watch(text, (_, old) => {
        stop();
        if (!entered || !visible || reduced.value || !eligible.value) return;
        previous.value = old;
        changed.value = true;
        timer = setTimeout(() => { changed.value = false; }, 280);
      });
      onUnmounted(() => { stop(); observer?.disconnect(); media.removeEventListener("change", onMotion); });
      return () => {
        const match = parts.value;
        if (!match) return h("span", { ref: root, class: "console-value-text" }, text.value);
        const digits = match[2], before = previous.value.replace(/[^\d,.]/g, "").padStart(digits.length, " ");
        return h("span", { ref: root, class: ["console-number", { "is-updating": changed.value }],
          "aria-label": text.value, "data-motion": intermediate.value !== null ? "counting" : changed.value ? "updated" : "idle" }, [
          match[1] ? h("span", { class: "console-number-prefix", "aria-hidden": "true" }, match[1]) : null,
          h("span", { class: "console-number-digits", "aria-hidden": "true" }, [
            h("span", { class: "console-number-reserve" }, digits),
            h("span", { class: "console-number-display" }, intermediate.value !== null ? intermediate.value :
              Array.from(digits, (digit, i) => h("span", { key: i + ":" + digit,
                class: changed.value && before[i] !== digit ? "console-digit-changed" : null }, digit))),
          ]),
          match[3] ? h("span", { class: "console-number-unit", "aria-hidden": "true" }, match[3]) : null,
        ]);
      };
    },
  };
  const StatCard = {
    props: ["label", "value", "value2", "sub", "sub2", "color", "icon", "tint",
      "rows", "tone", "animate"],
    render() {
      const big = (txt) => h("span", { class: "console-metric-value" }, h(MetricValue, { value: txt, animate: this.animate }));
      let body;
      if (this.rows && this.rows.length) {
        body = h("div", { style: { display: "flex", flexDirection: "column",
          gap: "1px" } }, this.rows.map((r) => h("div", { style: {
            display: "flex", alignItems: "baseline", gap: "6px" } }, [
          h("span", { class: "console-metric-row-value" }, h(MetricValue, { value: r[1] })),
          h("span", { style: { fontSize: "11.5px", opacity: 0.55 } }, r[0]),
        ])));
      } else {
        body = h("div", { style: { display: "flex", alignItems: "baseline",
          gap: "5px", flexWrap: "wrap" } }, [
          big(this.value),
          this.value2 == null ? null : h("span", { class: "console-metric-secondary" },
            "/ " + this.value2),
        ]);
      }
      return h(naive.NCard, { size: "small", bordered: true,
        class: ["console-metric", this.tone ? "console-tone-" + this.tone : null], style: { height: "100%" } }, () => [
        h("div", { class: "console-metric-heading" }, [
          h("span", null, this.label),
          h("span", { class: "console-metric-icon" }, ic(this.icon, 18)),
        ]),
        body,
        this.sub == null ? null : h("div", { class: "console-metric-note" }, this.sub),
        this.sub2 == null ? null : h("div", { class: "console-metric-note" }, this.sub2),
      ]);
    },
  };
  /* 用户看的是等待时间:10 秒内绿、25 秒内黄，再慢才红。 */
  const elapsedLv = (s) => (s <= 10 ? "success"
    : s <= 25 ? "warning" : "error");
  const frtLv = (s) => (s <= 1.5 ? "success" : s <= 5 ? "warning" : "error");

  // 首次试调常只有几个 token，固定四位小数会把真实扣款显示为零。
  const chargeFormat = new Intl.NumberFormat("en-US", {
    useGrouping: false, minimumFractionDigits: 4, maximumFractionDigits: 12,
  });
  function chargeDigits(n) {
    return n && Math.abs(n) < 1e-12 ? n.toExponential(3) : chargeFormat.format(n);
  }
  function usageAmount(value) {
    return (value < 0 ? "-$" : "$") + chargeDigits(Math.abs(value || 0));
  }

  /* 缓存读写与请求 ID 从冻结快照读取；历史缺失字段给 null，不能冒充 0。 */
  function normUsage(row, keyNames) {
    const snap = row.pricing_snapshot || {};
    const mode = row.billing_mode || snap.mode || "free";
    const ctx = snap.total_ctx == null ? null : Number(snap.total_ctx);
    const inTok = row.input_tokens ?? null;
    const cacheRead = snap.cache_read_tokens == null ? null : Number(snap.cache_read_tokens);
    // Old zero values conflated absent fields with measured zero; never infer writes from a read hit.
    const cacheWrite = snap.cache_write_tokens == null || (!snap.cache_usage_version && Number(snap.cache_write_tokens) === 0)
      ? null : Number(snap.cache_write_tokens);
    const cacheSplit = cacheRead != null && cacheWrite != null;
    const hasPx = snap.input_price != null || snap.output_price != null;
    const end = snap.end_reason;
    const ok = !end || end === "done";
    const status = snap.http_status ? "HTTP " + snap.http_status : "";
    const reason = ok ? "" : snap.failure_reason || END_TEXT[end] || end;
    const ms = Math.max(0, Number(row.duration_ms) || 0);
    /* 非流请求只有完整 JSON 到达这一刻可观察，故客户端可见首字等于总耗时。
       这里同时兼容修复前没有 frt_ms 的历史非流记录。 */
    const fallbackFirst = ok && !row.stream && snap.frt_ms == null;
    const frt = snap.frt_ms == null ? (fallbackFirst ? ms : null)
      : Number(snap.frt_ms);
    const result = {
      id: row.id,
      t: row.created_at,
      ip: snap.client_ip || null,
      keyId: row.api_key_id,
      key: (keyNames && keyNames[row.api_key_id]) ||
        (row.api_key_id ? "#" + row.api_key_id : snap.project_id ? "账号试调" : "未记录"),
      channel: row.channel || "",
      model: row.model || "—",
      mode: mode,
      free: mode === "free",
      perReq: mode === "per_request",
      ratio: snap.rate_multiplier == null ? null : Number(snap.rate_multiplier),
      tier: snap.tier || null,
      thr: snap.long_threshold || null,
      i: inTok,
      o: row.output_tokens ?? null,
      ctx: ctx,
      cacheRead: cacheRead,
      cacheWrite: cacheWrite,
      // 与上游缓存报表一致，total_ctx 已包含缓存读写，只有读取算命中。
      cacheHitRate: row.token_source === "upstream" && (end == null || end === "done") &&
        ctx > 0 && cacheRead != null && cacheRead >= 0 && cacheRead <= ctx
        ? 100 * cacheRead / ctx : null,
      cacheWriteTTLValid: snap.cache_write_ttl_valid,
      cacheWriteTTLSource: snap.cache_write_ttl_source,
      cacheWrite5m: snap.cache_write_ttl_valid ? snap.cache_write_5m_tokens : null,
      cacheWrite1h: snap.cache_write_ttl_valid ? snap.cache_write_1h_tokens : null,
      cacheWrite30m: snap.cache_write_ttl_valid ? snap.cache_write_30m_tokens : null,
      cacheWrite12h: snap.cache_write_ttl_valid ? snap.cache_write_12h_tokens : null,
      cacheWriteUnclassified: snap.cache_write_ttl_valid ? snap.cache_write_unclassified_tokens : null,
      cacheSplit: cacheSplit,
      cacheMissing: row.token_source === "upstream" && snap.cache_usage_version >= 4 ? "无有效上报" : "未记录",
      legacyCache: !snap.cache_usage_version && cacheRead == null && cacheWrite == null && ctx != null && inTok != null,
      /* 旧快照只保留合计，不能据此猜测读写分配。 */
      cache: cacheSplit ? cacheRead + cacheWrite
        : ctx == null || inTok == null ? null : Math.max(0, ctx - inTok),
      imageParts: snap.image_input_price == null ? null : [
        {name:"文字输入",count:snap.text_input_tokens,price:snap.input_price},
        {name:"图片输入",count:snap.image_input_tokens,price:snap.image_input_price},
        ...(cacheRead==null?[]:[
          {name:"文字缓存读",count:snap.text_cache_read_tokens,price:snap.cache_read_price},
          {name:"图片缓存读",count:snap.image_cache_read_tokens,price:snap.image_cache_read_price}]),
        {name:"图片输出",count:row.output_tokens,price:snap.output_price}
      ],
      px: hasPx ? { i: snap.input_price, o: snap.output_price,
        cr: snap.cache_read_price, cw: snap.cache_write_price,
        cw5m: snap.cache_write_5m_price, cw1h: snap.cache_write_1h_price,
        cw30: snap.cache_write_30m_price, cw12: snap.cache_write_12h_price } : null,
      perPrice: snap.per_request_price == null ? null : snap.per_request_price,
      units: snap.units || null,
      list: row.cost || 0,
      cost: row.actual_cost || 0,
      beforeSubsidy: snap.before_subsidy_cost,
      switchSubsidy: snap.cache_switch_subsidy,
      switchTokens: snap.cache_switch_tokens,
      ms: ms,
      frt: frt, fallbackFirst,
      stream: !!row.stream,
      ok, status, reason, failure: [status, reason].filter(Boolean).join(" · "),
      end: end || null,
      rid: snap.request_id || null,
      project: snap.team_id ? "团队 #"+snap.team_id+" · 成员资格 #"+snap.member_id+
        " · 使用人 #"+snap.holder_id+(snap.seat_id?" · 席位 #"+snap.seat_id:" · 负责人钱包") :
        snap.project_id || "历史记录未标注",
      ledger: row.ledger_id ? "#" + row.ledger_id + " · " + usageAmount(row.ledger_amount)
        : mode === "unmetered" ? "未扣余额"
        : !snap.policy ? "未记录"
        : snap.policy === "balance" && row.actual_cost > 0 ? "未匹配到流水" : "未扣余额",
      policy: snap.policy || null,
      source: snap.source || null,
      tokenSource: ({ estimate: "估算", upstream: "上游实测", manual: "人工核对上游用量", per_request: "按次", none: "未计量" })[row.token_source] || row.token_source || null,
    };
    result.writeTiers = cacheWriteTiers(result);
    return result;
  }
  // Use only the prices and TTL breakdown frozen at settlement.
  function cacheWriteTiers(r) {
    if (r.cacheWriteTTLValid !== true) return [];
    const note = r.cacheWriteTTLSource==="request" ? "（按请求）" : r.cacheWriteTTLSource==="default" ? "（默认）" : "";
    const tiers = r.cacheWrite5m != null || r.cacheWrite1h != null ? [
      {label:"写入 · 5 分钟"+note, tokens:r.cacheWrite5m, price:r.px?.cw5m},
      {label:"写入 · 1 小时"+note, tokens:r.cacheWrite1h, price:r.px?.cw1h},
    ].filter(part=>part.tokens!=null && (!note || part.tokens!==0)) : [
      {label:"写入 · 30 分钟", tokens:r.cacheWrite30m, price:r.px?.cw30},
      {label:"写入 · 12 小时", tokens:r.cacheWrite12h, price:r.px?.cw12},
    ];
    const counts = [...tiers.map(part=>part.tokens), r.cacheWriteUnclassified];
    return counts.every(n=>Number.isSafeInteger(n) && n>=0) &&
      counts.reduce((sum,n)=>sum+n,0)===r.cacheWrite ? tiers : [];
  }
  function cacheWriteParts(r) {
    const total = r.cacheWrite;
    if (!(total > 0)) return [];
    const base = r.px?.cw ?? r.px?.i;
    const tiers = r.writeTiers ?? cacheWriteTiers(r);
    if (tiers.length) return [...tiers, {label:"写入 · 未分档", tokens:r.cacheWriteUnclassified, price:base}]
      .filter(part => part.tokens > 0);
    return [{label:"输入 · 缓存写", tokens:total, price:base}];
  }
  const tpsOf = (r) => (r.ms > 0 && r.o > 0 ? Math.round(r.o / (r.ms / 1000)) : 0);
  const kindOf = (r) => (!r.ok ? ["失败", C.err]
    : r.free ? ["免费", sem("success")] : ["消耗", null]);
  const END_TEXT = { done: "正常结束", rejected: "请求被拒绝", error: "上游失败", eof: "上游中断", client_gone: "客户端断开",
    scanner_error: "响应解析失败", idle_timeout: "长时间无输出" };

  /* 日志共用的紧凑单元格。按钮既是 hover 锚点，也是键盘/触屏说明入口；
     不把表格变成只能靠颜色和鼠标猜含义的图标墙。 */
  const UsageHint = {
    props: ["label", "cellClass", "activate"],
    setup(props, { slots }) {
      const show = ref(false);
      return () => h(naive.NTooltip, {
        show: show.value, placement: "top", trigger: "hover",
        "onUpdate:show": (v) => { show.value = v; },
        onClickoutside: () => { show.value = false; },
      }, {
        trigger: () => h("button", {
          type: "button", class: ["usage-hint", props.cellClass, props.activate ? "usage-action" : null],
          "aria-label": props.label,
          onFocus: () => { show.value = true; },
          onBlur: () => { show.value = false; },
          onKeydown: (e) => { if (e.key === "Escape") show.value = false; },
          onClick: () => {
            show.value = !props.activate;
            if (props.activate) props.activate();
          },
        }, h("span", { class: "usage-hint-content", "aria-hidden": "true" },
          slots.default())),
        default: () => h("div", { class: "usage-tip" }, slots.tip
          ? slots.tip() : props.label),
      });
    },
  };
  const usageHint = (label, content, options) => {
    const o = options || {};
    return h(UsageHint, { label: label, cellClass: o.class, activate: o.activate }, {
      default: () => content, tip: o.tip ? () => o.tip : undefined,
    });
  };
  const usageDatum = (icon, value, tone) => h("span", {
    class: "usage-datum", style: { color: SEM[tone] ? sem(tone)
      : (dark.value ? CT[tone] : C[tone]) },
  }, [ic(icon, 14), h("span", null, value)]);
  const usageTime = (r) => {
    const elapsed = (r.ms / 1000).toFixed(2) + " s";
    const first = r.frt == null ? "—" : (r.frt / 1000).toFixed(2) + " s";
    const speed = r.ms > 0 && r.o != null ? tpsOf(r) + " t/s" : "—";
    return usageHint("总耗时 " + elapsed + "；首字 " + first + "；速度 " + speed,
      h("span", { class: "usage-metrics" }, [
        usageDatum("clock", elapsed, elapsedLv(r.ms / 1000)),
        usageDatum("bolt", first, r.frt == null ? null : frtLv(r.frt / 1000)),
        usageDatum("gauge", speed),
      ]), { tip: [tipRow("总耗时", elapsed),
        tipRow(r.stream ? "首字延迟" : "首字（非流式完整响应）", first),
        tipRow("速度（输出 / 总耗时）", speed),
        h("div", { class: "usage-tip-note" }, "耗时：≤10s 绿 · ≤25s 黄 · >25s 红"),
        r.frt == null ? h("div", { class: "usage-tip-note" }, "此记录没有首字数据") : null,
      ] });
  };
  const usageTokens = (r) => {
    const input = r.i == null ? "未记录" : nf(r.i);
    const output = r.o == null ? "未记录" : nf(r.o);
    const read = r.cacheRead == null ? r.cacheMissing : nf(r.cacheRead);
    const write = r.cacheWrite == null ? r.cacheMissing : nf(r.cacheWrite);
    const hit = r.cacheHitRate == null ? "—" : r.cacheHitRate.toFixed(1) + "%";
    const datum = (icon, value, tone, cached, text = nf(value)) => h("span", {
      class: ["usage-token-datum", cached ? "usage-token-cache" : null,
        cached && (value == null || value === 0) ? "is-muted" : null],
    }, [
      ic(icon, cached ? 18 : 14, dark.value ? CT[tone] : C[tone]),
      h("span", { class: "usage-token-value" }, value == null ? "—" : text),
    ]);
    return usageHint("输入 " + input + "；输出 " + output +
      "；缓存写 " + write + "；缓存命中率 " + hit + "；缓存读取 " + read,
      h("span", { class: "usage-tokens" }, [
        datum("arrowDown", r.i, "in"),
        datum("arrowUp", r.o, "out"),
        datum("databaseWrite", r.cacheWrite, "cw", true),
        datum("databaseRead", r.cacheHitRate, "cr", true, hit),
      ]), { class: "usage-token-hint", tip: [tipRow("输入", input, CT.in), tipRow("输出", output, CT.out),
        tipRow("缓存写", write, CT.cw),
        tipRow("缓存命中率", hit, CT.cr),
        tipRow("缓存读取", read, CT.cr),
        ...(r.cacheWriteTTLValid ? cacheWriteParts(r).map(part => tipRow(part.label, nf(part.tokens), CT.cw)) : []),
        r.cacheWriteTTLValid === false ? h("div", { class: "usage-tip-note" },
          "上游写入分档不完整或与合计不符，按合计和基础写入价结算。") : null,
        r.ctx == null ? null : tipRow("判定 ctx", nf(r.ctx) +
          (r.thr ? " / " + nf(r.thr) : ""), CT.ctx),
        tipRow("计量来源", r.tokenSource || "—"),
        tipRow("合计" + (r.cache == null ? "（不含未知缓存）" : ""),
          r.i == null || r.o == null ? "—" : nf(r.i + r.o + (r.cache || 0)), undefined, true),
        r.cacheSplit ? null : h("div", { class: "usage-tip-note" },
          "— 表示缺少有效记录，0 表示上游明确报告为零。未命中的输入不计为缓存写入。"),
      ] });
  };
  const usageCost = (r) => {
    if (r.mode === "unmetered") return usageHint("未计量，不扣费", "未扣费");
    const rows = [tipRow("策略 / 模式", (POLICY[r.policy] || r.policy || "—") +
      " / " + (MODE[r.mode] || r.mode))];
    const price = (v) => v == null ? "—" : usageAmount(Number(v));
    if (r.imageParts) {
      for(const part of r.imageParts)rows.push(tipRow(part.name, nf(part.count)+" × "+price(part.price)+" /M"));
    } else if (r.px) {
      rows.push(tipRow("输入价", price(r.px.i) + " /M", CT.in),
        tipRow("输出价", price(r.px.o) + " /M", CT.out));
      if (r.px.cr != null) rows.push(tipRow("缓存读价", price(r.px.cr) + " /M", CT.cr));
      if (r.px.cw != null) rows.push(tipRow("缓存写价", price(r.px.cw) + " /M", CT.cw));
      for (const part of r.writeTiers) if (part.price != null)
        rows.push(tipRow(part.label+"价", price(part.price) + " /M", CT.cw));
      rows.push(tipRow("档位", r.tier === "long" ? "长上下文" : "标准"));
    } else if (r.perReq) {
      rows.push(tipRow("按次单价", price(r.perPrice)), tipRow("次数", nf(r.units || 1)));
    } else rows.push(tipRow("定价快照", "未记录"));
    if (r.ratio != null) rows.push(tipRow("分组倍率", r.ratio + "x"));
    rows.push(tipRow("原价", usageAmount(r.list)));
    if (r.switchSubsidy>0) rows.push(tipRow("补贴前费用", usageAmount(r.beforeSubsidy)),
      tipRow("切号缓存补贴", usageAmount(-r.switchSubsidy)));
    rows.push(tipRow("计量费用", usageAmount(r.cost), CT.cost, true));
    return usageHint("计量费用 " + usageAmount(r.cost) + "，查看定价明细",
      h("span", { class: "usage-cost" }, usageAmount(r.cost)), { tip: rows });
  };

  /* 用户记录与全站日志只在客户列上不同，其余展示共用；筛选/分页仍由各页面负责。 */
  function usageColumns(onDetail, onUser) {
    return [
      { title: "时间", key: "t", width: 152, render: (r) =>
        h("span", { class: "usage-date" }, absTime(r.t)) },
      { title: "IP", key: "ip", width: 160, render: (r) =>
        usageHint("请求 IP：" + (r.ip || "未记录"), h("span", {
          class: "usage-ellipsis usage-date" }, r.ip || "—"), { class: "usage-identity" }) },
      ...(onUser ? [{ title: "客户", key: "email", width: 176, render: (r) =>
        usageHint(r.email + " · 点击筛选该用户", h("span", {
          class: "usage-ellipsis" }, r.email), { activate: () => onUser(r), class: "usage-identity" }) }] : []),
      { title: "API 密钥", key: "key", width: 116, render: (r) =>
        usageHint("API 密钥：" + r.key + (r.keyId ? " (#" + r.keyId + ")" : ""), [
          ic("key", 14), h("span", { class: "usage-ellipsis" }, r.key),
        ], { class: "usage-identity" }) },
      { title: "模型", key: "model", minWidth: 200, render: (r) =>
        h("div", { class: "usage-model" }, [
          usageHint(r.model, [
            provIcon(r.model, 16), h("span", { class: "usage-ellipsis" }, r.model),
          ], { class: "usage-identity" }),
          usageHint(r.stream ? "流式响应" : "非流式响应", ic(r.stream ? "stream" : "response", 15),
            { class: "usage-icon usage-secondary" }),
        ]) },
      { title: "计费", key: "mode", width: 76, align: "center", render: (r) =>
        usageHint((POLICY[r.policy] || r.policy || "未记录策略") + " · " +
          (MODE[r.mode] || r.mode) + (r.tier === "long" ? " · 长上下文" : ""),
        ic(r.free ? "gift" : r.policy === "quota" ? "gauge" :
          r.policy === "balance" ? "wallet" : r.perReq ? "tag" : "coins", 17),
        { class: "usage-icon" }) },
      { title: "Tokens", key: "i", width: 236, render: usageTokens },
      { title: "结果", key: "end", width: 178, render: (r) =>
        r.ok ? usageHint("成功 · 正常结束", [ic("circleCheck", 16, sem("success")), "成功"])
          : usageHint(r.failure, [
            h("span", { class: "usage-result-status", style: {color:sem("error")} },
              [ic("circleX", 15), r.status || "失败"]),
            h("span", { class: "usage-result-reason" }, r.reason),
          ], { class:"usage-result", activate: () => onDetail(r) }) },
      { title: "扣费", key: "cost", width: 112, render: usageCost },
      { title: "耗时", key: "ms", width: 116, render: usageTime },
      { title: "详情", key: "detail", width: 56, align: "center", render: (r) =>
        usageHint("查看请求详情", ic("eye", 17), {
          class: "usage-icon usage-action", activate: () => onDetail(r),
        }) },
    ];
  }

  const EXPIRY_PRESETS = [["永不过期", 0], ["1 小时", 3600], ["1 天", 86400],
    ["7 天", 7 * 86400], ["30 天", 30 * 86400], ["1 年", 365 * 86400]];
  /* CC Switch 一键导入:本机客户端注册的 ccswitch:// 协议,由客户端自行解析。 */
  const CCSWITCH_APPS = {
    claude: { label: "Claude", defaultName: "My Claude", fields: [
      ["model", "主模型", true], ["haikuModel", "Haiku 模型", false],
      ["sonnetModel", "Sonnet 模型", false], ["opusModel", "Opus 模型", false]] },
    codex: { label: "Codex", defaultName: "My Codex",
      fields: [["model", "主模型", true]] },
    gemini: { label: "Gemini", defaultName: "My Gemini",
      fields: [["model", "主模型", true]] },
  };
  const selectedEndpoint = Vue.ref("");
  const endpointOptions = Vue.computed(() => window.BitSite?.api_endpoints?.map(e=>({label:e.name,value:e.url})) || []);
  const ccServerAddress = () => endpointOptions.value.find(e=>e.value===selectedEndpoint.value)?.value ||
    endpointOptions.value[0]?.value || (location.origin + BASE).replace(/\/+$/, "");
  function buildCCSwitchURL(app, name, models, apiKey) {
    const server = ccServerAddress();
    const p = new URLSearchParams();
    p.set("resource", "provider");
    p.set("app", app);
    p.set("name", name);
    p.set("endpoint", app === "codex" ? server + "/v1" : server);
    p.set("apiKey", apiKey.indexOf("sk-") === 0 ? apiKey : "sk-" + apiKey);
    Object.keys(models).forEach((k) => { if (models[k]) p.set(k, models[k]); });
    p.set("homepage", server);
    p.set("enabled", "true");
    return "ccswitch://v1/import?" + p.toString();
  }
  /* 用密钥本身当 bearer 打 /v1/models,拿到的就是这把钥匙真能用的模型。 */
  async function ccLoadModels(apiKey, signal) {
    const response = await fetch(BASE + "/v1/models",
      { signal, headers: { Authorization: "Bearer " + apiKey } });
    const data = response.ok && (await response.json())?.data;
    if (!Array.isArray(data) || data.some(m => typeof m?.id !== "string" || !m.id.trim())) {
      throw new Error("模型列表响应不完整");
    }
    return data.map(m => m.id);
  }

  /* ---- 图表:纯 div / 内联 SVG,不引图表库 ----
     柱状图用 div 高度百分比 + flex 均分:天然跟随容器宽度,不用算 viewBox,
     也不会因 preserveAspectRatio 把描边拉扁。SVG 只用在环形图(尺寸固定)。 */
  const BarChart = {
    props: ["items", "color", "height", "unit"],
    setup(props) {
      const max = computed(() => Math.max.apply(null,
        [0].concat((props.items || []).map((x) => x.value || 0))) || 1);
      return { max: max };
    },
    render() {
      const h0 = this.height || 108;
      const items = this.items || [];
      const bars = items.map((x) => {
        const v = x.value || 0;
        /* 有值就至少给 2px:0.3% 的柱子渲染成 0 高度,看着像那天没数据,
           而「没数据」和「量很小」是两件事。 */
        const pct = v > 0 ? Math.max((v / this.max) * 100, 2) : 0;
        const bar = h("div", { class: "console-chart-column", tabindex: 0,
          role: "img", "aria-label": x.label + ": " + (x.text != null ? x.text : nf(v)),
          style: { height: h0 + "px" } }, [
          h("div", { class: "console-chart-bar", style: { height: pct + "%",
            background: v > 0 ? this.color : "rgba(127,127,127,.13)",
            minHeight: "2px" } }),
        ]);
        return wrapTip(bar, [tipRow(x.label, x.text != null ? x.text : nf(v))], "top");
      });
      /* X 轴只标首末与中点:14 个日期标签在 300px 宽里必然叠字。 */
      const n = items.length;
      const ticks = n ? [0, Math.floor((n - 1) / 2), n - 1]
        .filter((i, k, a) => a.indexOf(i) === k) : [];
      return h("div", { class: "console-chart" }, [
        h("div", { class: "console-chart-plot" }, bars),
        h("div", { class: "console-chart-ticks" },
          ticks.map((i) => h("span", null, items[i].label))),
      ]);
    },
  };

  /* 环形图:一圈 circle 用 stroke-dasharray 拼扇区。尺寸固定,不参与自适应,
     所以可以放心用 SVG 而不必处理 viewBox 缩放。

     图本身不接指针事件:每个扇区都是一整个 circle 元素,后画的那个会盖住整圈,
     hover 永远只命中最后一段(实测 Playwright 报 intercepts pointer events)。
     明细由旁边的图例承载 —— 图例是文字行,悬浮区域清晰且可读屏。 */
  const Donut = {
    props: ["items", "size", "thickness", "center", "sub"],
    render() {
      const size = this.size || 132;
      const th = this.thickness || 13;
      const r = (size - th) / 2;
      const cir = 2 * Math.PI * r;
      const items = (this.items || []).filter((x) => (x.value || 0) > 0);
      const total = items.reduce((a, x) => a + (x.value || 0), 0);
      let acc = 0;
      const arcs = items.map((x) => {
        const frac = x.value / total;
        const node = h("circle", { cx: size / 2, cy: size / 2, r: r,
          fill: "none", stroke: x.color, "stroke-width": th,
          "stroke-dasharray": (frac * cir) + " " + cir,
          "stroke-dashoffset": -acc * cir,
          /* 旋转到 12 点起画:SVG 的 0 度在 3 点,直接画会让第一段从右侧开始。 */
          transform: "rotate(-90 " + (size / 2) + " " + (size / 2) + ")" });
        acc += frac;
        return node;
      });
      return h("div", { style: { position: "relative", width: size + "px",
        height: size + "px", flex: "0 0 auto" } }, [
        h("svg", { width: size, height: size,
          style: { pointerEvents: "none" } },
          [h("circle", { cx: size / 2, cy: size / 2, r: r, fill: "none",
            stroke: "rgba(127,127,127,.12)", "stroke-width": th })]
            .concat(arcs)),
        h("div", { style: { position: "absolute", inset: 0, display: "grid",
          placeItems: "center", textAlign: "center", pointerEvents: "none" } },
          h("div", null, [
            h("div", { class: "console-donut-value" }, h(MetricValue, { value: this.center })),
            this.sub == null ? null : h("div", { class: "console-donut-label" }, this.sub),
          ])),
      ]);
    },
  };

  /* 头像:有图用图,没图用邮箱首字母 + 主题渐变。size 与圆角都可调,
     顶栏用小圆、资料页用大圆角方块(参考图形态)。 */
  const Avatar = {
    props: ["src", "text", "size", "radius", "font"],
    render() {
      const sz = this.size || 40;
      const st = { width: sz + "px", height: sz + "px", flex: "0 0 auto",
        borderRadius: this.radius || "50%", overflow: "hidden",
        display: "grid", placeItems: "center" };
      if (this.src)
        return h("img", { src: this.src, alt: "",
          style: Object.assign({ objectFit: "cover" }, st) });
      return h("span", { style: Object.assign({
        background: "#285abb", color: "#fff",
        fontWeight: 700, lineHeight: 1,
        fontSize: (this.font || Math.round(sz * 0.42)) + "px" }, st) },
        String(this.text || "?").slice(0, 1).toUpperCase());
    },
  };

  /* 前端压缩头像:canvas 缩到 256px 内,再按质量二分逼近目标字节数。
     压不到就拒绝,不静默上传超大图 —— data URI 是要塞进 /api/me 响应的。
     GIF 不能压(canvas 会丢掉动画),只校验大小后原样返回。 */
  const AVATAR_MAX = 20 * 1024;
  function shrinkAvatar(file) {
    return new Promise(function (resolve, reject) {
      if (!/^image\//.test(file.type))
        return reject(new Error("请选择图片文件"));
      const fr = new FileReader();
      fr.onerror = () => reject(new Error("读取文件失败"));
      fr.onload = () => {
        const raw = String(fr.result);
        if (file.type === "image/gif") {
          if (raw.length > 28000)
            return reject(new Error("GIF 不做压缩,请自行控制在 20KB 以内"));
          return resolve(raw);
        }
        const img = new Image();
        img.onerror = () => reject(new Error("图片解析失败"));
        img.onload = () => {
          const side = Math.min(img.width, img.height);
          const cv = document.createElement("canvas");
          cv.width = cv.height = Math.min(side, 256);
          const cx = cv.getContext("2d");
          /* 居中裁成正方形:头像容器是方的,直接缩放会把人脸压扁。 */
          cx.drawImage(img, (img.width - side) / 2, (img.height - side) / 2,
            side, side, 0, 0, cv.width, cv.height);
          let q = 0.9;
          let out = cv.toDataURL("image/webp", q);
          /* webp 不被支持时 toDataURL 会静默回落成 png,那就改走 jpeg。 */
          const type = out.indexOf("data:image/webp") === 0 ? "image/webp"
            : "image/jpeg";
          for (let i = 0; i < 8 && out.length > 28000; i++) {
            q -= 0.1;
            out = cv.toDataURL(type, Math.max(q, 0.2));
          }
          if (out.length > 28000)
            return reject(new Error("图片过大,压缩后仍超过 20KB"));
          resolve(out);
        };
        img.src = raw;
      };
      fr.readAsDataURL(file);
    });
  }

  const go = (hash) => { location.hash = hash; };

  window.BitSite = Vue.reactive({ name: "bit-api", features: {} });
  function balancePage() {
    const { recharge, orders } = window.BitSite.features;
    return recharge !== false ? "recharge" : orders !== false ? "orders" : null;
  }
  const SETTINGS_NAV = [
    ["overview", "设置概览", "grid", "当前配置", "注册、邮件、充值与备份状态"],
    ["publish", "通用设置", "gear", "站点运营", "品牌、首页、联系信息与发布", "governance"],
    ["features", "功能开关", "grid", "当前配置", "在线体验、生图、团队、签到、官网、模型广场、用量排行、充值、兑换、发票与套餐"],
    ["registration", "注册登录设置", "user", "账号安全", "注册开关、邮箱注册、邀请码、登录与验证"],
    ["gateway", "网关服务", "server", "业务配置", "未指定输出上限时，每份回答在途预占的默认输出 Token 数"],
    ["endpoints", "API 端点", "network", "业务配置", "接入地址、默认端点与备用端点"],
    ["defaults", "默认配置", "grid", "用户与权益", "新用户初始余额、并发、RPM"],
    ["verification", "验证码与人机验证", "shield", "账号安全", "Cloudflare CF Turnstile 登录、注册、发送验证码、找回密码、有效期、冷却和错误次数"],
    ["sms", "短信服务", "chat", "账号安全", "注册手机验证、阿里云短信、号码认证、腾讯云、Twilio、HTTPS 网关"],
    ["mail", "邮件与通知", "mail", "业务配置", "SMTP、客户提醒、邮件模板、测试发信、告警与记录"],
    ["payment", "支付设置", "wallet", "业务配置", "收费计费、模型价格、分组倍率、支付渠道、最低充值、回调地址、汇率、商户密钥、支付宝、微信支付与易支付"],
    ["rewards", "签到奖励", "gift", "用户与权益", "每日领取的最低与最高额度"],
    ["channels", "渠道开关", "network", "运行维护", "模型渠道上线、下线与影响范围"],
    ["inspect", "提示词审计", "search", "站点运营", "配置本地规则和审计范围，查看风险事件", "governance"],
    ["system", "系统与备份", "database", "运行维护", "价目表来源、自动备份与手动备份"],
  ].map(([key,label,icon,group,description,tab = "settings"]) => ({
    key,label,icon,group,description,tab, target: "admin?tab=" + tab + "&section=" + key,
  }));

  function useAdminDraftGuard(dirty) {
    const unload = e => { if (dirty.value) { e.preventDefault(); e.returnValue = ""; } };
    const leave = e => {
      if (dirty.value && !window.confirm("还有未保存的设置，离开会丢失这些修改。确定离开吗？")) e.preventDefault();
    };
    Vue.onMounted(() => {
      window.addEventListener("beforeunload", unload);
      window.addEventListener("bitapi:leave-admin", leave);
    });
    Vue.onUnmounted(() => {
      window.removeEventListener("beforeunload", unload);
      window.removeEventListener("bitapi:leave-admin", leave);
    });
  }

  // 可用于 URL 的有符号 64 位整数，不能先经 Number 舍入。
  function isRecordId(value) {
    if (typeof value !== "string" || !/^(?:0|-?[1-9]\d{0,18})$/.test(value)) return false;
    const n = BigInt(value);
    return BigInt.asIntN(64, n) === n;
  }
  function userIdValue(value) {
    if (typeof value === "number") return Number.isSafeInteger(value) && value > 0 ? value : null;
    if (!isRecordId(value) || value === "0" || value.startsWith("-")) return null;
    return Number.isSafeInteger(Number(value)) ? Number(value) : value;
  }
  // 恢复本次响应中的超大编号，普通编号保持数字类型。
  function restoredId(id, exact) {
    if (exact === undefined && Number.isSafeInteger(id)) return id;
    if (!isRecordId(exact) || Number(exact) !== id) throw new Error("记录响应不完整，编号无效，请重试");
    return Number.isSafeInteger(id) ? id : exact;
  }
  function restoreRecordIds(row, fields) {
    for (const field of fields) {
      const id = row[field], exact = row[field + "_str"];
      if (exact === undefined && id == null) continue;
      row[field] = restoredId(id, exact);
      if (exact !== undefined) delete row[field + "_str"];
    }
  }
  function restoreIdList(row, field, message = "记录编号不完整，请刷新后重试") {
    const ids = row[field], exact = row[field + "_str"];
    if (!Array.isArray(ids) || (exact !== undefined && (!Array.isArray(exact) || exact.length !== ids.length))) {
      throw new Error(message);
    }
    for (let i = 0; i < ids.length; i++) ids[i] = restoredId(ids[i], exact?.[i]);
    delete row[field + "_str"];
  }
  function restoreMemberIds(group) {
    restoreIdList(group, "key_user_ids", "成员编号不完整，请刷新后重试");
  }
  const poolStateLabel = row => row.channel_loaded === false ? "渠道未加载" :
    row.schedulable === false && row.status_label === "可用" ? "不可调度" : row.status_label;

  // The list, selection, confirmation and retry paths all use account IDs as
  // keys. Restore them before a page can put a rounded value into a Set.
  function restorePoolIds(path, data) {
    const groups = row => {
      if (row?.group_ids != null || row?.group_ids_str != null) restoreIdList(row, "group_ids");
    };
    if (path === "/admin/pool") restoreRowIds(data.accounts, ["id", "parent_account_id", "proxy_id"]);
    if (data.account?.id != null) restoreRecordIds(data.account, ["id", "parent_account_id", "proxy_id"]);
    if (path === "/admin/pool/options" && data.groups) restoreRowIds(data.groups, ["id"]);
    if ((path === "/admin/pool/options" || path === "/admin/pool/proxies") && data.proxies)
      restoreRowIds(data.proxies, ["id"]);
    if (path === "/admin/proxy-pool" || path === "/ops/proxies") {
      if (data.ids) restoreIdList(data, "ids");
      if (data.items) {
        restoreRowIds(data.items, ["id"]);
        for (const row of data.items) restoreRowIds(row.references, ["id", "proxy_id"]);
      }
    }
    for (const row of data.accounts || []) groups(row);
    groups(data.account);
    groups(data.channel);
    for (const ch of data.channel_report?.channels || data.channels || []) {
      groups(ch);
      groups(ch.config);
    }
    if (path === "/admin/pool/preview") {
      if (data.ids) restoreIdList(data, "ids");
      else restoreRowIds(data.targets, ["id"]);
    }
    if (path === "/admin/pool/bulk") restoreRowIds(data.results, ["id"]);
    if (data.account_ids) restoreIdList(data, "account_ids");
    if (["/admin/gpt/import", "/admin/pool/pat/gpt", "/admin/pool/import", "/admin/pool/import/preview"].includes(path)) {
      for (const item of data.items || []) restoreRecordIds(item, ["account_id"]);
    }
  }
  // 先恢复精确编号，再检查同一批中是否出现重复行。
  function restoreRowIds(rows, fields) {
    const invalid = () => new Error("记录响应不完整，请刷新后重试");
    if (!Array.isArray(rows)) throw invalid();
    const ids = new Set();
    for (const row of rows) {
      if (row?.id == null) throw invalid();
      restoreRecordIds(row, fields);
      if (ids.has(row.id)) throw invalid();
      ids.add(row.id);
    }
  }
  function keyRecords(data) {
    restoreRowIds(data?.keys, ["id", "route_group_id"]);
    if (data.route_groups) restoreRowIds(data.route_groups, ["id"]);
    return data.keys;
  }
  function loadKeys(signal, teamId) {
    return api("GET", "/keys" + (teamId ? qs({team_id:teamId}) : ""), undefined,
      {signal, timeout:20000, timeoutMessage:"密钥列表加载超时，请重试"});
  }

  // # 后的正整数用于精确查人，普通搜索仍保留邮箱、昵称和邀请码匹配。
  function userLookup(value, { allowLarge = false } = {}) {
    const match = /^#([1-9]\d{0,18})$/.exec(value);
    return match && (allowLarge ? isRecordId(match[1]) : Number.isSafeInteger(Number(match[1]))) ? match[1] : null;
  }
  function adminPath(tab, params) {
    return "admin?" + new URLSearchParams({tab, ...params});
  }
  const OPS_NAV = [
    ["proxies", "代理池", "network", "运行管理", "管理代理地址、有效期和连通性，核对账号绑定"],
    ["customers", "客户与密钥", "user", "业务处理", "查询客户与密钥状态，申请冻结或恢复账号"],
    ["requests", "操作复核", "doc", "业务处理", "跟踪申请结果，敏感操作需要另一名管理员确认"],
    ["desk", "工单", "headset", "业务处理", "处理客户咨询、退款和售后问题"],
    ["invoices", "发票", "invoice", "业务处理", "查看开票申请、处理进度和历史票据"],
    ["finance", "订单核对", "wallet", "业务处理", "只读查看订单与已完成金额，按币种分别汇总"],
    ["staff", "团队成员", "users", "平台管理", "查看平台成员，为已有账号分配岗位"],
    ["terms", "注册协议", "doc", "平台管理", "新注册用户须同意生效版本。已同意的协议保留原文"],
    ["audit", "操作审计", "bars", "平台管理", "查看管理操作、结果和员工授权变化"]
  ].map(([tab,label,icon,group,description]) => ({tab,label,icon,group,description,key:"ops?tab="+tab}));

  const ADMIN_NAV = [
    { key: "stats", label: "仪表盘", icon: "grid", group: "平台管理", description: "请求趋势、消费与上游资源的运行视图" },
    { key: "resources", label: "服务器资源", icon: "server", group: "平台管理", description: "查看当前网关服务器的 CPU、内存、磁盘和网络收发速率" },
    { key: "monitor", label: "模型检测", icon: "monitor", group: "平台管理", description: "配置模型监测范围、检测间隔和渠道状态分类" },
    { key: "pool", label: "号池管理", icon: "database", group: "运行管理", description: "接入上游渠道、配置路由，管理账号与 Key 的调度和用量" },
    { key: "models", label: "模型管理", icon: "layers", group: "运行管理", description: "维护模型资料、发布状态、渠道映射与模型定价" },
    { key: "official-pricing", label: "官方定价", icon: "tag", group: "运行管理", description: "维护厂商标准价格，查看绑定和调价影响" },
    { key: "logs", label: "调用记录", icon: "doc", group: "运行管理", description: "从请求结果定位模型、用户与计费明细" },
    { key: "users", label: "用户管理", icon: "user", group: "访问与计费", description: "查找用户,管理分组、状态与账户余额" },
    { key: "api-keys", label: "API Key 管理", icon: "key", group: "访问与计费", description: "按用户管理 API 密钥、有效期与调用限制" },
    { key: "groups", label: "用户分组", icon: "users", group: "访问与计费", description: "定义模型范围、访问限制与计费策略" },
    { key: "catalog", label: "商品与收银", icon: "subscription", group: "交易与财务", description: "发布服务和套餐版本，配置收款和订单规则" },
    { key: "referrals", label: "邀请返利", icon: "gift", group: "访问与计费", description: "设置邀请奖励与充值比例，核对消费分成与入账" },
    { key: "trade", label: "订单管理", icon: "subscription", group: "交易与财务", description: "核对收款、履约、异常回款和订阅用量" },
    { key: "books", label: "记账与利润", icon: "coins", group: "交易与财务", description: "核对订单实收、线下充值和赠送额度，登记上游采购和手续费，查看现金结余" },
    { key: "governance", label: "通用设置", icon: "gear", group: "后台设置", description: "管理站点资料" },
    { key: "announcements", label: "站点公告", icon: "bell", group: "站点运营", description: "编辑公告内容与通知方式" },
    { key: "invites", label: "注册邀请码", icon: "ticket", group: "站点运营", description: "发放与管理注册资格" },
    { key: "codes", label: "兑换码", icon: "gift", group: "交易与财务", description: "核对兑换用户、使用时间与对应流水" },
    { key: "plugins", label: "插件商城", icon: "puzzle", group: "站点运营", description: "反代渠道、共享 Key 和部署插件" },
    { key: "settings", label: "系统设置", icon: "gear", group: "站点运营", description: "查看配置状态，管理注册、奖励、支付、发信与备份" },
  ];

  // 一个日常任务只有一个侧栏入口。先筛权限，再选第一个可访问分区作为落点。
  // 分区保留原始地址，便于直接打开、刷新和从个人控制台跨页查询。
  function managementWorkspaces(manager, tools) {
    const admin = (tab, label, section) => {
      if (!manager) return;
      const item = ADMIN_NAV.find(n => n.key === tab);
      return {...item, label:label || item.label, alias:item.label,
        key:adminPath(tab, section ? {section} : {})};
    };
    const setting = key => {
      if (!manager) return;
      const item = SETTINGS_NAV.find(n => n.key === key);
      return {...item, key:item.target};
    };
    const ops = (tab, label) => {
      const item = tools.find(n => n.tab === tab);
      if (!item) return;
      return {...item, label:label || item.label, alias:item.label};
    };
    const pages = [];
    function group(group, groupIcon, rows) {
      for (const [title, ...entries] of rows) {
        const sections = entries.filter(Boolean);
        if (!sections.length) continue;
        const first = sections[0];
        pages.push({group, groupIcon, label:title || first.label, key:first.key, icon:first.icon, sections});
      }
    }
    group("工作空间", "overview", [
      ["工作台", admin("stats","运营概览")],
    ]);
    group("模型与商品", "cube", [
      ["", admin("models","模型与价格")],
      ["", admin("official-pricing")],
      ["套餐与权益", admin("catalog","订阅套餐"), admin("catalog","服务权益","entitlements"), admin("catalog","收银设置","rules")],
    ]);
    group("客户中心", "users", [
      ["", ops("customers","客户与密钥")],
      ["用户中心", admin("users","用户列表"), admin("invites")],
      ["", admin("api-keys")],
      ["", admin("referrals")],
    ]);
    group("调用与用量", "bars", [
      ["调用记录", admin("logs","调用日志"), admin("logs","异常调用","errors"), admin("logs","模型调用分析","analysis")],
      ["", setting("inspect")],
    ]);
    group("交易与财务", "wallet", [
      ["订单管理", admin("trade","收款订单"), admin("trade","异常回款","unmatched"), ops("finance")],
      ["", admin("books")],
      ["订阅管理", admin("trade","客户订阅","subscriptions")],
      ["", admin("codes")],
      ["", ops("invoices")],
    ]);
    group("客户服务", "headset", [
      ["", ops("desk")],
    ]);
    group("模型部署", "layers", [
      ["", admin("pool")],
      ["", admin("groups","分组管理")],
      ["", ops("proxies","IP管理")],
      ["", admin("monitor")],
      ["", admin("resources")],
      ["", admin("plugins")],
    ]);
    group("后台设置", "gear", [
      ["系统设置", setting("publish"), ops("terms","登录条款"), setting("registration"), setting("verification"),
        setting("mail"), setting("sms"), setting("gateway"), setting("endpoints"), setting("channels"), admin("announcements","平台公告"),
        setting("features"), setting("defaults"), setting("payment"), setting("rewards"), setting("system"), setting("overview")],
      ["后台权限", ops("staff","管理员管理"), ops("requests","操作复核")],
      ["", ops("audit")],
    ]);
    return pages;
  }

  /* 首屏显示占位，后续请求保留原布局。 */
  const Load = {
    props: ["loading", "error", "onRetry"],
    setup(props) {
      const loaded = ref(!props.loading);
      watch(() => props.loading, (busy) => { if (!busy) loaded.value = true; });
      return { loaded };
    },
    render() {
      if (this.error)
        return h(naive.NResult, { status: "error", title: "加载失败",
          description: String(this.error) }, { footer: () =>
            h(naive.NButton, { onClick: this.onRetry }, () => "重试") });
      if (this.loading && !this.loaded)
        return h("div", { class: "console-loading", role: "status", "aria-label": "正在加载数据", "aria-busy": "true" }, [
          h("span", { class: "console-sr-only" }, "正在加载数据"),
          h("div", { class: "console-loading-head", "aria-hidden": "true" }),
          h("div", { class: "console-loading-value", "aria-hidden": "true" }),
          h("div", { class: "console-loading-grid", "aria-hidden": "true" }, [1, 2, 3].map(() => h("div", { class: "console-loading-block" }))),
        ]);
      return h(naive.NSpin, { show: !!this.loading, style: "width:100%", "aria-busy": !!this.loading },
        () => h("div", { style: this.loading ? "min-height:220px" : null },
          this.$slots.default ? this.$slots.default() : null));
    },
  };

  // 筛选、分页和重试共用同一套生命周期。可重叠的查询在 apply 中写入结果。
  function useFetch(loader, apply, immediate = true) {
    const loading = ref(true), error = ref("");
    let version = 0;
    async function reloadWith(load) {
      const seq = ++version;
      loading.value = true;
      error.value = "";
      try {
        const result = await load();
        if (seq === version && apply) apply(result);
      } catch (e) {
        if (seq === version) error.value = e.message || String(e);
      } finally {
        if (seq === version) loading.value = false;
      }
    }
    const reload = () => reloadWith(loader);
    if (immediate) onMounted(reload);
    onUnmounted(() => { version++; });
    return { loading, error, reload, reloadWith };
  }

  // 轮询只在页面可见且上次读取结束后触发。手动刷新、切换条件可替换在途读取。
  function usePollingGet(interval, refresh) {
    let request, timer;
    function cancel() {
      request?.abort();
      request = null;
    }
    const { currentSession } = usePageSession(() => {
      cancel();
      clearInterval(timer);
      document.removeEventListener("visibilitychange", tick);
    });
    function tick() {
      if (!document.hidden && !request && currentSession()) refresh();
    }
    onMounted(() => {
      timer = setInterval(tick, interval);
      document.addEventListener("visibilitychange", tick);
    });
    async function read(path) {
      if (!currentSession()) return;
      cancel();
      const controller = request = new AbortController();
      try {
        const result = await api("GET", path, undefined, {
          signal: controller.signal, timeout: 20000, timeoutMessage: "读取数据超时，请重试",
        });
        if (!controller.signal.aborted && currentSession()) return result;
      } catch (error) {
        if (!controller.signal.aborted && currentSession()) throw error;
      } finally {
        if (request === controller) request = null;
      }
    }
    return { read, cancel };
  }

  const when = t => t ? absTime(t) : "—";
  const options = obj => Object.entries(obj).map(([value,label]) => ({label,value}));
  const rangeOptions = options({"1":"近 24 小时","7":"近 7 天","30":"近 30 天","0":"全部时间"});
  const since = days => days === "0" ? 0 : Math.floor(Date.now()/1000) - Number(days)*86400;
  const listStart = `<Load :loading="loading" :error="error" :on-retry="reload">`;

  // 工作台和后台共用同一组排版，指标含义及跳转由各页面提供。
  const OverviewMetrics = {
    props: ["items", "label"],
    components: { MetricValue },
    template: `
<section class="overview-metrics" :aria-label="label">
  <article v-for="m in items" :key="m.label" :class="m.tone && 'is-'+m.tone">
    <button v-if="m.select" type="button" class="metric-action" :aria-pressed="m.selected"
        :aria-label="m.label+' '+m.value" @click="m.select()"></button>
    <header><span>{{m.label}}</span>
      <InfoTip v-if="m.hint" :label="m.label+'统计说明'" :text="m.hint"/>
    </header>
    <component :is="m.href?'a':'div'" :href="m.href" class="overview-value" :title="m.title||m.value" :aria-label="m.href?m.label+' '+m.value:undefined">
      <MetricValue :value="m.value" :animate="m.animate"/>
      <small v-if="m.unit">{{m.unit}}</small>
    </component>
    <div v-if="m.sub" class="overview-caption">
      <a v-if="m.subHref" :href="m.subHref" class="console-text-link">{{m.sub}}</a>
      <template v-else>{{m.sub}}</template>
    </div>
  </article>
</section>`,
  };

  const ModelCachePanel = {
    props: { dashboard: Boolean, meterMissing: Number, meterPending: Boolean,
      scope: { type: String, default: "user" }, defaultRange: { type: String, default: "all" } },
    setup(props) {
      const range = ref(props.defaultRange), search = ref(""), data = ref(null), page = ref(1);
      const loading = ref(false), error = ref("");
      const trendModels = ref([]), trend = ref(null), trendError = ref(""), trendLoading = ref(false);
      const activeDate = ref(null), trendRoot = ref(null);
      const chartWidth = ref(960);
      let chartObserver;
      let summaryRequest, trendRequest;
      const label = props.scope === "site" ? "全站" : "个人";
      const hasSummary = v => Number.isSafeInteger(v?.summary?.requests) && v.summary.requests >= 0;
      const hasSeries = v => hasSummary(v) && Array.isArray(v.series) &&
        (!v.summary.requests || v.series.length > 0) && v.series.every(day => typeof day?.date === "string");
      const load = async () => {
        summaryRequest?.abort();
        trendRequest?.abort();
        summaryRequest = new AbortController();
        const {signal} = summaryRequest;
        loading.value = true; error.value = ""; data.value = null; page.value = 1;
        try {
          const path = props.scope === "site" ? "/admin/usage/cache" : "/usage/cache";
          const result = await api("GET", path + "?range=" + range.value, undefined,
            { signal, timeout: 20000, timeoutMessage: "缓存统计加载超时，请重试" });
          if (signal.aborted) return;
          if (!hasSummary(result) || !Array.isArray(result.models) || !Number.isSafeInteger(result.as_of) ||
              result.range !== range.value) throw new Error("缓存统计响应不完整，请重试");
          if (props.dashboard && trendModels.value.length && !result.models.some(row => row.model === trendModels.value[0]))
            trendModels.value = [];
          data.value = result;
        } catch (e) { if (!signal.aborted) error.value = e.message; }
        finally { if (!signal.aborted) { summaryRequest = null; loading.value = false; } }
      };
      onMounted(load);
      onMounted(() => {
        chartObserver = new ResizeObserver(entries => {
          chartWidth.value = Math.max(props.dashboard ? 220 : 360, Math.round(entries[0].contentRect.width));
        });
        chartObserver.observe(trendRoot.value);
      });
      watch(range, load);
      watch([data, trendModels], loadTrend);
      onUnmounted(() => { summaryRequest?.abort(); trendRequest?.abort(); chartObserver?.disconnect(); });
      const models = computed(() => (data.value?.models || []).filter(row =>
        !search.value.trim() || String(row.model || "").toLowerCase().includes(search.value.trim().toLowerCase())));
      watch(search, () => { page.value = 1; });
      const summary = computed(() => {
        if (!data.value) return null;
        if (!search.value.trim()) return data.value.summary;
        const requests = models.value.reduce((n,row) => n + row.requests, 0);
        const totalInput = models.value.reduce((n,row) => n + row.total_input_tokens, 0);
        const known = models.value.filter(row => row.cache_tokens != null);
        const cached = known.reduce((n,row) => n + row.cache_tokens, 0);
        return { requests, cache_rate: known.length && totalInput ? cached / totalInput * 100 : null };
      });
      const pagination = computed(() => ({ page: page.value, pageSize: 10,
        onChange: value => { page.value = value; } }));
      const rate = row => row?.cache_rate == null ? "—" : fmt(row.cache_rate, 1) + "%";
      const cumulative = computed(() => trendModels.value.length
        ? data.value?.models.find(row => row.model === trendModels.value[0]) : data.value?.summary);
      const count = (value) => value == null ? "未提供" : nf(value);
      const tokens = (row, field, coverage) => h("span", {
        class: "model-cache-number", title: "缓存数据覆盖 " + row[coverage] + " / " + row.requests + " 次请求",
      }, count(row[field]) + (row[field] != null && row[coverage] < row.requests ? " *" : ""));
      async function loadTrend() {
        trendRequest?.abort();
        trend.value = null; trendError.value = ""; activeDate.value = null;
        const snapshot = data.value;
        if (!snapshot) { trendLoading.value = false; return; }
        trendRequest = new AbortController();
        const {signal} = trendRequest;
        trendLoading.value = true;
        try {
          const base = props.scope === "site" ? "/admin/usage/cache/trend" : "/usage/cache/trend";
          // 个人概览的模型列表和累计率取全部历史，曲线只取同一截止时刻的最近七个自然日。
          const query = "?range=" + (props.dashboard ? "week" : snapshot.range) + "&as_of=" + snapshot.as_of +
            trendModels.value.map(model => (props.dashboard ? "&model=" : "&models=") + encodeURIComponent(model)).join("");
          const result = await api("GET", base + query, undefined,
            { signal, timeout: 20000, timeoutMessage: "缓存趋势加载超时，请重试" });
          if (signal.aborted) return;
          if (!hasSeries(result) || (!props.dashboard && trendModels.value.length && (!Array.isArray(result.model_series) ||
              result.model_series.length !== trendModels.value.length || !result.model_series.every(hasSeries))))
            throw new Error("缓存趋势响应不完整，请重试");
          trend.value = result;
        } catch (e) { if (!signal.aborted) trendError.value = e.message; }
        finally { if (!signal.aborted) { trendRequest = null; trendLoading.value = false; } }
      }
      const trendTime = seconds => new Date(seconds * 1000).toLocaleString("zh-CN", { timeZone: "Asia/Shanghai", hour12: false });
      const trendOptions = computed(() => {
        const options = (data.value?.models || []).map(row => ({ label: row.model, value: row.model }));
        if (props.dashboard) options.unshift({ label: "全部模型", value: "" });
        for (const model of trendModels.value)
          if (!options.some(option => option.value === model)) options.push({ label: model, value: model });
        return options;
      });
      const trendCaption = computed(() => props.dashboard ? (trendModels.value[0] || "全部模型") :
        trendModels.value.length ? "对比 " + trendModels.value.length + " 个模型" : "全部模型汇总");
      const metricDefs = [
        { key: "input_tokens", label: "输入", color: "var(--console-graph-blue)" },
        { key: "output_tokens", label: "输出", color: "var(--console-graph-teal)" },
        { key: "cache_write_tokens", label: props.dashboard ? "缓存写入" : "缓存写",
          color: props.dashboard ? "var(--console-graph-purple)" : "var(--console-graph-gold)", coverage: "cache_write_rows" },
        { key: "cache_read_tokens", label: props.dashboard ? "缓存读取" : "缓存读",
          color: props.dashboard ? "var(--console-graph-gold)" : "var(--console-signal-cyan)", coverage: "cache_read_rows" },
        props.dashboard
          ? { key: "cache_rate", label: "缓存率", color: "var(--console-ink)", coverage: "cache_rows", percent: true }
          : { key: "cache_hit_rate", label: "缓存命中率", color: "var(--console-graph-purple)", coverage: "cache_read_rows", percent: true },
      ];
      const hiddenMetrics = ref([]);
      const toggleMetric = key => {
        hiddenMetrics.value = hiddenMetrics.value.includes(key)
          ? hiddenMetrics.value.filter(item => item !== key) : [...hiddenMetrics.value, key];
      };
      const seriesStyles = new Map();
      const dashFor = model => {
        if (model == null) return "";
        if (!seriesStyles.has(model)) seriesStyles.set(model, seriesStyles.size);
        return ["", "8 4", "2 3", "10 3 2 3", "4 3", "12 5"][seriesStyles.get(model) % 6];
      };
      const chartSeries = computed(() => {
        if (!trend.value) return [];
        const series = trend.value.model_series || [{ model: null, series: trend.value.series, summary: trend.value.summary }];
        return series.map(item => ({ ...item, dash: dashFor(item.model), label: item.model ?? "全部模型汇总",
          byDate: new Map(item.series.map(row => [row.date, row])) }));
      });
      const trendRows = computed(() => {
        const rows = trend.value?.series || [];
        return props.dashboard ? rows.slice(-7) : rows;
      });
      const hasCalls = computed(() => trendRows.value.some(row => row.requests > 0));
      const focusedDay = computed(() => trendRows.value.find(row => row.date === activeDate.value) ||
        trendRows.value[trendRows.value.length - 1] || null);
      const focusedModels = computed(() => chartSeries.value.map(item => ({ ...item, row: item.byDate.get(focusedDay.value?.date) })));
      const moveDay = delta => {
        const rows = trendRows.value;
        if (!rows.length) return;
        const index = rows.findIndex(row => row.date === focusedDay.value?.date);
        activeDate.value = rows[Math.max(0, Math.min(rows.length - 1, index + delta))].date;
      };
      const metricValue = (row, metric) => {
        if (!row?.requests) return props.dashboard && row?.requests === 0 && !metric.percent ? 0 : null;
        if (metric.key === "cache_hit_rate") return row.cache_read_tokens == null || row.cache_tokens == null || !row.total_input_tokens
          || row.cache_read_tokens > row.total_input_tokens
          ? null : row.cache_read_tokens / row.total_input_tokens * 100;
        return row[metric.key] ?? null;
      };
      const metricText = (row, metric, full = false) => {
        const value = metricValue(row, metric);
        if (value == null) return "未提供";
        const text = metric.percent ? fmt(value, 1) + "%" : full ? nf(value) : kf(value);
        return text + ((metric.coverage && row[metric.coverage] < row.requests || metric.percent && row.cache_rows < row.requests) ? " *" : "");
      };
      const money = value => value == null ? "未提供" : usageAmount(value);
      const dayTip = row => [row.date, ...chartSeries.value.map(item => {
        const daily = item.byDate.get(row.date);
        return item.label + "：" + (daily?.requests
          ? metricDefs.map(metric => metric.label + " " + metricText(daily, metric, true)).join("；") +
            "；Actual " + money(daily.actual_cost) + "；Standard " + money(daily.cost) : "当天无请求");
      })].join("\n");
      // 等距日期间用单调曲线，峰谷处斜率归零，缺失值两边分别绘制。
      const smoothPath = points => {
        const slopes = points.map(({ y }, i) => {
          const before = y - points[i-1]?.y, after = points[i+1]?.y - y;
          if (!i) return after;
          if (i === points.length - 1) return before;
          return before * after > 0 ? 2 * before * after / (before + after) : 0;
        });
        let path = "M" + points[0].x + "," + points[0].y;
        for (let i = 1; i < points.length; i++) {
          const a = points[i-1], b = points[i], delta = (b.x-a.x)/3;
          path += " C" + [a.x+delta, a.y+slopes[i-1]/3, b.x-delta, b.y-slopes[i]/3, b.x, b.y].join(" ");
        }
        return path;
      };
      const plot = computed(() => {
        const rows = trendRows.value, items = [], ticks = [];
        const width = chartWidth.value, compact = props.dashboard && width < 560;
        const left = props.dashboard ? (compact ? 42 : 54) : 64;
        const right = width - (props.dashboard ? (compact ? 38 : 48) : 64);
        const top = props.dashboard ? 26 : 22, bottom = props.dashboard ? 228 : 220;
        const step = rows.length > 1 ? (right-left) / (rows.length - 1) : right-left;
        const tickStep = Math.max(1, Math.ceil((rows.length - 1) / Math.max(2, Math.floor((right-left) / 120))));
        rows.forEach((row, index) => {
          const x = rows.length===1 ? (left+right)/2 : left + index * step;
          items.push({ row, x, hitX: Math.max(left, x-step/2),
            hitWidth: rows.length === 1 ? right-left : Math.min(right, x+step/2)-Math.max(left, x-step/2) });
          if (index===0 || index===rows.length-1 || index%tickStep===0 && index+tickStep*.65<rows.length-1)
            ticks.push({ x, text: compact ? row.date.slice(5) : row.date, anchor: index === 0 ? "start" : index === rows.length-1 ? "end" : "middle" });
        });
        const visible = metricDefs.filter(metric => !hiddenMetrics.value.includes(metric.key));
        let maximum = 0;
        for (const item of chartSeries.value) for (const row of rows) for (const metric of visible)
          if (!metric.percent) maximum = Math.max(maximum, metricValue(item.byDate.get(row.date), metric) ?? 0);
        const intervals = props.dashboard ? 4 : 6;
        const rawStep = Math.max(1, maximum / intervals), magnitude = 10 ** Math.floor(Math.log10(rawStep));
        const steps = props.dashboard ? [1, 1.25, 2, 2.5, 5, 10] : [1, 2, 2.5, 5, 10];
        const stepSize = (steps.find(value => value >= rawStep / magnitude) || 10) * magnitude;
        const unit = props.dashboard ? Math.ceil(stepSize) : stepSize;
        const tokenMax = unit * intervals;
        const lines = chartSeries.value.flatMap(item => visible.map(metric => {
          const paths = [], points = [], areas = [];
          let segment = [];
          const finish = () => {
            if (!segment.length) return;
            const d = props.dashboard && !metric.percent && segment.length > 1
              ? smoothPath(segment) : "M" + segment.map(p => p.x + "," + p.y).join(" L");
            paths.push(d);
            if (props.dashboard && !metric.percent && segment.length > 1)
              areas.push(d + " L" + segment.at(-1).x + "," + bottom + " H" + segment[0].x + " Z");
            segment = [];
          };
          items.forEach(point => {
            const row = item.byDate.get(point.row.date), value = metricValue(row, metric);
            if (value == null) { finish(); return; }
            const y = bottom - value / (metric.percent ? 100 : tokenMax) * (bottom-top);
            const sample = { date: point.row.date, x: point.x, y };
            points.push(sample);
            segment.push(sample);
          });
          finish();
          return { key: String(item.model) + ":" + metric.key, color: metric.color,
            dash: props.dashboard && metric.percent ? "5 4" : item.dash, paths, areas, points };
        }));
        return { items, lines, hasPoints: lines.some(line => line.points.length), ticks, width, left, right, top, bottom,
          tokenTicks: Array.from({ length: intervals+1 }, (_, index) => ({ value: unit * index, y: bottom - index / intervals * (bottom-top) })),
          rateTicks: (props.dashboard ? [0,25,50,75,100] : [0,20,40,60,80,100])
            .map(value => ({ value, y: bottom - value / 100 * (bottom-top) })) };
      });
      const focusedPoint = computed(() => plot.value.items.find(point => point.row.date === focusedDay.value?.date));
      // The same measured samples drive both the common axes and the tracks.
      // Each track spans all selected models; absent counters break the path.
      const layout=ref(props.dashboard ? "overlay" : "tracks"), pinned=ref(false);
      watch([trend,layout],()=>{pinned.value=false;});
      const dayIndex=computed(()=>trendRows.value.indexOf(focusedDay.value));
      const trackX=(i,n)=>n<2?50:2+i/(n-1)*96;
      const cursorX=computed(()=>trackX(dayIndex.value,trendRows.value.length));
      const dates=computed(()=>{
        const n=trendRows.value.length;
        const count=Math.min(n,Math.max(2,Math.min(9,Math.floor((chartWidth.value-140)/93))));
        return Array.from({length:count},(_,k)=>{
          const i=count===1?0:Math.round(k*(n-1)/(count-1));
          const date=trendRows.value[i].date;
          return {x:trackX(i,n),date,label:date.slice(5)};
        });
      });
      const tracks=computed(()=>metricDefs.map(metric=>{
        const days=trendRows.value;
        const series=chartSeries.value.map(s=>({
          label:s.label,dash:s.dash,values:days.map(day=>metricValue(s.byDate.get(day.date),metric))
        }));
        let peak=null;
        for(const s of series)for(const v of s.values)if(v!=null)peak=Math.max(peak??0,v);
        const ceiling=metric.percent?100:peak||1;
        for(const line of series){
          line.points=[];line.paths=[];
          let segment=[];
          const flush=()=>{
            if(!segment.length)return;
            const d="M"+segment.map(p=>(p.x*10)+","+p.y).join(" L");
            line.paths.push({d,area:d+" L"+(segment.at(-1).x*10)+",54 H"+(segment[0].x*10)+" Z"});
            segment=[];
          };
          line.values.forEach((v,i)=>{
            if(v==null){line.points.push(null);flush();return;}
            const point={x:trackX(i,days.length),y:54-46*v/ceiling};
            line.points.push(point);segment.push(point);
          });
          flush();
          // Dense views only need persistent markers at isolated samples.
          line.marks=line.points.filter((p,i)=>p && (days.length<=32 || !line.points[i-1] && !line.points[i+1]));
        }
        return {...metric,series,peak,hidden:hiddenMetrics.value.includes(metric.key)};
      }));
      const inspectDay=(e,lock=false)=>{
        if(!lock && (pinned.value || e.pointerType!=="mouse" && !e.buttons))return;
        const {left,width}=e.currentTarget.getBoundingClientRect();
        const ratio=((e.clientX-left)/width-.02)/.96;
        const index=Math.round(Math.min(1,Math.max(0,ratio))*(trendRows.value.length-1));
        if(lock)pinned.value=!pinned.value || index!==dayIndex.value;
        activeDate.value=trendRows.value[index].date;
      };
      const resetCursor=()=>{pinned.value=false;activeDate.value=null;};
      const selectTrend = row => {
        if (!trendModels.value.includes(row.model)) trendModels.value = [...trendModels.value, row.model];
        trendRoot.value?.scrollIntoView({ block: "start" });
      };
      const columns = [
        { title: "模型", key: "model", minWidth: 210, render: row => h("button", {
            type: "button", class: "model-cache-model-button", title: "加入 Token 使用趋势对比",
            "aria-label": "查看 " + row.model + " 的 Token 使用趋势", onClick: () => selectTrend(row),
          }, [modelChip(row.model)]) },
        { title: "请求", key: "requests", width: 80, align: "right", sorter: (a,b) => a.requests-b.requests,
          render: row => nf(row.requests) },
        { title: "总输入 Token", key: "total_input_tokens", width: 125, align: "right",
          render: row => h("span", { class: "model-cache-number" }, nf(row.total_input_tokens)) },
        { title: "缓存 Token", key: "cache_tokens", width: 125, align: "right",
          sorter: (a,b) => (a.cache_tokens ?? -1)-(b.cache_tokens ?? -1),
          render: row => tokens(row, "cache_tokens", "cache_rows") },
        { title: "缓存读取", key: "cache_read_tokens", width: 125, align: "right",
          render: row => tokens(row, "cache_read_tokens", "cache_read_rows") },
        { title: "缓存写入", key: "cache_write_tokens", width: 125, align: "right",
          render: row => tokens(row, "cache_write_tokens", "cache_write_rows") },
        { title: "缓存率 / 输入构成", key: "cache_rate", width: 210,
          sorter: (a,b) => (a.cache_rate ?? -1)-(b.cache_rate ?? -1),
          render: row => h("div", { class: "model-cache-rate" }, [
            h("strong", null, rate(row)),
            h("div", { class: "model-cache-bar", role: "img",
              "aria-label": "缓存率 " + rate(row), title: "缓存 ÷（未缓存输入 + 缓存），不含输出" },
              row.cache_rate == null ? [] : [
                h("span", { class: "model-cache-uncached", style: { width: (100-row.cache_rate) + "%" } }),
                h("span", { class: "model-cache-cached", style: { width: row.cache_rate + "%" } }),
              ]),
            h("small", null, row.cache_rows === row.requests ? "全部记录" : row.cache_rows + "/" + row.requests + " 条缓存可算"),
          ]) },
      ];
      return { range, search, models, summary, cumulative, hasCalls, loading, error, label, load, columns, rate, nf, kf,
        trendModels, trend, trendError, trendLoading, trendRoot, trendOptions, trendCaption, chartSeries, focusedModels, focusedDay, focusedPoint,
        activeDate, plot, moveDay, dayTip, loadTrend, trendTime, pagination, trendRows,
        layout, tracks, dates, cursorX, dayIndex, pinned, inspectDay, resetCursor,
        metricDefs, hiddenMetrics, toggleMetric, metricText, money };
    },
    template: `
<n-card class="model-cache-panel console-table-card" size="small" :title="dashboard ? 'Token 使用趋势' : '模型缓存使用'">
  <template v-if="!dashboard" #header-extra>
    <n-space :size="8" align="center" wrap>
      <n-radio-group v-model:value="range" size="small" aria-label="缓存统计时间范围">
        <n-radio-button value="day">今天</n-radio-button><n-radio-button value="week">7 天</n-radio-button>
        <n-radio-button value="month">30 天</n-radio-button><n-radio-button value="all">累计</n-radio-button>
      </n-radio-group>
      <n-button size="small" secondary :loading="loading" @click="load">刷新</n-button>
    </n-space>
  </template>

  <section ref="trendRoot" class="model-cache-trend">
    <div v-if="dashboard" class="token-week-heading">
      <span title="所选模型全部历史的缓存读写合计占总输入的比例">累计缓存率 <strong>{{rate(cumulative)}}</strong></span>
      <div>模型
        <n-select :value="trendModels[0] || ''" :options="trendOptions" :disabled="loading"
          @update:value="model => trendModels = model ? [model] : []" aria-label="趋势模型"/>
      </div>
    </div>
    <div v-else class="model-cache-trend-heading">
      <div><h3>Token 使用趋势</h3><p class="console-section-note">北京时间 · {{ trendCaption }}<template v-if="trend"> · 截至 {{ trendTime(trend.as_of) }}</template></p></div>
      <n-select v-model:value="trendModels" class="model-cache-trend-select" :options="trendOptions" multiple :max-tag-count="2"
        filterable clearable :disabled="loading" placeholder="选择模型对比" aria-label="选择 Token 使用趋势对比模型"/>
    </div>
    <n-alert v-if="error" type="error" :show-icon="false">{{ error }} <n-button text @click="load">重试</n-button></n-alert>
    <div v-else-if="loading || trendLoading" class="model-cache-trend-loading"><n-spin size="small"/>正在读取按天趋势</div>
    <n-alert v-else-if="trendError" type="error" :show-icon="false">{{ trendError }} <n-button text @click="loadTrend">重试趋势</n-button></n-alert>
    <template v-else-if="trend && hasCalls">
      <div v-if="!dashboard" class="cache-view">
        <RubberSegment label="缓存趋势视图">
          <button type="button" :aria-pressed="layout==='tracks'" @click="layout='tracks'">
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M3 6h4l2-2 3 4 2-2h7M3 12h7l2-2 3 4 2-2h4M3 18h3l2-2 3 4 2-2h8"/></svg>分轨
          </button>
          <button type="button" :aria-pressed="layout==='overlay'" @click="layout='overlay'">
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M3 19l6-9 5 3 7-10M3 6l6 8 5-6 7 11"/></svg>叠加
          </button>
        </RubberSegment>
        <span v-if="layout==='tracks'">各轨独立刻度，命中率按 0–100% 显示</span>
        <span v-else>左轴 Token，右轴命中率</span>
      </div>
      <div v-if="layout==='overlay'" class="model-cache-trend-legend" role="group" aria-label="Token 使用趋势图例">
        <span v-if="dashboard">指标 · 可多选</span>
        <button v-for="metric in metricDefs" :key="metric.key" type="button" :style="{'--metric-color':metric.color}"
          :aria-pressed="!hiddenMetrics.includes(metric.key)" :class="{'is-hidden':hiddenMetrics.includes(metric.key)}" @click="toggleMetric(metric.key)">
          <i></i>{{ metric.label }}
        </button>
      </div>
      <div v-if="chartSeries.length>1" class="model-cache-trend-models" aria-label="对比模型线型">
        <span v-for="line in chartSeries" :key="line.model">
          <svg width="24" height="10" aria-hidden="true"><line x1="0" x2="24" y1="5" y2="5" stroke="currentColor" :stroke-dasharray="line.dash" stroke-width="2"/></svg>{{ line.label }}
        </span>
      </div>
      <div v-if="layout==='tracks'" class="cache-tape">
        <div class="cache-switches" role="group" aria-label="Token 使用趋势图例">
          <button v-for="track in tracks" :key="track.key" type="button" :aria-pressed="!track.hidden" :style="{'--signal':track.color}" @click="toggleMetric(track.key)">
            <span><i></i>{{track.label}}</span>
            <b :title="metricText(focusedDay,track,true)">{{!focusedDay.requests?'—':metricText(focusedDay,track)}}</b>
          </button>
        </div>
        <div class="cache-recording" tabindex="0" role="slider" aria-label="缓存趋势日期" aria-valuemin="1" :aria-valuemax="trend.series.length"
          :aria-valuenow="dayIndex+1" :aria-valuetext="dayTip(focusedDay)"
          @pointermove="inspectDay($event)" @click="inspectDay($event,true)" @keydown.esc.prevent="resetCursor"
          @keydown.left.prevent="moveDay(-1)" @keydown.right.prevent="moveDay(1)"
          @keydown.home.prevent="activeDate=trend.series[0].date" @keydown.end.prevent="activeDate=trend.series.at(-1).date">
          <i v-for="d in dates" :key="d.date" class="cache-tick" :style="{left:d.x+'%'}"></i>
          <div v-for="track in tracks" :key="track.key" class="cache-track" :style="{'--signal':track.color}">
            <small v-if="track.hidden">已隐藏</small>
            <small v-else-if="track.peak==null">未提供</small>
            <template v-else>
              <svg viewBox="0 0 1000 60" preserveAspectRatio="none" aria-hidden="true">
                <defs>
                  <linearGradient :id="'level-'+track.key" x1="0" y1="0" x2="0" y2="1">
                    <stop stop-color="currentColor" stop-opacity=".31"/>
                    <stop offset="1" stop-color="currentColor" stop-opacity=".025"/>
                  </linearGradient>
                </defs>
                <g v-for="line in track.series" :key="line.label">
                  <template v-for="(path,i) in line.paths" :key="i">
                    <path v-if="track.series.length===1" :d="path.area" :fill="'url(#level-'+track.key+')'"/>
                    <path :d="path.d" fill="none" stroke="currentColor" :stroke-dasharray="line.dash" stroke-width="2" stroke-linejoin="round" vector-effect="non-scaling-stroke"/>
                  </template>
                </g>
              </svg>
              <template v-for="line in track.series" :key="line.label">
                <i class="track-sample" v-for="p in line.marks" :key="p.x" :style="{left:p.x+'%',top:p.y/60*100+'%'}"></i>
                <i v-if="line.points[dayIndex]" class="track-head" :style="{left:cursorX+'%',top:line.points[dayIndex].y/60*100+'%'}"></i>
              </template>
            </template>
          </div>
          <i class="cache-playhead" :class="{'is-pinned':pinned}" :style="{left:cursorX+'%'}"></i>
          <time class="cache-flag" :style="{left:'clamp(18px,'+cursorX+'%,100% - 18px)'}">{{focusedDay.date.slice(5)}}</time>
          <div class="cache-scale"><span v-for="d in dates" :key="d.date" :style="{left:d.x+'%'}">{{d.label}}</span></div>
        </div>
        <div class="cache-peaks">
          <div v-for="track in tracks" :key="track.key"><small>{{chartSeries.length>1?"单线峰值":"峰值"}}</small>
            <strong>{{track.peak==null?'—':track.percent?track.peak.toFixed(1)+'%':kf(track.peak)}}</strong>
          </div>
        </div>
      </div>
      <div v-else-if="plot.hasPoints" class="model-cache-trend-scroll">
        <div class="model-cache-trend-canvas">
          <svg :viewBox="'0 0 '+plot.width+' 264'" class="model-cache-trend-svg" role="img" tabindex="0"
            :aria-label="label + trendCaption + ' Token 使用趋势，左轴 Token，右轴' + (dashboard?'缓存率':'命中率') + '。左右方向键逐日查看。' + (focusedDay ? dayTip(focusedDay) : '')"
            @focus="activeDate=focusedDay?.date" @keydown.esc="resetCursor" @blur="dashboard && resetCursor()"
            @pointerleave="e=>{if(dashboard && e.pointerType==='mouse') resetCursor()}"
            @keydown.home.prevent="activeDate=trendRows[0].date" @keydown.end.prevent="activeDate=trendRows.at(-1).date"
            @keydown.left.prevent="moveDay(-1)" @keydown.right.prevent="moveDay(1)">
            <g v-if="dashboard">
              <text :x="plot.left" y="13" class="model-cache-trend-axis">Token</text>
              <line v-for="p in plot.items" :key="p.row.date" :x1="p.x" :x2="p.x" :y1="plot.top" :y2="plot.bottom" class="token-week-grid"/>
              <g v-for="line in plot.lines" :key="line.key" :fill="line.color" fill-opacity=".09">
                <path v-for="(d,i) in line.areas" :key="i" :d="d"/>
              </g>
            </g>
            <g v-for="tick in plot.tokenTicks" :key="tick.value">
              <line :x1="plot.left" :x2="plot.right" :y1="tick.y" :y2="tick.y" class="model-cache-trend-grid"/>
              <text :x="plot.left-8" :y="tick.y+4" text-anchor="end" class="model-cache-trend-axis">{{ kf(tick.value) }}</text>
            </g>
            <text v-for="tick in plot.rateTicks" :key="tick.value" :x="plot.right+8" :y="tick.y+4" class="model-cache-trend-axis model-cache-trend-rate-axis">{{ tick.value }}%</text>
            <g v-for="line in plot.lines" :key="line.key">
              <path v-for="(path,index) in line.paths" :key="index" :d="path" class="model-cache-trend-line" :stroke="line.color" :stroke-dasharray="line.dash"/>
              <circle v-for="point in line.points" :key="point.date" :cx="point.x" :cy="point.y" :r="dashboard ? (point.date===activeDate ? 4 : 2.5) : 3.5" class="model-cache-trend-dot" :stroke="line.color"/>
            </g>
            <line v-if="focusedPoint && (!dashboard || activeDate)" :x1="focusedPoint.x" :x2="focusedPoint.x" :y1="plot.top" :y2="plot.bottom" class="model-cache-trend-cursor"/>
            <rect v-for="point in plot.items" :key="point.row.date" :x="point.hitX" :y="plot.top" :width="point.hitWidth" :height="plot.bottom-plot.top" fill="transparent"
              :aria-label="dayTip(point.row)" @mouseenter="activeDate=point.row.date" @click="activeDate=point.row.date"/>
            <text v-for="tick in plot.ticks" :key="tick.text" :x="tick.x" :y="plot.bottom+26" :text-anchor="tick.anchor" class="model-cache-trend-axis">{{ tick.text }}</text>
          </svg>
          <div v-if="dashboard && activeDate && focusedPoint" class="token-week-tip" aria-hidden="true"
            :style="focusedPoint.x > plot.width/2 ? {right:plot.width-focusedPoint.x+12+'px'} : {left:focusedPoint.x+12+'px'}">
            <strong>{{focusedDay.date}}</strong>
            <template v-if="focusedDay.requests">
              <template v-for="m in metricDefs" :key="m.key">
                <div v-if="!hiddenMetrics.includes(m.key)"><i :style="{background:m.color}"></i>{{m.label}} <b>{{metricText(focusedDay,m,true)}}</b></div>
              </template>
              <small v-if="metricDefs.some(m=>m.coverage && focusedDay[m.key]!=null && focusedDay[m.coverage]<focusedDay.requests)">* 仅部分请求有记录</small>
            </template>
            <div v-else>当天无请求</div>
          </div>
        </div>
      </div>
      <n-empty v-else description="当前指标没有可显示的数值，请切换图例" size="small"/>
      <div v-if="!dashboard" class="cache-readout">
        <div class="cache-transport">
          <button type="button" :disabled="dayIndex===0" @click="moveDay(-1)" aria-label="上一个统计日">‹</button>
          <time>{{focusedDay.date}}</time>
          <button type="button" :disabled="dayIndex===trendRows.length-1" @click="moveDay(1)" aria-label="下一个统计日">›</button>
          <button v-if="pinned && layout==='tracks'" type="button" class="cache-unpin" @click="resetCursor">取消锁定</button>
          <span v-if="!focusedDay.requests">当天无请求</span>
          <template v-else>
            <span>{{nf(focusedDay.requests)}} 次请求</span>
            <span>计量费用 <b>{{money(focusedDay.actual_cost)}}</b></span><span>原价 <b>{{money(focusedDay.cost)}}</b></span>
          </template>
        </div>
        <div v-if="chartSeries.length>1 || layout==='overlay'" class="cache-detail-grid" tabindex="0" aria-label="逐日模型用量">
          <table>
            <thead><tr><th>模型</th><th v-for="m in metricDefs" :key="m.key">{{m.label}}</th><th>计量费用</th><th>原价</th></tr></thead>
            <tbody><tr v-for="item in focusedModels" :key="item.label">
              <th>{{item.label}}</th>
              <template v-if="item.row?.requests">
                <td v-for="m in metricDefs" :key="m.key" :title="metricText(item.row,m,true)">{{metricText(item.row,m)}}</td>
                <td>{{money(item.row.actual_cost)}}</td><td>{{money(item.row.cost)}}</td>
              </template>
              <td v-else colspan="7">当天无请求</td>
            </tr></tbody>
          </table>
        </div>
      </div>
      <p v-if="!dashboard" class="console-section-note model-cache-trend-note"><template v-if="layout==='tracks'">点选日期可锁定，</template>方向键逐日查看，点击指标可隐藏。命中率按缓存读取 ÷ 总输入计算，* 表示部分请求有记录。<template v-if="chartSeries.length>1">各模型共用同一指标刻度，汇总值仅包含已选模型。</template></p>
    </template>
    <div v-else-if="trend && !loading" class="overview-empty">
      <svg width="62" height="46" viewBox="0 0 62 46" aria-hidden="true" fill="none">
        <path d="M6 4v36h51M6 28h50M6 16h50" stroke="var(--console-line)" stroke-width="1.5"/>
        <path d="m11 32 13-12 10 5L51 9" stroke="currentColor" stroke-linejoin="round" stroke-linecap="round" stroke-width="2.2"/>
        <circle cx="51" cy="9" r="4" fill="var(--console-surface)" stroke="currentColor" stroke-width="2"/>
      </svg>
      <strong>{{(trendModels.length?'所选模型':'')+(dashboard?'近 7 天':'此时段')+'暂无调用记录'}}</strong>
      <a v-if="dashboard && $site.features.playground!==false && !trendModels.length" class="console-text-link" href="#/playground">在线体验</a>
      <n-button v-if="trendModels.length" text type="primary" @click="trendModels=[]">查看全部模型</n-button>
    </div>
    <p v-if="dashboard && trend" class="token-week-footer">
      <span v-if="meterMissing>0" title="当前账户所有模型待核对的调用">用量待记录 {{nf(meterMissing)}} 次 · </span>
      <span v-else-if="meterPending">账户用量待核对 · </span>
      <span title="北京时间">更新于 {{trendTime(trend.as_of)}}</span>
    </p>
  </section>
  <details v-if="!dashboard && !error" class="overview-cache-detail" open>
    <summary>模型缓存明细 <span v-if="summary">{{nf(summary.requests)}} 次请求 · 缓存率 {{ rate(summary) }}</span></summary>
    <p class="console-section-note">{{ label }}已调用模型 · 缓存率 = 缓存读写合计 ÷ 总输入，不含输出。缺失字段显示“未提供”，* 表示仅有部分记录。</p>
  <div class="model-cache-toolbar">
    <n-input v-model:value="search" clearable size="small" class="model-cache-search" placeholder="搜索模型" aria-label="搜索缓存统计模型"/>
    <div class="model-cache-legend"><span><i class="model-cache-uncached"></i>未缓存输入</span><span><i class="model-cache-cached"></i>缓存输入</span></div>
    <span v-if="summary" class="console-section-note">共 {{ nf(models.length) }} 个模型 · {{ nf(summary.requests) }} 次请求 · 缓存率 {{ rate(summary) }}</span>
  </div>
  <n-data-table :loading="loading" :columns="columns" :data="models" size="small"
    :bordered="false" :scroll-x="1100" :pagination="pagination" :row-key="r=>r.model || ''"/>
  </details>
</n-card>`,
  };

  const LiveUsageMetrics = {
    props: { scope: { type: String, default: "user" } },
    setup(props) {
      const label = props.scope === "site" ? "全站" : "个人";
      const path = props.scope === "site" ? "/admin/usage/live" : "/usage/live";
      const stats = ref(null);
      const failed = ref(false);
      const {signal, currentSession} = usePageSession();
      let loading = false, timer = null;
      const items = [
        { key: "today_cost", label: "用量", hint: label + "今日用量金额 · 北京时间 00:00 起 · 美元" },
        { key: "rpm", label: "RPM", hint: label + "最近 60 秒已记录请求数" },
        { key: "tpm", label: "TPM", hint: label + "最近 60 秒已记录 Token 数，含缓存" },
      ];
      const refresh = async () => {
        if (loading || document.hidden || !token() || !currentSession()) return;
        loading = true;
        try {
          const result = await api("GET", path, undefined, { signal, timeout: 10000 });
          if (!currentSession()) return;
          failed.value = !items.every(item => Number.isFinite(result?.[item.key]));
          if (!failed.value) stats.value = result;
        } catch (_) { failed.value = true; }
        finally { loading = false; }
      };
      onMounted(() => {
        refresh();
        timer = setInterval(refresh, 5000);
        document.addEventListener("visibilitychange", refresh);
      });
      onUnmounted(() => {
        clearInterval(timer);
        document.removeEventListener("visibilitychange", refresh);
      });
      const value = (item) => !stats.value || failed.value ? "—"
        : item.key === "today_cost" ? usageAmount(stats.value.today_cost) : nf(stats.value[item.key]);
      const hint = (item) => failed.value ? label + "统计暂不可用，稍后自动刷新"
        : item.hint + " · 每 5 秒刷新";
      return { items, value, hint, label };
    },
    template: `
<div class="console-live-metrics" role="group" :aria-label="label + '实时用量'">
  <div v-for="item in items" :key="item.key" class="console-live-metric" :title="hint(item)">
    <span>{{ item.label }}</span><strong>{{ value(item) }}</strong>
  </div>
</div>`,
  };

  // 普通菜单传路由或表单选项，也可直接传名称表。带图标、计数等的按钮使用默认插槽。
  // 选中项由外层控制，路由回退或放弃跳转时，胶囊始终跟随实际选中值。
  const RubberSegment = {
    props: { label: {type:String, required:true}, value: [String,Number,Boolean], options:[Array,Object] },
    emits:["update:value"],
    computed:{
      items() {
        if (!Array.isArray(this.options))
          return Object.entries(this.options || {}).map(([key,label]) => ({key,label}));
        return this.options.map(({key,value,label,disabled}) => ({key:key ?? value,label,disabled}));
      }
    },
    template:`<div class="rubber-segment" role="group" :aria-label="label">
      <slot>
        <button type="button" v-for="item in items" :key="item.key"
          :aria-pressed="value === item.key" :disabled="item.disabled"
          @click="$emit('update:value',item.key)">{{item.label}}</button>
      </slot>
    </div>`,
  };

  window.BitPortal = {
    RubberSegment,
    Load, useFetch, usePollingGet, when, options, rangeOptions, since, listStart,
    LiveUsageMetrics: LiveUsageMetrics, ModelCachePanel: ModelCachePanel, OverviewMetrics,
    selectedEndpoint, endpointOptions, ADMIN_NAV, OPS_NAV, SETTINGS_NAV, managementWorkspaces, useAdminDraftGuard, userLookup, adminPath,
    isRecordId, userIdValue, restoreRecordIds, restoreRowIds, restoreIdList, restoreMemberIds, keyRecords, loadKeys, poolStateLabel, balancePage,
    BASE: BASE, api: api, qs: qs, download: download, isTransportError: error => transportErrors.has(error),
    token: token, setToken: setToken, clearToken: clearToken, authHeaders: authHeaders, captureSession,
    usePageSession, sessionSignal, resetSessionUI,
    themeOverrides: themeOverrides,
    dark: dark, theme: theme, go: go, narrow: narrow,
    msg: msg, dlg: dlg, copy: copy,
    nf: nf, usd: usd, kf: kf, fmt: fmt, MONO: MONO, SUBSTY: SUBSTY,
    absTime: absTime, dayTime: dayTime, relTime: relTime,
    ST: ST, st: st, POLICY: POLICY, MODE: MODE, tag: tag, money: money,
    ANN_LEVEL: ANN_LEVEL, ANN_MODE: ANN_MODE,
    REASON: REASON, reasonOf: reasonOf,
    PROV: PROV, prov: prov, provIcon: provIcon, ICONS: ICONS, ic: ic, Ic: Ic,
    C: C, CT: CT, tipRow: tipRow, wrapTip: wrapTip,
    subline: subline, stack: stack, box: box,
    modelChip: modelChip, costChip: costChip, sem: sem, timeRow: timeRow,
    pill: pill, Pills: Pills, StatCard: StatCard, MetricValue: MetricValue, PageTitle: PageTitle,
    BarChart: BarChart, Donut: Donut, Avatar: Avatar,
    shrinkAvatar: shrinkAvatar, AVATAR_MAX: AVATAR_MAX,
    elapsedLv: elapsedLv, frtLv: frtLv, tpsOf: tpsOf, kindOf: kindOf,
    normUsage: normUsage, cacheSummary, cacheWriteParts, usageAmount: usageAmount, END_TEXT: END_TEXT, EXPIRY_PRESETS: EXPIRY_PRESETS,
    usageColumns: usageColumns, usageHint: usageHint,
    CCSWITCH_APPS: CCSWITCH_APPS, ccServerAddress: ccServerAddress,
    buildCCSwitchURL: buildCCSwitchURL, ccLoadModels: ccLoadModels,
  };
})();
