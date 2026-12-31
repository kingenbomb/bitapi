/* 控制台用户侧页面:概览 / 密钥 / 调用日志 / 充值 / 兑换 / 邀请 / 个人资料。
   数据全部来自 /api/*。 */
(function () {
  "use strict";
  const { h, ref, reactive, computed, onMounted, onUnmounted, watch } = Vue;
  const P = window.BitPortal;
  const Ext = window.BitPortalExtension || {};
  const { api, msg, dlg, copy, nf, usd, kf, fmt, MONO, SUBSTY, absTime, dayTime,
    relTime, st, POLICY, MODE, tag, money, reasonOf, ic, Ic, C, wrapTip,
    subline, stack, box, Pills, StatCard,
    prov, provIcon, Avatar, shrinkAvatar,
    tpsOf, normUsage, usageColumns, END_TEXT, EXPIRY_PRESETS,
    CCSWITCH_APPS, ccServerAddress, buildCCSwitchURL, ccLoadModels, go,
    BASE, token, qs, download } = P;

  const dash = (v) => (v == null ? "—" : v);
  const routeParams = () => new URLSearchParams(location.hash.split("?")[1] || "");
  const tryModel = (model, keyId) => "#/playground" + qs({ model, api_key_id: keyId }, { keepAll:true });
  const { usageLink } = P.UI;
  const guideLink = (model) => "/" + qs({ model }, { keepAll:true }) + "#hookup";
  const pxCell = (v) => (v == null ? "—" : P.usageAmount(v));
  const costLabel = value => "$" + fmt(value);

  const MONO_ATTR = { style: MONO };

  const { Load, useFetch, when, listStart } = P;
  const { PIcon } = P.UI.components;

  const ModelShare = {
    props: ["rows"],
    components: { Ic, PIcon },
    setup(props) {
      const metric = ref("reqs"), details = ref(false);
      const total = computed(() => props.rows.reduce((sum, row) => sum + row[metric.value], 0));
      const ranked = computed(() => props.rows.map(row => {
        const pct = total.value ? row[metric.value] * 100 / total.value : null;
        const share = pct == null ? "—" : pct > 0 && pct < 0.05 ? "<0.1%" : pct.toFixed(1) + "%";
        return { ...row, model: row.model || "未记录模型", share };
      }).sort((a, b) => b[metric.value] - a[metric.value]));
      const columns = computed(() => [
        { title: "模型", key: "model", render: r => h("span", { style: { overflowWrap: "anywhere" } }, r.model) },
        { title: "请求数", key: "reqs", align: "right", width: 100, render: r => nf(r.reqs) },
        { title: "Token", key: "tokens", align: "right", width: 132, render: r => nf(r.tokens) },
        { title: metric.value === "reqs" ? "请求占比" : "Token 占比", key: "share", align: "right", width: 112 },
      ]);
      return { metric, details, total, ranked, columns, kf, nf };
    },
    template:`
<section class="dash-panel dash-mix">
  <header class="dash-head"><h2>今日模型分布</h2>
    <RubberSegment class="dash-segments" label="模型占比指标" v-model:value="metric" :options="{reqs:'请求数',tokens:'Token'}"/>
  </header>
  <table v-if="rows.length" class="dash-distribution" aria-label="今日模型分布">
    <thead>
      <tr>
        <th scope="col">模型</th>
        <th scope="col" :aria-sort="metric==='reqs'?'descending':null">请求数</th>
        <th scope="col" :aria-sort="metric==='tokens'?'descending':null" title="输入与输出合计，不含缓存">Token</th>
        <th scope="col" :title="metric==='reqs'?'请求占比':'Token 占比'">占比</th>
      </tr>
    </thead>
    <tbody>
      <tr v-for="(row,i) in ranked.slice(0, 5)" :key="i">
        <td>
          <button type="button" aria-haspopup="dialog" @click="details=true" :title="row.model">
            <PIcon :model="row.model" :size="18"/>
            <span class="dash-share-name">{{row.model}}</span>
          </button>
        </td>
        <td :title="nf(row.reqs)">{{kf(row.reqs)}}</td>
        <td :title="nf(row.tokens)">{{kf(row.tokens)}}</td>
        <td>{{row.share}}</td>
      </tr>
    </tbody>
  </table>
  <div v-else class="dash-blank dash-muted">
    <Ic name="cube" :size="24"/>
    <strong>今日暂无模型调用记录</strong>
    <a v-if="$site.features.plaza!==false" class="dash-link" href="#/plaza">浏览模型广场<Ic name="chevronRight" :size="16"/></a>
  </div>
  <footer v-if="rows.length" class="dash-share-foot">
    <span :title="metric==='tokens'?'输入与输出合计，不含缓存':'请求总数'">
      {{metric==='tokens'?'总 Token':'总请求'}} <b :title="nf(total)">{{kf(total)}}</b>
    </span>
    <button type="button" class="dash-link dash-share-all" aria-haspopup="dialog" @click="details=true">查看全部 {{rows.length}} 个模型<Ic name="chevronRight" :size="16"/></button>
  </footer>
  <n-modal v-model:show="details" preset="card" title="今日模型分布" style="width:min(740px,94vw)">
    <p class="dash-muted">按{{metric==='reqs'?'请求数':'Token 数'}}降序排列。Token 仅含输入与输出，不含缓存。</p>
    <n-data-table :columns="columns" :data="ranked" :bordered="false" size="small" :scroll-x="580" :pagination="{pageSize:8}"/>
  </n-modal>
</section>`
  };


  const Dashboard = {
    components: { Load, PIcon, Ic, ModelShare, ModelCachePanel: P.ModelCachePanel, OverviewMetrics: P.OverviewMetrics },
    setup() {
      const o = ref({});
      const byModel = ref([]);
      const trendPanel = ref(null), updated = ref('');
      const recent = ref([]), recentLimit = 5;
      const s = useFetch(() => Promise.all([
        api("GET", "/overview"), api("GET", "/usage?range=day&limit=" + recentLimit),
      ]), ([overview, usage]) => {
        P.UI.checkUsagePage(usage, false, recentLimit, 0);
        o.value = overview;
        updated.value = new Date().toLocaleTimeString('zh-CN',{timeZone:'Asia/Shanghai',hour12:false});
        byModel.value = usage.summary.by_model;
        recent.value = usage.recent.map(row => normUsage(row));
      });
      const today = computed(() => o.value.today || {});
      const total = computed(() => o.value.total || {});
      const perf = computed(() => o.value.perf || {});
      const keys = computed(() => o.value.keys || { total: 0, active: 0 });
      const checkin = computed(() => o.value.checkin || { range: {} });
      const checkingIn = ref(false);
      const doCheckin = () => {
        if (checkingIn.value || checkin.value.checked_in) return;
        checkingIn.value = true;
        api("POST", "/checkin").then((r) => {
          msg.success(r.claimed
            ? "签到成功，获得 $" + fmt(r.reward, 4)
            : "今天已经签到过了，已领取 $" + fmt(r.reward, 4));
          window.dispatchEvent(new CustomEvent("bitapi:balance-changed"));
          return s.reload();
        }).catch((e) => msg.error(e.message))
          .then(() => { checkingIn.value = false; });
      };
      const tokOf = (x) => (x.input_tokens || 0) + (x.output_tokens || 0) +
        (x.cache_tokens || 0);

      const rate = n => n < 10 ? fmt(n, 2) : nf(Math.round(n));
      const metrics = computed(() => {
        const t = today.value, all = total.value, speed = perf.value, wallet = o.value;
        const balance = P.balancePage();
        const detail = row => "输入 " + nf(row.input_tokens) + " · 输出 " + nf(row.output_tokens) + " · " + P.cacheSummary(row).note;
        return [
          { label:"可用余额", icon:"wallet", value:"$" + fmt(wallet.available), tone:wallet.available < 0 ? "danger" : "funds",
            href:balance && "#/"+balance, sub:"账面余额 $" + fmt(wallet.balance), hint:"可用余额已扣除预占金额。累计支出 " + P.usageAmount(wallet.total_spent) },
          { label:"API 密钥", icon:"key", value:nf(keys.value.total), href:"#/keys", animate:true, sub:nf(keys.value.active) + " 把可用" },
          { label:"今日请求", icon:"pulse", value:nf(t.requests), animate:true, sub:"累计 " + nf(all.requests) + " 次", href:"#/usage" },
          { label:"今日计量费用", icon:"dollar", value:costLabel(t.actual_cost), title:P.usageAmount(t.actual_cost),
            sub:"累计 " + costLabel(all.actual_cost), href:"#/usage", tone:"money",
            hint:"今日原价 " + P.usageAmount(t.cost) + "，累计原价 " + P.usageAmount(all.cost) + "。计量包含免费及套餐内用量，实际扣款见调用日志。" },
          { label:"今日 Token", icon:"layers", tone:"token", value:kf(tokOf(t)), title:nf(tokOf(t)), animate:true,
            sub:"输入 " + kf(t.input_tokens) + " · 输出 " + kf(t.output_tokens), hint:detail(t) },
          { label:"累计 Token", icon:"database", tone:"token", value:kf(tokOf(all)), title:nf(tokOf(all)), animate:true,
            sub:"累计缓存率 " + P.cacheSummary(all).rate, hint:detail(all) + "。缓存率按可计缓存读写占总输入的比例计算。" },
          { label:"平均吞吐", icon:"bolt", value:rate(speed.rpm || 0), unit:"RPM", sub:rate(speed.tpm || 0) + " TPM",
            hint:"按首末调用的时间跨度平摊，最短按一分钟计算。TPM 仅统计输入和输出。" },
          { label:"平均耗时", icon:"clock", value:speed.samples ? fmt(speed.avg_ms/1000,2) : "—",
            unit:speed.samples ? "s" : "", sub:speed.samples ? nf(speed.samples) + " 次有效记录" : "暂无耗时样本" },
        ];
      });
      return Object.assign({ policyName: computed(() => POLICY[o.value.policy] || o.value.policy),
        metrics, updated, trendPanel, refreshAll:()=>{s.reload(); trendPanel.value?.load();},
        recent, absTime, END_TEXT, byModel, o, last: computed(() => o.value.latest_call_detail),
        usageLink, usageAmount: P.usageAmount, checkin, checkingIn, doCheckin, fmt }, s);
    },
    template: `
<Load :loading="loading" :error="error" :on-retry="reload">
<div class="console-page-stack workspace-dash">
  <header class="dash-heading">
    <div><h1>工作台概览</h1><p>{{o.group?'参考分组 · '+o.group:'暂无可用分组'}}<template v-if="policyName"> · {{policyName}}</template>　北京时间 {{updated}} 更新</p></div>
    <div class="dash-actions">
      <a v-if="$site.features.purchases===false && o.has_subscriptions" href="#/subscriptions?history=1" class="dash-link">我的订阅</a>
      <a v-if="$site.features.invoices===false && o.has_invoices" href="#/invoice?history=1" class="dash-link">历史发票</a>
      <a href="#/keys" class="dash-link">管理 API 密钥</a>
      <n-tooltip v-if="$site.features.checkin!==false">
        <template #trigger><span tabindex="0">
          <n-button :loading="checkingIn" :disabled="!!checkin.checked_in" @click="doCheckin">
            <template #icon><Ic name="calendar" :size="16"/></template>{{checkin.checked_in ? '已签到' : '立即签到'}}
          </n-button>
        </span></template>
        <template v-if="checkin.checked_in">今日已领取 {{'$'+fmt(checkin.reward,4)}}，明天再来。</template>
        <template v-else>今日随机奖励 {{'$'+fmt(checkin.range?.min,4)}} ～ {{'$'+fmt(checkin.range?.max,4)}}</template>
      </n-tooltip>
      <n-button aria-label="刷新概览" :loading="loading" @click="refreshAll"><template #icon><Ic name="refresh" :size="16"/></template>刷新</n-button>
    </div>
  </header>

  <OverviewMetrics :items="metrics" label="账户与今日用量"/>
  <ModelCachePanel ref="trendPanel" dashboard :meter-missing="o.meter_missing" :meter-pending="o.meter_pending"/>
  <div class="dash-split">
    <section class="dash-panel dash-log">
      <header class="dash-head"><h2>最近调用</h2><a class="dash-link" href="#/usage">查看全部<Ic name="chevronRight" :size="16"/></a></header>
      <div v-if="recent.length" class="dash-calls">
        <div class="dash-row"><span>模型</span><span>调用时间</span><span>状态</span><span>耗时</span><span>计量费用</span></div>
        <a v-for="r in recent" :key="r.id" :href="usageLink(r.rid)" class="dash-row" :title="r.rid || '查看调用日志'">
          <span><PIcon :model="r.model" :size="18"/><b :title="r.model">{{r.model}}</b></span>
          <span :title="absTime(r.t)">{{absTime(r.t).slice(11)}}</span>
          <span><em :class="{'has-issue':!r.ok}" :title="r.failure || END_TEXT[r.end]">{{r.ok?'成功':'异常'}}</em></span>
          <span>{{r.ms==null?'—':fmt(r.ms/1000,2)+'s'}}</span>
          <span>{{usageAmount(r.cost)}}</span>
        </a>
      </div>
      <div v-else-if="last" class="dash-blank">
        <strong>今天还没有调用</strong>
        <a class="dash-link" :href="usageLink(last.request_id)">最近一次 · {{last.model || '未记录模型'}} · {{last.actual_cost==null?'费用未记录':usageAmount(last.actual_cost)}} · {{last.end_reason && last.end_reason!=='done'?'检查异常':'查看明细'}}</a>
      </div>
      <div v-else class="dash-blank">
        <strong>发起第一次调用后，在这里查看用量和费用</strong>
        <a v-if="$site.features.playground!==false" class="dash-link" href="#/playground">免建密钥试调<Ic name="arrowRight" :size="16"/></a>
        <a v-if="$site.features.home!==false && $site.features.public_models!==false" class="dash-link" href="/#hookup">选模型并复制接入代码</a>
      </div>
    </section>
    <ModelShare :rows="byModel"/>
  </div>
</div>
</Load>`,
  };
  /* 密钥列的空态一律渲染「意思」而不是留白:留白会被读成「不允许」或
     「数据缺失」,而额度/模型/IP/过期这几列的空态各有确切含义。 */
  const muted = (txt) => h(naive.NText, { depth: 3,
    style: { fontSize: "12px" } }, () => txt);
  const monoTag = (txt, w) => h(naive.NTag, { size: "tiny", round: true,
    bordered: false }, () => h("span", { style: Object.assign(
      { fontSize: "10.5px", display: "inline-block", maxWidth: w,
        overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap",
        verticalAlign: "bottom" }, MONO) }, txt));
  /* 多项只报条数 + 悬浮看全部:白名单可以有十几条,逐个铺开会把列宽顶爆,
     两个 tag 加 +N 也已经溢出到下一列。列宽稳定比一眼看清更重要。 */
  const tagList = (items, empty, w, tip) => {
    if (!items || !items.length)
      return tip ? wrapTip(muted(empty), tip, "top") : muted(empty);
    const rows = items.map((x) => h("div", { style: MONO }, x));
    if (items.length === 1) return wrapTip(monoTag(items[0], w), rows, "top");
    return wrapTip(h("span", { class: "dtl", style: { fontSize: "12px" } },
      items.length + " 项"), rows, "top");
  };
  /* 额度是「本密钥消费上限」而非独立钱包:0 表示不限,此时只报已用。 */
  const quotaCell = (r) => {
    const q = r.quota || 0;
    const used = r.used_quota || 0;
    if (!q) return stack(muted("无限"), "已用 $" + fmt(used));
    const pct = Math.min(100, Math.round((used / q) * 100));
    const left = Math.max(0, q - used);
    return h("div", { style: { minWidth: 0 } }, [
      h("div", { style: Object.assign({ fontSize: "12.5px", fontWeight: 600,
        color: left <= 0 ? "var(--console-negative)" : undefined }, MONO) },
        "$" + fmt(left) + " / $" + fmt(q)),
      h(naive.NProgress, { type: "line", percentage: pct, height: 4,
        showIndicator: false, borderRadius: 99, style: { marginTop: "3px" },
        status: pct >= 100 ? "error" : pct >= 80 ? "warning" : "success" }),
    ]);
  };

  /* 抽屉里的分节标题:柔和色底图标块 + 标题 + 一行说明,右侧可挂折叠箭头。
     和顶部 StatCard 同一套视觉语言,不另造一种。 */
  const sectionHead = (icon, title, sub, color, extra) => h("div", {
    style: { display: "flex", alignItems: "center", gap: "11px" } }, [
    h("span", { style: { display: "grid", placeItems: "center", width: "34px",
      height: "34px", borderRadius: "10px", flex: "0 0 auto",
      background: color + "1e" } }, ic(icon, 17, color, 1.8)),
    h("div", { class:"heading-line", style:{flex:1} }, [h("strong", title),
      sub ? h(P.UI.components.InfoTip, { label:title+"说明", text:sub }) : null,
    ]),
    extra || null,
  ]);
  const SectionHead = { props: ["icon", "title", "sub", "color"],
    render() { return sectionHead(this.icon, this.title, this.sub, this.color,
      this.$slots.extra ? this.$slots.extra() : null); } };

  const Keys = {
    components: { Load, SectionHead, Ic, StatCard },
    props:{teamId:Number,teamName:String},
    setup(props) {
      const endpoint=computed(()=>ccServerAddress()+"/");
      const endpointChoice=computed({get:ccServerAddress,set:value=>{P.selectedEndpoint.value=value;}});
      const addresses = computed(() => [
        { label:"API 端点", url:endpoint.value, config:"ANTHROPIC_BASE_URL="+endpointChoice.value,
          primary:!P.endpointOptions.value.length || endpointChoice.value===P.endpointOptions.value[0].value },
        { label:"OpenAI 兼容", url:endpoint.value+"v1", config:"OPENAI_BASE_URL="+endpoint.value+"v1" },
      ]);
      const endpointLabel = ({label, value}) => h("span", {class:"key-endpoint-option", title:label}, [
        h("span", null, label), h("code", null, value + "/")
      ]);
      const filterEndpoint = (term, {label, value}) => {
        const query = term.trim().toLowerCase();
        return label.toLowerCase().includes(query) || (value + "/").toLowerCase().includes(query);
      };
      const rows = ref([]);
      const requested = routeParams().get("model");
      const owner = ref("");
      const scopes=ref({});
      const routeGroups=ref([]);
      const scopeFor=r=>r.team?(r.group_revoked || r.status==="revoked" ? null : scopes.value[r.team_id]):routeGroups.value.find(g=>g.id===r.route_group_id);
      const groupName = row => scopeFor(row)?.name || (row.team||row.route_group_id?"分组不可用":"未绑定");
      const fgroup = ref("");
      const groupFilters = computed(() => [
        { label:"全部分组", value:"" },
        ...Array.from(new Set(rows.value.map(groupName)), name => ({ label:name, value:name })),
      ]);
      watch(groupFilters, options => {
        if (!options.some(o => o.value === fgroup.value)) fgroup.value = "";
      });
      const groupOpts=computed(()=>routeGroups.value.map(g=>({
        label:g.name+" · "+(g.key_access==="exclusive"?"专属":"公开")+" · "+(POLICY[g.policy]||g.policy)+" ×"+g.rate_multiplier,value:g.id
      })));
      const revoked = computed(()=>rows.value.filter(row=>row.status==="revoked"));
      const locked = row => row.status==="revoked" || row.status==="compromised";
      const lockedIds = computed(()=>new Set(rows.value.filter(locked).map(row=>row.id)));
      const unavailable = row => locked(row) || lockedIds.value.has(row.id);
      const stats = ref({ total: 0, active: 0, cost_today: 0, cost_all: 0 });
      const full = new Map(), modelLists = new Map(), inflight = new Map();
      const { signal, currentSession } = P.usePageSession(() => {
        full.clear();
        modelLists.clear();
        inflight.clear();
        created.value = null;
        cancelImport();
        cc.show = false;
      });
      const guarded = fn => (...args) => { if (currentSession()) return fn(...args); };
      const failed = guarded(e => msg.error(e.message));
      const copyHere = (text, label) => copy(text, label, currentSession);
      const s = useFetch(guarded(() => P.loadKeys(signal, props.teamId)), guarded(r => {
        rows.value = P.keyRecords(r);
        scopes.value=r.team_scopes||{};
        routeGroups.value=(r.route_groups||[]).filter(g=>g.key_access==="public" || g.key_access==="exclusive");
        owner.value = r.owner;
        stats.value = r.stats || stats.value;
        for (const id of lockedIds.value) {
          full.delete(id);
          modelLists.delete(id);
        }
        if (created.value?.some(unavailable)) created.value = null;
        if (lockedIds.value.has(cc.id)) cc.show = false;
        if (lockedIds.value.has(dr.id)) dr.show = false;
        if (dr.gid && !selectedGroup.value) dr.gid = null;
      }));
      const created = ref(null);
      /* 创建与编辑共用一个抽屉:字段完全相同,拆两套只会让「新建能配的项
         编辑里没有」这类偏差慢慢长出来。mode 决定标题、按钮字与是否显示数量。 */
      const resetFields = () => ({ id: 0, gid:null, team:false, teamId:null, previousGroup:"", name: "", count: 1,
        exp: null, unlimited: true, quota: 0, models: [], ipText: "", adv: false, saving: false });
      const dr = reactive({ show: false, mode: "create", ...resetFields() });
      const personal = computed(()=>!dr.team && !props.teamId);
      const selectedGroup = computed(()=>personal.value ? routeGroups.value.find(g=>g.id===dr.gid) : scopes.value[dr.teamId||props.teamId]);
      const keyModelOpts = computed(()=>(selectedGroup.value?.models||[]).map(value=>({label:value,value})));
      const setGroup=id=>{ dr.gid = routeGroups.value.some(g=>g.id===id) ? id : null; };
      const cc = reactive({ id:0, show: false, app: "claude", name: "bit-api",
        key: "", models: {}, options: [], loading: false });

      const patch = guarded((row, body, okText) => !unavailable(row) &&
        api("PATCH", "/keys/" + row.id, body)
          .then(guarded(() => { msg.success(okText); return s.reload(); }))
          .catch(failed));

      /* 完整密钥不进列表响应,要用时按 id 单取,取到后本地缓存;
         并发点同一行只发一次请求。 */
      const hasKey = item => typeof item?.key === "string" && item.key.trim().length > 0 && !unavailable(item);
      function reveal(id) {
        if (full.has(id)) return Promise.resolve(full.get(id));
        if (!inflight.has(id)) {
          inflight.set(id, api("GET", "/keys/" + id + "/reveal", undefined, { signal })
            .then(guarded(r => {
              if (lockedIds.value.has(id)) return;
              if (!hasKey(r)) throw new Error("密钥响应不完整，请重试");
              full.set(id, r.key);
              return r.key;
            }))
            .finally(() => inflight.delete(id)));
        }
        return inflight.get(id);
      }
      /* 复制成功的那一行短暂换成对勾:连点几行时挨个弹 toast 比不给反馈更烦。 */
      const copied = reactive({});
      function copyKey(row) {
        if (!currentSession() || unavailable(row)) return;
        return reveal(row.id).then(guarded(async k => {
          if (!k || unavailable(row)) return;
          if (!await copyHere(k, "已复制完整密钥")) return;
          copied[row.id] = true;
          setTimeout(() => { delete copied[row.id]; }, 1600);
        })).catch(failed);
      }

      function openCreate() {
        Object.assign(dr, resetFields(), { show: true, mode: "create" });
      }
      function openEdit(row) {
        if (unavailable(row)) return;
        const q = row.quota || 0;
        Object.assign(dr, resetFields(), { show: true, mode: "edit", id: row.id,
          name: row.name || "", previousGroup:groupName(row), team:!!row.team, teamId:row.team_id,
          gid:row.team?null:scopeFor(row)?.id??null,
          exp: row.expires_at ? row.expires_at * 1000 : null,
          unlimited: !q, quota: q,
          models: (row.allowed_models || []).slice(),
          ipText: (row.allowed_ips || []).join("\n"),
          adv: !!((row.allowed_models || []).length ||
            (row.allowed_ips || []).length) });
      }
      function save() {
        if (!currentSession() || dr.saving || lockedIds.value.has(dr.id)) return;
        if (personal.value && !selectedGroup.value) return msg.warning("请先选择可用的密钥分组");
        if (!personal.value && !selectedGroup.value?.name) return msg.warning("团队计费分组不可用，请联系管理员");
        const ips = dr.ipText.split(/[\n,;，；\s]+/)
          .map((x) => x.trim()).filter(Boolean);
        const body = { name: dr.name,
          ...(personal.value?{route_group_id:dr.gid}:{}),
          quota: dr.unlimited ? 0 : (Number(dr.quota) || 0),
          allowed_models: dr.models, allowed_ips: ips };
        dr.saving = true;
        const creating = dr.mode === "create", editedId = dr.id;
        const done = (r) => {
          dr.show = false;
          if (creating) {
            let list;
            try {
              list = P.keyRecords(r);
              if (list.length !== body.count || !list.every(hasKey)) throw new Error();
            } catch {
              msg.error("创建响应不完整，请先在密钥列表确认结果，避免重复创建");
              return s.reload();
            }
            created.value = list;
            if (list.length === 1) copyHere(list[0].key, "已创建并复制到剪贴板");
            else msg.success("已创建 " + list.length + " 把密钥");
          } else {
            modelLists.delete(editedId);
            msg.success("已保存");
          }
          return s.reload();
        };
        let p;
        if (creating) {
          body.count = dr.count || 1;
          if (dr.exp) body.expires_at = Math.floor(dr.exp / 1000);
          if(props.teamId && !body.name.trim())body.name=props.teamName.slice(0,64);
          p = api("POST", props.teamId ? "/teams/"+props.teamId+"/keys" : "/keys", body);
        } else {
          /* 编辑必须显式传 0,否则「取消过期」这个动作传不过去。 */
          body.expires_at = dr.exp ? Math.floor(dr.exp / 1000) : 0;
          p = api("PATCH", "/keys/" + dr.id, body);
        }
        p.then(guarded(done)).catch(failed)
          .then(() => { dr.saving = false; });
      }
      /* 过期时间快捷档:点一下就把绝对时间算好填进 date-picker,
         用户仍能再手改具体到分钟。 */
      const setExp = (sec) => { dr.exp = sec ? Date.now() + sec * 1000 : null; };

      function remove(row) {
        dlg.confirm({ type:"error",
          title: "删除密钥", positiveText: "删除", negativeText: "取消",
          content: locked(row) ? "确定删除已失效的密钥「" + (row.name || row.key_masked) + "」？" :
            "使用「" + (row.name || row.key_masked) +
            "」的应用会立即失效,且无法恢复。",
          onPositiveClick: guarded(() => api("DELETE", "/keys/" + row.id)
            .then(guarded(() => { full.delete(row.id); modelLists.delete(row.id); msg.success("已删除"); return s.reload(); }))
            .catch(failed)),
        });
      }

      function reportKey(row) {
        dlg.confirm({ type:"error",
          title:"上报密钥失陷", content:"永久停用这把密钥并创建安全工单。需要继续调用时，请新建密钥。",
          positiveText:"停用并上报", negativeText:"取消",
          onPositiveClick:guarded(()=>api("POST","/keys/"+row.id+"/report",{note:"个人密钥疑似泄露，请协助核查。"})
            .then(guarded(r=>{full.delete(row.id); modelLists.delete(row.id); msg.success("已停用，安全工单 #"+r.case_id);return s.reload();}))
            .catch(failed))
        });
      }

      // 取明文可以与复制共用，模型请求只属于当前导入框。
      let modelRequest;
      function cancelImport() {
        modelRequest?.abort();
        modelRequest = null;
        cc.key = "";
        cc.options = [];
        cc.loading = false;
      }
      watch(() => cc.show, show => { if (!show) cancelImport(); }, { flush: "sync" });
      async function openCC(row) {
        if (!currentSession() || unavailable(row)) return;
        cancelImport();
        const request = modelRequest = new AbortController();
        const current = () => !request.signal.aborted && currentSession() && !unavailable(row);
        cc.id = row.id;
        cc.app = "claude";
        cc.models = {};
        cc.name = CCSWITCH_APPS.claude.defaultName;
        cc.show = true;
        cc.loading = true;
        try {
          const key = await reveal(row.id);
          if (!current()) return;
          cc.key = key;
          const list = modelLists.get(row.id) || await ccLoadModels(key, request.signal);
          if (!current()) return;
          modelLists.set(row.id, list);
          cc.options = list.map((m) => ({ label: m, value: m }));
        } catch (e) {
          if (!current()) return;
          if (cc.key) return msg.warning("模型列表加载失败，可手动填写或重新打开导入框重试");
          cc.show = false;
          msg.error(e.message);
        } finally {
          if (modelRequest === request) {
            modelRequest = null;
            cc.loading = false;
          }
        }
      }
      /* 换应用要清模型:codex 的 model 放到 claude 的 opusModel 上毫无意义。 */
      watch(() => cc.app, (a) => {
        cc.models = {};
        cc.name = (CCSWITCH_APPS[a] || {}).defaultName || "bit-api";
      });
      const ccFields = computed(() =>
        (CCSWITCH_APPS[cc.app] || CCSWITCH_APPS.claude).fields);
      function fireCC() {
        if (!currentSession() || !cc.key || cc.loading) return;
        const need = ccFields.value.filter((f) => f[2] && !cc.models[f[0]]);
        if (need.length) return msg.warning("请填写" + need[0][1]);
        if (!cc.name.trim()) return msg.warning("请填写名称");
        window.open(buildCCSwitchURL(cc.app, cc.name.trim(), cc.models, cc.key),
          "_blank");
        cc.show = false;
        msg.success("已唤起 CC Switch;若无反应请确认已安装该客户端");
      }

      /* 状态判定只有一处:列里显示什么,筛选就按什么筛。
         优先级 人工禁用 → 过期 → 额度耗尽 —— 禁用是用户自己的动作,最该先
         告诉他;其余两种是被动失效。两边各写一套的话,一把既禁用又额度耗尽的
         密钥列里写「已禁用」、筛「额度耗尽」却搜得出来,用户会以为筛错了。 */
      const effStatus = (r) => (locked(r) ? r.status : r.status !== "active" ? "disabled"
        : r.group_revoked ? "group_revoked" : r.expired ? "expired" : r.quota_exhausted ? "exhausted" : "active");

      const cols = [
        { title: "名称", key: "name", width: 112, fixed: "left",
          ellipsis: { tooltip: true },
          render: (r) => r.name || muted("未命名") },
        /* 完整明文仅在点击复制时单取，搜索和表格只用脱敏串。 */
        { title: "API 密钥", key: "key_masked", width: 154, render: (r) =>
            h(naive.NSpace, { size: 2, wrap: false, align: "center" }, () => [
              h("code", { style: Object.assign({ fontSize: "12px",
                whiteSpace: "nowrap", color: "var(--console-secondary)" }, MONO) }, r.key_masked),
              locked(r) ? null : wrapTip(h(naive.NButton, { size: "tiny", quaternary: true,
                onClick: () => copyKey(r), "aria-label": "复制完整密钥" },
                () => ic(copied[r.id] ? "check" : "copy", 13,
                  copied[r.id] ? "var(--console-positive)" : undefined)),
                [copied[r.id] ? "已复制" : "复制完整密钥"], "top"),
            ]) },
        { title: "分组", key: "group", width: 110, ellipsis: { tooltip:true },
          render: r => scopeFor(r) ? tag("info", groupName(r)) : muted(groupName(r)) },
        { title: "状态", key: "status", width: 86, render: (r) => {
            if (r.status === "compromised") return tag("error","已失陷");
            const k = effStatus(r);
            if (k === "revoked") return tag("error","已吊销");
            return k === "group_revoked" ? tag("error","分组未授权") : k === "exhausted" ? tag("warning", "额度耗尽")
              : tag(st(k)[0], st(k)[1]); } },
        /* 表头写「剩余 / 总额度」而不是「剩余额度 / 总额度」:后者在 126px 下
           会折成两行,把整行表头顶高。 */
        { title: "剩余 / 总额度", key: "quota", width: 126, render: quotaCell },
        { title: "计费", key: "subscription_id", width: 98, render: r =>
            r.team && window.BitSite.features.teams===false ? "团队 · "+r.team :
            r.team&&!r.team_id ? "已退出 · "+r.team :
            !r.team && !r.subscription_id && window.BitSite.features.purchases===false ? (r.route_group_id?"分组计费":"未绑定") :
            h("a",{class:"console-text-link",href:r.team?"#/orgs?team="+r.team_id:r.subscription_id?"#/subscriptions?history=1":"#/subscriptions"},r.team?"团队 · "+r.team:r.subscription_id?"订阅 #"+r.subscription_id:r.route_group_id?"分组计费":"未绑定") },
        { title: "可用模型", key: "allowed_models", width: 94, render: (r) =>
            tagList(r.allowed_models, "跟随分组", "74px",
              (scopeFor(r)?.models?.length ? scopeFor(r).models : ["无"]).map(
                (m) => h("div", { style: MONO }, m))) },
        { title: "IP 限制", key: "allowed_ips", width: 90, render: (r) =>
            tagList(r.allowed_ips, "无限制", "70px") },
        { title: "创建时间", key: "created_at", width: 90, render: (r) =>
            h("span", { style: { fontSize: "12px" } },
              absTime(r.created_at).slice(0, 10)) },
        { title: "最后使用", key: "last_used_at", width: 90, render: (r) => {
            const ts = r.last_used_at;
            if (!ts) return muted("从未使用");
            const zombie = (Date.now() / 1000 - ts) > 90 * 86400;
            return wrapTip(h("span", { class: "dtl", style: { fontSize: "12px",
              color: zombie ? "var(--console-warning)" : undefined } }, relTime(ts)),
              [absTime(ts)], "top"); } },
        { title: "过期时间", key: "expires_at", width: 90, render: (r) =>
            (r.expires_at
              ? h("span", { style: { fontSize: "12px",
                  color: r.expired ? "var(--console-negative)" : undefined } },
                absTime(r.expires_at).slice(0, 10))
              : muted("永不过期")) },
        { title: "操作", key: "act", width: 168, fixed: "right", align: "center",
          render: (r) => {
            const off = r.status === "active";
            const btn = (icon, tip, color, onClick) => wrapTip(
              h(naive.NButton, { size: "tiny", quaternary: true, onClick: onClick,
                "aria-label": tip }, () => ic(icon, 14, color)), [tip], "top");
            return h(naive.NSpace, { size: 0, wrap: false, justify: "center" },
              () => [
                ...(locked(r) ? [] : [
                off && !r.group_revoked && !r.expired && !r.quota_exhausted && window.BitSite.features.playground!==false &&
                  (!r.team || window.BitSite.features.teams!==false)
                  ? btn("bolt", "用这把密钥试调", undefined, () => go(tryModel(requested, r.id))) : null,
                btn("link", "导入到 CC Switch", undefined, () => openCC(r)),
                btn("pencil", "编辑", undefined, () => openEdit(r)),
                btn(off ? "ban" : "check", off ? "禁用" : "启用",
                  off ? undefined : "var(--console-positive)",
                  () => patch(r, { status: off ? "disabled" : "active" },
                    off ? "已禁用" : "已启用")),
                btn("ban", "上报密钥失陷", "var(--console-negative)", () => reportKey(r))]),
                btn("trash", "删除", "var(--console-negative)", () => remove(r)),
              ]);
          } },
      ];
      /* 筛选在前端做:密钥总量是个人级(上限 50 把/次创建),不值得为它加
         后端查询参数。搜索同时匹配名称与脱敏串,因为用户手里往往只有尾号。 */
      const q = ref("");
      const fstatus = ref("");
      const view = computed(() => {
        const kw = q.value.trim().toLowerCase();
        return rows.value.filter((r) => {
          if (fgroup.value && groupName(r) !== fgroup.value) return false;
          if (kw && (r.name || "").toLowerCase().indexOf(kw) < 0 &&
            (r.key_masked || "").toLowerCase().indexOf(kw) < 0) return false;
          return !fstatus.value || effStatus(r) === fstatus.value;
        });
      });
      const statusOpts = [{ label: "全部状态", value: "" },
        { label: "启用", value: "active" }, { label: "已禁用", value: "disabled" },
        { label: "已过期", value: "expired" },
        {label:"已吊销",value:"revoked"}, {label:"分组未授权",value:"group_revoked"},
        { label: "额度耗尽", value: "exhausted" }, { label:"已失陷", value:"compromised" }];
      const EXP_QUICK = [["永不", 0], ["1 小时", 3600], ["1 天", 86400],
        ["1 个月", 30 * 86400], ["1 年", 365 * 86400]];

      /* 概览四卡:总数/活跃/今日费用/累计费用。活跃 = 排除禁用、过期、额度耗尽
         三种失效,与状态列同一套判定,不是简单数 status==active。
         费用走 fmt 的自适应精度而非固定 4 位:大额显示 $104.32 不刺眼,
         小额自动给 6 位,否则一笔 $0.0002 的消费会显示成 $0.00 像没扣钱。 */
      const cards = computed(() => [
        { label: "密钥总数", value: nf(stats.value.total), icon: "key",
          sub: view.value.length === stats.value.total ? "含已禁用与已过期"
            : "当前筛选 " + view.value.length + " 条" },
        { label: "活跃密钥", value: nf(stats.value.active), icon: "check",
          sub: stats.value.total - stats.value.active > 0
            ? (stats.value.total - stats.value.active) + " 把已失效" : stats.value.total ? "全部可用" : "暂无密钥" },
        { label: "今日费用", value: costLabel(stats.value.cost_today),
          icon: "arrowUp", sub: "北京时间零点起" },
        { label: "累计费用", value: costLabel(stats.value.cost_all),
          icon: "cube", sub: "全部密钥历史合计" },
      ]);

      return Object.assign({ rows, view, created, dr, narrow:P.narrow, stacked:P.UI.stackedColumns(cols),
        ...P.UI.responsiveColumns("keys", cols, ["name","status","key_masked","act"],
          ["created_at","last_used_at","expires_at","allowed_ips","allowed_models","subscription_id","quota"]), save, openCreate, owner, requested, tryModel,
        cc, ccFields, fireCC, copy:copyHere, groupOpts, setGroup, personal, selectedGroup, keyModelOpts, revoked,
        q, fstatus, statusOpts, cards,
        setExp, EXP_QUICK, MONO, endpoint, endpointChoice, endpointOptions:P.endpointOptions,
        endpointLabel, filterEndpoint, addresses, fgroup, groupFilters,
        copyEndpoint: (item=addresses.value[0]) => copyHere(item.url, "已复制 "+item.label),
        pagination: computed(() => ({ pageSize: 20, itemCount: view.value.length,
          showSizePicker: true, pageSizes: [10, 20, 50],
          prefix: (p) => "显示 " + (p.itemCount ? p.startIndex + 1 : 0) + " 至 " +
            Math.min(p.endIndex + 1, p.itemCount) + " 共 " + p.itemCount + " 条" })),
        CCSWITCH_APPS: CCSWITCH_APPS, base: computed(ccServerAddress) }, s);
    },
    template: `
<div class="console-page-stack console-keys" :class="{'personal-keys':!teamId}">
<MetricGrid v-if="!teamId" :items="cards" label="密钥统计"/>
<n-alert v-if="revoked.length" type="warning" :bordered="false">
  {{revoked.length}} 把旧密钥已吊销，无法恢复。
  <template v-if="revoked.some(k=>!k.team)">请点击「创建密钥」，手动选择分组并创建新密钥。</template>
  <template v-if="$site.features.teams!==false && revoked.some(k=>k.team)">请在对应团队中重新创建团队密钥。</template>
  请将客户端中的旧密钥替换为新密钥。
</n-alert>
<n-alert v-if="!teamId && !loading && !error && !groupOpts.length" type="warning" :bordered="false">
  暂无可用分组，请联系管理员启用公开分组或授权专属分组。
</n-alert>
<n-alert v-if="$site.features.teams!==false && rows.some(k=>k.team && k.group_revoked && k.status!=='revoked')" type="warning" :bordered="false">
  团队计费分组已变更或不可用。请先核对团队付款人的分组权限，再到对应团队重新创建密钥。
</n-alert>
<RecordPanel ref="records" :title="teamId?'团队密钥':'我的密钥'"
  :note="teamId?'仅列出你在「'+teamName+'」创建的密钥。使用成员席位或负责人余额计费。':'个人密钥必须选择公开或已授权的专属分组。可单独限制额度、模型和 IP。列表仅显示密钥首尾片段。'">
  <template #tools>
    <div class="key-filters">
      <n-input v-model:value="q" clearable placeholder="搜索名称或密钥尾号…" :input-props="{'aria-label':'搜索名称或密钥尾号'}">
        <template #prefix><Ic name="search" :size="17"/></template>
      </n-input>
      <n-select v-model:value="fgroup" aria-label="密钥分组筛选" :options="groupFilters" :filterable="groupFilters.length>6"/>
      <n-select v-model:value="fstatus" aria-label="密钥状态" :options="statusOpts"/>
    </div>
    <div class="record-actions">
      <span v-if="q || fgroup || fstatus" class="key-count" role="status">{{view.length}} 条匹配</span>
      <ColumnPicker :options="columnOptions" @select="toggleColumn"/>
      <RefreshButton :loading="loading" @refresh="reload"/>
      <n-button type="primary" :disabled="loading || !!error" @click="openCreate">
        <template #icon><Ic name="key" :size="16"/></template>{{teamId?"创建团队密钥":"创建密钥"}}
      </n-button>
    </div>
  </template>
  <template v-if="!teamId" #filters>
    <div class="key-endpoints">
      <n-select v-if="endpointOptions.length>1" aria-label="选择 API 端点" v-model:value="endpointChoice"
        :options="endpointOptions" :render-label="endpointLabel" :consistent-menu-width="false"
        :virtual-scroll="false" :filterable="endpointOptions.length>6" :filter="filterEndpoint"/>
      <div class="key-endpoint" v-for="item in addresses" :key="item.label">
        <span class="key-endpoint-label">{{item.label}}<small v-if="item.primary">默认</small></span>
        <code class="key-endpoint-url" aria-live="polite">{{item.url}}</code>
        <button type="button" :aria-label="'复制 '+item.label" :title="'复制 '+item.label" @click="copyEndpoint(item)">
          <Ic name="copy" :size="14"/>
        </button>
        <button type="button" :aria-label="'复制配置 '+item.config" :title="'复制配置 '+item.config" @click="copy(item.config,'已复制客户端配置')">
          <Ic name="bolt" :size="14"/>
        </button>
      </div>
    </div>
  </template>
  <Load :loading="loading" :error="error" :on-retry="reload">
    <n-data-table :columns="narrow?stacked:cols" :class="{'record-stacked':narrow}" :data="view" :bordered="false" size="small"
      :scroll-x="narrow?undefined:tableWidth" :row-key="r=>r.id" :pagination="pagination">
      <template #empty>
        <n-empty :description="q || fgroup || fstatus ? '没有匹配的密钥，请调整筛选条件' : teamId?'还没有团队密钥':'还没有密钥，创建后即可接入应用'"/>
      </template>
    </n-data-table>
  </Load>
</RecordPanel>
<a v-if="teamId" href="#/keys" class="team-link">查看全部 API 密钥</a>

</div>
<n-drawer v-model:show="dr.show" width="min(520px, 100vw)" placement="right">
  <n-drawer-content closable :native-scrollbar="false"
    :title="dr.mode === 'create' ? (teamId?'创建团队密钥 · '+teamName:'创建 API 密钥') : '编辑 API 密钥'">
    <div class="key-fields">
  <SectionHead icon="key" title="基本信息" color="#415bb8">
    <template #extra>
      <n-tag v-if="selectedGroup" size="small" :bordered="false">分组 · {{selectedGroup.name}}</n-tag>
    </template>
  </SectionHead>
  <div class="key-identity">
    <FilterField label="名称">
      <n-input v-model:value="dr.name" aria-label="名称" placeholder="输入名称（可选）" clearable/>
    </FilterField>
    <FilterField v-if="dr.mode==='create'" label="数量">
      <n-input-number v-model:value="dr.count" :min="1" :max="50" :input-props="{'aria-label':'数量'}"/>
    </FilterField>
  </div>
  <span v-if="dr.mode==='create' && dr.count>1">将批量创建 {{dr.count}} 把密钥，名称自动添加随机后缀。</span>
  <n-alert v-if="!personal && !selectedGroup?.name" type="warning" :bordered="false">团队计费分组不可用，请联系管理员授权。</n-alert>
  <FilterField v-if="personal" label="密钥分组（必选）">
    <n-select :value="dr.gid" filterable :options="groupOpts" aria-label="密钥分组" aria-required="true"
      :disabled="!groupOpts.length" placeholder="请选择公开或已授权的专属分组" @update:value="setGroup"/>
    <span v-if="!groupOpts.length">暂无可用分组，请联系管理员启用公开分组或授权专属分组。</span>
    <span v-else-if="selectedGroup">可选 {{keyModelOpts.length}} 个模型。切换分组会保留这把密钥的模型限制。</span>
    <span v-else-if="dr.previousGroup">原分组为「{{dr.previousGroup}}」，请重新选择分组后保存。</span>
  </FilterField>
  <FilterField label="过期时间">
    <n-date-picker v-model:value="dr.exp" type="datetime" clearable placeholder="永不过期"/>
    <div class="key-lifetime">
      <n-button v-for="[label,seconds] in EXP_QUICK" :key="seconds" size="small" secondary
        @click="setExp(seconds)">{{label}}</n-button>
    </div>
  </FilterField>
  <div class="key-limit">
    <div class="heading-line">
      <strong>无限额度</strong>
      <InfoTip label="额度说明" text="关闭后可设置这把密钥的累计消费上限。额度不单独存放资金，设为 0 表示不限。"/>
    </div>
    <n-switch v-model:value="dr.unlimited" aria-label="无限额度"/>
  </div>
  <FilterField v-if="!dr.unlimited" label="额度上限（美元，0 表示不限）">
    <n-input-number v-model:value="dr.quota" :min="0" :precision="4" :input-props="{'aria-label':'额度上限'}"/>
  </FilterField>
  <button type="button" class="key-access" @click="dr.adv=!dr.adv" :aria-expanded="dr.adv"
    :aria-label="dr.adv?'收起高级设置':'展开高级设置'">
    <strong>高级设置</strong>
    <span>{{dr.models.length?'已限制模型':'跟随分组'}} · {{dr.ipText.trim()?'已限制 IP':'不限 IP'}}</span>
    <Ic :name="dr.adv?'chevronUp':'chevronDown'" :size="17"/>
  </button>
  <template v-if="dr.adv">
    <FilterField label="模型限制">
      <n-select v-model:value="dr.models" multiple filterable tag clearable :disabled="personal ? !selectedGroup : !selectedGroup?.name" :options="keyModelOpts"
        placeholder="留空使用分组允许的全部模型" :max-tag-count="3"/>
    </FilterField>
    <FilterField label="IP 白名单（支持 CIDR）">
      <n-input v-model:value="dr.ipText" type="textarea" :rows="3" placeholder="每行一个 IP，留空不限"/>
      <span>IP 可能被伪造，请配合网关限制访问。</span>
    </FilterField>
  </template>
</div>
<template #footer>
      <n-space justify="end">
        <n-button @click="dr.show = false">关闭</n-button>
        <n-button type="primary" :loading="dr.saving" :disabled="personal ? !selectedGroup : !selectedGroup?.name" @click="save">
          {{ dr.mode === 'create' ? '创建密钥' : '保存更改' }}</n-button>
      </n-space>
    </template>
  </n-drawer-content>
</n-drawer>

<n-modal :show="!!created" preset="card" title="新密钥已创建"
  style="max-width:560px" @update:show="created = null">
  <n-text depth="3" style="font-size:12.5px">
    可随时从密钥列表复制完整值。</n-text>
  <n-button v-if="created?.length>1" class="copy-keys" type="primary" secondary
    @click="copy(created.map(k=>k.key).join('\\n'),'已复制全部密钥')">复制全部（{{created.length}} 把）</n-button>
  <n-space vertical :size="8" style="margin-top:12px">
    <n-input-group v-for="k in created" :key="k.id">
      <n-input :value="k.key" readonly/>
      <n-button secondary @click="copy(k.key, '已复制')">复制</n-button>
      <n-button v-if="$site.features.playground!==false" type="primary" tag="a" :href="tryModel(requested, k.id)">用此密钥试调</n-button>
    </n-input-group>
  </n-space>
</n-modal>

<n-modal v-model:show="cc.show" preset="card" title="导入到 CC Switch"
  style="max-width:480px">
  <n-text depth="3" style="font-size:12.5px">
    通过 ccswitch:// 深链接把本站地址与该密钥直接导入本地 CLI 切换器。</n-text>
  <n-form label-placement="top" style="margin-top:14px">
    <n-form-item label="应用" :show-feedback="false" style="margin-bottom:14px">
      <n-radio-group v-model:value="cc.app">
        <n-radio-button value="claude">Claude Code</n-radio-button>
        <n-radio-button value="codex">Codex</n-radio-button>
        <n-radio-button value="gemini">Gemini CLI</n-radio-button>
      </n-radio-group>
    </n-form-item>
    <n-form-item label="名称" :show-feedback="false" style="margin-bottom:14px">
      <n-input v-model:value="cc.name"/></n-form-item>
    <n-form-item v-for="f in ccFields" :key="f[0]" :label="f[1]"
      :show-feedback="false" style="margin-bottom:14px">
      <n-select v-model:value="cc.models[f[0]]" filterable tag clearable
        :loading="cc.loading" :options="cc.options"
        :placeholder="f[2] ? '必填,可直接输入模型名' : '可留空'"/>
    </n-form-item>
    <n-form-item label="接入地址" :show-feedback="false">
      <n-input :value="cc.app === 'codex' ? base + '/v1' : base" readonly/>
    </n-form-item>
  </n-form>
  <template #footer>
    <n-space justify="end">
      <n-button @click="cc.show=false">取消</n-button>
      <n-button type="primary" @click="fireCC">打开 CC Switch</n-button>
    </n-space>
  </template>
</n-modal>`,
  };
  // 同一个请求编号可以出现在不同账户。后台回查始终带上账单归属用户。
  function settlementLink(row, admin=false) {
    const rid=typeof row?.rid==="string"?row.rid.trim():"";
    if(!rid || row.mode==="unmetered") return null;
    if(!admin) return null;
    return P.userIdValue(row.userId)==null ? null :
      "#/ops"+qs({tab:"funds",uid:row.userId,view:"holds",request_id:rid});
  }
  const Usage = {
    components: { Load, UsageMetrics: P.LiveUsageMetrics, Ic, StatCard },
    setup() {
      const rows = ref([]);
      const total = ref(0);
      const totals = ref({});
      const byModel = ref([]);
      const keyNames = ref({});
      const route=routeParams();
      const range = ref(route.get("request_id")?.trim() && route.get("range")==="all" ? "all" : "day");
      const f = reactive({ span: null, model: "", key: "", failed: false,
        rid: route.get("request_id") || "" });

      /* 列表、统计卡、导出三处用同一份条件:卡片说 40 次而翻页翻出 43 条,
         用户会先怀疑账。时间上自选区间优先,没选就按近 24 小时/7 天/30 天。 */
      const params = () => {
        const span = f.span && f.span.length === 2 ? f.span : null;
        return { range: range.value, model: f.model, api_key_id: f.key, request_id: f.rid.trim(),
          since: span ? Math.floor(span[0] / 1000) : null,
          until: span ? Math.ceil(span[1] / 1000) : null,
          end_reason: f.failed ? "failed" : null };
      };
      const s = P.UI.useUsageQuery({
        params, rows, total,
        apply: (usage, keys) => {
          const names = {};
          keys.keys.forEach((k) => { names[k.id] = k.name || ("#" + k.id); });
          rows.value = usage.recent.map((x) => normUsage(x, names));
          keyNames.value = names;
          totals.value = usage.totals || {};
          byModel.value = (usage.summary || {}).by_model || [];
        },
      });
      const { query } = s;
      // 请求 ID 由 LookupInput 防抖，其余条件变化时立即回到第一页。
      watch([range, () => f.model, () => f.key, () => f.failed,
        () => f.span && f.span.length === 2 ? f.span.join() : ""],
        () => { if (s.pending.value) query(); });

      /* 模型下拉列的是这个时间窗里真用过的(summary.by_model),不是全站清单;
         当前选中的即便不在窗内也保留一项,否则换个窗口选项就消失、值却还在。 */
      const modelOpts = computed(() => {
        const models = new Set(byModel.value.map(m => m.model).filter(Boolean));
        if (f.model) models.add(f.model);
        return [{ label: "全部模型", value: "" }, ...Array.from(models, value => ({ label: value, value }))];
      });
      const keyOpts = computed(() => [{ label: "全部密钥", value: "" }]
        .concat(Object.keys(keyNames.value).map((id) =>
          ({ label: keyNames.value[id], value: String(id) }))));
      const reset = () => {
        f.rid = ""; f.span = null; f.model = ""; f.key = ""; f.failed = false;
        query();
      };
      const cols = usageColumns(s.openDetail, null, s.ready, s.copyId);
      const rowClass = (r) => (!r.ok ? "row-err" : "");
      return Object.assign({ rows, rowClass, totals, total, ...P.UI.usageLayout(cols),
        range, f, modelOpts, keyOpts, reset, nf, usd: P.usageAmount, kf, fmt, MONO,
        tpsOf, C, dash, pxCell, absTime, END_TEXT, MODE, POLICY, cacheSummary:P.cacheSummary,
      }, s);
    },
    template: `
<div class="console-page-stack usage-page">
  <UsageSummary ref="summary" :totals="totals" :error="error"/>
  <RecordPanel title="调用记录">
    <template #tools>
      <UsageColumnPicker :layout="layout"/>
    </template>
    <template #live>
      <UsageMetrics/>
      <RefreshButton class="record-refresh" :loading="loading" @refresh="reload();$refs.summary.refresh()"/>
    </template>
    <template #filters>
      <div class="usage-filters">
        <FilterField label="时间范围" class="period-field">
          <n-date-picker v-model:value="f.span" type="datetimerange" clearable format="yyyy/MM/dd HH:mm:ss"
            :start-placeholder="range==='day'?'今日 00:00':range==='week'?'近 7 天':range==='all'?'全部时间':'近 30 天'"
            end-placeholder="至今"/>
        </FilterField>
        <FilterField label="模型">
          <n-select v-model:value="f.model" aria-label="模型" filterable :options="modelOpts"/>
        </FilterField>
        <FilterField label="状态">
          <n-select :value="f.failed?'failed':'all'" aria-label="状态" @update:value="v=>f.failed=v==='failed'"
            :options="[{value:'all',label:'全部状态'},{value:'failed',label:'未正常结束'}]"/>
        </FilterField>
        <n-radio-group aria-label="快捷时间范围" v-model:value="range" :disabled="!!f.span">
          <n-radio-button value="day">今日</n-radio-button>
          <n-radio-button value="week">7 天</n-radio-button>
          <n-radio-button value="month">30 天</n-radio-button>
          <n-radio-button v-if="range==='all'||f.rid.trim()" value="all">累计</n-radio-button>
        </n-radio-group>
        <QueryActions :loading="loading" :exporting="exporting" :export-disabled="exportDisabled"
          @reset="reset" @query="query" @export="exportCsv"/>
      </div>
    </template>
    <template #summary>
      <span v-if="!error">共 <b>{{nf(total)}}</b> 次调用</span>
      <details class="usage-more" :open="!!f.rid.trim() || !!f.key">
        <summary><Ic name="sliders" :size="15"/>密钥与请求 ID</summary>
        <div class="usage-lookup">
          <FilterField label="API 密钥"><n-select aria-label="API 密钥" v-model:value="f.key" filterable :options="keyOpts"/></FilterField>
          <FilterField label="请求 ID">
            <LookupInput v-model:value="f.rid" :submitted-value="submittedRid" placeholder="输入完整请求 ID" @search="query"/>
          </FilterField>
          <n-button v-if="exactMatch" @click="openDetail(exactMatch)">{{exactMatch.ok?'查看这笔费用':'查看失败原因'}}</n-button>
        </div>
      </details>
      <span v-if="!error && totals.requests!=null" class="usage-cache"><Ic name="databaseRead" :size="15"/>{{cacheSummary(totals).note}}</span>
    </template>
    <Load :loading="loading" :error="error" :on-retry="reload">
      <UsageTable :rows="rows" :cols="cols" :width="tableWidth" :row-class="rowClass" @reset="reset"/>
      <RecordPager :total="total" :page="page" :size="pageSize" :sizes="[20,50,100,200]" @jump="jump" @resize="resize">
        {{f.rid.trim() && !total ? '若刚停止生成，请稍后重新查询。':''}}
      </RecordPager>
    </Load>
  </RecordPanel>
</div>
<n-drawer class="usage-drawer" :show="!!detail" width="min(470px, 100vw)" placement="right"
  @update:show="v=>{ if(!v) detail=null }">
  <n-drawer-content v-if="detail" title="请求详情" closable
    :native-scrollbar="false">
    <n-space vertical :size="16">
      <n-alert v-if="!detail.ok" type="error" :bordered="false"
        :show-icon="false" title="失败原因">
        {{ detail.failure }}
      </n-alert>

      <div>
        <n-text depth="3" style="font-size:12px;display:flex;align-items:center;gap:5px">
          <Ic name="doc" :size="13"/>基本信息</n-text>
        <n-descriptions :column="1" label-placement="left" size="small"
          :label-style="{opacity:.62,width:'82px',whiteSpace:'nowrap'}"
          style="margin-top:7px">
          <n-descriptions-item label="时间">
            <span :style="MONO">{{ absTime(detail.t) }}</span>
          </n-descriptions-item>
          <n-descriptions-item label="模型">
            <code :style="MONO">{{ detail.model }}</code></n-descriptions-item>
          <n-descriptions-item label="密钥">
            {{ detail.key }}
          </n-descriptions-item>
          <n-descriptions-item label="调用归属">{{ detail.project }}</n-descriptions-item>
          <n-descriptions-item label="余额流水">{{ detail.ledger }}</n-descriptions-item>
          <n-descriptions-item label="请求 ID">
            <n-text :style="MONO" style="font-size:12.5px">
              {{ dash(detail.rid) }}</n-text>
          </n-descriptions-item>
          <n-descriptions-item label="入站端点">{{detail.endpoint||'—'}} · {{detail.stream?'流式':'非流式'}}</n-descriptions-item>
          <n-descriptions-item label="上游端点">{{detail.upstreamEndpoint||'—'}}</n-descriptions-item>
          <n-descriptions-item v-if="detail.upstreamStatus" label="上游状态">HTTP {{detail.upstreamStatus}}</n-descriptions-item>
          <n-descriptions-item label="User-Agent"><span class="log-agent-full">{{detail.agent||'—'}}</span></n-descriptions-item>
          <n-descriptions-item label="计量来源">
            <n-text :style="MONO" style="font-size:12.5px">
              {{ dash(detail.tokenSource) }}</n-text>
          </n-descriptions-item>
          <n-descriptions-item label="请求 IP">
            <span :style="MONO">{{ detail.ip || '未记录' }}</span>
          </n-descriptions-item>
        </n-descriptions>
      </div>
      <div>
        <n-text depth="3" style="font-size:12px;display:flex;align-items:center;gap:5px">
          <Ic name="cube" :size="13"/>计量</n-text>
        <n-descriptions :column="2" label-placement="top" size="small"
          :label-style="{opacity:.55,fontSize:'11px'}" style="margin-top:7px">
          <n-descriptions-item label="输入 token">
            <span :style="MONO" style="color:#4d7c5f;font-weight:650">
              {{ detail.i == null ? '未记录' : nf(detail.i) }}</span></n-descriptions-item>
          <n-descriptions-item label="输出 token">
            <span :style="MONO" style="color:#6b5b95;font-weight:650">
              {{ detail.o == null ? '未记录' : nf(detail.o) }}</span></n-descriptions-item>
          <n-descriptions-item label="缓存读取 token">
            <span :style="MONO" style="color:#3f6b8a;font-weight:650">
              {{ detail.cacheRead == null ? detail.cacheMissing : nf(detail.cacheRead) }}</span>
          </n-descriptions-item>
          <n-descriptions-item label="缓存写入 token">
            <span :style="MONO" style="color:#97882f;font-weight:650">
              {{ detail.cacheWrite == null ? detail.cacheMissing : nf(detail.cacheWrite) }}</span>
          </n-descriptions-item>
          <n-descriptions-item label="判定量 ctx">
            <span :style="MONO" style="color:#4a6fa5;font-weight:650">
              {{ detail.ctx == null ? '—' : nf(detail.ctx) }}</span>
            <n-text depth="3" v-if="detail.thr" style="font-size:11px">
              &nbsp;/ {{ nf(detail.thr) }}</n-text>
          </n-descriptions-item>
          <n-descriptions-item v-for="part in detail.writeTiers" :key="part.label" :label="part.label+' token'">
            {{ nf(part.tokens) }}</n-descriptions-item>
          <n-descriptions-item v-if="detail.cacheWriteUnclassified" label="写入 · 未分档 token">
            {{ nf(detail.cacheWriteUnclassified) }}</n-descriptions-item>
          <n-descriptions-item v-if="detail.cacheWriteTTLValid === false" label="写入分档">
            上游分档不完整或合计不符，按合计和基础写入价结算</n-descriptions-item>
          <n-descriptions-item label="总耗时">
            <span :style="MONO" style="font-weight:650">
              {{ (detail.ms/1000).toFixed(2) }}s</span></n-descriptions-item>
          <n-descriptions-item label="首字 / 速度">
            <span :style="MONO" style="font-weight:650">{{ detail.frt == null
              ? '—' : (detail.frt/1000).toFixed(2) + 's' }}</span>
            <n-text depth="3" style="font-size:11px">
              &nbsp;· {{ detail.o == null ? '—' : tpsOf(detail) }} tok/s</n-text>
          </n-descriptions-item>
        </n-descriptions>
        <n-text depth="3" v-if="!detail.cacheSplit && detail.mode!=='unmetered'"
          style="font-size:11px;display:block;margin-top:5px">
          缺少的读写数据不按零计算命中率。<template v-if="detail.legacyCache">
            缓存合计 {{ nf(detail.cache) }} token。</template>
        </n-text>
      </div>

      <div v-if="detail.mode!=='unmetered'">
        <n-text depth="3" style="font-size:12px;display:flex;align-items:center;gap:5px">
          <Ic name="tag" :size="13"/>定价快照</n-text>
        <n-descriptions :column="1" label-placement="left" size="small"
          :label-style="{opacity:.62,width:'82px',whiteSpace:'nowrap'}"
          style="margin-top:7px">
          <n-descriptions-item label="计费类型">
            {{ POLICY[detail.policy] || dash(detail.policy) }}
          </n-descriptions-item>
          <n-descriptions-item label="计费模式">
            {{ MODE[detail.mode] || detail.mode }}</n-descriptions-item>
          <n-descriptions-item label="档位" v-if="detail.px">
            <n-tag size="small" round :bordered="false"
              :type="detail.tier === 'long' ? 'warning' : 'default'">
              {{ detail.tier === 'long' ? '长上下文档' : '标准档' }}</n-tag>
          </n-descriptions-item>
          <n-descriptions-item v-for="part in detail.imageParts" :key="part.name" :label="part.name">
            <span :style="MONO">{{nf(part.count)}} Token · {{pxCell(part.price)}} /M</span></n-descriptions-item>
          <template v-if="detail.px && !detail.imageParts">
            <n-descriptions-item label="输入单价">
              <span :style="MONO">{{ pxCell(detail.px.i) }} /M</span>
            </n-descriptions-item>
            <n-descriptions-item label="输出单价">
              <span :style="MONO">{{ pxCell(detail.px.o) }} /M</span>
            </n-descriptions-item>
            <n-descriptions-item label="缓存读价" v-if="detail.px.cr != null">
              <span :style="MONO">{{ pxCell(detail.px.cr) }} /M</span>
            </n-descriptions-item>
            <n-descriptions-item label="缓存写价" v-if="detail.px.cw != null">
              <span :style="MONO">{{ pxCell(detail.px.cw) }} /M</span>
            </n-descriptions-item>
            <n-descriptions-item v-for="part in detail.writeTiers.filter(p=>p.price!=null)" :key="part.label" :label="part.label+'价'">
              <span :style="MONO">{{ pxCell(part.price) }} /M</span></n-descriptions-item>
          </template>
          <n-descriptions-item label="按次单价" v-else-if="detail.perReq">
            <span :style="MONO">{{ pxCell(detail.perPrice) }} × {{
              detail.units || 1 }} 次</span>
          </n-descriptions-item>
          <n-descriptions-item label="单价" v-else-if="!detail.imageParts">
            <n-text depth="3">{{detail.free ? '免费策略 · 无单价快照' : '未记录单价'}}</n-text>
          </n-descriptions-item>
          <n-descriptions-item label="综合倍率">
            <span :style="MONO">{{ detail.ratio == null
              ? '—' : detail.ratio + 'x' }}</span></n-descriptions-item>
          <n-descriptions-item label="原价">
            <span :style="MONO">{{ usd(detail.list) }}</span>
          </n-descriptions-item>
          <template v-if="detail.switchSubsidy>0">
            <n-descriptions-item label="补贴前费用"><span :style="MONO">{{usd(detail.beforeSubsidy)}}</span></n-descriptions-item>
            <n-descriptions-item label="切号缓存补贴"><span :style="MONO">{{usd(-detail.switchSubsidy)}}</span>
              <br>可补贴差额涉及 {{nf(detail.switchTokens)}} Token</n-descriptions-item>
          </template>
          <n-descriptions-item label="计量费用">
            <span :style="MONO" style="color:#a8613c;font-weight:700">
              {{ detail.free ? '免费' : usd(detail.cost) }}</span>
          </n-descriptions-item>
          <n-descriptions-item label="价目来源">
            <n-text :style="MONO" style="font-size:12.5px">
              {{ dash(detail.source) }}</n-text></n-descriptions-item>
        </n-descriptions>
        <n-text depth="3" style="font-size:11px;display:block;margin-top:6px;line-height:1.55">
          判定量 ctx = 输入 + 缓存写 + 缓存读(不含输出);严格大于阈值才跳档,
          整次 token 全部换用长档单价。快照在请求当时冻结,后续改价不影响这条账。
        </n-text>
      </div>
    </n-space>

    <template #footer>
      <n-space :size="8">
        <n-button size="small" secondary @click="copyRid">复制请求 ID</n-button>
        <a v-if="detail?.rid" class="console-text-link" :href="'#/support?kind=dispute&create=1&request_id='+encodeURIComponent(detail.rid)">计费争议</a>
        <a v-if="detail?.rid" class="console-text-link" :href="'#/support?kind=ticket&create=1&request_id='+encodeURIComponent(detail.rid)">提交工单</a>
        <n-button size="small" quaternary @click="detail=null">关闭</n-button>
      </n-space>
    </template>
  </n-drawer-content>
</n-drawer>`,
  };
  /* 流水来源的中文映射放在 portal-shared.js 的 reasonOf,管理台共用同一份。 */

  const usdDetail = n => n == null ? "—" : new Intl.NumberFormat("en-US", {
    style:"currency", currency:"USD", minimumFractionDigits:2, maximumFractionDigits:12 }).format(n);
  const actionNames = {gift_plan:"赠送订阅", freeze:"冻结", unfreeze:"解冻", grant:"发放赠款", compensate:"补偿", adjust:"余额调整"};
  const stateNames = {legacy:"历史用量",held:"预占中", settled:"已结算", released:"已释放", pending:"待处理",
    approved:"已通过", rejected:"已驳回", cancelled:"已取消", paid:"已支付", recharging:"到账中", completed:"已到账",
    failed:"失败",expired:"已过期"};
  const walletViews = {holds:"调用结算", ledger:"余额流水", orders:"全部订单", grants:"赠款批次",
    changes:"资金变动", pending:"待补结算", missing:"计量缺失", trend:"近七天"};
  const walletSearch = {holds:"按完整请求编号查询",pending:"按完整请求编号查询",missing:"按完整请求编号查询",orders:"按完整订单号查询",
    changes:"按资金申请编号查询",grants:"按赠款批次编号查询"};
  // 复核或恢复结算可能移除当前末页最后一条记录，返回时按最新总数定位。
  const adjustWalletPage = (page,result) => {
    if (page.value<=1 || result.total==null || result.total>(page.value-1)*20) return false;
    page.value=Math.max(1,Math.ceil(result.total/20));
    return result.total>0;
  };
  const choiceList = labels => Object.entries(labels).map(([value,label]) => ({value,label}));
  const missingMeter = row => row?.state==="held" && row.meter_missing===1;
  const remoteBlocked = row => row.remote_conflict===1 || row.remote_pending===1;
  const meterNotice = `
<n-alert v-if="bal.meter_pending || bal.meter_missing>0" type="warning">
  <template v-if="bal.meter_missing>0">{{bal.meter_missing}} 笔调用缺少计量记录。{{canReview?'请按每笔记录的提示处理。':'请联系管理员核对用量。'}}</template>
  <template v-else>有调用的用量待系统自动核对。</template>
  核对期间钱包暂停消费，可用余额和可用赠款暂时显示为零。请勿重复发起原请求。
  <n-button v-if="staff && bal.meter_missing>0 && view!=='missing'" size="small" secondary :disabled="loading"
    @click="fundsOpen=false;related('missing')">查看缺失记录</n-button>
  <n-button size="small" secondary :loading="loading" @click="reload(true)">刷新核对状态</n-button>
</n-alert>`;
  // 原生流可能只留下部分计量。只展示已记录的字段，不把它们写入核对表单。
  const NativeProgress = {
    props:["progress"],
    setup(props) {
      const phases={started:"请求已发出",partial:"收到部分响应",terminal:"收到结束事件",failed:"收到失败事件",conflict:"记录冲突"};
      const ids=computed(()=>{
        const p=props.progress;
        const account=Number.isSafeInteger(p.account_id)?String(p.account_id):p.account_id;
        return [["上游账号 ID",account],["上游请求 ID",p.upstream_request_id],["响应 ID",p.response_id]]
          .filter(([,value])=>typeof value==="string" && value.trim());
      });
      const counts=computed(()=>{
        const u=props.progress.usage;
        return [["输入",u?.input_tokens],["其中缓存",u?.input_tokens_details?.cached_tokens],
          ["输出",u?.output_tokens],["其中推理",u?.output_tokens_details?.reasoning_tokens],["合计",u?.total_tokens]]
          .filter(([,count])=>Number.isSafeInteger(count) && count>=0)
          .map(([label,count])=>label+" "+nf(count)).join(" · ");
      });
      return {phases,ids,counts,copy,absTime};
    },
    template:`
<section class="ops-inset" aria-label="原生 Responses 记录">
  <div class="heading-line"><b>原生 Responses 记录</b>
    <n-tag size="small" :type="['conflict','failed'].includes(progress.phase)?'warning':'default'">{{phases[progress.phase]||'阶段未知'}}</n-tag>
  </div>
  <p>{{absTime(progress.at)}}<span v-if="progress.channel"> · 渠道 {{progress.channel}}</span></p>
  <p v-for="[label,value] in ids" :key="label">{{label}} <code style="font-size:inherit">{{value}}</code>
    <n-button attr-type="button" size="tiny" text type="primary" style="margin-inline-start:8px" :aria-label="'复制'+label" @click="copy(value,'已复制'+label)">复制</n-button>
  </p>
  <p v-if="counts">累计 Token · {{counts}}</p>
  <p v-else>未记录累计用量</p>
  <b>分段记录仅供核对，请核实上游最终账单后再处理。</b>
</section>`,
  };
  const Statement = {
    components:{ Load, NativeProgress },
    props:{ uid:[Number,String], actor:[Number,String], permissions:{type:Array,default:()=>[]}, manage:Boolean, initial:String, requestId:String, initialAction:String },
    setup(props) {
      const staff = !!props.uid, view = ref(props.initial || "holds"), input = ref(props.requestId || "");
      const page = ref(1), response = ref({}), busy = ref(false), warning = ref(null), modal = ref(null);
      const form = reactive({}), summary = computed(()=>response.value.summary);
      const canApply = staff && props.permissions.includes("fund_request") && props.actor !== props.uid;
      const canReview = staff && props.permissions.includes("review");
      const matchedRequest = ref(""), query = ref(input.value);
      const trail = ref([]), previous = computed(()=>trail.value.at(-1));
      const callLink = row => {
        const rid=typeof row.request_id==="string"?row.request_id.trim():"";
        if(!rid || (view.value!=="ledger" && row.usage_id==null)) return null;
        if(!staff) return usageLink(rid)+"&range=all";
        if(!props.manage || P.userIdValue(props.uid)==null) return null;
        return "#/admin"+qs({tab:"logs",user_id:props.uid,request_id:rid});
      };
      const actions = choiceList(actionNames), products=ref([]), cashier=ref(null);
      watch(()=>form.action,async action=>{
        if(action!=="gift_plan") return;
        try {products.value=(await api("GET","/subscriptions")).products.map(p=>({
          value:p.id,label:p.name+" · 版本 #"+p.id+" · "+p.spec.months+" 个月"}));}
        catch(e){msg.error(e.message);}
      });
      const views = computed(()=>choiceList(walletViews)
        .filter(v=>staff || (v.value!=="missing" && (v.value!=="pending" || summary.value?.pending)))
        .map(v=>{
          const count=v.value==="pending"?summary.value?.pending:v.value==="missing"?summary.value?.meter_missing:0;
          return count ? {...v,label:v.label+" ("+count+")"} : v;
        }));
      let version = 0, expanded = "", closed = false;
      onUnmounted(()=>{ closed=true; version++; });
      const loading = ref(true), error = ref("");
      const reload = async (refreshBalance = false) => {
        const id = ++version;
        loading.value = true; error.value = "";
        try {
          const r = await api("GET", (staff?"/ops/funds/"+props.uid:"/wallet") +
            qs({view:view.value==="trend"?"holds":view.value,offset:(page.value-1)*20,query:query.value}));
          if (id !== version) return;
          if (adjustWalletPage(page,r)) return reload(refreshBalance);
          for (const row of r.items) {
            if (row.native_progress && !(canReview && props.manage && missingMeter(row))) delete row.native_progress;
            P.restoreRecordIds(row, ["id", "actor", "ledger_id", "change_id", "grant_id", "usage_id", "seat_user_id", "recovered_by"]
              .filter(field => typeof row[field] === "number"));
            for (const batch of row.batches || []) P.restoreRecordIds(batch, ["id"]);
          }
          response.value = r; warning.value = r.summary.warning;
          matchedRequest.value=query.value || expanded;
          if (!staff && refreshBalance === true) window.dispatchEvent(new CustomEvent("bitapi:balance-changed"));
        } catch(e) { if (id === version) error.value = e.message; }
        finally { if (id === version) loading.value = false; }
      };
      onMounted(async () => {
        await reload();
        if (canApply && summary.value && ["grant","deduct"].includes(props.initialAction)) {
          open("apply", null, props.initialAction);
        }
      });
      const visit = ({key,term="",number=1,draft=term,request=""}) => {
        view.value=key; page.value=number; query.value=term; input.value=draft; expanded=request;
        return reload();
      };
      const show = (key, term="") => {
        trail.value=[];
        return visit({key,term:term.trim()});
      };
      const search = value => {
        const key=view.value;
        const term=["changes","grants"].includes(key) ? value.replace(/^#(?=\d+$)/,"") : value;
        return visit({key,term});
      };
      const backToRecords = () => {
        if (!loading.value && previous.value) return visit(trail.value.pop());
      };
      const related = (key,term="",request="") => {
        if (loading.value) return;
        if (previous.value?.key===key && previous.value.term===term) return backToRecords();
        if (view.value!==key || query.value!==term || page.value!==1) {
          // 保存查询位置和输入草稿，返回时重读账户，不复用旧状态或金额。
          trail.value.push({key:view.value,term:query.value,number:page.value,draft:input.value,request});
        }
        return visit({key,term});
      };
      // 凭据核验后原单可能已离开缺失或待结算列表。按请求编号查回最新状态。
      const refreshMeter = row => {
        if (loading.value || !response.value.items.includes(row)) return;
        return row.request_id ? related("holds",row.request_id,row.request_id) : reload(true);
      };
      // 预占单与资金申请各自编号。切换账页或刷新后，旧行不能成为另一种操作的目标。
      const canAct = (kind,row) => {
        if (closed || loading.value || error.value) return false;
        if (kind==="apply") return canApply;
        if (!canReview || !row || !response.value.items.includes(row)) return false;
        if (["lookup","reconcile","retry"].includes(kind) && remoteBlocked(row)) return false;
        if (kind==="reconcile" || kind==="lookup") return ["holds","missing"].includes(view.value) && missingMeter(row)
          && (kind!=="lookup" || row.meter_lookup===1)
          && P.userIdValue(row.id)!=null && P.userIdValue(props.uid)!=null && !!row.request_id?.trim();
        if (row.state!=="pending") return false;
        if (kind==="retry") return ["holds","pending"].includes(view.value);
        return ["approve","reject"].includes(kind) && view.value==="changes"
          && props.actor!==row.actor && props.actor!==props.uid;
      };
      let meterRevision=0;
      watch(()=>{
        const m=modal.value;
        return m?.kind==="reconcile" && [m.outcome,m.usage,m.units,m.reference];
      },()=>{
        meterRevision++;
        if (modal.value?.kind==="reconcile") modal.value.preview=null;
      },{flush:"sync"});
      const open = (kind, row, intent) => {
        if (busy.value || modal.value || !canAct(kind,row)) return;
        Object.assign(form,{action:intent==="grant"?"grant":"adjust",amount:null,reason:"",model:"",expires:null,product:null,start:null});
        modal.value = {kind,row,intent,version:response.value.version,...(kind==="reconcile"
          ? {outcome:"measured",usage:"",units:null,reference:"",preview:null} : {})};
      };
      const submit = async(confirm=false) => {
        if (closed || busy.value || !modal.value) return;
        const {kind,row,version} = modal.value;
        if (!canAct(kind,row) || version!==response.value.version) {
          modal.value=null;
          return msg.warning("账户记录已变化，请重新核对后操作");
        }
        const reason = form.reason.trim();
        const settlement = kind==="retry" || kind==="reconcile" || kind==="lookup";
        if (!reason && !settlement) return msg.warning("请填写处理依据");
        const target = settlement ? row.request_id : kind==="apply" ? "" : String(row.id);
        const inspect = (term=target) => {
          modal.value=null;
          return related(settlement?"holds":"changes",term,row?.request_id);
        };
        busy.value=true;
        try {
          if (kind==="apply"){
            const payload = {target_id:props.uid,version,action:form.action,amount:form.amount,reason};
            if (modal.value.intent==="deduct") {
              if (!(form.amount>0)) return msg.warning("请输入正数金额");
              payload.amount=-form.amount;
            }
            if (form.action==="gift_plan"){
              if (!form.product) return msg.warning("请选择赠送套餐");
              Object.assign(payload,{amount:0,version_id:form.product,starts_at:form.start?Math.floor(form.start/1000):null});
            } else if (!form.amount || (form.action!=="adjust" && form.amount<0)) return msg.warning("请输入有效金额");
            if(form.action==="grant"){
              if(!form.expires || form.expires<=Date.now()) return msg.warning("请设置未来的到期时间");
              payload.expires_at=Math.floor(form.expires/1000); payload.model=form.model.trim() || null;
            }
            const result = await api("POST","/ops/funds/changes",payload);
            if (closed) return;
            P.restoreRecordIds(result,["id"]);
            if (result.state!=="pending" || !P.userIdValue(result.id)) throw Error("未收到有效的申请编号");
            msg.success("申请已提交，等待其他管理员复核");
            await inspect(String(result.id));
          } else if(kind==="lookup"){
            if (confirm!==true) return;
            const result=await api("POST","/ops/funds/lookup/"+row.id,{
              user_id:props.uid,request_id:row.request_id,confirm:true
            });
            if (closed) return;
            P.restoreRecordIds(result,["id","user_id","usage_id"]);
            if (result.id!==row.id || result.user_id!==props.uid || result.request_id!==row.request_id
                || result.outcome!=="upstream" || result.confirmed!==true || !P.userIdValue(result.usage_id)
                || ![result.actual_cost,result.paid].every(n=>Number.isFinite(n) && n>=0))
              throw Error("上游查回结果与当前请求不符");
            msg.success("已从上游查回并结算，记录 #"+result.usage_id);
            await inspect();
          } else if(kind==="reconcile"){
            const m=modal.value, revision=meterRevision;
            if (confirm!==!!m.preview) return;
            const reference=m.reference.trim(), measured=m.outcome==="measured";
            if (!reference) return msg.warning("请填写核对依据");
            const payload={user_id:props.uid,request_id:row.request_id,outcome:m.outcome,reference,confirm};
            if (measured) {
              if (!Number.isSafeInteger(m.units) || m.units<1) return msg.warning("请填写实际成功份数，须为正整数");
              if (m.units>row.units) return msg.warning("实际成功份数不能超过原请求份数");
              let usage;
              try {
                usage=JSON.parse(m.usage,(_,v)=>{
                  if (typeof v==="number" && Math.abs(v)>Number.MAX_SAFE_INTEGER) throw Error("用量超出精确范围");
                  return v;
                });
              } catch { return msg.warning("请核对上游 usage 对象的 JSON 格式和数值范围"); }
              if (!usage || typeof usage!=="object" || Array.isArray(usage) || (row.mode==="token" && !Object.keys(usage).length))
                return msg.warning("请填写有效的上游原始 usage 对象");
              Object.assign(payload,{usage,units:m.units});
            } else if (m.outcome!=="no_charge") return msg.warning("请选择核对结果");
            if (confirm) payload.expected_cost=m.preview.actual_cost;
            const result=await api("POST","/ops/funds/reconcile/"+row.id,payload);
            if (closed || modal.value!==m) return;
            P.restoreRecordIds(result,["id","user_id","usage_id"]);
            if (result.id!==row.id || result.user_id!==props.uid || result.request_id!==row.request_id
                || result.outcome!==payload.outcome || result.confirmed!==confirm || result.units!==(payload.units??0))
              throw Error("返回的核对记录与当前请求不符");
            if (!confirm) {
              if (revision!==meterRevision || !canAct(kind,row)) return;
              if (!["actual_cost","paid","input_tokens","output_tokens","units"].every(k=>Number.isFinite(result?.[k]) && result[k]>=0)
                  || (!measured && (result.actual_cost!==0 || result.paid!==0))) return msg.error("预览结果不完整，请重新核对");
              m.preview=result;
              return;
            }
            if (result?.actual_cost!==payload.expected_cost) throw Error("结算金额与预览不一致");
            if (measured) {
              if (!P.userIdValue(result.usage_id)) throw Error("未收到有效的用量编号");
              msg.success("已按核对用量结算，记录 #"+result.usage_id);
            } else msg.success("已确认不计费，预占已释放");
            await inspect();
          } else if(kind==="retry"){
            const result = await api("POST","/ops/funds/retry/"+row.id);
            if (closed) return;
            P.restoreRecordIds(result,["usage_id"]);
            if (!P.userIdValue(result.usage_id)) throw Error("未收到有效的用量编号");
            msg.success("已结算至用量记录 #"+result.usage_id);
            await inspect();
          } else {
            const result = await api("POST","/ops/funds/changes/"+row.id+"/decision",{approve:kind==="approve",note:reason});
            if (closed) return;
            if (result.state!==(kind==="approve"?"approved":"rejected")) throw Error("未收到有效的复核结果");
            msg.success(kind==="approve"?"申请已生效":"已驳回");
            await inspect();
          }
        } catch(e) {
          if (closed) return;
          if (kind==="reconcile" && modal.value) {
            modal.value.preview=null;
            if (!confirm && e.status!==409) return msg.error("预览未完成，尚未提交结算。"+e.message);
          }
          // 并发复核或写入回执丢失时只查结果，不重发申请或沿用旧确认框。
          if ((e.status===409 && kind!=="apply") || (kind==="lookup" && [400,403,422,502].includes(e.status))) {
            msg.error(e.message);
            await inspect();
          } else if (!e.status || e.status>=500) {
            msg.warning("提交结果未确认，请先核对"+(settlement?"调用结算":"资金变动")+"，避免重复操作");
            await inspect();
          } else msg.error(e.message);
        } finally { busy.value=false; }
      };
      const saveWarning = async() => {
        if (warning.value == null || warning.value < 0) return msg.warning("请输入非负金额");
        busy.value=true;
        try {
          const r=await api("PUT","/wallet/warning",{warning:warning.value});
          summary.value.warning=r.warning; msg.success(r.warning?"已保存余额预警":"已关闭余额预警");
        } catch(e) { msg.error(e.message); } finally { busy.value=false; }
      };
      return {fundsOpen:ref(false),products,cashier,staff,channels:window.BitCommerce.channels,canApply,canReview,view,views,input,show,page,loading,error,reload,
        walletViews,walletSearch,query,search,related,previous,backToRecords,missingMeter,remoteBlocked,refreshMeter,
        remoteAdmin:canReview && props.manage,
        data:response,bal:summary,actions,busy,modal,form,open,submit,warning,saveWarning,
        actionNames,stateNames,MODE,reasonOf,fmt,usd:usdDetail,absTime,callLink,matchedRequest,copy,
        dialogTitles:{apply:"新建资金申请",approve:"通过申请",reject:"驳回申请",retry:"恢复结算",reconcile:"核对用量",lookup:"从上游查回并结算"},
        orderUnit:r=>r.pay_amount_mao!=null?"毛":r.pay_amount_cny!=null?"CNY":(["balance","mock"].includes(r.provider)?"USD":null),
        day:t=>new Date((t+28800)*1000).toISOString().slice(5,10),
        pageTo:n=>{page.value=n;expanded="";return reload();}};
    },
    template:`
<Load :loading="loading" :error="error" :on-retry="reload">
<div v-if="bal" class="ops-stack wallet-body">
  <checkout v-if="!staff" ref="cashier" @changed="reload(true)"/>
  <div v-if="staff" class="heading-line">
  <h2 class="console-section-title">账户 #{{uid}}</h2>
  <n-button v-if="canApply" type="primary" :disabled="loading || busy" @click="open('apply')">新建资金申请</n-button>
</div>
<MetricSection label="账户余额" :items="[
  {label:'可用余额',icon:'wallet',value:usd(bal.available)},
  {label:'在途预占',icon:'clock',value:usd(bal.reserved)},
  {label:'可用赠款',icon:'gift',value:usd(bal.gift_available)},
  {label:'已冻结',icon:'shield',value:usd(bal.frozen),sub:bal.after_sales?'含售后冻结 '+usd(bal.after_sales):''}
]"/>
${meterNotice}
<n-alert type="error" v-if="bal.debt>1e-12">当前欠费 {{usd(bal.debt)}}。余额计费的调用按实际费用全额结算，可能超过预占金额。<template v-if="!bal.meter_pending">补足欠费并留有可用余额后可继续按余额调用。</template></n-alert>
<n-alert type="warning" v-else-if="!bal.meter_pending && !staff && bal.warning && bal.available<=bal.warning">
  可用余额已达到预警线 {{usd(bal.warning)}}。<n-button text @click="fundsOpen=true">调整预警</n-button>
</n-alert>
<n-alert type="warning" v-if="Math.abs(bal.difference)>1e-8">账面余额与累计流水相差 {{usd(bal.difference)}}，请核对历史入账。</n-alert>
<n-alert type="warning" v-if="bal.pending">
  {{bal.pending}} 笔待补结算　<n-button text @click="show('pending')">查看</n-button>
</n-alert>
<slot/>
<n-drawer v-model:show="fundsOpen" placement="right" width="min(480px,100vw)">
  <n-drawer-content class="wallet-funds" :title="staff?'资金明细':'资金明细与预警'" closable>
    <div class="ops-stack">
      ${meterNotice}
      <form v-if="!staff" class="wallet-warning" @submit.prevent="saveWarning">
        <label for="wallet-warning">余额预警</label>
        <n-input-number v-model:value="warning" :input-props="{id:'wallet-warning'}" :min="0" :show-button="false" placeholder="0 关闭">
          <template #suffix>USD</template>
        </n-input-number>
        <n-button attr-type="submit" :loading="busy" :disabled="warning===bal.warning">保存预警</n-button>
        <span>余额低于或等于此金额时在钱包内提醒，设为 0 关闭。</span>
      </form>
      <div class="heading-line">
        <h3>资金构成 · USD</h3>
        <InfoTip text="适用的专项赠款优先抵扣。线下充值和管理员赠送的额度直接计入余额。只有可核实的充值订单计入实付本金。"/>
      </div>
      <div class="funds-list">
        <div><span>账面余额</span><b>{{usd(bal.balance)}}</b></div>
        <div><span>账本合计</span><b>{{usd(bal.ledger_balance)}}</b></div>
        <div v-if="!staff"><span>未消费实付本金</span><b>{{usd(bal.principal)}}</b></div>
        <div v-if="!staff"><span>当前可退本金</span><b>{{usd(bal.refundable)}}</b></div>
        <div><span>专项赠款</span><b>{{usd(bal.gifts)}}</b></div>
        <div v-if="bal.gift_reserved"><span>赠款已预占</span><b>{{usd(bal.gift_reserved)}}</b></div>
        <div v-if="!staff"><span>其他不可退余额</span><b>{{usd(bal.other)}}</b></div>
        <div><span>当前欠费</span><b>{{usd(bal.debt)}}</b></div>
        <div><span>累计充值到账</span><b>{{usd(bal.recharged)}}</b></div>
        <div><span>管理员累计赠送</span><b>{{usd(bal.admin_gift)}}</b></div>
        <div><span>累计发放专项赠款</span><b>{{usd(bal.granted)}}</b></div>
        <div><span>累计补偿</span><b>{{usd(bal.compensated)}}</b></div>
        <div><span>累计支出</span><b>{{usd(bal.total_spent)}}</b></div>
        <slot name="extra"/>
      </div>
      <div class="record-actions">
        <n-button v-if="bal.manual_frozen" @click="fundsOpen=false;show('changes')">查看手工冻结</n-button>
        <a v-if="!staff && bal.after_sales" href="#/support?kind=refund">售后冻结 {{usd(bal.after_sales)}}</a>
        <a v-if="!staff && bal.refundable" href="#/support?kind=refund&create=1">提交退款工单</a>
        <a v-if="!staff && !bal.verified_history" href="#/support?kind=ticket&create=1">历史流水不连续，申请人工核对</a>
      </div>
      <h3>已完成订单实付（有凭据）</h3>
      <div class="funds-list">
        <div><span>人民币</span><b>{{bal.receipts.cny==null?'—':'¥'+fmt(bal.receipts.cny,2)}}</b></div>
        <div v-if="bal.receipts.mao!=null"><span>历史实收</span><b>{{bal.receipts.mao}} 毛</b></div>
      </div>
    </div>
  </n-drawer-content>
</n-drawer>
<n-alert v-if="!bal.meter_pending && bal.unbounded_active" type="info">原生请求正在生成，未设置可执行的输出上限。此钱包暂不可用于其他扣款，结算后按实耗更新可用余额。</n-alert>
<n-alert v-else-if="!bal.meter_pending && bal.reservation_shortfall>1e-12" type="warning">在途费用超出可用现金 {{usd(bal.reservation_shortfall)}}，暂缓使用余额和赠款。请在调用结算中核对待结算记录。</n-alert>
<RecordPanel title="账户记录">
  <template #tools>
    <div class="record-actions">
      <n-button size="small" @click="fundsOpen=true">{{staff?'资金明细':'资金明细与预警'}}</n-button>
      <RefreshButton :loading="loading" aria-label="刷新账户" @refresh="reload(true)"/>
    </div>
  </template>
  <div class="wallet-records ops-panel">
    <RubberSegment class="wallet-tabs" label="账户记录" :value="view" :options="views" @update:value="show"/>

    <div v-if="previous" class="ops-line">
      <n-button size="small" secondary :disabled="loading" @click="backToRecords">← 返回{{walletViews[previous.key]}} · 第 {{previous.number}} 页</n-button>
    </div>
    <div v-if="walletSearch[view]" class="wallet-search">
      <LookupInput :key="view" v-model:value="input" :submitted-value="query" :placeholder="walletSearch[view]" @search="search"/>
      <n-button v-if="query" size="small" @click="search('')">查看全部</n-button>
    </div>
    <p v-if="loading" role="status">正在查询账户记录…</p>
    <template v-else-if="view==='trend'">
      <p class="console-section-note">北京时间，按实际发生日汇总。预占和释放不会改变账面余额。</p>
      <div class="wallet-scroll"><table class="wallet-trend"><thead><tr><th>日期</th><th>预占</th><th>释放</th><th>调用实扣</th><th>账本净变动</th></tr></thead>
        <tbody><tr v-for="t in bal.trend" :key="t.day"><td>{{day(t.day)}}</td><td>{{usd(t.reserved)}}</td>
        <td>{{usd(t.released)}}</td><td>{{usd(t.paid)}}</td><td>{{usd(t.net)}}</td></tr></tbody></table></div>
    </template>
    <n-empty v-else-if="!data.total" class="wallet-empty" :description="query?'未找到匹配的记录':'暂无记录'"/>
    <template v-else-if="view==='holds'||view==='pending'||view==='missing'">
      <details class="ops-detail" v-for="r in data.items" :key="r.id" :open="!!matchedRequest && r.request_id===matchedRequest">
        <summary><div class="ops-row">

          <div><strong>{{r.model}}</strong><p>{{absTime(r.created_at)}}</p></div>
          <div v-if="missingMeter(r) || (r.state==='pending' && r.remote_recovered===1)">预占 {{usd(r.reserved)}}</div>
          <div v-else-if="r.subscription_source==='subscription'">套餐消耗 {{usd(r.state==='settled'?r.rated:0)}}</div>
          <div v-else><b>余额实扣 {{usd(r.paid)}}</b>
            <p v-if="r.debt_increase>1e-12">本次新增欠费 {{usd(r.debt_increase)}}</p>
            <p v-else-if="r.debt>1e-12">当时欠费 {{usd(r.debt)}}</p>
          </div>
          <n-tag v-if="remoteBlocked(r)" size="small" :type="remoteAdmin && r.remote_conflict===1?'error':'warning'">
            {{remoteAdmin?(r.remote_conflict===1?'远程凭据冲突':'等待远程核验'):'待管理员核对'}}
          </n-tag>
          <n-tag v-else-if="missingMeter(r)" size="small" type="warning">计量缺失</n-tag>
          <n-tag v-else size="small" :type="r.state==='pending'?'warning':r.state==='settled'?'success':'default'">
            {{r.state==='pending'?'待补结算':stateNames[r.state]}}</n-tag>
        </div></summary>
        <div class="ops-inset">
          <p>请求 {{r.request_id}}</p>
          <n-alert v-if="remoteBlocked(r)" :type="remoteAdmin && r.remote_conflict===1?'error':'warning'">
            <template v-if="!remoteAdmin">此笔用量待核对，请联系管理员并提供请求编号。请勿重复发起请求。</template>
            <template v-else>
              <template v-if="r.remote_conflict===1">远程计量凭据与原请求不匹配。请检查原始凭据和部署密钥，解决冲突前不可补扣。</template>
              <template v-else>系统正在核验远程仓中的计量凭据。为避免重复结算，暂不能手动核对或从上游查回。</template>
              <n-button size="small" secondary :loading="loading" @click="refreshMeter(r)">刷新核验状态</n-button>
            </template>
          </n-alert>
          <p v-else-if="r.remote_recovered===1 && ['pending','settled'].includes(r.state)">
            <b>{{remoteAdmin?'主库已接收完整的远程计量凭据':'计量记录已恢复'}}</b> · {{r.state==='pending'?'等待结算':'已结算'}}
          </p>
          <NativeProgress v-if="r.native_progress" :progress="r.native_progress"/>
          <p v-if="r.subscription_id">订阅 #{{r.subscription_id}} · {{r.subscription_source==='subscription'?'套餐内':'超额按量'}}</p>
          <p v-if="r.state==='legacy'">无历史预占数据</p>
          <p v-else-if="r.subscription_source==='subscription'">余额实扣 {{usd(r.paid)}}</p>
          <p v-else>预占 {{usd(r.reserved)}} · 释放 {{usd(r.released)}}</p>
          <div v-if="r.debt>1e-12 || r.debt_increase>1e-12">
            <p>本次按实际费用全额结算。<span v-if="r.debt_increase!=null">本次新增欠费 {{usd(r.debt_increase)}}。</span><span v-if="r.debt!=null">结算后账户欠费 {{usd(r.debt)}}。</span></p>
            <div class="ops-line">
              <b v-if="bal.debt!=null">{{bal.debt>1e-12?'当前欠费 '+usd(bal.debt):'当前无欠费'}}</b>
              <n-button size="tiny" secondary @click="related('ledger','',r.request_id)">核对余额流水</n-button>
            </div>
          </div>
          <b v-if="r.state!=='legacy'">{{MODE[r.mode]}} · 预估 {{usd(r.estimate)}} · 倍率 {{r.multiplier}}</b>
          <p v-if="r.image_input_price!=null">每百万 Token 文字输入 {{usd(r.input_price)}} · 图片输入 {{usd(r.image_input_price)}} · 图片输出 {{usd(r.output_price)}} · 文字缓存读 {{usd(r.cache_read_price)}} · 图片缓存读 {{usd(r.image_cache_read_price)}}</p>
          <p v-else-if="r.mode==='token' && r.state!=='legacy'">输入估算 {{r.input_estimate}}，
            <template v-if="r.unbounded_native">输出预估 {{r.output_estimate}} Token，原生请求没有可执行的输出上限<span v-if="r.ignored_output_limit">（上限参数 {{r.ignored_output_limit}}，站点预估 {{r.default_output_tokens}}，取较大值）</span></template>
            <template v-else-if="r.default_output_tokens!=null">默认输出预估 {{r.output_estimate}} Token<span v-if="r.units>1">（每份 {{r.default_output_tokens}} × {{r.units}} 份）</span></template>
            <template v-else-if="r.output_limit!=null">预占采用的输出上限 {{r.output_limit}} Token</template>
            <template v-else>本次仅预估输入</template>。
            基础输入 / 输出单价 {{usd(r.input_price)}} / {{usd(r.output_price)}} 每百万 Token。</p>
          <p v-else-if="r.mode==='per_request' && r.state!=='legacy'">预占 {{r.units}} 份 × {{usd(r.unit_price)}}<span v-if="r.actual_units!=null"> · 实际 {{r.actual_units}} 份</span></p>
          <p v-if="r.cache_write_1h_tokens>0">1 小时缓存写入 {{r.cache_write_1h_tokens}} Token · {{usd(r.cache_write_1h_price)}} / 百万 Token</p>
          <p v-if="r.cache_switch_subsidy>0">补贴前费用 {{usd(r.before_subsidy_cost)}} · 切号缓存补贴 {{usd(-r.cache_switch_subsidy)}}</p>
          <p>原价 {{usd(r.original)}} · {{r.cache_switch_subsidy>0?'补贴后':'折算'}} {{usd(r.rated)}} · 赠款抵扣 {{usd(r.gift_used)}}
            <span v-for="a in r.batches" :key="a.id"> · <n-button text type="primary" size="tiny"
              @click="related('grants',String(a.id),r.request_id)">批次 #{{a.id}}</n-button> {{usd(a.spent)}}</span></p>
          <p v-if="r.state==='pending' && !remoteBlocked(r)">已保存计量 · 输入 {{r.input_tokens}} / 输出 {{r.output_tokens}} · 待扣 {{usd(r.policy==='balance'?r.rated:0)}}</p>
          <p v-if="r.usage_id">用量 #{{r.usage_id}} · 输入 {{r.input_tokens}} / 输出 {{r.output_tokens}} ·
            {{r.reconciliation_outcome==='upstream'?'上游查回':({upstream:'上游计量',manual:'人工核对上游用量',estimate:'本站估算',per_request:'按次',none:'未计量'})[r.token_source]||'来源未知'}} · {{absTime(r.settled_at||r.created_at)}}</p>
          <p v-if="r.released_at">{{absTime(r.released_at)}} · {{({no_usage:'无用量释放',restart:'服务重启释放',settlement:'结算差额',no_charge:'无扣款',manual_no_charge:'核实不计费，已释放预占'})[r.release_reason]}}
            {{r.settled_at && ['restart','no_usage'].includes(r.release_reason)?' · 迟到用量已结算':''}}</p>
          <p v-if="r.reconciliation_outcome==='upstream'">已按上游查回的用量结算<span v-if="staff && r.recovered_by"> · 发起人 #{{r.recovered_by}}</span></p>
          <p v-else-if="['measured','no_charge'].includes(r.reconciliation_outcome)">管理员<span v-if="r.recovered_by"> #{{r.recovered_by}}</span>{{r.reconciliation_outcome==='measured'?' 已核对用量并结算':' 已核实不计费'}}</p>
          <p v-else-if="r.recovered_by===0 && r.state==='settled' && r.remote_recovered!==1">系统已自动恢复结算</p>
          <p v-else-if="r.recovered_by">由管理员 #{{r.recovered_by}} 恢复</p>
          <div class="ops-line">
            <a class="console-text-link" v-if="callLink(r)" :href="callLink(r)">查看调用日志</a>
            <a class="console-text-link" v-if="r.usage_id && r.request_id && !staff" :href="'#/support?kind=dispute&create=1&request_id='+encodeURIComponent(r.request_id)">提出计费争议</a>
            <n-button v-if="r.request_id" size="tiny" secondary @click="copy(r.request_id)">复制请求编号</n-button>
            <template v-if="canReview && !remoteBlocked(r) && missingMeter(r)">
              <n-button v-if="r.meter_lookup===1" size="small" type="primary" @click="open('lookup',r)">从上游查回并结算</n-button>
              <n-button size="small" :type="r.meter_lookup===1?'default':'primary'" @click="open('reconcile',r)">核对用量</n-button>
            </template>
            <n-button v-if="canReview && !remoteBlocked(r) && r.state==='pending'" size="small" type="primary" @click="open('retry',r)">恢复结算</n-button>
          </div>
        </div>
      </details>
    </template>
    <template v-else-if="view==='ledger'">
      <div class="ops-row" v-for="r in data.items" :key="r.id">
        <div><b>{{reasonOf(r.reason)[1]}} · #{{r.id}}</b><p>{{absTime(r.created_at)}}</p><p v-if="r.request_id">请求 {{r.request_id}}</p><p v-if="r.out_trade_no">订单 {{r.out_trade_no}}</p>
          <p v-if="r.seat_user_id">团队席位 · 使用人 #{{r.seat_user_id}}</p></div>
        <div><b>{{r.amount>0?'+':''}}{{usd(r.amount)}}</b><p>变动后 {{usd(r.balance_after)}}</p></div>
        <div class="ops-line">
          <a v-if="callLink(r)" class="console-text-link" :href="callLink(r)">查看调用日志</a>
          <n-button v-if="r.request_id" size="small" @click="related('holds',r.request_id)">结算详情</n-button>
          <a class="console-text-link" v-if="r.case_id && !staff && ['refund','usage_correction'].includes(r.reason)" :href="'#/support?id='+r.case_id">售后 #{{r.case_id}}</a>
          <a class="console-text-link" v-if="r.request_id && !staff && r.reason==='usage'" :href="'#/support?kind=ticket&create=1&request_id='+encodeURIComponent(r.request_id)">咨询账单</a>
          <n-button v-if="r.out_trade_no" size="small" @click="related('orders',r.out_trade_no)">查看订单</n-button>
          <n-button v-if="r.change_id" size="small" @click="related('changes',String(r.change_id))">申请 #{{r.change_id}}</n-button>
          <n-button v-if="r.grant_id" size="small" @click="related('grants',String(r.grant_id))">赠款 #{{r.grant_id}}</n-button>
        </div>
      </div>
    </template>
    <template v-else-if="view==='orders'">
      <div class="ops-row" v-for="r in data.items" :key="r.id">
        <div><b>#{{r.id}} · {{r.name||(r.version_id?'订阅':'充值余额')}} {{r.version_id?'· 版本 #'+r.version_id:''}}</b><p>{{r.out_trade_no}}</p>
          <p v-if="r.seat_user_id">团队席位 · 使用人 #{{r.seat_user_id}}</p>
          <p v-if="staff && r.payment_trade_no">渠道交易号 {{r.payment_trade_no}}</p>
          <p>{{absTime(r.created_at)}} · {{channels[r.provider]||r.provider}}</p>
          <p v-if="r.paid_at">{{absTime(r.paid_at)}} 已收款</p><p v-if="r.completed_at">{{absTime(r.completed_at)}} 已完成</p>
          <p v-if="r.status==='pending' && r.expires_at">{{absTime(r.expires_at)}} 过期</p></div>
        <div>{{usd(r.amount)}}<p>应付 {{orderUnit(r)?(r.pay_amount_mao??r.pay_amount_cny??r.amount)+' '+orderUnit(r):'—'}}</p>
          <p>实付 {{r.pay_amount!=null && orderUnit(r)?r.pay_amount+' '+orderUnit(r):'—'}}</p></div>
        <div>
          <p v-if="!staff && r.refundable!=null && !r.version_id">可退 {{usd(r.refundable)}} · 已退或扣回 {{usd(r.refunded)}}</p>
          <p v-if="!staff && r.lock">{{({refund:'退款',invoice:'发票',chargeback:'拒付'})[r.lock]}}占用中</p>
          <n-tag size="small">{{r.status==='pending'?'待支付':r.status==='completed'&&r.version_id?'已开通':stateNames[r.status]||r.status}}</n-tag>
          <div v-if="!staff" class="ops-line">
            <n-button v-if="r.status==='pending' && r.resumable" type="primary" size="tiny" @click="cashier.act(r,'resume')">继续支付</n-button>
            <n-button v-if="['pending','failed','expired','paid','recharging'].includes(r.status)" size="tiny" @click="cashier.act(r,'query')">查单</n-button>
            <n-popconfirm v-if="r.status==='pending'" v-bind="$dangerConfirm" @positive-click="cashier.act(r,'cancel')">
              <template #trigger><n-button size="tiny">取消订单</n-button></template>确认尚未支付？取消后收到款项需人工核对。</n-popconfirm>
            <a class="console-text-link" v-if="r.seat_user_id && $site.features.teams!==false" href="#/orgs">查看团队</a>
            <a class="console-text-link" v-else-if="r.status==='completed' && r.version_id" href="#/subscriptions?history=1">查看订阅</a>
            <a class="console-text-link" :href="'#/support?kind=ticket&create=1&order_no='+encodeURIComponent(r.out_trade_no)">提交工单</a>
            <a v-if="r.lock==='invoice'" class="console-text-link" :href="'#/invoice?history=1&q='+encodeURIComponent(r.out_trade_no)">查看发票记录</a>
            <a v-else-if="r.refunded || r.lock" class="console-text-link" :href="'#/support?q='+encodeURIComponent(r.out_trade_no)">查看售后记录</a>
            <a v-if="r.refundable>0" class="console-text-link" :href="'#/support?kind=refund&create=1&order_no='+encodeURIComponent(r.out_trade_no)">申请退款</a>
            <a v-if="r.billable>0 && $site.features.invoices!==false" class="console-text-link" :href="'#/invoice?create=1&order_no='+encodeURIComponent(r.out_trade_no)">开票</a>
          </div></div>
      </div>
    </template>
    <template v-else-if="view==='grants'">
      <div class="ops-row" v-for="r in data.items" :key="r.id">
        <div><b>批次 #{{r.id}} · {{r.model||'全部模型'}}</b><p>{{r.reason}} · 流水 #{{r.ledger_id}}</p></div>
        <div>发放 {{usd(r.amount)}}<p>已抵扣 {{usd(r.spent)}}</p></div>
        <div><b>剩余 {{usd(r.remaining)}}</b><p>{{absTime(r.expires_at)}} 到期</p></div>
      </div>
    </template>
    <template v-else-if="view==='changes'">
      <div class="ops-row" v-for="r in data.items" :key="r.id">
        <div><b>#{{r.id}} · {{actionNames[r.action]}} {{usd(r.amount)}}</b><p>{{r.reason}}</p>
          <p v-if="r.gift">{{r.gift.name}} · 版本 #{{r.gift.version_id}} · {{r.gift.starts_at?absTime(r.gift.starts_at):'通过后生效'}}</p>
          <p v-if="r.expires_at">{{r.model||'全部模型'}} · {{absTime(r.expires_at)}} 到期</p>
          <p><span v-if="staff">申请人 #{{r.actor}} · </span>{{absTime(r.created_at)}}</p></div>
        <div>{{stateNames[r.state]}} <span v-if="r.ledger_id">· 流水 #{{r.ledger_id}}</span>
          <p v-if="r.reviewed_at">{{absTime(r.reviewed_at)}}</p><p v-if="r.reviewer">复核人 #{{r.reviewer}} · {{r.decision}}</p></div>
        <div class="ops-line" v-if="canReview && r.state==='pending' && actor!==r.actor && actor!==uid">
          <n-button size="small" @click="open('reject',r)">驳回</n-button>
          <n-button size="small" type="primary" @click="open('approve',r)">复核</n-button>
        </div>
      </div>
    </template>
    <div v-if="!loading && view!=='trend' && data.total" class="ops-line ops-footer">
      <span>共 {{data.total}} 条 · 第 {{page}} 页</span>
      <n-button size="small" :disabled="page===1" @click="pageTo(page-1)">上一页</n-button>
      <n-button size="small" :disabled="page*20>=data.total" @click="pageTo(page+1)">下一页</n-button>
    </div>
  </div>
  </RecordPanel>
  <n-modal v-if="modal" :show="true" preset="card" style="width:min(490px,94vw)"
    :title="modal.intent==='deduct'?'申请扣款':modal.intent==='grant'?'申请赠额':dialogTitles[modal.kind]" :mask-closable="false" @close="!busy && (modal=null)">
    <form class="ops-stack" @submit.prevent="submit()">
      <div class="ops-inset">个人账户 #{{uid}} · USD<p>可用 {{usd(bal.available)}} · 已冻结 {{usd(bal.frozen)}}</p></div>
      <div v-if="['lookup','reconcile'].includes(modal.kind)" class="ops-inset">
        请求 {{modal.row.request_id}}
        <p>{{modal.row.model}} · {{MODE[modal.row.mode]}} · 原请求 {{modal.row.units}} 份 · 原预占 {{usd(modal.row.reserved)}} · {{absTime(modal.row.created_at)}}</p>
      </div>
      <NativeProgress v-if="modal.kind==='reconcile' && modal.row.native_progress" :progress="modal.row.native_progress"/>
      <template v-if="modal.kind==='apply'">
        <label v-if="!modal.intent">变动类型<n-select v-model:value="form.action" :options="actions"/></label>
        <template v-if="form.action==='gift_plan'">
          <label>赠送套餐<n-select v-model:value="form.product" :options="products" placeholder="选择已发布版本"/></label>
          <label>开始时间（留空则复核通过后立即生效）<n-date-picker v-model:value="form.start" type="datetime" clearable/></label>
        </template>
        <label v-else>金额（USD）<n-input-number v-model:value="form.amount" :show-button="false" :precision="8"
          :min="modal.intent ? 0 : undefined" :placeholder="!modal.intent && form.action==='adjust'?'增加填正数，扣减填负数':'请输入正数'"/></label>
        <template v-if="form.action==='grant'">
          <label>适用模型<n-input v-model:value="form.model" placeholder="完整模型 ID，留空适用全部模型"/></label>
          <label>有效期至（本地时间）<n-date-picker v-model:value="form.expires" type="datetime"/></label>
        </template>
        <span>需其他管理员复核通过后生效。</span>
      </template>
      <n-alert v-else-if="modal.kind==='lookup'" type="warning">
        确认后将查询上游记录，查到完整用量即按原报价结算，实际费用可能超过预占金额。查不到完整用量时请手动核对。
      </n-alert>
      <template v-else-if="modal.kind==='reconcile'">
        <div>
          <b>核对结果</b>
          <n-radio-group aria-label="核对结果" v-model:value="modal.outcome" :disabled="busy" class="ops-line">
            <n-radio value="measured">按实测用量结算</n-radio>
            <n-radio value="no_charge">已核实不计费</n-radio>
          </n-radio-group>
        </div>
        <template v-if="modal.outcome==='measured'">
          <label>上游原始 usage 对象
            <n-input type="textarea" v-model:value="modal.usage" :disabled="busy" :rows="3" placeholder="只粘贴 usage 对象，不含请求正文和密钥"/>
            <small v-if="['per_request','free'].includes(modal.row.mode)">仅在没有 Token 配额且上游未返回用量时可填 {}。</small>
          </label>
          <label>实际成功份数
            <n-input-number v-model:value="modal.units" :disabled="busy" :show-button="false" placeholder="根据上游记录填写正整数"/>
          </label>
        </template>
        <n-alert v-else type="warning">仅在上游记录证实未产生费用时选择。确认后会释放本次预占。</n-alert>
        <label>核对依据
          <n-input type="textarea" v-model:value="modal.reference" :disabled="busy" :rows="2" :maxlength="500" placeholder="填写上游记录编号和核对结论，不含敏感信息"/>
        </label>
        <div v-if="modal.preview" class="ops-inset" role="status">
          <b>结算预览 · 应计 {{usd(modal.preview.actual_cost)}} · 余额扣款 {{usd(modal.preview.paid)}}</b>
          <p>输入 {{modal.preview.input_tokens}} · 输出 {{modal.preview.output_tokens}} Token · 成功 {{modal.preview.units}} 份</p>
          <p>请核对账户、请求和费用。修改任一项后需重新预览。</p>
        </div>
      </template>
      <div v-else-if="modal.kind==='retry'" class="ops-inset">请求 {{modal.row.request_id}}
        <p>按已保存的用量与原报价恢复结算。原预占 {{usd(modal.row.reserved)}}，待扣 {{usd(modal.row.policy==='balance'?modal.row.rated:0)}}。</p></div>
      <div v-else class="ops-inset">申请 #{{modal.row.id}} · {{actionNames[modal.row.action]}} {{usd(modal.row.amount)}}
        <p>{{modal.row.reason}}</p>
        <p v-if="modal.row.gift">{{modal.row.gift.name}} · 版本 #{{modal.row.gift.version_id}} · {{modal.row.gift.starts_at?absTime(modal.row.gift.starts_at):'通过后生效'}}</p><p v-if="modal.row.expires_at">{{modal.row.model||'全部模型'}} · {{absTime(modal.row.expires_at)}} 到期</p></div>
      <label v-if="!['retry','reconcile','lookup'].includes(modal.kind)">处理依据<n-input type="textarea" v-model:value="form.reason" :maxlength="300"
        :rows="2" :placeholder="modal.kind==='apply'?'通过后持有人可见，请勿填写敏感信息':'填写复核意见'"/></label>
      <div class="ops-line"><n-button :disabled="busy" @click="modal=null">取消</n-button>
        <n-button v-if="modal.kind==='lookup'" attr-type="button" type="primary" :loading="busy" @click="submit(true)">确认查回并结算</n-button>
        <n-button v-else-if="modal.kind==='reconcile' && modal.preview" attr-type="button" type="primary" :loading="busy" @click="submit(true)">
          {{modal.outcome==='measured'?'确认结算':'确认不计费'}}
        </n-button>
        <n-button v-else attr-type="submit" type="primary" :loading="busy">{{modal.kind==='reconcile'?'预览结算':modal.kind==='apply'?'提交申请':dialogTitles[modal.kind]}}</n-button></div>
    </form>
  </n-modal>
</div>
</Load>`,
  };

  const Funds = {
    props:["permissions","tab","manage"], components:{Statement, Load},
    setup(){
      const target=routeParams(), view=target.get("view");
      const selected = ref(P.userIdValue(target.get("uid")));
      const invalidTarget=ref(target.has("uid") && !selected.value);
      const requestedQueue=target.get("queue");
      const queue = ref(["pending","missing"].includes(view)?view:["debt","missing"].includes(requestedQueue)?requestedQueue:"all");
      const q = ref(""), page = ref(1), d = ref({});
      const byId=["changes","grants"].includes(view);
      const rid=ref(byId?"":target.get("request_id")?.trim()||"");
      const initialView=byId||["pending","missing"].includes(view)?view:!view && queue.value==="missing"?"missing":"holds";
      const reference=byId?target.get("id")||"":rid.value;
      const queues = choiceList({all:"全部账户",debt:"有欠费",changes:"有待复核申请",pending:"有待补结算",missing:"计量缺失"});
      const filter = reactive({q:"",request_id:rid.value,queue:queue.value});
      const direct=ref(!!selected.value);
      const initialAction=ref(selected.value ? target.get("action") : null);
      const f = useFetch(
        () => api("GET","/ops/funds"+qs({...filter,...(direct.value?{q:"#"+selected.value}:{}),offset:(page.value-1)*20})),
        result => {
          if (adjustWalletPage(page,result)) return f.reload();
          P.restoreRecordIds(result, ["actor"]);
          for (const row of result.items) P.restoreRecordIds(row, ["id"]);
          d.value = result;
        }, !invalidTarget.value
      );
      const search = () => {
        const next={q:q.value.trim(),request_id:rid.value.trim(),queue:queue.value};
        if (next.q!==filter.q || next.request_id!==filter.request_id || next.queue!==filter.queue) page.value=1;
        Object.assign(filter,next);
        selected.value=null; return f.reload();
      };
      const open = uid => {
        if (!f.loading.value && !f.error.value && d.value.items.some(r=>r.id===uid)) selected.value=uid;
      };
      const back = ()=>{ selected.value=null; f.reload(); };
      return {...f,d,selected,invalidTarget,direct,q,rid,queue,queues,filter,search,open,back,page,initialAction,usd:usdDetail,
        initial:()=>direct.value?initialView:["changes","pending","missing"].includes(filter.queue)?filter.queue:"holds",
        request:()=>direct.value?reference:filter.queue==="changes"?"":filter.request_id||"", pageTo:n=>{page.value=n;f.reload();}};
    },
    template:`
<n-alert v-if="invalidTarget" type="error">钱包账户编号无效。<a class="console-text-link" href="#/ops?tab=finance">返回订单管理</a></n-alert>
<Load v-else :loading="loading" :error="error" :on-retry="reload">
  <div class="ops-stack">
    <section v-if="!selected" class="console-panel ops-panel">
      <form class="ops-line wallet-search" @submit.prevent="search">
        <LookupInput v-model:value="q" :submitted-value="filter.q" placeholder="账户 ID、邮箱或昵称" @search="search"/>
        <LookupInput v-model:value="rid" :submitted-value="filter.request_id" placeholder="完整请求编号" @search="search"/>
        <n-select :value="queue" :options="queues" @update:value="v=>{queue=v;search()}"/>
        <RefreshButton :loading="loading" @refresh="search"/>
      </form>
      <n-empty class="wallet-empty" v-if="!d.total" description="未找到匹配的账户"/>
      <div v-for="r in d.items" :key="r.id" class="ops-row">
        <div><b>#{{r.id}} · {{r.email}}</b><p>{{r.status==='active'?'启用':'停用'}}</p>
          <strong v-if="r.debt>1e-12">当前欠费 {{usd(r.debt)}}</strong>
        </div>
        <div>待复核 {{r.changes}} 笔</div><div>待补结算 {{r.pending}} 笔<p v-if="r.missing">计量缺失 {{r.missing}} 笔</p></div>
        <n-button size="small" :disabled="loading" @click="open(r.id)">查看钱包</n-button>
      </div>
      <div v-if="d.total" class="ops-line ops-footer">
        共 {{d.total}} 个账户 · 第 {{page}} 页
        <n-button size="small" :disabled="loading || page===1" @click="pageTo(page-1)">上一页</n-button>
        <n-button size="small" :disabled="loading || page*20>=d.total" @click="pageTo(page+1)">下一页</n-button>
      </div>
    </section>
    <template v-else-if="d.actor">
      <div><a v-if="direct" class="console-text-link" href="#/ops?tab=finance">返回订单管理</a>
        <n-button v-else secondary size="small" @click="back">← 返回账户列表</n-button></div>
      <Statement :uid="selected" :actor="d.actor" :permissions="permissions" :manage="manage" :initial="initial()" :request-id="request()" :initial-action="initialAction"/>
    </template>
  </div>
</Load>`,
  };

  const Redeem = {
    props:["available"],
    components:{Load},
    setup() {
      const code=ref(""), busy=ref(false), result=ref(""), page=ref(1);
      const items=ref([]), total=ref(0);
      const {signal,currentSession}=P.usePageSession();
      const records=useFetch(() => api("GET","/wallet?view=redemptions&offset="+(page.value-1)*20,undefined,{signal}),
        data=>{items.value=data.items;total.value=data.total;});
      function pageTo(n){page.value=n;return records.reload();}
      async function applyCode(){
        const value=code.value.trim();
        if(!value || busy.value || !currentSession()) return;
        busy.value=true;
        result.value="";
        try{
          const data=await api("POST","/redeem",{code:value},{signal});
          if(!currentSession()) return;
          code.value="";
          result.value="已兑换 "+usdDetail(data.value)+"，当前余额 "+usdDetail(data.balance);
          window.dispatchEvent(new CustomEvent("bitapi:balance-changed"));
          await pageTo(1);
        }catch(e){if(currentSession()) msg.error(e.message);}
        finally{busy.value=false;}
      }
      return {...records,code,busy,result,items,total,page,pageTo,applyCode,absTime,usdDetail};
    },
    template:`
<div class="ops-stack">
  <section class="console-panel credit-page">
    <header><div><span>可用余额</span><strong>{{usdDetail(available)}}</strong></div>
      <a v-if="$site.features.recharge!==false" class="console-text-link" href="#/recharge">在线充值</a>
    </header>
    <form class="credit-form" @submit.prevent="applyCode">
      <div><h3>兑换码</h3>
        <div class="credit-entry">
          <n-input v-model:value="code" :disabled="busy" clearable placeholder="输入兑换码"
            :input-props="{'aria-label':'兑换码',autocomplete:'off',spellcheck:false}"/>
          <n-button attr-type="submit" type="primary" :disabled="!code.trim()" :loading="busy">兑换到余额</n-button>
        </div>
      </div>
      <n-alert v-if="result" type="success" role="status">{{result}}</n-alert>
    </form>
  </section>
  <section class="console-panel credit-page">
    <header><h3>兑换记录</h3><n-button size="small" :loading="loading" @click="reload">刷新记录</n-button></header>
    <Load :loading="loading" :error="error" :on-retry="reload">
      <n-empty v-if="!items.length" class="credit-closed" description="暂无兑换记录"/>
      <div v-else class="credit-scroll"><table>
        <thead><tr><th>流水编号</th><th>兑换时间</th><th>兑换金额</th><th>兑换后余额</th></tr></thead>
        <tbody><tr v-for="row in items" :key="row.id_str||row.id">
          <td>#{{row.id_str||row.id}}</td><td>{{absTime(row.created_at)}}</td>
          <td>{{usdDetail(row.amount)}}</td><td>{{usdDetail(row.balance_after)}}</td>
        </tr></tbody>
      </table></div>
      <n-pagination v-if="total>20" :page="page" :page-size="20" :item-count="total" :page-slot="5" @update:page="pageTo"/>
    </Load>
  </section>
</div>`,
  };

  const RankMedal = {
    props: ["place","slotId"],
    template: `
<svg class="rank-medal" viewBox="0 0 132 152" aria-hidden="true">
  <defs>
    <linearGradient :id="'metal-'+slotId" x1="0" y1="0" x2=".35" y2="1">
      <stop stop-color="var(--metal-light)"/><stop offset=".54" stop-color="var(--metal)"/>
      <stop offset="1" stop-color="var(--metal-dark)"/>
    </linearGradient>
    <path :id="'star-'+slotId" d="M0 -14 Q1 -1 14 0 Q1 1 0 14 Q-1 1 -14 0 Q-1 -1 0 -14" fill="white"/>
  </defs>
  <g :fill="'url(#metal-'+slotId+')'" stroke="var(--ribbon)" stroke-width="2">
    <path d="M9 -4 H49 L87 59 H48Z"/><path d="M83 -4 H123 L85 59 H45Z"/>
    <path fill="none" stroke-width="3" d="M16 -4L50 51 M42 -4L67 37 M90 -4L56 51 M116 -4L82 51"/>
  </g>
  <g class="rank-coin">
    <circle cx="66" cy="88" r="47" fill="var(--metal-dark)"/>
    <circle cx="66" cy="85" r="46" :fill="'url(#metal-'+slotId+')'" stroke="var(--ribbon)" stroke-width="2"/>
    <circle cx="66" cy="85" r="41.7" fill="none" stroke="#fff" stroke-width="1.8"/>
    <path d="M25 81Q29 48 65 43Q98 44 106 75Q68 61 25 81" fill="white" opacity=".12"/>
    <g fill="white" v-for="direction in [1,-1]" :key="direction" :transform="'translate(66 85) scale('+direction+' 1)'">
      <path d="M-20 25Q-39 10 -30 -14Q-33 12 -20 25" stroke="white" stroke-width="1"/>
      <path d="M-31 -4Q-31 -14 -23 -19Q-24 -10 -31 -4 M-32 6Q-30 -3 -24 -6Q-24 1 -32 6 M-29 14Q-40 8 -40 0Q-32 6 -29 14 M-23 23Q-34 21 -37 13Q-29 14 -23 23"/>
    </g>
    <path fill="white" d="M66 50l2 4 5 .6-3.6 3.5.9 5-4.3-2.3-4.3 2.3.9-5-3.6-3.5 5-.6Z M66 111l4 4-4 4-4-4Z"/>
    <text x="66" y="101" fill="white" text-anchor="middle" font-size="40" font-weight="800">{{place}}</text>
  </g>
  <use :href="'#star-'+slotId" transform="translate(32 52) scale(1.2)"/>
  <use :href="'#star-'+slotId" transform="translate(101 114) scale(.78)"/>
</svg>`
  };

  const RankTokens = ({ value, label = "", cache }, { slots }) => {
    const exact = label + nf(value) + " Tokens";
    const note = cache && cache + "，不计入总量";
    return P.usageHint(note ? exact + "，" + note : exact, [kf(value), slots.default?.()], {
      class: note ? "rank-sum" : "rank-amount",
      tip: note && [h("span", exact), h("span", note)],
    });
  };

  const Leaderboard = {
    components: { Load, Ic, RankMedal, RankTokens },
    setup() {
      const result = ref({ rows: [], me: null });
      const metric = ref("total_tokens"), range = ref("30d"), page = ref(1), pageSize = 10;
      const metrics = [{label:"请求数",name:"请求数",key:"requests"},{label:"输入 Tokens",name:"输入",key:"input_tokens"},
        {label:"输出 Tokens",name:"输出",key:"output_tokens"},{label:"总 Tokens",name:"总量",key:"total_tokens"}];
      const ranges = [{label:"近 7 天",key:"7d"},{label:"近 30 天",key:"30d"},{label:"累计",key:"all"}];
      const period = computed(()=>ranges.find(r=>r.key===range.value).label);
      const criterion = computed(()=>metrics.find(m=>m.key===metric.value));
      const unit = computed(()=>metric.value==="requests" ? "次请求" : "Tokens");
      const loading = ref(true), error = ref("");
      const clock = new Intl.DateTimeFormat("zh-CN",{timeZone:"Asia/Shanghai",month:"2-digit",day:"2-digit",
        hour:"2-digit",minute:"2-digit",hourCycle:"h23"});
      const updated = computed(()=>result.value.as_of ? clock.format(result.value.as_of*1000) : "");
      const podium = computed(()=>[0,1,2].map(i=>{
        const row=result.value.rows[i];
        return row?.rank ? row : {rank:i+1,empty:true};
      }));
      let requestVersion = 0;
      const reload = async () => {
        const version = ++requestVersion;
        loading.value = true; error.value = "";
        try {
          const data = await api("GET", "/leaderboard" + qs({
            metric:metric.value, range:range.value, page:page.value, page_size:pageSize }));
          if (version !== requestVersion) return;
          const last = Math.max(1,Math.ceil(data.total_users/pageSize));
          if(page.value>last) { page.value=last; return; }
          result.value = data;
        } catch (e) {
          if (version === requestVersion) error.value = e.message || String(e);
        } finally {
          if (version === requestVersion) loading.value = false;
        }
      };
      function sort(key) { metric.value=key; page.value=1; }
      function setRange(key) { range.value=key; page.value=1; }
      const cache = r => r.requests && !r.cache_rows ? "缓存未提供" :
        "缓存 "+nf(r.cache_tokens)+" Tokens"+(r.cache_rows<r.requests?"（部分记录）":"");
      watch([range,page,metric],reload);
      onMounted(reload);
      onUnmounted(()=>{ requestVersion++; });
      return { result, range, period, ranges, page, pageSize, metric, metrics, criterion, unit,
        loading, error, reload, setRange, sort, updated, podium, cache, nf };
    },
    template: `
<section class="rank-board" aria-labelledby="rank-title">
  <header class="rank-heading">
    <div>
      <div class="heading-line">
        <h1 id="rank-title">用户用量排行榜</h1>
        <InfoTip label="排名说明" text="仅统计有用量的启用账号，用户名已脱敏。相同用量并列，总量不含缓存。悬停或聚焦 Token 数可查看精确值，总量另附缓存明细。"/>
      </div>
      <div class="rank-caption">
        <span>{{page===1?'前 '+pageSize+' 名':'第 '+page+' 页'}}</span>
        <span v-if="updated" aria-live="polite">北京时间 {{updated}} 更新</span>
      </div>
    </div>
    <div class="rank-filters">
      <RubberSegment label="排行榜统计范围" :value="range" :options="ranges" @update:value="setRange"/>
      <n-dropdown trigger="click" :options="metrics" :value="metric" @select="sort">
        <n-button class="rank-sort" :aria-label="'排序指标，按'+criterion.name+'降序排列'" aria-haspopup="menu">
          按{{criterion.name}}排序<Ic name="chevronDown" :size="15"/>
        </n-button>
      </n-dropdown>
    </div>
    <n-button class="rank-refresh" aria-label="刷新排行榜" title="刷新排行榜" :loading="loading" :disabled="loading" @click="reload">
      <template #icon><Ic name="refresh" :size="17"/></template>
    </n-button>
  </header>
  <Load :loading="loading" :error="error" :on-retry="reload">
    <div class="rank-view">
      <div v-if="page===1" class="rank-podium">
        <article v-for="(r,i) in podium" :key="i" :data-rank="r.rank" :class="{'is-vacant':r.empty}">
          <svg class="rank-ripple" viewBox="0 0 400 145" preserveAspectRatio="none" aria-hidden="true">
            <path v-for="j in 15" :key="j" :d="'M '+(38+j*6)+' 153 C 200 '+(132-j*6)+' 267 '+(45+j*8)+' 418 '+(j*7-23)"/>
          </svg>
          <div class="rank-copy">
            <b><span class="console-sr-only">第 {{r.rank}} 名 </span>{{r.empty?'虚位以待':r.name}}<small v-if="r.is_me">我</small></b>
            <div>
              <strong v-if="r.empty">—</strong>
              <strong v-else-if="metric==='requests'" :class="{'is-long':nf(r.requests).length>13}">{{nf(r.requests)}}</strong>
              <strong v-else><RankTokens :value="r[metric]" :label="criterion.name+' '"/></strong>
              <span :aria-hidden="!r.empty && metric!=='requests'">{{unit}}</span>
            </div>
          </div>
          <RankMedal :place="r.rank" :slot-id="i"/>
        </article>
      </div>
      <div class="rank-sheet">
        <table class="rank-list">
          <caption class="console-sr-only">{{period}}用户用量排行，按{{criterion.label}}降序</caption>
          <thead><tr>
            <th scope="col">排名</th><th scope="col">用户</th>
            <th v-for="m in metrics" :key="m.key" scope="col" :aria-sort="m.key===metric?'descending':null">
              <button type="button" :aria-label="'按'+m.label+'降序排列'" @click="sort(m.key)">
                <i v-if="m.key==='input_tokens'||m.key==='output_tokens'" :class="m.key"></i>{{m.label}}
                <Ic v-if="m.key===metric" name="arrowDown" :size="16"/>
              </button>
            </th>
          </tr></thead>
          <tbody>
            <tr v-for="r in result.rows" :key="r.position">
              <td><span class="rank-place" :data-rank="r.rank">{{r.rank?'#'+r.rank:'—'}}</span></td>
              <td><b>{{r.name}}</b><small v-if="r.is_me">我</small></td>
              <td><span class="rank-mobile-label">请求数</span><span class="rank-requests">{{nf(r.requests)}}</span></td>
              <td><span class="rank-mobile-label"><i class="input_tokens"></i>输入</span><RankTokens label="输入 " :value="r.input_tokens"/></td>
              <td><span class="rank-mobile-label"><i class="output_tokens"></i>输出</span><RankTokens label="输出 " :value="r.output_tokens"/></td>
              <td>
                <RankTokens label="总计 " :value="r.total_tokens" :cache="cache(r)">
                  <span class="rank-distribution" :class="{'is-zero':!r.total_tokens}">
                    <i :style="{width:(r.total_tokens?100*r.input_tokens/r.total_tokens:0)+'%'}"></i>
                  </span>
                </RankTokens>
              </td>
            </tr>
          </tbody>
        </table>
        <div class="rank-summary">
          <span v-if="result.me">我的排名 <b>{{result.me.rank?'#'+nf(result.me.rank):'暂无排名'}}</b> ·
            <RankTokens label="我的用量 " :value="result.me.total_tokens"/> <span aria-hidden="true">Tokens</span> <a href="#/usage">调用日志</a></span>
          <span>共 {{nf(result.total_users)}} 位用户 · 合计 <RankTokens :value="result.total_tokens"/> <span aria-hidden="true">Tokens</span></span>
          <n-pagination v-if="result.total_users>pageSize" v-model:page="page" :page-size="pageSize"
            :item-count="result.total_users" :page-slot="5"/>
        </div>
      </div>

    </div>
  </Load>
</section>`,
  };

  const InviteeList = {
    components: { Load },
    setup() {
      const page = ref(1), total = ref(0), rows = ref([]);
      const s = useFetch(() => api("GET", "/invitees" + qs({limit:10,offset:(page.value-1)*10})), result => {
        rows.value = result.items;
        total.value = result.total;
      });
      const labels = {waiting:"等待触发",credited:"已入账",capped:"已达奖励上限"};
      const columns = [
        {title:"受邀用户",key:"name",minWidth:112},
        {title:"注册时间",key:"created_at",minWidth:175,render:r=>absTime(r.created_at)},
        {title:"固定邀请奖励",key:"result",minWidth:132,render:r=>labels[r.result] || "—"},
      ];
      return {...s,rows,total,page,columns,toPage:n=>{page.value=n;return s.reload();}};
    },
    template:`
<n-card class="console-panel" size="small" title="已邀请用户">
  <Load :loading="loading" :error="error" :on-retry="reload" :loaded="!!rows.length">
    <div v-if="!rows.length" class="invite-empty">暂无邀请记录</div>
    <template v-else>
      <n-data-table :columns="columns" :data="rows" :bordered="false" :scroll-x="420" size="small"/>
      <div v-if="total>10" class="admin-pager admin-split"><span>共 {{total}} 人</span>
        <n-pagination :page="page" :page-size="10" :item-count="total" :page-slot="5" @update:page="toPage"/>
      </div>
    </template>
  </Load>
</n-card>`,
  };

  const Invite = {
    components: { Load, InviteeList },
    setup() {
      const inv = ref({});
      const affRows = ref([]), affPage=ref(1), affTotal=ref(0);
      const s = useFetch(() => Promise.all([
        api("GET","/invite"),
        api("GET","/ledger"+qs({limit:10,offset:(affPage.value-1)*10,reason:"affiliate"})),
      ]), ([profile,records]) => {
        inv.value=profile;
        affRows.value=records.entries||[];
        affTotal.value=records.total??affRows.value.length;
      });
      const toPage=n=>{affPage.value=n;return s.reload();};
      const kinds={fixed_invite:"固定邀请奖励",welcome:"注册见面礼",transfer:"充值返利转入",
        recharge:"充值返利",redeem:"兑换返利",revshare:"消费分成"};
      const link = computed(() => location.origin +
        (P.BASE || "") + "/invite?ref=" + encodeURIComponent(inv.value.aff_code || ""));
      const cols = [
        { title: "时间", key: "created_at", width: 150, render: (r) =>
            h("span", { style: Object.assign({ fontSize: "12px" }, MONO) },
              absTime(r.created_at)) },
        { title: "返利", key: "amount", align: "right", width: 110,
          render: (r) => money(r.amount) },
        { title:"奖励来源",key:"kind",minWidth:116,render:r=>kinds[r.meta?.kind]||"邀请返利" },
        { title:"流水号",key:"id",width:90,render:r=>"#"+r.id },
        { title:"变动后余额",key:"balance_after",width:132,align:"right",render:r=>window.BitCommerce.money(r.balance_after) },
      ];
      return { ...s, inv,affRows,affPage,affTotal,toPage,cols,link };
    },
    template: `
<Load :loading="loading" :loaded="!!inv.aff_code" :error="error" :on-retry="reload">
<div class="console-page-stack">
<referral-panel :inv="inv" :link="link" @transferred="toPage(1)"/>
<InviteeList/>
<n-card v-if="affTotal" class="console-table-card" size="small" title="返利入账记录">
  <template v-if="$site.features.orders!==false" #header-extra><a class="console-text-link" href="#/orders?tab=gifts">查看赠送账单</a></template>
  <n-data-table :columns="cols" :data="affRows" :bordered="false" size="small"
    :scroll-x="598" :row-key="(r) => r.id"/>
  <div class="admin-pager admin-split"><span>共 {{affTotal}} 条</span>
    <n-pagination v-if="affTotal>10" :page="affPage" :page-size="10" :item-count="affTotal" :page-slot="5" @update:page="toPage"/>
  </div>
</n-card>
</div>
</Load>`,
  };
  /* 每把贡献密钥独立选择模型。拉取和试调不创建账号，正式提交才发奖。 */
  const Share = {
    components: { Load, StatCard },
    setup() {
      const info = ref({});
      const rows = ref([]);
      let nextId=0;
      const keyState=key=>({key,found:null,selected:[],probe:null,tests:[],notice:"",problem:""});
      const makeKey=(key="")=>({id:++nextId,...keyState(key)});
      const form = reactive({channel:"",endpoint:"",keys:[makeKey()]});
      const busy=ref(""),results=ref([]);
      const s=useFetch(()=>api("GET","/share/keys").then(r=>{
        info.value=r;
        rows.value=r.items||[];
      }));
      const name=computed(()=>form.channel.trim().toLowerCase());
      const options=computed(()=>(info.value.channels||[]).filter(c=>c.includes(name.value)).map(value=>({label:value,value})));
      const known=computed(()=>(info.value.channels||[]).includes(name.value));
      const sharedEndpoint=computed(()=>Object.hasOwn(info.value.shared_endpoints||{},name.value)
        ?info.value.shared_endpoints[name.value]:"");
      const siteChannel=computed(()=>known.value && !sharedEndpoint.value);
      const unavailable=computed(()=>!!busy.value || !info.value.enabled);
      const resetKey=(row,key)=>Object.assign(row,keyState(key));
      let previousEndpoint="";
      watch(name,()=>{
        if(known.value || form.endpoint===previousEndpoint) form.endpoint=sharedEndpoint.value;
        previousEndpoint=sharedEndpoint.value;
      },{flush:"sync"});
      watch([name,()=>form.endpoint],()=>{
        for(const row of form.keys)resetKey(row,row.key);
        results.value=[];
      },{flush:"sync"});
      const pasteKeys=(event,index)=>{
        const keys=event.clipboardData.getData("text").split(/\r?\n/).map(k=>k.trim()).filter(Boolean);
        if(keys.length>1 && !unavailable.value){
          event.preventDefault();
          form.keys.splice(index,1,...keys.map(makeKey));
        }
      };
      const available=row=>row.found??(siteChannel.value?info.value.channel_models?.[name.value]||[]:[]);
      const items=list=>list.map(value=>({label:value,value}));
      const choose=(row,models)=>{
        if(models.length>info.value.max_models)return msg.warning("每把 Key 最多选 "+info.value.max_models+" 个模型，提交时每个模型会发起一次真实请求");
        row.selected=models;
        if(!models.includes(row.probe))row.probe=models[0]||null;
        row.problem="";
      };
      const checkRow=row=>{
        if(!name.value)throw new Error("请先选择或填写渠道名");
        if(!known.value && !form.endpoint.trim())throw new Error("请填写公网 HTTPS 端点");
        if(!/^[!-~]{8,512}$/.test(row.key.trim())||row.key.includes(","))throw new Error("请填写一把有效的 API Key");
        return {channel:name.value,endpoint:form.endpoint.trim(),key:row.key.trim()};
      };
      const discover=async row=>{
        if(unavailable.value)return;
        busy.value="list-"+row.id;
        row.notice=row.problem="";
        try {
          const reply=await api("POST","/share/keys/models",checkRow(row),{timeout:25000});
          row.found=reply.models;
          const before=row.selected.length;
          choose(row,row.selected.filter(id=>row.found.includes(id)));
          row.notice="拉取到 "+row.found.length+" 个候选模型"+(before>row.selected.length?"，已移除不在列表中的选择":"");
        } catch(e){
          row.problem=e.message+(siteChannel.value?"。可从渠道清单中选择后测试。":"。也可输入模型 ID 后按回车。");
        } finally {busy.value="";}
      };
      const testOne=async row=>{
        if(unavailable.value||!row.probe)return;
        const model=row.probe;
        busy.value="test-"+row.id;
        row.problem="";
        row.tests=row.tests.filter(v=>v.model!==model);
        try {
          const resp=await api("POST","/share/keys/test",{...checkRow(row),model},{timeout:28000});
          row.tests.push({model,ok:true,text:"可用 · "+nf(resp.duration_ms)+" ms"});
        }catch(e){
          row.tests.push({model,ok:false,text:e.message});
        }finally{busy.value="";}
      };
      const pending=computed(()=>form.keys.filter(row=>row.key.trim()));
      const requestCount=computed(()=>pending.value.reduce((n,r)=>n+r.selected.length,0));
      const submit=async()=>{
        if(unavailable.value)return;
        if(!pending.value.length)return msg.warning("请至少填写一把 Key");
        const batch=[];
        for(const [index,row] of form.keys.entries()){
          if(!row.key.trim())continue;
          try {
            const body=checkRow(row);
            if(!row.selected.length)throw new Error("请先选择允许共享的模型");
            batch.push({row,index:index+1,body:{...body,models:row.selected,model:row.probe}});
          }catch(e){row.problem=e.message;return msg.warning("第 "+(index+1)+" 把 · "+e.message);}
        }
        busy.value="submit";
        results.value=[];
        const failed=[];
        try{
          for(const {row,index,body} of batch){
            try{
              const r=await api("POST","/share/keys",body);
              results.value.push({index,ok:true,text:"已收录 · "+r.shared_models.join("、")+(r.reward?" · 奖励 $"+fmt(r.reward,4):"")});
            }catch(e){
              row.problem=e.message;
              failed.push(row);
              results.value.push({index,ok:false,text:e.message});
            }
          }
          form.keys=failed.length?failed:[makeKey()];
          if(batch.length>failed.length)await s.reload();
        }finally{busy.value="";}
      };
      const cols = [
        { title: "渠道", key: "channel", width: 155, render: (r) => h(naive.NSpace, { size: 4 },
            () => [r.channel, r.shared_key ? tag("info", "共享 Key") : null]) },
        { title: "标识", key: "identity", minWidth: 190, render: (r) =>
            h("span", { style: Object.assign({ fontSize: "12px" }, MONO) },
              r.identity || "—") },
        { title:"共享模型",key:"shared_models",minWidth:180,render:r=>
            h("span",{style:{...MONO,fontSize:"12px",overflowWrap:"anywhere"}},r.shared_models?.join("、")||(r.probe_model?"验活 · "+r.probe_model:"—")) },
        { title: "状态", key: "status", width: 100 },
        { title: "时间", key: "shared_at", width: 150, render: (r) =>
            h("span", { style: Object.assign({ fontSize: "12px" }, MONO) },
              absTime(r.shared_at)) },
      ];
      return Object.assign({ info, rows, form, busy, options, known, sharedEndpoint, unavailable,
        siteChannel,results,pasteKeys,makeKey,resetKey,available,items,choose,discover,testOne,pending,requestCount,submit,cols,fmt,go }, s);
    },
    template: `
<Load :loading="loading" :error="error" :on-retry="reload">
<div class="console-page-stack">

<MetricSection label="共享奖励" :items="[
  {label:'累计奖励',icon:'gift',value:'$'+fmt(info.earned,4),href:$site.features.orders===false?null:'#/orders?tab=gifts'},
  {label:'已获奖励的 Key',icon:'key',value:info.rewarded_count || 0,unit:'把',hint:'奖励按有效 Key 计算，同一把 Key 选择多个模型也只奖励一次。'}
]"/>
<div class="console-workspace-grid share-workspace">
  <n-card class="console-panel" size="small" title="提交共享 Key">
    <template #header-extra><a href="#/keys" class="console-text-link">我的 API 密钥</a></template>
    <n-space vertical :size="14">
      <n-form-item label="渠道名" :show-feedback="false">
        <n-auto-complete v-model:value="form.channel" :options="options" :disabled="unavailable"
          placeholder="选择渠道或输入新渠道名"
          :input-props="{'aria-label':'渠道名'}"/>
      </n-form-item>
      <n-form-item label="端点地址" :show-feedback="false">
        <n-input v-model:value="form.endpoint" :disabled="unavailable || known"
          :placeholder="sharedEndpoint || (known ? '使用站点已配置的端点' : 'https://api.example.com/v1')"
          :input-props="{'aria-label':'端点地址'}"/>
      </n-form-item>
      <section v-for="(row,i) in form.keys" :key="row.id" class="share-key-row" :aria-label="'共享 Key '+(i+1)">
        <div class="share-field-title">
          <strong>API Key {{i+1}}</strong>
          <n-button v-if="form.keys.length>1" text :disabled="unavailable" @click="form.keys.splice(i,1)">移除</n-button>
        </div>
        <div class="share-controls">
          <n-input :value="row.key" type="password" show-password-on="click" :disabled="unavailable"
            placeholder="可粘贴多行，每行一把 Key" @update:value="value=>resetKey(row,value)"
            :input-props="{'aria-label':'API Key '+(i+1),autocomplete:'off'}" @paste="pasteKeys($event,i)"/>
          <n-button secondary type="primary" :disabled="unavailable || !row.key.trim()" :loading="busy==='list-'+row.id" @click="discover(row)">
            {{row.found?'重新拉取':'拉取模型'}}
          </n-button>
        </div>
        <div class="share-field-title">
          <strong>允许共享的模型</strong>
          <span>已选 {{row.selected.length}} / {{info.max_models}}</span>
          <n-button v-if="available(row).length && available(row).length<=info.max_models" text type="primary" :disabled="unavailable" @click="choose(row,available(row).slice())">全选</n-button>
          <n-button v-if="row.selected.length" text :disabled="unavailable" @click="choose(row,[])">清空</n-button>
        </div>
        <n-select :value="row.selected" multiple filterable clearable :tag="!siteChannel" :options="items(available(row))"
          :disabled="unavailable" :max-tag-count="4" @update:value="value=>choose(row,value)"
          :placeholder="siteChannel?'搜索并选择渠道模型':'拉取模型，或输入模型 ID 后按回车'" :aria-label="'选择共享模型 '+(i+1)"/>
        <small v-if="row.notice">{{row.notice}}</small>
        <div class="share-field-title"><strong>测试模型</strong></div>
        <div class="share-controls">
          <n-select v-model:value="row.probe" :options="items(row.selected)" :disabled="unavailable || !row.selected.length"
            placeholder="从已选模型中指定一个" :aria-label="'测试模型 '+(i+1)"/>
          <n-button :loading="busy==='test-'+row.id" :disabled="unavailable || !row.probe || !row.key.trim()" @click="testOne(row)">测试模型</n-button>
        </div>
        <small>测试发起一次真实对话，会消耗上游额度。测试不会入池或发放奖励。</small>
        <div class="share-feedback" aria-live="polite">
          <template v-for="r in row.tests" :key="r.model">
            <p v-if="row.selected.includes(r.model)"><b>{{r.model}}</b><n-text :type="r.ok?'success':'error'">{{r.text}}</n-text></p>
          </template>
          <n-text v-if="row.problem" type="error">{{row.problem}}</n-text>
        </div>
      </section>
      <n-button secondary size="small" :disabled="unavailable" @click="form.keys.push(makeKey())">添加一把 Key</n-button>
      <div v-if="info.enabled" class="share-submit-note">
        仅提交获准共享的限额 Key。提交时逐个验活所选模型，每把 Key 全部通过后才入池。{{requestCount?'本次最多发送 '+requestCount+' 次对话请求。':''}}
      </div>
      <n-button type="primary" :loading="busy==='submit'" :disabled="unavailable || !pending.length" @click="submit">提交并验活</n-button>
      <div v-if="results.length" aria-live="polite">
        <p v-for="r in results" :key="r.index"><n-text :type="r.ok ? 'success' : 'error'">第 {{ r.index }} 把 · {{ r.text }}</n-text></p>
      </div>
    </n-space>
  </n-card>
  <n-card class="console-panel" size="small" title="规则">
    <template v-if="info.enabled">
      <div class="console-inline-stat"><span class="console-inline-stat-label">站点奖励渠道 · 每把有效 Key</span><strong class="console-inline-stat-value">\${{ fmt(info.amount, 4) }}</strong></div>
      <p>每把 Key 全站仅奖励一次{{info.max_per_user ? '，每人最多 '+info.max_per_user+' 把' : ''}}。</p>
      <p>自建渠道自动接入，无奖励。</p>
      <p>拉取列表后，勾选允许共享的模型。上游不提供列表时，站点渠道可以从渠道清单中选，自建渠道可以手动输入。</p>
      <p>同一批的每把 Key 独立验活，失败的会留下供你修改。</p>
    </template>
    <p v-else>共享 Key 未开启。</p>
    <template #header-extra><InfoTip label="新渠道规则" text="渠道名限 2–32 位小写字母、数字、- 或 _。新渠道首次验活成功后自动接入，标记为共享 Key。"/></template>
  </n-card>
</div>
<n-card class="console-table-card" size="small" title="我提交的 Key">
  <n-data-table :columns="cols" :data="rows" :bordered="false" size="small"
    :scroll-x="760" :row-key="(r) => r.channel + r.identity"
    :pagination="{pageSize:10,pageSlot:5,prefix:({itemCount})=>'总计 '+itemCount}"/>
</n-card>
</div>
</Load>`,
  };
  const PersonalDownloads = {
    components: { Load },
    setup() {
      const files = ref([]);
      const s = useFetch(async () => {
        const data = await api("GET", "/data");
        files.value = data.jobs.filter(item => item.kind === "personal" && item.state === "ready");
      });
      const save = id => download("/data/files/" + encodeURIComponent(id), "bit-personal.zip")
        .catch(e => msg.error(e.message));
      return {...s, files, save, absTime};
    },
    template:`
      <section class="console-panel ops-panel">
        <h3>下载资料包</h3>
        <Load :loading="loading" :error="error" :on-retry="reload">
          <p v-if="!loading && !files.length">当前账号没有可下载的资料包，链接可能已过期。</p>
          <div v-for="item in files" :key="item.id" class="ops-line">
            <span>{{absTime(item.created)}} 生成，有效至 {{absTime(item.expires)}}</span>
            <n-button secondary @click="save(item.id)">下载 ZIP</n-button>
          </div>
        </Load>
      </section>`,
  };
  const BalanceNotice = {
    props: ["email"],
    components: { Load },
    setup(props) {
      const {signal, currentSession} = P.usePageSession();
      const prefs = ref({}), threshold = ref(""), busy = ref("");
      const address = ref(""), sent = ref(""), code = ref(""), editing = ref(false);
      const path = "/me/balance-notice";
      const s = useFetch(() => api("GET", path, undefined, {signal}), r => {
        prefs.value = r;
        threshold.value = String(r.threshold ?? "");
        address.value = r.email || props.email || "";
      });
      const run = async (action, method, suffix, body) => {
        if (busy.value || !currentSession()) return;
        busy.value = action;
        try {
          const r = await api(method, path + suffix, body, {signal});
          if (!currentSession()) return;
          if (action === "send") {
            sent.value = body.email;
            code.value = "";
            msg.success("验证码已发送至 " + body.email);
            return;
          }
          prefs.value = r;
          if (action === "threshold") threshold.value = String(r.threshold ?? "");
          if (action === "verify" || action === "remove") {
            address.value = r.email || props.email || "";
            sent.value = code.value = "";
            editing.value = false;
          }
          msg.success(({threshold:"提醒阈值已保存", verify:"通知邮箱已验证", remove:"通知邮箱已移除",
            toggle:r.enabled ? "已开启余额不足提醒" : "已关闭余额不足提醒"})[action]);
        } catch(e) { if (currentSession()) msg.error(e.message); }
        finally { busy.value = ""; }
      };
      const toggle = enabled => run("toggle","PUT","",{enabled,threshold:prefs.value.threshold});
      const save = () => {
        const input = threshold.value.trim();
        if (input && (!/^\d+(?:\.\d+)?$/.test(input) || !Number.isFinite(Number(input)))) return msg.warning("请填写有效的提醒金额");
        return run("threshold","PUT","",{enabled:prefs.value.enabled,threshold:input ? Number(input) : null});
      };
      const send = () => {
        if (!address.value.trim()) return msg.warning("请填写通知邮箱");
        return run("send","POST","/send",{email:address.value.trim()});
      };
      const verify = () => {
        if (address.value.trim() !== sent.value || !sent.value) return msg.warning("请先获取验证码");
        if (!/^\d{6}$/.test(code.value.trim())) return msg.warning("请输入 6 位验证码");
        return run("verify","POST","/verify",{email:sent.value,code:code.value.trim()});
      };
      return {...s,prefs,threshold,address,sent,code,busy,editing,toggle,save,send,verify,
        remove:() => run("remove","DELETE","/email")};
    },
    template:`
<n-card size="small" class="console-panel" id="profile-balance">
  <template #header>余额不足提醒<p class="profile-hint">当账户余额低于阈值时发送邮件提醒</p></template>
  <Load :loading="loading" :error="error" :on-retry="reload">
    <div class="profile-flow">
      <div class="profile-line"><strong>启用余额不足提醒</strong>
        <n-switch aria-label="启用余额不足提醒" :value="prefs.enabled" :disabled="!!busy"
          :loading="busy==='toggle'" @update:value="toggle"/></div>
      <template v-if="prefs.enabled">
        <div><label for="balance-threshold">自定义提醒阈值</label><span class="profile-hint">留空使用系统默认值</span>
          <div class="profile-entry"><span>$</span>
            <n-input v-model:value="threshold" :input-props="{id:'balance-threshold',inputmode:'decimal'}"
              :placeholder="'系统默认值 $'+prefs.default_threshold" :disabled="!!busy" @keyup.enter="save"/>
            <n-button type="primary" :disabled="!!busy" :loading="busy==='threshold'" @click="save">保存</n-button>
          </div>
        </div>
      </template>
      <div v-if="prefs.enabled || prefs.email">
        <strong>通知邮箱</strong>
        <p v-if="!prefs.can_email" class="profile-hint"><n-text type="warning">站点尚未启用邮件服务，暂时无法发送提醒。</n-text></p>
        <p v-else-if="!prefs.email" class="profile-hint"><n-text type="warning">请添加并验证通知邮箱，验证后才能收到余额提醒。</n-text></p>
        <div v-if="prefs.email" class="profile-line profile-entry">
          <span class="profile-expand">{{ prefs.email }} <n-tag type="success" size="small" :bordered="false">已验证</n-tag></span>
          <n-button v-if="prefs.can_email && prefs.enabled" :disabled="!!busy" @click="editing=!editing">{{ editing?'取消':'更换' }}</n-button>
          <n-popconfirm v-bind="$dangerConfirm" @positive-click="remove"><template #trigger>
            <n-button :disabled="!!busy" :loading="busy==='remove'">移除</n-button></template>移除后将无法收到余额提醒，确认移除？</n-popconfirm>
        </div>
        <template v-if="prefs.enabled && (!prefs.email || editing)">
          <div class="profile-entry">
            <n-input v-model:value="address" placeholder="填写通知邮箱" :input-props="{'aria-label':'通知邮箱',autocomplete:'email'}" :disabled="!!busy" @keyup.enter="send"/>
            <n-button :disabled="!!busy || !prefs.can_email" :loading="busy==='send'" @click="send">{{ sent?'重新发送':prefs.email?'发验证码':'添加' }}</n-button>
          </div>
          <div v-if="sent && sent===address.trim()" class="profile-entry">
            <n-input v-model:value="code" placeholder="通知邮箱验证码" maxlength="6" :input-props="{inputmode:'numeric',autocomplete:'one-time-code'}" @keyup.enter="verify"/>
            <n-button type="primary" :disabled="!!busy" :loading="busy==='verify'" @click="verify">验证</n-button>
          </div>
        </template>
      </div>
    </div>
  </Load>
</n-card>`,
  };

  const ProfileAccess = {
    components: { Load, Ic },
    props: ["me"],
    setup(props) {
      const {signal,currentSession} = P.usePageSession();
      const sessions = ref([]), busy = ref(""), closing = ref(false), problem = ref("");
      const form = reactive({confirm:"", password:"", code:""});
      const s = useFetch(() => api("GET","/me/sessions",undefined,{signal}), r => { sessions.value = r.sessions; });
      const logout = async (row) => {
        if (busy.value || !currentSession()) return;
        busy.value = row?.sid || "others";
        try {
          if (row?.current) {
            await api("POST","/logout");
            location.hash = "#/login";
            return;
          }
          await api("DELETE", "/me/sessions/" + encodeURIComponent(busy.value), undefined, {signal});
          if (!currentSession()) return;
          msg.success(row ? "该设备已登出" : "已退出其他会话");
          await s.reload();
        } catch (e) { if (currentSession()) msg.error(e.message); }
        finally { busy.value = ""; }
      };
      const blocked = computed(() => props.me.role === "admin" ? "管理员账户需先移交管理权限。" :
        !props.me.has_password ? "请先通过已验证邮箱设置登录密码。" : "");
      const reset = () => {
        if (busy.value) return;
        form.password = form.code = form.confirm = problem.value = "";
        closing.value = false;
      };
      const closeAccount = async () => {
        if (busy.value || blocked.value || !currentSession() || form.confirm !== "删除账户") return;
        busy.value = "close";
        problem.value = "";
        try {
          await api("POST", "/me/close", {...form});
          msg.success("账户已删除");
          location.hash = "#/login";
        } catch(e) {
          if (currentSession()) problem.value = e.message;
        } finally {
          form.password = form.code = "";
          busy.value = "";
        }
      };
      return {sessions, busy, closing, form, problem, blocked, logout, closeAccount, reset, absTime, relTime, ...s};
    },
    template:`
<n-card title="会话与访问" class="console-panel" size="small">
  <Load :loading="loading" :error="error" :on-retry="reload">
    <div class="profile-devices">
      <div class="profile-line">
        <div class="profile-expand"><strong>登录会话</strong><p class="profile-hint">查看已登录的设备，退出不再使用的会话。</p></div>
        <n-popconfirm @positive-click="logout()">
          <template #trigger><n-button size="small" :disabled="!!busy || !sessions.some(r=>!r.current)" :loading="busy==='others'">
            <template #icon><Ic name="logout" :size="16"/></template>退出其他会话</n-button></template>
          确认退出除当前设备以外的所有登录会话？
        </n-popconfirm>
      </div>
      <div class="profile-line profile-device" v-for="r in sessions" :key="r.sid">
        <span class="bindicon"><Ic name="laptop" :size="20"/></span>
        <div class="profile-expand">
          <strong>{{r.device}}</strong> <n-tag v-if="r.current" size="small" type="info" :bordered="false">当前</n-tag>
          <p class="profile-hint">IP {{r.ip || "未记录"}} · 登录方式 {{r.login_method || "未记录"}}</p>
          <p class="profile-hint">{{ r.last_active_at ? "最后活跃于 "+relTime(r.last_active_at) : "登录于 "+absTime(r.issued_at) }} · 到期时间 {{absTime(r.expires_at).slice(0,16)}}</p>
        </div>
        <n-popconfirm @positive-click="logout(r)">
          <template #trigger><n-button size="small" :loading="busy===r.sid" :disabled="!!busy">登出</n-button></template>
          {{r.current ? "确认退出当前登录？" : "确认退出此设备上的登录？"}}
        </n-popconfirm>
      </div>
    </div>
  </Load>
</n-card>
<n-card title="账户操作" class="console-panel" size="small">
  <div class="bindrow profile-danger">
    <span class="bindicon"><Ic name="trash" :size="17"/></span>
    <div class="profile-expand"><strong>删除账户</strong>
      <p class="profile-hint">{{ blocked || '永久停用账户并清除登录资料，账务和历史记录保留。' }}</p>
    </div>
    <n-button type="error" secondary :disabled="!!blocked || !!busy" @click="closing=true">删除账户</n-button>
  </div>
  <n-modal :show="closing" preset="card" title="删除账户" style="width:min(460px,94vw)"
    :closable="!busy" :mask-closable="false" :close-on-esc="!busy" @update:show="reset">
    <div class="profile-flow">
      <n-alert type="error" :bordered="false">确认删除 {{me.email}}？此操作无法撤销。所有会话和密钥将失效。账务、使用及审计记录保留，媒体与导出文件按原期限清理。</n-alert>
      <div>当前密码<n-input type="password" v-model:value="form.password" placeholder="请输入当前密码" :input-props="{autocomplete:'current-password'}"/></div>
      <div v-if="me.totp_enabled">双因素验证码<n-input v-model:value="form.code" maxlength="6" placeholder="6 位验证码" :input-props="{inputmode:'numeric'}"/></div>
      <div>输入「删除账户」以确认<n-input v-model:value="form.confirm" placeholder="删除账户"/></div>
      <n-text v-if="problem" type="error" role="alert">{{problem}}</n-text>
      <n-space justify="end">
        <n-button :disabled="!!busy" @click="reset">取消</n-button>
        <n-button type="error" :loading="busy==='close'" :disabled="form.confirm!=='删除账户' || !form.password || (me.totp_enabled && form.code.length!==6)" @click="closeAccount">确认删除</n-button>
      </n-space>
    </div>
  </n-modal>
</n-card>`,
  };

  const Activity = {
    components: { Load },
    setup() {
      const type = ref("all"), page = ref(1), size = ref(20);
      const data = ref({ items: [], types: [], total: 0 });
      const options = computed(() => [{ value:"all", label:"全部类型" }, ...data.value.types]);
      const labels = computed(() => new Map(data.value.types.map(t => [t.value, t.label])));
      const state = useFetch(() => api("GET", "/account/activity" + qs({
        type:type.value, limit:size.value, offset:(page.value-1)*size.value,
      })), result => {
        P.restoreRowIds(result.items, ["id"]);
        data.value = result;
      });
      function jump(n) {
        page.value = n;
        return state.reload();
      }
      function filter(value) {
        type.value = value;
        return jump(1);
      }
      function resize(n) {
        size.value = n;
        return jump(1);
      }
      const columns = [
        { title:"操作", key:"action", width:200, render:r=>h("strong", r.action) },
        { title:"操作类型", key:"type", width:140, render:r=>labels.value.get(r.type) || "—" },
        { title:"备注", key:"remark", render:r=>r.remark || "—" },
        { title:"操作时间", key:"created_at", width:188, render:r=>absTime(r.created_at) },
      ];
      return { ...state, type, page, size, data, options, filter, jump, resize, columns,
        narrow:P.narrow, stacked:P.UI.stackedColumns(columns) };
    },
    template:`
<section class="record-panel" aria-label="我的操作日志">
  <header class="record-heading">
    <div class="record-actions" style="flex:1 1 168px">
      <span>操作类型</span>
      <n-select aria-label="操作类型" size="small" style="flex:1;min-width:0;max-width:152px"
        :options="options" :value="type" @update:value="filter"/>
    </div>
    <RefreshButton :loading="loading" @refresh="reload"/>
  </header>
  <Load :loading="loading" :error="error" :on-retry="reload">
    <n-data-table :columns="narrow?stacked:columns" :class="{'record-stacked':narrow}" :data="data.items"
      :bordered="false" size="small" :row-key="r=>r.id">
      <template #empty>
        <n-empty :description="type==='all'?'暂无操作记录':'暂无此类操作记录'">
          <template v-if="type!=='all'" #extra>
            <n-button size="small" @click="filter('all')">查看全部类型</n-button>
          </template>
        </n-empty>
      </template>
    </n-data-table>
    <RecordPager v-if="data.total" :total="data.total" :page="page" :size="size" :sizes="[20,50]"
      @jump="jump" @resize="resize"/>
  </Load>
</section>`,
  };

  const Profile = {
    components: { Load, Avatar, Ic, PersonalDownloads, BalanceNotice, ProfileAccess },
    setup() {
      const {signal, currentSession} = P.usePageSession();
      const me = ref({});
      const form = reactive({name:"",avatar:""});
      const pw = reactive({old:"",now:"",again:""});
      const bind = reactive({open:false,email:"",sent:"",code:""});
      const tf = reactive({open:false,secret:"",uri:"",password:"",code:""});
      const busy = reactive({});
      const s = useFetch(() => api("GET","/me",undefined,{signal}), r => {
        me.value = r;
        form.name = r.display_name || "";
        form.avatar = r.avatar || "";
      });
      const shown = computed(() => me.value.display_name || me.value.email || "—");
      const initial = computed(() => shown.value.slice(0,1).toUpperCase());
      const regMonth = computed(() => {
        if (!me.value.created_at) return "—";
        const d = new Date(me.value.created_at * 1000);
        return d.getFullYear()+"年"+(d.getMonth()+1)+"月";
      });
      const run = async (key, task) => {
        if (busy[key] || !currentSession()) return;
        busy[key] = true;
        try { await task(); }
        catch(e) { if (currentSession()) msg.error(e.message); }
        finally { busy[key] = false; }
      };
      const changed = () => window.dispatchEvent(new Event("bitapi:me-changed"));
      function pickFile() {
        const el = document.createElement("input");
        el.type = "file";
        el.accept = "image/png,image/jpeg,image/webp,image/gif";
        el.onchange = () => {
          const f = el.files?.[0];
          if (f) run("avatar",async () => {
            form.avatar = await shrinkAvatar(f);
            if (currentSession()) msg.success("头像已预览，请点击保存");
          });
        };
        el.click();
      }
      const update = (key, body, message) => run(key, async () => {
        await api("PATCH", "/me", body, {signal});
        if (!currentSession()) return;
        Object.assign(me.value, body);
        if (key === "avatar") form.avatar = body.avatar;
        msg.success(message);
        changed();
      });
      const dropAvatar = () => dlg.confirm({ type:"error",
        title:"删除头像",content:"删除后将显示用户名首字。",positiveText:"删除",negativeText:"取消",
        onPositiveClick:() => update("avatar",{avatar:""},"已删除头像")
      });
      const savePw = () => run("pw", async () => {
        if (!pw.old) return msg.warning("请输入当前密码");
        if (Array.from(pw.now).length < 8 || Array.from(pw.now).length > 128) return msg.warning("新密码应为 8 至 128 个字符");
        if (pw.now !== pw.again) return msg.warning("两次输入的新密码不一致");
        await api("POST","/me/password",{old_password:pw.old,new_password:pw.now});
        pw.old = pw.now = pw.again = "";
        msg.success("密码已更新，请重新登录");
        location.hash = "#/login";
      });
      const manage = () => {
        bind.open = !bind.open;
        bind.email = me.value.email || "";
        bind.code = bind.sent = "";
      };
      const send = () => run("email", async () => {
        const email = bind.email.trim();
        if (!email) return msg.warning("请填写邮箱");
        const r = await api("POST","/email/bind",{email},{signal});
        if (!currentSession()) return;
        if (!r.sent) return msg.warning(r.message || "站点未配置邮件服务");
        bind.code = "";
        bind.sent = email;
        msg.success("验证码已发送至 "+email+"，15 分钟内有效");
      });
      const verify = () => run("email",async () => {
        if (!bind.sent || bind.sent!==bind.email.trim()) return msg.warning("请先获取验证码");
        if (!/^\d{6}$/.test(bind.code.trim())) return msg.warning("请输入 6 位验证码");
        await api("POST", "/email/verify", {code:bind.code.trim()}, {signal});
        if (!currentSession()) return;
        manage();
        changed();
        msg.success("邮箱已验证");
        me.value = await api("GET","/me",undefined,{signal});
      });
      const setLoginEmail = enabled => run("loginEmail",async () => {
        await api("PUT", "/me/login-email", {enabled}, {signal});
        if (!currentSession()) return;
        me.value.login_email = enabled;
        msg.success(enabled ? "已开启登录邮件提醒" : "已关闭登录邮件提醒");
      });
      const cancelTotp = () => {
        tf.open = false;
        tf.secret = tf.uri = tf.code = tf.password = "";
      };
      const startTotp = () => run("totp", async () => {
        if (!me.value.totp_enabled) {
          const r = await api("POST","/2fa/setup",undefined,{signal});
          tf.secret = r.secret;
          tf.uri = r.otpauth_uri;
        }
        tf.open = true;
      });
      const saveTotp = () => run("totp", async () => {
        const disable = me.value.totp_enabled;
        if (disable && !tf.password) return msg.warning("请输入当前密码");
        if (!/^\d{6}$/.test(tf.code.trim())) return msg.warning("请输入 6 位验证码");
        await api("POST",disable ? "/2fa/disable" : "/2fa/enable",
          {code:tf.code.trim(),password:disable ? tf.password : undefined},{signal});
        if (!currentSession()) return;
        me.value.totp_enabled = !disable;
        cancelTotp();
        msg.success(disable ? "已关闭双因素认证" : "已启用双因素认证");
      });
      return {...s,...Ext.profile?.({busy,msg}), showFiles:routeParams().get("files")==="1",
        me, form, shown, initial, regMonth, busy, fmt, absTime, pickFile, dropAvatar,
        saveName:() => update("name",{display_name:form.name},"资料已更新"),
        saveAvatar:() => update("avatar",{avatar:form.avatar},"头像已保存"),
        bind, manage, send, verify, setLoginEmail, pw, savePw, copy, tf, startTotp, cancelTotp, saveTotp};
    },
    template:`
<Load :loading="loading" :error="error" :on-retry="reload">
<div class="console-page-stack profile-page">
  <PersonalDownloads v-if="showFiles"/>
  <section class="console-panel profile-summary">
    <Avatar :src="me.avatar" :text="initial" :size="72" radius="17px"/>
    <div class="profile-expand">
      <div class="profile-title">
        <h2>{{shown}}</h2>
        <n-tag size="small" :bordered="false">{{me.role==='admin'?'管理员':me.staff_permissions?.length?'团队成员':'用户'}}</n-tag>
        <n-tag size="small" :bordered="false" :type="me.status==='active'?'success':'error'">{{me.status==='active'?'启用':'已禁用'}}</n-tag>
      </div>
      <div class="profile-hint">{{me.email}}</div>
    </div>
    <dl class="profile-stats">
      <div class="subpanel"><dt>账户余额</dt><dd><n-text :type="me.balance<0?'error':'success'">{{'$'+fmt(me.balance)}}</n-text></dd></div>
      <div class="subpanel"><dt>并发限制</dt><dd>{{me.concurrency_limit || '不限'}}</dd></div>
      <div class="subpanel"><dt>注册时间</dt><dd>{{regMonth}}</dd></div>
    </dl>
  </section>
  <n-card id="profile-identity" class="console-panel" size="small">
    <template #header>资料与头像<p class="profile-hint">更改头像和用户名</p></template>
    <div class="profile-identity">
      <div class="subpanel">
        <Avatar :src="form.avatar" :text="initial" :size="64" radius="16px"/>
        <strong>资料头像</strong>
        <p class="profile-hint">静态图片会自动压缩至 20 KB 以内，GIF 请上传不超过 20 KB 的文件。</p>
        <n-space :size="8">
          <n-button size="small" :disabled="busy.avatar" @click="pickFile">上传图片</n-button>
          <n-button size="small" type="primary" :loading="busy.avatar" :disabled="form.avatar===(me.avatar||'')" @click="saveAvatar">保存</n-button>
          <n-button size="small" :disabled="busy.avatar || (!form.avatar&&!me.avatar)" @click="dropAvatar">删除</n-button>
        </n-space>
      </div>
      <div class="subpanel">
        <strong>编辑个人资料</strong>
        <label for="profile-name">用户名</label>
        <n-input v-model:value="form.name" :input-props="{id:'profile-name'}" maxlength="32" placeholder="输入用户名" :disabled="busy.name" @keyup.enter="saveName"/>
        <n-space justify="end"><n-button type="primary" :disabled="form.name===(me.display_name||'')" :loading="busy.name" @click="saveName">更新资料</n-button></n-space>
      </div>
    </div>
  </n-card>
  <n-card id="profile-login" class="console-panel" size="small" title="登录邮箱">
    <div class="profile-flow">
      <div class="bindrow">
        <span class="bindicon"><Ic name="mail" :size="18"/></span>
        <div class="profile-expand">
          <strong>邮箱</strong> <n-tag size="small" :type="me.email_verified?'success':'warning'" :bordered="false">{{me.email_verified?'已绑定':'未验证'}}</n-tag>
          <p class="profile-hint">{{me.email}}</p>
          <p class="profile-hint">{{me.email_verified?'验证于 '+absTime(me.email_verified_at):'验证邮箱后可用于找回密码。'}}</p>
        </div>
        <n-button size="small" :disabled="busy.email" @click="manage">{{bind.open?'取消':'管理邮箱'}}</n-button>
      </div>
      <div v-if="bind.open">
        <label for="profile-email">登录邮箱</label>
        <div class="profile-entry">
          <n-input v-model:value="bind.email" :disabled="busy.email" :input-props="{id:'profile-email',autocomplete:'email'}" placeholder="填写邮箱" @keyup.enter="send"/>
          <n-button :loading="busy.email" @click="send">{{bind.sent?'重新发送':'发送验证码'}}</n-button>
        </div>
        <div v-if="bind.sent && bind.sent===bind.email.trim()" class="profile-entry">
          <n-input v-model:value="bind.code" placeholder="登录邮箱验证码" maxlength="6" :input-props="{inputmode:'numeric',autocomplete:'one-time-code'}" @keyup.enter="verify"/>
          <n-button type="primary" :loading="busy.email" @click="verify">验证并绑定</n-button>
        </div>
      </div>
      <div v-if="me.can_email || me.login_email" class="profile-line">
        <strong>登录邮件提醒</strong>
        <n-switch aria-label="登录邮件提醒" :value="me.login_email" :loading="busy.loginEmail" @update:value="setLoginEmail"/>
      </div>
      ${Ext.profileBinding || ''}
    </div>
  </n-card>
  <n-card v-if="me.has_password" id="profile-password" class="console-panel" size="small" title="修改密码">
    <n-form label-placement="top" class="profile-flow" @submit.prevent="savePw">
      <n-form-item label="当前密码" :show-feedback="false">
        <n-input v-model:value="pw.old" type="password" show-password-on="click" placeholder="请输入当前密码"
          :input-props="{autocomplete:'current-password'}"/>
      </n-form-item>
      <n-form-item label="新密码" :show-feedback="false">
        <n-input v-model:value="pw.now" type="password" show-password-on="click" placeholder="请输入新密码"
          :input-props="{autocomplete:'new-password'}"/>
        <p class="profile-hint">密码至少需要 8 个字符</p>
      </n-form-item>
      <n-form-item label="确认新密码" :show-feedback="false">
        <n-input v-model:value="pw.again" type="password" show-password-on="click" placeholder="请再次输入新密码"
          :input-props="{autocomplete:'new-password'}"/>
      </n-form-item>
      <div class="profile-line"><span class="profile-hint">修改后所有设备都需重新登录。</span>
        <n-button type="primary" attr-type="submit" :loading="busy.pw">修改密码</n-button></div>
    </n-form>
  </n-card>
  <n-alert v-else type="default" :bordered="false">当前账户尚未设置本地密码，可通过已验证邮箱找回密码。</n-alert>
  <BalanceNotice :email="me.email"/>
  <n-card v-if="me.has_password" id="profile-security" class="console-panel" size="small">
    <template #header>双因素认证 (2FA)<p class="profile-hint">使用 Google Authenticator 等应用增强账户安全</p></template>
    <div class="profile-flow">
      <div class="profile-line">
        <span class="bindicon"><Ic name="shield" :size="21"/></span>
        <div class="profile-expand"><strong>{{me.totp_enabled?'已启用':'未启用'}}</strong>
          <p class="profile-hint">启用后，密码登录还需输入验证器生成的 6 位验证码。</p></div>
        <n-button v-if="!tf.open" :type="me.totp_enabled?'default':'primary'" :loading="busy.totp" @click="startTotp">{{me.totp_enabled?'关闭':'启用'}}</n-button>
        <n-button v-else :disabled="busy.totp" @click="cancelTotp">取消</n-button>
      </div>
      <template v-if="tf.open">
        <template v-if="!me.totp_enabled">
          <p class="profile-hint">将密钥添加到验证器，或导入下方链接。请勿向他人分享密钥。</p>
          <n-input :value="tf.secret" readonly :input-props="{'aria-label':'验证器密钥'}">
            <template #suffix><n-button text size="small" @click="copy(tf.secret,'已复制密钥')">复制</n-button></template>
          </n-input>
          <n-input :value="tf.uri" readonly type="textarea" :autosize="{minRows:1,maxRows:3}" :input-props="{'aria-label':'验证器链接'}"/>
        </template>
        <n-input v-else v-model:value="tf.password" type="password" show-password-on="click" placeholder="当前密码" :input-props="{autocomplete:'current-password'}"/>
        <div class="profile-entry">
          <n-input v-model:value="tf.code" placeholder="6 位验证码" maxlength="6" :input-props="{inputmode:'numeric',autocomplete:'one-time-code'}" @keyup.enter="saveTotp"/>
          <n-button :type="me.totp_enabled?'error':'primary'" :loading="busy.totp" @click="saveTotp">{{me.totp_enabled?'确认关闭':'确认启用'}}</n-button>
        </div>
      </template>
    </div>
  </n-card>
  <ProfileAccess :me="me"/>
</div>
</Load>`,
  };
  /* 模型广场:能调的模型 × 生效单价。可见范围由后端按分组绑定账号裁过,
     和 /v1/models 同一套判断 —— 这里看得到的,拿密钥就一定调得通。 */
  const MODE_TAG = { token: "info", per_request: "warning", free: "success",
    mixed: "default" };
  const SRC_TEXT = { group: "分组专属价", global: "全局价",
    builtin: "内置目录价", litellm: "LiteLLM 目录价",
    fallback: "未配置价格" };
  const SORT_OPTS = [{ value: "featured", label: "推荐优先" }, { value: "name", label: "按名称" },
    { value: "price-asc", label: "价格从低到高" },
    { value: "price-desc", label: "价格从高到低" }];

  const priceLines=r=>{
    const hourly=r.price_rules?.cache_write_1h_price;
    const rows=[["输入","input"],["输出","output"],["缓存读","cache_read"],["缓存写","cache_write"]].map(([label,key])=>{
      const base=r[key+"_price"];
      const long=r.long_threshold&&!r.price_rules?.tiers?.length?r["long_"+key+"_price"]??base:null;
      return {label,base,long,ttl:key==="cache_write" && hourly!=null?"5 分钟":null};
    });
    if(hourly!=null)rows.push({label:"缓存写",base:hourly,ttl:"1 小时"});
    return rows;
  };
  const unitPrice=v=>v==null?"—":"$"+Number(v).toLocaleString("en-US",{minimumFractionDigits:2,maximumFractionDigits:10});
  const TokenRates={
    props:["row"],
    render(){
      return h("div",{class:"maas-rates"},priceLines(this.row).map(p=>h("div",[
        h("span",p.label), h("b",unitPrice(p.base)), h("small","/ 1M"),
        p.ttl || p.long!=null?h("em",[p.ttl,p.long!=null?"长档 "+unitPrice(p.long):null].filter(Boolean).join(" · ")):null
      ])));
    }
  };
  /* 卡面价格摘要:一行说清这张卡怎么收钱。区间只在折叠卡里出现。 */
  function priceBrief(r) {
    if (r.billing_mode === "mixed" || (r.variants?.length && r.billing_mode === "token"))
      return "按规格查看价格";
    if (r.price_rules?.image_tokens)
      return "文字入 $" + fmt(r.input_price) + " · 图片入 $" + fmt(r.price_rules.image_tokens.input_price) + " · 图片出 $" + fmt(r.output_price) + " / 1M";
    if (r.billing_mode === "token")
      return "$" + fmt(r.input_price) + " 入 · $" + fmt(r.output_price) + " 出 / 1M Token";
    if (r.billing_mode === "free") return r.price_source === "fallback" ? "未配单价" : "免费";
    const lo = r.per_request_price || 0;
    const hi = r.per_request_price_max;
    if (hi != null && hi !== lo)
      return "$" + fmt(lo) + " ~ $" + fmt(hi) + " / 次";
    return "$" + fmt(lo) + " / 次";
  }

  /* 排序键:按 Token 取输入价(卡面第一个数,也是口语里说的「多少钱」),
     按次取每次价,免费按 0。不去合成 input+output 那种复合分数 ——
     那个数在界面上任何地方都不显示,排出来的顺序就没法自己解释。 */
  function priceKey(r) {
    return r.billing_mode === "token" ? (r.input_price || 0)
      : (r.per_request_price || 0);
  }

  // 卡片、表格和详情共用一套心跳记录与颜色。
  const dateFormat=new Intl.DateTimeFormat("zh-CN",{
    timeZone:"UTC",year:"numeric",month:"long",day:"numeric",weekday:"long"
  });
  const ModelStatus = {
    props:["status","state","label"],
    setup(props,{slots:content}) {
      const at=ref(null);
      const hbSlots = st => {
        if (!st?.through) return st?.heartbeats?.length ? st.heartbeats : (st?.bars || []);
        const end=Date.parse(st.through);
        return Array.from({length:st.days},(_,i)=>{
          const date=new Date(end-(st.days-1-i)*86400000).toISOString().slice(0,10);
          const row=st.daily?.[date];
          if(!row) return {date,grade:null};
          const [failed,slow,good]=row, count=failed+slow+good;
          return {date, count, failed, slow, grade:failed ? (failed===count?0:3) : slow?2:1};
        });
      };
      const slots=computed(()=>hbSlots(props.status));
      const rate=computed(()=>props.status?.availability==null?"—":props.status.availability.toFixed(2)+"%");
      const cell = computed(()=>slots.value[at.value] || null);
      const text = computed(()=>{
        const day=cell.value;
        if(!day) return [];
        if(!props.status?.through) return [day.label||day.date,["不可用","正常","偏慢"][day.grade]||"未检测"];
        const details=day.count ? (day.failed||day.slow
          ? [day.failed && day.failed+" 次不可用",day.slow && day.slow+" 次偏慢"].filter(Boolean).join("，")
          : "无事件") : "未检测";
        return [dateFormat.format(new Date(day.date)),details,day.count ?
          "可用 "+(day.count-day.failed)+" / "+day.count+" · "+((day.count-day.failed)*100/day.count).toFixed(2)+"%" : ""];
      });
      const inspect=e=>{
        const area=e.currentTarget.getBoundingClientRect();
        at.value=Math.min(slots.value.length-1,Math.max(0,Math.floor((e.clientX-area.left)/area.width*slots.value.length)));
      };
      const key=e=>{
        const last=slots.value.length-1, pos=at.value??last;
        const next={ArrowLeft:Math.max(pos-1,0),ArrowRight:Math.min(pos+1,last),Home:0,End:last,Escape:null};
        if(Object.hasOwn(next,e.key)){e.preventDefault();at.value=next[e.key];}
      };
      const barsCell=()=>h("div",{class:"market-bars",role:"slider",tabindex:0,
        "aria-label":props.status?.through ? "近 "+slots.value.length+" 天模型可用率" : "最近 24 小时检测记录",
        "aria-valuemin":1,"aria-valuemax":slots.value.length,"aria-valuenow":(at.value??slots.value.length-1)+1,
        "aria-valuetext":text.value.join(" ")||rate.value,
        onPointermove:inspect,onPointerdown:inspect,onPointerleave:e=>{if(e.pointerType==="mouse")at.value=null},
        onFocus:()=>{at.value??=slots.value.length-1},onBlur:()=>at.value=null,onKeydown:key,
      },slots.value.map((c,i)=>h("i",{key:c.date||i,"data-grade":c.grade,class:{selected:i===at.value}})));
      return ()=>h("div",{class:"market-availability"},[
        h("div",{class:"market-health-title"},[
          h("span",{class:"market-state","data-level":props.state,title:props.label},content.default?.()||props.label),
          slots.value.length ? h("span",{class:"market-uptime"},rate.value+" 可用性") : null
        ]),
        slots.value.length ? h(naive.NPopover,{show:!!cell.value,trigger:"manual",placement:"bottom",showArrow:false,
          style:"pointer-events:none",duration:0},{
          trigger:barsCell, default:()=>h("div",{class:"market-day"},text.value.filter(Boolean).map(v=>h("div",v)))
        }) : null
      ]);
    },
  };


  const ChannelStatus = {
    components: { Load, Ic, PIcon },
    setup() {
      const board = ref(null), selected = ref(null), days = ref(7);
      const periods = [7, 15, 30];
      const automatic = ref(true), remaining = ref(60);
      const percent = n => n == null ? "—" : n.toFixed(2) + "%";
      const cacheLabel = row => row.cache_hit_rate_90m != null ? percent(row.cache_hit_rate_90m)
        : row.successful_probes_90m === 0 ? "暂无成功探测" : "未上报";
      const cacheHint = row => {
        const scope = "近 90 分钟该渠道和模型的定时和手动探测";
        if (row.successful_probes_90m === 0) return scope + "没有成功记录";
        if (row.cache_hit_rate_90m == null) return scope + "缺少有效的上游缓存读取或输入 Token 数据";
        return scope + "中，" + row.cache_probes_90m + " 次有实测数据。累计缓存读取 Token ÷ 累计输入 Token，不含用户调用";
      };
      const latency = ms => ms == null ? "—" : Math.round(ms);
      const grade = row => row.stale ? null : row.grade;
      const label = row => row.stale ? "已过期" : ["异常", "正常", "偏慢"][row.grade] || "待检测";
      const hovered = ref(null);
      const hideProbe = () => { hovered.value = null; };
      function showProbe(event, point) {
        if (event.pointerType === "touch") return;
        const age = Math.max(0, Math.floor(Date.now() / 1000) - point.checked_at);
        const time = age < 60 ? "刚刚" : age < 3600 ? Math.floor(age / 60) + " 分钟前"
          : age < 86400 ? Math.floor(age / 3600) + " 小时前" : Math.floor(age / 86400) + " 天前";
        const ms = point.latency_ms == null ? "耗时未记录" : latency(point.latency_ms) + "ms";
        const rect = event.currentTarget.getBoundingClientRect();
        const above = rect.top > window.innerHeight - rect.bottom;
        hovered.value = {
          text: [time, label(point), ms].join(" · "),
          style: {
            "--probe-x": event.clientX + "px",
            "--probe-y": above ? "-100%" : "0px",
            top: (above ? rect.top - 8 : rect.bottom + 10) + "px",
          },
        };
      }
      const domestic = new Set(["Qwen", "DeepSeek", "Zhipu", "Moonshot", "MiniMax", "StepFun", "Alibaba", "ByteDance", "Kling"]);
      const rows = computed(() => board.value?.rows || []);
      // 同一模型在不同渠道有独立的检测和缓存数据。分类仅控制布局。
      const cards = computed(() => {
        const result = new Map();
        for (const row of rows.value) {
          const key = JSON.stringify([row.category, row.group, row.channel, row.model]);
          const brand = prov(row.model);
          const icon = !brand.i && row.provider ? prov(row.provider) : brand;
          const route = row.category ? row.group + " · " + row.channel : row.channel;
          result.set(key, {key, route, sample:row, icon, provider:row.provider || icon.n});
        }
        return result;
      });
      const groups = computed(() => {
        const byProvider = new Map();
        for (const card of cards.value.values()) {
          const brand = card.icon.n;
          const name = card.sample.category || (domestic.has(brand) ? "国产模型" : brand === "自建" ? card.provider : brand);
          if (!byProvider.has(name)) byProvider.set(name, {name, cards:[]});
          byProvider.get(name).cards.push(card);
        }
        return Array.from(byProvider.values());
      });
      const detail = computed(() => {
        const current = cards.value.get(selected.value)?.sample;
        if (!current) return null;
        const others = rows.value.filter(row => row !== current && row.category === current.category &&
          (current.category ? row.group === current.group : row.channel === current.channel));
        return {name:current.group || current.channel, category:current.category, rows:[current, ...others]};
      });
      const state = useFetch(() => api("GET", "/model-status?view=channels"), data => {
        if (!Array.isArray(data.rows)) throw new Error("渠道检测数据不完整，请重试");
        hovered.value = null;
        board.value = data;
        if (!detail.value) selected.value = null;
      }, false);
      const summary = computed(() => {
        if (state.error.value) return {text:"刷新失败", grade:0};
        if (!rows.value.length) return {text:state.loading.value ? "加载中" : "暂无数据", grade:null};
        if (rows.value.some(r => grade(r) === 0)) return {text:"部分异常", grade:0};
        if (rows.value.some(r => grade(r) === 2)) return {text:"部分偏慢", grade:2};
        if (rows.value.some(r => r.stale)) return {text:"数据过期", grade:null};
        if (rows.value.some(r => grade(r) == null)) return {text:"待检测", grade:null};
        return {text:"全部正常", grade:1};
      });
      let timer, due;
      const reset = () => { due = Date.now() + 60000; remaining.value = 60; };
      const reload = async () => {
        await state.reload();
        if (state.error.value) selected.value = null;
        reset();
      };
      const toggleAuto = () => { automatic.value = !automatic.value; reset(); };
      function tick() {
        if (!automatic.value || document.hidden || state.loading.value) return;
        remaining.value = Math.max(0, Math.ceil((due - Date.now()) / 1000));
        if (!remaining.value) reload();
      }
      onMounted(() => {
        reload();
        timer = setInterval(tick, 1000);
        document.addEventListener("visibilitychange", tick);
        window.addEventListener("scroll", hideProbe, true);
        window.addEventListener("resize", hideProbe);
      });
      onUnmounted(() => {
        clearInterval(timer);
        document.removeEventListener("visibilitychange", tick);
        window.removeEventListener("scroll", hideProbe, true);
        window.removeEventListener("resize", hideProbe);
      });
      return { ...state, reload, board, groups, selected, detail, days, periods, summary, remaining,
        automatic, toggleAuto, percent, cacheLabel, cacheHint, latency, grade, label, hovered, showProbe, when };
    },
    template:`
<Teleport to="#channel-status-tools">
  <div class="channel-board-tools">
    <RubberSegment label="可用性统计周期">
      <button v-for="n in periods" type="button" :key="n" :aria-pressed="days===n" @click="days=n">{{n}} 天</button>
    </RubberSegment>
    <span class="channel-board-state" :data-grade="summary.grade" role="status">{{summary.text}}</span>
    <button type="button" class="channel-board-refresh" aria-label="刷新渠道状态" title="刷新渠道状态" :disabled="loading" @click="reload"><Ic name="refresh" :size="20"/></button>
    <button type="button" class="channel-board-auto" :aria-pressed="automatic" :aria-label="automatic?'暂停自动刷新':'启用自动刷新'" @click="toggleAuto">
      <Ic name="refresh" :size="14"/>自动刷新{{automatic ? (loading ? "中" : " " + remaining + "s") : "已暂停"}}
    </button>
  </div>
</Teleport>
<Load :loading="loading" :error="error" :on-retry="reload">
  <n-empty v-if="!groups.length" class="channel-board-empty"
    :description="board?.enabled===false ? '渠道检测尚未启用' : board?.visible===false ? '暂未开放渠道状态' : '暂无可查看的渠道检测记录'"/>
  <div v-else class="channel-board">
    <div class="channel-board-grid">
      <section v-for="g in groups" :key="g.name" v-memo="[g,days]" class="channel-board-group" :style="{'--channel-count':g.cards.length}">
        <h2>{{g.name}} <span>{{g.cards.length}}</span></h2>
        <button v-for="c in g.cards" :key="c.key" type="button" class="channel-board-card"
          aria-haspopup="dialog" :aria-label="c.sample.model+'，'+c.route+'，'+label(c.sample)+'，'+days+' 天可用性 '+percent(c.sample['availability_'+days+'d'])+'，近 90 分钟探测缓存命中率 '+cacheLabel(c.sample)+'，查看全部模型详情'"
          @click="selected=c.key">
          <span class="channel-board-name" :style="{'--brand':c.icon.c}">
            <span class="channel-board-logo" aria-hidden="true" :data-icon="c.icon.i"><PIcon :model="c.icon" :size="19"/></span>
            <strong>{{c.sample.model}}</strong>
            <span class="channel-board-vendor" :title="c.provider">{{c.provider}}</span>
            <span class="channel-board-route" :title="c.route">{{c.route}}</span>
            <span class="channel-board-state" :data-grade="grade(c.sample)" :title="'最近检测 '+when(c.sample.checked_at)">{{label(c.sample)}}</span>
          </span>
          <span class="channel-board-metrics">
            <span title="最近检测的首字延迟，缺少首字时间时显示完整响应耗时">
              <span><Ic name="bolt" :size="13"/>对话延迟</span>
              <b>{{latency(c.sample.latency_ms)}}<small v-if="c.sample.latency_ms!=null"> ms</small></b>
            </span>
            <span :title="cacheHint(c.sample)">
              <span><Ic name="database" :size="13"/>探测缓存命中率 <small>(90min)</small></span>
              <b v-if="c.sample.cache_hit_rate_90m!=null">{{c.sample.cache_hit_rate_90m.toFixed(2)}}<small> %</small></b>
              <b v-else><small>{{cacheLabel(c.sample)}}</small></b>
            </span>
          </span>
          <span class="channel-board-rate" title="所选周期内成功检测次数占全部检测次数的比例">
            可用性 · {{days}} 天
            <b v-if="c.sample['availability_'+days+'d']!=null" :data-level="c.sample['availability_'+days+'d']>=99 ? 'good' : c.sample['availability_'+days+'d']>=95 ? 'warn' : 'low'">{{c.sample['availability_'+days+'d'].toFixed(2)}}<small>%</small></b>
            <b v-else>—</b>
          </span>
          <span class="channel-board-history">
            <span>{{c.sample.recent.length ? '近 '+c.sample.recent.length+' 次记录' : '暂无检测记录'}}</span>
            <span class="channel-board-bars" aria-hidden="true">
              <i v-for="(point,i) in c.sample.recent" :key="i" :data-grade="point.grade"
                @pointerenter="showProbe($event,point)" @pointerleave="hovered=null" @pointerdown="hovered=null"></i>
            </span>
            <span class="channel-board-axis"><span>较早</span><span>现在</span></span>
          </span>
        </button>
      </section>
    </div>
  </div>
</Load>
<Teleport v-if="hovered" to="body">
  <span role="tooltip" class="channel-board-tip" :style="hovered.style">{{hovered.text}}</span>
</Teleport>
<n-modal :show="!!detail" preset="card" class="channel-board-dialog" :title="detail?.name"
  @update:show="open=>{ if(!open) selected=null }">
  <div v-if="detail" class="channel-board-scroll">
    <table>
      <thead><tr><th>模型</th><th v-if="detail.category">渠道</th><th>最新状态</th><th>最新延迟（ms）</th><th v-for="n in periods" :key="n">{{n}} 天可用率</th><th>7 天平均延迟（ms）</th></tr></thead>
      <tbody><tr v-for="row in detail.rows" :key="JSON.stringify([row.channel,row.model])">
        <th scope="row">{{row.model}}</th>
        <td v-if="detail.category" data-label="渠道">{{row.channel}}</td>
        <td data-label="最新状态"><span class="channel-board-state" :data-grade="grade(row)" :title="'最近检测 '+when(row.checked_at)">{{label(row)}}</span></td>
        <td data-label="最新延迟（ms）">{{latency(row.latency_ms)}}</td>
        <td v-for="n in periods" :key="n" :data-label="n+' 天可用率'">{{percent(row['availability_'+n+'d'])}}</td>
        <td data-label="7 天平均延迟（ms）">{{latency(row.avg_latency_7d_ms)}}</td>
      </tr></tbody>
    </table>
  </div>
  <template #footer><n-button @click="selected=null">关闭</n-button></template>
</n-modal>`,
  };

  const Plaza = {
    components: { TokenRates, Load, SectionHead, Ic, PIcon, ModelStatus,
      PlazaRate: {
        props: ["rate"],
        template: `<span v-if="rate.before" class="plaza-offer" :title="rate.title">
          <s>{{rate.before}}</s><span aria-hidden="true">→</span><strong>{{rate.now}}</strong>
        </span><span v-else>{{rate.now}}</span>`
      }
    },
    props: { requestedView: String },
    setup(props) {
      // 广场只浏览公开分组。选中分组用于展示和试算，不修改密钥的实际调用分组。
      const catalog = ref({ groups:[] });
      const groupId = ref(null);
      const showPrices = computed(()=>catalog.value.price_access==="visible");
      // 只在可能换价的时间点重新读取目录，节假日、跨日及生效倍率均由服务端判断。
      let priceTimer;
      const refreshAtBoundary = catalog => {
        if (priceTimer != null) clearTimeout(priceTimer);
        if (!catalog.price_as_of || catalog.price_access !== "visible") return;
        const clock = (catalog.price_as_of + 8 * 3600) % 86400;
        let next = null;
        for (const page of catalog.groups) for (const row of page.data) for (const model of row.variants?.length ? row.variants : [row]) {
          for (const w of model.price_rules?.windows || []) {
            next ??= 86400;
            for (const time of [w.start, w.end]) {
              const [h,m] = time.split(":").map(Number);
              const boundary = h * 3600 + m * 60;
              if (boundary > clock) next = Math.min(next, boundary);
            }
          }
        }
        if (next != null) priceTimer = setTimeout(() => s.reload(), (next-clock)*1000+250);
      };
      onUnmounted(() => { if (priceTimer != null) clearTimeout(priceTimer); });
      const s = useFetch(() => api("GET", "/models?scope=public"), r => {
        if (!Array.isArray(r.groups) || !r.groups.every(g=>Array.isArray(g.data))) throw new Error("模型目录响应不完整，请重试");
        for (const g of r.groups) g.group_id = g.group_id_str ?? g.group_id;
        catalog.value = r;
        if (!r.groups.some(g=>g.group_id===groupId.value)) groupId.value=null;
        refreshAtBoundary(r);
        if(!r.show_status) filters.health=[];
        for (const id in filters) {
          if (!filters[id].length) continue;
          const available = new Set(rows.value.flatMap(row => row.info[id]));
          filters[id] = filters[id].filter(value => available.has(value));
        }
        if(r.price_access!=="visible"){
          filters.mode=[];
          compare.value=false;selection.value=[];estimates.value=[];detail.value=null;sort.value="featured";
        } else {
          if (detail.value) detail.value = rows.value.find(row => row.model === detail.value.model) || null;
          if (selection.value.length) {
            const available = new Set(choices.value.map(choice => choice.value));
            selection.value = selection.value.filter(model => available.has(model));
          }
        }
      });
      const q = ref(""), sort = ref("featured"), detail = ref(null);
      const view = computed({
        get: () => props.requestedView === "health" && catalog.value.show_status ? "health"
          : ["table","card"].includes(props.requestedView) ? props.requestedView : "routes",
        set: next => {
          groupId.value = d.value.group_id;
          q.value = "";
          location.hash = next === "routes" ? "#/plaza" : "#/plaza?view=" + next;
        },
      });
      const filters = reactive({channel:[], vendor:[], kind:[], mode:[], health:[]});
      const expanded = ref(false);
      const healthText = {ok:"正常", slow:"偏慢", failed:"故障", empty:"无可用账号",
        stale:"检测已过期", unknown:"待检测", none:"未监测", paused:"已暂停"};
      const noticeText = {disruption:"服务受影响", degraded:"性能下降", restored:"已恢复"};
      const kindNames = {chat:"对话", image:"图像", video:"视频", speech:"语音", other:"其他"};
      const decorate = (r,page) => {
        const p = prov(r.model);
        if (r.provider) p.n = r.provider;
        const kinds = new Set(Object.values(r.media || {}));
        if (kindNames[r.kind]) kinds.add(r.kind);
        if (r.chat) kinds.add("chat");
        if (!kinds.size) kinds.add("other");
        const health = r.service?.status || (!r.chat ? "none" : r.status?.stale ? "stale" : r.status?.ok == null ? "unknown"
          : r.status.ok === -1 ? "empty" : r.status.ok !== 1 ? "failed"
          : (r.status.ttft_ms || r.status.latency_ms || 0) > 10000 ? "slow" : "ok");
        const channels = r.channels || [];
        const info = {channel:channels, vendor:[p.n], kind:[...kinds], mode:[r.billing_mode], health:[health]};
        const words = [r.model, p.n, r.title, r.description, ...info.kind.map(k=>kindNames[k]),
          ...r.variants.flatMap(v => [v.model,v.title])].filter(Boolean).join(" ").toLowerCase();
        return { ...r, p, health, info, words, status:r.status || (r.chat && page.show_status ? {days:page.status_days, through:page.status_through} : null) };
      };
      const query = computed(()=>q.value.trim().toLowerCase());
      const pathMatches = (r,c) => (c+"/"+r.model).toLowerCase().includes(query.value);
      const ratio = (value, digits=2) => Number(value).toLocaleString("en-US",{minimumFractionDigits:digits,maximumFractionDigits:10})+"×";
      const effectiveRate = (row, page=d.value) => (page.rate_multiplier ?? 1) * (row?.time_multiplier ?? 1);
      const rateLabel = (model, page=d.value) => {
        const time = model?.time_multiplier ?? 1;
        const current = effectiveRate(model, page);
        const rate = page.rate_multiplier ?? 1;
        const base = page.base_rate_multiplier ?? rate;
        const original = Math.max(base, rate) * Math.max(1, time);
        if (current >= original || page.policy === "free" || model?.billing_mode === "free")
          return { now: ratio(current) };
        const title = [base > rate && "用户专属倍率", time < 1 && "限时优惠"].filter(Boolean).join(" · ");
        return { before: ratio(original,3), now: ratio(current,3), title };
      };
      const rateRange = groups => {
        if (!showPrices.value) return null;
        let min = Infinity, max = -Infinity, first;
        for (const {page,models} of groups) {
          if (page.policy==="free") continue;
          for (const model of models) {
            if (model.billing_mode==="free") continue;
            const rate = effectiveRate(model,page);
            min = Math.min(min,rate);
            max = Math.max(max,rate);
            first ??= rateLabel(model,page);
          }
        }
        if (!first) return { now:groups.some(g=>g.models.length) ? "免费" : "—" };
        return min===max ? first : { mixed:true, now:ratio(min).slice(0,-1)+"–"+ratio(max) };
      };
      const groups = computed(()=>catalog.value.groups.map(page=>({
        page, name:page.plaza_line || page.group, rows:page.data.map(r=>decorate(r,page))
      })));
      const groupOptions = computed(()=>groups.value.map(({page})=>({value:page.group_id,label:page.group})));
      const routes = computed(() => {
        const lines = new Map();
        const term = view.value==="routes" ? query.value : "";
        for (const {page,name,rows} of groups.value) {
          const hit = !term || [name,page.group].some(s=>s.toLowerCase().includes(term));
          const matched = hit ? rows : rows.filter(r=>r.words.includes(term));
          if (!hit && !matched.length) continue;
          const models = matched.flatMap(r=>(r.variants.length ? r.variants : [r]).map(model=>
            ({ ...model, source:r, kind:r.media?.[model.model] || model.kind || r.kind })));
          const group = {page,rows,models};
          group.rate = rateRange([group]);
          if (!lines.has(name)) lines.set(name, {name,groups:[]});
          lines.get(name).groups.push(group);
        }
        for (const line of lines.values()) {
          const brand = prov(line.name);
          const vendors = line.groups.flatMap(g=>g.rows.map(r=>r.p));
          line.p = brand.i ? brand : vendors.every(p=>p.n===vendors[0].n) ? vendors[0] : null;
          line.rate = line.groups.length===1 ? line.groups[0].rate : rateRange(line.groups);
        }
        return [...lines.values()];
      });
      const matchesId = group => group.page.group_id===groupId.value;
      const withModels = group => group.models.length>0;
      const activeRoute = computed(()=>routes.value.find(line=>line.groups.some(matchesId))
        || routes.value.find(line=>line.groups.some(withModels)) || routes.value[0]);
      const activeGroup = computed(()=>{
        const list = activeRoute.value?.groups || [];
        return list.find(matchesId) || list.find(withModels) || list[0];
      });
      const d = computed(()=>activeGroup.value?.page || catalog.value);
      const rows = computed(()=>activeGroup.value?.rows || []);
      const multiplier = computed(()=>d.value.rate_multiplier ?? 1);
      const selectLine = line => {
        if (line!==activeRoute.value) groupId.value = (line.groups.find(withModels) || line.groups[0]).page.group_id;
      };
      const hasTimedRate = row => showPrices.value && d.value.policy !== "free"
        && row.billing_mode !== "free" && row.time_multiplier != null;
      const ratePrice = (value,row) => value == null || !showPrices.value ? "—"
        : unitPrice(value * effectiveRate(row));
      const timeRules = model => {
        if (!showPrices.value) return "";
        const windows = new Map();
        for (const w of model.price_rules?.windows || []) {
          const key = (w.calendar==="cn_weekday" ? "工作日" : "每天") + " " + w.multiplier;
          if (!windows.has(key)) windows.set(key,[]);
          windows.get(key).push(w.start+"–"+w.end);
        }
        return [...windows].map(([key,periods])=>{
          const [calendar, rate] = key.split(" ");
          return calendar+" "+periods.join("、")+" 按 "+rate+" 倍计价";
        }).join("；");
      };
      const commonSchedule = computed(() => {
        const rules = (activeGroup.value?.models || []).map(timeRules);
        return rules.length && rules.every(rule=>rule===rules[0]) ? rules[0] : "";
      });
      const routeIntro = computed(() => {
        const line = activeRoute.value;
        if (!line) return "";
        const models = new Set(line.groups.flatMap(g=>g.models.map(m=>m.model)));
        return line.groups.length+" 个公开分组 · "+models.size+" 个模型";
      });

      // 合并同线路各型号的分档边界。每个区间的左端点即可确定该行应使用的价格。
      const contextOptions = computed(() => {
        const starts = new Set([0]);
        for (const r of activeGroup.value?.models || []) {
          if (!showPrices.value || r.billing_mode !== "token") continue;
          const tiers = r.price_rules?.tiers;
          if (tiers?.length) {
            for (const t of tiers) {
              starts.add(t.minimum);
              if (t.maximum != null) starts.add(t.maximum + 1);
            }
          } else if (r.long_threshold > 0) starts.add(r.long_threshold + 1);
        }
        const size = n => n >= 1000 && n % 1000 === 0 ? n / 1000 + "K" : n.toLocaleString("en-US");
        return [...starts].sort((a,b)=>a-b).map((value,i,all) => ({
          value, label: i === 0 ? (all.length === 1 ? "不限" : size(all[1]-1)+" 以内")
            : i === all.length-1 ? "超过 "+size(value-1) : size(value)+" – "+size(all[i+1]-1)
        }));
      });
      const contextSize = ref(0);
      watch(()=>d.value.group_id, ()=>{
        contextSize.value=0;
        compare.value=false; selection.value=[]; detail.value=null;
        for (const id in filters) filters[id]=[];
      }, {flush:"sync"});
      watch(contextOptions, options=>{
        if (!options.some(o=>o.value===contextSize.value)) contextSize.value=0;
      }, {flush:"sync"});
      const tokenRate = (r,key) => {
        const tiers = r.price_rules?.tiers;
        const range = tiers?.find(t=>contextSize.value>=t.minimum && (t.maximum==null || contextSize.value<=t.maximum));
        const long = !tiers?.length && r.long_threshold>0 && contextSize.value>r.long_threshold;
        return (long ? r["long_"+key] : range?.[key]) ?? r[key];
      };
      const rateBlocks = computed(() => {
        const blocks = new Map();
        for (const r of activeGroup.value?.models || []) {
          const key = !showPrices.value ? "hidden" : r.billing_mode==="per_request" && r.kind==="image" ? "image" : r.billing_mode;
          if (!blocks.has(key)) blocks.set(key,{key,rows:[],unit:{token:"百万 Token",image:"张",per_request:"次"}[key]});
          const block = blocks.get(key);
          block.rows.push(r);
        }
        return [...blocks.values()];
      });
      const tokenColumns = [["input_price","输入"],["output_price","输出"],["cache_read_price","缓存读取"],["cache_write_price","缓存写入"]];
      const viewOptions = computed(()=>[
        {key:"card",label:"卡片与筛选"}, {key:"table",label:"表格视图"},
        ...(canShowHealth.value ? [{key:"health",label:"监测视图"}] : []),
        ...(showPrices.value ? [{key:"compare",label:"对比费用",disabled:!rows.value.length}] : []),
        {key:"keys",label:"获取密钥"}
      ]);
      const selectView = key => {
        if (key==="compare") compareWith(null);
        else if (key==="keys") go(d.value.guest ? "#/login?next=keys" : "#/keys");
        else view.value=key;
      };
      const channelFor = r => {
        const channels = r.info.channel.filter(c => !filters.channel.length || filters.channel.includes(c));
        return channels.find(c=>pathMatches(r,c)) || channels[0];
      };
      const modelPath = r => {
        const channel = channelFor(r);
        return channel ? channel + "/" + r.model : r.model;
      };
      const timing = ms => !ms ? "—" : ms < 1000 ? ms + " ms" : (ms/1000).toFixed(2)+" s";
      const canShowHealth = computed(()=>d.value.show_status===true);
      const match = (r, skip) => (r.words.includes(query.value) || r.info.channel.some(c =>
        (skip==="channel" || !filters.channel.length || filters.channel.includes(c)) && pathMatches(r,c))) &&
        Object.entries(filters).every(([k, chosen])=>k===skip || !chosen.length || chosen.some(v=>r.info[k].includes(v)));
      const facets = computed(() => [
        ["channel","渠道"],["vendor","供应商"],["kind","模型类型",kindNames],["mode","计费方式",MODE],["health","服务状态",healthText]
      ].filter(([id]) => (id!=="health" || canShowHealth.value) && (id!=="mode" || showPrices.value)).map(([id,title,labels])=>{
        const entries = new Map();
        for (const r of rows.value) {
          const hit = match(r,id);
          for (const value of r.info[id]) {
            if (!entries.has(value)) entries.set(value, {value,label:labels?.[value] || (value==="mixed"?"混合计费":value),icon:id==="vendor"?r.p:null,count:0});
            if (hit && (id!=="channel" || r.words.includes(query.value) || pathMatches(r,value))) entries.get(value).count++;
          }
        }
        const options = [...entries.values()];
        if (id==="channel") options.sort((a,b)=>a.value.localeCompare(b.value));
        return {id,title,options};
      }).filter(f=>f.options.length));
      const filterCount = computed(()=>Object.values(filters).reduce((n,v)=>n+v.length,0));
      const toggle = (id,v) => {
        const list = filters[id], i = list.indexOf(v);
        if (i<0) list.push(v); else list.splice(i,1);
      };
      const compare = ref(false), selection = ref([]), estimates = ref([]), pending = ref(false);
      const usage = reactive({ effort:null,size:null,in_tok: 1000, out_tok: 500, cache_read: 0, cache_write: 0, cache_write_1h:0, units: 1, image_input:0, image_cache_read:0 });
      const images=computed(()=>choices.value.some(v=>selection.value.includes(v.value)&&v.item.price_rules?.image_tokens));
      const hourlyWrite=computed(()=>choices.value.some(v=>selection.value.includes(v.value)&&v.item.price_rules?.cache_write_1h_price!=null));
      const fields=computed(()=>({
        ...(images.value?{in_tok:"文字输入",image_input:"图片输入",out_tok:"输出",cache_read:"文字缓存读",image_cache_read:"图片缓存读"}:
          {in_tok:"普通输入",out_tok:"输出",cache_read:"缓存读"}),
        ...(hourlyWrite.value?{cache_write:"5 分钟缓存写",cache_write_1h:"1 小时缓存写"}:{cache_write:"缓存写"}),
        units:"按次数量"
      }));
      const choices = computed(() => rows.value.flatMap(r => (r.variants.length ? r.variants : [r]).map(v =>
        ({ value: v.model, label: (v.title ? v.title + " · " : "") + v.model, item:v }))));
      let estimateRequest;
      const cancelEstimate = () => {
        estimateRequest?.abort();
        estimateRequest = null;
        pending.value = false;
        estimates.value = [];
      };
      watch([selection, usage], cancelEstimate, { deep:true, flush:"sync" });
      onUnmounted(cancelEstimate);
      const estimate = async () => {
        if (pending.value) return;
        if (!selection.value.length) return msg.warning("请选择至少一个模型");
        if (Object.keys(fields.value).some(k=>usage[k]==null)) return msg.warning("请填写完整用量");
        estimateRequest = new AbortController();
        const {signal} = estimateRequest;
        pending.value = true;
        estimates.value = [];
        try {
          const result = await api("POST", "/models/estimate", { group_id:d.value.group_id, models: selection.value, ...usage,
            cache_write_1h:hourlyWrite.value?usage.cache_write_1h:0,
            ...(!images.value?{image_input:0,image_cache_read:0}:{}) },
            {signal,timeout:20000,timeoutMessage:"费用试算超时，请重试"});
          if (!signal.aborted) estimates.value = result.results;
        } catch (e) { if (!signal.aborted) msg.error(e.message); }
        finally {
          if (!signal.aborted) { pending.value = false; estimateRequest = null; }
        }
      };
      const compareWith = r => {
        const name = r?.model;
        if (name && !selection.value.includes(name)) {
          if (selection.value.length === 3) msg.info("已选三个型号，请先移除一个");
          else selection.value = selection.value.concat(name);
        }
        detail.value = null;
        compare.value = true;
        if (selection.value.length && !estimates.value.length) estimate();
      };
      const amount = n => "$" + Number(n.toPrecision(9));
      const list = computed(() => {
        const out = rows.value.filter(r=>match(r));
        if (sort.value === "featured") return out;
        if (sort.value === "name")
          return out.slice().sort((a, b) => a.model.localeCompare(b.model));
        /* 按价排序只比数字。按 Token 是「美元 / 1M」、按次是「美元 / 次」,
           两种量纲混在一张榜上本来就不可比 —— 单价列始终带单位,量纲差异看得见,
           真要单一量纲的榜用「计费方式」筛一下即可。 */
        const dir = sort.value === "price-desc" ? -1 : 1;
        return out.slice().sort((a, b) =>
          (priceKey(a) - priceKey(b)) * dir || a.model.localeCompare(b.model));
      });
      const reset = () => {
        q.value = "";
        for (const name in filters) filters[name] = [];
        sort.value = "featured";
      };

      /* 抽屉里的单价明细:只列真正有值的项。长档单价与普通档并排,
         缺长档的项不显示第二行 —— 跳档时那一项本来就单独回落普通价。 */
      const priceRows = computed(() => {
        const r = detail.value;
        if (!r || r.variants.length || r.billing_mode !== "token") return [];
        return priceLines(r);
      });
      /* 折叠卡的卡名不是可调用名 —— 能填进 model 字段的是各规格全名。
         这里把可调用名单独列出来,避免用户抄了卡名去调然后吃 404。 */
      const callable = computed(() => {
        const r = detail.value;
        if (!r) return [];
        return r.variants && r.variants.length
          ? r.variants.map((v) => v.model) : [r.model];
      });

      /* 表格列。排序统一交给工具条那个 sort,列头不再挂 sorter ——
         两套排序入口摆在一起,用户点了列头就再也说不清当前按什么排的。 */
      const cols = [
        { title: "渠道/模型", key: "model", minWidth: 210, render: (r) =>
            h("div", { style: { display: "flex", alignItems: "center",
              gap: "7px" } }, [provIcon(r.p, 17),
              h("span", { class:"market-model-cell", title:r.info.channel.join("、") },
                [modelPath(r), r.title ? h("small",r.title) : null]), r.featured ? tag("success","推荐") : null, r.shared_key ? tag("info", "共享 Key") : null]) },
        { title: "供应商", key: "vendor", width: 92,
          render: (r) => r.p.n },
        { title: "状态", key: "status", width: 198, render: r =>
            h("div", [h(ModelStatus, {status:r.status,state:r.health,label:healthText[r.health]}),
              r.status?.ttft_ms ? "首字 " + timing(r.status.ttft_ms) : null,
              r.service?.notice ? h("div",{class:"market-notice"},noticeText[r.service.notice]) : null]) },
        { title: "计费方式", key: "billing_mode", width: 92, render: (r) =>
            tag(MODE_TAG[r.billing_mode] || "default",
              MODE[r.billing_mode] || "混合计费") },
        { title: "原始单价 · 美元", key: "price", minWidth: 224, render: r => {
            const prices = r.billing_mode==="token"&&!r.variants.length ? h(TokenRates,{row:r}) :
              h("div",[priceBrief(r),...Object.entries(r.price_rules?.image||{}).map(([k,v])=>h("small",{class:"maas-unit"},k+" "+unitPrice(v)))]);
            return hasTimedRate(r) ? h("div",[prices,
              h("small",{class:"maas-unit"},["当前倍率 ",h(Plaza.components.PlazaRate,{rate:rateLabel(r)})])]) : prices;
          } },
        { title: "规格", key: "variants", width: 58, align: "right",
          render: (r) => (r.variants.length
            ? h("span", MONO_ATTR, r.variants.length) : "—") },
        { title: "", key: "actions", width: 62, render: (r) =>
            h(naive.NButton, { text: true, type: "primary",
              onClick: (e) => { e.stopPropagation(); detail.value = r; },
              "aria-label": "查看 " + r.model + " 详情" }, () => "详情") },
      ];
      const rowProps = (r) => ({ style: "cursor:pointer",
        onClick: e => { if(!e.target.closest(".market-bars")) detail.value = r; } });

      const hasVariants = computed(()=>list.value.some(r=>r.variants.length));
      const visibleCols=computed(()=>cols.filter(c=>(canShowHealth.value||c.key!=="status")
        &&(showPrices.value||c.key!=="price")&&(hasVariants.value||c.key!=="variants")));
      const tableWidth=computed(()=>visibleCols.value.reduce((sum,c)=>sum+(c.width||c.minWidth),0));
      return Object.assign({ d, q, view, sort, detail, list, reset, expanded, filters, facets, filterCount, toggle,
        routes, selectLine, activeRoute, activeGroup, groupId, groupOptions, query, multiplier, ratio, ratePrice, rateBlocks, tokenColumns, tokenRate,
        rateLabel, hasTimedRate, routeIntro, timeRules, commonSchedule,
        contextOptions, contextSize, viewOptions, selectView,
        healthText, timing, noticeText, kindNames, canShowHealth, absTime, visibleCols, tableWidth,
        compare, compareWith, usage, fields, choices, images, hourlyWrite, selection, estimate, estimates, amount, pending,
        showPrices,unitPrice,priceRows, callable, rowProps, tryModel, guideLink, channelFor, modelPath,
        mediaLink:(r,name) => "#/media"+qs({kind:r.media[name],model:name}, {keepAll:true}),
        MODE, MODE_TAG, SRC_TEXT, SORT_OPTS, MONO, fmt, copy, priceBrief, go,
        total: computed(() => rows.value.length) }, s);
    },
    template: `
<Load :loading="loading" :error="error" :on-retry="reload">
<div v-if="view==='routes'" class="plaza-routes">
  <div class="plaza-tools">
    <n-input v-model:value="q" clearable placeholder="搜索线路、分组或模型" :input-props="{'aria-label':'搜索线路、分组或模型'}">
      <template #prefix><Ic name="search" :size="17"/></template>
    </n-input>
    <n-dropdown placement="bottom-end" trigger="click" :options="viewOptions" @select="selectView">
      <button type="button" class="plaza-tool" aria-haspopup="menu" title="切换视图、筛选与更多操作" aria-label="切换视图、筛选与更多操作"><Ic name="sliders" :size="17"/></button>
    </n-dropdown>
    <button type="button" class="plaza-tool" :disabled="loading" title="刷新模型和价格" aria-label="刷新模型和价格" @click="reload"><Ic name="refresh" :size="17"/></button>
  </div>
  <n-empty v-if="!activeRoute" :description="query ? '没有符合条件的线路、分组或模型' : '暂无启用的公开分组'">
    <template #extra><n-button v-if="query" secondary @click="reset">清空搜索</n-button></template>
  </n-empty>
  <div v-else class="plaza-layout">
    <aside class="plaza-lines" aria-label="线路">
      <div class="plaza-label">线路</div>
      <div class="plaza-list">
        <button v-for="line in routes" :key="line.name" type="button" class="plaza-line"
          :aria-pressed="activeRoute===line" @click="selectLine(line)">
          <span class="plaza-mark" :style="{'--brand':line.p?.c}" aria-hidden="true">
            <PIcon v-if="line.p" :model="line.p" :size="16"/><Ic v-else name="cube" :size="16"/>
          </span>
          <span>{{line.name}}</span><small v-if="showPrices"><PlazaRate :rate="line.rate"/></small>
        </button>
      </div>
    </aside>
    <section class="plaza-sheet" :aria-label="activeRoute.name">
      <header class="plaza-identity">
        <span class="plaza-mark" :style="{'--brand':activeRoute.p?.c}" aria-hidden="true">
          <PIcon v-if="activeRoute.p" :model="activeRoute.p" :size="24"/><Ic v-else name="cube" :size="24"/>
        </span>
        <div>
          <h2>{{activeRoute.name}}</h2>
          <p>{{routeIntro}}</p>
        </div>
      </header>
      <div class="plaza-group">
        <div class="plaza-label" id="plaza-groups">分组</div>
        <div class="plaza-choices" role="radiogroup" aria-labelledby="plaza-groups">
          <label v-for="item in activeRoute.groups" :key="item.page.group_id" class="plaza-current"
            :class="{'is-selected':d.group_id===item.page.group_id}">
            <input type="radio" name="plaza-group" :aria-label="item.page.group" :checked="d.group_id===item.page.group_id"
              :value="item.page.group_id" @change="groupId=item.page.group_id">
            <span>{{item.page.group}}</span>
            <small>{{item.models.length ? item.models.length+' 个模型' : '暂无模型'}}</small>
            <PlazaRate v-if="showPrices" :rate="item.rate.mixed ? rateLabel(null,item.page) : item.rate"/>
          </label>
        </div>
        <div v-if="d.plaza_notice && !d.guest" class="plaza-description"><Ic name="info" :size="14"/><span class="plaza-notice">{{d.plaza_notice}}</span></div>
        <div v-if="showPrices && ['free','quota'].includes(d.policy)" class="plaza-description">
          <Ic name="info" :size="14"/><span>{{d.policy==='free' ? '分组免费，单价仅供参考。' : '按分组额度结算。'}}</span>
        </div>
        <div v-if="commonSchedule" class="plaza-description">
          <Ic name="clock" :size="14"/><span>{{commonSchedule}}（北京时间）</span>
        </div>
      </div>
      <n-empty v-if="!activeGroup.models.length" class="plaza-price" description="该公开分组暂无可用模型"/>
      <section class="plaza-price" v-for="block in rateBlocks" :key="block.key">
        <div class="plaza-price-title">
          <span>{{block.key==='hidden' ? '模型' : '价格'}}</span>
          <template v-if="block.key==='token' && contextOptions.length>1">
            <span>上下文</span>
            <RubberSegment label="上下文" v-model:value="contextSize" :options="contextOptions"/>
          </template>
          <span v-if="block.unit" class="plaza-caption">美元额度 / {{block.unit}} · {{d.policy==='free'?'仅供参考':activeGroup.rate.mixed?'已按各模型当前倍率折算':'已按 '+activeGroup.rate.now+' 折算'}}</span>
          <a v-else-if="d.price_access==='login'" href="#/login?next=plaza" class="console-text-link plaza-caption">登录查看价格</a>
        </div>
        <div class="plaza-table-scroll" :class="{'has-token-prices':block.key==='token'}">
        <table class="plaza-table" :aria-label="activeRoute.name+'模型价格'">
          <thead><tr>
            <th scope="col"><span class="console-sr-only">模型</span></th>
            <template v-if="block.key==='token'">
              <th v-for="[key,label] in tokenColumns" :key="key" scope="col">{{label}}</th>
            </template>
            <th v-else-if="block.key!=='hidden'" scope="col">{{block.key==='image' ? '每张' : block.key==='per_request' ? '每次' : '计费方式'}}</th>
          </tr></thead>
          <tbody>
            <tr v-for="r in block.rows" :key="r.model">
              <th scope="row">
                <div class="plaza-model">
                  <button type="button" class="plaza-id" :aria-label="'查看 '+r.model+' 详情'" @click="detail=r.source">{{r.model}}</button>
                  <button type="button" class="plaza-copy" title="复制模型 ID" :aria-label="'复制模型 ID '+r.model" @click="copy(r.model,'已复制模型 ID')"><Ic name="copy" :size="14"/></button>
                </div>
                <small v-if="showPrices && !commonSchedule && r.price_rules?.windows?.length">{{timeRules(r)}}（北京时间）</small>
                <small v-if="showPrices && activeGroup.rate.mixed && r.time_multiplier!=null"><PlazaRate :rate="rateLabel(r)"/></small>
              </th>
              <template v-if="block.key==='token'">
                <td v-for="[key] in tokenColumns" :key="key">
                  {{ratePrice(tokenRate(r,key),r)}}
                  <small v-if="key==='cache_write_price' && r.price_rules?.cache_write_1h_price!=null">1 小时 {{ratePrice(r.price_rules.cache_write_1h_price,r)}}</small>
                  <small v-if="r.price_rules?.image_tokens?.[key]!=null">图片 {{ratePrice(r.price_rules.image_tokens[key],r)}}</small>
                </td>
              </template>
              <td v-else-if="block.unit">
                {{ratePrice(r.per_request_price,r)}}
                <small v-if="block.key==='image'" v-for="(price,size) in r.price_rules?.image" :key="size">{{size}} {{ratePrice(price,r)}}</small>
              </td>
              <td v-else-if="block.key!=='hidden'">{{priceBrief(r)}}</td>
            </tr>
          </tbody>
        </table>
        </div>
      </section>
    </section>
  </div>
</div>
<div v-else class="market">
  <header class="market-title">
    <div><h1>模型广场</h1><span><MetricValue :value="total + ' 项模型'" animate/></span></div>
    <div class="market-actions">
      <n-button secondary @click="view='routes'"><template #icon><Ic name="cube" :size="16"/></template>线路视图</n-button>
      <n-button secondary @click="go(d.guest ? '#/login?next=keys' : '#/keys')"><template #icon><Ic name="key" :size="16"/></template>获取密钥</n-button>
      <a v-if="d.price_access==='login'" class="console-text-link" href="#/login?next=plaza">登录查看价格</a>
      <n-button v-if="showPrices" type="primary" @click="compareWith(null)" :disabled="!total"><template #icon><Ic name="bars" :size="16"/></template>对比费用{{selection.length?' · '+selection.length:''}}</n-button>
    </div>
  </header>
  <div class="market-query">
    <n-input v-model:value="q" clearable placeholder="搜索渠道、模型、供应商或规格" :input-props="{'aria-label':'搜索模型'}">
      <template #prefix><Ic name="search" :size="18"/></template>
    </n-input>
    <n-button class="market-mobile-filter" :aria-expanded="expanded" @click="expanded=!expanded">
      <template #icon><Ic name="sliders" :size="16"/></template>筛选{{filterCount?' · '+filterCount:''}}</n-button>
    <n-button quaternary :loading="loading" title="刷新模型和状态" aria-label="刷新模型和状态" @click="reload"><template #icon><Ic name="refresh" :size="17"/></template></n-button>
  </div>
  <div class="market-layout">
    <aside class="market-filters" :class="{'is-expanded':expanded}">
      <header><strong>筛选条件</strong><button type="button" @click="reset" :disabled="!q&&!filterCount&&sort==='featured'">重置</button></header>
      <details v-for="f in facets" :key="f.id" :data-filter="f.id" open>
        <summary>{{f.title}}<Ic name="chevronDown" :size="16"/></summary>
        <button v-for="o in f.options" :key="o.value" class="market-option" type="button" :aria-pressed="filters[f.id].includes(o.value)"
          :disabled="!o.count && !filters[f.id].includes(o.value)" @click="toggle(f.id,o.value)">
          <i><Ic v-if="filters[f.id].includes(o.value)" name="check" :size="12"/></i>
          <PIcon v-if="o.icon" :model="o.icon" :size="16"/><span>{{o.label}}</span><small>{{o.count}}</small>
        </button>
      </details>
      <n-button type="primary" block class="market-mobile-filter" @click="expanded=false">查看 {{list.length}} 个模型</n-button>
    </aside>
    <section class="market-results">
      <div class="market-toolbar">
        <div><strong>{{list.length}} 个结果</strong><span v-if="groupOptions.length<=1">{{d.group||'暂无启用的公开分组'}}</span></div>
        <n-select v-if="groupOptions.length>1" :value="d.group_id" :options="groupOptions" @update:value="id=>groupId=id"
          filterable size="small" style="width:160px;max-width:100%" aria-label="公开分组"/>
        <n-select v-model:value="sort" :options="showPrices?SORT_OPTS:SORT_OPTS.slice(0,2)" size="small" style="width:130px" aria-label="排序"/>
        <RubberSegment class="dash-segments" label="模型展示方式">
          <button v-if="canShowHealth" type="button" class="market-health-tab" aria-label="监测视图" title="监测视图" :aria-pressed="view==='health'" @click="view='health'"><Ic name="pulse" :size="16"/><span>监测</span></button>
          <button v-for="m in ['card','table']" :key="m" type="button" :aria-label="m==='card'?'卡片':'表格'" :aria-pressed="view===m" @click="view=m"><Ic :name="m==='card'?'grid':'list'" :size="16"/></button>
        </RubberSegment>
      </div>
      <div class="market-explain">
        <template v-if="showPrices">
        <span v-if="d.policy==='balance'">原始单价 · 分组倍率 <PlazaRate :rate="rateLabel()"/></span>
        <span v-else>{{d.policy==='free'?'分组免费':'按额度限制'}} · 原始单价仅供参考</span>
        <span v-if="d.guest">实际价格以密钥绑定分组为准</span>
        </template>
        <span v-if="canShowHealth">近 {{d.status_days}} 天 · 每天一格，灰色表示未检测，选中可查看详情</span>
      </div>
      <n-empty v-if="!list.length" :description="q || filterCount ? '没有符合条件的模型' : '当前分组暂无可用模型'">
        <template #extra><n-button v-if="q || filterCount" secondary @click="reset">清空筛选</n-button></template>
      </n-empty>
      <div v-else-if="view==='health' && canShowHealth" class="market-monitor-list">
        <article v-for="r in list" :key="r.model">
          <ModelStatus :status="r.status" :state="r.health" :label="healthText[r.health]">
            <button @click="detail=r" type="button" :aria-label="'查看 '+modelPath(r)+' 监测详情'">{{modelPath(r)}} API 服务<Ic name="info" :size="15"/></button>
          </ModelStatus>
        </article>
      </div>
      <div v-else-if="view==='card'" class="market-grid">
        <article class="market-card" v-for="r in list" :key="r.model">
          <div class="market-identity">
            <span class="market-logo"><PIcon :model="r.p" :size="24"/></span>
            <button type="button" @click="detail=r" :title="modelPath(r)">
              <b><span v-if="channelFor(r)" class="market-channel">{{channelFor(r)}}<i>/</i></span>{{r.model}}</b>
              <small>{{r.p.n}}<template v-if="r.info.channel.length>1"> · {{r.info.channel.length}} 个渠道</template>{{r.title?' · '+r.title:''}}</small>
            </button>
            <button v-if="!r.variants.length" class="market-copy" type="button" @click="copy(r.model,'已复制模型 ID')" :aria-label="'复制模型 ID '+r.model" title="复制调用所用的模型 ID"><Ic name="copy" :size="16"/></button>
          </div>
          <p v-if="r.description" :title="r.description">{{r.description}}</p>
          <div class="market-tags">
            <span v-if="r.featured" class="market-featured">推荐</span><span v-for="k in r.info.kind" :key="k">{{kindNames[k]||k}}</span>
            <span>{{MODE[r.billing_mode] || '混合计费'}}</span><span v-if="r.shared_key">共享 Key</span>
            <span v-if="r.variants.length">{{r.variants.length}} 种规格</span>
          </div>
          <div v-if="showPrices" class="market-rate">
            <TokenRates v-if="r.billing_mode==='token'&&!r.variants.length" :row="r"/>
            <div v-else><span>{{r.variants.length?'规格价格':'调用单价'}}</span><b>{{priceBrief(r)}}</b>
              <small class="maas-unit" v-for="(v,k) in r.price_rules?.image">{{k}} {{unitPrice(v)}}</small>
            </div>
            <small v-if="r.price_rules?.tiers?.length">上下文 {{r.price_rules.tiers.length}} 档</small>
          </div>
          <small v-if="hasTimedRate(r)" class="maas-unit">当前倍率 <PlazaRate :rate="rateLabel(r)"/></small>
          <div v-if="canShowHealth" class="market-signal">
            <ModelStatus :status="r.status" :state="r.health" :label="healthText[r.health]"/>
            <small v-if="r.status?.checked_at">最近检测 {{absTime(r.status.checked_at)}}<template v-if="r.status.ttft_ms"> · 首字 {{timing(r.status.ttft_ms)}}</template></small>
            <small v-else>暂无检测记录</small>
          </div>
          <span v-if="r.service?.notice" class="market-notice">公告 · {{noticeText[r.service.notice]}}</span>
          <footer>
            <button type="button" @click="detail=r" :aria-label="'查看 '+r.model+' 详情'">查看详情</button>
            <button v-if="showPrices&&!r.variants.length" type="button" @click="compareWith(r)">试算</button>
            <n-button v-if="r.variants.length" type="primary" secondary size="small" @click="detail=r">选择规格</n-button>
            <n-button v-else-if="r.chat && $site.features.playground!==false" type="primary" secondary size="small" @click="go(tryModel(r.model))">{{d.guest?'登录试用':'试调'}}</n-button>
            <n-button v-if="r.media?.[r.model] && $site.features.media!==false" type="primary" secondary size="small" @click="go(mediaLink(r,r.model))">{{d.guest?'登录生成':'生成'}}</n-button>
          </footer>
        </article>
      </div>
      <n-data-table v-else :columns="visibleCols" :data="list" size="small" :scroll-x="tableWidth" :row-key="r=>r.model" :row-props="rowProps"
        :pagination="{pageSize:20,pageSlot:5,showSizePicker:true,pageSizes:[20,50,100],prefix:({itemCount})=>'总计 '+itemCount}"/>
    </section>
  </div>
</div>

<n-modal v-model:show="compare" preset="card" title="对比费用" style="width:min(780px,calc(100vw - 24px))">
  <n-space vertical :size="15">
    <div>选择 1 至 3 个实际调用型号，按「{{ d.group }}」的分组倍率和各模型当前时段试算。只计算价格，不发起调用。</div>
    <n-select :value="selection" @update:value="v=>selection=v || []" multiple filterable clearable :options="choices" :max="3" placeholder="添加对比型号"/>
    <div class="catalog-samples"><label v-for="(label,k) in fields" :key="k">{{label}}
      <n-input-number v-model:value="usage[k]" :min="k==='units'?1:0" :max="k==='units'?1000000:1000000000" :precision="0" :show-button="false"/></label></div>
    <div class="maas-fields">
      <label>思考等级<n-select v-model:value="usage.effort" clearable placeholder="未指定" :options="['none','minimal','low','medium','high','xhigh','max'].map(value=>({label:value,value}))"/></label>
      <label>图片分辨率<n-select v-model:value="usage.size" clearable placeholder="默认单价" :options="['1K','2K','4K'].map(value=>({label:value,value}))"/></label>
    </div>
    <div v-if="images" class="catalog-meta">输入不含缓存。图片按实际 Token 总量计价，张数只影响按次收费项。</div>
    <div v-else class="catalog-meta">普通输入不含缓存。按输入与缓存合计选择档位，按当前北京时间匹配时段。</div>
    <div v-if="hourlyWrite" class="catalog-meta">两档写入量分开填写。没有 1 小时单价的模型按基础写入价计算两档合计。</div>
    <n-button type="primary" :loading="pending" :disabled="!selection.length" @click="estimate">计算费用</n-button>
    <div class="catalog-estimate" v-for="e in estimates" :key="e.model">
      <div><strong>{{ e.model }}</strong><div class="catalog-meta">{{ MODE[e.mode] }} {{ e.mode==='token' ? (e.tier==='long'?'· 长档':e.tier==='context'?'· 区间价':'· 普通档') : '' }}</div></div>
      <div><span>原价</span><b>{{ amount(e.cost) }}</b></div>
      <div><span>倍率后</span><b>{{ amount(e.amount) }}</b></div>
      <div><span>预计扣余额</span><b>{{ amount(e.debit) }}</b></div>
    </div>
    <div v-if="d.policy!=='balance'" class="admin-impact">当前分组{{ d.policy==='quota'?'按额度限制':'免费' }}，不扣余额。带额度限制的密钥仍按折算费用统计。</div>
  </n-space>
</n-modal>

<n-drawer :show="!!detail" width="min(500px, 100vw)" placement="right"
  @update:show="v => { if (!v) detail = null }">
  <n-drawer-content v-if="detail" closable :native-scrollbar="false"
    :title="modelPath(detail)">
    <n-space align="center" :size="9" style="margin:-4px 0 2px">
      <PIcon :model="detail.model" :size="18"/>
      <n-text depth="3" style="font-size:12.5px">
        {{ detail.p.n }}</n-text>
      <n-tag size="small" round :bordered="false"
        :type="MODE_TAG[detail.billing_mode] || 'default'">
        {{ MODE[detail.billing_mode] || '混合计费' }}</n-tag>
    </n-space>

    <div v-if="detail.info.channel.length" class="market-channels">
      <span>渠道</span><b v-for="c in detail.info.channel" :key="c">{{c}}</b>
      <small>渠道用于筛选，调用时由网关自动路由。复制模型 ID 即可接入。</small>
    </div>
    <n-divider style="margin:16px 0 14px"/>
    <div v-if="canShowHealth" class="market-detail">
      <div><b>{{modelPath(detail)}} · API 服务</b></div>
      <ModelStatus :status="detail.status" :state="detail.health" :label="healthText[detail.health]"/>
      <p v-if="detail.status?.days">近 {{detail.status.days}} 天 · 绿为正常，黄为偏慢，橙为部分异常，红为不可用，灰为未检测。按有记录的分钟统计，多渠道任一可用即为成功。</p>
      <p v-if="detail.status?.checked_at">最近检测 {{absTime(detail.status.checked_at)}} · 首字 {{timing(detail.status.ttft_ms)}} · 耗时 {{timing(detail.status.latency_ms)}}</p>
      <p v-if="detail.service?.notice">服务公告 · {{noticeText[detail.service.notice]}} · {{absTime(detail.service.published_at)}}</p>
    </div>
    <h3 v-if="detail.title">{{ detail.title }}</h3>
    <p v-if="detail.description" style="white-space:pre-wrap;overflow-wrap:anywhere">{{ detail.description }}</p>
    <template v-if="showPrices">
    <n-button v-if="!detail.variants.length" secondary style="margin-bottom:14px" @click="compareWith(detail)">加入费用对比</n-button>
    <SectionHead icon="dollar" :title="detail.price_rules?.official_model?'官方定价':'原始单价'"
      :sub="detail.price_rules?.official_model || SRC_TEXT[detail.price_source] || '各规格来源不一'" color="#4a6fa5"/>
    <small v-if="detail.billing_mode!=='free' && d.policy!=='free'" class="maas-unit">
      当前倍率 <PlazaRate :rate="rateLabel(detail)"/>
    </small>

    <TokenRates v-if="priceRows.length" :row="detail"/>
    <n-alert v-else-if="detail.billing_mode === 'free'" type="success"
      :bordered="false" :show-icon="false" style="margin-top:12px">
      该型号已配置为免费，调用仍受分组与密钥限制。
    </n-alert>
    <n-text v-else :style="[MONO, {fontSize:'13px',fontWeight:650,
      display:'block',marginTop:'12px'}]">{{ priceBrief(detail) }}</n-text>

    <n-text v-if="detail.long_threshold&&!detail.price_rules?.tiers?.length" depth="3"
      style="font-size:11.5px;display:block;margin-top:9px">
      输入 + 缓存合计超过 {{ fmt(detail.long_threshold, 0) }} token 时整次换长档;
      某项没配长档价,该项单独回落普通价。
    </n-text>
    <div class="maas-note" v-if="detail.price_rules">
      <p v-if="detail.price_rules.image_tokens">文字缓存读 {{unitPrice(detail.cache_read_price)}} · 图片缓存读 {{unitPrice(detail.price_rules.image_tokens.cache_read_price)}} / 百万 Token</p>
      <p v-for="(v,k) in detail.price_rules.image">{{k}} · {{unitPrice(v)}} / 张</p>
      <p v-for="t in detail.price_rules.tiers">{{t.minimum}} – {{t.maximum??'不限'}} Token · 输入 {{unitPrice(t.input_price)}} / 输出 {{unitPrice(t.output_price)}} / 缓存读 {{unitPrice(t.cache_read_price??detail.cache_read_price)}} / 缓存写 {{unitPrice(t.cache_write_price??detail.cache_write_price)}}（每百万）</p>
      <p v-for="(v,k) in detail.price_rules.effort">思考等级 {{k}} × {{v}}</p>
      <p v-for="w in detail.price_rules.windows">{{w.calendar==='cn_weekday'?'周一至周五（中国节假日除外）':'每天'}} · 北京时间 {{w.start}} – {{w.end}} × {{w.multiplier}}</p>
    </div>
    </template>
    <a v-else-if="d.price_access==='login'" href="#/login?next=plaza" class="console-text-link">登录查看价格</a>
    <template v-if="detail.variants.length">
      <n-divider style="margin:18px 0 14px"/>
      <SectionHead icon="sliders" :title="showPrices?'规格与单价':'规格'" color="#8a6d3b"/>
      <n-space vertical :size="6" style="margin-top:12px">
        <div v-for="v in detail.variants" :key="v.model"
          style="display:flex;align-items:center;gap:8px">
          <span :style="[MONO, {fontSize:'12px',flex:1,minWidth:0,
            overflow:'hidden',textOverflow:'ellipsis',whiteSpace:'nowrap'}]"
            :title="v.model">{{ v.spec }}</span>
          <span v-if="showPrices" :style="[MONO, {fontSize:'12px',fontWeight:600}]">
            {{ priceBrief(v) }}<br v-if="hasTimedRate(v)"/><PlazaRate v-if="hasTimedRate(v)" :rate="rateLabel(v)"/></span>
          <n-button v-if="showPrices" size="tiny" secondary @click="compareWith(v)">试算</n-button>
          <n-button quaternary circle size="tiny"
            @click="copy(v.model, '已复制模型名')">
            <Ic name="copy" :size="13"/></n-button>
        </div>
      </n-space>
    </template>

    <n-divider style="margin:18px 0 14px"/>
    <div v-if="detail.chat && !detail.variants.length" class="project-links">
      <a v-if="$site.features.home!==false && $site.features.public_models!==false" class="console-text-link" :href="guideLink(detail.model)">查看接入代码</a>
    </div>
    <SectionHead icon="cube" title="怎么调用"
      :sub="detail.variants.length
        ? '卡片标题只是归类名,填进 model 的必须是下面这些全名'
        : '把这个名字填进请求的 model 字段'" color="#4a6fa5"/>
    <n-space vertical :size="6" style="margin-top:12px">
      <n-input-group v-for="name in callable" :key="name">
        <n-input :value="name" readonly/>
        <n-button secondary @click="copy(name, '已复制模型名')">复制</n-button>
        <n-button v-if="detail.media?.[name] && $site.features.media!==false" type="primary"
          @click="go(mediaLink(detail,name))">{{ d.guest ? '登录生成' : '生成' }}</n-button>
        <n-button v-if="$site.features.playground!==false && detail.chat && (!detail.variants.length || detail.variants.find(v => v.model === name)?.chat)"
          type="primary" @click="go(tryModel(name))">{{ d.guest ? '登录试用' : '试调' }}</n-button>
      </n-input-group>
    </n-space>
  </n-drawer-content>
</n-drawer>
</Load>`,
  };

  /* ---- 在线体验 ----
     一次体验就是一次真实网关请求:走 /api/playground/chat(会话鉴权，可选本人密钥),
     计费与 /v1/chat/completions 同路,消费如实进「调用日志」。
     所以这里不做任何"试用额度"的概念,余额不足就跟真调用一样被 402 拦住。 */

  /* 把 SSE 流读成一段段增量。fetch + ReadableStream 而不是 EventSource:
     EventSource 只能 GET、不能带 Authorization 头。 */
  async function readSSE(res, onDelta, onUsage) {
    if (!res.body) throw new Error("响应没有可读取的事件流");
    const reader = res.body.getReader();
    const dec = new TextDecoder();
    let buf = "", data = [], terminal = false, ended = false;
    const frame = () => {
      if (!data.length) return;
      const raw = data.join("\n");
      data = [];
      if (raw.trim() === "[DONE]") { terminal = true; ended = true; return; }
      let obj;
      try { obj = JSON.parse(raw); }
      catch (e) { throw new Error("事件流数据格式错误，请重试"); }
      if (obj.error) {
        const error = obj.error;
        throw new Error(typeof error === "string" ? error
          : error.message || JSON.stringify(error));
      }
      if (obj.usage) onUsage(obj.usage);
      const choice = (obj.choices || [])[0] || {};
      const delta = choice.delta || choice.message || {};
      const content = delta.content || delta.refusal;
      const reasoning = delta.reasoning_content || delta.reasoning;
      if (content) onDelta(content);
      if (reasoning) onDelta(reasoning, true);
      if (["error", "failed"].includes(choice.finish_reason)) throw new Error("生成失败，请按请求 ID 核对用量");
      if (choice.finish_reason != null) terminal = true;
    };
    const consume = (eof = false) => {
      while (!ended) {
        const i = buf.search(/[\r\n]/);
        if (i < 0 || (!eof && buf[i] === "\r" && i === buf.length - 1)) break;
        const line = buf.slice(0, i);
        const width = buf[i] === "\r" && buf[i + 1] === "\n" ? 2 : 1;
        buf = buf.slice(i + width);
        if (!line) { frame(); continue; }
        if (line.startsWith(":")) continue;
        const colon = line.indexOf(":");
        const field = colon < 0 ? line : line.slice(0, colon);
        if (field === "data") {
          let value = colon < 0 ? "" : line.slice(colon + 1);
          if (value.startsWith(" ")) value = value.slice(1);
          data.push(value);
        }
      }
    };
    try {
      while (!ended) {
        const { done, value } = await reader.read();
        buf += done ? dec.decode() : dec.decode(value, { stream: true });
        consume(done);
        if (done) {
          if (buf.trim() || data.length || !terminal)
            throw new Error("事件流提前结束，已收到的部分内容已保留，请重试");
          break;
        }
      }
    } finally {
      try { await reader.cancel(); } catch (e) { /* 保留原始读取/上游错误 */ }
      reader.releaseLock();
    }
  }

  const Playground = {
    components: { Load, SectionHead, Ic, PIcon },
    setup() {
      const models = ref([]);
      const requested = routeParams().get("model");
      const model = ref("");
      const project = ref(null);
      const policy = ref(""), multiplier = ref(1), replacement = ref(null);
      const usableKeys = ref([]);
      const keys = computed(() => usableKeys.value.filter(k => !k.team || window.BitSite.features.teams!==false));
      const key = ref(routeParams().get("api_key_id") || "session");
      const plans = ref([]);
      const selectedKey = computed(() => key.value === "session" || key.value.startsWith("sub:")
        ? null : keys.value.find(k => String(k.id) === key.value));
      const scopedKey = computed(() => {
        const k = selectedKey.value;
        return k?.team_id || k?.route_group_id ? k : null;
      });
      const teamKey=computed(()=>scopedKey.value?.team_id?scopedKey.value:null);
      const seat=ref(null),modelProblem=ref(""),switching=ref(false);
      const planId=computed(()=>teamKey.value?seat.value:key.value.startsWith("sub:")?Number(key.value.slice(4)):
        selectedKey.value?.subscription_id);
      const selectedPlan=computed(()=>plans.value.find(s=>s.id===planId.value));
      const keyOpts = computed(() => [{ label: "当前账号 · 不使用密钥", value: "session" }]
        .concat(plans.value.map(s=>({label:"订阅 · "+s.name+" #"+s.id,value:"sub:"+s.id})))
        .concat(keys.value.map(k => ({
          label: (k.name || "密钥 #" + k.id) + " · " + k.key_masked + (k.team?" · 团队 "+k.team:k.subscription_id?" · 订阅 #"+k.subscription_id:""),
          value: String(k.id),
        }))));
      const missingKey = computed(() => !keyOpts.value.some(k => k.value === key.value));
      const temperature = ref(null);
      const maxTokens = ref(null);
      const modelUrl = requested ? "/models?previous_model=" + encodeURIComponent(requested) : "/models";
      const showCatalog = r => {
        seat.value=r.seat_id;
        policy.value = POLICY[r.policy] || r.policy;
        multiplier.value = r.rate_multiplier ?? 1;
        /* 只留对话模型:chat 位由渠道的 CAP_CHAT 声明,图/视频渠道进不来。
           折叠卡的卡名不是可调用名 —— 有 variants 就展开成每个规格的调用名,
           否则选中后发给 /api/playground/chat 会吃 404 unknown model。 */
        const out = [];
        const seen = new Set();
        for (const m of (r.data || [])) {
          if (!m.chat) continue;
          const names = (m.variants && m.variants.length)
            ? m.variants.filter(v => v.chat !== false).map(v => v.model) : [m.model];
          for (const name of names) {
            if (seen.has(name)) continue;
            seen.add(name);
            out.push(Object.assign({}, m, m.variants?.find(v=>v.model===name), { model: name, variants: [] }));
          }
        }
        models.value = out;
        replacement.value = seen.has(r.replacement) ? r.replacement : null;
        if (!seen.has(model.value)) model.value = requested ? (seen.has(requested) ? requested : "") : out[0]?.model || "";
      };
      let personal, catalogVersion=0;
      const turns = ref([]);      // {role, text, reasoning, frt, ms, usage, err}
      const draft = ref("");
      const busy = ref(false);
      let abort = null;

      const s = useFetch(() => Promise.all([api("GET", modelUrl), P.loadKeys(),api("GET","/subscriptions")]), ([r, info, subscriptions]) => {
        plans.value = subscriptions.items.filter(s=>s.state==="active");
        personal = r;
        usableKeys.value = P.keyRecords(info).filter(k => k.status === "active" && !k.expired && !k.quota_exhausted && !k.group_revoked);
        if(!scopedKey.value) showCatalog(personal);
        project.value = info.project;
      });
      watch(scopedKey,async k=>{
        const version=++catalogVersion;
        modelProblem.value=""; switching.value=!!k;
        if(!k){showCatalog(personal);return;}
        try{
          const data=await api("GET","/models"+qs({[k.team_id?"team_key_id":"api_key_id"]:k.id,previous_model:requested}, {keepAll:true}));
          if(version===catalogVersion) showCatalog(data);
        }catch(e){
          if(version===catalogVersion){modelProblem.value=e.message;models.value=[];model.value="";seat.value=null;}
        }finally{if(version===catalogVersion)switching.value=false;}
      });

      const allowed = (name) => {
        if (planId.value && !selectedPlan.value?.spec.models.includes(name)) return false;
        if (key.value === "session" || key.value.startsWith("sub:")) return true;
        const k = selectedKey.value;
        return !!k && (!k.allowed_models.length || k.allowed_models.some(p =>
          p.endsWith("*") ? name.startsWith(p.slice(0, -1)) : name === p));
      };
      const opts = computed(() => models.value.map((m) => ({
        value: m.model, label: m.title ? m.title + " · " + m.model : m.model, icon: prov(m.model), disabled: !allowed(m.model) })));
      const canSend = computed(() => !switching.value && !!model.value && !missingKey.value && allowed(model.value));
      const renderOpt = (o) => (o && o.icon
        ? h("div", { style: { display: "flex", alignItems: "center",
            gap: "7px" } }, [provIcon(o.icon, 15),
            h("span", null, o.label)])
        : (o && o.label));

      const stop = () => { if (abort) abort.abort(); };
      const conversation = ref(null), composer = ref(null), tuning = ref(false);
      const editing = ref(null);
      let follow = true;
      const checkScroll = () => {
        const box = conversation.value;
        follow = !box || box.scrollHeight - box.clientHeight - box.scrollTop < 72;
      };
      const scrollToLatest = () => Vue.nextTick(() => {
        const box = conversation.value;
        if (box && follow) box.scrollTop = box.scrollHeight;
      });
      const fill = (text, index = null) => {
        if (busy.value) return;
        draft.value = text;
        editing.value = index;
        Vue.nextTick(() => composer.value?.focus());
      };
      const edit = index => fill(turns.value[index].text, index);
      const history = P.UI.useChatHistory({
        project, key, teamKey, missingKey, models, model, temperature, maxTokens, allowed,
        turns, draft, editing, busy, stop, scrollToLatest: () => { follow = true; scrollToLatest(); },
        resume: !requested && !routeParams().get("api_key_id"),
      });
      const bills = P.UI.useTurnBills({turns, models, multiplier, history});

      const send = async () => {
        const text = draft.value.trim();
        if (!text || busy.value) return;
        if (!canSend.value) return msg.warning("请选择可用的密钥和模型");
        if (!history.refresh()) return msg.warning("这段对话已删除，请开启新对话");
        // 编辑只改变新一轮的上下文，原请求的扣费和记录由服务端保留。
        if (editing.value != null) turns.value.splice(editing.value);
        editing.value = null;
        draft.value = "";
        follow = true;
        turns.value.push({ role: "user", text: text });
        /* 整段历史一起发:体验的是多轮对话,只发最后一句就不是同一件事。
           历史越长 input token 越多、花费也越多 —— 和真接进去一模一样。 */
        const messages = turns.value
          .filter((t) => t.role === "user" || t.text)
          .map((t) => ({ role: t.role, content: t.text }));
        const cur = reactive({ role: "assistant", text: "", reasoning: "", rid: "", model: model.value,
                               teamId:teamKey.value?.team_id,
                               frt: null, ms: null, usage: null, bill: null, err: "" });
        turns.value.push(cur);
        const saved = history.save();
        scrollToLatest();
        busy.value = true;
        abort = new AbortController();
        const t0 = Date.now();
        try {
          const res = await fetch(BASE + "/api/playground/chat", {
            method: "POST", signal: abort.signal,
            headers: { "Content-Type": "application/json",
                       ...P.authHeaders() }, credentials: "same-origin",
            body: JSON.stringify({ model: model.value, messages, project_id: project.value.id,
              api_key_id: selectedKey.value?.id,
              subscription_id: key.value.startsWith("sub:") ? planId.value : undefined,
              temperature: temperature.value ?? undefined, max_tokens: maxTokens.value ?? undefined }),
          });
          cur.rid = res.headers.get("X-Request-Id");
          if (!res.ok) {
            let d = null;
            try { d = (await res.json()).detail; } catch (e) {}
            throw new Error(d && typeof d === "object"
              ? (d.message || JSON.stringify(d)) : (d || res.status));
          }
          await readSSE(res, (delta, isReasoning) => {
            if (cur.frt == null) cur.frt = Date.now() - t0;
            if (isReasoning) cur.reasoning += delta;
            else cur.text += delta;
            scrollToLatest();
          }, (u) => { cur.usage = u; });
        } catch (e) {
          cur.err = e.name === "AbortError" ? "已停止" : (e.message || String(e));
        } finally {
          cur.ms = Date.now() - t0;
          if (saved) history.save(saved);
          scrollToLatest();
          busy.value = false;
          abort = null;
          /* 这一轮的钱已经扣了,让顶栏余额跟着变,否则要刷新才看得到。 */
          window.dispatchEvent(new Event("bitapi:me-changed"));
          if (cur.rid && !cur.teamId) bills.scheduleBill(() => bills.fetchTurnBill(cur, true, saved), 200);
        }
      };

      onUnmounted(stop);
      return Object.assign({ models, model, opts, renderOpt, turns, draft,
        composer, conversation, tuning, editing, edit, fill, checkScroll,
        history, ...bills, busy, send, stop, clear:history.clear, MONO, SUBSTY, kf, nf, go, copy, usageLink, guideLink,
        key, keyOpts, selectedPlan, planId, teamKey, switching, modelProblem, missingKey, requested, canSend, policy, multiplier, temperature, maxTokens,
        suggestion: computed(() => replacement.value && allowed(replacement.value) ? replacement.value : null),
        keysLink: computed(() => "#/keys" + qs({ model: model.value || requested }, { keepAll:true })),
        selected: computed(() => models.value.find((m) => m.model === model.value)),
        priceBrief,
        prompts: [
          { label: "解释 API", note: "用例子解释 API 如何连接两个应用", text: "请用一个具体例子解释什么是 API，以及它如何连接两个应用。" },
          { label: "规划接入", note: "列出接入 AI 对话的步骤", text: "我准备给应用接入 AI 对话功能，请帮我列出从原型到上线最关键的五个步骤。" },
          { label: "检查代码", note: "粘贴代码，查看问题和修改建议", text: "请检查以下代码，指出潜在错误并给出修改建议。\n\n" },
        ] }, s);
    },
    template: `
<Load :loading="loading" :error="error" :on-retry="reload">
<div class="studio">
  <header class="studio-top">
    <h1>在线体验</h1>
    <n-button quaternary size="small" @click="history.historyOpen=true">
      <template #icon><Ic name="chat" :size="16"/></template>历史对话
    </n-button>
    <n-button quaternary size="small" @click="go('#/usage')"><template #icon><Ic name="clock" :size="16"/></template>调用日志</n-button>
    <n-button secondary size="small" :disabled="busy || !(turns.length || draft || history.activeId)" @click="clear">
      <template #icon><Ic name="compose" :size="16"/></template>新对话</n-button>
  </header>
  <section ref="conversation" class="studio-transcript" aria-label="对话内容" @scroll="checkScroll">
    <div v-if="!turns.length" class="studio-welcome">
      <h2 v-if="selected"><PIcon :model="model" :size="28"/>{{selected.title || model}}</h2>
      <h2 v-else>选择对话模型</h2>
      <p v-if="models.length">输入消息，或选择一条示例</p>
      <p v-else>在下方选择计费方式和对话模型</p>
      <div class="studio-prompts">
        <button type="button" v-for="(p,i) in prompts" :key="p.label" :disabled="!models.length" @click="fill(p.text)" :title="p.note">
          <Ic :name="['bolt','layers','terminal'][i]" :size="16"/>{{p.label}}
        </button>
      </div>
    </div>
    <div v-else class="studio-turns">
      <article v-for="(t,i) in turns" :key="i" :class="['studio-turn',t.role,{'is-edited':editing===i}]">
        <h3 v-if="t.role==='assistant'"><PIcon :model="t.model" :size="22"/>{{t.model}}</h3>
        <details v-if="t.reasoning" class="studio-reason"><summary>思考过程</summary><div>{{t.reasoning}}</div></details>
        <div v-if="t.text || !t.err" class="studio-text">{{t.text}}<span v-if="busy && i===turns.length-1" class="studio-cursor">{{t.text?'▍':'正在生成…'}}</span></div>
        <n-alert v-if="t.err" :type="t.err==='已停止'?'info':'error'" :bordered="false" :show-icon="false">{{t.err}}</n-alert>
        <div v-if="t.role==='assistant' && t.ms!=null" class="studio-timing">
          首字 {{ t.frt == null ? '—' : t.frt + ' ms' }} · 用时 {{ (t.ms/1000).toFixed(1) }} s
          <template v-if="t.usage"> · 输入 {{ kf(t.usage.prompt_tokens) }} / 输出 {{ kf(t.usage.completion_tokens) }} Token</template>
        </div>
        <div class="studio-turn-tools" v-if="!busy || i!==turns.length-1">
          <button v-if="t.text" type="button" @click="copy(t.text,'已复制')" :aria-label="t.role==='user'?'复制问题':'复制回复'" title="复制"><Ic name="copy" :size="15"/></button>
          <button v-if="t.role==='user'" type="button" @click="edit(i)" :disabled="busy" title="编辑问题" aria-label="编辑问题"><Ic name="pencil" :size="15"/></button>
          <button v-else-if="i===turns.length-1" type="button" :disabled="busy" @click="edit(i-1)" title="重新生成前确认问题"><Ic name="refresh" :size="15"/>重新生成</button>
          <button v-if="t.rid" type="button" :title="t.rid" @click="copy(t.rid,'已复制请求 ID')">复制请求 ID</button>
          <template v-if="turnBills[i]">
            <button v-if="mobileView" type="button" class="studio-bill-trigger"
              title="查看本轮 Token 与费用账单" aria-label="查看本轮 Token 与费用账单"
              @click="openBillSheet(t)">
              <Ic name="coins" :size="14"/><span>{{ turnBills[i].shortCost }}</span>
            </button>
            <n-popover v-else trigger="click" placement="top" :show-arrow="false"
              style="padding:0; border-radius:12px; max-width:calc(100vw - 24px)" @update:show="v => v && fetchTurnBill(t, false)">
              <template #trigger>
                <button type="button" class="studio-bill-trigger" title="查看本轮 Token 与费用账单" aria-label="查看本轮 Token 与费用账单">
                  <Ic name="coins" :size="14"/><span>{{ turnBills[i].shortCost }}</span>
                </button>
              </template>
              <TurnBillCard :turn="t" :bill="turnBills[i]" @copy="copy"/>
            </n-popover>
          </template>
          <a v-if="t.rid && t.ms!=null && t.teamId && $site.features.teams!==false" class="console-text-link" :href="'#/orgs?team='+t.teamId">查看团队用量</a>
          <a v-else-if="t.rid && t.ms!=null" class="console-text-link" :href="usageLink(t.rid)">{{t.err?'查看调用日志':'核对用量和费用'}}</a>
        </div>
      </article>
    </div>
  </section>
  <div class="studio-dock">
    <div v-if="editing!=null" class="studio-notice">发送后将从这条问题重新对话，按新请求计费。<button type="button" @click="fill('')">取消编辑</button></div>
    <div v-if="!canSend" class="studio-notice">
      <span v-if="switching">正在读取团队可用模型…</span>
      <span v-else-if="modelProblem">{{modelProblem}}</span>
      <span v-else-if="missingKey">所选密钥已失效或额度用尽，请重新选择。</span>
      <span v-else-if="requested && !model">「{{requested}}」当前不可用。
        <n-button v-if="suggestion" size="small" text type="primary" @click="model=suggestion">选择替代型号 {{suggestion}}</n-button></span>
      <span v-else-if="planId && !selectedPlan">绑定的订阅未生效，请更换计费方式。</span>
      <span v-else-if="model">当前密钥或套餐未授权该模型，请更换密钥或模型。</span>
      <span v-else>没有可用的对话模型。</span>
      <a v-if="$site.features.plaza!==false" class="console-text-link" href="#/plaza">模型广场</a>
    </div>
    <div class="studio-compose">
      <n-input ref="composer" type="textarea" :bordered="false" :autosize="{minRows:2,maxRows:6}" v-model:value="draft"
        :disabled="!models.length" :input-props="{'aria-label':'对话消息'}" placeholder="输入消息，Ctrl / ⌘ + Enter 发送"
        @keydown.ctrl.enter.prevent="send" @keydown.meta.enter.prevent="send"/>
      <div class="studio-tools">
        <n-select class="studio-model" aria-label="选择模型" v-model:value="model" :options="opts" filterable
          :disabled="busy" placeholder="选择模型" :render-label="renderOpt" :consistent-menu-width="false"/>
        <n-select class="studio-payer" aria-label="选择计费方式" v-model:value="key" :options="keyOpts" filterable :disabled="busy"
          :fallback-option="false" placeholder="重新选择密钥" :consistent-menu-width="false"/>
        <button type="button" class="studio-tune" :class="{'is-set':temperature!=null || maxTokens!=null}" title="生成参数" aria-label="生成参数" @click="tuning=true">
          <Ic name="sliders" :size="18"/></button>
        <n-button v-if="busy" class="studio-send" circle type="primary" aria-label="停止" title="停止" @click="stop"><Ic name="halt" :size="19"/></n-button>
        <n-button v-else class="studio-send" circle type="primary" :disabled="!draft.trim() || !canSend" aria-label="发送" title="发送" @click="send"><Ic name="arrowUp" :size="21"/></n-button>
      </div>
    </div>
    <div class="studio-caption">
      <span v-if="teamKey && !switching && !modelProblem">{{teamKey.team}} · {{planId?'成员席位 #'+planId+' · 超额停止':'负责人余额 · '+policy}}</span>
      <span v-else-if="!teamKey && selectedPlan">订阅 #{{planId}} · 版本 #{{selectedPlan.version_id}} · {{selectedPlan.overage?'超额整次按量扣余额':'超额停止'}}</span>
      <span v-else-if="!teamKey && selected?.price_source && !planId && !missingKey">{{policy}} · {{priceBrief(selected)}} · ×{{multiplier}}</span>
      <span v-if="turns.length">多轮对话包含历史消息</span>
    </div>
  </div>
  <ChatHistory :history="history" :busy="busy"/>
  <n-modal :show="!!billSheetTurn" preset="card" title="本轮 Token 账单" style="width:min(420px,94vw)"
    @update:show="v => { if (!v) billSheetTurn = null; }">
    <TurnBillCard :turn="billSheetTurn" :bill="sheetBill" :sheet="true" @copy="copy" @close="billSheetTurn = null"/>
  </n-modal>
  <n-drawer v-model:show="tuning" placement="right" width="min(380px,100vw)">
    <n-drawer-content title="生成参数" closable>
      <n-form label-placement="top" :disabled="busy">
        <n-form-item label="温度（0–2）"><n-input-number v-model:value="temperature" :min="0" :max="2" :step="0.1" clearable placeholder="模型默认"/></n-form-item>
        <n-form-item label="最大输出 Token"><n-input-number v-model:value="maxTokens" :min="1" :precision="0" clearable placeholder="模型默认"/></n-form-item>
        <p class="config-note">留空时，网关按渠道上限或站点默认预估量预占额度。额度较少时可填写较小的上限。</p>
      </n-form>
      <n-button secondary :disabled="busy" @click="temperature=maxTokens=null">恢复默认</n-button>
      <n-divider/>
      <div class="project-links">
        <a class="console-text-link" :href="keysLink">管理密钥</a><a v-if="$site.features.purchases!==false" class="console-text-link" href="#/subscriptions">选择订阅套餐</a>
        <a v-if="model && $site.features.home!==false && $site.features.public_models!==false" class="console-text-link" :href="guideLink(model)">接入代码</a>
      </div>
    </n-drawer-content>
  </n-drawer>
</div>
</Load>`,
  };

  const Media = {
    components:{Load,Ic},
    setup() {
      const params=routeParams(), namesByKind={image:"生图",video:"视频",speech:"语音"};
      const kind=ref(Object.hasOwn(namesByKind,params.get("kind")) ? params.get("kind") : "image");
      const catalog=ref([]), subs=ref([]), payment=ref("session"), model=ref(params.get("model"));
      const busy=ref(false), result=ref(null), problem=ref(""), spec=ref(null), voice=ref("alloy"), n=ref(1);
      const prompt=ref(""), ratio=ref("1:1"), resolution=ref("1K"), custom=ref(""), format=ref("png");
      const picker=ref(false), lookup=ref(""), candidate=ref("session");
      const images = P.UI.useImageReferences(kind, busy);
      const examples=[
        "窗边的一株橄榄树，白色陶盆，午后斜阳在米色墙面留下清晰叶影，胶片摄影。",
        "一只穿蓝色雨衣的小狐狸撑着透明伞，雨后街巷倒映橘色灯光，水彩童书插画。",
        "深海中的玻璃观景舱，远处鲸群掠过，冷蓝色光束穿透海面，电影宽镜头。"
      ];
      const all=computed(()=>catalog.value.filter(r=>r.kind===kind.value));
      const groups=computed(()=>[{key:"session",label:all.value[0]?.group||"当前分组",rows:all.value},
        ...subs.value.map(s=>({key:s.id,label:s.name+" #"+s.id,
          rows:all.value.filter(r=>s.spec.models.includes(r.model))})).filter(g=>g.rows.length)]);
      const chosen=computed(()=>groups.value.find(g=>g.key===payment.value)||groups.value[0]);
      const selected=computed(()=>chosen.value.rows.find(r=>r.model===model.value));
      const plan=computed(()=>subs.value.find(s=>s.id===payment.value));
      const targets=computed(()=>(groups.value.find(g=>g.key===candidate.value)?.rows||[])
        .filter(r=>(r.model+" "+(r.title||"")).toLowerCase().includes(lookup.value.trim().toLowerCase())));
      const mediaData=useFetch(async()=>{
        const [media,subscriptions]=await Promise.all([api("GET","/media/models"),api("GET","/subscriptions")]);
        catalog.value=media.items;
        subs.value=subscriptions.items.filter(s=>s.state==="active");
        if (!model.value) model.value=chosen.value.rows[0]?.model||null;
      });
      watch(kind,()=>{ payment.value="session"; model.value=all.value[0]?.model||null;
        result.value=null; prompt.value=""; problem.value=""; spec.value=null; n.value=1; });
      watch([model,payment],()=>{ n.value=1; spec.value=null; problem.value=""; });
      const openPicker=show=>{picker.value=show; if(show){lookup.value="";candidate.value=payment.value;}};
      const choose=r=>{payment.value=candidate.value;model.value=r.model;picker.value=false;};
      const formats=computed(()=>selected.value?.formats||[]);
      const countLimit=computed(()=>selected.value?.max_n||1);
      const dimension=computed(()=>{
        if(ratio.value==="自定义") return custom.value.trim();
        if(ratio.value==="自动") return "";
        const edge=parseInt(resolution.value,10)*1024;
        const [w,h]=ratio.value.split(":").map(Number), factor=edge/Math.min(w,h);
        return (w*factor)+"x"+(h*factor);
      });
      const price=computed(()=>{
        const r=plan.value ? plan.value.spec.rates[model.value] : selected.value;
        if(!r) return "";
        if(r.billing_mode==="free") return "免费";
        if(r.billing_mode==="per_request"){
          const edge=Math.min(...(dimension.value||"1024x1024").split("x").map(Number));
          const tier=edge<=1024?"1K":edge<=2048?"2K":"4K";
          const amount=(kind.value==="image"?r.price_rules?.image?.[tier]:null)??r.per_request_price;
          return "$"+amount+" / 份 × "+n.value+" 份"+(r.price_rules?.windows?.length?" · 另计时段倍率":"");
        }
        if(r.price_rules?.image_tokens)return priceBrief(r);
        return "每百万 Token 输入 $"+r.input_price+" · 输出 $"+r.output_price;
      });
      const asset=(row,k,output)=>{
        if(!row.b64_json) return /^(https?:\/\/|\/media\/)/i.test(row.url||"")?row.url:"";
        const data=row.b64_json;
        if(k==="speech"&&!/^audio\/[a-z0-9.+-]+$/i.test(row.mime)) return "";
        const type=data.startsWith("/9j/")?"jpeg":data.startsWith("UklGR")?"webp":data.startsWith("iVBOR")?"png":output||"png";
        const mime=k==="image"?"image/"+type:k==="video"?"video/mp4":row.mime;
        return "data:"+mime+";base64,"+data;
      };
      const invalidSize=computed(()=>kind.value==="image" && ratio.value==="自定义" && !/^[1-9][0-9]{1,4}x[1-9][0-9]{1,4}$/.test(dimension.value));
      const send=async()=>{
        if(busy.value||images.loading||!selected.value||!prompt.value.trim()||invalidSize.value) return;
        const k=kind.value;
        const body={kind:k,model:model.value,prompt:prompt.value.trim(),n:n.value};
        if(plan.value) body.subscription_id=plan.value.id;
        if(k==="video"&&spec.value) body.video_spec=spec.value;
        if(k==="speech") body.voice=voice.value.trim();
        if(k==="image"&&dimension.value) body.size=dimension.value;
        if(k==="image"&&formats.value.includes(format.value)) body.output_format=format.value;
        if(images.isEdit) body.images=images.payload();
        busy.value=true;problem.value="";
        try {
          const r=await api("POST","/playground/media",body);
          result.value={model:body.model,kind:k,id:r.request_id,files:r.data.map(item=>asset(item,k,body.output_format))};
          window.dispatchEvent(new Event("bitapi:balance-changed"));
        }catch(e){problem.value=e.message;}finally{busy.value=false;}
      };
      return {kind, namesByKind, groups, chosen, payment, candidate, targets, selectGroup:k=>{candidate.value=k;lookup.value="";},
        picker,lookup,openPicker,choose,model,plan,selected,price,prompt,n,countLimit,voice,spec,examples,format,formats,
        images,
        ratio,resolution,dimension,invalidSize,custom,send,result,busy,problem,copy,...mediaData};
    },
    template:listStart + `<div class="ops-media">
      <section class="art-panel">
        <header><div><h1><Ic :name="kind==='image'?'image':'cube'" :size="18"/>{{namesByKind[kind]}}游乐场</h1>
          </div>
          <RubberSegment class="art-switch" label="生成类型" role="navigation"><button type="button" v-for="(label,k) in namesByKind" :key="k" :disabled="busy"
            :aria-pressed="k===kind" @click="kind=k">{{label}}</button></RubberSegment>
        </header>
        <div class="art-body">
          <div class="art-field"><b>模型</b>
            <n-popover :show="picker" trigger="click" placement="bottom-start" :show-arrow="false" :disabled="busy"
              style="padding:0; border-radius:16px" @update:show="openPicker">
              <template #trigger><button class="art-model" type="button" :disabled="busy" aria-label="选择模型与分组">
                <Ic name="cube" :size="15"/><span>{{model || '选择模型'}}</span><small>{{chosen.label}}</small><Ic name="chevronDown" :size="14"/>
              </button></template>
              <div class="art-picker">
                <aside><b>模型分组</b>
                  <button type="button" v-for="g in groups" :key="g.key" :aria-pressed="candidate===g.key" @click="selectGroup(g.key)">
                    <span>{{g.label}}</span><Ic v-if="candidate===g.key" name="check" :size="14"/></button>
                </aside>
                <main>
                  <n-input v-model:value="lookup" clearable placeholder="搜索模型" size="small" :input-props="{'aria-label':'搜索生成模型'}"><template #prefix><Ic name="search" :size="16"/></template></n-input>
                  <div><button type="button" v-for="r in targets" :key="r.model" :aria-pressed="r.model===model&&candidate===payment" @click="choose(r)">
                    <span>{{r.model}}</span><Ic v-if="r.model===model&&candidate===payment" name="check" :size="14"/></button>
                  <p v-if="!targets.length">暂无匹配的模型</p></div>
                </main>
              </div>
            </n-popover>
          </div>
          <p v-if="!selected" class="art-help">{{chosen.rows.length?'请选择可用模型':'当前分组暂无可用模型，配置渠道和价格后即可生成'}}</p>
          <template v-if="kind==='image'">
            <div class="art-field"><b>尺寸比例</b>
              <RubberSegment class="art-segments" label="尺寸比例"><button type="button" v-for="s in ['自动','1:1','2:3','3:2','自定义']" :key="s" :aria-pressed="s===ratio" :disabled="busy" @click="ratio=s">{{s}}</button></RubberSegment>
            </div>
            <div class="art-field"><div class="art-line"><b>分辨率</b><span>{{dimension.replace('x',' × ')||'由模型决定'}}</span></div>
              <n-input v-if="ratio==='自定义'" v-model:value="custom" :disabled="busy" placeholder="例如 1024x1024"/>
              <RubberSegment v-else class="art-segments" label="分辨率">
                <button type="button" v-for="s in ['自动','1K','2K','4K']" :key="s" :disabled="busy"
                  :aria-pressed="(ratio==='自动'?'自动':resolution)===s"
                  @click="s==='自动' ? (ratio='自动') : (resolution=s,ratio=ratio==='自动'?'1:1':ratio)">{{s}}</button></RubberSegment>
              <p v-if="invalidSize" role="alert" class="art-help">按宽 x 高填写像素尺寸，例如 1024x1024</p>

            </div>
          </template>
          <div v-if="kind==='image'||countLimit>1" class="art-field"><b>{{kind==='image'?'图片数量':'生成数量'}}</b>
            <RubberSegment v-if="countLimit<=4" class="art-segments" label="生成数量"><button type="button" v-for="i in countLimit" :key="i" :aria-pressed="i===n" :disabled="busy" @click="n=i">{{i}}</button></RubberSegment>
            <n-input-number v-else v-model:value="n" :min="1" :max="countLimit" :precision="0" :disabled="busy"/>
          </div>
          <div v-if="kind==='image'" class="art-field"><b>格式</b>
            <RubberSegment v-if="formats.length||!selected" class="art-segments" label="图片格式"><button type="button" v-for="s in ['png','jpeg','webp']" :key="s" :disabled="busy" :aria-pressed="s===format" @click="format=s">{{s.toUpperCase()}}</button></RubberSegment>
            <span v-else class="art-help">由渠道决定</span>
          </div>
          <div class="art-field" v-if="kind==='video'"><b>分辨率与时长</b>
            <n-select v-model:value="spec" :disabled="busy || !selected?.video_specs?.length" clearable placeholder="使用上游默认规格"
              :options="(selected?.video_specs||[]).map(value=>({value,label:value.replace('@',' · ')+' 秒'}))"/></div>
          <div class="art-field" v-if="kind==='speech'"><b>音色 ID</b><n-input v-model:value="voice" :disabled="busy" placeholder="alloy"/></div>
          <ImageReferences v-if="kind==='image'" :images="images"/>
          <div class="art-field">
            <div class="art-line"><b>{{kind==='speech'?'合成文本':'提示词'}}</b>
              <div v-if="kind==='image'"><button type="button" v-for="(text,i) in examples" :key="i" :disabled="busy" @click="prompt=text">示例 {{i+1}}</button></div></div>
            <n-input type="textarea" v-model:value="prompt" :disabled="busy" :autosize="{minRows:5,maxRows:12}"
              :maxlength="12000" show-count @paste="images.onPaste"
              :placeholder="kind === 'speech' ? '输入需要朗读的内容' : images.isEdit ? '描述希望基于参考图片进行的修改、风格或内容' : '描述主体、环境和风格'"/>
          </div>
          <div v-if="selected" class="art-help">{{plan?'订阅 #'+plan.id:'当前账号'}} · {{price}}
            <span v-if="plan"> · {{plan.overage?'超额整次按量扣余额':'超额停止'}}</span>
            <span v-else-if="selected.billing_mode!=='free'"> · {{ selected.policy==='quota'?'套餐额度':selected.policy==='free'?'当前分组不扣费':'分组倍率 ×'+selected.multiplier }}</span>
          </div>
          <n-alert v-if="problem" type="error">{{ problem }}</n-alert>
          <n-button block type="primary" :loading="busy" @click="send" :disabled="images.loading || !selected || !prompt.trim() || !n || invalidSize || (kind==='speech' && !voice.trim())">
            {{busy?'正在生成':images.loading?'读取参考图…':images.isEdit?'编辑图片':'生成'+(kind==='image'?'图片':namesByKind[kind])}}</n-button>
        </div>
      </section>
      <section class="art-panel">
        <header><div><h2>已生成{{kind==='image'?'图片':namesByKind[kind]}}</h2><p>生成结果仅保留在当前页面</p></div>
          <a class="console-text-link" :href="result?.id ? '#/usage?request_id='+result.id : '#/usage'">调用记录</a></header>
        <div class="art-body">
          <div v-if="busy || !result" class="art-empty" role="status"><n-spin v-if="busy"/>{{busy?'正在生成，请勿重复提交':kind==='image'?'暂无图片':'暂无结果'}}</div>
          <template v-else>
            <b>{{ result.model }}</b><button v-if="result.id" class="ops-code" @click="copy(result.id,'已复制请求编号')">{{ result.id }}</button>
            <div v-for="(url,i) in result.files" :key="i">
              <p v-if="!url">格式不支持预览，请核对调用记录。</p>
              <template v-else>
                <n-image v-if="result.kind==='image'" :src="url" :img-props="{referrerpolicy:'no-referrer'}" :alt="'生成图片 '+(i+1)"/>
                <video v-else-if="result.kind==='video'" :src="url" playsinline controls/>
                <audio v-else :src="url" controls/>
                <div class="art-result-actions">
                  <a :href="url" :download="'output-'+(i+1)" target="_blank" rel="noopener noreferrer" class="console-text-link">保存结果 ↗</a>
                  <button v-if="result.kind==='image'" type="button" class="art-use-ref" :disabled="images.locked || images.refs.length>=images.MAX_REFS" @click="images.useAsRef(url)">作为参考图</button>
                </div>
              </template>
            </div>
          </template>
        </div>
      </section>
    </div></Load>`
  };

  window.BitPortalPages = { Load, useFetch, Media, usdDetail,
    Dashboard: Dashboard, Keys: Keys, Usage: Usage, Redeem, Activity, Funds, settlementLink,
    Invite: Invite, Share: Share, Leaderboard: Leaderboard,
    Profile: Profile, Plaza: Plaza, ChannelStatus,
    Playground: Playground };
})();

/* 商品和订单沿用门户会话，付款前始终以服务端冻结的报价为准。 */
(function () {
  "use strict";
  const {ref, computed, watch} = Vue;
  const {api, msg, absTime, Load, useFetch, usePageSession, loadKeys, keyRecords, restoreRowIds, restoreRecordIds} = window.BitPortal;
  const money = value => value == null ? "—" : new Intl.NumberFormat("en-US",{
    style:"currency",currency:"USD",maximumFractionDigits:10}).format(value);
  const status = {pending:"待支付",completed:"已完成",cancelled:"已取消",failed:"失败",expired:"已过期",
    recharging:"已收款 · 处理中",paid:"已收款 · 待履约",active:"生效中",scheduled:"待生效",
    released:"已释放",settled:"已结算",held:"预占中"};
  const sources = {purchase:"开通",upgrade:"升级",gift:"赠送",renew:"余额续费",recharge:"充值",team_seat:"团队席位"};
  const names = {five_hour:"滚动 5 小时",seven_day:"每 7 天",monthly:"每月"};
  const channels = {...window.BitPortalExtension?.paymentLabels,epay:"易支付",alipay:"支付宝",wechat:"微信支付",mock:"模拟支付",balance:"账户余额"};
  const triggerName = {registration:"有效注册",first_call:"首次成功调用"};
  const refreshBalance = () => window.dispatchEvent(new CustomEvent("bitapi:balance-changed"));
  const Checkout = {
    emits:["changed"],
    setup(_, {emit,expose}) {
      const quote = ref(null), order = ref(null), busy = ref(false), problem = ref("");
      let timer = null, polling = null;
      const stop = () => {
        clearInterval(timer); timer = null;
        polling?.abort(); polling = null;
      };
      const {currentSession} = usePageSession(stop);
      watch(() => quote.value?.seat_user_id && window.BitSite.features.teams===false, disabled => {
        if (disabled) quote.value = null;
      });
      const close = () => {
        if (busy.value) return;
        stop(); quote.value = order.value = null; problem.value = "";
      };
      function receive(r) {
        if (!currentSession()) return;
        stop(); order.value = r; quote.value = null;
        emit("changed",r);
        if (r.status === "completed") refreshBalance();
        if (!["pending","paid","recharging"].includes(r.status)) return;
        // 同一订单手动查询后也要作废上轮响应，避免已完成的订单退回待履约。
        polling = new AbortController();
        const {signal} = polling;
        let left = 120, pending = false;
        timer = setInterval(async () => {
          if (signal.aborted || !currentSession()) return;
          if (--left < 0) return stop();
          if (pending || busy.value) return;
          pending = true;
          try {
            const data = await api("GET","/orders/"+encodeURIComponent(r.out_trade_no),undefined,{signal,timeout:20000});
            if (!signal.aborted && !busy.value && data.order.status !== order.value.status)
              receive({...order.value,status:data.order.status});
          } catch { /* 查询按钮可随时重试 */ }
          finally { pending = false; }
        },2500);
      }
      const run = async fn => {
        if (busy.value) return;
        busy.value = true; problem.value = "";
        try { await fn(); }
        catch(e) {
          if (order.value || quote.value) problem.value = e.message;
          else msg.error(e.message);
        } finally {busy.value = false;}
      };
      const open = body => run(async()=>{quote.value = await api("POST","/checkout/quotes",body);});
      const confirm = () => run(async()=>receive(await api("POST","/checkout/quotes/"+quote.value.quote_id+"/confirm",{})));
      const act = (r,action) => run(async()=>{
        const next = await api("POST","/checkout/orders/"+r.id+"/"+action,{});
        receive(next.status==="pending" && (r.pay_url||r.qr_code) ? {...next,pay_url:r.pay_url,qr_code:r.qr_code} : next);
      });
      // 第三方扩展仍通过原有下单契约获取支付地址。
      const external=body=>run(async()=>{
        const data=await api("POST","/orders",body);
        receive({...data.order,kind:"recharge",pay_url:data.payment?.pay_url});
        if(!data.payment?.pay_url) problem.value="渠道未返回支付地址";
      });
      expose({open,act,external});
      return {quote,order,busy,problem,close,confirm,act,channels,sources,money,absTime,status};
    },
    template:`<n-modal :show="!!quote || !!order" preset="card" style="width:min(480px,94vw)"
      :title="quote?'确认报价':'订单 · '+status[order?.status]" :mask-closable="false" @close="close">
      <div class="ops-stack" v-if="quote">
        <div class="ops-inset"><b>{{quote.name}} {{quote.version_id?'· 版本 #'+quote.version_id:''}}</b>
          <p>个人账户 #{{quote.user_id}} · {{sources[quote.kind]}} · {{money(quote.amount)}}</p>
          <p>报价有效至 {{absTime(quote.expires_at)}}</p></div>
        <p v-if="quote.seat_user_id">为团队成员 #{{quote.seat_user_id}} 购买席位，费用从你的个人余额扣除。套餐归该成员所有，离开团队后仍可使用。</p>
        <n-alert v-else-if="quote.kind==='upgrade'" type="warning">按新套餐全价支付。开通后立即替换订阅 #{{quote.subscription_id}}，原期限和剩余额度不折抵。保留密钥绑定，需重新授权续费和超额扣费。</n-alert>
        <p v-else-if="quote.kind==='purchase'">开通后请绑定指定密钥{{ $site.features.playground===false ? "" : "，或在在线体验中选择套餐" }}。自动续费和超额扣费默认关闭。</p>
        <div class="ops-line"><span>{{channels[quote.provider]}} · 应付</span><strong>{{quote.pay}} {{quote.unit}}</strong></div>
        <n-button type="primary" block @click="confirm" :loading="busy">{{quote.provider==='balance'?'确认扣除余额':'确认并创建订单'}}</n-button>
      </div>
      <div class="ops-stack" v-if="order">
        <div class="ops-inset"><b>{{order.name||'充值余额'}} · {{money(order.amount)}}</b>
          <p>{{channels[order.provider]||order.provider}} · {{order.out_trade_no}}</p>
          <p v-if="order.status==='pending'">{{absTime(order.expires_at)}} 前支付，请勿重复付款。</p></div>
        <template v-if="order.status==='pending'">
          <div v-if="order.qr_code" style="display:grid;justify-items:center;gap:10px">
            <n-qr-code :value="order.qr_code" :size="204"/>
            <b>请使用{{channels[order.provider]}}扫码支付 ¥{{Number(order.pay_amount_cny).toFixed(2)}}</b>
          </div>
          <n-button v-else-if="order.pay_url" type="primary" tag="a" target="_blank" rel="noopener noreferrer" :href="order.pay_url">打开支付页</n-button>
          <n-button v-else-if="order.resumable" @click="act(order,'resume')" :loading="busy">继续支付</n-button>
          <n-button @click="act(order,'query')" :loading="busy">我已付款，查询结果</n-button>
        </template>
        <p v-if="['paid','recharging'].includes(order.status)">已收到款项，正在处理，请勿重复付款。</p>
        <p v-if="order.seat_user_id">成员 #{{order.seat_user_id}} 的团队席位已生效。</p>
        <p v-else-if="order.status==='completed'">{{order.kind==='recharge'?'充值已到账':'订阅已生效，查看订阅即可绑定密钥。'}}</p>
        <n-button v-if="order.seat_user_id && $site.features.teams!==false" tag="a" href="#/orgs" @click="close">查看团队</n-button>
        <n-button v-else-if="order.kind!=='recharge' && order.status==='completed'" tag="a" href="#/subscriptions?history=1" @click="close">查看订阅</n-button>
        <n-button v-else @click="close">关闭</n-button>
      </div>
      <n-alert v-if="problem" style="margin-top:12px" type="error">{{problem}}</n-alert>
    </n-modal>`
  };

  const Recharge = {
    props:["available"],
    components:{Load,Checkout,Ic:window.BitPortal.Ic},
    setup() {
      const providers = ref([]), provider = ref(null), minTopup = ref(1);
      const amount = ref(10), busy = ref(false), cashier = ref(null);
      const state = useFetch(() => api("GET", "/payment/providers"), payment => {
        providers.value = payment.recharge || [];
        minTopup.value = payment.min_topup || 1;
        if (amount.value < minTopup.value) amount.value = minTopup.value;
        if (!providers.value.some(p => p.value === provider.value))
          provider.value = providers.value[0]?.value || null;
      });
      const channel = computed(() => providers.value.find(p => p.value === provider.value));
      const presets = computed(() => [...new Set([minTopup.value, 5, 10, 20, 50, 100, 200, 500])]
        .filter(v => v >= minTopup.value).sort((a,b) => a-b).slice(0,6));
      const valid = computed(() => Number.isFinite(amount.value) && amount.value >= minTopup.value);
      async function pay() {
        if (busy.value || !channel.value || !valid.value || !cashier.value) return;
        busy.value = true;
        try {
          const input = {amount:amount.value, provider:provider.value};
          if (channel.value.legacy) await cashier.value.external(input);
          else await cashier.value.open({kind:"recharge",...input});
        } finally { busy.value = false; }
      }
      return {...state,providers,provider,channel,minTopup,amount,presets,valid,busy,cashier,pay,money};
    },
    template:`
<Checkout ref="cashier" @changed="reload"/>
<section class="console-panel credit-page">
  <header><div><span>可用余额</span><strong>{{money(available)}}</strong></div>
    <a v-if="$site.features.orders!==false" class="console-text-link" href="#/orders"><Ic name="list" :size="16"/>充值账单</a>
  </header>
  <Load :loading="loading" :error="error" :on-retry="reload">
    <form v-if="providers.length" class="credit-form" @submit.prevent="pay">
      <div>
        <h3>充值金额 <small>最低 {{money(minTopup)}}</small></h3>
        <RubberSegment class="credit-choice" label="快捷金额">
          <button v-for="v in presets" :key="v" type="button" :aria-pressed="amount===v" @click="amount=v">\${{v}}</button>
        </RubberSegment>
        <n-input-number v-model:value="amount" :min="minTopup" :precision="2" :show-button="false"
          :input-props="{'aria-label':'充值金额（美元）'}" placeholder="输入自定义金额"><template #prefix>$</template></n-input-number>
      </div>
      <div>
        <h3>支付方式</h3>
        <RubberSegment class="credit-choice methods" label="支付方式" v-model:value="provider" :options="providers"/>
      </div>
      <footer>
        <span v-if="$site.features.orders!==false">支付完成后可在充值账单查看到账状态。</span>
        <n-button attr-type="submit" type="primary" :loading="busy" :disabled="!valid || !channel">
          {{valid ? '去支付 ' + money(amount) : '最低充值 ' + money(minTopup)}}
        </n-button>
      </footer>
    </form>
    <n-empty v-else class="credit-closed" description="暂无可用的在线支付方式">
      <template #extra><a v-if="$site.features.redeem!==false" class="console-text-link" href="#/redeem">使用兑换码</a></template>
    </n-empty>
  </Load>
</section>`,
  };
  const Orders = {
    components:{Load,Checkout,Ic:window.BitPortal.Ic},
    setup() {
      const {copy,reasonOf,qs}=window.BitPortal;
      const params=new URLSearchParams(location.hash.split("?")[1]);
      const query=ref((params.get("query")||"").trim()), input=ref(query.value);
      const views={recharge:"recharges",gifts:"gifts",all:"orders"};
      const tab=ref(Object.hasOwn(views,params.get("tab")) ? params.get("tab") : query.value ? "all" : "recharge");
      const gifts=computed(()=>tab.value==="gifts");
      const numberLabel=computed(()=>gifts.value?"流水编号":"订单编号");
      const cashier=ref(null), detail=ref(null), searching=ref(!!query.value);
      const page=ref(1), result=ref(null), size=20;
      const offset=computed(()=>(page.value-1)*size);
      const state=useFetch(()=>api("GET","/wallet"+qs({view:views[tab.value],offset:offset.value,query:query.value})),data=>{
        if (offset.value && offset.value>=data.total) {
          visit(tab.value,query.value,Math.max(1,Math.ceil(data.total/size)));
          return;
        }
        restoreRowIds(data.items,["id","ledger_id","grant_id","version_id","seat_user_id"]);
        result.value=data;
      });
      function visit(next,term="",number=1) {
        detail.value=null;
        if (next!==tab.value || !term) searching.value=false;
        tab.value=next;
        input.value=query.value=term;
        page.value=number;
        result.value=null;
        history.replaceState(null,"","#/orders"+qs({tab:next,query:term},{keepAll:true}));
        return state.reload();
      }
      function search() {
        const term=input.value.trim();
        return visit(tab.value,gifts.value?term.replace(/^#(?=\d+$)/,""):term);
      }
      const receipt=r=>{
        if (r.status==="completed") return r.version_id?"已开通":r.ledger_id?"已到账":"待核对";
        if (["paid","recharging"].includes(r.status)) return r.version_id?"待开通":"待入账";
        return "—";
      };
      const paid=r=>["completed","paid","recharging"].includes(r.status);
      const payment=r=>{
        const unit=r.pay_amount_mao!=null?"毛":r.pay_amount_cny!=null?"CNY":["balance","mock"].includes(r.provider)?"USD":"";
        if (!unit) return "—";
        const amount=r.pay_amount??r.pay_amount_mao??r.pay_amount_cny??r.amount;
        return (r.pay_amount==null?"应付 ":"实付 ")+amount+" "+unit;
      };
      const shortNo=n=>n.length>16?n.slice(0,7)+"…"+n.slice(-6):n;
      const numberOf=r=>gifts.value?String(r.id):r.out_trade_no;
      return {...state,tab,query,input,searching,gifts,numberLabel,page,size,offset,result,cashier,detail,
        visit,search,receipt,paid,payment,shortNo,numberOf,copy,reasonOf,absTime,money,channels,status,sources};
    },
    template:`
<section class="console-panel customer-orders" :aria-label="$site.features.orders===false?'付款记录':'订单管理'">
  <Checkout v-if="$site.features.orders!==false" ref="cashier" @changed="reload"/>
  <div class="order-toolbar">
    <div v-if="$site.features.orders!==false" class="order-types">
      <span>账单类型</span>
      <RubberSegment label="账单类型">
        <button type="button" :aria-pressed="tab==='recharge'" @click="visit('recharge')">充值账单</button>
        <button type="button" :aria-pressed="gifts" @click="visit('gifts')">赠送账单</button>
        <button type="button" :aria-pressed="tab==='all'" @click="visit('all')">全部订单</button>
      </RubberSegment>
    </div>
    <div class="order-tools">
      <button type="button" :disabled="loading" @click="reload"><Ic name="refresh" :size="16"/>刷新账单</button>
      <a v-if="$site.features.orders!==false" href="#/support?kind=refund">退款管理</a>
      <a v-if="$site.features.orders!==false && $site.features.invoices!==false" href="#/invoice">发票管理</a>
    </div>
  </div>
  <form v-if="searching" class="order-search" @submit.prevent="search">
    <n-input v-model:value="input" :placeholder="'输入完整'+numberLabel" :input-props="{'aria-label':numberLabel}" clearable/>
    <n-button type="primary" attr-type="submit">查询</n-button>
    <n-button @click="visit(tab)">重置</n-button>
  </form>
  <Load :key="tab" :loading="loading" :error="error" :on-retry="reload">
    <template v-if="result">
      <table :aria-label="gifts?'赠送账单':tab==='all'?'全部订单':'充值账单'">
        <thead><tr>
          <th scope="col"><button type="button" class="order-find" :aria-label="(query?'清除':'按')+numberLabel+'查询'"
            :aria-expanded="searching" @click="query ? visit(tab) : searching=!searching">{{numberLabel}} <Ic name="search" :size="15"/></button></th>
          <th scope="col">创建时间</th><th scope="col">金额</th>
          <template v-if="gifts">
            <th scope="col">赠送来源</th><th scope="col">适用模型</th><th scope="col">入账</th><th scope="col">有效期至</th>
          </template>
          <template v-else>
            <th scope="col">支付方式</th><th scope="col">状态</th><th scope="col">入账</th><th scope="col">操作</th>
          </template>
        </tr></thead>
        <tbody><tr v-for="r in result.items" :key="r.id">
          <td :data-label="numberLabel">
            <button class="order-copy" type="button" :aria-label="'复制'+numberLabel+' '+numberOf(r)" :title="numberOf(r)"
              @click="copy(numberOf(r),numberLabel+'已复制')">{{shortNo(numberOf(r))}} <Ic name="copy" :size="14"/></button>
            <small v-if="r.version_id">{{r.name||sources[r.kind]||'订阅套餐'}}</small>
          </td>
          <td data-label="创建时间">{{absTime(r.created_at)}}</td>
          <td data-label="金额">{{money(r.amount)}}
            <small v-if="gifts&&r.remaining!=null">剩余 {{money(r.remaining)}}</small>
            <small v-else-if="!gifts&&(r.pay_amount_mao!=null||r.pay_amount_cny!=null)">{{payment(r)}}</small>
          </td>
          <template v-if="gifts">
            <td data-label="赠送来源">{{reasonOf(r.reason)[1]}}<small v-if="r.reason==='admin_gift'">管理员转入普通余额</small></td>
            <td data-label="适用模型">{{r.grant_id?(r.model||'全部模型'):'—'}}</td>
            <td data-label="入账"><span class="order-badge is-paid">已到账</span></td>
            <td data-label="有效期至">{{r.reason==='admin_gift'?'不限期':absTime(r.expires_at)}}</td>
          </template>
          <template v-else>
            <td data-label="支付方式">{{channels[r.provider]||r.provider||'—'}}</td>
            <td data-label="状态"><span class="order-badge" :class="{'is-paid':paid(r),'is-pending':r.status==='pending'}">{{paid(r)?'支付成功':status[r.status]||r.status}}</span></td>
            <td data-label="入账"><span v-if="paid(r)" class="order-badge"
              :class="r.status==='completed'&&(r.version_id||r.ledger_id)?'is-paid':'is-pending'">{{receipt(r)}}</span><template v-else>—</template></td>
            <td data-label="操作"><div class="order-actions">
              <template v-if="$site.features.orders!==false">
                <button v-if="r.status==='pending'&&r.resumable" type="button" @click="cashier.act(r,'resume')">继续支付</button>
                <button v-if="['pending','failed','expired','paid','recharging'].includes(r.status)" type="button" @click="cashier.act(r,'query')">查单</button>
              </template>
              <button type="button" @click="detail=r">详情</button>
            </div></td>
          </template>
        </tr></tbody>
      </table>
      <n-empty v-if="!result.total" :description="query?'没有匹配的账单':gifts?'暂无赠送账单':'暂无订单'"/>
      <footer>
        <span>显示 {{result.total?offset+1:0}} 至 {{offset+result.items.length}} 共 {{result.total}} 条结果　每页 {{size}} 条</span>
        <n-pagination :page="page" :item-count="result.total" :page-size="size" :page-slot="5" @update:page="n=>visit(tab,query,n)"/>
      </footer>
    </template>
  </Load>
  <n-modal :show="!!detail" preset="card" title="订单详情" style="width:min(520px,94vw)" @close="detail=null" @update:show="v=>{if(!v)detail=null}">
    <div v-if="detail" class="ops-stack">
      <div class="ops-inset">
        <strong>{{detail.name||sources[detail.kind]||'充值余额'}} · {{money(detail.amount)}}</strong>
        <p>{{detail.out_trade_no}}</p>
        <p>{{channels[detail.provider]||detail.provider}} · {{payment(detail)}} · {{status[detail.status]||detail.status}}</p>
        <p v-if="detail.seat_user_id">团队席位 · 使用人 #{{detail.seat_user_id}}</p>
        <p v-if="detail.status==='pending'&&detail.expires_at">支付截止 {{absTime(detail.expires_at)}}</p>
        <p v-if="detail.paid_at">收款时间 {{absTime(detail.paid_at)}}</p>
        <p v-if="detail.completed_at">完成时间 {{absTime(detail.completed_at)}}</p>
        <p v-if="detail.refundable!=null&&!detail.version_id">可退 {{money(detail.refundable)}} · 已退或扣回 {{money(detail.refunded)}}</p>
        <p v-if="detail.lock">{{({refund:'退款',invoice:'发票',chargeback:'拒付'})[detail.lock]}}占用中</p>
      </div>
      <div class="ops-line">
        <a class="console-text-link" v-if="detail.seat_user_id&&$site.features.teams!==false" href="#/orgs">查看团队</a>
        <a class="console-text-link" v-else-if="detail.version_id&&detail.status==='completed'" href="#/subscriptions?history=1">查看订阅</a>
        <a class="console-text-link" v-if="detail.lock==='invoice'" :href="'#/invoice?history=1&q='+encodeURIComponent(detail.out_trade_no)">查看发票记录</a>
        <a class="console-text-link" v-else-if="detail.refunded||detail.lock" :href="'#/support?q='+encodeURIComponent(detail.out_trade_no)">查看售后记录</a>
      </div>
      <div v-if="$site.features.orders!==false" class="ops-line">
        <a class="console-text-link" :href="'#/support?kind=ticket&create=1&order_no='+encodeURIComponent(detail.out_trade_no)">提交工单</a>
        <a class="console-text-link" v-if="detail.refundable>0" :href="'#/support?kind=refund&create=1&order_no='+encodeURIComponent(detail.out_trade_no)">申请退款</a>
        <a class="console-text-link" v-if="detail.billable>0&&$site.features.invoices!==false" :href="'#/invoice?create=1&order_no='+encodeURIComponent(detail.out_trade_no)">开票</a>
        <n-popconfirm v-if="detail.status==='pending'" v-bind="$dangerConfirm" @positive-click="cashier.act(detail,'cancel');detail=null">
          <template #trigger><n-button size="small">取消订单</n-button></template>
          确认尚未支付？取消后收到款项需人工核对。
        </n-popconfirm>
      </div>
    </div>
  </n-modal>
</section>`
  };

  const PlanInfo = {
    props:["spec"],
    setup(){return {money,absTime};},
    template:`<details class="sale-info"><summary>查看服务约定和模型费率</summary>
      <div class="ops-inset"><b>{{spec.service.name}} · 服务版本 #{{spec.service_id}}</b>
        <p>适用场景 · {{spec.service.scenario}}</p><p>服务承诺 · {{spec.service.commitment}}</p>
        <p>交付方式 · {{spec.service.delivery}}</p><p>不包含 · {{spec.service.exclusions}}</p>
        <p v-if="spec.service.effective_at">生效时间 · {{absTime(spec.service.effective_at)}}</p>
        <p v-for="(r,m) in spec.rates" :key="m">{{m}} ·
          <template v-if="r.price_rules?.image_tokens">每百万 Token 文字输入 {{money(r.input_price)}} · 图片输入 {{money(r.price_rules.image_tokens.input_price)}} · 图片输出 {{money(r.output_price)}} · 文字缓存读 {{money(r.cache_read_price)}} · 图片缓存读 {{money(r.price_rules.image_tokens.cache_read_price)}}</template>
          <template v-else-if="r.billing_mode==='token'">每百万 Token 输入 {{money(r.input_price)}} / 输出 {{money(r.output_price)}}
            <span v-if="r.cache_read_price!=null"> · 缓存读取 {{money(r.cache_read_price)}}</span>
            <span v-if="r.price_rules?.cache_write_1h_price!=null"> · 5 分钟缓存写 {{money(r.cache_write_price)}} · 1 小时缓存写 {{money(r.price_rules.cache_write_1h_price)}}</span>
            <span v-else-if="r.cache_write_price!=null"> · 缓存写入 {{money(r.cache_write_price)}}</span>
            <span v-if="r.long_threshold"> · 长上下文阈值 {{r.long_threshold}}，输入 {{money(r.long_input_price??r.input_price)}} / 输出 {{money(r.long_output_price??r.output_price)}} · 缓存读写 {{money(r.long_cache_read_price??r.cache_read_price)}} / {{money(r.long_cache_write_price??r.cache_write_price)}}</span>
          </template>{{r.billing_mode==='free'?'免费':r.billing_mode==='per_request'?money(r.per_request_price)+' / 份':''}}</p>
      </div></details>`
  };
  const PlanRecord = {
    props:["sub"],
    components:{PlanInfo},
    setup(){return {money,absTime,names,status,sources};},
    template:`<div>
      <div class="sale-windows">
        <div v-for="w in sub.windows" :key="w.key" class="ops-inset">
          <div class="sale-caption">{{names[w.key]}} · 上限 {{money(w.limit)}}</div>
          <b>{{money(w.remaining)}} 可用</b>
          <div class="sale-bar" role="meter" :aria-label="names[w.key]+'已用和预占'" :aria-valuemax="w.limit" :aria-valuenow="Math.min(w.limit,w.used+w.held)">
            <span :style="{width:Math.min(100,100*(w.used+w.held)/w.limit)+'%'}"></span></div>
          <p>已用 {{money(w.used)}} · 预占 {{money(w.held)}}</p>
          <p>{{w.resets_at && w.resets_at<=sub.ends_at ? absTime(w.resets_at)+(w.key==='five_hour'?' 起陆续释放':' 重置'):'当前周期至 '+absTime(sub.ends_at)}}</p>
        </div>
      </div>
      <plan-info :spec="sub.spec"/>
      <details class="sale-info"><summary>开通与续费记录 · {{sub.periods.length}} 期</summary>
        <div class="ops-row" v-for="p in sub.periods" :key="p.id">
          <div><b>{{sources[p.origin]}} · {{p.name}} #{{p.version_id}}</b><p>{{p.business_key}}</p></div>
          <div>{{absTime(p.starts_at)}} 至 {{absTime(p.replaced_at||p.ends_at)}} {{p.replaced_at?'已替换':''}}
            <p v-if="p.renewal_result">到期续费 · {{p.renewal_result==='completed'?'成功':p.renewal_result}}</p></div>
          <div>{{money(p.paid)}} <span v-if="p.ledger_id">· 流水 #{{p.ledger_id}}</span></div>
        </div></details>
      <details class="sale-info"><summary>调用与额度记录 · 最近 {{sub.records.length}} 笔</summary>
        <div class="ops-row" v-for="r in sub.records" :key="r.request_id">
          <div><b>{{r.model}} · {{r.source==='subscription'?'套餐额度':'超额按量'}}</b><p>{{r.request_id}} · {{absTime(r.created_at)}}</p></div>
          <div>{{r.state==='pending'?'待补结算':status[r.state]}} · 预估 {{money(r.estimate)}}
            <p>套餐消耗 {{money(r.source==='subscription'?r.charge:0)}} · 余额实扣 {{money(r.paid)}}</p>
            <p v-if="r.correction">另有争议更正 {{money(r.correction)}}</p></div>
        </div></details>
    </div>`
  };

  const Subscriptions = {
    components:{Load,Checkout,PlanRecord,PlanInfo},
    setup(){
      const d=ref({}),keys=ref([]),channel=ref(null),cashier=ref(null),keyId=ref(null),target=ref(0);
      const modal=ref(null), busy=ref(false);
      const seat=ref(0);
      watch(()=>window.BitSite.features.teams, on=>{if(on===false) seat.value=0;});
      const recipients=computed(()=>[{label:"为自己购买",value:0},...(window.BitSite.features.teams===false?[]:d.value.recipients||[]).map(m=>({
        label:m.team+" · "+m.name+"（用户 #"+m.user_id+"）",value:m.id
      }))]);
      const active=computed(()=>(d.value.items||[]).filter(s=>s.state==="active"));
      const key=computed(()=>keys.value.find(k=>k.id===keyId.value));
      const keyOpts=computed(()=>keys.value.map(k=>({value:k.id,label:(k.name||k.key_masked)+" · "+(k.subscription_id?"订阅 #"+k.subscription_id:"密钥分组计费")})));
      const canBind=computed(()=>key.value?.status==="active" && !key.value.expired && !key.value.group_revoked && !!key.value.route_group_id);
      const options=computed(()=>[{label:"解除绑定 · 恢复密钥分组计费",value:0},...active.value.map(s=>({label:s.name+" · #"+s.id,value:s.id,disabled:!canBind.value}))]);
      const reset=()=>{target.value=key.value?.subscription_id||0;};
      watch(keyId,reset);
      const fetch=useFetch(()=>Promise.all([
        api("GET","/subscriptions?team_options=true",undefined,{timeout:20000,timeoutMessage:"套餐列表加载超时，请重试"}),loadKeys()
      ]),([info,list])=>{
        const personal=keyRecords(list).filter(k=>!k.team && k.status!=="revoked" && k.status!=="compromised");
        seat.value=0;
        d.value=info; keys.value=personal;
        if(!key.value) keyId.value=keys.value.find(k=>k.status==="active")?.id||keys.value[0]?.id||null;
        reset();
        if(!info.channels.some(v=>v.value===channel.value)) channel.value=info.channels[0]?.value;
      });
      const family=p=>active.value.find(s=>s.family===p.spec.family);
      const offer=p=>{
        if(seat.value) return "为成员购买";
        const s=family(p);
        if(!s) return "购买套餐";
        if(s.spec.level<p.spec.level) return "升级套餐";
        if(s.spec.level===p.spec.level && s.spec.months!==p.spec.months) return "更换周期";
        return "";
      };
      const buy=p=>cashier.value.open(seat.value ?
        {kind:"purchase",seat_member_id:seat.value,version_id:p.id,provider:"balance"} :
        {kind:family(p)?"upgrade":"purchase",subscription_id:family(p)?.id,
        version_id:p.id,provider:channel.value});
      const change=async()=>{
        if(busy.value || (!modal.value && (!key.value || (target.value && !canBind.value)))) return;
        busy.value=true;
        try{
          const s=modal.value;
          if(s) await api("PUT","/subscriptions/"+s.id+"/preferences",{period_id:s.current_period,
            auto_renew:!!s.auto_renew,overage:!!s.overage,authorized_price:s.auto_renew?s.spec.price:null});
          else await api("PUT","/keys/"+keyId.value+"/subscription",{subscription_id:target.value||null});
          modal.value=null; msg.success(s?"已保存扣费授权":"已更新密钥计费方式");
          await fetch.reload();
        }catch(e){msg.error(e.message);}finally{busy.value=false;}
      };
      return {d,channel,cashier,keys,key,keyId,keyOpts,canBind,target,options,modal,active,busy,change,offer,buy,seat,recipients,
        configure:s=>{modal.value={...s,auto_renew:!!s.auto_renew,overage:!!s.overage};},
        money,absTime,names,status,...fetch};
    },
    template:`<Load :loading="loading" :error="error" :on-retry="reload">
    <div class="ops-stack" v-if="d.items">
      <section class="console-panel ops-panel">
        <div class="ops-line"><h3>我的订阅 · {{active.length}} 个生效中</h3>
          <a v-if="$site.features.orders!==false" class="console-text-link" href="#/orders?tab=all">查看订单</a>
          <n-button size="small" @click="reload">刷新</n-button></div>
        <p class="console-section-note" v-if="$site.features.purchases===false">站点已暂停购买与续费。现有套餐仍可使用至到期，已授权的续费到期时若仍暂停，将停止续费。</p>
        <p class="console-section-note" v-else-if="!d.items.length">暂无订阅。</p>
        <article v-for="s in d.items" :key="s.id" class="sale-contract">
          <div class="ops-row"><div><b>{{s.name}} · 订阅 #{{s.id}}</b>
            <p>商品版本 #{{s.version_id}} · {{absTime(s.starts_at)}} 至 {{absTime(s.ends_at)}}</p></div>
            <div>{{status[s.state]}}<p>余额续费{{s.auto_renew?'已开启':'已关闭'}} · 超额扣费{{s.overage?'已开启':'已关闭'}}</p></div>
            <n-button v-if="s.state!=='expired'" secondary size="small" @click="configure(s)">扣费授权</n-button></div>
          <plan-record :sub="s"/>
        </article>
      </section>
      <section v-if="active.length || keys.some(k=>k.subscription_id)" class="console-panel ops-panel">
        <div class="ops-line"><h3>密钥计费方式</h3><a class="console-text-link" href="#/keys">管理密钥</a>
          <a v-if="$site.features.playground!==false" class="console-text-link" href="#/playground">在线体验</a></div>
        <p class="console-section-note">绑定订阅只改变计费方式，密钥仍受所选分组和自身额度、模型权限限制。套餐到期将停止调用，解除绑定后恢复密钥分组计费。</p>
        <p v-if="key && !canBind" class="console-section-note">请选择已启用、未过期且分组可用的密钥绑定订阅。</p>
        <div class="ops-line sale-bind" v-if="keys.length">
          <n-select v-model:value="keyId" :options="keyOpts" filterable placeholder="选择密钥"/>
          <n-select v-model:value="target" :options="options" :fallback-option="false" placeholder="原订阅不可用，请重新选择"/>
          <n-button type="primary" :disabled="!key || (key.subscription_id||0)===target || (!!target && !canBind)" :loading="busy" @click="change">{{target?'绑定所选套餐':'确认解除绑定'}}</n-button>
        </div>
        <n-button v-else tag="a" href="#/keys">创建密钥</n-button>
      </section>
      <section v-if="$site.features.purchases!==false" class="console-panel ops-panel">
        <div class="ops-line"><h3>可购套餐</h3><span class="wallet-quiet">余额可用 {{money(d.available)}}</span>
          <n-select v-if="d.products.length && recipients.length>1" aria-label="套餐使用人" v-model:value="seat" :options="recipients" filterable style="width:min(100%,285px)"/>
          <n-select v-if="d.products.length && !seat" v-model:value="channel" :options="d.channels" style="width:min(100%,210px)"/>
          <span v-if="seat">使用负责人账户余额付款</span></div>
        <n-empty v-if="!d.products.length" description="暂无在售套餐"/>
        <p v-else class="console-section-note">单次调用按开通版本的模型费率折算，须同时满足三项额度。7 天和月度从开通日计算。开通前请核对分组允许使用的模型。</p>
        <div class="sale-products">
          <article v-for="p in d.products" :key="p.id">
            <div><div class="sale-caption">{{p.spec.family}} · 等级 {{p.spec.level}} · 版本 #{{p.id}}</div>
              <h3>{{p.name}}</h3></div>
            <div><strong>{{money(p.spec.price)}}</strong> / {{p.spec.months}} 个月</div>
            <div><div class="sale-limit" v-for="(label,key) in names" :key="key"><span>{{label}}</span><b>{{money(p.spec[key])}}</b></div></div>
            <div><b>{{p.spec.models.join('、')}}</b><plan-info :spec="p.spec"/></div>
            <n-button block type="primary" :disabled="!offer(p)" @click="buy(p)">{{offer(p)||'已持有同级或更高套餐'}}</n-button>
          </article>
        </div>
      </section>
      <checkout ref="cashier" @changed="reload"/>
      <n-modal v-if="modal" :show="true" preset="card" style="width:min(480px,94vw)" title="扣费授权" @close="modal=null">
        <div class="ops-stack"><b>{{modal.name}} · 订阅 #{{modal.id}}</b>
          <template v-if="$site.features.purchases!==false || d.items.some(s=>s.id===modal.id && s.auto_renew)">
            <n-checkbox v-model:checked="modal.auto_renew" :disabled="!modal.auto_renew && $site.features.purchases===false">到期从账户余额自动续费，每 {{modal.spec.months}} 个月扣 {{money(modal.spec.price)}}</n-checkbox>
            <p class="console-section-note">按已购版本延续。可用余额不足时停止续费，关闭授权不影响本期权益。</p>
          </template>
          <n-checkbox v-model:checked="modal.overage">套餐剩余额度不足以覆盖预估费用时，允许整次调用按量扣余额</n-checkbox>
          <p class="console-section-note">超额调用使用届时的分组价格。单次调用不拆分，未授权时将拒绝超额请求。</p>
          <n-button type="primary" :loading="busy" @click="change">确认保存</n-button>
        </div>
      </n-modal>
    </div></Load>`
  };

  const ReferralPanel = {
    props:["inv","link"],components:{Load,Ic:window.BitPortal.Ic},emits:["transferred"],
    setup(_, {emit}){
      const d=ref({}),busy=ref(false),progress=ref(""),problem=ref("");
      const {signal,currentSession}=usePageSession();
      const fetch=useFetch(()=>api("GET","/referrals",undefined,{signal}), result=>{
        restoreRowIds(result.rebates, ["id","revision","ledger_id"]);
        for (const task of result.tasks) restoreRecordIds(task, ["revision","ledger_id"]);
        d.value=result;
      });
      const canTransfer=r=>r.amount>0 && !r.reversed_at && !r.ledger_id;
      const available=computed(()=>(d.value.rebates || []).filter(canTransfer));
      const percent=value=>Number((value*100).toFixed(8));
      const rate=computed(()=>d.value.rule?.rate ?? percent(d.value.recharge_default?.rate || 0));
      // Each rebate is an idempotent transfer. Stop at the first uncertain result
      // and refresh from the ledger before offering the remaining rows again.
      const transfer=async (row)=>{
        const targets=row ? (canTransfer(row)?[row]:[]) : available.value;
        if(busy.value || !targets.length || !currentSession()) return;
        busy.value=true;
        problem.value="";
        let done=0;
        try{
          for (const r of targets) {
            if (!currentSession()) return;
            progress.value="正在转入 "+(done+1)+" / "+targets.length;
            await api("POST","/referrals/"+r.id+"/transfer",{},{signal});
            done++;
          }
          if (currentSession()) msg.success("返利已转入余额");
        }catch(e){
          if (currentSession()) problem.value="已确认转入 "+done+" / "+targets.length+" 笔。"+e.message+"。请核对入账记录，再转入剩余额度。";
        }finally{
          if(currentSession()){
            refreshBalance();
            await fetch.reload();
            if(currentSession()) emit("transferred");
          }
          busy.value=false;
          progress.value="";
        }
      };
      const confirmTransfer=row=>{
        if(busy.value || !currentSession()) return;
        const count=row?1:available.value.length, amount=row?row.amount:d.value.available;
        if (!count || !amount) return;
        window.BitPortal.dlg.confirm({title:"返利额度转余额",
          content:"确认将 "+count+" 笔返利共 "+money(amount)+" 转入账户余额？",
          positiveText:"确认转入",negativeText:"取消",onPositiveClick:()=>transfer(row)});
      };
      return {d,transfer,confirmTransfer,canTransfer,available,busy,progress,problem,
        copy:window.BitPortal.copy,rate,percent,triggerName,money,absTime,...fetch};
    },
    template:`<Load :loading="loading" :loaded="!!d.rule" :error="error" :on-retry="reload">
    <div v-if="d.rule" class="console-page-stack">
      <section class="referral-stats" aria-label="邀请统计">
        <article class="console-panel"><span class="referral-icon">
          <Ic name="percent" :size="21"/>
        </span><div>我的返利比例<b>{{ rate }}<small>%</small></b><span>朋友充值时，你享的比例</span></div></article>
        <article class="console-panel"><span class="referral-icon"><Ic name="users" :size="21"/></span><div>邀请人数<b>{{ inv.invitees }}</b></div></article>
        <article class="console-panel"><span class="referral-icon"><Ic name="wallet" :size="21"/></span><div>可转返利额度<b>{{ money(d.available) }}</b></div></article>
        <article class="console-panel"><span class="referral-icon"><Ic name="coins" :size="21"/></span><div>历史返利额度<b>{{ money(d.historical) }}</b></div></article>
      </section>
      <section class="console-panel">
        <div class="referral-share">
          <div><strong>我的邀请码</strong>
            <div><code>{{inv.aff_code || '—'}}</code>
              <n-button size="small" :disabled="!inv.aff_code" @click="copy(inv.aff_code,'已复制邀请码')">
                <template #icon><Ic name="copy" :size="15"/></template>复制邀请码</n-button></div>
          </div>
          <div><strong>邀请链接</strong>
            <div><code>{{inv.aff_code?link:'—'}}</code>
              <n-button size="small" :disabled="!inv.aff_code" @click="copy(link,'已复制邀请链接')">
                <template #icon><Ic name="copy" :size="15"/></template>复制链接</n-button></div>
          </div>
        </div>
        <div class="referral-guide">
          <strong>使用说明</strong>
          <ol>
            <li>将邀请码或邀请链接分享给新用户。<span v-if="inv.require_invite">邀请制注册还需要一次性注册邀请码。</span>
              <span v-if="inv.original_code && inv.original_code!==inv.aff_code">原码 {{inv.original_code}} 仍然有效。</span>
              <span v-if="inv.registration_policy?.closed">当前站点已暂停注册。</span></li>
            <li v-if="rate">被邀请用户{{d.recharge_default?.first_only && d.rule.rate==null?'首次':''}}充值后，你可获得 {{rate}}% 的返利额度。</li>
            <li v-else>当前未开启充值返利，邀请关系仍会记录。</li>
            <li v-if="d.rule.rate==null && rate">充值返利直接转入账户余额。</li>
            <li v-else-if="rate || available.length">可转返利额度可随时转入账户余额。</li>
            <li v-if="inv.reward_policy?.enabled">受邀用户完成{{triggerName[d.rule.trigger]}}后，按绑定时的规则发奖。当前每人 {{money(inv.reward_policy.amount)}}，已奖励 {{inv.rewarded_invitees}} 人{{inv.reward_policy.max_invitees?'，上限 '+inv.reward_policy.max_invitees+' 人':'，不限人数'}}。
              <n-tag v-if="inv.reward_policy.max_invitees && inv.rewarded_invitees>=inv.reward_policy.max_invitees" type="warning" size="small">已达奖励上限</n-tag></li>
            <li v-if="d.consumption">符合条件的消费按 {{percent(d.consumption.rate)}}% 分成。</li>
          </ol>
        </div>
      </section>
      <section class="console-panel">
        <div class="referral-transfer">
          <div><h3 class="console-section-title">返利额度转余额</h3><p>将当前可用返利额度一键转入账户余额</p>
            <p v-if="!available.length" class="referral-empty">当前没有可转入额度</p></div>
          <n-button type="primary" :disabled="!available.length || busy" :loading="busy" @click="confirmTransfer()">
            <template #icon><Ic name="coins" :size="17"/></template>{{ progress || '转入余额' }}</n-button>
        </div>
        <n-alert v-if="problem" type="warning" role="alert">{{problem}}</n-alert>
        <details v-if="d.rebates.length" class="sale-info"><summary>充值返利明细 · {{d.rebates.length}}</summary>
        <div v-for="r in d.rebates" :key="r.id" class="ops-row">
          <div><b>返利 #{{r.id}} · {{money(r.amount)}}</b><p>{{absTime(r.created_at)}} · {{r.rate}}% · 规则 #{{r.revision}}</p></div>
          <span v-if="r.reversed_at">已冲回</span><span v-else-if="r.ledger_id">已转入 · 流水 #{{r.ledger_id}}</span>
          <n-button v-else-if="canTransfer(r)" size="small" :disabled="busy" @click="confirmTransfer(r)">转入此笔</n-button>
          <span v-else>无可转入金额</span>
        </div></details>
        <details v-if="d.tasks.length" class="sale-info"><summary>邀请任务 · {{d.tasks.length}}</summary>
          <div v-for="(r,i) in d.tasks" :key="i" class="ops-row">
            <div>{{triggerName[r.trigger]}} · {{money(r.amount)}}<p>{{absTime(r.created_at)}} · 规则 #{{r.revision}}</p></div>
            <span>{{({waiting:'等待触发',credited:'已入账',capped:'已达奖励上限'})[r.result]}} {{r.ledger_id?'· 流水 #'+r.ledger_id:''}}</span>
          </div></details>
      </section>
    </div></Load>`
  };
  window.BitCommerce={Recharge,Orders,Subscriptions,Checkout,ReferralPanel,PlanRecord,PlanInfo,money,status,sources,names,channels,triggerName};
})();

/* 工单和售后共用详情，授权、可选动作和金额上限来自当前案件。 */
(function () {
  "use strict";
  const {ref,reactive,computed} = Vue;
  const {api,msg,qs,absTime,download,Ic,usePageSession} = window.BitPortal;
  const {money,channels} = window.BitCommerce;
  const {Load,useFetch} = window.BitPortal;
  const kinds={all:"全部工单",ticket:"客服工单",refund:"退款工单",dispute:"计费争议",invoice:"发票"};
  const ticketStates={open:"待受理",working:"处理中",waiting:"待补充",answered:"已回复",resolved:"待确认",closed:"已关闭"};
  const reviewStates={review:"待复核",approved:"已批准",rejected:"已驳回"};
  const queueStates={
    ticket:ticketStates,
    refund:{...ticketStates,draft:"经办草稿",...reviewStates,processing:"执行中",unknown:"待查证",failed:"执行失败",refunded:"已退款"},
    dispute:{...ticketStates,corrected:"已更正",rejected:"已驳回"},
    invoice:{...reviewStates,issued:"已开具",red:"已红冲"},
  };
  const states={...queueStates.refund,...queueStates.dispute,...queueStates.invoice,locked:"占用中",released:"已释放",settled:"已结算"};
  const verbs={create:"提交",classify:"校正分类",claim:"认领",assign:"转派",priority:"调整优先级",note:"内部备注",reply:"回复",
    ask:"要求补件",resolve:"标记已解决",close:"关闭",draft:"保存退款草稿",withdraw:"撤回草稿",
    submit:"提交复核",approve:"审核通过",reject:"驳回",execute:"执行模拟退款",query:"查原退款结果",
    result:"渠道结果",issue:"开具测试票据",red:"整张红冲",reissue:"申请重开",correct:"追加更正"};
  const topics={quota:"额度问题",platform:"平台错误",ui:"界面问题",api:"API错误",refund:"退款申请",account:"账户问题",other:"其他问题"};
  const names={payment:"支付与余额",subscription:"订阅",model:"调用问题",security:"账号安全",invoice:"票据",exit:"退出服务",...topics};
  const progress={processing:"平台处理中",reply:"等待你回复",done:"已处理",withdrawn:"已撤回"};
  const levels={low:"低",normal:"普通",high:"高",urgent:"紧急"};
  const policy={unused:"未消费本金",duplicate:"重复付款",unauthorized:"非本人支付",failure:"履约失败",platform:"平台原因",contract:"约定退款"};
  const campaigns={ticket:"提交工单",refund:"提交退款工单",dispute:"提出计费争议",invoice:"申请开票"};
  const opts = labels=>Object.entries(labels).map(([value,label])=>({label,value}));
  const stateName = s=>states[s]||s;
  const scopeLabel = o=>!o.verified?"付款凭据不完整":o.lock?(kinds[o.lock]||"其他业务")+"占用":
    o.kind!=="recharge"?"订阅付款":o.unused?("未消费 "+money(o.unused)):"已消费或已退";
  const Center={
    props:["tab","permissions","manage","invoice"],
    components:{Load,Ic},
    setup(props) {
      const staff=props.tab==="desk"||props.tab==="invoices";
      const invoice=staff?props.tab==="invoices":!!props.invoice;
      const scope=staff?(invoice?"invoices":"tickets"):null;
      const {signal,currentSession}=usePageSession();
      const p=new URLSearchParams(location.hash.split("?")[1]||"");
      const ticketKind=k=>["ticket","refund","dispute"].includes(k);
      const kind=ref(invoice?"invoice":ticketKind(p.get("kind"))?p.get("kind"):"all");
      const offset=ref(Math.max(0,Math.floor((Number(p.get("offset"))||0)/20)*20));
      const filter=reactive({q:p.get("q")||"",owner:invoice?"":p.get("owner")||"",state:p.get("state")||"",
        category:invoice?"":p.get("category")||"",uid:p.get("uid")||"",org_id:p.get("org_id")||null,pending:p.has("pending")});
      if(!staff) Object.assign(filter,{title:p.get("title")||"",status:p.get("status")||"",unread:p.get("unread")==="1"?1:null});
      const list=ref({items:[],kinds:[],permissions:[]}),basis=ref(null),item=ref(null),panel=ref(false);
      const busy=ref(false),form=ref({}),file=ref(null),action=ref(""),feedback=ref(""),audit=ref(null);
      const images=ref([]),picker=ref(null),docPicker=ref(null),detailBusy=ref(false),listPane=ref(null),bodyPane=ref(null);
      const noun=invoice?"开票申请":"工单";
      const pageCount=computed(()=>Math.max(1,Math.ceil((list.value.total||0)/20)));
      const statusOptions=opts({"":"全部"+noun,...progress});
      const emptyHint=computed(()=>filter.title||filter.q||filter.status||filter.unread||(!invoice&&kind.value!=="all"));
      const can=perm=>list.value.permissions?.includes(perm);
      const availableKinds=computed(()=>list.value.kinds.filter(k=>invoice?k==="invoice":ticketKind(k)));
      const invoiceDisabled=computed(()=>invoice && window.BitSite.features.invoices===false);
      const createKinds=computed(()=>{
        if(invoiceDisabled.value) return [];
        if(staff && (!invoice||!can("prepare_case"))) return [];
        return availableKinds.value;
      });
      const tabs=computed(()=>!invoice && availableKinds.value.length>1?["all",...availableKinds.value]:[]);
      const canFilterCategory=computed(()=>["ticket","refund"].includes(kind.value)||(kind.value==="all"&&(!!filter.category||availableKinds.value.length===1)));
      const buyerId=computed(()=>{
        const id=form.value.uid?.trim();
        return /^[1-9]\d*$/.test(id)&&Number.isSafeInteger(Number(id))?Number(id):null;
      });
      const stateOptions=computed(()=>opts(Object.assign({"":"全部状态"},
        ...(kind.value==="all"?availableKinds.value:[kind.value]).map(k=>queueStates[k]))));
      const entry=computed(()=>createKinds.value.includes(kind.value)?kind.value:createKinds.value[0]);
      const current=computed(()=>item.value?.kind||form.value.kind);
      const composing=computed(()=>!staff&&!item.value&&current.value==="ticket");
      const selected=computed(()=>basis.value?.items.find(o=>o.out_trade_no===form.value.order_no));
      const available=computed(()=>form.value.order_no?selected.value?.refundable||0:basis.value?.refundable||0);
      const invoiceTotal=computed(()=>{
        const amounts={};
        for(const o of basis.value?.items||[]) {
          if(form.value.orders?.includes(o.out_trade_no)) amounts[o.unit]=(amounts[o.unit]||0)+o.billable;
        }
        return Object.entries(amounts).map(([key,val])=>Number(val.toFixed(8))+" "+key).join(" + ");
      });
      const fileAllowed=computed(()=>item.value?["reply","ask","note","resolve"].includes(action.value):current.value!=="invoice");
      const internal=computed(()=>["note","assign","priority","classify","draft","withdraw","execute","query"].includes(action.value));
      const isAmount=computed(()=>["correct","draft"].includes(action.value)||(!item.value&&current.value==="refund"));
      const actionTitle=a=>!staff&&a==="reply"?"回复":!staff&&a==="close"&&item.value?.state!=="resolved"?"撤回工单":verbs[a]||a;
      let query={...filter},generation=0,first=true;
      let detailVersion=0, auditVersion=0;
      const invalidateDetail=()=>{detailVersion++;auditVersion++;audit.value=null;detailBusy.value=false;images.value=[];};
      Vue.onUnmounted(()=>{generation++;invalidateDetail();});
      const permalink=()=>{
        const path=(staff?"#/ops":invoice?"#/invoice":"#/support")+qs({tab:staff?props.tab:null,kind:invoice?null:kind.value,...query,
          history:!staff&&invoiceDisabled.value?1:null,
          pending:query.pending?1:null,offset:offset.value||null,id:item.value?.id}, {keepAll:true});
        history.replaceState(history.state,"",path);
      };
      const readBasis=async()=>{
        const uid=buyerId.value;
        if(staff&&!uid) throw new Error("请输入有效的用户 ID");
        const response=await api("GET",staff?"/ops/desk/basis?uid="+uid:"/service/basis",undefined,{signal});
        if(!staff || buyerId.value===uid) basis.value=response;
      };
      const checkBuyer=async()=>{
        feedback.value="";
        try {await readBasis();} catch(e) {feedback.value=e.message;}
      };
      const view=async (id,refresh=false)=>{
        invalidateDetail();
        const version=detailVersion;
        if(refresh) await fetch.reload();
        if(version!==detailVersion) return;
        feedback.value="";action.value="";file.value=null;form.value={};
        item.value=null;detailBusy.value=true;
        try {
          const r=await api("GET","/service/cases/"+encodeURIComponent(id)+qs({staff,scope}),undefined,{signal});
          if(version!==detailVersion) return;
          if(staff && (invoice?r.kind!=="invoice":!ticketKind(r.kind))) throw new Error("请在对应的菜单中查看此记录");
          if(!staff && (r.kind==="invoice")!==invoice) {
            location.replace((invoice?"#/support":"#/invoice")+qs({id:r.id}));
            return;
          }
          item.value=r;panel.value=true;
          const row=list.value.items.find(v=>v.id===r.id);
          if(row) row.unread=false;
          permalink();
          if(!staff) {
            if(query.unread) fetch.reload();
            Vue.nextTick(()=>bodyPane.value?.parentElement?.scrollTo(0,0));
          }
          return item.value;
        } catch(e) { if(version===detailVersion){panel.value=false;msg.error(e.message);} }
        finally {if(version===detailVersion) detailBusy.value=false;}
      };
      const close=()=>{invalidateDetail();panel.value=false;item.value=null;action.value="";file.value=null;feedback.value="";form.value={};permalink();};
      const blank=()=>({note:"",amount:null,buyer:"",assignee:null,policy:"unused",priority:"normal"});
      const choose=a=>{
        action.value=a;feedback.value="";file.value=null;images.value=[];
        form.value={...blank(),topic:item.value.topic||"",priority:item.value.priority||"normal",buyer:item.value.invoice?.buyer||"",
          amount:a==="draft"?item.value.decision?.amount||item.value.limit||null:null,
          policy:item.value.decision?.policy||"unused"};
        if(a==="claim") submit();
      };
      const primary=async r=>{
        const selected=await view(r.id);
        if(selected && selected===item.value && selected.actions.includes(r.primary)) choose(r.primary);
      };
      const start=(k,linked=false)=>{
        invalidateDetail();
        feedback.value="";item.value=null;file.value=null;action.value="";
        if(staff) basis.value=null;
        const number=linked?p.get("order_no")||"":"";
        form.value={kind:k,category:k==="refund"?"payment":"other",title:k==="refund"?"未消费充值余额退款":"",
          expected:k==="refund"?"退回原支付渠道":"",order_no:number,notify:false,request_id:linked?p.get("request_id")||"":"",
          uid:staff&&k==="invoice"?filter.uid:"",note:"",buyer:"",
          amount:null,orders:k==="invoice" && basis.value?.items.some(o=>o.out_trade_no===number&&o.billable)?[number]:[],
          submission:Array.from(crypto.getRandomValues(new Uint32Array(4))).join("-")};
        panel.value=true;
        if(!staff) Vue.nextTick(()=>bodyPane.value?.parentElement?.scrollTo(0,0));
      };
      const fetch=useFetch(async()=>{
        const gen=++generation;
        const read=()=>api("GET","/service/cases"+qs({staff,scope,...query,
          exclude_invoice:!staff&&!invoice?1:null,kind:kind.value,offset:offset.value}, {keepAll:true}),undefined,{signal});
        let base=await read();
        if(gen!==generation) return;
        if(offset.value&&offset.value>=base.total) {
          offset.value=Math.max(0,Math.floor((base.total-1)/20)*20);
          permalink();
          if(base.total) base=await read();
          if(gen!==generation) return;
        }
        list.value=base;
        if(!staff && !invoiceDisabled.value) {
          await readBasis();
          window.dispatchEvent(new CustomEvent("bitapi:balance-changed"));
        }
        if(first) {
          first=false;
          if(p.has("id")) await view(p.get("id"));
          else if((p.has("create")||(!staff&&invoice&&!base.total))&&createKinds.value.includes(kind.value)) start(kind.value,true);
        }
      });
      const search=(n=0)=>{offset.value=n;query={...filter};permalink();listPane.value?.scrollTo(0,0);fetch.reload();};
      const switchTab=k=>{
        if(!staff) Object.assign(filter,{title:"",status:"",unread:null});
        kind.value=k;Object.assign(filter,{q:"",uid:"",org_id:null,state:"",owner:"",category:"",pending:false});search();
      };
      const getFile=(path,name)=>download("/service/cases/"+item.value.id+"/"+path+qs({staff}),name).catch(e=>msg.error(e.message));
      const document=red=>download("/service/cases/"+item.value.id+"/invoice"+qs({red,staff}),
        (red?item.value.invoice.red_document:item.value.invoice.document)+".txt").catch(e=>msg.error(e.message));
      const logs=async(offset=0)=>{
        const version=++auditVersion;
        try {
          const data=await api("GET","/ops/desk/audit/"+item.value.id+qs({offset}));
          if(version===auditVersion) audit.value={...data,offset};
        } catch(e) {if(version===auditVersion) msg.error(e.message);}
      };
      const addImages=files=>{
        if(busy.value||!files.length) return;
        const picked=Array.from(files);
        if(picked.length+images.value.length>5) return msg.warning("最多添加 5 张图片");
        if(picked.some(f=>!f.size||f.size>2097152||!/[.](png|jpe?g|webp)$/i.test(f.name)))
          return msg.warning("请选择 PNG、JPG 或 WebP 图片，每张不超过 2 MB");
        if(file.value) return msg.warning("请先移除文档再添加图片");
        images.value.push(...picked);
      };
      const pasteImages=event=>{
        const files=event.clipboardData?.files;
        if(staff||!fileAllowed.value||!files?.length) return;
        event.preventDefault();
        addImages(files);
      };
      const upload=f=>new Promise((resolve,reject)=>{
        if(f.size>2097152 || !f.size) return reject(new Error("请选择不超过 2 MB 的非空文件"));
        const reader=new FileReader();
        reader.onerror=()=>reject(new Error("无法读取附件"));
        reader.onload=()=>resolve({name:f.name,content:reader.result.split(",")[1]});
        reader.readAsDataURL(f);
      });
      const submit=async()=>{
        if(busy.value||!currentSession()) return;
        const f=form.value,r=item.value,a=action.value,version=detailVersion;
        busy.value=true;feedback.value="";
        try {
          let payload;
          if(r) {
            payload={...f,action:a,revision:r.revision};
          } else {
            payload={...f,balance:f.kind==="refund"&&!f.order_no};
            for(const key of ["order_no","request_id"]) if(!payload[key]) delete payload[key];
            if(composing.value&&(!f.title.trim()||!f.note.trim())) throw new Error("请填写工单主题和问题详情");
            if(f.kind==="refund"&&(!f.amount||f.amount>available.value))
              throw new Error("请填写不超过可退本金的金额，凭据有疑问可另提客服工单。");
            if(staff&&f.kind==="invoice") payload.uid=buyerId.value;
            if(f.kind==="invoice"&&!f.orders.length) throw new Error("请勾选可用于开票的实付订单");
          }
          if(fileAllowed.value && file.value) payload.file=await upload(file.value);
          if(fileAllowed.value && images.value.length) payload.files=await Promise.all(images.value.map(upload));
          if(version!==detailVersion||!currentSession()) return;
          const result=await api("POST",(staff?"/ops/desk":"/service")+"/cases"+(r?"/"+r.id+"/actions":""),payload,{signal});
          if(version!==detailVersion||!currentSession()) return;
          msg.success(result.ids?.length>1?"已按币种拆分为 "+result.ids.length+" 笔，请逐项查看":"已保存，请查看最新处理记录");
          if(!r&&!staff) {
            kind.value=invoice?"invoice":"all";offset.value=0;
            Object.assign(filter,{q:"",title:"",status:"",unread:null,pending:false,state:"",category:""});
            query={...filter};
          }
          await fetch.reload();
          if(version===detailVersion&&currentSession()) await view(result.id);
        } catch(e){if(version===detailVersion&&currentSession())feedback.value=e.message;}
        finally {busy.value=false;}
      };
      return {staff,kind,filter,offset,list,item,basis,panel,busy,form,file,feedback,audit,can,createKinds,tabs,entry,current,
        noun,progress,topics,statusOptions,emptyHint,detailBusy,pageCount,composing,images,picker,docPicker,listPane,bodyPane,addImages,pasteImages,
        invoice,invoiceDisabled,buyerId,stateOptions,canFilterCategory,selected,available,invoiceTotal,internal,isAmount,fileAllowed,action,actionTitle,scopeLabel,levels,names,
        policy,kinds,verbs,campaigns,channels,stateName,opts,money,absTime,start,primary,view,choose,search,
        switchTab,checkBuyer,getFile,document,logs,submit,close,...fetch};
    },
    template:`
<div :class="staff?'ops-stack case-center':'ticket-workspace'">
  <div :class="staff?'ops-stack':['console-panel','ticket-desk',{'is-reading':panel||detailBusy}]">
  <aside v-if="!staff" class="ticket-sidebar">
    <header>
      <div class="ticket-line">
        <h3 class="console-section-title">{{invoiceDisabled?'历史发票':invoice?'开票申请':'我的工单'}}</h3>
        <span aria-live="polite">已加载 {{list.items.length}} 条{{noun}}</span>
      </div>
      <form class="ticket-line" @submit.prevent="search()">
        <n-input :value="filter.title||filter.q" @update:value="v=>{filter.q='';filter.title=v}" @clear="filter.title=filter.q='';search()"
          clearable size="small" :placeholder="invoice?'搜索开票申请':'搜索工单主题'" :input-props="{'aria-label':'搜索'+noun}"/>
        <n-button attr-type="submit" size="small" secondary :loading="loading">搜索</n-button>
      </form>
      <div class="ticket-line">
        <n-select size="small" :value="filter.status" :options="statusOptions" :aria-label="noun+'状态'"
          @update:value="v=>{filter.status=v;search()}"/>
        <n-button size="small" :type="filter.unread?'primary':'default'" secondary :aria-pressed="!!filter.unread"
          @click="filter.unread=filter.unread?null:1;search()">仅未读</n-button>
        <n-button size="small" secondary :loading="loading" :aria-label="'刷新'+noun" @click="reload">
          <template #icon><Ic name="refresh" :size="17"/></template>
        </n-button>
      </div>
      <div v-if="!invoice&&kind!=='all'" class="ticket-line">
        <span>{{kinds[kind]}}</span><n-button text size="tiny" @click="switchTab('all')">查看全部工单</n-button>
      </div>
    </header>
    <div class="ticket-list" ref="listPane">
      <Load :loading="loading" :error="error" :on-retry="reload">
        <div class="ticket-blank" v-if="!list.items.length">
          <span class="ticket-icon"><Ic :name="invoice?'invoice':'headset'" :size="27"/></span>
          <strong>{{emptyHint?'没有匹配的'+noun:'这里还没有'+noun}}</strong>
          <n-button v-if="emptyHint" text type="primary" @click="switchTab(invoice?'invoice':'all')">清空筛选</n-button>
          <p v-else-if="invoiceDisabled">这里会保留已有发票和处理记录。</p>
          <p v-else-if="invoice">选择可开票的实付订单，提交后在这里查看进度。</p>
          <p v-else>遇到问题时点击“新建工单”，<br>客服回复会显示在这里。</p>
        </div>
        <button v-for="r in list.items" :key="r.id" type="button" class="ticket-row" :aria-current="item?.id===r.id?'true':undefined"
          :disabled="busy" @click="view(r.id)">
          <span class="ticket-line"><span>#{{r.id}} · {{kinds[r.kind]}}</span><b v-if="r.unread" class="case-new">未读</b></span>
          <strong>{{r.title||kinds[r.kind]}}</strong>
          <span class="ticket-line">
            <span>{{r.kind==='ticket'?(progress[r.status]||stateName(r.state)):stateName(r.state)}}</span>
            <time>{{absTime(r.updated_at).slice(5,16)}}</time>
          </span>
        </button>
      </Load>
    </div>
    <footer class="ticket-line">
      <span>总计　{{list.total||0}}</span>
      <div class="ticket-line">
        <n-button size="small" secondary :disabled="!offset||loading" aria-label="上一页" @click="search(offset-20)">
          <template #icon><Ic class="ticket-prev" name="chevronRight" :size="16"/></template>
        </n-button>
        <span>{{1+Math.floor(offset/20)}} / {{pageCount}}</span>
        <n-button size="small" secondary :disabled="offset+20>=list.total||loading" aria-label="下一页" @click="search(offset+20)">
          <template #icon><Ic name="chevronRight" :size="16"/></template>
        </n-button>
      </div>
    </footer>
  </aside>
  <section v-else class="console-panel ops-panel">
    <div class="ops-line case-head">
      <h3 class="heading-line">{{invoice?'开票申请':'工单列表'}}<span v-if="!loading&&!error" class="console-section-note" aria-live="polite">共 {{list.total}} 条</span></h3>
      <div class="ops-line">
        <n-button v-if="invoice&&entry" size="small" type="primary" @click="start(entry)">代录开票</n-button>
        <RefreshButton :loading="loading" @refresh="reload"/>
      </div>
    </div>
    <p v-if="invoiceDisabled" class="console-section-note">
      新开票申请已关闭，仍可查看历史票据。
      <a v-if="manage" class="console-text-link" href="#/admin?tab=settings&section=features">管理开票设置</a>
    </p>
    <RubberSegment v-if="tabs.length" class="wallet-tabs" label="工单类别" role="navigation">
      <button v-for="k in tabs" :key="k" type="button" :aria-pressed="kind===k" @click="switchTab(k)">{{kinds[k]}}</button>
    </RubberSegment>
    <form class="ops-line case-filter" @submit.prevent="search()">
      <LookupInput v-model:value="filter.q" @search="search()" :input-props="{'aria-label':'搜索'+noun}"
        :placeholder="invoice?'申请编号、抬头、发票号或订单号':'工单编号、标题、订单号或请求号'"/>
      <n-input v-model:value="filter.uid" @update:value="v=>{if(v) filter.org_id=null}" :input-props="{inputmode:'numeric','aria-label':'用户 ID'}" clearable placeholder="用户 ID"/>
      <n-select v-model:value="filter.state" :options="stateOptions" :aria-label="noun+'状态'"/>
      <n-select v-if="!invoice" v-model:value="filter.owner" :options="opts({'':'全部处理人',mine:'我负责的',unassigned:'待认领'})" aria-label="工单处理人"/>
      <n-select v-if="canFilterCategory" v-model:value="filter.category" :options="opts({'':'全部类型',...names})" aria-label="问题类型"/>
      <n-checkbox v-model:checked="filter.pending">未结束</n-checkbox>
      <n-button type="primary" attr-type="submit" :loading="loading">查询</n-button>
      <n-button quaternary @click="switchTab(kind)">重置</n-button>
    </form>
    <Load :loading="loading" :error="error" :on-retry="reload">
      <n-empty v-if="!list.items.length" class="wallet-empty" :description="'暂无匹配的'+noun"/>
      <div v-for="r in list.items" :key="r.id" class="ops-row case-row">
        <div><small>{{kinds[r.kind]}} #{{r.id}} <b v-if="r.unread" class="case-new"> · 未读</b></small>
          <p><strong>{{r.buyer||r.title||kinds[r.kind]}}</strong></p>
          <p v-if="r.order_no||r.request_id">{{[r.order_no,r.request_id].filter(Boolean).join(' · ')}}</p>
          <p v-if="r.document">票号 {{r.document}}</p>
          <p v-if="r.red_document">红冲票号 {{r.red_document}}</p>
        </div>
        <div>{{r.user_id<0?'历史主体 #'+(-r.user_id):'用户 #'+r.user_id}}
          <p v-if="invoice"><strong v-if="r.invoice_total!=null">{{r.invoice_total}} {{r.unit}}</strong></p>
          <p v-else>{{r.assignee?'处理人 #'+r.assignee:'未分配'}} · {{levels[r.priority]}}优先级</p></div>
        <div><n-tag size="small" :type="['review','waiting','failed','unknown'].includes(r.state)?'warning':'default'">{{stateName(r.state)}}</n-tag>
          <p v-if="r.updated_at">{{absTime(r.updated_at)}}</p></div>
        <div class="ops-line">
          <n-button v-if="r.primary" size="small" type="primary" secondary :disabled="busy||detailBusy" @click="primary(r)">{{actionTitle(r.primary)}}</n-button>
          <n-button size="small" :disabled="busy||detailBusy" @click="view(r.id)">查看详情</n-button>
        </div>
      </div>
      <div v-if="pageCount>1" class="ops-line ops-footer">
        <span>第 {{1+offset/20}} / {{pageCount}} 页</span>
        <n-button size="small" :disabled="!offset||loading" @click="search(offset-20)">上一页</n-button>
        <n-button size="small" :disabled="offset+20>=list.total||loading" @click="search(offset+20)">下一页</n-button></div>
    </Load>
  </section>
  <component :is="staff?'n-modal':'section'" v-bind="staff?{
      show:panel,maskClosable:false,closable:!busy,closeOnEsc:!busy,preset:'card',class:'case-card',bordered:false,
      title:item?kinds[item.kind]+' #'+item.id:(current==='invoice'?'代录个人开票申请':campaigns[current])
    }:{class:'ticket-main'}" @update:show="v=>!v&&close()">
    <div v-if="!staff&&detailBusy" class="ticket-blank" role="status"><n-spin/></div>
    <div v-else-if="!staff&&!panel&&kind!=='refund'" class="ticket-blank ticket-welcome">
      <span class="ticket-icon"><Ic :name="invoice?'invoice':'headset'" :size="27"/></span>
      <strong>选择一条{{noun}}</strong>
      <n-button v-if="entry" type="primary" size="small" :disabled="busy" @click="start(entry)">
        {{invoice?'申请开票':entry==='dispute'?'提出计费争议':'新建工单'}}</n-button>
      <p v-else-if="!loading&&!error && !invoiceDisabled">当前无法新建{{noun}}</p>
      <nav v-if="!invoice&&entry" aria-label="售后申请">
        <n-button v-if="createKinds.includes('refund')" text size="tiny" @click="switchTab('refund')">可退本金与退款</n-button>
        <n-button v-if="createKinds.includes('dispute')&&entry!=='dispute'" text size="tiny" @click="start('dispute')">计费争议</n-button>
      </nav>
    </div>
    <div v-else-if="!staff" class="ticket-line ticket-toolbar">
      <h2>{{item?kinds[item.kind]+' #'+item.id:composing?'把问题说清楚，我们一起解决':campaigns[current]||'退款工单'}}</h2>
      <n-button text size="small" :disabled="busy" @click="panel?close():switchTab('all')">返回{{noun}}列表</n-button>
    </div>
  <section v-if="!staff && !detailBusy && basis && !item && (panel?current==='refund':kind==='refund')" class="console-panel ops-panel">

    <div class="ops-line case-head">
      <div class="heading-line">
        <h3>可退实付本金</h3><strong class="case-total">{{money(basis.refundable)}}</strong>
        <InfoTip label="退款明细">
          <div class="funds-list">
            <div><span>未消费本金</span><b>{{money(basis.principal)}}</b></div>
            <div><span>专项赠款</span><b>{{money(basis.gift)}}</b></div>
            <div><span>其他不可退余额</span><b>{{money(basis.other)}}</b></div>
            <div><span>售后冻结</span><b>{{money(basis.frozen)}}</b></div>
          </div>
          仅退未消费的充值本金。线下充值、赠送、兑换和无法核实的入账不计入本金。
        </InfoTip>
      </div>
      <n-button v-if="!panel" type="primary" @click="start('refund')" :disabled="!basis.refundable">提交退款工单</n-button>
    </div>
    <p>仅支持模拟支付。提交复核时重新核算并冻结金额，审核通过后按原单模拟退回。</p>
    <p v-if="basis.reserved || basis.manual_frozen" class="console-section-note">已扣除在途预占 {{money(basis.reserved)}} 和手工冻结 {{money(basis.manual_frozen)}}，同一笔付款有售后占用时暂不可再申请。</p>
    <p v-if="!basis.verified_history" role="alert">历史流水不连续，暂无法确认可退本金，请提交客服工单核对。</p>
    <details class="sale-info" v-if="basis.items.length"><summary>查看实付订单与占用情况 · {{basis.items.length}} 笔</summary>
      <div class="ops-row" v-for="o in basis.items" :key="o.id">
        <div><b>{{o.out_trade_no}}</b><p>{{absTime(o.completed_at)}} · {{channels[o.provider]||o.provider}}</p></div>
        <div>{{scopeLabel(o)}}<p>可退 {{money(o.refundable)}} · 已退或扣回 {{money(o.refunded)}}</p></div>
        <div><template v-if="$site.features.invoices!==false">可开票 {{o.billable}} {{o.unit}}</template><p>实收 {{o.pay_amount??'—'}} {{o.unit}}</p></div>
      </div>
    </details>
  </section>
    <div class="ops-stack" v-if="panel&&!detailBusy" ref="bodyPane">
      <template v-if="item">
        <div class="ops-line case-head"><strong>{{item.title}}</strong><n-tag>{{!staff&&item.kind==='ticket'?(progress[item.status]||stateName(item.state)):stateName(item.state)}}</n-tag>
          <n-button size="small" secondary :disabled="busy" @click="view(item.id,true)">刷新详情</n-button></div>
        <div class="ops-inset">
          <p v-if="staff">{{item.user_id<0?'历史主体 #'+(-item.user_id):'用户 #'+item.user_id}}<template v-if="!invoice"> · {{item.assignee?'处理人 #'+item.assignee:'未分配'}} · {{levels[item.priority]}}优先级</template></p>
          <p v-if="item.parent_id">原申请 <button class="ops-code" @click="view(item.parent_id)">#{{item.parent_id}}</button></p>
          <p v-if="item.order_no">订单 {{item.order_no}}
            <a v-if="!staff && $site.features.orders!==false" class="console-text-link" :href="'#/orders?query='+encodeURIComponent(item.order_no)">查看订单</a>
            <a v-if="staff&&can('finance')" class="console-text-link" :href="'#/ops?tab=finance&source=order&number='+encodeURIComponent(item.order_no)">查看订单</a></p>
          <p v-if="item.request_id">请求 {{item.request_id}}
            <a v-if="!staff||manage" class="console-text-link" :href="(staff?'#/admin?tab=logs&user_id='+item.user_id+'&':'#/usage?')+'request_id='+encodeURIComponent(item.request_id)">查看调用</a></p>
          <p v-if="item.expected" class="case-text">期望结果 · {{item.expected}}</p>
          <p v-if="names[item.category]">提交类别 · {{names[item.category]}}<span v-if="item.topic"> · 经办分类 {{names[item.topic]}}</span></p>
          <template v-if="current==='refund'">
            <p>{{item.evidence.balance?'未消费实付余额':'指定原单'}} · 申请 {{item.evidence.requested?money(item.evidence.requested):'核定可退金额'}}</p>
            <p v-if="item.limit!=null"><b>本次可退上限 {{money(item.limit)}}</b> · 提交复核时再核算</p>
            <p v-for="o in item.basis" :key="o.id">{{o.out_trade_no}} · {{scopeLabel(o)}} · 可退 {{money(o.refundable)}}</p>
          </template>
          <template v-if="current==='dispute'">
            <p>原用量 #{{item.evidence.id}} · {{item.evidence.model}} · 输入 {{item.evidence.input_tokens}} / 输出 {{item.evidence.output_tokens}}</p>
            <p>{{item.evidence.pricing.policy==='subscription'?'套餐消耗':'原计量'}} {{money(item.evidence.actual_cost)}} · 赠款 {{money(item.evidence.gift||0)}}
              <span v-if="item.evidence.ledger_id"> · 扣款流水 #{{item.evidence.ledger_id}}</span></p>
            <details class="sale-info"><summary>调用时的价格与用量来源</summary>
              <p>{{item.evidence.token_source}} · {{absTime(item.evidence.created_at)}}</p>
              <p v-for="(v,k) in item.evidence.pricing" :key="k">{{k}} · {{v}}</p></details>
          </template>
          <template v-if="item.invoice">
            <p>{{item.invoice.buyer}} · {{item.invoice.total}} {{item.invoice.unit}} · 仅测试，不能报销</p>
            <div class="ops-line" v-if="item.invoice.document">
              <n-button size="small" @click="document(false)">下载 {{item.invoice.document}}</n-button>
              <n-button v-if="item.invoice.red_document" size="small" @click="document(true)">下载 {{item.invoice.red_document}}</n-button></div>
          </template>
          <div v-if="item.decision">
            <p>{{verbs[item.decision.decision]||'拟定'}} · {{item.invoice?item.decision.amount+' '+item.invoice.unit:money(item.decision.amount)}}
              <span v-if="item.decision.ledger_id"> · 更正流水 #{{item.decision.ledger_id}}</span></p>
            <p v-if="staff">{{policy[item.decision.policy]}} · 经办 #{{item.decision.maker}}
              <span v-if="item.decision.reviewer"> · 复核 #{{item.decision.reviewer}}</span>
              <span v-if="item.decision.executor"> · 执行 #{{item.decision.executor}}</span></p>
          </div>
          <div class="case-payment" v-for="line in item.lines" :key="line.out_trade_no">
            <b>{{line.out_trade_no}}</b> · {{channels[line.provider]||line.provider}} · {{line.paid}} {{line.unit}} · {{stateName(line.state)}}
            <p v-if="line.execution">执行号 {{line.execution}} · 本金 {{money(line.amount)}} · 冻结 {{money(line.state==='locked'?line.locked:0)}}</p>
            <p v-if="line.receipt">回执 {{line.receipt}} · 流水 #{{line.ledger_id}}</p>
          </div>
        </div>
        <div class="case-thread">
          <ol class="ops-history">
            <li v-for="e in item.events" :key="e.id">
              <div class="sale-caption">{{e.staff?'专员':'客户'}}{{staff?' #'+e.actor:''}} · {{verbs[e.action]||e.action}} · {{absTime(e.created_at)}}
                <n-tag v-if="e.private" type="warning" size="tiny">仅内部</n-tag></div>
              <div class="case-text">{{e.note}}</div>
              <small v-if="staff&&e.details?.after!=null">{{names[e.details.before]||levels[e.details.before]||e.details.before||'未分配'}} → {{names[e.details.after]||levels[e.details.after]||e.details.after}}</small>
              <small v-if="staff&&e.details?.policy">{{policy[e.details.policy]}} · {{money(e.details.amount)}}</small>
              <div v-if="e.files?.length" class="ops-line">
                <button v-for="f in e.files" :key="f.id" class="ops-code" @click="getFile('files/'+f.id,f.name)">下载 {{f.name}} · {{Math.ceil(f.size/1024)}} KB</button>
              </div>
              <button v-else-if="e.name" class="ops-code" @click="getFile('files/'+e.id,e.name)">下载 {{e.name}} · {{Math.ceil(e.size/1024)}} KB</button>
            </li>
          </ol>
        </div>
        <details v-if="can('case_audit')" class="sale-info" @toggle="$event.target.open&&logs()">
          <summary>访问与处理审计</summary>
          <template v-if="audit">
            <p>共 {{audit.total}} 条记录 · 第 {{Math.floor(audit.offset/50)+1}} 页</p>
            <p v-for="row in audit.items" :key="row.id">#{{row.id}} · {{absTime(row.at)}} · {{row.staff?'员工':'客户'}} #{{row.actor}} · {{verbs[row.action]||row.action}} · {{({ok:'成功',denied:'无权限',conflict:'状态冲突'})[row.result]||row.result}}</p>
            <n-button size="tiny" v-if="audit.offset" @click="logs(audit.offset-50)">上一页</n-button>
            <n-button size="tiny" v-if="audit.offset+50<audit.total" @click="logs(audit.offset+50)">下一页</n-button>
          </template>
        </details>
        <div class="ops-line" v-if="item.actions.length && (staff || !invoiceDisabled)">
          <n-button v-for="a in item.actions" size="small" :disabled="busy" :key="a" @click="choose(a)"
            :type="(action||item.actions[0])===a?'primary':'default'">{{actionTitle(a)}}</n-button>
        </div>
        <p v-else class="console-section-note">当前阶段无需你操作。</p>
      </template>
      <form :class="composing?'ticket-compose':'ops-stack'" v-if="(staff || !invoiceDisabled) && (!item || (action && action!=='claim'))" @submit.prevent="submit" @paste="pasteImages">
        <div class="ops-stack">
        <template v-if="!item">
          <template v-if="composing">
            <label>工单主题<n-input v-model:value="form.title" :disabled="busy" maxlength="140"
              placeholder="用一句话描述遇到的问题" :input-props="{'aria-label':'工单主题'}"/></label>
            <label>问题分类<n-select v-model:value="form.category" :disabled="busy" :options="opts(topics)" aria-label="问题分类"/></label>
            <div class="ticket-description">
              <label>问题详情<n-input type="textarea" v-model:value="form.note" :disabled="busy" :rows="9" maxlength="3000"
                :input-props="{'aria-label':'问题详情'}" placeholder="请描述发生时间、模型、请求 ID、预期结果与实际报错。提交前请遮盖敏感信息。"/></label>
              <p>请勿上传密码、API 密钥、银行卡信息或私钥。</p>
            </div>
          </template>
          <template v-else-if="current==='invoice'">
            <div v-if="staff" class="ops-line">
              <n-input v-model:value="form.uid" placeholder="用户 ID" :disabled="busy"
                :input-props="{inputmode:'numeric','aria-label':'开票用户 ID'}" @update:value="basis=null;form.orders=[];feedback=''"
                @keydown.enter.prevent="checkBuyer"/>
              <n-button :disabled="!buyerId||busy" @click="checkBuyer">核对可开金额</n-button>
            </div>
            <p class="console-section-note">{{staff?'请核对用户 ID，勾选该用户的实付订单。':'仅可勾选本人实付订单。'}}按币种合并，同一订单开票和退款互斥。当前只生成测试票据，不能报销。</p>
            <div class="case-bills" v-if="basis">
              <n-checkbox-group v-model:value="form.orders" class="ops-stack">
                <n-checkbox v-for="o in basis.items" :key="o.id" :value="o.out_trade_no" :disabled="!o.billable">
                  {{o.out_trade_no}} · {{o.billable?o.billable+' '+o.unit:scopeLabel(o)}}</n-checkbox>
              </n-checkbox-group>
              <p v-if="!basis.items.some(o=>o.billable)">暂无可开票的实付订单</p>
            </div>
            <b v-if="invoiceTotal">申请合计 {{invoiceTotal}}</b>
          </template>
          <template v-else>
            <label>主题<n-input v-model:value="form.title" placeholder="简要说明问题" maxlength="140"/></label>
            <template v-if="current==='refund'">
              <label>退款范围<n-select v-model:value="form.order_no" @update:value="form.amount=null"
                :options="[{label:'未消费的实付余额',value:''},...(basis?.items||[]).filter(o=>o.kind==='recharge').map(o=>({label:o.out_trade_no+' · '+scopeLabel(o),value:o.out_trade_no}))]"/></label>
              <div class="ops-inset"><strong>可退上限 {{money(available)}}</strong>
                <p>仅退有原付款凭据的未消费充值。复核时重查消费、预占、冻结和开票，驳回释放冻结。</p>
                <p v-if="!available">如需核对入账，请提交客服工单。</p></div>
            </template>
            <label v-else-if="current==='dispute'">请求编号
              <n-input v-model:value="form.request_id" placeholder="从调用日志复制完整请求编号"/></label>
            <label v-if="!staff">期望结果<n-input v-model:value="form.expected" maxlength="600" placeholder="希望如何处理"/></label>
          </template>
        </template>
        <template v-else>
          <strong>{{actionTitle(action)}} {{internal?' · 说明仅内部可见':''}}</strong>
          <label v-if="action==='assign'">新处理人<n-select v-model:value="form.assignee" placeholder="选择员工" :options="item.team.filter(n=>n!==item.assignee).map(n=>({label:'员工 #'+n,value:n}))"/></label>
          <label v-if="action==='classify'">核实后分类<n-select v-model:value="form.topic" :options="opts(names)"/></label>
          <label v-if="action==='priority'">优先级<n-select v-model:value="form.priority" :options="opts(levels)"/></label>
          <label v-if="action==='draft'">退款依据<n-select v-model:value="form.policy" :options="opts(policy)"/></label>
          <p class="ops-inset" v-if="action==='submit'">确认按 {{money(item.decision.amount)}} 冻结并交由另一人复核。</p>
          <p class="ops-inset" v-if="action==='correct'">原结算保留。套餐内调用更正额度，余额调用只更正原非赠款扣费。</p>
          <p class="ops-inset" v-if="action==='close'">关闭后无法再补充消息。</p>
          <p class="ops-inset" v-if="action==='red'">红冲后将释放整张原票的开票依据。</p>
        </template>
        <label v-if="current==='invoice'&&(!item||action==='reissue')">个人抬头<n-input v-model:value="form.buyer" maxlength="100" placeholder="个人姓名"/></label>
        <label v-if="isAmount">{{current==='refund'?'退款':'更正'}}金额 · USD
          <n-input-number v-model:value="form.amount" :show-button="false" placeholder="请输入金额" :min="0" :precision="8"/></label>
        <label v-if="!composing">{{item?'处理说明':current==='invoice'?'备注（可选）':'原始说明'}}
          <n-input type="textarea" v-model:value="form.note" :rows="3" maxlength="3000"
            :placeholder="internal?'填写内部处理依据':'描述情况，请勿填写密码、完整密钥或银行卡号'"/></label>
        <n-checkbox v-if="!staff && !composing && !item && current!=='invoice' && list.can_notify" v-model:checked="form.notify">有新回复时提醒我（发送到已验证邮箱，仅含查看链接）</n-checkbox>
        <label v-if="fileAllowed&&staff">附件（可选） · TXT、PNG、JPG、PDF，最多 2 MB
          <input type="file" :key="action" accept=".png,.jpg,.jpeg,.txt,.pdf" @change="file=$event.target.files[0]"/></label>
        <div v-else-if="fileAllowed" class="ticket-attachments">
          图片附件
          <div class="ticket-drop" @dragover.prevent @drop.prevent="addImages($event.dataTransfer.files)">
            <input ref="picker" hidden type="file" multiple accept=".png,.jpg,.jpeg,.webp"
              @change="addImages($event.target.files);$event.target.value=''"/>
            <n-button size="small" secondary :disabled="busy||images.length>=5||!!file" @click="picker.click()">＋ 添加图片</n-button>
            <span>支持点击、粘贴或拖放，PNG / JPG / WebP，最多 5 张，每张 2 MB。</span>
            <div class="ticket-line" v-for="(f,i) in images" :key="i">
              <span>{{f.name}} · {{Math.ceil(f.size/1024)}} KB</span>
              <n-button text size="tiny" :disabled="busy" @click="images.splice(i,1)">移除</n-button>
            </div>
          </div>
          <details v-if="!images.length" class="ticket-related">
            <summary>改用文档附件</summary>
            <label>单个 TXT 或 PDF，最多 2 MB
              <input ref="docPicker" type="file" :disabled="busy" :key="action" accept=".txt,.pdf" @change="file=$event.target.files[0]||null"/></label>
            <n-button v-if="file" text :disabled="busy" @click="file=null;docPicker.value=''">移除文档</n-button>
          </details>
        </div>
        <p v-if="feedback" role="alert" class="case-error">{{feedback}}</p>
        <div class="ops-line case-bottom">
          <span v-if="composing" class="console-section-note">客服回复会显示在我的工单中。</span>
          <n-button v-else :disabled="busy" @click="item?action='':close()">取消</n-button>
          <n-button type="primary" attr-type="submit" :loading="busy"
            :disabled="!item&&current==='refund'&&!available">{{item?'确认'+actionTitle(action):composing?'提交工单':'确认提交'}}</n-button>
        </div>
        </div>
        <aside v-if="composing">
          <div class="ops-inset">
            <strong>提供这些，处理更高效</strong>
            <p>尽量附上请求 ID 与报错截图。退款申请由人工核对，提交工单不会自动改变余额。</p>
            <n-button v-if="form.category==='refund'&&createKinds.includes('refund')" text type="primary" size="small"
              @click="start('refund')">按充值订单申请退款</n-button>
          </div>
          <section>
            <strong>账户绑定邮箱</strong>
            <p>{{list.email||'尚未绑定已验证邮箱'}}</p>
            <n-checkbox v-if="list.can_notify" v-model:checked="form.notify" :disabled="busy">有新回复时发送邮件提醒</n-checkbox>
            <p v-else>请在工单列表查看最新回复。{{list.email?'当前未开启工单邮件提醒。':''}}</p>
          </section>
          <details class="ticket-related" :open="!!(form.order_no||form.request_id)">
            <summary>关联订单或请求</summary>
            <label>订单号<n-input v-model:value="form.order_no" :disabled="busy" placeholder="完整订单号" maxlength="180"/></label>
            <label>请求 ID<n-input v-model:value="form.request_id" :disabled="busy" placeholder="从调用日志复制" maxlength="180"/></label>
            <label>期望结果<n-input v-model:value="form.expected" :disabled="busy" placeholder="希望如何处理" maxlength="600"/></label>
          </details>
        </aside>
      </form>
      <p v-else-if="feedback" role="alert" class="case-error">{{feedback}}</p>
    </div>
  </component>
</div>
</div>`
  };
  window.BitService={Center};
})();

/* 站点设置、邮件与提示词审计。 */
(function () {
  "use strict";
  const {ref, computed, reactive, watch} = Vue;
  const {api, msg, qs, absTime, Load, useFetch} = window.BitPortal;
  const base = "/admin/site";
  const labels = {sent:"已发送", sending:"发送中", failed:"失败"};
  const fail = err => msg.error(err.message || String(err));
  function operation() {
    const busy = ref(false);
    async function work(fn) {
      if (busy.value) return;
      busy.value=true;
      try { await fn(); } catch (e) { fail(e); } finally { busy.value=false; }
    }
    return {busy,work};
  }
  const flags = {
    home:["开放官网","关闭后，根地址转至控制台登录页。"],
    company:["关于与联系","在官网展示已填写的主体和联系方式。"],
    plaza:["模型广场","控制登录后的模型广场入口。访客访问由「访客模型广场」控制。"],
    status:["渠道状态","控制登录后的渠道状态入口。关闭后，后台模型检测仍按原策略运行。"],
    orders:["订单管理","控制用户的订单管理入口。已付款订单仍会履约，支付返回后仍可核对结果。"],
    invite:["邀请返利","控制用户的邀请返利入口。返利规则与已发奖励保持不变。"],
    public_models:["访客模型广场","允许未登录访客浏览模型目录。"],
    model_prices:["展示模型广场价格","在卡片、列表和详情中展示普通价、长档、缓存单价并允许试算。"],
    prices_login:["登录后才能查看价格","关闭时访客也能查看价格并试算。登录后按用户的生效分组展示。"],
    public_status:["广场公开检测结果","允许访客在模型广场查看检测结果和服务公告。"],
    announcements:["公告展示","控制官网公告、登录提醒和站内铃铛。"],
    public_ranking:["官网用量榜","公开匿名用量和请求数，不显示账号或邮箱。"],
    leaderboard:["控制台用量榜","登录后可查看脱敏榜单与本人名次。"],
    playground:["在线体验","允许在控制台发起对话，关闭后仍可通过 API 调用。"],
    media:["生图游乐场","允许在控制台生成图片、视频和语音。"],
    teams:["团队","关闭后暂停团队管理、团队密钥调用和新席位购买，保留原成员与账单。"],
    checkin:["每日签到","允许用户签到领取奖励，关闭后保留已领取金额。"],
    probes:["模型巡检","允许定时和手动巡检，可能产生上游用量。"],
    recharge:["在线充值","仅控制新充值，既有订单仍可查单。"],
    redeem:["余额码兑换","允许持码用户将额度存入余额。"],
    invoices:["申请发票","控制新开和重开，历史票据仍可查询。"],
    purchases:["套餐购买与续费","控制新购、升级和续费，已生效权益保留。"]
  };
  const groups = list => list.map(g=>({value:g.id,label:g.name+" · #"+g.id}));
  const Mail = {
    props:["cfg","dirty","tab"],emits:["update:tab"],components:{Load},
    setup(props,{emit}){
      const tabs={send:"发送配置",reminders:"客户提醒",templates:"邮件模板",tests:"测试发信",alerts:"告警邮件记录",history:"全部发送历史"};
      const d=ref({}),draft=ref(null),raw=ref(""),page=ref(1),selected=ref("verify"),filter=ref(null);
      const test=reactive({to:"",template:"test",subject:"",body:""});
      const {busy,work}=operation();
      const mail = window.BitPortal.usePollingGet(30000, () => {
        if (props.tab === "alerts" && !busy.value) s.reload();
      });
      const s=useFetch(()=>mail.read(base+"/mail"+qs({offset:(page.value-1)*20,
          kind:props.tab==="tests"?"test":props.tab==="alerts"?"alert":filter.value})),data=>{
        if (data === undefined) return;
        d.value=data;
        if(!draft.value){draft.value=structuredClone(data.current);raw.value=data.current.recipients.join("\n");}
      });
      const options=computed(()=>Object.entries(d.value.names||{}).map(([value,label])=>({value,label})));
      const jump=n=>{page.value=n;s.reload();};
      watch(()=>props.tab,()=>{filter.value=null;jump(1);});
      const payload=computed(()=>draft.value&&({...draft.value,recipients:raw.value.split(/[,，\s]+/).filter(Boolean)}));
      const changed=computed(()=>!!draft.value && JSON.stringify(payload.value)!==JSON.stringify(d.value.current));
      window.BitPortal.useAdminDraftGuard(changed);
      const save=()=>work(async()=>{
        await api("PUT",base+"/mail",payload.value);
        // 让编辑表单和未保存提示共用读取接口返回的规范化模板。
        draft.value=null;
        await s.reload();
        msg.success("邮件设置已保存");
      });
      const retry=id=>work(async()=>{
        if(!confirm("确认使用当前设置重发这封邮件？"))return;
        try{await api("POST",base+"/mail/"+id+"/retry",{});msg.success("已提交重发");}finally{await s.reload();}
      });
      const send=()=>work(async()=>{
        try{await api("POST","/admin/mail/test",{...test,to:test.to.trim()});msg.success("已提交到邮件服务，请检查收件箱");}
        finally{page.value=1;await s.reload();}
      });
      function reset(){
        const k=selected.value;
        [draft.value.subjects[k],draft.value.bodies[k]]=d.value.templates[k];
      }
      const preview=v=>v.replace(/\{(site|code|link|minutes)\}/g,(_,k)=>({site:props.cfg.site_name,code:"123456",minutes:"10",link:"https://example.org/portal"})[k]);
      return {...s,absTime,labels,d,draft,raw,selected,tabs,busy,page,jump,save,retry,options,filter,test,send,preview,reset,changed,
        switchTab:k=>emit("update:tab",k)};
    },
    template:`<Load :loading="loading" :error="error" :on-retry="reload">
      <div class="ops-stack" v-if="draft">
        <RubberSegment class="console-tabs" label="邮件服务" :value="tab" :options="tabs" @update:value="switchTab"/>
        <MetricSection v-if="tab!=='templates'" label="邮件服务" :items="[
          {label:'邮件发送',icon:'mail',value:!cfg.mail_enabled?'已停用':cfg.mail_configured?'已配置':'待配置'},
          {label:'运营告警通知',icon:'bell',value:d.current.reminders.alert?'已开启':'已关闭'},
          {label:'告警收件人',icon:'users',value:d.current.recipients.length,unit:'人'},
          {label:'最近 100 封失败',icon:'alert',value:d.failed,unit:'封'}
        ]"/>
        <slot v-if="tab==='send'"/>
        <n-card size="small" title="客户提醒与运营告警" v-if="tab==='reminders'">
          <div class="config-toggle" v-for="(_,k) in draft.reminders"><div><strong>{{d.names[k]}}</strong>
            <p v-if="k==='login'">仅向已订阅登录提醒的用户发送。</p><p v-if="k==='alert'">告警通知发送至下方指定邮箱。</p></div>
            <n-switch :aria-label="d.names[k]" v-model:value="draft.reminders[k]"/></div>
          <label>告警收件人<n-input type="textarea" v-model:value="raw" placeholder="每行一个邮箱，最多 12 个"/></label>
        </n-card>
        <n-card size="small" v-if="tab==='templates'">
          <div class="mail-editor"><div class="ops-stack">
            <label>邮件场景<n-select v-model:value="selected" :options="options"/></label>
            <label>邮件主题<n-input v-model:value="draft.subjects[selected]" :maxlength="100"/></label>
            <label>正文<n-input type="textarea" v-model:value="draft.bodies[selected]" :rows="7" :maxlength="4000" show-count/></label>
            <div class="admin-split"><small>可用变量 {{[...new Set(['{site}',...(d.templates[selected].join(' ').match(/\\{\\w+\\}/g)||[])])].join(' ')}}</small>
              <n-button text @click="reset">恢复默认模板</n-button></div>
          </div><aside><small>邮件内容预览 · 示例数据</small><h3>{{preview(draft.subjects[selected])}}</h3><pre>{{preview(draft.bodies[selected])}}</pre></aside></div>
        </n-card>
        <div class="admin-split" v-if="tab==='templates'||tab==='reminders'">
          <span>{{changed?'提醒或模板有未保存修改':'当前配置已同步'}}</span>
          <n-space><n-button v-if="changed" @click="draft=null;reload()">放弃修改</n-button>
            <n-button type="primary" :disabled="!changed" :loading="busy" @click="save">保存提醒与模板</n-button></n-space>
        </div>
        <n-card v-if="tab==='tests'" size="small" title="测试发信">
          <form class="ops-stack" @submit.prevent="send">
            <div class="config-fields">
              <label>收件地址<n-input v-model:value="test.to" placeholder="name@example.com"/></label>
              <label>使用已保存的模板<n-select v-model:value="test.template" :options="options"/></label>
            </div>
            <n-input v-model:value="test.subject" placeholder="自定义主题，可选" :maxlength="100"/>
            <n-input type="textarea" :rows="3" v-model:value="test.body" placeholder="自定义测试正文，留空使用模板" :maxlength="4000"/>
            <div class="admin-split"><span>{{dirty||changed?'请先保存邮件配置和模板':!cfg.mail_configured?'请先配置并启用 SMTP':'验证码与重置链接使用示例数据。发送后请检查收件箱。'}}</span>
              <n-button type="primary" attr-type="submit" :disabled="!cfg.mail_configured||dirty||changed||!test.to.trim()" :loading="busy">发送测试邮件</n-button></div>
          </form>
        </n-card>
        <section v-if="['tests','alerts','history'].includes(tab)" class="admin-surface admin-list">
          <div class="admin-split"><b>{{tab==='tests'?'测试记录':tabs[tab]}} · {{d.total}}</b>
            <n-select v-if="tab==='history'" v-model:value="filter" :options="options" clearable placeholder="全部场景" @update:value="v=>{filter=v;jump(1)}" style="width:170px"/>
            <n-button size="small" @click="reload">刷新</n-button></div>
          <n-empty v-if="!d.total" description="暂无发送记录" style="padding:32px"/>
          <div v-for="r in d.history" :key="r.id" class="ops-row">
            <div><b>{{d.names[r.kind]}} · #{{r.id}}</b><p>{{absTime(r.updated_at)}}</p></div>
            <div>收件指纹 {{r.recipient}}<p>尝试 {{r.attempts}} 次</p></div>
            <n-tag :type="r.state==='failed'?'error':r.state==='sent'?'success':'default'">{{labels[r.state]}}</n-tag>
            <n-button size="small" v-if="r.retry" :loading="busy" @click="retry(r.id)">重发</n-button></div>
          <n-pagination v-if="d.total>20" :page="page" :item-count="d.total" :page-size="20" @update:page="jump"/>
        </section>
      </div>
    </Load>`
  };

  const Inspect = {
    components:{Load},props:["options"],
    setup(){
      const path=base+"/prompt-audit", d=ref({}), f=ref(null), tab=ref("config");
      const {busy,work}=operation(), detail=ref(null), panel=ref("summary"), sample=ref(null);
      const blank=()=>({q:"",endpoint:"",uid:null,gid:null,key_id:null,risk:null,decision:null,range:null});
      const form=ref(blank()), list=ref({items:[],total:0}), page=ref(1), selected=ref([]), applied=ref({});
      const changed=computed(()=>!!f.value && JSON.stringify(f.value)!==JSON.stringify(d.value.current));
      window.BitPortal.useAdminDraftGuard(changed);
      const load=useFetch(async()=>api("GET",path),v=>{d.value=v;f.value=structuredClone(v.current);});
      const refresh=()=>work(async()=>{const v=await api("GET",path);d.value.runtime=v.runtime;
        if(v.current.revision!==d.value.current.revision)msg.warning("配置已变更，请重新载入");});
      const save=()=>work(async()=>{
        const v=f.value;
        if(v.enabled&&Object.values(v.scanners).every(a=>a==="allow"))return msg.warning("请至少选择一条需要标记或判为严重的规则。");
        if(v.enabled&&!confirm("审计仅用本地规则匹配，不调用额外模型，也不保存提示词正文。"+
          (v.blocking?"命中严重规则的请求会在计费预占前被阻止。":"异步审计只记录结果，不阻止请求。")+"确认保存？"))return;
        await api("PUT",path,{...v,engine:"local",nodes:[]});
        await load.reload();msg.success("配置已同步");
      });
      const optionsOf=o=>Object.entries(o).map(([value,label])=>({value,label}));
      const decisions={pass:"通过",flag:"标记",critical:"严重"},risks={low:"低",medium:"中",high:"高",critical:"严重"};
      const lengthLabel=meta=>{
        // 旧记录仅从固定遮罩格式中取出字数，不回显预览内容。
        const value=meta?.chars??/^•{1,14} · (\d+) 字符$/.exec(meta?.preview)?.[1];
        return value!=null&&Number.isSafeInteger(Number(value))&&Number(value)>=0?Number(value)+" 字符":"字数未记录";
      };
      const categories=meta=>{
        const labels=(Array.isArray(meta?.categories)?meta.categories:[]).map(k=>d.value.scanners[k]).filter(Boolean);
        if(meta?.unknown)labels.push("未识别的分类");
        return labels.join("、")||(meta?.categories?.length===0?"未命中风险分类":"分类未记录");
      };
      const mode=computed(()=>!d.value.current?.enabled?"已关闭":d.value.current.blocking?"同步阻止":"异步记录");
      const engineLabel=meta=>meta?.engine==="local"?"本地规则":meta?.model||meta?.node||meta?.safety?"历史模型":"历史记录";
      const outcome=r=>{
        if(r.decision==="critical"){
          if(r.meta?.mode==="blocking")return "已阻止";
          if(r.meta?.mode==="async_audit")return "仅记录";
        }
        return decisions[r.decision]||"未记录";
      };
      const queue=computed(()=>d.value.runtime?.queue||{}), metrics=computed(()=>d.value.runtime?.metrics||{});
      const filters=computed(()=>{
        const {range,...fields}=form.value;
        if(range){fields.start=Math.floor(range[0]/1000);fields.end=Math.floor(range[1]/1000);}
        return Object.fromEntries(Object.entries(fields).filter(([,v])=>v!=null&&v!==""));
      });
      const pendingFilter=computed(()=>JSON.stringify(filters.value)!==JSON.stringify(applied.value));
      const scope=computed(()=>{
        if(!sample.value)return "";
        const {ids,filters:v}=sample.value;
        if(ids.length)return "选中事件 #"+ids.join("、#");
        return [decisions[v.decision],risks[v.risk],v.endpoint,v.gid&&"分组 #"+v.gid,v.uid&&"用户 #"+v.uid,
          v.key_id&&"密钥 #"+v.key_id,v.q&&"关键词「"+v.q+"」",v.start!=null&&absTime(v.start)+" 至 "+absTime(v.end)]
          .filter(Boolean).join(" · ") || "全部未过期事件";
      });
      const search=(n=1)=>work(async()=>{
        const args=filters.value;
        list.value=await api("GET",path+"/events?"+new URLSearchParams({...args,offset:(n-1)*20}));
        applied.value=args;page.value=n;selected.value=[];sample.value=null;
      });
      const show=r=>work(async()=>{
        const {meta,expires}=await api("GET",path+"/events/"+r.id);
        panel.value="summary";
        detail.value={...r,meta:meta||{},expires:expires??r.expires};
      });
      watch(form,()=>{sample.value=null;selected.value=[];},{deep:true});
      const erase=(filtered)=>work(async()=>{
        if(pendingFilter.value||(!filtered&&!selected.value.length))return;
        const body={ids:filtered?[]:selected.value, filters:applied.value};
        const preview=await api("POST",path+"/delete",body);
        if(!pendingFilter.value)sample.value={...preview,...body};
      });
      async function confirmDelete(){
        await work(async()=>{
          const {filters,ids,preview_id}=sample.value;
          const v=await api("POST",path+"/delete",{filters,ids,preview_id});
          sample.value=null;msg.success("已删除 "+v.deleted+" 条事件");
        });
        if(!sample.value)await search();
      }
      const switchTab=k=>{tab.value=k;if(k==="events")search();};
      const reset=()=>{form.value=blank();search();};
      const groupName=id=>d.value?.current && id?"#"+id:"—";
      return {...load,d,f,tab,save,switchTab,busy,refresh,changed,engineLabel,outcome,
        mode,queue,metrics,detail,panel,form,reset,optionsOf,decisions,risks,search,page,selected,show,sample,groupName,lengthLabel,categories,
        list,erase,confirmDelete,pendingFilter,scope,absTime,actions:optionsOf({allow:"忽略",warn:"标记",block:"严重"})};
    },
    template:`<Load :loading="loading" :error="error" :on-retry="reload">
      <div class="ops-stack guard" v-if="f">
        <div class="admin-split">
          <div class="ops-line"><span>审计视图</span>
            <RubberSegment class="admin-segments" label="审计视图" :value="tab" :options="{config:'配置',events:'事件'}" @update:value="switchTab"/>
          </div>
          <a class="admin-link-btn" href="#/admin?tab=settings">设置概览</a>
        </div>
        <template v-if="tab==='config'">
          <section class="console-panel ops-panel">
            <div class="guard-columns">
              <div class="ops-stack">
                <h3>本地审计</h3>
                <p>在本站匹配固定规则，不调用额外模型。审计只记录结果和请求标识等信息，不保存提示词正文。</p>
                <n-checkbox v-model:checked="f.enabled" @update:checked="v=>{if(!v) f.blocking=false}">启用提示词审计</n-checkbox>
                <n-checkbox v-model:checked="f.blocking" :disabled="!f.enabled">同步阻止严重风险</n-checkbox>
                <n-checkbox v-model:checked="f.latest" :disabled="!f.blocking">仅审最新输入和上一轮输出</n-checkbox>
                <n-checkbox v-model:checked="f.store_pass">记录通过事件</n-checkbox>
                <p v-if="f.blocking">命中严重规则时，网关在计费预占前阻止请求。其他请求照常转发。</p>
                <p v-else>异步审计只记录结果，不阻止请求。任务暂存在内存中，队列满时会跳过新任务，重启后未完成的任务会丢失。</p>
                <b>适用范围</b>
                <n-radio-group v-model:value="f.all_groups"><n-space><n-radio :value="true">全部分组</n-radio><n-radio :value="false">指定分组</n-radio></n-space></n-radio-group>
                <label v-if="!f.all_groups">适用分组（可多选）<n-select v-model:value="f.groups" multiple filterable :options="options" placeholder="搜索分组"/></label>
                <p>零留存用户和团队密钥跳过审计。</p>
                <label>事件保留时间（小时）<n-input-number v-model:value="f.hours" :min="1" :max="168" :precision="0"/></label>
                <template v-if="!f.blocking">
                  <label>异步并发数<n-input-number v-model:value="f.workers" :min="1" :max="16" :precision="0"/></label>
                  <label>内存队列容量（条）<n-input-number v-model:value="f.capacity" :min="1" :max="10000" :precision="0"/></label>
                </template>
              </div>
              <div>
                <h3>内置风险规则</h3>
                <p>忽略的规则不参与判定。多项命中时取最高等级。只有启用同步阻止，严重风险才会拦截请求。</p>
                <p>固定规则无法判断完整语境，建议先查看事件再决定是否同步阻止。</p>
                <div class="guard-rule" v-for="(name,k) in d.scanners" :key="k">
                  <div><span>{{name}}</span><small v-if="d.rule_hints?.[k]">{{d.rule_hints[k]}}</small></div>
                  <RubberSegment class="admin-segments" :label="name"><button type="button" v-for="a in actions" :key="a.value" :aria-pressed="f.scanners[k]===a.value" @click="f.scanners[k]=a.value">{{a.label}}</button></RubberSegment>
                </div>
              </div>
            </div>
            <details class="ops-detail guard-runtime"><summary>运行状态 · {{mode}} · 配置版本 v{{d.current.revision}}</summary>
              <p>活动任务 {{(queue.queued||0)+(queue.retry||0)+(queue.processing||0)}} / {{d.current.capacity}} · 并发 {{queue.processing||0}} / {{d.current.workers}}</p>
              <p>累计入队 {{metrics.enqueued||0}} · 已处理 {{metrics.processed||0}} · 失败 {{metrics.failed||0}} · 丢弃 {{metrics.dropped||0}}</p>
              <p>同步审计 {{metrics.total||0}} · 通过 {{metrics.pass||0}} · 标记 {{metrics.flag||0}} · 阻止 {{metrics.critical||0}}</p>
              <n-button size="small" :loading="busy" @click="refresh">刷新运行状态</n-button>
            </details>
          </section>
          <div class="admin-savebar guard-controls">
            <div>当前{{mode}} · {{changed?'有未保存的更改':'配置已同步'}}</div>
            <n-button secondary @click="reload" :disabled="busy">重新载入</n-button>
            <n-button type="primary" :loading="busy" @click="save" :disabled="!changed">保存配置</n-button>
          </div>
        </template>
        <section v-else class="console-panel ops-panel">
          <div class="admin-split"><h3>审计事件 · {{list.total}}</h3>
            <n-space><n-button :disabled="busy||pendingFilter||!selected.length" @click="erase(false)">删除选中项（{{selected.length}}）</n-button>
            <n-button type="error" ghost :disabled="busy||pendingFilter||!list.total" @click="erase(true)">按筛选删除</n-button></n-space></div>
          <p v-if="!d.current.store_pass">当前未开启“记录通过事件”，新通过的请求不记入列表。</p>
          <form @submit.prevent="search()" class="guard-filters">
            <n-select clearable placeholder="判定" v-model:value="form.decision" :options="optionsOf(decisions)"/>
            <n-select clearable placeholder="风险等级" v-model:value="form.risk" :options="optionsOf(risks)"/>
            <n-input v-model:value="form.endpoint" placeholder="入口路径" clearable/>
            <n-select clearable placeholder="分组" v-model:value="form.gid" :options="options" filterable/>
            <n-input-number v-model:value="form.uid" :min="1" :precision="0" placeholder="用户 ID" :show-button="false" clearable/>
            <n-input-number v-model:value="form.key_id" :min="1" :precision="0" placeholder="API Key ID" :show-button="false" clearable/>
            <n-input v-model:value="form.q" placeholder="模型、请求 ID、提示词哈希" clearable/>
            <n-date-picker v-model:value="form.range" type="datetimerange" clearable/>
            <n-space><n-button type="primary" attr-type="submit" :loading="busy">查询</n-button><n-button @click="reset">重置</n-button></n-space>
          </form>
          <p v-if="pendingFilter">筛选条件已修改，请点击查询后再选择或删除事件。</p>
          <n-empty v-if="!list.items.length" description="没有符合条件的事件" style="padding:42px"/>
          <template v-else>
            <n-checkbox :disabled="pendingFilter||busy" :checked="selected.length===list.items.length" @update:checked="v=>selected=v?list.items.map(r=>r.id):[]">选择当前页全部事件</n-checkbox>
            <n-checkbox-group v-model:value="selected" :disabled="pendingFilter||busy">
              <div class="guard-node" v-for="r in list.items" :key="r.id">
                <n-checkbox :value="r.id" :aria-label="'选择事件 '+r.id"/>
                <div><b>{{r.name||r.email||'#'+r.uid}}</b><small>{{r.name && r.email ? r.email : '用户 #'+r.uid}} · {{r.key_name||(r.key_id?'密钥 #'+r.key_id:'在线体验')}}</small></div>
                <div>{{r.model}}<small>{{r.endpoint}} · 分组 {{groupName(r.gid)}}</small></div>
                <div>{{outcome(r)}} · {{risks[r.risk]}}风险 · {{lengthLabel(r.meta)}}<small>{{engineLabel(r.meta)}} · {{categories(r.meta)}}</small></div>
                <div>{{absTime(r.at)}} <n-button size="small" @click="show(r)">详情</n-button></div>
              </div>
            </n-checkbox-group>
            <n-pagination v-if="list.total>20" :item-count="list.total" :page="page" :page-size="20" @update:page="search"/>
          </template>
        </section>
        <n-modal :show="!!detail" title="提示词审计事件详情" preset="card" @update:show="v=>{if(!v)detail=null}" style="width:min(760px,94vw)">
          <div v-if="detail" class="ops-stack guard-detail">
            <div class="ops-line"><span>详情视图</span>
              <RubberSegment class="admin-segments" label="事件详情视图" v-model:value="panel" :options="{summary:'审计摘要',risks:'具体风险',tech:'技术信息'}"/>
            </div>
            <template v-if="panel==='summary'">
              <b>事件 #{{detail.id}} · {{outcome(detail)}} · {{risks[detail.risk]}}风险 · {{categories(detail.meta)}}</b>
              <dl>
                <dt>检测方式</dt><dd>{{engineLabel(detail.meta)}}{{detail.meta.mode==='blocking'?' · 同步审计':detail.meta.mode==='async_audit'?' · 异步审计':''}}</dd>
                <dt>审计内容</dt><dd>{{lengthLabel(detail.meta)}} · 仅显示审计结果</dd>
                <dt>用户</dt><dd>#{{detail.uid}} {{detail.name}} {{detail.email}}</dd>
                <dt>调用来源</dt><dd>分组 {{groupName(detail.gid)}} · {{detail.key_id?'密钥 #'+detail.key_id:'在线体验'}} {{detail.key_name}}</dd>
                <dt>请求模型</dt><dd>{{detail.model}} · {{detail.endpoint}}</dd>
                <dt>发生时间</dt><dd>{{absTime(detail.at)}}</dd>
                <dt>到期时间</dt><dd>{{absTime(detail.expires)}}</dd>
              </dl>
            </template>
            <template v-if="panel==='risks'">
              <b>{{categories(detail.meta)}}</b>
              <p>{{engineLabel(detail.meta)}} · 判定为{{decisions[detail.decision]}}<template v-if="outcome(detail)!==decisions[detail.decision]"> · {{outcome(detail)}}</template></p>
              <p v-if="detail.meta.engine==='local'">仅保留规则分类，不保存匹配到的文本。</p>
              <p v-else-if="detail.meta.safety||detail.meta.score!=null">历史模型判定 {{detail.meta.safety||'—'}} · 分数 {{detail.meta.score??'—'}}</p>
            </template>
            <template v-if="panel==='tech'"><p>请求 ID · {{detail.rid}}</p><p>提示词哈希（SHA-256） · {{detail.digest}}</p>
              <p>{{engineLabel(detail.meta)}} · 配置版本 {{detail.meta.revision??'—'}} · 耗时 {{detail.meta.latency!=null?detail.meta.latency+' ms':'—'}}</p>
              <p v-if="detail.meta.engine!=='local'&&(detail.meta.node||detail.meta.model||detail.meta.chunks!=null)">历史节点 {{detail.meta.node||'—'}} · {{detail.meta.model||'—'}} · 分段数 {{detail.meta.chunks??'—'}}</p></template>
          </div>
        </n-modal>
        <n-modal :show="!!sample" title="删除审计事件？" preset="card" @update:show="v=>{if(!v)sample=null}" style="width:min(500px,94vw)">
          <div v-if="sample" class="ops-stack"><b>{{scope}}</b><p>将永久删除 {{sample.count}} 条事件。预览后产生的记录将保留。</p>
            <p>本次确认将于 {{absTime(sample.expires)}} 过期</p>
            <n-space justify="end"><n-button @click="sample=null">取消</n-button><n-button type="error" :disabled="!sample.count" @click="confirmDelete" :loading="busy">确认永久删除</n-button></n-space></div>
        </n-modal>
      </div>
    </Load>`
  };

  const Admin = {
    components:{Load,Inspect},
    props:["requestedSection"],
    setup(props){
      const tab=ref("publish"), d=ref({}), f=ref(null);
      const tabs={publish:"通用设置",inspect:"提示词审计"};
      const {busy,work}=operation();
      const s=useFetch(async()=>{
        d.value=await api("GET",base);
        f.value=JSON.parse(JSON.stringify(d.value.current));
      });
      const changed=computed(()=>!!f.value && JSON.stringify(f.value)!==JSON.stringify(d.value.current));
      window.BitPortal.useAdminDraftGuard(changed);
      Vue.watch(()=>props.requestedSection, key=>{
        tab.value=Object.hasOwn(tabs,key)?key:"publish";
      },{immediate:true});
      const discard=()=>{if(!changed.value||window.confirm("重新载入会放弃站点资料和功能开关的修改，确定继续吗？")) s.reload();};
      const diff=computed(()=>Object.keys(flags).filter(k=>f.value.features[k]!==d.value.current.features[k]));
      const save=()=>work(async()=>{
        await api("PUT",base,f.value);
        window.dispatchEvent(new Event("bitapi:site-changed"));
        await s.reload();
        msg.success("已发布站点资料与功能开关");
      });
      return {...s,tab,tabs,d,f,busy,save,discard,flags,changed,diff,absTime,groups};
    },
    template:`<Load :loading="loading" :error="error" :on-retry="reload">
      <div class="ops-stack governance" v-if="f">
        <header v-if="tab==='publish'" class="admin-split"><h2>{{tabs[tab]}}</h2><a class="admin-link-btn" href="#/admin?tab=settings">设置概览</a></header>
        <template v-if="tab==='publish'">
          <section class="console-panel ops-panel" v-if="tab==='publish'">
            <div class="ops-line"><h3>站点资料</h3><a class="console-text-link" v-if="d.current.features.home" href="/" target="_blank" rel="noopener">查看官网 ↗</a></div>
            <div class="ops-stack">
              <div class="sale-fields">
                <label>站点名称<n-input v-model:value="f.name" placeholder="站点名称" maxlength="64"/></label>
                <label>官网展示<n-select v-model:value="f.mode" :options="[{value:'standard',label:'完整首页'},{value:'compact',label:'精简首页'}]"/></label>
              </div>
              <label>首页介绍<n-input v-model:value="f.intro" type="textarea" :rows="2" maxlength="240" show-count placeholder="留空沿用默认介绍"/></label>
              <div class="sale-fields">
                <label>登记主体<n-input v-model:value="f.company" placeholder="机构或运营方名称" maxlength="140"/></label>
                <label>联系方式<n-input v-model:value="f.contact" placeholder="对外服务邮箱或电话" maxlength="180"/></label>
              </div>
              <n-checkbox v-model:checked="f.features.company">在官网展示关于与联系</n-checkbox>
              <div class="ops-inset"><b>{{f.name}}</b><p>{{f.intro||'使用默认首页介绍'}}</p>
                <p v-if="f.features.company">{{f.company}} {{f.contact}}</p>
                <p>精简首页隐藏品牌介绍、常见问题和底部推广区。站点名称同时用于登录页与控制台。</p></div>
            </div>
          </section>
          <section class="console-panel ops-panel">
            <div class="ops-line"><h3>当前版本 #{{d.current.revision}} · {{changed?'尚未发布':'已生效'}}</h3>
              <n-button secondary :disabled="busy" @click="discard">重新载入</n-button>
              <n-button type="primary" :loading="busy" :disabled="!changed||!f.name.trim()" @click="save">发布站点设置</n-button></div>
            <p>本次一并发布站点资料和开关。{{diff.length?'变更项为 '+diff.map(k=>flags[k][0]+(f.features[k]?'（开）':'（关）')).join('、'):'功能开关未变动。'}}</p>
          </section>
        </template>
        <Inspect v-if="tab==='inspect'" :options="groups(d.groups)"/>
      </div>
    </Load>`
  };
  window.BitGovernance={Admin,flags,Mail};
})();

/* 团队使用站点会话。成员密钥在原有密钥页管理，购买席位走报价与确认。 */
(function(){
  "use strict";
  const {ref,computed,watch,onMounted,onUnmounted}=Vue;
  const {Load,Ic,api,msg,copy,nf,absTime}=window.BitPortal;
  const money=x=>(x<0?"-$":"$")+Math.abs(Number(x||0)).toLocaleString("en-US",{maximumFractionDigits:8});
  const date=s=>new Date(s*1000).toLocaleDateString("sv-SE",{timeZone:"Asia/Shanghai"});
  const usageCard={
    components:{Ic,Load},props:["team"],
    setup(props){
      const period=ref(7), exclude=ref(false), busy=ref(true), error=ref(""), data=ref(null);
      const periods=[1,7,30,90].map(value=>({value,label:value===1?"今天":"最近 "+value+" 天"}));
      let serial=0;
      async function reload(){
        const id=++serial;
        busy.value=true; error.value="";
        try{
          const response=await api("GET","/teams/"+props.team.team_id+"/usage?days="+period.value+"&exclude_owner="+exclude.value);
          if(id===serial) data.value=response;
        }catch(e){if(id===serial)error.value=e.message;}
        finally{if(id===serial)busy.value=false;}
      }
      watch([period,exclude],reload);onMounted(reload);onUnmounted(()=>serial++);
      const charts=computed(()=>["days","models"].map(key=>{
        const rows=data.value?.[key]||[];
        return {title:key==="days"?"每日用量":"按模型统计用量",rows,peak:Math.max(1,...rows.map(r=>r.requests))};
      }));
      const members=computed(()=>props.team.members.filter(m=>!exclude.value||m.user_id!==props.team.owner_id)
        .map(m=>({id:m.id,name:m.name,user:m.user_id,...data.value?.members?.[m.id]})));
      return {period,periods,exclude,busy,error,data,reload,charts,members,nf,money};
    },
    template:`
    <section class="team-panel team-block">
      <div class="team-actions"><h2>{{team.owner?'团队用量':'我的团队用量'}}</h2>
        <n-select aria-label="统计时间" style="width:126px" size="small" v-model:value="period" :options="periods"/>
        <n-button text aria-label="刷新用量" @click="reload" :loading="busy"><Ic name="refresh" :size="17"/></n-button>
      </div>
      <p>{{team.owner?'统计团队密钥产生的消费，包括负责人余额和成员席位支付的请求。':'仅统计你通过本团队密钥发起的请求。'}}</p>
      <div class="team-toggle" v-if="team.owner"><label>排除团队负责人</label><n-switch aria-label="排除团队负责人" v-model:value="exclude" size="small"/></div>
      <Load :loading="busy" :error="error" :on-retry="reload">
        <template v-if="data">

          <MetricSection label="团队用量统计" :items="[
            {label:'累计消耗',icon:'coins',value:money(data.total.cost)},
            {label:'请求数',icon:'pulse',value:nf(data.total.requests)},
            {label:'输入 Tokens',icon:'arrowDown',value:nf(data.total.input_tokens)},
            {label:'输出 Tokens',icon:'arrowUp',value:nf(data.total.output_tokens)}
          ]"/>
          <section class="team-chart" v-for="g in charts" :key="g.title">
            <h3>{{g.title}}</h3><div v-if="!g.rows.length" class="team-blank">该时段没有用量</div>
            <div v-else class="team-bars">
              <div v-for="r in g.rows" :key="r.name">
                <strong>{{r.name}}</strong><span>{{nf(r.requests)}} 次请求</span>
                <div class="team-track"><i :style="{width:100*r.requests/g.peak+'%'}"></i></div>
                <span>输入 {{nf(r.input_tokens)}} · 输出 {{nf(r.output_tokens)}}</span><b>{{money(r.cost)}}</b>
              </div>
            </div>
          </section>
          <section v-if="team.owner" class="team-chart">
            <h3>当前成员用量</h3>
            <div v-if="!members.length" class="team-blank">没有符合条件的成员</div>
            <div class="team-table" v-else><table>
              <thead><tr><th>成员</th><th>请求数</th><th>输入 Tokens</th><th>输出 Tokens</th><th>累计消耗</th></tr></thead>
              <tbody><tr v-for="m in members" :key="m.id">
                <td>{{m.name}} · #{{m.user}}</td><td>{{nf(m.requests||0)}}</td>
                <td>{{nf(m.input_tokens||0)}}</td><td>{{nf(m.output_tokens||0)}}</td><td>{{money(m.cost)}}</td>
              </tr></tbody>
            </table></div>
          </section>
          <p>仅统计所选时段内已结算且保留日志的请求。{{team.owner?'团队合计包含已离开成员在任时的用量。':''}}</p>
        </template>
      </Load>
    </section>`
  };

  const Center={
    components:{Load,Ic,UsageCard:usageCard,Keys:window.BitPortalPages.Keys},
    setup(){
      const query=new URLSearchParams(location.hash.split("?")[1]||"");
      const token=query.get("invite"), current=ref(Number(query.get("team"))||0);
      const teams=ref([]),team=ref(null),error=ref(""),loading=ref(true);
      const action=ref(""),busy=ref(false),failed=ref(""),form=ref({}),target=ref(null),once=ref("");
      const agree=ref(null),products=ref([]),quote=ref(null),stamp=ref(0);
      const titles={create:"创建团队",rename:"重命名团队",invite:"邀请成员",joined:"加入团队",
        link:"保存邀请链接",limit:"分配额度",remove:"移除成员",
        revoke:"撤销邀请",dissolve:"解散团队",verify:"验证后解散团队",seat:"为成员购买套餐",pay:"确认购买席位"};
      const verbs={create:"创建团队",rename:"保存",invite:"创建邀请",dissolve:"继续验证",
        verify:"验证并解散",limit:"保存额度",remove:"确认移除",revoke:"撤销邀请",joined:"确认加入",seat:"核对价格",pay:"确认付款"};
      const expiry=[1,3,7,14,30].map(value=>({label:value+" 天",value}));
      const options=computed(()=>teams.value.map(t=>({label:t.name+"  #"+t.id,value:t.id})));
      const mine=computed(()=>team.value?.members.find(m=>m.id===team.value.member_id));
      const path=computed(()=>"/teams/"+current.value);
      const secret=computed(()=>action.value==="link");
      const eligible=computed(()=>(team.value?.members||[]).filter(m=>m.user_id!==team.value.owner_id&&!m.seat&&m.status==="active"));
      const seatOptions=computed(()=>eligible.value.map(m=>({label:m.name+" · 用户 #"+m.user_id,value:m.id})));
      const selectMember=id=>{target.value=eligible.value.find(m=>m.id===id);};
      const danger=computed(()=>["verify","dissolve","remove","revoke"].includes(action.value));
      const valid=computed(()=>{
        const f=form.value, op=action.value;
        if(["create","rename"].includes(op))return !!f.name?.trim();
        if(op==="invite")return f.kind==="register"||!!(f.username.trim()||f.email.trim());
        if(op==="limit")return Number.isFinite(f.amount)&&f.amount>=0;
        if(op==="dissolve")return f.name===team.value?.name;
        if(op==="verify")return !!f.password&&(!team.value?.has_totp||/^\d{6}$/.test(f.code));
        if(op==="seat")return !!f.product && !!target.value;
        return true;
      });
      let serial=0;
      const go=id=>{location.hash="#/orgs"+(id?"?team="+id:"");};
      const reset=()=>{
        action.value="";form.value={};once.value="";quote.value=null;
        failed.value="";target.value=null;
      };
      const close=()=>{if(busy.value)return;const joining=action.value==="joined";reset();if(joining)go(0);};
      watch(()=>window.BitSite.features.purchases, on=>{
        if(on===false && ["seat","pay"].includes(action.value)) reset();
      });
      const open=async(op,item=null)=>{
        reset();target.value=item;action.value=op;
        form.value={name:op==="rename"?team.value.name:"",amount:item?.allocation||0,kind:"register",
          username:"",email:"",days:1,code:"",password:"",product:null};
        if(op==="seat"){
          products.value=[];busy.value=true;
          try{
            const r=await api("GET","/subscriptions");
            products.value=r.products.map(p=>({label:p.name+" · 等级 "+p.spec.level+" · "+p.spec.months+" 个月 · "+money(p.spec.price),value:p.id}));
          }catch(e){failed.value=e.message;}finally{busy.value=false;}
        }
      };
      async function reload(){
        const id=++serial;loading.value=true;error.value="";
        try{
          const list=await api("GET","/teams");
          if(id!==serial)return;
          teams.value=list.items;
          if(!teams.value.some(t=>t.id===current.value))current.value=teams.value[0]?.id||0;
          const data=current.value?await api("GET",path.value):null;
          if(id!==serial)return;
          team.value=data;stamp.value++;
          if(token&&!agree.value){
            agree.value=await api("POST","/teams/invitation",{token});
            if(id===serial)open("joined");
          }
        }catch(e){if(id===serial)error.value=e.message;}finally{if(id===serial)loading.value=false;}
      }
      onMounted(reload);onUnmounted(()=>{serial++;reset();});
      const commit=async()=>{
        if(!valid.value||busy.value)return;
        const op=action.value,f=form.value,base=path.value,t=target.value;
        busy.value=true;failed.value="";
        try{
          if(op==="create"||op==="joined"){
            const r=op==="create"?await api("POST","/teams",{name:f.name.trim()}):await api("POST","/teams/join",{token});
            reset();go(r.id);return;
          }
          if(op==="rename")await api("PUT",base+"/name",{name:f.name.trim()});
          if(op==="invite"){
            const r=await api("POST",base+"/invites",{kind:f.kind,days:f.days,
              ...(f.kind==="existing"?{email:f.email.trim(),username:f.username.trim()}:{})});
            const route=f.kind==="register"?"register?next=orgs&":"orgs?";
            once.value=location.origin+"/portal#/"+route+"invite="+encodeURIComponent(r.invite_token);
            action.value="link";
          }

          if(op==="revoke")await api("POST",base+"/invites/"+t.id+"/revoke",{});
          if(op==="remove")await api("POST",base+"/members/"+t.id+"/remove",{});
          if(op==="limit")await api("PUT",base+"/members/"+t.id+"/allocation",{amount:f.amount});
          if(op==="dissolve"){action.value="verify";return;}
          if(op==="verify"){
            await api("POST",base+"/dissolve",{name:f.name,password:f.password,code:f.code});
            reset();team.value=null;current.value=0;
            msg.success("团队已解散");
            if(location.hash!=="#/orgs"){go(0);return;}
          }
          if(op==="seat"){
            const price=await api("POST","/checkout/quotes",{provider:"balance",kind:"purchase",seat_member_id:t.id,version_id:f.product});
            if(action.value!=="seat")return;
            quote.value=price;
            action.value="pay";return;
          }
          if(op==="pay"){
            await api("POST","/checkout/quotes/"+quote.value.quote_id+"/confirm",{});
            window.dispatchEvent(new Event("bitapi:balance-changed"));
            msg.success("成员席位已生效");
          }
          if(!secret.value)reset();
          await reload();
        }catch(e){failed.value=e.message;}
        finally{busy.value=false;}
      };
      return {seatOptions,selectMember,teams,team,options,current,mine,error,loading,action,form,failed,busy,once,agree,token,stamp,
        danger,secret,valid,titles,verbs,expiry,products,quote,target,go,open,close,commit,reload,copy,date,absTime,money};
    },
    template:`
<div class="team-center">
  <header class="team-actions"><h1>团队</h1>
    <n-select v-if="teams.length>1" aria-label="切换团队" :options="options" :value="current" @update:value="go" style="width:min(230px,55vw)"/>
    <n-button v-if="team" size="small" round secondary @click="open('create')">新建团队</n-button>
    <n-button v-if="token&&error" @click="go(0)">返回我的团队</n-button>
  </header>
  <Load :loading="loading" :error="error" :on-retry="reload">
    <div class="team-stack" v-if="team">
      <section class="team-panel">
        <header>
          <div class="team-actions"><h2>{{team.name}}</h2><span class="team-chip">生效</span></div>
          <div class="team-actions team-info">
            <b class="team-role">{{team.owner?'团队负责人':'团队成员'}}</b>
            <span><Ic name="users" :size="15"/>成员 {{team.count}}</span><span>已加入 {{date(team.joined)}}</span>
          </div>
        </header>

        <MetricSection class="team-overview" label="团队账户" :items="[
          {label:'团队 ID',icon:'users',value:'#'+team.team_id},
          {label:'成员资格 ID',icon:'user',value:'#'+team.member_id},
          {label:team.owner?'团队负责人余额':'累计分配额度',icon:'wallet',value:money(team.owner?team.balance:mine.allocation)},
          {label:team.owner?'已分配未用':'当前可用额度',icon:'coins',value:money(team.owner?team.unspent:Math.max(0,mine.allocation-mine.spent-mine.reserved))}
        ]"/>
      </section>
      <section class="team-panel team-block">
        <h2><Ic name="wallet" :size="17"/>团队负责人余额</h2>

        <p v-if="team.owner">无席位的成员使用团队密钥时，从你的个人账户余额扣款。个人套餐不共享。</p>
        <p v-else-if="mine.seat">当前使用 {{mine.seat.name}} 席位，额度用完后停止调用。</p>
        <p v-else>使用团队密钥时，由负责人分配额度{{ $site.features.purchases!==false?'或购买席位':'' }}。</p>
        <div v-if="team.owner" class="team-actions">
          <n-button v-if="$site.features.purchases!==false" type="primary" size="small" @click="open('seat')">为成员购买订阅套餐</n-button>
          <a v-if="$site.features.recharge!==false" href="#/recharge" class="team-link">为负责人充值 <Ic name="chevronRight" :size="14"/></a>
        </div>
      </section>
      <Keys :key="'keys-'+current" :team-id="current" :team-name="team.name"/>
      <UsageCard :key="stamp" :team="team"/>
      <template v-if="team.owner">
        <div class="team-actions team-manage">
          <n-button round size="small" @click="open('rename')">重命名团队</n-button>
          <n-button round size="small" type="primary" @click="open('invite')">邀请成员</n-button>
          <n-button round size="small" type="error" ghost @click="open('dissolve')">解散团队</n-button>
        </div>
        <section class="team-panel">
          <header><div class="team-actions"><h2>成员</h2><n-button text class="team-refresh" aria-label="刷新成员" @click="reload"><Ic name="refresh" :size="16"/></n-button></div>
            <p>成员额度按累计金额限制，所有团队密钥共用。负责人行仅可查看。</p></header>
          <div class="team-table"><table><thead><tr><th>用户</th><th>角色</th><th>状态</th><th>套餐</th><th>分配额度</th><th>已加入</th><th>操作</th></tr></thead>
          <tbody><tr v-for="m in team.members" :key="m.id">
            <td><b>{{m.name}}</b><p>用户 #{{m.user_id}} · 成员资格 #{{m.id}}</p></td>
            <td><span class="team-role">{{m.user_id===team.owner_id?'团队负责人':'团队成员'}}</span></td>
            <td><span class="team-chip">{{m.status==='active'?'生效':'已停用'}}</span></td>
            <td>{{m.seat?.name||'—'}}<p v-if="m.seat">{{date(m.seat.ends_at)}} 到期</p></td>
            <td><template v-if="m.user_id!==team.owner_id">{{money(m.allocation)}}<p>已用 {{money(m.spent)}} · 预占 {{money(m.reserved)}}</p></template><template v-else>—</template></td>
            <td>{{date(m.joined)}}</td><td>
              <span v-if="m.user_id===team.owner_id">负责人</span>
              <div v-else class="team-actions">
                <n-button text type="primary" @click="open('limit',m)">分配额度</n-button>
                <n-button text type="primary" v-if="!m.seat && m.status==='active' && $site.features.purchases!==false" @click="open('seat',m)">购买套餐</n-button>
                <n-button text type="error" @click="open('remove',m)">移除</n-button>
              </div>
            </td>
          </tr></tbody></table></div>
        </section>
        <section class="team-panel">
          <header><h2>邀请</h2><p>当前与历史邀请。原始链接仅在创建后显示一次。</p></header>
          <div v-if="!team.invites.length" class="team-blank">暂无邀请</div>
          <div class="team-table" v-else><table><thead><tr><th>邀请</th><th>对象</th><th>状态</th><th>有效期至</th><th>操作</th></tr></thead>
            <tbody><tr v-for="i in team.invites" :key="i.id"><td>#{{i.id}}</td><td>{{i.recipient?'用户 #'+i.recipient:'注册链接'}}</td>
              <td>{{i.status}}{{i.accepted_by?' · 用户 #'+i.accepted_by:''}}</td><td>{{absTime(i.expires)}}</td>
              <td><n-button text v-if="i.status==='待接受'" type="error" @click="open('revoke',i)">撤销</n-button><span v-else>—</span></td></tr>
            </tbody></table></div>
        </section>
      </template>
    </div>
    <div class="team-panel team-start" v-else>
      <Ic name="users" :size="34"/><h2>创建你的团队</h2>
      <p>邀请成员共用余额，按成员分配额度{{ $site.features.purchases!==false?'或购买套餐':'' }}。已有邀请链接可以直接打开加入。</p>
      <n-button type="primary" round @click="open('create')">创建团队</n-button>
    </div>
  </Load>
  <n-modal :show="!!action" preset="card" :title="titles[action]" class="team-modal"
     :mask-closable="!busy&&!secret" :close-on-esc="!busy" :closable="!busy" @update:show="v=>{if(!v)close()}">
    <div class="team-form">
      <template v-if="['create','rename'].includes(action)">
        <p v-if="action==='create'">你将成为团队负责人，使用个人账户余额为团队调用付费。新成员默认无额度。</p>
        <p v-else>为你的团队选择一个新名称，1 至 64 个字符。</p>
        <label>团队名称<n-input v-model:value="form.name" maxlength="64" :disabled="busy" placeholder="输入名称"/></label>
      </template>
      <template v-if="action==='joined'">
        <p>确认加入「{{agree?.name}}」后，可创建团队密钥。个人资产和密钥保持原状。</p>
      </template>
      <template v-if="action==='invite'">
        <p>生成一次性邀请链接。请将链接发送给受邀人。</p>
        <b>邀请类型</b><RubberSegment class="art-segments" label="邀请类型" v-model:value="form.kind" :options="{register:'注册链接',existing:'已有用户'}"/>
        <template v-if="form.kind==='existing'">
          <label>用户名<n-input v-model:value="form.username" placeholder="用户名"/></label>
          <label>邮箱<n-input v-model:value="form.email" placeholder="name@example.com"/></label>
        </template>
        <label>剩余到期时间<n-select v-model:value="form.days" :options="expiry"/></label>
        <p>新成员默认无额度。分配额度后才能使用你的余额。<template v-if="$site.features.purchases!==false">为成员购买的套餐可立即使用。</template></p>
        <p v-if="form.kind==='register'">仅适用于新注册的账号，仍须满足站点的注册条件。</p>
        <p v-if="!valid" class="team-error">请为已有用户提供用户名或邮箱。</p>
      </template>
      <template v-if="secret">
        <p>邀请链接仅显示一次，请立即复制。</p>
        <code>{{once}}</code><n-button secondary @click="copy(once,'已复制')">复制链接</n-button>
      </template>
      <template v-if="action==='limit'">
        <p>为 {{target.name}} 设置累计额度。额度不划走资金，实际调用还受可用余额限制。设为 0 可停止新的余额扣费调用。</p>
        <label>累计额度（美元）<n-input-number v-model:value="form.amount" :min="0" :show-button="false" :precision="8"/></label>
        <p>已用 {{money(target.spent)}}，预占 {{money(target.reserved)}}。</p>
      </template>
      <template v-if="action==='seat'">
        <template v-if="seatOptions.length">
          <label>套餐使用人<n-select filterable placeholder="选择团队成员" :options="seatOptions" :value="target?.id" @update:value="selectMember"/></label>
          <label v-if="products.length">订阅套餐<n-select placeholder="选择套餐" :options="products" v-model:value="form.product"/></label>
          <p v-else-if="!busy&&!failed">暂无在售套餐。</p>
          <p>从负责人余额余额支付，成员使用团队密钥时优先消耗该席位。席位额度用完后停止调用。</p>
        </template>
        <template v-else><p>暂时没有可购买席位的成员。仅可为已加入、状态正常且没有席位的其他成员购买。</p>
          <n-button text type="primary" @click="open('invite')">邀请成员</n-button></template>
      </template>
      <template v-if="action==='pay'">
        <p>成员 {{target.name}}（#{{target.user_id}}）将获得「{{quote.name}}」，你的余额将扣除 {{money(quote.amount)}}。离开团队后，套餐仍归该成员。</p>
      </template>
      <p v-if="action==='remove'">移除 {{target.name}} 后，该成员的团队密钥立即失效。个人套餐和历史账单保留。</p>
      <p v-if="action==='revoke'">确认撤销邀请 #{{target.id}}？原链接将失效。</p>
      <template v-if="action==='dissolve'">
        <p>解散「{{team?.name}}」将撤销待处理邀请、结束所有成员资格并停用团队密钥。已发起的调用仍按原规则结算，个人账户余额和已购套餐保留。此操作无法撤销。</p>
        <label>输入「{{team?.name}}」以确认<n-input v-model:value="form.name" placeholder="完整团队名称"/></label>
      </template>
      <template v-if="action==='verify'">
        <p>解散「{{team?.name}}」后无法撤销，请验证身份后继续。</p>
        <label>密码<n-input type="password" v-model:value="form.password" placeholder="登录密码" :input-props="{autocomplete:'current-password'}"/></label>
        <label v-if="team?.has_totp">动态验证码<n-input v-model:value="form.code" maxlength="6" placeholder="6 位动态验证码"/></label>
      </template>
      <p class="team-error" v-if="failed" role="alert">{{failed}}</p>
    </div>
    <template #footer><div class="team-actions team-manage">
      <n-button round :disabled="busy" @click="close">{{secret?'完成':'取消'}}</n-button>
      <n-button round v-if="!secret" :type="danger?'error':'primary'" :disabled="!valid" :loading="busy" @click="commit">{{verbs[action]}}</n-button>
    </div></template>
  </n-modal>
</div>`
  };
  window.BitTeams={Center};
})();
