// 两类日志共用查询状态、指标、列和窄屏记录。筛选条件和详情由原页面提供。
(function () {
  "use strict";
  const { computed, h, ref } = Vue;
  const P = window.BitPortal;
  const { nf, usageAmount, usageHint, absTime, Ic } = P;

  const UsageSummary = {
    props:["totals","site","error"],
    setup(props, {expose}) {
      // 个人累计缓存率与概览的模型缓存统计同源，不能拿当页明细推算。
      const cache = ref(null);
      if (!props.site) {
        const { reload } = P.useFetch(async () => {
          const data = await P.api("GET", "/usage/cache?range=all", undefined, {timeout:20000}).catch(() => null);
          return data?.summary?.cache_rate;
        }, value => { cache.value = value; });
        expose({refresh:reload});
      }
      const cards = computed(() => {
        const t = props.totals;
        const known = !props.error && t.requests != null;
        const site = props.site;
        const rate = site ? (site.inputs && site.reads != null ? site.reads * 100 / site.inputs : null) : cache.value;
        return [
          {label:"总请求数", icon:"pulse", value:known ? nf(t.requests) : "—",
            hint:known ? "所选范围内长上下文 " + nf(t.long) + " 次，未正常结束 " + nf(t.failed) + " 次" : ""},
          {label:"总 Token", icon:"layers", value:known ? nf(t.tokens) : "—",
            hint:known ? "输入 " + nf(t.input_tokens) + " · 输出 " + nf(t.output_tokens) + " · " + P.cacheSummary(t).note : ""},
          {label:"计量费用", icon:"coins", value:known ? usageAmount(t.actual_cost) : "—",
            hint:"按查询条件汇总，实际扣款请查看余额流水。"},
          {label:"平均耗时", icon:"clock", value:known && t.duration_samples ? (t.avg_ms / 1000).toFixed(2) + " s" : "—",
            hint:known ? "有效耗时 " + nf(t.duration_samples) + " 条 · " + (t.frt_ms == null ? "无首字记录" :
              "平均首字 " + (t.frt_ms / 1000).toFixed(2) + " s（" + nf(t.frt_samples) + " 条）") : ""},
          {label:site ? "全站缓存读取占比" : "累计缓存率", icon:"database",
            value:rate == null ? "—" : rate.toFixed(site ? 2 : 1) + "%",
            hint:site ? "全站累计缓存读取量占全部输入的比例" : "个人累计缓存读写合计占总输入的比例，不随筛选变化。"},
        ];
      });
      return {cards};
    },
    template:`<MetricGrid class="usage-summary" :items="cards" label="调用统计"/>`,
  };

  const isRecord = value => value && typeof value === "object" && !Array.isArray(value);
  const logIds = ["id", "user_id", "api_key_id", "ledger_id", "upstream_account_id"];
  const checkinField = col => ["email", "remark", "t"].includes(col.key);

  P.UI.checkUsagePage = (usage, site, limit, offset) => {
    const records = site ? usage?.logs : usage?.recent;
    const models = usage?.summary?.by_model;
    const count = site ? usage?.checkin_count ?? 0 : 0;
    if (!Number.isSafeInteger(usage?.total) || usage.total < 0 ||
        !Number.isSafeInteger(count) || count < 0 || count > usage.total ||
        usage.limit !== limit || usage.offset !== offset || usage.totals?.requests !== usage.total - count ||
        !Array.isArray(records) ||
        records?.length !== Math.min(limit, Math.max(0, usage.total - offset)) ||
        (!site && (!Array.isArray(models) ||
          models.some(m => !isRecord(m) || (m.model !== null && typeof m.model !== "string"))))) {
      throw new Error("调用记录响应不完整，请重试");
    }
    // 签到和调用各有自己的编号空间。仅前者使用带前缀的行键。
    const checkins = records.filter(r => r?.record_type === "checkin");
    const calls = checkins.length ? records.filter(r => r?.record_type !== "checkin") : records;
    P.restoreRowIds(checkins, ["user_id", "ledger_id"]);
    if (checkins.length > count || calls.length > usage.totals.requests ||
        checkins.some(r => r.user_id == null || r.ledger_id == null || r.id !== "checkin:" + r.ledger_id ||
          !Number.isFinite(r.ledger_amount) || !Number.isFinite(r.created_at))) {
      throw new Error("签到记录响应不完整，请重试");
    }
    P.restoreRowIds(calls, logIds);
    for (const row of calls) {
      const snapshot = row.pricing_snapshot;
      if (typeof snapshot?.group_id === "number") P.restoreRecordIds(snapshot, ["group_id"]);
    }
    return usage;
  };

  // 输入可能还在防抖，重查期间也会保留旧行。只有 useFetch 接受的最新结果可操作。
  P.UI.useUsageQuery = ({ site = false, params, rows, total, validate, apply, position }) => {
    const endpoint = site ? "/admin/usage" : "/usage";
    const page = ref(position?.page ?? 1), pageSize = ref(position?.size ?? (site ? 50 : 20)), detail = ref(null);
    const submitted = Vue.shallowRef(null), completed = Vue.shallowRef(null), checkinCount = ref(0);
    let active, keyRequest;
    const { currentSession } = P.usePageSession(() => {
      active?.controller.abort();
      keyRequest?.controller.abort();
      completed.value = null;
      detail.value = null;
      rows.value = [];
      total.value = 0;
      checkinCount.value = 0;
    });
    const submittedRid = computed(() => submitted.value?.request_id ?? "");
    // 日志筛选用空值表示全部，"all" 可以是实际的模型名、关键词或请求 ID。
    const encode = filters => P.qs(filters, { keepAll: true });
    const submittedQuery = computed(() => submitted.value && encode(submitted.value));
    const pending = computed(() => encode(params()) !== submittedQuery.value);
    function acceptFilters() {
      const values = params();
      const problem = validate?.(values);
      if (problem) return problem;
      submitted.value = values;
    }

    // 防抖和回车可能落在同一次查询内。只合并当前在途的同一页，不缓存已完成的请求。
    function start(path) {
      const controller = new AbortController();
      const request = P.api("GET", path, undefined, {
        signal: controller.signal, timeout: 20000, timeoutMessage: "调用记录查询超时，请重试",
      });
      return { controller, request };
    }
    function fetchKeys(signal) {
      if (!keyRequest) {
        const keys = start("/keys?view=usage");
        keyRequest = keys;
        keys.request = keys.request.then(data => {
          P.keyRecords(data);
          return data;
        }).finally(() => { if (keyRequest === keys) keyRequest = null; });
      }
      // 旧页退出等待后即可释放已收到的日志，新页继续等同一份密钥列表。
      return new Promise((resolve, reject) => {
        const cancel = () => reject(signal.reason || new Error("查询已取消"));
        signal.addEventListener("abort", cancel, { once: true });
        keyRequest.request.then(resolve, reject).finally(() => signal.removeEventListener("abort", cancel));
      });
    }
    function fetchPage(search, limit, offset) {
      if (active?.search === search) return active.request;
      // 翻页只替换日志请求，复用尚在加载的密钥。当前查询失败后重试要有完整的时间预算。
      active?.controller.abort();
      const batch = start(endpoint + search);
      active = batch;
      batch.search = search;
      const logs = batch.request.then(data => P.UI.checkUsagePage(data, site, limit, offset));
      batch.request = Promise.all([logs, site ? null : fetchKeys(batch.controller.signal)]).catch(error => {
        batch.controller.abort();
        if (active === batch) {
          keyRequest?.controller.abort();
          keyRequest = null;
          currentSession();
        }
        throw error;
      }).finally(() => {
        if (active === batch) active = null;
      });
      return batch.request;
    }
    const state = P.useFetch(async () => {
      if (!currentSession()) return null;
      if (!submitted.value) {
        const problem = acceptFilters();
        if (problem) throw new Error(problem);
      }
      const filters = submitted.value, limit = pageSize.value, offset = (page.value - 1) * limit;
      const search = encode({ ...filters, limit, offset });
      const [usage, keys] = await fetchPage(search, limit, offset);
      return { filters, usage, keys };
    }, result => {
      if (!result || !currentSession()) return;
      const { filters, usage, keys } = result;
      apply(usage, keys, filters);
      total.value = usage.total;
      checkinCount.value = site ? usage.checkin_count ?? 0 : 0;
      completed.value = filters;
    });
    const query = () => {
      if (!currentSession()) return;
      const problem = acceptFilters();
      if (problem) return P.msg.warning(problem);
      page.value = 1;
      return state.reload();
    };
    // 个人页自动提交筛选。刷新、重试或翻页先于防抖触发时，直接查新条件的第一页。
    const reload = () => pending.value && (!site || state.error.value) ? query() : state.reload();
    const jump = n => { page.value = n; return reload(); };
    const resize = n => { pageSize.value = n; return jump(1); };
    const ready = computed(() => !state.loading.value && !state.error.value &&
      !pending.value && completed.value === submitted.value);
    Vue.watch(ready, ok => { if (!ok) detail.value = null; }, { flush: "sync" });
    const exactMatch = computed(() => {
      if (!ready.value || total.value !== 1) return null;
      const rid = completed.value.request_id;
      return rid && rows.value[0]?.rid === rid ? rows.value[0] : null;
    });
    const canUse = row => currentSession() && ready.value && !row?.checkin && rows.value.includes(row);
    const openDetail = row => {
      if (canUse(row)) detail.value = row;
    };
    const copyId = (row, upstream = false) => {
      const value = upstream ? row?.upstreamRid : row?.rid;
      const title = upstream ? "上游 ID" : "请求 ID";
      if (value) return P.copy(String(value), "已复制" + title, () => canUse(row));
      if (canUse(row)) P.msg.warning("该记录没有" + title);
    };
    const exporting = ref(false);
    const exportDisabled = computed(() => !ready.value || exporting.value ||
      (site && total.value === checkinCount.value));
    const exportCsv = async () => {
      if (!currentSession() || exportDisabled.value) return;
      // 查询归页面所有，已经发起的下载可以跨页完成，但不能跨会话。
      const signal = P.sessionSignal(), owns = P.captureSession();
      exporting.value = true;
      try {
        const { include_checkins, ...callFilters } = completed.value;
        const url = endpoint + "/export.csv" + encode(callFilters);
        await P.download(url, site ? "site-usage.csv" : "usage.csv", { signal });
        if (!signal.aborted && owns()) P.msg.success("已按点击导出时的筛选条件生成 CSV，单次最多 10,000 条");
      } catch (e) {
        if (!signal.aborted && owns()) P.msg.error(e.message);
      } finally {
        exporting.value = false;
      }
    };
    return { ...state, reload, page, pageSize, jump, resize, query, submittedRid, pending, ready, checkinCount,
      detail, exactMatch, openDetail, copyId, copyRid: () => copyId(detail.value),
      copyUpstream: () => copyId(detail.value, true), exporting, exportDisabled, exportCsv };
  };

  const originalRow = P.normUsage, originalColumns = P.usageColumns;
  P.normUsage = (row, names) => {
    const s = row.pricing_snapshot || {};
    const normalized = originalRow(row,names);
    // 报表仅把缺失值和 done 视为正常结束。历史空字符串仍计入异常。
    if (s.end_reason === "") {
      const reason = s.failure_reason || "历史记录未注明异常原因";
      Object.assign(normalized, {ok:false, end:"", reason,
        failure:[normalized.status,reason].filter(Boolean).join(" · "),
        fallbackFirst:false, frt:normalized.fallbackFirst ? null : normalized.frt});
    }
    return {...normalized, effort:s.reasoning_effort, endpoint:s.endpoint,
      upstreamEndpoint:s.upstream_endpoint, upstreamRid:s.upstream_request_id, upstreamStatus:s.upstream_http_status, agent:s.user_agent,
      resolution:s.resolution, group:s.group_name || (s.group_id != null ? "#"+s.group_id : null)};
  };
  const badge = (text,tone) => h("span",{class:["usage-badge",tone]},text);
  function idButton(value, title, onClick, ready) {
    if (!value) return "—";
    const id=String(value);
    return h("button",{type:"button",class:"log-id",title:id,"aria-label":"复制"+title+" "+id,
      onClick, disabled:ready.value === false},[
      h("span",id.length>15?id.slice(0,7)+"…"+id.slice(-4):id),P.ic("copy",14),
    ]);
  }
  function endpoint(label,path) {
    return h("span",{class:"log-path"},[h("span",label),h("span",{title:path||"",class:"usage-ellipsis"},path||"—")]);
  }
  P.usageColumns = (open,user,ready,copyId,withCheckins=false) => {
    const c=Object.fromEntries(originalColumns(open,user).map(col=>[col.key,col]));
    const showDetail = c.detail.render;
    c.detail.render = row => ready?.value === false ? "—" : showDetail(row);
    const policy={balance:"余额",subscription:"套餐",free:"免费",quota:"额度"};
    const tokens=c.i.render;
    Object.assign(c.i,{title:"Token",width:162,render:r=>r.resolution?P.stack(r.units+" 张",r.resolution):tokens(r)});
    Object.assign(c.ms,{title:"延迟",width:110});
    c.key.width=116;
    Object.assign(c.cost,{title:"费用",width:110});
    Object.assign(c.model,{width:184,render:r=>usageHint(r.model,h("span",{class:"usage-ellipsis"},r.model),{class:"usage-model-name"})});
    Object.assign(c.t,{width:106,render:r=>h("span",{class:"usage-date"},absTime(r.t).replace(" ","\n"))});
    Object.assign(c.mode,{title:"计费模式",width:90,align:"left",render:r=>usageHint(
      r.mode==="unmetered"?"未计量，不扣费":(P.POLICY[r.policy]||r.policy||"未记录策略")+" · "+(P.MODE[r.mode]||r.mode)+(r.tier==="long"?" · 长上下文":""),
      badge(policy[r.policy]||P.MODE[r.mode]||r.mode,"billing"))});
    if(user) Object.assign(c.email,{title:"用户 / ID",width:162,render:r=>P.stack(
      h("button",{class:"admin-identity",onClick:()=>user(r),title:r.email},(r.display||r.email.split("@")[0])+" #"+r.userId),r.email)});
    const columns = [
      ...(user?[c.email]:[]),
      ...(withCheckins?[{title:"备注信息",key:"remark",width:144,render:r=>r.checkin
        ? P.stack("用户签到", h("strong",{style:{color:"var(--console-positive)"}},(r.reward>0?"+":"")+usageAmount(r.reward)))
        : "—"}]:[]),
      c.key, c.model, c.end,
      ...(user?[{title:"上游账号 / 渠道",key:"channel",width:146,render:r=>P.stack(r.accountName,r.channel||"—")}]:[]),
      c.i,c.ms,c.cost,
      {title:"分组",key:"group",width:90,render:r=>r.group?usageHint(r.group,badge(r.group,"group")):"—"},
      {title:"类型",key:"stream",width:80,render:r=>badge(r.stream?"流式":"非流式","stream")},
      c.t,
      {title:"端点",key:"endpoint",width:202,render:r=>h("span",{class:"log-paths"},[
        endpoint("入站",r.endpoint),endpoint("上游",r.upstreamEndpoint)])},
      {title:"请求 ID",key:"request_id",width:164,render:r=>idButton(r.rid,"请求 ID",()=>copyId(r),ready)},
      ...(user?[{title:"上游 ID",key:"upstream_request_id",width:164,render:r=>idButton(r.upstreamRid,"上游 ID",()=>copyId(r,true),ready)}]:[]),
      c.ip,{title:"User-Agent",key:"user_agent",width:235,render:r=>h("span",{class:"log-agent",title:r.agent||""},r.agent||"—")},
      {title:"推理强度",key:"effort",width:94,render:r=>r.effort||"—"},c.mode,c.detail,
    ];
    if (!withCheckins) return columns;
    return columns.map(col=>checkinField(col) ? col : {
      ...col,render:r=>r.checkin ? "—" : col.render(r),
    });
  };

  // Keep just field keys and sizes in this browser. Never persist cell values.
  P.UI.usageLayout = (columns,site=false,checkinsOnly) => {
    const key="bitapi_admin_columns_"+(site?"logs-maas":"personal-usage");
    const fields=columns.map(c=>c.key);
    const defs=new Map(columns.map(c=>[c.key,c]));
    const initial=()=>({order:[...fields],hidden:[],widths:{}});
    const bounds=(k,v)=>Math.max(Math.min(defs.get(k).width,76),Math.min(640,Math.round(v)));
    const settings=ref(initial());
    try {
      const data=JSON.parse(localStorage.getItem(key));
      if(data) {
        const order=Array.isArray(data.order)?data.order:[];
        if (defs.has("remark") && !order.includes("remark") && order.includes("email")) {
          order.splice(order.indexOf("email")+1,0,"remark");
        }
        settings.value.order=[...new Set([...order.filter(k=>defs.has(k)),...fields])];
        const hidden=Array.isArray(data)?data:data.hidden;
        if(Array.isArray(hidden))settings.value.hidden=fields.filter(k=>k!=="detail"&&hidden.includes(k));
        for(const k of fields) if(Number.isFinite(data.widths?.[k])) settings.value.widths[k]=bounds(k,data.widths[k]);
      }
    } catch {}
    function save(){
      try {localStorage.setItem(key,JSON.stringify(settings.value));} catch {}
    }
    const size=k=>settings.value.widths[k]??defs.get(k).width;
    function resize(k,v) {
      if(Number.isFinite(v)&&v>0) settings.value.widths[k]=bounds(k,v);
      save();
    }
    function move(k,to) {
      const order=settings.value.order;
      const from=order.indexOf(k), index=order.indexOf(to);
      if(from<0||index<0||index===from)return;
      order.splice(from,1); order.splice(index,0,k); save();
    }
    const dragging=ref(""), target=ref("");
    function endDrag(){dragging.value=target.value="";}
    function start(e,k){
      dragging.value=k;
      e.dataTransfer.effectAllowed="move";
      e.dataTransfer.setData("text/plain",k);
    }
    function over(e,k){
      if(!dragging.value)return;
      e.preventDefault(); target.value=k;
    }
    function drop(e,k){if(dragging.value){e.preventDefault();move(dragging.value,k);}endDrag();}
    let stop;
    function grip(e,k) {
      if(e.button!==0)return;
      stop?.();
      e.stopPropagation();e.preventDefault();
      const x=e.clientX, w=size(k);
      const track=ev=>{settings.value.widths[k]=bounds(k,w+ev.clientX-x);};
      stop=()=>{
        window.removeEventListener("pointermove",track);
        window.removeEventListener("pointerup",stop);
        window.removeEventListener("pointercancel",stop);
        window.removeEventListener("blur",stop);
        stop=null;save();
      };
      window.addEventListener("pointermove",track);
      window.addEventListener("pointerup",stop);
      window.addEventListener("pointercancel",stop);
      window.addEventListener("blur",stop);
    }
    Vue.onUnmounted(()=>stop?.());
    const header=(k,title)=>h("span",{class:["log-th",target.value===k&&"drop-target"],
      onDragover:e=>over(e,k),onDrop:e=>drop(e,k)},[
      h("span",{draggable:true,title:"拖拽调整顺序",onDragstart:e=>start(e,k),onDragend:endDrag},title),
      h("span",{class:"log-resize",role:"separator","aria-label":"调整"+title+"列宽","aria-orientation":"vertical",
        "aria-valuenow":size(k),"aria-valuemin":bounds(k,0),"aria-valuemax":640,tabindex:0,
        title:"拖动调整列宽，双击恢复",onPointerdown:e=>grip(e,k),
        onDblclick:()=>resize(k,defs.get(k).width),
        onKeydown:e=>{if(["ArrowLeft","ArrowRight"].includes(e.key)){e.preventDefault();resize(k,size(k)+(e.key==="ArrowLeft"?-8:8));}}}),
    ]);
    const options=computed(()=>settings.value.order.map(k=>({
      key:k,label:defs.get(k).title,shown:!settings.value.hidden.includes(k),width:size(k),min:bounds(k,0)
    })));
    const cols=computed(()=>options.value.filter(o=>checkinsOnly?.value ? checkinField(o) : o.shown).map((o,index,shown)=>({
      ...defs.get(o.key),minWidth:undefined,width:o.width,label:o.label,title:()=>header(o.key,o.label),
      fixed:o.key==="detail"&&index===shown.length-1?"right":undefined,
    })));
    const layout=Vue.reactive({options,target,start,over,drop,endDrag,move,resize,
      toggle(k){
        if(k==="detail")return;
        const s=settings.value;
        s.hidden=s.hidden.includes(k)?s.hidden.filter(t=>t!==k):[...s.hidden,k];save();
      },
      reset(){settings.value=initial();save();}
    });
    return {layout,cols,tableWidth:computed(()=>cols.value.reduce((sum,c)=>sum+c.width,0))};
  };

  const UsageColumnPicker={
    components:{Ic},props:["layout"],
    setup:()=>({open:ref(false)}),
    template:`
<n-button title="列设置" aria-label="列设置" @click="open=true"><template #icon><Ic name="gear" :size="17"/></template>列设置</n-button>
<n-modal v-model:show="open" preset="card" title="列设置" style="width:min(392px,94vw)" :content-style="{padding:'0'}">
  <section class="log-picker" aria-label="日志列设置">
    <header><strong>显示列 · {{layout.options.filter(o=>o.shown).length}} / {{layout.options.length}}</strong>
      <n-button text type="primary" size="small" @click="layout.reset">恢复默认</n-button></header>
    <p>拖动调整顺序，列宽以像素为单位</p>
    <div class="log-choices">
      <div v-for="(o,i) in layout.options" :key="o.key" class="log-field" :class="{'drop-target':layout.target===o.key}"
        draggable="true" @dragstart="layout.start($event,o.key)" @dragend="layout.endDrag"
        @dragover="layout.over($event,o.key)" @drop="layout.drop($event,o.key)">
        <span class="log-handle" aria-hidden="true">⠿</span>
        <label><input type="checkbox" :checked="o.shown" :disabled="o.key==='detail'" @change="layout.toggle(o.key)">{{o.label}}</label>
        <button type="button" :aria-label="'上移'+o.label" :disabled="!i" @click="layout.move(o.key,layout.options[i-1].key)">↑</button>
        <button type="button" :aria-label="'下移'+o.label" :disabled="i===layout.options.length-1" @click="layout.move(o.key,layout.options[i+1].key)">↓</button>
        <input type="number" :aria-label="o.label+'列宽'" :min="o.min" max="640" :value="o.width" :disabled="!o.shown"
          @change="layout.resize(o.key,$event.target.valueAsNumber);$event.target.value=layout.options[i].width" @keydown.enter="$event.target.blur()">
      </div>
    </div>
    <footer><n-button type="primary" size="small" @click="open=false">完成</n-button></footer>
  </section>
</n-modal>`
  };

  const UsageTable = {
    components:{ LogField:({col,row})=>col.render(row) },
    props:{ rows:Array, cols:Array, width:Number, rowClass:Function, emptyText:String }, emits:["reset"],
    setup:props => ({narrow:P.narrow, checkinCols:computed(()=>props.cols.filter(checkinField))}),
    template:`
<n-empty v-if="!rows.length" :description="emptyText || '没有匹配的调用记录'">
  <template #extra><n-button @click="$emit('reset')">清空筛选</n-button></template>
</n-empty>
<div v-else-if="narrow" class="usage-list usage-table">
  <article v-for="r in rows" :key="r.id" :class="rowClass(r)">
    <div v-for="col in (r.checkin ? checkinCols : cols)" :key="col.key" class="log-mobile-field">
      <span>{{col.label}}</span><div><LogField :col="col" :row="r"/></div>
    </div>
  </article>
</div>
<n-data-table v-else class="usage-table" table-layout="fixed" :columns="cols" :data="rows"
  :bordered="false" size="small" :row-class-name="rowClass" :scroll-x="width" :row-key="r=>r.id"/>`,
  };
  Object.assign(P.UI.components,{UsageSummary, UsageTable, UsageColumnPicker});
})();
