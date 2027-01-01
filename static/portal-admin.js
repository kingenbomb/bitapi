/* 管理控制台:站点设置 / 套餐分组 / 模型定价 / 用户 / 兑换码与订单。
   写操作全部走真 /api/admin/*。 */
(function () {
  "use strict";
  const { h, ref, reactive, computed, watch } = Vue;
  const P = window.BitPortal;
  const Ext = window.BitPortalExtension || {};
  const inviteEnabled = Ext.inviteEnabled || (() => true);
  const { api, qs, msg, dlg, copy, nf, kf, usd, fmt, MONO, absTime,
    relTime, st, POLICY, MODE, tag, money, reasonOf, modelChip, StatCard, Pills,
    C, CT, stack, box, ic, tipRow, wrapTip,
    tpsOf, normUsage, usageColumns, END_TEXT, prov, BASE } = P;
  const { Load, useFetch } = window.BitPortal;

  const MONO_ATTR = { style: MONO };
  const muted = (t) => h(naive.NText, { depth: 3 }, () => t);
  const priceFormat = new Intl.NumberFormat("en-US", { minimumFractionDigits: 4, maximumFractionDigits: 10 });
  const priceText = v => v == null ? "—" : v && Math.abs(v)<1e-10 ? P.usageAmount(v) : "$" + priceFormat.format(v);
  /* 表单里 0 与「不填」语义不同:长档 5 项留空表示该项回落普通价,不能补 0。 */
  const orNull = (v) => (v === null || v === undefined || v === "" ? null : Number(v));

  const POLICY_OPTS = ["balance", "quota", "free"].map(value => ({ label: POLICY[value], value }));
  const MODE_OPTS = ["token", "per_request", "free"].map(value => ({ label: MODE[value], value }));

  const AdminIntro = {
    props: ["title", "note", "eyebrow"],
    setup(props, { slots }) {
      if (Vue.inject("managementHeader", false)) {
        // 从个人页返回已加载的后台模块时，页头和操作区会在同一次渲染中创建。
        return () => h(Vue.Teleport, {to:"#management-actions", defer:true}, [
          props.note ? h(P.UI.components.InfoTip, { label:props.title+"说明", text:props.note }) : null,
          ...(slots.default?.() || []),
        ]);
      }
      return () => h("header", { class: "console-hero" }, [
        h("div", { class: "console-hero-copy" }, [
          props.eyebrow ? h("div", { class: "console-eyebrow" }, props.eyebrow) : null,
          h("h1", { class: "console-hero-title" }, h(P.PageTitle, { text: props.title })),
          props.note ? h(P.UI.components.InfoTip, { label:props.title+"说明", text:props.note }) : null,
        ]),
        slots.default ? h("div", { class: "console-hero-actions" }, slots.default()) : null,
      ]);
    },
  };

  // 同一份列定义渲染桌面表格与窄屏记录，行内控件只挂载一次。
  function ListBody({ rows, columns }) {
    return h("tbody", rows.map(row => {
      const cells = columns.map(col => h("td",
        { key: col.key, class: col.cell, "data-label": col.title }, [col.render(row)]));
      return h("tr", { key: row.id }, cells);
    }));
  }
  const AdminList = {
    components: { Ic: P.Ic, ListBody },
    props: ["title", "rows", "columns", "placeholder", "searchText", "filters", "initialQuery", "empty"],
    setup(props) {
      const query = ref(props.initialQuery || ""), selected = reactive({});
      const page = ref(1), size = ref(10), top = ref(null);
      const keyword = computed(() => (query.value || "").trim().toLowerCase());
      const active = computed(() => props.filters.filter(f => selected[f.key] != null));
      const filtered = computed(() => !!keyword.value || active.value.length > 0);
      const matches = computed(() => filtered.value ? props.rows.filter(row =>
        active.value.every(f => (f.read ? f.read(row) : row[f.key]) === selected[f.key]) &&
        (!keyword.value || props.searchText(row).toLowerCase().includes(keyword.value))) : props.rows);
      const visible = computed(() => matches.value.slice((page.value - 1) * size.value, page.value * size.value));
      watch([query, selected, size], () => { page.value = 1; });
      watch(() => matches.value.length, n => { page.value = Math.min(page.value, Math.max(1, Math.ceil(n / size.value))); });
      function clear() {
        query.value = "";
        for (const f of props.filters) selected[f.key] = null;
      }
      function jump(value) {
        page.value = value;
        Vue.nextTick(() => top.value?.scrollIntoView({ block: "start" }));
      }
      return { query, selected, filtered, matches, visible, page, size, top, clear, jump, nf };
    },
    template: `
<section class="admin-records" ref="top" :aria-label="title">
  <header class="al-head">
    <h2>{{ title }}<span>{{ nf(rows.length) }}</span></h2>
    <div class="al-summary"><slot name="summary"/></div>
  </header>
  <div class="al-toolbar">
    <div class="al-filters">
      <n-input class="al-search" v-model:value="query" :placeholder="placeholder" :input-props="{'aria-label':placeholder}" clearable>
        <template #prefix><Ic name="search" :size="16"/></template>
      </n-input>
      <n-select v-for="f in filters" :key="f.key" v-model:value="selected[f.key]" :aria-label="f.placeholder"
        :options="f.options" :placeholder="f.placeholder" :consistent-menu-width="false" clearable/>
      <n-button v-if="filtered" quaternary @click="clear">重置</n-button>
    </div>
    <div v-if="$slots.tools" class="al-tools"><slot name="tools" :matches="matches" :filtered="filtered"/></div>
  </div>
  <table v-if="visible.length" class="al-table" :aria-label="title">
    <colgroup><col v-for="c in columns" :key="c.key" :style="{width:c.width}"/></colgroup>
    <thead><tr><th v-for="c in columns" :key="c.key" scope="col" :class="c.cell">{{ c.title }}</th></tr></thead>
    <ListBody :rows="visible" :columns="columns"/>
  </table>
  <div v-else class="al-empty" role="status">
    <Ic :name="filtered?'search':'list'" :size="27"/>
    {{ filtered ? '没有符合条件的记录' : empty }}
    <n-button v-if="filtered" text type="primary" @click="clear">清空筛选</n-button>
  </div>
  <footer class="al-foot" v-if="matches.length && (filtered || matches.length > 10)">
    <span aria-live="polite">{{ filtered ? '筛选结果' : '共' }} {{ nf(matches.length) }} 条</span>
    <n-pagination v-if="matches.length > 10" :page="page" @update:page="jump"
      :item-count="matches.length" v-model:page-size="size" :page-sizes="[10,20,50]" :page-slot="5" show-size-picker/>
  </footer>
</section>`,
  };

  // 编辑器统一处理关闭、保存状态和可滚动的表单区域。
  const AdminEditor = {
    props: ["show", "title", "busy", "action", "wide", "cancel", "danger", "disabled", "hideCancel"],
    emits: ["update:show", "submit"],
    template: `
<n-modal :show="show" preset="card" :title="title" :bordered="false" :class="['admin-editor',{'ae-wide':wide}]"
  :closable="!busy" :mask-closable="!busy" :close-on-esc="!busy" @update:show="$emit('update:show',$event)">
  <slot/>
  <template #footer>
    <div class="ae-actions">
      <slot name="extra"/>
      <n-button v-if="!hideCancel" :disabled="busy" @click="$emit('update:show',false)">{{ cancel || '取消' }}</n-button>
      <n-button :type="danger ? 'error' : 'primary'" :loading="busy" :disabled="disabled" @click="$emit('submit')">{{ action }}</n-button>
    </div>
  </template>
</n-modal>`,
  };
  const listComponents = { Load, AdminIntro, AdminList, AdminEditor, Ic: P.Ic };
  const pair = (value, detail) => h("div", { class: "al-pair" }, [
    h("div", { class: "al-line", title: typeof value === "string" ? value : null }, value),
    detail ? h("div", { class: "al-detail", title: detail }, detail) : null,
  ]);
  const statusDot = (label, tone) => h("span", { class: ["al-status", tone] }, label);
  const rowActions = (label, edit, items, shortcuts=[]) => {
    const actions = items.filter(Boolean);
    const options = actions.map(({ label, icon, danger }, key) => ({
      key, label, icon: () => ic(icon, 16, danger ? "var(--console-negative)" : undefined),
      props: danger ? { style: { color: "var(--console-negative)" } } : {},
    }));
    return h("div", { class: "al-actions" }, [
      h("button", { type: "button", "aria-label": "编辑 " + label, onClick: edit }, [ic("pencil", 15), "编辑"]),
      ...shortcuts.filter(Boolean).map(item=>h("button",{type:"button","aria-label":item.label+" "+label,title:item.label,onClick:item.run},item.short||item.label)),
      h(naive.NDropdown, { trigger: "click", placement: "bottom-end", options,
        onSelect: key => actions[key].run() },
        { default: () => h("button", { type: "button", title: "更多操作", "aria-haspopup": "menu",
          "aria-label": "更多操作 " + label }, [ic("moreHorizontal", 19, undefined, 3)]) }),
    ]);
  };
  const actionCol = render => ({ title: "操作", key: "act", cell: "al-act", width: "122px", render });

  function channelImpact(r, removed = r.models) {
    const last = r.last_route.filter(m => removed.includes(m));
    const fallback = removed.filter(m => !r.disabled && !last.includes(m) && !r.paused_models.includes(m));
    return [last.length ? "失去最后一条已启用路由的型号有 " + last.join("、") : "没有型号失去最后一条已启用路由",
      fallback.length ? "另有 " + fallback.length + " 个型号保留其他渠道，请核对能力和库存" : ""].filter(Boolean).join("。") + "。";
  }
  function switchChannel(r, on, busy, reload) {
    const apply = async () => {
      busy.value = r.name;
      try {
        await api("PATCH", "/admin/channels/" + encodeURIComponent(r.name) + "/switch", { disabled: !on });
        msg.success(r.name + (on ? " 已上线" : " 已下线"));
        await reload();
      } catch (e) { msg.error(e.message); }
      finally { busy.value = ""; }
    };
    dlg.confirm({ type: on ? "default" : "error", title: (on ? "上线" : "下线") + "渠道「" + r.name + "」",
      content: on ? "将恢复 " + (r.models.length - r.paused_models.length) + " 条模型路由。已下架或单独暂停的型号保持原状态。" :
        channelImpact(r) + "账号和渠道配置保留。",
      positiveText: on ? "确认上线" : "确认下线", negativeText: "取消", onPositiveClick: apply });
  }

  /* ---------------- tab 1 站点设置 ---------------- */

  const Settings = {
    components: { Load, AdminIntro, Ic: P.Ic, MailCenter:window.BitGovernance.Mail },
    props: ["requestedSection"],
    setup(props) {
      // 保存需要先预读，部分设置还要验证。每一步都必须属于打开草稿的页面。
      const { signal, currentSession } = P.usePageSession();
      const request = async (method, path, body) => {
        if (!currentSession()) throw signal.reason;
        const result = await api(method, path, body, { signal });
        if (!currentSession()) throw signal.reason;
        return result;
      };
      const sections = P.SETTINGS_NAV.filter(n => n.tab === "settings");
      const section = computed(() => sections.find(n => n.key === props.requestedSection)?.key || "overview");
      const search = ref("");
      const matches = computed(() => {
        const q = search.value.trim().toLowerCase();
        return P.SETTINGS_NAV.filter(n => (!q ? n.tab === "settings" :
          (n.label + n.key + n.description + n.group).toLowerCase().includes(q)));
      });
      const selectFirst = () => { if (matches.value.length) location.hash = "#/" + matches.value[0].target; };
      const cfg = ref({}), chans = ref([]), backup = ref({});
      const form = reactive({}), pay = reactive({}), checkinForm = reactive({}), mail = reactive({});
      const defaults = reactive({});
      const endpoints=reactive({}), gateway=reactive({});
      const setPrimary=i=>endpoints.api_endpoints.unshift(...endpoints.api_endpoints.splice(i,1));
      const mailTab=ref("send"), backingUp = ref(false);
      const busy = ref(false), busyCh = ref(""), errors = reactive({}), pending = reactive({});
      const features = reactive({}), verify = reactive({}), sms = reactive({}), system = reactive({});
      const flags = window.BitGovernance.flags;
      const featureGroups = [
        ["模型与渠道",["plaza","status"]],
        ["费用与套餐",["recharge","redeem","orders","purchases","invoices","invite"]],
        ["控制台",["playground","media","teams","checkin","leaderboard"]],
        ["官网与模型",["home","company","public_models","model_prices","prices_login","public_ranking","announcements"]],
      ];
      const scenes = [
        ["turnstile_login", "登录", "邮箱密码登录"],
        ["turnstile_register", "注册", "新账号提交邮箱注册时"],
        ["turnstile_send_code", "发送验证码", "注册邮件、注册短信和绑定邮箱"],
        ["turnstile_forgot", "找回密码", "请求发送密码重置链接时"],
      ];
      const codeRules = [
        ["code_minutes","注册邮件有效期（分钟）",1,60],
        ["code_cooldown","重发间隔（秒）",30,600],
        ["code_attempts","单个验证码尝试次数",1,10],
      ];
      const drafts = { endpoints, gateway, features, verification:verify, sms, system, registration: form, defaults, payment: pay,
        rewards: checkinForm, mail };
      const baseline = reactive({}), signatures = reactive({});
      const labels = { api_endpoints:"API 端点", default_output_tokens:"每份回答的预估输出量",
        ...Object.fromEntries(Object.entries(flags).map(([key,[label]]) => [key,label])),
        ...Object.fromEntries([...scenes,...codeRules].map(([key,label])=>[key,label])),
        turnstile_site_key:"站点密钥", turnstile_secret:"Turnstile 私密密钥",
        sms_enabled:"注册短信验证", sms_provider:"短信服务商", sms_minutes:"短信有效期", sms_access_id:"账号标识",
        sms_secret:"短信服务密钥", sms_app_id:"短信应用 ID", sms_sign:"签名或发件号码", sms_template:"模板编号",
        sms_url:"网关地址", sms_text:"短信正文", sms_include_minutes:"模板包含有效期",
        signup_bonus:"新用户注册赠额", mail_enabled:"邮件发送", backup_interval:"备份间隔", backup_keep:"保留份数",
        registration_closed: "关闭注册", require_invite: "邮箱注册需要邀请码", email_domains: "邮箱域名白名单",
        signup_concurrency: "默认并发数", signup_rpm: "默认用户 RPM", min: "最低奖励", max: "最高奖励",
        enabled: "每日签到", amount: "每人奖励", max_invitees: "奖励人数上限",
        payment_providers: "支付渠道", min_topup: "最低充值", site_url: "公网地址",
        epay_api_url: "易支付地址", epay_pid: "易支付商户", epay_usd_rate: "人民币汇率", epay_key: "易支付密钥",
        ...Ext.settingsLabels,
        payment_enabled:"在线支付",alipay_app_id:"应用 ID",alipay_seller_id:"收款商户 PID",alipay_private_key:"应用私钥",alipay_public_key:"支付宝公钥",
        wechat_merchant_id:"商户号",wechat_serial:"商户证书序列号",wechat_app_id:"应用 AppID",wechat_private_key:"商户私钥",
        wechat_public_key:"微信支付公钥",wechat_key_id:"微信支付公钥 ID",wechat_api_key:"API v3 密钥",
        smtp_host: "SMTP 主机", smtp_port: "SMTP 端口", smtp_security: "加密方式", smtp_user: "登录用户名",
        smtp_pass: "SMTP 密码", smtp_from: "发件地址", smtp_from_name: "发件人", site_name: "站点名称",
      };
      const secret = key => Ext.secrets?.includes(key) || /_(private|public|api)_key$/.test(key)||["epay_key", "smtp_pass", "sms_secret", "turnstile_secret"].includes(key);
      const fieldsOf = c => ({
        endpoints: {api_endpoints:c.api_endpoints || []},
        features: { ...c.site.features },
        verification: { ...Object.fromEntries([...scenes,...codeRules].map(([key]) => [key,c[key]])),
          turnstile_site_key:c.turnstile_site_key, turnstile_secret:"" },
        sms: { sms_enabled:c.sms_enabled, sms_provider:c.sms_provider, sms_minutes:c.sms_minutes,
          sms_access_id:c.sms_access_id, sms_secret:"", sms_app_id:c.sms_app_id, sms_sign:c.sms_sign,
          sms_template:c.sms_template, sms_url:c.sms_url, sms_text:c.sms_text, sms_include_minutes:c.sms_include_minutes },
        system: { backup_interval:c.backup_interval, backup_keep:c.backup_keep },
        gateway: { default_output_tokens:c.default_output_tokens },
        registration: {...Ext.registrationFields?.(c), require_invite: !!c.require_invite, registration_closed: !!c.registration_closed,
          email_domains: c.email_domains||["qq.com","gmail.com"]},
        defaults: {signup_bonus:c.signup_bonus??0,signup_rpm:c.signup_rpm??0,signup_concurrency:c.signup_concurrency??0},
        payment: { ...Ext.paymentFields?.(c), payment_providers: c.payment_providers || [], min_topup: c.min_topup,
          site_url: c.site_url || "", epay_api_url: c.epay_api_url || "", epay_pid: c.epay_pid || "",
          epay_key:"", epay_usd_rate:c.epay_usd_rate, payment_enabled:c.payment_enabled??true,
          ...Object.fromEntries(paymentChannels.filter(t=>t.id==="alipay" || t.id==="wechat").flatMap(t=>t.fields).map(k=>[k,c[k]||""]))},
        rewards: {enabled: c.site.features.checkin, min: c.checkin_min, max: c.checkin_max},
        mail: { mail_enabled:c.mail_enabled ?? true, smtp_host: c.smtp_host || "", smtp_port: c.smtp_port, smtp_user: c.smtp_user || "",
          smtp_pass: "", smtp_from: c.smtp_from || "", smtp_from_name: c.smtp_from_name || "",
          smtp_security: c.smtp_security || "ssl", site_name: c.site_name || "" },
      });
      const dbKey = (area,k) => area === "rewards" ? "checkin_" + k : k;
      const signature = (c,area,k,v) => JSON.stringify([v, c.from_db?.[dbKey(area,k)], c[k+"_set"], c[k+"_tail"]]);
      const edits = computed(() => Object.fromEntries(Object.entries(drafts).map(([area,draft]) => [area,
        Object.keys(draft).filter(k => JSON.stringify(draft[k]) !== JSON.stringify(baseline[area]?.[k]))])));
      const changed = computed(() => Object.keys(drafts).filter(a => edits.value[a].length));
      P.useAdminDraftGuard(computed(() => !!changed.value.length));
      // 新快照只替换未编辑、已明确保存或已明确放弃的字段，其他草稿保留其比较基准。
      const sync = (c, accept = []) => {
        const keep = edits.value;
        for (const [area,values] of Object.entries(fieldsOf(c))) {
          baseline[area] ||= {};
          for (const [k,v] of Object.entries(values)) {
            const key = dbKey(area,k);
            if (keep[area].includes(k) && !accept.includes(key)) continue;
            baseline[area][k] = v;
            signatures[key + "/" + k] = signature(c,area,k,v);
            drafts[area][k] = Array.isArray(v) ? v.map(row=>typeof row==="object"?{...row}:row) : v;
          }
        }
        cfg.value = c;
      };
      const extra = { channels: chans, backup };
      const loadExtra = async key => {
        pending[key] = true;
        try {
          const result = await request("GET", "/admin/" + key);
          extra[key].value = key === "backup" ? result : result[key];
          errors[key] = "";
        } catch (e) { errors[key] = e.message; }
        finally { pending[key] = false; }
      };
      // 静态资源可以比运行中的服务先更新，沿用该服务已发布的开关列表。
      const getSettings = async () => {
        const c = await request("GET","/admin/settings");
        if (!c.site) c.site = (await request("GET","/admin/site")).current;
        return c;
      };
      const s = useFetch(() => getSettings().then(c => sync(c)));
      Vue.onMounted(() => Object.keys(extra).forEach(loadExtra));
      const merchant=ref("");
      const paymentChannels=[
        {id:"alipay",name:"支付宝",note:"当面付 · RSA2 扫码支付",fields:["alipay_app_id","alipay_seller_id","alipay_private_key","alipay_public_key"]},
        ...(Ext.paymentChannels || []),
        {id:"wechat",name:"微信支付",note:"Native 扫码支付 · API v3",fields:["wechat_app_id","wechat_merchant_id","wechat_serial","wechat_key_id","wechat_private_key","wechat_public_key","wechat_api_key"]},
        {id:"epay",name:"易支付",note:"已有聚合收款服务的商户可选",fields:["epay_api_url","epay_pid","epay_key"]},
      ];
      const toggleProvider=(id,on)=>{
        pay.payment_providers=pay.payment_providers.filter(k=>k!==id&&k!=="mock");
        if(on){pay.payment_providers.push(id);merchant.value=id;}
      };
      const popts = computed(() => (cfg.value.registered_providers||[]).filter(n=>n!=="mock"&&!paymentChannels.some(t=>t.id===n)).map(n=>({value:n,label:n})));
      const cat = computed(() => cfg.value.pricing_catalog || {});
      const channels = computed(() => chans.value || []);
      const refreshChannels = async () => {
        await loadExtra("channels");
        try { sync(await getSettings()); } catch(e) { if (currentSession()) msg.error("读取最新开关失败，" + e.message); }
      };
      const setChannel = (name,on) => switchChannel(channels.value.find(c => c.name === name),on,busyCh,refreshChannels);
      const isDb = k => !!cfg.value.from_db?.[k];
      const src = k => isDb(k) ? "站点自定义" : "环境默认";
      const mailDirty = computed(() => !!edits.value.mail.length);
      const area = computed(() => sections.find(n => n.key === section.value));
      const activeKeys = computed(() => edits.value[section.value] || []);
      const providerOptions = computed(() => Object.entries(cfg.value.sms_providers || {}).map(([value,label])=>({value,label})));
      const templateSms = computed(() => ["aliyun","aliyun_pnvs","tencent"].includes(sms.sms_provider));
      const hasSmsKey = computed(() => cfg.value.sms_secret_set &&
        !["sms_provider","sms_url","sms_access_id"].some(k => edits.value.sms.includes(k)));
      const hasCfKey = computed(() => cfg.value.turnstile_secret_set && !edits.value.verification.includes("turnstile_site_key"));
      const testing = ref("");
      const testDraft = async kind => {
        const a = kind==="sms" ? "sms" : "verification";
        const body = Object.fromEntries(edits.value[a].map(k => [k,drafts[a][k]]));
        testing.value = kind;
        try {
          const r = await request("POST","/admin/settings/test/"+kind,body);
          msg.success(kind==="sms" ? r.provider+" 模拟请求已生成，未发送短信" : "人机验证通过，域名和密钥匹配");
        } catch(e) { if (currentSession()) msg.error(e.message); }
        finally { testing.value = ""; }
      };
      const periodText = seconds => seconds===0 ? "关闭" : seconds%86400===0 ? (seconds/86400)+" 天" :
        seconds%3600===0 ? (seconds/3600)+" 小时" : seconds%60===0 ? (seconds/60)+" 分钟" : seconds+" 秒";
      const issues = computed(() => {
        const a = section.value;
        if (!drafts[a]) return "";
        if(a==="endpoints" && endpoints.api_endpoints?.some(e=>!e.name.trim()||!/^https?:\/\//i.test(e.url.trim()))) return "请填写端点名称与完整的 HTTP(S) 地址";
        const empty = Object.keys(drafts[a]).filter(k => drafts[a][k] == null);
        if (empty.length) return empty.map(k => labels[k]).join("、") + "不能为空";
        if (a === "gateway" && (!Number.isInteger(gateway.default_output_tokens) ||
            gateway.default_output_tokens < 1 || gateway.default_output_tokens > 128000))
          return "每份回答的预估输出量须为 1 到 128000 的整数";
        if (a === "features" && features.company && !cfg.value.site?.company && !cfg.value.site?.contact)
          return "请先在站点资料填写登记主体或联系方式";
        if (a === "verification" && scenes.some(([key])=>verify[key]) &&
            (!verify.turnstile_site_key.trim() || !(verify.turnstile_secret.trim() || hasCfKey.value)))
          return "请填写匹配的站点密钥和私密密钥";
        if (a === "sms" && sms.sms_enabled && !sms.sms_secret.trim() && !hasSmsKey.value)
          return "请填写当前服务商的密钥";
        if (a === "system" && system.backup_interval && system.backup_interval<600)
          return "最短自动备份间隔为 600 秒";
        if (a === "rewards" && checkinForm.min > checkinForm.max) return "签到最低额度不能高于最高额度";
        return "";
      });
      const describe = (k,v,after) => {
        if (secret(k)) return after ? "更新密钥" : cfg.value[k+"_set"] ? "已设置" : "未设置";
        if (k==="api_endpoints") return v.map(e=>e.name+" · "+e.url).join("、") || "使用当前站点";
        if (Array.isArray(v)) return v.join("、") || (k==="email_domains"?"不限域名":"未启用渠道");
        if (typeof v === "boolean") return v ? "开启" : "关闭";
        if (k === "backup_interval") return periodText(v);
        if (k === "backup_keep") return v ? v+" 份" : "不清理";
        if (k === "default_output_tokens") return nf(v)+" Token";
        if (k === "sms_provider") return cfg.value.sms_providers[v];
        if (k === "signup_bonus") return "$"+v;
        if (k === "max_invitees" && !v) return "不限";
        if (["min","max","amount","min_topup"].includes(k)) return "$" + v;
        return String(v ?? "") || "空";
      };
      const effect = a => {
        if (a==="gateway") return "仅影响后续对话请求的在途预占。预估值不限制实际输出，完成后按实际用量结算。";
        if (a==="endpoints") return "新的接入地址将公开显示在控制台。服务监听与上游渠道保持不变。";
        if (a === "features") return "保存后立即发布并记录版本。关闭团队也会暂停团队密钥调用，历史记录保留。";
        if (a === "sms") return (sms.sms_enabled ? "所有新账号须验证短信。发送验证码会使用服务商额度。" :
          "新账号无需短信验证。") + (cfg.value.sms_secret_set && !hasSmsKey.value && !sms.sms_secret ?
          "更换账号或网关会清除原密钥。" : "");
        if (a === "verification") return (verify.turnstile_login ? "保存前将先验证当前域名和密钥，避免阻断登录。" :
          "所选场景将在下一次请求时执行人机验证。") + (cfg.value.turnstile_secret_set && !hasCfKey.value &&
          !verify.turnstile_secret ? "更换站点会清除旧私密密钥。" : "");
        if (a === "system") return "计划每 10 分钟检查一次。"+(system.backup_keep ?
          "下次成功备份后仅保留最近 "+system.backup_keep+" 份，超出的旧备份将被清理。" : "保留所有备份，请留意磁盘容量。");
        if (a === "mail" && !mail.mail_enabled) return "暂停发送邮件。邮件注册、绑定邮箱、密码找回和邮件通知将不可用。";
        if (a === "registration") return form.registration_closed?"停止新用户注册，已有账号仍可登录。":
          (!inviteEnabled(cfg.value)?"邮箱注册已停用。":form.require_invite?"新用户须使用一次性邀请码。":"开放邮箱注册。")+
          (form.email_domains.length?"仅允许所列邮箱域名。":"允许所有邮箱域名。");
        if (a === "defaults") return "仅影响新注册账号，保留老用户的余额和限额。";
        if (a === "rewards") return !checkinForm.enabled?"关闭签到入口和领取接口，已发放的奖励不变。":"保存后按新区间发放签到奖励，已入账金额保持不变。";
        if (a === "payment") return (pay.payment_enabled&&pay.payment_providers.length ? "新订单使用当前配置，已提交的订单保留原报价。" :
          "关闭在线充值。") + "请确认回调地址和商户信息。";
        return "保存后新邮件使用此配置。" + (edits.value.mail.includes("site_name") ? "站点名会同步发布到官网和控制台。" : "");
      };
      const discard = () => {
        const a = section.value;
        dlg.confirm({ type: "error", title: "放弃本分区的修改？", content: "重新读取「" + area.value.label + "」，其他分区的草稿仍会保留。",
          positiveText: "重新载入", negativeText: "取消", onPositiveClick: async () => {
            busy.value = true;
            try { sync(await getSettings(), Object.keys(drafts[a]).map(k => dbKey(a,k))); errors[a] = ""; }
            catch(e) { if (currentSession()) msg.error(e.message); }
            finally { busy.value = false; }
          } });
      };
      const persist = async (a, body, reset) => {
        busy.value = true;
        let written = false;
        errors[a] = "";
        try {
          const latest = await getSettings(), current = fieldsOf(latest)[a];
          if (current) {
            const conflict = Object.keys(current).filter(k => (reset ? reset === dbKey(a,k) : true) &&
              signatures[dbKey(a,k)+"/"+k] !== signature(latest,a,k,current[k]));
            if (conflict.length) throw Error(conflict.map(k => labels[k]).join("、") + "已在其他位置修改。请重新载入本分区后再编辑。");
          }
          if (a==="gateway") {
            const expected_default_output_tokens = latest.from_db.default_output_tokens ? latest.default_output_tokens : null;
            if (reset) await request("DELETE", "/admin/settings/" + reset, {expected_default_output_tokens});
            else await request("PATCH", "/admin/settings", {...body,expected_default_output_tokens});
          }
          else if (reset) await request("DELETE", "/admin/settings/" + reset);
          else if (a==="endpoints"){
            await request("PUT","/admin/settings/endpoints",body);
            window.dispatchEvent(new Event("bitapi:site-changed"));
          }
          else if (a === "features") {
            await request("PUT","/admin/site",{...latest.site, features:{...latest.site.features,...body}});
            window.dispatchEvent(new Event("bitapi:site-changed"));
          } else {
            if (a==="verification" && verify.turnstile_login && edits.value.verification.some(k=>["turnstile_login","turnstile_site_key","turnstile_secret"].includes(k)))
              await request("POST","/admin/settings/test/turnstile",body);
            await request("PATCH", "/admin/settings", body);
          }
          written = true;
          if (reset === "site_name" || "site_name" in body || "checkin_enabled" in body) window.dispatchEvent(new Event("bitapi:site-changed"));
          if (a === "channels") await loadExtra("channels");
          if (a === "system") await loadExtra("backup");
          sync(await getSettings(), reset ? [reset] : Object.keys(body));
          msg.success(reset ? (a==="gateway"?"已恢复系统默认值":"已恢复环境默认值") : "设置已保存");
        } catch(e) {
          if (!currentSession()) return;
          errors[a] = (written ? "设置已写入，但未能读取最新值。请重新载入本分区。" : "") + e.message;
          msg.error(errors[a]);
        } finally { busy.value = false; }
      };
      const review = () => {
        const a = section.value, keys = activeKeys.value, d = drafts[a];
        if (busy.value || issues.value || !keys.length) return;
        const body = Object.fromEntries(keys.map(k => [dbKey(a,k),d[k]]));
        dlg.confirm({
          title: "确认修改 · " + area.value.label, positiveText:"保存并生效", negativeText:"继续编辑",
          content: () => h("div", { class:"admin-review" }, [
            ...keys.map(k => h("div", [h("b", labels[k]),h("span",describe(k,baseline[a][k],false)),
              h("span","→"),h("strong",describe(k,d[k],true))])), h("p", effect(a)),
          ]),
          onPositiveClick: () => persist(a, body),
        });
      };
      const resetKey = (k,label) => {
        if (busy.value) return;
        const a = section.value, value = cfg.value.defaults?.[k];
        dlg.confirm({ type:"error", title:a==="gateway"?"恢复系统默认值":"恢复环境默认值", positiveText:"确认恢复", negativeText:"取消",
          content:label + " 将恢复为" + (value !== undefined && !secret(k) && k !== "disabled_channels" ? "「" +
            describe(k,value,false) + "」" : "部署时的配置") + "，立即生效。此项未保存的输入会被替换，其他修改保留。",
          onPositiveClick: () => persist(a,{},k) });
      };
      const backupNow = () => {
        backingUp.value = true;
        request("POST", "/admin/backup")
          .then((r) => {
            msg.success("已备份 " + r.name + "(" + kf(r.size) + " 字节)");
            backup.value = r.status || backup.value;
          })
          .catch((e) => { if (currentSession()) msg.error(e.message); })
          .then(() => { backingUp.value = false; });
      };
      /* 上次备份的年龄超过一个周期半就该亮红:自动备份挂了三个月没人知道,
         正是这张卡要防的事。 */
      const backupStale = computed(() => {
        const b = backup.value;
        if (!b.interval) return false;
        if (!b.latest) return true;
        return (Date.now() / 1000 - b.latest.mtime) > b.interval * 1.5;
      });
      const status = computed(() => {
        const c = cfg.value, b = backup.value, routes = channels.value;
        const providers = (c.payment_providers || []).filter(n => n !== "mock");
        const missing = providers.some(n => !c.site_url || (n === "epay" && (!c.epay_pid || !c.epay_key_set || !c.epay_api_url))
          || paymentChannels.some(p=>p.id===n && p.fields.some(k=>!c[k]&&!c[k+"_set"])));
        const details = {
          gateway: [c.default_output_tokens==null?"等待服务更新":nf(c.default_output_tokens)+" Token", "每份回答的预估输出量"],
          endpoints: [c.api_endpoints?.[0]?.name || "当前站点", c.api_endpoints?.length ? c.api_endpoints.length+" 个接入端点" : "使用控制台所在地址"],
          features: [Object.values(c.site?.features || {}).filter(Boolean).length+" / "+Object.keys(c.site?.features||{}).length+" 已开启",
            "控制台、钱包与交易、官网与模型"],
          verification: [!c.sms_providers ? "等待服务更新" : scenes.filter(([k])=>c[k]).length+" / 4 个场景", "Cloudflare Turnstile · 验证码规则"],
          sms: [!c.sms_providers ? "等待服务更新" : c.sms_enabled ? "注册时验证" : "未开启", c.sms_providers?.[c.sms_provider] || "设置短信服务商"],
          registration: [c.registration_closed?"已关闭":!inviteEnabled(c)?"邮箱注册已停用":c.require_invite?"需邀请码":"开放注册","邮箱验证与登录安全"],
          defaults:["注册赠额 $"+(c.signup_bonus||0),"并发 "+(c.signup_concurrency||"不限")],
          rewards: [c.site?.features.checkin===false ? "签到已关闭" : "$" + c.checkin_min + " – $" + c.checkin_max, "每日签到奖励区间"],
          payment: [!c.payment_enabled?"已关闭":missing ? "配置不完整" : providers.join("、") || "未开启", missing ? "检查回调地址与商户凭据" :
            providers.length ? "单笔最低 $" + c.min_topup : "未启用正式支付渠道", missing],
          mail: [c.mail_enabled===false ? "已暂停" : c.mail_configured ? "已配置" : "待配置", c.mail_configured ? c.smtp_host : "用于邮箱验证和找回密码", !c.mail_configured],
          channels: [routes.filter(r => !r.disabled).length + " / " + routes.length + " 已启用", "查看渠道开关与模型范围",
            !routes.some(r => !r.disabled), "channels"],
          system: b.external ? ["PostgreSQL", "备份由数据库管理员管理", false, "backup"] : [backupStale.value ? (b.latest ? "自动备份逾期" : "尚无备份") : b.interval ? "自动备份已开启" : "自动备份已关闭",
            b.latest ? "上次备份 · " + relTime(b.latest.mtime) : b.interval ? "已设定自动备份周期" : "暂无备份记录", backupStale.value, "backup"],
        };
        return sections.slice(1).map(n => {
          const [value,note,warn,dep] = details[n.key];
          if (dep && pending[dep]) return {...n,value:"读取中…",note:n.label};
          if (dep && errors[dep]) return {...n,value:"读取失败",note:"打开分区后重试",warn:true};
          return {...n,value,note,warn};
        });
      });
      const dependency = computed(() => ({channels:"channels",system:"backup"})[section.value]);
      return { section, area, sections, matches, selectFirst, search, cfg, form, pay, checkinForm, popts, cat,
        features, featureGroups, flags, scenes, codeRules, verify, sms, system, periodText,
        providerOptions, templateSms, hasSmsKey, hasCfKey, testDraft, testing,
        paymentChannels,inviteEnabled,merchant,labels,secret,toggleProvider,
        endpoints, gateway, setPrimary, locationOrigin:location.origin, defaults, busy, changed, edits, activeKeys, issues, errors, pending, dependency,
        review, resetKey, src, isDb, discard, status, loadExtra, adminLink, drafts,
        channels, busyCh, setChannel, backup, backingUp, backupNow, backupStale,
        mail, mailDirty, mailTab, nf, kf, absTime, relTime, MONO, ...s };
    },
    template: `
<Load :loading="loading" :error="error" :on-retry="reload">
<AdminIntro :title="area.label" :note="section==='overview'?'选择设置项查看和修改配置。':''">
  <n-tag v-if="changed.length" :bordered="false" type="warning">{{ changed.length }} 个分区未保存</n-tag>
  <a v-if="section!=='overview'" class="admin-link-btn" href="#/admin?tab=settings">设置概览</a>
  <n-input v-else v-model:value="search" clearable placeholder="搜索设置" style="width:235px" @keyup.enter="selectFirst"/>
</AdminIntro>
<div>
  <div class="admin-settings-content">
    <section v-if="section==='overview'" class="admin-overview">
      <header class="admin-split"><div><h2>当前生效配置</h2></div>
        <n-tag size="small" :bordered="false" :type="status.some(s=>s.warn)?'warning':'success'">
          {{status.some(s=>s.warn)?status.filter(s=>s.warn).length+' 项待检查':'配置已读取'}}</n-tag></header>
      <a v-for="n in status.filter(t=>matches.some(m=>m.target===t.target))" :key="n.key" :href="'#/'+n.target" class="admin-status-row">
        <span class="admin-icon"><Ic :name="n.icon" :size="18"/></span>
        <div><b>{{n.label}}</b><small>{{n.note}}</small></div>
        <span class="admin-indicator" :class="{warn:n.warn}">{{n.value}}</span><Ic name="chevronRight" :size="15"/>
      </a>
      <div class="admin-related"><a href="#/admin?tab=models&section=pricing">模型定价</a>
        <a href="#/admin?tab=settings&section=mail">通知模板</a><a href="#/admin?tab=plugins">插件商城</a>
        <a href="#/admin?tab=governance&section=inspect">提示词审计</a></div>
    </section>
    <n-alert v-if="errors[dependency]" type="warning" style="margin-bottom:12px">
      {{errors[dependency]}} <n-button text :loading="pending[dependency]" @click="loadExtra(dependency)">重新读取</n-button>
    </n-alert>
    <n-alert v-if="errors[section]" type="error" style="margin-bottom:12px">{{errors[section]}}</n-alert>
    <div :inert="busy || undefined">
  <section v-if="section==='features'" class="console-page-stack">
    <n-card size="small" title="功能开关">
      <div v-for="[title,keys] in featureGroups" :key="title" class="config-block">
        <h3>{{title}}</h3>
        <div v-for="k in keys.filter(k=>k in features)" :key="k" class="config-toggle">
          <div class="heading-line"><strong>{{flags[k][0]}}</strong><InfoTip :label="flags[k][0]+'说明'">{{flags[k][1]}}</InfoTip></div>
          <n-switch :aria-label="flags[k][0]" v-model:value="features[k]"
            :disabled="(k==='public_ranking' && !features.home)||(k==='prices_login' && !features.model_prices)"
            @update:value="v=>{if(k==='home' && !v) features.public_ranking=false}"/>
        </div>
      </div>
      <div class="admin-related"><a href="#/admin?tab=governance&section=publish">站点资料</a>
        <a href="#/admin?tab=monitor">模型检测</a>
        <a href="#/admin?tab=settings&section=rewards">签到奖励</a>
        <a href="#/admin?tab=settings&section=payment">支付与充值</a>
        <a href="#/admin?tab=referrals">邀请返利</a>
        <a href="#/admin?tab=plugins">插件商城</a></div>
    </n-card>
  </section>

  <n-alert v-if="!cfg.sms_providers && ['verification','sms','system','features'].includes(section)" type="info">
    运行中的服务仍使用旧版设置。更新后端后刷新页面，即可配置短信、人机验证、自动备份和新增的功能开关。
  </n-alert>
  <section v-if="section==='verification' && cfg.sms_providers" class="console-page-stack">
    <n-card size="small" title="Cloudflare Turnstile">
      <template #header-extra><n-button size="small" secondary :loading="testing==='turnstile'" @click="testDraft('turnstile')">测试人机验证</n-button></template>
      <div class="config-fields">
        <label>站点密钥 · Site Key<n-input v-model:value="verify.turnstile_site_key" placeholder="公开站点密钥"/></label>
        <label>私密密钥 · Secret Key<n-input v-model:value="verify.turnstile_secret" type="password" show-password-on="click"
          :input-props="{autocomplete:'new-password'}" :placeholder="hasCfKey?'已设置，留空保留':'输入私密密钥'"/></label>
      </div>
      <p class="config-note">在 Cloudflare 中添加当前站点域名。开启登录验证时，系统会先在当前域名完成一次测试。</p>
      <div v-for="[key,label,note] in scenes" :key="key" class="config-toggle">
        <div class="heading-line"><strong>{{label}}</strong><InfoTip :label="label+'说明'">{{note}}</InfoTip></div>
        <n-switch v-model:value="verify[key]" :aria-label="label+'人机验证'"/>
      </div>
    </n-card>
    <n-card size="small" title="注册验证码规则">
      <div class="config-fields config-three">
        <label v-for="[key,label,min,max] in codeRules" :key="key">{{label}}
          <n-input-number v-model:value="verify[key]" :min="min" :max="max" :precision="0" :placeholder="min+' – '+max"/>
        </label>
      </div>
      <p class="config-note">重发间隔和尝试次数用于注册邮件和短信。短信有效期在 <a href="#/admin?tab=settings&section=sms">短信服务</a> 中设置。</p>
    </n-card>
  </section>

  <section v-if="section==='sms' && cfg.sms_providers" class="console-page-stack">
    <n-card size="small" title="短信服务">
      <template #header-extra><n-button size="small" secondary :loading="testing==='sms'" @click="testDraft('sms')">模拟发送</n-button></template>
      <div class="config-toggle">
        <div class="heading-line"><strong>注册时验证手机号</strong><InfoTip label="注册时验证手机号说明">邮箱注册需要短信验证码，已有账号登录不受影响。</InfoTip></div>
        <n-switch v-model:value="sms.sms_enabled" aria-label="注册时验证手机号"/>
      </div>
      <div class="config-block">
        <h3>服务商配置</h3>
        <div class="config-fields">
          <label>短信服务商<n-select v-model:value="sms.sms_provider" :options="providerOptions"
            @update:value="()=>{sms.sms_secret='';sms.sms_access_id='';sms.sms_app_id='';sms.sms_sign='';sms.sms_template='';sms.sms_url='';sms.sms_include_minutes=false}"/></label>
          <label>短信有效期（分钟）<n-input-number v-model:value="sms.sms_minutes" :min="1" :max="15" :precision="0"/></label>
          <label v-if="sms.sms_provider==='webhook'">HTTPS 网关地址<n-input v-model:value="sms.sms_url" placeholder="https://sms.example.com/send"/></label>
          <label v-else>{{sms.sms_provider==='tencent'?'SecretId':sms.sms_provider==='twilio'?'Account SID':'AccessKey ID'}}
            <n-input v-model:value="sms.sms_access_id" placeholder="输入账号标识" autocomplete="off"/></label>
          <label>{{sms.sms_provider==='webhook'?'Bearer Token':sms.sms_provider==='tencent'?'SecretKey':sms.sms_provider==='twilio'?'Auth Token':'AccessKey Secret'}}
            <n-input type="password" show-password-on="click" v-model:value="sms.sms_secret" :input-props="{autocomplete:'new-password'}"
              :placeholder="hasSmsKey?'已设置，留空保留':'输入服务密钥'"/></label>
          <label>{{sms.sms_provider==='twilio'?'发件号码或标识':'短信签名'}}
            <n-input v-model:value="sms.sms_sign" :placeholder="sms.sms_provider==='webhook'?'选填':'填写服务商已审核的发件信息'"/></label>
          <label v-if="sms.sms_provider!=='twilio'">模板编号<n-input v-model:value="sms.sms_template"
            :placeholder="sms.sms_provider==='webhook'?'选填':sms.sms_provider==='tencent'?'TemplateId':'SMS_…'"/></label>
          <label v-if="sms.sms_provider==='tencent'">应用 ID<n-input v-model:value="sms.sms_app_id" placeholder="SmsSdkAppId"/></label>
          <label v-if="sms.sms_provider==='twilio'" class="config-wide">短信正文<n-input type="textarea" :rows="2" v-model:value="sms.sms_text" placeholder="必含 {code}，可用 {minutes} 表示有效期"/></label>
        </div>
        <div v-if="templateSms" class="config-toggle">
          <div class="heading-line"><strong>模板包含有效期</strong><InfoTip label="模板包含有效期说明">{{sms.sms_provider==='tencent'?'按顺序传入验证码和有效分钟数。':'使用 code 和 min 两个模板变量。'}}关闭时只传验证码。</InfoTip></div>
          <n-switch v-model:value="sms.sms_include_minutes" aria-label="模板包含有效期"/>
        </div>
        <p v-if="sms.sms_provider==='webhook'" class="config-note">向公网 HTTPS 地址发送 JSON，字段为 phone、code、expires_in、sign 和 template。网关需返回 {"success":true}。</p>
      </div>
      <div class="admin-impact">模拟发送仅在本机生成请求，不会联网或扣费。启用后，每个手机号每小时最多发送 5 条，每个 IP 最多 15 条。<a href="#/admin?tab=settings&section=verification">设置重发间隔与人机验证</a></div>
    </n-card>
  </section>

  <section v-show="section === 'registration'" class="console-page-stack">
    <n-card size="small" title="注册方式">
      <div class="config-toggle"><div class="heading-line"><strong>开放新用户注册</strong><InfoTip label="开放新用户注册说明">关闭后停止发送注册验证码，已有账号仍可登录和找回密码。</InfoTip></div>
        <n-switch aria-label="开放新用户注册" :value="!form.registration_closed" @update:value="v=>form.registration_closed=!v"/></div>
      ${Ext.registrationSettings || ''}
      <div v-if="inviteEnabled(cfg)" class="config-toggle"><div class="heading-line"><strong>邀请码注册</strong><InfoTip label="邀请码注册说明">新用户需要一次性注册邀请码。推广码只用于绑定邀请人。</InfoTip></div>
        <n-switch aria-label="邀请码注册" :disabled="form.registration_closed" v-model:value="form.require_invite"/></div>
      <n-form-item label="邮箱注册白名单" label-placement="top" :show-feedback="false">
        <n-select multiple filterable tag clearable :options="[]" v-model:value="form.email_domains" placeholder="输入域名后按回车添加"/>
      </n-form-item>
      <p class="config-note">留空允许所有域名。QQ 和 Gmail 只允许主邮箱。</p>
    </n-card>
    <n-card size="small" title="登录与安全">
      <div class="config-toggle"><div class="heading-line"><strong>邮箱登录与找回密码</strong><InfoTip label="邮箱登录与找回密码说明">通过邮箱和密码登录。注册验证和找回密码需要邮件服务。</InfoTip></div>
        <a class="console-text-link" href="#/admin?tab=settings&section=mail">{{cfg.mail_configured?'已配置':'配置邮件'}}</a></div>
      <div class="config-toggle"><div class="heading-line"><strong>注册短信验证</strong><InfoTip label="注册短信验证说明">新用户完成邮箱验证后，还需验证手机号。</InfoTip></div>
        <a class="console-text-link" href="#/admin?tab=settings&section=sms">{{cfg.sms_enabled?'已开启':'设置短信'}}</a></div>
      <div class="config-toggle"><div class="heading-line"><strong>人机验证</strong><InfoTip label="人机验证说明">分别控制登录、注册、发送验证码和找回密码。</InfoTip></div>
        <a class="console-text-link" href="#/admin?tab=settings&section=verification">设置验证</a></div>
    </n-card>
  </section>
  <section v-if="section === 'gateway'" class="console-page-stack">
    <n-alert v-if="cfg.default_output_tokens==null" type="info">当前服务尚未提供网关设置，请更新后端后刷新。</n-alert>
    <n-card v-else size="small" title="对话请求预占">
      <div class="config-toggle">
        <div>
          <strong>当前生效 · {{nf(cfg.default_output_tokens)}} Token / 份</strong>
          <p class="config-note">{{isDb('default_output_tokens')?'站点自定义':'系统默认'}} · 默认值 {{nf(cfg.defaults.default_output_tokens)}} Token</p>
        </div>
        <n-button v-if="isDb('default_output_tokens')" :disabled="busy" secondary size="small"
          @click="resetKey('default_output_tokens',labels.default_output_tokens)">恢复默认</n-button>
      </div>
      <div class="config-fields">
        <label>{{labels.default_output_tokens}}（Token）
          <n-input-number v-model:value="gateway.default_output_tokens" :disabled="busy" :show-button="false"
            :input-props="{'aria-label':labels.default_output_tokens,inputmode:'numeric'}" placeholder="1 到 128000 的整数"/>
        </label>
      </div>
      <p class="config-note">请求未指定正数输出上限时，优先使用渠道或协议的上限。没有上限时，按此值为每份回答预占额度。</p>
      <p class="config-note">提高预估量可能拦截小余额请求。已授权超额扣费的订阅若无法覆盖预估费用，整次调用将改用余额结算。</p>
      <p class="config-note">预估值不限制实际输出，完成后按实际用量结算。</p>
    </n-card>
  </section>
  <section v-if="section === 'endpoints' && endpoints.api_endpoints" class="console-panel ops-panel">
    <div class="ops-line"><h3>接入地址</h3><n-button type="primary" secondary :disabled="endpoints.api_endpoints.length>=32"
      @click="endpoints.api_endpoints.push({name:'',url:''})">＋ 添加端点</n-button></div>
    <p class="console-section-note">首项为默认端点，用户可在 API 密钥页切换。地址会公开显示，请填写不含 /v1 的服务根地址，勿填密钥。留空时使用当前站点。</p>
    <div v-for="(e,i) in endpoints.api_endpoints" :key="i" class="maas-endpoint">
      <n-tag :bordered="false" :type="i?'default':'info'">{{i?'备用 '+i:'默认'}}</n-tag>
      <n-input v-model:value="e.name" maxlength="40" placeholder="端点名称"/>
      <n-input v-model:value="e.url" maxlength="512" placeholder="https://api.example.com"/>
      <n-space><n-button v-if="i" size="small" text type="primary" @click="setPrimary(i)">设为默认</n-button>
      <n-button size="small" text type="error" @click="endpoints.api_endpoints.splice(i,1)">移除</n-button></n-space>
    </div>
    <p v-if="!endpoints.api_endpoints.length" class="maas-note">当前使用 {{locationOrigin}}</p>
  </section>
  <section v-show="section === 'defaults'" class="console-page-stack">
    <n-card size="small" title="默认配置">
      <p class="config-note">以下设置仅在新账号注册时生效。</p>
      <div class="config-fields">
        <n-form-item label="新用户初始余额（美元）" label-placement="top">
          <n-input-number v-model:value="defaults.signup_bonus" :min="0" :max="1000" :precision="4"/>
        </n-form-item>
        <n-form-item label="默认并发数" label-placement="top"><n-input-number :min="0" :max="100000" :precision="0" v-model:value="defaults.signup_concurrency"/></n-form-item>
        <n-form-item label="每分钟请求上限（RPM）" label-placement="top"><n-input-number :min="0" :max="1000000" :precision="0" v-model:value="defaults.signup_rpm"/></n-form-item>
      </div>
      <p class="config-note">并发和 RPM 填 0 表示不额外限制。分组也设置了并发上限时，使用较低的上限。</p>
    </n-card>
  </section>

  <section v-show="section === 'system'" class="console-page-stack">
    <n-card v-if="'backup_interval' in cfg && !backup.external && !pending.backup && !errors.backup" size="small" title="自动备份">
      <template #header-extra><n-switch aria-label="自动备份" :value="system.backup_interval>0"
        @update:value="v=>system.backup_interval=v?(cfg.backup_interval||86400):0"/></template>
      <div class="config-fields">
        <label>备份间隔（秒）<n-input-number v-model:value="system.backup_interval" :disabled="system.backup_interval===0"
          :min="600" :max="31536000" :step="600" :precision="0"/>
          <n-space :size="12" align="center">
            <n-button v-for="secs in [3600,21600,86400,604800]" :key="secs" text size="small"
              :type="system.backup_interval===secs?'primary':'default'" @click="system.backup_interval=secs">{{periodText(secs)}}</n-button>
          </n-space>
        </label>
        <label>保留份数<n-input-number v-model:value="system.backup_keep" :min="0" :max="365" :precision="0"/>
          <small>手动和自动备份共用。填 0 保留全部。</small></label>
      </div>
      <p class="config-note">每 10 分钟检查一次，到期后执行。成功备份后清理超过保留份数的旧文件。备份目录由部署环境指定。</p>
      <div class="admin-related">
        <n-button text v-if="isDb('backup_interval')" @click="resetKey('backup_interval','备份间隔')">恢复默认间隔</n-button>
        <n-button text v-if="isDb('backup_keep')" @click="resetKey('backup_keep','保留份数')">恢复默认份数</n-button>
      </div>
    </n-card>
    <n-card size="small" title="运行状态">
    <n-descriptions :column="1" label-placement="left" size="small"
      :label-style="{opacity:.62,width:'88px'}">
      <n-descriptions-item label="价目表">
        <n-space :size="6" align="center">
          <n-tag size="small" round :bordered="false"
            :type="cat.entries ? 'success' : 'warning'">
            {{ cat.entries ? '已加载' : '未加载' }}</n-tag>
          <n-text v-if="cat.entries" :style="MONO" style="font-size:12px">
            {{ nf(cat.entries) }} 个模型</n-text>
        </n-space>
      </n-descriptions-item>
      <n-descriptions-item label="价目表来源">
        <n-text depth="3" style="font-size:11.5px;word-break:break-all">
          {{ cat.source || '—' }}</n-text>
      </n-descriptions-item>
      <n-descriptions-item label="最近加载">
        {{ cat.loaded_at ? relTime(cat.loaded_at) : '—' }}
      </n-descriptions-item>
      <n-descriptions-item label="支付渠道">
        <n-space :size="4">
          <n-tag v-for="p in (cfg.payment_providers || [])" :key="p" size="small"
            round :bordered="false" type="info" :style="MONO">{{ p }}</n-tag>
          <n-text v-if="!(cfg.payment_providers || []).length" depth="3">
            未启用</n-text>
        </n-space>
      </n-descriptions-item>
      <n-descriptions-item label="已配置部署插件">
        <n-space :size="4">
          <n-tag v-for="p in (cfg.plugins || [])" :key="p" size="small" round
            :bordered="false" :style="MONO">{{ p }}</n-tag>
          <n-text v-if="!(cfg.plugins || []).length" depth="3">无</n-text>
        </n-space>
      </n-descriptions-item>
      <n-descriptions-item v-if="backup.external" label="主库备份">
        PostgreSQL · 请在数据库服务中配置备份或使用 pg_dump
      </n-descriptions-item>
      <n-descriptions-item v-else-if="!errors.backup && !pending.backup" label="库备份">
        <n-space :size="6" align="center" wrap>
          <n-tag size="small" round :bordered="false"
            :type="backupStale ? 'error' : (backup.latest ? 'success' : 'default')">
            {{ !backup.interval ? '自动备份已关' : backup.latest
              ? (backupStale ? '已过期' : '正常') : '尚无备份' }}</n-tag>
          <n-text v-if="backup.latest" style="font-size:12px">
            上次 {{ relTime(backup.latest.mtime) }} · 共 {{ backup.count }} 份 ·
            {{ kf(backup.total_size || 0) }} 字节</n-text>
          <n-text v-if="backup.max_bytes!=null" style="font-size:12px">
            {{backup.max_bytes ? '保留容量上限 '+kf(backup.max_bytes)+' 字节' : '已停用新增备份'}}
            <template v-if="backup.partial_bytes"> · 暂存 {{kf(backup.partial_bytes)}} 字节</template>
          </n-text>
          <n-button size="tiny" secondary :loading="backingUp" :disabled="!!edits.system.length" @click="backupNow">
            立即备份</n-button>
        </n-space>
        <n-text depth="3" style="font-size:11px;display:block;margin-top:4px;word-break:break-all">
          {{ backup.dir }}
          <template v-if="backup.next_at"> · 下次到期 {{absTime(backup.next_at)}}</template>
          <template v-if="backup.interval"> · 每 {{ periodText(backup.interval) }}一份 · {{backup.keep ? "保留 "+backup.keep+" 份" : "全部保留"}}</template>
        </n-text>
      </n-descriptions-item>
    </n-descriptions>
    <n-text v-if="!backup.external" depth="3" style="font-size:11.5px;display:block;margin-top:12px">
      {{edits.system.length ? '请先保存备份设置，再执行手动备份。' : '手动备份使用当前已保存的保留份数。'}}
    </n-text>
  </n-card></section>

  <section v-show="section === 'rewards'"><n-card size="small" title="每日签到奖励">
    <template #header-extra><n-switch v-model:value="checkinForm.enabled" aria-label="开启每日签到"/></template>
    <p class="config-note">{{checkinForm.enabled?'开启时每位用户每天可领取一次。':'关闭后保留奖励区间，暂停领取。'}}</p>
    <n-grid :cols="'1 700:2'" :x-gap="14" :y-gap="14" responsive="self">
      <n-gi>
        <n-form-item label="最低奖励(美元)" :show-feedback="false"
          label-placement="top">
          <n-input-number v-model:value="checkinForm.min" :min="0.0001" :max="100"
            :step="0.01" :precision="4" style="width:100%">
            <template #prefix>$</template></n-input-number>
        </n-form-item>
        <n-text depth="3" style="font-size:11.5px;display:block;margin-top:5px">
          {{ src('checkin_min') }} · 环境变量默认
          \${{ Number(cfg.defaults && cfg.defaults.checkin_min || 0).toFixed(4) }}
        </n-text>
      </n-gi>
      <n-gi>
        <n-form-item label="最高奖励(美元)" :show-feedback="false"
          label-placement="top">
          <n-input-number v-model:value="checkinForm.max" :min="0.0001" :max="100"
            :step="0.01" :precision="4" style="width:100%">
            <template #prefix>$</template></n-input-number>
        </n-form-item>
        <n-text depth="3" style="font-size:11.5px;display:block;margin-top:5px">
          {{ src('checkin_max') }} · 环境变量默认
          \${{ Number(cfg.defaults && cfg.defaults.checkin_max || 0).toFixed(4) }}
        </n-text>
      </n-gi>
    </n-grid>
    <n-text depth="3" style="font-size:11.5px;display:block;margin-top:12px">
      用户每天按 UTC+8 日期领取一次,系统在这个区间内按 $0.0001 一档随机入账,
      每笔都记录在余额流水中。
    </n-text>
  </n-card></section>

  <section v-show="section === 'channels' && !errors.channels"><n-card size="small" title="渠道上下线">
    <template #header-extra><n-text depth="3" style="font-size:11.5px">
      保存后立即生效</n-text></template>
    <n-grid :cols="'1 560:2 1040:3'" :x-gap="12" :y-gap="12" responsive="self">
      <n-gi v-for="c in channels" :key="c.name">
        <div class="subpanel" style="padding:11px 13px">
          <n-space justify="space-between" align="center" :wrap="false">
            <div style="min-width:0">
              <div :style="[MONO, {fontSize:'13px',fontWeight:600}]">
                {{ c.name }}</div>
              <n-text depth="3" style="font-size:11.5px">
                {{ c.models.length }} 个模型 ·
                {{ c.kind === 'generation' ? '图/视频生成' : '对话' }}</n-text>
            </div>
            <n-switch size="small" :value="!c.disabled"
              :loading="busyCh === c.name"
              @update:value="(v) => setChannel(c.name, v)"/>
          </n-space>
        </div>
      </n-gi>
    </n-grid>
    <n-text depth="3" style="font-size:11.5px;display:block;margin-top:12px">
      渠道下线后，该渠道退出用户路由。仍有其他渠道的型号可以继续展示，账号与配置保留。
      当前 {{ src('disabled_channels') }}
      <n-button v-if="isDb('disabled_channels')" text type="primary"
        style="font-size:11.5px"
        @click="resetKey('disabled_channels', '渠道开关')">恢复默认</n-button>
    </n-text>
  </n-card></section>

  <section v-if="section === 'payment'" class="console-page-stack">
    <n-card size="small" title="在线支付">
      <template #header-extra><n-switch aria-label="启用在线支付" v-model:value="pay.payment_enabled"/></template>
      <p class="config-note">关闭后停止新的外部支付和续付，保留已有订单的回调与查单。钱包余额支付由套餐开关控制。</p>
      <div class="config-fields config-three">
        <n-form-item label="公网回调地址" label-placement="top"><n-input v-model:value="pay.site_url" placeholder="https://pay.example.com"/></n-form-item>
        <n-form-item label="单笔最低充值（美元）" label-placement="top"><n-input-number style="width:100%" v-model:value="pay.min_topup" :min="0.5" :max="10000" :precision="2"/></n-form-item>
        <n-form-item label="人民币汇率（1 美元）" label-placement="top"><n-input-number style="width:100%" v-model:value="pay.epay_usd_rate" :min="1" :max="50"/></n-form-item>
      </div>
      <p class="config-note">已确认的订单按原汇率收款。<a href="#/admin?tab=catalog">商品与收银</a> · <a href="#/admin?tab=settings&section=features">管理充值和套餐开关</a></p>
    </n-card>
    <n-card size="small" title="支付渠道">
      <div v-for="p in paymentChannels" :key="p.id" class="merchant-settings">
        <div class="config-toggle">
          <div class="heading-line"><strong>{{p.name}}</strong><InfoTip :label="p.name+'说明'">{{p.note}}</InfoTip></div>
          <n-space align="center">
            <n-button size="small" secondary @click="merchant=merchant===p.id?'':p.id">{{merchant===p.id?'收起':'配置'}}</n-button>
            <n-switch :aria-label="'启用'+p.name" :value="pay.payment_providers.includes(p.id)" @update:value="v=>toggleProvider(p.id,v)"/>
          </n-space>
        </div>
        <div v-if="merchant===p.id">
          <div class="config-fields">
            <n-form-item v-for="k in p.fields" :label="labels[k]" :key="k" label-placement="top">
              <n-input v-model:value="pay[k]" :type="secret(k)?'password':'text'" :input-props="{autocomplete:'new-password'}"
                :placeholder="cfg[k+'_set']?'已配置，留空保留原值':'请输入'+labels[k]" :show-password-on="secret(k)?'click':undefined"/>
            </n-form-item>
          </div>
          ${Ext.paymentSettings || ''}
          <div class="config-note" style="overflow-wrap:anywhere">通知地址 {{pay.site_url || 'https://站点域名'}}/pay/notify/{{p.id}}</div>
        </div>
      </div>
      <div v-if="popts.length"><n-divider>扩展渠道</n-divider>
        <n-checkbox v-for="p in popts" :key="p.value" :checked="pay.payment_providers.includes(p.value)" @update:checked="v=>toggleProvider(p.value,v)">{{p.label}}</n-checkbox>
      </div>
    </n-card>
  </section>

  <MailCenter v-if="section==='mail'" v-model:tab="mailTab" :cfg="cfg" :dirty="mailDirty"><n-card size="small" title="邮件设置(SMTP)">
    <template #header-extra><n-space :size="8" align="center">
      <n-tag size="small" round :bordered="false"
        :type="cfg.mail_configured ? 'success' : 'warning'">
        {{ cfg.mail_enabled===false?'已暂停':cfg.mail_configured ? '已配置' : '未配置' }}</n-tag>
      <n-switch v-if="'mail_enabled' in cfg" v-model:value="mail.mail_enabled" aria-label="邮件发送"/>
    </n-space></template>
    <p class="config-note">关闭后将暂停注册邮件、绑定邮箱、密码找回和通知。</p>
    <n-grid :cols="'1 700:2 1100:4'" :x-gap="14" :y-gap="14" responsive="self">
      <n-gi :span="2">
        <n-form-item label="SMTP 主机" :show-feedback="false" label-placement="top">
          <n-input v-model:value="mail.smtp_host" placeholder="smtp.example.com"/>
        </n-form-item>
        <n-text depth="3" style="font-size:11.5px;display:block;margin-top:5px">
          {{ src('smtp_host') }}
          <n-button v-if="isDb('smtp_host')" text type="primary" style="font-size:11.5px"
            @click="resetKey('smtp_host', 'SMTP 主机')">恢复默认</n-button>
        </n-text>
      </n-gi>
      <n-gi>
        <n-form-item label="端口" :show-feedback="false" label-placement="top">
          <n-input-number v-model:value="mail.smtp_port" :min="1" :max="65535"
            :precision="0" style="width:100%"/>
        </n-form-item>
        <n-text depth="3" style="font-size:11.5px;display:block;margin-top:5px">
          {{ src('smtp_port') }}
          <n-button v-if="isDb('smtp_port')" text type="primary" style="font-size:11.5px"
            @click="resetKey('smtp_port', 'SMTP 端口')">恢复默认</n-button>
        </n-text>
      </n-gi>
      <n-gi>
        <n-form-item label="加密方式" :show-feedback="false" label-placement="top">
          <n-select v-model:value="mail.smtp_security" :options="[
            {label:'SSL(465)',value:'ssl'},{label:'STARTTLS(587)',value:'starttls'},
            {label:'不加密(25)',value:'none'}]"/>
        </n-form-item>
        <n-text depth="3" style="font-size:11.5px;display:block;margin-top:5px">
          {{ src('smtp_security') }}</n-text>
      </n-gi>
      <n-gi :span="2">
        <n-form-item label="登录用户名" :show-feedback="false" label-placement="top">
          <n-input v-model:value="mail.smtp_user" placeholder="通常就是发件邮箱;留空 = 不登录"/>
        </n-form-item>
        <n-text depth="3" style="font-size:11.5px;display:block;margin-top:5px">
          {{ src('smtp_user') }}</n-text>
      </n-gi>
      <n-gi :span="2">
        <n-form-item label="密码 / 授权码" :show-feedback="false" label-placement="top">
          <n-input v-model:value="mail.smtp_pass" type="password" show-password-on="click"
            :placeholder="cfg.smtp_pass_set ? '已设置,留空表示不修改' : '未设置'"/>
        </n-form-item>
        <n-text depth="3" style="font-size:11.5px;display:block;margin-top:5px">
          {{ src('smtp_pass') }}
          <n-button v-if="isDb('smtp_pass')" text type="primary" style="font-size:11.5px"
            @click="resetKey('smtp_pass', 'SMTP 密码')">恢复默认</n-button>
          · 只写不读。QQ / 163 这类邮箱填的是「授权码」不是登录密码。
        </n-text>
      </n-gi>
      <n-gi :span="2">
        <n-form-item label="发件地址" :show-feedback="false" label-placement="top">
          <n-input v-model:value="mail.smtp_from" placeholder="no-reply@example.com"/>
        </n-form-item>
        <n-text depth="3" style="font-size:11.5px;display:block;margin-top:5px">
          {{ src('smtp_from') }}
          <n-button v-if="isDb('smtp_from')" text type="primary" style="font-size:11.5px"
            @click="resetKey('smtp_from', '发件地址')">恢复默认</n-button>
          · 多数服务商要求它与登录账号一致。
        </n-text>
      </n-gi>
      <n-gi>
        <n-form-item label="发件人显示名" :show-feedback="false" label-placement="top">
          <n-input v-model:value="mail.smtp_from_name" placeholder="可空"/>
        </n-form-item>
      </n-gi>
      <n-gi>
        <n-form-item label="站点名（官网、控制台和邮件）" :show-feedback="false" label-placement="top">
          <n-input v-model:value="mail.site_name" placeholder="bit-api"/>
        </n-form-item>
        <n-text depth="3" style="font-size:11.5px;display:block;margin-top:5px">
          {{ src('site_name') }}</n-text>
      </n-gi>
    </n-grid>
  </n-card></MailCenter>
    </div>
    <div v-if="drafts[section] && (section!=='mail'||mailTab==='send') && (section!=='gateway'||cfg.default_output_tokens!=null) && (cfg.sms_providers || !['sms','verification','system'].includes(section))" class="admin-savebar">
      <div role="status"><span v-if="issues" class="admin-error">{{issues}}</span>
        <span v-else-if="activeKeys.length">{{activeKeys.length}} 项修改未保存</span><span v-else>与当前配置一致</span></div>
      <n-button secondary :disabled="busy" @click="discard">{{activeKeys.length?'放弃修改':'重新载入'}}</n-button>
      <n-button type="primary" :disabled="!activeKeys.length || !!issues" :loading="busy" @click="review">核对并保存</n-button>
    </div>
  </div>
</div>
</Load>`,
  };

  /* ---------------- 分组管理 ---------------- */

  const NEW_GROUP = () => ({ name: "", rate_multiplier: 1, user_rates:{}, key_access:"exclusive", key_user_ids:[], account_ids:[],
    status: "disabled", billing_policy: "balance", concurrency_limit: 0, daily_limit: 0, weekly_limit: 0,
    monthly_limit: 0, limit_unit: "requests", notes: "", plaza_line: "", plaza_notice: "" });

  async function adminGroups() {
    const { groups } = await api("GET", "/admin/groups");
    for (const group of groups) {
      P.restoreRecordIds(group, ["id"]);
      P.restoreMemberIds(group);
    }
    return groups;
  }
  const Groups = {
    components: listComponents,
    setup() {
      const rows = ref([]);
      const chans = ref([]);
      const show = ref(false);
      const busy = ref(false);
      const g = reactive(NEW_GROUP());
      const plazaLines = computed(() => [...new Set(rows.value.filter(r => r.key_access === "public" && r.plaza_line).map(r => r.plaza_line))]);
      const modes=[{label:"公开",value:"public"},{label:"专属",value:"exclusive"}];
      const states=[{label:"已启用",value:"active"},{label:"已停用",value:"disabled"}];
      const panel=ref("edit"), grantPage=ref(1), grantSearch=ref("");
      const params=adminParams(), focus=P.userIdValue(params.get("account")), target=P.userIdValue(params.get("user"));
      let initial=true, revision=0;
      const bound=ref([]), linking=ref(false), readError=ref("");
      const original=ref(null), copiedFrom=ref("");
      const conflict=ref("");
      const dirty=computed(()=>show.value && JSON.stringify(g)!==JSON.stringify(original.value));
      P.useAdminDraftGuard(dirty);
      const close=()=>{
        if(busy.value || dirty.value && !window.confirm("放弃尚未保存的分组修改？"))return;
        ++revision;
        show.value=false;
      };
      const lookup=(field,path,kind,label)=>{
        const options=ref([]),loading=ref(false);
        let seq=0;
        const merge=items=>{
          const keep=new Set(g[field]);
          const map=new Map(options.value.filter(o=>keep.has(o.value) || (kind==="users" && Object.hasOwn(g.user_rates,o.value))).map(o=>[o.value,o]));
          for(const row of items) {
            if(typeof row.id!=="string")P.restoreRecordIds(row, ["id"]);
            const blocked=kind==="accounts" ? !canBindAccount(row) : row.status==="deleted";
            map.set(row.id,{value:row.id,label:label(row)+(blocked?(kind==="accounts"?" · 渠道未开放此组":" · 已注销"):""),disabled:blocked});
          }
          for(const value of g[field])if(!map.has(value))map.set(value,{value,label:"#"+value});
          options.value=[...map.values()];
        };
        const search=async term=>{
          const token=++seq;
          loading.value=true;
          try{
            const query=term?.trim();
            const id=kind==="users"?P.userLookup(query||"", { allowLarge:true }):null;
            const r=await api("GET",path+qs({q:id?null:query,user_id:id,limit:40}));
            if(seq===token)merge(r[kind]);
          }catch(e){if(seq===token)msg.error(e.message);}
          finally{if(seq===token)loading.value=false;}
        };
        return reactive({options,loading,search,merge,reset:items=>{++seq;loading.value=false;options.value=[];merge(items);}});
      };
      const accounts=lookup("account_ids","/admin/pool","accounts",a=>(a.name||a.identity)+" · "+a.channel+" #"+a.id);
      const users=lookup("key_user_ids","/admin/users","users",u=>(u.email || u.display_name || "用户")+" #"+u.id);
      const grantOptions=computed(()=>{
        const selected=new Set(g.key_user_ids);
        return users.options.filter(o=>!selected.has(o.value));
      });
      const members=computed(()=>{
        const labels=new Map(users.options.map(o=>[o.value,o.label]));
        const query=grantSearch.value.trim().toLowerCase();
        return g.key_user_ids.map(id=>({id,label:labels.get(id)||"#"+id}))
          .filter(row=>row.label.toLowerCase().includes(query));
      });
      const grantSize=10;
      const visibleMembers=computed(()=>members.value.slice((grantPage.value-1)*grantSize,grantPage.value*grantSize));
      watch(grantSearch,()=>{grantPage.value=1;});
      const addUser=id=>{
        if(id==null || g.status!=="active" || g.key_user_ids.includes(id))return;
        g.key_user_ids.unshift(id);
        grantSearch.value="";grantPage.value=1;
      };
      const revokeUser=id=>{
        g.key_user_ids=g.key_user_ids.filter(v=>v!==id);
        grantPage.value=Math.min(grantPage.value, Math.ceil(members.value.length/grantSize)||1);
      };
      const channel=ref(null), selecting=ref(false);
      const allowsGroup=c=>!c?.group_ids || c.group_ids.includes(editing.value?.id);
      const canBindAccount=row=>!(row.managed || row.can_map_models && row.channel_type!=="gpt") ||
        allowsGroup(chans.value.find(c=>c.channel===row.channel));
      const channelOptions=computed(()=>chans.value.map(c=>{
        const total=allowsGroup(c)?c.total:c.total-c.managed;
        return {value:c.channel,label:c.channel+(total?" · "+total+" 个账号":" · 渠道未开放此组"),disabled:!total};
      }));
      const pickChannel=async add=>{
        if(!channel.value || selecting.value || linking.value || busy.value)return;
        const token=revision;
        selecting.value=true;
        try {
          const result=await api("GET","/admin/groups/accounts"+qs({channel:channel.value}));
          if(token!==revision || !show.value)return;
          const entries=add?result.accounts.filter(canBindAccount):result.accounts;
          for(const item of entries)P.restoreRecordIds(item,["id"]);
          const selected=new Set(g.account_ids);
          const before=selected.size;
          for(const item of entries)if(add)selected.add(item.id);else selected.delete(item.id);
          g.account_ids=[...selected];
          accounts.merge(add?entries:[]);
          msg.info((add?"已选中 ":"已移除 ")+Math.abs(selected.size-before)+" 个账号，保存后生效");
        }catch(e){if(token===revision)msg.error(e.message);}
        finally{if(token===revision)selecting.value=false;}
      };
      const unbinding=computed(()=>{
        const selected=new Set(g.account_ids);
        return bound.value.some(id=>!selected.has(id));
      });
      const rateOptions=computed(()=>users.options.filter(o=>!Object.hasOwn(g.user_rates,o.value)));
      const rateRows=computed(()=>{
        const labels=new Map(users.options.map(o=>[String(o.value),o.label]));
        return Object.keys(g.user_rates).map(uid=>({uid,label:labels.get(uid)||"#"+uid,
          authorized:g.key_access!=="exclusive" || g.key_user_ids.includes(P.userIdValue(uid))}));
      });
      const addRate=uid=>{if(uid!=null)g.user_rates[uid]=g.rate_multiplier??1;};
      const removeRate=uid=>{delete g.user_rates[uid];};
      const readBindings=async row=>{
        const token=++revision;
        channel.value=null;selecting.value=false;
        linking.value=true;readError.value="";
        try{
          const r=row?await api("GET","/admin/groups/"+row.id+"/bindings"):{accounts:[],users:[]};
          if(token!==revision)return;
          bound.value=r.accounts.map(a=>{P.restoreRecordIds(a,["id"]);return a.id;});
          g.account_ids=[...new Set([...bound.value,...(focus && !row && !copiedFrom.value?[focus]:[])])];
          if(original.value)original.value.account_ids=[...g.account_ids];
          accounts.reset(r.accounts);users.reset(r.users);
          if(panel.value==="edit")void accounts.search(focus?String(focus):"");
          if(panel.value!=="edit" || target && !row)void users.search(target?"#"+target:"");
        }catch(e){if(token===revision)readError.value=e.message;}
        finally{if(token===revision)linking.value=false;}
      };
      /* null = 新建,否则是正在改的那一行。一套表单两用,免得建组和改组
         两份几乎一样的字段各写一遍、加字段时漏掉一边。 */
      const editing = ref(null);
      const s = useFetch(() => Promise.all([
        adminGroups(), api("GET", "/admin/groups/accounts"),
      ]).then((r) => {
        rows.value = r[0];
        chans.value = r[1].channels || [];
        if(initial) {
          initial=false;
          const edit=rows.value.find(row=>String(row.id)===params.get("edit"));
          if(edit)openEdit(edit);
          else if(focus || target)openNew();
        }
      }));

      const editorTitle=computed(()=>panel.value==="access"?"用户授权 · "+g.name:
        panel.value==="rates"?"专属倍率 · "+g.name:
        editing.value?"编辑分组 · "+editing.value.name:focus&&!copiedFrom.value?"新建分组并绑定账号 #"+focus:"新建分组");
      const willAuthorize=computed(()=>panel.value==="edit" && g.status==="active" && g.key_access==="exclusive" &&
        !g.key_user_ids.length && (!editing.value || editing.value.key_access==="public" || editing.value.status!=="active"));
      const saveLabel=computed(()=>panel.value==="access"?"保存授权":panel.value==="rates"?"保存倍率":
        willAuthorize.value?"保存并授权用户":editing.value?"保存修改":g.status==="active" && g.key_access==="exclusive" && g.key_user_ids.length?"创建并授权此用户":"创建分组");
      const patch = (row, fields, okText) =>
        api("PATCH", "/admin/groups/" + row.id, {...fields,expected_config_version:row.config_version})
          .then(() => { msg.success(okText || "已更新"); return s.reload(); })
          .catch((e) => { msg.error(e.message); return s.reload(); });

      const openNew = (source=null) => {
        Object.assign(g, NEW_GROUP());
        conflict.value="";
        panel.value="edit";
        copiedFrom.value=source?.name || "";
        if(source) {
          g.name=Array.from(source.name).slice(0,61).join("")+" 副本";
          for(const field of ["billing_policy","rate_multiplier","concurrency_limit","daily_limit","weekly_limit",
            "monthly_limit","limit_unit","key_access","notes"])g[field]=source[field]??g[field];
        }
        if(target && !source){g.status="active";g.key_user_ids=[target];}
        editing.value = null;
        original.value={...g,key_user_ids:[...g.key_user_ids],user_rates:{...g.user_rates}};
        show.value = true;
        void readBindings(null);
      };
      const openEdit = (row, mode="edit") => {
        conflict.value="";
        panel.value=mode;grantPage.value=1;grantSearch.value="";
        Object.assign(g, NEW_GROUP(), {
          name: row.name,
          status:row.status, key_access:row.key_access, key_user_ids:[...row.key_user_ids],
          rate_multiplier: row.rate_multiplier ?? 1,
          user_rates:{...row.user_rates},
          billing_policy: row.billing_policy || "free",
          concurrency_limit: row.concurrency_limit || 0,
          daily_limit: row.daily_limit || 0,
          weekly_limit: row.weekly_limit || 0,
          monthly_limit: row.monthly_limit || 0,
          limit_unit: row.limit_unit || "requests",
          notes: row.notes || "",
          plaza_line: row.plaza_line || "",
          plaza_notice: row.plaza_notice || "",
        });
        copiedFrom.value="";
        editing.value = row;
        original.value={...g,key_user_ids:[...g.key_user_ids],user_rates:{...g.user_rates}};
        show.value = true;
        void readBindings(row);
      };

      const reloadEditor=async()=>{
        const id=editing.value?.id;
        close();
        if(show.value)return;
        await s.reload();
        if(s.error.value || show.value)return;
        if(id==null)return openNew();
        const latest=rows.value.find(r=>r.id===id);
        if(latest)openEdit(latest,panel.value==="access" && latest.key_access!=="exclusive" ? "edit" : panel.value);
        else msg.warning("分组已不存在");
      };
      const submit = async () => {
        if(linking.value || selecting.value || readError.value || busy.value)return;
        const row=editing.value;
        const body={expected_config_version:row?.config_version};
        if(panel.value==="access"){
          body.key_user_ids=g.key_user_ids;
          body.expected_key_user_ids=row.key_user_ids;
        }else if(panel.value==="rates"){
          body.user_rates=Object.fromEntries(Object.entries(g.user_rates).filter(([,v])=>v!=null));
          body.expected_user_rates=row.user_rates;
        }else{
          if(!g.name.trim())return msg.warning("请填写分组名");
          if(g.key_access==="public"){
            body.plaza_line=g.plaza_line.trim();
            if(Array.from(body.plaza_line).length>60)return msg.warning("广场线路最多 60 个字符");
          }
          Object.assign(body,{
            name:g.name.trim(), status:g.status, key_access:g.key_access,
            expected_key_user_ids:row?.key_user_ids||[],
            account_ids:g.account_ids,expected_account_ids:bound.value,
            rate_multiplier:Number(g.rate_multiplier??1),billing_policy:g.billing_policy,
            concurrency_limit:Number(g.concurrency_limit)||0, daily_limit:Number(g.daily_limit)||0,
            weekly_limit:Number(g.weekly_limit)||0, monthly_limit:Number(g.monthly_limit)||0,
            limit_unit:g.limit_unit,notes:g.notes.trim(),plaza_notice:g.plaza_notice.trim(),
          });
          if(!row)body.key_user_ids=g.key_access==="exclusive" && g.status==="active"?g.key_user_ids:[];
        }
        const authorize=willAuthorize.value;
        busy.value=true;
        try {
          const saved=row?await api("PATCH","/admin/groups/"+row.id,body):await api("POST","/admin/groups",body);
          msg.success(row?"已保存":"分组已创建");
          show.value=false;
          editing.value=null;
          const token=++revision;
          await s.reload();
          if(authorize && token===revision && !show.value){
            P.restoreRecordIds(saved,["id"]);
            const latest=rows.value.find(r=>r.id===(row?.id??saved.id));
            if(!s.error.value && latest?.key_access==="exclusive" && latest.status==="active")openEdit(latest,"access");
            else msg.warning("请刷新列表后从「用户授权」继续");
          }
        }catch(e){
          if(e.status===409)conflict.value=e.message;
          else msg.error(e.message);
        }finally{busy.value=false;}
      };

      const del = (row) => dlg.confirm({ type:"error",
        title: "删除分组「" + row.name + "」",
        content: "删除后无法恢复，分组专属定价也将一并删除。如需暂停访问，请停用分组。",
        positiveText: "删除", negativeText: "取消",
        onPositiveClick: () => api("DELETE", "/admin/groups/" + row.id, {expected_config_version:row.config_version})
          .then(() => { msg.success("分组已删除"); return s.reload(); })
          .catch((e) => { msg.error(e.message); if(e.status===409)return s.reload(); }),
      });

      const filters = [
        { key:"key_access",placeholder:"可见范围",options:modes,read:r=>r.key_access },
        { key:"status",placeholder:"全部状态",options:states },
        { key:"billing_policy",placeholder:"计费策略",options:POLICY_OPTS,read:r=>r.billing_policy || "free" },
      ];
      const searchText=r=>[r.name,"#"+r.id,r.notes,r.key_access==="public"?r.plaza_line:"",r.plaza_notice,...Object.keys(r.account_channels||{})].join(" ");
      const accountSummary=r=>{
        const list=Object.entries(r.account_channels||{});
        const count=list.reduce((total,[,n])=>total+n,0);
        return count?pair(count+" 个",list.map(([name,n])=>name+" ×"+n).join("、")):statusDot("未绑定","negative");
      };
      const cols = [
        { title:"分组",key:"name",cell:"al-main",render:r=>pair(h("strong",{title:r.name},r.name),r.notes||"#"+r.id) },
        { title:"可见范围",key:"key_access",width:"94px",render:r=>{
          const exclusive=r.key_access==="exclusive";
          return pair(h("span",{class:["group-scope",{exclusive}]},exclusive?"专属":"公开"),exclusive?r.key_user_ids.length+" 人授权":null);
        }},
        { title:"计费策略",key:"billing_policy",width:"127px",
          render:r=>h(naive.NSelect,{size:"small",value:r.billing_policy||"free","aria-label":r.name+" 计费策略",
            options:POLICY_OPTS,consistentMenuWidth:false,onUpdateValue:v=>patch(r,{billing_policy:v},"计费策略已改为 "+(POLICY[v]||v))}) },
        { title:"倍率",key:"rate_multiplier",width:"10%",render:r=>{
          const count=Object.keys(r.user_rates||{}).length;
          return pair("×"+r.rate_multiplier,count?count+" 人专属":null);
        }},
        { title:"绑定账号",key:"account_channels",width:"15%",render:accountSummary },
        { title:"并发上限",key:"concurrency_limit",width:"12%",render:r=>pair(r.concurrency_limit?nf(r.concurrency_limit):"不限",
          r.billing_policy==="quota"?"日/周/月 "+[r.daily_limit,r.weekly_limit,r.monthly_limit].map(n=>n?nf(n):"∞").join("/")+(r.limit_unit==="tokens"?" Token":" 次"):null) },
        { title:"状态",key:"status",width:"76px",render:r=>h(naive.NSwitch,{size:"small",value:r.status==="active",
          "aria-label":"启用 "+r.name,onUpdateValue:v=>patch(r,{status:v?"active":"disabled"},v?"已启用":"已停用")}) },
        { ...actionCol(r=>rowActions(r.name,()=>openEdit(r),[
          {label:"模型与分组价",icon:"tag",run:()=>{location.hash=adminLink("models",{group_id:r.id});}},
          !r.is_default && {label:"删除",icon:"trash",danger:true,run:()=>del(r)},
        ],[
          {label:"复制",run:()=>openNew(r)},
          r.key_access==="exclusive" && {label:"用户授权",short:"授权",run:()=>openEdit(r,"access")},
          {label:"专属倍率",short:"倍率",run:()=>openEdit(r,"rates")},
        ])),width:"246px" },
      ];
      return Object.assign({ rows, cols, filters, searchText, show, busy, g, plazaLines, editing, submit,
        openNew, close, copiedFrom, conflict, reloadEditor, channel, channelOptions, selecting, pickChannel, unbinding, rateOptions, rateRows, addRate, removeRate,
        panel, openEdit, editorTitle, saveLabel, target, states, grantOptions, grantPage, grantSearch, grantSize, visibleMembers, members,
        addUser, revokeUser, POLICY_OPTS, modes,accounts,users,linking,readError,readBindings,bound,focus }, s);
    },
    template: `
<Load :loading="loading" :error="error" :on-retry="reload">
<AdminIntro title="分组管理" note="模型跟随绑定的上游账号。可按渠道批量选择账号，并为指定用户设置专属倍率。">
  <n-button secondary tag="a" href="#/admin?tab=pool">号池管理</n-button>
  <n-button secondary :loading="loading" @click="reload">刷新</n-button>
  <n-button type="primary" @click="openNew()">＋ 新建分组</n-button>
</AdminIntro>
<AdminList class="group-directory" title="全部分组" :rows="rows" :columns="cols" :filters="filters" :search-text="searchText"
  placeholder="搜索名称、编号、说明、线路或渠道" empty="暂无分组">
  <template #summary>
    <span>公开 <b>{{ rows.filter(r => r.key_access==='public').length }}</b></span>
    <span>专属 <b>{{ rows.filter(r => r.key_access==='exclusive').length }}</b></span>
  </template>
</AdminList>
<AdminEditor :show="show" @update:show="v=>{if(!v)close()}" :wide="panel==='edit'" :title="editorTitle"
  :busy="busy" :disabled="selecting || linking || !!readError" :action="saveLabel" @submit="submit">
  <n-alert v-if="conflict" type="warning" :show-icon="false" role="alert">
    {{conflict}} <n-button text type="primary" :disabled="busy" @click="reloadEditor">放弃修改并重新读取</n-button>
  </n-alert>
  <p v-if="readError" class="channel-model-error">{{readError}} <button class="channel-action" @click="readBindings(editing)">重试</button></p>
  <section v-if="panel==='access'" class="ae-block">
    <h3>已授权 {{g.key_user_ids.length}} 人</h3>
    <small v-if="g.status!=='active'" class="ae-warn">分组已停用，当前仅可撤销授权。</small>
    <n-select v-else :value="null" @update:value="addUser" filterable remote :loading="users.loading || linking" :disabled="linking || !!readError"
      :options="grantOptions" @search="users.search" aria-label="添加授权用户" placeholder="按邮箱、昵称或用户编号添加"/>
    <small>保存后生效。撤销授权后，该用户绑定此组的密钥将停止访问。</small>
    <n-input v-if="g.key_user_ids.length>grantSize || grantSearch" v-model:value="grantSearch" clearable placeholder="搜索已授权用户"/>
    <div v-for="member in visibleMembers" :key="member.id" class="group-member">
      <span>{{member.label}}</span>
      <n-button text type="error" :disabled="linking" :aria-label="'撤销授权 '+member.id" @click="revokeUser(member.id)">撤销授权</n-button>
    </div>
    <n-empty v-if="!members.length && !linking && !readError" :description="grantSearch?'未找到匹配的用户':'尚未授权用户'"/>
    <n-pagination v-if="members.length>grantSize" v-model:page="grantPage" simple :item-count="members.length" :page-size="grantSize"/>
  </section>
  <template v-if="panel==='edit'">
  <n-alert v-if="copiedFrom" type="info" :show-icon="false">已复制「{{copiedFrom}}」的可见范围、计费策略和限额。副本默认停用，请重新绑定账号并设置授权、专属价格和广场展示信息。</n-alert>
  <section class="ae-block">
    <h3>基本信息</h3>
    <div class="ae-grid">
      <label>分组名<n-input v-model:value="g.name" :maxlength="64" :disabled="!!editing" placeholder="创建后不可修改"/></label>
      <label>可见范围<n-select v-model:value="g.key_access" :disabled="!!target && !editing && !copiedFrom" aria-label="可见范围" :options="modes"/></label>
      <label>计费策略<n-select v-model:value="g.billing_policy" :options="POLICY_OPTS"/></label>
      <label>状态<n-select v-model:value="g.status" aria-label="分组状态" :options="states"/></label>
      <small v-if="g.key_access==='public'" class="ae-warn ae-full">启用后所有用户均可选择此组。改为公开会清空原授权名单。</small>
      <small v-else class="ae-full">仅已授权用户可选择此组。{{g.status==='disabled'?'启用分组后可以添加授权。':'撤销授权后，绑定此组的密钥将停止访问。'}}</small>
      <div v-if="target && !editing && !copiedFrom && g.key_user_ids.length" class="ae-full group-member">
        <span>{{g.status==='active'?'将授权给':'停用时不会授权给'}} {{users.options.find(o=>o.value===target)?.label || '#'+target}}</span>
        <n-button text @click="revokeUser(target)">移除</n-button>
      </div>
      <label class="ae-full">分组说明<n-input v-model:value="g.notes" placeholder="选填，方便在后台区分不同用途"/></label>
      <label v-if="g.key_access==='public'" class="ae-full">广场线路
        <n-input v-model:value="g.plaza_line" :maxlength="60" show-count
          :count-graphemes="text => Array.from(text).length" :input-props="{'aria-label':'广场线路',list:'group-plaza-lines'}"
          placeholder="选填，留空按分组名独立展示"/>
        <datalist id="group-plaza-lines"><option v-for="line in plazaLines" :key="line" :value="line"></option></datalist>
        <small>线路名对游客可见。多个公开分组填写同一线路名，用户就能在该线路下切换分组。</small>
      </label>
      <label class="ae-full">模型广场提示
        <n-input v-model:value="g.plaza_notice" type="textarea" :rows="2" :maxlength="500" show-count
          :count-graphemes="text => Array.from(text).length" :input-props="{'aria-label':'模型广场提示'}"
          placeholder="选填，可说明适用模型、峰值并发或使用建议"/>
        <small>{{g.key_access==='public'?'登录用户在模型广场选中该分组后可见。':'专属分组不在公开线路中展示。'}}清空后保存即可移除。</small>
      </label>
    </div>
  </section>
  <section class="ae-block">
    <h3>绑定上游账号 <small>已选 {{g.account_ids.length}} 个</small></h3>
    <div class="group-account-row">
      <n-select v-model:value="channel" filterable clearable :options="channelOptions" aria-label="批量选择渠道" placeholder="按渠道批量选择" :disabled="linking || selecting || !!readError"/>
      <n-button secondary type="primary" :disabled="!channel || linking || !!readError" :loading="selecting" @click="pickChannel(true)">全选此渠道</n-button>
      <n-button secondary :disabled="!channel || !g.account_ids.length || linking || selecting || !!readError" @click="pickChannel(false)">移除此渠道</n-button>
    </div>
    <n-select v-model:value="g.account_ids" multiple clearable filterable remote :loading="accounts.loading || linking" :disabled="linking || selecting || !!readError"
      :options="accounts.options" @search="accounts.search" aria-label="绑定上游账号" placeholder="搜索账号名称、标识或编号" max-tag-count="responsive"/>
    <small :class="{'ae-warn':!g.account_ids.length}">{{g.account_ids.length?'模型随所选账号的映射更新。批量选择只包含渠道当前允许绑定的账号。':'没有绑定账号，该组将没有可用模型。'}}</small>
    <small v-if="unbinding" class="ae-warn">移除账号最后一个分组会暂停该账号的调度。</small>
  </section>
  <section class="ae-block">
    <h3>用量限制 <small>上限填 0 表示不限</small></h3>
    <div class="ae-grid">
      <label>计费倍率<n-input-number v-model:value="g.rate_multiplier" :min="0" :step="0.1"/></label>
      <label>每用户并发上限<n-input-number v-model:value="g.concurrency_limit" :min="0" :precision="0"/></label>
    </div>
    <div class="ae-grid ae-four">
      <label>限额口径<n-select v-model:value="g.limit_unit" :options="[
        {label:'请求次数',value:'requests'},{label:'Token',value:'tokens'}]"/></label>
      <label v-for="(name,key) in {daily_limit:'日限额',weekly_limit:'周限额',monthly_limit:'月限额'}" :key="key">
        {{ name }}<n-input-number v-model:value="g[key]" :min="0" :show-button="false"/>
      </label>
    </div>
    <small v-if="g.billing_policy!=='quota'">日、周、月限额仅在「额度限额」策略下生效。</small>
  </section>
  </template>
  <section v-if="panel==='rates'" class="ae-block">
    <h3>用户专属倍率 <small>分组默认 ×{{g.rate_multiplier ?? 1}}</small></h3>
    <n-select filterable remote :loading="users.loading || linking" :disabled="linking || !!readError" :value="null"
      :options="rateOptions" @search="users.search" aria-label="添加专属倍率用户" placeholder="搜索用户，为其单独设置倍率" @update:value="addRate"/>
    <div class="group-rate-row" v-for="r in rateRows" :key="r.uid">
      <span>{{r.label}}<small class="ae-warn" v-if="!r.authorized">尚未授权使用此组</small></span>
      <n-input-number v-model:value="g.user_rates[r.uid]" :aria-label="'专属倍率 '+r.uid" :min="0" :show-button="false" placeholder="跟随分组">
        <template #prefix>×</template>
      </n-input-number>
      <n-button text :aria-label="'移除专属倍率 '+r.uid" @click="removeRate(r.uid)">移除</n-button>
    </div>
    <small>专属倍率替代分组倍率，留空或移除后恢复默认。设置倍率不会自动授权。</small>
  </section>
</AdminEditor>
</Load>`,
  };
  const adminParams = () => new URLSearchParams(location.hash.split("?")[1] || "");
  const adminLink = (tab, params) => {
    if ((tab === "users" || tab === "api-keys") && params?.user_id != null && !P.userIdValue(params.user_id)) return null;
    return "#/" + P.adminPath(tab, params);
  };
  const rateText = (p, mult = 1) => {
    if (!p) return "缺少价格";
    const value = (v) => "$" + Number(((v || 0) * mult).toPrecision(9));
    if (p.billing_mode === "free") return "免费";
    if (p.billing_mode === "per_request") return value(p.per_request_price) + " / 次";
    const image=p.price_rules?.image_tokens;
    if(image)return "文字入 "+value(p.input_price)+" · 图片入 "+value(image.input_price)+" · 图片出 "+value(p.output_price)+" / 1M";
    return value(p.input_price) + " → " + value(p.output_price) + " / 1M";
  };
  const CatalogHistory = {
    props: ["kind", "target"],
    setup(props) {
      const changes = ref([]), more = ref(true), loading = ref(false);
      const read = async () => {
        if (loading.value || !more.value) return;
        loading.value = true;
        try {
          const args = { kind: props.kind, limit: 10 };
          if (props.target) args.target = props.target;
          if (changes.value.length) args.before = changes.value.at(-1).id;
          const r = await api("GET", "/admin/catalog/history?" + new URLSearchParams(args));
          P.restoreRowIds(r.changes, ["id","actor_id"]);
          for (const change of r.changes) {
            for (const row of [change.before, change.after]) {
              if (row?.group_id_str != null) P.restoreRecordIds(row, ["group_id"]);
              if (row?.excluded_groups_str != null) P.restoreIdList(row, "excluded_groups");
            }
          }
          changes.value.push(...r.changes);
          more.value = r.changes.length === 10;
        } catch (e) { msg.error(e.message); }
        finally { loading.value = false; }
      };
      const labels = { excluded_groups:"排除分组 ID",model_pattern:"匹配型号",title: "展示名", description: "介绍", provider: "供应商", featured: "推荐",
        published: "上架", display_order: "排序值", replacement: "替代型号", disabled_channels: "暂停渠道", group_id: "分组 ID", billing_mode: "计费模式",
        input_price: "输入", output_price: "输出", cache_read_price: "缓存读", cache_write_price: "缓存写", cache_write_1h_price: "1 小时缓存写",
        long_threshold: "阶梯阈值", long_input_price: "长输入", long_output_price: "长输出",
        long_cache_read_price: "长缓存读", long_cache_write_price: "长缓存写",
        per_request_price: "按次", notes: "备注", source_url: "报价链接", image_tokens:"图片输入 / 缓存读" };
      const field=(r,k)=>k==="image_tokens"||k==="cache_write_1h_price"?r?.price_rules?.[k]:r?.[k];
      const diff = (c) => Object.keys(labels).filter(k =>
        JSON.stringify(field(c.before,k)) !== JSON.stringify(field(c.after,k))).map(k => {
          const text = row => {
            if (!row) return "—";
            const v = field(row,k);
            if(k==="image_tokens" && v)return priceText(v.input_price)+" / "+priceText(v.cache_read_price);
            if (k === "group_id" && v == null) return "全局";
            if (k === "billing_mode") return MODE[v] || v;
            if (typeof v === "boolean") return v ? "是" : "否";
            if (Array.isArray(v)) return v.join("、") || "无";
            return v === "" || v == null ? "—" : v;
          };
          return labels[k] + "  " + text(c.before) + " → " + text(c.after);
        });
      Vue.onMounted(read);
      return { changes, more, loading, read, absTime, diff };
    },
    template: `<div class="catalog-history">
      <n-empty v-if="!loading && !changes.length" description="暂无变更记录"/>
      <article v-for="c in changes" :key="c.id">
        <b>{{ c.target }} · {{ !c.after ? '删除' : !c.before ? '新增' : '更新' }}</b>
        <div class="catalog-meta">{{ absTime(c.created_at) }} · 管理员 #{{ c.actor_id }} · 版本 {{ c.id }}</div>
        <div v-for="line in c.after?.changes" :key="line">{{ line }}</div>
        <div v-for="line in diff(c)" :key="line">{{ line }}</div>
      </article>
      <n-button v-if="more" secondary :loading="loading" @click="read">查看更多</n-button>
    </div>`,
  };

  const OfficialPicker = {
    components:{Ic:P.Ic},
    props:["model","upstream","selected","inline","multiplier"],
    emits:["apply","clear"],
    setup(props) {
      const rows=ref([]), choice=ref(null);
      const s=useFetch(()=>api("GET","/admin/pricing/official"), data=>{rows.value=data.pricing;});
      const options=computed(()=>rows.value.map(r=>({
        label:[r.model_pattern, r.provider, !props.inline && rateText(r)].filter(Boolean).join(" · "),value:r.model_pattern
      })));
      watch(()=>[props.model,props.selected],()=>{choice.value=null;});
      const picked=computed(()=>{
        const find=name=>rows.value.find(r=>r.model_pattern===name);
        if(choice.value || props.selected) return find(choice.value || props.selected);
        for(const name of [props.model,props.upstream]){
          if(!name)continue;
          const exact=find(name);
          if(exact)return exact;
          const normalize=x=>x.split("/").pop().toLowerCase().replaceAll(".","-");
          const matches=rows.value.filter(r=>normalize(r.model_pattern)===normalize(name));
          if(matches.length===1)return matches[0];
        }
      });
      return {options,choice,picked,rateText,priceText,...s};
    },
    template:`
<section class="official-picker">
  <div v-if="!inline" class="admin-split"><strong>官方定价</strong><a href="#/admin?tab=official-pricing" target="_blank" rel="noopener">管理价目表 ↗</a></div>
  <div v-if="error" role="alert">官方定价加载失败 <n-button text @click="reload">重试</n-button></div>
  <div v-else class="official-choose">
    <strong v-if="inline">官方定价</strong>
    <n-select filterable aria-label="官方定价" :options="options" :value="picked?.model_pattern || null" :loading="loading"
      placeholder="搜索官方模型或厂商" :consistent-menu-width="false" @update:value="v=>choice=v"/>
    <n-button v-if="!selected || picked?.model_pattern!==selected" :secondary="!inline" type="primary" :disabled="!picked"
      @click="$emit('apply',picked)"><template v-if="inline" #icon><Ic name="bolt" :size="16"/></template>应用官方价</n-button>
    <n-button v-else secondary @click="$emit('clear')">改为手动定价</n-button>
  </div>
  <div v-if="picked" class="official-rate">
    <n-tag v-if="inline" size="small" type="success">{{selected===picked.model_pattern?"已应用":"已匹配"}}</n-tag>
    <b>{{rateText(picked)}}</b>
    <span v-if="picked.price_rules?.image_tokens">文字缓存读 {{priceText(picked.cache_read_price)}} · 图片缓存读 {{priceText(picked.price_rules.image_tokens.cache_read_price)}}</span>
    <span v-else-if="picked.price_rules?.cache_write_1h_price!=null">缓存读 {{priceText(picked.cache_read_price)}} · 5 分钟写 {{priceText(picked.cache_write_price)}} · 1 小时写 {{priceText(picked.price_rules.cache_write_1h_price)}}</span>
    <span v-else-if="picked.billing_mode==='token'">缓存读 {{priceText(picked.cache_read_price)}} · 写 {{priceText(picked.cache_write_price)}}</span>
    <span v-if="picked.long_threshold">长档 &gt; {{picked.long_threshold}}</span>
    <span v-if="multiplier!=null && multiplier!==1">分组 ×{{multiplier}} 后 {{rateText(picked,multiplier)}}</span>
    <span v-if="picked.notes" class="me-note">{{picked.notes}}</span>
  </div>
  <small v-if="selected">保存后持续跟随 {{selected}} 的官方价。</small>
  <small v-else-if="!inline">应用并保存后随官方调价，可随时切回手动定价。</small>
  <small v-else-if="!picked && !loading && !error">未匹配官方价，可搜索其他型号或直接填写单价。</small>
</section>`
  };

  const pricingGroup = params => {
    const raw = params.get("group_id");
    if (!raw || raw === "0") return 0;
    const id = P.userIdValue(raw);
    if (id == null) throw new Error("分组编号无效，请从分组列表重新打开");
    return id;
  };
  const Models = {
    components: { Load, AdminIntro, AdminEditor, CatalogHistory, OfficialPicker, Ic: P.Ic },
    setup() {
      const params = adminParams(), q = ref(params.get("model") || params.get("channel") || "");
      const rulesOpen=ref(params.get("section")==="pricing"), rulesEditor=ref(null);
      const closeRules=()=>{
        if (rulesEditor.value && !rulesEditor.value.canClose()) return;
        rulesOpen.value=false;
        if(params.get("section")==="pricing") location.replace("#/admin?tab=models");
        else s.reload();
      };
      const gid = ref(null), state = ref(null), provider = ref(null), page = ref(1);
      const data = ref({ models: [], groups: [], group: {} }), draft = ref(null), saving = ref(false);
      const group = computed(() => data.value.group);
      const providers = computed(() => [...new Set(data.value.models.map(r=>r.provider).filter(Boolean))]
        .sort((a,b)=>a.localeCompare(b)).map(value=>({label:value,value})));
      const viewing = ref("");
      const detail = computed(() => viewing.value && data.value.models.find(r=>r.model===viewing.value));
      const { currentSession, signal } = P.usePageSession();
      const chosen = ref(new Set()), deleting = ref(false), removal = ref(null);
      const clear = () => chosen.value.clear();
      const s = useFetch(() => api("GET", "/admin/models" + qs({ group_id: gid.value ?? (pricingGroup(params) || null) }), undefined, { signal }), r => {
        P.restoreRecordIds(r.group, ["id"]);
        P.restoreRowIds(r.groups, ["id"]);
        for (const row of r.models) {
          if (row.price) P.restoreRecordIds(row.price, ["id", "group_id"]);
          for (const field of ["allowed_groups", "excluded_groups"]) {
            if (row[field] != null) P.restoreIdList(row, field);
          }
        }
        clear();
        data.value = r;
        gid.value = r.group.id;
        if (provider.value && !providers.value.some(o=>o.value===provider.value)) provider.value=null;
        if (!detail.value) viewing.value="";
      });
      const states = { listed: "已上架", hidden: "已停用", unbound: "待接入", denied: "未授权", offline: "无可用路由", unpriced: "待定价" };
      const colors = { listed: "success", offline: "error", unbound: "warning", unpriced: "warning" };
      // A model can lack a price and a route at the same time.
      const tasks = { missingPrice:"待配置价格", missingRoute:"缺少路由" };
      const matches = (r, key) => !key || (key==="missingPrice" ? !r.price :
        key==="missingRoute" ? ["offline","unbound"].includes(r.state) : r.state===key);
      const counts = computed(() => Object.fromEntries(Object.keys({...tasks,...states})
        .map(k=>[k,data.value.models.filter(r=>matches(r,k)).length])));
      const stateOpts = computed(() => Object.entries({...tasks,...states}).map(([value, label]) =>
        ({ value, label: label + " · " + counts.value[value] })));
      const showTask = key => {
        if (busy.value) return;
        q.value=""; provider.value=null; state.value=key; page.value=1; clear();
      };
      const filtered = computed(() => {
        const kw = (q.value || "").trim().toLowerCase();
        return data.value.models.filter(r => matches(r,state.value) && (!provider.value || provider.value===r.provider) &&
          [r.model, r.title, r.provider, ...r.routes.map(a => a.name)].some(t => t?.toLowerCase().includes(kw)));
      });
      watch([gid, q, provider, state], () => { clear(); page.value = 1; }, { flush: "sync" });
      const rows = computed(() => filtered.value.slice((page.value - 1) * 20, page.value * 20));
      const select = (id) => { gid.value = id; s.reload(); };
      watch(filtered, list => { page.value = Math.min(page.value, Math.max(1, Math.ceil(list.length / 20))); });
      const tab = ref("info"), bindings = ref(null), pending = ref(false), renaming = ref(false);
      const pageCount = computed(() => rows.value.filter(r => chosen.value.has(r.model)).length);
      const directory = ref(null), batching = ref(false), reordering = ref(false), toolsOpen = ref(false);
      const busy = computed(() => deleting.value || saving.value || s.loading.value || pending.value || reordering.value);
      const overview = computed(() => [
        { key:null, label:"模型总数", value:data.value.models.length },
        { key:"listed", label:states.listed, value:counts.value.listed },
        { key:"hidden", label:states.hidden, value:counts.value.hidden },
        { key:"missingPrice", label:tasks.missingPrice, value:counts.value.missingPrice },
      ]);
      const grid = reactive(tableView("model-directory", [
        {key:"move",title:"排序",width:40},
        {key:"model",title:"模型名称",width:178},
        {key:"state",title:"状态",width:98},
        {key:"mode",title:"计费模式",width:124},
        {key:"price",title:"调用价格",width:302},
        {key:"provider",title:"原厂",width:120},
        {key:"revision",title:"版本",width:76},
        {key:"updated",title:"更新时间",width:176},
        {key:"actions",title:"操作",width:182},
      ],["move","model","actions"]));
      const modeLabel = (p,routes=[]) => {
        if (!p) return "—";
        const rules=p.price_rules||{};
        if (p.billing_mode==="per_request") {
          if (Object.keys(rules.image||{}).length || (routes.length && routes.every(r=>r.kind==="image"))) return "图片（按次）";
          if (routes.length && routes.every(r=>r.kind==="video")) return "视频（按次）";
          return "按次";
        }
        if (p.billing_mode!=="token") return MODE[p.billing_mode]||"—";
        const term=(rules.windows?.length?"分时":"") + (rules.tiers?.length?"分档":p.long_threshold?"长上下文":"");
        return term ? "Token · "+term : "Token";
      };
      const priceChips = (p,routes=[]) => {
        if (!p) return [];
        const chips=[], mult=group.value.rate_multiplier ?? 1;
        const add=(label,amount,unit="/1M")=>{
          if (amount!=null) chips.push({label,amount:priceText(Number((amount*mult).toPrecision(12))),unit});
        };
        const rules=p.price_rules||{};
        if (p.billing_mode==="per_request") {
          const image=modeLabel(p,routes)==="图片（按次）";
          const resolutions=["1K","2K","4K"].filter(k=>rules.image?.[k]!=null);
          if (resolutions.length<3 || routes.some(r=>r.kind!=="image")) add(resolutions.length?"默认":"",p.per_request_price,image?"/张":"/次");
          resolutions.forEach(k=>add(k,rules.image[k],"/张"));
        } else if (p.billing_mode==="token") {
          const image=rules.image_tokens;
          add(image?"文字输入":"输入",p.input_price);
          if (image) add("图片输入",image.input_price);
          add(image?"图片输出":"输出",p.output_price);
          add(image?"文字缓存":"缓存命中",p.cache_read_price);
          if (image) add("图片缓存",image.cache_read_price);
          if (!image && (p.cache_write_price || rules.cache_write_1h_price!=null)) {
            add(rules.cache_write_1h_price!=null?"缓存写入 5 分钟":"缓存写入",p.cache_write_price);
            add("缓存写入 1 小时",rules.cache_write_1h_price);
          }
        }
        return chips;
      };
      const openPrice = r => price(r,r.price?.source==="global" && !r.pricing_model ? 0 : gid.value);
      const drag = ref(null), dropAt = ref(null);
      const endDrag = () => { drag.value=null; dropAt.value=null; };
      const positions = computed(()=>new Map(filtered.value.map((r,i)=>[r.model,i])));
      const adjacent = (r,step) => {
        const row=filtered.value[positions.value.get(r.model)+step];
        return row && !!r.featured===!!row.featured ? row : null;
      };
      const moveOptions = r => [
        {key:-1,label:"上移",disabled:!adjacent(r,-1),icon:()=>ic("arrowUp",15)},
        {key:1,label:"下移",disabled:!adjacent(r,1),icon:()=>ic("arrowDown",15)},
      ];
      const moveModel = async (r,to,before) => {
        if (busy.value || !currentSession() || !to || r.model===to.model || !!r.featured!==!!to.featured) return;
        reordering.value=true;
        try {
          const { changed } = await api("PATCH","/admin/models/order",{model:r.model,target:to.model,before,version:data.value.delete_version},{signal});
          if (!currentSession() || changed===0) return;
          await s.reload();
          const index=positions.value.get(r.model);
          if (!currentSession() || s.error.value || index==null) return;
          page.value=Math.floor(index/20)+1;
          msg.success("已更新模型展示顺序");
        } catch(e) {
          if (!currentSession()) return;
          msg.error(e.message);
          if (e.status===409) await s.reload();
        } finally {
          reordering.value=false;
          await Vue.nextTick();
          const index=rows.value.findIndex(v=>v.model===r.model);
          directory.value?.querySelectorAll(".md-grip")[index]?.focus();
        }
      };
      const stepModel=(r,step)=>moveModel(r,adjacent(r,step),step<0);
      const startDrag=(event,r)=>{
        if (busy.value) return event.preventDefault();
        drag.value=r;
        event.dataTransfer.effectAllowed="move";
        event.dataTransfer.setData("text/plain",r.model);
      };
      const markDrop=(event,r)=>{
        if (!drag.value || drag.value.model===r.model || !!r.featured!==!!drag.value.featured) {
          dropAt.value=null;
          return;
        }
        event.preventDefault();
        event.dataTransfer.dropEffect="move";
        const box=event.currentTarget.getBoundingClientRect();
        dropAt.value={model:r.model,before:event.clientY<box.top+box.height/2};
      };
      const dropModel=(event,r)=>{
        const item=drag.value, mark=dropAt.value;
        endDrag();
        if (item && mark?.model===r.model) {
          event.preventDefault();
          moveModel(item,r,mark.before);
        }
      };
      watch([filtered,page,batching],endDrag);
      const choose = (list, on) => {
        if (busy.value) return;
        for (const r of list) {
          if (on) chosen.value.add(r.model);
          else chosen.value.delete(r.model);
        }
      };
      const remove = row => {
        if (busy.value || !currentSession()) return;
        const models = filtered.value.filter(r => row ? r === row : chosen.value.has(r.model)).map(r => r.model);
        if (models.length) removal.value = { models, version:data.value.delete_version };
      };
      const confirmRemoval = async () => {
        if (busy.value || !currentSession() || !removal.value) return;
        const { models, version } = removal.value;
        deleting.value = true;
        try {
          await api("DELETE", "/admin/models", { models, version }, { signal });
          if (!currentSession()) return;
          removal.value = null;
          if (models.includes(q.value)) q.value = "";
          msg.success(models.length === 1 ? "已删除 " + models[0] : "已删除 " + models.length + " 个模型");
          await s.reload();
        } catch (e) {
          if (!currentSession()) return;
          msg.error(e.message);
          if (e.status === 409) { removal.value = null; await s.reload(); }
        } finally { deleting.value = false; }
      };
      const target = ref(null), setupIds = ref([]), selected = ref(null), groupFilter = ref("");
      const keys = reactive({ channel:"", q:"", page:1, total:0, rows:[], loading:false, error:"" });
      const id = computed(() => draft.value?.model.trim() || "");
      const tariff = ref(null), initialTariff = ref(""), extraModels = ref([]), priceExpanded = ref(true);
      const priceModeOptions = [{label:"Token",value:"token"},{label:"按次 / 图片",value:"per_request"},{label:"免费",value:"free"}];
      const priceChanged = computed(() => !!tariff.value && (extraModels.value.length>0 || JSON.stringify(tariff.value)!==initialTariff.value));
      const priceModels = computed(()=>[id.value, ...extraModels.value].filter(Boolean));
      const modelChoices = computed(()=>[
        ...(id.value ? [{value:id.value,label:id.value,disabled:true}] : []),
        ...data.value.models.filter(m=>m.model!==id.value && m.model!==original.value)
          .map(m=>({value:m.model,label:m.model}))
      ]);
      const updatePriceModels = models => {
        const others=[...new Set(models)].filter(m=>m!==id.value && m!==original.value);
        if(others.length>=100) return msg.warning("同一组价格最多应用到 100 个模型");
        extraModels.value=others;
      };
      const pastePriceModels = event => {
        const names=(event.clipboardData?.getData("text/plain") || "").split(/[\s,，;；]+/).filter(Boolean);
        if(names.length<2)return;
        event.preventDefault();
        const known=new Set(modelChoices.value.map(m=>m.value));
        const unknown=names.filter(name=>!known.has(name));
        if(unknown.length)return msg.warning("请先上架以下模型或核对名称 "+unknown.slice(0,3).join("、"));
        updatePriceModels([...extraModels.value,...names]);
      };
      const following = computed(()=>data.value.models.filter(m=>m.pricing_model && priceModels.value.includes(m.model===original.value?id.value:m.model)));
      const priceScope = computed(()=>tariff.value?.group_id ? group.value.name+" 分组价" : "全局价");
      const openTariff = row=>{
        const rate=row?.price;
        const groupId=rate?.source==="group" || rate?.group_id ? gid.value : 0;
        tariff.value=modelPriceDraft({
          ...(rate || {input_price:null,output_price:null,cache_read_price:null}),
          group_id:groupId,model_pattern:row?.model||""
        });
        initialTariff.value=JSON.stringify(tariff.value);
        extraModels.value=[];
        priceExpanded.value=true;
      };
      const undoTariff = ()=>{
        tariff.value=JSON.parse(initialTariff.value);
        extraModels.value=[];
      };
      const applyOfficial=r=>{
        if(!id.value) draft.value.model=r.model_pattern;
        if(!draft.value.provider && r.provider)draft.value.provider=r.provider;
        tariff.value=modelPriceDraft({...r,model_pattern:id.value,group_id:tariff.value.group_id,notes:tariff.value.notes});
        Object.assign(tariff.value.price_rules,{official_model:r.model_pattern,official_revision:r.revision});
      };
      const manualPrice=()=>{
        delete tariff.value.price_rules.official_model;
        delete tariff.value.price_rules.official_revision;
      };
      const priceChange=()=>{
        if(!priceChanged.value)return;
        const rule=modelPriceRule({...tariff.value,model_pattern:id.value},{useOwnPrice:!!following.value.length});
        return {version:bindings.value.pricing_version,models:priceModels.value,rule};
      };
      const priceReview=ref(null);
      watch(id, name=>{
        if(extraModels.value.includes(name))updatePriceModels(extraModels.value);
      });
      const original = computed(() => draft.value?.original || "");
      const renamed = computed(() => !!original.value && id.value !== original.value);
      const locked = computed(() => !!bindings.value?.rename_locked);
      const keyEdit=ref(null);
      const allowed = g => !!id.value && (g.allow ?? !draft.value.excluded_groups.includes(g.id));
      const shownGroups = computed(() => (bindings.value?.groups || []).filter(g=>g.name.toLowerCase().includes((groupFilter.value||"").toLowerCase())));
      const countGroups = computed(() => bindings.value?.groups.filter(allowed).length || 0);
      const attached = a => a.mapped || (!a.editable && a.bound);
      const routes = computed(() => bindings.value?.channels.filter(a=>a.bound || a.mapped || a.name===keys.channel) || []);
      const choices = computed(() => (bindings.value?.channels || []).filter(a=>a.editable && !a.mapped && !a.bound)
        .map(a=>({label:a.name+" · "+a.keys+" 把 Key"+(a.disabled?" · 已停用":""),value:a.name})));
      const toggle = (name, on) => {
        const off = new Set(draft.value.disabled_channels);
        if (on) off.delete(name); else off.add(name);
        draft.value.disabled_channels = Array.from(off);
      };
      const attach = a => {
        if (!a) return;
        a.mapped = !a.mapped;
        if (!attached(a)) toggle(a.name,true);
        selected.value=null;
      };
      const add = name => attach(bindings.value.channels.find(a=>a.name===name));
      const remaining = computed(() => routes.value.filter(a=>attached(a) && !a.disabled && !draft.value.disabled_channels.includes(a.name)));
      const routeChanges = computed(() => routes.value.flatMap(a=>{
        if (!a.editable) return [];
        const upstream = a.mapped ? (a.dest.trim() || original.value || id.value) : null;
        return upstream === (a.default ? a.upstream : null) ? [] : [{channel:a.name,upstream}];
      }));
      const groupChanges = computed(() => (bindings.value?.groups || []).filter(g=>g.allow!=null).map(g=>({id:g.id,allowed:g.allow})));
      const fields = () => {
        const { title, provider, description, featured, published, disabled_channels, revision, display_order, replacement } = draft.value;
        return { model:id.value,title,provider,description,featured,published,disabled_channels,revision,
          display_order:display_order||0,replacement:published?null:replacement,route_changes:routeChanges.value,group_changes:groupChanges.value };
      };
      const baseline=ref("");
      const dirty=computed(()=>draft.value && (priceChanged.value || JSON.stringify(fields())!==baseline.value));
      P.useAdminDraftGuard(dirty);
      let seq=0, readSeq=0;
      const edit = async (r, section="info", copyFrom=null) => {
        if (deleting.value || !currentSession()) return;
        const token=++seq;
        pending.value=true;
        try {
          const result=await api("GET","/admin/models/bindings?model="+encodeURIComponent(r?.model||""),undefined,{signal});
          if(token!==seq || !currentSession())return;
          if(r && (r.revision!==result.revision || result.pricing_version!==data.value.pricing_version)){
            await s.reload();
            return msg.warning("模型或价格已变化，列表已刷新，请重新打开");
          }
          P.restoreRowIds(result.groups, ["id"]);
          bindings.value={...result,channels:result.channels.map(a=>({...a,mapped:a.default,dest:a.default?a.upstream:""}))};
          viewing.value="";
          draft.value=r?{...r,original:r.model,disabled_channels:r.disabled_channels.filter(n=>result.channels.some(a=>a.name===n && a.bound)),excluded_groups:r.excluded_groups||[]}:
            {fresh:true,model:"",title:copyFrom?.title||"",provider:copyFrom?.provider||"",description:copyFrom?.description||"",copyFrom:copyFrom?.model,
              revision:0,published:!copyFrom,featured:false,display_order:0,replacement:null,disabled_channels:[],excluded_groups:[]};
          openTariff(r);
          priceReview.value=null;
          ++readSeq;
          keys.channel="";selected.value=null;groupFilter.value="";
          renaming.value=false;
          tab.value=section==="offline"?"info":section;
          baseline.value=JSON.stringify(fields());
          if (section==="offline") draft.value.published=false;
        }catch(e){if(currentSession())msg.error(e.message);}
        finally{if(token===seq)pending.value=false;}
      };
      const discard = () => { ++readSeq;draft.value=null;renaming.value=false;bindings.value=null;priceReview.value=null;tariff.value=null; };
      const close = () => {
        if (!saving.value && (!dirty.value || window.confirm("放弃未保存的模型修改？"))) discard();
      };
      const moreActions = r => [
        {key:"copy",label:"复制资料"},
        ...(r.published?[{key:"offline",label:"下架"}]:[]),
        {key:"remove",label:"删除",props:{style:{color:"var(--console-negative)"}}},
      ];
      const act = (r,key) => {
        if (busy.value) return;
        if (key==="copy") return edit(null,"info",r);
        if (key==="offline") return edit(r,"offline");
        if (key==="remove") remove(r);
      };
      const save = async () => {
        if (saving.value || !currentSession()) return;
        const r = draft.value, model=id.value;
        if (!model || /[\s*,]/.test(model)) return msg.warning("请填写不含空白、逗号或通配符的模型 ID");
        if ((r.fresh||renamed.value) && data.value.models.some(x => x.model === model)) return msg.warning("该模型已存在，请在列表中编辑");
        if(r.fresh && !r.provider.trim()){tab.value="info";return msg.warning("请填写模型原厂");}
        if(priceChanged.value && !priceReview.value){
          try {priceReview.value=priceChange();}
          catch(e){tab.value="info";priceExpanded.value=true;return msg.warning(e.message);}
          if(!renamed.value)return;
        }
        if(renamed.value && !renaming.value){renaming.value=true;return;}
        saving.value = true;
        try {
          const body=fields();
          if (!r.fresh) body.original_model=original.value;
          if(priceReview.value)body.pricing_change=priceReview.value;
          const detailsOnly = !r.fresh && !renamed.value && !body.route_changes.length && !body.group_changes.length;
          const version = (detailsOnly && bindings.value.details_version) || bindings.value.version;
          await api(r.fresh?"POST":"PUT","/admin/models",{...body,version},{signal});
          if (!currentSession()) return;
          if (r.fresh||renamed.value){q.value=model;provider.value=null;state.value=null;}
          discard();
          await s.reload();
          if (!currentSession()) return;
          if (!s.error.value) viewing.value=model;
          msg.success("已保存 "+model);
        } catch (e) { priceReview.value=null;renaming.value=false;if (currentSession()) msg.error(e.message); }
        finally { saving.value=false; }
      };
      const price = (r,gid) => {target.value={model:r.model,group_id:gid};};
      const accountTarget = (account, model, fallback) => {
        const gpt = account.channel_type === "gpt";
        const mapping = gpt ? account.gpt_settings?.model_mapping : account.model_routes;
        return typeof mapping?.[model] === "string" ? mapping[model] : gpt ? model : fallback;
      };
      const readKeys=async (page=1) => {
        const token=++readSeq;
        Object.assign(keys,{loading:true,page,rows:[],error:""});
        try {
          const result=await api("GET","/admin/pool"+qs({channel:keys.channel,offset:(page-1)*8,limit:8,q:keys.q}));
          if(token===readSeq)Object.assign(keys,{rows:result.accounts,total:result.total});
        }catch(e){if(token===readSeq)keys.error=e.message;}
        finally{if(token===readSeq)keys.loading=false;}
      };
      const expand = name => {
        if(keys.channel===name){keys.channel="";++readSeq;return;}
        keys.channel=name;keys.q="";readKeys();
      };
      const refresh = async () => {
        target.value=null;setupIds.value=[];
        const name=original.value,section=tab.value,channel=keys.channel;
        await s.reload();
        if (!name || original.value!==name) return;
        const row=data.value.models.find(r=>r.model===name);
        if (!row) {close();return;}
        await edit(row,section);
        if(channel && draft.value)expand(channel);
      };
      const changeKey = (a,k) => {
        keyEdit.value={k,remove:k.models.includes(original.value),upstream:a.upstream||original.value};
      };
      const saveKey = async () => {
        const {k,remove}=keyEdit.value;
        saving.value=true;
        try{
          await api("PATCH","/admin/models/key",{account_id:k.id,channel:keys.channel,expected_model_routes:k.model_routes,
            model:original.value,allowed:!remove,version:bindings.value.details_version || bindings.value.version});
          keyEdit.value=null;
          msg.success("已更新 Key 映射");
          await refresh();
        }catch(e){msg.error(e.message);}
        finally{saving.value=false;}
      };
      const source = p => !p ? (group.value.policy==="free" ? "免费组也需配置定价" : "本组暂无可用定价") :
        p.price_rules?.official_model ? "官方定价 · "+p.price_rules.official_model :
        ({ group: group.value.name+" 分组规则", global: "全局规则", builtin: "内置价目", litellm: "参考价目" }[p.source] || "参考价目") +
        (p.model_pattern ? " · " + p.model_pattern : "");
      return { data, group, q, gid, provider, providers, rulesOpen, rulesEditor, closeRules, state, page, states, colors, counts, stateOpts, showTask, filtered, rows,
        viewing, detail, moreActions, act, MODE, removal, confirmRemoval,
        directory, overview, grid, batching, toolsOpen, absTime, modeLabel, priceChips, openPrice, reordering, moveModel, stepModel,
        adjacent, moveOptions, drag, dropAt, startDrag, markDrop, dropModel, endDrag,
        draft,saving,edit,save,toggle,remaining,adminLink,rateText,source,select,POLICY,applyOfficial,
        tariff,priceModeOptions,priceChanged,priceExpanded,modelChoices,extraModels,priceModels,updatePriceModels,pastePriceModels,
        priceScope,undoTariff,manualPrice,following,priceReview,
        id,original,tab,bindings,locked,renamed,shownGroups,groupFilter,countGroups,allowed,routes,choices,attach,attached,add,selected,
        close,renaming,price,target,refresh,keys,readKeys,accountTarget,expand,setupIds,dirty,changeKey,saveKey,keyEdit,pending,poolStateLabel:P.poolStateLabel,
        chosen,choose,clear,pageCount,remove,busy,deleting,...s };
    },
    template: `
<Load :loading="loading" :error="error" :on-retry="reload">
<AdminIntro title="模型与价格">
  <n-button aria-label="刷新模型列表" title="刷新" :disabled="busy" :loading="loading" @click="reload">
    <template #icon><Ic name="refresh" :size="17"/></template>
  </n-button>
  <n-button type="primary" :loading="pending" :disabled="busy" @click="edit(null)">
    <template #icon><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
      <path d="M6 18a5 5 0 0 1-1-9.9A7 7 0 0 1 18.5 9a4.5 4.5 0 0 1-.5 9M12 21V10m-4 4 4-4 4 4"/>
    </svg></template>上架模型
  </n-button>
</AdminIntro>
<div class="model-directory" ref="directory">
  <div class="md-stats" role="group" aria-label="模型概览">
    <button v-for="item in overview" :key="item.label" type="button" :disabled="busy"
        :aria-pressed="item.key===state && (item.key!==null || (!q && !provider))" @click="showTask(item.key)">
      <span>{{item.label}}</span><strong>{{item.value}}</strong>
    </button>
  </div>
  <section class="md-panel" aria-label="模型目录">
    <div class="md-filters">
      <n-input class="md-search" v-model:value="q" :disabled="busy" clearable placeholder="搜索模型名称、标识或原厂" :input-props="{'aria-label':'搜索模型'}">
        <template #prefix><Ic name="search" :size="16"/></template>
      </n-input>
      <n-select v-model:value="provider" :disabled="busy" :options="providers" aria-label="按模型原厂筛选" placeholder="全部原厂" filterable clearable/>
      <n-select v-model:value="state" :disabled="busy" :options="stateOpts" aria-label="按模型状态筛选" placeholder="全部状态" clearable/>
      <n-button quaternary aria-label="重置模型筛选" title="重置筛选" :disabled="busy" @click="showTask(null)">
        <template #icon><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round" aria-hidden="true">
          <path d="M5 11h14l2 9H3l2-9Z M5 11V7h5V3h4v4h5v4M9 16v4m5-4 1 4"/>
        </svg></template>
      </n-button>
      <div class="md-group">
        <n-select :value="gid" :disabled="busy" aria-label="查看分组" :title="group.name+' · '+POLICY[group.policy]+' ×'+group.rate_multiplier"
          :options="data.groups.map(g=>({label:g.name+' · ×'+g.rate_multiplier,value:g.id}))" @update:value="select" filterable/>
        <n-popover trigger="click" placement="bottom-end" v-model:show="toolsOpen">
          <template #trigger><n-button :disabled="busy" aria-label="定价与接入" title="定价与接入"><template #icon><Ic name="sliders" :size="17"/></template></n-button></template>
          <n-space vertical>
            <n-button text @click="toolsOpen=false;rulesOpen=true">定价规则</n-button>
            <n-button text @click="toolsOpen=false;target={create:true}">新增定价</n-button>
            <n-button text tag="a" :href="adminLink('groups',{edit:gid})">调整绑定账号</n-button>
            <n-button text tag="a" href="#/admin?tab=pool&connect=1">接入上游渠道</n-button>
          </n-space>
        </n-popover>
      </div>
    </div>
    <div class="md-meta">
      <span aria-live="polite">共 {{filtered.length}} 个模型</span>
      <button type="button" class="md-link" :disabled="busy || !data.models.length" :aria-pressed="batching"
        @click="batching=!batching; clear()">{{batching?'退出批量操作':'批量操作'}}</button>
      <n-dropdown trigger="click" placement="bottom-start" :options="grid.columnOptions" @select="grid.toggleColumn">
        <button class="md-mobile-gear md-link" type="button" aria-label="设置模型表格列"><Ic name="gear" :size="16"/></button>
      </n-dropdown>
      <span class="md-unit" :title="POLICY[group.policy]+' · 按分组倍率折算，分时与分档模型显示默认价格'">{{group.policy==='balance'?'美元单价':'参考单价（美元）'}} · 已按 {{group.rate_multiplier}}× 折算</span>
    </div>
    <div class="md-batch" v-if="batching">
      <n-checkbox :checked="!!rows.length && pageCount===rows.length" :indeterminate="pageCount>0 && pageCount<rows.length"
        :disabled="busy || !rows.length" @update:checked="v=>choose(rows,v)">全选本页</n-checkbox>
      <span aria-live="polite">已选 {{chosen.size}} 项</span>
      <button v-if="pageCount===rows.length && chosen.size<filtered.length" class="md-link" type="button"
        :disabled="busy" @click="choose(filtered,true)">选中全部 {{filtered.length}} 项</button>
      <button class="md-link" type="button" :disabled="busy || !chosen.size" @click="clear">清空选择</button>
      <n-button type="error" secondary size="small" :loading="deleting" :disabled="busy || !chosen.size"
        @click="remove()"><template #icon><Ic name="trash" :size="15"/></template>批量删除</n-button>
    </div>
    <div v-if="rows.length" class="md-scroll">
      <table class="md-table" :style="{'--md-width':grid.tableWidth+'px'}" :aria-busy="reordering" aria-label="模型与价格">
        <colgroup><col v-for="col in grid.cols" :key="col.key" :style="{width:col.width+'px'}"/></colgroup>
        <thead><tr>
          <th v-for="col in grid.cols" :key="col.key" :class="'md-col-'+col.key" scope="col">
            <span v-if="col.key==='move'" class="console-sr-only">{{batching?'选择':'排序'}}</span>
            <template v-else>{{col.title}}</template>
            <n-dropdown v-if="col.key==='model'" trigger="click" placement="bottom-start" :options="grid.columnOptions" @select="grid.toggleColumn">
              <button class="md-gear" type="button" aria-label="设置模型表格列" title="设置显示列"><Ic name="gear" :size="16"/></button>
            </n-dropdown>
          </th>
        </tr></thead>
        <tbody>
          <tr v-for="r in rows" :key="r.model" :data-model="r.model"
              :class="{'is-selected':chosen.has(r.model),'is-dragging':drag?.model===r.model,
                'drop-before':dropAt?.model===r.model && dropAt.before,'drop-after':dropAt?.model===r.model && !dropAt.before}"
              @dragover="markDrop($event,r)" @dragleave="!$event.currentTarget.contains($event.relatedTarget) && (dropAt=null)" @drop="dropModel($event,r)">
            <td v-for="col in grid.cols" :key="col.key" :class="'md-col-'+col.key" :data-label="col.title">
              <template v-if="col.key==='move'">
                <n-checkbox v-if="batching" :aria-label="'选择 '+r.model" :checked="chosen.has(r.model)" :disabled="busy" @update:checked="v=>choose([r],v)"/>
                <n-dropdown v-else trigger="click" placement="bottom-start" :options="moveOptions(r)" @select="v=>stepModel(r,v)">
                  <button type="button" class="md-grip" :disabled="busy || (!adjacent(r,-1) && !adjacent(r,1))" draggable="true"
                      :aria-label="'调整顺序 '+r.model" aria-keyshortcuts="ArrowUp ArrowDown" title="拖动排序，或用上下键移动。推荐模型始终排在前面"
                      @dragstart="startDrag($event,r)" @dragend="endDrag" @keydown.up.stop.prevent="stepModel(r,-1)" @keydown.down.stop.prevent="stepModel(r,1)">
                    <svg width="12" height="14" viewBox="0 0 12 14" fill="currentColor" aria-hidden="true">
                      <circle v-for="i in 6" :key="i" :cx="i%2?3.5:8.5" :cy="2+Math.floor((i-1)/2)*5" r="1"/>
                    </svg>
                  </button>
                </n-dropdown>
              </template>
              <template v-else-if="col.key==='model'">
                <button type="button" class="md-name" :disabled="busy" :title="[r.title,r.model].filter(Boolean).join(' · ')" @click="viewing=r.model">{{r.title||r.model}}</button>
                <span v-if="r.featured" class="catalog-pin">推荐</span>
                <small v-if="r.title && r.title!==r.model" :title="r.model">{{r.model}}</small>
                <small v-if="r.replacement" :title="r.replacement">替代型号 → {{r.replacement}}</small>
              </template>
              <span v-else-if="col.key==='state'" class="md-status" :class="'is-'+r.state">{{states[r.state]}}</span>
              <span v-else-if="col.key==='mode' && !r.price">—</span>
              <button v-else-if="col.key==='mode'" type="button" class="md-mode"
                  :data-mode="modeLabel(r.price,r.routes)" :disabled="busy" :aria-label="'定价 '+r.model" @click="openPrice(r)">{{modeLabel(r.price,r.routes)}}</button>
              <template v-else-if="col.key==='price'">
                <button class="md-prices" type="button" :title="r.pricing_model?'跟随 '+r.pricing_model:source(r.price)" :disabled="busy" @click="openPrice(r)">
                  <span v-if="!r.price" class="md-link">配置价格</span>
                  <span v-else-if="r.price.billing_mode==='free'">免费</span>
                  <template v-else>
                    <span class="md-price" v-for="chip in priceChips(r.price,r.routes)" :key="chip.label">
                      {{chip.label}} <strong>{{chip.amount}}</strong><span>{{chip.unit}}</span>
                    </span>
                  </template>
                </button>
                <small v-if="r.pricing_model" :title="r.pricing_model">跟随 {{r.pricing_model}}</small>
              </template>
              <span v-else-if="col.key==='provider'" class="md-provider" :title="r.provider">{{r.provider||'—'}}</span>
              <template v-else-if="col.key==='revision'">{{r.revision?'v'+r.revision:'—'}}</template>
              <span v-else-if="col.key==='updated'" title="当前模型版本的保存时间">{{absTime(r.updated_at)}}</span>
              <div class="md-actions" v-else>
                <button class="md-link" type="button" :disabled="busy" :aria-label="'详情 '+r.model" @click="viewing=r.model"><Ic name="eye" :size="16"/>详情</button>
                <button class="md-link" type="button" :disabled="busy" :aria-label="'编辑 '+r.model" @click="edit(r)"><Ic name="pencil" :size="15"/>编辑</button>
                <n-dropdown trigger="click" placement="bottom-end" :options="moreActions(r)" @select="key=>act(r,key)">
                  <button class="md-link" type="button" :disabled="busy" aria-haspopup="menu" :aria-label="'更多操作 '+r.model">更多<Ic name="chevronDown" :size="14"/></button>
                </n-dropdown>
              </div>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
    <n-empty v-else-if="data.models.length" description="没有匹配的模型" style="padding:36px 0">
      <template #extra><n-button secondary size="small" @click="showTask(null)">重置筛选</n-button></template>
    </n-empty>
    <n-empty v-else description="暂无对外模型" style="padding:36px 0">
      <template #extra><a class="md-link" href="#/admin?tab=pool&connect=1">接入上游渠道</a></template>
    </n-empty>
    <n-pagination v-if="filtered.length>20" v-model:page="page" :disabled="busy" :item-count="filtered.length" :page-size="20" :page-slot="5"/>
  </section>
</div>
<n-modal :show="!!detail" preset="card" title="模型详情" class="admin-editor ae-wide" :bordered="false" @update:show="viewing=''">
  <template v-if="detail">
    <div class="catalog-context">
      <strong class="catalog-identity">{{detail.model}}</strong>
      <n-tag :bordered="false" :type="colors[detail.state]||'default'">{{group.name}} · {{states[detail.state]}}</n-tag>
    </div>
    <p>{{[detail.title,detail.provider].filter(Boolean).join(' · ')}}</p>
    <p v-if="detail.description">{{detail.description}}</p>
    <section class="ae-block">
      <h3>调用价格</h3>
      <div class="catalog-context"><b>{{rateText(detail.price,group.rate_multiplier)}}</b><span>{{detail.pricing_model?'跟随 '+detail.pricing_model:source(detail.price)}}</span></div>
      <n-space>
        <n-button size="small" secondary @click="price(detail,0)">配置全局价</n-button>
        <n-button size="small" secondary @click="price(detail,gid)">配置分组价</n-button>
        <n-button v-if="detail.price?.price_rules?.official_model" size="small" tag="a" :href="adminLink('official-pricing',{model:detail.price.price_rules.official_model})">查看官方定价</n-button>
      </n-space>
    </section>
    <section class="ae-block">
      <h3>服务接入</h3>
      <div class="catalog-route" v-for="a in detail.routes" :key="a.name">
        <a :href="adminLink('pool',{channel:a.name})">{{a.name}}</a>
        <span>{{a.active?'已启用':a.online?'本组不可用':'渠道停用'}} · 优先级 {{a.priority}}</span>
      </div>
      <p v-if="!detail.routes.length">尚未绑定渠道</p>
      <a v-if="detail.account_issue" :href="detail.account_issue==='pending'?adminLink('pool',{channel:detail.routes.length===1?detail.routes[0].name:null}):adminLink('groups',{edit:gid})">{{detail.account_issue==='pending'?'账号已停用或待检':'检查绑定账号与映射'}}</a>
      <n-space>
        <n-button secondary size="small" :disabled="busy" @click="edit(detail,'routes')">渠道与 Key</n-button>
        <n-button secondary size="small" :disabled="busy" @click="edit(detail,'groups')">分组开关</n-button>
        <n-button secondary size="small" tag="a" :href="adminLink('pool',{connect:1})">接入上游渠道</n-button>
      </n-space>
    </section>
    <section class="ae-block">
      <n-collapse>
        <n-collapse-item v-if="detail.price?.id && ['global','group'].includes(detail.price.source)" title="当前价格规则变更记录" name="price">
          <CatalogHistory :key="detail.price.id" kind="price" :target="detail.price.id"/>
        </n-collapse-item>
        <n-collapse-item title="模型变更记录" name="model">
          <CatalogHistory :key="detail.model" kind="model" :target="detail.model"/>
        </n-collapse-item>
      </n-collapse>
    </section>
  </template>
  <template #footer>
    <div v-if="detail" class="ae-actions">
      <n-button tag="a" :href="adminLink('logs',{model:detail.model,group_id:gid,hours:168})">近 7 天调用</n-button>
      <n-button @click="viewing=''">关闭</n-button>
      <n-button type="primary" :loading="pending" :disabled="busy" @click="edit(detail)">编辑模型</n-button>
    </div>
  </template>
</n-modal>
<AdminEditor :show="!!removal" title="删除模型" :danger="true" :busy="deleting"
  :action="'确认删除 '+(removal?.models.length||0)+' 个模型'" @submit="confirmRemoval" @update:show="removal=null">
  <template v-if="removal">
    <p>删除会移除所有分组的模型授权、渠道映射和替代型号引用，保留定价和历史账单。</p>
    <div class="catalog-scroll"><div v-for="name in removal.models" :key="name" class="catalog-identity">{{name}}</div></div>
  </template>
</AdminEditor>
<n-drawer v-if="rulesOpen" :show="true" width="min(1220px, 100vw)" @update:show="v=>{if(!v)closeRules()}">
  <n-drawer-content title="定价规则" closable :native-scrollbar="false">
    <Pricing ref="rulesEditor"/>
  </n-drawer-content>
</n-drawer>
<n-modal :show="!!draft" preset="card" class="admin-editor model-editor" :bordered="false"
  :mask-closable="!saving" :close-on-esc="!saving" :closable="!saving" @update:show="v=>{if(!v)close()}">
  <template #header>
    <div v-if="draft" class="me-heading">
      <span><Ic name="cube" :size="21"/></span>
      <strong>{{draft.fresh?'上架模型':'编辑模型'}}</strong>
    </div>
  </template>
  <template #header-extra>
    <n-button v-if="tab==='info'" size="small" type="info" secondary @click="tab='routes'">接上游</n-button>
    <n-button v-else size="small" secondary @click="tab='info'">返回编辑</n-button>
  </template>
  <div v-if="draft" class="me-body">
    <p v-if="draft.copyFrom" class="catalog-meta">已复制 {{draft.copyFrom}} 的展示名、原厂和介绍。请填写新的模型名称，单独配置渠道、分组与价格。</p>
    <div v-show="tab==='info'">
      <section class="me-section">
        <div class="me-caption"><h3>对外展示</h3><span>客户在模型广场看到的信息</span></div>
        <div class="me-pair">
          <n-form-item label="模型名称" required :show-feedback="false" label-placement="top">
            <n-input v-model:value="draft.model" :disabled="locked" placeholder="输入 API 调用名" maxlength="256" :input-props="{'aria-label':'模型名称'}"/>
          </n-form-item>
          <n-form-item label="模型原厂" :required="draft.fresh" label-placement="top" :show-feedback="false">
            <n-input v-model:value="draft.provider" placeholder="输入厂商名称" maxlength="60" :input-props="{'aria-label':'模型原厂'}"/>
          </n-form-item>
        </div>
        <p v-if="locked" class="catalog-meta">此型号由插件或共享渠道提供，调用名固定，可修改展示名。</p>
        <p v-else class="catalog-meta" :class="{'admin-impact':renamed}">模型名称用于 API 调用，改名后旧名称不可用。{{renamed?'未修改映射的渠道仍请求原上游型号。':''}}</p>
        <n-form-item label="模型说明" label-placement="top" :show-feedback="false">
          <n-input type="textarea" v-model:value="draft.description" placeholder="简要介绍模型用途与特点（选填）" maxlength="500" show-count :rows="2"/>
        </n-form-item>
      </section>
      <section class="me-section">
        <div class="me-caption">
          <h3>模型定价</h3>
          <span>{{priceScope}} · 美元</span>
        </div>
        <div class="me-rate">
          <button type="button" class="me-rate-head" :aria-expanded="priceExpanded" @click="priceExpanded=!priceExpanded">
            <Ic :name="priceExpanded?'chevronDown':'chevronRight'" :size="16"/>
            <span>{{id || '新模型'}}{{extraModels.length?' 等 '+priceModels.length+' 个模型':''}}</span>
            <small>{{tariff.billing_mode==='token'?'Token':MODE[tariff.billing_mode]}}</small>
          </button>
          <div class="me-rate-body" v-show="priceExpanded">
            <OfficialPicker :model="id" :upstream="routes[0]?.dest" :selected="tariff.price_rules.official_model" :inline="true"
              :multiplier="group.rate_multiplier" @apply="applyOfficial" @clear="manualPrice"/>
            <div class="me-pair me-scope">
              <div @paste.capture="pastePriceModels">
                <n-form-item label="模型列表" label-placement="top" :show-feedback="false">
                  <n-select :value="priceModels" :options="modelChoices" multiple filterable aria-label="模型列表"
                    placeholder="选择同价模型" @update:value="updatePriceModels"/>
                </n-form-item>
                <p class="catalog-meta">可粘贴已有模型名，选中的模型将应用同一组售价。</p>
              </div>
              <n-form-item label="计费模式" label-placement="top" :show-feedback="false">
                <n-select v-model:value="tariff.billing_mode" :options="priceModeOptions" :disabled="!!tariff.price_rules.official_model" aria-label="计费模式"/>
              </n-form-item>
            </div>
            <p v-if="following.length" class="admin-impact">部分型号跟随其他模型定价。修改价格将停止这些型号的跟随关系。</p>
            <ModelPriceFields :p="tariff" :inline="true"/>
            <div class="me-rate-tools">
              <span class="catalog-meta" v-if="!draft.price && !priceChanged">未配置价格。可先保存资料，定价后再调用。</span>
              <span class="catalog-meta" v-else-if="draft.price && !priceChanged">{{source(draft.price)}}</span>
              <n-button v-if="priceChanged" text type="primary" @click="undoTariff">撤销定价修改</n-button>
              <template v-if="!draft.fresh">
                <n-button :disabled="dirty" size="small" secondary @click="price(draft,0)">配置全局价</n-button>
                <n-button :disabled="dirty" size="small" secondary @click="price(draft,gid)">配置分组价</n-button>
              </template>
            </div>
          </div>
        </div>
      </section>
      <section class="me-section">
        <div class="me-caption"><h3>展示设置</h3><n-checkbox v-model:checked="draft.featured">广场推荐</n-checkbox></div>
        <div class="me-pair">
          <n-form-item label="展示名" label-placement="top" :show-feedback="false"><n-input v-model:value="draft.title" placeholder="默认使用模型名称" maxlength="100"/></n-form-item>
          <n-form-item label="展示顺序" label-placement="top" :show-feedback="false">
            <n-input-number v-model:value="draft.display_order" :precision="0" :min="0" :max="99999" style="width:100%"/>
          </n-form-item>
        </div>
        <n-form-item v-if="!draft.published && !draft.fresh" label="替代型号 · 仅在旧链接中提示，不自动切换或转发" label-placement="top" :show-feedback="false">
          <n-select v-model:value="draft.replacement" clearable filterable placeholder="不指定替代型号"
            :options="data.models.filter(m=>m.model!==draft.model && m.published && m.routes.length).map(m=>({label:m.model,value:m.model}))"/>
        </n-form-item>
      </section>
    </div>
    <section v-if="tab==='routes'" class="me-section">
      <div class="catalog-context"><b>绑定已有渠道</b><a :href="adminLink('pool',{connect:1})" target="_blank" rel="noopener">接入新渠道 ↗</a></div>
      <n-select v-model:value="selected" filterable :options="choices" placeholder="选择渠道，添加模型映射" @update:value="add"/>
      <p class="catalog-meta">修改渠道映射后，普通 Key 会重新跟随渠道模型和分组。只需调整某把 Key 时，请点「查看 Key」。</p>
      <n-empty v-if="!routes.length" description="还没有绑定渠道"/>
      <section class="catalog-binding" v-for="a in routes" :key="a.name">
        <div class="catalog-context">
          <div><strong>{{a.name}}</strong> · {{a.disabled?'渠道已停用':!attached(a)?(a.bound?'待解绑':'未绑定'):draft.disabled_channels.includes(a.name)?'已暂停':'已启用'}}
            <div class="catalog-meta">{{a.type}} · {{a.keys}} 把 Key · {{a.inheriting}} 把跟随渠道 · {{a.overrides}} 把独立映射此型号</div>
          </div>
          <n-space align="center">
            <n-button v-if="a.keys" size="small" secondary @click="expand(a.name)">{{keys.channel===a.name?'收起 Key':'查看 Key'}}</n-button>
            <n-switch :aria-label="'启用 '+a.name" :disabled="!attached(a)" :value="attached(a)&&!draft.disabled_channels.includes(a.name)" @update:value="v=>toggle(a.name,v)"/>
          </n-space>
        </div>
        <div class="catalog-mapping" v-if="a.editable">
          <n-input v-if="a.mapped" v-model:value="a.dest" :placeholder="original||id||'留空使用对外模型 ID'" maxlength="256" :aria-label="'上游模型 '+a.name"><template #prefix><span class="catalog-meta">上游 ID</span></template></n-input>
          <span v-else class="catalog-meta">{{a.bound?'保存后将从渠道移除此模型':'未设置渠道映射'}}</span>
          <n-button text :type="a.mapped?'error':'primary'" @click="attach(a)">{{a.mapped?'解除绑定':'绑定渠道'}}</n-button>
        </div>
        <div class="catalog-meta" v-else>来源固定 · {{a.upstream}}</div>
        <div v-if="keys.channel===a.name" class="catalog-keys">
          <n-input v-model:value="keys.q" clearable placeholder="搜索账号名或标识，回车查询" @keyup.enter="readKeys()" @clear="keys.q='';readKeys()"/>
          <p v-if="draft.fresh||dirty" class="catalog-meta">请先保存模型，再调整单把 Key。</p>
          <n-spin v-if="keys.loading" size="small"/>
          <div v-else-if="keys.error" class="catalog-danger">{{keys.error}} <button class="channel-action" @click="readKeys()">重试</button></div>
          <n-empty v-else-if="!keys.rows.length" description="没有匹配的账号"/>
          <div class="catalog-route" v-for="k in keys.rows" :key="k.id">
            <div><strong>{{k.name||k.identity}}</strong> · {{poolStateLabel(k)}}
              <div class="catalog-meta">{{ k.channel_type==='gpt'?'GPT 策略':k.model_routes?'独立映射':a.editable?'跟随渠道':'固定来源' }} · {{k.models.includes(original)?'已映射 → '+accountTarget(k,original,a.upstream):'未映射此型号'}}</div>
            </div>
            <n-space v-if="k.can_map_models">
              <n-button v-if="a.editable && a.mapped" size="small" :disabled="dirty||draft.fresh" :type="k.models.includes(original)?'error':'primary'" text @click="changeKey(a,k)">{{k.models.includes(original)?'解除映射':'添加映射'}}</n-button>
              <n-button size="small" :disabled="dirty||draft.fresh" @click="setupIds=[k.id]">模型与分组</n-button>
            </n-space>
          </div>
          <n-pagination v-if="keys.total>8" :page="keys.page" :item-count="keys.total" :page-size="8" :page-slot="4" @update:page="readKeys"/>
        </div>
      </section>
    </section>
    <section v-if="tab==='groups'" class="me-section">
      <div class="catalog-context"><b>已开启 {{countGroups}} / {{bindings.groups.length}} 个分组</b>
        <n-space><n-button size="small" secondary :disabled="!id" @click="bindings.groups.forEach(g=>g.allow=true)">全部开启</n-button>
          <n-button size="small" quaternary @click="bindings.groups.forEach(g=>g.allow=null)">重置选择</n-button></n-space>
      </div>
      <n-input v-model:value="groupFilter" clearable placeholder="搜索分组"/>
      <p class="catalog-meta">可在指定分组暂停此型号。开启后仍须绑定有该型号的账号，并配置有效定价。</p>
      <n-empty v-if="!shownGroups.length" description="没有匹配的分组"/>
      <div class="catalog-route" v-for="g in shownGroups" :key="g.id">
        <n-checkbox :checked="allowed(g)" :disabled="!id" @update:checked="v=>g.allow=v">
          <b>{{g.name}}</b> · ×{{g.rate_multiplier}} {{g.key_access==='exclusive'?' · 专属':''}} {{g.status!=='active'?' · 已停用':''}}
          <div class="catalog-meta" v-if="!allowed(g)">该分组已暂停</div>
        </n-checkbox>
        <n-button v-if="!draft.fresh" :disabled="dirty" secondary size="small" @click="price(draft,g.id)">分组定价</n-button>
      </div>
    </section>
    <section v-if="tab==='history' && !draft.fresh" class="me-section">
      <h3>变更记录</h3>
      <CatalogHistory kind="model" :target="original"/>
    </section>
  </div>
  <template #footer>
    <div v-if="draft" class="catalog-footer">
      <div class="me-tools">
        <label>上架 <n-switch v-model:value="draft.published" aria-label="上架"/></label>
        <n-button text :type="tab==='groups'?'primary':'default'" @click="tab=tab==='groups'?'info':'groups'">分组开关 · {{countGroups}}/{{bindings.groups.length}}</n-button>
        <n-button v-if="!draft.fresh" text :type="tab==='history'?'primary':'default'" @click="tab=tab==='history'?'info':'history'">变更记录</n-button>
      </div>
      <n-space><n-button :disabled="saving" @click="close">取消</n-button><n-button type="primary" :loading="saving" @click="save">{{draft.fresh?(draft.published?'上架模型':'保存模型'):'保存修改'}}</n-button></n-space>
    </div>
  </template>
</n-modal>
<AdminEditor :show="!!priceReview && !renamed" title="确认调整调用价格" :busy="saving" action="确认保存" @submit="save" @update:show="priceReview=null">
  <div v-if="priceReview" class="catalog-impact">
    <strong>{{priceScope}} · {{priceReview.models.length}} 个模型</strong>
    <div class="catalog-scroll">{{priceReview.models.join('、')}}</div>
    <p>{{rateText(priceReview.rule)}}</p>
    <p v-if="priceReview.rule.price_rules.official_model">后续将跟随 {{priceReview.rule.price_rules.official_model}} 的官方价。</p>
    <p v-if="following.length" class="catalog-danger">以下型号将停止跟随原定价来源。{{following.map(m=>m.model).join('、')}}</p>
    <p>保存后，以上模型的新请求按本次定价规则结算。分组价优先于全局价，历史账单不变。</p>
  </div>
</AdminEditor>
<AdminEditor :show="renaming" title="修改模型 ID" :danger="true" :busy="saving" action="确认改名"
  @submit="save" @update:show="renaming=false;priceReview=null">
  <div class="catalog-impact" v-if="bindings">
    <strong>{{original}}</strong><strong> → {{id}}</strong>
    <p v-if="priceReview">同步更新{{priceScope}} · {{priceReview.models.join('、')}} · {{rateText(priceReview.rule)}}</p>
    <p v-if="priceReview && following.length" class="catalog-danger">所选型号将停止跟随原定价来源。</p>
    <p>{{routes.length}} 条渠道 · {{routes.reduce((n,a)=>n+a.overrides,0)}} 把独立映射的 Key · {{countGroups}} 个授权分组 · {{bindings.prices}} 条精确定价</p>
    <p v-if="bindings.references.length">使用本型号作为替代的模型将同步更新。{{bindings.references.join('、')}}</p>
    <p>渠道、Key 映射、分组授权和自定义精确定价会随 ID 迁移。内置价和通配规则按新 ID 匹配。旧 ID 将停止服务，客户端和用户密钥白名单需要同步修改。</p>
  </div>
</AdminEditor>
<AdminEditor :show="!!keyEdit" :title="keyEdit?.remove?'解除 Key 映射':'添加 Key 映射'" :danger="!!keyEdit?.remove" :busy="saving"
  :action="keyEdit?.remove?'确认解除':'确认添加'" @submit="saveKey" @update:show="keyEdit=null">
  <div v-if="keyEdit" class="catalog-impact">
    <b>{{keyEdit.k.name||keyEdit.k.identity}} · {{original}}</b>
    <p>只修改这把 Key 的可用模型。下次保存渠道时会覆盖此选择。</p>
    <p class="catalog-danger" v-if="keyEdit.remove&&keyEdit.k.models.length===1">这是最后一个映射，解除后这把 Key 将没有可调用的型号。</p>
    <p v-if="!keyEdit.remove">渠道上游模型 · {{keyEdit.upstream}}</p>
  </div>
</AdminEditor>
<Pricing v-if="target" :target="target" @close="target=null" @saved="refresh"/>
<AccountSetup v-if="setupIds.length" :ids="setupIds" @close="setupIds=[]" @saved="refresh"/>
</Load>`,
  };

  /* ---------------- tab 3 模型定价 ---------------- */

  const NEW_PRICE = () => ({ model_pattern: "", group_id: 0, price_rules:{image:{},effort:{},tiers:[],windows:[]},
    billing_mode: "token", input_price: 0, output_price: 0,
    cache_read_price: 0, cache_write_price: 0, per_request_price: 0,
    long_threshold: 0, long_input_price: null, long_output_price: null,
    long_cache_read_price: null, long_cache_write_price: null, notes: "" });

  const MODEL_LEVELS = ["none","minimal","low","medium","high","xhigh","max"];
  const MODEL_SIZES = ["1K","2K","4K"];
  const MODEL_RATES = [
    { key:"input_price", label:"输入", step:0.1 },
    { key:"output_price", label:"输出", step:0.1 },
    { key:"cache_read_price", label:"缓存读", step:0.01 },
    { key:"cache_write_price", label:"缓存写", step:0.01 },
  ];
  const togglePriceImage = (p, enabled) => {
    if (enabled) p.price_rules.image_tokens = {input_price:null, cache_read_price:null};
    else delete p.price_rules.image_tokens;
  };

  // Model editing and price preview share the same draft shape and save contract.
  // Copy nested rules so closing the editor cannot change the original price.
  const modelPriceDraft = (row, official = false) => {
    const p = NEW_PRICE();
    if (official) Object.assign(p, {provider:"",source_url:"",follow_sync:false});
    for (const field of Object.keys(p)) {
      if (field !== "price_rules" && row?.[field] !== undefined) p[field] = row[field];
    }
    Object.assign(p.price_rules, JSON.parse(JSON.stringify(row?.price_rules || {})));
    p.price_rules.tiers ??= [];
    p.price_rules.windows ??= [];
    p.group_id = row?.group_id_str ?? (row?.group_id || 0);
    p.notes ||= "";
    if (official) {
      p.provider ||= "";
      p.source_url ||= "";
    }
    return p;
  };

  const modelPriceRule = (p, {official = false, useOwnPrice = false} = {}) => {
    const cleanMap = m => Object.fromEntries(Object.entries(m).filter(([,v]) => v != null));
    const rules = p.price_rules, token = p.billing_mode === "token", perRequest = p.billing_mode === "per_request";
    const image = token && rules.image_tokens;
    if (!p.model_pattern.trim()) throw new Error("请填写模型名");
    if (image && [image.input_price,image.cache_read_price].some(n=>n==null))
      throw new Error("请填写图片输入和图片缓存读取单价");
    if (token && [p.input_price,p.output_price,p.cache_read_price].some(n=>n==null))
      throw new Error("请填写输入、输出和缓存读取单价");
    if (perRequest && p.per_request_price==null) throw new Error("请填写默认单价");
    const sorted = token ? rules.tiers.slice().sort((a,b)=>a.minimum-b.minimum) : [];
    if (sorted.some((t,i)=>t.minimum==null || t.input_price==null || t.output_price==null ||
        (t.maximum!=null && t.minimum>t.maximum) || (i && (sorted[i-1].maximum??Infinity)>=t.minimum)))
      throw new Error("区间输入和输出单价为必填项，上下限均包含在内且不能重叠");
    const windows = p.billing_mode==="free" ? [] : rules.windows;
    const minutes = new Set();
    const minute = time => /^(?:[01]\d|2[0-3]):[0-5]\d$/.test(time) ? +time.slice(0,2)*60 + +time.slice(3) : null;
    for (const w of windows) {
      const start = minute(w.start), end = w.end==="24:00" ? 1440 : minute(w.end);
      if (start==null || end==null || start===end || w.multiplier==null)
        throw new Error("请填写有效的起止时间和倍率");
      for (let i=start; i<(end<start ? end+1440 : end); i++) {
        if (minutes.has(i%1440)) throw new Error("时段不能重叠");
        minutes.add(i%1440);
      }
    }
    return {
      model_pattern:p.model_pattern.trim(),
      ...(official ? {provider:p.provider.trim(),source_url:p.source_url.trim(),follow_sync:p.follow_sync} : {}),
      use_own_price:!!useOwnPrice, group_id:p.group_id || null, billing_mode:p.billing_mode,
      input_price:Number(p.input_price)||0, output_price:Number(p.output_price)||0,
      cache_read_price:Number(p.cache_read_price)||0, cache_write_price:Number(p.cache_write_price)||0,
      per_request_price:Number(p.per_request_price)||0, long_threshold:Number(p.long_threshold)||0,
      long_input_price:orNull(p.long_input_price), long_output_price:orNull(p.long_output_price),
      long_cache_read_price:orNull(p.long_cache_read_price), long_cache_write_price:orNull(p.long_cache_write_price),
      price_rules:{
        official_model:rules.official_model, official_revision:rules.official_revision,
        image_tokens:image || undefined,
        cache_write_1h_price:token && !image ? rules.cache_write_1h_price ?? undefined : undefined,
        image:perRequest ? cleanMap(rules.image) : {},
        tiers:sorted, effort:token ? cleanMap(rules.effort) : {}, windows,
      },
      notes:p.notes || null,
    };
  };

  const ModelPriceAdjustments = {
    props:{p:Object},
    setup(props) {
      const calendar = ref("daily");
      const calendars = [
        {value:"daily",label:"每日生效（周一至周日）"},
        {value:"cn_weekday",label:"周一至周五，节假日除外"},
      ];
      const locked = computed(()=>!!props.p.price_rules.official_model);
      const context = computed(()=>props.p.billing_mode==="token" && !props.p.price_rules.image_tokens);
      const addTier = () => {
        const p=props.p, tiers=p.price_rules.tiers, last=tiers.at(-1);
        if (last && last.maximum==null) return msg.warning("请先填写上一档的上限");
        tiers.push({minimum:last?last.maximum+1:0, maximum:null, input_price:p.input_price??0,
          output_price:p.output_price??0, cache_read_price:null,cache_write_price:null});
      };
      const addWindow = () => {
        const windows=props.p.price_rules.windows, last=windows.at(-1);
        windows.push({start:last ? (last.end==="24:00"?"00:00":last.end) : "00:00",end:last?"":"08:00",
          multiplier:1,calendar:last?.calendar||calendar.value});
      };
      const tierFields = {minimum:"最小 Token",maximum:"最大 Token",input_price:"输入",output_price:"输出",cache_write_price:"缓存写入",cache_read_price:"缓存读取"};
      return {calendar,calendars,locked,context,addTier,addWindow,tierFields,levels:MODEL_LEVELS,rates:MODEL_RATES};
    },
    template:`
<div class="mpf-controls">
  <section v-if="context && (!locked || p.price_rules.tiers.length || p.long_threshold)" class="mpf-section">
    <div class="mpf-heading">
      <h3>上下文区间定价</h3><span>按实际输入 Token（含缓存）匹配，含上下限</span>
      <n-button v-if="!locked" text type="primary" :disabled="p.price_rules.tiers.length>=32" @click="addTier">＋ 添加区间</n-button>
    </div>
    <div class="mpf-rows" v-for="(tier,i) in p.price_rules.tiers" :key="i">
      <div class="mpf-grid mpf-six">
        <label v-for="(title,k) in tierFields" :key="k">{{title}}
          <n-input-number v-model:value="tier[k]" :disabled="locked" :min="0" :precision="k==='minimum'||k==='maximum'?0:undefined"
            :placeholder="k==='maximum'?'不限':k==='minimum'?'0':'默认'" :show-button="false"/>
        </label>
      </div>
      <n-button v-if="!locked" text type="error" :aria-label="'移除第 '+(i+1)+' 个区间'" @click="p.price_rules.tiers.splice(i,1)">移除区间</n-button>
    </div>
    <p v-if="p.price_rules.tiers.length && p.long_threshold">设置区间后，原长档价暂停使用。移除所有区间后恢复。</p>
    <details class="mpf-long" v-if="!p.price_rules.tiers.length" :open="!!p.long_threshold">
      <summary>长档定价</summary>
      <div class="mpf-grid mpf-five">
        <label>长档阈值<n-input-number v-model:value="p.long_threshold" :disabled="locked" :show-button="false" :precision="0" :min="0" :step="1000"/></label>
        <template v-if="p.long_threshold>0">
          <label v-for="r in rates" :key="r.key">长档{{r.label}}
            <n-input-number v-model:value="p['long_'+r.key]" :disabled="locked" :min="0" :step="r.step" :show-button="false" placeholder="默认"/>
          </label>
        </template>
      </div>
      <p>实际输入超过阈值时使用长档价，单价留空沿用默认价。阈值填 0 可关闭。</p>
    </details>
  </section>
  <section v-if="!locked || p.price_rules.windows.length" class="mpf-section">
    <div class="mpf-heading">
      <h3>时间段定价</h3><span v-if="!p.price_rules.windows.length">可选</span>
      <n-button v-if="!locked" text type="primary" :disabled="p.price_rules.windows.length>=48" @click="addWindow">＋ 添加时间段</n-button>
    </div>
    <div class="mpf-grid mpf-pair">
      <label>时区<n-input value="Asia/Shanghai (UTC+08:00)" readonly/></label>
      <label v-if="!p.price_rules.windows.length">生效日<n-select v-model:value="calendar" :options="calendars"/></label>
      <p v-else>包含开始时刻，不含结束时刻。可跨午夜，时段倍率与分组和思考倍率相乘。</p>
    </div>
    <div class="mpf-rows" v-for="(w,i) in p.price_rules.windows" :key="i">
      <div class="mpf-grid mpf-window">
        <label>生效日<n-select :value="w.calendar||'daily'" :disabled="locked" :options="calendars" @update:value="v=>w.calendar=v"/></label>
        <label>开始时间<n-input v-model:value="w.start" :disabled="locked" placeholder="09:00" maxlength="5"/></label>
        <label>结束时间<n-input v-model:value="w.end" :disabled="locked" placeholder="12:00" maxlength="5"/></label>
        <label>倍率<n-input-number v-model:value="w.multiplier" :disabled="locked" :min="0" :max="1000" :step="0.1" :show-button="false"/></label>
      </div>
      <n-button v-if="!locked" text type="error" :aria-label="'移除第 '+(i+1)+' 个时段'" @click="p.price_rules.windows.splice(i,1)">移除时段</n-button>
    </div>
    <p v-if="p.price_rules.windows.some(w=>w.calendar==='cn_weekday')">按 2026、2027 年国务院放假安排排除节假日。周末调休上班和未收录年份均不应用该时段倍率。</p>
  </section>
  <section v-if="context && (!locked || Object.keys(p.price_rules.effort).length)" class="mpf-section">
    <h3>思考等级倍率</h3>
    <p>按最终转发的思考等级计算整次调用费用。留空按 1 倍计算。</p>
    <div class="mpf-grid mpf-effort">
      <label v-for="level in levels" :key="level">{{level}}
        <n-input-number v-model:value="p.price_rules.effort[level]" :disabled="locked" :min="0" :max="1000" :show-button="false" placeholder="默认 1"/>
      </label>
    </div>
  </section>
</div>
    `,
  };

  const ModelPriceFields = {
    components:{ModelPriceAdjustments},
    props:{p:Object, official:Boolean, inline:Boolean},
    setup(props) {
      const image = computed(()=>props.p.billing_mode==="token" && props.p.price_rules.image_tokens);
      const locked = computed(()=>!!props.p.price_rules.official_model);
      const flash1214 = computed(()=>/^(?:deepseek\/)?deepseek-v4\.1-flash-1214(?:-free)?$/i.test(props.p.model_pattern.trim()));
      const applyFlashPrices = () => {
        const p=props.p;
        Object.assign(p, NEW_PRICE(), {
          model_pattern:p.model_pattern, group_id:p.group_id, notes:p.notes,
          input_price:0.15, output_price:0.60, cache_read_price:0.003, cache_write_price:0.15,
        });
        p.price_rules.windows = [["09:00","12:00"],["14:00","18:00"]].map(([start,end]) =>
          ({start,end,multiplier:2,calendar:"cn_weekday"}));
        msg.success("已填入闲时单价和两个高峰时段，保存后生效");
      };
      return {image,locked,flash1214,applyFlashPrices,sizes:MODEL_SIZES,toggleImage:v=>togglePriceImage(props.p,v)};
    },
    template:`
<div class="mpf-controls" :class="{'mpf-inline':inline}">
  <section class="mpf-section" v-if="p.billing_mode==='token'">
    <div class="mpf-heading">
      <h3>默认价格</h3>
      <span>{{image?'按实际用量计费':'未命中区间时使用'}} · 美元/1M</span>
      <n-checkbox v-if="!locked" :checked="!!image" :disabled="!!p.long_threshold || !!p.price_rules.tiers.length"
        @update:checked="toggleImage">按图片 Token 分开计费</n-checkbox>
    </div>
    <div class="mpf-grid mpf-five" v-if="image">
      <label>文字输入<n-input-number v-model:value="p.input_price" :min="0" :disabled="locked" :show-button="false"/></label>
      <label>文字缓存读取<n-input-number v-model:value="p.cache_read_price" :min="0" :disabled="locked" :show-button="false"/></label>
      <label>图片输入<n-input-number v-model:value="image.input_price" :min="0" :disabled="locked" :show-button="false"/></label>
      <label>图片缓存读取<n-input-number v-model:value="image.cache_read_price" :min="0" :disabled="locked" :show-button="false"/></label>
      <label>图片输出<n-input-number v-model:value="p.output_price" :min="0" :disabled="locked" :show-button="false"/></label>
    </div>
    <div class="mpf-grid mpf-five" v-else>
      <label><span class="mpf-required">输入</span><n-input-number v-model:value="p.input_price" :min="0" :disabled="locked" :step="0.1" :show-button="false"/></label>
      <label><span class="mpf-required">输出</span><n-input-number v-model:value="p.output_price" :min="0" :disabled="locked" :step="0.1" :show-button="false"/></label>
      <label>缓存写入（5 分钟）<n-input-number v-model:value="p.cache_write_price" :min="0" :disabled="locked" :step="0.01" :show-button="false" placeholder="默认 0"/></label>
      <label>缓存写入（1 小时）<n-input-number v-model:value="p.price_rules.cache_write_1h_price" :min="0" :disabled="locked" :step="0.01" :show-button="false" clearable placeholder="同基础价"/></label>
      <label><span class="mpf-required">缓存读取</span><n-input-number v-model:value="p.cache_read_price" :min="0" :disabled="locked" :step="0.01" :show-button="false"/></label>
    </div>
    <p v-if="image">输入不含已缓存部分，多张图片按总用量计费。</p>
    <p v-if="flash1214 && !official && !locked">
      <n-button type="primary" text @click="applyFlashPrices">填入 Flash 1214 官方峰谷价</n-button>
      按 <a href="https://api-docs.deepseek.com/quick_start/pricing/" target="_blank" rel="noopener noreferrer">DeepSeek 2026 年 12 月报价</a> 手动填入，不跟随官方价目表。缓存写按未命中输入价计。周一至周五 09–12 点、14–18 点 ×2，中国节假日除外。
    </p>
  </section>
  <section class="mpf-section" v-else-if="p.billing_mode==='per_request'">
    <div class="mpf-heading"><h3>默认价格</h3><span>美元/次，图片可按分辨率设置每张单价</span></div>
    <div class="mpf-grid mpf-four">
      <label><span class="mpf-required">默认单价</span>
        <n-input-number v-model:value="p.per_request_price" :min="0" :disabled="locked" :step="0.001" :show-button="false"/>
      </label>
      <label v-for="size in sizes" :key="size">{{size}} · 美元/张
        <n-input-number v-model:value="p.price_rules.image[size]" :min="0" :disabled="locked" :show-button="false" clearable placeholder="默认单价"/>
      </label>
    </div>
    <p>按请求尺寸的短边归档，1K ≤ 1024，2K ≤ 2048，其余为 4K。留空使用默认单价。</p>
  </section>
  <section class="mpf-section" v-else-if="p.billing_mode==='free'"><h3>免费</h3></section>
  <ModelPriceAdjustments v-if="inline && p.billing_mode!=='free'" :p="p"/>
</div>
    `,
  };

  const Pricing = {
    components: { ...listComponents, CatalogHistory, OfficialPicker, ModelPriceFields, ModelPriceAdjustments },
    props: { target:Object, official:Boolean }, emits: ["close","saved"],
    setup(props,{emit}) {
      const rows = ref([]);
      const cat = ref({});
      const groups = ref([]);
      const blank=()=>modelPriceDraft(null,props.official);
      const p = reactive(blank());
      const officialName=ref("");
      const path=props.official?"/admin/pricing/official":"/admin/pricing";
      const params = adminParams(), version = ref(""), preview = ref(null), history = ref(false);
      const sample = reactive({ size:null,effort:null,date:null,clock:null,in_tok: 1000, out_tok: 500, cache_read: 0, cache_write: 0, cache_write_1h:0, units: 1, image_input:0, image_cache_read:0 });
      const imageRates=computed(()=>p.billing_mode==="token" && p.price_rules.image_tokens);
      const hourlyWrite=computed(()=>p.billing_mode==="token" && !imageRates.value && p.price_rules.cache_write_1h_price!=null);
      const levels=MODEL_LEVELS, resolutions=MODEL_SIZES, rates=MODEL_RATES;
      const selectOpts=list=>list.map(value=>({label:value,value}));
      const compareId=ref(null);
      const compareGroup=computed(()=>groups.value.find(g=>g.id===compareId.value));
      const compareOptions=computed(()=>groups.value.map(g=>({label:g.name+" ×"+g.rate_multiplier,value:g.id})));
      const priceCell = (r, key) => {
        const image=r.price_rules?.image_tokens;
        const label=(name,v)=>name+" "+priceText(v)+(compareGroup.value?" → "+priceText(v*compareGroup.value.rate_multiplier):"");
        if(key==="cache_write_price" && r.price_rules?.cache_write_1h_price!=null)
          return pair(label("5 分钟",r[key]),label("1 小时",r.price_rules.cache_write_1h_price));
        if(image){
          if(key==="cache_write_price")return "—";
          return key==="output_price"?label("图",r[key]):pair(label("文",r[key]),label("图",image[key]));
        }
        if(compareGroup.value){
          const value=r.billing_mode==="token" ? r[key] :
            r.billing_mode==="per_request" && key==="input_price" ? r.per_request_price : null;
          if(value==null)return "—";
          const unit=r.billing_mode==="per_request"?" /次":"";
          return pair(priceText(value)+unit,priceText(value*compareGroup.value.rate_multiplier)+unit);
        }
        if (r.billing_mode === "per_request" && key === "input_price") return priceText(r.per_request_price) + " /次";
        if (r.billing_mode !== "token") return h("span", { class: "al-subtle" }, "—");
        if (!r.long_threshold || r.price_rules?.tiers?.length) return priceText(r[key]);
        return pair(priceText(r[key]), "长档 " + priceText(r["long_" + key] ?? r[key]));
      };
      const describeRules=r=>{
        const rules=r.price_rules||{},tags=[];
        if(r.billing_mode==="per_request")for(const [k,v] of Object.entries(rules.image||{}))tags.push(k+" $"+v);
        if(r.billing_mode==="token"){
          if(rules.image_tokens)tags.push("按图片 Token");
          if(rules.cache_write_1h_price!=null)tags.push("按缓存写入时长");
          if(rules.tiers?.length)tags.push(rules.tiers.length+" 个区间");
          else if(r.long_threshold)tags.push("长档 > "+nf(r.long_threshold));
          if(Object.keys(rules.effort||{}).length)tags.push("思考倍率");
        }
        if(rules.windows?.length)tags.push(rules.windows.length+" 个时段"+(rules.windows.some(w=>w.calendar==="cn_weekday")?" · 含节假日排除":""));
        return tags.join(" · ")||"基础价";
      };
      const samples = computed(()=>imageRates.value?
        {in_tok:"文字输入",image_input:"图片输入",out_tok:"图片输出",cache_read:"文字缓存读",image_cache_read:"图片缓存读"}:
        {in_tok:"普通输入",out_tok:"输出",cache_read:"缓存读",
          ...(hourlyWrite.value?{cache_write:"5 分钟缓存写",cache_write_1h:"1 小时缓存写"}:{cache_write:"缓存写"}),units:"按次数量"});
      let first = true;
      const busy = reactive({ save: false, seed: false, imp: false, sync:false, schedule:false });
      const subsidy=ref(null), subsidyOpen=ref(false);
      const limits=reactive({per_request_usd:0,daily_budget_usd:0,min_margin_percent:null,max_profit_share_percent:null});
      const subsidyPath="/admin/pricing/cache-switch-subsidy";
      const subsidyActive=computed(()=>limits.per_request_usd>0 && limits.daily_budget_usd>0 &&
        limits.min_margin_percent<100 && limits.max_profit_share_percent>0);
      const canSaveSubsidy=computed(()=>Object.values(limits).every(v=>Number.isFinite(v)&&v>=0) &&
        limits.min_margin_percent<=100 && limits.max_profit_share_percent<=100 &&
        Object.keys(limits).some(k=>limits[k]!==subsidy.value?.[k]));
      const openSubsidy=async()=>{
        if(busy.subsidy)return;
        busy.subsidy=true;
        try {
          const data=await api("GET",subsidyPath);
          subsidy.value=data;
          for(const k of Object.keys(limits))limits[k]=data[k];
          subsidyOpen.value=true;
        } catch(e){msg.error(e.message);}
        finally {busy.subsidy=false;}
      };
      const saveSubsidy=async()=>{
        if(busy.subsidy||!canSaveSubsidy.value)return;
        busy.subsidy=true;
        try {
          subsidy.value=await api("PUT",subsidyPath,{revision:subsidy.value.revision,...limits});
          subsidyOpen.value=false;
          msg.success(subsidy.value.enabled?"已保存切号补贴设置":"设置已保存，切号补贴已暂停");
        } catch(e){msg.error(e.message);}
        finally {busy.subsidy=false;}
      };
      const syncState=ref({}), syncDetails=ref(false);
      const intervals=[{value:0,label:"关闭自动更新"},...[1,6,12,24].map(value=>({value,label:"每 "+value+" 小时"}))];
      const syncLabel=r=>r.manual?"手动维护":({litellm:"LiteLLM",pending:"等待同步"}[r.sync_source]||"厂商核价");
      const initialQuery = props.target ? props.target.model || "" : params.get("model") || "";
      const existing=ref(null);
      const links=ref({});
      const follows=computed(()=>Object.hasOwn(links.value,p.model_pattern.trim()) ? links.value[p.model_pattern.trim()] : "");
      const file = ref(null);
      const showEditor = ref(false), initialPrice=ref("");
      const dirty=computed(() => (showEditor.value && JSON.stringify(p)!==initialPrice.value) ||
        (subsidyOpen.value && Object.keys(limits).some(k=>limits[k]!==subsidy.value?.[k])));
      P.useAdminDraftGuard(dirty);
      const canClose=()=> !busy.save && !busy.subsidy && (!dirty.value || window.confirm("放弃未保存的定价修改？"));
      const closeEditor=()=>{
        if (!canClose()) return;
        subsidyOpen.value=false;
        showEditor.value=false;
      };
      const startEditor=()=>{initialPrice.value=JSON.stringify(p);showEditor.value=true;};
      const openNew = (model="",groupId=0) => {
        officialName.value="";
        Object.assign(p,blank(),{model_pattern:model,group_id:groupId});
        startEditor();
      };

      const s = useFetch(() => Promise.all([api("GET", path),
        api("GET", "/admin/groups")]), r => {
        P.restoreRowIds(r[1].groups, ["id"]);
        for (const row of r[0].pricing || []) P.restoreRecordIds(row, ["id", "group_id"]);
        rows.value = r[0].pricing || [];
        links.value = r[0].links || {};
        cat.value = r[0].catalog || {};
        if (props.official) syncState.value = r[0].sync;
        version.value = r[0].version;
        groups.value = r[1].groups || [];
        if (first && props.target?.create) openNew();
        else if (first && initialQuery && !props.official) {
          const gid = props.target?.group_id ?? pricingGroup(params);
          const row = rows.value.find(x => x.model_pattern===initialQuery && (x.group_id || 0)===gid)
            || (r[0].case_sensitive===false && rows.value.filter(x => x.model_pattern.toLowerCase() === initialQuery.toLowerCase() && (x.group_id || 0) === gid).sort((a,b)=>a.model_pattern<b.model_pattern?-1:1)[0]);
          existing.value=row;
          if (row) edit(row);
          else openNew(initialQuery,gid);
        }
        first = false;
      });

      const syncNow=async()=>{
        if(busy.sync||busy.schedule)return;
        busy.sync=true;
        try {
          const result=await api("POST",path+"/sync",{});
          const summary="新增 "+result.added+" 条，更新 "+result.changed+" 条，联动 "+result.updated+" 条定价";
          if(result.errors.length)msg.warning(result.errors.join("、")+" 更新失败，其余来源已同步。"+summary);
          else msg.success("同步完成，"+summary);
        }catch(e){msg.error(e.message);}
        finally{await s.reload();busy.sync=false;}
      };
      const setSchedule=async interval_hours=>{
        if(busy.sync||busy.schedule)return;
        busy.schedule=true;
        try{
          syncState.value=await api("PUT",path+"/schedule",{interval_hours});
          msg.success(interval_hours?"已设为每 "+interval_hours+" 小时同步":"已关闭自动更新");
        }catch(e){msg.error(e.message);}
        finally{busy.schedule=false;}
      };
      const fillMissing=model=>{
        syncDetails.value=false;
        openNew(model);
        if(model.startsWith("gpt-image-")){togglePriceImage(p,true);p.provider="OpenAI";}
        initialPrice.value=JSON.stringify(p);
      };
      if(props.target){
        watch(showEditor,(val,prev)=>{if(prev&&!val)emit("close");});
        watch(s.error,e=>{if(e){msg.error(e);emit("close");}});
      }
      const gopts = computed(() => [{ label: "全局(所有分组)", value: 0 }].concat(
        groups.value.map((g) => ({ label: g.name, value: g.id }))));
      const gname = (id) => {
        if (!id) return null;
        const g = groups.value.filter((x) => x.id === id)[0];
        return g ? g.name : "#" + id;
      };
      const filters = computed(() => [
        ...(props.official ? [{key:"sync_source",placeholder:"全部来源",options:selectOpts([...new Set(rows.value.map(syncLabel))]),read:syncLabel}] : []),
        props.official ? { key:"provider",placeholder:"全部厂商",options:selectOpts([...new Set(rows.value.map(r=>r.provider).filter(Boolean))].sort()) } :
          { key: "group_id", placeholder: "全部分组", options: gopts.value, read: r => r.group_id || 0 },
        { key: "billing_mode", placeholder: "全部模式", options: MODE_OPTS },
      ]);
      const searchText = r => [r.model_pattern, r.provider, r.notes, r.price_rules?.official_model].join(" ");
      const longCount = computed(() =>
        rows.value.filter((r) => r.long_threshold||r.price_rules?.tiers?.length).length);
      const expandedRules = computed(() => {
        const { tiers, effort, windows } = p.price_rules;
        const tokenRules = p.billing_mode === "token" &&
          (tiers.length || Object.values(effort).some(v => v != null));
        return tokenRules || windows.length ? ["advanced"] : [];
      });

      const fill = r => Object.assign(p,modelPriceDraft(r,props.official));
      const edit = (r) => {
        fill(r);
        officialName.value=props.official?r.model_pattern:"";
        startEditor();
      };
      const applyOfficial = r => {
        fill({...r,model_pattern:p.model_pattern.trim()||r.model_pattern,group_id:p.group_id,notes:p.notes});
        p.price_rules.official_model=r.model_pattern;
        p.price_rules.official_revision=r.revision;
      };
      const manual = () => {
        delete p.price_rules.official_model;
        delete p.price_rules.official_revision;
      };

      const save = () => {
        let rule;
        try { rule=modelPriceRule(p,{official:props.official,useOwnPrice:follows.value}); }
        catch (e) { return msg.warning(e.message); }
        inspect(rule);
      };
      const restorePreview = result => {
        if (result.previous) P.restoreRecordIds(result.previous, ["id", "group_id"]);
        for (const row of result.bound || []) P.restoreRecordIds(row, ["group_id"]);
        for (const row of result.impacts || []) P.restoreRecordIds(row.group, ["id"]);
      };
      const inspect = async (rule, id = null) => {
        busy.save = true;
        try {
          if(props.official && !officialName.value && !id && rows.value.some(r=>r.model_pattern===rule.model_pattern))
            return msg.warning("该型号已有官方价，请在列表中编辑");
          const inputs=rule.price_rules?.image_tokens ? {...sample,cache_write:0,units:1} : {...sample,image_input:0,image_cache_read:0};
          if(id!=null || rule.price_rules?.cache_write_1h_price==null)inputs.cache_write_1h=0;
          const result = await api("POST", path+"/preview", { rule, version:version.value, removing: id != null, ...inputs });
          if (version.value !== result.version) throw new Error("价格已更新，请关闭编辑并刷新列表后重试");
          restorePreview(result);
          preview.value = { ...result, rule, id };
        } catch (e) { msg.error(e.message); }
        finally { busy.save = false; }
      };
      const del = r => inspect(r, props.official?r.model_pattern:r.id_str ?? r.id);
      const inspectRemoval = async matches => {
        if (busy.save || !matches.length) return;
        const batch = matches.slice(), remove_ids = batch.map(r => r.id_str ?? r.id);
        busy.save = true;
        try {
          const result = await api("POST", "/admin/pricing/preview", { remove_ids, version:version.value, ...sample, cache_write_1h:0, image_input:0, image_cache_read:0 });
          if (version.value !== result.version) throw new Error("定价已变化，请刷新列表");
          restorePreview(result);
          preview.value = { ...result, batch, remove_ids };
        } catch (e) { msg.error(e.message); }
        finally { busy.save = false; }
      };
      const confirm = async () => {
        const { id, rule, version, remove_ids, delete_version } = preview.value;
        busy.save = true;
        try {
          if (remove_ids) {
            const result = await api("DELETE", "/admin/pricing", { remove_ids, delete_version });
            msg.success("已删除 " + result.deleted + " 条自定义定价");
            preview.value = null;
            await s.reload();
            return;
          }
          const result = props.official ? await api(id?"DELETE":"POST",path,{rule,version,confirmation:preview.value.confirmation})
            : id ? await api("DELETE", "/admin/pricing/" + id + qs({ version }))
            : await api("POST", "/admin/pricing" + qs({ version }), rule);
          msg.success((id ? "已删除 " : "已保存 ") + rule.model_pattern);
          preview.value = null;
          if(props.target){
            initialPrice.value=JSON.stringify(p);
            if(props.target.mapping) emit("saved",{previous:version,version:result.version});
            else emit("saved");
            return;
          }
          showEditor.value = false;
          await s.reload();
        } catch (e) { msg.error(e.message); }
        finally { busy.save = false; }
      };
      const quote = v => !v ? "缺价 · 无法调用" : [
        MODE[v.mode], v.tier==="context"?"区间 "+v.context_min+"–"+(v.context_max??"不限"):v.tier==="long"?"长档":v.mode==="per_request"?v.resolution:"", v.effort_multiplier!=null?"思考 ×"+v.effort_multiplier:"",v.time_multiplier!=null?"时段 ×"+v.time_multiplier:"", "$" + Number(v.amount.toPrecision(9)),
        v.pattern || v.source].filter(Boolean).join(" · ");
      const importList = (list, label) => dlg.confirm({
        title: "合并导入定价", content: "将逐条校验 " + list.length + " 条价格，同名同分组规则会被覆盖。无效行跳过，其他规则保留。",
        positiveText: "确认导入", negativeText: "取消", onPositiveClick: () => doImport(list, label),
      });

      const exportJson = () => {
        const payload = { pricing: rows.value.map((r) => {
          const o = {};
          ["model_pattern", "group_id", "billing_mode", "input_price",
            "output_price", "cache_read_price", "cache_write_price",
            "per_request_price", "long_threshold", "long_input_price",
            "long_output_price", "long_cache_read_price",
            "long_cache_write_price", "price_rules","notes"].forEach((k) => {
            if (r[k] !== undefined) o[k] = r[k];
          });
          return o;
        }) };
        const url = URL.createObjectURL(new Blob(
          [JSON.stringify(payload, null, 2)], { type: "application/json" }));
        const a = document.createElement("a");
        a.href = url;
        a.download = "bitapi-pricing.json";
        a.click();
        URL.revokeObjectURL(url);
        msg.success("已导出 " + rows.value.length + " 条");
      };

      const doImport = (list, label) =>
        api("POST", "/admin/pricing/import", { pricing: list }).then((r) => {
          const skip = (r.skipped || []).length;
          if (skip) dlg.warning({ title: "已导入 " + r.imported + " 条，跳过 " + skip + " 条", positiveButtonProps:{type:"primary"},
            content: r.skipped.slice(0, 12).map(x => "第 " + x.row + " 行 " + x.error).join("、"), positiveText: "知道了" });
          else msg.success(label + "已导入 " + r.imported + " 条");
          return s.reload();
        }).catch((e) => msg.error(e.message));

      const seed = () => {
        busy.seed = true;
        fetch(BASE + "/pricing-seed.json").then((r) => {
          if (!r.ok) throw new Error("种子文件不可用(" + r.status + ")");
          return r.json();
        }).then((j) => importList(j.pricing || j, "种子价目"))
          .catch((e) => msg.error(e.message))
          .then(() => { busy.seed = false; });
      };

      const pick = (files) => {
        const f = files && files[0] && (files[0].file || files[0]);
        if (!f) return;
        busy.imp = true;
        f.text().then((txt) => {
          const j = JSON.parse(txt, (key, value, context) => {
            if (key !== "group_id" || typeof value !== "number" || Number.isSafeInteger(value)) return value;
            if (!P.isRecordId(context?.source)) throw new Error("大分组编号请使用十进制字符串");
            return context.source;
          });
          const list = Array.isArray(j) ? j : j.pricing;
          if (!Array.isArray(list)) throw new Error("格式应为 {pricing:[...]}");
          return importList(list, "文件");
        }).catch((e) => msg.error("导入失败:" + e.message))
          .then(() => { busy.imp = false; file.value = null; });
      };

      const cols = [
        { title: "模型", key: "model_pattern", cell: "al-main",
          render: r => h("div", { class: "al-identity" }, [
            h("span", { class: "al-logo" }, [P.provIcon(r.model_pattern, 21)]),
            pair(h("strong", { title: r.model_pattern }, r.model_pattern),
              r.price_rules?.official_model ? "跟随官方 · "+r.price_rules.official_model : r.notes),
          ]) },
        { title: props.official?"计费 / 绑定":"计费 / 范围", key: "billing_mode", width: "110px",
          render: r => pair(statusDot(MODE[r.billing_mode] || r.billing_mode,
            r.billing_mode === "free" ? "positive" : r.billing_mode === "per_request" ? "warning" : "accent"),
            props.official?r.bound_count+" 条绑定":gname(r.group_id) || "全局") },
        ...rates.map(({key, label}) => ({
          title: key === "input_price" ? "输入 / 按次" : label, key, width: "10.5%", cell: "al-money",
          render: r => priceCell(r, key),
        })),
        { title: "价格规则", key: "rules", width: "13%", cell: "al-rules", render: describeRules },
        actionCol(r => rowActions(r.model_pattern, () => edit(r), [
          { label: "删除", icon: "trash", danger: true, run: () => del(r) },
        ])),
      ];
      if(props.official) cols[0]={title:"模型 / 厂商",key:"model_pattern",cell:"al-main",render:r=>
        h("div",{class:"al-identity official-identity"},[
          h("span",{class:"al-logo"},[P.provIcon(r.model_pattern,21)]),
          h("div",{class:"al-pair"},[
            h("strong",r.model_pattern),
            h("div",{class:"al-detail",title:r.notes},[
              r.source_url?h("a",{href:r.source_url,target:"_blank",rel:"noopener noreferrer",class:"console-text-link"},(r.provider||"来源")+" ↗"):r.provider,
              (r.provider||r.source_url)?" · ":"",syncLabel(r),r.notes?" · "+r.notes:""
            ])
          ])
        ])};
      const groupRate=computed(()=>groups.value.find(g=>g.id===p.group_id)?.rate_multiplier);
      return Object.assign({ levels, resolutions, selectOpts, rows, filters, searchText, initialQuery,
        subsidy,subsidyOpen,limits,subsidyActive,canSaveSubsidy,openSubsidy,saveSubsidy,
        syncState,syncDetails,intervals,syncNow,setSchedule,absTime,fillMissing,priceText,
        officialName,applyOfficial,manual,groupRate,compareId,compareGroup,compareOptions,imageRates,
        cat, cols, p, busy, file, showEditor, openNew, dirty, canClose, closeEditor, gname, expandedRules,
        gopts, longCount, save, exportJson, seed, pick, sample, samples, preview, history, confirm, quote, POLICY, rateText,
        MODE_OPTS, nf, fmt, MONO,
        existing,follows,del,inspectRemoval,MODE,reset: () => {
          const scope=props.target?{model_pattern:p.model_pattern, group_id:p.group_id}:{};
          if(officialName.value)scope.model_pattern=officialName.value;
          Object.assign(p, blank(),scope); msg.info("已清空表单");
        } }, s);
    },
    template: `
<Load :loading="loading" :error="error" :on-retry="reload">
<template v-if="official">
<AdminIntro title="官方定价" note="同步厂商标准价，星渡仅用于核对型号。绑定后新请求跟随调价，历史账单不变。">
  <n-button secondary aria-label="刷新官方定价" :loading="loading" :disabled="busy.sync||busy.schedule" @click="reload">刷新</n-button>
  <n-button secondary @click="history=true">变更记录</n-button>
  <n-button type="primary" @click="openNew()">＋ 新增官方定价</n-button>
</AdminIntro>
<section class="official-sync" aria-label="价格同步">
  <div class="official-sync-status" aria-live="polite">
    <strong>{{busy.sync?'正在同步价格…':!syncState.available?'价格源已关闭':syncState.last_at?'上次同步 '+absTime(syncState.last_at):'尚未同步'}}</strong>
    <n-button v-if="syncState.last_at" text type="primary" @click="syncDetails=true">同步详情</n-button>
    <span v-if="syncState.errors?.length" class="catalog-danger">{{syncState.errors.join('、')}} 更新失败，已保留原价</span>
    <span v-else-if="syncState.last_at">新增 {{syncState.added}} · 更新 {{syncState.changed}} · 联动 {{syncState.updated}} 条定价</span>
    <small v-if="syncState.next_at!=null">{{syncState.next_at?'下次更新 '+absTime(syncState.next_at):'等待首次自动更新'}}</small>
  </div>
  <div class="official-sync-controls">
    <label>自动更新</label>
    <n-select aria-label="自动更新频率" :options="intervals" :value="syncState.interval_hours" :loading="busy.schedule"
      :disabled="!syncState.available||busy.sync||busy.schedule" @update:value="setSchedule"/>
    <n-button type="primary" secondary :loading="busy.sync" :disabled="!syncState.available||busy.schedule" @click="syncNow">一键同步</n-button>
  </div>
</section>
<n-drawer v-model:show="syncDetails" width="min(560px,100vw)">
  <n-drawer-content title="同步详情" closable>
    <div class="official-report">
      <b>{{syncState.automatic?'自动更新':'手动同步'}} · {{absTime(syncState.last_at)}}</b>
      <span v-if="syncState.last_success">上次完整成功 {{absTime(syncState.last_success)}}</span>
      <p v-if="syncState.errors?.length" class="catalog-danger">{{syncState.errors.join('、')}} 无有效报价，保留已有数据。开启自动更新后将在一小时内重试。</p>
      <p>本次取得 {{syncState.litellm}} 条厂商直供报价。星渡只用于核对型号，报价、折扣和分组倍率均不导入。</p>
      <p>新增 {{syncState.added}} 条，更新 {{syncState.changed}} 条，跳过 {{syncState.protected}} 条受保护或不完整的报价。已更新 {{syncState.updated}} 条绑定定价。</p>
      <b v-if="syncState.plaza_total">星渡 {{syncState.plaza_total}} 个型号中，{{syncState.missing?.length||0}} 个已跳过</b>
      <small v-if="syncState.excluded">另有 {{syncState.excluded}} 个型号缺少可核实的厂商独立报价，未收录。</small>
      <div class="official-missing" v-for="r in syncState.missing" :key="r.model">
        <div><strong>{{r.model}}</strong><small>{{r.reason}}</small>
        </div>
        <n-button v-if="!rows.some(x=>x.model_pattern===r.model)" size="small" secondary @click="fillMissing(r.model)">手动定价</n-button>
      </div>
    </div>
  </n-drawer-content>
</n-drawer>
<AdminList class="official-list" title="官方价格表" :rows="rows" :columns="cols" :filters="filters" :search-text="searchText"
  :initial-query="initialQuery" placeholder="搜索模型、厂商或备注" empty="暂无官方定价">
  <template #summary>
    <span>美元 / 百万 Token 或美元 / 次</span>
    <span>已绑定 <b>{{ nf(rows.reduce((n,r)=>n+r.bound_count,0)) }}</b> 条定价</span>
    <span v-if="compareGroup">上行或箭头前为基础价，折算分组价仅供参考</span>
    <span v-else>同步会更新已绑定的价格，保留手动维护及已删除的条目</span>
  </template>
  <template #tools>
    <n-select style="width:164px" v-model:value="compareId" clearable :options="compareOptions" placeholder="对比分组价"/>
    <n-button tag="a" secondary href="#/admin?tab=models&section=pricing">模型定价</n-button>
  </template>
</AdminList>
</template>
<template v-else-if="!target">
<n-space class="price-rule-tools" align="center" justify="end">
  <a class="admin-link-btn" href="#/admin?tab=settings&section=features">广场价格展示</a>
  <n-button secondary :loading="busy.subsidy && !subsidyOpen" @click="openSubsidy">切号缓存补贴</n-button>
  <n-button secondary @click="history=true"><template #icon><Ic name="clock" :size="16"/></template>价格记录</n-button>
  <n-button type="primary" @click="openNew()">＋ 新增定价</n-button>
</n-space>
<AdminEditor v-if="subsidy" :show="subsidyOpen" @update:show="closeEditor" title="切号缓存补贴" :busy="busy.subsidy"
  :disabled="!canSaveSubsidy" :action="subsidy.enabled && !subsidyActive ? '暂停补贴' : '保存设置'" @submit="saveSubsidy">
  <section class="ae-block">
    <h3>全站今日预算 <n-tag :type="!subsidy.enabled?'default':subsidy.remaining_usd?'success':'warning'" size="small" :bordered="false">
      {{!subsidy.enabled?'已暂停':subsidy.remaining_usd?'已启用':'今日已用完'}}</n-tag></h3>
    <p>已用 {{priceText(subsidy.spent_usd)}} · 剩余 {{priceText(subsidy.remaining_usd)}} · 北京时间每日零点重置</p>
    <n-progress v-if="subsidy.daily_budget_usd" type="line" :show-indicator="false"
      :percentage="Math.min(100,100*subsidy.spent_usd/subsidy.daily_budget_usd)"/>
    <div class="ae-grid">
      <label>单次补贴上限（USD）<n-input-number v-model:value="limits.per_request_usd" :min="0" :show-button="false" placeholder="例如 0.01"/></label>
      <label>每日预算（USD）<n-input-number v-model:value="limits.daily_budget_usd" :min="0" :show-button="false" placeholder="例如 10"/></label>
    </div>
    <small>最多 8 位小数。任一项设为 0 即暂停，修改额度保留今日已用金额。</small>
    <p class="ae-warn" v-if="limits.daily_budget_usd>0 && limits.daily_budget_usd<=subsidy.spent_usd">新预算已用完，今天将停止补贴。</p>
  </section>
  <section class="ae-block">
    <h3>利润保护</h3>
    <div class="ae-grid">
      <label>最低保留利润率<n-input-number v-model:value="limits.min_margin_percent" :min="0" :max="100" :show-button="false" :input-props="{'aria-label':'最低保留利润率'}"><template #suffix>%</template></n-input-number>
        <small>补贴后，毛利占实付现金的最低比例。</small></label>
      <label>最大毛利补贴比例<n-input-number v-model:value="limits.max_profit_share_percent" :min="0" :max="100" :show-button="false" :input-props="{'aria-label':'最大毛利补贴比例'}"><template #suffix>%</template></n-input-number>
        <small>补贴最多可用掉补贴前毛利的比例。</small></label>
    </div>
    <p>按实付现金扣除账号成本和消费返利计算，赠额不计入收入。成本未确认、毛利为零或亏损时不补贴。</p>
    <p class="ae-warn" v-if="limits.min_margin_percent===100 || limits.max_profit_share_percent===0">保留利润率为 100% 或可用毛利为 0% 时暂停补贴。</p>
    <small v-else>比例支持 0 至 100，最多 2 位小数。请在号池中核实账号计费倍率。</small>
  </section>
  <section class="ae-block">
    <h3>补贴范围</h3>
    <p>仅限按 Token 扣余额的对话。系统切号后首次成功回答保留上轮输入，且两轮均上报缓存读取量时，按少命中部分的输入差价补贴。各项限制同时生效，取最低金额。</p>
  </section>
</AdminEditor>
<AdminList title="当前价格" :rows="rows" :columns="cols" :filters="filters" :search-text="searchText"
  :initial-query="initialQuery" placeholder="搜索模型或备注" empty="暂无自定义价格">
  <template #summary>
    <span>上下文分档 <b>{{ nf(longCount) }}</b></span>
    <span>分辨率计价 <b>{{ rows.filter(r=>Object.keys(r.price_rules?.image||{}).length).length }}</b></span>
    <span>时段倍率 <b>{{ rows.filter(r=>r.price_rules?.windows?.length).length }}</b></span>
    <span>兜底模型 <b>{{ nf(cat.entries || 0) }}</b></span>
  </template>
  <template #tools="{matches,filtered}">
    <n-button secondary type="error" :disabled="!matches.length || busy.imp || busy.seed" :loading="busy.save"
      @click="inspectRemoval(matches)">{{ filtered ? '删除筛选结果' : '批量删除' }}（{{nf(matches.length)}}）</n-button>
    <n-button secondary :loading="busy.seed" @click="seed">导入种子价目</n-button>
    <n-upload :show-file-list="false" accept=".json" :default-upload="false" @change="d => pick(d.fileList)">
      <n-button secondary :loading="busy.imp">导入 JSON</n-button>
    </n-upload>
    <n-button secondary :disabled="!rows.length" @click="exportJson">导出 JSON</n-button>
  </template>
</AdminList>
</template>
<AdminEditor :show="showEditor" @update:show="closeEditor" :wide="true" :title="official?(officialName?'编辑官方定价':'新增官方定价'):'设置模型定价'" :busy="busy.save" action="预览改价" @submit="save">
  <section class="ae-block">
    <h3>{{official?'官方型号与来源':'匹配规则'}}</h3>
    <div class="ae-grid">
      <label>模型名<n-input v-model:value="p.model_pattern" :disabled="!!target?.model || !!officialName" :placeholder="official?'精确模型 ID':'精确型号或前缀，如 gpt-*'"/></label>
      <label v-if="official">厂商<n-input v-model:value="p.provider" placeholder="厂商名称"/></label>
      <label v-else>适用分组<n-select v-model:value="p.group_id" :disabled="!!target?.model && !target.mapping" :options="gopts"/></label>
      <label>计费模式<n-select v-model:value="p.billing_mode" :disabled="!!p.price_rules.official_model" :options="MODE_OPTS"/></label>
      <label>备注<n-input v-model:value="p.notes" placeholder="可选，显示在模型名下方"/></label>
      <label v-if="official" class="official-source">官方报价链接<n-input v-model:value="p.source_url" placeholder="https://"/></label>
    </div>
    <div v-if="official">
      <n-checkbox v-model:checked="p.follow_sync">允许下次同步覆盖此价格</n-checkbox>
      <small>{{p.follow_sync?'匹配到同名报价后，绑定模型会自动跟随。':'保存后改为手动维护，仍会更新已绑定的定价。'}}</small>
    </div>
    <small v-else>分组价优先于全局价，精确型号优先于前缀。同名同分组的规则将被覆盖。</small>
    <p v-if="follows" class="admin-impact">保存独立定价后，所有分组将停止跟随 {{follows}}，改用本型号的定价规则。</p>
    <OfficialPicker v-if="!official && showEditor" :model="p.model_pattern.trim()" :upstream="target?.upstream"
      :selected="p.price_rules.official_model" :multiplier="groupRate" @apply="applyOfficial" @clear="manual"/>
  </section>
  <section class="ae-block" v-if="p.price_rules.official_model">
    <h3>跟随 {{p.price_rules.official_model}}</h3>
    <strong>{{rateText(p)}}</strong>
    <div v-if="p.long_threshold">长档阈值 {{nf(p.long_threshold)}} Token</div>
    <div v-for="w in p.price_rules.windows">{{w.start}} – {{w.end}} × {{w.multiplier}}</div>
  </section>
  <ModelPriceFields v-else :p="p" :official="official"/>
  <n-collapse class="ae-block" :key="p.billing_mode" :default-expanded-names="expandedRules">
  <n-collapse-item v-if="!p.price_rules.official_model && p.billing_mode!=='free'" name="advanced"
    :title="p.billing_mode==='token' && !imageRates ? '上下文区间、思考等级与时段倍率' : '时段倍率'">
    <ModelPriceAdjustments :p="p"/>
  </n-collapse-item>
  <n-collapse-item title="试算用量与请求参数" name="sample">
    <div class="maas-fields">
      <label v-if="!imageRates">分辨率<n-select v-model:value="sample.size" clearable placeholder="默认单价" :options="selectOpts(resolutions)"/></label>
      <label v-if="!imageRates">思考等级<n-select v-model:value="sample.effort" clearable placeholder="未指定" :options="selectOpts(levels)"/></label>
      <label>北京日期<input type="date" :value="sample.date" @change="sample.date=$event.target.value||null"/></label>
      <label>北京时间<input type="time" :value="sample.clock" @change="sample.clock=$event.target.value||null"/></label>
    </div>
    <small>日期或时间留空时，使用当前的北京日期或时间。</small>
    <div class="maas-fields"><label v-for="(text,k) in samples" :key="k">{{ text }}
      <n-input-number v-model:value="sample[k]" :precision="0" :min="k==='units'?1:0" :clearable="false"/></label></div>
  </n-collapse-item></n-collapse>
  <template #extra><n-button v-if="target&&!target.mapping&&existing" text type="error" :disabled="busy.save" @click="del(existing)">删除定价</n-button><n-button quaternary :disabled="busy.save" @click="reset">清空</n-button></template>
</AdminEditor>
<n-drawer v-model:show="history" width="min(540px,100vw)">
  <n-drawer-content title="价格变更记录" closable><CatalogHistory :kind="official?'official_price':'price'"/></n-drawer-content>
</n-drawer>
<AdminEditor :show="!!preview" @update:show="v=>{if(!v)preview=null}" title="确认价格影响" :wide="true"
  :busy="busy.save" :danger="!!(preview?.id || preview?.batch)" cancel="返回"
  :action="preview?.batch ? '确认删除 '+nf(preview.batch.length)+' 条定价' : preview?.id ? '确认删除' : '确认保存'" @submit="confirm">
  <section class="ae-block ae-preview" v-if="preview">
    <template v-if="preview.batch">
      <h3>将删除 {{ nf(preview.batch.length) }} 条自定义定价</h3>
      <p class="admin-impact">包括所有页面中符合筛选条件的定价。删除后重新匹配剩余规则和参考价，缺价的型号将无法调用。</p>
      <details class="price-remove-list">
        <summary>查看待删除的定价</summary>
        <ul><li v-for="row in preview.batch" :key="row.id_str ?? row.id">
          <strong>{{row.model_pattern}}</strong><span>{{gname(row.group_id) || '全局'}} · {{MODE[row.billing_mode]}}</span>
        </li></ul>
      </details>
    </template>
    <template v-else>
    <h3>{{ preview.rule.model_pattern }} · {{ official?'官方定价':gname(preview.rule.group_id) || '全局' }}</h3>
    <template v-if="official">
      <p>将同步更新 {{ preview.bound.length }} 条绑定定价。历史账单保持原价。</p>
      <p>{{preview.id?'删除后不会被同步任务恢复。':preview.rule.follow_sync?'允许下次同步覆盖此价格。':'此价格将由你手动维护。'}}</p>
      <div v-for="r in preview.bound" class="catalog-meta">{{r.model}} · {{gname(r.group_id)||'全局'}}</div>
    </template>
    <p v-else-if="!preview.id && preview.rule.price_rules.official_model">保存后持续跟随官方定价 {{preview.rule.price_rules.official_model}}。</p>
    <p v-else-if="!preview.id && preview.previous?.price_rules?.official_model">保存后解除与 {{preview.previous.price_rules.official_model}} 的官方价绑定。</p>
    <p v-if="preview.rule.use_own_price">所有分组将停止跟随 {{follows}} 的定价。</p>
    <div class="admin-impact">{{ preview.previous ? rateText(preview.previous) : '新增规则' }} → {{ preview.id ? (official?'删除官方价':'删除并重新匹配') : rateText(preview.rule) }}</div>
    <template v-if="!preview.id">
      <p v-if="(preview.image_sample??preview.cache_write_sample)!=null">试算原价 {{priceText(preview.image_sample??preview.cache_write_sample)}}，未应用分组倍率。</p>
      <p v-if="preview.rule.price_rules?.image_tokens">每百万 Token 文字缓存读 {{priceText(preview.rule.cache_read_price)}} · 图片缓存读 {{priceText(preview.rule.price_rules.image_tokens.cache_read_price)}}</p>
      <p v-else-if="preview.rule.price_rules?.cache_write_1h_price!=null">每百万 Token 缓存读 {{priceText(preview.rule.cache_read_price)}} · 5 分钟写 {{priceText(preview.rule.cache_write_price)}} · 1 小时写 {{priceText(preview.rule.price_rules.cache_write_1h_price)}}</p>
      <p v-else-if="preview.rule.billing_mode==='token'">每百万 Token 缓存读 \${{preview.rule.cache_read_price}}，缓存写 \${{preview.rule.cache_write_price}}</p>
      <div v-for="w in preview.rule.price_rules.windows" class="catalog-meta">{{w.calendar==='cn_weekday'?'周一至周五（中国节假日除外）':'每天'}} · 北京时间 {{w.start}} – {{w.end}} × {{w.multiplier}}</div>
    </template>
    </template>
    <p v-if="sample.date||sample.clock">试算时刻 · 北京时间 {{sample.date||'今天'}} {{sample.clock||'当前时间'}}</p>
    <p>共影响 {{ preview.impacts.length }} 项授权组合。试算包含分组倍率，只有余额扣费分组会扣款。历史账单保持原价。</p>
    <div class="catalog-scroll" v-if="!official || preview.impacts.length">
      <div class="catalog-impact" v-for="item in preview.impacts" :key="item.group.id+'-'+item.model">
        <strong>{{ item.model }}</strong>
        <div class="catalog-meta">{{ item.group.name }} · ×{{ item.group.rate_multiplier }} · {{ POLICY[item.group.policy] }}</div>
        <div>{{ quote(item.before) }} → <b :class="{'catalog-danger':!item.after}">{{ quote(item.after) }}</b></div>
      </div>
      <p v-if="!preview.impacts.length">目前没有授权型号的有效价格发生变化。保存后，未来匹配的型号仍会使用这条规则。</p>
    </div>
    <p v-if="preview.rule?.price_rules?.image_tokens" class="catalog-meta">试算用量为文字输入 {{sample.in_tok}}、图片输入 {{sample.image_input}}、图片输出 {{sample.out_tok}}、文字缓存读 {{sample.cache_read}}、图片缓存读 {{sample.image_cache_read}}。</p>
    <p v-else-if="!preview.id && preview.rule?.price_rules?.cache_write_1h_price!=null" class="catalog-meta">试算用量为普通输入 {{sample.in_tok}}、输出 {{sample.out_tok}}、缓存读 {{sample.cache_read}}、5 分钟缓存写 {{sample.cache_write}}、1 小时缓存写 {{sample.cache_write_1h}}。</p>
    <p v-else-if="!official || preview.impacts.length" class="catalog-meta">试算用量为普通输入 {{sample.in_tok}}、输出 {{sample.out_tok}}、缓存读 {{sample.cache_read}}、缓存写 {{sample.cache_write}}，按次 {{sample.units}} 份。<span v-if="!official">删除后依次匹配分组、全局与参考价，无价则拒绝调用。</span></p>
  </section>
</AdminEditor>

</Load>`,
  };
  /* ---------------- tab 4 用户 ---------------- */

  const PAGE = 20;

  const { tableView } = P.UI;
  function useCompactList() {
    const mq = window.matchMedia("(max-width:760px)");
    const narrow = ref(mq.matches);
    const update = () => { narrow.value = mq.matches; };
    mq.addEventListener("change",update);
    Vue.onUnmounted(()=>mq.removeEventListener("change",update));
    return narrow;
  }

  const recordOptions = dict => Object.entries(dict).map(([value,label])=>({value,label}));
  const recordTime = value => value ? absTime(value) : "—";
  const recordSubject = id => id == null ? "—" : id<0 ? "历史主体 #"+String(id).slice(1) : "用户 #"+id;
  const recordLink = (text,href) => href ? h("a",{class:"console-text-link",href},text) : text;
  const recordButton = (label,action) => h("button",{type:"button",class:"admin-identity",onClick:action},label);
  const recordMoney = window.BitCommerce.money;
  const recordAmount = amount => amount == null ? "—" : (amount>0?"+":"")+recordMoney(amount);
  const ledgerLink = (id,user_id) => adminLink("ledger",{user_id,...(id?{entry_id:id}:{})});
  // 只在当前历史条目记住已查询的列表和抽屉位置。回查时重读接口，不保存业务行或表单草稿。
  function recordPosition(name) {
    const hash=location.hash;
    const saved=window.history?.state?.[name];
    const save=value=>{
      if(location.hash===hash) window.history?.replaceState({...window.history.state,[name]:{hash,...value}},"");
    };
    return {saved:saved?.hash===hash?saved:{},save};
  }
  const recordDate = span => {
    if(!span) return {};
    const end = new Date(span[1]);
    end.setDate(end.getDate()+1);
    return {since:Math.floor(span[0]/1000),until:Math.floor(end.getTime()/1000)};
  };
  function useRecordList(source, defaults, initial={}, size=20) {
    const load = typeof source === "function" ? source : filters => api("GET",source+qs(filters));
    const form=reactive({...defaults,...initial}), page=ref(1), data=ref({});
    const params=()=>{
      const {range,...fields}=form;
      for(const k of Object.keys(fields)) if(typeof fields[k]==="string") fields[k]=fields[k].trim();
      return {...fields,...recordDate(range)};
    };
    let active=params();
    const state=useFetch(async()=>{
      const offset=(page.value-1)*size;
      return load({...active,offset});
    },result=>{
      if(page.value>1 && (page.value-1)*size>=result.total){
        page.value=Math.max(1,Math.ceil(result.total/size));Vue.nextTick(state.reload);return;
      }
      data.value=result;
    });
    const jump=n=>{page.value=n;return state.reload();};
    const search=()=>{active=params();return jump(1);};
    const reset=()=>{Object.assign(form,defaults);return search();};
    return {data,form,page,jump,search,reset,...state};
  }
  const RecordGrid = {
    props:["grid","items","total","page","small","label","loading"],
    emits:["jump"],
    setup(props){
      const mobile=useCompactList();
      return {nf,compact:computed(()=>props.small || mobile.value)};
    },
    template:`<div class="record-grid">
      <div class="admin-split admin-list-meta">
        <div><b>{{label}}</b><span>共 {{ nf(total || 0) }} 条</span></div>
        <ColumnPicker :compact="compact" :options="grid.columnOptions" @select="grid.toggleColumn"/>
      </div>
      <n-empty v-if="!items?.length" style="padding:36px 0" description="暂无匹配记录"/>
      <div class="admin-mobile-list" v-else-if="compact">
        <article v-for="row in items" :key="row.id"><slot :row="row"/></article>
      </div>
      <n-data-table v-else :columns="grid.cols" :data="items" :scroll-x="grid.tableWidth" size="small" :bordered="false" :row-key="r=>r.id"/>
      <div class="admin-pager admin-split" v-if="total>20">
        <span>每页 20 条 · 第 {{page}} 页</span>
        <n-pagination :page="page" :item-count="total" :page-size="20" :page-slot="compact?5:7" :simple="compact" :disabled="loading" @update:page="n=>$emit('jump',n)"/>
      </div>
    </div>`,
  };

  const Ledger = {
    props:{userId:[Number,String]}, components:{Load,AdminIntro,RecordGrid},
    setup(props){
      const route=adminParams(), picked=ref(null);
      const owner=props.userId||route.get("user_id");
      const account=P.userIdValue(owner);
      const position=recordPosition("accountLedger");
      const saved=position.saved.owner===owner?position.saved:{};
      const base={entry_id:null,reason:null,direction:null,range:null,q:""};
      const load = async filters => {
        if(!P.isRecordId(String(owner))||String(owner)==="0") throw new Error("关联账户编号无效");
        if(filters.entry_id && !P.isRecordId(String(filters.entry_id))) throw new Error("流水编号无效");
        const data = await api("GET","/admin/ledger/records"+qs({user_id:owner,...filters}));
        for (const row of data.entries) {
          P.restoreRecordIds(row, ["id", "user_id"]);
          const ref = row.reference;
          if (ref) P.restoreRecordIds(ref, ["source_user_id", "by", "actor", "reviewer", "inviter_id", "seat_user_id", "log_id",
            "change_id", "grant_id", "order_id", "rebate_id", "seat_member_id", "code_id", "case_id"]
            .filter(k => typeof ref[k] === "number"));
        }
        return data;
      };
      const list=useRecordList(load,base,saved.filters||(props.userId?{}:{
        entry_id:route.get("entry_id"),
        q:route.get("q")||"",reason:route.get("reason")||null,direction:route.get("direction")||null,
      }));
      list.page.value=saved.page||1;
      const {form}=list;
      const snapshot=()=>({...form,range:form.range?[...form.range]:null});
      let applied=snapshot(),openEntry=saved.page?saved.selected:form.entry_id;
      const remember=()=>position.save({owner,filters:applied,page:list.page.value,
        selected:picked.value?String(picked.value.id):null});
      watch(list.data,data=>{
        picked.value=data.entries.find(row=>String(row.id)===openEntry)||null;
        openEntry=null;
        remember();
      });
      watch(picked,remember);
      const search=()=>{applied=snapshot();return list.search();};
      const reset=()=>{Object.assign(form,base);return search();};
      const period=n=>{
        if(!n)return null;
        const end=new Date();
        end.setHours(0,0,0,0);
        const start=new Date(end);
        start.setDate(start.getDate()+1-n);
        return [start.getTime(),end.getTime()];
      };
      const recent=n=>{form.range=period(n);return search();};
      const isRecent=n=>n?!!form.range&&period(n).every((t,i)=>t===form.range[i]):!form.range;
      const reasons=Object.keys(P.REASON).map(value=>({value,label:reasonOf(value)[1]}));
      const directions=recordOptions({in:"入账",out:"支出",zero:"零变动"});
      const kinds={fixed_invite:"固定邀请奖励",welcome:"新用户见面礼",recharge:"充值返利",redeem:"兑换返利",
        transfer:"返利转入",revshare:"消费分成"};
      const reference=r=>{
        const x=r.reference;
        if(x.out_trade_no) return [x.out_trade_no,adminLink("trade",{number:x.out_trade_no})];
        if(x.code_id) return ["兑换码 #"+x.code_id,adminLink("codes",{code_id:x.code_id})];
        if(x.request_id) return [x.request_id,adminLink("logs",{request_id:x.request_id,user_id:r.user_id})];
        if(x.case_id) return ["售后案件 #"+x.case_id,"#/ops?tab=desk&id="+encodeURIComponent(x.case_id)];
        if(x.change_id) return ["资金申请 #"+x.change_id,"#/ops?tab=funds&uid="+r.user_id+"&view=changes&id="+encodeURIComponent(x.change_id)];
        if(x.grant_id) return ["赠款批次 #"+x.grant_id,"#/ops?tab=funds&uid="+r.user_id+"&view=grants&id="+encodeURIComponent(x.grant_id)];
        if(x.by) return ["操作人 #"+x.by,adminLink("users",{user_id:x.by})];
        if(x.source_user_id) return ["来源用户 #"+x.source_user_id,adminLink("users",{user_id:x.source_user_id})];
        return [x.model || (x.log_id?"调用 #"+x.log_id:"—"),null];
      };
      const columns=[
        {title:"流水号 / 记账时间",key:"id",width:178,render:r=>stack(recordButton("#"+r.id,()=>picked.value=r),recordTime(r.created_at))},
        {title:"账户",key:"account",width:172,render:r=>stack(r.user_id>0?recordLink(recordSubject(r.user_id),adminLink("users",{user_id:r.user_id,view:"usage"})):recordSubject(r.user_id),r.account||"—")},
        {title:"变动来源",key:"reason",width:130,render:r=>stack(tag(...reasonOf(r.reason)),kinds[r.reference.kind])},
        {title:"变动金额",key:"amount",align:"right",width:134,render:r=>h("b",{class:r.amount<0?"record-out":"record-in"},recordAmount(r.amount))},
        {title:"变动后余额",key:"balance_after",width:134,align:"right",render:r=>recordMoney(r.balance_after)},
        {title:"关联记录",key:"reference",width:194,ellipsis:{tooltip:true},render:r=>{const [name,href]=reference(r);return href?recordLink(name,href):name;}},
        {title:"模型",key:"model",width:160,render:r=>r.reference.model||"—"},
        {title:"操作",key:"act",width:68,fixed:"right",render:r=>recordButton("详情",()=>picked.value=r)},
      ];
      const grid=reactive(tableView("ledger",columns,["id","amount","act"],["model"]));
      const titles={request_id:"请求 ID",model:"模型",log_id:"调用编号",source_user_id:"来源用户 ID",
        seat_user_id:"席位使用人 ID",seat_member_id:"成员资格 ID",
        order_id:"订单编号",out_trade_no:"商户订单号",inviter_id:"邀请人 ID",code_id:"兑换码编号",reviewer:"复核人",
        rule:"规则版本",rebate_id:"返利编号",consumption_percent:"消费分成比例",consumption_revision:"分成设置版本",change_id:"变更编号",by:"操作人 ID",actor:"经办人 ID",notes:"调整备注",reason:"申请事由",case_id:"售后案件",grant_id:"赠款批次",kind:"业务类型"};
      return {...list,search,reset,recent,isRecent,account,grid,picked,reasons,directions,titles,kinds,reference,reasonOf,adminLink,ledgerLink,copy,nf,
        recordMoney,recordAmount,recordSubject,recordTime};
    },
    template:`<div :class="{'record-small':userId}">
      <AdminIntro v-if="!userId" title="关联流水" note="仅显示当前账户的记录。金额以美元计，汇总覆盖全部筛选结果。">
        <a v-if="account" class="admin-link-btn" :href="adminLink('users',{user_id:account,view:'usage'})">查看余额</a>
        <a class="admin-link-btn" href="#/admin?tab=trade">订单管理</a>
        <n-button secondary @click="reload" :loading="loading">刷新</n-button>
      </AdminIntro>
      <div :class="userId?'':'admin-surface admin-list'">
        <div class="admin-split" v-if="userId"><b>余额流水</b><a class="console-text-link" :href="ledgerLink(null,userId)">完整列表</a></div>
        <form class="record-search" @submit.prevent="search">
          <n-select :value="form.reason" :options="reasons" clearable filterable tag aria-label="变动来源" placeholder="全部来源" @update:value="value=>{form.reason=value;search()}"/>
          <n-select :value="form.direction" :options="directions" clearable aria-label="收支方向" placeholder="全部方向" @update:value="value=>{form.direction=value;search()}"/>
          <n-input v-model:value="form.q" clearable placeholder="订单号、请求 ID 或流水号"/>
          <n-input v-if="!userId" v-model:value="form.entry_id" clearable placeholder="流水号"/>
          <div class="record-actions"><n-button type="primary" attr-type="submit" :loading="loading">查询</n-button><n-button @click="reset">重置</n-button></div>
        </form>
        <div class="record-actions" style="margin:0 0 14px">
          <span>记账日期</span>
          <RubberSegment class="admin-segments" label="记账日期">
            <button type="button" v-for="n in [7,30,90,0]" :key="n" :aria-pressed="isRecent(n)" @click="recent(n)">{{n?'近 '+n+' 天':'累计'}}</button>
          </RubberSegment>
          <n-date-picker style="max-width:100%" :value="form.range" @update:value="value=>{form.range=value;search()}" type="daterange" clearable start-placeholder="开始日期" end-placeholder="结束日期"/>
        </div>
        <Load :loading="loading" :error="error" :on-retry="reload">

          <MetricSection label="流水汇总" :items="[
            {label:'流水笔数',icon:'doc',value:nf(data.total)},
            {label:'总入账',icon:'arrowDown',value:recordMoney(data.income),tone:'funds'},
            {label:'总支出',icon:'arrowUp',value:recordMoney(data.expense)},
            {label:'净变动',icon:'coins',value:recordAmount(data.net)}
          ]"/>
          <RecordGrid label="账户明细" :grid="grid" :items="data.entries" :total="data.total" :page="page" :small="!!userId" :loading="loading" @jump="jump">
            <template #default="{row:r}">
              <div class="admin-split"><b>#{{r.id}} · {{reasonOf(r.reason)[1]}}</b><b :class="r.amount<0?'record-out':'record-in'">{{recordAmount(r.amount)}}</b></div>
              <div><a v-if="!userId&&r.user_id>0" class="console-text-link" :href="adminLink('users',{user_id:r.user_id,view:'usage'})">{{recordSubject(r.user_id)}}</a><span v-else>{{recordSubject(r.user_id)}}</span> · 余额 {{recordMoney(r.balance_after)}}</div>
              <small>{{r.account}} · {{recordTime(r.created_at)}}</small>
              <div class="admin-split"><a v-if="reference(r)[1]" class="console-text-link" :href="reference(r)[1]">{{reference(r)[0]}}</a>
                <button class="admin-identity" @click="picked=r">详情</button></div>
            </template>
          </RecordGrid>
        </Load>
      </div>
      <n-drawer :show="!!picked" width="min(600px, 100vw)" placement="right" @update:show="show=>{if(!show)picked=null}">
        <n-drawer-content title="流水详情" closable>
        <div v-if="picked" class="admin-profile record-detail">
          <div><span>流水号</span><b>#{{picked.id}} · {{reasonOf(picked.reason)[1]}}</b></div>
          <div><span>记账时间</span><b>{{recordTime(picked.created_at)}}</b></div>
          <div><span>账户</span><b>{{recordSubject(picked.user_id)}} · {{picked.account||'—'}}</b></div>
          <div><span>变动金额</span><b>{{recordAmount(picked.amount)}}</b></div>
          <div><span>变动后余额</span><b>{{recordMoney(picked.balance_after)}}</b></div>
          <div v-for="(value,k) in picked.reference" :key="k"><span>{{titles[k]}}</span><b>{{k==='kind'?(kinds[value]||value):k==='consumption_percent'?value+'%':k==='consumption_revision'&&!value?'部署默认':value}}</b></div>
          <div class="admin-related">
            <a v-if="reference(picked)[1]" :href="reference(picked)[1]">查看关联记录</a>
            <a v-if="!userId&&picked.user_id>0" :href="adminLink('users',{user_id:picked.user_id,view:'usage'})">查看余额</a>
            <a :href="ledgerLink(null,picked.user_id)" @click="picked=null">此账户全部流水</a>
            <button type="button" class="admin-identity" @click="picked=null">返回列表</button>
          </div>
        </div>
        </n-drawer-content>
      </n-drawer>
    </div>`,
  };

  function useUserRecords(name,uid,read){
    const {signal}=P.usePageSession();
    const {saved,save}=recordPosition(name);
    const list=useRecordList(({offset})=>{
      if(uid==null)throw new Error("用户编号无效，无法查询记录");
      return read(offset,signal);
    },{});
    if(saved.owner===uid)list.page.value=saved.page;
    watch(list.data,()=>save({owner:uid,page:list.page.value}));
    return {...list,recordTime,recordMoney,nf,compact:useCompactList()};
  }

  // 订阅归使用人，充值订单归付款人。分开查询，避免把团队代付金额算作个人充值。
  const UserSubscriptions = {
    props:{userId:{type:[Number,String],required:true}},components:{Load},
    setup(props){
      const uid=P.userIdValue(props.userId);
      const list=useUserRecords("userSubscriptions",uid,async(offset,signal)=>{
        const data=await api("GET","/ops/commerce"+qs({view:"subscriptions",uid,offset}),undefined,{signal});
        P.restoreRowIds(data.items,["id","user_id"]);
        if(data.items.some(row=>row.user_id!==uid))throw new Error("订阅记录与当前用户不符，请刷新后重试");
        return data;
      });
      const subscriptions=id=>adminLink("trade",{section:"subscriptions",uid,...(id?{subscription_id:id}:{})});
      const recharges=adminLink("trade",{uid,kind:"recharge",status:"completed"});
      const {status,names}=window.BitCommerce;
      return {...list,subscriptions,recharges,status,names};
    },
    template:`<section aria-label="用户订阅记录">
      <div class="admin-split">
        <b>订阅记录<span v-if="!loading&&!error"> · {{nf(data.total)}} 条</span></b>
        <div class="record-actions">
          <a class="console-text-link" :href="recharges">已完成充值</a>
          <a class="console-text-link" :href="subscriptions()">全部订阅</a>
          <n-button size="small" secondary :loading="loading" @click="reload">刷新订阅</n-button>
        </div>
      </div>
      <Load :key="page" :loading="loading" :error="error" :on-retry="reload">
        <div v-if="data.items?.length" class="admin-mobile-list">
          <article v-for="row in data.items" :key="row.id">
            <div class="admin-split">
              <strong>{{row.name}}</strong>
              <n-tag size="small" :type="row.state==='active'?'success':'default'">{{status[row.state]||row.state}}</n-tag>
            </div>
            <div class="admin-split">
              <span>标价 {{recordMoney(row.spec.price)}} / {{row.spec.months}} 个月</span>
              <a class="console-text-link" :href="subscriptions(row.id)">订阅 #{{row.id}}</a>
            </div>
            <small>本期 {{recordTime(row.starts_at)}} 至 {{recordTime(row.ends_at)}}</small>
            <div v-if="row.state==='active'" class="ops-line">
              <span v-for="w in row.windows" :key="w.key">{{names[w.key]||w.key}}可用 <b>{{recordMoney(w.remaining)}}</b></span>
            </div>
          </article>
        </div>
        <p v-else class="catalog-meta">该用户暂无订阅记录</p>
        <n-pagination v-if="data.total>20" :page="page" :item-count="data.total" :page-size="20"
          :page-slot="5" :simple="compact" :disabled="loading" @update:page="jump"/>
      </Load>
    </section>`,
  };

  const UserReferralHistory = {
    props:{userId:{type:[Number,String],required:true}},components:{Load},
    setup(props){
      const owner=P.userIdValue(props.userId);
      const list=useUserRecords("userReferralHistory",owner,async(offset,signal)=>{
        const data=await api("GET","/admin/checkout/referrals"+qs({view:"tasks",owner,offset}),undefined,{signal});
        P.restoreRowIds(data.items,["id","owner","revision","usage_id","ledger_id"]);
        if(data.items.some(row=>row.owner!==owner))throw new Error("奖励记录与当前邀请人不符，请刷新后重试");
        return data;
      });
      const history=adminLink("ledger",{user_id:owner,reason:"affiliate"});
      return {...list,history,adminLink,ledgerLink,triggerName:window.BitCommerce.triggerName};
    },
    template:`<section aria-label="固定邀请奖励记录">
      <div class="admin-split">
        <b>固定奖励记录<span v-if="!loading&&!error"> · {{nf(data.total)}} 条</span></b>
        <div class="record-actions">
          <a class="console-text-link" :href="history">全部返利流水</a>
          <n-button size="small" secondary :loading="loading" @click="reload">刷新记录</n-button>
        </div>
      </div>
      <p class="catalog-meta">仅列出注册时生成的固定奖励任务。未生成任务的用户仍计入邀请人数。</p>
      <Load :key="page" :loading="loading" :error="error" :on-retry="reload">
        <div v-if="data.items?.length" class="admin-mobile-list">
          <article v-for="row in data.items" :key="row.id">
            <div class="admin-split">
              <a class="console-text-link" :href="adminLink('users',{user_id:row.id})">受邀用户 #{{row.id}}</a>
              <strong v-if="row.result==='credited'" class="record-in">已入账 {{recordMoney(row.amount)}}</strong>
              <span v-else-if="row.result==='waiting'">等待触发 · 预计 {{recordMoney(row.amount)}}</span>
              <span v-else-if="row.result==='capped'">已达人数上限，未发放</span>
              <span v-else>状态未记录</span>
            </div>
            <small>任务创建于 {{recordTime(row.created_at)}} · {{triggerName[row.trigger]||'触发条件未记录'}} · {{row.revision===0?'默认规则':row.revision?'规则 #'+row.revision:'规则未记录'}}</small>
            <div v-if="row.usage_id||row.ledger_id" class="admin-split">
              <span v-if="row.usage_id">触发调用 #{{row.usage_id}}
                <a class="console-text-link" :href="adminLink('logs',{user_id:row.id})">查看受邀人调用</a>
              </span>
              <a v-if="row.ledger_id" class="console-text-link" :href="ledgerLink(row.ledger_id,row.owner)">流水 #{{row.ledger_id}}</a>
            </div>
          </article>
        </div>
        <p v-else class="catalog-meta">该用户暂无固定奖励记录</p>
        <n-pagination v-if="data.total>20" :page="page" :item-count="data.total" :page-size="20"
          :page-slot="5" :simple="compact" :disabled="loading" @update:page="jump"/>
      </Load>
    </section>`,
  };

  // 两个密钥入口仅在到期或进入所选日期范围时更新列表，不轮询接口。
  function watchKeyExpiry(source,filters,now){
    Vue.watchEffect(cleanup=>{
      let boundary=Infinity;
      for(const row of source.value?.keys||[]){
        if(row.expires_at>now.value)boundary=Math.min(boundary,row.expires_at);
        const enters=row.expires_at-filters.expiry*86400;
        if(enters>now.value)boundary=Math.min(boundary,enters);
      }
      if(!Number.isFinite(boundary))return;
      const timer=setTimeout(()=>{now.value=Math.floor(Date.now()/1000);},Math.min(2147483647,boundary*1000-Date.now()+1));
      cleanup(()=>clearTimeout(timer));
    });
  }
  const UserKeys = {
    props:{userId:{type:[Number,String],required:true}},components:{Load},emits:["loaded"],
    setup(props,{emit}){
      const uid=P.userIdValue(props.userId), {signal}=P.usePageSession();
      const {saved,save}=recordPosition("userKeys");
      const previous=saved.owner===uid?saved:{};
      const defaults={id:"",status:"",expiry:null,sort:"newest",range:null};
      const filters=reactive({...defaults,...previous.filters}),page=ref(previous.page||1);
      const customer=ref(null),now=ref(Math.floor(Date.now()/1000));
      const read=useFetch(async()=>{
        if(!uid)throw new Error("用户编号无效，无法查询密钥");
        // 客户搜索也匹配昵称和邮箱。逐页核实编号，不能把第一条搜索结果当成当前用户。
        let offset=0;
        for(;;){
          const data=await api("GET","/ops/customers"+qs({q:"#"+uid,offset}),undefined,{signal});
          P.restoreRowIds(data.items,["id"]);
          const owner=data.items.find(row=>row.id===uid);
          if(owner){
            P.restoreRowIds(owner.keys,["id"]);
            return {keys:owner.keys,status:owner.status,eligible:owner.eligible};
          }
          offset+=data.items.length;
          if(!data.items.length||offset>=data.total)throw new Error("未找到用户 #"+uid+" 的密钥资料，请刷新后重试");
        }
      },result=>{
        now.value=Math.floor(Date.now()/1000);
        customer.value=result;
        emit("loaded",result.keys.length);
      });
      const statuses={"":"全部",active:"启用",disabled:"停用",expired:"已过期",revoked:"已吊销",compromised:"已失陷"};
      const sorts=recordOptions({newest:"最新创建",oldest:"最早创建",expires:"即将到期"});
      const expiries=[1,7,30,90].map(value=>({value,label:value+" 天内到期"}));
      const state=row=>row.status==="active"&&row.expires_at>0&&row.expires_at<=now.value?"expired":row.status;
      const matched=computed(()=>{
        const id=filters.id?.replace(/^#/,""),{since,until}=recordDate(filters.range);
        const expiry=key=>key.expires_at>now.value?key.expires_at:Infinity;
        return (customer.value?.keys||[]).filter(row=>
          (!id||String(row.id)===id)&&(!filters.status||state(row)===filters.status)&&
          (!filters.expiry||expiry(row)<=now.value+filters.expiry*86400)&&
          (!filters.range||(row.created_at>=since&&row.created_at<until))
        ).sort((a,b)=>(filters.sort==="expires"&&expiry(a)-expiry(b))||
          (filters.sort==="oldest"?a.created_at-b.created_at:b.created_at-a.created_at));
      });
      const rows=computed(()=>matched.value.slice((page.value-1)*PAGE,page.value*PAGE));
      watch(filters,()=>{page.value=1;});
      watch(matched,items=>{if(customer.value)page.value=Math.min(page.value,Math.max(1,Math.ceil(items.length/PAGE)));});
      watch([filters,page],()=>save({owner:uid,page:page.value,filters:{...filters,range:filters.range?[...filters.range]:null}}));
      watchKeyExpiry(customer,filters,now);
      const logs=row=>adminLink("logs",{user_id:uid,api_key_id:row.id});
      return {...read,customer,filters,page,rows,count:computed(()=>matched.value.length),statuses,sorts,expiries,state,
        recordTime,logs,compact:useCompactList(),reset:()=>Object.assign(filters,defaults),
        allowId:value=>/^#?\d{0,19}$/.test(value)};
    },
    template:`<section aria-label="个人密钥清单">
      <div class="admin-split">
        <b>个人密钥<span v-if="customer&&!error"> · {{customer.keys.length}} 把</span></b>
        <n-button size="small" secondary :loading="loading" @click="reload">刷新密钥</n-button>
      </div>
      <Load :loading="loading" :error="error" :on-retry="reload">
        <p v-if="customer?.status==='disabled'" class="catalog-meta">用户已封禁，已启用的密钥也无法调用。</p>
        <div v-if="!customer?.keys.length" class="ops-line">
          <span>该用户暂无个人密钥</span>
          <span class="catalog-meta">请用户在控制台的「API 密钥」中自行选择分组并创建。</span>
        </div>
        <template v-else>
          <div class="record-search">
            <n-input v-model:value="filters.id" clearable :allow-input="allowId" placeholder="密钥编号" aria-label="密钥编号"/>
            <n-select v-model:value="filters.expiry" clearable :options="expiries" aria-label="密钥到期范围" placeholder="全部到期时间"/>
            <n-select v-model:value="filters.sort" :options="sorts" aria-label="密钥排序"/>
            <n-date-picker class="record-span" v-model:value="filters.range" type="daterange" clearable start-placeholder="创建开始日期" end-placeholder="创建结束日期"/>
            <n-button secondary @click="reset">重置筛选</n-button>
          </div>
          <div class="record-actions" style="margin-bottom:12px">
            <span>密钥状态</span>
            <RubberSegment class="admin-segments" label="密钥状态" v-model:value="filters.status" :options="statuses"/>
            <span>匹配 {{count}} 把</span>
          </div>
          <div class="admin-mobile-list" v-if="count">
            <article v-for="row in rows" :key="row.id">
              <div class="admin-split">
                <b>密钥 #{{row.id}}</b>
                <n-tag size="small" :type="state(row)==='active'?'success':'default'">{{statuses[state(row)]||'状态未记录'}}</n-tag>
              </div>
              <div>{{row.has_quota?'已设额度':'无单独额度'}} · {{row.restrict_models?'限定模型':'沿用分组'}} · {{row.restrict_ips?'限定 IP':'不限 IP'}}</div>
              <div class="admin-split">
                <small>创建于 {{recordTime(row.created_at)}} · {{row.expires_at?recordTime(row.expires_at)+' 到期':'未设到期时间'}}</small>
                <a class="console-text-link" :aria-label="'查看密钥 #'+row.id+' 的调用记录'" :href="logs(row)">调用记录</a>
              </div>
            </article>
          </div>
          <n-empty v-else style="padding:20px 0" description="没有匹配的密钥，请重置筛选"/>
          <n-pagination v-if="count>20" v-model:page="page" :item-count="count" :page-size="20" :page-slot="5" :simple="compact"/>
        </template>
      </Load>
    </section>`,
  };

  const UserTrace = {
    props:{userId:{type:[Number,String],required:true},self:Boolean},components:{Load},
    setup(props){
      const uid=P.userIdValue(props.userId), {signal}=P.usePageSession();
      if(uid==null)return {sections:[]};
      // 各列表按用户编号独立查询，避免同号业务串到其他用户。
      const records=(title,href,path,describe,field="items")=>{
        const data=ref({items:[],total:0});
        const state=useFetch(async()=>{
          const result=await api("GET",path,undefined,{signal});
          const rows=result[field];
          P.restoreRowIds(rows,["id","user_id"]);
          if(rows.some(row=>row.user_id!==uid))throw new Error("返回的"+title+"不属于当前用户，请刷新后重试");
          return {total:result.total,items:rows.slice(0,3).map(row=>({
            id:row.id,time:recordTime(row.created_at),...describe(row),
          }))};
        },value=>{data.value=value;});
        return reactive({title,href,data,...state});
      };
      const {status}=window.BitCommerce;
      const sections=[
        records("付款订单",adminLink("trade",{uid}),"/ops/commerce"+qs({view:"orders",uid}),row=>({
          name:row.out_trade_no,summary:(status[row.display_status]||row.display_status)+" · "+recordMoney(row.amount),
          href:adminLink("trade",{uid,number:row.out_trade_no}),
        })),
        records("余额流水",ledgerLink(null,uid),"/admin/ledger/records"+qs({user_id:uid}),row=>({
          name:"流水 #"+row.id,summary:reasonOf(row.reason)[1]+" · "+recordAmount(row.amount),
          href:ledgerLink(row.id,uid),
        }),"entries"),
      ];
      if(!props.self){
        for(const [title,tab,scope] of [["工单","desk","tickets"],["发票","invoices","invoices"]]){
          sections.push(records(title,"#/ops"+qs({tab,uid}),"/service/cases"+qs({staff:true,uid,scope}),row=>({
            name:title+" #"+row.id,summary:row.title,
            href:"#/ops"+qs({tab,uid,...(Number.isSafeInteger(row.id)?{id:row.id}:{q:row.id})}),
          })));
        }
      }
      const myInvoices = computed(() => window.BitSite.features.invoices===false ? "#/invoice?history=1" : "#/invoice");
      return {sections,nf,myInvoices};
    },
    template:`<n-space vertical :size="16">
      <n-alert v-if="!sections.length" type="error">用户编号无效，无法查询关联记录</n-alert>
      <section v-for="s in sections" :key="s.title" :aria-label="s.title">
        <div class="admin-split">
          <b>{{s.title}}<span v-if="!s.loading&&!s.error"> · {{nf(s.data.total)}} 条</span></b>
          <div class="record-actions">
            <a class="console-text-link" :href="s.href">全部{{s.title}}</a>
            <n-button size="small" secondary :aria-label="'刷新'+s.title" :loading="s.loading" @click="s.reload">刷新</n-button>
          </div>
        </div>
        <Load :loading="s.loading" :error="s.error" :on-retry="s.reload">
          <small v-if="s.data.total>s.data.items.length" class="catalog-meta">仅展示最近 {{s.data.items.length}} 条</small>
          <div v-if="s.data.items.length" class="admin-mobile-list">
            <article v-for="row in s.data.items" :key="row.id">
              <div class="admin-split"><a class="console-text-link" :href="row.href">{{row.name}}</a><small>{{row.time}}</small></div>
              <span>{{row.summary}}</span>
            </article>
          </div>
          <p v-else class="catalog-meta">该用户暂无{{s.title}}</p>
        </Load>
      </section>
      <a v-if="sections.length&&self" class="console-text-link" href="#/support">查看我的工单</a>
      <a v-if="sections.length&&self" class="console-text-link" :href="myInvoices">查看我的发票</a>
    </n-space>`,
  };

  const userKeysPath = id => "/admin/users/"+id+"/keys";
  // 两个入口均编辑个人上限，不把用户列表中叠加分组限制后的生效值写回。
  const UserCallLimits = {
    components:{Load, AdminEditor, Ic:P.Ic},
    props:{userId:[Number,String],label:String,standalone:Boolean,disabled:Boolean},
    emits:["saved","closed"],
    setup(props,{emit}) {
      const show=ref(false), busy=ref(false), conflict=ref(false), expected=ref(null);
      const draft=reactive({ concurrent:null, rpm:null });
      const {signal,currentSession}=P.usePageSession(()=>{show.value=false;});
      const target=computed(()=>P.userIdValue(props.userId));
      const valid=v=>Number.isSafeInteger(v)&&v>=0;
      const read=useFetch(async()=>{
        const id=target.value;
        const {limits}=await api("GET",userKeysPath(id)+"/limits",undefined,{signal});
        if(!valid(limits?.concurrent)||!valid(limits?.rpm))throw new Error("用户调用限制无效，请刷新后重试");
        return {id,limits};
      },({id,limits})=>{
        if(id!==target.value||!show.value)return;
        expected.value={concurrent:limits.concurrent,rpm:limits.rpm};
        Object.assign(draft,expected.value);
      },false);
      const reset=()=>{expected.value=null;draft.concurrent=null;draft.rpm=null;conflict.value=false;};
      watch(target,()=>{show.value=false;reset();});
      const open=()=>{
        if(!target.value||props.disabled||busy.value||!currentSession())return;
        reset();
        show.value=true;
        return read.reload();
      };
      if(props.standalone){
        Vue.onMounted(open);
        watch(show,visible=>{if(!visible)emit("closed");});
      }
      const dirty=computed(()=>show.value&&!!expected.value&&
        (draft.concurrent!==expected.value.concurrent||draft.rpm!==expected.value.rpm));
      P.useAdminDraftGuard(dirty);
      const save=async()=>{
        const id=target.value;
        if(!id||!dirty.value||busy.value||read.loading.value||!currentSession())return;
        if(!valid(draft.concurrent)||!valid(draft.rpm))return msg.warning("并发和 RPM 请填写非负整数");
        busy.value=true;
        try {
          await api("PUT",userKeysPath(id)+"/limits",{...draft,expected:expected.value},{signal});
          if(!currentSession()||id!==target.value)return;
          show.value=false;
          msg.success("调用限制已更新");
          emit("saved");
        }catch(e) {
          if(!currentSession()||id!==target.value)return;
          if(e.status===409){
            reset();
            conflict.value=true;
            await read.reload();
          }else msg.error(e.message);
        }finally{busy.value=false;}
      };
      return {show,busy,conflict,target,dirty,draft,open,save,...read};
    },
    template:`
<n-button v-if="!standalone" :disabled="disabled||!target" aria-label="设置用户调用限制" @click="open">
  <template #icon><Ic name="gear" :size="17"/></template>调用限制
</n-button>
<AdminEditor v-if="show" v-model:show="show" title="调用限制" action="保存修改" :disabled="!dirty||loading||!!error" :busy="busy" @submit="save">
  <Load :loading="loading" :error="error" :on-retry="reload">
    <div class="ak-editor">
      <b>{{label}} · #{{target}}</b>
      <n-alert v-if="conflict" type="warning">调用限制已被修改，已重新读取最新值。请核对后再保存。</n-alert>
      <label>用户并发上限<n-input-number v-model:value="draft.concurrent" :min="0" :precision="0" :disabled="busy"/></label>
      <label>每分钟请求上限（RPM）<n-input-number v-model:value="draft.rpm" :min="0" :precision="0" :disabled="busy"/></label>
      <p>0 表示不设个人限制。设置正数后，个人上限与密钥所在分组上限同时生效，取较小值。</p>
    </div>
  </Load>
</AdminEditor>`,
  };

  const AdminKeys = {
    components:{Load, AdminIntro, AdminEditor, UserCallLimits, Ic:P.Ic},
    setup(){
      const params=adminParams(), target=P.userIdValue(params.get("user_id"));
      const uid=ref(null), user=ref(null), options=ref([]), finding=ref(false), info=ref(null);
      const selected=ref([]), query=ref(""), page=ref(1), now=ref(0);
      const modal=ref(""), busy=ref(false), issued=ref(""), editing=ref(null);
      const {signal,currentSession}=P.usePageSession(()=>{issued.value="";modal.value="";info.value=null;});
      const keys=computed(()=>info.value?.keys||[]);
      const enabled=computed(()=>info.value?.user_status==="active");
      const groups=computed(()=>info.value?.route_groups||[]);
      const defaults={q:"",status:"",expiry:null,usage:null,sort:"newest",createdFrom:"",createdTo:"",usedFrom:"",usedTo:""};
      const filters=reactive({...defaults});
      const reset=()=>{query.value="";Object.assign(filters,defaults);page.value=1;selected.value=[];};
      const search=()=>{filters.q=query.value?.trim()||"";page.value=1;};
      const label=u=>(u.display_name||u.email||"用户")+" · #"+u.id;
      const listUsers=async(term="",id=null)=>{
        const exact=id||P.userLookup(term.trim(),{allowLarge:true});
        const data=await api("GET","/admin/users"+qs({q:exact?null:term.trim(),user_id:exact,limit:50}),undefined,{signal});
        P.restoreRowIds(data.users,["id"]);
        return data.users.filter(u=>u.status!=="deleted").map(u=>({label:label(u),value:u.id}));
      };
      let version=0;
      const find=async term=>{
        const seq=++version;
        finding.value=true;
        try{
          const entries=await listUsers(term);
          if(seq===version&&currentSession())options.value=entries;
        }catch(e){if(seq===version&&currentSession())msg.error(e.message);}
        finally{if(seq===version)finding.value=false;}
      };
      const read=useFetch(async()=>{
        if(!uid.value){
          if(params.has("user_id")&&!target)throw new Error("用户编号无效，请重新选择用户");
          const entries=await listUsers("",target);
          if(!currentSession()||uid.value)return;
          options.value=entries;
          const first=target?entries.find(u=>u.value===target):entries[0];
          if(!first){
            if(target)throw new Error("未找到用户 #"+target+"，请重新选择用户");
            return null;
          }
          user.value=first;uid.value=first.value;
        }
        const data=await api("GET",userKeysPath(uid.value),undefined,{signal});
        P.keyRecords(data);
        return data;
      },data=>{
        info.value=data;
        selected.value=[];
        now.value=Math.floor(Date.now()/1000);
      });
      const selectUser=value=>{
        const id=P.userIdValue(value), next=options.value.find(u=>u.value===id);
        if(!next||id===uid.value||busy.value||modal.value||!currentSession())return;
        user.value=next;uid.value=id;
        info.value=null;
        reset();
        const url=adminLink("api-keys",{user_id:id});
        window.history?.replaceState?.(window.history.state,"",url);
        return read.reload();
      };
      const states={"":"全部",active:"启用",disabled:"停用",expired:"已过期",deleted:"已删除",revoked:"已吊销",compromised:"已失陷"};
      watchKeyExpiry(info,filters,now);
      const state=row=>row.status==="active"&&((row.expires_at>0&&row.expires_at<=now.value)||row.expired)?"expired":row.status;
      const statuses=computed(()=>Object.entries(states).filter(([key])=>
        !["revoked","compromised"].includes(key)||filters.status===key||keys.value.some(k=>k.status===key)));
      const expiries=[1,7,30,90].map(value=>({value,label:value+" 天内到期"}));
      const usageOptions=recordOptions({unused:"从未使用",used:"曾使用"});
      const sorts=recordOptions({newest:"最新创建",oldest:"最早创建",last:"最近使用",expires:"即将到期",name:"名称",spent:"消费从高到低"});
      const dates=[["创建时间","createdFrom","createdTo"],["最近使用","usedFrom","usedTo"]];
      // 用本地日历日匹配用户输入，结束日包括当天最后一秒。
      const inRange=(ts,from,to)=>{
        if(!from&&!to)return true;
        if(!ts)return false;
        const day=absTime(ts).slice(0,10);
        return (!from||day>=from)&&(!to||day<=to);
      };
      const matched=computed(()=>{
        const {q,status,expiry,usage,sort,createdFrom,createdTo,usedFrom,usedTo}=filters;
        const term=q.toLowerCase();
        const exp=k=>k.expires_at>now.value?k.expires_at:Infinity;
        return keys.value.filter(k=>
          (!term||k.name?.toLowerCase().includes(term)||k.key_masked?.toLowerCase().startsWith(term))&&
          (!status||state(k)===status)&&(!expiry||exp(k)<=now.value+expiry*86400)&&
          (!usage||(usage==="used"?k.last_used_at>0:k.last_used_at===0||k.last_used_at===null))&&
          inRange(k.created_at,createdFrom,createdTo)&&inRange(k.last_used_at,usedFrom,usedTo)
        ).sort((a,b)=>{
          const time=(b.created_at||0)-(a.created_at||0);
          return (sort==="expires"&&exp(a)-exp(b))||(sort==="last"&&(b.last_used_at||0)-(a.last_used_at||0))||
            (sort==="spent"&&(b.used_quota||0)-(a.used_quota||0))||
            (sort==="name"&&(a.name||"").localeCompare(b.name||""))||(sort==="oldest"?-time:time);
        });
      });
      const rows=computed(()=>matched.value.slice((page.value-1)*PAGE,page.value*PAGE));
      watch(filters,()=>{page.value=1;selected.value=[];});
      watch(matched,list=>{page.value=Math.min(page.value,Math.max(1,Math.ceil(list.length/PAGE)));});
      const isTeam=k=>k.is_team||!!k.team;
      const project=k=>k.team||(isTeam(k)?"团队项目":k.status==="deleted"&&k.is_team==null?"—":info.value?.project?.name||"个人项目");
      const canDisable=k=>!isTeam(k)&&k.status==="active";
      const eligible=computed(()=>rows.value.filter(canDisable).map(k=>k.id));
      const all=computed(()=>eligible.value.length>0&&eligible.value.every(id=>selected.value.includes(id)));
      const toggleAll=checked=>{
        selected.value=checked?[...new Set([...selected.value,...eligible.value])]:selected.value.filter(id=>!eligible.value.includes(id));
      };
      const actions=k=>{
        if(isTeam(k)||k.status==="deleted")return [];
        const editable=enabled.value&&["active","disabled"].includes(k.status);
        return [
          editable&&{key:"edit",label:"编辑",icon:"pencil"},
          editable&&!k.group_revoked&&{key:"rotate",label:"更换 Key",icon:"swap"},
          canDisable(k)&&{key:"disable",label:"停用",icon:"pause"},
          editable&&k.status==="disabled"&&!k.group_revoked&&{key:"enable",label:"启用",icon:"play"},
          {key:"delete",label:"删除",icon:"trash"},
        ].filter(Boolean);
      };
      const columns=[
        ["project","项目",164],["name","名称",174],["key","密钥",170],["status","状态",98],
        ["inflight","当前并发",92],["used","已用",116],["quota","消费上限",110],["remaining","剩余",110],
        ["expires","到期时间",184],["last","最近使用",172],["created","创建时间",172],["act","操作",164],
      ].map(([key,title,width])=>({key,title,width}));
      const draft=reactive({});
      const titles={create:"新建 API Key",edit:"编辑 API Key",disable:"停用密钥",enable:"启用密钥",
        rotate:"更换 Key",delete:"删除密钥",bulk:"批量停用",issued:"新密钥已生成"};
      const prompts={
        disable:"停用后，使用这把密钥的应用将无法继续调用。您可以稍后重新启用。",
        enable:"启用后，密钥将按当前的分组、消费上限和有效期恢复使用。",
        rotate:"旧密钥将立即失效，分组、额度、使用记录和启停状态保持不变。请及时更新应用中的密钥。",
        delete:"密钥将永久失效，无法恢复。历史调用记录和消费记录会保留。",
      };
      const groupOptions=computed(()=>groups.value.map(g=>({value:g.id,label:g.name+" · "+(g.key_access==="exclusive"?"专属":"公开")})));
      const group=computed(()=>groups.value.find(g=>g.id===draft.gid));
      const models=computed(()=>(group.value?.models||[]).map(value=>({value,label:value})));
      const editingFields=computed(()=>modal.value==="edit"||modal.value==="create");
      const picked=computed(()=>keys.value.filter(k=>canDisable(k)&&selected.value.includes(k.id)));
      const close=()=>{
        if(busy.value)return;
        modal.value="";issued.value="";editing.value=null;
      };
      const open=(mode,k=null)=>{
        if(!uid.value||read.loading.value||read.error.value||busy.value||modal.value||!currentSession())return;
        if(k&&(!keys.value.includes(k)||!actions(k).some(a=>a.key===mode)))return;
        if(mode==="create"&&!enabled.value)return;
        if(mode==="bulk"&&!picked.value.length)return;
        editing.value=k;
        modal.value=mode;
        if(editingFields.value){
          Object.assign(draft,{
            name:k?.name||"",gid:k&&!k.group_revoked?k.route_group_id:null,quota:k?.quota||null,
            expires:k?.expires_at?k.expires_at*1000:null,models:[...k?.allowed_models||[]],ips:(k?.allowed_ips||[]).join("\n"),
          });
        }
      };
      const copyIssued=()=>{if(issued.value&&currentSession())return copy(issued.value,"已复制新密钥",currentSession);};
      P.useAdminDraftGuard(computed(()=>editingFields.value||busy.value));
      const save=async()=>{
        const mode=modal.value,k=editing.value;
        if(busy.value||!mode||!currentSession())return;
        if(mode==="issued")return copyIssued();
        const base=userKeysPath(uid.value), path=k?base+"/"+k.id:base;
        let body;
        if(editingFields.value){
          if(!group.value)return msg.warning("请选择用户可用的分组");
          if(draft.expires&&draft.expires<=Date.now()&&draft.expires!==k?.expires_at*1000)return msg.warning("请选择未来的到期时间");
          if(draft.models.some(name=>!group.value.models.includes(name))&&draft.gid!==k?.route_group_id)
            return msg.warning("已选模型不属于当前分组，请重新选择");
          body={name:draft.name.trim(),route_group_id:draft.gid,quota:draft.quota||0,
            expires_at:draft.expires?Math.floor(draft.expires/1000):0,allowed_models:draft.models,
            allowed_ips:draft.ips.split(/[\s,;，；]+/).filter(Boolean)};
        }
        busy.value=true;
        try{
          let result;
          if(mode==="bulk"){
            const batch=picked.value;
            const failed=[];
            for(const row of batch){
              if(!currentSession())return;
              try{await api("PATCH",base+"/"+row.id,{status:"disabled"},{signal});}
              catch(e){failed.push("#"+row.id+" "+e.message);}
            }
            if(!currentSession())return;
            if(failed.length)msg.error("已停用 "+(batch.length-failed.length)+" 个，失败 "+failed.length+" 个："+failed.join("，"));
            else msg.success("已停用 "+batch.length+" 个密钥");
          }else if(mode==="rotate")result=await api("POST",path+"/rotate",{},{signal});
          else if(mode==="delete")await api("DELETE",path,undefined,{signal});
          else if(mode==="create")result=await api("POST",path,body,{signal});
          else await api("PATCH",path,body||{status:mode==="enable"?"active":"disabled"},{signal});
          if(!currentSession())return;
          modal.value="";
          editing.value=null;
          if(mode==="create"||mode==="rotate"){
            if(typeof result?.key==="string"&&result.key){
              issued.value=result.key;
              modal.value="issued";
            }else msg.error("响应中缺少新密钥，请核对密钥列表后再操作");
            if(mode==="create")reset();
          }else if(mode!=="bulk")msg.success(mode==="delete"?"已删除密钥":"密钥已更新");
          await read.reload();
        }catch(e){
          if(!currentSession())return;
          msg.error(e.message);
          if(e.status===409||e.status===404){modal.value="";editing.value=null;await read.reload();}
        }finally{busy.value=false;}
      };
      return {open,close,save,titles,prompts,picked,editingFields,draft,groupOptions,models,copyIssued,
        uid,options,finding,find,selectUser,user,info,query,search,reset,filters,states,statuses,state,
        expiry:expiries,usageOptions,sorts,dates,matched,keys,rows,page,actions,isTeam,project,enabled,groups,
        selected,eligible,canDisable,all,toggleAll,modal,busy,issued,editing,priceText,recordTime,compact:useCompactList(),
        pageSize:PAGE,...read,...tableView("customer-keys",columns,["project","name","status","act"])};
    },
    template:`
<AdminIntro title="API Key 管理"/>
<section class="ak-page" aria-label="API Key 管理">
  <div class="ak-toolbar">
    <label class="ak-user">用户
      <n-select :value="uid" :disabled="busy" :options="options" filterable remote :loading="finding"
        :fallback-option="()=>user" placeholder="搜索用户昵称、邮箱或 #编号" aria-label="用户"
        @search="find" @update:show="v=>v&&find('')" @update:value="selectUser"/>
    </label>
    <div class="ak-tools">
      <n-button title="刷新" aria-label="刷新密钥" :disabled="busy" :loading="loading" @click="reload"><template #icon><Ic name="refresh" :size="18"/></template></n-button>
      <UserCallLimits :key="uid" :user-id="uid" :label="info?.owner" :disabled="loading||busy||!!error" @saved="reload"/>
      <n-button type="primary" :disabled="!enabled||loading||busy||!!error" @click="open('create')"><template #icon><Ic name="plus" :size="17"/></template>新建 API Key</n-button>
    </div>
  </div>
  <div class="ak-panel">
    <div class="ak-heading"><h2>用户密钥</h2><span v-if="info&&!error">{{matched.length}} 个</span>
      <template v-if="selected.length">
        <span>已选 {{selected.length}} 个</span><n-button size="small" type="error" secondary @click="open('bulk')">批量停用</n-button>
        <n-button size="small" text @click="selected=[]">取消选择</n-button>
      </template>
    </div>
    <form class="ak-filter" @submit.prevent="search">
      <div class="ak-criteria">
        <n-input-group class="ak-query">
          <n-input v-model:value="query" clearable placeholder="名称或密钥前缀" aria-label="名称或密钥前缀" @clear="filters.q=''"/>
          <n-button type="primary" attr-type="submit">查询</n-button>
        </n-input-group>
        <n-select v-model:value="filters.expiry" clearable :options="expiry" placeholder="到期范围" aria-label="到期范围"/>
        <n-select v-model:value="filters.usage" clearable :options="usageOptions" placeholder="使用情况" aria-label="使用情况"/>
        <n-select v-model:value="filters.sort" :options="sorts" aria-label="密钥排序"/>
        <n-button @click="reset"><template #icon><Ic name="broom" :size="17"/></template>重置</n-button>
      </div>
      <div class="ak-dates">
        <div v-for="[caption,from,to] in dates" :key="from"><span>{{caption}}</span>
          <input type="date" v-model="filters[from]" :aria-label="caption+'起始日期'" :max="filters[to]||undefined"/>
          <span>至</span><input type="date" v-model="filters[to]" :aria-label="caption+'结束日期'" :min="filters[from]||undefined"/>
        </div>
      </div>
      <RubberSegment class="admin-segments" label="密钥状态">
        <button v-for="[value,label] in statuses" :key="value" type="button" :aria-pressed="filters.status===value" @click="filters.status=value">{{label}}</button>
      </RubberSegment>
    </form>
    <Load :loading="loading" :error="error" :on-retry="reload">
      <p class="ak-notice" v-if="info&&!enabled">用户已停用，无法新建或启用密钥。</p>
      <div class="ak-scroll" tabindex="0" role="region" aria-label="密钥列表，可横向滚动">
        <table :style="{minWidth:tableWidth+'px'}">
          <colgroup><col v-for="col in cols" :key="col.key" :style="{width:col.width+'px'}"/></colgroup>
          <thead><tr><th v-for="col in cols" :key="col.key" :class="'ak-'+col.key" scope="col">
            <template v-if="col.key==='project'">
              <input type="checkbox" aria-label="选择本页可停用密钥" :disabled="!eligible.length" :checked="all"
                :indeterminate="!all&&eligible.some(id=>selected.includes(id))" @change="toggleAll($event.target.checked)"/>
              项目
              <n-dropdown trigger="click" :options="columnOptions" @select="toggleColumn">
                <button class="ak-gear" type="button" aria-label="设置密钥表格列" title="设置显示列"><Ic name="gear" :size="16"/></button>
              </n-dropdown>
            </template>
            <template v-else>{{col.title}}</template>
          </th></tr></thead>
          <tbody>
            <tr v-for="r in rows" :key="r.id" :class="{'is-checked':selected.includes(r.id)}">
              <td v-for="col in cols" :key="col.key" :class="'ak-'+col.key">
                <template v-if="col.key==='project'">
                  <input type="checkbox" v-model="selected" :value="r.id" :disabled="!canDisable(r)" :aria-label="'选择密钥 #'+r.id"/>
                  <span :title="project(r)">{{project(r)}}</span>
                </template>
                <template v-else-if="col.key==='name'"><Ic name="key" :size="16"/><b :title="r.name">{{r.name||'—'}}</b></template>
                <template v-else-if="col.key==='key'"><code v-if="r.key_masked">{{r.key_masked}}</code><template v-else>—</template></template>
                <template v-else-if="col.key==='status'">
                  <span class="ak-badge" :class="state(r)">{{states[state(r)]||'未知'}}</span>
                  <small v-if="r.group_revoked">分组失效</small><small v-else-if="r.quota_exhausted">额度耗尽</small>
                </template>
                <template v-else-if="col.key==='inflight'"><span v-if="r.inflight!=null" :class="{'is-busy':r.inflight>0}">{{r.inflight}}</span><template v-else>—</template></template>
                <template v-else-if="col.key==='used'">{{priceText(r.used_quota)}}</template>
                <template v-else-if="col.key==='quota'">{{r.quota===0?'不限额':priceText(r.quota)}}</template>
                <template v-else-if="col.key==='remaining'">{{r.quota===0?'不限额':r.quota==null||r.used_quota==null?'—':priceText(Math.max(0,r.quota-r.used_quota))}}</template>
                <template v-else-if="col.key==='expires'"><Ic v-if="r.expires_at" name="clock" :size="15"/>{{r.expires_at===0?'长期有效':recordTime(r.expires_at)}}</template>
                <template v-else-if="col.key==='last'">{{r.last_used_at===0||r.last_used_at===null?'从未使用':recordTime(r.last_used_at)}}</template>
                <template v-else-if="col.key==='created'">{{recordTime(r.created_at)}}</template>
                <template v-else-if="col.key==='act'">
                  <div class="ak-actions">
                    <button v-for="a in actions(r)" type="button" :key="a.key" :title="a.label" :class="{'is-danger':a.key==='delete'}"
                      :aria-label="a.label+' '+(r.name||'密钥')+' #'+r.id" :disabled="loading||busy" @click="open(a.key,r)"><Ic :name="a.icon" :size="17"/></button>
                  </div>
                </template>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <n-empty v-if="!rows.length&&!loading" class="ak-empty" :description="!uid?'请选择用户后查看或新建 API Key':keys.length?'没有匹配的密钥，请重置筛选':'该用户暂无 API Key'"/>
      <n-pagination v-if="matched.length>pageSize" v-model:page="page" :item-count="matched.length" :page-size="pageSize" :simple="compact" :page-slot="5"/>
    </Load>
  </div>
</section>
<AdminEditor v-if="modal" :show="true" :title="titles[modal]" :busy="busy"
  :action="modal==='issued'?'复制密钥':editingFields?'保存':titles[modal]" :cancel="modal==='issued'?'关闭':'取消'"
  :danger="['delete','disable','bulk'].includes(modal)" :disabled="editingFields&&!draft.gid"
  @update:show="v=>!v&&close()" @submit="save">
  <div class="ak-editor">
    <b>{{user.label}}</b>
    <template v-if="editingFields">
      <label>名称<n-input v-model:value="draft.name" placeholder="密钥用途或名称" :maxlength="64" :disabled="busy"/></label>
      <label>分组<n-select v-model:value="draft.gid" :options="groupOptions" placeholder="请选择分组" filterable :disabled="busy"/></label>
      <n-alert v-if="!groups.length" type="warning">该用户没有可用分组，请先启用公开分组或授权专属分组。</n-alert>
      <label>消费上限（美元）<n-input-number v-model:value="draft.quota" placeholder="留空或 0 表示不限额" :min="0" :disabled="busy"/></label>
      <label>到期时间<n-date-picker v-model:value="draft.expires" type="datetime" clearable placeholder="长期有效" :disabled="busy"/></label>
      <label>可用模型<n-select v-model:value="draft.models" multiple filterable clearable :options="models" placeholder="分组内的全部模型" :disabled="busy||!draft.gid"/></label>
      <label>IP 白名单<n-input v-model:value="draft.ips" type="textarea" :autosize="{minRows:2,maxRows:5}" placeholder="每行一个 IP 或 CIDR，留空不限制" :disabled="busy"/></label>
    </template>
    <template v-else-if="modal==='issued'">
      <p>完整密钥只在这里显示一次，请妥善保存。</p>
      <code class="ak-secret">{{issued}}</code>
    </template>
    <template v-else-if="modal==='bulk'">
      <p>将停用以下 {{picked.length}} 个密钥，使用这些密钥的应用将无法继续调用。</p>
      <ul><li v-for="k in picked" :key="k.id">#{{k.id}} · {{k.name||k.key_masked}}</li></ul>
    </template>
    <template v-else-if="editing">
      <span>{{editing.name}} · {{editing.key_masked}} · #{{editing.id}}</span>
      <p>{{prompts[modal]}}</p>
    </template>
  </div>
</AdminEditor>`,
  };

  const UserCredit = {
    components:{AdminEditor},
    props:["user"],emits:["close","saved"],
    setup(props,{emit}){
      const {signal,currentSession}=P.usePageSession();
      const kind=ref("sale"),units=ref(""),amount=ref(""),fee=ref(""),method=ref("wechat"),note=ref("");
      const methods={wechat:"微信",alipay:"支付宝",transfer:"银行转账",other:"其他"};
      const paid=computed(()=>kind.value==="sale");
      const review=ref(null),receipt=ref(null),busy=ref(false),issue=ref(""),uncertain=ref(false);
      const cash=n=>"¥"+(n/100).toFixed(2);
      const fen=s=>/^(?:\d+(?:\.\d{0,2})?|\.\d{1,2})$/.test(s.trim())?Math.round(Number(s)*100):NaN;
      const net=computed(()=>fen(amount.value)-(fee.value.trim()?fen(fee.value):0));
      watch([units,amount,fee,method,note],()=>{if(!review.value)issue.value="";},{flush:"sync"});
      P.useAdminDraftGuard(computed(()=>!receipt.value&&!!(review.value||units.value||note.value||amount.value||fee.value)));
      function choose(value){
        if(kind.value===value)return;
        kind.value=value;
        amount.value=fee.value=units.value=note.value=issue.value="";
        method.value="wechat";
      }
      function prepare(){
        const qty=Number(units.value);
        if(!/^(?:\d+(?:\.\d{0,6})?|\.\d{1,6})$/.test(units.value.trim())||!(qty>0&&qty<=1e12))
          return issue.value="到账额度须大于 0，最多六位小数，上限为一万亿。";
        const body={kind:kind.value,units:qty,note:note.value.trim()};
        if(paid.value){
          const received=fen(amount.value),charge=fee.value.trim()?fen(fee.value):0;
          if(!(received>0&&received<=1e12))return issue.value="请填写用户实际支付的人民币金额，最多两位小数，上限为 100 亿元。";
          if(!(charge>=0&&charge<=received))return issue.value="手续费不能为负或超过收款金额，最多两位小数。";
          Object.assign(body,{amount_fen:received,fee_fen:charge,method:method.value});
        }
        review.value={...body,idem_key:crypto.getRandomValues(new Uint32Array(4)).join("-")};
      }
      async function submit(){
        if(busy.value||!currentSession())return;
        if(receipt.value)return emit("close");
        issue.value="";
        if(!review.value)return prepare();
        busy.value=true;
        try{
          const saved=await api("POST","/admin/users/"+props.user.id+"/credit",review.value,{signal,reportBodyInterruptions:true});
          if(!currentSession())return;
          if(!saved?.ok||!saved.ledger_id||!Number.isFinite(saved.balance))throw Error("未收到完整的到账结果");
          P.restoreRecordIds(saved,["ledger_id"]);
          receipt.value=saved;
          emit("saved");
        }catch(e){
          if(!currentSession())return;
          uncertain.value=uncertain.value||!(e.status>=400&&e.status<500);
          issue.value=e.message+(uncertain.value?"。请重试原请求或核对流水，避免重新发放。":"");
        }finally{busy.value=false;}
      }
      function cancel(){
        if(busy.value)return;
        if(review.value&&!receipt.value&&!uncertain.value){review.value=null;issue.value="";return;}
        emit("close");
      }
      return {kind,units,method,methods,note,amount,fee,paid,net,choose,cash,review,busy,issue,receipt,uncertain,
        cancel,submit,ledgerLink,recordMoney,adminLink};
    },
    template:`
<AdminEditor :show="true" :title="receipt?'已到账并记账':review?'核对增加额度':'增加额度'" :busy="busy"
  :action="receipt?'完成':!review?'核对信息':uncertain?'重试原请求':paid?'确认收款并加额度':'确认赠送'"
  :hide-cancel="!!receipt" :cancel="review&&!uncertain?'返回修改':'关闭'" @update:show="cancel" @submit="submit">
  <div class="books-form user-credit">
    <div class="admin-split">
      <div><strong>{{user.display_name||user.email}} · #{{user.id}}</strong>
        <p v-if="user.display_name" class="ae-muted">{{user.email}}</p></div>
      <span v-if="!receipt" class="ae-muted">当前余额 {{recordMoney(user.balance)}}</span></div>
    <template v-if="!review">
      <RubberSegment label="增加方式" :value="kind" @update:value="choose" :options="{sale:'付费充值',gift:'赠送额度'}"/>
      <div class="ae-grid">
        <template v-if="paid">
          <div class="ae-full"><span>收款方式</span><RubberSegment label="收款方式" v-model:value="method" :options="methods"/></div>
          <label>用户付款（元）<n-input v-model:value="amount" placeholder="实际收到的转账金额" :input-props="{inputmode:'decimal','aria-label':'用户付款（元）'}"/></label>
          <label>手续费（元）<n-input v-model:value="fee" placeholder="无手续费可留空" :input-props="{inputmode:'decimal','aria-label':'手续费（元）'}"/></label>
        </template>
        <label class="ae-full">到账额度（$）<n-input v-model:value="units" placeholder="填入要增加的额度" :input-props="{inputmode:'decimal','aria-label':'到账额度（$）'}"/></label>
        <label class="ae-full">内部备注<n-input v-model:value="note" :maxlength="1000" :placeholder="paid?'选填，如转账单号':'选填，如活动赠送原因'" :input-props="{'aria-label':'内部备注'}"/></label>
        <p v-if="paid" class="ae-full ae-muted">请先确认已收到转账。{{net>=0&&amount.trim()?'扣费后实收 '+cash(net)+'。':''}}确认后将给用户增加额度，并自动记入线下充值。</p>
        <p v-else class="ae-full ae-muted">赠送额度直接加入用户余额，单独记录赠送金额，不计入现金收入或支出。</p>
      </div>
    </template>
    <template v-else>
      <div class="books-preview">
        <div><span>{{paid?'付费充值':'赠送额度'}}</span><strong>{{'+$'+review.units}}</strong></div>
        <template v-if="paid">
          <div><span>{{methods[review.method]}}收款</span><b>{{cash(review.amount_fen)}}</b></div>
          <div><span>手续费</span><b>{{cash(review.fee_fen)}}</b></div>
        </template>
        <div><span>现金净收入</span><b>{{paid?cash(review.amount_fen-review.fee_fen):'不计收入'}}</b></div>
        <div v-if="receipt"><span>入账后余额</span><b>{{recordMoney(receipt.balance)}}</b></div>
      </div>
      <p v-if="review.note">内部备注 · {{review.note}}</p>
      <div v-if="receipt" class="admin-split">
        <a class="console-text-link" :href="ledgerLink(receipt.ledger_id,user.id)">查看流水 #{{receipt.ledger_id}}</a>
        <a class="console-text-link" :href="adminLink('books')">查看记账与利润</a>
      </div>
      <p v-else class="ae-muted">确认后额度立即到账并自动记账。请检查用户编号和额度，避免重复发放。</p>
    </template>
    <p v-if="issue" class="books-debit" role="alert">{{issue}}</p>
  </div>
</AdminEditor>`,
  };

  const Users = {
    components: { Load, AdminIntro, Ledger, UserSubscriptions, UserReferralHistory, UserKeys, UserTrace, UserCallLimits, UserCredit, Ic:P.Ic },
    setup() {
      const {saved,save}=recordPosition("userDirectory");
      const rows = ref([]);
      const total = ref(0);
      const page = ref(saved.page||1);
      const groups = ref([]);
      const params = adminParams();
      const q = ref(saved.q ?? (params.get("user_id") ? "#" + params.get("user_id") : params.get("q") || ""));
      const draft = ref(q.value);
      const lookup = term => P.userLookup(term, { allowLarge: true });
      const selectedId=ref(saved.page?saved.selected:params.has("user_id")?lookup(q.value):null);
      const overview=ref({}),days=ref(saved.days||30),advanced=ref(!!saved.advanced);
      const defaults=()=>({role:null,status:null,group_id:null,verified:null,totp:null,sort:null,scope:null});
      const filters=reactive({...defaults(),...saved.filters});
      const moreCount=computed(()=>["role","group_id","totp"].filter(k=>filters[k]!=null).length);
      const segments=[["total","全部用户"],["created","新增用户"],["used","调用用户"],["verified","邮箱已验证"]];
      const userSort=[["oldest","最早注册"],["last","最近调用"],["balance","余额从高到低"],["spent","消费从高到低"]].map(([value,label])=>({value,label}));
      const scopes=[[null,"全部用户"],["personal","个人用户"],["team","团队用户"],["created","期间新增"],["used","期间有调用"]];
      const roles = [{label:"管理员",value:"admin"},{label:"普通用户",value:"user"}];
      const states = [{label:"正常",value:"active"},{label:"已封禁",value:"disabled"},{label:"已删除",value:"deleted"}];
      const pageSize = ref(saved.pageSize||PAGE), admins = ref(0), actor = ref(null), cur = ref(null);
      const recordTitles={trace:"关联记录",keys:"密钥记录",usage:"订阅与余额流水",referrals:"邀请奖励记录"};
      const taskOf=key=>Object.hasOwn(recordTitles,key)||key==="groups"||key==="security"?key:"profile";
      const requestedTask = ref(taskOf(saved.view||params.get("view")));
      const userTask = computed({
        get:()=>cur.value?.status==="deleted"?"trace":requestedTask.value,
        set:task=>{requestedTask.value=taskOf(task);},
      });
      const recordTitle=computed(()=>recordTitles[userTask.value]);
      const accountStates=states.filter(s=>s.value!=="deleted");
      const pw = ref(""), busy = reactive({pw:false,grant:false,rate:false,profile:false});
      const saving=computed(()=>Object.values(busy).some(Boolean));
      const toggleSection=key=>{
        if(saving.value)return;
        pw.value="";
        userTask.value=userTask.value===key?"profile":key;
      };
      const policies=ref([]),reading=ref(false),grantError=ref("");
      const exclusive=computed(()=>policies.value.filter(g=>g.key_access==="exclusive"));
      const ratesPanel=ref(null);
      const publicGroups=computed(()=>policies.value.filter(g=>g.key_access==="public"&&g.status==="active"));
      const rateGroup=ref(saved.grantFilters?.rateGroup??null),personalRate=ref(null),rateInput=ref(null);
      const grantSearch=ref(saved.grantFilters?.search||""),grantPage=ref(saved.grantFilters?.page||1),grantSize=10;
      const remember=()=>save({q:q.value,days:days.value,filters:{...filters},advanced:advanced.value,page:page.value,
        pageSize:pageSize.value,selected:selectedId.value,view:userTask.value,
        grantFilters:selectedId.value&&userTask.value==="groups"
          ?{search:grantSearch.value,page:grantPage.value,rateGroup:rateGroup.value}:null});
      watch([userTask,advanced,grantSearch,grantPage,rateGroup],remember);
      watch(selectedId,()=>{grantSearch.value="";grantPage.value=1;rateGroup.value=null;},{flush:"sync"});
      const matching=computed(()=>{
        const term=grantSearch.value?.trim().toLowerCase();
        return !term?exclusive.value:exclusive.value.filter(g=>term.startsWith("#")
          ?"#"+g.id===term:g.name.toLowerCase().includes(term)||String(g.id)===term);
      });
      const grants=computed(()=>exclusive.value.filter(g=>g.key_user_ids.includes(cur.value?.id)).map(g=>g.id));
      const grantRows=computed(()=>matching.value.slice((grantPage.value-1)*grantSize,grantPage.value*grantSize).map(g=>{
        const rate=g.user_rates?.[cur.value?.id];
        return {id:g.id,name:g.name,policy:POLICY[g.billing_policy]||"未记录",enabled:g.status==="active",
          granted:grants.value.includes(g.id),rate:rate??g.rate_multiplier,personal:rate!=null};
      }));
      watch(grantSearch,()=>{grantPage.value=1;});
      const editRate=id=>{
        if(ratesPanel.value)ratesPanel.value.open=true;
        rateGroup.value=id;
        Vue.nextTick(()=>rateInput.value?.focus());
      };
      const rateScope=computed(()=>policies.value.find(g=>g.id===rateGroup.value));
      const currentRate=computed(()=>rateScope.value?.user_rates?.[cur.value?.id]??null);
      const rateGroups=computed(()=>policies.value.map(g=>({value:g.id,label:g.name+" · ×"+(g.user_rates?.[cur.value?.id]??g.rate_multiplier)
        +(g.user_rates?.[cur.value?.id]!=null?" 专属":"")})));
      watch([rateScope,currentRate],()=>{personalRate.value=currentRate.value;});
      let grantSeq=0;
      const readGrants=async(preferred=null)=>{
        const token=++grantSeq;
        policies.value=[];grantError.value="";
        if(!cur.value||recordTitle.value){reading.value=false;return;}
        reading.value=true;
        try{
          const groups=await adminGroups();
          if(token===grantSeq){
            policies.value=groups;
            rateGroup.value=groups.some(g=>g.id===preferred)?preferred:cur.value.activity?.effective_group_id||cur.value.group_id;
            grantPage.value=Math.min(grantPage.value,Math.max(1,Math.ceil(matching.value.length/grantSize)));
          }
        }catch(e){if(token===grantSeq)grantError.value=e.message;}
        finally{if(token===grantSeq)reading.value=false;}
      };
      watch([()=>cur.value?.id,recordTitle],()=>readGrants(rateGroup.value));
      Vue.onUnmounted(()=>{grantSeq++;});
      const saveRate=async()=>{
        const user=cur.value,group=rateScope.value,token=grantSeq;
        if(!user||!group||busy.rate||busy.grant||reading.value||personalRate.value===currentRate.value)return;
        const user_rates={...group.user_rates};
        if(personalRate.value==null)delete user_rates[user.id];
        else user_rates[user.id]=personalRate.value;
        busy.rate=true;
        try{
          const saved=await api("PATCH","/admin/groups/"+group.id,{user_rates,expected_user_rates:group.user_rates||{},
            expected_config_version:group.config_version});
          if(token!==grantSeq)return;
          if(saved.config_version)group.config_version=saved.config_version;
          group.user_rates=user_rates;
          msg.success("已更新 "+user.email+" 在 "+group.name+" 的倍率");
        }catch(e){
          if(token===grantSeq){msg.error(e.message);if(e.status===409)await readGrants(group.id);}
        }finally{busy.rate=false;}
      };
      const changeGrant=ids=>{
        const user=cur.value,token=grantSeq;
        if(!user||reading.value||busy.grant||busy.rate)return;
        const delta=exclusive.value.filter(g=>ids.includes(g.id)!==grants.value.includes(g.id));
        if(delta.length!==1)return;
        const group=delta[0],granting=ids.includes(group.id);
        if(granting&&group.status!=="active")return;
        const version=group.config_version;
        const key_user_ids=granting?[...group.key_user_ids,user.id]:group.key_user_ids.filter(id=>id!==user.id);
        dlg.confirm({ type:granting?"default":"error",
          title:(granting?"授权":"撤销")+"专属分组 · "+group.name,
          content:user.email+" · #"+user.id+(granting?" 将能通过个人密钥使用此组的模型和定价。":" 绑定此组的个人密钥将停止访问。"),
          positiveText:granting?"确认授权":"确认撤销",negativeText:"取消",
          onPositiveClick:async()=>{
            if(busy.grant||busy.rate||token!==grantSeq||cur.value?.id!==user.id)return;
            busy.grant=group.id;
            try{
              const saved=await api("PATCH","/admin/groups/"+group.id,{key_user_ids,expected_key_user_ids:group.key_user_ids,
                expected_config_version:version});
              if(token!==grantSeq)return;
              if(saved.config_version)group.config_version=saved.config_version;
              group.key_user_ids=key_user_ids;
              msg.success(group.name+(granting?" 已授权":" 已撤销授权"));
            }catch(e){
              if(token!==grantSeq)return;
              msg.error(e.status===409?"分组配置已变更，请核对最新授权后重试。":e.message);
              await readGrants(rateGroup.value);
            }
            finally{busy.grant=false;}
          }
        });
      };
      const toggleGrant=id=>changeGrant(grants.value.includes(id)
        ?grants.value.filter(key=>key!==id):[...grants.value,id]);
      const filtered = computed(() => !!(q.value || Object.values(filters).some(v=>v!=null)));
      const {signal}=P.usePageSession();
      const readUsers=async fields=>{
        const result=await api("GET","/admin/users"+qs({...fields,days:days.value,include_activity:true}),undefined,{signal});
        for(const user of result.users){
          P.restoreRecordIds(user, ["id", "inviter_id", "group_id", "plan_group_id"]);
          if(user.activity)P.restoreRecordIds(user.activity, ["effective_group_id"]);
        }
        return result;
      };
      // 从记录页返回时，原用户可能因排序、筛选或新注册用户移到其他页。
      // 只补读选中账户，不能将其混入当前名单或沿用变更前的额度与分组。
      const detail=useFetch(async()=>{
        const id=selectedId.value;
        const result=await readUsers({user_id:id,limit:1});
        const user=result.users.find(row=>String(row.id)===id);
        if(!user)throw new Error("未找到用户 #"+id+"，请返回列表重新查询。");
        return user;
      },user=>{if(String(user.id)===selectedId.value)cur.value=user;},false);
      const s = useFetch(() => {
        const term = (q.value || "").trim();
        const target = lookup(term);
        return readUsers({
          ...filters,include_context:true,
          verified:filters.verified ? filters.verified === "yes" : null,
          totp:filters.totp ? filters.totp === "yes" : null,
          q:target ? null : term, user_id:target,
          limit:pageSize.value, offset:(page.value - 1) * pageSize.value,
        });
      }, list => {
        const max = Math.max(1,Math.ceil(list.total / pageSize.value));
        if (page.value > max) { page.value = max; s.reload(); return; }
        P.restoreRecordIds(list.context, ["actor_id"]);
        for (const group of list.context.groups) P.restoreRecordIds(group, ["id"]);
        rows.value = list.users;
        overview.value=list.overview||{};
        total.value = list.total;
        groups.value = list.context.groups;
        admins.value = list.context.active_admins;
        actor.value = list.context.actor_id;
        if(selectedId.value){
          cur.value=rows.value.find(row=>String(row.id)===selectedId.value)||null;
          if(!cur.value)detail.reload();
        }
        remember();
      });
      const refresh = () => { page.value = 1; return s.reload(); };
      const search=()=>{q.value=draft.value?.trim()||"";return refresh();};
      watch([filters,days],refresh);
      const reset=(scope=null,verified=null)=>{
        q.value=draft.value="";
        const next={...defaults(),scope,verified};
        if(Object.keys(next).some(key=>filters[key]!==next[key]))Object.assign(filters,next);
        else refresh();
      };
      const segment=k=>{
        reset(["used","created"].includes(k)?k:null,k==="verified"?"yes":null);
      };
      const gopts = computed(() => groups.value.map(
        (g) => ({ label: g.name, value: g.id })));
      const protectedAdmin = u => u.role === "admin" && u.status === "active" && admins.value <= 1;
      const patch = (u, fields, okText) => {
        const key = Object.keys(fields)[0], value = fields[key];
        if (value === u[key]) return;
        const label = v => [...roles,...states].find(o => o.value === v)?.label || v;
        const action = {role:"角色",status:"状态"}[key];
        const hint = key === "role" ? (value === "admin" ? "管理员可管理全站用户、资金与系统设置。" : "该用户将失去管理员权限。") :
          value === "disabled" ? "该账号将无法继续登录和使用密钥。" : "恢复账号访问权限。";
        dlg.confirm({ type:key==="status" && value==="active" ? "default" : "error",
          title: "调整用户" + action, positiveText:"确认变更", negativeText:"取消",
          content: () => h("div", {class:"admin-review"}, [
            h("p","#" + u.id + " · " + u.email),
            h("div",[h("b",action),h("span",label(u[key])),h("span","→"),h("strong",label(value))]),
            h("p",hint),
          ]),
          onPositiveClick: async () => {
            try {
              if(saving.value || cur.value?.id!==u.id)return;
              busy.profile=true;
              await api("PATCH","/admin/users/" + u.id,fields);
              msg.success(okText || "用户" + action + "已更新");
              if (cur.value?.id===u.id) Object.assign(cur.value,fields);
              await s.reload();
            } catch(e) { msg.error(e.message); }
            finally { busy.profile=false; }
          },
        });
      };
      const displayDate = time => time ? absTime(time).replaceAll("-","/") : "—";
      const maskedEmail = r => r.status==="deleted" ? "—" : (r.email || "").replace(/^(.{1,2})[^@]*@/, "$1***@");
      const nameOf = r => r.status==="deleted" ? "已删除用户" : r.display_name || r.email.split("@")[0];
      const callsLink = r => adminLink("logs",{user_id:r.id,hours:days.value*24});
      const referralLink = r => adminLink("referrals",{section:"users",user_id:r.id});
      const stateOf = r => states.find(s=>s.value===r.status)?.label || "—";
      const operation = (key, icon, title, danger=false, disabled=false) => {
        const color = danger && !disabled ? "var(--console-negative)" : undefined;
        return {key,disabled,icon:()=>ic(icon,16,color),label:()=>h("span",{style:{color}},title)};
      };
      const limitFor=ref(null),creditFor=ref(null),ledgerVersion=ref(0);
      function creditSaved(){ledgerVersion.value++;s.reload();}
      const operations = r => [
        operation("groups","users","专属分组"),
        operation("referrals","gift","设置专属返利"),
        operation("security","key","重置密码"),
        {key:"divider",type:"divider"},
        operation("api-keys","sliders","API Key 管理"),
        operation("trace","link","关联记录"),
      ];
      const operate = (u,key) => {
        if (key==="api-keys") location.hash=adminLink("api-keys",{user_id:u.id});
        else if(key==="referrals") location.hash=referralLink(u);
        else openUser(u,key);
      };
      const UserActions = {
        props:["row"],
        setup(props) {
          return () => {
            const r=props.row;
            const action=(title,icon,onClick,attrs={})=>h("button",{
              type:"button",title,"aria-label":nameOf(r)+" "+title,onClick,...attrs
            },[ic(icon,17)]);
            return h("div",{class:"user-row-actions"},r.status==="deleted"
              ? [action("关联记录","link",()=>openUser(r,"trace"))]
              : [
                r.status==="active"&&h("button",{type:"button",class:"user-credit-action","aria-label":nameOf(r)+" 增加额度",onClick:()=>{creditFor.value=r;}},"加额度"),
                action("编辑","pencil",()=>openUser(r)),
                action("调用限制","sliders",()=>{limitFor.value=r;}),
                h(naive.NDropdown,{trigger:"click",options:operations(r),placement:"bottom-end",
                  onSelect:k=>operate(r,k)},()=>action("更多操作","moreHorizontal",undefined,{"aria-haspopup":"menu"})),
              ]);
          };
        },
      };
      const openUser = (u,task = "profile") => {
        selectedId.value = String(u.id);
        cur.value = u;
        userTask.value = task;
        pw.value = "";
        remember();
      };
      const closeDetails = show => {
        if (show||saving.value) return;
        selectedId.value = null;
        cur.value = null;
        pw.value = "";
        remember();
        // 直达详情关闭后保留精确筛选，重新选择同一用户仍能打开。
        if (params.has("user_id") && q.value==="#"+params.get("user_id")) location.replace(adminLink("users", {q:q.value}));
      };
      const resetPw = () => {
        if(saving.value||!cur.value)return;
        const length=Array.from(pw.value).length;
        if(length<6||length>128)return msg.warning("新密码长度应为 6 至 128 位");
        const u = cur.value;
        dlg.confirm({ type:"error", title:"确认重置密码", content:"将重置 " + u.email + " 的登录密码，其既有会话将失效。",
          positiveText:"确认重置", negativeText:"取消", onPositiveClick: async () => {
            if(saving.value||cur.value?.id!==u.id||userTask.value!=="security")return;
            busy.pw = true;
            try {
              await api("POST", "/admin/users/" + u.id + "/password", {new_password:pw.value});
              msg.success("已重置 " + u.email + " 的密码");
              pw.value = "";
              userTask.value="profile";
            } catch(e) { msg.error(e.message); }
            finally { busy.pw = false; }
          }});
      };
      const security = [{label:"已开二次验证",value:"yes"},{label:"未开二次验证",value:"no"}];
      const verification = [{label:"邮箱已验证",value:"yes"},{label:"邮箱未验证",value:"no"}];
      const badge = (label,tone) => h("span",{class:"user-badge is-"+tone},label);
      const clipped = (text,href) => h(href?"a":"span",
        {class:"directory-value"+(href?" console-text-link":""),title:text,href},text);
      const cols = [
        {title:"编号",key:"id",width:84,fixed:"left",render:r=>clipped("#"+r.id)},
        {title:"用户名",key:"name",width:130,fixed:"left",render:r=>h("button",{type:"button",
          class:"user-name-link directory-value",title:nameOf(r)+" #"+r.id,onClick:()=>openUser(r)},nameOf(r))},
        {title:"邮箱",key:"email",width:164,render:r=>clipped(maskedEmail(r))},
        {title:"最近登录 IP",key:"ip",width:146,render:r=>clipped(r.activity?.login_network||"—")},
        {title:"类型",key:"type",width:72,render:r=>r.activity?.teams?badge("团队","team"):badge("个人","personal")},
        {title:"所属团队",key:"team",width:120,render:r=>clipped(r.activity?.teams||"—")},
        {title:"账号状态",key:"status",width:88,render:r=>badge(stateOf(r),r.status==="active"?"active":"off")},
        {title:"邮箱验证",key:"verified",width:88,render:r=>r.email_verified_at?"已验证":muted("未验证")},
        {title:"角色",key:"role",width:94,render:r=>r.role==="admin"?"管理员":"普通用户"},
        {title:"并发数",key:"concurrency",width:74,align:"right",render:r=>r.activity?r.activity.concurrency||"不限":"—"},
        {title:"RPM",key:"rpm",width:72,align:"right",render:r=>r.activity?r.activity.rpm||"不限":"—"},
        {title:"余额",key:"balance",width:100,align:"right",render:r=>h("button",{type:"button",
          class:"directory-value user-amount"+(r.balance<0?" admin-error":""),title:recordMoney(r.balance),
          onClick:()=>openUser(r,"usage")},recordMoney(r.balance))},
        {title:"累计消费",key:"spent",width:108,align:"right",render:r=>clipped(recordMoney(r.total_spent))},
        {title:"邀请人数",key:"invited",width:90,align:"right",render:r=>r.activity?recordButton(nf(r.activity.invited),()=>openUser(r,"referrals")):"—"},
        {title:"邀请奖励",key:"rewards",width:98,align:"right",render:r=>r.activity?clipped(recordMoney(r.activity.rewards)):"—"},
        {get title(){return "近 "+days.value+" 天总调用";},key:"total",width:120,align:"right",
          render:r=>r.activity?recordLink(nf(r.activity.requests),callsLink(r)):"—"},
        {title:"最近使用",key:"last",width:166,render:r=>r.activity?.last_success?displayDate(r.activity.last_success):muted("尚未使用")},
        {title:"加入时间",key:"created",width:166,render:r=>displayDate(r.created_at)},
        {title:"二次验证",key:"totp",width:92,render:r=>r.totp_enabled?"已开启":muted("未开启")},
        {title:"个人密钥",key:"keys",width:92,align:"right",render:r=>r.activity?recordButton(nf(r.activity.keys),()=>openUser(r,"keys")):"—"},
        {title:"邀请码",key:"code",width:116,render:r=>r.custom_code||r.aff_code?recordButton(r.custom_code||r.aff_code,()=>copy(r.custom_code||r.aff_code,"已复制邀请码")):"—"},
        {title:"邀请人",key:"inviter",width:100,render:r=>r.inviter_id?recordLink("#"+r.inviter_id,adminLink("users",{user_id:r.inviter_id})):"—"},
        {title:"操作",key:"act",width:180,fixed:"right",render:r=>h(UserActions,{row:r})},
      ];
      // 初始列按实际表格宽度排列。用户手选列后保留其选择。
      const directory=ref(null), space=ref(980);
      watch(directory,(node,_,onCleanup)=>{
        if (!node) return;
        const observer=new ResizeObserver(([entry])=>{space.value=entry.contentRect.width;});
        observer.observe(node);
        onCleanup(()=>observer.disconnect());
      });
      const priority=["id","name","act","ip","rewards","status","balance","email","created","type",
        "concurrency","verified","invited","last"];
      const defaultHidden=computed(()=>{
        let remaining=space.value-3;
        const visible=new Set();
        for(const key of priority){
          const width=cols.find(c=>c.key===key).width;
          if(remaining>=width){visible.add(key);remaining-=width;}
        }
        return cols.filter(c=>!visible.has(c.key)).map(c=>c.key);
      });
      const jump = n => { page.value = n; s.reload(); };
      const resize = n => { pageSize.value = n; refresh(); };
      return {overview,segments,segment,days,userSort,scopes,advanced,moreCount,rows,total,page,q,draft,search,cur,userTask,recordTitle,toggleSection,limitFor,saving,accountStates,ratesPanel,openUser,closeDetails,protectedAdmin,
        selectedId,detail:reactive(detail),callsLink,referralLink,recordMoney,creditFor,creditSaved,ledgerVersion,
        pw,busy,actor,grants,grantRows,grantPage,grantSize,grantSearch,grantTotal:computed(()=>matching.value.length),publicGroups,
        grantError,reading,changeGrant,toggleGrant,readGrants,rateGroup,rateGroups,personalRate,rateScope,currentRate,rateInput,editRate,saveRate,
        UserActions,directory,displayDate,maskedEmail,stateOf,resetPw,jump,adminLink,filters,roles,states,gopts,filtered,reset,
        nameOf,copy,patch,security,verification,compact:useCompactList(),pageSize,resize,refresh,fmt,nf,absTime,MONO,...tableView("users-directory",cols,["id","name","ip","rewards","act"],defaultHidden),...s };
    },
    template: `
<AdminIntro title="用户列表">
  <span>统计周期</span>
  <RubberSegment class="admin-segments" label="统计周期"><button type="button" v-for="n in [7,30,90]" :key="n" :aria-pressed="days===n" @click="days=n">近 {{n}} 天</button></RubberSegment>
  <n-button secondary :loading="loading" @click="reload">刷新</n-button>
</AdminIntro>

<MetricSection label="用户统计" :items="segments.map(([key,label],i)=>({
  label,icon:['users','user','pulse','mail'][i],value:overview[key]!=null?nf(overview[key]):'—',
  sub:key==='total'?'启用 '+nf(overview.enabled||0)+' 人':key==='verified'?'全站累计':'近 '+days+' 天',
  selected:key==='total'?!filtered:key==='verified'?filters.verified==='yes':filters.scope===key,select:()=>segment(key)
}))"/>
<div ref="directory" class="admin-surface admin-list user-directory">
  <div class="admin-split" style="margin-bottom:12px">
    <div class="record-actions">
      <span>用户范围</span>
      <RubberSegment class="admin-segments" label="用户范围">
        <button type="button" v-for="[key,label] in scopes" :key="key||'all'" :aria-pressed="filters.scope===key" @click="filters.scope=key">{{label}}</button>
      </RubberSegment>
    </div>
    <n-select v-model:value="filters.sort" clearable style="width:164px" aria-label="用户列表排序" placeholder="最近加入优先" :options="userSort"/>
  </div>
  <form class="admin-filter-grid" @submit.prevent="search">
    <n-input-group style="min-width:0" :style="{gridColumn:compact?'1/-1':'1'}">
      <n-input v-model:value="draft" clearable placeholder="用户名、邮箱、邀请码或 #用户ID" aria-label="搜索用户" @clear="draft='';search()"/>
      <n-button type="primary" attr-type="submit" :loading="loading">查询</n-button>
    </n-input-group>
    <n-select v-model:value="filters.verified" clearable aria-label="邮箱验证" placeholder="全部邮箱状态" :options="verification"/>
    <n-select v-model:value="filters.status" clearable aria-label="账号状态" placeholder="全部账号状态" :options="states"/>
    <n-button secondary :aria-expanded="advanced" aria-controls="user-filters" @click="advanced=!advanced">
      {{advanced?'收起筛选':'更多筛选'}}{{moreCount?' · '+moreCount:''}}
    </n-button>
    <n-button secondary :disabled="!filtered&&!draft" @click="reset()">重置</n-button>
  </form>
  <div id="user-filters" v-show="advanced" class="maas-advanced">
    <n-select v-model:value="filters.role" clearable placeholder="全部角色" :options="roles"/>
    <n-select v-model:value="filters.group_id" clearable filterable placeholder="可用分组" :options="gopts"/>
    <n-select v-model:value="filters.totp" clearable placeholder="二次验证" :options="security"/>
  </div>
  <div class="admin-split admin-list-meta">
    <b>共 {{nf(total)}} 位用户</b>
    <ColumnPicker :compact="compact" :options="columnOptions" @select="toggleColumn"/>
  </div>
  <Load :loading="loading" :error="error" :on-retry="reload">
    <div v-if="compact && rows.length" class="admin-mobile-list">
      <article v-for="u in rows" :key="u.id">
        <div class="admin-split">
          <div><button class="admin-identity" @click="openUser(u)">{{nameOf(u)}}</button><small>编号 #{{u.id}}</small><small v-if="u.status!=='deleted'">{{maskedEmail(u)}}</small></div>
          <component :is="UserActions" :row="u"/>
        </div>
        <div class="user-mobile-values">
          <span>账号状态<b>{{stateOf(u)}}</b></span>
          <span>邀请奖励<b>{{u.activity?recordMoney(u.activity.rewards):'—'}}</b></span>
          <span>最近登录 IP<b>{{u.activity?.login_network||'—'}}</b></span>
          <span>余额<b><button type="button" class="admin-identity" @click="openUser(u,'usage')">{{recordMoney(u.balance)}}</button></b></span>
        </div>
        <small>加入时间　{{displayDate(u.created_at)}}</small>
      </article>
    </div>
    <n-data-table v-else-if="rows.length" :columns="cols" :data="rows" size="small" :bordered="false"
      :single-line="true" :scroll-x="tableWidth" :row-key="r=>r.id"/>
    <n-empty v-else style="padding:42px 0" :description="filtered?'没有符合条件的用户':'还没有用户'">
      <template #extra><n-button v-if="filtered" @click="reset()">清空筛选</n-button></template>
    </n-empty>
    <div class="admin-split admin-pager">
      <n-pagination v-if="total" :page="page" :page-size="pageSize" :item-count="total" :page-slot="5"
        show-size-picker :page-sizes="[20,50,100,200]" @update:page="jump" @update:page-size="resize"/>
    </div>
  </Load>
</div>

<n-modal :show="!!selectedId && (!!cur || (!loading && !error))" preset="card" class="admin-editor user-settings"
  :class="{'user-records':recordTitle}" :title="recordTitle || '编辑用户'" :mask-closable="false"
  :closable="!saving" :close-on-esc="!saving" @update:show="closeDetails">
  <div v-if="!cur">
    <p v-if="detail.loading" role="status">正在读取用户 #{{selectedId}} 的资料…</p>
    <n-alert v-else type="error">{{detail.error}} <n-button text @click="detail.reload">重试</n-button></n-alert>
  </div>
  <template v-else>
    <div class="admin-user-title">
      <i>{{nameOf(cur).slice(0,1).toUpperCase()}}</i>
      <span><b>{{nameOf(cur)}} <small>#{{cur.id}}</small></b><span v-if="cur.status!=='deleted'">{{cur.email}}</span></span>
      <n-button v-if="cur.status==='active'" :disabled="saving" type="primary" secondary @click="creditFor=cur">增加额度</n-button>
    </div>
    <template v-if="recordTitle">
      <UserTrace v-if="userTask==='trace'" :key="cur.id" :user-id="cur.id" :self="actor===cur.id"/>
      <UserKeys v-else-if="userTask==='keys'" :key="cur.id" :user-id="cur.id" @loaded="count=>{if(cur.activity)cur.activity.keys=count}"/>
      <UserReferralHistory v-else-if="userTask==='referrals'" :key="cur.id" :user-id="cur.id"/>
      <template v-else-if="userTask==='usage'" :key="cur.id">
        <UserSubscriptions :user-id="cur.id"/>
        <Ledger :key="ledgerVersion" :user-id="cur.id"/>
      </template>
    </template>
    <template v-else>
      <div class="us-fields">
        <label>角色
          <n-select aria-label="角色" :options="roles" :value="cur.role" :disabled="saving||protectedAdmin(cur)" @update:value="v=>patch(cur,{role:v})"/>
        </label>
        <label>账号状态
          <n-select aria-label="账号状态" :options="accountStates" :value="cur.status" :disabled="saving||protectedAdmin(cur)" @update:value="v=>patch(cur,{status:v})"/>
        </label>
      </div>
      <p class="us-hint" v-if="protectedAdmin(cur)">这是唯一启用的管理员。请先设置另一位管理员，再调整角色或状态。</p>
      <div class="us-sections">
        <button class="us-action" type="button" :disabled="saving" :aria-expanded="userTask==='groups'" aria-controls="us-groups" @click="toggleSection('groups')">
          <Ic name="users" :size="18"/><span>专属分组</span><small class="us-hint" v-if="!reading&&!grantError">已授权 {{grants.length}} 个</small><Ic name="chevronDown" :size="16"/>
        </button>
        <div id="us-groups" class="us-panel" v-if="userTask==='groups'">
          <p class="us-hint">授权后，用户创建密钥时可以选这个分组。撤销授权会停用该分组的访问权限。</p>
          <p v-if="reading" role="status">正在读取分组…</p>
          <button v-else-if="grantError" type="button" class="channel-action" @click="readGrants()">{{grantError}} · 重试</button>
          <template v-else>
            <div class="admin-split">
              <n-input v-if="grantSearch || grantTotal>grantSize" v-model:value="grantSearch" clearable size="small" style="width:min(265px,100%)" aria-label="搜索专属分组" placeholder="搜索名称或编号"/>
              <span v-else class="us-hint">{{publicGroups.length?publicGroups.length+" 个公开分组无需授权":"共 "+grantTotal+" 个专属分组"}}</span>
              <a :href="adminLink('groups',{user:cur.id})" class="console-text-link">新建专属分组</a>
            </div>
            <div v-for="row in grantRows" :key="row.id" class="group-rate-row">
              <span><strong>{{row.name}}</strong><small>#{{row.id}} · {{row.policy}}</small>
                <button v-if="row.rate!=null" type="button" class="channel-action" :disabled="saving"
                  :aria-label="'调整 '+row.name+' 倍率'" @click="editRate(row.id)">{{row.personal?'专属倍率':'分组倍率'}} ×{{row.rate}}</button>
              </span>
              <span><span :class="{'user-badge is-active':row.granted}">{{row.granted?'已授权':'未授权'}}</span>
                <small v-if="!row.enabled">分组已停用</small></span>
              <n-button size="small" secondary :type="row.granted?'error':'primary'"
                :loading="busy.grant===row.id" :disabled="saving||(!row.enabled&&!row.granted)"
                :aria-label="(row.granted?'撤销授权 ':'授权 ')+row.name" @click="toggleGrant(row.id)">{{row.granted?'撤销授权':'授权'}}</n-button>
            </div>
            <n-empty v-if="!grantTotal" style="padding:18px 0" :description="grantSearch?'没有匹配的专属分组':'还没有专属分组'"/>
            <n-pagination v-if="grantTotal>grantSize" v-model:page="grantPage" :item-count="grantTotal" :page-size="grantSize" :simple="compact" :page-slot="5"/>
            <details v-if="rateGroups.length" ref="ratesPanel" class="us-rates">
              <summary>单独设置分组倍率</summary>
              <div class="user-group-rate">
                <n-select size="small" v-model:value="rateGroup" :options="rateGroups" :disabled="saving" filterable aria-label="专属倍率分组"/>
                <n-input-number ref="rateInput" size="small" v-model:value="personalRate" :disabled="saving" :min="0" :show-button="false" clearable
                  aria-label="用户专属倍率" :placeholder="'默认 ×'+rateScope?.rate_multiplier"><template #prefix>×</template></n-input-number>
                <n-button size="small" secondary type="primary" :loading="busy.rate" :disabled="saving||currentRate===personalRate||!rateScope" @click="saveRate">保存倍率</n-button>
                <small>留空恢复分组倍率。修改倍率不会授予使用权限。</small>
              </div>
            </details>
          </template>
        </div>
        <a class="us-action" :href="referralLink(cur)">
          <Ic name="gift" :size="18"/><span>设置专属返利</span><Ic name="chevronRight" :size="16"/>
        </a>
        <button class="us-action" type="button" :disabled="saving" :aria-expanded="userTask==='security'" aria-controls="us-new-password" @click="toggleSection('security')">
          <Ic name="key" :size="18"/><span>重置密码</span><Ic name="chevronDown" :size="16"/>
        </button>
        <form id="us-new-password" v-if="userTask==='security'" class="us-panel" @submit.prevent="resetPw">
          <n-input v-model:value="pw" type="password" show-password-on="click" :input-props="{autocomplete:'new-password','aria-label':'新密码'}" :disabled="busy.pw" placeholder="输入 6 至 128 位新密码"/>
          <div class="admin-split"><span class="us-hint">重置后，该用户需要重新登录。</span>
            <n-button attr-type="submit" type="primary" :loading="busy.pw" :disabled="!pw">重置密码</n-button>
          </div>
        </form>
      </div>
    </template>
  </template>
</n-modal>
<UserCallLimits v-if="limitFor" :key="limitFor.id" :user-id="limitFor.id" :label="limitFor.email" standalone @closed="limitFor=null" @saved="reload"/>
<UserCredit v-if="creditFor" :key="creditFor.id" :user="creditFor" @close="creditFor=null" @saved="creditSaved"/>
`,
  };
  /* ---------------- tab 5 兑换码与订单 ---------------- */

  const CODE_EXPIRY = [["永不过期", 0], ["7 天", 7 * 86400], ["30 天", 30 * 86400],
    ["90 天", 90 * 86400], ["1 年", 365 * 86400]];

  const Codes = {
    props:{invite:Boolean},components:{Load,AdminIntro,RecordGrid},
    setup(props){
      const invite=props.invite, name=invite?"邀请码":"兑换码", route=adminParams();
      const cfg=ref(null), picked=ref(null), fresh=ref(null), showGenerator=ref(false), busy=ref(false);
      const gen=reactive({count:10,value:10,ttl:0,notes:""});
      const load=async filters=>{
        for (const key of ["user_id","code_id"]) {
          if (filters[key] && !P.isRecordId(filters[key])) throw new Error("请输入有效的用户或码编号");
        }
        const data=await api("GET","/admin/codes"+qs(filters));
        for(const row of data.codes) P.restoreRecordIds(row,["id","ledger_id","used_by","order_id"]);
        return data;
      };
      const list=useRecordList(load,{type:invite?"invitation":"balance",limit:20,source:"manual",
        user_id:null,code_id:null,state:null,range:null,q:""},{
        user_id:route.get("user_id"),code_id:route.get("code_id"),
        source:!invite && route.get("source")==="order"?"order":"manual",
        q:route.get("q")||"",
      });
      const policy=invite?useFetch(async()=>{cfg.value=await api("GET","/admin/settings");}):null;
      const registration=computed(()=>cfg.value?.registration_policy||{});
      const allowed=computed(()=>!invite || !!cfg.value && !registration.value.closed && inviteEnabled(cfg.value));
      const mode=computed(()=>!cfg.value?"注册方式读取中":registration.value.closed?"已关闭注册":
        !inviteEnabled(cfg.value)?"邮箱注册已停用":cfg.value.require_invite?"邮箱注册需邀请码":"开放邮箱注册");
      const refresh=()=>Promise.all([list.reload(),policy?.reload()]);
      const states={usable:["success",invite?"未过期未使用":"可兑换"],used:["info",invite?"已注册":"已兑换"],
        expired:["warning","已过期"],disabled:["default","已作废"],reserved:["warning","订单占用"]};
      const state=r=>states[r.state]||["default",r.status||"—"];
      const options=computed(()=>Object.keys(states).filter(k=>list.form.source==="order"?k!=="usable":k!=="reserved")
        .map(value=>({value,label:states[value][1]})));
      const mask=code=>code.length>8?code.slice(0,4)+" ···· "+code.slice(-4):"···· "+code.slice(-3);
      const expiry=r=>r.expires_at==null?"—":r.expires_at?recordTime(r.expires_at):"永不过期";
      const generate=async()=>{
        if(busy.value || !allowed.value) return;
        if(!gen.count || gen.count<1 || gen.count>1000) return msg.warning("数量应为 1 到 1000");
        if(!invite && !gen.value) return msg.warning("面额不能为 0");
        busy.value=true;
        try{
          const result=await api("POST","/admin/codes",{type:list.form.type,count:gen.count,
            ...(!invite?{value:gen.value}:{}),expires_at:gen.ttl?Math.floor(Date.now()/1000)+gen.ttl:0,notes:gen.notes||null});
          showGenerator.value=false;fresh.value=result.codes;
          msg.success("已生成 "+fresh.value.length+" 个"+name);await list.reset();
        }catch(e){msg.error(e.message);}finally{busy.value=false;}
      };
      const disable=r=>dlg.confirm({type:"error",title:"作废"+name,content:"作废 #"+r.id+"（"+mask(r.code)+"）后将无法使用。此操作不可撤销。",
        positiveText:"确认作废",negativeText:"取消",onPositiveClick:async()=>{
          try{await api("DELETE","/admin/codes/"+encodeURIComponent(r.code));picked.value=null;msg.success("已作废");}
          catch(e){msg.error(e.message);}
          await list.reload();
        }});
      const exportFresh=()=>{
        const link=document.createElement("a");
        link.href=URL.createObjectURL(new Blob([fresh.value.join("\r\n")],{type:"text/plain"}));
        link.download=(invite?"bitapi-invites-":"bitapi-codes-")+Date.now()+".txt";
        link.click();URL.revokeObjectURL(link.href);
      };
      const copyBatch=()=>copy(fresh.value.join("\n"),"已复制整批"+name);
      const copyRegistration=r=>copy(location.origin+BASE+"/portal#/register?ref="+encodeURIComponent(r.code),"已复制注册链接");
      const columns=[
        {title:name+" / 编号",key:"code",width:164,render:r=>stack(recordButton(mask(r.code),()=>picked.value=r),"#"+r.id)},
        ...(!invite?[{title:"面额",key:"value",width:92,render:r=>recordMoney(r.value)}]:[]),
        {title:"状态",key:"state",width:invite?132:92,render:r=>tag(...state(r))},
        {title:invite?"注册用户 / 时间":"兑换用户 / 时间",key:"usage",width:198,
          render:r=>r.used_by?stack(recordLink((r.used_email||"用户")+" · #"+r.used_by,adminLink("users",{user_id:r.used_by})),recordTime(r.used_at)):"—"},
        {title:"生成时间",key:"created",width:162,render:r=>recordTime(r.created_at)},
        {title:"到期时间",key:"expires",width:160,render:expiry},
        {title:"备注",key:"notes",width:130,ellipsis:{tooltip:true},render:r=>r.notes||"—"},
        ...(!invite?[{title:"关联流水",key:"ledger",width:94,
          render:r=>r.ledger_id?recordLink("#"+r.ledger_id,ledgerLink(r.ledger_id,r.used_by)):"—"}]:[]),
        {title:"操作",key:"act",width:110,fixed:"right",render:r=>h("div",{class:"record-actions"},[
          recordButton("详情",()=>picked.value=r),r.state==="usable"&&allowed.value?recordButton("复制",()=>copy(r.code,"已复制"+name)):null])},
      ];
      return {...list,name,mode,allowed,policy:policy?reactive(policy):null,refresh,mask,expiry,state,options,gen,busy,picked,
        showGenerator,fresh,copyBatch,exportFresh,copyRegistration,generate,disable,copy,recordTime,recordMoney,adminLink,ledgerLink,
        nf,expiryOpts:CODE_EXPIRY.map(([label,value])=>({label,value})),MONO,
        grid:reactive(tableView(invite?"invitation":"codes",columns,["code","act","state"],["created"]))};
    },
    template:`<div>
      <AdminIntro :title="invite?'注册邀请码':'兑换码'" :note="invite?mode+'。一次性凭证只用于注册，不绑定返利关系。':'查询发放、兑换与入账情况。充值产生的内部码单独列出。'">
        <a class="admin-link-btn" :href="invite?'#/admin?tab=referrals':'#/admin?tab=trade&kind=recharge'">{{invite?'邀请返利':'充值订单'}}</a>
        <n-button secondary @click="refresh" :loading="loading">刷新</n-button>
        <n-button v-if="allowed" type="primary" @click="showGenerator=true">生成{{name}}</n-button>
      </AdminIntro>
      <n-alert v-if="policy?.error" type="error">{{policy.error}} <n-button text @click="refresh">重试</n-button></n-alert>
      <div class="admin-surface admin-list">
        <RubberSegment v-if="!invite" class="admin-segments" label="兑换码来源">
          <button type="button" v-for="(label,s) in {manual:'手工发放',order:'订单内部码'}" :key="s" :aria-pressed="form.source===s"
            @click="form.source=s; form.code_id=null;form.state=null;search()">{{label}}</button>
        </RubberSegment>
        <form class="record-search" @submit.prevent="search">
          <n-input v-model:value="form.q" clearable :placeholder="form.source==='order'?'商户订单号或用户邮箱':'编号、码、备注或邮箱'"/>
          <n-input v-model:value="form.user_id" clearable :placeholder="invite?'注册用户 ID':'兑换用户 ID'"/>
          <n-input v-if="form.code_id" v-model:value="form.code_id" clearable placeholder="码编号"/>
          <n-select v-model:value="form.state" clearable :options="options" placeholder="全部状态"/>
          <n-date-picker class="record-span" v-model:value="form.range" type="daterange" clearable start-placeholder="生成日期" end-placeholder="结束日期"/>
          <div class="record-actions"><n-button type="primary" attr-type="submit" :loading="loading">查询</n-button><n-button @click="reset">重置</n-button></div>
        </form>
        <Load :loading="loading" :error="error" :on-retry="reload">

          <MetricSection label="凭证统计" :items="[
            form.source==='order'?{label:'订单内部码',icon:'doc',value:nf(data.total)}:
              {label:invite?'未使用且未过期':'可兑换',icon:'ticket',value:nf(data.usable)},
            {label:invite?'已用于注册':'已兑换',icon:'circleCheck',value:nf(data.used),sub:invite?'':recordMoney(data.used_value)},
            {label:'已过期 / 已作废',icon:'ban',value:nf(data.expired)+' / '+nf(data.disabled)}
          ]"/>
          <RecordGrid :label="invite?'注册凭证':'兑换记录'" :grid="grid" :items="data.codes" :total="data.total" :page="page" @jump="jump">
            <template #default="{row:r}">
              <div class="admin-split"><b>{{mask(r.code)}} · #{{r.id}}</b><n-tag :type="state(r)[0]" size="small" :bordered="false">{{state(r)[1]}}</n-tag></div>
              <div>{{invite?'':recordMoney(r.value)+' · '}}{{r.notes||'无备注'}}</div>
              <small v-if="r.used_by">{{r.used_email}} · #{{r.used_by}} · {{recordTime(r.used_at)}}</small>
              <small v-else>{{r.expires_at?'到期时间 '+expiry(r):expiry(r)}}</small>
              <div class="admin-split"><a v-if="r.ledger_id" class="console-text-link" :href="ledgerLink(r.ledger_id,r.used_by)">流水 #{{r.ledger_id}}</a>
                <button class="admin-identity" @click="picked=r">详情</button></div>
            </template>
          </RecordGrid>
        </Load>
      </div>
      <n-modal :show="!!picked" preset="card" style="width:min(510px,94vw)" @close="picked=null" :title="name+'详情'">
        <div v-if="picked" class="admin-profile record-detail">
          <div><span>编号 / 状态</span><b>#{{picked.id}} · {{state(picked)[1]}}</b></div>
          <div><span>{{name}}</span><b :style="MONO">{{mask(picked.code)}}</b></div>
          <div v-if="!invite"><span>面额</span><b>{{recordMoney(picked.value)}}</b></div>
          <div><span>备注</span><b>{{picked.notes||'—'}}</b></div>
          <div><span>生成时间</span><b>{{recordTime(picked.created_at)}}</b></div>
          <div><span>到期时间</span><b>{{expiry(picked)}}</b></div>
          <div><span>使用人</span><a v-if="picked.used_by" class="console-text-link" :href="adminLink('users',{user_id:picked.used_by})">{{picked.used_email}} · #{{picked.used_by}}</a><b v-else>—</b></div>
          <div><span>使用时间</span><b>{{recordTime(picked.used_at)}}</b></div>
          <div v-if="picked.out_trade_no"><span>关联订单</span><a class="console-text-link" :href="adminLink('trade',{number:picked.out_trade_no})">{{picked.out_trade_no}}</a></div>
          <div v-if="!invite && picked.status==='used'"><span>余额流水</span><a v-if="picked.ledger_id" class="console-text-link" :href="ledgerLink(picked.ledger_id,picked.used_by)">#{{picked.ledger_id}}</a><b v-else>未找到关联流水</b></div>
          <div v-if="!picked.internal" class="record-actions">
            <n-button v-if="picked.status==='unused'" type="error" secondary @click="disable(picked)">作废</n-button>
            <n-button v-if="invite && allowed && picked.state==='usable'" @click="copyRegistration(picked)">复制注册链接</n-button>
            <n-button @click="copy(picked.code,'已复制'+name)">复制{{name}}</n-button>
          </div>
        </div>
      </n-modal>
      <n-modal v-model:show="showGenerator" preset="card" :title="'批量生成'+name" style="width:min(560px,94vw)">
        <form class="ops-stack" @submit.prevent="generate">
          <div class="sale-fields">
            <label>数量<n-input-number v-model:value="gen.count" :min="1" :max="1000" :precision="0"/></label>
            <label v-if="!invite">单个面额（美元）<n-input-number v-model:value="gen.value" :step="5"/></label>
            <label>有效期<n-select v-model:value="gen.ttl" :options="expiryOpts"/></label>
            <label>备注<n-input v-model:value="gen.notes" placeholder="如活动名称"/></label>
          </div>
          <div class="admin-impact">将生成 {{gen.count||0}} 个一次性{{name}}。{{invite?'仅用于注册，不带余额。':'面额合计 '+recordMoney(gen.count*gen.value)+'。负数面额会在兑换时扣款。'}}</div>
          <n-space justify="end"><n-button @click="showGenerator=false">取消</n-button>
            <n-button type="primary" attr-type="submit" :loading="busy">生成{{name}}</n-button></n-space>
        </form>
      </n-modal>
      <n-modal :show="!!fresh" preset="card" :title="'新生成的'+name" style="width:min(560px,94vw)" @close="fresh=null">
        <p>请妥善保管。批量下载只在此处提供。</p>
        <n-input :value="(fresh||[]).join('\\n')" type="textarea" readonly :rows="10" :style="MONO"/>
        <template #footer><n-space justify="end"><n-button @click="exportFresh">下载 txt</n-button><n-button type="primary" @click="copyBatch">全部复制</n-button></n-space></template>
      </n-modal>
    </div>`,
  };
  const Invites = { components:{Codes}, template:"<Codes invite/>" };

  const ANN_LEVEL_OPTS = ["info", "success", "warning", "error"].map(
    value => ({ label: P.ANN_LEVEL[value], value }));
  const ANN_AUDIENCE = [
    { value: "members", label: "全部登录用户" },
    { value: "public", label: "官网与控制台" },
    { value: "group", label: "指定分组" },
  ];
  const ANN_MODE_OPTS = ["silent", "popup"].map(
    (v) => ({ label: P.ANN_MODE[v], value: v }));
  const NEW_ANN = () => ({ title: "", body: "", level: "info",
    pinned: false, active: true, notify_mode: "silent", audience:"members", group_id:null, priority:0, link:"",
    starts_at: null, ends_at: null });
  /* 展示窗口用时间戳存(秒),Naive 的 DatePicker 给毫秒,两侧各转一次。
     不填 = 0 = 立即生效 / 永久,与后端口径一致。 */
  const toMs = (s) => (s ? s * 1000 : null);
  const toSec = (ms) => (ms ? Math.floor(ms / 1000) : 0);
  /* 已发布但不在窗口内时给个原因;在窗口内返回空串,由调用方判断是否加标签。 */
  const windowText = (r) => {
    const now = Math.floor(Date.now() / 1000);
    if (r.starts_at && now < r.starts_at) return "未开始";
    if (r.ends_at && now > r.ends_at) return "已过期";
    return "";
  };

  const Announcements = {
    components: listComponents,
    setup() {
      const rows = ref([]);
      const show = ref(false);
      const busy = ref(false);
      const editing = ref(null);        // null=新建,否则是被编辑那条的 id
      const f = reactive(NEW_ANN());
      const groups = ref([]);
      const s = useFetch(async () => {
        const [list,site] = await Promise.all([api("GET","/admin/announcements"),api("GET","/admin/site")]);
        for (const row of list.announcements || []) P.restoreRecordIds(row, ["group_id"]);
        for (const group of site.groups) P.restoreRecordIds(group, ["id"]);
        rows.value = list.announcements || [];
        groups.value = site.groups.map(g => ({value:g.id,label:g.name}));
      });

      /* 顶栏铃铛拉的是 /announcements(只给当前该展示的),这里改完要让它重取,
         否则管理员自己看不到刚发的公告。 */
      const notify = () => {
        window.dispatchEvent(new Event("bitapi:announcements-changed"));
        return s.reload();
      };

      const openNew = () => {
        editing.value = null;
        Object.assign(f, NEW_ANN());
        show.value = true;
      };
      const openEdit = (r) => {
        editing.value = r.id;
        Object.assign(f, { title: r.title, body: r.body, level: r.level,
          pinned: !!r.pinned, active: !!r.active,
          audience:r.audience||"members", group_id:r.group_id, priority:r.priority||0, link:r.link||"",
          notify_mode: r.notify_mode || "silent",
          starts_at: toMs(r.starts_at), ends_at: toMs(r.ends_at) });
        show.value = true;
      };

      const submit = () => {
        if (!f.title.trim()) return msg.warning("请填写标题");
        if (!f.body.trim()) return msg.warning("请填写正文");
        if (f.starts_at && f.ends_at && f.ends_at <= f.starts_at)
          return msg.warning("结束时间要晚于开始时间");
        busy.value = true;
        const body = { title: f.title.trim(), body: f.body.trim(),
          level: f.level, pinned: !!f.pinned, active: !!f.active,
          audience:f.audience, group_id:f.audience==="group"?f.group_id:null, priority:f.priority||0, link:f.link.trim(),
          notify_mode: f.notify_mode,
          starts_at: toSec(f.starts_at), ends_at: toSec(f.ends_at) };
        const p = editing.value
          ? api("PATCH", "/admin/announcements/" + editing.value, body)
          : api("POST", "/admin/announcements", body);
        p.then(() => {
          msg.success(!f.active ? "草稿已保存" : editing.value ? "公告已更新" : "公告已发布");
          show.value = false;
          return notify();
        }).catch((e) => msg.error(e.message))
          .then(() => { busy.value = false; });
      };

      const patch = (r, fields, okText) =>
        api("PATCH", "/admin/announcements/" + r.id, fields)
          .then(() => { msg.success(okText || "已更新"); return notify(); })
          .catch((e) => { msg.error(e.message); return s.reload(); });

      const del = (r) => dlg.confirm({ type:"error",
        title: "删除公告",
        content: "将删除「" + r.title + "」及它的已读记录。用户端立即不再显示," +
          "不可撤销。",
        positiveText: "删除", negativeText: "取消",
        onPositiveClick: () => api("DELETE", "/admin/announcements/" + r.id)
          .then(() => { msg.success("已删除"); return notify(); })
          .catch((e) => msg.error(e.message)),
      });

      const state = r => !r.active ? "草稿" : windowText(r) || "展示中";
      const filters = [
        { key: "state", placeholder: "全部状态", read: state,
          options: ["展示中", "未开始", "已过期", "草稿"].map(value => ({ value, label: value })) },
        { key: "audience", placeholder: "可见范围", options: ANN_AUDIENCE, read: r => r.audience || "members" },
      ];
      const searchText = r => [r.title, r.body, r.by].join(" ");
      const audience = r => r.audience === "group"
        ? groups.value.find(g => g.value === r.group_id)?.label || "分组 #" + r.group_id
        : r.audience === "public" ? "官网与控制台" : "登录用户";
      const cols = [
        { title: "公告", key: "title", cell: "al-main", render: r => h("div", { class: "al-identity" }, [
          h("span", { class: ["al-logo", "al-" + r.level], title: P.ANN_LEVEL[r.level] },
            [ic(({ warning: "alert", error: "xCircle", success: "circleCheck" })[r.level] || "bell", 18)]),
          pair([r.pinned ? h("span", { class: "al-mark" }, "置顶") : null, h("strong", { title: r.title }, r.title)],
            (P.ANN_LEVEL[r.level] || r.level) + " · " + String(r.body || "").replace(/\s+/g, " ").slice(0, 100)),
        ]) },
        { title: "状态", key: "state", width: "96px", render: r => pair(
          statusDot(state(r), ({ "展示中": "positive", "未开始": "warning" })[state(r)] || "subtle"),
          r.priority ? "优先级 " + r.priority : null) },
        { title: "可见范围", key: "audience", width: "13%",
          render: r => pair(audience(r), P.ANN_MODE[r.notify_mode || "silent"]) },
        { title: "展示时间", key: "starts_at", width: "145px",
          render: r => pair(r.starts_at ? absTime(r.starts_at).slice(0, 16) : "立即",
            r.ends_at ? "至 " + absTime(r.ends_at).slice(0, 16) : "永久") },
        { title: "已读 / 总人数", key: "read_count", width: "12%", render: r => h("div", { class: "al-reads" }, [
          h("span", [nf(r.read_count || 0), h("span", { class: "al-subtle" }, " / " + nf(r.user_count || 0))]),
          r.user_count > 0 ? h("progress", { value: r.read_count || 0, max: r.user_count, "aria-label": "已读人数" }) : null,
        ]) },
        { title: "发布信息", key: "created_at", width: "17%", render: r => pair(
          absTime(r.created_at), (r.by || "—") + (r.updated_at && r.updated_at !== r.created_at ? " · 改于 " + relTime(r.edited_at ?? r.updated_at) : "")) },
        actionCol(r => rowActions(r.title, () => openEdit(r), [
          { label: r.pinned ? "取消置顶" : "置顶", icon: r.pinned ? "arrowDown" : "arrowUp",
            run: () => patch(r, { pinned: !r.pinned }, r.pinned ? "已取消置顶" : "已置顶") },
          { label: r.active ? "下架" : "发布", icon: r.active ? "minusCircle" : "circleCheck",
            run: () => patch(r, { active: !r.active }, r.active ? "已下架" : "已发布") },
          { label: "删除", icon: "trash", danger: true, run: () => del(r) },
        ])),
      ];
      const live = computed(() => rows.value.filter(r => state(r) === "展示中").length);
      return Object.assign({ rows, cols, filters, searchText, show, busy, f, editing, openNew,
        submit, live, groups, ANN_LEVEL_OPTS, ANN_MODE_OPTS, ANN_AUDIENCE }, s);
    },
    template: `
<Load :loading="loading" :error="error" :on-retry="reload">
<AdminIntro title="站点公告">
  <n-button type="primary" @click="openNew">＋ 新建公告</n-button>
</AdminIntro>
<AdminList title="公告列表" :rows="rows" :columns="cols" :filters="filters" :search-text="searchText"
  placeholder="搜索标题、正文或发布人" empty="暂无公告">
  <template #summary>
    <span>展示中 <b>{{ live }}</b></span>
    <span>草稿 <b>{{ rows.filter(r => !r.active).length }}</b></span>
    <span>已保存 <b>{{ rows.length }} / 50</b></span>
  </template>
</AdminList>
<AdminEditor v-model:show="show" :title="editing ? '编辑公告' : '新建公告'" :busy="busy"
  :action="!f.active ? '保存草稿' : editing ? '保存修改' : '发布公告'" @submit="submit">
  <section class="ae-block">
    <h3>公告内容</h3>
    <div class="ae-grid">
      <label class="ae-full">标题<n-input v-model:value="f.title" placeholder="输入公告标题" maxlength="120" show-count/></label>
      <label class="ae-full">正文<n-input v-model:value="f.body" type="textarea" :rows="5"
        placeholder="输入正文，支持换行" maxlength="4000" show-count/>
        <small v-if="editing">修改正文会将公告重新标为未读。</small>
      </label>
      <label class="ae-full">详情链接<n-input v-model:value="f.link" placeholder="可选，站内路径或 HTTPS 链接"/></label>
    </div>
  </section>
  <section class="ae-block">
    <h3>展示设置</h3>
    <div class="ae-grid">
      <label>公告级别<n-select v-model:value="f.level" :options="ANN_LEVEL_OPTS"/></label>
      <label>提醒方式<n-select v-model:value="f.notify_mode" :options="ANN_MODE_OPTS"/></label>
      <label>可见范围<n-select v-model:value="f.audience" :options="ANN_AUDIENCE"/></label>
      <label>优先级（0–99）<n-input-number v-model:value="f.priority" :min="0" :max="99" :precision="0"/></label>
      <label class="ae-full" v-if="f.audience==='group'">目标分组<n-select v-model:value="f.group_id" :options="groups" placeholder="选择分组"/></label>
      <label>开始时间<n-date-picker v-model:value="f.starts_at" type="datetime" clearable placeholder="立即展示"/></label>
      <label>结束时间<n-date-picker v-model:value="f.ends_at" type="datetime" clearable placeholder="永久展示"/></label>
    </div>
    <div class="ae-switches">
      <span>置顶<n-switch aria-label="置顶" v-model:value="f.pinned"/></span>
      <span>发布<n-switch aria-label="发布" v-model:value="f.active"/></span>
    </div>
  </section>
</AdminEditor>
</Load>`,
  };

  /* ---------------- 管理台外壳 ---------------- */

  /* ---------------- tab 0 看板 ---------------- */

  // 计量费用包含套餐内用量。环形图和排行条都以整份榜单的计量费用为分母。
  const ChannelSpend = {
    props:["items"],
    components:{Ic:P.Ic},
    setup(props) {
      const colors=["blue","teal","purple","gold","pink"].map(h=>"var(--console-graph-"+h+")");
      const size=colors.length;
      const page=ref(0), selected=ref(0), hover=ref(0);
      const totals=computed(()=>props.items.reduce((sum,r)=>({
        actual_cost:sum.actual_cost+(r.actual_cost||0),
        requests:sum.requests+(r.requests||0),tokens:sum.tokens+(r.tokens||0)
      }),{actual_cost:0,requests:0,tokens:0}));
      const pages=computed(()=>Math.ceil(props.items.length/size));
      const amount=n=>"$"+fmt(n), compact=n=>n>=100000?"$"+kf(n):amount(n);
      const percent=share=>share===0?"0%":share<.001?"<0.1%":share>.999 && share<1?">99.9%":Number((share*100).toFixed(1))+"%";
      const rows=computed(()=>props.items.map((row,index)=>{
        const i=index%size,share=totals.value.actual_cost?row.actual_cost/totals.value.actual_cost:0;
        return {...row,rank:index+1,name:row.key||"未记录渠道",share,percent:percent(share),color:colors[i],r:122-i*13};
      }));
      const visible=computed(()=>rows.value.slice(page.value*size,(page.value+1)*size));
      const active=computed(()=>rows.value[(hover.value||selected.value)-1]);
      const detail=computed(()=>active.value||totals.value);
      const label=computed(()=>active.value?.name || (rows.value.length===20?"前 20 名合计":"计量费用合计"));
      const display=computed(()=>compact(detail.value.actual_cost));
      const select=rank=>{selected.value=rank;hover.value=0;if(rank)page.value=Math.floor((rank-1)/size);};
      const toggle=rank=>select(selected.value===rank?0:rank);
      const browse=step=>{select(0);page.value+=step;};
      const stepBy=n=>{
        const count=rows.value.length+1;
        select(((selected.value+n)%count+count)%count);
      };
      let drag=null;
      watch(()=>props.items,()=>{drag=null;page.value=0;select(0);});
      const angle=e=>{
        const b=e.currentTarget.getBoundingClientRect();
        return Math.atan2(e.clientY-b.top-b.height/2,e.clientX-b.left-b.width/2)*180/Math.PI;
      };
      const rankOf=e=>Number(e.target.closest("[data-orbit]")?.dataset.orbit)||0;
      const grab=e=>{
        if(!e.isPrimary || e.button!==0)return;
        drag={pointer:e.pointerId,angle:angle(e),delta:0,moved:false,rank:rankOf(e)};
        e.currentTarget.setPointerCapture(e.pointerId);
        e.currentTarget.focus({preventScroll:true});
      };
      const turn=e=>{
        if(!drag){if(e.pointerType==="mouse")hover.value=rankOf(e);return;}
        if(e.pointerId!==drag.pointer)return;
        const next=angle(e);
        drag.delta+=(next-drag.angle+540)%360-180;
        drag.angle=next;
        const steps=Math.trunc(drag.delta/32);
        if(steps){drag.moved=true;drag.delta-=steps*32;stepBy(steps);}
      };
      const release=e=>{
        if(drag?.pointer!==e.pointerId)return;
        if(!drag.moved)toggle(drag.rank);
        drag=null;
      };
      return {page,pages,rows,visible,active,selected,hover,totals,detail,display,label,
        grab,turn,release,cancel:()=>{drag=null;hover.value=0;},toggle,select,browse,stepBy,
        amount,compact,priceText,adminLink,nf,kf};
    },
    template:`
    <n-card size="small" title="渠道消耗 · 近 7 天" class="channel-spend">
      <template #header-extra>
        <div v-if="pages>1 && totals.actual_cost" class="comet-pages">
          <button type="button" aria-label="上一页渠道" :disabled="page===0" @click="browse(-1)"><Ic name="chevronRight" :size="16"/></button>
          <span>{{page+1}} / {{pages}}</span>
          <button type="button" aria-label="下一页渠道" :disabled="page+1===pages" @click="browse(1)"><Ic name="chevronRight" :size="16"/></button>
        </div>
        <small v-else-if="totals.actual_cost" class="comet-count">{{rows.length}} 个渠道</small>
      </template>
      <div class="comet-layout" v-if="totals.actual_cost">
        <div class="comet-body">
          <div class="comet-dial" tabindex="0" role="slider" aria-label="渠道消耗旋钮" aria-valuemin="0" :aria-valuemax="rows.length"
            :aria-valuenow="selected" :aria-valuetext="selected?rows[selected-1].name+' '+amount(rows[selected-1].actual_cost):'合计 '+amount(totals.actual_cost)" title="拖动或按方向键切换渠道，点击中心查看合计"
            @pointerdown="grab" @pointermove="turn" @pointerup="release" @pointercancel="cancel" @pointerleave="hover=0"
            @keydown.left.prevent="stepBy(-1)" @keydown.down.prevent="stepBy(-1)" @keydown.right.prevent="stepBy(1)"
            @keydown.up.prevent="stepBy(1)" @keydown.home.prevent="page=0;select(0)" @keydown.end.prevent="select(rows.length)" @keydown.esc="select(0)">
            <svg viewBox="-140 -140 280 280" aria-hidden="true">
              <g v-for="p in visible" :key="p.rank" :data-orbit="p.rank" class="comet-orbit"
                :class="{'is-current':active===p,'is-dim':active && active!==p}" :style="{color:p.color}">
                <circle :r="p.r" class="comet-track" fill="none"/>
                <circle v-if="p.share>0" :r="p.r" fill="none" stroke="currentColor" :stroke-width="active===p?10:8"
                  transform="rotate(-90)" pathLength="100" :stroke-dasharray="p.share*100+' 100'"/>
                <circle :r="p.r" stroke="transparent" stroke-width="13" fill="none"/>
              </g>
            </svg>
            <div class="comet-core">
              <small>{{label}}</small>
              <strong :class="{long:display.length>8}">{{display}}</strong>
              <span v-if="active">{{active.percent}}</span>
              <span v-else>{{rows.length}} 个渠道</span>
            </div>
          </div>
          <div class="comet-ranking" role="group" aria-label="渠道计量费用排行">
            <button v-for="p in visible" type="button" :key="p.rank" :style="{'--comet':p.color}"
              :class="{'is-current':active===p}" :aria-pressed="selected===p.rank" :title="p.name+' · '+priceText(p.actual_cost)+' · '+nf(p.requests)+' 次 · '+nf(p.tokens)+' Token'"
              @pointerenter="e=>{if(e.pointerType==='mouse')hover=p.rank}" @pointerleave="hover=0" @click="toggle(p.rank)">
              <i>{{p.rank}}</i>
              <b>{{p.name}}</b><strong>{{p.percent}}</strong>
              <span class="comet-meter"><span :style="{width:p.share*100+'%'}"></span></span>
              <small>{{compact(p.actual_cost)}}</small>
            </button>
            <small v-if="visible.every(p=>!p.share)" class="comet-count">本页渠道均无计量费用</small>
          </div>
        </div>
        <div class="comet-detail">
          <div class="comet-detail-name">
            <button v-if="active" type="button" @click="select(0)" aria-label="返回计量费用合计"><Ic name="xCircle" :size="16"/></button>
            <Ic v-else name="network" :size="16"/><b :title="label">{{active?label:rows.length===20?'计量费用前 20 名':'全部渠道'}}</b>
          </div>
          <span :title="nf(detail.requests)+' 次请求'"><b>{{kf(detail.requests)}}</b> 次请求</span>
          <span :title="nf(detail.tokens)+' Token'"><b>{{kf(detail.tokens)}}</b> Token</span>
          <a class="console-text-link" :href="adminLink('logs',{channel:active?.key,hours:168})" :aria-label="'查看'+label+'调用记录'">调用记录</a>
        </div>
      </div>
      <n-empty v-else description="近 7 天没有计量费用" size="small" class="comet-empty"/>
    </n-card>`
  };

  const DailyTrend = {
    props:["series","days"],
    emits:["update:days"],
    components:{Ic:P.Ic},
    setup(props) {
      const metrics=[
        {key:"requests",label:"请求",unit:"次"},
        {key:"tokens",label:"Token",unit:"Token"},
        {key:"cost",label:"计量费用",unit:""},
        {key:"users",label:"活跃用户",unit:"人"}
      ];
      const metric=ref(metrics[0]),index=ref(0),playing=ref(false);
      const n=computed(()=>props.series.length);
      const format=(value,short=false)=>metric.value.key==="cost"?"$"+(short && value>=10000?kf(value):fmt(value)):short?kf(value):nf(value);
      const chart=computed(()=>{
        const values=props.series.map(r=>r[metric.value.key]);
        const peak=Math.max(0,...values),peakDay=values.indexOf(peak);
        const sum=values.reduce((a,b)=>a+b,0);
        const days=props.series.map((row,i)=>({
          date:row.date,label:row.label,v:values[i],height:peak?values[i]/peak*100:0,x:(i+.5)*100/n.value
        }));
        const ticks=n.value<=5 ? days : Array.from({length:5},(_,i)=>days[Math.round(i*(n.value-1)/4)]);
        return {days,peak,peakDay,sum,ticks};
      });
      const selected=computed(()=>chart.value.days[index.value]);
      let timer;
      const stop=()=>{clearInterval(timer);playing.value=false;};
      const seek=i=>{stop();index.value=Math.max(0,Math.min(i,n.value-1));};
      const play=()=>{
        if(playing.value)return stop();
        if(index.value>=n.value-1)index.value=0;
        playing.value=true;
        timer=setInterval(()=>{
          index.value++;
          if(index.value>=n.value-1)stop();
        },Math.max(150,Math.min(820,10600/n.value)));
      };
      const inspect=e=>{
        if(e.type==="pointermove" && (playing.value || (e.pointerType!=="mouse" && !e.buttons)))return;
        const {left,width}=e.currentTarget.getBoundingClientRect();
        seek(Math.floor((e.clientX-left)/width*n.value));
      };
      watch(()=>props.series,()=>seek(n.value-1),{immediate:true,flush:"sync"});
      Vue.onUnmounted(stop);
      return {metrics,metric,chart,selected,index,playing,n,format,play,seek,inspect};
    },
    template:`
    <n-card size="small" :title="'近 '+days+' 天趋势'" class="daily-trend">
      <template #header-extra>
        <n-radio-group :value="days" @update:value="v=>$emit('update:days',v)" size="small" aria-label="趋势时间范围">
          <n-radio-button v-for="d in [7,14,30,90]" :value="d" :key="d">{{d}} 天</n-radio-button>
        </n-radio-group>
      </template>
      <div class="daily-meter">
        <RubberSegment class="meter-metrics" label="趋势指标">
          <button type="button" v-for="m in metrics" :key="m.key" :aria-pressed="metric.key===m.key" @click="metric=m">{{m.label}}</button>
        </RubberSegment>
        <template v-if="selected">
          <div class="meter-summary">
            <div><span>{{metric.key==='users'?'累计活跃人次':metric.label+'合计'}}</span><strong>{{format(chart.sum)}}</strong></div>
            <button type="button" v-if="chart.peak" @click="seek(chart.peakDay)" title="定位峰值日期">
              <span>峰值 {{chart.days[chart.peakDay].label}}</span><b>{{format(chart.peak,true)}}</b>
            </button>
          </div>
          <div class="meter-stage">
            <div class="meter-grid" role="slider" aria-label="按北京时间逐日查看趋势" tabindex="0"
              aria-valuemin="1" :aria-valuemax="n" :aria-valuenow="index+1" :aria-valuetext="selected.date+' '+format(selected.v)+' '+metric.unit"
              @pointermove="inspect" @pointerdown="inspect" @keydown.left.prevent="seek(index-1)" @keydown.right.prevent="seek(index+1)"
              @keydown.home.prevent="seek(0)" @keydown.end.prevent="seek(n-1)" @keydown.space.prevent="play">
              <div class="meter-guide" :style="{left:selected.x+'%',width:100/n+'%'}"></div>
              <div class="meter-bar" v-for="(d,i) in chart.days" :key="d.date" :class="{'is-current':index===i,'is-ahead':playing && i>index}">
                <i :style="{height:d.height+'%'}"></i>
              </div>
              <span v-if="!chart.peak" class="meter-empty">此时段{{metric.label}}为 0</span>
            </div>
            <div class="meter-dates"><span v-for="t in chart.ticks" :key="t.date" :style="{left:t.x+'%'}">{{t.label}}</span></div>
          </div>
          <div class="meter-transport">
            <button type="button" class="meter-play" :disabled="n<2" :aria-label="playing?'暂停播放':'逐日播放'" @click="play">
              <Ic :name="playing?'pause':'play'" :size="16"/>
            </button>
            <button type="button" :disabled="!index" aria-label="前一天" @click="seek(index-1)"><Ic name="chevronRight" :size="16"/></button>
            <time>{{selected.date}}</time>
            <button type="button" :disabled="index+1>=n" aria-label="后一天" @click="seek(index+1)"><Ic name="chevronRight" :size="16"/></button>
            <strong>{{format(selected.v)}} <small>{{metric.unit}}</small></strong>
          </div>
        </template>
        <n-empty v-else description="暂无趋势记录"/>
      </div>
    </n-card>`
  };

  const BalanceFlow = {
    props:["month"],
    components:{Ic:P.Ic},
    setup(props) {
      const picked=ref("recharge"),preview=ref(null);
      const rows=computed(()=>{
        const m=props.month,orders=m.orders||{};
        const got=[];
        if(orders.received_cny!=null)got.push("¥"+fmt(orders.received_cny));
        if(orders.received_mao!=null)got.push(nf(orders.received_mao)+" 毛");
        const receipt="已完成 "+nf(orders.count)+" 笔订单"+(got.length?"，实收 "+got.join(" / "):"")+
          "。另有线下充值 "+nf(m.ledger?.offline_recharge?.count||0)+" 笔。";
        return [
          {id:"recharge",name:"充值到账",amount:m.recharge,info:receipt,y:16,path:"M28 16 C40 16 34 43 48 43"},
          {id:"redeem",name:"兑换码入账",amount:m.redeem,info:"包括自售和赠送的兑换码。",y:50,path:"M28 50 H48"},
          {id:"promo",name:"营销赠出",amount:m.giveaway,info:"签到、注册赠额、返佣、管理员赠送和历史手工加额。",y:84,path:"M28 84 C40 84 34 57 48 57"},
          {id:"usage",name:"消费扣款",amount:m.consumed,info:"调用时实际从用户余额中扣除的金额。",out:true,y:30,path:"M52 45 C65 45 60 30 72 30"},
          {id:"plan",name:"套餐售出",amount:m.plans,info:"用户用余额购买时长卡的金额。",out:true,y:70,path:"M52 55 C65 55 60 70 72 70"}
        ];
      });
      const current=computed(()=>rows.value.find(r=>r.id===(preview.value || picked.value)));
      const inspect=id=>{picked.value=id;preview.value=null;};
      const money=v=>v==null?"—":"$"+fmt(v);
      return {rows,current,picked,preview,inspect,money};
    },
    template:`
    <n-card size="small" title="资金流向 · 近 30 天" class="balance-flow">
      <section class="flow-map" aria-label="用户余额变动">
        <div class="flow-labels"><span>余额入账</span><span>余额支出</span></div>
        <div class="flow-routing">
          <svg class="flow-lines" viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
            <g v-for="r in rows" :key="r.id" :class="{'is-selected':current.id===r.id,'is-idle':!r.amount}"
              @pointerenter="preview=r.id" @pointerleave="preview=null" @click="inspect(r.id)">
              <path :d="r.path" class="flow-pipe"/>
              <path :d="r.path" stroke="transparent" stroke-width="18" fill="none"/>
            </g>
          </svg>
          <div class="flow-wallet">
            <Ic name="wallet" :size="18"/>
            <b>用户余额</b>
          </div>
          <button v-for="r in rows" type="button" :key="r.id" :style="{top:r.y+'%'}"
            :class="{'is-out':r.out,'is-idle':!r.amount,'is-reverse':r.amount<0,'is-current':current.id===r.id}" :aria-pressed="picked===r.id"
            @pointerenter="e=>{if(e.pointerType==='mouse')preview=r.id}" @pointerleave="preview=null"
            @focus="preview=r.id" @blur="preview=null" @click="inspect(r.id)">
            <span>{{r.name}}</span><strong>{{money(r.amount)}}</strong>
          </button>
        </div>
        <div class="flow-caption" aria-live="polite">
          <div><b>{{current.name}}</b><strong>{{money(current.amount)}}</strong>
          </div>
          <span>{{current.info}}</span>
        </div>
      </section>
    </n-card>`
  };

  const Stats = {
    components: { Load, DailyTrend, BalanceFlow, ChannelSpend, Ic: P.Ic, OverviewMetrics: P.OverviewMetrics, ModelCachePanel: P.ModelCachePanel },
    setup() {
      const d = ref({});
      const days = ref(14);
      const cachePanel = ref(null);
      const poolChannels = ref([]);
      const poolError = ref("");
      const updatedAt = ref(null);
      // Changing the trend period also works while the initial inventory is
      // in flight. Only explicit dashboard refreshes request it again.
      let resources;
      const trend=()=>Promise.all([api("GET","/admin/stats?days="+days.value), resources]);
      const s = useFetch(() => {
        resources = api("GET","/admin/channels?view=stock").catch(e=>({error:e.message}));
        return trend();
      },([stats,channels])=>{
        // Use the same exact ID for the label, Vue row key and log link.
        if (stats.latest_call_detail) P.restoreRecordIds(stats.latest_call_detail, ["user_id"]);
        for (const row of stats.top_users || []) {
          P.restoreRecordIds(row, ["user_id"]);
          row.key = row.user_id ?? row.key;
        }
        d.value=stats;
        updatedAt.value=Date.now()/1000;
        poolChannels.value=channels.channels || [];
        poolError.value=channels.error || "";
      });
      watch(days, () => s.reloadWith(trend));
      const w = (k) => (d.value.windows || {})[k] || {};
      const u = (k) => w(k).usage || {};
      const users = computed(() => d.value.users || {});
      const bal = computed(() => d.value.balances || {});
      const pool = computed(() => poolChannels.value.reduce((out, channel) => {
        out.active += availableCount(channel);
        out.total += Number((channel.pool || {}).total || 0);
        out.online += channel.disabled ? 0 : 1;
        return out;
      }, { active: 0, total: 0, online: 0 }));

      const cards = computed(() => {
        const t = u("today"), wk = u("week"), all = d.value.total_usage || {};
        const cache = P.cacheSummary(all);
        const detail = "输入 " + nf(all.input_tokens) + " · 输出 " + nf(all.output_tokens) + " · " + cache.note;
        const failure = row => row.requests ? fmt((row.failed || 0) / row.requests * 100,1)+"%" : "—";
        const cash = key => "$" + fmt(w("today")[key]);
        const orders = w("week").orders || {};
        return [
          { label:"今日请求", icon:"pulse", value:nf(t.requests), href:adminLink("logs"), animate:true,
            sub:"近 7 天 " + nf(wk.requests) + " 次" },
          { label:"今日活跃用户", icon:"user", value:nf(users.value.active_today), href:adminLink("users"), animate:true,
            sub:"今日新增 " + nf(users.value.new_today) + " · 总计 " + nf(users.value.total),
            hint:"近 7 天发起调用的用户 " + nf(users.value.active_week) + " 人，近 30 天新增 " + nf(users.value.new_month) + " 人。" },
          { label:"今日充值", icon:"wallet", tone:"funds", value:cash("recharge"), href:adminLink("trade"),
            sub:"订单 "+nf(w("today").orders?.count||0)+" 笔 · 线下 "+nf(w("today").ledger?.offline_recharge?.count||0)+" 笔",
            hint:"近 7 天到账 $"+fmt(w("week").recharge)+"，系统订单实收 " + (orders.received_cny==null?"—":"¥"+fmt(orders.received_cny)) +
              (orders.received_mao==null?"":" / "+nf(orders.received_mao)+" 毛") },
          { label:"今日余额实扣", icon:"dollar", value:cash("consumed"), tone:"money",
            sub:"近 7 天 $" + fmt(w("week").consumed), hint:"按余额流水中的调用扣款统计，不含套餐内用量。" },
          { label:"累计 Token", icon:"layers", tone:"token", value:kf(all.tokens), title:nf(all.tokens), animate:true,
            sub:"累计缓存率 " + cache.rate, hint:detail + "。缓存率按可计缓存读写占总输入的比例计算。" },
          { label:"用户余额合计", icon:"coins", value:"$"+fmt(bal.value.owed),
            sub:bal.value.debt_users>0?nf(bal.value.debt_users)+" 个账户欠费 "+window.BitPortalPages.usdDetail(bal.value.debt):
              "透支 $" + fmt(Math.abs(bal.value.overdrawn||0)),
            hint:"余额合计只统计正余额。欠费按扣除赠款及冻结后的现金缺口计算，不含未结算的预占。"},
          { label:"今日失败率", icon:"alert", tone:t.failed?"danger":"money", value:failure(t),
            sub:nf(t.failed||0) + " 次异常 · 近 7 天 " + failure(wk), href:adminLink("logs",{end_reason:"failed"}) },
          { label:"今日平均响应", icon:"clock", value:t.avg_ms != null && t.requests ? fmt(t.avg_ms / 1000,2)+" s" : "—",
            sub:"平均首字 " + (t.frt_ms==null?"—":fmt(t.frt_ms/1000,2)+" s"),
            hint:"近 7 天平均响应 " + (wk.avg_ms==null || !wk.requests?"—":fmt(wk.avg_ms/1000,2)+" s"),
            href:adminLink("logs",{latency:"slow_ms",hours:24}) },
        ];
      });

      const last=computed(()=>d.value.latest_call_detail);
      const lastLink=computed(()=>adminLink("logs",last.value?{
        user_id:last.value.user_id,...(last.value.request_id?{request_id:last.value.request_id}:{})
      }:{}));

      const aggCols = (label) => [
        { title: label, key: "key", minWidth: 200, render: (r) =>
            r.key ? h("a",{class:"console-text-link",title:"查看近 7 天调用",href:adminLink("logs",{
              [label==="模型"?"model":"channel"]:r.key,hours:168,
            })},label==="模型"?[modelChip(r.key)]:r.key) : muted("—") },
        { title: "请求", key: "requests", align: "right", width: 84,
          render: (r) => h("span", { style: MONO }, nf(r.requests)) },
        { title: "Tokens", key: "tokens", align: "right", width: 110,
          render: (r) => h("span", { style: MONO }, kf(r.tokens)) },
        { title: "计量费用", key: "actual_cost", align: "right", width: 112,
          render: (r) => h("span", { style: Object.assign({ color: C.cost,
            fontWeight: 600 }, MONO) }, "$" + fmt(r.actual_cost)) },
        { title: "原价", key: "cost", align: "right", width: 96,
          render: (r) => h("span", { style: MONO }, "$" + fmt(r.cost)) },
      ];
      const userCols = [
        { title: "用户", key: "email", minWidth: 220, render: (r) => stack(
            h("a", { class:"console-text-link",title:"查看近 7 天调用",href:adminLink("logs",{user_id:r.key,hours:168}) },
              r.key<0 ? recordSubject(r.key) : r.email || ("#" + r.key)),
            "#" + r.key + (r.display_name ? " · " + r.display_name : "") +
              (r.status && r.status !== "active" ? " · 已禁用" : "")) },
      ].concat(aggCols("").slice(1));

      return Object.assign({ d, days, cards, cachePanel, refreshDashboard:()=>{s.reload();cachePanel.value?.load();}, poolChannels, poolError, pool, updatedAt, availableCount,
        month:computed(()=>w("month")),rankTab:ref("users"),aggCols,userCols,nf,adminLink,MONO,absTime,usageAmount:P.usageAmount,last,lastLink,recordSubject },s);
    },
    template: `
<Load :loading="loading" :error="error" :on-retry="reload">
<div class="workspace-dash console-page-stack admin-dashboard">
<header class="dash-heading">
  <div><p>全站数据 · {{absTime(updatedAt)}} 更新</p></div>
  <div class="dash-actions">
    <a class="dash-link" href="#/admin?tab=resources">服务器资源</a>
    <a class="dash-link" href="#/admin?tab=settings">系统设置</a>
    <n-button :loading="loading" @click="refreshDashboard"><template #icon><Ic name="refresh" :size="16"/></template>刷新数据</n-button>
  </div>
</header>
<OverviewMetrics :items="cards" label="全站经营与调用"/>
<nav class="dashboard-tasks" aria-label="管理快捷入口">
  <a class="desk-recent" :href="lastLink" :title="last?.request_id || '查看调用记录'">
    <Ic name="history" :size="18"/>
    <div><b>最近调用 <time v-if="last" :title="absTime(last.created_at)">{{absTime(last.created_at).slice(5)}}</time></b>
      <span v-if="last">{{last.user_id>0 || last.user_id<0 ? recordSubject(last.user_id) : '未记录用户'}} · {{last.model || '未记录模型'}} · {{last.actual_cost==null?'费用未记录':usageAmount(last.actual_cost)}}</span>
      <span v-else>暂无调用记录</span>
    </div>
  </a>
  <a class="desk-radar" href="#/admin?tab=monitor">
    <Ic name="pulse" :size="18"/>
    <div><b>模型检测</b><span>查看检测配置</span></div>
  </a>
</nav>
<div class="console-workspace-grid admin-trend-pair">
    <DailyTrend :series="d.series || []" v-model:days="days"/>
    <n-card size="small" title="渠道资源池">
      <template #header-extra><a class="console-text-link" href="#/admin?tab=pool&section=channels">号池管理</a></template>
      <n-alert v-if="poolError" type="warning" :show-icon="false">渠道资源读取失败：{{ poolError }}。可刷新重试。</n-alert>
      <template v-else>

        <MetricSection label="渠道资源" :items="[
          {label:'可用账号 / 总数',icon:'users',value:nf(pool.active)+' / '+nf(pool.total),hint:'包含已下线渠道的号池。渠道与账号状态分别统计。'},
          {label:'上线渠道 / 总数',icon:'network',value:pool.online+' / '+poolChannels.length}
        ]"/>
        <div class="admin-pool-list">
          <a v-for="channel in poolChannels.slice(0, 6)" :key="channel.name" class="admin-pool-row" :href="adminLink('pool',{section:'channels',channel:channel.name})">
            <div><strong>{{ channel.name }}</strong><small>{{ channel.disabled ? '已下线' : '已上线' }} · {{ channel.model_count ?? channel.models?.length ?? 0 }} 个模型</small></div>
            <span :style="MONO">{{ nf(availableCount(channel)) }} / {{ nf((channel.pool || {}).total || 0) }}</span>
          </a>
        </div>
        <n-empty v-if="!poolChannels.length" description="尚未配置渠道" size="small"/>

      </template>
    </n-card>
</div>

<div class="console-workspace-grid admin-flow-pair">
    <BalanceFlow :month="month"/>
    <ChannelSpend :items="d.by_channel || []"/>
</div>

    <ModelCachePanel ref="cachePanel" scope="site" default-range="week"/>
    <n-card class="console-table-card" size="small" title="消耗排行 · 近 7 天">
      <RubberSegment label="消耗排行" v-model:value="rankTab" :options="[
        {key:'users',label:'用户'},{key:'models',label:'模型'},{key:'channels',label:'渠道'}]"/>
      <n-data-table :key="rankTab" :columns="rankTab==='users'?userCols:aggCols(rankTab==='models'?'模型':'渠道')"
        :data="(rankTab==='users'?d.top_users:rankTab==='models'?d.by_model:d.by_channel)||[]"
        size="small" :bordered="false" :scroll-x="640" :row-key="(r) => r.key"/>
    </n-card>
</div>
</Load>`,
  };

  /* ---------------- tab 渠道:代码渠道 + 数据渠道 ---------------- */

  /* 后端收结构化值也收文本;表单里用文本(多行 / a=b),回填时把对象拍平成文本。 */
  const kvText = (obj) => Object.keys(obj || {}).map((k) => k + "=" + obj[k]).join("\n");
  const blankChannel = () => ({ type: "openai", video_specs:"", name: "", base_url: "", chat_path: "/chat/completions",
    models: "", model_map: "", headers: "", param_override: "", timeout: 0, key_concurrency: 0, notes: "", group_ids: [] });

  const nativeChats = [
    {value:"anthropic-messages", label:"Anthropic Messages", base_url:"https://api.anthropic.com/v1"},
    {value:"gemini", label:"Gemini", base_url:"https://generativelanguage.googleapis.com/v1beta"},
  ];
  const nativeChatFor = type => nativeChats.find(o=>o.value===type);
  const channelAddress = (value, type) => {
    let url = value.trim().replace(/\/+$/, "");
    if (/^[\w.-]+\.[\w-]+(?::\d+)?(?:\/|$)/.test(url)) url = "https://" + url;
    const path = type==="anthropic-messages" && url.endsWith("/messages") ? "/messages" :
      url.match(/\/(?:models|responses|chat\/completions|images\/generations|videos\/generations|audio\/speech)$/)?.[0] || "";
    return { url, base: url.slice(0, url.length - path.length), path };
  };
  const channelUrl = value => {
    try { return new URL(value); } catch { return null; }
  };
  function suggestChannelName(base, reserved, models) {
    const host = channelUrl(base)?.hostname;
    if (!host) return "";
    const label = host==="generativelanguage.googleapis.com" ? "gemini" :
      host.replace(/^(?:api|www|gateway)\./, "").split(".")[0].replace(/[^a-z0-9_-]/g, "");
    const stem = /^[a-z0-9][a-z0-9_-]+$/.test(label) ? label.slice(0,32) : "upstream";
    let name = stem;
    for (let n = 2; reserved.has(name) || models.has(name); n++) {
      const suffix = "-" + n;
      name = stem.slice(0, 32 - suffix.length) + suffix;
    }
    return name;
  }

  const groupOptions = groups => groups.map(g => ({ value:g.id, disabled:g.status==="disabled",
    label:g.name + (g.key_access==="exclusive"?" · 专属":g.key_access==="public"?" · 公开":"") + (g.status==="disabled"?" · 停用":"") }));
  const modelPairs = (models, mapping={}) => models.map(model => ({
    model, upstream:Object.hasOwn(mapping,model) ? mapping[model] : model
  }));
  const toRoutes = pairs => Object.fromEntries(pairs.map(p=>[p.model,p.upstream]));
  const mappingChanges = pairs => {
    const pricing_links=pairs.filter(p=>p.pricing).map(p=>({model:p.model,...p.pricing}));
    const restore=pairs.filter(p=>p.restoreRevision).map(p=>[p.model,p.restoreRevision]);
    return restore.length ? {pricing_links,restore_models:Object.fromEntries(restore)} : {pricing_links};
  };
  const routeProblem = pairs => {
    const seen = new Set();
    for (const {model,upstream} of pairs) {
      if (!model || !upstream) return "请补全或移除空白映射";
      if ([model,upstream].some(s=>/[\s*,]/.test(s) || [...s].length>256)) return "模型 ID 不能包含空格、星号或逗号，最多 256 个字符";
      if (seen.has(model.toLowerCase())) return "对外模型重复 · "+model;
      seen.add(model.toLowerCase());
    }
    return pairs.length>1000 ? "每次最多选择 1000 个模型" : "";
  };
  // The channel maps public IDs to upstream IDs. Price sources belong to public IDs.
  const ModelBindings = {
    components:{ Pricing },
    props:["value","available","groups","groupIds","loading","error","disabled","canFetch"],
    emits:["update:value","fetch","pending"],
    setup(props,{emit}) {
      const options=ref([]), group=ref(null), preview=ref(null), priceError=ref(""), page=ref(1);
      const version=ref(""), editor=ref(null);
      const typed=ref(""), manual=ref(false), search=ref("");
      watch(typed,value=>emit("pending",!!value?.trim()),{flush:"sync"});
      Vue.onBeforeUnmount(()=>emit("pending",false));
      const upstream = computed(()=>[...new Set([...props.available,...props.value.map(p=>p.upstream).filter(Boolean)])]);
      const choices = computed(()=>upstream.value.map(value=>({value,label:value})));
      const selected = computed(()=>[...new Set(props.value.map(p=>p.upstream).filter(Boolean))]);
      const targets = computed(()=>new Map(options.value.map(o=>[o.id,o])));
      const known = computed(()=>new Map(options.value.filter(o=>o.known).map(o=>[o.id.toLowerCase(),o])));
      const deleted=ref(null);
      const publicOpts = computed(()=>options.value.filter(o=>o.price && (o.known || deleted.value?.has(o.id))).map(o=>({
        value:o.id,label:o.id
      })));
      const suggestions=(list,id)=>!id || list.some(o=>o.value===id) ? list : list.filter(o=>o.value.toLowerCase().includes(id.toLowerCase()));
      const pricingOpts = computed(()=>options.value.filter(o=>o.price).map(o=>({
        value:o.id,label:o.id,price:o.price
      })));
      const priceLabel = o => o.price ? h("span",[o.label,h("span",{class:"route-option-rate"},
        " · "+rateText(o.price,group.value?.rate_multiplier))]) : o.label;
      const ownPrice = o => o?.pricing_model ? o.own_price : o?.price;
      const ownLabel = price => price?.official_model ? "跟随官方价 · "+price.official_model : "使用自身定价";
      const priceOptions = r => [
        {value:-1,label:"＋ 设置新价格或应用官方价"},
        {value:"",label:ownLabel(ownPrice(targets.value.get(r.model)))},
        ...pricingOpts.value.filter(o=>o.value!==r.model)
      ];
      const linked = r => r.pricing ? r.pricing.pricing_model : targets.value.get(r.model)?.pricing_model;
      const quote = r => {
        const o=targets.value.get(r.model), other=linked(r);
        if (other) return targets.value.get(other)?.price;
        return ownPrice(o);
      };
      const groupOpts=computed(()=>groupOptions(props.groups.filter(g=>!props.groupIds?.length || props.groupIds.includes(g.id))));
      watch(()=>props.groupIds?.join(","),()=>{
        preview.value=props.groupIds?.[0] || props.groups.find(g=>g.is_default)?.id || null;
      },{immediate:true});
      let seq=0,timer;
      const refresh = async token => {
        try {
          const result=await api("POST","/admin/models/options",{group_id:preview.value,models:props.value.map(p=>p.model).filter(Boolean).slice(0,1000)});
          if (token!==seq) return;
          if(result.group)P.restoreRecordIds(result.group,["id"]);
          options.value=result.options; group.value=result.group; version.value=result.version; priceError.value="";
          // Pin deletion revisions at editor open. A later price refresh cannot
          // authorize a model deletion that occurred while the form was open.
          if (!deleted.value) {
            deleted.value=new Map(Object.entries(result.deleted || {}));
            if(props.value.some(p=>p.added && deleted.value.has(p.model))) publish(props.value);
          }
        } catch(e) {if(token===seq)priceError.value=e.message;}
      };
      watch([preview,()=>JSON.stringify(props.value.map(p=>p.model))],([gid],prior)=>{
        const token=++seq;
        if(gid!==prior?.[0]) { options.value=[]; group.value=null; version.value=""; }
        clearTimeout(timer);
        timer=setTimeout(()=>refresh(token),prior?180:0);
      },{immediate:true});
      Vue.onUnmounted(()=>{++seq;clearTimeout(timer);});
      const match = id => known.value.get(id.toLowerCase());
      const suggestion = p => p.model===p.upstream && p.upstream.includes("/") &&
        !targets.value.get(p.model)?.price && match(p.upstream.split("/").pop())?.published ?
        match(p.upstream.split("/").pop()).id : "";
      const publish = list => {
        page.value=Math.min(page.value,Math.ceil(list.length/10)||1);
        emit("update:value",list.map(p=>p.added?{...p,restoreRevision:deleted.value?.get(p.model)}:p));
      };
      const add = list => {
        const incoming=[...new Set(list)].filter(id=>!selected.value.includes(id));
        const next=[...props.value,...incoming.map(upstream=>({upstream,model:match(upstream)?.id||upstream,added:true}))];
        publish(next);
        if(incoming.length)page.value=Math.floor(props.value.length/10)+1;
      };
      const pick = ids => {
        const keep=new Set(ids);
        if(ids.some(id=>!selected.value.includes(id))) add(ids);
        else publish(props.value.filter(p=>!p.upstream||keep.has(p.upstream)));
      };
      const change = (p,fields) => {
        if (fields.model!==undefined && fields.model!==p.model) Object.assign(fields,{pricing:undefined,added:true});
        publish(props.value.map(v=>v===p?{...v,...fields}:v));
      };
      const setPrice = (r,id) => {
        if (id===-1) {
          editor.value={model:r.model,upstream:r.upstream,group_id:0,mapping:true};
          return;
        }
        const source=id||null;
        const prior=targets.value.get(r.model)?.pricing_model||null;
        change(r,{pricing:prior===source ? undefined : {pricing_model:source,version:version.value,group_id:group.value.id}});
      };
      const priceSaved = async saved => {
        const model=editor.value.model;
        editor.value=null;
        await refresh(++seq);
        if (!props.value.some(r=>r.pricing)) return;
        publish(props.value.map(r=>{
          if (!r.pricing) return r;
          if (r.model===model) return {...r,pricing:undefined};
          if (r.pricing.version!==saved.previous || version.value!==saved.version) return r;
          return {...r,pricing:{...r.pricing,version:saved.version}};
        }));
      };
      // Keep an explicit public ID even if it temporarily matches a prefix typed in the upstream field.
      const setUpstream=(p,id)=>change(p,p.model && !p.implicit ? {upstream:id} :
        {upstream:id,model:match(id)?.id||id,implicit:true});
      const addRow=()=>{publish([...props.value,{model:"",upstream:""}]);page.value=Math.floor(props.value.length/10)+1;};
      const enter=()=>{
        const entries=typed.value.split(/[\n,，]/).map(s=>s.trim()).filter(Boolean);
        if(!entries.length)return;
        const next=entries.map(v=>{const i=v.indexOf("=");
          return i<0 ? {model:match(v)?.id||v,upstream:v} : {model:v.slice(0,i).trim(),upstream:v.slice(i+1).trim()};});
        const first=props.value.length;
        publish([...props.value,...next.map(p=>({...p,added:true}))]);
        page.value=Math.floor(first/10)+1; typed.value="";manual.value=false;
      };
      const missing = computed(()=>props.value.filter(p=>p.model && targets.value.has(p.model) && !quote(p)));
      const matches = computed(()=>{
        const term=(search.value||"").trim().toLowerCase(), used=new Set(selected.value);
        return [...new Set(props.available)].filter(id=>!used.has(id) && id.toLowerCase().includes(term));
      });
      const problem = computed(()=>routeProblem(props.value));
      const visible = computed(()=>props.value.slice((page.value-1)*10,page.value*10));
      watch(()=>props.value.length,n=>{if((page.value-1)*10>=n)page.value=1;});
      const source = p=>p?.official_model?"官方价 · "+p.official_model:
        ({group:group.value.name+" 分组价",global:"全局价",builtin:"内置价",litellm:"参考价"})[p?.source]||"定价";
      return {choices,selected,publicOpts,suggestions,known,groupOpts,preview,group,page,typed,manual,search,priceError,rateText,targets,visible,
        priceOptions,priceLabel,linked,quote,setPrice,editor,priceSaved,version,
        pick,add,change,setUpstream,addRow,enter,missing,matches,problem,suggestion,source,adminLink,
        remove:p=>publish(props.value.filter(row=>row!==p)),retry:()=>refresh(++seq)};
    },
    template: `
    <div class="route-picker">
      <div class="route-fetch">
        <n-select multiple filterable clearable tag max-tag-count="responsive" :value="selected" :options="choices" :disabled="disabled"
          aria-label="批量选择上游模型" placeholder="选择上游模型，或输入 ID 后回车" @search="v=>search=v" @update:value="pick"/>
        <n-button secondary type="primary" :disabled="disabled || !canFetch" :loading="loading" @click="$emit('fetch')">拉取模型</n-button>
      </div>
      <div class="route-tools">
        <small aria-live="polite">上游模型（可多选） · {{loading?'正在拉取…':'已选 '+selected.length+' 个 · '+value.length+' 项映射'}}</small>
        <button class="channel-action" type="button" :disabled="disabled || !matches.length" @click="add(matches)">{{ search?'添加匹配项':'添加全部' }}（{{matches.length}}）</button>
        <button class="channel-action" type="button" :disabled="disabled || !!typed.trim()" :aria-expanded="manual" @click="manual=!manual">{{manual?'收起输入':'手动输入'}}</button>
        <button class="channel-action" type="button" :disabled="disabled" @click="addRow">＋ 添加映射</button>
      </div>
      <p v-if="error" role="alert" class="channel-model-error">{{error}} · 可手动添加映射</p>
      <div v-if="manual" class="route-fetch">
        <n-input v-model:value="typed" type="textarea" :disabled="disabled" :autosize="{minRows:2,maxRows:6}" aria-label="手动输入模型" placeholder="每行填实际模型 ID，或填 请求模型 ID=实际模型 ID"/>
        <n-button secondary :disabled="!typed.trim() || disabled" @click="enter">添加</n-button>
      </div>
      <small v-if="typed.trim()" class="ae-warn" role="status">手动输入的模型尚未加入映射。请先点击「添加」或清空输入。</small>
      <div v-if="value.length" class="route-preview">
        <span>预览分组价</span>
        <n-select size="small" filterable :value="preview || group?.id" :options="groupOpts" aria-label="预览定价分组" @update:value="v=>preview=v"/>
        <small v-if="group">{{group.policy==='free'?'免费组也需有效定价':'倍率 ×'+group.rate_multiplier}} · 其他组单独匹配</small>
        <button type="button" class="channel-action" :disabled="disabled" @click="retry">刷新价格</button>
      </div>
      <p v-if="priceError" class="channel-model-error" role="alert">定价读取失败 · {{priceError}} <button type="button" class="channel-action" @click="retry">重试</button></p>
      <div v-if="value.length" class="route-entry route-head"><span>请求模型</span><span>实际模型</span><span>定价</span></div>
      <div v-for="(r,index) in visible" :key="(page-1)*10+index" class="route-entry">
        <div>
          <n-auto-complete :get-show="()=>true" blur-after-select :disabled="disabled" :value="r.model" :options="suggestions(publicOpts,r.model===r.upstream?'':r.model)" placeholder="选择或输入对外模型 ID"
            :input-props="{'aria-label':'请求模型 '+((page-1)*10+index+1),spellcheck:false}" @update:value="model=>change(r,{model:(model||'').trim(),implicit:false})"/>
          <div class="route-price" v-if="targets.has(r.model)">
            <small v-if="r.restoreRevision">保存映射时重新添加</small>
            <small v-else-if="!targets.get(r.model).published" class="ae-warn">已下架</small>
            <small v-else-if="!targets.get(r.model).allowed" class="ae-warn">分组未授权</small>
            <button v-if="suggestion(r)" type="button" class="channel-action" @click="change(r,{model:suggestion(r),implicit:false})">使用 {{suggestion(r)}}</button>
          </div>
        </div>
        <span class="route-arrow" aria-hidden="true">→</span>
        <div><n-auto-complete :get-show="()=>true" blur-after-select :options="suggestions(choices,r.upstream)" :disabled="disabled" :value="r.upstream" placeholder="选择或输入上游 ID"
          :input-props="{'aria-label':'实际模型 '+((page-1)*10+index+1),spellcheck:false}" @update:value="id=>setUpstream(r,(id||'').trim())"/>
          <small v-if="available.length && r.upstream && !available.includes(r.upstream)" class="ae-warn">本次列表未返回</small>
        </div>
        <div>
          <n-select filterable :disabled="disabled || !r.model || !group || !!priceError || !targets.has(r.model)"
            :value="linked(r) || (quote(r) ? '' : null)" :options="priceOptions(r)" :render-label="priceLabel" placeholder="选择定价或设置新价格"
            :aria-label="'定价 '+((page-1)*10+index+1)" @update:value="id=>setPrice(r,id)"/>
          <div v-if="r.model && group && targets.has(r.model)" class="route-price">
            <small v-if="quote(r)" :title="quote(r).pattern">{{linked(r)?'跟随 '+linked(r)+' · ':''}}{{source(quote(r))}} · {{rateText(quote(r),group.rate_multiplier)}}</small>
            <template v-else>
              <small class="ae-warn">{{group.name}} 组缺价</small>
              <button type="button" class="channel-action" :disabled="disabled" @click="setPrice(r,-1)">设置新价格</button>
            </template>
            <small v-if="r.pricing && r.pricing.version!==version" class="ae-warn">定价已变化，请重新选择</small>
          </div>
        </div>
        <n-button text :disabled="disabled" :aria-label="'移除映射 '+((page-1)*10+index+1)" @click="remove(r)">移除</n-button>
      </div>
      <n-pagination v-if="value.length>10" size="small" v-model:page="page" :page-size="10" :item-count="value.length" :page-slot="5"/>
      <p v-if="problem" role="alert" class="channel-model-error">{{problem}}</p>
      <small v-else-if="missing.length" class="ae-warn">{{missing.length}} 项在 {{group?.name}} 组缺价，该组的 Key 暂时无法列出或调用这些模型。</small>
      <small v-if="value.length">保存时自动添加对外模型。所有渠道共用该模型的定价，分组价优先。</small>
    </div>
    <Pricing v-if="editor" :target="editor" @close="editor=null" @saved="priceSaved"/>`
  };

  function discovery(request, auto, reset) {
    const loading=ref(false), error=ref(""), available=ref([]), base=ref("");
    let seq=0,timer;
    function clear() {
      ++seq;clearTimeout(timer);loading.value=false;error.value="";available.value=[];base.value="";
    }
    const fetchModels=async()=>{
      clear();
      const token=seq; loading.value=true;
      try {
        const result=await request();
        if(token!==seq || !result)return;
        base.value=result.base_url||"";
        available.value=result.upstream_models || result.models || [];
        if(!available.value.length)error.value="上游未返回可用模型";
      } catch(e) {
        if(token===seq)error.value=e.message;
      } finally { if(token===seq)loading.value=false; }
    };
    watch(auto,ready=>{
      clear(); reset?.();
      if(ready)timer=setTimeout(fetchModels,550);
    },{immediate:true,flush:"sync"});
    Vue.onUnmounted(clear);
    return {available,base,loading,error,fetchModels,clear};
  }
  const importedIds = result => result.preview ? [] : [...new Set(result.account_ids || (result.items||[])
    .filter(i=>["imported","updated"].includes(i.action)).map(i=>i.account_id).filter(Boolean))];
  // A historical selection can hide part of the GPT policy from the
  // callable catalog. Edit the policy without widening that selection.
  const gptPolicyModels = account => {
    const settings=account.gpt_settings;
    if(settings?.model_whitelist?.length)return [...new Set(settings.model_whitelist)];
    return [...new Set([...account.models,...Object.keys(settings?.model_mapping||{})])];
  };
  const editedGptPolicy = (account, pairs) => {
    const before=new Set(gptPolicyModels(account)), policy=account.gpt_settings||{};
    const kept=Object.entries(policy.model_mapping||{}).filter(([name])=>!before.has(name));
    // Keep implicit names implicit. Adding an identity mapping for a dormant
    // whitelist entry would make it visible without an upstream manifest.
    const edits=pairs.filter(({model,upstream})=>model!==upstream || !before.has(model) ||
      Object.hasOwn(policy.model_mapping||{},model));
    const next={...policy,model_mapping:{...Object.fromEntries(kept),...toRoutes(edits)}};
    if(account.status==="unchecked" || before.size!==pairs.length || pairs.some(p=>!before.has(p.model)))
      next.model_whitelist=pairs.map(p=>p.model);
    return next;
  };
  const AccountSetup = {
    props:["ids"],emits:["close","saved"],components:{ModelBindings,AdminEditor},
    setup(props,{emit}) {
      const row=ref(null), opts=ref({groups:[],channels:[]}), pos=ref(0), pairs=ref([]), error=ref(""), groupIds=ref([]);
      const saving=ref(false), loading=ref(false), inherit=ref(false), activate=ref(false);
      const previous=ref(null),changed=ref(false);
      const pending=ref(false), originalModels=ref("");
      const draftModels=()=>JSON.stringify([inherit.value,pairs.value.map(({model,upstream,pricing})=>[model,upstream,pricing])]);
      const dirty=computed(()=>!!row.value && (pending.value || draftModels()!==originalModels.value ||
        JSON.stringify(groupIds.value)!==JSON.stringify(row.value.group_ids||[]) ||
        activate.value!==(row.value.status==="unchecked" && !row.value.paused)));
      P.useAdminDraftGuard(dirty);
      const discard=action=>{
        if(!saving.value && (!dirty.value || window.confirm("放弃当前账号尚未保存的模型与分组设置？")))action();
      };
      const reusable=computed(()=>previous.value?.length && previous.value.every(p=>fetcher.available.value.includes(p.upstream)));
      const path=()=>"/admin/pool/accounts/"+props.ids[pos.value];
      const ch=computed(()=>opts.value.channels.find(c=>c.name===row.value?.channel));
      const defaults=computed(()=>modelPairs(ch.value?.models||[],ch.value?.model_map));
      const choices=computed(()=>defaults.value.map(({model,upstream})=>({
        label:model===upstream?model:model+" → "+upstream,value:model
      })));
      const pickModels=ids=>{
        const selected=new Set(ids);
        pairs.value=defaults.value.filter(p=>selected.has(p.model));
        inherit.value=selected.size===defaults.value.length;
        changed.value=true;
      };
      const channelGroups=computed(()=>ch.value?.group_ids);
      const followsGroups=computed(()=>channelGroups.value?.length===groupIds.value.length &&
        groupIds.value.every(id=>channelGroups.value.includes(id)));
      const groups=computed(()=>groupOptions(opts.value.groups.filter(g=>!channelGroups.value || channelGroups.value.includes(g.id))));
      const fetcher=discovery(()=>api("POST",path()+"/models/detect",{preview:true},{timeout:32000}),()=>false);
      let seq=0;
      const read=async()=>{
        const token=++seq;
        fetcher.clear();row.value=null;error.value="";loading.value=true;pending.value=false;
        try {
          const [r,o]=await Promise.all([api("GET",path()),api("GET","/admin/pool/options")]);
          if(token!==seq)return;
          const a=r.account;
          if(a.channel_type!=="gpt" && a.can_map_models){
            const selected=o.channels.find(c=>c.name===a.channel);
            if(!selected || !a.model_version || selected.model_version!==a.model_version){
              error.value="渠道或模型已变化，请重新读取";
              return;
            }
          }
          row.value=a;opts.value=o;
          groupIds.value=[...(a.group_ids||[])];
          activate.value=a.status==="unchecked" && !a.paused;
          const gpt=a.channel_type==="gpt";
          inherit.value=!gpt && !a.model_routes;
          changed.value=false;
          pairs.value=gpt?modelPairs(gptPolicyModels(a),a.gpt_settings?.model_mapping):inherit.value?defaults.value:modelPairs(a.models,a.model_routes);
          if(gpt && a.status==="unchecked" && !a.gpt_settings?.model_whitelist?.length){
            pairs.value=[];inherit.value=false;changed.value=true;
          }
          originalModels.value=draftModels();
          if(gpt && a.can_map_models)void fetcher.fetchModels();
          if(!a.can_map_models)error.value="该渠道使用独立授权或共享凭据，请在对应渠道管理模型。";
        }catch(e){if(token===seq)error.value=e.message;}
        finally{if(token===seq)loading.value=false;}
      };
      const refreshGroups=async()=>{
        const a=row.value;
        if(!a || loading.value)return;
        loading.value=true;
        try{
          const [r,o]=await Promise.all([api("GET",path()),api("GET","/admin/pool/options")]);
          if(row.value!==a)return;
          if(JSON.stringify(channelGroups.value)!==JSON.stringify(o.channels.find(c=>c.name===a.channel)?.group_ids)){
            error.value="渠道分组已变化，请重新读取";
            return;
          }
          const current=r.account.group_ids;
          const keep=groupIds.value.filter(id=>current.includes(id) || !a.group_ids.includes(id));
          groupIds.value=[...keep,...current.filter(id=>!a.group_ids.includes(id) && !keep.includes(id))];
          a.group_ids=current;
          a.paused=r.account.paused;
          if(a.paused)activate.value=false;
          // Refresh group membership without silently accepting a newer model list.
          opts.value.groups=o.groups;error.value="";
          msg.success("已刷新分组和账号绑定");
        }catch(e){msg.error(e.message);}
        finally{if(row.value===a)loading.value=false;}
      };
      Vue.onMounted(read);Vue.onUnmounted(()=>{++seq;});
      const next=()=>{if(pos.value+1===props.ids.length)emit("close");else {++pos.value;void read();}};
      const groupsOnly = computed(()=>row.value?.channel_type!=="gpt" && !changed.value &&
        !(row.value?.status==="unchecked" && activate.value));
      const selectionProblem = computed(()=>groupsOnly.value ? "" :
        pairs.value.length ? routeProblem(pairs.value) : "请选择可用模型");
      const save=async()=>{
        if(saving.value||loading.value||fetcher.loading.value||pending.value||!row.value?.can_map_models)return;
        if(selectionProblem.value)return msg.warning(selectionProblem.value);
        const a=row.value,body={group_ids:groupIds.value,expected_group_ids:a.group_ids};
        if(a.channel_type==="gpt"){
          Object.assign(body,mappingChanges(pairs.value));
          if(changed.value)body.gpt_settings=editedGptPolicy(a,pairs.value);
        } else {
          body.expected_model_routes=a.model_routes;
          body.expected_model_version=a.model_version;
          if(changed.value)body.model_routes=inherit.value?null:toRoutes(pairs.value);
        }
        if(a.status==="unchecked" && activate.value) {
          body.status="active";
          body.expected_status=a.status;
          body.expected_paused=false;
        }
        saving.value=true; error.value="";
        try {
          await api("PATCH",path(),body);
          previous.value=pairs.value.map(({model,upstream})=>({model,upstream}));
          emit("saved",a.id);
          msg.success(groupsOnly.value?"已保存分组，模型选择保持不变":"已保存 "+pairs.value.length+" 项模型映射与分组");
          next();
        } catch(e){error.value=e.message;}
        finally{saving.value=false;}
      };
      return {row,pos,pairs,error,groupIds,groups,channelGroups,followsGroups,saving,loading,inherit,activate,defaults,choices,pickModels,
        pending,close:()=>discard(()=>emit("close")),skip:()=>discard(next),reloadAccount:()=>discard(read),
        ...{available:fetcher.available,detecting:fetcher.loading,detectError:fetcher.error,fetchModels:fetcher.fetchModels},
        opts,next,read,refreshGroups,save,adminLink,routeProblem,selectionProblem,previous,reusable,changed,update:v=>{
          if(v.length!==pairs.value.length || v.some((r,i)=>r.model!==pairs.value[i].model || r.upstream!==pairs.value[i].upstream)){
            inherit.value=false;
            changed.value=true;
          }
          pairs.value=v;
        }};
    },
    template:`<AdminEditor :show="true" :wide="row?.channel_type==='gpt'" :title="'模型与分组'+(ids.length>1?' · '+(pos+1)+' / '+ids.length:'')" :busy="saving"
      :action="ids.length>pos+1?'保存并继续':'保存设置'" :disabled="loading||detecting||pending||!row?.can_map_models||!!selectionProblem" @submit="save" @update:show="close">
      <n-spin v-if="loading" size="small"/>
      <p class="channel-model-error" role="alert" v-if="error">{{error}} <button class="channel-action" @click="reloadAccount">重新读取</button></p>
      <div v-if="row" class="channel-editor connect-form">
        <section class="connect-part"><h3>上游账号</h3><div>
          <strong>{{row.name || row.identity}} · {{row.channel}}</strong>
          <label>允许的用户分组<n-select multiple clearable filterable v-model:value="groupIds" :options="groups" :disabled="saving || channelGroups?.length===0" aria-label="允许的用户分组" placeholder="请选择分组，留空不对用户开放"/></label>
          <div v-if="channelGroups" class="channel-row">
            <small>{{!channelGroups.length?'渠道未开放用户分组。请先编辑渠道。':followsGroups?'跟随渠道全部分组':'保存渠道会覆盖此 Key 的单独分组。'}}</small>
            <button v-if="!followsGroups" class="channel-action" type="button" :disabled="saving" @click="groupIds=[...channelGroups]">跟随渠道分组</button>
          </div>
          <small v-else>仅所选分组可以使用此账号。<a class="console-text-link" :href="adminLink('groups',{account:row.id})" target="_blank" rel="noopener">新建分组并绑定 ↗</a>　<button type="button" class="channel-action" :disabled="loading || saving" @click="refreshGroups">刷新分组</button></small>
          <n-checkbox v-if="row.status==='unchecked' && !row.paused" v-model:checked="activate">保存后启用调度，未保存时保持待检</n-checkbox>
          <small v-if="row.paused">账号已暂停，保存设置会保留暂停状态。</small>
        </div></section>
        <section v-if="row.can_map_models && row.channel_type!=='gpt'" class="connect-part"><h3>可用模型</h3><div>
          <label>从渠道中选择
            <n-select multiple clearable filterable :max-tag-count="3" :value="pairs.map(p=>p.model)" :options="choices" :disabled="saving || !choices.length"
              :placeholder="choices.length?'选择此 Key 可以调用的模型':'请先编辑渠道，添加模型'" @update:value="pickModels"/>
          </label>
          <div class="channel-row">
            <small>{{inherit?'跟随渠道全部模型':'已选 '+pairs.length+' / '+defaults.length+' 个模型。保存渠道会覆盖此选择。'}}</small>
            <button v-if="!inherit && defaults.length" class="channel-action" type="button" :disabled="saving" @click="pairs=defaults;inherit=true;changed=true">跟随渠道</button>
          </div>
        </div></section>
        <section v-else-if="row.can_map_models" class="connect-part"><h3>模型映射</h3><div>
          <small v-if="row.model_routes!=null">这里显示 GPT 策略。历史模型选择仍限制实际可用的型号。</small>
          <button v-if="reusable" class="channel-action" type="button" @click="update(previous)">沿用上一个账号的 {{previous.length}} 项映射</button>
          <ModelBindings :key="row.id" :value="pairs" @update:value="update" @pending="v=>pending=v" :available="available" :can-fetch="true" :loading="detecting"
            :groups="opts.groups" :group-ids="groupIds" :disabled="saving" :error="detectError" @fetch="fetchModels"/>
        </div></section>
      </div>
      <template #extra><n-button v-if="pos+1<ids.length" :disabled="saving" text @click="skip">跳过此账号</n-button></template>
    </AdminEditor>`
  };

  Object.assign(Models.components,{Pricing, AccountSetup, ModelPriceFields});

  function useChannelModels(form, editing, isNew, provider, nativeChat, rows) {
    const discoveryKey=ref(""), pairs=ref([]);
    const selected=computed(()=>new Set(pairs.value.map(r=>r.model).filter(Boolean)));
    const reserved=computed(()=>new Set(rows.value.flatMap(r=>[r.name,...r.models])));
    const suggested=computed(()=>isNew.value ? suggestChannelName(form.base_url,reserved.value,selected.value):"");
    watch(suggested,(value,old)=>{ if(isNew.value && (!form.name||form.name===old))form.name=value; });
    const input=computed(()=>channelAddress(form.base_url,form.type));
    const normalizeBase=()=>{
      if(!isNew.value || provider.value)return;
      // Keep the endpoint visible. Blur and save can both run normalization.
      form.base_url=input.value.url;
    };
    const fromPool=computed(()=>!isNew.value && !provider.value && !editing.value?.shared_key &&
      !!editing.value?.pool?.active && form.base_url.trim()===editing.value.config?.base_url &&
      form.headers===kvText(editing.value.config?.headers) && !discoveryKey.value.trim());
    watch(()=>form.base_url,(to,from)=>{
      const origin=channelUrl(channelAddress(from,form.type).base)?.origin;
      const {base,path}=channelAddress(to,form.type);
      if(origin && origin!==channelUrl(base)?.origin)discoveryKey.value="";
      if(isNew.value && form.type==="openai" && ["/responses","/chat/completions"].includes(path))
        form.chat_path=path;
    },{flush:"sync"});
    watch(()=>form.type,()=>{discoveryKey.value="";},{flush:"sync"});
    const address=computed(()=>{
      const raw=form.base_url.trim();
      if(isNew.value && !provider.value)return input.value.base;
      if(nativeChat.value && raw!==editing.value?.config?.base_url)return input.value.base;
      return raw;
    });
    const tryV1=computed(()=>isNew.value && !provider.value && !nativeChat.value && !input.value.path && channelUrl(address.value)?.pathname==="/");
    const duplicate=computed(()=>isNew.value && rows.value.find(r=>r.name===(form.name.trim()||suggested.value).toLowerCase()));
    const canFetch=computed(()=>!duplicate.value && !!address.value &&
      (!(provider.value || nativeChat.value) || fromPool.value || !!discoveryKey.value.trim()));
    const canAppend=computed(()=>{
      const r=duplicate.value,base=address.value,path=input.value.path;
      return r?.source==="data" && !r.shared_key && (!!nativeChat.value || ["openai","image","speech","video"].includes(r.type))
        && r.type===form.type && !!discoveryKey.value.trim()
        && (r.config.base_url===base || (tryV1.value && r.config.base_url===base+"/v1"))
        && (!path || path==="/models" || path===r.config.chat_path)
        && kvText(r.config.headers)===form.headers && (r.type!=="openai" || r.config.chat_path===form.chat_path.trim());
    });
    const picker=discovery(async()=>{
      const plugin=provider.value;
      const path=plugin?"/admin/plugins/providers/"+encodeURIComponent(plugin.id)+"/models":"/admin/channels/discover";
      const body=fromPool.value?{channel:editing.value.name}:{base_url:address.value,api_key:discoveryKey.value.trim()};
      if(!plugin && !fromPool.value) {
        body.headers=form.headers;
        if(nativeChat.value)body.type=form.type;
        else body.try_v1=tryV1.value;
      }
      return api("POST",path,body,{timeout:30000});
    },()=>editing.value && canFetch.value && (fromPool.value || discoveryKey.value.trim()) &&
      [address.value,tryV1.value,form.type,form.headers,discoveryKey.value,fromPool.value],()=>{
        if(editing.value)pairs.value=pairs.value.filter(p=>!p.fetched);
      });
    watch(editing,()=>{discoveryKey.value="";},{flush:"sync"});
    const updatePairs=list=>{
      pairs.value=list.map(p=>({...p,fetched:p.fetched ?? picker.available.value.includes(p.upstream)}));
    };
    const available=computed(()=>picker.available.value.length?picker.available.value:provider.value?.models||[]);
    const finalBase=()=>isNew.value && !provider.value && picker.base.value || address.value;
    const discover=()=>{ if(canFetch.value)return picker.fetchModels(); };
    return {pairs,selected,suggested,discoveryKey,normalizeBase,fromPool,canFetch,available,updatePairs,
      duplicate,canAppend,finalBase,discover,discovering:picker.loading,discoveryError:picker.error};
  }

  // A plan is a snapshot of the visible channels. Only explicit channel tests
  // may address offline routes. Recheck that distinction on the server too.
  function probePlan(channels, scope, pricing = false) {
    const bulk = scope !== "channel", firstOnly = scope === "first";
    const rows = [];
    for (const channel of channels) {
      const {name, models, paused_models, test_models} = channel;
      // An extension can replace inventory, including with an empty list.
      const planned = channel.probe_models;
      const eligible = planned ?? channel.available_models;
      const available = eligible && new Set(eligible);
      const empty = planned ? !planned.length : channel.pool && !availableCount(channel) && !channel.proxy;
      const supported = new Set(test_models || models), paused = new Set(paused_models);
      const blocked = channel.plugin_blocked ? "插件未启用" :
        bulk && channel.disabled ? "已下线" : empty ? "无可用账号" : "";
      const items = [];
      for (const model of new Set(models)) {
        const skip = blocked || (!supported.has(model) ? "非对话模型" : paused.has(model) ? "已暂停" :
          available && !available.has(model) ? "无可用账号" : "");
        items.push({ channel:name, model, skip });
        if (firstOnly && !skip) break;
      }
      const primary = items.find(r => !r.skip);
      if (primary) primary.primary = true;
      if (!items.length) rows.push({ channel:name, model:"", skip:blocked || "无模型" });
      else if (firstOnly) rows.push(primary || { channel:name, model:"", skip:blocked || "无可测模型" });
      else rows.push(...items);
    }
    const channel = channels[0];
    return {rows, bulk, firstOnly, pricing, count:rows.filter(r=>!r.skip).length,
      name:bulk ? "渠道测活" : "测试渠道 · " + channel.name,
      override:!bulk && !channel.shared_key && channel.type === "openai" && channel.source === "data" };
  }

  function availableCount(channel) {
    return Number(channel.pool?.available ?? channel.pool?.active ?? 0);
  }

  // Keep probes for a given channel serial so that a single-key channel
  // cannot fail its own concurrency check. Other channels can run in parallel.
  async function runProbes(rows, options, batch) {
    const groups = new Map();
    for (const row of rows) {
      row.status = "queued";
      row.result = null;
      if (!groups.has(row.channel)) groups.set(row.channel, []);
      groups.get(row.channel).push(row);
    }
    const queue = groups.values();
    async function worker() {
      for (const group of queue) {
        for (const row of group) {
          if (batch.stopping) return;
          row.status = "running";
          try {
            const result = await api("POST", "/admin/channels/" + encodeURIComponent(row.channel) + "/test",
              {model:row.model, ...options}, {timeout:35000});
            if (typeof result?.ok !== "boolean") throw new Error("未收到有效的测试结果");
            row.result = result;
          } catch (e) {
            row.result = {ok:false, error:e.message};
            if (e.status === 401) batch.stopping = true;
          }
          row.status = row.result.ok ? "pass" : "fail";
          if (row.result.ok) batch.passed++;
          else batch.failed++;
        }
      }
    }
    await Promise.all(Array.from({length:Math.min(groups.size, 3)}, worker));
    for (const row of rows) if (row.status === "queued") row.status = "stopped";
  }

  const ChannelTests = {
    props:["plan","startImmediately"], emits:["close"],
    setup(props,{emit}) {
      const {rows,bulk} = props.plan;
      const search = ref(""), sort = ref(0), page = ref(1), selected = reactive(new Set());
      const model=ref(bulk ? "" : rows.find(r=>r.primary)?.model || "");
      const models=[{value:"",label:"全部模型"}, ...rows.filter(r=>r.model).map(r=>({
        value:r.model,label:r.model+(r.skip?" · "+r.skip:""),disabled:!!r.skip
      }))];
      const stream = ref(false), endpoint = ref("auto"), active = ref(false);
      const endpoints = [{label:"自动检测（默认）",value:"auto"},
        {label:"Chat Completions",value:"chat"},{label:"Responses",value:"responses"}];
      const labels = {queued:"排队中", running:"测试中", pass:"成功", fail:"失败", stopped:"已停止"};
      const label = r => bulk ? r.channel+" / "+r.model : r.model;
      const filtered = computed(()=>{
        const find = (search.value || "").trim().toLowerCase();
        const matches = rows.filter(r=>model.value ? r.model===model.value : !find || label(r).toLowerCase().includes(find));
        if (sort.value) matches.sort((a,b)=>sort.value*label(a).localeCompare(label(b), "zh-CN", {numeric:true}));
        return matches;
      });
      const eligible = computed(()=>filtered.value.filter(r=>!r.skip));
      const picked = computed(()=>eligible.value.filter(r=>selected.has(r)));
      const targets = computed(()=>selected.size ? picked.value : eligible.value);
      const failures = computed(()=>eligible.value.filter(r=>r.status==="fail"));
      const visible = computed(()=>filtered.value.slice((page.value-1)*50,page.value*50));
      const batch = computed(()=>props.plan.batch);
      const done = computed(()=>batch.value ? batch.value.passed+batch.value.failed : 0);
      const action = computed(()=>{
        if(model.value)return "开始测试";
        if (selected.size && !picked.value.length) return "已选项不在筛选内";
        const verb = bulk ? "测活" : "测试";
        const scope = selected.size ? "已选" : search.value?.trim() ? "筛选的" : "全部";
        return verb + scope + " " + targets.value.length + (props.plan.firstOnly ? " 个渠道" : " 个模型");
      });
      watch([search,sort],()=>{page.value=1;});
      watch(model,()=>{page.value=1;search.value="";selected.clear();props.plan.batch=null;});
      function select(row,on) {
        if (on) selected.add(row);
        else selected.delete(row);
      }
      function stop() { if (active.value) batch.value.stopping = true; }
      async function run(list) {
        if (active.value || !list.length) return;
        active.value = true;
        props.plan.tested = true;
        props.plan.batch = {total:list.length,passed:0,failed:0,stopping:false};
        try {
          await runProbes(list, {stream:stream.value,endpoint:endpoint.value,online_only:bulk}, batch.value);
        } finally {
          active.value = false;
        }
      }
      watch([endpoint,stream],()=>{
        props.plan.batch = null;
        for (const row of rows) { row.result=null; row.status=""; }
      });
      Vue.onBeforeUnmount(stop);
      Vue.onMounted(()=>{ if (props.startImmediately) run(targets.value); });
      return {active,stream,endpoint,endpoints,model,models,search,sort,selected,select,labels,label,
        page,filtered,visible,eligible,picked,targets,action,failures,batch,done,run,stop,adminLink,
        close:()=>{if(!active.value) emit("close");}};
    },
    template:`
<n-modal :show="true" preset="card" class="channel-probes" :title="plan.name"
  :closable="!active" :mask-closable="!active" :close-on-esc="!active" @update:show="v=>{if(!v) close()}">
  <div class="probe-notes">测试会消耗上游额度，含共享 Key。401、402 或 403 可能使账号退出调度。</div>
  <div class="probe-settings" v-if="!plan.bulk">
    <div><b>测试模型</b><n-select aria-label="测试模型" v-model:value="model" :options="models" filterable :disabled="active"/></div>
    <div><b>端点类型</b><n-select v-if="plan.override" aria-label="端点类型" v-model:value="endpoint" :options="endpoints" :disabled="active"/>
      <span v-else>自动检测</span></div>
    <label>流式模式<n-switch aria-label="流式模式" v-model:value="stream" :disabled="active" size="small"/></label>
  </div>
  <div class="probe-tools">
    <n-input v-if="!model" v-model:value="search" clearable :placeholder="plan.bulk?'筛选渠道或模型':'筛选模型'">
      <template #prefix><Ic name="search" :size="16"/></template>
    </n-input>
    <span v-else class="probe-notes">本次仅测试所选模型</span>
    <n-button v-if="active" secondary type="error" @click="stop" :disabled="batch.stopping">{{batch.stopping?'正在停止':'停止测试'}}</n-button>
    <n-button v-else type="primary" :disabled="!targets.length" @click="run(targets)">{{action}}</n-button>
  </div>
  <div v-if="batch" class="probe-summary" role="status">
    <div><strong>{{active?'测试中':done<batch.total?'已停止':'已完成'}} {{done}} / {{batch.total}}</strong>
      <span class="is-pass">成功 {{batch.passed}}</span><span class="is-fail">失败 {{batch.failed}}</span>
      <span v-if="!active && done<batch.total">未测 {{batch.total-done}}</span>
    </div>
    <div class="probe-track"><i :style="{width:batch.passed/batch.total*100+'%'}"></i><i :style="{width:batch.failed/batch.total*100+'%'}"></i></div>
  </div>
  <div class="probe-list" aria-label="测试结果" role="region">
    <div class="probe-grid probe-head">
      <span v-if="model"></span>
      <n-checkbox v-else aria-label="全选筛选结果" :disabled="active||!eligible.length" :checked="!!eligible.length && picked.length===eligible.length"
        :indeterminate="!!picked.length && picked.length<eligible.length" @update:checked="v=>eligible.forEach(r=>select(r,v))"/>
      <button type="button" @click="sort=sort===1?-1:1">{{plan.bulk?'渠道 / 模型':'模型'}} <span>{{sort===1?'↑':sort===-1?'↓':'↕'}}</span></button>
      <span>状态</span><span>操作</span>
    </div>
    <div v-if="!visible.length" class="probe-empty">没有匹配的{{plan.bulk?'渠道或模型':'模型'}}</div>
    <div v-for="r in visible" :key="r.channel+'/'+r.model" class="probe-item">
      <div class="probe-grid">
        <span v-if="model"></span>
        <n-checkbox v-else :aria-label="'选择 '+label(r)" :disabled="active||!!r.skip" :checked="selected.has(r)" @update:checked="v=>select(r,v)"/>
        <div class="probe-name">
          <b v-if="plan.bulk">{{r.channel}}</b>
          <span>{{r.model}}</span><small v-if="!plan.bulk && r.primary">默认</small>
        </div>
        <span class="probe-state" :class="'is-'+r.status">
          <n-spin v-if="r.status==='running'" :size="13"/>
          {{r.skip || labels[r.status] || '未测试'}}
          <small v-if="r.result?.elapsed_ms!=null">{{r.result.elapsed_ms}} ms</small>
        </span>
        <n-button size="small" text type="primary" :aria-label="'测试 '+label(r)" :disabled="active||!!r.skip" @click="run([r])">
          <Ic name="gauge" :size="17"/>{{r.status==='fail'?'重试':'测试'}}
        </n-button>
      </div>
      <div v-if="r.status==='fail'" class="probe-error">{{r.result.error || '上游没有返回有效内容'}}</div>
      <details v-if="r.status==='pass'" :open="!!model" class="probe-detail">
        <summary>{{r.result.reply || '查看回复'}}</summary>
        <span v-if="r.result.identity">账号 {{r.result.identity}}</span>
        <span v-if="r.result.usage">输入 {{r.result.usage.prompt_tokens ?? '—'}} · 输出 {{r.result.usage.completion_tokens ?? '—'}} Token</span>
        <a v-if="plan.pricing && !active" class="console-text-link" :href="adminLink('models',{section:'pricing',model:r.model})">设置模型价格</a>
      </details>
    </div>
  </div>
  <n-pagination v-if="filtered.length>50" size="small" v-model:page="page" :page-size="50" :item-count="filtered.length" :page-slot="5"/>
  <template #footer>
    <div class="probe-bottom">
      <span v-if="active && batch.stopping">正在等待已发出的请求完成</span>
      <n-button v-else-if="selected.size" text @click="selected.clear()" :disabled="active">清空已选 ({{selected.size}})</n-button>
      <span v-else>可测 {{plan.count}} 项{{plan.rows.length>plan.count?' · 跳过 '+(plan.rows.length-plan.count)+' 项':''}}</span>
      <n-button v-if="!active && failures.length" secondary type="primary" @click="run(failures)">重试失败项 ({{failures.length}})</n-button>
      <n-button :disabled="active" @click="close">关闭</n-button>
    </div>
  </template>
</n-modal>`,
  };

  const Channels = {
    components: { Load, AdminIntro, ChannelTests, ModelBindings, AccountSetup, Ic:P.Ic },
    props: { poolKind: String, channel: String, layout: String, refreshPool: Function },
    emits: ["close", "changed", "focus-channel"],
    setup(props,{emit}) {
      const rows = ref([]), params = adminParams(), bind = ref(params.get("bind") || "");
      const filter = ref(params.get("model") || ""), scope = ref(null);
      const tools = ref(!!filter.value), folded = ref(false);
      const upstreams = computed(()=>rows.value.filter(r=>
        (r.stateless_keys ? "key" : "account")===props.poolKind && (!props.channel || r.name===props.channel)));
      const source = ref(null), kind = ref(null);
      const sources = [{label:"控制台创建",value:"data"},{label:"内置渠道",value:"code"}];
      const typeLabels = reactive({openai:"OpenAI 兼容对话",image:"图片",video:"视频",speech:"语音",
        ...Object.fromEntries(nativeChats.map(o=>[o.value,o.label]))});
      const providers = ref([]), providerFor = id=>providers.value.find(p=>p.id===id);
      let requestedProvider = params.get("provider");
      const typeOptions = computed(()=>[
        {label:typeLabels.openai,value:"openai"}, ...nativeChats,
        {label:"图片生成 · /images/generations",value:"image"},
        {label:"同步视频 · /videos/generations",value:"video"},{label:"语音合成 · /audio/speech",value:"speech"},
        ...providers.value.map(p=>({label:p.name+(p.enabled?"":"（未启用）"),value:p.id,disabled:!p.enabled})),
      ]);
      const kinds = computed(() => [...new Set(upstreams.value.map(r => r.type))].map(value => ({value,label:typeLabels[value] || value})));
      const noStock = r => !r.proxy && !availableCount(r);
      const scopes = [
        {label:"全部",value:null,match:() => true},
        {label:"已上线",value:"online",match:r => !r.disabled},
        {label:"已下线",value:"offline",match:r => r.disabled},
        {label:"承载唯一路由",value:"last",match:r => !!r.last_route.length},
        {label:"含暂停模型",value:"paused",match:r => !!r.paused_models.length},
        {label:"暂无可用账号",value:"empty",match:noStock},
      ];
      const eligible = computed(() => {
        const value = (filter.value || "").trim().toLowerCase();
        return upstreams.value.filter(r => (!source.value || source.value === (r.source==="data"?"data":"code")) &&
          (!kind.value || kind.value === r.type) && (!value || [r.name,...r.models,r.config?.base_url || ""].join(" ").toLowerCase().includes(value)));
      });
      const counts = computed(() => scopes.map(o => ({...o,count:eligible.value.filter(o.match).length})));
      const view = computed(() => eligible.value.filter(scopes.find(o => o.value === scope.value).match));
      const reset = () => { scope.value = kind.value = source.value = null; filter.value = ""; };
      watch([()=>props.channel,()=>props.poolKind],()=>{ reset(); folded.value=false; });
      const editing = ref(null);        // null=关;{}=新建;带 name=编辑
      const isNew = ref(true);
      const form = reactive(blankChannel());
      const provider = computed(()=>providerFor(form.type));
      const nativeChat = computed(()=>nativeChatFor(form.type));
      const picker = useChannelModels(form, editing, isNew, provider, nativeChat, rows);
      const {discoveryKey, discovering, selected, pairs, duplicate, canAppend} = picker;
      // A background reload must not silently confirm a new destination.
      let appendVersion;
      watch([editing,()=>duplicate.value?.name],()=>{appendVersion=duplicate.value?.import_version;},{flush:"sync"});
      const groups=ref([]), setupIds=ref([]);
      const account=reactive({}), freshAccount=()=>({name:"",concurrency:0,base_rpm:0,priority:50,paused:false});
      const pending=ref(false), original=ref("");
      const draft=()=>JSON.stringify([form,account,pairs.value.map(({model,upstream,pricing})=>[model,upstream,pricing])]);
      watch(editing,()=>{pending.value=false;original.value=editing.value?draft():"";},{flush:"sync"});
      const dirty=computed(()=>!!editing.value && (pending.value || !!discoveryKey.value || original.value!==draft()));
      P.useAdminDraftGuard(dirty);
      const discard=action=>{
        if(!saving.value && (!dirty.value || window.confirm("放弃尚未保存的渠道和模型设置？")))action();
      };
      const closeEditor=()=>discard(()=>{editing.value=null;});
      const changeDestination=edit=>discard(()=>{
        if(edit)openEdit(duplicate.value);
        else {openKeys(duplicate.value);editing.value=null;}
      });
      const groupOpts=computed(()=>groupOptions(groups.value));
      const loadGroups=async()=>{
        const {groups}=await api("GET","/admin/groups");
        P.restoreRowIds(groups,["id"]);
        return groups;
      };
      const refreshGroups=async()=>{
        try{groups.value=await loadGroups();msg.success("已刷新分组");}
        catch(e){msg.error(e.message);}
      };
      let connect=params.get("connect")==="1" && !requestedProvider;
      let created="";
      const singleKey = ref(false);
      const selectType = type => {
        if (type===form.type) return;
        const previous = provider.value || nativeChat.value;
        form.type=type;
        const protocol = provider.value || nativeChat.value;
        if (protocol || previous) {
          form.base_url=protocol?.base_url || "";
          form.chat_path=protocol?.path || "/chat/completions";
          form.headers="";
          form.key_concurrency=protocol?.concurrency || 0;
        }
      };
      const saving = ref(false);
      const busyCh = ref("");
      const keyDlg = ref(null);          // 正在导 key 的渠道名
      const keyText = ref("");
      const importing = ref(false);
      /* GPT 原生号池导入：解析与去重共用后端实现，逐条显示结果。 */
      const gptDlg = ref(false);
      const gptText = ref("");
      const gptForce = ref(false);
      const gptBusy = ref(false);
      const gptResult = ref(null);
      const gptFiles = ref([]);
      const gptFileInput = ref(null);
      const gptError = ref("");
      const circuitEnabled = ref(true), circuitBusy = ref(false);
      const circuitText = (r) => {
        const c = r.circuit || {};
        if (!circuitEnabled.value) return "";
        if (c.state === "open") return "熔断中 · " + new Date(c.open_until * 1000).toLocaleTimeString("zh-CN") + " 后可重试";
        if (c.state === "half_open") return "熔断半开 · 待探活";
        return c.failures ? "连续失败 " + c.failures + " 次" : "";
      };
      const toggleCircuit = async (on) => {
        circuitBusy.value = true;
        try {
          const x = await api("PATCH", "/admin/channels/circuit", { enabled: on });
          circuitEnabled.value = x.circuit_enabled;
          msg.success("渠道熔断已" + (on ? "开启" : "关闭"));
          await s.reload();
        } catch (e) { msg.error(e.message); }
        finally { circuitBusy.value = false; }
      };
      const resetCircuit = async (r) => {
        try {
          await api("POST", "/admin/channels/" + encodeURIComponent(r.name) + "/circuit/reset", {});
          msg.success(r.name + " 熔断已重置");
          await s.reload();
        } catch (e) { msg.error(e.message); }
      };
      const testDlg = ref(null), lastHealth = ref(null), healthScope = ref("first");
      const healthCount = computed(()=>probePlan(view.value, healthScope.value).count);
      const openTest = r => { testDlg.value = probePlan([r], "channel", !!(nativeChatFor(r.type) || providerFor(r.type))); };
      function startHealth() {
        if (testDlg.value || !view.value.length) return;
        testDlg.value = probePlan(view.value, healthScope.value);
      }
      function closeTest() {
        const plan = testDlg.value;
        testDlg.value = null;
        if (plan.bulk) lastHealth.value = plan;
        if (plan.tested) changed();
      }

      const loadChannels = (report, groupList) => Promise.all([report ?? api("GET","/admin/channels"),groupList ?? loadGroups()]);
      const {reloadWith, ...s} = useFetch(loadChannels,([r,g]) => {
        groups.value=g;
        if(connect){connect=false;openNew();}
        rows.value = r.channels || [];
        circuitEnabled.value = r.circuit_enabled !== false;
        providers.value=r.providers||[];
        for (const p of providers.value) typeLabels[p.id]=p.name;
        if (requestedProvider) {
          const type=requestedProvider;
          requestedProvider=null;
          if (nativeChatFor(type) || providerFor(type)?.enabled) { openNew(); selectType(type); original.value=draft(); }
          else { msg.warning("请先在插件商城启用反代插件"); emit("close",false); }
        }
      }, !props.refreshPool);
      // Register the request before it settles so an older snapshot cannot
      // overwrite a newer channel edit, retry or circuit reset.
      let dashboardGroups;
      const loadDashboard = (pending, revision) => reloadWith(() => {
        // Filters can replace the report after groups already arrived.
        // Share one successful group read for this refresh, retry failures.
        if (!dashboardGroups || dashboardGroups.revision !== revision) {
          const promise = loadGroups().catch(error => {
            if (dashboardGroups?.promise === promise) dashboardGroups = null;
            throw error;
          });
          dashboardGroups = { revision, promise };
        }
        return loadChannels(pending.then(data => data.channel_report ?? api("GET","/admin/channels")), dashboardGroups.promise);
      });

      const routing = ref(null), savingRoute = ref(false);
      const busy=computed(()=>!!(editing.value || saving.value || importing.value || keyDlg.value || setupIds.value.length || testDlg.value || gptDlg.value || routing.value));
      if (connect || requestedProvider) watch(busy,active=>{ if (!active) emit("close",created); });
      const changed = name => {
        if (name) { reset(); folded.value=false; }
        if (props.refreshPool) return props.refreshPool(name);
        emit("changed", name);
        return s.reload();
      };
      const openNew = () => {
        Object.assign(form, blankChannel());
        Object.assign(account,freshAccount());
        pairs.value=modelPairs(bind.value?[bind.value]:[]);
        isNew.value = true;
        editing.value = {};
      };
      const openEdit = (r) => {
        const c = r.config || {};
        Object.assign(form, { type: r.type || "openai", video_specs:(c.video_specs || []).join(", "), name: r.name, base_url: c.base_url || "",
          chat_path: c.chat_path || "/chat/completions", headers: kvText(c.headers),
          param_override: c.param_override && Object.keys(c.param_override).length ? JSON.stringify(c.param_override, null, 2) : "",
          timeout: c.timeout || 0, key_concurrency: c.key_concurrency || 0,
          notes: c.notes || "", group_ids:[...(c.group_ids||[])] });
        pairs.value=modelPairs(c.default_models||r.models,c.model_map||{}).map(p=>({...p,fetched:false}));
        if (bind.value && !selected.value.has(bind.value)) pairs.value.push({model:bind.value,upstream:bind.value});
        isNew.value = false;
        editing.value = r;
      };
      const delta = computed(() => {
        if (isNew.value) return "";
        const names = [...selected.value];
        const before = new Set(editing.value?.config?.default_models || editing.value?.models || []);
        const removed = [...before].filter(m=>!selected.value.has(m));
        const added = names.filter(m=>!before.has(m));
        return [added.length ? "新增 " + added.join("、") : "",
          removed.length ? "移除 " + removed.join("、") + "。" + channelImpact(editing.value, removed) : ""].filter(Boolean).join("。");
      });
      const postKeys = (name,key,version) => api("POST","/admin/channels/"+name+"/keys"+
        qs({expected_import_version:version}),{key});
      const saveChannel = (pendingKey,pluginCreate) => {
        const body = { type: form.type, base_url: picker.finalBase(), group_ids:form.group_ids,
          models: [...selected.value], model_map: toRoutes(pairs.value.filter(p=>p.model!==p.upstream)), headers: form.headers,
          ...mappingChanges(pairs.value),
          param_override: form.param_override,
          timeout: Number(form.timeout) || 0,
          key_concurrency: Number(form.key_concurrency) || 0, notes: form.notes };
        if (!nativeChat.value) body.chat_path = form.chat_path.trim();
        if (form.type === "video") body.video_specs = form.video_specs.split(/[，,\s]+/).filter(Boolean);
        if (isNew.value) body.name = form.name.trim() || picker.suggested.value;
        else {
          body.expected_group_ids = editing.value.config.group_ids ?? null;
          body.expected_key_version = editing.value.key_version;
        }
        if (pendingKey && !pluginCreate) {
          body.api_key=pendingKey;
          body.account={...account,name:account.name.trim(),concurrency:account.concurrency??0,base_rpm:account.base_rpm??0,priority:account.priority??50};
        }
        return isNew.value ? api("POST", "/admin/channels", body) : api("PATCH", "/admin/channels/" + form.name, body);
      };
      const canSave=computed(()=>!discovering.value && !pending.value && (canAppend.value ||
        (!duplicate.value && !routeProblem(pairs.value) && !!form.base_url.trim() && !!selected.value.size &&
          (!isNew.value || !!form.name.trim() || !!picker.suggested.value))));
      const offerTest=computed(()=>(form.type==="openai" || !!nativeChat.value) && !canAppend.value && !duplicate.value &&
        (!isNew.value || !!discoveryKey.value.trim() && !account.paused));
      const save = async (thenTest=false) => {
        if (saving.value || discovering.value || pending.value) return;
        const testAfterSave = thenTest===true && offerTest.value;
        picker.normalizeBase();
        const append = canAppend.value && duplicate.value;
        if (duplicate.value && !append) return msg.warning("渠道已存在，请使用已有渠道或修改名称");
        if (!append && (!pairs.value.length || routeProblem(pairs.value))) return msg.warning(routeProblem(pairs.value)||"请选择可用模型");
        const pluginCreate = isNew.value && provider.value;
        const pendingKey = isNew.value ? discoveryKey.value.trim() : "";
        saving.value = true;
        try {
          const result = await (append ? postKeys(append.name,pendingKey,appendVersion) : saveChannel(pendingKey,pluginCreate));
          if (append && !result.imported) return msg.warning("该 Key 已存在，原配置保持不变");
          msg.success(append ? "已向 "+append.name+" 导入 "+result.imported+" 把 Key" : pluginCreate ? "渠道已下线保存，请确认导入 Key" : !isNew.value ? "渠道已更新" :
            pendingKey ? "渠道已创建，已导入 1 把 Key" : "渠道已创建，可继续导入 Key");
          if (isNew.value && !pluginCreate && (append || result.channel)?.disabled)
            msg.warning("渠道当前已下线，请在号池中打开对应行的开关");
          const focus=isNew.value || bind.value;
          bind.value = "";
          created=result.name || append?.name || form.name;
          editing.value = null;
          if (pluginCreate) openKeys(result.channel,pendingKey);
          const refreshed=await changed(focus ? created : undefined);
          if(testAfterSave) {
            const row=rows.value.find(r=>r.name===created);
            if(refreshed===false || s.loading.value || s.error.value || !row)
              msg.warning("渠道已保存，刷新后可在渠道行打开测试");
            else openTest(row);
          }
        } catch(e) { msg.error(e.message); }
        finally { saving.value = false; }
      };
      const remove = (r) => dlg.confirm({ type:"error",
        title: "删除渠道「" + r.name + "」",
        content: channelImpact(r) + "同时删除号池中的 " + (r.pool.total || 0) + " 个账号。如需保留账号，可先下线。",
        positiveText: "删除", negativeText: "取消",
        onPositiveClick: () => api("DELETE", "/admin/channels/" + r.name)
          .then((x) => { msg.success("已删除,清理账号 " + x.accounts_deleted + " 个"); return changed(); })
          .catch((e) => msg.error(e.message)),
      });
      const setOn = (r, on) => switchChannel(r, on, busyCh, changed);
      let importVersion;
      const openKeys = (r,key="") => {
        keyDlg.value = r.name; importVersion=r.import_version;
        keyText.value=key; singleKey.value=!!key;
      };
      const closeKeys = () => { keyDlg.value=null; importVersion=undefined; keyText.value=""; singleKey.value=false; };
      const doImport = async () => {
        const name=keyDlg.value, key=keyText.value.trim();
        if (importing.value || !key) return;
        importing.value = true;
        try {
          const x=await postKeys(name,key,importVersion);
          msg.success("已导入 "+x.imported+" 把 Key，跳过重复 "+x.skipped+" 把");
          closeKeys();
          if (await changed(name) === false || s.loading.value || s.error.value) return;
          const row=rows.value.find(r=>r.name===name);
          if (row && (nativeChatFor(row.type) || providerFor(row.type)) && !row.plugin_blocked && availableCount(row)) openTest(row);
        } catch(e) { msg.error(e.message); }
        finally { importing.value = false; }
      };
      const openGPT = () => {
        gptDlg.value = true;
        gptText.value = "";
        gptForce.value = false;
        gptResult.value = null;
        gptFiles.value = [];
        gptError.value = "";
      };
      const readGPTFiles = async (event) => {
        const files = Array.from(event.target.files || []);
        event.target.value = "";
        if (!files.length || gptBusy.value) return;
        const total = files.reduce((sum, f) => sum + f.size, 0);
        if (total > 10 * 1024 * 1024) return msg.error("文件合计不能超过 10 MB");
        gptBusy.value = true;
        gptError.value = "";
        try {
          gptFiles.value = await Promise.all(files.map(async (f) =>
            ({ name: f.name, content: await f.text() })));
          gptResult.value = null;
        } catch (e) { gptError.value = "读取文件失败: " + e.message; }
        finally { gptBusy.value = false; }
      };
      const doGPTImport = () => {
        if (gptBusy.value) return;
        if (!gptText.value.trim() && !gptFiles.value.length)
          return msg.warning("粘贴 accessToken / auth.json，或选择导入文件");
        gptBusy.value = true;
        gptResult.value = null;
        gptError.value = "";
        api("POST", "/admin/gpt/import",
            { setup_models:true, content: gptText.value, contents: gptFiles.value.map((f) => f.content),
              update_existing:gptForce.value })
          .then((x) => {
            gptResult.value = x;
            setupIds.value=importedIds(x);
            if(setupIds.value.length && !x.failed)gptDlg.value=false;
            const bits = [];
            if (x.imported) bits.push("新增 " + x.imported);
            if (x.updated) bits.push("更新 " + x.updated);
            if (x.skipped) bits.push("跳过 " + x.skipped);
            if (x.failed) bits.push("失败 " + x.failed);
            const summary = "导入完成:" + (bits.join(" · ") || "没有可导入的条目");
            if (x.failed === x.total) msg.error(summary);
            else if (x.failed) msg.warning(summary);
            else msg.success(summary);
            return changed("gpt");
          })
          .catch((e) => { gptError.value = e.message; msg.error(e.message); })
          .then(() => { gptBusy.value = false; });
      };

      const openRoute = r => {
        routing.value = {row:{...r},priority:r.priority,weight:r.weight,model:r.shared_models?.[0] || r.models[0],conflict:""};
      };
      const routeChanged = computed(() => {
        const v = routing.value;
        return v && !v.conflict && Number.isInteger(v.priority) && v.priority >= -1000 && v.priority <= 1000 &&
          Number.isInteger(v.weight) && v.weight >= 0 && v.weight <= 1000 &&
          (v.priority !== v.row.priority || v.weight !== v.row.weight);
      });
      const candidates = computed(() => {
        const v = routing.value;
        if (!v?.model) return [];
        return rows.value.filter(r => r.models.includes(v.model)).map(r => ({
          name:r.name, priority:r.name === v.row.name ? v.priority : r.priority, weight:r.name === v.row.name ? v.weight : r.weight,
          state:r.disabled ? "已下线" : r.paused_models.includes(v.model) ? "已暂停" : "",
        })).sort((a,b) => !!a.state - !!b.state || b.priority - a.priority || b.weight - a.weight);
      });
      const reloadRouting = async () => {
        const draft = routing.value;
        if (!draft?.conflict || savingRoute.value) return;
        savingRoute.value = true;
        try {
          await s.reload();
          if (draft !== routing.value || s.loading.value) return;
          const current = rows.value.find(r => r.name === draft.row.name);
          if (s.error.value || !current) {
            draft.conflict = s.error.value || "此渠道已不存在，请关闭窗口并检查渠道列表";
            return;
          }
          openRoute(current);
        } finally { savingRoute.value = false; }
      };
      const saveRouting = async () => {
        if (!routeChanged.value || savingRoute.value) return;
        const {row,priority,weight} = routing.value;
        savingRoute.value = true;
        try {
          await api("PATCH", "/admin/channels/" + encodeURIComponent(row.name) + "/routing",
            {priority,weight,expected_priority:row.priority,expected_weight:row.weight});
          routing.value = null;
          msg.success(row.name + " 路由已更新");
          await s.reload();
        } catch(e) {
          if ((e.status === 409 || e.status === 404) && routing.value?.row === row) routing.value.conflict = e.message;
          else msg.error(e.message);
        }
        finally { savingRoute.value = false; }
      };
      const poolText = (p) => {
        const parts = [];
        if (p.cooldown) parts.push(p.cooldown + " 冷却");
        if (p.exhausted) parts.push(p.exhausted + " 耗尽");
        if (p.dead) parts.push(p.dead + " 失效");
        if (p.unchecked) parts.push(p.unchecked + " 待验");
        return parts.join(" · ");
      };
      const canTest = r => !r.plugin_blocked && (r.test_models?.length ?? (r.capabilities?.includes("chat") && r.models.length));
      const actions = r => [
        ...(providerFor(r.type) ? [{key:"plugin",label:"管理反代插件"}] : []),
        {key:"routing",label:"调整路由"},
        ...((r.circuit && r.circuit.state !== "closed") ? [{key:"circuit-reset",label:"重置熔断"}] : []),
        {key:"models",label:"查看模型"},
        ...(!r.pool.total ? [] : [{key:"pool",label:r.stateless_keys?"查看 Key":"查看账号"}]),
        {key:"logs",label:"调用记录"},
        ...(r.source === "data" ? [{type:"divider",key:"line"},{key:"remove",label:"删除渠道"}] : []),
      ];
      const runAction = (r,k) => {
        if (k === "plugin") { location.hash = adminLink("plugins",{provider:r.type}); return; }
        if (k === "pool") return emit("focus-channel",r.name);
        if (k === "routing") return openRoute(r);
        if (k === "circuit-reset") return resetCircuit(r);
        if (k === "remove") return remove(r);
        location.hash = adminLink(k,{channel:r.name});
      };
      const KeyFilter = ({row}) => {
        if (!row.stateless_keys || (row.proxy && !row.pool.total)) return null;
        const active = props.channel === row.name;
        return h(naive.NButton, {
          size:"tiny", type:"primary", secondary:!active,
          "aria-label":active ? "取消筛选 " + row.name + " 的 Key" : "筛选 Key · " + row.name,
          onClick:()=>emit("focus-channel", active ? null : row.name),
        }, () => active ? "取消筛选" : "筛选 Key");
      };
      const RowActions = ({row:r}) => h(naive.NSpace,{align:"center",size:12,wrap:false},()=>[
        !r.shared_key && !r.plugin_blocked && (r.stateless_keys || r.type==="gpt") ?
          h(naive.NButton,{size:"small",type:"primary",secondary:true,onClick:()=>r.type==="gpt"?openGPT():openKeys(r)},
            ()=>r.type==="gpt"?"导入账号":"导入 Key") : null,
        r.source==="data" && !r.plugin_blocked ? h(naive.NButton,{text:true,type:"primary",onClick:()=>openEdit(r)},
          ()=>bind.value && !r.models.includes(bind.value) ? "绑定型号" : "编辑渠道") : null,
        canTest(r) ? h(naive.NButton,{text:true,onClick:()=>openTest(r)},()=>"测试") : null,
        h(naive.NDropdown,{trigger:"click",options:actions(r),onSelect:k=>runAction(r,k)},()=>
          h(naive.NButton,{text:true,"aria-label":r.name+" 更多操作"},()=>["更多",ic("chevronDown",14)])),
      ]);
      const cols = [
        { title: "渠道", key: "name", minWidth: 214, render: (r) => stack(
            h(naive.NSpace, { size: 5, align: "center" }, () => [
              h("span", { style: Object.assign({}, MONO, { fontWeight: 600, fontSize: "14px" }) }, r.name),
              r.stateless_keys ? h(KeyFilter,{row:r}) : null,
              tag(r.source === "data" ? "info" : "default", r.source === "data" ? "自建" : "内置"),
              r.shared_key ? tag("info", "共享 Key") : null,
              providerFor(r.type) ? h("a",{href:adminLink("plugins",{provider:r.type}),class:"console-text-link"},"反代插件") : null,
              r.plugin_blocked ? tag("warning","插件未启用") : r.disabled ? tag("warning", "已下线") : null,
              circuitText(r) ? tag(r.circuit.state === "open" ? "error" : "warning", circuitText(r)) : null,
              r.kind === "generation" ? tag("default", "生成") : null,
              nativeChatFor(r.type) || ["image","video","speech"].includes(r.type) ? tag("info",typeLabels[r.type]) : null,
              r.proxy ? tag("default", "转发") : null]),
            r.source === "data" ? h("span",{class:"admin-channel-url"},(r.config || {}).base_url || "")
              : (r.streaming ? "SSE 透传 · " : "") + (r.billing_mode || "")) },
        { title: "模型", key: "models", width: 130, render: (r) => {
            const shared = new Set(r.shared_models || []);
            return h(naive.NPopover, { trigger: "hover", placement: "bottom" }, {
              trigger: () => stack(
                h("a", { class:"console-text-link", href:adminLink("models",{channel:r.name}) },
                  r.models.length + " 个型号"),
                r.last_route.length + " 个唯一 · " + r.paused_models.length + " 个暂停"),
              /* 与别的渠道共享的模型标出来:站长要知道哪些模型有备胎、哪些是独苗 */
              default: () => h("div", { style: Object.assign({ fontSize: "12px",
                maxHeight: "260px", overflow: "auto" }, MONO) },
                (r.models || []).map((m) => h("div", { style: {
                  color: shared.has(m) ? "#4d7fa0" : undefined } },
                  m + (r.paused_models.includes(m) ? " · 已暂停" : r.last_route.includes(m) ? " · 唯一路由" :
                    shared.has(m) ? " · 多渠道" : "")))) }); } },
        { title:"优先级 / 权重", key:"priority", width:122, render:r =>
          h("button",{class:"admin-identity",onClick:()=>openRoute(r),"aria-label":"调整路由 " + r.name},
            [r.priority + " / " + r.weight + " ",ic("pencil",13)]) },
        { title:"号池",key:"pool",minWidth:130, render:r => !r.pool.total ?
          muted(r.proxy ? "转发渠道" : r.stateless_keys ? "未导入 Key" : "未导入账号") :
          stack(h("button",{class:"console-text-link",onClick:()=>emit("focus-channel",r.name)},
            nf(availableCount(r)) + " / " + nf(r.pool.total) + " 可用"),poolText(r.pool)) },
        { title:"状态",key:"disabled",width:88, render:r =>
          stack(h(naive.NSwitch,{size:"small",value:!r.disabled,"aria-label":"切换渠道 "+r.name,
            loading:busyCh.value === r.name,disabled:!!busyCh.value||r.plugin_blocked,onUpdateValue:v=>setOn(r,v)}),
            r.plugin_blocked?"插件未启用":r.disabled?"已下线":"已上线") },
        { title:"操作",key:"act",width:268,fixed:"right",render:row=>h(RowActions,{row}) },
      ];
      return Object.assign({ rows, editing, isNew, form, saving, save, openNew, filter, view, bind, scope, counts, delta,
        ...tableView("channels",cols,["name","act","disabled"]),source,kind,sources,kinds,typeLabels,reset,adminLink,
        RowActions,KeyFilter,upstreams,tools,folded,busy,changed,loadDashboard,openEdit,openKeys,
        closeEditor,changeDestination,pending,canSave,offerTest,
        setOn,busyCh,openRoute,routeChanged,routing,candidates,savingRoute,saveRouting,reloadRouting,
        keyDlg, keyText, importing, doImport, testDlg, healthScope, healthCount, availableCount, startHealth, lastHealth, closeTest,
        provider,providerFor,nativeChat,nativeChatFor,typeOptions,selectType,...picker,
        singleKey,closeKeys,nf, MONO,groups,groupOpts,refreshGroups,account,setupIds,routeProblem,
        circuitEnabled, circuitBusy, toggleCircuit, circuitText,
        gptDlg, gptText, gptForce, gptBusy, gptResult, gptFiles, gptFileInput, gptError,
        openGPT, doGPTImport, readGPTFiles,
        gptAction: (action) => ({ imported: "新增", updated: "更新", skipped: "跳过", failed: "失败" }[action] || action),
      }, s);
    },
    template: `
<section v-if="upstreams.length || bind || error" class="pool-upstreams" aria-label="上游渠道">
<Load :loading="loading" :error="error" :on-retry="reload">
<div class="admin-split pool-upstream-head">
  <n-space align="center" :size="10">
    <button class="admin-identity" :aria-expanded="!folded" @click="folded=!folded">
      <Ic :name="folded?'chevronRight':'chevronDown'" :size="16"/>上游渠道 <b>{{view.length}}</b>
    </button>
    <n-button v-if="channel" text type="primary" @click="$emit('focus-channel',null)">显示全部渠道</n-button>
  </n-space>
  <n-space v-if="!folded" align="center" :size="12">
    <n-button text :aria-expanded="tools" @click="tools=!tools">{{tools?'收起工具':'筛选与测活'}}</n-button>
    <ColumnPicker v-if="layout==='list'" :options="columnOptions" @select="toggleColumn"/>
  </n-space>
</div>
<template v-if="!folded">
<n-alert v-if="bind" style="margin-bottom:14px" type="info" closable @close="bind=''">正在接入 {{bind}}。可选择已有渠道的「绑定型号」，也可点击「接入上游渠道」。</n-alert>
<div v-if="tools" class="pool-channel-tools">
  <RubberSegment class="pool-channel-scopes" label="渠道状态">
    <button v-for="o in counts" type="button" :key="o.label" :aria-pressed="scope===o.value" @click="scope=o.value">
      {{o.label}} <b>{{nf(o.count)}}</b>
    </button>
  </RubberSegment>
  <div class="admin-channel-filters">
    <n-input v-model:value="filter" clearable placeholder="搜索渠道、模型或上游地址"/>
    <n-select v-model:value="source" clearable :options="sources" placeholder="全部来源"/>
    <n-select v-model:value="kind" clearable :options="kinds" placeholder="全部类型"/>
    <n-button secondary @click="reset" :disabled="!(filter||scope||source||kind)">重置</n-button>
    <n-button secondary @click="reload" :loading="loading">刷新</n-button>
  </div>
  <div class="probe-bar">
    <RubberSegment class="admin-segments" label="测活范围">
      <button type="button" :aria-pressed="healthScope==='first'" @click="healthScope='first'">每渠道 1 个</button>
      <button type="button" :aria-pressed="healthScope==='all'" @click="healthScope='all'">全部模型</button>
    </RubberSegment>
    <span>渠道熔断 <n-switch :value="circuitEnabled" :loading="circuitBusy" aria-label="渠道熔断总开关" @update:value="toggleCircuit"/></span>
    <span>列表内上线渠道 · {{healthCount}} 次请求，消耗上游额度</span>
    <n-button v-if="lastHealth" text type="primary" @click="testDlg=lastHealth">上次结果</n-button>
    <n-button v-if="!healthCount && view.length" size="small" secondary @click="startHealth">查看跳过原因</n-button>
    <n-button v-else size="small" type="primary" secondary :disabled="!healthCount || !!busyCh || !!testDlg" @click="startHealth">
      <template #icon><Ic name="pulse" :size="17"/></template>一键测活
    </n-button>
  </div>
</div>
  <n-button v-else-if="filter || scope || source || kind" size="small" @click="reset">清除渠道筛选</n-button>
  <n-empty v-if="!view.length" style="padding:20px 0" :description="upstreams.length?'没有匹配的渠道':'尚未接入渠道'">
    <template #extra><n-button v-if="upstreams.length" @click="reset">清空筛选</n-button><n-button v-else @click="openNew">接入上游渠道</n-button></template>
  </n-empty>
  <n-data-table v-else-if="layout==='list'" :columns="cols" :data="view" size="small" :bordered="false"
    :single-line="true" :scroll-x="tableWidth" :max-height="330" :row-key="r=>r.name"/>
  <div v-else class="admin-channel-cards">
    <article v-for="r in view" :key="r.name">
      <div class="admin-split"><n-space align="center" :size="8"><b>{{r.name}}</b><component v-if="r.stateless_keys" :is="KeyFilter" :row="r"/></n-space>
        <n-switch :value="!r.disabled" :aria-label="'切换渠道 '+r.name" :loading="busyCh===r.name" :disabled="!!busyCh||r.plugin_blocked" @update:value="v=>setOn(r,v)"/></div>
      <p>{{r.source==='data'?'控制台创建':'内置渠道'}} · {{typeLabels[r.type]||r.type}} {{r.shared_key?' · 共享 Key':''}} {{r.plugin_blocked?' · 插件未启用':r.disabled?' · 已下线':''}}</p>
      <p v-if="r.source==='data'" class="admin-channel-url">{{r.config?.base_url}}</p>
      <p v-if="circuitText(r)"><n-tag size="small" :type="r.circuit.state==='open'?'error':'warning'">{{circuitText(r)}}</n-tag></p>
      <div class="admin-split"><span>模型</span><a :href="adminLink('models',{channel:r.name})">{{r.models.length}} 个 · {{r.last_route.length}} 个唯一</a></div>
      <div class="admin-split"><span>{{r.stateless_keys?'可用 Key':'可用账号'}}</span>
        <n-button v-if="r.pool.total" text type="primary" @click="$emit('focus-channel',r.name)">{{availableCount(r)}} / {{r.pool.total}}</n-button>
        <span v-else>{{r.proxy?'转发渠道':r.stateless_keys?'未导入 Key':'未导入账号'}}</span></div>
      <div class="admin-split"><span>优先级 / 权重</span><button class="admin-identity" @click="openRoute(r)">{{r.priority}} / {{r.weight}} · 调整</button></div>
      <div><component :is="RowActions" :row="r"/></div>
    </article>
  </div>

</template>
</Load>
</section>
<n-modal :show="!!routing" preset="card" title="调整渠道路由" style="width:min(540px,calc(100vw - 28px))"
  :closable="!savingRoute" :mask-closable="false" :close-on-esc="!savingRoute" @update:show="v=>{if(!v)routing=null}">
  <div v-if="routing" class="admin-routing">
    <div class="admin-split"><b>{{routing.row.name}}</b><span>打开时优先级 {{routing.row.priority}} · 权重 {{routing.row.weight}}</span></div>
    <n-alert v-if="routing.conflict" type="warning">{{routing.conflict}}。尚未保存，重新载入会替换当前输入。</n-alert>
    <div class="admin-routing-inputs">
      <label>优先级<n-input-number v-model:value="routing.priority" :min="-1000" :max="1000" :precision="0" :disabled="savingRoute"/></label>
      <label>权重<n-input-number v-model:value="routing.weight" :min="0" :max="1000" :precision="0" :disabled="savingRoute"/></label>
    </div>
    <p>优先尝试数值更高的优先级。同档按权重随机分配，权重为 0 的渠道在该档最后尝试。</p>
    <n-alert v-if="routing.row.disabled" type="warning">此渠道已下线，调整结果将在重新上线后生效。</n-alert>
    <b>路由预览 · 共影响 {{routing.row.models.length}} 个模型</b>
    <n-select v-if="routing.row.models.length" filterable v-model:value="routing.model" :options="routing.row.models.map(m=>({label:m,value:m}))"/>
    <div class="admin-preview">
      <div class="admin-split" v-for="c in candidates" :key="c.name">
        <b :class="{'admin-warning':c.state}">{{c.name}}{{c.name===routing.row.name?' · 当前':''}}</b>
        <span>{{c.state || '优先级 '+(c.priority??'—')+' · 权重 '+(c.weight??'—')}}</span>
      </div>
    </div>
    <p>按已绑定的同名模型展示配置。实际调用还取决于请求能力和可用账号。</p>
  </div>
  <template #footer><n-space justify="end"><n-button :disabled="savingRoute" @click="routing=null">取消</n-button>
    <n-button v-if="routing?.conflict" type="primary" :loading="savingRoute" @click="reloadRouting">重新载入路由</n-button>
    <n-button v-else type="primary" :disabled="!routeChanged" :loading="savingRoute" @click="saveRouting">保存路由</n-button></n-space></template>
</n-modal>

<n-modal :show="!!editing" preset="card" :title="isNew ? provider ? '新建反代渠道' : '接入上游渠道' : '编辑渠道 · '+form.name"
  class="admin-editor ae-wide channel-connect" :closable="!saving" :mask-closable="false" :close-on-esc="!saving"
  @update:show="v=>{if(!v)closeEditor()}">
  <div class="channel-editor connect-form" v-if="editing">
    <section class="connect-part">
      <h3>上游账号</h3>
      <div class="ae-grid">
        <label v-if="isNew">渠道名称
          <n-input v-model:value="form.name" :placeholder="suggested || '按地址自动生成'" :disabled="saving" :maxlength="32"
            :input-props="{'aria-label':'渠道名',autocomplete:'off'}"/>
        </label>
        <label :class="{'ae-full':!isNew}">接口类型
          <n-select aria-label="接口类型" :value="form.type" :disabled="!!editing.shared_key || (!isNew && !!(provider || nativeChat)) || saving"
            :options="typeOptions.map(o=>({...o,disabled:o.disabled||(!isNew && !!(nativeChatFor(o.value) || providerFor(o.value)))}))" @update:value="selectType"/>
        </label>
        <n-alert v-if="duplicate" class="ae-full" type="warning" :show-icon="false">
          渠道「{{duplicate.name}}」已存在。{{duplicate.config?.base_url}}
          <div v-if="canAppend">只导入当前 Key，沿用已有渠道的分组和模型。</div>
          <div v-else>
            <span v-if="duplicate.source!=='data'">该名称已由内置渠道使用，请换一个名称。</span>
            <span v-else>请更换名称，或直接操作已有渠道。切换后需重新填写 Key。</span>
            <n-button v-if="duplicate.stateless_keys && !duplicate.shared_key && !duplicate.plugin_blocked" text type="primary"
              :disabled="saving" @click="changeDestination(false)">导入 Key</n-button>
            <n-button v-if="duplicate.source==='data' && !duplicate.plugin_blocked" text type="primary"
              :disabled="saving" @click="changeDestination(true)">编辑渠道</n-button>
          </div>
        </n-alert>
        <div v-if="provider" class="admin-plugin-state ae-full">
          <b>{{provider.name}}</b>
          <p>{{isNew?'默认下线，导入 Key 并测试后手动上线。':'上游地址和协议已锁定。'}}</p>
          <p v-if="provider.package">{{provider.package}} 可读取此渠道的 Key 和消息。</p>
        </div>
        <label class="ae-full">上游 API 地址
          <n-input v-model:value="form.base_url" :disabled="saving || (!!provider && (!isNew || !!(provider.package&&provider.base_url&&!provider.custom_url)))"
            :input-props="{'aria-label':'上游地址',inputmode:'url',autocomplete:'off',autocapitalize:'off',spellcheck:false}"
            :placeholder="nativeChat?.base_url || 'https://api.example.com/v1'" @blur="normalizeBase"/>
          <small v-if="nativeChat">可填写兼容 {{nativeChat.label}} 的服务地址。{{isNew?'新渠道默认下线，测试后可在渠道列表手动上线。':''}}</small>
        </label>
        <label v-if="form.type==='openai'">对话协议
          <n-select v-model:value="form.chat_path" filterable tag :disabled="saving" aria-label="对话协议"
            :options="[{label:'Chat Completions',value:'/chat/completions'},{label:'Responses',value:'/responses'}]"/>
        </label>
        <label :class="{'ae-full':form.type!=='openai'}">上游 API Key
          <n-input type="password" v-model:value="discoveryKey" :disabled="saving" show-password-on="click"
            :placeholder="duplicate ? '仅匹配已有渠道时可导入 Key' : fromPool ? '使用号池已有 Key' : isNew ? '填入后自动拉取模型' : '输入临时 Key'"
            :input-props="{id:'channel-api-key','aria-label':'上游 API Key',autocomplete:'new-password',autocapitalize:'off',spellcheck:false}"
            @keydown.enter.prevent="discover"/>
        </label>
        <small v-if="!duplicate" class="ae-full">{{isNew?(provider?'创建后需确认导入 Key':'填写 Key 后会自动拉取模型，保存时一并导入号池。也可手动设置模型，稍后导入 Key。'):
          '临时 Key 仅用于拉取模型。'}}</small>
        <label v-if="isNew && discoveryKey.trim() && !provider && !canAppend" class="ae-full">账号名称<n-input v-model:value="account.name" :disabled="saving" placeholder="选填，默认使用账号标识"/></label>
      </div>
    </section>
    <section v-if="!canAppend" class="connect-part connect-mappings">
      <h3>模型映射</h3>
      <div>
        <ModelBindings :value="pairs" @update:value="updatePairs" @pending="v=>pending=v" :groups="groups" :group-ids="form.group_ids"
          :available="available" :error="discoveryError" :loading="discovering" :can-fetch="canFetch" :disabled="saving" @fetch="discover"/>
        <div v-if="delta" class="admin-impact">{{ delta }}</div>
      </div>
    </section>
    <template v-if="isNew && discoveryKey.trim() && !provider && !canAppend">
      <section class="connect-part">
        <h3>调用容量</h3>
        <div class="ae-grid">
          <label>账号共享并发上限<n-input-number v-model:value="account.concurrency" :disabled="saving" :min="0" :max="10000" :precision="0"/></label>
          <label>每分钟请求上限（RPM）<n-input-number v-model:value="account.base_rpm" :disabled="saving" :min="0" :max="100000" :precision="0"/></label>
          <small class="ae-full">首把 Key 下的所有模型共用上限。0 表示不额外限制。</small>
        </div>
      </section>
      <section class="connect-part">
        <h3>调度设置</h3>
        <div class="ae-grid">
          <label>账号优先级（越小越优先）<n-input-number v-model:value="account.priority" :disabled="saving" :min="0" :max="100000" :precision="0"/></label>
          <n-checkbox v-model:checked="account.paused" :disabled="saving">接入后暂停调度</n-checkbox>
        </div>
      </section>
    </template>
    <section v-if="!canAppend" class="connect-part">
      <h3>用户分组</h3>
      <div>
        <n-select v-model:value="form.group_ids" multiple filterable clearable :options="groupOpts" :disabled="saving"
          placeholder="选择分组，留空不对用户开放" aria-label="允许的用户分组"/>
        <small>新 Key 自动继承所选分组，单把 Key 只能在此范围内调整。</small>
        <small v-if="isNew && !form.group_ids.length" class="ae-warn">尚未选择分组。保存后用户暂时无法使用此渠道。</small>
        <div class="channel-row">
          <a href="#/admin?tab=groups" class="console-text-link" target="_blank" rel="noopener">管理分组 ↗</a>
          <button type="button" class="channel-action" :disabled="saving" @click="refreshGroups">刷新分组</button>
        </div>
        <div v-if="!isNew && editing.pool?.total" class="admin-impact">保存会覆盖此渠道所有普通 Key 的分组和模型选择，保留调度设置。<strong v-if="!form.group_ids.length">未选分组，保存后所有用户分组都无法使用这些 Key。</strong></div>
      </div>
    </section>
      <details v-if="!canAppend" class="channel-advanced">
        <summary>高级设置</summary>
        <div class="channel-options">
          <label v-if="form.type === 'video'">视频规格（宽x高@秒数）
            <n-input v-model:value="form.video_specs" placeholder="1280x720@5, 1920x1080@10"/>
          </label>
          <label v-if="!provider">额外请求头
            <n-input v-model:value="form.headers" type="textarea" :autosize="{minRows:1,maxRows:6}" placeholder="X-Title=bit-api"/>
          </label>
          <label>参数覆盖 <small>JSON 对象，输出上限取较小值。模型、流式开关和计费份数不可覆盖。</small>
            <n-input v-model:value="form.param_override" type="textarea" :autosize="{minRows:1,maxRows:6}"
              placeholder='{"max_tokens":8192,"temperature":0.7}'/>
          </label>
          <n-grid :cols="2" :x-gap="12">
            <n-gi><n-form-item label="超时（秒，填 0 默认 660 秒）" :show-feedback="false" label-placement="top">
              <n-input-number v-model:value="form.timeout" :min="0" :max="3600" style="width:100%"/>
            </n-form-item></n-gi>
            <n-gi><n-form-item label="每号并发 (0 不限)" :show-feedback="false" label-placement="top">
              <n-input-number v-model:value="form.key_concurrency" :min="0" :max="1000" style="width:100%"/>
            </n-form-item></n-gi>
          </n-grid>
          <label>备注<n-input v-model:value="form.notes" placeholder="选填"/></label>
          <small v-if="['image','video','speech'].includes(form.type)">仅支持同步结果。视频、语音请配置按次价格或设为免费。超时后请先核对上游任务。</small>
        </div>
      </details>
    </div>
    <template #footer><n-space justify="end">
      <n-button :disabled="saving" @click="closeEditor">取消</n-button>
      <n-button v-if="offerTest" secondary :disabled="saving || !canSave" @click="save(true)">保存并打开测试</n-button>
      <n-button type="primary" :loading="saving" :disabled="!canSave" @click="save()">
        {{ !isNew ? '保存' : canAppend ? '导入到已有渠道' : provider || discoveryKey.trim() ? '保存接入' : '仅创建渠道' }}
      </n-button>
    </n-space></template>
</n-modal>
<AccountSetup v-if="setupIds.length" :ids="setupIds" @close="setupIds=[]" @saved="changed()"/>
<n-modal :show="!!keyDlg" preset="card" :title="'导入 Key · ' + keyDlg" class="admin-editor channel-key-import"
  :mask-closable="false" :closable="!importing" @update:show="v=>{if(!v && !importing)closeKeys()}">
  <template v-if="singleKey">
    <p>确认将刚才填写的上游 Key 导入此渠道的号池。取消后仍保留已创建的渠道。</p>
    <n-input v-model:value="keyText" :disabled="importing" type="password" :input-props="{'aria-label':'待导入的 Key', autocomplete:'off'}"/>
  </template>
  <n-input v-else v-model:value="keyText" type="textarea" :disabled="importing" :autosize="{minRows:5,maxRows:14}"
    :input-props="{'aria-label':'待导入的 Key',autocomplete:'off',spellcheck:false,autocapitalize:'off'}"
    placeholder="每行一把或用逗号分隔，重复的会跳过" :style="MONO"/>
  <template #footer><n-space justify="end">
    <n-button :disabled="importing" @click="closeKeys">取消</n-button>
    <n-button type="primary" :loading="importing" :disabled="!keyText.trim()" @click="doImport">导入</n-button>
  </n-space></template>
</n-modal>

<n-modal :show="gptDlg" preset="card" title="导入 GPT / Codex 账号"
  style="width:min(660px, calc(100vw - 32px))"
  :mask-closable="!gptBusy" :close-on-esc="!gptBusy" :closable="!gptBusy"
  @update:show="(v) => { if (!v) gptDlg = false; }">
  <n-space vertical :size="12">
    <input ref="gptFileInput" type="file" accept=".json,.jsonl,.txt" multiple
      style="display:none" @change="readGPTFiles"/>
    <n-space align="center">
      <n-button secondary :disabled="gptBusy" @click="gptFileInput.click()">选择文件</n-button>
      <n-text depth="3">支持多份 auth.json、JSON 数组、JSONL 或文本；合计最多 10 MB</n-text>
    </n-space>
    <n-space v-if="gptFiles.length" :size="6">
      <n-tag v-for="(f, i) in gptFiles" :key="i" :closable="!gptBusy"
        @close="gptFiles.splice(i, 1)">{{ f.name }}</n-tag>
    </n-space>
    <n-input v-model:value="gptText" type="textarea" :autosize="{minRows:8,maxRows:18}"
      :disabled="gptBusy"
      :style="MONO"
      placeholder='一行一个 accessToken,或者直接贴 Codex 的 auth.json:&#10;{"tokens":{"access_token":"eyJ...","refresh_token":"...","id_token":"eyJ..."},"last_refresh":"2026-..."}&#10;也接受 JSON 数组 [{"access_token":"eyJ..."}, ...]'/>
    <n-checkbox v-model:checked="gptForce" :disabled="gptBusy">
      覆盖已有账号（默认跳过；仅需更新凭据时勾选）
    </n-checkbox>
    <n-text depth="3" style="font-size:11.5px">
      自动提取邮箱、套餐与账号 ID，支持 Codex / ChatGPT session / sub2api 导出格式。
      凭据保存到 bit-api 账号数据库，由本站自动续期、轮换和直连 GPT。
      导入成功后请点 gpt 渠道「测试」确认可用。
    </n-text>
    <n-alert v-if="gptError" type="error" :bordered="false">{{ gptError }}</n-alert>
    <n-alert v-if="gptResult" :type="gptResult.failed === gptResult.total ? 'error' : gptResult.failed ? 'warning' : 'success'"
      :bordered="false" :show-icon="false">
      共 {{ gptResult.total }} 条:新增 {{ gptResult.imported }} · 更新 {{ gptResult.updated }}
      · 跳过 {{ gptResult.skipped }} · 失败 {{ gptResult.failed }}
      <div v-if="gptResult.items && gptResult.items.length"
        style="margin-top:8px;max-height:220px;overflow:auto" :style="MONO">
        <div v-for="it in gptResult.items" :key="it.index" style="font-size:12px">
          #{{ it.index }} {{ it.name || '' }} · {{ gptAction(it.action) }}
          <span v-if="it.message" style="opacity:.75">— {{ it.message }}</span>
        </div>
      </div>
    </n-alert>
    <n-alert v-if="gptResult && gptResult.warnings && gptResult.warnings.length"
      type="warning" :bordered="false" title="导入提示">
      <div style="max-height:180px;overflow:auto;font-size:12px">
        <div v-for="(w, i) in gptResult.warnings" :key="i">#{{ w.index }} {{ w.name || '' }}：{{ w.message }}</div>
      </div>
    </n-alert>
  </n-space>
  <template #footer><n-space justify="end">
    <n-button :disabled="gptBusy" @click="gptDlg = false">关闭</n-button>
    <n-button type="primary" :loading="gptBusy" @click="doGPTImport">导入</n-button>
  </n-space></template>
</n-modal>

<ChannelTests v-if="testDlg" :plan="testDlg" :start-immediately="testDlg.bulk && !testDlg.batch" @close="closeTest"/>`,
  };

  /* ---------------- tab 日志:全站用量明细 ---------------- */

  const hasInjectedId = id => typeof id === "string" && /[^\s\u0085]/u.test(id);
  function usageAccount(row) {
    if (row.upstream_account_id != null) return "库存 #" + row.upstream_account_id;
    const id = row.injected_account_id;
    if (hasInjectedId(id)) return "注入 #" + (/[\s\u0085"\\]/u.test(id) ? JSON.stringify(id) : id);
    return "未记录";
  }

  const UpstreamCache = {
    props: ["filters"], emits: ["close","inspect"], components: { Load },
    setup(props, { emit }) {
      const result = ref(null), channel = ref(props.filters.channel || null);
      const { signal, currentSession } = P.usePageSession(() => { result.value = null; });
      const state = useFetch(() => api("GET","/admin/usage/cache/upstreams"+qs(props.filters,{keepAll:true}),
        undefined,{signal, timeout:20000}), data => {
          if (!currentSession()) return;
          for (const row of data.items) P.restoreRecordIds(row, ["upstream_account_id"]);
          result.value = data;
        });
      const rows = computed(() => {
        const items = result.value?.items || [];
        if (channel.value) return items.filter(r => r.channel === channel.value);
        const channels = new Map();
        for (const item of items) {
          const row = channels.get(item.channel) || {channel:item.channel, allAccounts:true, requests:0, reported:0,
            cache_read_tokens:0, total_input_tokens:0};
          for (const k of ["requests","reported","cache_read_tokens","total_input_tokens"]) row[k] += Number(item[k] || 0);
          channels.set(row.channel,row);
        }
        return [...channels.values()].sort((a,b) => b.requests-a.requests);
      });
      const page = ref(1);
      watch(channel, () => { page.value = 1; });
      const rate = r => r.total_input_tokens ? 100*r.cache_read_tokens/r.total_input_tokens : null;
      const percent = r => rate(r)==null ? "—" : fmt(rate(r),2)+"%";
      const rowKey = r => channel.value ? usageAccount(r) : r.channel;
      const count = key => r => r.reported ? nf(r[key]) : "—";
      const link = (text, click) => h(naive.NButton,{text:true,type:"primary",onClick:click},()=>text);
      const columns = computed(() => [
        {title:channel.value?"上游账号":"渠道", key:"source", minWidth:144, fixed:"left",
          render:r=>channel.value ? usageAccount(r) :
            link(r.channel,()=>{channel.value=r.channel;})},
        {title:"读取命中率",key:"rate",width:126,align:"right",sorter:(a,b)=>(rate(a)??-1)-(rate(b)??-1),
          render:r=>rate(r)==null ? muted("—") : h("strong",MONO_ATTR,percent(r))},
        {title:"有效上报 / 成功",key:"reported",width:152,align:"right",render:r=>nf(r.reported)+" / "+nf(r.requests)},
        {title:"命中 Token",key:"cache_read_tokens",width:130,align:"right",render:count("cache_read_tokens")},
        {title:"计入输入 Token",key:"total_input_tokens",width:148,align:"right",render:count("total_input_tokens")},
        {title:"操作",key:"action",width:102,align:"right",render:r=>link("查看记录",()=>emit("inspect",r,result.value))},
      ]);
      return {...state, result, channel, columns, rows, absTime, compact:useCompactList(), page, nf, percent, account:usageAccount, rowKey};
    },
    template: `
<n-modal :show="true" preset="card" title="上游缓存命中率" style="width:min(900px,96vw)" @update:show="v=>{if(!v)$emit('close')}">
  <Load :loading="loading" :error="error" :on-retry="reload">
    <n-space vertical :size="14" v-if="result">
      <div class="admin-split">
        <div class="record-actions">
          <n-button v-if="channel && !filters.channel" text type="primary" @click="channel=null">全部渠道</n-button>
          <strong>{{channel ? channel+' · 上游账号' : '按渠道汇总'}}</strong>
        </div>
        <n-text depth="3">{{filters.since?'':'近 24 小时 · '}}{{absTime(result.since)}} 至 {{absTime(result.until)}}</n-text>
      </div>
      <div v-if="compact && rows.length" class="admin-mobile-list">
        <article v-for="r in rows.slice((page-1)*6,page*6)" :key="rowKey(r)">
          <div class="admin-split">
            <strong v-if="channel" style="overflow-wrap:anywhere">{{account(r)}}</strong>
            <n-button v-else text type="primary" @click="channel=r.channel">{{r.channel}}</n-button>
            <strong>命中率 {{percent(r)}}</strong>
          </div>
          <small v-if="r.reported">命中 {{nf(r.cache_read_tokens)}} / {{nf(r.total_input_tokens)}} 个输入 Token</small>
          <div class="admin-split">
            <span>有效上报 {{nf(r.reported)}} / 成功 {{nf(r.requests)}}</span>
            <n-button text type="primary" @click="$emit('inspect',r,result)">查看记录</n-button>
          </div>
        </article>
        <n-pagination v-if="rows.length>6" v-model:page="page" :page-size="6" :item-count="rows.length" simple/>
      </div>
      <n-data-table v-else-if="rows.length" :key="channel" :columns="columns" :data="rows" size="small" :bordered="false"
        :row-key="rowKey" :scroll-x="802" :max-height="380" :pagination="rows.length>10?{pageSize:10}:false" />
      <n-empty v-else description="当前筛选范围内没有成功的上游请求"/>
      <n-text depth="3">命中率 = 缓存读取 Token ÷ 同批请求的总输入 Token。仅统计成功且上报有效读取量的请求，包含明确上报的 0。缺少数据时显示 —。{{channel?'':'点击渠道名查看各账号。'}}</n-text>
    </n-space>
  </Load>
</n-modal>`,
  };

  const Logs = {
    components: { Load, Pills, AdminIntro, UpstreamCache },
    setup() {
      const rows = ref([]);
      const total = ref(0);
      const chans = ref([]);
      const hash = location.hash, saved = window.history?.state?.logPosition;
      const route = saved ? new URLSearchParams(saved.query) : adminParams(), totals = ref({});
      const saveLogPosition = Vue.inject("saveLogPosition",null);
      const logQuery = Vue.inject("logQuery",null), openLogSection = Vue.inject("openLogSection",null);
      Vue.inject("privateLogFilters",null)?.()?.forEach((v,k)=>route.set(k,v));
      Vue.onUnmounted(()=>{ if (logQuery) logQuery.value = null; });
      const errorsOnly = route.get("section") === "errors", analysis = route.get("section") === "analysis";
      const withCheckins = !errorsOnly && !analysis;
      const recordTypes = [
        {label:"全部记录",value:"true"}, {label:"仅调用",value:"false"}, {label:"仅签到",value:"only"},
      ];
      const title = errorsOnly ? "异常调用" : analysis ? "模型调用分析" : "调用日志";
      const modelRows = ref([]), modelCount = computed(() => modelRows.value[0]?.model_count || 0);
      const sortChoices = [
        {value:"tokens",label:"Token 数"}, {value:"requests",label:"调用次数"},
        {value:"failed",label:"异常次数"}, {value:"actual_cost",label:"计量费用"},
      ];
      const sort = ref(sortChoices.find(o=>o.value===route.get("analysis_sort"))?.value || "tokens");
      const linkedReason = route.get("end_reason");
      const ranges = [{label:"全部时间",h:0},{label:"近 1 小时",h:1},{label:"近 24 小时",h:24},{label:"近 7 天",h:168},{label:"近 30 天",h:720},{label:"近 90 天",h:2160}];
      const live=ref({}),auto=ref(false),advanced=ref(false);
      const searchFields={mode:"计费方式",policy:"结算方式",group_id:"分组 ID",account_id:"上游账号 ID",
        injected_account_id:"注入账号 ID",account_source:"上游账号未记录",stream:"请求类型",
        effort:"思考等级",resolution:"图片分辨率",min_cost:"最低费用 ($)",max_cost:"最高费用 ($)",min_tokens:"最少 Token",
        max_tokens:"最多 Token",min_ms:"总耗时大于 (ms)",max_ms:"总耗时上限 (ms)",min_first_ms:"首字大于 (ms)",max_first_ms:"首字上限 (ms)"};
      const withCodes = list => list.map(({ label, value }) => ({ label: label + "(" + value + ")", value }));
      const choices={mode:withCodes([...MODE_OPTS,{value:"unmetered",label:MODE.unmetered}]),policy:[...withCodes(POLICY_OPTS),{value:"subscription",label:"订阅套餐"}],
        stream:[{value:true,label:"流式"},{value:false,label:"非流式"}],
        resolution:["1K","2K","4K"].map(value=>({label:value,value})),
        effort:["none","minimal","low","medium","high","xhigh","max"].map(value=>({label:value,value}))};
      const preset = ref(ranges.find(r=>r.h===Number(route.get("hours")))?.h || 0);
      const latency = [
        {label:"全部耗时",value:"all"}, {label:"总耗时 > 10 秒",value:"slow_ms",ms:10000},
        {label:"总耗时 > 25 秒",value:"very_slow",ms:25000}, {label:"首字 > 1.5 秒",value:"first_ms",ms:1500},
        {label:"首字 > 5 秒",value:"late",ms:5000},
      ];
      const duration = ms => ms == null ? "—" : ms<1000 ? Math.round(ms)+" ms" : (ms/1000).toFixed(2)+" s";
      const threshold = ref(latency.find(t=>t.value===route.get("latency"))?.value || "all");
      const empty = () => ({ ...Object.fromEntries(Object.keys(searchFields).map(k=>[k,null])),selectedInjection:null,
        recordType:"true",keyword:"",client_ip:"",reason:errorsOnly?"failed":null,email:"",model:"",modelMatch:null,
        channel:null,span:null,failover:false,switched_from:null,uid:"",rid:"",keyId:"" });
      const accountFields = ["account_id","injected_account_id","account_source"];
      const linkedAccount = Object.fromEntries(accountFields.map(k=>[k,route.get(k)]));
      const f = reactive({...empty(),model:route.get("model") || "",modelMatch:route.get("model_match"),channel:route.get("channel") || null,
        recordType:recordTypes.find(o=>o.value===route.get("include_checkins"))?.value || "true",
        group_id:route.get("group_id"),failover:route.get("failover")==="1",switched_from:route.get("switched_from"),
        reason:errorsOnly && (!linkedReason || linkedReason==="done") ? "failed" : linkedReason || null,
        uid:route.get("user_id") || "", email:route.get("email") || "", keyword:route.get("keyword") || "",client_ip:route.get("client_ip") || "",
        ...linkedAccount, selectedInjection:linkedAccount.injected_account_id,
        rid:route.get("request_id") || "",keyId:route.get("api_key_id") || ""});
      const checkinsOnly = computed(()=>withCheckins && f.recordType==="only");
      let deferred = false;
      const metrics = P.usePollingGet(15000, () => {
        if (deferred || auto.value) refreshMetrics(!deferred);
      });
      async function refreshMetrics(light = false) {
        if (checkinsOnly.value) return;
        deferred = document.hidden;
        if (deferred) return;
        try {
          const result = await metrics.read("/admin/usage/metrics" + (light ? "?light=true" : ""));
          if (result !== undefined) live.value = { ...live.value, ...result };
        } catch {
          if (light) auto.value = false;
          else live.value = {};
        }
      }
      Vue.onMounted(() => refreshMetrics());
      watch(checkinsOnly, only => {
        if (only) { metrics.cancel(); live.value = {}; }
        else refreshMetrics();
      });
      for (const field of ["mode","policy","effort","resolution","stream"]) {
        f[field] = choices[field].find(o=>String(o.value)===route.get(field))?.value ?? null;
      }
      for (const field of ["min_cost","max_cost","min_tokens","max_tokens","min_ms","max_ms","min_first_ms","max_first_ms"]) {
        const value = route.get(({min_ms:"slow_ms",min_first_ms:"first_ms"})[field] || field);
        if (value) f[field] = Number(value);
      }
      const setAccount = (field, value, fromCache = false) => {
        f.selectedInjection = fromCache ? value : null;
        for (const k of accountFields) f[k] = k === field ? value : null;
      };
      const accountFilter = computed(() => accountFields.some(k=>f[k]) ?
        usageAccount({upstream_account_id:f.account_id || null, injected_account_id:f.injected_account_id || null}) : "");
      // 链接和缓存行可指向历史原文。手输按原值校验，裁剪空格可能命中另一个账号。
      const callFilters = () => ({
        ...(analysis ? {analysis:"model", analysis_sort:sort.value} : {}),
        ...Object.fromEntries(Object.keys(searchFields).filter(k=>!["min_ms","min_first_ms"].includes(k))
          .map(k=>[k,k !== "injected_account_id" && typeof f[k] === "string" ? f[k].trim() : f[k]])),
        client_ip:f.client_ip?.trim(),request_id:f.rid?.trim(),api_key_id:f.keyId?.trim(),
        model:f.modelMatch==="exact"?f.model:(f.model || "").trim(),model_match:f.modelMatch,channel:f.channel,
        end_reason:errorsOnly && (!f.reason || f.reason==="done") ? "failed" : f.reason,
        failover:f.failover ? 1 : null,switched_from:f.switched_from,
        slow_ms:["slow_ms","very_slow"].includes(threshold.value) ? latency.find(t=>t.value===threshold.value).ms : f.min_ms,
        first_ms:["first_ms","late"].includes(threshold.value) ? latency.find(t=>t.value===threshold.value).ms : f.min_first_ms,
      });
      const sharedFilters = () => ({
        keyword:f.keyword?.trim(),email:f.email?.trim(),user_id:f.uid?.trim(),
        since:f.span ? Math.floor(f.span[0] / 1000) : null,
        until:f.span ? Math.ceil(f.span[1] / 1000) : null,
      });
      const params = () => {
        const shared = sharedFilters();
        if (checkinsOnly.value) return {...shared,include_checkins:"only"};
        const calls = callFilters();
        // 指定模型、密钥等调用条件后，无需查询签到流水。
        if (withCheckins && (f.recordType==="false" || !qs(calls,{keepAll:true}))) calls.include_checkins=f.recordType;
        return {...shared,...calls};
      };
      if (route.has("since") && route.has("until")) {
        f.span = [Number(route.get("since"))*1000, Number(route.get("until"))*1000];
        preset.value = preset.value || null;
      } else if (preset.value) f.span = [Date.now()-preset.value*3600000,Date.now()];
      const s = P.UI.useUsageQuery({
        site: true, params, rows, total, position:saved,
        validate: values => {
          if (f.span && (!f.span.every(t=>Number.isFinite(new Date(t).getTime()) && t>=0) || f.span[0]>=f.span[1])) return "请选择有效的时间范围";
          if (Object.values(values).some(v=>typeof v==="number" && (!Number.isFinite(v) || v<0))) return "请输入有效的筛选数值";
          if (values.user_id && !P.isRecordId(values.user_id)) return "请输入有效的用户 ID";
          if (values.api_key_id && !P.isRecordId(values.api_key_id)) return "请输入有效的密钥 ID";
          if (values.switched_from && P.userIdValue(values.switched_from)==null) return "切出账号编号无效";
          if (accountFields.filter(k=>values[k]).length > 1 || (values.account_source && values.account_source !== "unknown")) {
            return "上游账号筛选条件无效或冲突";
          }
          for (const field of ["group_id","account_id","injected_account_id"]) {
            const value = values[field];
            if (field === "injected_account_id" && value === f.selectedInjection) {
              if (value != null && !hasInjectedId(value)) return "请输入有效的" + searchFields[field];
              continue;
            }
            if (value && (!P.isRecordId(value) || (field === "group_id" && (value === "0" || value.startsWith("-"))))) {
              return "请输入有效的" + searchFields[field];
            }
          }
          for (const [low, high] of [["min_tokens","max_tokens"],["min_cost","max_cost"],
            ["slow_ms","max_ms"],["first_ms","max_first_ms"]]) {
            if (values[high] != null && values[low] != null && values[high] < values[low]) return "筛选上限不能小于下限";
          }
        },
        apply: (result, _keys, submitted) => {
          if (submitted.include_checkins==="only" && result.checkin_count!==result.total) {
            throw new Error("签到记录响应不完整，请重试");
          }
          if (analysis) {
            const models = result.by_model;
            if (!Array.isArray(models) || (result.total > 0 && !result.offset && !models.length) ||
                (models.length && (!Number.isSafeInteger(models[0].model_count) ||
                models.length !== Math.min(result.limit, models[0].model_count-result.offset)))) {
              throw new Error("模型调用分析响应不完整，请重试");
            }
            modelRows.value = models;
          }
          rows.value = result.logs.map(x => {
            const identity = {email:x.user_id<0 ? "历史主体 #"+String(x.user_id).slice(1) : x.email || ("#" + x.user_id),
              userId:x.user_id,ledgerId:x.ledger_id,display:x.display_name};
            if (x.record_type==="checkin") return {...identity,id:x.id,t:x.created_at,checkin:true,reward:x.ledger_amount};
            return {...normUsage(x,x.key_name ? {[x.api_key_id]:x.key_name} : null),...identity,
              snapshot:x.pricing_snapshot||{},accountId:x.upstream_account_id,accountName:usageAccount(x),accountCost:x.account_cost};
          });
          totals.value = result.totals || {};
          // 仅记住已成功读取的查询。请求期间输入的草稿不能改变后退和下钻范围。
          if (location.hash === hash && logQuery) {
            logQuery.value = logFilters(null,submitted);
            saveLogPosition?.(logQuery.value,result,submitted.analysis_sort);
          }
        },
      });
      const { query } = s;
      // 用完整筛选范围的统计，不能从当前页行数推算。窄化后不沿用旧范围的次数。
      const reasons = computed(() => {
        const labels = new Map(Object.entries(END_TEXT));
        labels.set("first_output_timeout","首帧超时");
        const counts = totals.value.end_reasons || {};
        for (const value of [...Object.keys(counts), f.reason]) {
          if (value && value!=="failed" && !labels.has(value)) labels.set(value,value);
        }
        if (errorsOnly) labels.delete("done");
        const options = [{value:"failed",label:"全部异常", count:f.reason==="failed"?totals.value.failed:null}];
        for (const [value,label] of labels) options.push({value,label,count:counts[value]});
        return options;
      });
      const quickReasons = computed(() => reasons.value.filter(r =>
        r.value==="failed" || r.value===f.reason || (f.reason==="failed" && r.count>0)));
      // 空字符串和 failed 是接口保留值，不能当作可单独筛选的历史原因。
      const unfilterable = computed(() => {
        const counts = totals.value.end_reasons;
        return (counts?.[""] || 0) + (counts?.failed || 0);
      });
      const pickReason = value => {
        if (!s.ready.value || value===f.reason || !quickReasons.value.some(r=>r.value===value)) return;
        f.reason=value;
        return query();
      };
      const channelError = ref(false);
      Vue.onMounted(async () => {
        try { chans.value = (await api("GET","/admin/channels?view=routing")).channels; }
        catch (_) { channelError.value = true; }
      });
      const selectRange = hours => {
        const now = Date.now();
        preset.value = hours;
        f.span = hours ? [now - hours * 3600000,now] : null;
        query();
      };
      const reset = () => { Object.assign(f,empty()); threshold.value="all"; preset.value = 0; sort.value="tokens"; query(); };
      const chanOpts = computed(() => chans.value.map(c => ({ label:c.name,value:c.name })));
      const focusUser = r => { f.uid = String(r.userId); f.email = ""; query(); };
      const cacheFilters = ref(null);
      watch(s.ready, ready => { if (!ready) cacheFilters.value = null; });
      const inspectCache = (row, range) => {
        cacheFilters.value = null;
        f.channel = row.channel;
        if (!row.allAccounts) {
          if (row.upstream_account_id != null) setAccount("account_id", String(row.upstream_account_id));
          else if (hasInjectedId(row.injected_account_id)) setAccount("injected_account_id", row.injected_account_id, true);
          else setAccount("account_source", "unknown");
        }
        f.span = [range.since*1000, range.until*1000];
        preset.value = null;
        f.reason = "done";
        return query();
      };
      const cols = usageColumns(s.openDetail, focusUser, s.ready, s.copyId, withCheckins);
      const rowClass = r => !r.checkin && !r.ok ? "row-err" : "";
      const moreCount = computed(() => ["uid","email","keyId","client_ip",...Object.keys(searchFields)]
        .filter(key => f[key] != null && f[key] !== "").length);
      const poolLink = (channel,id) => channel && P.userIdValue(id) != null
        ? adminLink("pool",{channel,account_id:id}) : null;
      const modelLink = row => adminLink("models",{model:row.model,
        ...(P.userIdValue(row.snapshot.group_id)!=null ? {group_id:row.snapshot.group_id} : {})});
      const logFilters = (row, values=params()) => {
        const { analysis, analysis_sort, ...filters } = values;
        // 保留快捷标签与当次查询的实际时间边界。耗时预设不能再填入高级筛选，
        // 否则切回“全部耗时”后仍会按隐藏的阈值过滤。
        if (preset.value && f.span && filters.since===Math.floor(f.span[0]/1000) &&
            filters.until===Math.ceil(f.span[1]/1000)) filters.hours=preset.value;
        const selected = latency.find(t=>t.value===threshold.value);
        const field = ["slow_ms","very_slow"].includes(threshold.value) ? "slow_ms" : "first_ms";
        if (selected?.ms && filters[field]===selected.ms) {
          filters.latency = selected.value;
          delete filters[field];
        }
        if (row) Object.assign(filters,{model:row.model,model_match:row.model==null?"missing":"exact"});
        return new URLSearchParams(qs(filters,{keepAll:true}));
      };
      const modelLogs = (row, failures=false) => {
        if (!s.ready.value || (row && !modelRows.value.includes(row))) return;
        openLogSection(failures ? "admin?tab=logs&section=errors" : "admin?tab=logs",logFilters(row));
      };
      const copyDiagnostic = r => copy(JSON.stringify({
        request_id:r.rid, upstream_request_id:r.upstreamRid, model:r.model, channel:r.channel,
        end_reason:r.snapshot.end_reason, http_status:r.snapshot.http_status, duration_ms:r.ms,
        upstream_http_status:r.snapshot.upstream_http_status,
      }, null, 2), "已复制诊断摘要", () => s.ready.value && s.detail.value === r);
      return Object.assign({title,analysis,errorsOnly,reasons,quickReasons,unfilterable,pickReason,sort,sortChoices,modelRows,modelCount,modelLogs,
        walletLink:computed(()=>window.BitPortalPages.settlementLink(s.detail.value,true)),
        copyDiagnostic,advanced,moreCount,searchFields,choices,live,auto,refreshMetrics,rows,total,totals,f,chanOpts,channelError,rowClass,adminLink,poolLink,modelLink,
        ...P.UI.usageLayout(cols,true,checkinsOnly), cacheFilters, params, inspectCache, setAccount, accountFilter,
        withCheckins, recordTypes, checkinsOnly, cacheParams:()=>({...sharedFilters(),...callFilters()}),
        ranges,preset,selectRange,latency,threshold,duration,compact:useCompactList(),
        reset, nf, fmt, usd: P.usageAmount, MONO,
        absTime, END_TEXT, tpsOf,
      }, s);
    },
    template: `
<AdminIntro :title="title" :note="analysis?'按筛选范围汇总每个模型。点击异常次数查看对应失败记录。CSV 导出调用明细，单次最多 10,000 条。':withCheckins?'签到奖励显示在备注信息中。统计和 CSV 仅包含调用，单次最多导出 10,000 条。':'核对用量与计量费用，单次最多导出 10,000 条。'"/>
<div class="console-page-stack usage-page">
  <UsageSummary v-if="!checkinsOnly" :totals="totals" :site="live" :error="error"/>
  <RecordPanel :title="analysis?'模型用量排行':errorsOnly?'失败与中断记录':checkinsOnly?'用户签到':'全站记录'">
    <template #tools>
      <div v-if="analysis" class="record-actions">
        <span class="catalog-meta">降序排列</span>
        <n-select aria-label="模型分析排序" class="latency-filter" :value="sort" :options="sortChoices" @update:value="v=>{sort=v;query()}"/>
      </div>
      <UsageColumnPicker v-else-if="!checkinsOnly" :layout="layout"/>
    </template>
    <template #live>
      <div v-if="!checkinsOnly" class="console-live-metrics">
        <MetricsPill label="今日余额计费" :value="live.wallet!=null?usd(live.wallet):'—'"/>
        <MetricsPill label="今日套餐消耗" :value="live.plans!=null?usd(live.plans):'—'"/>
        <MetricsPill label="RPM" tone="rpm" :value="live.rpm?.toFixed(1)??'—'" title="近 5 分钟平均每分钟请求数"/>
        <MetricsPill label="TPM" tone="tpm" :value="live.tpm?.toFixed(1)??'—'" title="近 5 分钟平均每分钟 Token 数"/>
      </div>
      <div class="record-actions">
        <n-button v-if="!checkinsOnly && !errorsOnly && (!f.reason || f.reason==='done')" :disabled="!ready" @click="cacheFilters=cacheParams()">缓存命中率</n-button>
        <n-checkbox v-if="!checkinsOnly" v-model:checked="auto">自动刷新速率</n-checkbox>
        <RefreshButton class="record-refresh" :loading="loading" @refresh="refreshMetrics();reload()"/>
      </div>
    </template>
    <template #filters>
      <div class="admin-split">
        <div class="record-actions"><span class="catalog-meta">时间范围</span>
        <RubberSegment class="admin-segments" label="快捷时间范围">
          <button type="button" v-for="r in ranges" :key="r.h" :aria-pressed="preset===r.h" @click="selectRange(r.h)">{{r.label}}</button>
        </RubberSegment></div>
        <div class="record-actions">
          <n-select v-if="withCheckins" aria-label="记录类型" class="latency-filter" :value="f.recordType" :options="recordTypes" @update:value="v=>{f.recordType=v;query()}"/>
          <n-select v-if="!checkinsOnly" aria-label="耗时筛选" class="latency-filter" :value="threshold" :options="latency" @update:value="v=>{threshold=v;query()}"/>
          <n-select v-if="!checkinsOnly && !errorsOnly" aria-label="调用结果筛选" class="latency-filter" clearable :value="f.reason"
            :options="reasons" placeholder="全部结果" @update:value="v=>{f.reason=v;query()}"/>
          <n-checkbox v-if="!checkinsOnly" :checked="f.failover || !!f.switched_from" @update:checked="v=>{f.failover=v;f.switched_from=null;query()}">发生切换</n-checkbox>
        </div>
      </div>
      <div v-if="!checkinsOnly && !analysis && f.reason && f.reason!=='done'" class="record-actions" style="margin-top:12px">
        <span class="catalog-meta">异常原因</span>
        <RubberSegment class="admin-segments" label="按异常原因筛选">
          <button v-for="r in quickReasons" type="button" :key="r.value" :title="r.label"
            :aria-pressed="f.reason===r.value" :aria-disabled="!ready" @click="pickReason(r.value)">
            <span class="usage-ellipsis" style="max-width:min(14em,48vw)">{{r.label}}</span>
            <template v-if="ready && r.count!=null">{{' '+nf(r.count)+' 次'}}</template>
          </button>
        </RubberSegment>
        <span v-if="ready && unfilterable" class="catalog-meta">其中 {{nf(unfilterable)}} 次历史异常的原因为空或 failed，仅计入全部异常，无法按原值单独筛选。</span>
      </div>
      <div class="admin-query" :class="{'checkin-query':checkinsOnly}" @keyup.enter="query">
        <FilterField label="关键词"><n-input v-model:value="f.keyword" clearable :placeholder="checkinsOnly?'用户名、邮箱':'用户、密钥、ID'"/></FilterField>
        <template v-if="checkinsOnly">
          <FilterField label="用户 ID"><n-input v-model:value="f.uid" clearable placeholder="用户 ID" @update:value="v=>{if(v) f.email=''}"/></FilterField>
          <FilterField label="邮箱"><n-input v-model:value="f.email" clearable placeholder="完整用户邮箱" @update:value="v=>{if(v) f.uid=''}"/></FilterField>
        </template>
        <template v-else>
          <FilterField label="请求 ID"><LookupInput v-model:value="f.rid" :submitted-value="submittedRid" placeholder="完整请求 ID" @search="query"/></FilterField>
          <FilterField label="模型" title="多个模型用逗号分隔，前缀匹配可用 *"><n-input :value="f.model" @update:value="v=>{f.model=v||'';f.modelMatch=null}" clearable placeholder="如 gpt-*"/></FilterField>
          <FilterField label="渠道">
            <n-select :value="f.channel" filterable tag clearable :options="chanOpts" :placeholder="channelError?'输入渠道名':'全部渠道'" @update:value="v=>{f.channel=v;query()}"/>
          </FilterField>
        </template>
        <FilterField label="时间范围" class="period-field">
          <n-date-picker :value="f.span" type="datetimerange" clearable start-placeholder="开始时间" end-placeholder="结束时间"
            @update:value="v=>{f.span=v;preset=v?null:0;query()}"/>
        </FilterField>
        <n-button v-if="!checkinsOnly" :aria-expanded="advanced" @click="advanced=!advanced">{{advanced?'收起筛选':'更多筛选'}}{{moreCount?' · '+moreCount:''}}</n-button>
      </div>
      <div v-if="!checkinsOnly" v-show="advanced" class="maas-advanced" @keyup.enter="query">
        <n-select v-if="errorsOnly" aria-label="异常原因" :value="f.reason" :options="reasons"
          @update:value="v=>{f.reason=v;query()}"/>
        <n-input v-model:value="f.keyId" clearable placeholder="密钥 ID"/>
        <n-input v-model:value="f.email" clearable placeholder="完整用户邮箱" @update:value="v=>{if(v) f.uid=''}"/>
        <n-input v-model:value="f.uid" clearable placeholder="用户 ID" @update:value="v=>{if(v) f.email=''}"/>
        <n-input clearable v-model:value="f.client_ip" placeholder="客户端 IP"/>
        <template v-for="(label,k) in searchFields" :key="k">
          <n-select v-if="choices[k]" clearable v-model:value="f[k]" :placeholder="label" :options="choices[k]"/>
          <n-checkbox v-else-if="k==='account_source'" :checked="f[k]==='unknown'" @update:checked="v=>setAccount(k,v?'unknown':null)">{{label}}</n-checkbox>
          <n-input v-else-if="k==='account_id' || k==='injected_account_id'" clearable :placeholder="label" :value="f[k]"
            @update:value="v=>setAccount(k,v)"><template v-if="k==='account_id'" #prefix>库存</template></n-input>
          <n-input v-else-if="k.endsWith('_id')" clearable :placeholder="label" v-model:value="f[k]"/>
          <n-input-number v-else :min="0" :precision="k.endsWith('_cost')?undefined:0" :show-button="false" clearable :placeholder="label" v-model:value="f[k]"/>
        </template>
      </div>
    </template>
    <template #summary>
      <div class="record-actions">
        <span v-if="!error && withCheckins && (checkinCount || checkinsOnly)">共 <b>{{nf(checkinCount)}}</b> 次签到</span>
        <template v-if="!checkinsOnly">
        <span v-if="!error">共 <b>{{nf(totals.requests)}}</b> 次调用</span>
        <span v-if="analysis && modelCount && !error">{{nf(modelCount)}} 个模型</span>
        <n-tag v-if="f.modelMatch==='missing'" size="small" closable @close="f.modelMatch=null;query()">未记录模型</n-tag>
        <n-tag v-if="!advanced && (f.uid || f.email || f.keyId)" size="small" closable
          @close="f.uid=f.email=f.keyId='';query()">{{[f.uid?'用户 #'+f.uid:f.email,f.keyId?'密钥 #'+f.keyId:''].filter(Boolean).join(' · ')}}</n-tag>
        <n-tag v-if="!advanced && accountFilter" size="small" closable
          @close="setAccount();query()">上游账号 · {{accountFilter}}</n-tag>
        <n-tag v-if="!advanced && f.group_id" size="small" closable
          @close="f.group_id=null;query()">分组 #{{f.group_id}}</n-tag>
        <n-tag v-if="f.switched_from" size="small" closable
          @close="f.switched_from=null;query()">从库存 #{{f.switched_from}} 切出</n-tag>
        <n-button v-if="ready && totals.failed && !errorsOnly" text type="primary" @click="modelLogs(null,true)">异常 {{nf(totals.failed)}} 次</n-button>
        <span v-else-if="!error" :class="{'admin-error':totals.failed}">异常 {{nf(totals.failed)}} 次</span>
        <span v-if="!error" :title="'有效样本 '+nf(totals.frt_samples)+' 条'">平均首字 {{duration(totals.frt_ms)}}</span>
        </template>
        <span v-if="pending" class="admin-warning" role="status">条件已修改，待查询</span>
        <n-button v-if="exactMatch" @click="openDetail(exactMatch)">{{exactMatch.ok?'查看这笔费用':'查看失败原因'}}</n-button>
      </div>
      <QueryActions :loading="loading" :exporting="exporting" :export-disabled="exportDisabled"
        @reset="reset" @query="query" @export="exportCsv"/>
    </template>
    <Load :loading="loading" :error="error" :on-retry="reload">
      <template v-if="analysis">
        <div v-if="modelRows.length" class="admin-records">
          <table class="al-table" aria-label="模型调用分析">
            <colgroup><col style="width:22%"><col span="7"></colgroup>
            <thead><tr><th scope="col">模型</th><th scope="col">调用次数</th><th scope="col">异常次数</th>
              <th scope="col">总 Token</th><th scope="col">计量费用</th><th scope="col">平均首字</th>
              <th scope="col">平均耗时</th><th scope="col">操作</th></tr></thead>
            <tbody><tr v-for="r in modelRows" :key="JSON.stringify(r.model)">
              <td class="al-main"><strong>{{r.model??'未记录模型'}}</strong></td>
              <td data-label="调用次数">{{nf(r.requests)}}</td>
              <td data-label="异常次数">
                <n-button v-if="ready && r.failed" text type="primary" @click="modelLogs(r,true)"
                  :aria-label="(r.model??'未记录模型')+' 的异常调用 '+nf(r.failed)+' 次'">{{nf(r.failed)}}</n-button>
                <span v-else>{{nf(r.failed)}}</span>
              </td>
              <td data-label="总 Token">{{nf(r.tokens)}}</td><td data-label="计量费用">{{usd(r.actual_cost)}}</td>
              <td data-label="平均首字">{{duration(r.frt_ms)}}</td><td data-label="平均耗时">{{duration(r.avg_ms)}}</td>
              <td class="al-act"><n-button v-if="ready" text type="primary" @click="modelLogs(r)">查看日志</n-button></td>
            </tr></tbody>
          </table>
        </div>
        <n-empty v-else-if="!loading" description="当前范围内没有模型调用">
          <template #extra><n-button @click="total?jump(1):reset()">{{total?'返回第一页':'重置筛选'}}</n-button></template>
        </n-empty>
      </template>
      <UsageTable v-else :rows="rows" :cols="cols" :width="tableWidth" :row-class="rowClass"
        :empty-text="checkinsOnly?'没有匹配的签到记录':withCheckins && f.recordType==='true'?'没有匹配的记录':''" @reset="reset"/>
      <RecordPager v-if="analysis?modelCount:total" :total="analysis?modelCount:total" :page="page" :size="pageSize" :sizes="[50,100,200,500]" @jump="jump" @resize="resize"/>
    </Load>
  </RecordPanel>
</div>
<UpstreamCache v-if="cacheFilters" :filters="cacheFilters" @close="cacheFilters=null" @inspect="inspectCache"/>
<n-drawer class="usage-drawer" :show="!!detail" width="min(440px, 100vw)" placement="right"
  @update:show="(v) => { if (!v) detail = null; }">
  <n-drawer-content v-if="detail" title="请求详情" closable>
    <n-space vertical :size="12">
      <div class="admin-related">
        <a v-if="poolLink(detail.channel,detail.accountId)" :href="poolLink(detail.channel,detail.accountId)">上游账号 #{{detail.accountId}}</a>
        <a v-if="detail.userId>0" :href="adminLink('users',{user_id:detail.userId})">用户 #{{detail.userId}}</a>
        <a v-if="walletLink" :href="walletLink">查看调用结算</a>
        <a v-if="detail.channel" :href="adminLink('pool',{section:'channels',channel:detail.channel})">渠道配置</a>
        <a v-if="detail.model && detail.model!=='—'" :href="modelLink(detail)">模型与定价</a>
        <a v-if="detail.keyId" :href="adminLink('logs',{api_key_id:detail.keyId,user_id:detail.userId})">同一密钥</a>
      </div>
      <n-alert v-if="!detail.ok" type="error" :bordered="false" :show-icon="false"
        title="失败原因">{{ detail.failure }}</n-alert>
      <n-descriptions :column="1" label-placement="left" size="small"
        :label-style="{opacity:.62,width:'84px',whiteSpace:'nowrap'}">
        <n-descriptions-item label="时间"><span :style="MONO">{{ absTime(detail.t) }}</span></n-descriptions-item>
        <n-descriptions-item label="请求 IP"><span :style="MONO">{{ detail.ip || '未记录' }}</span></n-descriptions-item>
        <n-descriptions-item label="用户">{{ detail.email }} (#{{ detail.userId }})</n-descriptions-item>
        <n-descriptions-item label="密钥">{{ detail.key }}</n-descriptions-item>
        <n-descriptions-item label="调用归属">{{ detail.project }}</n-descriptions-item>
        <n-descriptions-item label="分组">{{detail.snapshot.group_name||'—'}} {{detail.snapshot.group_id?'#'+detail.snapshot.group_id:''}}</n-descriptions-item>
        <n-descriptions-item label="入站端点">{{detail.endpoint||'—'}} · {{detail.stream?'流式':'非流式'}}</n-descriptions-item>
        <n-descriptions-item label="上游端点">{{detail.upstreamEndpoint||'—'}}</n-descriptions-item>
        <n-descriptions-item v-if="detail.upstreamStatus" label="上游状态">HTTP {{detail.upstreamStatus}}</n-descriptions-item>
        <n-descriptions-item label="上游 ID"><button v-if="detail.upstreamRid" class="log-id" type="button" @click="copyUpstream" title="复制上游 ID">{{detail.upstreamRid}}<Ic name="copy" :size="14"/></button><span v-else>—</span></n-descriptions-item>
        <n-descriptions-item label="User-Agent"><span class="log-agent-full">{{detail.agent||'—'}}</span></n-descriptions-item>
        <n-descriptions-item label="上游账号">{{detail.accountName}} {{detail.accountCost!=null?' · '+usd(detail.accountCost):''}}</n-descriptions-item>
        <n-descriptions-item v-if="detail.snapshot.resolution" label="分辨率">{{detail.snapshot.resolution}} · {{detail.units}} 张</n-descriptions-item>
        <n-descriptions-item v-if="detail.snapshot.context_min!=null" label="上下文">{{detail.snapshot.context_min}} – {{detail.snapshot.context_max??'不限'}} Token</n-descriptions-item>
        <n-descriptions-item v-if="detail.snapshot.reasoning_effort" label="思考等级">{{detail.snapshot.reasoning_effort}} × {{detail.snapshot.effort_multiplier??1}}</n-descriptions-item>
        <n-descriptions-item v-if="detail.snapshot.time_window" label="时段">{{detail.snapshot.time_window}} × {{detail.snapshot.time_multiplier}}</n-descriptions-item>
        <n-descriptions-item v-if="detail.snapshot.attempts?.length" label="调度记录">
          <div v-for="(a,i) in detail.snapshot.attempts" :key="i">
            {{i+1}}. {{a.channel||'—'}}
            <a v-if="a.injected===false && poolLink(a.channel,a.id)" class="console-text-link" :href="poolLink(a.channel,a.id)">库存 #{{a.id}}</a>
            <span v-else-if="a.injected">注入 #{{a.id}}</span>
            · {{a.reason || (a.status?'HTTP '+a.status:END_TEXT[a.result]||a.result||'—')}}
          </div>
        </n-descriptions-item>
        <n-descriptions-item v-if="detail.perReq && detail.units!=null" label="按次计量">{{detail.units}} 份<template v-if="detail.perPrice!=null"> × {{usd(detail.perPrice)}}</template></n-descriptions-item>
        <n-descriptions-item label="余额流水">
          <a v-if="detail.ledgerId" :href="adminLink('ledger',{user_id:detail.userId,entry_id:detail.ledgerId})" class="console-text-link">{{detail.ledger}}</a>
          <span v-else>{{detail.ledger}}</span>
        </n-descriptions-item>
        <n-descriptions-item v-if="detail.mode!=='unmetered'" label="价目来源">{{ detail.source || '未记录' }}</n-descriptions-item>
        <n-descriptions-item label="模型 / 渠道"><code :style="MONO">{{ detail.model }}</code> · {{ detail.channel || '—' }}</n-descriptions-item>
        <n-descriptions-item label="请求 ID"><span :style="MONO" style="font-size:12px">{{ detail.rid || '—' }}</span></n-descriptions-item>
        <n-descriptions-item label="Token">输入 {{ detail.i == null ? '未记录' : nf(detail.i) }} · 输出 {{ detail.o == null ? '未记录' : nf(detail.o) }}
          · 计量 {{ detail.tokenSource || '—' }}</n-descriptions-item>
        <n-descriptions-item v-for="part in detail.imageParts" :key="part.name" :label="part.name">{{ nf(part.count) }} Token · {{usd(part.price)}} /M</n-descriptions-item>
        <n-descriptions-item label="缓存读取">{{ detail.cacheRead == null ? detail.cacheMissing : nf(detail.cacheRead) }}</n-descriptions-item>
        <n-descriptions-item label="缓存写入">{{ detail.cacheWrite == null ? detail.cacheMissing : nf(detail.cacheWrite) }}</n-descriptions-item>
        <n-descriptions-item v-for="part in detail.writeTiers" :key="part.label" :label="part.label">
          {{ nf(part.tokens) }} token<span v-if="part.price != null"> · {{ usd(part.price) }} /M</span></n-descriptions-item>
        <n-descriptions-item v-if="detail.cacheWriteUnclassified" label="写入 · 未分档">
          {{ nf(detail.cacheWriteUnclassified) }} token · 基础写入价</n-descriptions-item>
        <n-descriptions-item v-if="detail.cacheWriteTTLValid === false" label="写入分档">
          上游分档不完整或合计不符，按合计和基础写入价结算</n-descriptions-item>
        <n-descriptions-item v-if="detail.snapshot.cache_read_field" label="读取字段">{{detail.snapshot.cache_read_field}}</n-descriptions-item>
        <n-descriptions-item v-if="detail.legacyCache" label="历史缓存">
          合计 {{ nf(detail.cache) }} token，未保存读写明细</n-descriptions-item>
        <n-descriptions-item label="费用">计量 {{ usd(detail.cost) }} · 原价 {{ usd(detail.list) }}
          <template v-if="detail.ratio != null && detail.ratio !== 1"> · 倍率 {{ detail.ratio }}x</template>
        </n-descriptions-item>
        <n-descriptions-item v-if="detail.switchSubsidy>0" label="切号缓存补贴">
          补贴前 {{usd(detail.beforeSubsidy)}} · 抵扣 {{usd(detail.switchSubsidy)}} · 差额涉及 {{nf(detail.switchTokens)}} Token
        </n-descriptions-item>
        <n-descriptions-item label="总耗时">{{duration(detail.ms || null)}}</n-descriptions-item>
        <n-descriptions-item :label="detail.fallbackFirst?'完整响应':'首字延迟'">{{duration(detail.frt)}}
          <template v-if="detail.fallbackFirst"> · 非流式，使用总耗时</template>
          <template v-if="tpsOf(detail)"> · {{ tpsOf(detail) }} t/s</template>
        </n-descriptions-item>
        <n-descriptions-item v-if="detail.mode==='unmetered'" label="计费模式">未计量，不扣费</n-descriptions-item>
        <n-descriptions-item v-else label="策略 / 模式">{{ detail.policy || '—' }} / {{ detail.mode }}
          <template v-if="detail.tier === 'long'"> · 长上下文档</template></n-descriptions-item>
      </n-descriptions>
      <div class="record-actions">
        <n-button size="small" secondary @click="copyRid">复制请求 ID</n-button>
        <n-button size="small" secondary @click="copyDiagnostic(detail)">复制诊断摘要</n-button>
      </div>
    </n-space>
  </n-drawer-content>
</n-drawer>`,
  };

  /* ---------------- tab 模型状态 ---------------- */



  const Referrals = {
    components:{Load,AdminIntro,AdminEditor},
    setup(){
      const {triggerName}=window.BitCommerce;
      const base="/admin/checkout/referrals", params=adminParams();
      const {signal,currentSession}=P.usePageSession();
      const sections={defaults:"全站规则",users:"专属返利",records:"返利记录"};
      const tabs={tasks:"固定奖励",rebates:"充值返利",rules:"规则版本"};
      const tab=ref(Object.hasOwn(sections,params.get("section"))?params.get("section"):"defaults");
      let direct=tab.value==="users" ? P.userIdValue(params.get("user_id")) : null;
      const viewing=ref("tasks"), q=ref(direct?"#"+direct:""), customOnly=ref(false), owner=ref(null), page=ref(1);
      const data=ref({}), users=ref([]), count=ref(0), editing=ref(null), busy=ref(false), fault=ref("");
      const restoreUser = user => {
        P.restoreRecordIds(user, ["id"]);
        P.restoreRecordIds(user.terms, ["revision"]);
      };
      const state=useFetch(async()=>{
        const offset=(page.value-1)*20, filter={view:viewing.value,owner:owner.value?.trim(),offset};
        if (tab.value === "records" && filter.owner && !P.userIdValue(filter.owner)) throw new Error("请输入有效的邀请人 ID");
        // 直达链接和 #编号都按用户编号精确查询，避免误选邮箱中含相同数字的用户。
        const query=q.value?.trim()||"";
        const exact=query.startsWith("#") ? P.userIdValue(query.slice(1)) : null;
        const criteria=exact ? {owner:exact,custom_only:customOnly.value||null} : {q:query,custom_only:customOnly.value,offset};
        return Promise.all([api("GET",base+qs(tab.value==="records"?filter:{}),undefined,{signal}),tab.value==="users"?
          api("GET",base+"/users"+qs(criteria),undefined,{signal}):null]);
      },([rules,people])=>{
        if(!currentSession())return;
        for (const row of rules.items) P.restoreRecordIds(row, ["id", "owner", "ledger_id", "reversal_ledger", "revision", "usage_id", "actor"]);
        if (rules.global_rule) P.restoreRecordIds(rules.global_rule, ["revision"]);
        if (rules.consumption) P.restoreRecordIds(rules.consumption, ["revision","actor"]);
        for (const user of people?.items || []) restoreUser(user);
        data.value=rules;users.value=people?.items||[];
        count.value=people?.total??rules.total;
        if(direct && people){
          const user=users.value.find(u=>u.id===direct);
          direct=null;
          if(user)open(user);
          else msg.warning("未找到指定用户，请核对用户编号");
        }
        if(page.value>1 && count.value<=(page.value-1)*20) jump(Math.max(1,Math.ceil(count.value/20)));
      });
      function jump(n=1){page.value=n;return state.reload();}
      const global=computed(()=>data.value.global_rule||{});
      const main=computed(()=>data.value.fixed||{});
      const consumption=computed(()=>data.value.consumption||{});
      const recharge=computed(()=>global.value.rate??Number(((data.value.defaults?.recharge?.rate||0)*100).toFixed(4)));
      const benefits=computed(()=>[
        {key:"fixed",title:"固定奖励",on:main.value.enabled,value:recordMoney(main.value.amount)+" / 人",
          hint:triggerName[global.value.trigger||"registration"]+" · "+(main.value.max_invitees?"最多 "+main.value.max_invitees+" 人":"不限人数")},
        {key:"rate",title:"充值返利",on:!!recharge.value,value:(recharge.value||global.value.recharge_percent||0)+"%",
          hint:global.value.rate==null&&recharge.value?"沿用部署配置，直接入账":"按已完成充值计算，邀请人可转入余额"},
        {key:"percent",title:"消费分成",on:consumption.value.enabled,value:consumption.value.percent+"%",
          hint:"按实际消费结算，套餐内用量不参与"}
      ]);
      function switchTab(k){direct=null;tab.value=k;owner.value=null;jump();}
      function open(item,spec){
        fault.value="";
        if(item.id){
          const t=spec||item.terms;
          editing.value={kind:"user",user:item,revision:item.terms.revision,code:item.terms.code||"",
            amount:t.amount??null,max_invitees:t.max_invitees??null,trigger:t.trigger??null,rate:t.rate??null,percent:t.percent??null};
        }else{
          editing.value={kind:item.key,title:item.title,enabled:item.on,amount:main.value.amount,max_invitees:main.value.max_invitees,
            trigger:global.value.trigger||"registration",rate:recharge.value||global.value.recharge_percent||null,
            percent:consumption.value.percent,revision:global.value.revision};
        }
      }
      async function restore(r){
        if(!r.owner){
          open(benefits.value[0]);
          Object.assign(editing.value,r.spec?.fixed||{},{kind:"restore",title:"复用全站规则",trigger:r.trigger,rate:r.rate});return;
        }
        try{
          const row=(await api("GET",base+"/users?owner="+r.owner,undefined,{signal})).items[0];
          if(!currentSession()||tab.value!=="records"||editing.value)return;
          if (row) restoreUser(row);
          if (row && row.id === r.owner) open(row,r.spec??r);
          else msg.warning("该邀请人不存在");
        }catch(e){if(currentSession())msg.error(e.message);}
      }
      function clearOverride(){
        Object.assign(editing.value,{code:"",amount:null,max_invitees:null,trigger:null,rate:null,percent:null});
      }
      function save(){
        const d=editing.value;
        if(!d||busy.value||!currentSession())return;
        let path,body,who="全站";
        if(d.kind==="user"){
          path="/users/"+d.user.id;who=d.user.email+"（#"+d.user.id+"）";
          const {user,kind,...fields}=d;
          body={...fields,code:fields.code.trim().toUpperCase()};
          if(body.code&&!/^[A-Z0-9_-]{3,32}$/.test(body.code)){fault.value="专属码需为 3 到 32 位字母、数字、短横线或下划线";return;}
        }else if(d.kind==="percent"){
          path="/consumption";body={enabled:d.enabled,percent:d.percent,revision:consumption.value.revision};
        }else{
          path="/defaults";
          const fixed=d.kind==="rate"?main.value:{enabled:d.enabled,amount:d.amount,max_invitees:d.max_invitees};
          body={fixed,previous_fixed:main.value,revision:d.revision,trigger:d.trigger,
            rate:d.kind==="fixed"?global.value.rate??null:d.kind==="restore"||d.enabled?d.rate:0,recharge_percent:d.rate};
        }
        if(d.kind!=="user"&&d.enabled&&d.kind!=="restore"&&!(d[d.kind==="fixed"?"amount":d.kind]>0)){
          fault.value="启用前请填写大于 0 的数值";return;
        }
        dlg.confirm({title:"保存"+(d.title||"专属返利")+"？",
          content:"将更新"+who+"的返利设置。已确定的固定奖励和已入账的金额不变。",
          positiveText:"确认保存",negativeText:"取消",onPositiveClick:async()=>{
            if(busy.value||editing.value!==d||!currentSession())return;
            busy.value=true;
            try{
              await api("PUT",base+path,body,{signal});
              if(!currentSession())return;
              editing.value=null;msg.success("设置已保存");await state.reload();
            }catch(e){if(currentSession()){fault.value=e.message;if(e.status===409)await state.reload();}}
            finally{busy.value=false;}
          }});
      }
      const recordsFor=id=>{owner.value=String(id);tab.value="records";viewing.value="tasks";return jump();};
      const label=(row,k)=>row.terms[k]==null?"跟随全站":k==="amount"?recordMoney(row.terms[k]):row.terms[k]+"%";
      return {...state,sections,tab,switchTab,tabs,viewing,owner,q,customOnly,users,recordsFor,restore,label,
        benefits,global,main,consumption,recharge,busy,fault,editing,open,save,clearOverride,jump,count,page,data,
        recordMoney,recordTime,adminLink,ledgerLink,triggerName,copy,triggers:recordOptions(triggerName),
        results:{waiting:"等待触发",credited:"已入账",capped:"已达人数上限"}};
    },
    template:`<div class="reward-center">
      <AdminIntro title="邀请返利" note="先开启全站奖励，再为个别用户设置不同的金额或比例。">
        <n-button type="primary" @click="switchTab('users')" v-if="tab!=='users'">设置专属返利</n-button>
      </AdminIntro>
      <RubberSegment class="console-tabs" label="邀请返利" :value="tab" :options="sections" @update:value="switchTab"/>
      <Load :loading="loading" :error="error" :on-retry="reload">
        <n-alert v-if="!data.global_rule" type="warning">服务端需加载新版返利接口。</n-alert>
        <section v-else-if="tab==='defaults'" class="admin-surface reward-defaults">
          <article v-for="b in benefits" :key="b.key">
            <div><h3>{{b.title}} <n-tag round size="small" :bordered="false" :type="b.on?'success':'default'">{{b.on?'已开启':'未开启'}}</n-tag></h3><p>{{b.hint}}</p></div>
            <strong :class="{muted:!b.on}">{{b.value}}</strong>
            <n-button @click="open(b)" :aria-label="'设置'+b.title">设置</n-button>
          </article>
        </section>
        <section v-else class="admin-surface admin-list">
          <template v-if="tab==='users'">
            <form class="record-actions" @submit.prevent="jump()">
              <n-input v-model:value="q" clearable placeholder="搜索邮箱、昵称、用户编号或邀请码" @clear="q='';jump()" style="width:min(340px,100%)"/>
              <n-button type="primary" attr-type="submit">查询</n-button>
              <n-checkbox v-model:checked="customOnly" @update:checked="v=>{customOnly=v;jump()}">只看已设置专属的用户</n-checkbox>
            </form>
            <div class="reward-grid" v-if="users.length">
              <div class="reward-columns"><b>邀请人</b><b>分享邀请码</b><b>固定奖励</b><b>充值返利</b><b>消费分成</b><b>操作</b></div>
              <div v-for="u in users" :key="u.id">
                <div><b>{{u.name||u.email}}</b><small>#{{u.id}} {{u.name?u.email:''}} {{u.status==='active'?'':' · 已停用'}}</small></div>
                <div><button class="admin-identity" @click="copy(u.terms.code||u.original_code,'已复制邀请码')">{{u.terms.code||u.original_code}}</button>
                  <small>{{u.terms.code?'专属码':'原码'}}</small></div>
                <div v-for="(k,i) in ['amount','rate','percent']"><span class="reward-mobile">{{benefits[i].title}} · </span>{{label(u,k)}}<small v-if="!benefits[i].on">全站已关闭</small></div>
                <div><n-button size="small" type="primary" secondary @click="open(u)" :aria-label="'设置专属返利 #'+u.id">设置返利</n-button> <n-button text @click="recordsFor(u.id)" :aria-label="'查看返利记录 #'+u.id">记录</n-button></div>
              </div>
            </div>
          </template>
          <template v-else>
            <div class="admin-split"><RubberSegment class="admin-segments" label="邀请记录类型"><button type="button" v-for="(v,k) in tabs" :aria-pressed="viewing===k" @click="viewing=k;jump()">{{v}}</button></RubberSegment>
              <form class="record-actions" @submit.prevent="jump()"><n-input v-model:value="owner" clearable placeholder="邀请人 ID" style="width:190px"/>
              <n-button attr-type="submit">查询</n-button><n-button @click="owner=null;jump()">重置</n-button></form></div>
            <div class="ops-row" v-for="r in data.items" :key="r.id">
              <div><b>{{r.owner?'邀请人 #'+r.owner:'全站默认'}} · {{viewing==='tasks'?'受邀用户 #'+r.id:viewing==='rules'?'版本 #'+r.id:'返利 #'+r.id}}</b>
                <p>{{recordTime(r.created_at)}} {{r.revision?' · 规则 #'+r.revision:''}}</p></div>
              <template v-if="viewing==='rules'">
                <div>{{triggerName[r.spec?r.spec.trigger:r.trigger]||'跟随全站'}} · 充值 {{r.rate==null?'沿用默认':r.rate+'%'}}<p v-if="r.spec">{{r.spec.code?'专属码 '+r.spec.code+' · ':''}}{{r.spec.amount!=null?'每人 '+recordMoney(r.spec.amount)+' · ':''}}{{r.spec.percent!=null?'消费分成 '+r.spec.percent+'%':''}}</p><p>发布人 #{{r.actor}}</p></div>
                <n-button size="small" @click="restore(r)">复制规则</n-button>
              </template>
              <div v-else-if="viewing==='tasks'">{{results[r.result]||r.result}} · {{recordMoney(r.amount)}}<p>{{triggerName[r.trigger]}} {{r.usage_id?' · 调用 #'+r.usage_id:''}}</p></div>
              <div v-else>{{r.reversed_at||r.recovered>=r.amount?'已冲回':r.ledger_id?'已转入':'待转入'}} · 原返利 {{recordMoney(r.amount)}} · {{r.rate}}%
                <p v-if="r.recovered||r.reversed_at">已冲回 {{recordMoney(r.reversed_at?r.amount:r.recovered)}} · 剩余 {{recordMoney(r.reversed_at?0:Math.max(0,r.amount-r.recovered))}}</p>
                <p v-if="r.transferred_at">转入于 {{recordTime(r.transferred_at)}}</p>
                <a v-if="r.out_trade_no" class="console-text-link" :href="adminLink('trade',{number:r.out_trade_no})">{{r.out_trade_no}}</a></div>
              <div v-if="r.ledger_id"><a class="console-text-link" :href="ledgerLink(r.ledger_id,r.owner)">流水 #{{r.ledger_id}}</a>
                <p v-if="r.reversal_ledger"><a class="console-text-link" :href="ledgerLink(r.reversal_ledger,r.owner)">冲回 #{{r.reversal_ledger}}</a></p></div>
            </div>

          </template>
          <n-empty v-if="!count" style="padding:36px 0" :description="tab==='users'?'没有匹配的用户':'暂无匹配记录'"/>
          <div class="admin-pager" v-if="count>20"><n-pagination :page="page" :item-count="count" :page-size="20" @update:page="jump"/></div>
        </section>
      </Load>
      <AdminEditor :show="!!editing" :title="editing?.title||'设置专属返利'" :busy="busy" action="保存设置"
        @submit="save" @update:show="v=>{if(!v)editing=null}">
        <form v-if="editing" class="reward-form" @submit.prevent="save">
          <template v-if="editing.user">
            <div class="reward-owner"><b>{{editing.user.email}}</b><small>#{{editing.user.id}}</small></div>
            <label>专属邀请码
              <n-input v-model:value="editing.code" :maxlength="32" clearable placeholder="3–32 位字母、数字、短横线或下划线"/>
              <p>分享链接优先使用专属码，原邀请码 <b>{{editing.user.original_code}}</b> 仍可使用。</p>
            </label>
            <p class="reward-help">留空沿用全站设置。金额或比例填 0 可关闭该项奖励。全站已关闭的奖励暂不发放。</p>
          </template>
          <label v-else class="admin-split">全站开启{{editing.kind==='restore'?'固定奖励':editing.title}}
            <n-switch v-model:value="editing.enabled" :aria-label="'开启'+(editing.kind==='restore'?'固定奖励':editing.title)"/>
          </label>
          <template v-if="['fixed','user','restore'].includes(editing.kind)">
            <div class="reward-fields">
              <label>固定奖励（美元 / 人）<small v-if="editing.user && !main.enabled">全站已关闭</small>
                <n-input-number :min="0" :precision="4" :show-button="false" v-model:value="editing.amount" :placeholder="'全站默认 '+recordMoney(main.amount)"/></label>
              <label>奖励人数上限 <small>0 表示不限</small>
                <n-input-number v-model:value="editing.max_invitees" :min="0" :precision="0" :show-button="false" :placeholder="'全站默认 '+(main.max_invitees?main.max_invitees+' 人':'不限')"/></label>
            </div>
            <label>何时发放固定奖励
              <n-select v-model:value="editing.trigger" :clearable="!!editing.user" :options="triggers" :placeholder="'全站默认 · '+triggerName[global.trigger||'registration']"/>
            </label>
          </template>
          <div v-if="editing.kind!=='fixed'" class="reward-fields">
            <label v-if="editing.kind!=='percent'">充值返利（%）<small v-if="editing.user&&!recharge">全站已关闭</small>
              <n-input-number v-model:value="editing.rate" :min="0" :max="100" :precision="4" :show-button="false" :placeholder="editing.user?'全站默认 '+recharge+'%':'请输入返利比例'"/></label>
            <label v-if="editing.kind==='percent'||editing.user">消费分成（%）<small v-if="editing.user&&!consumption.enabled">全站已关闭</small>
              <n-input-number v-model:value="editing.percent" :min="0" :max="100" :precision="4" :show-button="false" :placeholder="'全站默认 '+consumption.percent+'%'"/></label>
          </div>
          <p role="alert" v-if="fault" class="reward-error">{{fault}}</p>
          <button type="submit" hidden></button>
        </form>
        <template #extra>
          <n-button v-if="editing?.user" text :disabled="busy" @click="clearOverride" aria-label="恢复原邀请码与全站规则">恢复默认</n-button>
        </template>
      </AdminEditor>
    </div>`,
  };

  const Catalog = {
    components:{Load,AdminIntro,AdminList,PlanInfo:window.BitCommerce?.PlanInfo},
    setup() {
      const {money,channels,names}=window.BitCommerce;
      const route=adminParams(), section=route.get("section");
      const tab=section==="entitlements"?"service":section==="rules"?"rules":"product";
      const d=ref({}),edit=ref(null),busy=ref(false),effective=ref(null),picked=ref(null),position=ref(null);
      const pages={product:"订阅套餐",service:"服务权益",rules:"收银设置"};
      const fields={commitment:"服务承诺",delivery:"交付方式",scenario:"适用场景",exclusions:"不包含的服务"};
      const savedRules=ref(""), savedEdit=ref("");
      const dirtyRules=computed(()=>tab==="rules" && !!savedRules.value && JSON.stringify(d.value.rules)!==savedRules.value);
      const dirtyEdit=computed(()=>!!edit.value && JSON.stringify([edit.value,effective.value])!==savedEdit.value);
      P.useAdminDraftGuard(computed(()=>busy.value||dirtyEdit.value||dirtyRules.value));
      const current=kind=>(d.value.versions||[]).filter(v=>v.kind===kind&&v.current);
      const rows=computed(()=>current(tab));
      const serviceOpts=computed(()=>current("service").filter(v=>v.enabled)
        .map(v=>({value:v.id,label:v.name+" · 版本 #"+v.id})));
      const channelOpts=Object.keys(channels).filter(k=>k!=="balance").map(value=>({value,label:channels[value]}));
      const months=[1,3,12].map(value=>({value,label:value+" 个月"}));
      const filters=[{key:"enabled",placeholder:"全部状态",read:v=>v.enabled?1:0,
        options:[{value:1,label:"已发布"},{value:0,label:"已停用"}]}];
      if(tab==="product") filters.push({key:"months",placeholder:"全部周期",read:v=>v.spec.months,options:months});
      const searchText=v=>[v.name,v.code,"#"+v.id,...(tab==="product"?
        [v.spec.family,v.spec.service.name,...v.spec.models]:Object.keys(fields).map(k=>v.spec[k]))].join(" ");
      const inspect=v=>{picked.value=v;position.value=v.position;};
      const history=computed(()=>picked.value?d.value.versions.filter(v=>v.kind===tab&&v.code===picked.value.code):[]);
      const linkedProducts=computed(()=>{
        const links=new Map();
        for(const v of d.value.versions||[]) if(v.kind==="product"){
          const id=v.spec.service_id;
          if(!links.has(id)) links.set(id,[]);
          links.get(id).push(v);
        }
        return links;
      });
      let initial=true;
      const fetch=useFetch(()=>api("GET","/admin/catalog"),result=>{
        if(tab==="rules") P.restoreRecordIds(result.rules,["revision"]);
        else for(const v of result.versions){
          P.restoreRecordIds(v,["id","revision"]);
          P.restoreRecordIds(v.spec,["service_id"]);
        }
        d.value=result;
        savedRules.value=JSON.stringify(result.rules);
        if(!initial || tab==="rules") return;
        initial=false;
        const id=route.get("version");
        if(id){
          const item=result.versions.find(v=>v.kind===tab && String(v.id)===id);
          if(item) inspect(item);
          else msg.warning("未找到指定版本，请从列表重新选择");
        }else if(route.get("create")==="1" && (tab==="service" || serviceOpts.value.length)) open();
      });
      const open=v=>{
        if(busy.value) return;
        const source=v?.spec||{};
        const data=tab==="product"?{family:"",level:1,price:null,months:1,models:[],
          service_id:serviceOpts.value.length===1?serviceOpts.value[0].value:null,
          five_hour:null,seven_day:null,monthly:null}:{commitment:"",delivery:"",scenario:"",exclusions:"",effective_at:0};
        Object.keys(data).forEach(k=>{if(source[k]!=null) data[k]=Array.isArray(source[k])?[...source[k]]:source[k];});
        if(tab==="product" && !serviceOpts.value.some(s=>s.value===data.service_id)) data.service_id=null;
        effective.value=source.effective_at?source.effective_at*1000:null;
        edit.value={...data,name:v?.name||"",code:v?.code||"",revision:v?.revision||0,position:v?.position||0};
        savedEdit.value=JSON.stringify([edit.value,effective.value]);
      };
      const closeEditor=()=>{
        if(!busy.value && (!dirtyEdit.value || window.confirm("放弃未发布的修改吗？"))) edit.value=null;
      };
      const save=async(method,url,body)=>{
        if(busy.value) return;
        busy.value=true;
        try{
          await api(method,"/admin/"+url,body);
          msg.success(method==="POST"?"已发布":"已保存");
          edit.value=null;picked.value=null;
          if(tab==="rules") savedRules.value=JSON.stringify(body);
          await fetch.reload();
        }catch(e){msg.error(e.message);}finally{busy.value=false;}
      };
      const publish=()=>{
        const data={...edit.value};
        if(!data.name.trim() || !/^[a-zA-Z0-9_-]{1,48}$/.test(data.code)) return msg.warning("请输入名称和有效编号");
        if(tab==="service"){
          if(Object.keys(fields).some(k=>!data[k].trim())) return msg.warning("请填写完整服务约定");
          data.effective_at=Math.floor((effective.value||0)/1000);
        }else if(!data.models.length || !data.service_id || !data.family.trim() ||
          [data.price,data.level,data.five_hour,data.seven_day,data.monthly].some(v=>!v||v<0))
            return msg.warning("请选择模型和服务，填写系列、等级、价格和三项额度");
        return save("POST","catalog/"+tab+"s",data);
      };
      const listing=(v,enabled,order=v.position)=>save("PUT","catalog/listings/"+v.id,{revision:v.revision,position:order,enabled});
      const toggle=v=>dlg.confirm({type:v.enabled?"error":"default",title:(v.enabled?"停用":"启用")+pages[tab],
        content:v.name+" · 版本 #"+v.id+"。"+(tab==="service"?"只影响新发布套餐可选的权益，不修改已发布的套餐。":"只影响新购，已购套餐按原版本执行。"),
        positiveText:v.enabled?"确认停用":"确认启用",negativeText:"取消",onPositiveClick:()=>listing(v,!v.enabled)});
      const columns=[
        {key:"name",title:tab==="product"?"套餐名称":"服务权益模板",cell:"al-main",
          render:v=>pair([recordButton(v.name,()=>inspect(v))],v.code+" · #"+v.id)},
        ...(tab==="product"?[
          {key:"price",title:"售价 / 周期",render:v=>pair(money(v.spec.price)+" / "+v.spec.months+" 个月",v.spec.family+" · 等级 "+v.spec.level)},
          {key:"quota",title:"调用额度",render:v=>h("div",Object.keys(names).map(k=>h("div",names[k]+" "+money(v.spec[k]))))},
          {key:"models",title:"适用模型 / 服务",render:v=>pair(v.spec.models.length+" 个模型",v.spec.service.name)}
        ]:[
          {key:"delivery",title:"交付方式 / 场景",render:v=>pair(v.spec.delivery,v.spec.scenario)},
          {key:"links",title:"引用套餐版本",render:v=>String(linkedProducts.value.get(v.id)?.length||0)},
          {key:"effective",title:"生效时间",render:v=>recordTime(v.spec.effective_at||v.created_at)}
        ]),
        {key:"state",title:"状态",width:"98px",render:v=>statusDot(v.enabled?"已发布":"已停用",v.enabled?"positive":"subtle")},
        {key:"time",title:"发布时间",render:v=>pair(recordTime(v.created_at),"序号 "+v.position)},
        actionCol(v=>rowActions(v.name,()=>open(v),[
          {label:"详情与排序",icon:"list",run:()=>inspect(v)},
          {label:v.enabled?"停用":"启用",icon:v.enabled?"ban":"check",danger:!!v.enabled,run:()=>toggle(v)}
        ]))
      ];
      const subscriptionOpts=channelOpts.filter(o=>!Ext.paymentChannels?.some(p=>p.id===o.value && p.subscriptions===false));
      return {d,tab,pages,fields,edit,effective,busy,open,closeEditor,publish,listing,rows,months,serviceOpts,channelOpts,subscriptionOpts,
        dirtyRules,picked,inspect,position,history,linkedProducts,adminLink,columns,filters,searchText,
        money,names,absTime,save,...fetch};
    },
    template:`<Load :loading="loading" :error="error" :on-retry="reload">
    <section v-if="d.versions">
      <AdminIntro :title="pages[tab]" :note="tab==='product'?'发布时保存权益版本和通用模型费率。旧订单、已购套餐和续费继续按原版本执行。序号越小越靠前。':tab==='service'?'停用后无法被新套餐引用，已发布的套餐保留原约定。':''">
        <n-button secondary :loading="loading" @click="reload" :disabled="busy || dirtyRules">刷新</n-button>
        <a v-if="tab==='product'&&!serviceOpts.length" href="#/admin?tab=catalog&amp;section=entitlements&amp;create=1" class="admin-link-btn">先发布服务权益</a>
        <n-button v-else-if="tab!=='rules'" type="primary" :disabled="busy" @click="open()">{{tab==='product'?'新建套餐':'新建模板'}}</n-button>
      </AdminIntro>
      <template v-if="tab!=='rules'">
        <AdminList :title="pages[tab]" :rows="rows" :columns="columns" :filters="filters" :search-text="searchText"
          :placeholder="tab==='product'?'搜索套餐名称、编号、模型或权益':'搜索模板名称、编号或服务约定'" empty="暂无已发布版本"/>
        <n-drawer :show="!!picked" :width="'min(580px,100vw)'" @update:show="v=>{if(!v)picked=null}">
          <n-drawer-content v-if="picked" :title="picked.name+' · 版本 #'+picked.id" closable>
            <div class="ops-stack">
              <div class="ops-line"><b>{{picked.code}}</b><n-tag size="small">{{picked.current?(picked.enabled?'已发布':'已停用'):'历史版本'}}</n-tag>{{absTime(picked.created_at)}}</div>
              <template v-if="tab==='service'">
                <div v-for="(label,k) in fields" :key="k"><b>{{label}}</b><p>{{picked.spec[k]}}</p></div>
                <div>生效时间 · {{absTime(picked.spec.effective_at||picked.created_at)}}</div>
                <div><h3>引用套餐版本 · {{linkedProducts.get(picked.id)?.length||0}}</h3>
                  <p v-for="r in linkedProducts.get(picked.id)" :key="r.id">
                    <a class="console-text-link" :href="adminLink('catalog',{version:r.id})">{{r.name}} · #{{r.id}}{{r.current?' · 当前版本':''}}</a>
                  </p>
                </div>
              </template>
              <template v-else>
                <b>{{money(picked.spec.price)}} / {{picked.spec.months}} 个月 · {{picked.spec.family}} 等级 {{picked.spec.level}}</b>
                <div v-for="(label,k) in names" :key="k">{{label}}额度 · {{money(picked.spec[k])}}</div>
                <div>适用模型 · {{picked.spec.models.join('、')}}</div>
                <a class="console-text-link" :href="adminLink('catalog',{section:'entitlements',version:picked.spec.service_id})">{{picked.spec.service.name}} · 服务版本 #{{picked.spec.service_id}}</a>
                <plan-info :key="picked.id" :spec="picked.spec"/>
              </template>
              <div v-if="picked.current" class="ops-line">
                <label>排列序号<n-input-number size="small" style="width:118px" :min="0" :max="100000" :precision="0" :show-button="false" v-model:value="position" placeholder="序号"/></label>
                <n-button size="small" @click="listing(picked,!!picked.enabled,position)" :disabled="busy||position==null||position===picked.position">保存排序</n-button>
              </div>
              <div><h3>版本记录</h3>
                <div class="ops-row" v-for="r in history" :key="r.id">
                  <button type="button" class="admin-identity" :disabled="picked.id===r.id" @click="inspect(r)">{{r.name}} · #{{r.id}}{{r.current?' · 当前版本':''}}</button>
                  {{absTime(r.created_at)}}
                </div>
              </div>
            </div>
            <template #footer v-if="picked.current">
              <n-button type="primary" :disabled="busy" @click="open(picked);picked=null">发布新版</n-button>
            </template>
          </n-drawer-content>
        </n-drawer>
      </template>
      <form v-else class="console-panel ops-panel ops-stack sale-form" @submit.prevent="save('PUT','checkout/rules',d.rules)">
        <p class="console-section-note">渠道须在 <a class="console-text-link" href="#/admin?tab=settings&amp;section=payment">支付与充值</a> 中启用。留空表示使用全部可用渠道，订阅始终可以选择钱包余额。</p>
        <label>收款标题<n-input v-model:value="d.rules.title" maxlength="36"/></label>
        <label>充值渠道<n-select v-model:value="d.rules.recharge_channels" :options="channelOpts" multiple clearable placeholder="全部可用渠道"/></label>
        <label>订阅渠道<n-select v-model:value="d.rules.subscription_channels" :options="subscriptionOpts" multiple clearable placeholder="全部可用渠道"/></label>
        <label>订单有效期（秒）<n-input-number v-model:value="d.rules.ttl" :min="60" :max="86400" :precision="0"/></label>
        <label>每人待付单数上限（0 不限）<n-input-number v-model:value="d.rules.pending_limit" :min="0" :precision="0"/></label>
        <label>每人每小时取消上限（0 不限）<n-input-number v-model:value="d.rules.cancel_limit" :min="0" :precision="0"/></label>
        <n-button type="primary" attr-type="submit" :loading="busy">保存收银设置</n-button>
      </form>
      <n-modal v-if="edit" :show="true" preset="card" style="width:min(560px,94vw)" :mask-closable="false" @update:show="v=>{if(!v)closeEditor()}"
        :title="(edit.revision?'发布新版 · ':'新建')+pages[tab]">
        <form class="ops-stack" @submit.prevent="publish">
          <p v-if="edit.revision" class="console-section-note">确认后将发布并启用新版本。已购套餐继续使用原版本。</p>
          <div class="sale-fields">
            <label>名称<n-input v-model:value="edit.name" :maxlength="96" placeholder="显示名称"/></label>
            <label>编号<n-input v-model:value="edit.code" :disabled="!!edit.revision" placeholder="字母、数字、短横线或下划线"/></label>
          </div>
          <template v-if="tab==='service'">
            <label v-for="(label,k) in fields" :key="k">{{label}}<n-input v-model:value="edit[k]" :placeholder="label" :maxlength="({commitment:600,exclusions:400})[k]||240"/></label>
            <label>生效时间<n-date-picker type="datetime" v-model:value="effective" clearable placeholder="发布后立即生效"/></label>
          </template>
          <template v-else>
            <div class="sale-fields">
              <label>系列<n-input v-model:value="edit.family" :maxlength="64" :disabled="!!edit.revision" placeholder="同系列允许升级"/></label>
              <label>等级<n-input-number v-model:value="edit.level" :min="1" :max="10000" :precision="0"/></label>
              <label>周期<n-select v-model:value="edit.months" :options="months"/></label>
              <label>总价（USD）<n-input-number v-model:value="edit.price" :min="0.01" :precision="2" placeholder="套餐总价"/></label>
            </div>
            <div class="sale-fields"><label v-for="(label,k) in names" :key="k">{{label}}额度（USD）
              <n-input-number v-model:value="edit[k]" :min="0" :placeholder="label" :show-button="false"/></label></div>
            <label>适用模型（可多选）<n-select multiple filterable v-model:value="edit.models" :options="d.models.map(value=>({value,label:value}))" placeholder="选择有通用定价的模型"/></label>
            <label>服务权益<n-select v-model:value="edit.service_id" :options="serviceOpts" :fallback-option="false" placeholder="选择在用服务版本"/></label>
            <p v-if="!serviceOpts.length" class="console-section-note">请先发布或启用服务权益。</p>
          </template>
          <label>排列序号<n-input-number v-model:value="edit.position" :min="0" :max="100000" :precision="0"/></label>
          <n-button type="primary" attr-type="submit" :loading="busy">确认发布</n-button>
        </form>
      </n-modal>
    </section></Load>`
  };

  const payAmount=(r,paid=false)=>{
    const unit=r.pay_amount_cny!=null?"CNY":r.pay_amount_mao!=null?"毛":
      ["mock","balance","sandbox_bank"].includes(r.provider)?"USD":"";
    const value=paid?r.pay_amount:r.pay_amount_cny??r.pay_amount_mao??(unit==="USD"?r.amount:null);
    return value==null?"—":(value+" "+unit).trim();
  };
  const Trade = {
    props:{readonly:Boolean},components:{Load,AdminIntro,RecordGrid,Ic:P.Ic,PlanRecord:window.BitCommerce?.PlanRecord},
    setup(props){
      const {money,channels,sources,status,names}=window.BitCommerce;
      const busy=ref(false),modal=ref(null),note=ref(""),picked=ref(null),subscription=ref(null);
      const pages={orders:"订单管理",unmatched:"异常回款",subscriptions:"客户订阅"};
      const route=adminParams();
      const section=route.get("section") || ({receipt:"unmatched",renewal:"subscriptions"})[route.get("source")];
      const initialView=section==="unmatched"||section==="subscriptions"?section:"orders";
      const since=Number(route.get("since")), until=Number(route.get("until"));
      let range=null;
      if(!props.readonly && since>0 && until>since && until<=253402300799){
        // recordDate 的结束边界是次日零点。按浏览器本地日历回退，跨夏令时也能还原日期。
        const end=new Date(until*1000);
        end.setDate(end.getDate()-1);
        range=[since*1000,end.getTime()];
      }
      const blank={view:"orders",uid:null,org_id:null,number:"",status:null,kind:null,trade_no:"",provider:null,subscription_id:null,range:null};
      const validIds=filters=>["uid","org_id","subscription_id"].every(key=>{
        const raw=filters[key];
        return raw==null||raw===""||P.userIdValue(raw)!=null;
      });
      const load=async filters=>{
        if(!validIds(filters)) throw new Error("请输入正确的用户、历史主体或订阅编号");
        const data=await api("GET","/ops/commerce"+qs(filters));
        P.restoreRowIds(data.items,["id","user_id","seat_user_id","subscription_id","current_period","ledger_id","version_id","code_id","reviewer"]);
        if(filters.view==="subscriptions"){
          for(const item of data.items){
            P.restoreRecordIds(item.spec,["service_id"]);
            P.restoreRowIds(item.periods,["id","subscription_id","ledger_id","version_id"]);
            for(const row of item.records) P.restoreRecordIds(row,["period_id"]);
          }
        }
        return data;
      };
      const list=useRecordList(load,blank,{
        view:initialView,uid:route.get("uid"),org_id:route.get("org_id"),
        number:initialView==="subscriptions"?"":route.get("number")||"",
        kind:initialView==="orders"?route.get("kind")||null:null,
        status:props.readonly?null:route.get("status")||null,range,
        trade_no:props.readonly||initialView==="subscriptions"?"":route.get("trade_no")||"",
        provider:props.readonly||initialView==="subscriptions"?null:route.get("provider")||null,
        subscription_id:initialView==="subscriptions"?route.get("subscription_id"):null,
      });
      const view=computed(()=>list.form.view);
      P.useAdminDraftGuard(computed(()=>!props.readonly && (busy.value || !!(modal.value && note.value.trim()))));
      const opts=computed(()=>recordOptions(view.value==="orders"?{pending:"待支付",unfulfilled:"已付未履约",
        paid:"已收款待履约",recharging:"处理中",completed:"已完成",cancelled:"已取消",expired:"已过期",failed:"失败"}:
        view.value==="subscriptions"?{active:"生效中",scheduled:"待生效",expired:"已过期"}:{open:"待核对",closed:"已核对"}));
      const providers={...channels,sandbox_bank:"模拟对公来款"};
      const kinds=recordOptions({recharge:"充值",purchase:"开通订阅",upgrade:"升级订阅"});
      const destination=(view,fields)=>"#/admin"+qs({tab:"trade",section:view==="orders"?null:view,...fields});
      const search=()=>{
        if(!props.readonly){
          const {view,range,...fields}=list.form;
          for(const k of Object.keys(fields)) if(typeof fields[k]==="string") fields[k]=fields[k].trim();
          if(!validIds(fields)) return msg.warning("请输入正确的用户、历史主体或订阅编号");
          const hash=destination(view,{...fields,...recordDate(range)});
          if(hash!==location.hash){location.hash=hash;return;}
        }
        return list.search();
      };
      const show=(k,params={})=>{
        const {uid,org_id}=list.form;
        const target={uid,org_id,...params};
        if(!props.readonly){
          location.hash=destination(k,target);
          return;
        }
        Object.assign(list.form,blank,{view:k},target);
        picked.value=null;
        subscription.value=null;
        list.data.value={};
        return list.search();
      };
      // 团队付款人和席位使用人可能不同。用订单的订阅编号和实际席位定位，不沿用列表里的付款人。
      const showSubscription=r=>show("subscriptions",{subscription_id:String(r.subscription_id),uid:r.seat_user_id?String(r.seat_user_id):null,org_id:null});
      const clear=()=>{Object.assign(list.form,blank,{view:view.value});return search();};
      const handle=async url=>{
        if(busy.value || props.readonly) return;
        busy.value=true;
        try{
          const result=await api("POST","/admin/"+url,modal.value?{note:note.value.trim()}:{});
          if(result.upstream_status) msg.info("渠道结果 · "+(status[result.upstream_status]||result.upstream_status)+"，"+(result.credited?"已完成入账":"本次未新增入账"));
          else msg.success("已处理，请核对最新状态");
          picked.value=null;modal.value=null;note.value="";await list.reload();
        }catch(e){msg.error(e.message);}finally{busy.value=false;}
      };
      const confirm=(r,retry)=>dlg.confirm({title:retry?"重试履约":"查单并核对",
        content:"订单 "+r.out_trade_no+" · "+money(r.amount)+"。"+(retry?"将重新执行已收款订单的履约。":"将向支付渠道查询，核对成功后可能自动入账或开通订阅。"),
        positiveText:"确认执行",negativeText:"取消",onPositiveClick:()=>handle(retry?"checkout/orders/"+r.id+"/retry":"orders/"+encodeURIComponent(r.out_trade_no)+"/requery")});
      const type=r=>({completed:"success",pending:"warning",failed:"error",paid:"info",recharging:"info"})[r.display_status]||"default";
      const amount=payAmount;
      const provider=r=>providers[r.provider]||r.provider||"—";
      const columns=[
        {title:"商户订单号",key:"number",width:228,fixed:"left",render:r=>recordButton(r.out_trade_no,()=>picked.value=r)},
        {title:"创建时间",key:"created",width:160,render:r=>recordTime(r.created_at)},
        {title:"付款主体",key:"user",width:110,render:r=>!props.readonly&&r.user_id>0?
          recordLink(recordSubject(r.user_id),adminLink("users",{user_id:r.user_id})):recordSubject(r.user_id)},
        {title:"类型",key:"kind",width:100,render:r=>r.seat_user_id?"团队席位 #"+r.seat_user_id:sources[r.kind]||r.kind},
        {title:"订单金额",key:"amount",width:108,align:"right",render:r=>money(r.amount)},
        {title:"渠道",key:"provider",width:98,render:provider},
        {title:"实付",key:"payment",width:100,align:"right",render:r=>amount(r,true)},
        {title:"应付",key:"due",width:100,align:"right",render:r=>amount(r)},
        {title:"渠道交易号",key:"trade_no",width:184,ellipsis:{tooltip:true},render:r=>r.payment_trade_no||"—"},
        {title:"收款时间",key:"paid",width:164,render:r=>recordTime(r.paid_at)},
        {title:"履约状态",key:"state",width:108,render:r=>tag(type(r),status[r.display_status]||r.display_status)},
        {title:"完成时间",key:"completed",width:160,render:r=>recordTime(r.completed_at)},
        {title:"关联记录",key:"link",width:116,render:r=>r.subscription_id?
          recordButton("订阅 #"+r.subscription_id,()=>showSubscription(r)):
          r.ledger_id?(props.readonly?"流水 #"+r.ledger_id:recordLink("流水 #"+r.ledger_id,ledgerLink(r.ledger_id,r.user_id))):"—"},
        {title:"操作",key:"act",width:70,fixed:"right",render:r=>recordButton("详情",()=>picked.value=r)},
      ];
      const subColumns=[
        {title:"客户",key:"subject",width:144,render:s=>!props.readonly&&s.user_id>0?
          recordLink(recordSubject(s.user_id),adminLink("users",{user_id:s.user_id})):recordSubject(s.user_id)},
        {title:"套餐 / 版本",key:"product",width:165,render:s=>stack(recordButton(s.name,()=>subscription.value=s),"版本 #"+s.version_id)},
        {title:"标价 / 周期",key:"price",width:120,render:s=>stack(money(s.spec.price),s.spec.months+" 个月")},
        {title:"状态 / 到期时间",key:"state",width:170,render:s=>stack(tag(s.state==="active"?"success":"default",status[s.state]||s.state),recordTime(s.ends_at))},
        {title:"续费 / 超额",key:"renewal",width:136,render:s=>stack(s.auto_renew?"已授权自动续费":"未授权自动续费",s.overage?"允许超额扣费":"不允许超额扣费")},
        ...Object.entries(names).map(([key,label])=>({title:label+"额度",key,width:155,render:s=>{
          const w=s.windows.find(item=>item.key===key);
          return w?stack(recordButton(money(w.remaining)+" 可用",()=>subscription.value=s),"上限 "+money(w.limit)):"—";
        }})),
        {title:"订阅编号 / 本期开始",key:"id",width:170,render:s=>stack("#"+s.id,recordTime(s.starts_at))},
        {title:"操作",key:"act",width:70,fixed:"right",render:s=>recordButton("详情",()=>subscription.value=s)}
      ];
      const grid=reactive(tableView("trade",columns,["number","state","act"],["paid","trade_no"]));
      const OrderCard=({row})=>h("dl",{class:"trade-card"},grid.cols.map(col=>
        h("div",{key:col.key,"data-column":col.key},[h("dt",col.title),h("dd",[col.render(row)])])));
      return {...list,d:list.data,grid,OrderCard,
        subGrid:reactive(tableView("customer-subscriptions",subColumns,["subject","product","act"])),
        subscription,showSubscription,adminLink,search,
        kinds,provider,providerOptions:recordOptions(providers),type,amount,picked,confirm,recordTime,recordSubject,
        ledgerLink,copy,view,pages,modal,note,opts,busy,status,sources,money,nf,absTime,show,clear,handle};
    },
    template:`<div>
      <AdminIntro v-if="!readonly" :title="pages[view]" :note="view==='subscriptions'?'标价取自订阅的销售版本。可用额度已扣除预占。打开详情查看实际支付、续费和额度释放时间。':'核对付款主体、收款和履约结果。订单金额按美元汇总，支付金额保留原币种。'">
        <n-button secondary @click="reload" :loading="loading">刷新</n-button>
      </AdminIntro>
      <section :class="[readonly?'ops-panel':'admin-surface admin-list ops-panel',{'trade-orders':view==='orders'}]">
      <div v-if="readonly" class="ops-line"><span>交易类型</span>
        <RubberSegment class="admin-segments" label="交易类型" :value="view" :options="pages" @update:value="show"/>
      </div>
      <form :class="view==='orders'?'trade-search':'record-search'" @submit.prevent="search">
        <n-input v-model:value="form.uid" @update:value="v=>{if(v) form.org_id=null}" :input-props="{inputmode:'numeric','aria-label':'用户 ID'}" clearable placeholder="用户 ID"/>
        <n-input v-if="view!=='subscriptions'" class="trade-number" v-model:value="form.number" clearable placeholder="完整商户订单号" :input-props="{'aria-label':'商户订单号'}"/>
        <n-input v-if="view!=='subscriptions'" class="trade-reference" v-model:value="form.trade_no" clearable placeholder="完整渠道交易号" :input-props="{'aria-label':'渠道交易号'}"/>
        <n-input v-else v-model:value="form.subscription_id" :input-props="{inputmode:'numeric','aria-label':'订阅 ID'}" clearable placeholder="订阅 ID"/>
        <n-select v-if="view==='orders'" class="trade-kind" v-model:value="form.kind" clearable :options="kinds" placeholder="全部类型" aria-label="订单类型"/>
        <n-select v-if="view!=='subscriptions'" class="trade-provider" v-model:value="form.provider" :options="providerOptions" clearable filterable tag placeholder="支付渠道" aria-label="支付渠道"/>
        <n-select class="trade-state" v-model:value="form.status" :options="opts" clearable placeholder="全部状态" aria-label="状态"/>
        <n-date-picker class="record-span" v-model:value="form.range" type="daterange" clearable :start-placeholder="view==='subscriptions'?'本期开始日期':'创建日期'" end-placeholder="结束日期"/>
        <div class="record-actions"><n-button type="primary" attr-type="submit" :loading="loading"><template v-if="view==='orders'" #icon><Ic name="search" :size="16"/></template>查询</n-button><n-button @click="clear">重置</n-button></div>
      </form>
      <div class="ops-line" v-if="form.org_id"><span>当前仅查看历史主体 #{{form.org_id}}</span><n-button text @click="clear">清除限定</n-button></div>
      <Load :loading="loading" :error="error" :on-retry="reload">

        <dl v-if="view==='orders'" aria-label="订单统计" class="trade-summary">
          <div><Ic name="coins" :size="20"/><dt>订单总额 <small>含未支付订单</small></dt><dd>{{money(d.order_amount)}}</dd></div>
          <div><Ic name="clock" :size="20"/><dt>已付待履约</dt><dd>{{nf(d.unfulfilled||0)}} <small>笔</small></dd></div>
          <div><Ic name="circleCheck" :size="20"/><dt>已完成</dt><dd>{{nf(d.completed||0)}} <small>笔</small></dd></div>
        </dl>
        <p class="console-section-note" v-else-if="view==='unmatched'">共 {{d.total||0}} 条异常 · {{d.unresolved||0}} 条待核对</p>
        <p v-else class="console-section-note">订阅主体 {{d.customers||0}} 个 · 授权自动续费 {{d.renewals||0}} 份</p>
        <RecordGrid v-if="view==='orders'" label="订单明细" :grid="grid" :items="d.items" :total="d.total" :page="page" :loading="loading" @jump="jump">
          <template #default="{row}"><component :is="OrderCard" :row="row"/></template>
        </RecordGrid>
        <RecordGrid v-else-if="view==='subscriptions'" label="客户订阅" :grid="subGrid" :items="d.items" :total="d.total" :page="page" :loading="loading" @jump="jump">
          <template #default="{row:s}">
            <div class="admin-split"><b>{{recordSubject(s.user_id)}} · {{s.name}}</b><span>{{status[s.state]||s.state}}</span></div>
            <div>订阅 #{{s.id}} · {{money(s.spec.price)}} / {{s.spec.months}} 个月</div>
            <div>到期 {{recordTime(s.ends_at)}}</div>
            <div class="admin-split"><small>自动续费{{s.auto_renew?'开':'关'}} · 超额扣费{{s.overage?'开':'关'}}</small>
              <button class="admin-identity" @click="subscription=s">详情</button></div>
          </template>
        </RecordGrid>
        <n-empty v-else-if="!d.total" description="暂无匹配记录"/>
        <template v-else-if="view==='unmatched'">
          <div class="ops-row" v-for="r in d.items" :key="r.id">
            <div><b>#{{r.id}} · {{r.reason}}</b><p><button v-if="r.out_trade_no" class="admin-identity" @click="show('orders',{number:r.out_trade_no,uid:null,org_id:null})">{{r.out_trade_no}}</button><span v-else>订单号缺失</span> · {{absTime(r.created_at)}}</p></div>
            <div>{{provider(r)}} · {{r.origin}} · {{r.amount??'—'}} {{r.unit}}<p>渠道交易号 {{r.trade_no||'—'}}</p></div>
            <div v-if="r.reviewer">已核对 · #{{r.reviewer}}<p>{{recordTime(r.reviewed_at)}}</p><p>{{r.note}}</p></div>
            <n-button v-else-if="!readonly" size="small" @click="modal=r;note=''">记录核对结论</n-button>
            <span v-else>待核对</span>
          </div>
        </template>
        <div class="admin-pager admin-split" v-if="view==='unmatched' && d.total">
          <span>共 {{d.total}} 条</span>
          <n-pagination v-if="d.total>20" :page="page" :item-count="d.total" :page-size="20" @update:page="jump"/>
        </div>
      </Load>
      <n-drawer :show="!!subscription" :width="'min(740px,100vw)'" @update:show="v=>{if(!v)subscription=null}">
        <n-drawer-content v-if="subscription" :title="subscription.name+' · 订阅 #'+subscription.id" closable>
          <div class="ops-stack">
            <div class="ops-line"><b>{{recordSubject(subscription.user_id)}}</b>{{status[subscription.state]||subscription.state}}
              <a v-if="!readonly" class="console-text-link" :href="adminLink('catalog',{version:subscription.version_id})">套餐版本 #{{subscription.version_id}}</a>
              <span v-else>套餐版本 #{{subscription.version_id}}</span></div>
            <div>本期 {{absTime(subscription.starts_at)}} 至 {{absTime(subscription.ends_at)}}</div>
            <div>自动续费{{subscription.auto_renew?'开':'关'}} · 超额扣费{{subscription.overage?'开':'关'}}</div>
            <plan-record :sub="subscription"/>
          </div>
        </n-drawer-content>
      </n-drawer>
      <n-drawer :show="!!picked" :width="'min(520px,100vw)'" @update:show="v=>{if(!v)picked=null}">
        <n-drawer-content v-if="picked" :title="'订单详情 · #'+picked.id" closable>
          <div class="admin-profile record-detail">
            <div><span>订单状态</span><b>{{status[picked.display_status]||picked.display_status}}</b></div>
            <div><span>付款主体</span><b>{{recordSubject(picked.user_id)}}</b></div>
            <div><span>业务类型</span><b>{{sources[picked.kind]||picked.kind}} {{picked.name}} {{picked.version_id?' · 版本 #'+picked.version_id:''}}</b></div>
            <div><span>商户订单号</span><button class="admin-identity" @click="copy(picked.out_trade_no,'已复制订单号')">{{picked.out_trade_no}} · 复制</button></div>
            <div><span>支付渠道</span><b>{{provider(picked)}}</b></div>
            <div><span>渠道交易号</span><button v-if="picked.payment_trade_no" class="admin-identity" @click="copy(picked.payment_trade_no,'已复制渠道交易号')">{{picked.payment_trade_no}} · 复制</button><b v-else>—</b></div>
            <div><span>订单金额</span><b>{{money(picked.amount)}}</b></div>
            <div><span>实付</span><b>{{amount(picked,true)}}</b></div>
            <div><span>应付</span><b>{{amount(picked)}}</b></div>
            <h3>履约时间</h3>
            <div v-for="(label,k) in {created_at:'创建',expires_at:'支付截止',paid_at:'收款',completed_at:'完成'}" :key="k"><span>{{label}}</span><b>{{recordTime(picked[k])}}</b></div>
            <div v-if="picked.ledger_id"><span>余额流水</span><a v-if="!readonly" class="console-text-link" :href="ledgerLink(picked.ledger_id,picked.user_id)">#{{picked.ledger_id}}</a><b v-else>#{{picked.ledger_id}}</b></div>
            <div v-if="picked.seat_user_id"><span>团队席位使用人</span><b>用户 #{{picked.seat_user_id}}</b></div>
            <div v-if="picked.subscription_id"><span>客户订阅</span><button class="admin-identity" @click="showSubscription(picked)">#{{picked.subscription_id}}</button></div>
            <div class="admin-related">
              <button class="admin-identity" @click="show('unmatched',{number:picked.out_trade_no,uid:null,org_id:null})">异常回款</button>
              <a v-if="!readonly" :href="'#/ops?tab=desk&q='+encodeURIComponent(picked.out_trade_no)">相关工单</a>
              <a v-if="!readonly" :href="'#/ops?tab=invoices&q='+encodeURIComponent(picked.out_trade_no)">相关发票</a>
              <a v-if="!readonly && picked.code_id" :href="'#/admin?tab=codes&source=order&code_id='+picked.code_id">内部到账码</a>
              <a v-if="!readonly" :href="'#/ops?tab=audit&q='+encodeURIComponent(picked.out_trade_no)">查单审计</a>
            </div>
          </div>
          <template v-if="!readonly" #footer>
            <n-button v-if="picked.provider!=='sandbox_bank' && ['pending','expired','failed'].includes(picked.display_status)" :loading="busy" @click="confirm(picked,false)">查单并核对</n-button>
            <n-button v-if="['paid','recharging'].includes(picked.display_status)" :loading="busy" @click="confirm(picked,true)">重试履约</n-button>
          </template>
        </n-drawer-content>
      </n-drawer>
      <n-modal v-if="modal" :show="true" preset="card" style="width:min(460px,94vw)" title="核对异常回款" @close="modal=null">
        <div class="ops-stack"><b>记录 #{{modal.id}} · {{modal.reason}}</b>
          <p>提交仅保存核对记录，不会改动订单或余额。</p><n-input type="textarea" v-model:value="note" :maxlength="360" placeholder="填写核对依据与结论"/>
          <n-button type="primary" @click="handle('checkout/checks/'+modal.id)" :loading="busy" :disabled="!note.trim()">确认已核对</n-button></div>
      </n-modal>
    </section></div>`
  };

  // 订单、用户加额和手工账分别编号。现金用整数分，赠送额度单独展示。
  const Books = {
    components:{AdminIntro,AdminEditor,Load,Ic:P.Ic},
    setup(){
      const manual={purchase:"上游采购",expense:"运营支出",refund:"线下退款"};
      const kinds={order:"系统订单",sale:"线下充值",gift:"赠送额度",...manual};
      const methods={wechat:"微信直充",alipay:"支付宝直充",card:"卡网购码",transfer:"转账",other:"其他"};
      const paymentMethods={...methods,wechat:"微信",alipay:"支付宝",card:"卡网"};
      const allMethods={...methods,order:"系统订单"};
      const states={posted:"已入账",void:"已作废",unverified:"缺少收款凭据",unconverted:"待折算"};
      const {channels,sources}=window.BitCommerce;
      const name=p=>Object.hasOwn(channels,p)?channels[p]+" ("+p+")":p;
      const currency=new Intl.NumberFormat("zh-CN",{minimumFractionDigits:2,maximumFractionDigits:2});
      const yuan=fen=>fen==null?"—":(fen<0?"-¥":"¥")+currency.format(Math.abs(fen)/100);
      const quota=n=>n==null?"—":"$"+n.toLocaleString("en-US",{maximumSignificantDigits:15});
      const unitCost=new Intl.NumberFormat("zh-CN",{minimumFractionDigits:4,maximumFractionDigits:6});
      const unitPrice=fen=>fen==null?"—":"¥"+(fen<0.0001?fmt(fen/100):unitCost.format(fen/100))+" / $1";
      const sign=fen=>fen<0?"books-debit":fen>0?"books-credit":"";
      const rateText=r=>r.bps/100+"% + "+yuan(r.fixed_fen)+" / 笔";
      const {signal,currentSession}=P.usePageSession();
      const data=ref(null),updated=ref(null),page=ref(1),size=20;
      const blank={kind:null,platform:null,range:null}, filters=reactive({...blank});
      const modal=ref(""),row=ref(null),busy=ref(false),issue=ref(""),alert=ref(null),rateField=ref(null);
      const forms=ref({}),selected=ref("purchase"),draft=computed(()=>forms.value[selected.value]);
      const poll=P.usePollingGet(30000,()=>{if(!modal.value&&!state.loading.value) state.reload();});
      let active={};
      const state=useFetch(()=>poll.read("/admin/books"+qs({...active,page:page.value,size},{keepAll:true})),d=>{
        if(!d?.summary) throw Error("未收到完整账目，请重试");
        // 不同来源可以同时有一条 #1，不能跨来源检查重复编号。
        for(const item of d.items) P.restoreRecordIds(item,["id","actor_id","void_by","user_id","org_id","ledger_id"]);
        P.restoreRowIds(d.rates,["id","actor_id"]);
        const last=Math.max(1,Math.ceil(d.total/size));
        if(page.value>last){page.value=last;Vue.nextTick(state.reload);return;}
        data.value=d;
        updated.value=Math.floor(Date.now()/1000);
      });
      const jump=n=>{page.value=n;return state.reload();};
      function search(){
        const {kind,platform,range}=filters;
        active={kind,platform,...recordDate(range)};
        return jump(1);
      }
      function reset(){Object.assign(filters,blank);return search();}
      // 按本页的实际内容显示列。未入账的记录没有净额，赠金没有现金收支。
      const fields=[
        {key:"time",title:"发生时间",value:r=>absTime(r.occurred_at)},
        {key:"kind",title:"类型",value:r=>kinds[r.kind]},
        {key:"state",title:"状态",value:r=>states[r.state]},
        {key:"amount",title:"金额",numeric:true,value:r=>r.kind==="gift"?null:yuan(r.amount_fen)},
        {key:"fee",title:"手续费",numeric:true,value:r=>r.kind==="gift"?null:yuan(r.fee_fen)},
        {key:"net",title:"净额",numeric:true,value:r=>r.kind!=="gift"&&r.state==="posted"?(r.net_fen>0?"+":"")+yuan(r.net_fen):null},
        {key:"units",title:"额度",numeric:true,value:r=>r.units>0?quota(r.units):null},
        {key:"user",title:"用户",value:r=>r.user_label},
        {key:"user_id",title:"用户编号",value:r=>r.user_id?"#"+r.user_id:null,href:r=>adminLink("users",{user_id:r.user_id})},
        {key:"org",title:"历史主体",value:r=>r.org_label},
        {key:"org_id",title:"历史主体编号",value:r=>r.org_id?"#"+r.org_id:null},
        {key:"platform",title:"平台",value:r=>r.kind==="expense"||r.source==="credit"?null:name(r.platform)},
        {key:"expense",title:"支出项目",value:r=>r.kind==="expense"?r.platform:null},
        {key:"method",title:"支付方式",value:r=>r.kind==="gift"?"非现金":r.kind==="order"?null:(r.kind==="purchase"?methods:paymentMethods)[r.method]},
        {key:"source",title:"记账来源",value:r=>({order:"订单系统",credit:"用户管理",manual:"手工登记"})[r.source]},
        {key:"order_kind",title:"订单类型",value:r=>sources[r.order_kind]||r.order_kind},
        {key:"order",title:"订单号",value:r=>r.source==="order"?r.out_trade_no||"缺少订单号":null,
          href:r=>r.out_trade_no?adminLink("trade",{number:r.out_trade_no}):null},
        {key:"ledger",title:"余额流水编号",value:r=>r.ledger_id?"#"+r.ledger_id:null,
          href:r=>r.user_id||r.org_id?ledgerLink(r.ledger_id,r.user_id||"-"+r.org_id):null},
        {key:"group",title:"分组名称",value:r=>r.group_name},
        {key:"multiplier",title:"分组倍率",numeric:true,value:r=>r.units>0&&r.multiplier!=null?r.multiplier+" 倍":null},
        {key:"price",title:"等效单价",numeric:true,value:r=>r.unit_cost_fen!=null?unitPrice(r.unit_cost_fen):null},
        {key:"mao",title:"原额（毛）",numeric:true,value:r=>r.mao},
        {key:"mao_fen",title:"每毛折合（分）",numeric:true,value:r=>r.mao_fen},
        {key:"actor",title:"操作人编号",value:r=>r.actor_id?"#"+r.actor_id:null},
        {key:"note",title:"备注",value:r=>r.note},
        {key:"void_reason",title:"作废原因",value:r=>r.void_reason},
        {key:"void_by",title:"作废人编号",value:r=>r.void_by?"#"+r.void_by:null},
        {key:"void_at",title:"作废时间",value:r=>r.void_at?absTime(r.void_at):null},
        {key:"action",title:"操作",value:r=>r.source==="manual"&&r.state==="posted"?"作废":null},
      ];
      const lines=computed(()=>data.value.items.map(item=>{
        const cells={};
        for(const field of fields){
          const value=field.value(item);
          if(value!=null&&value!=="") cells[field.key]={value,href:field.href?.(item)};
        }
        return {item,cells};
      }));
      const columns=computed(()=>fields.filter(field=>lines.value.some(line=>line.cells[field.key])));
      const platforms=computed(()=>data.value?.platforms.map(value=>({label:name(value),value}))||[]);
      const suggestions=computed(()=>{
        const list=draft.value.method==="order"
          ? [...new Set([...Object.keys(channels).filter(k=>!["balance","mock"].includes(k)),...data.value.platforms])]
          : data.value.platforms;
        const q=draft.value.platform.trim().toLowerCase();
        // 自动补全会将 label 写入输入框，渠道中文名仅用于菜单展示。
        return list.filter(v=>name(v).toLowerCase().includes(q));
      });
      const isEntry=computed(()=>modal.value==="entry");
      const choices=computed(()=>!isEntry.value?allMethods:draft.value.kind==="purchase"?methods:paymentMethods);
      const withUnits=computed(()=>draft.value.kind==="purchase");
      const amountLabel=computed(()=>({purchase:"本金（元）",expense:"支出金额（元）",refund:"退款金额（元）"})[draft.value.kind]);
      const stamp=computed(()=>Math.floor(new Date(draft.value.time).valueOf()/1000));
      const matched=computed(()=>data.value.rates.find(r=>r.platform===draft.value.platform.trim() &&
        r.method===draft.value.method && r.effective_at<=stamp.value));
      let initial="",attempt=null;
      function open(mode,item){
        row.value=item;
        issue.value="";
        attempt=null;
        const f={kind:"purchase",platform:filters.platform||"",method:"wechat",time:absTime(Math.floor(Date.now()/1000)).replace(" ","T"),
          amount:"",fee:"",units:"",multiplier:"1",group:"",note:"",rate:"0",fixed:"0",mao:"",reason:""};
        if(mode==="rate"&&item) Object.assign(f,{platform:item.platform,method:item.method,rate:String(item.bps/100),
          fixed:String(item.fixed_fen/100),mao:String(item.mao_fen??"")});
        // 切换类型时分别保留草稿，避免把采购平台、金额或手续费带进运营支出。
        forms.value={purchase:f};
        if(mode==="entry"){
          forms.value.expense={...f,kind:"expense",platform:""};
          forms.value.refund={...f,kind:"refund",platform:""};
        }
        selected.value="purchase";
        initial=JSON.stringify(forms.value);
        modal.value=mode;
        if(mode==="rate"&&item) Vue.nextTick(()=>rateField.value?.focus());
      }
      function conversion(){
        const groups=data.value.by_platform.filter(p=>p.unconverted_count);
        const platform=groups.length===1?groups[0].platform:"";
        const current=data.value.rates.find(r=>r.platform===platform&&r.method==="order"&&r.effective_at<=Date.now()/1000);
        open("rate",current||{platform,method:"order",bps:0,fixed_fen:0});
      }
      P.useAdminDraftGuard(computed(()=>busy.value||!!modal.value&&JSON.stringify(forms.value)!==initial));
      // 输入框保留原始小数，不默默舍掉第三位或把清空的手续费当作零。
      const hundredths=s=>/^(?:\d+(?:\.\d{0,2})?|\.\d{1,2})$/.test(s.trim())?Math.round(Number(s)*100):NaN;
      const real=s=>/^(?:\d+\.?\d*|\.\d+)$/.test(s.trim())?Number(s):NaN;
      const validMoney=v=>v>=0&&v<=1e12;
      const quote=computed(()=>{
        const f=draft.value,amount=hundredths(f.amount),r=matched.value;
        const auto=!f.fee.trim();
        const fee=!auto?hundredths(f.fee):!r?0:validMoney(amount)?
          Number((BigInt(amount)*BigInt(r.bps)+5000n)/10000n)+r.fixed_fen:NaN;
        const net=validMoney(amount)&&amount>0&&(auto||validMoney(fee))?-amount-fee:null;
        const units=real(f.units),multiplier=real(f.multiplier);
        const cost=net!=null&&units>0&&multiplier>0&&f.kind==="purchase"?-net*multiplier/units:null;
        return {amount,auto,fee,net,units,multiplier,cost};
      });
      function payload(){
        const f=draft.value;
        if(modal.value==="void"){
          if(!f.reason.trim()) throw Error("请填写作废原因");
          return {reason:f.reason.trim()};
        }
        const platform=f.platform.trim(),method=f.method;
        if(!platform||platform.length>120) throw Error(f.kind==="expense"?"请填写支出项目，最多 120 个字符":"请输入平台名称，最多 120 个字符");
        if(!(stamp.value>0)) throw Error("请选择有效时间");
        if(modal.value==="rate"){
          const bps=hundredths(f.rate),fixed_fen=hundredths(f.fixed);
          if(!(bps>=0&&bps<=10000)) throw Error("费率应在 0% 至 100% 之间，最多两位小数");
          if(!validMoney(fixed_fen)) throw Error("请填写非负固定手续费，最多两位小数");
          const mao_fen=method==="order"&&f.mao.trim()?real(f.mao):null;
          if(mao_fen!=null&&(!(mao_fen>=0.000001&&mao_fen<=1e6)||(f.mao.trim().split(".")[1]?.length||0)>6))
            throw Error("每毛折合金额应在 0.000001 至 1000000 分之间，最多六位小数");
          return {platform,method,bps,fixed_fen,mao_fen,effective_at:stamp.value};
        }
        const {amount,fee,auto,units,multiplier}=quote.value;
        if(!(validMoney(amount)&&amount>0)) throw Error("金额须大于 0，最多两位小数，上限 100 亿元");
        if(!auto&&!validMoney(fee)) throw Error("手续费不能为负，最多两位小数，上限 100 亿元");
        if(withUnits.value&&!(units>0&&units<=1e12&&multiplier>0&&multiplier<=1e12))
          throw Error("请填写大于 0 的额度和分组倍率，上限为一万亿");
        return {kind:f.kind,platform,method,occurred_at:stamp.value,amount_fen:amount,fee_fen:auto?null:fee,
          units:withUnits.value?units:0,multiplier:withUnits.value?multiplier:1,
          group_name:withUnits.value?f.group.trim():"",note:f.note.trim()};
      }
      async function submit(){
        if(busy.value||!currentSession()) return;
        issue.value="";
        try{
          const body=payload(),mode=modal.value;
          const path=mode==="void"?"entries/"+row.value.id+"/void":mode==="rate"?"rates":"entries";
          if(mode!=="void"){
            const signature=JSON.stringify(body);
            if(attempt?.signature!==signature) attempt={signature,key:crypto.getRandomValues(new Uint32Array(4)).join("-")};
            body.idem_key=attempt.key;
          }
          busy.value=true;
          const saved=await api("POST","/admin/books/"+path,body,{signal,reportBodyInterruptions:true});
          if(!currentSession()) return;
          if(!saved?.ok) throw Error("未收到保存结果，请核对账目后重试");
          modal.value="";
          if(mode==="entry"&&saved.fee_fen!=null&&saved.fee_fen!==quote.value.fee)
            msg.warning("账目已保存，实际手续费为 "+yuan(saved.fee_fen)+"，与试算不同，请核对平台费率");
          else msg.success(mode==="void"?"账目已作废":mode==="rate"?"平台费率已保存":"账目已保存");
          if(mode==="entry") await jump(1);
          else await state.reload();
        }catch(e){
          if(!currentSession()) return;
          issue.value=e.message;
          Vue.nextTick(()=>alert.value?.scrollIntoView({block:"nearest"}));
        }
        finally{busy.value=false;}
      }
      return {...state,filters,search,reset,jump,page,size,data,updated,summary:computed(()=>data.value?.summary),
        platforms,suggestions,manual,kinds,kindOptions:recordOptions(kinds),allMethods,choices,open,conversion,alert,
        modal,row,draft,selected,isEntry,amountLabel,withUnits,matched,quote,submit,busy,issue,rateField,
        lines,columns,name,rateText,yuan,quota,unitPrice,sign,nf,absTime,adminLink};
    },
    template:`
      <AdminIntro title="记账与利润" note="按现金收支计算。采购全额计入付款当天，未按额度消耗分摊。手工记账不改余额，也不执行退款。">
        <n-button :disabled="!data||!!error" @click="open('rate')">平台费率</n-button>
        <n-button type="primary" :disabled="!data||!!error" @click="open('entry')"><template #icon><Ic name="plus" :size="16"/></template>记一笔</n-button>
      </AdminIntro>
      <section class="admin-surface admin-list books-page">
        <form class="books-search" @submit.prevent="search">
          <n-select aria-label="账目类型" v-model:value="filters.kind" :options="kindOptions" clearable placeholder="全部类型"/>
          <n-select aria-label="平台筛选" v-model:value="filters.platform" :options="platforms" clearable filterable placeholder="全部平台"/>
          <n-date-picker type="daterange" v-model:value="filters.range" clearable start-placeholder="开始日期" end-placeholder="结束日期"/>
          <div class="record-actions">
            <n-button attr-type="submit" type="primary" :loading="loading">查询</n-button>
            <n-button @click="reset">重置</n-button>
            <n-button @click="reload" :disabled="loading">刷新</n-button>
          </div>
        </form>
        <Load :loading="loading" :error="error" :on-retry="reload">
          <template v-if="summary">
            <dl class="books-totals" aria-label="现金收支与赠金">
              <div><dt>现金收入</dt><dd>{{yuan(summary.income_fen)}}<small>订单与线下实收</small></dd></div>
              <div><dt>现金支出</dt><dd>{{yuan(summary.out_fen)}}<small>含退款和手续费</small></dd></div>
              <div class="books-balance"><dt>现金结余</dt><dd :class="sign(summary.profit_fen)">{{yuan(summary.profit_fen)}}<small>收入减去支出</small></dd></div>
              <div class="books-gift"><dt>赠送额度</dt><dd>{{quota(summary.gift_units)}}<small>{{nf(summary.gift_count)}} 笔，不计入现金</small></dd></div>
            </dl>
            <dl class="books-parts" aria-label="现金收支分项">
              <div><dt>订单实收</dt><dd>{{yuan(summary.order_fen)}}<small>{{nf(summary.order_count)}} 笔</small></dd></div>
              <div><dt>线下实收</dt><dd>{{yuan(summary.sale_fen)}}<small>额度 {{quota(summary.sale_units)}}</small></dd></div>
              <div><dt>上游采购</dt><dd>{{yuan(summary.purchase_fen)}}</dd></div>
              <div><dt>运营支出</dt><dd>{{yuan(summary.expense_fen)}}</dd></div>
              <div><dt>线下退款</dt><dd>{{yuan(summary.refund_fen)}}</dd></div>
              <div><dt>手续费</dt><dd>{{yuan(summary.fee_fen)}}</dd></div>
            </dl>
            <p class="books-help">付费充值和赠金会自动记账。<a class="console-text-link" :href="adminLink('users')">去用户列表增加额度</a></p>
            <p v-if="summary.unverified_count||summary.unconverted_count||summary.void_count" class="books-excluded">
              <b>未计入收支</b>
              <span v-if="summary.unverified_count">{{summary.unverified_count}} 笔缺少收款凭据</span>
              <span v-if="summary.unconverted_count">{{summary.unconverted_count}} 笔待折算，共 {{summary.unconverted_mao}} 毛
                <n-button text type="primary" @click="conversion">设置折算</n-button>
              </span>
              <span v-if="summary.void_count">{{summary.void_count}} 笔已作废</span>
            </p>
            <details class="books-platforms" v-if="data.by_platform.length>1">
              <summary>按平台查看收支（{{data.by_platform.length}}）</summary>
              <table class="books-table" aria-label="各平台汇总">
                <thead><tr><th>平台</th><th>收入</th><th>支出</th><th>其中手续费</th><th>现金结余</th><th v-if="summary.sale_units">线下充值额度</th><th v-if="summary.gift_count">赠送额度</th></tr></thead>
                <tbody><tr v-for="p in data.by_platform" :key="p.platform">
                  <td class="books-wide" data-label="平台">{{name(p.platform)}}</td>
                  <td data-label="收入">{{yuan(p.income_fen)}}</td><td data-label="支出">{{yuan(p.out_fen)}}</td>
                  <td data-label="其中手续费">{{yuan(p.fee_fen)}}</td><td data-label="现金结余" :class="sign(p.profit_fen)">{{yuan(p.profit_fen)}}</td>
                  <td v-if="summary.sale_units" data-label="线下充值额度">{{quota(p.sale_units)}}</td>
                  <td v-if="summary.gift_count" data-label="赠送额度">{{quota(p.gift_units)}}</td>
                </tr></tbody>
              </table>
            </details>
            <div class="admin-split admin-list-meta">
              <div><b>账目明细</b>共 {{nf(data.total)}} 条</div>
              <span class="ae-muted">账目自动更新 · {{absTime(updated).slice(11)}} 已刷新</span>
            </div>
            <div v-if="data.items.length" class="books-scroll" role="region" tabindex="0" aria-label="账目明细，可横向滚动">
              <table class="books-table books-lines" aria-label="账目明细">
                <thead><tr><th v-for="c in columns" :key="c.key" scope="col" :class="{'books-number':c.numeric}">{{c.title}}</th></tr></thead>
                <tbody><tr v-for="{item:r,cells} in lines" :key="r.source+'-'+r.id" :class="{'books-void':r.state==='void'}">
                  <td v-for="c in columns" :key="c.key" :data-label="c.title" :data-column="c.key"
                      :class="{'books-number':c.numeric,'books-blank':!cells[c.key]}">
                    <template v-if="!cells[c.key]">—</template>
                    <n-button v-else-if="c.key==='action'" text type="error" @click="open('void',r)">作废</n-button>
                    <a v-else-if="cells[c.key].href" class="console-text-link" :href="cells[c.key].href">{{cells[c.key].value}}</a>
                    <strong v-else-if="c.key==='net'" :class="sign(r.net_fen)">{{cells[c.key].value}}</strong>
                    <span v-else-if="c.key==='state'" :class="{'books-warning':r.state==='unconverted'||r.state==='unverified'}">{{cells[c.key].value}}</span>
                    <template v-else>{{cells[c.key].value}}</template>
                  </td>
                </tr></tbody>
              </table>
            </div>
            <n-empty v-else description="没有匹配的账目" style="padding:36px 0"/>
            <div v-if="data.total>size" class="admin-pager admin-split">
              <span>每页 {{size}} 条 · 第 {{page}} 页</span>
              <n-pagination :page="page" :page-size="size" :item-count="data.total" :page-slot="5" :disabled="loading" @update:page="jump"/>
            </div>
          </template>
        </Load>
      </section>
      <AdminEditor v-if="modal" :show="true" @update:show="modal=''" :busy="busy"
        :title="isEntry?'记一笔':modal==='rate'?'平台费率':'作废账目'"
        :action="isEntry?'保存账目':modal==='rate'?'保存费率':'确认作废'" :danger="modal==='void'"
        :disabled="modal==='void'&&!draft.reason.trim()" @submit="submit">
        <div class="books-form" :inert="busy">
          <template v-if="modal==='void'">
            <p>{{absTime(row.occurred_at)}} · {{row.platform}} · {{kinds[row.kind]}} #{{row.id}}</p>
            <p>作废后，净额 {{yuan(row.net_fen)}} 将从统计中扣除，原记录和原因仍可查看。不会改变余额或执行退款。</p>
            <label>作废原因<n-input type="textarea" :rows="3" :maxlength="1000" v-model:value="draft.reason" placeholder="填写作废原因" :input-props="{'aria-label':'作废原因'}"/></label>
          </template>
          <template v-else>
            <RubberSegment v-if="isEntry" label="记账类型" v-model:value="selected" :options="manual"/>
            <div class="ae-grid">
              <p v-if="draft.kind==='expense'" class="ae-full console-section-note">记录服务器、域名、网络等日常开支，计入支出并扣减现金结余。已登记的采购款、手续费和退款无需再填。</p>
              <label v-if="draft.kind==='expense'">支出项目
                <n-input v-model:value="draft.platform" :maxlength="120" :input-props="{'aria-label':'支出项目'}" placeholder="例如服务器月租"/>
              </label>
              <label v-else>平台
                <n-auto-complete :get-show="()=>true" blur-after-select v-model:value="draft.platform" :options="suggestions" :render-label="o=>name(o.value)"
                  :input-props="{'aria-label':'平台',maxlength:120}" :placeholder="draft.method==='order'?'选择或输入收款渠道标识':'选择或输入平台名称'"/>
              </label>
              <label>{{isEntry?'发生时间':'生效时间'}}
                <input class="books-time" type="datetime-local" step="1" v-model="draft.time" :aria-label="isEntry?'发生时间':'生效时间'"/>
              </label>
              <div class="ae-full">
                <RubberSegment label="收付方式" v-model:value="draft.method" :options="choices"/>
                <p v-if="draft.method==='card'&&draft.kind==='purchase'" class="console-section-note">在外部卡网购买上游兑换码，按购码本金和实际到账额度记账。这里不会生成或兑换本站的码。</p>
                <p v-if="draft.method==='order'" class="console-section-note">平台请填写订单的收款渠道标识，如 wechat 或 alipay。毛支付可在此设置折算。</p>
              </div>
              <template v-if="isEntry">
                <label>{{amountLabel}}<n-input v-model:value="draft.amount" placeholder="不含手续费" :input-props="{inputmode:'decimal','aria-label':amountLabel}"/></label>
                <label>手续费（元）<n-input v-model:value="draft.fee" clearable placeholder="留空自动计算，填 0 免收" :input-props="{inputmode:'decimal','aria-label':'手续费（元）'}"/></label>
                <template v-if="withUnits">
                  <label>到账额度（$）
                    <n-input v-model:value="draft.units" placeholder="充值后实际到账额度" :input-props="{inputmode:'decimal','aria-label':'到账额度（$）'}"/>
                  </label>
                  <label>分组倍率<n-input v-model:value="draft.multiplier" placeholder="默认 1" :input-props="{inputmode:'decimal','aria-label':'分组倍率'}"/></label>
                  <label>分组名称<n-input v-model:value="draft.group" :maxlength="120" placeholder="选填" :input-props="{'aria-label':'分组名称'}"/></label>
                </template>
                <label :class="{'ae-full':!withUnits}">备注<n-input v-model:value="draft.note" :maxlength="1000" placeholder="选填，如交易号或客户名称" :input-props="{'aria-label':'备注'}"/></label>
                <div class="books-preview ae-full" aria-live="polite">
                  <div><span>手续费 · {{!quote.auto?'本次手填':matched?rateText(matched):'未设费率，按 0 元'}}</span><b>{{quote.fee>=0?yuan(quote.fee):'—'}}</b></div>
                  <div><span>实际支出</span><strong>{{quote.net==null?'—':yuan(-quote.net)}}</strong></div>
                  <div v-if="draft.kind==='purchase'"><span>等效单价 · 实际支出 × 倍率 ÷ 到账额度</span><b>{{unitPrice(quote.cost)}}</b></div>
                </div>
                <p class="ae-full ae-muted">只登记已发生的支出，不改余额，也不执行退款。付费充值和赠金请<a class="console-text-link" :href="adminLink('users')">去用户列表增加额度</a>，系统会自动记账。</p>
              </template>
              <template v-else>
                <label>费率（%）<n-input ref="rateField" v-model:value="draft.rate" placeholder="百分比，如 0.6" :input-props="{inputmode:'decimal','aria-label':'费率（%）'}"/></label>
                <label>固定手续费（元）<n-input v-model:value="draft.fixed" placeholder="每笔固定金额" :input-props="{inputmode:'decimal','aria-label':'固定手续费（元）'}"/></label>
                <label v-if="draft.method==='order'" class="ae-full">每毛折合（分）
                  <n-input v-model:value="draft.mao" placeholder="留空则毛支付不计入收支" :input-props="{inputmode:'decimal','aria-label':'每毛折合（分）'}"/>
                </label>
                <p class="ae-full ae-muted">按本金乘以费率，四舍五入到分，再加固定手续费。每个平台和方式分别设置，手工账目保存后手续费不变。</p>
                <p class="ae-full books-warning" v-if="draft.method==='order'">系统订单按完成时间匹配费率。将生效时间设在过去，会重算对应订单，可能改变历史收支和结余。</p>
                <div v-if="data.rates.length" class="ae-full books-history">
                  <b>费率历史</b>
                  <div v-for="r in data.rates" :key="r.id">
                    <div>{{name(r.platform)}} · {{allMethods[r.method]}}<small>{{absTime(r.effective_at)}} 生效</small></div>
                    <span>{{rateText(r)}}<small v-if="r.mao_fen!=null">每毛 {{r.mao_fen}} 分</small></span>
                    <n-button text type="primary" @click="open('rate',r)">套用</n-button>
                  </div>
                </div>
              </template>
            </div>
          </template>
          <p class="books-debit" role="alert" v-if="issue" ref="alert">{{issue}}</p>
        </div>
      </AdminEditor>`,
  };

  // 仅允许已随站点发布的图标。目录、已安装卡片和详情共用同一组品牌标识。
  const brandIcons = new Set([
    "elevenlabs","v0","agnesai","githubcopilot","doubao-color","kimi","opencode","qoder-color",
    "devin-color","xai","commandcode","xiaomimimo","cursor","kiro-color","workbuddy-color",
    "cline","trae-color","nousresearch","sensenova-color","huaweicloud-color","googlecloud-color",
    "workersai-color","bedrock-color","aws-color","magpie","aistudio","tabbit-color","speedai-color",
    "antigravity-color","mistral-color","spark-color","junie-color","meta-color","baidu-color",
    "claude-color","openai","minimax-color","gemini-color","qwen-color","stepfun-color",
  ]);
  const pluginIcons = new Map([
    "gumloop.ico","atomcode.png","joycode.ico","zcode.png","factory.png","warp.png","zed.png","catpaw.png",
    "intern-inkstone.svg","subq.svg","musicbuddy.png","mclaw.png","deepaicode.svg","teleagent.svg",
    "xfyun-maas.svg","muse.svg","muse-web.svg","bailucode.svg","sparkdash.png","scnet.png","litellm.svg",
    "meoo.png","ccode.svg","relay-pool.svg","ujn-web.svg","fingerprint.svg","opendesign.svg","loomy.png",
    "autoclaw.ico","magnific.ico","river.ico","sap-aicore.svg","orcaterm.svg","dia.png","lobsterai.png",
    "mobook.svg","joyclaw.ico","today.png",
  ].map(file=>[file.split(".")[0],file]));
  const brandAliases = new Map(Object.entries({
    "magpie-fingerprint-lab":"fingerprint","today-global":"today",
    "autoclaw-cn":"autoclaw","qoder-cn":"qoder-color","qoder-team":"qoder-color","qwenwork":"qwen-color",
    "minimax-code-global":"minimax-color","minimax-design-global":"minimax-color","workbuddy-ai":"workbuddy-color",
    agnes:"agnesai","agnes-cn":"agnesai","agnes-code":"agnesai","agnes-code-cn":"agnesai",
    "github-copilot":"githubcopilot","doubao-work":"doubao-color",doubao:"doubao-color",
    "gemini-web":"gemini-color","gemini-decision":"gemini-color","gemini-mcp-bridge":"gemini-color",
    "kimi-work":"kimi","opencode-zen-free":"opencode",qoder:"qoder-color",devin:"devin-color",grok:"xai",
    "commandcode-plan":"commandcode","mimo-app":"xiaomimimo",kiro:"kiro-color",
    "minimax-code":"minimax-color","minimax-design":"minimax-color",workbuddy:"workbuddy-color",
    "trae-cn":"trae-color","trae-global":"trae-color","nous-portal":"nousresearch",raccoon:"sensenova-color",
    "sensenova-token-plan":"sensenova-color",xiaohuanxiong:"sensenova-color",
    codearts:"huaweicloud-color",deveco:"huaweicloud-color","gcp-ai":"googlecloud-color",stepcode:"stepfun-color",
    "cloudflare-workers-ai":"workersai-color","openai-decisions":"openai","codex-aeon":"openai",
    "bedrock-sso":"bedrock-color","aws-quick":"aws-color","magpie-providers-hub":"magpie",
    astudio:"aistudio",tabbit:"tabbit-color",codar:"speedai-color","agy-cli":"antigravity-color",
    "agy-tui":"antigravity-color","mistral-vibe":"mistral-color","xfyun-coding":"spark-color",
    junie:"junie-color","qwen-token-plan-cookie":"qwen-color",comate:"baidu-color",
  }));
  const pluginLogo = item => {
    for (const key of [item.package, item.remote, item.providers?.[0], item.id, item.icon]) {
      const name = brandAliases.get(key) || key;
      if (brandIcons.has(name)) return "/static/model-icons/"+name+".svg";
      if (pluginIcons.has(name)) return "/static/plugin-icons/"+pluginIcons.get(name);
    }
    return "";
  };
  const PluginLogo = {
    props:["item"],
    setup(props) {
      const broken = ref("");
      return () => {
        const item = props.item, src = pluginLogo(item);
        const fallback = item.package ? "puzzle" : item.icon || "puzzle";
        const show = src && broken.value !== src;
        return h("span",{class:["tool-glyph",{"has-logo":show}],"data-kind":fallback,"aria-hidden":"true"},
          show ? h("img",{key:src,src,alt:"",width:26,height:26,onError:()=>{broken.value=src;}})
            : h(P.Ic,{name:fallback,size:21}));
      };
    },
  };

  const pageBase="/admin/plugins/magpie/fingerprint";

  // Runs in an opaque-origin frame. No session cookies, CSRF tokens or local service keys.
  function bootFingerprint() {
    addEventListener("message",async event=>{
      if (event.source!==parent || !event.ports[0]) return;
      const bridge=event.ports[0];
      const {modules,style,theme}=event.data;
      const base=new URL("api/",document.baseURI);
      window.fetch=(input,init={})=>new Promise((resolve,reject)=>{
        const url=new URL(input,base);
        if (!url.href.startsWith(base.href)) return reject(new Error("无效的插件地址"));
        const {port1,port2}=new MessageChannel();
        const abort=()=>{
          port1.postMessage("abort");
          reject(new DOMException("请求已取消","AbortError"));
        };
        if (init.signal?.aborted) return abort();
        init.signal?.addEventListener("abort",abort,{once:true});
        port1.onmessage=({data})=>{
          if (data.error) reject(new Error(data.error));
          else resolve(new Response(data.body,{status:data.status,headers:{"content-type":data.type}}));
        };
        bridge.postMessage({method:init.method||"GET",path:url.href.slice(base.href.length),body:init.body},[port2]);
      });
      // Fragment links otherwise resolve against the embedding document in srcdoc.
      document.addEventListener("click",e=>{
        const href=e.target.closest?.('a[href^="#"]')?.getAttribute("href");
        if (href) { e.preventDefault(); location.hash=href; }
      });
      try {
        const css=document.createElement("style");
        css.textContent=style;
        document.head.append(css);
        const imports={};
        modules["fp/app.js"]=modules["fp/app.js"].replace("new URLSearchParams(location.search)",
          'new URLSearchParams("embedded=1&lang=zh&theme='+theme+'")');
        for (const [id,src] of Object.entries(modules)) {
          imports[id]=URL.createObjectURL(new Blob([src],{type:"text/javascript"}));
        }
        const map=document.createElement("script");
        map.type="importmap";
        map.textContent=JSON.stringify({imports});
        document.head.append(map);
        await import("fp/app.js");
      } catch {
        document.getElementById("app").textContent="页面加载失败，请检查插件版本和浏览器兼容性。";
      }
    },{once:true});
  }

  const FingerprintPage = {
    setup() {
      const frame=ref(null), ready=ref(false), error=ref("");
      const channel=new MessageChannel(), lifetime=new AbortController();
      const srcdoc=`<!doctype html><html lang="zh"><head><meta charset="utf-8">
        <meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline' blob:; style-src 'unsafe-inline'; img-src data: blob:; base-uri 'none'; form-action 'none'">
        </head><body><div id="app" class="app"></div><script>(${bootFingerprint.toString()})()</script></body></html>`;
      let resources;
      Vue.onMounted(async()=>{
        try { resources=await api("GET",pageBase+"/ui"); ready.value=true; }
        catch (e) { error.value=e.message; }
      });
      channel.port1.onmessage=async ({ports,data})=>{
        const reply=ports[0];
        if (!reply) return;
        const {path,method,body}=data;
        const abort=new AbortController();
        reply.onmessage=()=>abort.abort();
        try {
          const url=new URL(path,location.origin+"/api/");
          if (url.origin!==location.origin || !url.pathname.startsWith("/api/") ||
              !["GET","POST","PATCH","PUT","DELETE"].includes(method) ||
              (body!==undefined && typeof body!=="string")) throw Error();
          const res=await fetch(P.BASE+"/api"+pageBase+url.pathname+url.search,{
            method,body,credentials:"same-origin",redirect:"error",
            headers:{...P.authHeaders(),"Content-Type":"application/json"},
            signal:AbortSignal.any([lifetime.signal,abort.signal])
          });
          const meta={status:res.status,type:res.headers.get("content-type")};
          // Transfer the stream so that the events feed is never buffered as a whole.
          reply.postMessage({...meta,body:res.body},res.body?[res.body]:[]);
        } catch { reply.postMessage({error:"页面服务连接失败"}); }
      };
      function mount() {
        frame.value.contentWindow.postMessage({...resources,theme:P.dark.value?"dark":"light"},"*",[channel.port2]);
      }
      Vue.onUnmounted(()=>{ lifetime.abort(); channel.port1.close(); });
      return {frame,ready,error,srcdoc,mount};
    },
    template:`
      <n-alert v-if="error" type="error">{{error}}</n-alert>
      <iframe v-else-if="ready" ref="frame" title="模型指纹检测" sandbox="allow-scripts" referrerpolicy="no-referrer"
        style="display:block;width:100%;height:calc(94dvh - 86px);border:0" :srcdoc="srcdoc" @load.once="mount"></iframe>
      <n-spin v-else size="small"/>`
  };

  const pluginKinds = {provider:"供应商",page:"页面插件",middleware:"中间件",tools:"工具插件",agent:"智能体",github:"GitHub 仓库",unknown:"npm 包"};
  const unsupported = row => row.blocked || "";
  // 查询和核对版本共用同一解析，URL 只用于提取包名，绝不传给服务端抓取。
  function parseNpmInput(input) {
    let value = (input || "").trim();
    const link = value.match(/^https:\/\/(?:www\.)?npmjs\.com\/package\/([^?#]+)(?:[?#].*)?$/i);
    if (link) {
      try { value = decodeURIComponent(link[1]).replace(/\/$/,"").replace(/\/v\/([^/]+)$/,"@$1"); }
      catch { return null; }
    }
    const parts = value.match(/^((?:@[a-z0-9][\w.-]*\/)?[a-z0-9][\w.-]*)(?:@(\d+\.\d+\.\d+(?:[-+][\w.-]+)?))?$/);
    if (!parts || parts[1].length>214 || parts[2]?.length>80) return null;
    return {package:parts[1],version:parts[2]};
  }

  const installStage = {
    resolve:"核对安装版本",connect:"正在连接下载源",download:"正在下载插件包",
    verify:"正在核对安装包",cached:"使用已下载的安装包",unpack:"正在检查文件",install:"正在安装插件",
    dependencies:"正在安装运行依赖",inspect:"正在检查兼容性",publish:"正在保存插件"
  };
  function transferSize(bytes) {
    if (bytes<1024) return bytes+" B";
    if (bytes<1048576) return (bytes/1024).toFixed(1)+" KiB";
    return (bytes/1048576).toFixed(2)+" MiB";
  }

  const InstallProgress = {
    props:["initial","resumed"],
    emits:["finish"],
    setup(props,{emit}) {
      const data=ref(props.initial), offline=ref(false);
      const percent=computed(()=>{
        const {total,received}=data.value;
        return total>0 ? Math.min(100,Math.floor(100*received/total)) : null;
      });
      const eta=computed(()=>{
        const {stage,total,received,bytes_per_second:rate,idle}=data.value;
        return stage==="download" && idle<3 && total>received && rate>0 ? Math.ceil((total-received)/rate) : 0;
      });
      let timer, stopped=false;
      async function poll() {
        try {
          const {progress}=await api("GET","/admin/plugins/magpie/progress",undefined,{timeout:4500});
          if (stopped) return;
          offline.value=false;
          if (progress && progress.package===props.initial.package && progress.version===props.initial.version) {
            data.value=progress;
          } else if (props.resumed) {
            emit("finish");
            return;
          }
        } catch { offline.value=true; }
        if (!stopped) timer=setTimeout(poll,offline.value?1800:600);
      }
      Vue.onMounted(()=>{timer=setTimeout(poll,200);});
      Vue.onUnmounted(()=>{stopped=true; clearTimeout(timer);});
      return {data,percent,eta,offline,installStage,transferSize};
    },
    template:`
<section class="plugin-transfer">
  <div v-if="resumed" class="transfer-name">{{data.package}} · v{{data.version}}</div>
  <div class="transfer-line">
    <strong role="status">{{installStage[data.stage]}}</strong>
    <b v-if="data.stage==='download' && percent!=null">{{percent}}%</b>
    <small v-else>已用 {{data.elapsed||0}} 秒</small>
  </div>
  <progress aria-label="插件下载进度" v-if="data.stage==='download' && percent!=null" :value="data.received" :max="data.total"></progress>
  <progress aria-label="安装中" v-else></progress>
  <div class="transfer-line" v-if="data.stage==='download'">
    <span>{{transferSize(data.received)}}<template v-if="data.total"> / {{transferSize(data.total)}}</template></span>
    <span v-if="data.bytes_per_second">平均 {{transferSize(data.bytes_per_second)}}/s</span>
    <span v-if="eta">约剩 {{eta}} 秒</span>
  </div>
  <div class="transfer-line" v-if="data.source">
    <span>{{data.fallback?'镜像不可用，已切换至 npm 官方源':data.source==='github'?'GitHub':data.source==='community'?'社区发布仓库':data.source==='npmmirror'?'国内镜像 · npmmirror':'npm 官方源'}}</span>
    <span v-if="data.retries">已重试 {{data.retries}} 次</span>
    <span v-if="data.stage==='download' && percent!=null">已用 {{data.elapsed}} 秒</span>
  </div>
  <span v-if="offline" class="transfer-wait">进度连接暂时中断，正在重连…</span>
  <span v-else-if="data.stage==='download' && data.idle>=4" class="transfer-wait">已等待 {{data.idle}} 秒，正在接收下一段数据…</span>
</section>`
  };

  const MagpieMarket = {
    components:{Ic:P.Ic,PluginLogo,InstallProgress},
    props:["providers","initial","search"],
    emits:["back","installed","manage"],
    setup(props,{emit}) {
      const local=props.initial?.startsWith("upload:");
      const entries=ref([]), extensions=ref([]), q=ref(local?"":props.initial || props.search || ""), page=ref(1), loading=ref(false);
      const problem=ref(""), runtime=ref(""), bun=ref(false), preview=ref(null);
      const mirror=ref(false);
      try { mirror.value=localStorage.getItem("bitapi.plugin.mirror")==="true"; } catch {}
      function setMirror(value) {
        mirror.value=value;
        try { localStorage.setItem("bitapi.plugin.mirror",String(value)); } catch {}
      }
      const checking=ref(""), saving=ref(false), failure=ref("");
      const installed=computed(()=>new Map(props.providers.filter(p=>p.package&&p.installed).map(p=>[p.package,p])));
      const input=computed(()=>parseNpmInput(q.value));
      const githubLink=computed(()=>/^(?:https:\/\/(?:www\.)?github\.com\/|github:|github\.com\/|[\w-]+\/[\w.-]+\/?$)/i.test((q.value||"").trim()));
      const kind=ref("all"), source=ref(local?"upload":"catalog"), status=ref("all"), hits=ref([]);
      const urls=ref([]), draft=ref(""), editing=ref(false), updating=ref(false);
      const sources=[["catalog","全部目录"],["custom","自定义"],["npm","npm"],["github","GitHub"],["upload","本地上传"]];
      const remote=computed(()=>["npm","github"].includes(source.value));
      const match=computed(()=>{
        if(remote.value) return hits.value;
        const term=(input.value?.package || q.value?.trim() || "").toLowerCase();
        const visible=r=>source.value!=="custom" || r.source==="custom";
        if(!term) return [...entries.value,...extensions.value].filter(visible);
        return [...entries.value,...extensions.value].filter(row=>
          visible(row) && (!input.value?.version || !row.version || row.version===input.value.version) &&
          [row.package,row.name,row.summary,...row.providers].join(" ").toLowerCase().includes(term));
      });
      const pending=ref(false), found=ref(null), lookupError=ref("");
      const matches=computed(()=>{
        const list=found.value ? [found.value,...match.value.filter(r=>r.package!==found.value.package)] : match.value;
        return list.filter(r=>status.value==="all" || (status.value==="installed" ? installed.value.has(r.package) :
          status.value==="check" ? !installed.value.has(r.package)&&!unsupported(r) : !!unsupported(r)));
      });
      const types=computed(()=>[["all","全部"],...Object.entries(pluginKinds)].map(([key,label])=>({
        key,label,n:matches.value.filter(r=>key==="all"||r.kind===key).length
      })).filter(t=>t.key==="all"||t.n||kind.value===t.key));
      const filtered=computed(()=>matches.value.filter(r=>kind.value==="all"||r.kind===kind.value));
      watch([kind,status],()=>{page.value=1;});
      const inventory=[{label:"全部状态",value:"all"},{label:"可核对安装",value:"check"},
        {label:"已安装",value:"installed"},{label:"仅供查看",value:"blocked"}];
      const rows=computed(()=>filtered.value.slice((page.value-1)*10,page.value*10));
      let sequence=0, timer;
      function resetLookup() {
        clearTimeout(timer);
        timer=null;
        sequence++;
        pending.value=false;
        lookupError.value="";
        found.value=null;
        page.value=1;
      }
      const more=ref(false);
      let batch=0;
      async function discover(append=false) {
        if(pending.value)return;
        if(!append){resetLookup();more.value=false;batch=0;}
        const next=batch+1;
        const text=(q.value||"").trim();
        if(!text&&source.value==="npm") return;
        const current=sequence;
        pending.value=true;
        try {
          const data=await api("GET","/admin/plugins/magpie/search"+qs({source:source.value,q:text,page:next}),undefined,{timeout:40000});
          if(current!==sequence) return;
          if(!append)hits.value=data.items;
          else hits.value=[...new Map([...hits.value,...data.items].map(r=>[r.package,r])).values()];
          if(!data.error||data.items.length){more.value=!!data.more;batch=next;}
          lookupError.value=data.error;
        } catch(e) { if(current===sequence) lookupError.value=e.message; }
        finally { if(current===sequence) pending.value=false; }
      }
      function saveSources(){
        updating.value=true;
        api("POST","/admin/plugins/magpie/sources",{urls:draft.value.split(/\r?\n/).map(v=>v.trim()).filter(Boolean)})
          .then(async data=>{urls.value=data.sources;editing.value=false;await refresh();source.value="custom";q.value="";})
          .catch(e=>msg.error(e.message)).finally(()=>{updating.value=false;});
      }
      async function lookup() {
        if(remote.value) return discover();
        const request=input.value;
        if(!request || (pending.value && !timer)) return;
        resetLookup();
        const current=sequence;
        pending.value=true;
        try {
          const row=await api("GET","/admin/plugins/magpie/lookup"+qs(request));
          if(current!==sequence) return;
          const local=match.value.find(r=>r.package===row.package);
          if(local) {
            if(row.name===row.package) row.name=local.name;
            if(!row.providers.length) row.providers=local.providers;
            if(row.kind==="unknown") row.kind=local.kind;
            if(!row.icon) row.icon=local.icon;
          }
          found.value=row;
        } catch(e) { if(current===sequence) lookupError.value=e.message; }
        finally { if(current===sequence) pending.value=false; }
      }
      watch([q,source],([,next],[,prior])=>{
        resetLookup();hits.value=[];more.value=false;batch=0;
        if(next===prior && githubLink.value && next!=="github"){
          source.value="github";
          return;
        }
        if(next!==prior || githubLink.value) {kind.value="all";status.value="all";}
        if(remote.value) {
          if(next==="github" && githubLink.value) timer=setTimeout(()=>discover(),300);
          else if(next!==prior && (next==="github" || q.value?.trim())) discover();
          return;
        }
        if (prior==="upload" && !entries.value.length) refresh();
        if(source.value==="custom" || source.value==="upload") return;
        const request=input.value;
        if(request && (request.version || /^https:\/\//i.test(q.value.trim()) ||
          /^(?:@magpie-community\/|magpie-)/.test(request.package))) {
          pending.value=true;
          timer=setTimeout(lookup,400);
        }
      });
      Vue.onUnmounted(()=>{clearTimeout(timer);sequence++;});
      const refresh=async (force=false)=>{
        if (loading.value) return;
        loading.value=true;
        try {
          const data=await api("GET","/admin/plugins/magpie"+(force?"?refresh=true":""));
          entries.value=data.entries; extensions.value=data.extensions || []; urls.value=data.sources||[];
          problem.value=data.error; runtime.value=data.runtime_error; bun.value=data.bun;
          page.value=1;
        } catch(e) { problem.value=e.message; }
        finally { loading.value=false; }
      };
      const picker=ref(null), hovering=ref(false), uploadError=ref("");
      async function upload(files) {
        hovering.value=false;
        if (runtime.value||checking.value||saving.value||!files?.length) return;
        uploadError.value="";
        const file=files[0];
        if(files.length!==1 || !/\.(zip|tgz|tar\.gz)$/i.test(file.name) || !file.size || file.size>12*1024*1024){
          uploadError.value="请选择一个不超过 12 MiB 的 ZIP 或 TGZ 文件。";
          return;
        }
        checking.value="upload";failure.value="";
        try {
          const data=await api("POST","/admin/plugins/magpie/upload",file);
          preview.value={...data,fileName:file.name,stage:"unpack"};
        } catch(e) {uploadError.value=e.status===413?"文件超过服务器的上传限制，请压缩后重试。":e.message;}
        finally { checking.value=""; }
      }
      const review=async (selected)=>{
        if (checking.value||saving.value||!selected||unsupported(selected)) return;
        const {package:name,version,revision}=selected;
        checking.value=name; failure.value="";
        preview.value={...selected,integrity:null};
        try {
          const info=await api("POST","/admin/plugins/magpie/preview",{package:name,version,revision});
          preview.value={...preview.value,...info,stage:"resolve"};
        } catch(e) { failure.value=e.message; }
        finally { checking.value=""; }
      };
      const install=async (connect=false)=>{
        if (saving.value || !preview.value?.integrity) return;
        saving.value=true; failure.value="";
        const {package:name,version,integrity,previous,revision}=preview.value;
        try {
          const result=await api("POST","/admin/plugins/magpie/install",{package:name,version,integrity,previous,revision,trusted:true,mirror:preview.value.source==="npm"&&mirror.value});
          if(previous&&preview.value.source==="upload") msg.success("已更新本地插件，原有配置已保留");
          else if(result.extension?.pending) msg.warning("已安装，授权或协议待适配");
          else msg.success(result.extension?"已安装"+pluginKinds[result.extension.kind]:result.page?"已安装模型指纹检测，启用后可打开页面":"已安装，可直接连接账号");
          preview.value=null;
          emit("installed",result.extension?[result.extension]:result.page?[result.page]:result.providers,connect);
        } catch(e) { failure.value=e.message; }
        finally {saving.value=false;}
      };
      Vue.onMounted(()=>{
        if(local)return;
        refresh();
        if (props.initial?.startsWith("github:")) {
          const [name,pin]=props.initial.split("@");
          const item=installed.value.get(name);
          q.value=item?.repository||name;
          source.value="github";
          review({package:name,name:item?.name,repository:item?.repository,
            version:pin,revision:pin?item?.revision:undefined});
        }
        else if (props.initial) {
          const target=parseNpmInput(props.initial);
          if (target) review({...installed.value.get(target.package),...target});
        }
        else if (githubLink.value) source.value="github";
        else if (props.search && input.value) lookup();
      });
      return {entries,q,filtered,rows,page,installed,refresh,loading,problem,runtime,bun,
        source,sources,types,kind,status,inventory,remote,editing,draft,urls,saveSources,updating,more,discover,
        input,lookup,pending,lookupError,pluginKinds,unsupported,githubLink,
        preview,review,checking,saving,install,failure,mirror,setMirror,picker,hovering,upload,uploadError,transferSize};
    },
    template:`
<section class="magpie-market">
  <div class="magpie-top">
    <b>插件目录</b>
    <div v-if="source!=='upload'" class="market-actions"><n-button size="small" @click="draft=urls.join(String.fromCharCode(10));editing=true">管理来源</n-button>
      <n-button size="small" secondary :loading="loading" @click="refresh(true)">刷新目录</n-button></div>
  </div>
  <RubberSegment class="market-sources" label="插件来源">
    <button v-for="s in sources" :key="s[0]" type="button" :aria-pressed="source===s[0]" @click="source=s[0]" :disabled="!!checking||saving">{{s[1]}}</button>
  </RubberSegment>
  <template v-if="source==='upload'">
    <input ref="picker" type="file" accept=".zip,.tgz,.tar.gz" hidden @change="upload($event.target.files);$event.target.value=''"/>
    <button type="button" class="market-drop" :class="{'is-over':hovering}" :disabled="!!checking||!!runtime"
      @click="picker.click()" @dragover.prevent="hovering=true" @dragleave="hovering=false" @drop.prevent="upload($event.dataTransfer.files)">
      <n-spin v-if="checking" size="small"/><Ic v-else name="puzzle" :size="26"/>
      <strong>{{checking?'正在核对插件清单…':hovering?'松开以上传插件':'选择插件包或拖放到这里'}}</strong>
      <span>ZIP、TGZ 或 TAR.GZ，最大 12 MiB</span>
    </button>
    <n-alert v-if="runtime||uploadError" type="error" :bordered="false" role="alert">{{runtime||uploadError}}</n-alert>
    <p>把 package.json 和插件入口放在压缩包根目录或同一文件夹中。请移除 node_modules，确认安装后由服务器安装依赖。</p>
    <p>更新本地插件时请上传同名包。GitHub 和 npm 安装的插件分别管理。</p>
  </template>
  <template v-else>
  <form class="magpie-search" @submit.prevent="lookup">
    <n-input v-model:value="q" clearable :placeholder="remote?(source==='npm'?'输入关键词，搜索 npm 插件':'粘贴 GitHub 仓库链接、作者/仓库，或搜索关键词'):'搜索插件，或粘贴 GitHub / npm 链接'" :input-props="{'aria-label':'搜索插件'}">
      <template #prefix><Ic name="search" :size="16"/></template>
    </n-input>
    <n-select style="width:145px;flex:none" v-model:value="status" :options="inventory" aria-label="安装状态"/>
    <n-button attr-type="submit" type="primary" :disabled="remote?(source==='npm'&&!q?.trim()):!input" :loading="pending">{{source==='github'&&githubLink?'读取仓库':remote?'搜索':'查询 npm'}}</n-button>
  </form>
  <RubberSegment class="market-types" label="插件分类">
    <button v-for="t in types" :key="t.key" type="button" :aria-pressed="kind===t.key" @click="kind=t.key">{{t.label}} <span>{{t.n}}</span></button>
  </RubberSegment>
  <n-modal v-model:show="editing" preset="card" title="管理目录来源" style="width:min(92vw,540px)">
    <p>内置目录始终保留。每行填写一个受信任的 GitHub Raw JSON 地址，最多 4 个。新增目录中的包可由管理员确认安装。</p>
    <n-input type="textarea" v-model:value="draft" :rows="5" placeholder="https://raw.githubusercontent.com/owner/repo/main/registry.json"/>
    <template #footer><n-space justify="end"><n-button @click="editing=false">取消</n-button>
      <n-button type="primary" :loading="updating" @click="saveSources">保存来源</n-button></n-space></template>
  </n-modal>
  <n-alert v-if="runtime" type="warning" :bordered="false">{{runtime}}</n-alert>
  <n-alert v-if="problem&&!remote" type="warning" :bordered="false">{{problem}}。{{entries.length?'当前显示已有目录。':'仍可通过完整包名查询 npm。'}}</n-alert>
  <n-alert v-if="lookupError" type="warning" :bordered="false" role="alert">
    {{lookupError}}
    <a v-if="input&&!remote" class="console-text-link" :href="'https://www.npmjs.com/package/'+input.package+(input.version?'/v/'+input.version:'')" target="_blank" rel="noopener noreferrer">在 npm 核对 ↗</a>
  </n-alert>
  <div v-if="!rows.length && (pending||(loading&&!remote))" class="magpie-empty" role="status"><n-spin size="small"/> {{pending?'正在查询插件':'正在读取插件目录'}}</div>
  <div v-else-if="!rows.length && !lookupError" class="magpie-empty">{{source==='custom'&&!urls.length?'可在「管理来源」中添加插件目录':source==='github'?'粘贴公开仓库链接，或输入关键词搜索。':remote?'输入关键词并点击搜索，或切换来源。':'没有匹配的插件，请调整筛选。'}}</div>
  <template v-else-if="rows.length">
    <div class="magpie-meta"><span role="status">{{q?'找到 '+filtered.length+' 个插件':'共 '+filtered.length+' 个插件'}}</span><span v-if="!runtime">Node.js 24 已就绪 · {{bun?'可安装运行依赖':'仅支持无依赖包'}}</span></div>
    <article class="magpie-row" v-for="row in rows" :key="row.package">
      <PluginLogo :item="row"/>
      <div class="magpie-copy">
        <div class="magpie-title"><b>{{row.name}}</b>
          <n-tag size="small" :bordered="false" v-if="row.kind">{{pluginKinds[row.kind]}}</n-tag>
          <code v-if="row.version">v{{row.version}}</code>
        </div>
        <div v-if="row.repository">
          <a class="console-text-link" :href="row.repository" target="_blank" rel="noopener noreferrer">{{row.repository.replace('https://github.com/','')}} ↗</a>
          <code v-if="row.revision"> · {{row.revision.slice(0,8)}}</code>
        </div>
        <code v-else>{{row.package}}</code><small v-if="row.source==='custom'">自定义源</small>
        <p v-if="row.summary || row.providers.length">{{row.summary || row.providers.join('、')}}</p>
        <p class="magpie-blocked" v-if="unsupported(row)">{{unsupported(row)}}</p>
      </div>
      <n-button v-if="installed.has(row.package)" size="small" secondary @click="$emit('manage',installed.get(row.package))">管理 v{{installed.get(row.package).version}}</n-button>
      <n-button v-else-if="row.repository" size="small" type="primary" :disabled="!!runtime||!!checking" :loading="checking===row.package" @click="review(row)">下载并安装</n-button>
      <n-button v-else-if="unsupported(row)" size="small" tag="a" :href="'https://www.npmjs.com/package/'+row.package+(row.version?'/v/'+row.version:'')" target="_blank" rel="noopener noreferrer">查看 npm ↗</n-button>
      <n-button v-else size="small" :disabled="!!runtime||!!checking||!!(input?.version && !row.version)" :loading="checking===row.package" @click="review(row)">查看并安装</n-button>
    </article>
    <n-pagination v-if="filtered.length>10" v-model:page="page" :item-count="filtered.length" :page-size="10" :page-slot="5"/>
  </template>
  <div v-if="remote&&more" style="text-align:center;margin-top:12px"><n-button :loading="pending" @click="discover(true)">加载更多结果</n-button></div>
  </template>
</section>
<n-modal :show="!!preview" preset="card" :title="saving?'正在安装插件':preview?.fileName?(preview.previous?'更新本地插件':'安装本地插件'):preview?.repository?'从 GitHub 安装':'安装插件'" style="width:min(500px,94vw)"
  :closable="!checking&&!saving" :close-on-esc="!checking&&!saving" :mask-closable="false" @update:show="v=>{if(!v)preview=null}">
  <div v-if="preview" class="magpie-review">
    <div class="plugin-name"><PluginLogo :item="preview"/>
      <div><b>{{preview.name||preview.package}}</b>
        <small><template v-if="!preview.repository&&preview.name&&preview.name!==preview.package">{{preview.package}} · </template><template v-if="preview.version">v{{preview.version}}</template></small>
      </div>
    </div>
    <span v-if="checking">正在核对发布信息…</span>
    <InstallProgress v-else-if="saving" :initial="preview"/>
    <template v-else-if="preview.integrity">
      <div v-if="preview.fileName" class="github-release">
        <b>{{pluginKinds[preview.kind]}} · {{preview.fileName}} · {{transferSize(preview.size)}}</b>
        <small v-if="preview.previous">v{{preview.previous_version}} → v{{preview.version}}，替换同名本地插件，保留配置和启停状态。</small>
        <details><summary>查看 SHA-512 校验值</summary><code>{{preview.integrity}}</code></details>
      </div>
      <div v-else-if="preview.repository" class="github-release">
        <b>{{pluginKinds[preview.kind]}} · {{preview.npm_name}}</b>
        <a class="console-text-link" :href="preview.repository+'/commit/'+preview.revision" target="_blank" rel="noopener noreferrer">{{preview.repository.replace('https://github.com/','')}} · {{preview.revision.slice(0,8)}} ↗</a>
      </div>
      <div v-else>{{pluginKinds[preview.kind]}} · {{preview.source==='community'?'社区发布仓库':'npm 官方源'}}</div>
      <div v-if="preview.source==='npm'" class="transfer-setting">
        <label for="install-mirror">国内下载镜像</label>
        <n-switch :value="mirror" @update:value="setMirror" aria-label="国内下载镜像" id="install-mirror"/>
      </div>
      <small v-if="mirror&&preview.source==='npm'">优先使用 npmmirror，缺包或连接失败时自动切换至 npm 官方源。</small>
      <details v-if="preview.dependencies.length"><summary>{{preview.dependencies.length}} 个运行依赖</summary><code>{{preview.dependencies.join('、')}}</code></details>
      <n-alert :bordered="false" type="warning" v-if="preview.extension">
        {{preview.kind==='page'?'页面在隔离窗口中运行。':'安装检查及运行会执行第三方代码，仅安装可信来源。工具可能联网。'}}
        <div v-if="preview.permissions?.length">声明权限 · {{preview.permissions.join('、')}}</div>
      </n-alert>
      <n-alert :bordered="false" type="warning" v-else-if="preview.kind==='page'">启用后插件可联网，单独保存检测记录与手动添加的密钥。检测可能产生上游费用。</n-alert>
      <n-alert :bordered="false" type="warning" v-else>兼容检查会运行第三方代码。插件可联网，使用时可读取渠道密钥和请求内容。</n-alert>
      <small v-if="preview.kind==='provider'">支持 API Key、网页授权和设备码。连接时插件可访问该账号的凭据，OAuth 插件可写入独立缓存。</small>
      <small v-if="preview.kind==='provider'&&!preview.previous">仅安装会保持停用。安装并连接会启用单个兼容供应商，新渠道仅供管理员试用。</small>
      <small v-else-if="!preview.previous||!preview.fileName">安装后默认停用。</small>
      <small v-if="preview.fileName">请在 10 分钟内确认，超时后需重新上传。</small>
    </template>
    <n-alert v-if="failure" type="error" :bordered="false" role="alert">{{failure}}</n-alert>
  </div>
  <template #footer v-if="!saving"><n-space justify="end">
    <n-button :disabled="!!checking" @click="preview=null">取消</n-button>
    <template v-if="preview?.integrity&&preview.kind==='provider'&&!preview.previous">
      <n-button @click="install()">仅安装</n-button>
      <n-button type="primary" @click="install(true)">安装并连接</n-button>
    </template>
    <n-button v-else-if="preview?.integrity" type="primary" @click="install()">{{failure?'重试安装':preview.fileName&&preview.previous?'确认更新':preview.repository?'确认下载并安装':'确认安装'}}</n-button>
    <n-button v-else-if="failure" type="primary" @click="review(preview)">重新获取版本</n-button>
  </n-space></template>
</n-modal>`
  };

  const ExtensionPanel = {
    props:["item"], emits:["updated","repair"],
    setup(props,{emit}){
      const item=props.item, details=item.details;
      const options=ref(JSON.stringify(item.options || {},null,2)), gateway=ref(item.gateway);
      const tools=(details.tools||[]).map(t=>({label:t.name,value:t.name}));
      const hooks=(details.hooks||[]).map(v=>({label:v,value:v}));
      const operation=ref(tools[0]?.value || hooks[0]?.value);
      const spec=computed(()=>details.tools?.find(t=>t.name===operation.value));
      const url=ref(location.origin), model=ref(""), text=ref("{}"), output=ref(""), busy=ref(""), error=ref("");
      const frame=ref(null), doc=ref(""), visible=ref(false);
      const pretty=v=>JSON.stringify(v,null,2);
      function example(){
        if(spec.value){
          const s=spec.value.schema;
          text.value=pretty(Object.fromEntries(Object.entries(s.properties||{}).filter(([name])=>!s.required||s.required.includes(name))
            .map(([name,f])=>[name,f.default??f.examples?.[0]??({number:0,integer:0,object:{},boolean:false,array:[]}[f.type]??"")])));
        } else if(item.kind==="middleware") text.value=pretty({model:"fast",messages:[{role:"user",content:"你好"}]});
      }
      watch(operation,example,{immediate:true});
      const parse=value=>{
        const result=JSON.parse(value);
        if(!result||typeof result!=="object"||Array.isArray(result)) throw Error("请填写 JSON 对象");
        return result;
      };
      async function send(action,settings){
        if(busy.value)return;
        busy.value=action;error.value="";
        try{
          let data={};
          if(action==="options") data=settings || parse(options.value);
          if(action==="run"){
            output.value="";
            if(item.kind==="tools") data={name:operation.value,arguments:parse(text.value)};
            if(item.kind==="agent") data={url:url.value,model:model.value};
            if(item.kind==="middleware") data={hook:operation.value,body:parse(text.value)};
            if(item.kind==="page") data={dark:P.dark.value};
          }
          const res=await api("POST","/admin/plugins/magpie/extension",
            {package:item.package,integrity:item.integrity,action,data,gateway:action==="options"&&gateway.value},{timeout:34000});
          if(action==="run"){
            if(item.kind==="page"){doc.value=res.result.document;visible.value=true;}
            else output.value=pretty(res.result);
          }else{
            if(res.extension){
              gateway.value=res.extension.gateway;
              options.value=pretty(res.extension.options);
            }
            emit("updated",res.extension,item.package);
            if(!settings) msg.success({enable:"已启用",disable:"已停用",uninstall:"已卸载",options:"已保存"}[action]);
          }
        }catch(e){error.value=e.message;return false;}
        finally{busy.value="";}
      }
      function confirm(action){
        if(action==="uninstall" || (action==="options" && gateway.value)){
          const remove=action==="uninstall";
          dlg.confirm({type:remove?"error":"default",title:remove?"卸载 "+item.name:"接入对话网关",
            content:remove?"该扩展及其本地设置将从已安装列表移除。":"启用后会向此中间件发送全站 Chat Completions 的内容。它可以修改请求、响应及模型选择。请确认信任当前版本。",
            positiveText:remove?"确认卸载":"确认接入",negativeText:"取消",onPositiveClick:()=>send(action)});
        }else send(action);
      }
      function onOptions(e){
        if(!visible.value || !frame.value || e.source!==frame.value.contentWindow || e.origin!=="null"
            || e.data?.type!=="bit-api.page-options" || !e.data.options || typeof e.data.options!=="object"
            || Array.isArray(e.data.options) || JSON.stringify(e.data.options).length>65536) return;
        send("options",e.data.options);
      }
      Vue.onMounted(()=>window.addEventListener("message",onOptions));
      Vue.onUnmounted(()=>window.removeEventListener("message",onOptions));
      return {tools,hooks,operation,spec,url,model,text,output,busy,error,options,gateway,confirm,pretty,
        frame,visible,doc,kind:pluginKinds[item.kind]};
    },
    template:`
<div class="extension-panel">
  <small>{{kind}} · v{{item.version}}</small>
  <n-alert v-if="error||item.missing" type="error">{{error||"文件缺失，请重新安装"}}</n-alert>
  <div class="provider-actions">
    <n-button v-if="!item.pending&&!item.enabled&&!item.missing" type="primary" :loading="busy==='enable'" :disabled="!!busy" @click="confirm('enable')">启用插件</n-button>
    <n-button v-if="item.enabled" :disabled="!!busy" @click="confirm('disable')">停用</n-button>
    <n-button v-else :disabled="!!busy" type="error" secondary @click="confirm('uninstall')">卸载</n-button>
    <n-button v-if="!item.enabled&&!item.pending&&item.update?.source!=='upload'" text :disabled="!!busy" @click="$emit('repair',item.package+'@'+item.version)">重新安装</n-button>
  </div>
  <n-alert v-if="item.pending" type="warning" :bordered="false">尚未连接。重新识别会运行已安装的插件，检查可用的登录方式和协议。</n-alert>
  <details v-else class="ext-options" :open="item.kind==='middleware'">
    <summary>插件配置</summary>
    <n-input type="textarea" aria-label="插件配置" :rows="5" v-model:value="options"/>
    <div v-if="item.kind==='middleware'&&item.details.hooks.includes('onRequest')" class="ext-switch">
      <span>接入 /v1/chat/completions</span><n-switch v-model:value="gateway" aria-label="接入对话网关"/>
    </div>
    <div class="provider-actions">
      <n-button size="small" :disabled="!!busy" @click="confirm('options')">保存配置</n-button>
      <n-button v-if="Object.keys(item.example||{}).length" size="small" text @click="options=pretty(item.example)">填入示例</n-button>
    </div>
  </details>
  <template v-if="item.enabled&&!item.missing">
    <template v-if="item.kind==='tools'||item.kind==='middleware'">
      <b>{{item.kind==='tools'?'选择工具':'试运行钩子'}}</b>
      <n-select v-model:value="operation" :options="tools.length?tools:hooks" aria-label="选择入口"/>
      <small v-if="spec">{{spec.description}}</small>
      <details v-if="spec"><summary>参数格式</summary><pre>{{pretty(spec.schema)}}</pre></details>
      <n-input v-model:value="text" type="textarea" :rows="6" aria-label="运行参数"/>
    </template>
    <template v-if="item.kind==='agent'">
      <b>{{item.details.agent.name||item.details.agent.id}} 接入配置</b>
      <n-input v-model:value="url" placeholder="网关地址"/>
      <n-input v-model:value="model" placeholder="模型 ID"/>
      <small>使用密钥占位符，生成结果供客户端配置。不会改写服务器文件。</small>
    </template>
    <n-button type="primary" :disabled="!!busy" :loading="busy==='run'" @click="confirm('run')">{{({tools:'调用工具',middleware:'试运行',page:'打开页面',agent:'生成配置'})[item.kind]}}</n-button>
    <pre role="status" v-if="output">{{output}}</pre>
  </template>
  <n-modal v-model:show="visible" :title="item.name" preset="card" style="width:95vw" :mask-closable="false">
    <iframe v-if="visible" ref="frame" sandbox="allow-scripts" referrerpolicy="no-referrer" :title="item.name" :srcdoc="doc" style="width:100%;height:78dvh;border:0"></iframe>
  </n-modal>
</div>`
  };

  const ProviderConnection = {
    components:{ChannelTests},
    props:["item","quick"], emits:["updated","started"],
    setup(props,{emit}){
      const item=computed(()=>props.item), methodId=ref(item.value.methods[0].id);
      const method=computed(()=>item.value.methods.find(m=>m.id===methodId.value));
      const options=computed(()=>item.value.methods.map(m=>({value:m.id,label:m.label})));
      const direct=computed(()=>method.value.type==="api" && method.value.direct!==false);
      const fields=computed(()=>method.value.fields.filter(f=>!f.when ||
        ((f.when.op==="eq")===(inputs.value[f.when.key]===f.when.value))));
      const customBase=computed(()=>!method.value.fields.some(f=>f.key==="baseURL") &&
        (!item.value.base_url || item.value.custom_url && direct.value));
      const inputs=ref({}), key=ref(""), code=ref(""), manual=ref("");
      const reconnect=ref(""), waiting=ref(null), busy=ref(false), error=ref("");
      const channel=ref(""), model=ref(""), reply=ref(""), testing=ref(false);
      const available=computed(()=>item.value.channels.filter(c=>c.connection));
      const current=computed(()=>available.value.find(c=>c.name===channel.value));
      const choices=computed(()=>available.value.map(c=>({label:c.name,value:c.name})));
      const models=computed(()=>(current.value?.model_ids||[]).map(m=>({value:m,label:m})));
      const editing=ref(!available.value.length);
      const status=ref(0);
      const dest="/admin/plugins/magpie/connect";
      let pollTimer, clock, deadline, generation=0;
      Vue.onMounted(async()=>{
        if(!props.quick)return;
        emit("started");
        if(!direct.value && !fields.value.length && !customBase.value && options.value.length===1){
          await submit();
        } else {
          busy.value=true;
          try{
            emit("updated",await api("POST","/admin/plugins/providers/"+encodeURIComponent(item.value.id),{action:"enable"}));
          }catch(e){error.value=e.message;}finally{busy.value=false;}
        }
      });
      function resetFields(){
        key.value=""; code.value=""; manual.value="";
        inputs.value=Object.fromEntries(method.value.fields.filter(f=>f.type==="select")
          .map(f=>[f.key,f.options[0]?.value]));
        if (customBase.value || method.value.fields.some(f=>f.key==="baseURL")) inputs.value.baseURL=item.value.base_url;
      }
      watch(methodId,resetFields,{immediate:true});
      watch(available,rows=>{
        if (!rows.some(r=>r.name===channel.value)) channel.value=rows[0]?.name||"";
      },{immediate:true});
      watch(channel,()=>{model.value=models.value[0]?.value;reply.value="";},{immediate:true});
      watch(model,()=>{reply.value="";});
      const revoke=session=>api("POST",dest+"/finish",{session,cancel:true}).catch(()=>{});
      function reset(){
        generation++;
        clearTimeout(pollTimer); clearInterval(clock);
        if (waiting.value) revoke(waiting.value.session);
        waiting.value=null; busy.value=false; resetFields();
      }
      function edit(name=""){
        reset(); reconnect.value=name; error.value=""; reply.value=""; editing.value=true;
      }
      function cancel(){
        reset(); reconnect.value=""; error.value=""; editing.value=!available.value.length;
      }
      Vue.onBeforeUnmount(reset);
      watch(()=>item.value.enabled,enabled=>{if(!enabled)cancel();});
      function resumeClock(){
        const tick=()=>{
          status.value=Math.max(0,Math.ceil((deadline-Date.now())/1000));
          if(!status.value){reset();error.value="登录已过期，请重新连接";}
        };
        tick();
        if(status.value)clock=setInterval(tick,1000);
      }
      async function poll(g,session){
        if(g!==generation || busy.value) return;
        try {
          const r=await fetch(BASE+"/api"+dest,{headers:{...P.authHeaders(),"X-Magpie-Login":session},
            credentials:"same-origin",cache:"no-store"});
          if(!r.ok) throw Error("登录已结束，请重新连接");
          const body=await r.json();
          if(g!==generation)return;
          if(body.ready)return submit();
          pollTimer=setTimeout(()=>poll(g,session),1700);
        } catch(e) {if(g===generation){reset();error.value=e.message;}}
      }
      async function submit(){
        if(busy.value)return;
        const g=++generation;
        const enteringModels=waiting.value?.mode==="models";
        busy.value=true; error.value=""; clearTimeout(pollTimer);
        // Once submitted, the server decides whether the session was in time.
        clearInterval(clock);
        try{
          let p=item.value;
          if(!p.enabled){
            if(p.online)throw Error("请先确认是否恢复原有渠道");
            p=await api("POST","/admin/plugins/providers/"+encodeURIComponent(p.id),{action:"enable"});
            emit("updated",p);
            if(g!==generation)return;
          }
          const prev=waiting.value;
          const data=prev?
            await api("POST",dest+"/finish",{session:prev.session,code:code.value.trim(),models:manual.value.split(/[\s,，]+/).filter(Boolean)}):
            await api("POST",dest,{provider:p.id,integrity:p.integrity,method:methodId.value,
              key:key.value.trim(),inputs:inputs.value,channel:reconnect.value});
          if(g!==generation){if(data.session)revoke(data.session);return;}
          resetFields();
          if(data.mode==="connected"){
            waiting.value=null; reconnect.value=""; editing.value=false;
            emit("updated",data.provider);
            channel.value=data.channel;model.value=data.models[0];reply.value="";
            msg.success("已连接，已同步 "+data.models.length+" 个模型");
            return;
          }
          waiting.value={...data,host:data.url?new URL(data.url).host:""};
          deadline=Date.now()+1000*data.remaining;
          resumeClock();
          if(g===generation && data.mode==="auto")pollTimer=setTimeout(()=>poll(g,data.session),1200);
        }catch(e){
          if(g===generation) {
            error.value=e.message;
            if(enteringModels && e.status===400 && e.code==="provider_models_invalid")resumeClock();
            else reset();
          }
        }finally{if(g===generation)busy.value=false;}
      }
      const testPlan = ref(null);
      async function testChannel() {
        testing.value = true;
        error.value = "";
        try {
          const {channels} = await api("GET","/admin/channels");
          const row = channels.find(c=>c.name===channel.value);
          if (!row) throw Error("渠道已不存在");
          testPlan.value = probePlan([row],"channel",true);
        } catch(e) { error.value = e.message; }
        finally { testing.value = false; }
      }
      async function trial(){
        if(testing.value || !channel.value || !model.value)return;
        testing.value=true;reply.value="";error.value="";
        try{
          const result=await api("POST","/admin/channels/"+encodeURIComponent(channel.value)+"/test",
            {model:model.value,prompt:"请只回复 OK",stream:false});
          if(!result.ok)throw Error(result.error||"未收到回复，请检查账号授权");
          reply.value=result.elapsed_ms+" ms · "+(result.reply||"请求成功");
        }catch(e){error.value=e.message;}finally{testing.value=false;}
      }
      return {method,methodId,options,fields,direct,customBase,inputs,key,code,manual,channel,choices,
        current,available,model,models,reply,testing,trial,testPlan,testChannel,status,reconnect,editing,edit,waiting,busy,error,
        submit,cancel,adminLink};
    },
    template:`
<section class="plugin-connect">
  <div class="provider-heading">
    <h3>{{reconnect?'重新授权':editing?'连接账号':'连接与试用'}}</h3>
    <n-button v-if="!editing" text type="primary" @click="edit()" :disabled="testing">添加账号</n-button>
    <n-button v-else-if="waiting||available.length" text @click="cancel" :disabled="busy">取消</n-button>
  </div>
  <template v-if="editing">
    <template v-if="!waiting">
      <small v-if="reconnect">{{reconnect}} · 重新授权会更新此渠道的账号和模型。</small>
      <n-select v-if="options.length>1" v-model:value="methodId" :options="options" :disabled="busy" aria-label="登录方式"/>
      <label v-if="customBase">上游地址<n-input v-model:value="inputs.baseURL" placeholder="https://…" :disabled="busy"/></label>
      <label v-for="f in fields" :key="f.key">{{f.label}}
        <n-select v-if="f.type==='select'" :options="f.options" v-model:value="inputs[f.key]" :disabled="busy"/>
        <n-input v-else v-model:value="inputs[f.key]" :type="f.type==='password'?'password':'text'" :placeholder="f.placeholder||'请输入'+f.label"
          :disabled="busy" :input-props="{autocomplete:'off'}"/>
      </label>
      <label v-if="direct">API Key<n-input type="password" placeholder="输入上游 API Key" v-model:value="key" :disabled="busy" :input-props="{autocomplete:'off'}"/></label>
      <small v-if="!reconnect">自动同步模型并创建下线渠道，仅供管理员测试。</small>
      <n-button block type="primary" :loading="busy" @click="submit" :disabled="(direct&&!key.trim())||(customBase&&!inputs.baseURL?.trim())">
        {{busy?'正在连接…':(item.enabled?'':'启用并')+(method.type==='oauth'?'登录授权':method.type==='none'?'同步模型':'连接账号')}}
      </n-button>
    </template>
    <template v-else>
      <div class="connect-wait" role="status"><b>{{waiting.mode==='models'?'补充模型':'等待授权'}}</b><small>{{status}} 秒后过期</small></div>
      <template v-if="waiting.url">
        <n-button tag="a" type="primary" secondary :href="waiting.url" target="_blank" rel="noopener noreferrer">打开供应商登录页 ↗</n-button>
        <small>{{waiting.host}}</small>
        <p v-if="waiting.instructions">{{waiting.instructions}}</p>
      </template>
      <small v-if="waiting.mode==='auto'">完成授权后将自动同步模型。</small>
      <label v-else-if="waiting.mode==='models'">未发现模型，请填写可用模型名
        <n-input type="textarea" v-model:value="manual" placeholder="每行一个模型" :rows="3"/>
      </label>
      <template v-else>
        <small v-if="waiting.mode==='redirect'">登录后若本机页面无法打开，将地址栏里的完整回调地址粘贴到下方。请勿分享此地址。</small>
        <n-input type="password" v-model:value="code" :input-props="{autocomplete:'off'}" :disabled="busy"
          :placeholder="waiting.mode==='redirect'?'粘贴完整回调地址':'输入供应商返回的授权码'"/>
      </template>
      <n-button v-if="waiting.mode!=='auto'" type="primary" block :loading="busy"
        :disabled="waiting.mode==='models'?!manual.trim():!code.trim()" @click="submit">完成连接</n-button>
    </template>
  </template>
  <template v-else-if="current">
    <n-select v-if="choices.length>1" v-model:value="channel" :options="choices" :disabled="testing" aria-label="试用渠道"/>
    <div class="connect-wait"><a :href="adminLink('pool',{section:'channels',channel})" class="console-text-link">{{channel}}</a>
      <small>{{current.offline?'仅供测试':'已上线'}} · {{models.length}} 个模型</small>
    </div>
    <div class="connect-picker">
      <n-select filterable v-model:value="model" :options="models" :disabled="testing" aria-label="试用模型"/>
      <n-button type="primary" :disabled="!model||!item.active" :loading="testing" @click="trial">立即试用</n-button>
    </div>
    <n-button v-if="models.length>1" text type="primary" :disabled="testing || !item.active" @click="testChannel">批量测试</n-button>
    <ChannelTests v-if="testPlan" :plan="testPlan" @close="testPlan=null"/>
    <small>发送一条测试消息，可能消耗上游额度。</small>
    <div v-if="reply" class="connect-answer" role="status">{{reply}}</div>
    <div><n-button text type="primary" :disabled="testing" v-if="current.offline" @click="edit(channel)">重新授权</n-button>
      <small v-else>重新授权前请先将渠道下线。</small></div>
  </template>
  <n-alert v-if="error" type="error" :bordered="false" role="alert">{{error}}</n-alert>
</section>`
  };

  const PluginMarket = {
    components:{Load,AdminIntro,Ic:P.Ic,MagpieMarket,PluginLogo,FingerprintPage,InstallProgress,ExtensionPanel,ProviderConnection},
    setup() {
      const catalog = {
        "shared-key":["共享 Key","key","共享资源","接收用户共享的 Key，为指定渠道设置余额奖励。"],
        alert_webhook:["Webhook 告警","bell","通知","将平台异常与消费告警发送到部署时配置的通知地址。"],
      };
      const shared = ref(null), deployed = ref([]), providers = ref([]);
      const pages=ref([]), extensions=ref([]), viewer=ref(false);
      const q = ref(""), scope = ref("all"), category = ref(null);
      const market=ref(false), initialPackage=ref(""), installation=ref(null);
      const selected = ref(""), show = ref(false), busy = ref(""), form = ref({});
      const contributions = ref([]), channels = ref([]), historyError = ref(""), reading = ref(false);
      let seq = 0;
      const canUpload = ref(false);
      const catalogData = async () => {
        try { return await api("GET","/admin/plugins"); }
        catch(e) {
          if (e.status === 404) throw Error("当前服务没有插件管理接口。请使用与此控制台版本匹配的后端。");
          throw e;
        }
      };
      const sync = data => {
        canUpload.value = data.local_upload === true;
        providers.value = data.providers || [];
        pages.value = data.pages || [];
        extensions.value = data.extensions || [];
        installation.value = data.installation || null;
        deployed.value = data.deployed.filter(p=>!["affiliate_fixed","affiliate_percent","affiliate_revshare"].includes(p.id));
        shared.value = data.shared;
        channels.value = (data.reward_channels || []).map(name=>({label:name,value:name}));
      };
      let requested = adminParams().get("provider");
      const state = useFetch(catalogData, data=>{
        sync(data);
        const linked = providers.value.find(p=>p.id===requested);
        if (linked) { requested=null; open(linked); }
      });
      const items = computed(()=> [...extensions.value,...pages.value,...providers.value,shared.value,...deployed.value].filter(Boolean).map(p=>{
        if(p.extension) return {...p,category:p.pending?"反代插件":pluginKinds[p.kind],active:p.enabled&&!p.missing,
          status:p.missing?"文件缺失":p.pending?"待适配":p.enabled?(p.gateway?"已接入网关":"已启用"):"已停用"};
        if (pages.value.includes(p)) {
          return {...p,page:true,category:"页面插件",active:p.enabled && p.running,
            status:p.missing?"文件缺失":!p.enabled?"已停用":p.running?"运行中":"启动失败"};
        }
        if (providers.value.includes(p)) {
          return {...p,provider:true,icon:"network",category:"反代插件",active:p.enabled,
            online:p.channels.filter(c=>!c.offline).length,
            status:!p.installed?"未安装":p.missing?"文件缺失":p.update_available?"待升级":p.enabled?"已启用":"已停用"};
        }
        const [name,icon,category,summary] = Object.hasOwn(catalog,p.id) ? catalog[p.id] :
          [p.name||p.id,p.channel?"network":"puzzle",p.channel?"渠道插件":"部署插件",
            p.channel?"提供 "+p.models+" 个模型，与渠道开关同步。":p.summary||"由管理员在部署时配置。"];
        const managed = !!p.policy;
        const active = managed ? p.policy.enabled : p.loaded;
        const status = !p.installed ? (managed ? "未安装" : "未配置") :
          active ? "已启用" : managed || p.disabled ? "已停用" : "未加载";
        return {...p, name,icon,category,summary,managed,active,status,deployment:!managed};
      }));
      const tabs = computed(()=>[
        {key:"all",label:"我的插件",count:items.value.length},
        {key:"installed",label:"已安装",count:items.value.filter(p=>p.installed).length},
        {key:"active",label:"运行中",count:items.value.filter(p=>p.active).length},
      ]);
      const categories = computed(()=>[...new Set(items.value.map(p=>p.category))].map(value=>({label:value,value})));
      const list = computed(()=>items.value.filter(p=>(scope.value==="all" || (scope.value==="installed" ? p.installed : p.active)) &&
        (!category.value || p.category===category.value) &&
        [p.name,p.category,p.id,p.summary,p.package,p.remote,p.repository,p.npm_name].join(" ").toLowerCase().includes((q.value||"").trim().toLowerCase())));
      const clear = () => { scope.value="all"; category.value=null; q.value=""; };
      const current = computed(()=>items.value.find(p=>p.id===selected.value));
      const sourceNames={github:"GitHub",npm:"npm",community:"社区发布仓库",upload:"本地上传"};
      const updateNames={install:"安装",reinstall:"重新安装",manual:"手动升级",auto:"自动更新",upload:"上传更新"};
      const versionLabel=item=>"v"+item.version+(item.revision?" · "+item.revision.slice(0,8):"");
      const versionState=computed(()=>current.value?.update);
      async function updatePackage(item,action,options={}) {
        if (busy.value) return false;
        busy.value=action;
        try {
          const result=await api("POST","/admin/plugins/magpie/updates",{
            package:item.package,integrity:item.integrity,action,...options});
          if (action==="upgrade") {
            sync(await catalogData());
            msg.success("已更新到 "+versionLabel(current.value));
          } else {
            for(const p of [...providers.value,...extensions.value]){
              if(p.package===item.package&&p.integrity===item.integrity)p.update=result;
            }
            if(action==="auto")msg.success(result.auto?"已开启自动更新":"已关闭自动更新");
            else if(!result.error) msg.success(result.available?"发现新版本":"已是最新版本");
          }
          return true;
        } catch(e) {
          msg.error(e.message);
          if(action==="upgrade") {
            try {sync(await catalogData());} catch {}
          }
          return false;
        } finally {busy.value="";}
      }
      function toggleAuto(item,enabled) {
        if(!enabled)return updatePackage(item,"auto",{enabled:false});
        dlg.confirm({title:"为 "+item.name+" 开启自动更新？",
          content:"服务器每 6 小时检查一次"+(item.repository?" GitHub 默认分支，包括版本号不变的新提交":"发布源的最新版本")+"。更新会执行第三方代码，同一包内的插件会一起更新，保留各自的启停状态。仅对长期信任的来源开启。",
          positiveText:"信任并开启",negativeText:"取消",
          onPositiveClick:()=>updatePackage(item,"auto",{enabled:true,trusted:true})});
      }
      function upgrade(item) {
        const target=item.update.latest;
        const permissions=target.permissions.length?" 声明权限包括 "+target.permissions.join("、")+"。":"";
        dlg.confirm({title:"将 "+item.name+" 升级到 "+versionLabel(target)+"？",
          content:"来源为 "+sourceNames[target.source]+"。本次安装会执行插件代码，保留原有配置和启停状态。"+permissions,
          positiveText:"确认升级",negativeText:"取消",
          onPositiveClick:()=>updatePackage(item,"upgrade",{target:target.integrity,trusted:true})});
      }
      const showMagpie = (name="")=>{
        show.value=false; initialPackage.value=name; market.value=true;
      };
      const manage = p=>{ market.value=false; open(p); };
      const updateExtension=(item,name)=>{
        extensions.value=[...(item?[item]:[]),...extensions.value.filter(e=>e.package!==name)];
        if(!item) {show.value=false;selected.value="";}
      };
      const quick=ref("");
      const installed = (rows,connect=false)=>{
        if (rows[0].extension) updateExtension(rows[0],rows[0].package);
        else if (rows[0].kind==="page") pages.value=rows;
        else providers.value=[...rows,...providers.value.filter(p=>p.package!==rows[0].package)];
        quick.value=connect&&rows.length===1&&rows[0].methods?.length&&!rows[0].channels.length ? rows[0].id : "";
        clear(); scope.value="installed"; manage(rows[0]);
      };
      const updateProvider = row=>{providers.value=providers.value.map(p=>p.id===row.id?row:p);};
      async function recheck(item){
        if(busy.value)return;
        busy.value="recheck";
        try {
          const result=await api("POST","/admin/plugins/magpie/recheck",{package:item.package,integrity:item.integrity});
          extensions.value=extensions.value.filter(e=>e.package!==item.package);
          installed(result.providers);
          msg.success("已识别登录方式，可直接连接");
        } catch(e){msg.error(e.message);} finally {busy.value="";}
      }
      function openPage() {
        show.value=false;
        viewer.value=true;
      }
      function pageAction(item,action) {
        if (busy.value) return;
        if (action==="enable" && item.missing && !item.enabled) return showMagpie(item.package+"@"+item.version);
        const execute=async()=>{
          busy.value=item.id+"/"+action;
          try {
            const result=await api("POST",pageBase+"/state",{action,integrity:item.integrity});
            pages.value=result.page?[result.page]:[];
            if (!result.page) show.value=false;
            msg.success({enable:"已启用",disable:"已停用",uninstall:"已卸载"}[action]+item.name);
          } catch(e) { msg.error(e.message); return false; }
          finally { busy.value=""; }
        };
        if (action!=="uninstall") return execute();
        dlg.confirm({type:"error",title:"卸载"+item.name,content:"卸载后保留插件配置、已保存的密钥和检测记录。",
          positiveText:"确认卸载",negativeText:"取消",onPositiveClick:execute});
      }
      const providerAction = (item,action) => {
        if (item.package && (action==="install" || action==="upgrade")) {
          return showMagpie(item.missing ? item.package+"@"+item.version : item.package);
        }
        const verb = {install:"安装",enable:"启用",disable:"停用",uninstall:"卸载",upgrade:"升级"}[action];
        const execute = async () => {
          if (busy.value) return false;
          busy.value = item.id+"/"+action;
          try {
            const result = await api("POST","/admin/plugins/providers/"+encodeURIComponent(item.id),{action});
            providers.value = providers.value.map(p=>p.id===item.id ? result : p)
              .filter(p=>!p.package || p.installed || p.channels.length);
            msg.success("已"+verb+item.name);
            if (action==="uninstall") show.value=false;
            else if (action==="install" || action==="upgrade") open(result);
            return true;
          } catch(e) { msg.error(e.message); return false; }
          finally { busy.value=""; }
        };
        if (action==="install" || (action==="enable" && !item.online)) return execute();
        const content = action==="upgrade" ? "升级到部署版本 "+item.version+"，核对渠道后再启用。":
          action==="enable" ? "恢复 "+item.online+" 个渠道的调度。手动下线的渠道将继续保持下线。" :
          (item.active ? "停止向 "+item.online+" 个渠道分配新请求，已发起的请求会继续完成。" : "")+
          "保留渠道配置、已导入的 Key 和历史账单。"+(action==="uninstall"?"恢复使用前需要重新安装。":"");
        dlg.confirm({type:action==="disable"||action==="uninstall"?"error":"default",
          title:verb+item.name,content,positiveText:"确认"+verb,negativeText:"取消",onPositiveClick:execute});
      };
      const providerLink = p=>adminLink("pool",{provider:p.id});
      const history = async () => {
        const id = ++seq;
        reading.value = true;
        historyError.value = "";
        try {
          const result = await api("GET","/admin/share/contributions");
          if (id!==seq) return;
          for (const row of result.contributions) {
            if (row.shared_by_str !== undefined) P.restoreRecordIds(row, ["shared_by"]);
            row.userLink = adminLink("users", {user_id:row.shared_by});
          }
          contributions.value=result.contributions;
        } catch(e) { if(id===seq) historyError.value=e.message; }
        finally { if(id===seq) reading.value=false; }
      };
      const pane = useFetch(async()=>{
        if (!current.value?.managed) return;
        const data = await catalogData();
        if (!show.value || !current.value?.managed) return;
        sync(data);
        if (!shared.value) { show.value=false; return; }
        resetForm();
        history();
      });
      function resetForm() {
        const initial = shared.value.policy;
        form.value = {...initial,channels:[...initial.channels]};
      }
      function open(item) {
        selected.value = item.id;
        show.value = true;
        if (item.policy) { resetForm(); contributions.value=[]; pane.reload(); }
      }
      const close = () => {
        if (busy.value) return;
        if (!dirty.value || window.confirm("关闭会放弃尚未保存的奖励规则，确定关闭吗？")) show.value = false;
      };
      const unavailable = computed(()=>(form.value.channels||[]).filter(n=>!channels.value.some(c=>c.value===n)));
      const dirty = computed(()=>show.value && current.value?.managed &&
        JSON.stringify(shared.value.policy)!==JSON.stringify(form.value));
      P.useAdminDraftGuard(dirty);
      const invalid = computed(()=>!!unavailable.value.length || form.value.amount==null || form.value.max_per_user==null ||
        (form.value.enabled && form.value.amount<=0));
      const change = async (action, policy) => {
        if (busy.value) return false;
        busy.value = action;
        try {
          if (action==="configure") {
            const latest = (await catalogData()).shared;
            if (JSON.stringify(latest)!==JSON.stringify(shared.value)) {
              msg.error("插件已在其他位置修改。请重新打开详情核对当前规则。");
              return false;
            }
          }
          shared.value = await api("POST","/admin/plugins/shared-key",{action,policy});
          resetForm();
          window.dispatchEvent(new Event("bitapi:me-changed"));
          msg.success({install:"已安装，启用前请确认奖励规则",uninstall:"已卸载，历史记录已保留",
            enable:"已启用共享 Key",disable:"已停用共享 Key",configure:"奖励规则已保存"}[action]);
          if (action==="install") open(shared.value);
          if (action==="uninstall") show.value = false;
          return true;
        } catch (error) { msg.error(error.message); return false; }
        finally { busy.value = ""; }
      };
      const confirm = action => {
        if (action==="enable" && (!shared.value.policy.amount ||
          shared.value.policy.channels.some(n=>!channels.value.some(c=>c.value===n)))) {
          if (!show.value) open(shared.value);
          msg.warning("请先检查奖励金额与站点渠道");
          return;
        }
        const policy = action==="configure" ? {...form.value, channels:[...form.value.channels]} :
          action==="enable" ? shared.value.policy : undefined;
        const title = {configure:"保存奖励规则",enable:"启用共享 Key",disable:"停用共享 Key",uninstall:"卸载共享 Key"}[action];
        const content = policy ? (action==="enable" ? "启用后允许用户提交 Key。" :
          policy.enabled ? "新规则将立即生效。" : "保存后插件仍处于停用状态。") +
          (policy.channels.length ? policy.channels.join("、") : "全部符合条件的站点渠道") +
          "每把有效 Key 奖励 $" + Number(policy.amount).toFixed(4) + "，" +
          (policy.max_per_user ? "每人最多 " + policy.max_per_user + " 把。" : "每人把数不限。") +
          "同一把 Key 只奖励一次，用户自建端点不参与奖励。"
          : "停止接收新的 Key。已入库的 Key 继续参与调度，奖励、贡献记录和配置保留。" +
            (action==="uninstall" ? "需要重新安装才能再次启用。" : "");
        dlg.confirm({type:policy?"default":"error",title,content,positiveText:"确认"+title.slice(0,2),negativeText:"取消",
          onPositiveClick:()=>change(action,policy)});
      };
      const removing=ref(null), typed=ref("");
      const identifier=p=>p.extension||p.page?p.package:p.id;
      const impact=p=>p.impact||(p.channel?"渠道将停止接收请求。号池账号和历史账单保留。":
        p.managed?"将停止接收新 Key。已入池的 Key、贡献记录和已发奖励保留。":
        p.id==="alert_webhook"?"将停止发送 Webhook 告警。":"将停止运行此插件，历史账单和调用记录保留。");
      function askDelete(p) {
        if (busy.value) return;
        typed.value="";
        removing.value=p;
      }
      async function operate(p,action) {
        if (busy.value) return false;
        const path=p.provider?"/admin/plugins/providers/"+encodeURIComponent(p.id):
          p.extension?"/admin/plugins/magpie/extension":p.page?pageBase+"/state":
          p.managed?"/admin/plugins/shared-key":"/admin/plugins/deployed";
        busy.value=p.id+"/"+action;
        try {
          await api("POST",path,{id:p.id,package:p.package,integrity:p.integrity,action,
            confirm:action==="delete"?typed.value:undefined});
          removing.value=null;
          if(action==="delete") {
            show.value=false;
            selected.value="";
            if (p.managed) window.dispatchEvent(new Event("bitapi:me-changed"));
          }
          await state.reload();
          if (category.value&&!categories.value.some(c=>c.value===category.value)) category.value=null;
          const unloaded=action==="enable"&&!items.value.find(item=>item.id===p.id)?.active;
          if (unloaded) msg.warning("已允许加载，仍需检查部署配置");
          else msg.success(({enable:"已启用",disable:"已停用",delete:"已永久删除"})[action]+p.name);
          return true;
        } catch(e) {msg.error(e.message);return false;}
        finally {busy.value="";}
      }
      function toggleDeployed(p) {
        if (p.disabled) return operate(p,"enable");
        dlg.confirm({type:"error",title:"停用"+p.name+"？",content:impact(p)+"之后可重新启用。",
          positiveText:"确认停用",negativeText:"取消",onPositiveClick:()=>operate(p,"disable")});
      }
      return {...state,items,tabs,q,scope,category,categories,list,current,pane,show,busy,form,contributions,
        removing,typed,identifier,askDelete,operate,impact,toggleDeployed,
        canUpload,historyError,reading,history,clear,close,unavailable,adminLink,market,initialPackage,installation,providers,pages,extensions,updateExtension,viewer,pageAction,openPage,showMagpie,installed,manage,
        sourceNames,updateNames,versionLabel,versionState,updatePackage,toggleAuto,upgrade,
        channels,dirty,invalid,open,confirm,change,resetForm,absTime,providerAction,providerLink,updateProvider,recheck,quick};
    },
    template:`
<AdminIntro title="插件商城" note="管理已安装插件与共享 Key。">
  <n-button v-if="market" secondary @click="market=false">返回我的插件</n-button>
  <template v-else>
    <n-button secondary :loading="loading" :disabled="!!busy" @click="reload">刷新状态</n-button>
    <n-button v-if="canUpload" :disabled="!!busy||loading||!!error||!!installation" @click="showMagpie('upload:')">上传插件</n-button>
    <n-button type="primary" :disabled="!!busy||loading||!!error||!!installation" @click="showMagpie()">安装插件</n-button>
  </template>
</AdminIntro>
<MagpieMarket v-if="market" :initial="initialPackage" :search="q" :providers="[...providers,...pages,...extensions]" @installed="installed" @manage="manage"/>
<Load v-else :loading="loading" :error="error" :on-retry="reload">
  <InstallProgress v-if="installation" :initial="installation" :resumed="true" @finish="installation=null; reload()"/>
  <div class="plugin-bar">
    <RubberSegment class="plugin-tabs" label="插件列表" role="navigation">
      <button v-for="t in tabs" :key="t.key" type="button" :aria-pressed="scope===t.key" @click="scope=t.key">{{t.label}} <span>{{t.count}}</span></button>
    </RubberSegment>
    <div class="admin-market-filter">
      <n-select v-model:value="category" clearable :options="categories" placeholder="全部分类"/>
      <n-input v-model:value="q" clearable placeholder="搜索名称、功能或模块" :input-props="{'aria-label':'搜索插件'}">
        <template #prefix><Ic name="search" :size="16"/></template>
      </n-input>
    </div>
  </div>
  <div class="plugin-grid" v-if="list.length">
    <article v-for="p in list" :key="p.id" class="plugin-card" :class="{'is-managed':p.managed||p.provider||p.page||p.extension}">
      <div class="plugin-name">
        <PluginLogo :item="p"/>
        <div><b>{{p.name}}</b><small>{{p.category}}</small></div>
        <n-tag size="small" :bordered="false" :type="p.active?'success':'default'">{{p.status}}</n-tag>
      </div>
      <p>{{p.summary}}</p>
      <div class="market-versions" v-if="p.installed&&p.update">
        <span>{{sourceNames[p.update.source]}}</span>
        <button type="button" v-if="p.update.available" @click="open(p)">可升级至 {{versionLabel(p.update.latest)}}</button>
        <button type="button" v-else-if="p.update.error" @click="open(p)">查看更新问题</button>
        <span v-else-if="p.update.latest">已是最新版本</span>
        <span v-if="p.update.auto">自动更新</span>
      </div>
      <div v-if="p.provider" class="admin-plugin-state">
        <template v-if="p.installed">{{ p.active?p.online:0 }} / {{p.channels.length}} 个渠道上线 · {{p.runtime.active}} 个请求处理中</template>
        <template v-else>使用上游 API Key，安装后可创建多个渠道。</template>
      </div>
      <div v-else-if="p.managed" class="admin-plugin-state">
        <template v-if="p.installed">每把 {{'$'+Number(p.policy.amount).toFixed(4)}} · {{p.policy.max_per_user?'每人最多 '+p.policy.max_per_user+' 把':'每人不限'}} </template>
        <template v-else>安装后先配置奖励，确认后再启用。</template>
      </div>
      <div v-else class="admin-plugin-state"><code>{{p.package||p.id}}</code></div>
      <footer>
        <span>{{p.provider||p.page||p.extension?(p.package?'v':'内置 v')+(p.installed_version||p.version):p.managed?'内置插件':'部署时配置'}}</span>
        <n-button v-if="p.extension" size="small" type="primary" @click="open(p)">管理</n-button>
        <template v-else-if="p.page">
          <n-button size="small" :disabled="!!busy" @click="open(p)">管理</n-button>
          <n-button v-if="p.active" size="small" type="primary" @click="openPage">打开页面</n-button>
          <n-button v-else size="small" type="primary" :loading="busy.startsWith(p.id+'/')" :disabled="!!busy"
            @click="p.enabled&&p.missing?open(p):pageAction(p,'enable')">{{p.enabled&&p.missing?'查看详情':p.missing?'重新安装':p.enabled?'重新启动':'启用'}}</n-button>
        </template>
        <template v-else-if="p.provider">
          <n-button size="small" :disabled="!!busy" @click="open(p)">{{p.installed?'管理':'详情'}}</n-button>
          <n-button v-if="p.methods?.length&&p.installed&&!p.missing&&!p.update_available" size="small" type="primary" @click="open(p)">
            {{p.channels.some(c=>c.connection)?'连接与试用':'连接账号'}}
          </n-button>
          <n-button v-else-if="p.active" size="small" type="primary" tag="a" :href="providerLink(p)">新建渠道</n-button>
          <n-button v-else size="small" type="primary" :disabled="!!busy" :loading="busy.startsWith(p.id+'/')"
            @click="providerAction(p,p.missing?'install':p.update_available?'upgrade':p.installed?'enable':'install')">{{p.missing?'重装':p.update_available?'升级':p.installed?'启用':'安装'}}</n-button>
        </template>
        <template v-else-if="p.deployment">
          <n-button size="small" @click="open(p)">详情</n-button>
          <n-button size="small" :type="p.disabled?'primary':'default'" :disabled="!!busy" @click="toggleDeployed(p)">{{p.disabled?'启用':'停用'}}</n-button>
        </template>
        <template v-else-if="p.installed">
          <n-button size="small" @click="open(p)">配置</n-button>
          <n-button v-if="p.active || p.policy.amount>0" :type="p.active?'default':'primary'" size="small" :disabled="!!busy" @click="confirm(p.active?'disable':'enable')">{{p.active?'停用':'启用'}}</n-button>
        </template>
        <template v-else>
          <n-button quaternary size="small" @click="open(p)">详情</n-button>
          <n-button size="small" type="primary" :loading="busy==='install'" @click="change('install')">安装</n-button>
        </template>
        <n-button size="small" type="error" quaternary :disabled="!!busy" @click="askDelete(p)">删除</n-button>
      </footer>
    </article>
  </div>
  <n-empty v-else :description="q||category?'我的插件中没有匹配项':scope==='active'?'当前没有运行中的插件':'还没有安装插件'" style="padding:64px 0">
    <template #extra>
      <n-button v-if="q?.trim()" type="primary" secondary @click="showMagpie()">到插件目录搜索</n-button>
      <n-button v-else secondary @click="clear">发现插件</n-button>
    </template>
  </n-empty>
</Load>
<n-modal v-model:show="viewer" preset="card" title="模型指纹检测" style="width:96vw" :mask-closable="false"
  :content-style="{padding:'0',overflow:'hidden'}">
  <FingerprintPage v-if="viewer"/>
</n-modal>
<n-drawer :show="show" @update:show="v=>{if(!v)close()}" width="min(510px,100vw)" :mask-closable="!busy" :close-on-esc="!busy">
  <n-drawer-content v-if="current" :title="current.name" closable>
    <div class="plugin-info">
      <div class="plugin-name">
        <PluginLogo :item="current"/>
        <div><b>{{current.name}}</b><small>{{current.package||current.id}}</small></div>
        <n-tag size="small" :bordered="false" :type="current.active?'success':'default'">{{current.status}}</n-tag>
      </div>
      <a v-if="current.repository&&(!current.installed||current.pending)" class="console-text-link" :href="current.repository+'/commit/'+current.revision" target="_blank" rel="noopener noreferrer">GitHub · {{current.revision.slice(0,8)}} ↗</a>
      <p>{{current.summary}}</p>
      <section v-if="current.installed&&versionState&&!current.pending" class="market-version-info" aria-label="版本管理">
        <div class="market-version-line">
          <a v-if="current.repository" class="console-text-link" :href="current.repository+'/commit/'+current.revision" target="_blank" rel="noopener noreferrer">GitHub · {{versionLabel(current)}} ↗</a>
          <b v-else>{{sourceNames[versionState.source]}} · {{versionLabel(current)}}</b>
          <n-button v-if="versionState.source==='upload'" size="small" @click="showMagpie(current.package)">上传新版本</n-button>
          <n-button v-else size="small" :disabled="!!busy" :loading="busy==='check'" @click="updatePackage(current,'check')">检查更新</n-button>
        </div>
        <template v-if="versionState.source!=='upload'">
          <div v-if="versionState.available" class="market-release">
            <div class="market-version-line"><strong>最新 {{versionLabel(versionState.latest)}}</strong>
              <n-button size="small" type="primary" :disabled="!!busy" :loading="busy==='upgrade'" @click="upgrade(current)">立即升级</n-button>
            </div>
            <a v-if="current.repository" class="console-text-link" :href="current.repository+'/commit/'+versionState.latest.revision" target="_blank" rel="noopener noreferrer">查看 GitHub 提交 ↗</a>
            <details v-if="versionState.latest.dependencies.length"><summary>{{versionState.latest.dependencies.length}} 个运行依赖</summary>
              <small>{{versionState.latest.dependencies.join('、')}}</small></details>
          </div>
          <small v-if="versionState.error" role="alert" class="market-update-error">{{versionState.error}}</small>
          <small v-else-if="versionState.checked">{{versionState.available?'已检查':'已是最新版本'}} · {{absTime(versionState.checked)}}</small>
          <small v-else>每 6 小时检查一次，也可以立即检查。</small>
          <div class="market-version-line">
            <label for="market-auto">自动更新同一来源的稳定版</label>
            <n-switch id="market-auto" aria-label="自动更新" :value="versionState.auto" :disabled="!!busy" :loading="busy==='auto'"
              @update:value="toggleAuto(current,$event)"/>
          </div>
        </template>
        <details v-if="versionState.history.length">
          <summary>安装与更新记录</summary>
          <div v-for="(entry,i) in versionState.history" :key="i" class="market-event">
            <span>{{updateNames[entry.action]}} · {{entry.previous?versionLabel({version:entry.previous,revision:entry.from_revision})+' → ':''}}{{versionLabel(entry)}}</span>
            <small>{{absTime(entry.at)}}</small>
            <small v-if="entry.error" class="market-update-error">{{entry.error}}</small>
          </div>
        </details>
      </section>
      <template v-if="current.extension">
        <n-button v-if="current.pending&&!current.missing" block type="primary" :loading="busy==='recheck'" @click="recheck(current)">重新识别登录方式</n-button>
        <ExtensionPanel :key="current.id+current.integrity" :item="current" @updated="updateExtension" @repair="showMagpie"/>
      </template>
      <template v-else-if="current.page">
        <div class="provider-summary">
          <div><small>安装版本</small><b>v{{current.version}}</b></div>
          <div><small>页面服务</small><b>{{current.status}}</b></div>
        </div>
        <n-alert v-if="current.missing" type="warning">插件文件缺失，请停用后重新安装。</n-alert>
        <p v-else>首次使用请在插件内配置检测目标。不会自动导入平台渠道密钥。</p>
        <div class="provider-actions">
          <n-button v-if="current.active" type="primary" :disabled="!!busy" @click="openPage">打开页面</n-button>
          <n-button v-else-if="!current.enabled||!current.missing" type="primary" :loading="busy.endsWith('/enable')" :disabled="!!busy"
            @click="pageAction(current,'enable')">{{current.missing?'重新安装':current.enabled?'重新启动':'启用插件'}}</n-button>
          <n-button v-if="current.enabled" :loading="busy.endsWith('/disable')" :disabled="!!busy" @click="pageAction(current,'disable')">停用插件</n-button>
          <n-button v-else type="error" secondary :disabled="!!busy" @click="pageAction(current,'uninstall')">卸载插件</n-button>
          <n-button v-if="!current.enabled&&!current.missing" text :disabled="!!busy" @click="showMagpie(current.package+'@'+current.version)">重新安装</n-button>
        </div>
      </template>
      <template v-else-if="current.provider">
        <n-alert v-if="current.missing" type="warning">本地插件文件缺失，请重新安装。</n-alert>
        <ProviderConnection v-if="current.methods?.length&&current.installed&&!current.missing&&!current.update_available&&(current.enabled||!current.online)"
          :item="current" :key="current.id+current.integrity" :quick="quick===current.id" @started="quick=''" @updated="updateProvider"/>
        <div class="provider-summary">
          <div><small>部署版本</small><b>v{{current.version}}</b></div>
          <div><small>插件进程</small><b>{{current.runtime.running?'运行中':current.runtime.active?'等待完成':current.active?'按需启动':'未启动'}}</b></div>
          <div><small>处理中</small><b>{{current.runtime.active}}</b></div>
        </div>
        <div class="provider-actions">
          <n-button v-if="!current.installed||current.missing" type="primary" :loading="!!busy" @click="providerAction(current,'install')">安装插件</n-button>
          <n-button v-else-if="current.update_available" type="primary" :loading="!!busy" @click="providerAction(current,'upgrade')">升级至 v{{current.version}}</n-button>
          <n-button v-else :type="current.active?'default':'primary'" :loading="!!busy" @click="providerAction(current,current.active?'disable':'enable')">{{current.active?'停用插件':'启用插件'}}</n-button>
          <n-button v-if="current.active&&(!current.methods||current.methods.some(m=>m.type==='api'&&m.direct!==false))" secondary tag="a" :href="providerLink(current)">手动新建渠道</n-button>
          <n-button v-else-if="current.package&&current.installed&&!current.missing&&!current.active&&versionState?.source!=='upload'" :disabled="!!busy" @click="showMagpie(current.package+'@'+current.version)">重新安装</n-button>
        </div>
        <h3 v-if="current.channels.length||!current.methods">关联渠道 · {{current.channels.length}}</h3>
        <p v-if="!current.channels.length&&!current.methods">{{current.active?'新建渠道后导入 Key，测试并配价，再将渠道上线。':'启用插件后可新建渠道。'}}</p>
        <div class="provider-channel" v-for="row in current.channels" :key="row.name">
          <div><a :href="adminLink('pool',{section:'channels',channel:row.name})" class="console-text-link">{{row.name}}</a>
            <small>{{row.models}} 个模型 · {{row.offline?'已下线':current.active?'已上线':'插件未启用'}}</small></div>
          <a :href="adminLink('pool',{channel:row.name})" class="console-text-link">号池</a>
          <a :href="adminLink('logs',{channel:row.name})" class="console-text-link">调用记录</a>
        </div>
        <template v-if="current.installed">
          <div class="provider-heading"><h3>运行概况</h3><n-button text type="primary" :disabled="!!busy" :loading="loading" @click="reload">刷新</n-button></div>
          <div class="provider-summary">
            <div><small>请求次数</small><b>{{current.runtime.calls}}</b></div>
            <div><small>失败次数</small><b>{{current.runtime.errors}}</b></div>
            <div><small>最近耗时</small><b>{{current.runtime.last_ms==null?'—':current.runtime.last_ms+' ms'}}</b></div>
          </div>
          <p>从服务启动起统计，包含拉取模型、测试和巡检。计费用量以渠道调用记录为准。</p>
          <p v-if="current.runtime.last_error" class="provider-error">最近错误 · {{current.runtime.last_error}}</p>
          <div class="plugin-remove"><n-button text type="error" :disabled="!!busy" @click="providerAction(current,'uninstall')">卸载插件</n-button></div>
        </template>
      </template>
      <template v-else-if="current.deployment">
        <h3>运行状态</h3>
        <p v-if="current.disabled">已停用，重新启用后按部署配置加载。</p>
        <p v-else-if="!current.active">当前没有加载，请核对部署配置。</p>
        <n-button :disabled="!!busy" @click="toggleDeployed(current)">{{current.disabled?'启用插件':'停用插件'}}</n-button>
      </template>
      <Load v-else :loading="pane.loading.value" :error="pane.error.value" :on-retry="pane.reload">
        <n-alert type="info" :bordered="false">用户自建端点不参与奖励。站点奖励渠道只接收支持对话的 Key 池，同一把 Key 全站仅奖励一次。</n-alert>
        <template v-if="current.installed">
          <h3>奖励规则</h3>
          <p>当前有 {{channels.length}} 个可接收奖励 Key 的站点渠道。仅显示已上线、支持对话且可接收 Key 的站点渠道。</p>
          <n-alert v-if="unavailable.length" type="warning" :bordered="false">以下渠道当前不可用，请移除或检查渠道配置。{{unavailable.join('、')}}</n-alert>
          <n-form label-placement="top">
            <n-form-item label="每把有效 Key 奖励（美元）">
              <n-input-number v-model:value="form.amount" :min="0" :max="1000" :step="0.5" :precision="4" style="width:100%" :input-props="{'aria-label':'每把 Key 奖励金额'}"><template #prefix>$</template></n-input-number>
            </n-form-item>
            <n-form-item label="每人奖励把数上限（0 为不限）">
              <n-input-number v-model:value="form.max_per_user" :min="0" :precision="0" style="width:100%" :input-props="{'aria-label':'每人奖励把数上限'}"/>
            </n-form-item>
            <n-form-item label="站点奖励渠道">
              <n-select :value="form.channels" @update:value="v=>form.channels=v || []" clearable multiple :options="channels" placeholder="留空表示所有符合条件的站点渠道"/>
            </n-form-item>
          </n-form>
          <p v-if="form.max_per_user==null || !form.amount">请填写完整规则。启用前需设置大于 0 的奖励。</p>
          <div v-if="form.amount>0 && form.max_per_user!=null" class="admin-plugin-state">
            {{form.max_per_user?'每人奖励上限 $'+(form.amount*form.max_per_user).toFixed(4):'每人可获奖励次数不限'}} · {{form.channels.length?form.channels.length+' 个指定渠道':'全部符合条件的渠道'}}
          </div>
          <n-space>
            <n-button type="primary" :disabled="!dirty || invalid || !!busy" @click="confirm('configure')">保存规则</n-button>
            <n-button v-if="dirty" :disabled="!!busy" @click="resetForm">放弃修改</n-button>
            <n-button v-else :disabled="!!busy || (!current.active && !form.amount)" @click="confirm(current.active?'disable':'enable')">{{current.active?'停用插件':'启用插件'}}</n-button>
          </n-space>
        </template>
        <n-button v-else type="primary" style="margin-top:16px" :loading="busy==='install'" @click="change('install')">安装插件</n-button>
        <h3>近期贡献 · 最近 200 条</h3>
        <n-alert v-if="historyError" type="warning">{{historyError}} <n-button text @click="history">重试</n-button></n-alert>
        <p v-else-if="reading">读取中…</p>
        <p v-else-if="!contributions.length">暂时没有用户提交 Key。</p>
        <div v-for="r in contributions" :key="r.channel+'-'+r.identity" class="plugin-record">
          <a class="console-text-link" :href="adminLink('pool',{channel:r.channel})">{{r.channel}}</a>
          <a v-if="r.userLink" class="console-text-link" :href="r.userLink">用户 #{{r.shared_by}}</a>
          <span v-else>贡献者 {{r.shared_by}}</span>
          <p>{{r.shared_models?.join("、") || r.probe_model || "—"}} · {{absTime(r.shared_at)}}</p>
        </div>
        <div v-if="current.installed && !dirty" class="plugin-remove">
          <n-button type="error" secondary :disabled="!!busy" @click="confirm('uninstall')">卸载插件</n-button>
        </div>
      </Load>
      <div class="plugin-remove"><n-button type="error" text :disabled="!!busy||dirty" @click="askDelete(current)">永久删除插件</n-button></div>
    </div>
  </n-drawer-content>
</n-drawer>
<n-modal :show="!!removing" preset="card" title="永久删除插件" style="width:min(460px,94vw)"
  :mask-closable="!busy" :close-on-esc="!busy" :closable="!busy" @update:show="v=>{if(!v&&!busy)removing=null}">
  <div v-if="removing" class="plugin-delete">
    <b>{{removing.name}}</b>
    <n-alert v-if="removing.provider&&removing.channels.length" type="warning">仍关联 {{removing.channels.length}} 个渠道，请先处理关联渠道。删除插件不会自动清空号池。</n-alert>
    <template v-else>
      <span>{{impact(removing)}}</span>
      <n-alert type="error" :bordered="false">删除后本站无法恢复、重新安装或启用该插件。临时停用请取消后选择「停用」。</n-alert>
      <label>输入 <code>{{identifier(removing)}}</code> 确认删除</label>
      <n-input v-model:value="typed" :disabled="!!busy" placeholder="输入完整的插件标识" :input-props="{'aria-label':'确认插件标识',autocomplete:'off'}"/>
    </template>
  </div>
  <template #footer><n-space justify="end">
    <n-button :disabled="!!busy" @click="removing=null">取消</n-button>
    <n-button type="error" :disabled="!removing||!!busy||typed!==identifier(removing)||!!removing.channels?.length"
      :loading="!!busy" @click="operate(removing,'delete')">永久删除</n-button>
  </n-space></template>
</n-modal>`,
  };

  const ChannelCategories = {
    components: { Load, Ic: P.Ic },
    emits: ["close"],
    setup(_, {emit}) {
      const path = "/admin/model-status/categories";
      const auto = ref(true), categories = ref([]), options = ref([]);
      const version = ref(null), original = ref("null");
      const saving = ref(false), conflict = ref(false), problem = ref("");
      const apply = data => {
        auto.value = data.categories === null;
        categories.value = data.categories || [];
        if (data.options) options.value = data.options;
        version.value = data.version;
        original.value = JSON.stringify(data.categories);
        conflict.value = false;
        problem.value = "";
      };
      const {loading, error, reload} = useFetch(() => api("GET", path), apply);
      const payload = computed(() => auto.value ? null : categories.value);
      const dirty = computed(() => JSON.stringify(payload.value) !== original.value);
      const busy = computed(() => loading.value || saving.value);
      P.useAdminDraftGuard(dirty);
      const close = () => {
        if (!saving.value && (!dirty.value || window.confirm("关闭后将丢失未保存的分类修改。确定关闭吗？"))) emit("close");
      };
      const refresh = () => {
        if (!busy.value && (!dirty.value || window.confirm("重新读取将放弃未保存的分类修改。确定继续吗？"))) reload();
      };
      const byId = computed(() => new Map(options.value.map(item => [item.group_id,item])));
      const groupChoices = (category, current) => options.value.map(item => ({
        label:item.name, value:item.group_id,
        disabled:!item.models.length || category.groups.some(g => g !== current && g.group_id === item.group_id),
      }));
      const modelChoices = group => (byId.value.get(group.group_id)?.models || []).map(model => ({label:model,value:model}));
      const groupIssue = group => {
        if (!group.group_id) return "请选择分组";
        const item = byId.value.get(group.group_id);
        if (!item) return "分组已失效，请重新选择或移除";
        if (!group.models.length) return "请至少选择一个模型";
        const missing = group.models.filter(model => !item.models.includes(model));
        return missing.length ? "请移除已不可用的模型 " + missing.join("、") : "";
      };
      const issue = computed(() => {
        if (auto.value) return "";
        const names = new Set();
        let count = 0;
        for (const [i,category] of categories.value.entries()) {
          const name = category.name.trim();
          if (!name) return "请填写第 " + (i+1) + " 个分类的名称";
          if (names.has(name.toLowerCase())) return "分类名称重复，请修改「" + name + "」";
          names.add(name.toLowerCase());
          if (!category.groups.length) return "请为「" + name + "」添加分组";
          for (const group of category.groups) {
            const why = groupIssue(group);
            if (why) return "「" + name + "」" + why;
            count += group.models.length;
            if (count > 1000) return "所有分类合计最多选择 1000 个模型";
          }
        }
        return "";
      });
      // 重排时保持选择框、焦点和确认弹层归属，不把临时标识传给后端。
      const keys = new WeakMap();
      let sequence = 0;
      const itemKey = item => {
        if (!keys.has(item)) keys.set(item,++sequence);
        return keys.get(item);
      };
      const emptyGroup = () => ({group_id:null,models:[]});
      const addCategory = () => {
        categories.value.push({name:"",groups:[emptyGroup()]});
        Vue.nextTick(() => document.querySelector(".status-category:last-child input")?.focus());
      };
      const addGroup = category => category.groups.push(emptyGroup());
      const chooseGroup = (group, id) => {
        if (group.group_id === id) return;
        group.group_id = id;
        group.models = [];
      };
      const move = (list,index,delta) => {
        const to = index + delta;
        if (to >= 0 && to < list.length) list.splice(to,0,list.splice(index,1)[0]);
      };
      const remove = (list,index) => { list.splice(index,1); };
      const save = async () => {
        if (busy.value || conflict.value || !dirty.value || issue.value) return;
        saving.value = true; problem.value = "";
        try {
          const saved = await api("PUT", path, {categories:payload.value,version:version.value,include_options:false},
            {timeout:15000,timeoutMessage:"保存结果未确认，草稿已保留，请重新读取核对。"});
          if (!saved.version) throw Error("保存结果未确认，草稿已保留，请重新读取核对。");
          apply(saved);
          msg.success("渠道状态分类已保存");
        } catch (e) {
          conflict.value = e.status === 409;
          problem.value = conflict.value ? "分类已被其他管理员修改。草稿已保留，请核对后重新读取。" : e.message;
        } finally { saving.value = false; }
      };
      const showStatus = computed(() => window.BitSite.features.status!==false);
      return {showStatus,auto,categories,options,dirty,busy,loading,error,version,problem,conflict,saving,issue,groupIssue,
        groupChoices,modelChoices,itemKey,addCategory,addGroup,chooseGroup,move,remove,close,refresh,reload,save};
    },
    template:`
<n-drawer :show="true" width="min(800px,100vw)" :mask-closable="!saving" :close-on-esc="!saving" @update:show="v=>{if(!v)close()}">
  <n-drawer-content title="渠道状态分类" :closable="!saving">
    <Load :loading="loading" :error="version===null ? error : ''" :on-retry="reload">
      <div class="status-categories" v-if="version!==null">
        <div class="status-category-bar">
          <b>分类方式</b>
          <RubberSegment class="admin-segments" label="分类方式">
            <button type="button" :disabled="busy" :aria-pressed="auto" @click="auto=true">自动归类</button>
            <button type="button" :disabled="busy" :aria-pressed="!auto" @click="auto=false">自定义</button>
          </RubberSegment>
          <a v-if="showStatus" href="#/status" target="_blank" rel="noopener" class="console-text-link">查看渠道状态 ↗</a>
        </div>
        <p v-if="auto">按模型品牌自动归类，DeepSeek、MiniMax、Qwen 等归入「国产模型」。要修改分类名称或成员，请切换到「自定义」。{{dirty?'保存后会清除自定义分类。':''}}</p>
        <template v-else>
          <p>登录用户仅能看到自己可访问的渠道和模型，以及此处选定的分组名称。分类只调整展示，不会启动检测。检测范围请在「检测策略」中设置。</p>
          <n-alert v-if="!options.length" type="warning">没有可选分组，请先为启用的分组配置可监测模型。</n-alert>
          <div class="status-category-bar">
            <b>分类（{{categories.length}}）</b>
            <n-button secondary type="primary" :disabled="busy||!options.length" @click="addCategory">新增分类</n-button>
          </div>
          <n-alert v-if="!categories.length" type="warning">当前没有分类。保存后渠道状态页将不展示任何渠道。</n-alert>
          <section class="status-category" v-for="(category,i) in categories" :key="itemKey(category)" :aria-label="category.name||'新分类'">
            <div class="status-category-bar">
              <b>{{i+1}}</b>
              <n-input v-model:value="category.name" :maxlength="60" :disabled="busy" placeholder="分类名称，例如 OpenAI" :input-props="{'aria-label':'分类名称 '+(i+1)}"/>
              <n-space align="center" :size="6">
                <n-button quaternary :disabled="busy||!i" @click="move(categories,i,-1)" title="上移分类" :aria-label="'上移分类 '+(i+1)"><Ic name="arrowUp" :size="16"/></n-button>
                <n-button quaternary :disabled="busy||i===categories.length-1" @click="move(categories,i,1)" title="下移分类" :aria-label="'下移分类 '+(i+1)"><Ic name="arrowDown" :size="16"/></n-button>
                <n-popconfirm v-bind="$dangerConfirm" @positive-click="remove(categories,i)" positive-text="删除分类" negative-text="取消">
                  <template #trigger><n-button quaternary type="error" :disabled="busy">删除分类</n-button></template>
                  删除「{{category.name||'未命名分类'}}」及其展示配置？不会删除分组、模型或检测记录。
                </n-popconfirm>
              </n-space>
            </div>
            <div v-for="(group,j) in category.groups" :key="itemKey(group)" class="status-category-row">
              <label>分组
                <n-select :value="group.group_id" :options="groupChoices(category,group)" :disabled="busy" filterable
                  placeholder="搜索分组" @update:value="id=>chooseGroup(group,id)"/>
              </label>
              <label>模型 · 可多选
                <n-select v-model:value="group.models" :options="modelChoices(group)" multiple filterable clearable
                  :disabled="busy||!group.group_id" placeholder="选择该分组中的模型"/>
              </label>
              <n-space :size="2">
                <n-button quaternary :disabled="busy||!j" @click="move(category.groups,j,-1)" title="上移分组" aria-label="上移分组"><Ic name="arrowUp" :size="15"/></n-button>
                <n-button quaternary :disabled="busy||j===category.groups.length-1" @click="move(category.groups,j,1)" title="下移分组" aria-label="下移分组"><Ic name="arrowDown" :size="15"/></n-button>
                <n-popconfirm v-bind="$dangerConfirm" @positive-click="remove(category.groups,j)" positive-text="移除" negative-text="取消">
                  <template #trigger><n-button quaternary type="error" :disabled="busy">移除</n-button></template>
                  从该分类移除此分组和关联模型？
                </n-popconfirm>
              </n-space>
              <small v-if="groupIssue(group)">{{groupIssue(group)}}</small>
            </div>
            <n-button dashed :disabled="busy||!options.length||category.groups.length>=options.length" @click="addGroup(category)">添加分组</n-button>
          </section>
        </template>
      </div>
    </Load>
    <template #footer>
      <div class="status-category-footer">
        <div v-if="error||problem||issue" role="alert">{{error||problem||issue}}</div>
        <n-space justify="end">
          <n-button :disabled="busy" @click="refresh">重新读取</n-button>
          <n-button :disabled="saving" @click="close">关闭</n-button>
          <n-button type="primary" :loading="saving" :disabled="busy||conflict||!dirty||!!issue" @click="save">保存分类</n-button>
        </n-space>
      </div>
    </template>
  </n-drawer-content>
</n-drawer>`,
  };

  const ModelMonitor = {
    components: { Load, AdminIntro, ChannelCategories, Ic: P.Ic },
    setup() {
      const editingCategories = ref(false);
      const starting = ref(false), progress = ref(null), pollError = ref("");
      const readProgress = report => {
        running.value = !!report.running;
        progress.value = report.running ? report.progress : null;
      };
      const config = ref(null), targets = ref([]), latest = ref([]), original = ref("");
      const busy = ref(false), running = ref(false), error = ref(""), search = ref(""), page = ref(1);
      // 可编辑行不把任意模型名用作响应式对象的属性。旧接口写入的非整分钟值原样保留。
      const customIntervals = ref([]), cacheProbes = ref([]);
      const editableInterval = (model,seconds) => seconds % 60
        ? {model,seconds,minutes:null} : {model,minutes:String(seconds / 60)};
      const secondsOf = row => row.minutes === null ? row.seconds : Number(row.minutes) * 60;
      const promptLength = (text="") => Array.from(text.trim()).length;
      const snapshot = () => JSON.stringify([config.value,customIntervals.value,cacheProbes.value]);
      const acceptSettings = ({model_intervals = {}, model_cache_probes = {}, ...settings}, replace) => {
        const entries = Object.entries(model_intervals).map(([model,seconds]) => editableInterval(model,seconds));
        const probes = Object.entries(model_cache_probes).map(([model,probe]) =>
          ({...editableInterval(model,probe.interval),prompt:probe.prompt ?? ""}));
        if (replace) {
          config.value = settings;
          customIntervals.value = entries;
          cacheProbes.value = probes;
        }
        original.value = JSON.stringify([settings,entries,probes]);
      };
      const intervalLabel = seconds => seconds % 60
        ? Math.floor(seconds / 60) + " 分 " + seconds % 60 + " 秒"
        : seconds / 60 + " 分钟";
      let timer, revision = 0, disposed = false;
      const invalidate = () => { clearTimeout(timer); return ++revision; };
      const results = async () => {
        if (disposed) return;
        const current = invalidate();
        try {
          const report = await api("GET","/admin/model-status",undefined,{timeout:15000,timeoutMessage:"读取检测进度超时。"});
          if (current !== revision) return;
          latest.value = report.rows;
          pollError.value = "";
          readProgress(report);
          if (running.value) timer = setTimeout(results, 4000);
        } catch (e) {
          if (current !== revision) return;
          pollError.value = e.message;
          if (running.value) timer = setTimeout(results, 6000);
        }
      };
      const state = useFetch(() => api("GET","/admin/model-status/settings"), data => {
        acceptSettings(data.settings,true);
        targets.value = data.targets;
        readProgress(data);
        results();
      });
      Vue.onUnmounted(()=>{ disposed=true; invalidate(); });
      const dirty = computed(()=>snapshot()!==original.value);
      const selected = computed(()=>{
        const models = config.value?.models;
        if (models == null) return targets.value.filter(row=>row.default);
        const chosen = new Set(models);
        return targets.value.filter(row=>chosen.has(row.model));
      });
      const choices = computed(()=>targets.value.map(row=>({label:row.model,value:row.model})));
      const selectedNames = computed(()=>new Set(selected.value.map(row=>row.model)));
      const pairCount = computed(()=>selected.value.reduce((sum,row)=>sum+row.channels.length,0));
      const modelSearch = ref(""), modelFilter = ref("all"), modelPage = ref(1), batchMinutes = ref("");
      const modelFilters = [
        {label:"全部模型",value:"all"},{label:"已选择",value:"selected"},
        {label:"未选择",value:"off"},{label:"单独常规间隔",value:"custom"},{label:"已开缓存探测",value:"cache"},
      ];
      const intervalMap = computed(()=>new Map(customIntervals.value.map(item=>[item.model,item])));
      const cacheMap = computed(()=>new Map(cacheProbes.value.map(item=>[item.model,item])));
      const staleModels = computed(()=>{
        const known = new Set(targets.value.map(r=>r.model));
        const configured = [...(config.value?.models||[]),...intervalMap.value.keys(),...cacheMap.value.keys()];
        return [...new Set(configured)].filter(m=>!known.has(m));
      });
      const matched = computed(()=>{
        const q=modelSearch.value.trim().toLowerCase(), filter=modelFilter.value;
        return targets.value.filter(row=>{
          if (filter==="custom" && !intervalMap.value.has(row.model)) return false;
          if (filter==="cache" && !cacheMap.value.has(row.model)) return false;
          if (filter==="selected" && !selectedNames.value.has(row.model)) return false;
          if (filter==="off" && selectedNames.value.has(row.model)) return false;
          return !q || row.model.toLowerCase().includes(q) || row.channels.some(ch=>ch.toLowerCase().includes(q));
        });
      });
      const activeMatches = computed(()=>matched.value.filter(r=>selectedNames.value.has(r.model)));
      const modelRows = computed(()=>matched.value.slice((modelPage.value-1)*10,modelPage.value*10)
        .map(r=>({...r,checked:selectedNames.value.has(r.model),override:intervalMap.value.get(r.model),probe:cacheMap.value.get(r.model)})));
      watch([modelSearch,modelFilter],()=>{ modelPage.value=1; }, {flush:"sync"});
      watch(()=>matched.value.length,n=>{ modelPage.value=Math.min(modelPage.value,Math.max(1,Math.ceil(n/10))); });
      const updateModels = models => {
        config.value.models = models;
        cacheProbes.value = cacheProbes.value.filter(row=>selectedNames.value.has(row.model));
      };
      const setModels = (checked,rows=matched.value) => {
        if (config.value.models == null) return;
        const models = new Set(config.value.models);
        for (const {model} of rows) checked ? models.add(model) : models.delete(model);
        updateModels([...models]);
      };
      const clearStale = () => {
        const removed = new Set(staleModels.value);
        updateModels(config.value.models?.filter(m=>!removed.has(m)) ?? null);
        customIntervals.value=customIntervals.value.filter(r=>!removed.has(r.model));
      };
      const setCacheProbe = (model,enabled) => {
        if (!enabled) cacheProbes.value = cacheProbes.value.filter(row=>row.model!==model);
        else if (selectedNames.value.has(model) && !cacheMap.value.has(model))
          cacheProbes.value.push({model,minutes:"60",prompt:""});
      };
      const intervalOptions = computed(()=>{
        const used = new Set(customIntervals.value.map(row=>row.model));
        return choices.value.filter(option=>selectedNames.value.has(option.value) && !used.has(option.value));
      });
      const addInterval = (model, locate=false) => {
        if (!selectedNames.value.has(model) || intervalMap.value.has(model)) return;
        customIntervals.value.push({model,minutes:String(Math.ceil(config.value.interval / 60))});
        if (locate) locateInterval(model);
      };
      const removeInterval = model => {
        customIntervals.value = customIntervals.value.filter(row=>row.model!==model);
      };
      const validMinutes = row => row.minutes === null && row.seconds != null ||
        /^\d+$/.test(row.minutes) && +row.minutes >= 5 && +row.minutes <= 1440;
      const batchValid = computed(()=>validMinutes({minutes:batchMinutes.value}));
      const applyBatch = () => {
        if (!batchValid.value || !activeMatches.value.length) return;
        const updates = new Map(intervalMap.value);
        for (const {model} of activeMatches.value) updates.set(model,{model,minutes:batchMinutes.value});
        customIntervals.value=[...updates.values()];
        msg.success("已调整 "+activeMatches.value.length+" 个模型的间隔，请保存设置");
      };
      const invalidInterval = computed(()=>customIntervals.value.find(row=>
        !selectedNames.value.has(row.model) || !validMinutes(row)));
      const invalidProbe = computed(()=>cacheProbes.value.find(row=>
        !selectedNames.value.has(row.model) || !validMinutes(row) || promptLength(row.prompt)>1000));
      const locateInterval = (model,filter="custom") => {
        modelSearch.value="";
        modelFilter.value=filter;
        modelPage.value=Math.floor(matched.value.findIndex(r=>r.model===model)/10)+1;
      };
      const changeScope = value => {
        updateModels(value === "default" ? null : selected.value.map(r=>r.model));
      };
      const issue = computed(()=>{
        const c=config.value;
        if(!c) return "";
        if(!c.prompt?.trim()) return "请填写公用检测提示词";
        if(promptLength(c.prompt)>1000) return "公用检测提示词最多 1000 个字符";
        if(!c.interval || !c.max_tokens) return "请填写间隔与输出上限";
        if(c.models && !c.models.length) return "请至少选择一个模型";
        if(c.models?.length>1000) return "最多可指定 1000 个监测模型";
        if(c.models && c.models.length!==selected.value.length) return "有已下线的模型，请移除后保存";
        if(customIntervals.value.some(row=>!selectedNames.value.has(row.model)))
          return "单独设置间隔的模型已不在监测范围内，请重新选择该模型或移除对应设置";
        if(customIntervals.value.some(row=>!validMinutes(row))) return "单独检测间隔请填写 5 到 1440 之间的整数分钟";
        const probe = invalidProbe.value;
        if(probe) {
          if(!selectedNames.value.has(probe.model)) return "缓存探测模型已不在监测范围内，请移除对应设置";
          if(!validMinutes(probe)) return "缓存探测间隔请填写 5 到 1440 之间的整数分钟";
          return "缓存探测提示词最多 1000 个字符";
        }
        return "";
      });
      const save = async () => {
        if(busy.value || starting.value || issue.value) return;
        const submitted = snapshot();
        const model_intervals = Object.fromEntries(customIntervals.value.map(row => [row.model,secondsOf(row)]));
        const model_cache_probes = Object.fromEntries(cacheProbes.value.map(row => {
          const prompt = row.prompt.trim();
          return [row.model,{interval:secondsOf(row),...(prompt ? {prompt} : {})}];
        }));
        busy.value=true;error.value="";
        try {
          const data = await api("PUT","/admin/model-status/settings",{
            ...config.value,prompt:config.value.prompt.trim(),model_intervals,model_cache_probes,
          });
          acceptSettings(data.settings, snapshot() === submitted);
          window.dispatchEvent(new Event("bitapi:site-changed"));
          msg.success(dirty.value ? "已保存提交的设置，还有新的改动待保存" : "检测设置已保存");
          await results();
        } catch(e) {error.value=e.message;}
        finally {busy.value=false;}
      };
      const run = async () => {
        if(dirty.value || !config.value?.enabled || !selected.value.length || running.value || starting.value || busy.value) return;
        const current = invalidate();
        starting.value=true; error.value="";
        try {
          const r=await api("POST","/admin/model-status/run",{},
            {timeout:15000,timeoutMessage:"启动结果未确认，请先查看检测进度。"});
          if (current !== revision) return;
          running.value=true;
          msg.info(r.started?"已开始检测":"已有检测在进行");
          results();
        } catch(e) {
          if (current !== revision) return;
          error.value=e.message;
          results();
        } finally { starting.value=false; }
      };
      const rows=computed(()=>{
        const enabled=new Set(selected.value.map(r=>r.model));
        const reports=new Map(latest.value.map(r=>[r.model+"\n"+r.channel,r]));
        const q=search.value.trim().toLowerCase();
        return targets.value.flatMap(r=>r.channels.map(channel=>{
          const key=r.model+"\n"+channel;
          return {key,channel,model:r.model,enabled:enabled.has(r.model),...reports.get(key)};
        })).filter(r=>(r.model+" "+r.channel).toLowerCase().includes(q));
      });
      watch(search,()=>{ page.value=1; });
      const intervals=[5,10,15,30,60,120,360,720,1440].map(n=>({value:n*60,label:n<60?n+" 分钟":n/60+" 小时"}));
      const periods=[7,14,30,60,90].map(n=>({value:n,label:"近 "+n+" 天"}));
      const showPlaza = computed(() => window.BitSite.features.plaza!==false);
      return {showPlaza,editingCategories,config,dirty,busy,running,starting,progress,pollError,results,issue,problem:error,save,run,changeScope,selected,choices,intervals,
        intervalLabel,customIntervals,intervalOptions,addInterval,removeInterval,validMinutes,
        cacheProbes,setCacheProbe,invalidProbe,promptLength,updateModels,
        modelSearch,modelFilter,modelFilters,modelPage,modelRows,matched,activeMatches,pairCount,setModels,
        batchMinutes,batchValid,applyBatch,staleModels,clearStale,invalidInterval,locateInterval,
        periods,rows,search,page,absTime,...state};
    },
    template:`
<AdminIntro title="模型检测" note="配置自动检测和模型广场的可用率展示。">
  <n-button @click="editingCategories=true">渠道状态分类</n-button>
  <a v-if="showPlaza" class="admin-link-btn" href="#/plaza?view=health">查看广场监测</a>
  <n-popconfirm @positive-click="run" positive-text="开始检测">
    <template #trigger><n-button secondary :loading="starting" :disabled="running||dirty||!config?.enabled||!selected.length||busy">立即检测</n-button></template>
    将请求已保存的监测模型，开启缓存探测的模型首次成功后会再请求一次。可能产生上游费用，确认开始吗？
  </n-popconfirm>
  <n-button type="primary" @click="save" :disabled="starting||!dirty||!!issue" :loading="busy">保存设置</n-button>
</AdminIntro>
<ChannelCategories v-if="editingCategories" @close="editingCategories=false"/>
<Load :loading="loading" :error="error" :on-retry="reload">
  <div class="console-page-stack" v-if="config">
    <n-alert v-if="problem||issue" type="error">{{problem||issue}}</n-alert>
    <div v-if="running" class="monitor-progress" role="status">
      <span>{{progress ? (progress.manual?'手动检测':'定时检测') : '后台检测'}}{{progress && progress.completed===progress.total ? ' · 正在整理结果' : '进行中'}}</span>
      <template v-if="progress?.total">
        <progress :value="progress.completed" :max="progress.total" aria-label="本轮检测进度"></progress>
        <span>{{progress.completed}} / {{progress.total}} 项已完成</span>
      </template>
    </div>
    <n-alert v-if="pollError" type="warning">{{pollError}} <n-button text @click="results">重新获取进度</n-button></n-alert>
    <div class="monitor-layout">
      <section class="console-panel monitor-settings">
        <h2>检测策略</h2>
        <label class="monitor-toggle">启用监测<n-switch aria-label="启用监测" v-model:value="config.enabled"/></label>
        <div class="monitor-fields">
          <label>默认常规间隔<n-select v-model:value="config.interval" :options="intervals"/></label>
          <label>输出上限（Token）<n-input-number v-model:value="config.max_tokens" :min="1" :max="1024" :precision="0"/></label>
        </div>
        <label>
          <span class="admin-split">公用检测提示词<span>{{promptLength(config.prompt)}} / 1000</span></span>
          <n-input v-model:value="config.prompt" type="textarea" :rows="3" placeholder="请输入简短的测试提示词"
            :status="!config.prompt?.trim()||promptLength(config.prompt)>1000?'error':undefined" :input-props="{'aria-label':'公用检测提示词'}"/>
        </label>
        <p>常规检测每次请求一次，会消耗上游额度。对话使用公用提示词，向量使用固定短文本，跳过图片、视频和语音生成。</p>
      </section>
      <section class="console-panel monitor-settings">
        <h2>广场展示</h2>
        <label class="monitor-toggle">展示模型状态<n-switch aria-label="展示模型状态" v-model:value="config.visible"/></label>
        <label class="monitor-toggle">允许访客查看<n-switch aria-label="允许访客查看" :disabled="!config.visible" v-model:value="config.public"/></label>
        <label>可用率统计周期<n-select :options="periods" v-model:value="config.days"/></label>
        <div class="monitor-legend"><span v-for="(name,k) in ['不可用','正常','偏慢','部分异常','未检测']" :key="k"><i :data-grade="k"></i>{{name}}</span></div>
        <p>每天一格，按北京时间统计。每个有检测记录的分钟算一个样本，同一分钟任一渠道成功即为可用。响应偏慢也计入成功，无数据的日期不计入比例。</p>
        <p v-if="!config.enabled">已暂停检测，已保存的历史记录仍按展示设置可见。</p>
      </section>
    </div>
    <section class="console-panel monitor-settings monitor-models">
      <header class="admin-split">
        <h2>检测范围与间隔</h2>
        <n-radio-group aria-label="检测范围" :value="config.models==null?'default':'pick'" @update:value="changeScope">
          <n-radio-button value="default">渠道默认</n-radio-button><n-radio-button value="pick">指定模型</n-radio-button>
        </n-radio-group>
      </header>
      <p>{{config.models==null?'自动跟随渠道的可检测模型，切换到「指定模型」可手动勾选。':'最多勾选 1000 个模型。取消勾选会清除该模型的缓存探测设置。'}}
        同一模型的所有渠道共用设置，间隔可填 5 到 1440 的整数分钟。<br>
        缓存探测独立计时，首次成功 1 秒后用相同提示词再请求一次，会额外消耗上游额度。与常规检测同时到期时只执行缓存探测。</p>
      <n-select v-if="config.models!=null" :value="config.models" @update:value="models=>updateModels(models ?? [])" multiple filterable clearable :max-tag-count="4"
        aria-label="指定检测模型" placeholder="搜索并选择模型" :options="choices"/>
      <n-alert v-if="staleModels.length" type="warning">
        已下线 {{staleModels.join('、')}} <n-button size="small" secondary @click="clearStale">移除已下线模型和对应设置</n-button>
      </n-alert>
      <div class="monitor-filters">
        <n-input clearable v-model:value="modelSearch" placeholder="输入模型或渠道名称" :input-props="{'aria-label':'筛选检测模型或渠道'}"/>
        <n-select v-model:value="modelFilter" :options="modelFilters" aria-label="检测模型筛选"/>
        <n-select :value="null" filterable :disabled="!intervalOptions.length" :options="intervalOptions"
          :placeholder="!selected.length?'请先选择监测模型':intervalOptions.length?'选择模型，添加单独间隔':'已为所选模型全部设置间隔'"
          @update:value="model=>addInterval(model,true)"/>
      </div>
      <div class="monitor-batch">
        <span>匹配 {{matched.length}} 个，已选 {{activeMatches.length}} 个</span>
        <template v-if="config.models!=null">
          <n-button size="small" secondary :disabled="activeMatches.length===matched.length" @click="setModels(true)">选中全部匹配</n-button>
          <n-button size="small" secondary :disabled="!activeMatches.length" @click="setModels(false)">取消匹配选择</n-button>
        </template>
        <div>
          <n-input size="small" v-model:value="batchMinutes" placeholder="5–1440" :status="batchMinutes&&!batchValid?'error':undefined"
            :input-props="{inputmode:'numeric','aria-label':'批量设置检测间隔（分钟）'}">
            <template #suffix>分钟</template>
          </n-input>
          <n-button size="small" secondary :disabled="!activeMatches.length||!batchValid" @click="applyBatch">设置常规间隔 ({{activeMatches.length}})</n-button>
        </div>
      </div>
      <div class="monitor-list">
        <div v-for="r in modelRows" :key="r.model" class="monitor-model">
          <div>
            <n-checkbox v-if="config.models!=null" :checked="r.checked" @update:checked="v=>setModels(v,[r])">{{r.model}}</n-checkbox>
            <b v-else>{{r.model}}</b>
            <small>{{r.channels.join(' · ')}}</small>
          </div>
          <div class="monitor-minutes">
            <span v-if="r.checked">常规</span>
            <template v-if="r.override">
              <n-text type="error" v-if="!r.checked">不在检测范围内</n-text>
              <template v-else-if="r.override.minutes===null">
                {{intervalLabel(r.override.seconds)}}
                <n-button size="small" text @click="r.override.minutes=String(Math.ceil(r.override.seconds/60))">改为整分钟</n-button>
              </template>
              <n-input v-else v-model:value="r.override.minutes" size="small" :status="validMinutes(r.override)?undefined:'error'" placeholder="5–1440"
                :input-props="{inputmode:'numeric','aria-label':r.model+' 检测间隔（分钟）'}">
                <template #suffix>分钟</template>
              </n-input>
              <n-button size="small" secondary :aria-label="r.model+' '+(r.checked?'恢复默认':'移除设置')"
                @click="removeInterval(r.model)">{{r.checked?'恢复默认':'移除设置'}}</n-button>
            </template>
            <template v-else-if="r.checked">
              <span>默认 {{intervalLabel(config.interval)}}</span>
              <n-button size="small" secondary :aria-label="r.model+' 设置间隔'" @click="addInterval(r.model)">设置间隔</n-button>
            </template>
            <span v-else>未选择</span>
            <label v-if="r.checked||r.probe" class="monitor-cache-switch">缓存探测
              <n-switch size="small" :aria-label="r.model+' 缓存探测'" :value="!!r.probe" @update:value="v=>setCacheProbe(r.model,v)"/>
            </label>
          </div>
          <div v-if="r.probe" class="monitor-cache-fields">
            <div>
              缓存探测间隔
              <div class="monitor-minutes">
                <template v-if="r.probe.minutes===null">
                  {{intervalLabel(r.probe.seconds)}}
                  <n-button size="small" text @click="r.probe.minutes=String(Math.ceil(r.probe.seconds/60))">改为整分钟</n-button>
                </template>
                <n-input v-else v-model:value="r.probe.minutes" size="small" :status="validMinutes(r.probe)?undefined:'error'" placeholder="5–1440"
                  :input-props="{inputmode:'numeric','aria-label':r.model+' 缓存探测间隔（分钟）'}">
                  <template #suffix>分钟</template>
                </n-input>
              </div>
            </div>
            <label>
              <span class="admin-split">缓存探测提示词<span>{{promptLength(r.probe.prompt)}} / 1000</span></span>
              <n-input v-model:value="r.probe.prompt" type="textarea" size="small" :rows="2" placeholder="留空使用公用检测提示词"
                :status="promptLength(r.probe.prompt)>1000?'error':undefined" :input-props="{'aria-label':r.model+' 缓存探测提示词'}"/>
            </label>
          </div>
        </div>
        <n-empty v-if="!modelRows.length" description="没有匹配的可检测模型"/>
      </div>
      <n-pagination v-if="matched.length>10" :page-size="10" :page-slot="5" :item-count="matched.length" v-model:page="modelPage"/>
      <footer class="monitor-footer">
        <div>
          <b>已选 {{selected.length}} 个模型 · {{pairCount}} 个模型与渠道组合</b>
          <p v-if="issue||problem"><n-text type="error">{{issue||problem}}</n-text>
            <n-button v-if="invalidInterval&&!staleModels.length" text type="primary" @click="locateInterval(invalidInterval.model)">定位 {{invalidInterval.model}}</n-button>
            <n-button v-else-if="invalidProbe&&!staleModels.length" text type="primary" @click="locateInterval(invalidProbe.model,'cache')">定位 {{invalidProbe.model}}</n-button>
          </p>
          <p v-else aria-live="polite">{{dirty?'有未保存的更改':'已保存'}} · {{customIntervals.length}} 个单独常规间隔 · {{cacheProbes.length}} 个开启缓存探测</p>
        </div>
        <n-button type="primary" @click="save" :disabled="starting||!dirty||!!issue" :loading="busy">保存设置</n-button>
      </footer>
    </section>
    <section class="console-panel monitor-report">
      <header class="admin-split"><h2>检测结果</h2><n-input clearable v-model:value="search" placeholder="筛选模型或渠道" style="width:min(260px,100%)"/></header>
      <div class="monitor-scroll"><table class="maas-table"><thead><tr><th>模型</th><th>渠道</th><th>检测状态</th><th>已保存常规间隔</th><th>最近检测</th><th>首字</th><th>耗时</th></tr></thead>
      <tbody><tr v-for="r in rows.slice((page-1)*20,page*20)" :key="r.key">
        <td>{{r.model}}</td><td>{{r.channel}}</td>
        <td><n-tag size="small" :bordered="false" :type="!r.enabled||!config.enabled||r.ok==null?'default':r.ok===1?'success':'warning'">{{!r.enabled?'未选择':!config.enabled?'已暂停':r.ok==null?'待检测':r.ok===1?'正常':r.ok===-1?'无可用账号':'失败'}}</n-tag></td>
        <td>{{r.interval?intervalLabel(r.interval):'—'}}</td>
        <td>{{r.checked_at?absTime(r.checked_at):'—'}}</td><td>{{r.ttft_ms!=null?r.ttft_ms+' ms':'—'}}</td><td>{{r.checked_at?r.latency_ms+' ms':'—'}}</td>
      </tr></tbody></table></div>
      <n-empty v-if="!rows.length" :description="search?'没有匹配的模型':'暂无可检测模型'"/>
      <n-pagination v-if="rows.length>20" :page-size="20" :item-count="rows.length" v-model:page="page"/>
    </section>
  </div>
</Load>`,
  };

  const Admin = {
    inheritAttrs: false,
    props: ["selectedTab"],
    components: { ModelMonitor, PluginMarket, Referrals, Ledger, Governance: window.BitGovernance?.Admin, Catalog, Trade, Books, Models, Settings: Settings, Groups: Groups, Pricing: Pricing,
      Users: Users, AdminKeys, Invites: Invites, Codes: Codes,
      Announcements: Announcements, Stats: Stats, Logs: Logs },
    // Pool 由后加载的 portal-pool.js 在 BitPortalPool 就绪后注册。
    setup(props) {
      return { tab: computed(() => props.selectedTab || "stats") };
    },
    template: `
<div class="console-admin-view" :key="tab">
<Stats v-if="tab === 'stats'"/>
<ModelMonitor v-else-if="tab === 'monitor'"/>
<Logs v-else-if="tab === 'logs'"/>
<Models v-else-if="tab === 'models'"/>
<Catalog v-else-if="tab === 'catalog'"/>
<Referrals v-else-if="tab === 'referrals'"/>
<Ledger v-else-if="tab === 'ledger'"/>
<Trade v-else-if="tab === 'trade'"/>
<Books v-else-if="tab === 'books'"/>
<Pool v-else-if="tab === 'pool'"/>
<PluginMarket v-else-if="tab === 'plugins'"/>
<Settings v-else-if="tab === 'settings'" :requested-section="$attrs.requestedSection"/>
<Governance v-else-if="tab === 'governance'" :requested-section="$attrs.requestedSection"/>
<Announcements v-else-if="tab === 'announcements'"/>
<Groups v-else-if="tab === 'groups'"/>
<Pricing v-else-if="tab === 'official-pricing'" official/>
<Users v-else-if="tab === 'users'"/>
<AdminKeys v-else-if="tab === 'api-keys'"/>
<Invites v-else-if="tab === 'invites'"/>
<Codes v-else-if="tab === 'codes'"/>
<n-text v-else depth="3">未知的管理页:{{ tab }}</n-text>
</div>`,
  };

  window.BitPortalAdmin = { recordDate, payAmount, Trade, Admin: Admin, Settings: Settings, Groups: Groups,
    Pricing: Pricing, Users: Users, AdminKeys, Invites: Invites, Codes: Codes,
    Announcements: Announcements, Stats: Stats, Logs: Logs, Channels: Channels,
    AdminIntro, ModelBindings, AccountSetup, importedIds };
})();


/* 团队协作。岗位能力由 /me 下发，接口逐次校验。 */
(function () {
  "use strict";
  const { ref, reactive, computed, onUnmounted } = Vue;
  const { api, msg, nf, usd, copy, restoreRecordIds } = window.BitPortal;
  const { Load, useFetch, when, options, rangeOptions, since, listStart } = window.BitPortal;
  const names = { consumption_enabled:"消费分成",consumption_percent:"分成比例",registration_closed:"关闭注册",default_group:"默认分组",
    default_output_tokens:"每份回答的预估输出量",
    require_invite:"邮箱邀请码", false:"关闭",true:"开启",support:"客服", operations:"运营", finance:"财务", engineer:"运维", customers:"查看客户", traces:"历史调用查询",
    aftercare:"售后经办",examiner:"售后复核",settler:"售后执行",desk:"工单与发票访问",tickets:"客服工单",care:"售后财务",
    prepare_case:"登记与经办",review_case:"审核与裁决",execute_case:"执行退款与开票",
    treasury:"资金经办", funds:"查看钱包", fund_request:"申请资金变动", requests:"客户操作申请", services:"历史服务数据", incidents:"历史事件数据", publish:"发布状态", amounts:"查看金额",
    respond:"处理事件", probe:"发起巡检", proxies:"代理池", ok:"正常", empty:"无可用账号", slow:"响应慢",
    failed:"失败", stale:"检测已过期", unknown:"未检测", active:"启用", disabled:"已停用", revoked:"已吊销", open:"待认领",
    ack:"已认领", verifying:"待复核", closed:"已关闭", disruption:"服务受影响", degraded:"性能下降", restored:"已恢复",
    retry:"重试告警", assign:"分派", resolve:"复核关闭", note:"处理记录", sent:"已送达", sending:"发送中",
    paid:"已收款", recharging:"到账中", pending:"待处理", approved:"已通过", rejected:"已驳回", freeze:"冻结账号", restore:"恢复账号",
    issue_key:"首次签发密钥", done:"完成", completed:"已完成", cancelled:"已取消", expired:"已过期",
    client_gone:"客户端断开", upstream:"上游返回", estimate:"估算", estimated:"估算", balance:"余额",quota:"套餐额度", per_request:"按次", free:"免费",
    image:"图片", video:"视频", speech:"语音", denied:"拒绝", error:"异常", first_output_timeout:"首帧超时",idle_timeout:"空闲超时",eof:"提前结束",scanner_error:"读取异常" };
  const label = k => names[k] || k || "未知";
  const labels = items => (items || []).map(label).join("、") || "无";
  const ms = v => v == null ? "—" : nf(Math.round(v)) + " ms";
  const tone = s => ["ok","done","active","approved","completed","restored","sent"].includes(s) ? "success" :
    ["failed","error","disruption","disabled","rejected"].includes(s) ? "error" :
    ["slow","pending","verifying","degraded","empty","open"].includes(s) ? "warning" : "default";
  const query = () => new URLSearchParams(location.hash.split("?")[1] || "");
  const termsView = `
    <details class="ops-terms" v-for="v in d.versions" :key="v.id" :open="!!v.active">
      <summary><b>{{ v.title }}</b> · 第 {{ v.id }} 版 · {{ v.language }}
        <span v-if="v.active" class="catalog-pin">当前生效</span>
        <span class="catalog-meta"> {{ when(v.created_at) }}</span>
      </summary><p>{{ v.content }}</p>
    </details>
    <n-empty v-if="!d.versions?.length" description="暂无已发布的协议"/>`;
  const ProxyPool={
    components:{Ic:window.BitPortal.Ic},
    props:["items","selected"],
    emits:["refresh","select","export"],
    setup(props,{emit}){
      const {signal,currentSession}=window.BitPortal.usePageSession();
      const q=ref(""),protocol=ref(null),state=ref(null),page=ref(1),size=ref(20),order=ref("id"),descending=ref(true);
      const form=ref(null),linked=ref(null),running=ref(false),error=ref("");
      const now=ref(Date.now()/1000),timer=setInterval(()=>now.value=Date.now()/1000,30000);
      onUnmounted(()=>clearInterval(timer));
      const status=r=>r.expires_at&&r.expires_at<=now.value?"expired":r.enabled?"active":"disabled";
      const states={active:"启用",disabled:"停用",expired:"已过期"};
      const protocols=options({http:"HTTP",https:"HTTPS",socks5:"SOCKS5",socks5h:"SOCKS5H"});
      const regions=new Intl.DisplayNames(["zh-CN"],{type:"region",fallback:"none"});
      const regionName=code=>/^[A-Z]{2}$/.test(code)?regions.of(code)||code:code||"—";
      const columns=[
        ["name","名称"],["protocol","协议"],[null,"地址"],[null,"认证"],[null,"地理位置"],
        ["links","账号数"],["latency_ms","延迟"],["expires_at","有效期"],["created_at","创建时间"],["status","状态"]
      ];
      const sortBy=key=>{descending.value=order.value===key?!descending.value:key==="created_at"||key==="links";order.value=key;};
      const filtered=computed(()=>{
        const term=(q.value||"").trim().toLowerCase();
        const rows=props.items.filter(r=>(!protocol.value||protocol.value===r.protocol)&&(!state.value||state.value===status(r))&&
          ["#"+r.id,r.name,r.address,r.region,regionName(r.region),r.exit_ip,...r.references.map(a=>a.channel)].join(" ").toLowerCase().includes(term));
        if(order.value==="id")return rows; // API 已按精确编号倒序排列。
        const field=r=>order.value==="links"?r.references.length:order.value==="status"?status(r):r[order.value];
        return rows.sort((a,b)=>{
          const x=field(a),y=field(b);
          if(x==null||y==null)return Number(x==null)-Number(y==null);
          return (descending.value?-1:1)*(typeof x==="string"?x.localeCompare(y,"zh-CN"):x-y);
        });
      });
      const visible=computed(()=>filtered.value.slice((page.value-1)*size.value,page.value*size.value));
      const select=ids=>emit("select",ids);
      Vue.watch([q,protocol,state,size,order,descending],()=>{page.value=1;select([]);});
      Vue.watch(visible,rows=>{
        page.value=Math.min(page.value,Math.ceil(filtered.value.length/size.value)||1);
        const ids=props.selected.filter(id=>rows.some(r=>r.id===id));
        if(ids.length!==props.selected.length)select(ids);
      });
      const chosen=computed(()=>visible.value.filter(r=>props.selected.includes(r.id)));
      const reset=()=>{q.value="";state.value=null;protocol.value=null;order.value="id";descending.value=true;};
      const exportList=()=>{
        const ids=props.selected.length?props.selected:filtered.value.map(r=>r.id);
        if(ids.length>500)return msg.warning("一次最多导出 500 个代理，请缩小范围或勾选代理");
        emit("export",ids);
      };
      const edit=(r={})=>{
        error.value="";
        form.value={id:r.id||null,name:r.name||"",protocol:r.protocol||"http",address:r.address||"",
          username:"",password:"",clearAuth:false,region:r.region||"",exit:r.exit_ip||"",enabled:r.enabled!==0&&r.enabled!==false,
          expiry:r.expires_at?r.expires_at*1000:null,original:r};
      };
      const importList=()=>{edit();Object.assign(form.value,{importing:true,text:""});};
      const urls=computed(()=>form.value?.text?.split(/\r?\n/).map(v=>v.trim()).filter(Boolean)||[]);
      const importFile=async event=>{
        const r=form.value,file=event.target.files[0];
        if(!file)return;
        event.target.value="";
        error.value="";
        if(file.size>1024*1024){error.value="请使用不超过 1 MB 的文本文件";return;}
        try{r.text=await file.text();}
        catch{if(r===form.value)error.value="文件读取失败，请重新选择或直接粘贴地址";}
      };
      const changed=computed(()=>{
        const r=form.value;
        return !!r?.id && (r.address.trim()!==r.original.address||r.protocol!==r.original.protocol);
      });
      const post=async(path,body)=>{
        if(running.value)return;
        running.value=true;error.value="";
        try{
          await api("POST","/admin/proxy-pool"+path,body);
          if(!currentSession())return;
          form.value=null;msg.success("代理池已更新");emit("refresh");
        }catch(e){if(currentSession()){error.value=e.message;msg.error(e.message);}}
        finally{running.value=false;}
      };
      const save=()=>{
        const r=form.value,old=r.original;
        const body={id:r.id,name:r.name.trim(),enabled:r.enabled,expires_at:r.expiry?Math.floor(r.expiry/1000):null,urls:[]};
        if((r.region||"").trim()!==(old.region||""))body.region=(r.region||"").trim()||null;
        if((r.exit||"").trim()!==(old.exit_ip||""))body.exit_ip=(r.exit||"").trim()||null;
        if(r.importing){
          if(!urls.value.length||urls.value.length>200){error.value="一次可导入 1 至 200 个代理";return;}
          body.urls=urls.value;
        }else{
          const address=r.address.trim(),user=r.clearAuth?"":r.username,password=r.clearAuth?"":r.password;
          if(!address||/[\s@/?#\\]/.test(address)){error.value="请只填写主机与端口，协议和认证需分开填写";return;}
          if(password&&!user){error.value="请填写认证用户名";return;}
          if(changed.value&&old.authenticated&&!user&&!r.clearAuth){
            error.value="协议或地址已变化，请重新输入认证信息，或勾选清除认证";return;
          }
          if(!r.id||changed.value||r.clearAuth||user){
            const auth=user?encodeURIComponent(user)+":"+encodeURIComponent(password)+"@":"";
            body.urls=[r.protocol+"://"+auth+address];
          }
        }
        return post("",body);
      };
      const batch=(action,ids=props.selected)=>{
        const links=props.items.filter(r=>ids.includes(r.id)).reduce((n,r)=>n+r.references.length,0);
        if(action==="remove"&&links)return msg.warning("请先解除关联账号的代理绑定");
        const title={enable:"启用",disable:"停用",remove:"退役"}[action];
        window.BitPortal.dlg.confirm({type:action==="enable"?"default":"error",
          title:title+" "+ids.length+" 个代理",content:action==="remove"?"退役将删除所选代理及其配置，操作无法撤销。":
            links?"将影响 "+links+" 个绑定账号的后续调用。":"已选代理没有关联账号。",
          positiveText:"确认"+title,negativeText:"取消",onPositiveClick:()=>post("/batch",{action,ids})});
      };
      const progress=ref(null),results=ref([]),index=ref(0),showReport=ref(false);
      const report=computed(()=>results.value[index.value]?.report);
      const labels={pass:"通过",warn:"告警",fail:"失败",challenge:"挑战"};
      const tones={pass:"success",warn:"warning",fail:"error",challenge:"info"};
      const resultOpts=computed(()=>results.value.map((r,value)=>({value,
        label:r.name+" #"+r.id+" · "+(r.error?"未完成":r.report.score+" 分 · "+r.report.grade)})));
      const probe=async(ids,full)=>{
        if(running.value||!ids.length)return;
        const jobs=ids.map(id=>({id,name:id==="direct"?"网关直连":props.items.find(r=>r.id===id)?.name,report:null,error:""}));
        running.value=true;
        progress.value={label:ids[0]==="direct"?"直连检查":full?"质量检测":"测试连接",total:jobs.length,done:0,active:[]};
        let next=0,ok=0;
        const worker=async()=>{
          while(next<jobs.length&&currentSession()){
            const job=jobs[next++];
            progress.value.active.push(job.id);
            try{
              const data=await api("POST","/admin/proxy-pool/"+job.id+(full?"/quality":"/check"),{},
                {signal,timeout:20000,timeoutMessage:"检测超时，请重试"});
              if(full)job.report=data;
              else if(data.ok)ok++;
            }catch(e){job.error=e.message;}
            progress.value.active=progress.value.active.filter(id=>id!==job.id);
            progress.value.done++;
          }
        };
        try{
          await Promise.all(Array.from({length:Math.min(3,jobs.length)},worker));
          if(!currentSession())return;
          if(full){
            results.value=jobs;index.value=0;showReport.value=true;
          }else{
            const failed=jobs.filter(r=>r.error);
            const summary="测试完成，"+ok+" / "+jobs.length+" 已连通";
            if(failed.length)msg.warning(summary+"，"+failed.length+" 个未完成。"+failed[0].error);
            else msg.info(summary);
          }
          if(ids[0]!=="direct")emit("refresh");
        }finally{progress.value=null;running.value=false;}
      };
      const check=ids=>probe(ids,false),quality=(ids=["direct"])=>probe(ids,true);
      return {q,protocol,state,states,protocols,stateOpts:options(states),order,descending,columns,sortBy,reset,filtered,visible,chosen,select,
        page,size,form,linked,running,error,status,check,edit,save,batch,when,copy,regionName,changed,importList,importFile,urls,exportList,
        progress,results,resultOpts,index,report,showReport,quality,labels,tones,narrow:window.BitPortal.narrow};
    },
    template:`
    <div class="ops-stack proxy-pool">
      <div class="admin-split"><div class="maas-record-meta"><b>代理 {{items.length}}</b>
        <span>启用 {{items.filter(r=>status(r)==='active').length}}</span>
        <span>已过期 {{items.filter(r=>status(r)==='expired').length}}</span></div>
        <n-space :size="8">
          <n-button :disabled="running" @click="$emit('refresh')"><template #icon><Ic name="refresh" :size="16"/></template>刷新</n-button>
          <n-button :disabled="running" @click="importList"><template #icon><Ic name="arrowUp" :size="16"/></template>导入</n-button>
          <n-button :disabled="running||!filtered.length" title="导出选中代理或当前筛选结果的脱敏绑定清单" @click="exportList"><template #icon><Ic name="arrowDown" :size="16"/></template>导出</n-button>
          <n-button type="primary" :disabled="running" @click="edit()"><template #icon><Ic name="plus" :size="16"/></template>添加代理</n-button>
        </n-space>
      </div>
      <div class="proxy-tools">
        <n-input clearable v-model:value="q" aria-label="搜索代理" placeholder="搜索名称、地址、地区或出口 IP"><template #suffix><Ic name="search" :size="16"/></template></n-input>
        <n-select clearable aria-label="筛选协议" placeholder="全部协议" :options="protocols" v-model:value="protocol"/>
        <n-select clearable aria-label="筛选状态" placeholder="全部状态" :options="stateOpts" v-model:value="state"/>
        <n-button :disabled="running||!selected.length" @click="check(selected)">测试连接</n-button>
        <n-button :disabled="running||!selected.length" @click="quality(selected)">批量质量检测</n-button>
        <n-button :disabled="running" @click="quality()"><template #icon><Ic name="link" :size="16"/></template>直连检查</n-button>
        <n-button type="error" :disabled="running||!selected.length" @click="batch('remove')">退役</n-button>
        <n-button secondary @click="reset">重置</n-button>
      </div>
      <n-space v-if="selected.length||progress||results.length" align="center">
        <template v-if="selected.length">
          <b>已选 {{selected.length}} 个</b>
          <n-button size="small" :disabled="running" @click="batch('enable')">启用</n-button>
          <n-button size="small" :disabled="running" @click="batch('disable')">停用</n-button>
        </template>
        <span v-if="progress" role="status">{{progress.label}}中，已完成 {{progress.done}} / {{progress.total}}</span>
        <n-button v-else-if="results.length" text type="primary" @click="showReport=true">查看上次报告（{{results.length}}）</n-button>
      </n-space>
      <div class="maas-table proxy-table"><table><thead><tr>
        <th><n-checkbox aria-label="全选本页" :checked="!!visible.length&&chosen.length===visible.length" :indeterminate="chosen.length>0&&chosen.length<visible.length"
          @update:checked="v=>select(v?visible.map(r=>r.id):[])"/></th>
        <th v-for="[key,title] in columns" :key="title" scope="col" :aria-sort="key===order?(descending?'descending':'ascending'):null">
          <button v-if="key" type="button" @click="sortBy(key)">{{title}}<Ic :name="key===order?(descending?'arrowDown':'arrowUp'):'swap'" :size="13"/></button>
          <template v-else>{{title}}</template>
        </th><th>操作</th>
      </tr></thead><tbody><tr v-for="r in visible" :key="r.id">
        <td><n-checkbox :aria-label="'选择代理 '+r.id" :checked="selected.includes(r.id)" @update:checked="v=>select(v?[...selected,r.id]:selected.filter(id=>id!==r.id))"/></td>
        <td><b>{{r.name}}</b><small>#{{r.id}}</small></td>
        <td><n-tag size="small" :bordered="false">{{r.protocol.toUpperCase()}}</n-tag></td>
        <td><div class="proxy-address"><code>{{r.address}}</code>
          <n-button text :aria-label="'复制地址 '+r.name" @click="copy(r.address,'地址已复制')"><Ic name="copy" :size="15"/></n-button>
        </div></td>
        <td>{{r.authenticated?'已配置认证':'免认证'}}<small v-if="r.authenticated">••••••</small></td>
        <td><span v-if="r.region&&regionName(r.region)!==r.region" class="proxy-iso">{{r.region}}</span>{{regionName(r.region)}}<small>{{r.exit_ip||'—'}}</small>
          <small v-if="r.ok===0&&r.exit_ip">上次记录</small></td>
        <td><n-button text type="primary" @click="linked=r">{{r.references.length}} 个账号</n-button></td>
        <td :title="r.message||''"><span v-if="progress?.active.includes(r.id)" role="status">检测中</span>
          <span v-else-if="r.ok==null">未检测</span>
          <n-tag v-else :type="!r.ok?'error':r.latency_ms>=1000?'warning':'success'" size="small" :bordered="false">{{r.ok?r.latency_ms+' ms':'连接失败'}}</n-tag>
        </td>
        <td>{{r.expires_at?when(r.expires_at):'永不过期'}}</td>
        <td>{{when(r.created_at)}}<small v-if="r.checked_at">检测于 {{when(r.checked_at)}}</small></td>
        <td><n-tag :type="status(r)==='active'?'success':status(r)==='expired'?'error':'default'" size="small" :bordered="false">{{states[status(r)]}}</n-tag>
          <small><n-button text :disabled="running" @click="batch(r.enabled?'disable':'enable',[r.id])">{{r.enabled?'停用':'启用'}}</n-button></small></td>
        <td><div class="proxy-actions">
          <button type="button" :disabled="running" @click="check([r.id])"><Ic name="circleCheck" :size="16"/>测试连接</button>
          <button type="button" :disabled="running" @click="quality([r.id])"><Ic name="shield" :size="16"/>质量检测</button>
          <button type="button" :disabled="running" @click="edit(r)"><Ic name="pencil" :size="16"/>编辑</button>
          <button class="admin-error" type="button" :disabled="running||!!r.references.length" :title="r.references.length?'请先解除账号绑定':'退役代理'" @click="batch('remove',[r.id])"><Ic name="trash" :size="16"/>退役</button>
        </div></td>
      </tr></tbody></table></div>
      <n-empty v-if="!visible.length" :description="items.length?'未找到匹配的代理':'暂无代理，可添加单个代理或批量导入'"/>
      <div class="admin-split"><span>共 {{filtered.length}} 条</span><n-pagination v-model:page="page" v-model:page-size="size" :simple="narrow" show-size-picker :item-count="filtered.length" :page-sizes="[20,50,100]" @update:page="select([])"/></div>
    </div>
    <n-modal :show="!!linked" preset="card" title="绑定账号" style="width:min(540px,94vw)" @update:show="v=>{if(!v)linked=null}">
      <template v-if="linked"><p>{{linked.name}} · {{linked.address}}</p>
        <div v-for="a in linked.references" :key="a.id" class="ops-row">#{{a.id}} · {{a.channel}} · {{a.status}}</div>
        <n-empty v-if="!linked.references.length" description="未绑定账号"/>
      </template>
    </n-modal>
    <n-modal :show="!!form" class="admin-editor" :mask-closable="false" :closable="!running" preset="card" :title="form?.importing?'导入代理':form?.id?'编辑代理':'添加代理'" @update:show="v=>{if(!v&&!running)form=null}">
      <form v-if="form" class="ops-stack maas-editor proxy-editor" id="proxy-editor" @submit.prevent="save">
        <label>名称<n-input :placeholder="form.importing?'选填，多个代理将自动编号':'选填，留空自动命名'" v-model:value="form.name" :maxlength="100"/></label>
        <template v-if="form.importing">
          <label>选择文本文件<input type="file" accept=".txt,text/plain" @change="importFile"/></label>
          <label>代理地址（{{urls.length}} / 200）<n-input type="textarea" :rows="6" placeholder="每行一个地址，也可从文本文件导入" v-model:value="form.text"/></label>
          <small>支持 HTTP、HTTPS、SOCKS5 和 SOCKS5H。每行填写 协议://用户名:密码@主机:端口 或 主机:端口。保存后只显示主机与端口。</small>
        </template>
        <template v-else>
          <div class="proxy-fields">
            <label>协议<n-select v-model:value="form.protocol" :options="protocols" aria-label="代理协议"/></label>
            <label>地址<n-input v-model:value="form.address" aria-label="代理地址" placeholder="主机:端口" autocomplete="off"/></label>
          </div>
          <div class="proxy-fields">
            <label>认证用户名<n-input v-model:value="form.username" :disabled="form.clearAuth" autocomplete="off" placeholder="选填"/></label>
            <label>认证密码<n-input v-model:value="form.password" :disabled="form.clearAuth" type="password" show-password-on="click" autocomplete="new-password" placeholder="选填"/></label>
          </div>
          <div v-if="form.original.authenticated" class="admin-split">
            <small>{{changed?'地址或协议已修改，需重新填写认证或清除认证。':'已配置认证，用户名和密码均留空可保留原认证。'}}</small>
            <n-checkbox v-model:checked="form.clearAuth">清除认证</n-checkbox>
          </div>
          <div class="proxy-fields">
            <label>地理位置<n-input clearable v-model:value="form.region" placeholder="检测时自动识别，可手动标注"/></label>
            <label>出口 IP<n-input clearable v-model:value="form.exit" placeholder="检测时自动识别，可手动标注"/></label>
          </div>
          <small v-if="changed">保存新地址后，将清除旧的检测结果及未修改的地理位置和出口 IP。</small>
        </template>
        <div class="proxy-fields">
          <label>有效期<n-date-picker v-model:value="form.expiry" type="datetime" clearable placeholder="永不过期"/></label>
          <div class="proxy-state">状态<n-space align="center"><n-switch aria-label="启用代理" v-model:value="form.enabled"/>{{form.enabled?'启用':'停用'}}</n-space></div>
        </div>
        <div v-if="form.id" class="proxy-fields proxy-facts">
          <div>账号数 <b>{{form.original.references.length}} 个</b></div>
          <div>延迟 <b>{{form.original.ok==null?'未检测':form.original.ok?form.original.latency_ms+' ms':'连接失败'}}</b></div>
          <div>创建时间 <b>{{when(form.original.created_at)}}</b></div>
          <div>检测时间 <b>{{when(form.original.checked_at)}}</b></div>
        </div>
        <n-alert v-if="form.original.references?.length" type="warning">此修改将影响 {{form.original.references.length}} 个已绑定账号。</n-alert>
        <n-alert v-if="error" type="error">{{error}}</n-alert>
      </form>
      <template #footer><n-space v-if="form" justify="end">
        <n-button :disabled="running" @click="form=null">取消</n-button>
        <n-button type="primary" attr-type="submit" form="proxy-editor" :loading="running" :disabled="form.importing?!urls.length||urls.length>200:!form.address.trim()">{{form.importing?'确认导入':'保存代理'}}</n-button>
      </n-space></template>
    </n-modal>
    <n-modal v-model:show="showReport" class="admin-editor" preset="card" :title="results[0]?.id==='direct'?'直连检查报告':'代理质量检测报告'">
      <div class="ops-stack proxy-report">
        <n-select v-if="results.length>1" aria-label="选择检测报告" filterable v-model:value="index" :options="resultOpts"/>
        <n-alert v-if="results[index]?.error" type="error">{{results[index].name}} · {{results[index].error}}</n-alert>
        <template v-else-if="report">
          <div class="proxy-facts">
            <div class="proxy-overview">
              <div><strong>{{report.name}}</strong>
                <div>通过 {{report.counts.pass}} 项，告警 {{report.counts.warn}} 项，失败 {{report.counts.fail}} 项，挑战 {{report.counts.challenge}} 项</div>
              </div>
              <div class="proxy-score"><strong>{{report.score}}</strong>等级 {{report.grade}}</div>
            </div>
            <div class="proxy-fields">
              <div>出口 IP <b>{{report.exit_ip||'—'}}</b></div>
              <div>出口地区 <b>{{regionName(report.region)}}</b></div>
              <div>基础延迟 <b>{{report.latency_ms==null?'—':report.latency_ms+' ms'}}</b></div>
              <div>检测时间 <b>{{when(report.checked_at)}}</b></div>
            </div>
          </div>
          <div class="proxy-checks"><table>
            <thead><tr><th>检测项</th><th>状态</th><th>HTTP</th><th>延迟</th><th>说明</th></tr></thead>
            <tbody><tr v-for="item in report.items" :key="item.name">
              <td>{{item.name}}</td>
              <td><n-tag :type="tones[item.status]" size="small" :bordered="false">{{labels[item.status]}}</n-tag></td>
              <td>{{item.http_status??'—'}}</td>
              <td>{{item.latency_ms==null?'—':item.latency_ms+' ms'}}</td>
              <td>{{item.message}}</td>
            </tr></tbody>
          </table></div>
          <small class="console-section-note">仅测试网络连通性，不调用模型。基础连通性占 12 分，各服务占 22 分，告警计一半。</small>
        </template>
      </div>
      <template #footer><n-space justify="end"><n-button @click="showReport=false">关闭</n-button></n-space></template>
    </n-modal>`
  };
  const Ops = {
    props:["tab","permissions"],
    components:{ProxyPool,Load,Trade:window.BitPortalAdmin.Trade},
    setup(props) {
      const tab = props.tab, p = query(), can = cap => props.permissions.includes(cap);
      const d = ref({}), offset = ref(0), busy = ref(false), dialog = ref(null), failed = ref("");
      const audit=ref(null),authNames={cookie:"登录会话",bearer:"Bearer 令牌",admin_key:"管理密钥",api_key:"API 密钥"};
      const timeOpts=[[30,"30 分钟"],[60,"1 小时"],[360,"6 小时"],[1440,"24 小时"],[10080,"7 天"],[43200,"30 天"]].map(([value,t])=>({value,label:"近 "+t}));
      const filters = reactive({ team_only:true,email:'',ip:'',event:'',auth_type:null,minutes:null, q:p.get("q")||"",actor:"",method:null,result:null,range:null, days:"7" });
      const applied = ref({}), selected = ref([]);
      const auditLabel=k=>({urls:"代理地址",region:"地区",exit_ip:"出口 IP",name:"名称",id:"编号",api_endpoints:"API 端点",price_rules:"价格规则",group_id:"用户分组",role:"角色",balance:"余额",email_verified_at:"邮箱验证时间",
        password_changed_at:"密码修改时间",totp_enabled:"二次验证",status:"状态",invite_rewards:"邀请奖励",
        trigger:"触发条件",rate:"返利比例",percent:"分成比例",revision:"版本",owner:"邀请人",action:"操作",notes:"备注",amount:"金额",
        count:"数量",value:"面额",type:"类型",expires_at:"失效时间",policy:"策略",profiles:"团队岗位",
        denied:"限制权限",enabled:"启用状态",note:"说明"})[k] || label(k);
      const policyValue=(field,value)=>field==="default_output_tokens"?(value==null?"系统默认":nf(value)+" Token"):
        value==null?"环境默认":field==="consumption_percent"?value+"%":label(String(value));
      const auditValue=(field,value)=>value==null?"—":field.endsWith("_at")?when(value):
        field==="balance"?window.BitCommerce.money(value):({admin:"管理员",user:"普通用户"})[value]||label(String(value));
      const auditColumns=Object.entries({
        id:"审计编号",at:"时间",email:"操作者邮箱",action:"动作",target:"目标编号",result:"结果",http:"HTTP 状态码",
        duration:"耗时",ip:"客户端 IP",actor:"操作者标识",role:"角色",auth:"认证方式",event:"动作标识",
        method:"请求方法",path:"请求路径",request:"请求 ID",client:"客户端",fields:"提交字段",reason:"操作说明"
      });
      const auditView=r=>{
        // Older rows can contain a standalone action label instead of an HTTP request.
        const raw=r.action||"",request=raw.match(/^([A-Z]+)\s+(\/.*)$/);
        const path=request?.[2]||(raw.startsWith("/")?raw:"");
        const [,scope,id]=path.replace(/^\/(?:api\/)?(?:admin|ops)/,"").split("/");
        const name=({settings:"站点设置",users:"用户管理",staff:"团队成员",orders:"订单核对",codes:r.code_id?"作废凭证":"凭证管理",
          checkout:path.endsWith("/referrals/consumption")?"消费分成设置":path.includes("/referrals")?"邀请返利":"订单履约",desk:"售后案件",plugins:"插件管理",
          "model-status":"模型检测","proxy-pool":id==="direct"?"直连检查":path.endsWith("/quality")?"代理质量检测":path.endsWith("/check")?"测试代理连接":"代理池",
          channels:"渠道管理",models:"模型管理",groups:"用户分组",pricing:"价格配置",requests:"操作复核",
          announcements:"公告",funds:"资金操作",pool:"号池管理",governance:"站点治理"})[scope];
        const target=r.code_id||(/^\d+$/.test(id)?id:null);
        const changes=[
          ...(r.policy||[]).map(v=>[label(v.field),policyValue(v.field,v.before),policyValue(v.field,v.after)]),
          ...(r.account||[]).map(v=>[auditLabel(v.field),auditValue(v.field,v.before),auditValue(v.field,v.after)])
        ];
        if(r.before&&r.after)changes.push(["团队岗位",labels(r.before.profiles),labels(r.after.profiles)],
          ["限制权限",labels(r.before.denied),labels(r.after.denied)]);
        return {
          id:"#"+r.id,at:when(r.at),email:r.actor_email,actor:r.actor,role:r.actor_role==="admin"?"管理员":r.actor_role?"平台成员":"",
          auth:authNames[r.auth_type]||r.auth_type,action:path?name||"管理操作":raw,target:target?"#"+target:"",
          result:r.status>=400?"失败":r.status?"成功":"待记录",http:r.status||"",duration:r.duration_ms!=null?r.duration_ms+" ms":"",
          ip:r.ip,method:request?.[1],path,event:r.event,request:r.request_id,client:r.user_agent,
          fields:r.fields?.length?r.fields.map(auditLabel).join("、"):"",reason:r.reason,changes
        };
      };
      const readFilters = () => {
        const keys = { customers:["q"], staff:["q"], audit:["q","email","event","ip","auth_type","actor","method","result"] }[tab] || [];
        const args = {};
        for (const k of keys) {
          const v = typeof filters[k] === "string" ? filters[k].trim() : filters[k];
          if (v) args[k] = v;
        }
        if (tab === "staff") args.team_only = filters.team_only;
        if(tab==="audit"){
          if(filters.minutes)args.since=Math.floor(Date.now()/1000)-filters.minutes*60;
          if(filters.range)Object.assign(args,{since:Math.floor(filters.range[0]/1000),until:Math.floor(filters.range[1]/1000)+1});
        }
        if (tab === "finance") {
          args.since = since(filters.days);
          args.until = Math.floor(Date.now()/1000)+1;
        }
        return args;
      };
      applied.value = readFilters();
      const url = () => "/ops/"+tab+"?" +
        new URLSearchParams({...applied.value,offset:offset.value});
      const fetch = useFetch(() => {
        selected.value = [];
        if(tab==="proxies")return api("GET",url()).then(async data=>data.can_manage?
          {...data,...await api("GET","/admin/proxy-pool")}:data);
        return api("GET", url());
      }, result => {
        const fields = {
          staff:["id","revision"], customers:["id","group_id","signup_group"],
          requests:["id","actor_id","target_id","reviewer"], finance:["id","user_id"]
        }[tab];
        if (fields) for (const row of result.items) {
          restoreRecordIds(row, fields);
          for (const key of row.keys || []) restoreRecordIds(key, ["id"]);
        }
        if (tab==="requests") restoreRecordIds(result, ["me"]);
        d.value = result;
      });
      Vue.watch(fetch.error, error => {
        if (!error) return;
        d.value = {};
        window.dispatchEvent(new Event("bitapi:me-changed"));
      });
      const search = () => { offset.value = 0; applied.value = readFilters(); fetch.reload(); };
      const page = delta => { offset.value += delta; fetch.reload(); window.scrollTo(0,0); };
      const rows = computed(() => d.value.items || []);
      const metrics = computed(() => {
        const r = d.value.summary;
        if (!r) return [];
        const cells = [["请求",nf(r.requests)],["异常结束",nf(r.failed)],["Token",nf(r.tokens)],
          ["平均耗时",ms(r.avg_ms)],["平均首字",ms(r.frt_ms)]];
        if (d.value.open != null) cells.push(["待处理事件",nf(d.value.open)]);
        if (r.amount != null) cells.push(["实际费用",usd(r.amount)]);
        return cells;
      });
      const link = (tab,params) => "#/ops?"+new URLSearchParams({tab,...params});
      const active = computed(() => d.value.versions?.find(v => v.active));
      const form = reactive({profiles:[],denied:[],note:"",title:"",language:"zh-CN",content:""});
      const templates = computed(() => options({support:"客服",aftercare:"售后经办",examiner:"售后复核",settler:"售后执行",operations:"运营",finance:"财务",treasury:"资金经办",engineer:"运维"}));
      const granted = computed(() => [...new Set(form.profiles.flatMap(x => d.value.templates?.[x] || []))]);
      const denyOpts = computed(() => [...new Set([...granted.value,...form.denied])].map(value => ({value,label:label(value)})));
      const profileText = r => r.role === "admin" ? "管理员" : labels(r.profiles);
      const open = (action,row={},event=null) => {
        const titles = { staff:"设置团队岗位", freeze:"申请冻结账号", restore:"申请恢复账号",
          approve:"通过并执行", reject:"驳回申请",
          terms:"发布协议新版本", withdraw:"停用当前协议", export:"导出代理绑定清单" };
        Object.assign(form, {profiles:[...(row.profiles || [])],denied:[...(row.denied || [])],note:"",
          title:row.title || "",language:row.language || "zh-CN",content:row.content || ""});
        const fromTemplate = action === "terms" && row === d.value.template;
        dialog.value = {action,title:fromTemplate ? "从模板创建协议" : titles[action],row,event,fromTemplate};
        failed.value = "";
      };
      const needsNote = computed(() => ["staff","freeze","restore","approve","reject"].includes(dialog.value?.action));
      const disabled = computed(() => (needsNote.value && !form.note.trim()) ||
        (dialog.value?.action === "terms" && !(form.title.trim() && form.language.trim() && form.content.trim())));
      const preview = computed(() => rows.value.filter(r => (dialog.value?.row?.ids||selected.value).includes(r.id)));
      const download = async () => {
        const data = await api("POST","/ops/proxies/export",{ids:preview.value.map(r => r.id),version:d.value.version});
        const file = URL.createObjectURL(new Blob(["\uFEFF",data.csv],{type:"text/csv;charset=utf-8"}));
        const a = document.createElement("a"); a.href = file; a.download = "proxy-references.csv"; a.click();
        setTimeout(() => URL.revokeObjectURL(file),1000);
      };
      const submit = async () => {
        if (busy.value || disabled.value || !dialog.value) return;
        const {action:a,row:r,event} = dialog.value, note = form.note.trim();
        busy.value = true; failed.value = "";
        try {
          if (a === "staff") await api("PUT","/ops/staff/"+r.id, {profiles:form.profiles,
            denied:form.profiles.length ? form.denied : [],revision:r.revision,reason:note});
          else if (["freeze","restore"].includes(a)) await api("POST","/ops/requests",
            {target_id:r.id,version:r.version,action:a,note});
          else if (["approve","reject"].includes(a)) await api("POST","/ops/requests/"+r.id+"/decision",{approve:a==="approve",note});
          else if (["terms","withdraw"].includes(a)) await api("POST","/ops/terms",{previous:active.value?.id || 0,
            active:a==="terms",title:form.title,language:form.language,content:form.content});
          else if (a === "export") await download();
          dialog.value = null;
          msg.success("操作成功");
          await fetch.reload();
        } catch(e) { failed.value = e.message; window.dispatchEvent(new Event("bitapi:me-changed")); }
        finally { busy.value = false; }
      };
      const clearAudit=()=>{Object.assign(filters,{email:"",ip:"",event:"",auth_type:null,minutes:null,actor:"",q:"",method:null,result:null,range:null});search();};
      const auditRows=computed(()=>rows.value.map(auditView));
      const filterActor=actor=>{audit.value=null;filters.actor=actor;search();};
      return {audit,auditColumns,auditRows,filterActor,authOpts:options(authNames),timeOpts,clearAudit,
        orderMoney:window.BitCommerce.money,payAmount:window.BitPortalAdmin.payAmount,
        payChannel:r=>r.provider==="sandbox_bank"?"模拟对公来款":window.BitCommerce.channels[r.provider]||r.provider||"—",
        results:options({success:"请求成功",failed:"请求失败",pending:"未记录结果"}),
        methods:options({POST:"POST",PATCH:"PATCH",PUT:"PUT",DELETE:"DELETE"}),
        source:p.get('source'),d,rows,can,filters,selected,offset,busy,dialog,failed,metrics,active,form,templates,granted,denyOpts,profileText,
        needsNote,disabled,preview,nf,usd,label,labels,when,ms,tone,link,copy,rangeOptions,open,submit,search,page,...fetch,
        };
    },
    template: listStart + `
<div class="ops-stack">

  <MetricSection v-if="metrics.length" label="统计" :items="metrics.map(([label,value])=>({
    label,value,icon:({'请求':'pulse','异常结束':'alert','Token':'layers','平均耗时':'clock','平均首字':'bolt','待处理事件':'doc','实际费用':'coins'})[label]
  }))"/>
  <section class="console-panel ops-panel">
    <ProxyPool v-if="tab==='proxies'&&d.can_manage" :items="rows" :selected="selected" @select="ids=>selected=ids"
      @refresh="search" @export="ids=>open('export',{ids})"/>
    <form v-if="tab!=='proxies'||!d.can_manage" :class="{'maas-audit-filter':tab==='audit'}" class="ops-line ops-filter" @submit.prevent="search">
      <n-radio-group v-if="tab==='staff'" :value="filters.team_only" @update:value="v=>{filters.team_only=v;filters.q='';search()}">
        <n-radio-button :value="true">团队名册</n-radio-button>
        <n-radio-button :value="false">从全部账号添加</n-radio-button>
      </n-radio-group>
      <template v-if="tab==='audit'">
        <n-input v-model:value="filters.q" clearable placeholder="动作、路径、请求或审计编号"/>
        <n-input v-model:value="filters.email" clearable placeholder="操作者邮箱"/>
        <n-input v-model:value="filters.event" clearable placeholder="动作标识"/>
        <n-input v-model:value="filters.ip" clearable placeholder="客户端 IP"/>
        <n-select v-model:value="filters.method" :options="methods" clearable placeholder="请求方法"/>
        <n-select v-model:value="filters.auth_type" :options="authOpts" clearable placeholder="认证方式"/>
        <n-select v-model:value="filters.result" :options="results" clearable placeholder="全部结果"/>
        <n-select v-model:value="filters.minutes" :options="timeOpts" clearable placeholder="快捷时间" @update:value="()=>filters.range=null"/>
        <n-date-picker v-model:value="filters.range" type="datetimerange" clearable start-placeholder="开始时间" end-placeholder="结束时间" @update:value="()=>filters.minutes=null"/>
        <n-input v-if="filters.actor" v-model:value="filters.actor" clearable placeholder="操作者标识"/>
      </template>
      <template v-if="['staff','customers'].includes(tab)">
        <LookupInput v-model:value="filters.q" placeholder="邮箱、昵称或用户编号" @search="search"/>
      </template>
      <n-select v-if="tab==='finance'" :value="filters.days" :options="rangeOptions" @update:value="v=>{filters.days=v;search()}"/>
      <template v-if="tab==='terms'">
        <n-button type="primary" @click="open('terms',active)">发布新版本</n-button>
        <n-button v-if="d.template" @click="open('terms',d.template)">{{ d.template.title }}模板</n-button>
        <n-button v-if="active" @click="open('withdraw',active)">停用当前协议</n-button>
      </template>
      <template v-if="tab==='proxies'">
        <n-checkbox :checked="!!rows.length && selected.length===rows.length" :indeterminate="!!selected.length && selected.length<rows.length"
          @update:checked="v => selected = v ? rows.map(r => r.id) : []">全选</n-checkbox>
        <n-button :disabled="!selected.length" @click="open('export')">预览导出（{{ selected.length }}）</n-button>
      </template>
      <n-button attr-type="submit" :loading="loading" :type="tab==='audit'?'primary':'default'">{{tab==='audit'?'查询':'刷新'}}</n-button>
      <n-button v-if="tab==='audit'" @click="clearAudit">重置</n-button>
    </form>
    <template v-if="tab==='staff'">
      <p class="console-section-note">{{filters.team_only?'已加入平台团队':'全部账号'}} · {{d.total}} 人。用户创建的团队由各自的负责人管理。</p>
      <div class="ops-row" v-for="r in rows" :key="r.id">
        <div><b>{{ r.email }}</b><p>#{{ r.id }} · {{ label(r.status) }}</p></div>
        <div><strong>{{ r.role!=='admin' && !r.profiles.length ? '未加入' : profileText(r) }}</strong><p v-if="r.role!=='admin' && r.profiles.length">允许 {{ labels(r.capabilities) }}</p>
          <p v-if="r.denied.length" class="catalog-danger">拒绝 {{ labels(r.denied) }}</p></div>
        <n-button v-if="r.role!=='admin'" size="small" :disabled="!r.profiles.length && r.status!=='active'" @click="open('staff',r)">{{r.profiles.length?'调整岗位':'添加成员'}}</n-button>
        <span v-else class="catalog-meta">原有管理员权限</span>
      </div>
    </template>
    <template v-if="tab==='customers'">
      <details class="ops-detail" v-for="r in rows" :key="r.id">
        <summary><div class="ops-row">
          <div><strong>#{{ r.id }} · {{ r.email }}</strong><p>{{ label(r.status) }}</p></div>
          <div>当前分组 #{{ r.group_id || '—' }}<p>开户分组 {{ r.signup_group || '未记录' }}</p></div>
          <b>{{ r.keys.length }} 把密钥</b>
        </div></summary>
        <p v-if="r.signup_limits" class="catalog-meta">开户时并发 {{ r.signup_limits.concurrency_limit || '不限' }} · 日 / 周 / 月上限
          {{ r.signup_limits.daily_limit || '不限' }} / {{ r.signup_limits.weekly_limit || '不限' }} / {{ r.signup_limits.monthly_limit || '不限' }}
          {{ r.signup_limits.limit_unit==='tokens'?'Token':'次' }}</p>
        <p class="catalog-meta">个人密钥由用户自行创建，按所选分组计费，并受密钥额度、模型和 IP 范围约束。</p>
        <div v-for="key in r.keys" :key="key.id" class="ops-row">
          <div><strong>密钥 #{{ key.id }}</strong><p>{{ key.has_quota?'已设额度':'无单独额度' }} · {{ key.restrict_ips?'限定 IP':'不限 IP' }} · {{ key.restrict_models?'限定模型':'沿用分组' }}</p></div><span>{{ label(key.status) }}</span>
          <span>{{ key.expires_at ? when(key.expires_at)+' 到期' : '长期有效' }}</span>
        </div>
        <div class="ops-line">
          <template v-if="can('requests') && r.eligible">
            <n-button size="small" @click="open(r.status==='active'?'freeze':'restore',r)">{{ r.status==='active' ? '申请冻结' : '申请恢复' }}</n-button>
          </template>
        </div>
      </details>
    </template>
    <template v-if="tab==='requests'">
      <div v-for="r in rows" :key="r.id" class="ops-row">
        <div><strong>#{{ r.id }} · {{ label(r.action) }}</strong><p>申请人 #{{ r.actor_id }} → 用户 #{{ r.target_id }} · {{ when(r.created_at) }}</p>
          <span>{{ r.note }}</span></div>
        <div><n-tag :type="tone(r.state)" :bordered="false">{{ label(r.state) }}</n-tag>
          <p v-if="r.reviewer">复核人 #{{ r.reviewer }} · {{ when(r.reviewed_at) }} · {{ r.result_note }}</p></div>
        <div v-if="r.state==='pending' && d.review && r.actor_id!==d.me" class="ops-line">
          <n-button size="small" @click="open('reject',r)">驳回</n-button>
          <n-button v-if="r.action!=='issue_key'" size="small" type="primary" @click="open('approve',r)">复核</n-button>
        </div>
        <span v-else-if="r.state==='pending'" class="catalog-meta">等待其他管理员复核</span>
      </div>
    </template>

    <template v-if="tab==='finance'">
      <details v-if="can('amounts')" class="ops-detail" :open="!!source"><summary>按订单号核对收款、异常和客户订阅（全部时间）</summary>
        <trade readonly/></details>
      <div v-if="d.completed" class="ops-inset">所选时段内完成 {{ nf(d.completed.count) }} 单 · 订单总额（含余额支付） {{ usd(d.completed.usd) }} · 有凭据实收 {{ d.completed.received_cny??"—" }} 元<span v-if="d.completed.received_mao!=null"> · {{ d.completed.received_mao }} 毛</span></div>
      <p class="catalog-meta">汇总按完成时间计算，以下明细按创建时间筛选。</p>
      <div class="ops-row" v-for="r in rows" :key="r.id">
        <div><b>{{r.kind==='purchase'?'订阅':r.kind==='upgrade'?'升级':'充值'}}订单 #{{ r.id }}</b><p>{{r.user_id<0?'历史主体 #'+(-r.user_id):'用户 #'+ r.user_id}} · {{ when(r.created_at) }}</p>
          <p>商户订单号 {{r.out_trade_no}}</p><p v-if="r.payment_trade_no">渠道交易号 {{r.payment_trade_no}}</p></div>
        <div>{{payChannel(r)}} · {{orderMoney(r.amount)}}<p>应付 {{payAmount(r)}} · 实付 {{payAmount(r,true)}}</p>
          <p v-if="r.paid_at">收款 {{when(r.paid_at)}}</p>
          <p v-if="r.completed_at">完成 {{when(r.completed_at)}}</p>
          <p v-else-if="r.expires_at">支付截止 {{when(r.expires_at)}}</p></div>
        <n-tag :type="tone(r.status)" :bordered="false">{{r.status==='pending'?'待支付':label(r.status)}}</n-tag>
      </div>
    </template>
    <template v-if="tab==='proxies'&&!d.can_manage">
      <p class="catalog-meta">停用会影响下列绑定账号。仅展示编号，调整绑定请由管理员在号池处理。</p>
      <n-checkbox-group v-model:value="selected">
        <div class="ops-row" v-for="r in rows" :key="r.id">
          <n-checkbox :value="r.id">代理 #{{ r.id }}</n-checkbox>
          <div><b>{{ r.enabled ? '启用' : '停用' }} · {{ r.references.length }} 个绑定账号</b>
            <p v-for="a in r.references" :key="a.id">{{ a.channel }} · #{{ a.id }} · {{ label(a.status) }}</p></div>
        </div>
      </n-checkbox-group>
    </template>
    <template v-if="tab==='terms'">` + termsView + `</template>
    <template v-if="tab==='audit'">
      <div class="maas-record-meta"><b>共 {{nf(d.total||0)}} 条</b><span>成功 {{nf(d.success||0)}}</span><span>失败 {{nf(d.failed||0)}}</span><span v-if="d.pending">待记录 {{d.pending}}</span></div>
      <div class="maas-table audit-table" role="region" aria-label="操作审计记录" tabindex="0">
        <table><thead><tr>
          <th v-for="[key,title] in auditColumns" :key="key" scope="col">{{title}}</th>
          <th scope="col">详情</th>
        </tr></thead><tbody><tr v-for="r in auditRows" :key="r.id">
          <td v-for="[key] in auditColumns" :key="key">
            <n-tag v-if="key==='result'" size="small" :bordered="false" :type="r.http>=400?'error':r.http?'success':'default'">{{r.result}}</n-tag>
            <button v-else-if="r.actor&&(key==='email'&&r.email||key==='actor'&&!r.email)" type="button" class="admin-identity" :title="'仅看该操作人 '+r[key]" @click="filterActor(r.actor)">{{r[key]}}</button>
            <span v-else :title="r[key]||null">{{r[key]||'—'}}</span>
          </td>
          <td><n-button text type="primary" :aria-label="'查看审计 '+r.id+' 详情'" @click="audit=r">详情</n-button></td>
        </tr></tbody></table>
      </div>
      <n-drawer class="audit-drawer" :show="!!audit" width="min(560px,100vw)" placement="right" @update:show="v=>{if(!v)audit=null}">
        <n-drawer-content v-if="audit" title="操作详情" closable>
          <table class="audit-fields" aria-label="操作信息">
            <tbody><tr v-for="[key,title] in auditColumns" :key="key">
              <th scope="row">{{title}}</th>
              <td>{{audit[key]||'—'}}
                <n-button v-if="key==='actor'&&audit.actor" text type="primary" @click="filterActor(audit.actor)">仅看该操作人</n-button>
              </td>
            </tr></tbody>
          </table>
          <table v-if="audit.changes.length" class="audit-changes" aria-label="操作前后差异">
            <thead><tr><th scope="col">变更字段</th><th scope="col">变更前</th><th scope="col">变更后</th></tr></thead>
            <tbody><tr v-for="[field,before,after] in audit.changes" :key="field">
              <th scope="row">{{field}}</th><td>{{before}}</td><td>{{after}}</td>
            </tr></tbody>
          </table>
          <p v-else class="console-section-note">未记录可展示的前后差异</p>
        </n-drawer-content>
      </n-drawer>
    </template>
    <n-empty v-if="tab!=='terms' && !(tab==='proxies'&&d.can_manage) && !rows.length" style="padding:44px 0" description="暂无匹配的记录"/>
    <div v-if="d.total!=null" class="ops-line ops-footer">
      <span>共 {{ nf(d.total) }} 条 · 第 {{ Math.floor(offset/30)+1 }} 页</span>
      <n-button size="small" :disabled="offset===0" @click="page(-30)">上一页</n-button>
      <n-button size="small" :disabled="offset+30>=d.total" @click="page(30)">下一页</n-button>
    </div>
  </section>
</div>
<n-modal :show="!!dialog" preset="card" :title="dialog?.title" style="width:min(550px,calc(100vw - 26px))"
  :mask-closable="!busy" :closable="!busy" :close-on-esc="!busy" @update:show="v=>{if(!v)dialog=null}">
  <div v-if="dialog" class="ops-stack">
    <div v-if="dialog.row.email"><strong>#{{ dialog.row.id }} · {{ dialog.row.email }}</strong></div>
    <template v-if="dialog.action==='staff'">
      <label>团队岗位<n-select v-model:value="form.profiles" multiple clearable :options="templates" placeholder="撤销全部岗位"/></label>
      <label>明确拒绝<n-select v-model:value="form.denied" multiple clearable :options="denyOpts" placeholder="从岗位权限中排除"/></label>
      <div v-if="form.profiles.length" class="ops-inset">生效权限 · {{ labels(granted.filter(k=>!form.denied.includes(k))) }}</div>
      <n-alert v-else type="warning">未分配岗位，保存后该账号没有平台团队权限。</n-alert>
    </template>
    <n-alert v-if="['freeze','restore'].includes(dialog.action)" type="info">
      {{ dialog.action==='freeze' ? '冻结后该账号的会话与密钥都将停止访问。' : '恢复后用户可重新登录。' }}须经另一名管理员复核。
    </n-alert>
    <div v-if="['approve','reject'].includes(dialog.action)" class="ops-inset">
      申请 #{{ dialog.row.id }} · 为用户 #{{ dialog.row.target_id }} {{ label(dialog.row.action) }}<p>{{ dialog.row.note }}</p>
    </div>
    <template v-if="dialog.action==='terms'">
      <n-alert v-if="dialog.fromTemplate" type="info">模板尚未发布。请核对正文中的平台名称、联系邮箱和生效日期。</n-alert>
      <div v-if="dialog.preview" class="ops-terms">
        <strong>{{ form.title }}</strong> · {{ form.language }}
        <p tabindex="0" aria-label="协议正文预览" style="max-height:42vh;overflow:auto">{{ form.content }}</p>
      </div>
      <template v-else>
        <label>标题<n-input v-model:value="form.title" :maxlength="100"/></label>
        <label>文种<n-input v-model:value="form.language" :maxlength="16"/></label>
        <label>协议正文<n-input v-model:value="form.content" type="textarea" :rows="9" :maxlength="30000" show-count/></label>
      </template>
      <div class="console-section-note">确认发布后立即生效<span v-if="active">，替换当前第 {{ active.id }} 版</span>。新用户通过邮箱注册时需明确同意本版协议。</div>
    </template>
    <p v-if="dialog.action==='withdraw'">停用第 {{ dialog.row.id }} 版后，新用户注册不再要求同意协议，历史版本仍可查阅。</p>
    <div v-if="dialog.action==='export'">将导出 {{ preview.length }} 个代理的脱敏引用，不包含地址和凭据。
      <p v-for="r in preview" :key="r.id">代理 #{{ r.id }} · 影响 {{ r.references.length }} 个账号</p></div>
    <label v-if="needsNote">{{ dialog.action==='resolve'?'用户侧复核结果':'原因或说明' }}
      <n-input v-model:value="form.note" type="textarea" :maxlength="240" show-count placeholder="请勿填写密码、密钥或其他凭据"/></label>
    <n-alert v-if="failed" type="error">{{ failed }}</n-alert>
    <n-space justify="end">
      <n-button v-if="dialog.action==='terms'" :disabled="busy" @click="dialog.preview=!dialog.preview">{{ dialog.preview?'继续编辑':'预览' }}</n-button>
      <n-button :disabled="busy" @click="dialog=null">取消</n-button>
      <n-button type="primary" :loading="busy" :disabled="disabled" @click="submit">
        {{ dialog.action==='approve'?'通过并执行':dialog.action==='export'?'下载 CSV':dialog.action==='terms'?'确认发布':'确认' }}</n-button>
    </n-space>
  </div>
</n-modal></Load>`
  };
  window.BitOps = { Ops, nav: window.BitPortal.OPS_NAV };
})();
