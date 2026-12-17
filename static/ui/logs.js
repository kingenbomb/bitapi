// 两类日志共用指标、列和窄屏记录。请求范围、权限和详情由原页面提供。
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
            hint:known ? "输入 " + nf(t.input_tokens) + " · 输出 " + nf(t.output_tokens) + " · 已记录缓存 " + (t.cache_tokens == null ? "—" : nf(t.cache_tokens)) : ""},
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

  const originalRow = P.normUsage, originalColumns = P.usageColumns;
  P.normUsage = (row, names) => {
    const snap = row.pricing_snapshot || {};
    return {...originalRow(row, names), effort:snap.reasoning_effort, endpoint:snap.endpoint,
      group:snap.group_name || (snap.group_id != null ? "#" + snap.group_id : null)};
  };
  const badge = (text,tone) => h("span", {class:["usage-badge",tone]}, text);
  P.usageColumns = (open, user) => {
    const columns = originalColumns(open,user);
    const byKey = Object.fromEntries(columns.map(col=>[col.key,col]));
    const policy = { balance:"余额", subscription:"套餐", free:"免费", quota:"额度" };
    Object.assign(byKey.mode, {
      title:"计费模式", width:80, align:"left",
      render:r => usageHint((P.POLICY[r.policy] || r.policy || "未记录策略") + " · " +
        (P.MODE[r.mode] || r.mode) + (r.tier === "long" ? " · 长上下文" : ""),
        badge(policy[r.policy] || P.MODE[r.mode] || r.mode, "billing")),
    });
    if (user) return columns; // 后台在此基础上加入用户、渠道、调度和图片计量等列。
    Object.assign(byKey.model, {minWidth:135,
      render:r=>usageHint(r.model, h("span", {class:"usage-ellipsis"},r.model), {class:"usage-model-name"})});
    byKey.key.width = 111;
    byKey.i.title = "Token";
    byKey.i.width = 170;
    byKey.cost.title = "费用";
    byKey.cost.width = 118;
    byKey.ms.title = "延迟";
    byKey.ms.width = 104;
    byKey.end.width = 54;
    Object.assign(byKey.t, {width:100, fixed:"right", render:r=>h("span",{class:"usage-date"},absTime(r.t).replace(" ","\n"))});
    byKey.detail.fixed = "right";
    return [
      byKey.key, byKey.model,
      {title:"推理强度",key:"effort",width:78,render:r=>r.effort || "—"},
      {title:"端点",key:"endpoint",width:158,ellipsis:{tooltip:true},render:r=>r.endpoint || "—"},
      {title:"分组",key:"group",width:70,render:r=>r.group ? usageHint(r.group,badge(r.group,"group")) : "—"},
      {title:"类型",key:"stream",width:70,render:r=>badge(r.stream ? "流式" : "非流式","stream")},
      byKey.mode, byKey.i, byKey.cost, byKey.ms, byKey.end, byKey.ip, byKey.t, byKey.detail,
    ];
  };

  P.UI.personalColumns = columns => P.UI.responsiveColumns("personal-usage",columns,
    ["model","t","detail"], ["effort","endpoint","group","stream","mode"], ["ip"]);
  P.UI.adminColumns = columns => P.UI.responsiveColumns("logs-maas",columns,
    ["t","model","detail"], ["request_id","endpoint","group","mode","key","channel","end"], ["ip"]);

  const UsageTable = {
    components:{ Ic },
    props:{ rows:Array, cols:Array, width:Number, rowClass:Function, site:Boolean }, emits:["detail","reset"],
    setup:() => ({narrow:P.narrow,absTime,usageAmount,nf}),
    template:`
<n-empty v-if="!rows.length" description="没有匹配的调用记录">
  <template #extra><n-button @click="$emit('reset')">清空筛选</n-button></template>
</n-empty>
<div v-else-if="narrow" class="usage-list">
  <article v-for="r in rows" :key="r.id">
    <header><strong>{{r.model}}</strong><span :class="r.ok?'':'admin-error'">{{r.ok?'成功':'异常'}}</span>
      <span class="usage-cost">{{usageAmount(r.cost)}}</span></header>
    <div v-if="site">{{r.email}} · {{r.channel || '—'}}</div>
    <div><Ic name="key" :size="15"/>{{r.key}} · {{absTime(r.t)}}</div>
    <div>{{[r.endpoint,r.group,r.effort,r.stream?'流式':'非流式'].filter(Boolean).join(' · ')}}</div>
    <div class="mobile-tokens"><span>输入 {{nf(r.i)}}</span><span>输出 {{nf(r.o)}}</span>
      <span>缓存 {{r.cache == null ? '—' : nf(r.cache)}}</span></div>
    <footer><span>耗时 {{r.ms ? (r.ms/1000).toFixed(2)+' s' : '—'}} · {{r.fallbackFirst?'完整':'首字'}}
      {{r.frt == null ? '—' : (r.frt/1000).toFixed(2)+' s'}}</span>
      <n-button size="small" @click="$emit('detail',r)">详情</n-button></footer>
  </article>
</div>
<n-data-table v-else class="usage-table" table-layout="fixed" :columns="cols" :data="rows"
  :bordered="false" size="small" :row-class-name="rowClass" :scroll-x="width" :row-key="r=>r.id"/>`,
  };
  Object.assign(P.UI.components,{UsageSummary, UsageTable});
})();
