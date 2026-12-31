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
  const resources = screen("resources", () => window.BitPortalResources?.Page);
  const admin = screen("admin", () => window.BitPortalAdmin?.Admin);
  const ops = screen("admin", () => window.BitOps?.Ops);

  /* 入口、菜单、分组、标题与登录回跳参数由同一条定义生成。
     fields 为空数组时允许回到页面，null 表示只走默认首页。 */
  const routeEntry = (key, group, label, icon, description, component, fields = []) =>
    ({ key, group, label, icon, description, component, fields });
  const NAV = [
    routeEntry("dashboard", "工作空间", "概览", "overview", "余额、请求量与今日消费一眼看全", userScreen("Dashboard"), null),
    routeEntry("keys", "工作空间", "API 密钥", "key", "管理应用凭据、访问范围与消费限额", userScreen("Keys"), ["model"]),
    routeEntry("usage", "工作空间", "调用日志", "history", "按请求 ID 查询使用记录，核对用量与费用", userScreen("Usage"), ["request_id", "range"]),

    routeEntry("plaza", "模型与渠道", "模型广场", "cube", "搜索线路、分组或模型，比较不同计费方式的价格", userScreen("Plaza"), null),
    routeEntry("status", "模型与渠道", "渠道状态", "pulse", "查看渠道可用率、对话延迟和最近的检测记录", userScreen("ChannelStatus")),

    routeEntry("recharge", "费用与套餐", "充值", "coins", "选择金额和支付方式，为账户充值", commerce("Recharge")),
    routeEntry("redeem", "费用与套餐", "兑换", "ticket", "使用兑换码并查看兑换记录", userScreen("Redeem")),
    routeEntry("orders", "费用与套餐", "订单管理", "list", "查看充值、赠送和订阅订单，核对入账进度", commerce("Orders"), ["tab", "query"]),
    routeEntry("subscriptions", "费用与套餐", "订阅套餐", "subscription", "选购模型套餐，管理密钥绑定、额度和续费授权", commerce("Subscriptions"), ["history"]),
    routeEntry("invoice", "费用与套餐", "申请开票", "invoice", "申请发票，查看开票进度和历史记录",
      screen("pages", () => window.BitService?.Center), ["id", "create", "order_no", "q", "title", "status", "unread", "offset", "history"]),
    routeEntry("invite", "费用与套餐", "邀请返利", "gift", "分享邀请链接，查看奖励到账和邀请记录", userScreen("Invite")),

    routeEntry("playground", "开发与集成", "在线体验", "chat", "选择模型开始对话，调用按当前计费方式结算", userScreen("Playground"), ["model", "api_key_id"]),
    routeEntry("media", "开发与集成", "生图游乐场", "image", "多媒体生成，选择图片、视频或语音模型，生成结果并核对调用记录", userScreen("Media"), ["kind", "model"]),
    routeEntry("leaderboard", "开发与集成", "用量排行", "bars", "查看 Token 消耗榜与自己的位置", userScreen("Leaderboard")),
    routeEntry("orgs", "开发与集成", "团队", "users", "管理团队成员、邀请、密钥、额度和成员套餐",
      screen("pages", () => window.BitTeams?.Center), ["team", "invite"]),
    routeEntry("share", "开发与集成", "共享 Key", "share", "向已有渠道添加 Key，或用自己的端点创建共享渠道", userScreen("Share")),

    routeEntry("profile", "账户", "个人资料", "user", "昵称头像、登录绑定与密码", userScreen("Profile"), ["files"]),
    routeEntry("activity", "账户", "操作日志", "doc", "查看本人登录、账户和密钥等操作记录", userScreen("Activity")),
    routeEntry("support", "账户", "工单与售后", "headset", "提交问题、申请退款，跟踪每次处理结果",
      screen("pages", () => window.BitService?.Center), ["id", "kind", "create", "request_id", "order_no", "q", "title", "status", "unread", "offset"]),
  ];
  const pagesByKey = new Map(NAV.map(n => [n.key, n]));
  const destinations = new Map(NAV.filter(n => n.fields).map(n => [n.key, n.fields]));
  destinations.set("ops", ["tab", "model", "channel", "user_id", "request_id"]);
  destinations.set("admin", ["tab", "section", "user_id", "uid", "connect", "bind", "channel", "provider", "model", "group_id", "account_id"]);
  const logFilters = ["user_id", "request_id", "api_key_id", "model", "model_match", "channel", "hours", "latency",
    "account_id", "injected_account_id", "account_source", "group_id", "failover", "switched_from", "since", "until",
    "mode", "policy", "stream", "effort", "resolution", "min_cost", "max_cost", "min_tokens", "max_tokens",
    "slow_ms", "max_ms", "first_ms", "max_first_ms"];
  const logDestination = ["tab", "section", ...logFilters, "end_reason", "analysis_sort", "include_checkins"];

  function ledgerSubject(query) {
    const id = query.get("user_id");
    return P.isRecordId(id) && id !== "0";
  }
  function hasFundTarget(query) {
    return P.userIdValue(query.get("uid")) || query.get("request_id")?.trim() ||
      ["debt","missing"].includes(query.get("queue")) || ["pending","missing"].includes(query.get("view"));
  }
  function adminSection(query) {
    const key = query.get("tab");
    if (key === "ledger" && ledgerSubject(query)) return key;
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

  function managementKey(path, tab, query) {
    const section = query.get("section");
    if (path === "ops") return "ops?tab=" + tab;
    if (tab === "settings" || tab === "governance") {
      return (P.SETTINGS_NAV.find(n => n.tab === tab && n.key === section) ||
        P.SETTINGS_NAV.find(n => n.tab === tab)).target;
    }
    const source = query.get("source");
    const legacy = tab === "trade" && !section &&
      (source === "receipt" ? "unmatched" : source === "renewal" ? "subscriptions" : null);
    return P.adminPath(tab, section || legacy ? {section:section || legacy} : {});
  }

  function sectionTarget(target, filters) {
    const from = parseHash(location.hash), to = parseHash(target);
    const tab = to.query.get("tab");
    if (from.path !== "admin" || to.path !== "admin" || from.query.get("tab") !== tab) return target;
    // 同一查询对象随分区切换。状态、排序和分页由新视图决定。
    const fields = tab === "logs" ? logFilters : tab === "trade" ? ["uid","org_id"] : [];
    const source = filters || from.query;
    for (const name of fields) if (source.has(name)) to.query.set(name, source.get(name));
    return "admin?" + to.query;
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
    const tab = route.query.get("tab");
    const logs = route.path === "admin" && tab === "logs";
    let fields = logs ? logDestination : destinations.get(route.path);
    if (!fields) return "dashboard";
    if (route.path === "admin" && tab === "trade") fields = [...fields,"org_id","number","kind","subscription_id","source","status","trade_no","provider","since","until"];
    if (route.path === "admin" && tab === "catalog") fields = [...fields,"create","version"];
    if (route.path === "admin" && tab === "groups") fields = [...fields,"account","user","edit"];
    if (route.path === "admin" && tab === "users") fields = [...fields,"view"];
    if (route.path === "admin" && tab === "ledger") fields = [...fields,"entry_id","reason"];
    if (route.path === "ops" && ["desk","invoices"].includes(tab)) fields = [...fields,"kind","uid","org_id","id","create","order_no"];
    if (route.path === "ops" && tab === "funds") fields = [...fields,"uid","view","id","action"];
    if (route.path === "ops" && tab === "funds" && ["debt","missing"].includes(route.query.get("queue"))) fields = [...fields,"queue"];
    const params = new URLSearchParams();
    for (const name of fields) {
      const value = route.query.get(name);
      if (route.path === "ops" && tab === "desk" && name === "kind" && value === "sources") continue;
      if (route.path === "admin" && name === "version" && !P.userLookup("#" + value,{allowLarge:true})) continue;
      if (route.path === "admin" && ["account","user","edit"].includes(name)
          && !P.userLookup("#" + value)) continue;
      if (!logs && name === "account_id" && (route.query.get("tab") !== "pool" ||
          !route.query.get("channel") || P.userIdValue(value) == null)) continue;
      if (route.path === "admin" && tab === "ledger" && name === "user_id") {
        if (!ledgerSubject(route.query)) continue;
      } else if (logs && name === "user_id") {
        if (!P.isRecordId(value)) continue;
      } else if (route.path === "admin" && !(tab === "trade" && name === "uid") && (name === "user_id" || name === "uid")) {
        const tab = route.query.get("tab");
        if (!userDestinations.some(([page,, field, options]) =>
          page === tab && field === name && P.userLookup("#" + value, options))) continue;
      }
      // 账号条件由日志页一起校验。显式空注入编号或冲突条件在回跳时丢失会扩大查询范围。
      if (value || (logs && name === "injected_account_id" && value === "")) params.set(name, value);
    }
    return route.path + (params.size ? "?" + params : "");
  }
  function loginQuery(target, referral) {
    const route = parseHash(target);
    if (destinations.has(route.path)) route.query.set("next", route.path);
    if (referral) route.query.set("ref", referral);
    return route.query.size ? "?" + route.query : "";
  }

  // 动画期间使用可单独移动的三笔，结束后换回站点原有的图标。
  const PortalBrand = {
    props: { intro:Boolean, collapsed:Boolean },
    setup(props) {
      const playing = ref(false);
      watch(() => props.intro, intro => {
        playing.value = intro && !window.matchMedia("(prefers-reduced-motion: reduce)").matches;
      }, { immediate:true });
      watch(() => props.collapsed, () => { playing.value = false; });
      return { playing };
    },
    template: `
<div class="portal-brand" :class="{'brand-lockup':playing}">
  <img v-show="!playing" class="brandmark" src="/static/bit-api-icon-180.png" alt="">
  <svg v-if="playing" class="brandmark logo" viewBox="-4 -4 48 48" aria-hidden="true"
    @animationend.self="playing=false" @animationcancel.self="playing=false">
    <defs>
      <linearGradient id="brand-blue" x1="12" y1="8" x2="24" y2="37" gradientUnits="userSpaceOnUse">
        <stop stop-color="#6293ff"/>
        <stop offset=".55" stop-color="#315fff"/>
        <stop offset="1" stop-color="#173ee2"/>
      </linearGradient>
    </defs>
    <g transform="translate(7 0) skewX(-19)" fill="url(#brand-blue)">
      <rect x="5" y="10" width="8.5" height="26" rx="3.4"/>
      <rect x="16" y="3" width="8.5" height="26" rx="3.4"/>
      <rect x="27" y="10" width="8.5" height="26" rx="3.4"/>
    </g>
  </svg>
  <span v-if="!collapsed" :title="$site.name">{{ $site.name }}<slot/></span>
</div>`,
  };

  const AuthFrame = {
    components: { Ic:P.Ic, PortalBrand },
    props: { login:Boolean },
    setup() {
      const mark = ref(null), models = ref([]);
      let art;
      const mountArt = () => {
        art = window.BitAPIAuthArt?.(mark.value);
        if (art) models.value = art.models;
      };
      onMounted(() => {
        // 首次加载时图形脚本用 defer，后续进入账号页时已经可用。
        if (window.BitAPIAuthArt) mountArt();
        else document.addEventListener("DOMContentLoaded", mountArt, {once:true});
      });
      onUnmounted(() => {
        document.removeEventListener("DOMContentLoaded", mountArt);
        art?.destroy();
      });
      return { dark, mark, models };
    },
    template:`
<main class="authwrap">
  <aside class="auth-scene">
    <a class="authbrand" :href="$site.features.home===false ? undefined : '/'">
      <PortalBrand :intro="login"/>
    </a>
    <div class="auth-illustration">
      <div class="auth-particle-stage" aria-hidden="true"><canvas ref="mark"></canvas></div>
      <p class="auth-caption">一个 API，连接多种模型</p>
      <div class="auth-models" aria-hidden="true">
        <svg v-for="model in models" :key="model.label" viewBox="0 0 24 24" fill="currentColor">
          <path :d="model.d"/>
        </svg>
      </div>
    </div>
  </aside>
  <button type="button" class="auth-theme" @click="dark=!dark"
    :aria-label="dark?'切换为浅色模式':'切换为深色模式'" :title="dark?'浅色模式':'深色模式'">
    <Ic :name="dark?'sun':'moon'" :size="18"/>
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
          <small>密码只显示一次，请先保存再进入后台</small>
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
      <p class="auth-subtitle">先创建管理员账号，邮件服务可稍后配置</p>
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
        <small v-else-if="sent" role="status">短信已发送，{{sent}} 分钟内有效</small>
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
        if (reg.value) msg.success("注册成功，你的邀请码为 " + r.aff_code);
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
  <p class="auth-subtitle">输入身份验证器中 {{ f.email }} 对应的 6 位验证码</p>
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
  <h1>{{reg ? '创建账号' : '登录 ' + $site.name + ' 控制台'}}</h1>
  ${Ext.registrationIntro || ''}
  <form ${Ext.registrationIntro ? "v-else" : ""} class="auth-form" :class="{'is-register':reg}" novalidate @submit.prevent="submit">
    <div class="auth-field">
      <label for="auth-email">邮箱</label>
      <n-input v-model:value="f.email" placeholder="邮箱地址"
        :input-props="{id:'auth-email',type:'email',autocomplete:'username'}">
        <template #prefix><Ic name="mail" :size="18"/></template>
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
        <small v-if="mailSent" role="status">已发送至 {{mailSent.email}}，{{mailSent.minutes}} 分钟内有效</small>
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
        if (!props.token) return (err.value = "链接缺少重置令牌，请从邮件中重新打开");
        if (pw.value.length < 6) return (err.value = "新密码至少 6 位");
        if (pw.value !== pw2.value) return (err.value = "两次输入的密码不一致");
        busy.value = true;
        api("POST", "/password/reset", { token: props.token, new_password: pw.value })
          .then((r) => {
            /* 旧会话此刻已作废,本机若还挂着 token 也一起清掉再去登录 */
            clearToken();
            msg.success("密码已重置，请用新密码登录");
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
<p class="auth-subtitle" v-if="!isReset && !done">重置链接将发送至注册邮箱</p>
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
    <n-input v-model:value="email" placeholder="邮箱地址" :input-props="{id:'recover-email',type:'email',autocomplete:'username'}">
      <template #prefix><Ic name="mail" :size="18"/></template>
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
     点条目标这一条，点头部按钮标全部。本次打开期间出现过的未读版本保留高亮，
     关闭面板或切换版本时清除。 */
  const Bell = {
    props: ["items", "unread"],
    emits: ["refresh", "read"],
    components: { Ic: P.Ic },
    setup(props, ctx) {
      const show = ref(false);
      const fresh = ref({});
      const list = computed(() => props.items || []);
      const highlighted = a => a.unread || (Object.hasOwn(fresh.value, a.id) && fresh.value[a.id] === a.version);
      watch([show, list], ([open, items], [wasOpen]) => {
        const m = {};
        if (open) {
          if (!wasOpen) ctx.emit("refresh");
          for (const a of items) if (highlighted(a)) m[a.id] = a.version;
        }
        fresh.value = m;
      });
      const hit = (a) => { if (a.unread) ctx.emit("read", a); };
      return { show, highlighted, list, hit, ANN_LEVEL, relTime,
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
      <div v-for="a in list" :key="a.id + ':' + a.version" class="annitem"
        :class="{ annnew: highlighted(a) }" @click="hit(a)">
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
          {{ relTime(a.edited_at ?? (a.updated_at || a.created_at)) }}</n-text>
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
      const target = computed(() => P.balancePage());
      return { b, POLICY, fmt, target, go: () => ctx.emit("nav", target.value) };
    },
    template: `
<n-popover :trigger="target?'hover':'click'" placement="bottom-end" content-class="flushpop"
  :show-arrow="false">
  <template #trigger>
    <n-button class="console-balance-trigger" size="small" secondary round @click="target && go()"
      :aria-label="'可用余额 $' + fmt(b.available)">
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
    <n-button v-if="target" size="tiny" type="primary" block style="margin-top:11px"
      @click="go">{{target==='orders'?'查看订单':'去充值'}}</n-button>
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
<n-popover v-if="show" :trigger="$site.features.purchases===false?'click':'hover'" placement="bottom-end"
  content-class="flushpop" :show-arrow="false">
  <template #trigger>
    <n-button size="small" secondary round @click="$site.features.purchases!==false && go('subscriptions')">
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
    <n-button v-if="$site.features.purchases!==false" size="tiny" block style="margin-top:11px"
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
        {{ relTime(item.edited_at ?? (item.updated_at || item.created_at)) }}</n-text>
    </n-space>
    <div class="annbody" style="font-size:13px;opacity:.85">{{ item.body }}</div>
    <a v-if="item.link" class="console-text-link" :href="item.link" target="_blank" rel="noopener noreferrer">查看详情 ↗</a>
  </n-space>
  <template #footer><n-space justify="end">
    <n-button size="small" type="primary" @click="close">知道了</n-button>
  </n-space></template>
</n-modal>`,
  };

  // 只展示已授权的页面。无 tab 的旧链接按侧栏顺序进入首个可用工具。
  function sidebarOptions(pages) {
    const groups = new Map();
    for (const {key, label, group, groupIcon, icon} of pages) {
      if (!groups.has(group)) groups.set(group, {type:"group", key:group, label:group, groupIcon, children:[]});
      groups.get(group).children.push({key, label, icon:() => ic(icon, 18, undefined, 1.85)});
    }
    return [...groups.values()];
  }

  const ConsoleSidebar = {
    components: { Ic: P.Ic, PortalBrand },
    props: ["options", "active", "collapsed", "admin", "canManage", "staff"],
    emits: ["nav"],
    setup(props, {emit}) {
      const brandIntro = Vue.inject("takeSidebarIntro")();
      const navRoot = ref(null), copied = ref(false), copying = ref(false);
      let resetCopy = 0, disposed = false;
      const entries = computed(() => props.options.flatMap(group => group.children));
      const expanded = Vue.reactive({});
      const currentGroup = computed(() => props.options.find(g => g.children.some(i => i.key === props.active))?.key);
      const isOpen = key => expanded[key] ?? key === currentGroup.value;
      watch(() => props.active, () => {
        if (currentGroup.value) delete expanded[currentGroup.value];
      });
      const reveal = () => {
        const nav = navRoot.value, selected = nav?.querySelector(".console-nav-marker");
        if (!selected) return;
        const box = nav.getBoundingClientRect(), item = selected.getBoundingClientRect();
        if (item.bottom > box.bottom || item.top < box.top)
          nav.scrollTop += item.top - box.top - (box.height - item.height) / 2;
      };
      watch([() => props.active, () => props.collapsed, entries], () => nextTick(reveal), {immediate:true});
      const nodeProps = item => {
        const current = props.active === item.key;
        const attrs = {
          class: current ? "console-nav-marker" : undefined,
          "aria-label": item.label,
          "aria-current": current ? "page" : undefined,
        };
        if (!props.collapsed) return attrs;
        return {
          ...attrs,
          tabindex: 0,
          onKeydown(e) {
            if (!["Enter", " "].includes(e.key)) return;
            e.preventDefault();
            emit("nav", item.key);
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
      return { brandIntro, navRoot, entries, expanded, isOpen, nodeProps, copied, copying, copyEndpoint, host: computed(()=>P.ccServerAddress().replace(/^https?:\/\//,"")) };
    },
    template: `
<div class="console-sidebar" :class="{'is-collapsed': collapsed, 'management-sidebar':admin}">
  <a class="brand" :href="$site.features.home===false ? '#/dashboard' : '/'" :aria-label="$site.name+' 首页'">
    <PortalBrand :intro="brandIntro" :collapsed="collapsed">
      <small v-if="admin">{{canManage?'管理后台':'团队协作'}}</small>
    </PortalBrand>
  </a>
  <RubberSegment v-if="(canManage || staff) && !collapsed" class="console-workspace-switch" label="切换工作区">
    <button type="button" :aria-pressed="!admin" :class="{active:!admin}" @click="$emit('nav','dashboard')">控制台</button>
    <button type="button" :aria-pressed="admin" :class="{active:admin}" @click="$emit('nav',canManage?'admin':'ops')">{{canManage?'管理后台':'团队协作'}}</button>
  </RubberSegment>
  <nav ref="navRoot" class="console-navigation" aria-label="主导航">
    <n-menu v-if="collapsed" :value="active" :options="entries" collapsed
      :node-props="nodeProps" :collapsed-width="72" :collapsed-icon-size="18" @update:value="$emit('nav', $event)"/>
    <template v-else-if="admin">
      <section v-for="group in options" :key="group.key" class="management-group">
        <button type="button" class="management-toggle" :aria-expanded="isOpen(group.key)"
          @click="expanded[group.key] = !isOpen(group.key)">
          <Ic :name="group.groupIcon" :size="16"/>{{group.label}}<Ic name="chevronDown" :size="14"/>
        </button>
        <div v-if="isOpen(group.key)" class="management-items">
          <a v-for="item in group.children" :key="item.key" class="console-nav-row"
            :href="'#/'+item.key" v-bind="nodeProps(item)" @click.exact.prevent="$emit('nav',item.key)">{{item.label}}</a>
        </div>
      </section>
    </template>
    <template v-else>
      <section v-for="group in options" :key="group.key" class="console-nav-group">
        <h2 v-if="group.label">{{ group.label }}</h2>
        <button v-for="item in group.children" :key="item.key" type="button" class="console-nav-row"
          v-bind="nodeProps(item)" @click="$emit('nav', item.key)">
          <component :is="item.icon"/>{{ item.label }}
        </button>
      </section>
    </template>
  </nav>
  <div class="console-sidebar-foot">
    <a v-if="admin && !collapsed" class="management-return" href="#/dashboard" @click.exact.prevent="$emit('nav','dashboard')">
      <Ic name="grid" :size="16"/>返回控制台
    </a>
    <button v-if="collapsed && (canManage || staff)" type="button" class="console-rail-link"
      :aria-label="admin?'控制台':canManage?'管理后台':'团队协作'" @click="$emit('nav',admin?'dashboard':canManage?'admin':'ops')">
      <Ic :name="admin?'grid':canManage?'gear':'users'" :size="18"/>
    </button>
    <button v-if="!admin" type="button" class="console-endpoint-copy" :class="{'is-copied': copied}" @click="copyEndpoint"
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
    ["trade", "订单", "uid", { allowLarge:true }], ["codes", "兑换记录", "user_id"],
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
      const loadingSite = ref(true), siteReady = ref(false);
      const me = ref(null);
      const bill = ref(null);
      const anns = ref([]);
      const annUnread = ref(0);
      const popup = ref(null);
      const shown = new Map();   // 本会话每条公告实际弹过的最新版本
      let popupTimer = null, popupReady = false;
      let announcementReads = { pending: 0, needsRefresh: false };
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
      const logQuery = Vue.shallowRef(null);
      const privateFilters = new Map(), filtersExpired = ref(false);
      const privateLogFilters = () => privateFilters.get(history.state?.logFilterId);
      const missingFilters = r => r.path === "admin" && r.query.get("tab") === "logs" &&
        !!history.state?.logFilterId && !privateLogFilters();
      watch(sessionVersion, () => {
        privateFilters.clear(); logQuery.value = null;
        filtersExpired.value = missingFilters(route.value);
      }, {flush:"sync"});
      let ownsIdentity = P.captureSession();

      /* 守卫写成纯函数:hash 变化与首屏都走它,不留两条判定路径。
         重定向时同步把 route 设成目标,避免首帧先画错页再跳。
         authed 也在这里刷:token() 不是响应式的,而登录、退出、被 401 踢
         最后都会改 hash,统一在守卫里取一次就够,不必各处自己同步。 */
      const pageFeatures = {
        plaza:"plaza", status:"status", recharge:"recharge", redeem:"redeem", orders:"orders",
        subscriptions:"purchases", invoice:"invoices", invite:"invite", playground:"playground",
        media:"media", leaderboard:"leaderboard", orgs:"teams",
      };
      const allowed = (key, has) => {
        const flags = window.BitSite.features;
        if (key === "plaza" && !has) return flags.public_models !== false;
        if (key === "share") return has && (!me.value || me.value.share_enabled);
        const feature = pageFeatures[key];
        return !feature || flags[feature] !== false;
      };
      // 历史记录、已购权益和支付回跳不进入导航，也不能借此发起新申请。
      const canVisit = ({path,query}, has) => {
        if (allowed(path, has)) return true;
        if (!has || query.has("create")) return false;
        if (path === "invoice") return query.get("history") === "1" || !!P.userIdValue(query.get("id"));
        if (path === "subscriptions") return query.get("history") === "1";
        return path === "orders" && query.get("tab") === "all";
      };
      const guard = () => {
        syncIdentity();
        const r = parseHash(location.hash);
        filtersExpired.value = missingFilters(r);
        // 只保留带业务上下文的关联记录，旧目录书签回到相应业务入口。
        if (r.path === "admin" && r.query.get("tab") === "ledger" && !ledgerSubject(r.query)) {
          const target = r.query.get("reason") === "affiliate" ? "referrals" : "trade";
          r.query = new URLSearchParams({tab:target});
          history.replaceState(null, "", "#/admin?" + r.query);
        }
        if (r.path === "ops" && r.query.get("tab") === "funds" && !hasFundTarget(r.query)) {
          r.query = new URLSearchParams({tab:"finance"});
          history.replaceState(null, "", "#/ops?" + r.query);
        }
        if (r.path==="admin" && ["channels","pricing"].includes(r.query.get("tab"))) {
          const channels=r.query.get("tab")==="channels";
          r.query.set("tab",channels?"pool":"models");
          r.query.set("section",channels?"channels":"pricing");
          history.replaceState(null,"","#/admin?"+r.query);
        }
        if (r.path === "billing" || r.path === "subscriptions" && r.query.get("tab") === "billing") {
          r.path = "subscriptions";
          r.query = new URLSearchParams();
          history.replaceState(null, "", "#/subscriptions");
        } else if (r.path === "wallet") {
          // 钱包旧链接的目标取决于多个开关，首屏等配置就绪后再改写地址。
          if (!siteReady.value) return;
          const view = r.query.get("view"), query = r.query.get("query")?.trim();
          const usage = view === "holds" && query;
          r.path = usage ? "usage" : view === "redeem" && allowed("redeem", true) ? "redeem"
            : !view && allowed("recharge", true) ? "recharge" : allowed("orders", true) ? "orders" : "dashboard";
          r.query = new URLSearchParams(usage ? {request_id:query,range:"all"}
            : r.path === "orders" ? view === "orders" && query ? {query} : {tab:"all"} : {});
          history.replaceState(null, "", "#/" + r.path + (r.query.size ? "?" + r.query : ""));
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
        if (r.path === "support" && r.query.get("kind") === "invoice") {
          r.path = "invoice";
          r.query.delete("kind");
          history.replaceState(null, "", "#/invoice" + (r.query.size ? "?" + r.query : ""));
        }
        if (r.path === "ops" && r.query.get("tab") === "desk" && ["invoice","sources"].includes(r.query.get("kind"))) {
          if (r.query.get("kind") === "invoice") r.query.set("tab","invoices");
          r.query.delete("kind");
          history.replaceState(null, "", "#/ops?" + r.query);
        }
        // 兼容已发送的下载邮件，仅跳到个人资料的临时文件区。
        if (r.path === "data") {
          r.path = "profile";
          r.query = new URLSearchParams({files:"1"});
          history.replaceState(null, "", "#/profile?files=1");
        }
        if (r.path === "modelstatus") {
          r.path = "status";
          history.replaceState(null, "", "#/status");
        }
        const next = AUTHONLY[r.path] && r.query.get("next");
        const home = has
          ? next && canVisit({path:next,query:r.query}, true) ? authDestination(next, r.query) : "dashboard"
          : "login" + loginQuery(authDestination(r.path, r.query));
        /* register?ref=CODE 属于 AUTHONLY,未登录也要放行,邀请码不能被守卫吞掉。 */
        const bad = !r.path || !canVisit(r, has) ||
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
      const catalog = computed(() => path.value === "plaza" || path.value === "status");
      const viewport = ref(null);
      watch(() => [path.value,route.value.query.get("tab"),route.value.query.get("section"),route.value.query.get("team")].join("/"),
        () => nextTick(() => viewport.value?.scrollTo({top:0,left:0})));
      const isAuth = computed(() => !!AUTHONLY[path.value] || !!AUTHFLOW[path.value]);
      // 侧栏和手机抽屉可能反复挂载，只有离开控制台再进入才重新播放。
      let sidebarIntroPending = true;
      watch(isAuth, auth => { if (auth) sidebarIntroPending = true; });
      Vue.provide("takeSidebarIntro", () => {
        const play = sidebarIntroPending;
        sidebarIntroPending = false;
        return play;
      });
      const page = computed(() => {
        if (path.value === "admin") {
          if (adminTab.value === "resources") return resources;
          return adminTab.value === "pool" ? poolAdmin : admin;
        }
        if (!isOps.value) return pagesByKey.get(path.value)?.component;
        if (opsTab.value === "desk") return pagesByKey.get("support").component;
        if (opsTab.value === "invoices") return pagesByKey.get("invoice").component;
        return opsTab.value === "funds" ? funds : ops;
      });
      const canManage = computed(() => !!me.value && me.value.role === "admin");
      const adminTab = computed(() => adminSection(route.value.query));
      const isAdmin = computed(() => path.value === "admin" && canManage.value);
      const isOps = computed(() => path.value === "ops");
      const permissions = computed(() => me.value?.staff_permissions || []);
      const staffPages = computed(() => {
        const has = key => permissions.value.includes(key);
        const aftercare = has("desk") && has("care") && has("amounts");
        return P.OPS_NAV.filter(({tab}) => {
          if (tab === "invoices") return aftercare;
          if (tab === "desk") return aftercare || (has("desk") && has("tickets"));
          return has(tab) && (tab !== "finance" || has("amounts"));
        });
      });
      const opsTab = computed(() => route.value.query.get("tab") || "");
      const management = computed(() => P.managementWorkspaces(canManage.value, staffPages.value));
      const canViewOps = computed(() => opsTab.value === "funds"
        ? permissions.value.includes("funds") && staffPages.value.some(n => n.tab === "finance") && !!hasFundTarget(route.value.query)
        : staffPages.value.some(n => n.tab === opsTab.value));
      watch(() => isOps.value && !opsTab.value && management.value.flatMap(p => p.sections)
        .find(s => s.key.startsWith("ops?")), first => {
        if (!first) return;
        const query = new URLSearchParams(route.value.query);
        for (const [key,value] of parseHash(first.key).query) if (!query.get(key)) query.set(key,value);
        history.replaceState(history.state, "", "#/ops?" + query);
        route.value = {path:"ops", query};
      }, {immediate:true});
      const activeSection = computed(() => {
        if (!isAdmin.value && !isOps.value) return;
        const tab = isOps.value ? opsTab.value : adminTab.value;
        const key = managementKey(path.value, tab, route.value.query);
        return management.value.some(page => page.sections.some(s => s.key === key))
          ? key : path.value + "?tab=" + tab;
      });
      const workspace = computed(() => {
        const key = activeSection.value;
        if (key === "admin?tab=ledger" || (key === "ops?tab=funds" && canViewOps.value)) {
          const label = key === "admin?tab=ledger" ? "关联流水 · #" + route.value.query.get("user_id") : "关联资金记录";
          return {key, label, group:"交易与财务", sections:[{key,label}]};
        }
        return management.value.find(page => page.sections.some(s => s.key === key));
      });
      const activeNav = computed(() => workspace.value?.key || path.value);
      const sectionsOpen = ref(false), sectionButton = ref(null);
      function closeSections() {
        const returnFocus = narrow.value && document.activeElement?.closest?.("#management-tabs");
        sectionsOpen.value = false;
        if (returnFocus) nextTick(() => sectionButton.value?.focus());
      }
      watch([activeSection, narrow], closeSections);
      // 历史条目只持有本页的索引。翻页、重查原地更新，离开后仍可回查。
      function privateLogState(query, id) {
        const local = new URLSearchParams();
        for (const key of ["email","client_ip","keyword"]) if (query.get(key)) local.set(key, query.get(key));
        if (!local.size) {
          if (id) privateFilters.delete(id);
          return {};
        }
        const logFilterId = id || crypto.getRandomValues(new Uint32Array(4)).join("-");
        privateFilters.set(logFilterId,local);
        return {logFilterId};
      }
      function saveLogPosition(filters, {limit,offset}, sort) {
        const query = new URLSearchParams();
        const section = route.value.query.get("section");
        if (section) query.set("section",section);
        for (const key of logDestination) if (filters.has(key)) query.set(key,filters.get(key));
        if (sort) query.set("analysis_sort",sort);
        const logPosition = {query:query.toString(), page:1+offset/limit, size:limit};
        const {logFilterId,...state} = history.state || {};
        history.replaceState({...state, ...privateLogState(filters,logFilterId), logPosition},"",location.hash);
      }
      function openLogSection(target, filters, drill = true) {
        if (!checkSession() || !isAdmin.value || adminTab.value !== "logs" || filtersExpired.value) return;
        // 后退后首个请求尚未返回，也要沿用历史条目的完整条件。
        const query = filters || new URLSearchParams(history.state?.logPosition?.query ?? route.value.query);
        if (!filters) privateLogFilters()?.forEach((v,k)=>query.set(k,v));
        const dest = parseHash(sectionTarget(target, query));
        if (drill && query.has("end_reason")) dest.query.set("end_reason", query.get("end_reason"));
        const url = "#/admin?" + dest.query;
        const state = privateLogState(query);
        if (state.logFilterId) {
          history.pushState(state,"",url);
          guard();
        } else location.hash = url;
      }
      function switchSection(key) {
        closeSections();
        if (key === activeSection.value) return;
        if (isAdmin.value && adminTab.value === "logs") openLogSection(key,logQuery.value,false);
        else nav(sectionTarget(key));
      }
      function resetLogScope() {
        // A keyword-only query can already have the unfiltered URL. In that
        // case assigning the hash again would never wake the route guard.
        history.replaceState(null, "", "#/admin?tab=logs");
        guard();
      }
      Vue.provide("logQuery",logQuery);
      Vue.provide("saveLogPosition",saveLogPosition);
      Vue.provide("openLogSection",openLogSection);
      Vue.provide("privateLogFilters",privateLogFilters);
      Vue.provide("managementHeader", true);
      const pageProps = computed(() => isOps.value ? { tab: opsTab.value, permissions: permissions.value,
          ...(["desk","invoices","funds"].includes(opsTab.value)?{manage:canManage.value}:{}),
          ...(opsTab.value==="invoices"?{invoice:true}:{}) }
        : ["recharge","redeem"].includes(path.value) ? { available: bill.value?.available }
        : path.value === "invoice" ? { invoice: true }
        : path.value === "plaza" ? { requestedView: route.value.query.get("view") }
        : path.value === "admin" ? { selectedTab: adminTab.value, requestedSection: route.value.query.get("section") } : {});
      const routeKey = computed(() => {
        const query = route.value.query;
        if (isOps.value) return query.toString() + "|" + permissions.value.join(",");
        if (isAdmin.value) return adminViewKey(query);
        if (["support","invoice"].includes(path.value)) return path.value + "|" + query.toString();
        return ["usage","subscriptions","keys","playground","media","orders","orgs","profile"].includes(path.value)
          ? query.toString() : path.value;
      });
      // 同一会话内沿用各路由的草稿复用规则。换号后销毁所有旧页面，包括已展开密钥的页面。
      const pageKey = computed(() => {
        // 保留同一历史链接时也要清除旧表单、报价和操作权限。
        const historyOnly = ["invoice","subscriptions","orders"].includes(path.value) && !allowed(path.value, authed.value);
        return sessionVersion.value + "|" + (historyOnly ? "history|" : "") + routeKey.value;
      });
      const meta = computed(() => {
        if (workspace.value) {
          const section = workspace.value.sections.find(n => n.key === activeSection.value);
          return {title:section.label, sub:section.description, group:workspace.value.group};
        }
        if (!allowed(path.value, authed.value)) {
          if (path.value === "invoice") return {title:"历史发票"};
          if (path.value === "subscriptions") return {title:"我的订阅"};
          if (path.value === "orders") return {title:"付款记录"};
        }
        const entry = pagesByKey.get(path.value);
        return { title: entry?.label || "", sub: entry?.description || "" };
      });
      /* 菜单已对普通用户隐藏管理台,但手打 #/admin 也得挡住,
         否则页面会连打一串 403 只显示「加载失败」。角色未知时先不判。 */
      const denied = computed(() => isOps.value ? !canViewOps.value :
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
      const resetAnnouncements = () => {
        announcementLoad++;
        clearTimeout(popupTimer);
        popupTimer = null;
        announcementReads = { pending: 0, needsRefresh: false };
        popupReady = false;
        anns.value = [];
        annUnread.value = 0;
        popup.value = null;
      };
      const nextPopup = () => {
        if (popup.value || popupTimer !== null || !popupReady || !ownsIdentity()) return;
        // 保留正在阅读的快照，待弹内容始终从最近一次刷新结果中选取。
        const next = anns.value.find(a =>
          a.notify_mode === "popup" && a.unread && (!shown.has(a.id) || shown.get(a.id) !== a.version));
        if (next) {
          shown.set(next.id, next.version);
          popup.value = next;
        }
      };
      const loadAnn = async () => {
        if (!token()) { resetAnnouncements(); return; }
        const current = ++announcementLoad;
        const options = { timeout: 20000, timeoutMessage: "公告列表加载超时", signal: P.sessionSignal(), reportBodyInterruptions: true };
        const active = () => current === announcementLoad && !options.signal.aborted && token()
          && ownsIdentity() && window.BitSite.features.announcements !== false;
        // 已读请求完成前发起的查询可以更新铃铛，但不能放行下一条弹窗。
        const canPopup = announcementReads.pending === 0;
        popupReady = false;
        for (let attempt = 0; attempt < 2; attempt++) {
          let r;
          try {
            r = await api("GET", "/announcements", undefined, options);
          } catch (error) {
            if (!active() || !P.isTransportError(error)) return;
            continue;
          }
          if (!active() || !Array.isArray(r?.announcements)) return;
          anns.value = r.announcements;
          annUnread.value = r.unread || 0;
          popupReady = canPopup && announcementReads.pending === 0;
          // 只有最新的写后查询真正生效，才能清除前面已读操作的刷新需求。
          if (popupReady) announcementReads.needsRefresh = false;
          nextPopup();
          return;
        }
      };
      /* 只有明确点击“全部已读”才不校验展示版本。旧版本未命中也要刷新。 */
      const markRead = async (item) => {
        if (!checkSession() || !token()) return;
        // 三个已读入口共用同一批写入。先作废旧查询，保留正在阅读的弹窗。
        const reads = announcementReads;
        reads.pending++;
        announcementLoad++;
        popupReady = false;
        const body = item === null ? { ids: null } : { ids: [item.id], version: item.version };
        const options = { timeout: 20000, timeoutMessage: "公告已读确认超时", signal: P.sessionSignal(), reportBodyInterruptions: true };
        try {
          await api("POST", "/announcements/read", body, options);
          reads.needsRefresh = true;
        } catch (error) {
          // 超时或断网时写入可能已提交，只查最新列表。明确失败的项由用户从铃铛重试。
          if (!options.signal.aborted && P.isTransportError(error)) reads.needsRefresh = true;
        } finally {
          reads.pending--;
          if (reads === announcementReads && !reads.pending && reads.needsRefresh && ownsIdentity()) {
            loadAnn();
          }
        }
      };
      const closePopup = () => {
        const cur = popup.value;
        if (!cur || !checkSession()) return;
        popup.value = null;
        // 动画与已读后的刷新均完成才接着弹。
        popupTimer = setTimeout(() => { popupTimer = null; nextPopup(); }, 320);
        markRead(cur);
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
      const refreshSite = async () => {
        const current = ++siteLoad;
        if (!siteReady.value) loadingSite.value = true;
        try {
          const data = await api("GET", "/site");
          if (current !== siteLoad) return;
          const old = window.BitSite.features.announcements;
          Object.assign(window.BitSite, data);
          document.title = data.name + " · 控制台";
          if (data.features.announcements === false) {
            resetAnnouncements();
          } else if (old === false) loadAnn();
          siteReady.value = true;
          guard();
        } catch {
          // 站点资料不可用时保留最近一次已加载的品牌和菜单。
        } finally {
          if (current === siteLoad) loadingSite.value = false;
        }
      };
      // 同一浏览器中，后台发布后同步更新打开的控制台。其他设备在重新聚焦时刷新。
      const publishSite = () => {
        refreshSite();
        localStorage.setItem("bitapi_site_changed", String(Date.now()));
      };
      const syncSite = event => { if (event.key === "bitapi_site_changed") refreshSite(); };
      window.addEventListener("bitapi:site-changed", publishSite);
      window.addEventListener("storage", syncSite);
      window.addEventListener("focus", refreshSite);

      watchEffect(() => {
        localStorage.setItem("bitapi_sider", collapsed.value ? "1" : "0");
      });

      /* 未登录只留 OPEN 里那几页:其余点进去都会被守卫弹回登录,
         摆在菜单里等于给一排死链。 */
      const consolePages = computed(() => !siteReady.value ? [] : NAV.filter(({key}) =>
        (authed.value || OPEN[key]) && allowed(key, authed.value)
        && (key !== "share" || me.value?.share_enabled)));
      const workspacePages = computed(() => isAdmin.value || isOps.value ? management.value : consolePages.value);
      const navOptions = computed(() => sidebarOptions(workspacePages.value));
      const topBar = ref(null);
      watch(topBar, (bar, _, cleanup) => {
        if (!bar) return;
        const main = bar.closest(".console-main");
        const resize = new ResizeObserver(() => {
          main.style.setProperty("--console-top-height", bar.offsetHeight + "px");
        });
        resize.observe(bar);
        cleanup(() => resize.disconnect());
      }, {flush:"post"});
      const finder = ref(false);
      const finderPages = computed(() => {
        if (!finder.value) return [];
        const personal = consolePages.value.map(n => ({ ...n, group: "控制台 · " + n.group }));
        const tools = management.value.flatMap(page => page.sections.map((item, i) => ({
          ...item, group:page.group + (page.label !== item.label ? " / " + page.label : ""),
          description:[item.alias,item.description,i === 0 ? page.label : ""].join(" "),
        })));
        const pages = isAdmin.value || isOps.value ? [...tools, ...personal] : [...personal, ...tools];
        return pages.map(({key, label, icon, group, description}) => ({
          key, label, icon, group, search: [label, group, description, key].join(" ").toLowerCase(),
        }));
      });
      const nav = v => {
        drawer.value = false; finder.value = false;
        const trade = v === "admin?tab=trade" || v === "admin?tab=trade&section=subscriptions";
        location.hash = "#/" + (trade ? sectionTarget(v) : v);
      };
      const openFinder = () => { finder.value = true; };
      const onShortcut = (e) => {
        if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k" && !isAuth.value) {
          e.preventDefault(); openFinder();
        }
      };
      window.addEventListener("keydown", onShortcut);
      onUnmounted(() => {
        identityLoad++;
        resetAnnouncements();
        window.removeEventListener("keydown", onShortcut);
        window.removeEventListener("hashchange", guard);
        window.removeEventListener("bitapi:me-changed", refreshIdentity);
        window.removeEventListener("focus", focusIdentity);
        window.removeEventListener("bitapi:balance-changed", refreshIdentity);
        window.removeEventListener("bitapi:announcements-changed", loadAnn);
        window.removeEventListener("bitapi:site-changed", publishSite);
        window.removeEventListener("storage", syncSite);
        window.removeEventListener("focus", refreshSite);
      });

      const resetSession = () => {
        P.resetSessionUI();
        identityLoad++;
        loadingIdentity = false;
        refreshQueued = false;
        checkingIdentity.value = !!token();
        me.value = null;
        bill.value = null;
        resetAnnouncements();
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
        if (entering || ["dashboard", "recharge", "redeem", "orders", "admin", "ops"].includes(view)) loadMe();
        if (entering) loadAnn();
      }, { immediate: true });

      return { route, path, catalog, isAuth, page, pageKey, meta, me, bill, anns, annUnread,
        popup, collapsed, dark, authed, narrow, drawer, setSider, viewport, staffPages,
        theme, themeOverrides, navOptions, topBar, logout, POLICY, denied, loadAnn,
        markRead, closePopup, canManage, checkingIdentity, loadingSite, siteReady, refreshSite, isOps, isAdmin, adminTab, activeNav, workspace, activeSection, switchSection, pageProps, authDestination,
        finder, finderPages, openFinder, filtersExpired, resetLogScope, sectionsOpen, sectionButton,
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
<AuthFrame v-if="isAuth" :login="path === 'login'">
  <!-- key 按路径:forgot → reset 是同一个组件换 mode,不重建的话表单里的
       邮箱框和上一步的报错会原地留下来。 -->
  <Recover v-if="path === 'forgot' || path === 'reset'" :key="path" :mode="path"
    :token="route.query.get('token') || ''"/>
  <Auth v-else :key="path" :mode="path" :ref0="route.query.get('ref') || ''" :next="authDestination(route.query.get('next'), route.query)"/>
</AuthFrame>
<n-spin v-else-if="loadingSite" class="console-loading" aria-label="正在加载站点设置"/>
<n-result v-else-if="!siteReady" status="error" title="站点设置加载失败">
  <template #footer><n-button @click="refreshSite">重新加载</n-button></template>
</n-result>
<n-layout v-else class="console-shell" :class="{'management-shell':isAdmin || isOps,'catalog-shell':catalog}" has-sider position="absolute">
  <a v-if="workspace" href="#management-main" class="management-skip"
    @click.prevent="$refs.managementMain.focus()">跳到页面内容</a>
  <!-- 桌面保留折叠图标栏；手机以独立抽屉呈现同一套导航。 -->
  <n-layout-sider v-if="!narrow" id="console-desktop-nav" class="console-sider" bordered collapse-mode="width"
    :collapsed-width="72" :width="isAdmin || isOps ? 240 : 248" :collapsed="collapsed"
    :native-scrollbar="false"
    @collapse="setSider(true)" @expand="setSider(false)">
    <ConsoleSidebar :options="navOptions" :active="activeNav" :collapsed="collapsed"
      :admin="isAdmin || isOps" :can-manage="canManage" :staff="!!staffPages.length" @nav="nav"/>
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
    <header ref="topBar" class="console-topbar">
      <div class="headleft">
        <n-button v-if="narrow" class="hamb" quaternary circle size="small"
          aria-label="打开导航" @click="setSider(false)">
          <Ic name="menu" :size="19"/>
        </n-button>
        <h1 v-if="catalog" class="catalog-title">{{meta.title}}</h1>
        <div v-else class="console-breadcrumb" aria-label="当前位置">
          <span>{{ workspace?.group || (isOps ? '团队协作' : '控制台') }}</span>
          <i v-if="workspace" aria-hidden="true">/</i><Ic v-else name="chevronRight" :size="13"/>
          <strong aria-current="page">{{ meta.title }}</strong>
        </div>
      </div>
      <div v-if="path==='status'" id="channel-status-tools"></div>
      <n-space class="headright" align="center" :size="10">
        <button class="console-search-trigger" type="button" :aria-label="workspace?'查找管理功能':'搜索页面'" @click="openFinder">
          <Ic name="search" :size="17"/><span>{{workspace?'查找功能':'搜索功能'}}</span><kbd>Ctrl K</kbd>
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
        <QuotaMini v-if="bill && !workspace" :bill="bill" @nav="nav"/>
        <Balance v-if="showBalance && !workspace && (!catalog || collapsed || narrow)" :bill="bill" @nav="nav"/>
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
    <main class="console-content" :data-page="isAdmin ? adminTab : path" ref="managementMain" :id="workspace?'management-main':null" tabindex="-1">
      <template v-if="workspace && !denied">
        <header class="management-heading">
          <h1>{{workspace.label}}</h1>
          <div id="management-actions"></div>
        </header>
        <div v-if="workspace.sections.length>1" class="management-sections">
          <button v-if="narrow && workspace.sections.length>6" type="button" class="management-current" ref="sectionButton"
            :aria-expanded="sectionsOpen" aria-controls="management-tabs" @click="sectionsOpen=!sectionsOpen">
            {{meta.title}}<small>切换分区</small><Ic name="chevronDown" :size="16"/>
          </button>
          <RubberSegment id="management-tabs" v-show="!narrow || workspace.sections.length<=6 || sectionsOpen"
            :label="workspace.label+'分区'" :value="activeSection" :options="workspace.sections"
            @update:value="switchSection"/>
        </div>
      </template>
      <div v-else-if="!isAdmin && !isOps && !catalog && !['dashboard','playground','leaderboard','media','orgs'].includes(path)" class="console-page-heading">
        <h1><PageTitle :text="meta.title" :key="path + (pageProps.tab || '')"/></h1>
      </div>
    <n-spin v-if="(isOps || path === 'admin' || path === 'share') && !me && authed && checkingIdentity"/>
    <n-result v-else-if="denied" status="403" title="没有权限"
      description="当前账号没有此页面的权限。">
      <template #footer><n-button @click="nav('dashboard')">返回概览
      </n-button></template>
    </n-result>
    <n-result v-else-if="filtersExpired" title="上次的私有筛选条件已失效" description="请重新输入筛选条件。">
      <template #footer><n-button @click="resetLogScope">打开全部调用日志</n-button></template>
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
    .component("RubberSegment", P.RubberSegment)
    // 收银台通过 ref 调用。Vue 异步组件会将 ref 交给实际收银台。
    .component("Checkout", Vue.defineAsyncComponent(() => loadModule("pages").then(() => window.BitCommerce.Checkout)))
    .component("ReferralPanel", commerce("ReferralPanel"))
    .component("PageTitle", P.PageTitle).mount("#app");

})();
