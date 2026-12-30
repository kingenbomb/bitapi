// 本站公共界面。Naive UI 需要具体颜色计算悬停、边框和透明度，统一读取主题变量。
(function () {
  "use strict";
  const { ref, computed, watch, h, onMounted, onUnmounted } = Vue;
  const P = window.BitPortal;
  const { ic, Ic } = P;

  watch(P.dark, () => {
    const css = getComputedStyle(document.documentElement);
    const color = name => css.getPropertyValue("--console-" + name).trim();
    const primary = color("accent"), surface = color("surface"), soft = color("soft");
    const ink = color("ink"), secondary = color("secondary"), faint = color("muted");
    const theme = P.themeOverrides.value;
    Object.assign(theme.common, {
      primaryColor:primary, primaryColorHover:color("accent-hover"), primaryColorPressed:color("accent-pressed"),
      primaryColorSuppl:primary, infoColor:color("signal"), successColor:color("positive"),
      warningColor:color("warning"), errorColor:color("negative"),
      bodyColor:color("canvas"), cardColor:surface, modalColor:surface, popoverColor:surface,
      textColorBase:ink, textColor1:ink, textColor2:secondary, textColor3:faint, placeholderColor:faint,
      borderColor:color("line"), dividerColor:color("rule"), fontFamily:color("font"),
      heightMedium:"36px", heightSmall:"32px",
    });
    Object.assign(theme.Card, { borderRadius:color("radius"), titleFontWeight:"600" });
    Object.assign(theme.Button, { heightMedium:"36px", fontWeight:"500" });
    Object.assign(theme.Input, { color:P.dark.value ? soft : surface, colorFocus:surface, heightMedium:"36px" });
    Object.assign(theme.DataTable, { thColor:soft, tdColor:surface, thTextColor:ink, tdTextColor:secondary,
      borderColor:color("rule"), tdColorHover:soft, tdColorSorting:color("accent-soft"), thFontWeight:"500" });
    Object.assign(theme.Layout, { color:color("canvas"), siderColor:surface });
    Object.assign(theme.Menu, { itemColorActive:color("accent-soft"), itemColorActiveHover:color("accent-soft"),
      itemColorHover:soft, itemTextColor:secondary, itemIconColor:secondary,
      itemTextColorActive:primary, itemIconColorActive:primary,
      itemTextColorActiveHover:primary, itemIconColorActiveHover:primary });
  }, {immediate:true});

  P.ICONS.history = "M3 4v6h6M3.6 10a9 9 0 1 1 .1 4M12 7v5l4 2";
  P.ICONS.overview = "M4 3h16a1.5 1.5 0 0 1 1.5 1.5v15A1.5 1.5 0 0 1 20 21H4a1.5 1.5 0 0 1-1.5-1.5v-15A1.5 1.5 0 0 1 4 3Zm7 0v18";
  P.ICONS.coins = "M21 8a6 6 0 1 1-12 0 6 6 0 1 1 12 0ZM6 10a6 6 0 1 0 8 8m-8-4 3 3m5-11h1v4";
  function groupNavigation(routes) {
    const groups = [
      ["工作空间", "dashboard", "keys", "usage"],
      ["模型与渠道", "plaza", "status"],
      ["费用与套餐", "wallet", "subscriptions", "invite"],
      ["开发与集成", "playground", "media", "leaderboard", "orgs", "share"],
      ["账户", "profile", "security", "support"],
    ];
    const positions = new Map();
    for (const [group,...keys] of groups) {
      for (const key of keys) positions.set(key, { group, order:positions.size });
    }
    for (const page of routes) {
      if (positions.has(page.key)) page.group = positions.get(page.key).group;
      if (page.key === "dashboard") page.icon = "overview";
      if (page.key === "usage") {
        page.label = "调用日志";
        page.icon = "history";
        page.description = "按请求 ID 查询使用记录，核对用量与费用";
      }
    }
    const index = page => positions.get(page.key)?.order ?? positions.size;
    routes.sort((a,b) => index(a) - index(b));
  }

  function tableView(name, all, fixed, defaults = []) {
    const key = "bitapi_admin_columns_" + name;
    const optional = all.filter(c => !fixed.includes(c.key));
    const savedColumns = ref(null);
    const hidden = computed(() => savedColumns.value ?? Vue.unref(defaults));
    try {
      const saved = JSON.parse(localStorage.getItem(key));
      if (Array.isArray(saved)) savedColumns.value = saved.filter(k => optional.some(c => c.key === k));
    } catch (_) {}
    watch(savedColumns, v => { try { if(v) localStorage.setItem(key, JSON.stringify(v)); else localStorage.removeItem(key); } catch (_) {} });
    const shown = computed(() => all.filter(c => !hidden.value.includes(c.key)));
    const picker = computed(() => [
      ...optional.map(c => ({key:c.key, label:c.title,
        icon:() => hidden.value.includes(c.key) ? null : ic("check",15)})),
      {type:"divider",key:"line"}, {key:"reset",label:"恢复默认列"},
    ]);
    const toggle = k => {
      savedColumns.value = k === "reset" ? null : hidden.value.includes(k) ?
        hidden.value.filter(t => t !== k) : [...hidden.value,k];
    };
    const width = computed(() => shown.value.reduce((n,c) => n + (c.width || c.minWidth || 100),0));
    return { cols:shown, columnOptions:picker, toggleColumn:toggle, tableWidth:width };
  }

  // 以面板实宽决定默认列，收放侧边栏时也响应。tableView 优先使用用户保存的选择。
  function responsiveColumns(name, columns, fixed, collapse, hidden = []) {
    const records = ref(null), width = ref(Infinity);
    const observer = new ResizeObserver(([entry]) => { width.value = entry.contentRect.width; });
    onMounted(() => observer.observe(records.value.$el));
    onUnmounted(() => observer.disconnect());
    const sizes = new Map(columns.map(col => [col.key, col.width || col.minWidth]));
    const fullWidth = columns.reduce((sum, col) => sum + (hidden.includes(col.key) ? 0 : sizes.get(col.key)), 0);
    const defaults = computed(() => {
      const result = hidden.slice();
      let required = fullWidth;
      for (const key of collapse) {
        if (required <= width.value) break;
        result.push(key);
        required -= sizes.get(key);
      }
      return result;
    });
    return {records, ...tableView(name,columns,fixed,defaults)};
  }

  // 窄屏表格沿用原列渲染器，保留脱敏、复制、行操作和原有分页。
  function stackedColumns(columns) {
    return [{key:"record", render:row => h("dl", {class:"record-fields"}, columns.map(col =>
      h("div", {key:col.key}, [h("dt",col.title), h("dd", [col.render(row)])]))) }];
  }

  // 指标与紧邻的操作共用布局，卡片内容由各业务页面从现有数据中选取。
  const MetricSection = {
    props:["label","items"],
    template:`
<div class="metric-section">
  <MetricGrid :items="items" :label="label" :data-count="items.length" :style="{'--metric-count':items.length}"/>
  <div class="metric-footer" v-if="$slots.default"><slot/></div>
</div>`,
  };

  const InfoTip = {
    components:{ Ic },
    props:["label","text"],
    template:`
<n-popover trigger="click" placement="bottom-start" style="max-width:min(360px,88vw)">
  <template #trigger>
    <button type="button" class="info-tip" :aria-label="label || '查看说明'"><Ic name="info" :size="16"/></button>
  </template>
  <slot>{{text}}</slot>
</n-popover>`,
  };

  const ActionMenu = {
    components:{ Ic },
    props:["label"],
    template:`
<n-popover trigger="click" placement="bottom-end" :show-arrow="false" style="padding:6px">
  <template #trigger><n-button size="small">{{label}}<Ic name="chevronDown" :size="15"/></n-button></template>
  <nav class="action-menu" :aria-label="label"><slot/></nav>
</n-popover>`,
  };

  // 只用于只读查询。停下输入后搜索，回车或清空立即执行，切换列表时取消等待中的查询。
  const LookupInput = {
    components:{ Ic },
    props:["value","submittedValue"], emits:["update:value","search"],
    setup(props,{emit}) {
      let timer;
      const stop = () => clearTimeout(timer);
      const search = value => { stop(); emit("search",value.trim()); };
      const change = value => {
        stop();
        emit("update:value",value);
        if (!value) {
          if (props.submittedValue !== "") search("");
          return;
        }
        timer = setTimeout(() => {
          // 等待期间可能已手动提交。只跳过延时回调，回车仍可主动重查。
          if (props.value === value && props.submittedValue !== value.trim()) search(value);
        }, 450);
      };
      onUnmounted(stop);
      return {change, search};
    },
    template:`<n-input clearable :value="value" @update:value="change" @keyup.enter.stop
      @keydown.enter="e=>{if(!e.isComposing){e.preventDefault();if(!e.repeat)search(value)}}">
      <template #prefix><Ic name="search" :size="16"/></template>
    </n-input>`,
  };

  const RecordPanel = {
    props:["title","note"],
    template:`
<section class="record-panel" :aria-label="title">
  <header class="record-heading">
    <div class="heading-line"><h2>{{title}}</h2><InfoTip v-if="note" :label="title+'说明'" :text="note"/></div>
    <slot name="tools"/>
  </header>
  <div v-if="$slots.live" class="record-live"><slot name="live"/></div>
  <div v-if="$slots.filters" class="record-filters"><slot name="filters"/></div>
  <div v-if="$slots.summary" class="record-summary"><slot name="summary"/></div>
  <slot/>
</section>`,
  };
  const FilterField = {
    props:["label"],
    template:`<div class="filter-field" role="group" :aria-label="label"><span>{{label}}</span><slot/></div>`,
  };
  const QueryActions = {
    components:{ Ic },
    props:["loading","exporting","exportDisabled"],
    emits:["reset","query","export"],
    template:`
<div class="query-actions">
  <n-button @click="$emit('reset')">重置</n-button>
  <n-button :loading="exporting" :disabled="exportDisabled" @click="$emit('export')">
    <template #icon><Ic name="exportFile" :size="16"/></template>导出 CSV
  </n-button>
  <n-button type="primary" :loading="loading" @click="$emit('query')">
    <template #icon><Ic name="search" :size="16"/></template>查询
  </n-button>
</div>`,
  };
  const ColumnButton = {
    components:{ Ic },
    template:`<n-button title="显示列" aria-label="显示列" class="column-picker"><Ic name="gear" :size="18"/></n-button>`,
  };
  const ColumnPicker = {
    components:{ ColumnButton },
    props:["options","compact"], emits:["select"],
    setup:() => ({narrow:P.narrow}),
    template:`
<n-dropdown v-if="!(compact ?? narrow)" trigger="click" placement="bottom-end" scrollable :options="options" @select="key=>$emit('select',key)">
  <ColumnButton/>
</n-dropdown>`,
  };
  const RefreshButton = {
    components:{ Ic },
    props:["loading"], emits:["refresh"],
    template:`<n-button size="small" :loading="loading" @click="$emit('refresh')">
      <template #icon><Ic name="refresh" :size="16"/></template>刷新</n-button>`,
  };
  const RecordPager = {
    props:["total","page","size","sizes"], emits:["jump","resize"],
    setup:() => ({narrow:P.narrow, nf:P.nf}),
    template:`
<footer class="record-pager">
  <span><slot/></span>
  <n-pagination class="usage-pagination" :page="page" :page-size="size" :item-count="total"
    :page-slot="narrow?4:6" :simple="narrow" show-size-picker :page-sizes="sizes"
    @update:page="v=>$emit('jump',v)" @update:page-size="v=>$emit('resize',v)">
    <template #prefix>共 {{nf(total)}} 条</template>
  </n-pagination>
</footer>`,
  };
  const MetricsPill = {
    props:["label","value","tone"],
    template:`<span class="console-live-metric" :class="tone"><span>{{label}}</span><strong>{{value}}</strong></span>`,
  };
  P.LiveUsageMetrics.template = `
<div class="console-live-metrics" role="group" :aria-label="label + '实时用量'">
  <MetricsPill v-for="item in items" :key="item.key" :title="hint(item)" :tone="item.key"
    :label="item.key==='today_cost'?'今日用量':item.label" :value="value(item)"/>
</div>`;

  /* 官方品牌图标要在模板里用,包一层组件;和 Ic 对 ICONS 的关系一样。 */
  const PIcon = { props: ["model", "size"],
    render() { return P.provIcon(this.model, this.size); } };
  P.UI = {
    groupNavigation, tableView, responsiveColumns, stackedColumns,
    components:{ PIcon, MetricGrid:P.OverviewMetrics, MetricSection, InfoTip, ActionMenu, LookupInput, RecordPanel, FilterField,
      QueryActions, ColumnPicker, ColumnButton, RefreshButton, RecordPager, MetricsPill },
    install(app) {
      for (const [name, component] of Object.entries(P.UI.components)) app.component(name, component);
    },
  };
})();
