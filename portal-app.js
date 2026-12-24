/* bit-api 控制台入口:主题、hash 路由 + JWT 守卫、登录/注册、外壳、挂载。
   页面组件在 static/portal-pages.js(用户侧)与 static/portal-admin.js(管理台)。 */
(function () {
  "use strict";
  const { createApp, ref, computed, watch, watchEffect, onMounted, onUnmounted, nextTick, h } = Vue;
  const P = window.BitPortal;
  const Ext = window.BitPortalExtension || {};
  const { api, msg, token, setToken, clearToken, dark, theme, themeOverrides, ic,
    tag, POLICY, ANN_LEVEL, relTime, nf, fmt, narrow } = P;
  /* portal.html 保留实际文件名与版本。模板中的脚本不会在登录时下载。
     同一路由并发进入只加载一次，失败后清空该任务，重试不会重复执行已加载的依赖。 */
  const modules = new Map(Array.from(
    document.querySelector("#portal-modules").content.querySelectorAll("script"),
    node => [node.dataset.module, node]));
  const pending = new Map();
  function loadModule(name) {
    if (pending.has(name)) return pending.get(name);
    const source = modules.get(name);
    const needs = (source.dataset.needs || "").split(" ").filter(Boolean);
    const task = Promise.all(needs.map(loadModule)).then(() => new Promise((resolve, reject) => {
      const script = document.createElement("script");
      script.src = source.src;
      script.onerror = () => { script.remove(); reject(new Error(name)); };
      script.onload = () => window[source.dataset.export] ? resolve() : script.onerror();
      document.head.appendChild(script);
    })).catch(error => {
      pending.delete(name);
      throw error;
    });
    pending.set(name, task);
    return task;
  }

  // 组件实例只属于当前页面。切页时不保留表单、余额或权限数据。
  function screen(bundle, resolve) {
    return {
      inheritAttrs: false,
      setup(_, { attrs, slots }) {
        const component = Vue.shallowRef(resolve());
        const failed = ref(false);
        async function load() {
          failed.value = false;
          try {
            await loadModule(bundle);
            component.value = resolve();
            failed.value = !component.value;
          } catch {
            failed.value = true;
          }
        }
        if (!component.value) load();
        return () => {
          if (component.value) return h(component.value, attrs, slots);
          if (failed.value) return h(naive.NResult, { status: "error", title: "页面加载失败",
            description: "请检查网络后重试，或刷新页面获取最新版本。" },
            { footer: () => h(naive.NButton, { onClick: load }, () => "重试") });
          return h(naive.NSpin, { "aria-label": "正在加载页面", role: "status" });
        };
      },
    };
  }

  const userScreen = key => screen("pages", () => window.BitPortalPages?.[key]);
  const commerce = key => screen("pages", () => window.BitCommerce?.[key]);
  const funds = userScreen("Funds");
  const poolAdmin = screen("pool", () => window.BitPortalPool && window.BitPortalAdmin?.Admin);
  const admin = screen("admin", () => window.BitPortalAdmin?.Admin);
  const ops = screen("admin", () => window.BitOps?.Ops);

  /* 入口、菜单、分组、标题与登录回跳参数由同一条定义生成。
     fields 为空数组时允许回到页面，null 表示只走默认首页。 */
  const routeEntry = (key, group, label, icon, description, component, fields = []) =>
    ({ key, group, label, icon, description, component, fields });
  const NAV = [
    routeEntry("dashboard", "工作台", "概览", "grid", "余额、请求量与今日消费一眼看全", userScreen("Dashboard"), null),
    routeEntry("plaza", "工作台", "模型广场", "cube", "按供应商、模型能力和价格筛选，比较调用费用", userScreen("Plaza"), null),
    routeEntry("playground", "工作台", "在线体验", "chat", "选择模型开始对话，调用按当前计费方式结算", userScreen("Playground"), ["model", "api_key_id"]),
    routeEntry("media", "工作台", "生图游乐场", "image", "多媒体生成，选择图片、视频或语音模型，生成结果并核对调用记录", userScreen("Media"), ["kind", "model"]),
    routeEntry("keys", "开发与集成", "API 密钥", "key", "管理应用凭据、访问范围与消费限额", userScreen("Keys"), ["model"]),
    routeEntry("usage", "开发与集成", "使用记录", "doc", "按请求 ID 核对调用归属、密钥、用量和费用", userScreen("Usage"), ["request_id"]),
    routeEntry("leaderboard", "开发与集成", "用量排行", "bars", "查看 Token 消耗榜与自己的位置", userScreen("Leaderboard")),
    routeEntry("orgs", "开发与集成", "团队", "users", "管理团队成员、邀请、密钥、额度和成员套餐",
      screen("pages", () => window.BitTeams?.Center), ["team", "invite"]),
    routeEntry("share", "开发与集成", "共享 Key", "share", "向已有渠道添加 Key，或用自己的端点创建共享渠道", userScreen("Share")),
    routeEntry("wallet", "费用管理", "钱包", "wallet", "查看可用资金、调用结算和余额流水，管理充值与兑换", userScreen("Wallet"), ["view", "query"]),
    routeEntry("subscriptions", "费用管理", "订阅套餐", "ticket", "选购模型套餐，管理密钥绑定、额度和续费授权", commerce("Subscriptions")),
    routeEntry("invite", "费用管理", "邀请返利", "gift", "分享邀请链接，查看奖励到账和邀请记录", userScreen("Invite")),
    routeEntry("profile", "账户与安全", "个人资料", "user", "昵称头像、登录绑定与密码", userScreen("Profile"), ["files"]),
    routeEntry("security", "账户与安全", "会话与安全", "shield", "查看登录设备、个人操作和已同意的协议", userScreen("Security")),
    routeEntry("support", "帮助与服务", "工单与售后", "headset", "提交问题、申请退款和开票，跟踪每次处理结果",
      screen("pages", () => window.BitService?.Center), ["id", "kind", "create", "request_id", "order_no", "q"]),
  ];
  const pagesByKey = new Map(NAV.map(n => [n.key, n]));
  // 这里只定义顶栏顺序，标题和访问条件都从当前工作区的可见页面继承。
  P.UI.groupNavigation(NAV);
  const personalTop = [], adminTop = [], compactTop = {};
  const destinations = new Map(NAV.filter(n => n.fields).map(n => [n.key, n.fields]));
  destinations.set("ops", ["tab", "model", "channel", "user_id", "request_id"]);
  destinations.set("admin", ["tab", "section", "user_id", "uid", "connect", "bind", "channel", "provider", "model", "group_id"]);
  const logDestination = ["tab", "user_id", "request_id", "api_key_id", "model", "channel", "end_reason", "hours", "latency"];

  function adminSection(query) {
    const key = query.get("tab");
    if(key==="governance" && ["mail","features"].includes(query.get("section"))) return "settings";
    if(key==="settings" && query.get("section")==="invites") return "referrals";
    return P.ADMIN_NAV.some(n => n.key === key) ? key : "stats";
  }
  // 判断离开和组件复用共用一个键。切换设置分区不丢草稿，打开另一笔记录会重新取数。
  function adminViewKey(query) {
    const section = adminSection(query);
    return ["settings", "plugins"].includes(section)
      ? section : section + "?" + query;
  }

  /* 登录页那几张:未登录才给看,已登录访问会被弹回概览。 */
  const AUTHONLY = { login: 1, register: 1, forgot: 1 };
  const AUTHFLOW = { reset: 1, ...Ext.authRoutes };
  /* 登录与否都给看的页面。模型广场是站点对外的模型清单,拦在登录后面就没人看得到。 */
  const OPEN = { plaza: 1 };

  function parseHash(raw) {
    const s = String(raw || "").replace(/^#\/?/, "");
    const i = s.indexOf("?");
    return { path: (i < 0 ? s : s.slice(0, i)) || "",
      query: new URLSearchParams(i < 0 ? "" : s.slice(i + 1)) };
  }
  function authDestination(next, query) {
    const route = query ? { path: next, query } : parseHash(next);
    const logs = route.path === "admin" && route.query.get("tab") === "logs";
    const fields = logs ? logDestination : destinations.get(route.path);
    if (!fields) return "dashboard";
    const params = new URLSearchParams();
    for (const name of fields) {
      const value = route.query.get(name);
      if (logs && name === "user_id") {
        if (!P.isRecordId(value)) continue;
      } else if (route.path === "admin" && (name === "user_id" || name === "uid")) {
        const tab = route.query.get("tab");
        if (!userDestinations.some(([page,, field, options]) =>
          page === tab && field === name && P.userLookup("#" + value, options))) continue;
      }
      if (value) params.set(name, value);
    }
    return route.path + (params.size ? "?" + params : "");
  }
  function loginQuery(target, referral) {
    const route = parseHash(target);
    if (destinations.has(route.path)) route.query.set("next", route.path);
    if (referral) route.query.set("ref", referral);
    return route.query.size ? "?" + route.query : "";
  }

  // 点阵球只在挂载时绘制一次。光点和轨道的运动由 CSS 驱动，切换表单时保持连续。
  const GLOBE_RADIUS = 202;
  function paintGlobe(canvas) {
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    const r = GLOBE_RADIUS, tau = 2 * Math.PI;
    ctx.setTransform(canvas.width / 720, 0, 0, canvas.height / 720, canvas.width / 2, canvas.height / 2);
    const disk = (x, y, radius, paint) => {
      ctx.beginPath();
      ctx.arc(x, y, radius, 0, tau);
      ctx.fillStyle = paint;
      ctx.fill();
    };
    const light = (x, y, radius, colors) => {
      const gradient = ctx.createRadialGradient(x, y, 0, x, y, radius);
      for (const [position, color] of colors) gradient.addColorStop(position, color);
      return gradient;
    };
    disk(0, 0, 355, light(0, 0, 355, [[0,"#3264ff"],[.53,"#245bffa6"],[.64,"#175cff46"],[1,"#2544ff00"]]));
    disk(0, 0, r, light(88, -155, 390, [[0,"#2673fa"],[.32,"#123ba6"],[.7,"#081b59"],[1,"#3226b1"]]));
    disk(0, 0, r, light(0, 0, r, [[0,"#02093236"],[.76,"#09257200"],[.96,"#418eff50"],[1,"#abe8ffab"]]));

    // 用经纬线采样球面，前后两层有不同的亮度。纬度的偏移构成流动的波纹。
    for (let row = 1; row < 114; row++) {
      const lat = Math.PI * (row / 114 - .5);
      const count = Math.round(Math.cos(lat) * 224);
      for (let col = 0; col < count; col++) {
        const lon = tau * col / count;
        const wave = Math.sin(3 * lon + 5 * lat) + .5 * Math.sin(6 * lon - 4 * lat);
        const phi = lat + .1 * wave * Math.cos(lat);
        const x = Math.cos(phi) * Math.sin(lon);
        const y = Math.sin(phi), z = Math.cos(phi) * Math.cos(lon);
        const band = .5 + .5 * Math.sin(12 * lat + 3.5 * wave);
        const strength = .32 + .5 * band + .18 * (1 - Math.abs(z));
        ctx.globalAlpha = z > 0 ? strength : .12 * strength;
        disk(r * x, r * (.94 * y - .341 * z), .42 + .79 * strength,
          band > .82 ? "#d4faff" : x + y > .6 ? "#a4a6ff" : "#72cdff");
      }
    }
    ctx.globalAlpha = 1;
    ctx.globalCompositeOperation = "lighter";
    disk(100, -174, 122, light(100, -174, 122, [[0,"#b7edff"],[.09,"#65caffbc"],[.38,"#2082ff65"],[1,"#0c5bfa00"]]));
    disk(-114, 162, 102, light(-114, 162, 102, [[0,"#967fffbd"],[.2,"#754aff75"],[1,"#672cff00"]]));
  }

  // 省略球背面被遮住的弧段，光点沿同一条可见曲线运行。
  function signalOrbit(rx, ry, tilt, color, period, delay) {
    const y = ry * Math.sqrt((rx * rx - GLOBE_RADIUS ** 2) / (rx * rx - ry * ry));
    const x = Math.sqrt(GLOBE_RADIUS ** 2 - y * y);
    return { path: "M " + x + " " + -y + " A " + rx + " " + ry + " 0 1 1 " + -x + " " + -y,
      transform: "rotate(" + tilt + ")", style: {color, "--period": period + "s", "--delay": -delay + "s"} };
  }

  const AuthFrame = {
    components: { Ic:P.Ic },
    setup() {
      const globe = ref(null);
      const orbits = [
        signalOrbit(308, 83, -24, "#85cdff", 11, 3.25),
        signalOrbit(276, 128, 29, "#98a8ff", 16, 10.6),
        signalOrbit(260, 64, -61, "#64baff", 13, 1.5),
      ];
      onMounted(() => paintGlobe(globe.value));
      // 鼠标坐标以装饰区中心为原点，移动时只更新背景层，不触发表单重绘。
      const motion = window.matchMedia("(prefers-reduced-motion: no-preference)");
      function follow(event) {
        if (event.pointerType !== "mouse" || !motion.matches) return;
        const panel = event.currentTarget;
        const rect = panel.getBoundingClientRect();
        panel.style.setProperty("--aim-x", (event.clientX - rect.left) * 2 / rect.width - 1);
        panel.style.setProperty("--aim-y", (event.clientY - rect.top) * 2 / rect.height - 1);
        panel.classList.add("is-tracking");
      }
      function recenter({currentTarget:panel}) {
        panel.classList.remove("is-tracking");
        panel.style.removeProperty("--aim-x");
        panel.style.removeProperty("--aim-y");
      }
      return { dark, globe, orbits, follow, recenter };
    },
    template:`
<main class="authwrap">
  <aside class="auth-scene" @pointermove="follow" @pointerleave="recenter" @pointercancel="recenter">
    <div class="auth-sky" aria-hidden="true">
      <canvas ref="globe" width="1440" height="1440"></canvas>
      <svg viewBox="-360 -360 720 720" fill="none" stroke-linecap="round">
        <g v-for="o in orbits" :key="o.transform" :transform="o.transform" :style="o.style">
          <path :d="o.path" stroke="currentColor" stroke-width="0.95" opacity=".55"/>
          <path :d="o.path" class="auth-signal" pathLength="100" stroke="currentColor" stroke-width="2" stroke-dasharray="7 113" opacity=".6"/>
          <path :d="o.path" class="auth-signal" pathLength="100" stroke="currentColor" stroke-width="14" stroke-dasharray=".01 119.99" filter="blur(4px)"/>
          <path :d="o.path" class="auth-signal" pathLength="100" stroke="white" stroke-width="6" stroke-dasharray=".01 119.99"/>
        </g>
      </svg>
    </div>
    <a class="authbrand" :href="$site.features.home===false ? undefined : '/'">
      <img class="brandmark" src="/static/bit-api-icon-180.png" alt="">
      <span>{{ $site.name }}</span>
    </a>
    <strong class="auth-caption">一个 API，连接多种模型</strong>
  </aside>
  <button type="button" class="auth-theme" @click="dark=!dark"
    :aria-label="dark?'切换为浅色模式':'切换为深色模式'" :title="dark?'浅色模式':'深色模式'">
    <Ic :name="dark?'sun':'moon'" :size="19"/>
  </button>
  <section class="auth-panel">
    <div class="authcard"><slot/></div>
  </section>
</main>`,
  };

  const SetupWizard = {
    components: { AuthFrame, Ic:P.Ic },
    setup() {
      const email = ref("admin@example.com"), code = ref(""), password = ref("");
      const created = ref(null), busy = ref(false), error = ref(""), closed = ref(false);
      async function create() {
        if (busy.value || created.value) return;
        error.value = "";
        if (!code.value.trim()) return void (error.value = "请填写启动日志中的安装码");
        if (!email.value.trim()) return void (error.value = "请填写管理员邮箱");
        if (password.value && (!password.value.trim() || password.value.length < 8))
          return void (error.value = "自定义密码至少需要 8 位，也可以留空自动生成");
        busy.value = true;
        try {
          created.value = await api("POST", "/setup", {
            email:email.value.trim(), password:password.value, setup_code:code.value.trim(),
          });
          code.value = "";
        } catch (e) {
          closed.value = e.status === 409;
          error.value = e.message;
        } finally { busy.value = false; }
      }
      async function enter() {
        if (busy.value) return;
        busy.value = true;
        try {
          const result = await api("POST", "/login", {email:created.value.email,
            password:created.value.generated_password || password.value});
          if (result.needs_totp) return location.replace("/portal#/login");
          setToken(result.token);
          password.value = "";
          created.value.generated_password = null;
          location.replace("/portal#/admin?tab=stats");
        } catch (e) { error.value = e.message; }
        finally { busy.value = false; }
      }
      return { email, code, password, created, busy, error, closed, create, enter,
        copy:P.copy, theme, themeOverrides, zhCN:naive.zhCN, dateZhCN:naive.dateZhCN };
    },
    template:`
<n-config-provider :theme="theme" :theme-overrides="themeOverrides" :locale="zhCN" :date-locale="dateZhCN">
  <n-global-style/>
  <AuthFrame>
    <template v-if="closed">
      <h1>初始化已完成</h1>
      <n-button class="auth-submit" type="primary" block tag="a" href="/portal#/login">前往登录</n-button>
    </template>
    <template v-else-if="created">
      <h1>管理员已创建</h1>
      <p class="auth-subtitle">{{ created.email }}</p>
      <div class="auth-form">
        <div class="auth-field" v-if="created.generated_password">
          <label for="setup-result">初始密码</label>
          <div class="auth-code">
            <n-input readonly :value="created.generated_password" :input-props="{id:'setup-result'}"/>
            <n-button @click="copy(created.generated_password,'密码已复制')">复制</n-button>
          </div>
          <small>密码只显示一次，请先保存再进入后台。</small>
        </div>
        <p class="auth-error" v-if="error" role="alert">{{error}}</p>
        <n-button class="auth-submit" type="primary" block :loading="busy" @click="enter">
          {{created.generated_password ? '已保存，进入管理后台' : '进入管理后台'}}
        </n-button>
        <a v-if="error" href="/portal#/login">前往登录</a>
      </div>
    </template>
    <template v-else>
      <h1>初始化 bit-api</h1>
      <p class="auth-subtitle">创建管理员账号。邮件服务可以稍后配置。</p>
      <form class="auth-form" @submit.prevent="create">
        <div class="auth-field">
          <label for="setup-code">安装码</label>
          <n-input v-model:value="code" placeholder="启动日志中的 setup code" maxlength="128"
            :input-props="{id:'setup-code',autocomplete:'one-time-code',spellcheck:false}">
            <template #prefix><Ic name="key" :size="18"/></template>
          </n-input>
        </div>
        <div class="auth-field">
          <label for="setup-email">管理员邮箱</label>
          <n-input v-model:value="email" maxlength="254" placeholder="用于登录管理后台"
            :input-props="{id:'setup-email',type:'email',autocomplete:'username'}">
            <template #prefix><Ic name="mail" :size="18"/></template>
          </n-input>
        </div>
        <div class="auth-field">
          <label for="setup-password">管理员密码</label>
          <n-input type="password" show-password-on="click" v-model:value="password" maxlength="128"
            placeholder="留空自动生成，或设置至少 8 位密码"
            :input-props="{id:'setup-password',autocomplete:'new-password'}"/>
        </div>
        <p class="auth-error" v-if="error" role="alert">{{error}}</p>
        <n-button class="auth-submit" type="primary" block attr-type="submit" :loading="busy">创建管理员</n-button>
      </form>
    </template>
  </AuthFrame>
</n-config-provider>`,
  };

  const SmsProof = {
    props: { phone:String, code:String, email:String },
    emits: ["update:phone", "update:code"],
    setup(props, {emit}) {
      const pending = ref(false), wait = ref(0), error = ref(""), sent = ref(0);
      let timer;
      onUnmounted(() => clearInterval(timer));
      watch(() => [props.phone,props.email], () => {
        emit("update:code", "");
        error.value = "";
        sent.value = 0;
      });
      const send = async () => {
        if (!props.email?.trim()) { error.value = "请先填写注册邮箱"; return; }
        if (!props.phone?.trim()) { error.value = "请先填写手机号"; return; }
        pending.value = true;
        error.value = "";
        const phone = props.phone, email = props.email;
        try {
          const result = await api("POST", "/register/sms-code", {
            phone, email:email.trim()
          });
          if (phone === props.phone && email === props.email) sent.value = result.expires_in / 60;
          wait.value = result.retry_after;
          clearInterval(timer);
          timer = setInterval(() => { if (--wait.value <= 0) clearInterval(timer); }, 1000);
        } catch(e) { error.value = e.message; }
        finally { pending.value = false; }
      };
      return { send, pending, wait, error, sent };
    },
    template:`
      <div class="auth-field">
        <label for="auth-phone">手机号码</label>
        <n-input :value="phone" @update:value="$emit('update:phone',$event)" maxlength="32"
          :disabled="pending" placeholder="大陆手机号或含国际区号的号码" :input-props="{id:'auth-phone',type:'tel',autocomplete:'tel'}"/>
      </div>
      <div class="auth-field">
        <label for="auth-sms">短信验证码</label>
        <div class="auth-code">
          <n-input :value="code" @update:value="$emit('update:code',$event)" maxlength="6"
            placeholder="6 位短信码" :input-props="{id:'auth-sms',inputmode:'numeric',autocomplete:'one-time-code'}"/>
          <n-button attr-type="button" :loading="pending" :disabled="wait>0" @click="send">{{ wait ? wait+' 秒后重发' : '发送短信' }}</n-button>
        </div>
        <small v-if="error" class="auth-error" role="alert">{{error}}</small>
        <small v-else-if="sent" role="status">短信已发送，{{sent}} 分钟内有效。</small>
      </div>`
  };

  /* 注册入口按服务端策略展示。 */
  const Auth = {
    components: { SmsProof, Ic: P.Ic },
    props: ["mode", "ref0", "next"],
    setup(props) {
      const f = ref({ email: "", password: "", invite: props.ref0 || "", code: "",
        registrationInvite: "", verification_code: "", phone:"", sms_code:"" });
      const busy = ref(false);
      const err = ref("");
      const ticket = ref("");
      const reg = computed(() => props.mode === "register");
      watch(() => props.ref0, (value) => { f.value.invite = value || ""; f.value.registrationInvite = ""; });
      const registrationPolicy = ref(null), agreement = ref(null), accepted = ref(false);
      const loadTerms = () => api("GET", "/terms").then((r) => {
        const active = r.versions.find(v => v.active);
        if (agreement.value?.id !== active?.id) accepted.value = false;
        agreement.value = active;
      }).catch(() => { err.value = "协议加载失败，请刷新重试"; });
      watch(reg, (v) => {
        err.value = "";
        ticket.value = "";
        if (v) loadTerms();
      }, { immediate:true });
      onMounted(() => api("GET", "/registration-policy")
        .then((r) => { registrationPolicy.value = r; })
        .catch(() => { err.value = "注册方式加载失败，请刷新页面重试"; }));
      const mailBusy = ref(false), mailWait = ref(0), mailSent = ref("");
      let mailTimer;
      onUnmounted(() => clearInterval(mailTimer));
      watch(() => f.value.email, () => { f.value.verification_code = ""; mailSent.value = ""; });
      const sendRegistrationCode = () => {
        const email = (f.value.email || "").trim();
        if (!email) return (err.value = "请先填写注册邮箱");
        err.value = "";
        mailBusy.value = true;
        api("POST", "/register/code", { email })
          .then((r) => {
            mailSent.value = {email, minutes:r.expires_in / 60};
            mailWait.value = r.retry_after || 60;
            clearInterval(mailTimer);
            mailTimer = setInterval(() => {
              mailWait.value = Math.max(0, mailWait.value - 1);
              if (!mailWait.value) clearInterval(mailTimer);
            }, 1000);
            msg.success("验证码已发送，请查看收件箱或垃圾邮件");
          })
          .catch((e) => { err.value = e.message; })
          .finally(() => { mailBusy.value = false; });
      };
      const finish = (r) => {
        if (extra?.complete(r)) return;
        setToken(r.token);
        if (reg.value) msg.success("注册成功,你的邀请码 " + r.aff_code);
        location.hash = "#/" + authDestination(props.next);
      };
      const submit = () => {
        if (busy.value) return;
        err.value = "";
        if (ticket.value) return submitCode();
        const email = (f.value.email || "").trim();
        if (!email) return (err.value = "请填写邮箱");
        if (!f.value.password) return (err.value = "请填写密码");
        if (reg.value && f.value.password.length < 6)
          return (err.value = "密码至少 6 位");
        if (reg.value && !/^[0-9]{6}$/.test(f.value.verification_code || ""))
          return (err.value = "请输入邮件中的 6 位验证码");
        if (reg.value && registrationPolicy.value?.sms_required && (!f.value.phone || !/^[0-9]{6}$/.test(f.value.sms_code)))
          return (err.value = "请填写手机号和 6 位短信验证码");
        busy.value = true;
        const body = { email: email, password: f.value.password };
        if (reg.value && agreement.value) {
          if (!accepted.value) { busy.value = false; return (err.value = "请先阅读并同意注册协议"); }
          body.terms_id = agreement.value.id;
        }
        if (reg.value) {
          const referral = f.value.invite.trim();
          const registration = referral && f.value.registrationInvite.trim();
          body.invite_code = registration || referral;
          if (registration) body.referral_code = referral;
          body.verification_code = f.value.verification_code;
          if (registrationPolicy.value?.sms_required) Object.assign(body, {phone:f.value.phone, sms_code:f.value.sms_code});
        }
        api("POST", reg.value ? "/register" : "/login", body)
          .then((r) => {
            if (r.needs_totp) { ticket.value = r.ticket; f.value.code = ""; return; }
            finish(r);
          })
          .catch((e) => { err.value = e.message; if (reg.value) loadTerms(); })
          .then(() => { busy.value = false; });
      };
      const submitCode = () => {
        const code = (f.value.code || "").trim();
        if (code.length < 6) return (err.value = "请输入 6 位验证码");
        busy.value = true;
        api("POST", "/login/totp", { ticket: ticket.value, code: code })
          .then(finish)
          .catch((e) => {
            err.value = e.message;
            /* 票过期(5 分钟)要从密码重来 */
            if (/ticket/i.test(e.message)) ticket.value = "";
          })
          .then(() => { busy.value = false; });
      };
      const backToPassword = () => { ticket.value = ""; err.value = ""; };

      const extra = Ext.auth?.({ props, f, busy, err, ticket, parseHash, authDestination, setToken, finish });
      return { ...extra, invalidRef: parseHash(location.hash).query.has("invalid_ref"), f, busy, err, reg, registrationPolicy, agreement, accepted, submit,
        ticket, backToPassword, mailBusy, mailWait, mailSent, sendRegistrationCode,
        nextQuery: computed(() => loginQuery(authDestination(props.next), props.ref0)) };
    },
    template: `
<template v-if="ticket">
  <h1>二次验证</h1>
  <p class="auth-subtitle">输入 {{ f.email }} 的身份验证器中显示的 6 位验证码。</p>
  <form class="auth-form" @submit.prevent="submit">
    <div class="auth-field">
      <label for="login-otp">验证码</label>
      <n-input v-model:value="f.code" placeholder="6 位验证码" maxlength="8"
        :input-props="{id:'login-otp',inputmode:'numeric',autocomplete:'one-time-code'}"/>
    </div>
    <p v-if="err" class="auth-error" role="alert">{{err}}</p>
    <n-button type="primary" class="auth-submit" attr-type="submit" block :loading="busy">验证并登录</n-button>
  </form>
  <div class="authswitch"><button type="button" @click="backToPassword">返回密码登录</button></div>
</template>
${Ext.callbackView || ''}
<template v-else-if="reg && registrationPolicy?.closed">
  <h1>当前已关闭注册</h1>
  <p class="auth-subtitle">已有账号可以直接登录。如需新账号，请联系站长。</p>
  <n-button class="auth-submit" type="primary" block tag="a" :href="'#/login' + nextQuery">返回登录</n-button>
</template>
<template v-else-if="reg && !registrationPolicy">
  <n-alert v-if="err" type="error">{{err}}</n-alert><n-spin v-else size="small" aria-label="正在加载注册方式"/>
</template>
<template v-else>
  <h1>{{reg ? '创建账号' : '欢迎回来'}}</h1>
  <p v-if="!reg" class="auth-subtitle">登录 {{ $site.name }} 控制台</p>
  ${Ext.registrationIntro || ''}
  <form ${Ext.registrationIntro ? "v-else" : ""} class="auth-form" :class="{'is-register':reg}" novalidate @submit.prevent="submit">
    <div class="auth-field">
      <label for="auth-email">邮箱</label>
      <n-input v-model:value="f.email" placeholder="请输入邮箱地址"
        :input-props="{id:'auth-email',type:'email',autocomplete:'username'}">
        <template #prefix><Ic name="mail" :size="19"/></template>
      </n-input>
      <small v-if="reg">{{ registrationPolicy.email_domains?.length ? '支持 '+registrationPolicy.email_domains.join('、')+'。' : '' }}QQ 和 Gmail 请使用主邮箱。</small>
    </div>
    <template v-if="reg">
      <div class="auth-field">
        <label for="auth-code">邮件验证码</label>
        <div class="auth-code">
          <n-input v-model:value="f.verification_code" placeholder="6 位验证码" maxlength="6"
            :input-props="{id:'auth-code',inputmode:'numeric',autocomplete:'one-time-code'}"/>
          <n-button attr-type="button" :loading="mailBusy" :disabled="mailWait>0" @click="sendRegistrationCode">
            {{mailWait ? mailWait+' 秒后重发' : '发送验证码'}}
          </n-button>
        </div>
        <small v-if="mailSent" role="status">已发送至 {{mailSent.email}}，{{mailSent.minutes}} 分钟内有效。</small>
      </div>
      <SmsProof v-if="registrationPolicy.sms_required" v-model:phone="f.phone" v-model:code="f.sms_code" :email="f.email"/>
    </template>
    <div class="auth-field">
      <div class="auth-label">
        <label for="auth-password">密码</label>
        <a v-if="!reg" href="#/forgot">忘记密码？</a>
      </div>
      <n-input v-model:value="f.password" type="password" show-password-on="click"
        :placeholder="reg ? '至少 6 位' : '请输入密码'"
        :input-props="{id:'auth-password',autocomplete:reg?'new-password':'current-password'}">
        <template #prefix><Ic name="key" :size="18"/></template>
      </n-input>
    </div>
    <template v-if="reg">
      <n-alert v-if="invalidRef" type="warning">邀请链接缺少有效的返佣码，请核对来源。</n-alert>
      <div class="auth-field">
        <div class="auth-label">
          <label for="auth-invite">邀请码 / 返佣码</label>
          <small>{{registrationPolicy.require_invite ? '需要一次性邀请码' : '选填'}}</small>
        </div>
        <n-input v-model:value="f.invite" placeholder="输入邀请码或返佣码" :input-props="{id:'auth-invite'}"/>
      </div>
      <div v-if="f.invite" class="auth-field">
        <label for="auth-extra-invite">另有一次性注册邀请码</label>
        <n-input v-model:value="f.registrationInvite" placeholder="已填写返佣码时使用" :input-props="{id:'auth-extra-invite'}"/>
      </div>
      <div v-if="agreement">
        <details class="ops-terms"><summary>{{ agreement.title }} · 第 {{ agreement.id }} 版</summary><p>{{ agreement.content }}</p></details>
        <n-checkbox v-model:checked="accepted">我已阅读并同意本版协议</n-checkbox>
      </div>
    </template>
    <p v-if="err" class="auth-error" role="alert">{{err}}</p>
    <n-button type="primary" class="auth-submit" attr-type="submit" block :loading="busy">{{reg?'注册':'登录'}}</n-button>
  </form>
  ${Ext.authButtons || ''}
  <div class="authswitch">
    <span v-if="reg">已有账号？<a :href="'#/login' + nextQuery">去登录</a></span>
    <span v-else>还没有账号？<a :href="'#/register' + nextQuery">注册</a></span>
  </div>
</template>`,
  };

  /* 找回密码两步共用表单:forgot 填邮箱发链接,reset 带着邮件里的 token 设新密码。
     邮箱不存在服务端也回「已发送」(不可枚举),所以这里的成功提示只能说
     「如果该邮箱已注册,会收到邮件」。 */
  const Recover = {
    components: { Ic:P.Ic },
    props: ["mode", "token"],
    setup(props) {
      const email = ref("");
      const pw = ref("");
      const pw2 = ref("");
      const busy = ref(false);
      const err = ref("");
      const done = ref(false);
      const isReset = computed(() => props.mode === "reset");

      const sendLink = () => {
        err.value = "";
        const e = email.value.trim();
        if (!e) return (err.value = "请填写注册时用的邮箱");
        busy.value = true;
        api("POST", "/password/forgot", { email: e })
          .then(() => { done.value = true; })
          .catch((x) => { err.value = x.message; })
          .then(() => { busy.value = false; });
      };
      const doReset = () => {
        err.value = "";
        if (!props.token) return (err.value = "链接里没有令牌,请从邮件重新点开");
        if (pw.value.length < 6) return (err.value = "新密码至少 6 位");
        if (pw.value !== pw2.value) return (err.value = "两次输入的密码不一致");
        busy.value = true;
        api("POST", "/password/reset", { token: props.token, new_password: pw.value })
          .then((r) => {
            /* 旧会话此刻已作废,本机若还挂着 token 也一起清掉再去登录 */
            clearToken();
            msg.success("密码已重置,请用新密码登录");
            location.hash = "#/login";
            email.value = r.email || "";
          })
          .catch((x) => { err.value = x.message; })
          .then(() => { busy.value = false; });
      };
      return { email, pw, pw2, busy, err, done, isReset, sendLink, doReset };
    },
    template: `
<h1>{{ isReset ? '设置新密码' : '找回密码' }}</h1>
<p class="auth-subtitle" v-if="!isReset && !done">我们会将重置链接发到你的注册邮箱。</p>
<n-alert v-if="done" class="auth-sent" type="success" :bordered="false">
  如果 <b>{{ email }}</b> 已注册，你会收到重置链接，30 分钟内有效。请同时检查垃圾邮件。
</n-alert>
<form v-else class="auth-form" novalidate @submit.prevent="isReset ? doReset() : sendLink()">
  <template v-if="isReset">
    <div class="auth-field">
      <label for="reset-password">新密码</label>
      <n-input v-model:value="pw" type="password" show-password-on="click"
        placeholder="至少 6 位" :input-props="{id:'reset-password',autocomplete:'new-password'}"/>
    </div>
    <div class="auth-field">
      <label for="confirm-password">确认新密码</label>
      <n-input v-model:value="pw2" type="password" show-password-on="click"
        placeholder="再次输入新密码" :input-props="{id:'confirm-password',autocomplete:'new-password'}"/>
    </div>
  </template>
  <div v-else class="auth-field">
    <label for="recover-email">注册邮箱</label>
    <n-input v-model:value="email" placeholder="请输入邮箱地址" :input-props="{id:'recover-email',type:'email',autocomplete:'username'}">
      <template #prefix><Ic name="mail" :size="19"/></template>
    </n-input>
  </div>
  <p v-if="err" class="auth-error" role="alert">{{err}}</p>
  <n-button class="auth-submit" type="primary" block attr-type="submit" :loading="busy">
    {{ isReset ? '重置密码' : '发送重置链接' }}
  </n-button>
</form>
<div class="authswitch"><a href="#/login">返回登录</a></div>`,
  };

  /* 顶栏公告铃铛。已读状态在后端(announcement_reads 表),不放 localStorage ——
     换设备或清缓存不该让人重看一遍公告,而且「谁读过哪条」站长也要看。
     点条目标这一条,点头部按钮标全部;未读高亮用打开那一刻的快照,
     否则条目会在眼前褪色。 */
  const Bell = {
    props: ["items", "unread"],
    emits: ["refresh", "read"],
    components: { Ic: P.Ic },
    setup(props, ctx) {
      const show = ref(false);
      const fresh = ref({});
      watch(show, (v) => {
        if (!v) return;
        ctx.emit("refresh");
        const m = {};
        (props.items || []).forEach((a) => { if (a.unread) m[a.id] = 1; });
        fresh.value = m;
      });
      const list = computed(() => props.items || []);
      const hit = (a) => { if (a.unread) ctx.emit("read", [a.id]); };
      return { show, fresh, list, hit, ANN_LEVEL, relTime,
        readAll: () => ctx.emit("read", null) };
    },
    template: `
<n-popover trigger="click" placement="bottom-end" :show="show"
  content-class="flushpop" :show-arrow="false"
  @update:show="(v) => show = v">
  <template #trigger>
    <n-badge :value="unread" :max="99" :offset="[-3, 3]">
      <n-button quaternary circle size="small" aria-label="公告">
        <Ic name="bell" :size="17"/>
      </n-button>
    </n-badge>
  </template>
  <div class="annpanel">
    <div class="annhead">
      <span>公告</span>
      <n-space :size="8" align="center">
        <n-text depth="3" style="font-size:11.5px">
          {{ unread ? unread + ' 条未读' : (list.length ? list.length + ' 条' : '') }}
        </n-text>
        <n-button v-if="unread" text type="primary" style="font-size:11.5px"
          @click="readAll">全部已读</n-button>
      </n-space>
    </div>
    <n-scrollbar style="max-height:330px">
      <div v-if="!list.length" class="annempty">
        <n-text depth="3" style="font-size:12.5px">暂无公告</n-text>
      </div>
      <div v-for="a in list" :key="a.id" class="annitem"
        :class="{ annnew: fresh[a.id] }" @click="hit(a)">
        <div class="annrow">
          <n-tag size="small" round :bordered="false" :type="a.level">
            {{ ANN_LEVEL[a.level] || a.level }}</n-tag>
          <span class="anntitle">{{ a.title }}</span>
          <n-tag v-if="a.pinned" size="small" round :bordered="false">置顶</n-tag>
          <span v-if="a.unread" class="anndot"></span>
        </div>
        <div class="annbody">{{ a.body }}</div>
    <a v-if="a.link" class="console-text-link" :href="a.link" target="_blank" rel="noopener noreferrer">查看详情 ↗</a>
        <n-text depth="3" style="font-size:11px">
          {{ relTime(a.updated_at || a.created_at) }}</n-text>
      </div>
    </n-scrollbar>
  </div>
</n-popover>`,
  };

  /* 顶栏展示可用现金，赠款受模型和有效期限制，单独列示。 */
  const Balance = {
    props: ["bill"],
    emits: ["nav"],
    components: { Ic: P.Ic },
    setup(props, ctx) {
      const b = computed(() => props.bill || {});
      return { b, POLICY, fmt, go: (p) => ctx.emit("nav", p) };
    },
    template: `
<n-popover trigger="hover" placement="bottom-end" content-class="flushpop"
  :show-arrow="false">
  <template #trigger>
    <n-button class="console-balance-trigger" size="small" secondary round @click="go('wallet')"
      :aria-label="'钱包，可用余额 $' + fmt(b.available)">
      <template #icon><Ic name="wallet" :size="15"/></template>
      <span class="console-wallet-value">
        \${{ fmt(b.available) }}</span>
    </n-button>
  </template>
  <div class="crpanel">
    <div class="crrow">
      <span class="crk">可用余额</span>
      <span class="crv">\${{ fmt(b.available) }}</span>
    </div>
    <div class="crrow">
      <span class="crk">在途预占 / 冻结</span>
      <span class="crv">{{fmt(b.reserved)}} / {{fmt(b.frozen)}}</span>
    </div>
    <div class="crrow">
      <span class="crk">可用赠款 / 欠费</span>
      <span class="crv">{{fmt(b.gift_available)}} / {{fmt(b.debt)}}</span>
    </div>
    <div class="crrow">
      <span class="crk">累计消费</span>
      <span class="crv crdim">\${{ fmt(b.total_spent) }}</span>
    </div>
    <div class="crrow crtop">
      <span class="crk">计费方式</span>
      <span class="crv">{{ POLICY[b.policy] || b.policy }}</span>
    </div>
    <div class="crrow">
      <span class="crk">分组 · 倍率</span>
      <span class="crv">{{ b.group || '—' }} ×{{ b.rate_multiplier ?? 1 }}</span>
    </div>
    <n-button size="tiny" type="primary" block style="margin-top:11px"
      @click="go('wallet')">{{$site.features.recharge===false?'查看钱包':'去充值'}}</n-button>
  </div>
</n-popover>`,
  };

  /* 额度胶囊。只在额度限额策略且真配了上限时出现 —— 没有额度的账户挂一个空进度条
     没有意义。胶囊上是三个圆点(按日/周/月各自的用量染色)+ 最紧的那档百分比,
     悬浮出三条进度条。 */
  const QuotaMini = {
    props: ["bill"],
    emits: ["nav"],
    components: { Ic: P.Ic },
    setup(props, ctx) {
      const b = computed(() => props.bill || {});
      const unitText = computed(() =>
        (b.value.limit_unit === "tokens" ? "Token" : "请求"));
      const rows = computed(() => {
        const u = b.value.usage || {};
        return [["日", u.daily], ["周", u.weekly], ["月", u.monthly]]
          .filter((x) => x[1] && (x[1].limit || 0) > 0)
          .map((x) => {
            const lim = x[1].limit;
            const used = x[1].used || 0;
            return { label: x[0], used: used, limit: lim,
              pct: Math.min(100, Math.round((used / lim) * 100)) };
          });
      });
      const show = computed(() => b.value.policy === "quota" && rows.value.length);
      /* 胶囊上只报最紧的那一档:三个数字挤在顶栏读不出来,而人真正关心的是
         「哪一档快满了」。 */
      const worst = computed(() => rows.value.reduce(
        (a, x) => (a && a.pct >= x.pct ? a : x), null));
      const lv = (p) => (p >= 90 ? "error" : p >= 70 ? "warning" : "success");
      const dot = (p) => P.sem(lv(p));
      return { b, rows, show, worst, unitText, lv, dot, nf,
        go: (p) => ctx.emit("nav", p) };
    },
    template: `
<n-popover v-if="show" trigger="hover" placement="bottom-end"
  content-class="flushpop" :show-arrow="false">
  <template #trigger>
    <n-button size="small" secondary round @click="go('subscriptions')">
      <template #icon><Ic name="gauge" :size="15"/></template>
      <span style="display:inline-flex;align-items:center;gap:5px">
        <span style="display:inline-flex;gap:3px">
          <span v-for="r in rows" :key="r.label" class="qdot"
            :style="{ background: dot(r.pct) }"></span>
        </span>
        <span :style="{fontFamily:'var(--mono)',fontWeight:650}">
          {{ worst ? worst.pct + '%' : '' }}</span>
      </span>
    </n-button>
  </template>
  <div class="crpanel crpanel-wide">
    <div class="crtitle">额度用量 · 按{{ unitText }}</div>
    <div v-for="r in rows" :key="r.label" style="margin-bottom:9px">
      <div class="crrow" style="margin-bottom:4px">
        <span class="crk">{{ r.label }}</span>
        <span class="crv">{{ nf(r.used) }} / {{ nf(r.limit) }}</span>
      </div>
      <n-progress type="line" :percentage="r.pct" :height="5"
        :show-indicator="false" :border-radius="99" :status="lv(r.pct)"/>
    </div>
    <div class="crrow crtop">
      <span class="crk">分组 · 并发上限</span>
      <span class="crv">{{ b.group || '—' }}
        {{ b.concurrency_limit ? '· ' + nf(b.concurrency_limit) : '' }}</span>
    </div>
    <n-button size="tiny" block style="margin-top:11px"
      @click="go('subscriptions')">查看套餐</n-button>
  </div>
</n-popover>`,
  };

  /* 登录后弹一次的公告(notify_mode=popup)。弹过就写已读,不再弹。
     一次只弹一条:队列里第一条关掉后再弹下一条,叠弹窗看不清也点不动。 */
  const AnnPopup = {
    props: ["item"],
    emits: ["close"],
    setup(props, ctx) {
      return { ANN_LEVEL, relTime, close: () => ctx.emit("close") };
    },
    template: `
<n-modal :show="!!item" preset="card" style="max-width:520px" :bordered="false"
  :title="item ? item.title : ''" @update:show="(v) => { if (!v) close(); }">
  <n-space vertical :size="12">
    <n-space :size="6" align="center">
      <n-tag size="small" round :bordered="false" :type="item.level">
        {{ ANN_LEVEL[item.level] || item.level }}</n-tag>
      <n-text depth="3" style="font-size:11.5px">
        {{ relTime(item.updated_at || item.created_at) }}</n-text>
    </n-space>
    <div class="annbody" style="font-size:13px;opacity:.85">{{ item.body }}</div>
    <a v-if="item.link" class="console-text-link" :href="item.link" target="_blank" rel="noopener noreferrer">查看详情 ↗</a>
  </n-space>
  <template #footer><n-space justify="end">
    <n-button size="small" type="primary" @click="close">知道了</n-button>
  </n-space></template>
</n-modal>`,
  };

  // 只组织已授权的页面，父菜单不占用路由。无 tab 的旧链接按侧栏顺序进入首个可用工具。
  const teamPriority = ["staff","desk","customers","requests","finance","funds"];
  const teamShortcuts = tools => teamPriority.map(tab => tools.find(t => t.tab === tab)).filter(Boolean);
  const folders = {
    team: ["团队协作", "users"],
    rates: ["计费配置", "dollar"], orders: ["交易与账务", "wallet"], site: ["站点与注册", "layers"], config:["后台设置","gear"],
  };

  function sidebarOptions(pages) {
    const groups = new Map(), branches = new Map();
    const icon = name => () => ic(name, 21, undefined, 1.85);
    for (const page of pages) {
      const {key, label, group, folder} = page;
      if (!groups.has(group)) groups.set(group, {type:"group", key:group, label:group, children:[]});
      const items = groups.get(group).children;
      const leaf = {key, label, icon:icon(page.icon)};
      if (!folder) { items.push(leaf); continue; }
      if (!branches.has(folder)) {
        const [title, glyph] = folders[folder];
        const branch = {key:"folder-"+folder, label:title, icon:icon(glyph), children:[]};
        branches.set(folder, branch);
        items.push(branch);
      }
      branches.get(folder).children.push(leaf);
    }
    // 单一可见工具保持直达，避免岗位受限时出现空组或多余点击。
    for (const group of groups.values()) {
      group.children = group.children.map(item => item.children?.length === 1 ? item.children[0] : item);
    }
    return [...groups.values()];
  }

  const ConsoleSidebar = {
    components: { Ic: P.Ic },
    props: ["options", "active", "collapsed", "admin", "canManage", "staff"],
    emits: ["nav","expand"],
    setup(props, {emit}) {
      const navRoot = ref(null), expanded = ref([]), copied = ref(false), copying = ref(false);
      let resetCopy = 0, disposed = false;
      // Naive UI 只有根层子菜单支持折叠时的悬浮列表。
      const entries = computed(() => props.options.flatMap(group => group.children));
      const activeFolder = computed(() => entries.value.find(item => item.children?.some(child => child.key === props.active))?.key);
      const reveal = () => {
        const nav = navRoot.value, selected = nav?.querySelector(".console-nav-marker");
        if (!selected) return;
        const box = nav.getBoundingClientRect(), item = selected.getBoundingClientRect();
        if (item.bottom > box.bottom || item.top < box.top)
          nav.scrollTop += item.top - box.top - (box.height - item.height) / 2;
      };
      watch([() => props.active, activeFolder], ([,folder]) => {
        expanded.value = folder ? [folder] : [];
        nextTick(reveal);
      }, {immediate:true});
      watch(() => props.collapsed, () => nextTick(reveal));
      const toggle = item => {
        if (!item.children) return emit("nav", item.key);
        if (props.collapsed) emit("expand");
        expanded.value = !props.collapsed && expanded.value.includes(item.key) ? [] : [item.key];
      };
      const nodeProps = item => {
        if (item.type === "group") return;
        const branch = !!item.children;
        const open = branch && !props.collapsed && expanded.value.includes(item.key);
        const current = props.active === item.key;
        const marked = current || (activeFolder.value === item.key && !open);
        const attrs = {
          class: marked ? "console-nav-marker" : undefined,
          "aria-label": item.label,
          "aria-current": current ? "page" : undefined,
          "aria-expanded": branch ? open : undefined,
        };
        if (!props.collapsed) return attrs;
        return {
          ...attrs,
          tabindex: 0,
          onKeydown(e) {
            if (!["Enter", " "].includes(e.key)) return;
            e.preventDefault();
            toggle(item);
            if (branch) nextTick(() => navRoot.value?.querySelector('[aria-expanded="true"]')?.focus());
          }
        };
      };
      const copyEndpoint = async () => {
        if (copying.value) return;
        copying.value = true;
        const ok = await P.copy(P.ccServerAddress() + "/", "API 端点已复制");
        if (disposed) return;
        copying.value = false;
        if (!ok) return;
        clearTimeout(resetCopy);
        copied.value = true;
        resetCopy = setTimeout(() => { copied.value = false; }, 1800);
      };
      onUnmounted(() => { disposed = true; clearTimeout(resetCopy); });
      return { navRoot, entries, expanded, toggle, nodeProps, copied, copying, copyEndpoint, host: computed(()=>P.ccServerAddress().replace(/^https?:\/\//,"")) };
    },
    template: `
<div class="console-sidebar" :class="{'is-collapsed': collapsed}">
  <a class="brand" :href="$site.features.home===false ? '#/dashboard' : '/'" :aria-label="$site.name+' 首页'">
    <img class="brandmark" src="/static/bit-api-icon-180.png" alt="">
    <span v-if="!collapsed" :title="$site.name">{{ $site.name }}</span>
  </a>
  <div v-if="(canManage || staff) && !collapsed" class="console-workspace-switch" aria-label="切换工作区">
    <button type="button" :aria-pressed="!admin" :class="{active:!admin}" @click="$emit('nav','dashboard')">控制台</button>
    <button type="button" :aria-pressed="admin" :class="{active:admin}" @click="$emit('nav',canManage?'admin':'ops')">{{canManage?'管理后台':'团队协作'}}</button>
  </div>
  <nav ref="navRoot" class="console-navigation" aria-label="主导航">
    <n-menu v-if="collapsed" :value="active" :options="admin ? entries : options" collapsed
      :node-props="nodeProps" :collapsed-width="72" :collapsed-icon-size="21" @update:value="$emit('nav', $event)"/>
    <template v-else>
      <section v-for="group in options" :key="group.key" class="console-nav-group">
        <h2 v-if="group.label">{{ group.label }}</h2>
        <div v-for="item in group.children" :key="item.key">
          <button type="button" class="console-nav-row" v-bind="nodeProps(item)" @click="toggle(item)">
            <component :is="item.icon"/>{{ item.label }}
            <Ic v-if="item.children" class="console-nav-chevron" name="chevronRight" :size="17"/>
          </button>
          <div v-if="item.children && expanded.includes(item.key)" class="console-nav-children">
            <button v-for="child in item.children" :key="child.key" type="button" class="console-nav-row"
              v-bind="nodeProps(child)" @click="toggle(child)">{{ child.label }}</button>
          </div>
        </div>
      </section>
    </template>
  </nav>
  <div class="console-sidebar-foot">
    <button v-if="collapsed && (canManage || staff)" type="button" class="console-rail-link"
      :aria-label="admin?'控制台':canManage?'管理后台':'团队协作'" @click="$emit('nav',admin?'dashboard':canManage?'admin':'ops')">
      <Ic :name="admin?'grid':canManage?'gear':'users'" :size="18"/>
    </button>
    <button type="button" class="console-endpoint-copy" :class="{'is-copied': copied}" @click="copyEndpoint"
      :disabled="copying" :aria-label="copied ? 'API 端点已复制' : '复制 API 端点 ' + host">
      <span v-if="!collapsed" class="console-endpoint-host">API 端点<small>{{ host }}</small></span>
      <span class="console-copy-symbol" :key="copied"><Ic :name="copied ? 'check' : 'copy'" :size="16"/></span>
    </button>
  </div>
</div>`,
  };

  /* 只有菜单授权过的页面进入搜索。#编号 快捷入口只构造站内链接，不预取账户资料。 */
  const userDestinations = [
    ["users", "用户资料", "user_id", { allowLarge:true }], ["logs", "调用记录", "user_id", { allowLarge:true }],
    ["trade", "订单", "uid"], ["ledger", "余额流水", "user_id", { allowLarge:true }], ["codes", "兑换记录", "user_id"],
  ];
  const QuickFinder = {
    components: { Ic: P.Ic },
    props: { show: Boolean, pages: Array, canManage: Boolean },
    emits: ["nav", "update:show"],
    setup(props, {emit}) {
      const query = ref(""), current = ref(0), results = ref(null), input = ref(null);
      const items = computed(() => {
        const term = (query.value || "").trim().toLowerCase();
        const uid = props.canManage && P.userLookup(term, { allowLarge:true });
        if (uid) return userDestinations.filter(([, , , options]) => P.userLookup(term, options)).map(([tab,label,field]) => ({
          key: P.adminPath(tab, { [field]: uid }),
          label, icon: P.ADMIN_NAV.find(n => n.key === tab).icon, group: "管理后台 · 用户 #" + uid,
        }));
        if (!term) return props.pages;
        const words = term.split(/\s+/);
        return props.pages.filter(item => words.every(word => item.search.includes(word)))
          .sort((a,b) => rank(a.label, term) - rank(b.label, term));
      });
      function rank(label, term) {
        const text = label.toLowerCase();
        return text === term ? 0 : text.startsWith(term) ? 1 : text.includes(term) ? 2 : 3;
      }
      function select(index) {
        current.value = index;
        results.value?.children[index]?.scrollIntoView({block:"nearest"});
      }
      watch(() => props.show, show => {
        if (show) { query.value = ""; current.value = 0; }
      });
      watch(items, () => select(0), {flush:"post"});
      function keydown(e) {
        if (e.isComposing || e.keyCode === 229 || !items.value.length) return;
        if (e.key === "Enter") {
          e.preventDefault();
          emit("nav", items.value[current.value].key);
        } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
          e.preventDefault();
          const count = items.value.length;
          select((current.value + (e.key === "ArrowDown" ? 1 : -1) + count) % count);
        }
      }
      const accessibility = computed(() => ({
        role: "combobox", "aria-label": "搜索控制台页面", "aria-expanded": props.show,
        "aria-controls": "finder-results", "aria-autocomplete": "list",
        "aria-activedescendant": items.value.length ? "finder-item-" + current.value : undefined,
      }));
      return {query, current, items, results, input, keydown, accessibility};
    },
    template: `
    <n-modal :show="show" @update:show="$emit('update:show',$event)" @after-enter="input?.focus()"
      preset="card" title="快速前往" class="console-finder" style="width:min(600px,calc(100vw - 28px))" :bordered="false">
      <n-input ref="input" v-model:value="query" :input-props="accessibility" clearable @keydown="keydown"
        :placeholder="canManage ? '搜索功能，或输入 #用户ID 查看相关记录' : '搜索页面名称或功能'">
        <template #prefix><Ic name="search" :size="18"/></template>
      </n-input>
      <div class="console-finder-results" id="finder-results" ref="results" role="listbox" aria-label="匹配的功能">
        <button v-for="(item,i) in items" :key="item.key" type="button" tabindex="-1" class="console-finder-item"
          :id="'finder-item-'+i" role="option" :aria-selected="current===i" @click="$emit('nav',item.key)">
          <Ic :name="item.icon" :size="19"/><span><strong>{{ item.label }}</strong><small>{{ item.group }}</small></span>
          <Ic :name="current===i?'arrowRight':'chevronRight'" :size="16"/>
        </button>
      </div>
      <n-empty v-if="!items.length" description="没有匹配的页面，请换个关键词" style="padding:24px"/>
      <div class="console-finder-note">
        <span role="status">{{ items.length }} 个结果</span><span>↑ ↓ 选择 · Enter 前往 · Esc 关闭</span>
      </div>
    </n-modal>`,
  };

  const App = {
    components: { AuthFrame, Auth, Recover, Ic: P.Ic, Avatar: P.Avatar,
      Bell: Bell, Balance: Balance, QuotaMini: QuotaMini, AnnPopup: AnnPopup,
      ConsoleSidebar, QuickFinder },

    setup() {
      const route = ref(parseHash(location.hash));
      const me = ref(null);
      const bill = ref(null);
      const anns = ref([]);
      const annUnread = ref(0);
      const popQueue = ref([]);
      const popup = ref(null);
      const shown = new Set();   // 本会话已弹过的公告 id,不入队第二次
      const collapsed = ref(localStorage.getItem("bitapi_sider") === "1");
      /* 手机用带焦点约束的抽屉；不覆盖桌面侧栏的折叠偏好。
         narrow 与 portal-console.css 的断点一致。 */
      const drawer = ref(false);
      watch(narrow, (v) => { if (v) drawer.value = false; });  // 转窄屏先收起
      const setSider = (shut) => {
        if (narrow.value) drawer.value = !shut;
        else collapsed.value = shut;
      };
      const authed = ref(!!token());
      const sessionVersion = ref(0);
      let ownsIdentity = P.captureSession();

      /* 守卫写成纯函数:hash 变化与首屏都走它,不留两条判定路径。
         重定向时同步把 route 设成目标,避免首帧先画错页再跳。
         authed 也在这里刷:token() 不是响应式的,而登录、退出、被 401 踢
         最后都会改 hash,统一在守卫里取一次就够,不必各处自己同步。 */
      const allowed = (key, has) => {
        const flags = window.BitSite.features;
        if (key === "plaza" && !has) return flags.public_models !== false;
        if (key === "share") return has && (!me.value || me.value.share_enabled);
        const feature = {orgs:"teams", media:"media", playground:"playground", leaderboard:"leaderboard"}[key];
        return !feature || flags[feature] !== false;
      };
      const guard = () => {
        syncIdentity();
        const r = parseHash(location.hash);
        if (r.path==="admin" && ["channels","pricing"].includes(r.query.get("tab"))) {
          const channels=r.query.get("tab")==="channels";
          r.query.set("tab",channels?"pool":"models");
          r.query.set("section",channels?"channels":"pricing");
          history.replaceState(null,"","#/admin?"+r.query);
        }
        if(r.path==="billing"){
          history.replaceState(null, "", "#/subscriptions?tab=billing");
          r.path="subscriptions";r.query=new URLSearchParams("tab=billing");
        }
        const has = !!token();
        const current = route.value;
        if (has && current.path === "admin" &&
            (r.path !== "admin" || adminViewKey(current.query) !== adminViewKey(r.query)) &&
            !window.dispatchEvent(new Event("bitapi:leave-admin", { cancelable: true }))) {
          history.replaceState(null, "", "#/admin?" + current.query.toString());
          return;
        }
        authed.value = has;
        // 兼容已发送的下载邮件，仅跳到个人资料的临时文件区。
        if (r.path === "data") {
          r.path = "profile";
          r.query = new URLSearchParams({files:"1"});
          history.replaceState(null, "", "#/profile?files=1");
        }
        if (["status","modelstatus"].includes(r.path)) {
          r.path = "plaza";
          if (allowed(r.path, has)) history.replaceState(null, "", "#/plaza");
        }
        const home = has
          ? authDestination(AUTHONLY[r.path] && r.query.get("next"), r.query)
          : "login" + loginQuery(authDestination(r.path, r.query));
        /* register?ref=CODE 属于 AUTHONLY,未登录也要放行,邀请码不能被守卫吞掉。 */
        const bad = !r.path || !allowed(r.path, has) ||
          (!AUTHONLY[r.path] && !AUTHFLOW[r.path] && !pagesByKey.has(r.path) && !["admin", "ops"].includes(r.path)) ||
          (!has && !AUTHONLY[r.path] && !AUTHFLOW[r.path] && !OPEN[r.path]) ||
          (has && AUTHONLY[r.path]);
        if (bad) {
          route.value = parseHash(home);
          if (location.hash !== "#/" + home) location.hash = "#/" + home;
          return;
        }
        route.value = r;
      };
      window.addEventListener("hashchange", guard);

      const path = computed(() => route.value.path);
      const viewport = ref(null);
      watch(() => [path.value,route.value.query.get("tab"),route.value.query.get("section"),route.value.query.get("team")].join("/"),
        () => nextTick(() => viewport.value?.scrollTo({top:0,left:0})));
      const isAuth = computed(() => !!AUTHONLY[path.value] || !!AUTHFLOW[path.value]);
      const page = computed(() => {
        if (path.value === "admin") return adminTab.value === "pool" ? poolAdmin : admin;
        if (!isOps.value) return pagesByKey.get(path.value)?.component;
        if (opsTab.value === "desk") return pagesByKey.get("support").component;
        return opsTab.value === "funds" ? funds : ops;
      });
      const canManage = computed(() => !!me.value && me.value.role === "admin");
      const adminTab = computed(() => adminSection(route.value.query));
      const isAdmin = computed(() => path.value === "admin" && canManage.value);
      const isOps = computed(() => path.value === "ops");
      const permissions = computed(() => me.value?.staff_permissions || []);
      const staffPages = computed(() => P.OPS_NAV.filter(n => permissions.value.includes(n.tab)
        && (!["finance","funds"].includes(n.tab) || permissions.value.includes("amounts"))
        && (n.tab !== "funds" || permissions.value.includes("finance"))));
      const opsTab = computed(() => route.value.query.get("tab") || "");
      const primaryTools = computed(() => teamShortcuts(staffPages.value));
      const opsPage = computed(() => staffPages.value.find(n => n.tab === opsTab.value));
      watch(() => isOps.value && !opsTab.value && (primaryTools.value[0] || staffPages.value[0]), first => {
        if (!first) return;
        const query = new URLSearchParams(route.value.query);
        query.set("tab", first.tab);
        history.replaceState(history.state, "", "#/ops?" + query);
        route.value = {path:"ops", query};
      }, {immediate:true});
      const activeNav = computed(() => isOps.value ? opsPage.value?.key
        : isAdmin.value && ["settings","governance"].includes(adminTab.value)
          ? P.SETTINGS_NAV.find(n=>n.tab===adminTab.value && n.key===route.value.query.get("section"))?.target ||
            P.SETTINGS_NAV.find(n=>n.tab===adminTab.value)?.target
          : isAdmin.value ? "admin?tab=" + (P.ADMIN_NAV.find(n=>n.key===adminTab.value)?.parent || adminTab.value) : path.value);
      const pageProps = computed(() => isOps.value ? { tab: opsTab.value, permissions: permissions.value, ...(opsTab.value==="desk"?{manage:canManage.value}:{}) }
        : path.value === "plaza" ? { requestedView: route.value.query.get("view") }
        : path.value === "admin" ? { selectedTab: adminTab.value, requestedSection: route.value.query.get("section") } : {});
      const routeKey = computed(() => {
        const query = route.value.query;
        if (isOps.value) return query.toString() + "|" + permissions.value.join(",");
        if (isAdmin.value) return adminViewKey(query);
        return ["usage","subscriptions","keys","playground","media","support","wallet","orgs","profile"].includes(path.value)
          ? query.toString() : path.value;
      });
      // 同一会话内沿用各路由的草稿复用规则。换号后销毁所有旧页面，包括已展开密钥的页面。
      const pageKey = computed(() => sessionVersion.value + "|" + routeKey.value);
      const meta = computed(() => {
        if (isOps.value) return {title: opsPage.value?.label || "团队协作",
          sub: opsPage.value?.description,
          group: opsPage.value?.group || "团队协作"};
        if (isAdmin.value) {
          const n = P.ADMIN_NAV.find((item) => item.key === adminTab.value);
          return { title: n.label, sub: n.description, group: n.group };
        }
        const entry = pagesByKey.get(path.value);
        return { title: entry?.label || "", sub: entry?.description || "" };
      });
      /* 菜单已对普通用户隐藏管理台,但手打 #/admin 也得挡住,
         否则页面会连打一串 403 只显示「加载失败」。角色未知时先不判。 */
      const denied = computed(() => isOps.value ? !opsPage.value :
        (path.value === "admin" && !canManage.value) || (path.value === "share" && !me.value?.share_enabled));

      /* 顶栏那几个 tag 要 /me + /billing,登录后拉一次;401 由 api() 兜。 */
      let identityLoad = 0, announcementLoad = 0, siteLoad = 0;
      let loadingIdentity = false, refreshQueued = false;
      const checkingIdentity = ref(true);
      const loadMe = () => {
        const current = ++identityLoad;
        refreshQueued = false;
        if (!token()) { me.value = null; bill.value = null; checkingIdentity.value = false; return; }
        if (!me.value) checkingIdentity.value = true;
        loadingIdentity = true;
        const options = { timeout: 20000, timeoutMessage: "账户资料加载超时" };
        const identity = api("GET", "/me", undefined, options).then((r) => {
          if (token() && current === identityLoad && ownsIdentity()) {
            me.value = r;
            if (path.value === "share" && !r.share_enabled) guard();
          }
        }).catch(() => { if (current === identityLoad) me.value = null; })
          .finally(() => { if (current === identityLoad) checkingIdentity.value = false; });
        const billing = api("GET", "/billing", undefined, options).then(r => {
          if (token() && current === identityLoad && ownsIdentity()) bill.value = r;
        }).catch(() => {});
        Promise.all([identity, billing]).finally(() => {
          if (current !== identityLoad) return;
          loadingIdentity = false;
          if (refreshQueued && checkSession() && token()) loadMe();
        });
      };
      /* 公告与 me 分开拉:铃铛面板每次打开都重取一次,而 /me 不必跟着重取。
         unread 由后端算(它才知道 read_at),前端不再自己判。 */
      const loadAnn = () => {
        const current = ++announcementLoad;
        if (!token()) { anns.value = []; annUnread.value = 0; return; }
        api("GET", "/announcements").then((r) => {
          if (!token() || current !== announcementLoad || !ownsIdentity() || window.BitSite.features.announcements === false) return;
          anns.value = r.announcements || [];
          annUnread.value = r.unread || 0;
          /* popup 模式的未读公告登录后弹一次。本会话内弹过的记在 shown 里,
             不重复入队 —— 面板每次打开都会重取公告,否则同一条会反复弹。 */
          (anns.value || []).forEach((a) => {
            if (a.notify_mode === "popup" && a.unread && !shown.has(a.id)) {
              shown.add(a.id);
              popQueue.value.push(a);
            }
          });
          if (!popup.value && popQueue.value.length)
            popup.value = popQueue.value.shift();
        }).catch(() => {});
      };
      /* ids=null 表示全部已读。标完重取,让 unread 与红点由后端口径决定。 */
      const markRead = (ids) => {
        if (!token()) return;
        api("POST", "/announcements/read", { ids: ids })
          .then(loadAnn).catch(() => {});
      };
      const closePopup = () => {
        const cur = popup.value;
        popup.value = null;
        if (cur) markRead([cur.id]);
        /* 队列里还有就接着弹,但等当前这个 modal 收完动画,避免两个叠在一起。 */
        if (popQueue.value.length)
          setTimeout(() => { popup.value = popQueue.value.shift(); }, 320);
      };
      /* 资料页改了昵称或头像要立刻反映到顶栏。用事件而不是让资料页直接改
         App 的 me:资料页是路由组件,拿不到外壳的 ref,走事件两边解耦。 */
      const refreshIdentity = () => { if (checkSession()) loadMe(); };
      const focusIdentity = () => {
        if (!checkSession() || !authed.value || isAuth.value) return;
        if (loadingIdentity) refreshQueued = true;
        else if (!checkingIdentity.value) loadMe();
      };
      window.addEventListener("bitapi:me-changed", refreshIdentity);
      window.addEventListener("focus", focusIdentity);
      /* 签到会同时改顶栏余额和网关可用余额,概览页发事件让外壳立刻重取。 */
      window.addEventListener("bitapi:balance-changed", refreshIdentity);
      /* 管理台增删公告后顶栏铃铛要跟着变,同一套事件机制。 */
      window.addEventListener("bitapi:announcements-changed", loadAnn);
      const loadingSite = ref(true);
      const refreshSite = async () => {
        const current = ++siteLoad;
        try {
          const data = await api("GET", "/site");
          if (current !== siteLoad) return;
          const old = window.BitSite.features.announcements;
          Object.assign(window.BitSite, data);
          document.title = data.name + " · 控制台";
          if (data.features.announcements === false) {
            announcementLoad++;
            anns.value = []; popup.value = null; popQueue.value = []; annUnread.value = 0;
          } else if (old === false) loadAnn();
          guard();
        } catch {
          // 站点资料不可用时保留最近一次已加载的品牌和菜单。
        } finally {
          if (current === siteLoad) loadingSite.value = false;
        }
      };
      window.addEventListener("bitapi:site-changed", refreshSite);
      window.addEventListener("focus", refreshSite);

      watchEffect(() => {
        localStorage.setItem("bitapi_sider", collapsed.value ? "1" : "0");
      });

      /* 未登录只留 OPEN 里那几页:其余点进去都会被守卫弹回登录,
         摆在菜单里等于给一排死链。 */
      const consolePages = computed(() => NAV.filter(({key}) =>
        (authed.value || OPEN[key]) && allowed(key, authed.value)
        && (key !== "share" || me.value?.share_enabled)));
      const workspacePages = computed(() => {
        if (!isAdmin.value && !isOps.value) return consolePages.value;
        const pages = [], tools = staffPages.value;
        if (canManage.value) pages.push({...P.ADMIN_NAV.find(n=>n.key==="stats"),key:"admin?tab=stats"});
        if (tools.length) {
          const primary = primaryTools.value;
          for (const tool of primary) pages.push({...tool, group:"平台管理", folder:"team"});
          for (const tool of tools) {
            if (primary.includes(tool) || tool.tab === "terms") continue;
            pages.push({...tool, group:"平台管理", folder:null});
          }
        }
        if (canManage.value) {
          for (const page of P.ADMIN_NAV) {
            if(!page.parent && !["stats","settings","governance"].includes(page.key)) pages.push({...page, key:"admin?tab="+page.key});
          }
          for (const item of P.SETTINGS_NAV) pages.push({...item,group:"站点运营",folder:"config",key:item.target});
        }
        const terms = tools.find(tool => tool.tab==="terms");
        if (terms) pages.push({...terms, group:"站点运营", folder:"site"});
        return pages;
      });
      const topOptions = computed(() => {
        if (!authed.value) return [];
        const order = isAdmin.value || isOps.value ? adminTop : personalTop;
        const visible = new Map(workspacePages.value.map(n => [n.key, n]));
        return order.map(key => visible.get(key)).filter(Boolean);
      });
      const navOptions = computed(() => sidebarOptions(workspacePages.value.filter(n=>!topOptions.value.includes(n))));
      const topBar = ref(null);
      const revealCurrent = () => {
        const strip = topBar.value?.querySelector(".console-primary-nav");
        const selected = strip?.querySelector('[aria-current="page"]');
        if (!selected || strip.scrollWidth <= strip.clientWidth) return;
        const outer = strip.getBoundingClientRect(), item = selected.getBoundingClientRect();
        if (item.left < outer.left || item.right > outer.right)
          strip.scrollLeft += item.left - outer.left - (outer.width - item.width) / 2;
      };
      watch([activeNav, topOptions], revealCurrent, {flush:"post"});
      watch(topBar, (bar, _, cleanup) => {
        if (!bar) return;
        const main = bar.closest(".console-main");
        const resize = new ResizeObserver(() => {
          main.style.setProperty("--console-top-height", bar.offsetHeight + "px");
          revealCurrent();
        });
        resize.observe(bar);
        cleanup(() => resize.disconnect());
      }, {flush:"post"});
      const finder = ref(false);
      const finderPages = computed(() => {
        if (!finder.value) return [];
        const personal = consolePages.value.map(n => ({ ...n, group: "控制台 · " + n.group }));
        const management = canManage.value ? [
          ...P.ADMIN_NAV.map(n => ({ ...n, key: "admin?tab=" + n.key, group: "管理后台 · " + n.group })),
          ...P.SETTINGS_NAV.map(n => ({ ...n, key: n.target, group: "后台设置 · " + n.group })),
        ] : [];
        const team = staffPages.value;
        // 同名页面优先当前工作区，例如个人邀请链接与全站返利设置。
        const pages = isOps.value ? [...team, ...management, ...personal]
          : isAdmin.value ? [...management, ...team, ...personal] : [...personal, ...management, ...team];
        return pages.map(({key, label, icon, group, description}) => ({
          key, label, icon, group, search: [label, group, description, key].join(" ").toLowerCase(),
        }));
      });
      const nav = v => { drawer.value = false; finder.value = false; location.hash = "#/" + v; };
      const openFinder = () => { finder.value = true; };
      const onShortcut = (e) => {
        if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k" && !isAuth.value) {
          e.preventDefault(); openFinder();
        }
      };
      window.addEventListener("keydown", onShortcut);
      onUnmounted(() => {
        identityLoad++;
        announcementLoad++;
        window.removeEventListener("keydown", onShortcut);
        window.removeEventListener("hashchange", guard);
        window.removeEventListener("bitapi:me-changed", refreshIdentity);
        window.removeEventListener("focus", focusIdentity);
        window.removeEventListener("bitapi:balance-changed", refreshIdentity);
        window.removeEventListener("bitapi:announcements-changed", loadAnn);
        window.removeEventListener("bitapi:site-changed", refreshSite);
        window.removeEventListener("focus", refreshSite);
      });

      const resetSession = () => {
        P.resetSessionUI();
        identityLoad++;
        loadingIdentity = false;
        refreshQueued = false;
        checkingIdentity.value = !!token();
        announcementLoad++;
        me.value = null;
        bill.value = null;
        anns.value = [];
        annUnread.value = 0;
        popQueue.value = [];
        popup.value = null;
        shown.clear();
        finder.value = false;
      };
      // 外壳先于站点资料和懒加载页面监听换号，子页面操作前也核对这一份身份。
      function syncIdentity() {
        if (ownsIdentity()) return true;
        ownsIdentity = P.captureSession();
        resetSession();
        sessionVersion.value++;
        return false;
      }
      function checkSession() {
        const same = syncIdentity();
        if (!same && authed.value !== !!token()) guard();
        return same;
      }
      Vue.provide("portalSession", { version: sessionVersion, check: checkSession });
      const events = [[window, "pageshow"], [document, "visibilitychange"], [window.cookieStore, "change"]];
      for (const [target, event] of events) target?.addEventListener(event, checkSession);
      onUnmounted(() => {
        for (const [target, event] of events) target?.removeEventListener(event, checkSession);
      });
      const logout = () => {
        clearToken();
        resetSession();
        location.hash = "#/login";
        msg.success("已退出登录");
      };

      /* 顶栏账号菜单:头像 + 昵称(缺省回落邮箱前缀)+ 下拉。原先把邮箱、角色、
         分组、策略四个 tag 平铺在标题右侧,邮箱一长就把主题开关挤到换行;
         身份信息收进下拉后顶栏只留「余额 + 主题 + 账号」三件。 */
      const shortName = computed(() => {
        const m = me.value || {};
        if (m.display_name) return m.display_name;
        const em = m.email || "";
        return em ? em.split("@")[0] : "未登录";
      });
      const initial = computed(() => (shortName.value[0] || "?").toUpperCase());
      const avatar = computed(() => (me.value && me.value.avatar) || "");
      const roleText = computed(() => (me.value && me.value.role === "admin"
        ? "管理员" : staffPages.value.length ? "平台团队成员" : "普通用户"));
      /* 余额胶囊只要 /billing 回来了就挂 —— 余额与计费策略无关,免费组也能有余额。
         额度胶囊自己判断该不该出现(见 QuotaMini 的 show)。 */
      const showBalance = computed(() => !!bill.value);

      const userMenu = computed(() => {
        const items = [
          { key: "head", type: "render", render: () => h("div", { style: {
            padding: "11px 14px 9px", minWidth: "204px" } }, [
            h("div", { style: { fontSize: "13.5px", fontWeight: 650 } },
              shortName.value),
            h("div", { style: { fontSize: "11.5px", opacity: 0.55,
              marginTop: "2px" } }, (me.value && me.value.email) || ""),            h(naive.NSpace, { size: 5, style: { marginTop: "8px" } }, () => [
              me.value && me.value.role === "admin"
                ? tag("warning", "管理员") : tag("default", roleText.value),
              bill.value && bill.value.group
                ? tag("info", bill.value.group) : null,
              bill.value
                ? tag("success", POLICY[bill.value.policy] || bill.value.policy)
                : null,
            ].filter(Boolean)),
          ]) },
          { key: "d1", type: "divider" },
          { key: "profile", label: "个人资料",
            icon: () => ic("user", 16, undefined, 1.8) },
          { key: "keys", label: "API 密钥",
            icon: () => ic("key", 16, undefined, 1.8) },
        ];
        if (me.value && me.value.role === "admin")
          items.push({ key: "admin", label: "管理控制台",
            icon: () => ic("gear", 16, undefined, 1.8) });
        items.push({ key: "d2", type: "divider" });
        items.push({ key: "logout",
          label: () => h("span", { style: { color: "#b91c1c" } }, "退出登录"),
          icon: () => ic("logout", 16, "#b91c1c", 1.8) });
        return items;
      });
      const onUserMenu = (key) => {
        if (key === "logout") return logout();
        location.hash = "#/" + key;
      };

      refreshSite();
      guard();
      // 登录跳转也会改变 path，只走一次刷新。切回资金相关页面时仍重取最新读数。
      watch([path, authed, isAuth, sessionVersion], ([view, loggedIn, authPage, version], [, wasLoggedIn, wasAuthPage, prior]) => {
        if (!loggedIn) {
          if (wasLoggedIn) resetSession();
          return;
        }
        if (authPage || !token()) return;
        const entering = !wasLoggedIn || wasAuthPage || version !== prior;
        if (entering || ["dashboard", "wallet", "admin", "ops"].includes(view)) loadMe();
        if (entering) loadAnn();
      }, { immediate: true });

      return { route, path, isAuth, page, pageKey, meta, me, bill, anns, annUnread,
        popup, collapsed, dark, authed, narrow, drawer, setSider, viewport, staffPages,
        theme, themeOverrides, navOptions, topOptions, compactTop, topBar, logout, POLICY, denied, loadAnn,
        markRead, closePopup, canManage, checkingIdentity, loadingSite, isOps, isAdmin, adminTab, activeNav, pageProps, authDestination,
        finder, finderPages, openFinder,
        shortName, initial, avatar, roleText, showBalance, userMenu, onUserMenu,
        fmt: P.fmt, ic: ic,
        zhCN: naive.zhCN, dateZhCN: naive.dateZhCN,
        /* 窄屏点导航后要把抽屉收掉,否则它盖着刚跳过去的页面。 */
        nav: nav };
    },
    template: `
<n-config-provider :theme="theme" :theme-overrides="themeOverrides"
  :locale="zhCN" :date-locale="dateZhCN">
<n-global-style/>
<AuthFrame v-if="isAuth">
  <!-- key 按路径:forgot → reset 是同一个组件换 mode,不重建的话表单里的
       邮箱框和上一步的报错会原地留下来。 -->
  <Recover v-if="path === 'forgot' || path === 'reset'" :key="path" :mode="path"
    :token="route.query.get('token') || ''"/>
  <Auth v-else :key="path" :mode="path" :ref0="route.query.get('ref') || ''" :next="authDestination(route.query.get('next'), route.query)"/>
</AuthFrame>
<n-layout v-else class="console-shell" has-sider position="absolute">
  <!-- 桌面保留折叠图标栏；手机以独立抽屉呈现同一套导航。 -->
  <n-layout-sider v-if="!narrow" id="console-desktop-nav" class="console-sider" bordered collapse-mode="width"
    :collapsed-width="72" :width="272" :collapsed="collapsed"
    :native-scrollbar="false"
    @collapse="setSider(true)" @expand="setSider(false)">
    <ConsoleSidebar :options="navOptions" :active="activeNav" :collapsed="collapsed"
      :admin="isAdmin || isOps" :can-manage="canManage" :staff="!!staffPages.length" @expand="setSider(false)" @nav="nav"/>
  </n-layout-sider>
  <div v-if="!narrow" class="console-fold-anchor">
    <button class="console-fold" type="button" aria-controls="console-desktop-nav"
      :aria-label="collapsed?'展开导航':'收起导航'" :title="collapsed?'展开导航':'收起导航'"
      :aria-expanded="!collapsed" @click="setSider(!collapsed)">
      <span><Ic name="chevronRight" :size="14"/></span>
    </button>
  </div>
  <!-- 抽屉负责焦点约束、Esc/遮罩关闭与关闭后归还焦点。 -->
  <n-drawer v-if="narrow" v-model:show="drawer" placement="left" width="min(312px, 92vw)">
    <n-drawer-content title="导航" closable body-content-style="padding:0">
      <ConsoleSidebar :options="navOptions" :active="activeNav" :collapsed="false"
        :admin="isAdmin || isOps" :can-manage="canManage" :staff="!!staffPages.length" @nav="nav"/>
    </n-drawer-content>
  </n-drawer>

  <n-layout-content ref="viewport" class="console-main" :native-scrollbar="false">
    <header ref="topBar" class="console-topbar" :class="{'has-primary':topOptions.length}">
      <div class="headleft">
        <n-button v-if="narrow" class="hamb" quaternary circle size="small"
          aria-label="打开导航" @click="setSider(false)">
          <Ic name="menu" :size="19"/>
        </n-button>
        <div class="console-breadcrumb" aria-label="当前位置">
          <span>{{ isAdmin || (isOps && canManage) ? '管理后台' : isOps ? '团队协作' : '控制台' }}</span><Ic name="chevronRight" :size="13"/>
          <strong>{{ meta.title }}</strong>
        </div>
      </div>
      <nav v-if="topOptions.length" class="console-primary-nav" :aria-label="isAdmin || isOps ? '后台常用功能' : '控制台常用功能'">
        <a v-for="item in topOptions" :key="item.key" :href="'#/'+item.key"
          :aria-label="item.label" :aria-current="activeNav===item.key?'page':null">
          <span>{{item.label}}</span><span>{{compactTop[item.key] || item.label}}</span>
        </a>
      </nav>
      <n-space class="headright" align="center" :size="10">
        <button class="console-search-trigger" type="button" aria-label="搜索页面" @click="openFinder">
          <Ic name="search" :size="17"/><span>搜索功能</span><kbd>Ctrl K</kbd>
        </button>
        <!-- 公共页未登录时提供登录和注册入口。 -->
        <Bell v-if="authed && $site.features.announcements!==false" :items="anns" :unread="annUnread"
          @refresh="loadAnn" @read="markRead"/>
        <n-tooltip placement="bottom">
          <template #trigger>
            <n-button quaternary circle size="small" @click="dark = !dark"
              :aria-label="dark ? '切到亮色' : '切到暗色'">
              <Ic :name="dark ? 'sun' : 'moon'" :size="17"/>
            </n-button>
          </template>
          {{ dark ? '切到亮色主题' : '切到暗色主题' }}
        </n-tooltip>
        <QuotaMini v-if="bill" :bill="bill" @nav="nav"/>
        <Balance v-if="showBalance" :bill="bill" @nav="nav"/>
        <n-dropdown v-if="authed" trigger="click" :options="userMenu"
          placement="bottom-end" @select="onUserMenu">
          <button type="button" class="usertrig" aria-label="账户菜单">
            <Avatar :src="avatar" :text="initial" :size="32"/>
            <div v-if="me" class="uinfo">
              <div class="uname">{{ shortName }}</div>
              <div class="urole">{{ roleText }}</div>
            </div>
            <Ic name="chevronDown" :size="14"/>
          </button>
        </n-dropdown>
        <n-space v-else :size="7" align="center">
          <n-button size="small" quaternary @click="nav('login')">登录</n-button>
          <n-button size="small" type="primary" @click="nav('register')">
            注册</n-button>
        </n-space>
      </n-space>
    </header>
    <main class="console-content" :data-page="isAdmin ? adminTab : path">
      <div v-if="!isAdmin && !['dashboard','playground','plaza','leaderboard','media','orgs'].includes(path)" class="console-page-heading">
        <h1><PageTitle :text="meta.title" :key="path + (pageProps.tab || '')"/></h1>
      </div>
    <n-spin v-if="loadingSite || ((isOps || path === 'admin' || path === 'share') && !me && authed && checkingIdentity)"/>
    <n-result v-else-if="denied" status="403" title="没有权限"
      description="当前账号没有此页面的权限。">
      <template #footer><n-button @click="nav('dashboard')">返回概览
      </n-button></template>
    </n-result>
    <div v-else class="console-route-frame" :key="path">
      <component :is="page" v-bind="pageProps" :key="pageKey"/>
    </div>
    </main>
  </n-layout-content>
  <QuickFinder v-model:show="finder" :pages="finderPages" :can-manage="canManage" @nav="nav"/>
  <AnnPopup v-if="popup" :item="popup" @close="closePopup"/>
</n-layout>
</n-config-provider>`,
  };

  const app = createApp(location.pathname === "/setup" ? SetupWizard : App);
  app.config.globalProperties.$site = window.BitSite;
  app.use(naive).use(P.UI).component("MetricValue", P.MetricValue)
    // 收银台由钱包、订单通过 ref 调用。Vue 异步组件会将 ref 交给实际收银台。
    .component("Checkout", Vue.defineAsyncComponent(() => loadModule("pages").then(() => window.BitCommerce.Checkout)))
    .component("ReferralPanel", commerce("ReferralPanel"))
    .component("PageTitle", P.PageTitle).mount("#app");

})();
