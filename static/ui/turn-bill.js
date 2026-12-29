(function () {
  "use strict";
  const { ref, reactive, computed, watch, onUnmounted } = Vue;
  const { UI, Ic, api, qs, nf, kf, normUsage, cacheWriteParts, usageAmount } = window.BitPortal;
  const { PIcon } = UI.components;
  const usageLink = id => "#/usage" + qs({request_id:id});
  const TurnBillCard = {
    components: { Ic, PIcon },
    props: { turn: Object, bill: Object, sheet: Boolean },
    emits: ["copy", "close"],
    setup(props, { emit }) {
      return { nf, kf, usageLink, onCopy: (v, m) => emit("copy", v, m), onClose: () => emit("close") };
    },
    template: `<div v-if="turn && bill" :class="['studio-bill-card', {'is-sheet': sheet}]">
      <div class="studio-bill-head">
        <div class="studio-bill-model">
          <PIcon :model="turn.model" :size="19"/>
          <div>
            <strong>{{ turn.model }}</strong>
            <div class="studio-bill-tags">
              <span :class="['studio-bill-badge', bill.settled ? 'is-settled' : 'is-est']">{{ bill.badge }}</span>
              <span v-if="bill.ratio!=null && bill.ratio!==1" class="studio-bill-tag">倍率 ×{{ bill.ratio }}</span>
              <span v-if="bill.tier" class="studio-bill-tag">{{ bill.tier }}</span>
            </div>
          </div>
        </div>
        <div class="studio-bill-total">
          <strong>{{ bill.costText }}</strong>
          <small v-if="bill.listText">标价 {{ bill.listText }}</small>
          <small v-else-if="bill.loading">同步结算中…</small>
        </div>
      </div>
      <div v-if="bill.segs.length" class="studio-bill-viz">
        <div class="studio-bill-bar">
          <span v-for="seg in bill.segs" :key="seg.key" :class="seg.cls" :style="{width: Math.max(3, seg.pct) + '%'}" :title="seg.label + ': ' + nf(seg.tokens)"/>
        </div>
        <div class="studio-bill-legend">
          <span v-for="seg in bill.segs" :key="seg.key"><i :class="seg.cls"/>{{ seg.label }} {{ kf(seg.tokens) }}</span>
        </div>
      </div>
      <div v-if="bill.rows.length" class="studio-bill-table-wrap">
        <table class="studio-bill-table">
          <thead><tr><th>计费项</th><th>单价</th><th>用量</th><th>小计</th></tr></thead>
          <tbody>
            <tr v-for="row in bill.rows" :key="row.label">
              <td>{{ row.label }}</td><td>{{ row.unit }}</td><td>{{ row.tokens }}</td><td>{{ row.sub }}</td>
            </tr>
          </tbody>
        </table>
      </div>
      <div class="studio-bill-metrics">
        <span>首字 {{ bill.frt == null ? '—' : bill.frt + ' ms' }}</span>
        <span>耗时 {{ bill.ms == null ? '—' : (bill.ms / 1000).toFixed(2) + ' s' }}</span>
        <span v-if="bill.tps">{{ bill.tps.toFixed(1) }} tok/s</span>
      </div>
      <div v-if="bill.ctxPct != null" class="studio-bill-ctx">
        <div class="studio-bill-ctx-line">
          <span>本轮上下文占用</span>
          <span>{{ kf(bill.ctxTok) }} / {{ kf(bill.ctxMax) }} ({{ bill.ctxPct.toFixed(1) }}%)</span>
        </div>
        <div class="studio-bill-ctx-track"><i :style="{width: bill.ctxPct + '%'}"/></div>
      </div>
      <div class="studio-bill-foot">
        <button v-if="turn.rid" type="button" class="studio-bill-rid" :title="turn.rid" @click="onCopy(turn.rid,'已复制请求 ID')">
          <Ic name="copy" :size="13"/>{{ turn.rid.length > 18 ? turn.rid.slice(0, 18) + '…' : turn.rid }}
        </button>
        <a v-if="turn.rid && turn.teamId && $site.features.teams!==false" class="console-text-link" :href="'#/orgs?team='+turn.teamId" @click="onClose">团队用量</a>
        <a v-else-if="turn.rid" class="console-text-link" :href="usageLink(turn.rid)" @click="onClose">完整账单</a>
      </div>
    </div>`,
  };
  // Match Usage::upstream until the frozen bill arrives. OpenAI counts cache
  // tokens in the prompt. Native message usage reports them separately.
  function previewUsage(u, hourly) {
    const input = Number(u.prompt_tokens ?? u.input_tokens ?? 0);
    const details = u.prompt_tokens_details ?? u.input_tokens_details;
    const inclusive = u.prompt_tokens != null || details != null;
    const split = details?.cache_write_tokens_details ?? u.cache_write_tokens_details;
    const reported = [u.cache_creation_input_tokens, details?.cache_write_tokens, u.cache_write_tokens]
      .find(Number.isSafeInteger);
    // Repeated reports must agree. A partial split is useful only when the
    // total is measured, with any remainder still billed at the base rate.
    const chat = d => [d?.ttl_5m_tokens, d?.ttl_1h_tokens];
    const short = [
      [u.cache_creation?.ephemeral_5m_input_tokens, u.cache_creation?.ephemeral_1h_input_tokens],
      chat(details?.cache_write_tokens_details), chat(u.cache_write_tokens_details),
    ].filter(pair => pair.some(n => n !== undefined))
      .map(pair => pair.map(n => n === undefined && reported != null ? 0 : n));
    const legacy = [split?.ttl_30m_tokens, split?.ttl_12h_tokens];
    const [a,b] = short[0] ?? legacy;
    const hits = [u.cache_read_input_tokens, details?.cached_tokens];
    const available = input - Math.max(0, ...hits.filter(n => Number.isSafeInteger(n) && n <= input));
    const validSplit = [a,b].every(n => Number.isSafeInteger(n) && n >= 0) && Number.isSafeInteger(a + b)
      && (!short.length || (legacy.every(n => n === undefined) && short.every(([x,y]) => x === a && y === b)
        && (!inclusive || (reported ?? a + b) <= available)));
    const write = Math.max(0, reported ?? (validSplit ? a + b : 0));
    const standard = hits
      .find(n => Number.isSafeInteger(n) && n > 0 && (!inclusive || n <= input - write));
    const hit = u.prompt_cache_hit_tokens;
    // A reported flat zero still identifies input_tokens as inclusive of cache writes.
    const flat = Number.isSafeInteger(hit) && hit >= 0 && hit <= input - write
      && (u.prompt_cache_miss_tokens === undefined || u.prompt_cache_miss_tokens === input - hit);
    const read = standard ?? (flat ? hit : 0);
    const uncached = inclusive || (!standard && flat) ? Math.max(0, input - read - write) : input;
    return {
      i: uncached, o: Number(u.completion_tokens ?? u.output_tokens ?? 0),
      ctx: uncached + read + write, cacheRead: read, cacheWrite: write,
      cacheWriteTTLValid: validSplit && a + b <= write && hourly === !!short.length,
      ...(hourly ? {cacheWrite5m: a, cacheWrite1h: b} : {cacheWrite30m: a, cacheWrite12h: b}),
      cacheWriteUnclassified: validSplit ? write - a - b : null,
    };
  }
  function useTurnBills({ turns, models, multiplier, history }) {
    const billLoading = reactive(new Set());
    const requests = new AbortController();
    const billSheetTurn = ref(null);
    const billTimers = new Set();
    let disposed = false;
    const scheduleBill = (fn, ms) => {
      if (disposed) return;
      const id = setTimeout(() => {
        billTimers.delete(id);
        if (!disposed) fn();
      }, ms);
      billTimers.add(id);
    };
    const mobileMq = typeof window !== "undefined" && window.matchMedia ? window.matchMedia("(max-width: 640px)") : null;
    const mobileView = ref(mobileMq ? mobileMq.matches : false);
    const onMobileChange = (e) => { mobileView.value = e.matches; };
    if (mobileMq) {
      if (mobileMq.addEventListener) mobileMq.addEventListener("change", onMobileChange);
      else if (mobileMq.addListener) mobileMq.addListener(onMobileChange);
    }
    const openBillSheet = (turn) => {
      billSheetTurn.value = turn;
      fetchTurnBill(turn, false);
    };
    const modelMap = computed(() => new Map(models.value.map((m) => [m.model, m])));
    const fmtBillUsd = (v) => {
      if (v == null || !Number.isFinite(Number(v))) return "—";
      return usageAmount(Number(v)).replace(/(\.\d*?)0+$/, "$1").replace(/\.$/, "");
    };
    const fmtUnitPx = (v) => (v == null || !Number.isFinite(Number(v))) ? "—" : fmtBillUsd(v) + " / M";
    const fetchTurnBill = async (turn, retry = true, ticket = history.ticket()) => {
      if (disposed || !turn || !turn.rid || turn.teamId || turn.bill || billLoading.has(turn.rid)) return;
      const rid = turn.rid;
      billLoading.add(rid);
      try {
        const r = await api("GET", "/usage" + qs({ request_id: rid, limit: 1 }), undefined,
          { timeout: 20000, signal: requests.signal });
        if (disposed) return;
        const row = r?.recent?.[0];
        if (row) {
          const u = normUsage(row);
          const billData = {
            settled: true,
            mode: u.mode,
            free: u.free,
            perReq: u.perReq,
            ratio: u.ratio,
            tier: u.tier,
            i: u.i,
            o: u.o,
            ctx: u.ctx,
            cacheRead: u.cacheRead,
            cacheWrite: u.cacheWrite,
            writes: cacheWriteParts(u),
            px: u.px,
            perPrice: u.perPrice,
            units: u.units,
            list: u.list,
            cost: u.cost,
            ms: u.ms,
            frt: u.frt,
          };
          turn.bill = billData;
          history.attachBill(ticket, rid, billData);
        } else if (retry) {
          scheduleBill(() => fetchTurnBill(turn, false, ticket), 600);
        }
      } catch (e) {
        /* 静默降级为本地估算 */
      } finally {
        billLoading.delete(rid);
      }
    };
    const billOf = (t) => {
      if (!t || t.role !== "assistant") return null;
      const m = modelMap.value.get(t.model);
      const ctxMax = Number(m?.context_length || m?.max_context || 0) || null;
      const b = t.bill;
      let settled = false, mode = m?.billing_mode || "per_token", free = false, perReq = false;
      let ratio = multiplier.value ?? 1, tier = null;
      let iTok = 0, oTok = 0, crTok = 0, cwTok = 0, ctxTok = 0;
      let px = null, perPrice = null, units = null, listCost = null, actualCost = null;
      let writes = b?.writes;
      let frt = t.frt, ms = t.ms;
      const hasTokens = b?.settled || [t.usage?.prompt_tokens, t.usage?.input_tokens,
        t.usage?.completion_tokens, t.usage?.output_tokens].some(n => n != null);
      if (b && b.settled) {
        settled = true;
        mode = b.mode || "per_token";
        free = !!b.free;
        perReq = !!b.perReq;
        ratio = b.ratio ?? 1;
        tier = b.tier || null;
        iTok = Number(b.i || 0);
        oTok = Number(b.o || 0);
        crTok = Number(b.cacheRead || 0);
        cwTok = Number(b.cacheWrite || 0);
        ctxTok = b.ctx != null ? Number(b.ctx) : (iTok + crTok + cwTok);
        px = b.px || null;
        perPrice = b.perPrice;
        units = b.units;
        listCost = Number(b.list || 0);
        actualCost = Number(b.cost || 0);
        if (b.frt != null) frt = b.frt;
        if (b.ms != null) ms = b.ms;
      } else {
        const hourPrice = m?.price_rules?.cache_write_1h_price;
        const u = previewUsage(t.usage || {}, hourPrice != null);
        crTok = u.cacheRead;
        cwTok = u.cacheWrite;
        iTok = u.i;
        oTok = u.o;
        ctxTok = u.ctx;
        free = mode === "free";
        perReq = mode === "per_request";
        if (perReq && m?.per_request_price != null) {
          perPrice = Number(m.per_request_price);
          units = 1;
          listCost = perPrice;
          actualCost = free ? 0 : perPrice * ratio;
        } else if (hasTokens && !perReq && m && (m.input_price != null || m.output_price != null)) {
          px = { i: m.input_price, o: m.output_price, cr: m.cache_read_price, cw: m.cache_write_price };
          const baseWrite = px.cw ?? px.i;
          const rates = hourPrice != null ? {cw5m:baseWrite, cw1h:hourPrice}
            : {cw30:baseWrite, cw12:baseWrite == null ? null : baseWrite * 2};
          writes = cacheWriteParts({...u, px:{...px,...rates}});
          const raw = (iTok * (Number(px.i) || 0) + oTok * (Number(px.o) || 0)
            + crTok * (Number(px.cr ?? px.i) || 0)
            + writes.reduce((sum, part) => sum + part.tokens * (Number(part.price) || 0), 0)) / 1e6;
          listCost = raw;
          actualCost = free ? 0 : raw * ratio;
        }
      }
      const totalSeg = Math.max(1, iTok + crTok + cwTok + oTok);
      const segs = [
        { key: "in", label: "输入", tokens: iTok, pct: (iTok / totalSeg) * 100, cls: "is-in" },
        { key: "cr", label: "缓存读", tokens: crTok, pct: (crTok / totalSeg) * 100, cls: "is-cr" },
        { key: "cw", label: "缓存写", tokens: cwTok, pct: (cwTok / totalSeg) * 100, cls: "is-cw" },
        { key: "out", label: "输出", tokens: oTok, pct: (oTok / totalSeg) * 100, cls: "is-out" },
      ].filter((s) => s.tokens > 0);
      const rows = [];
      if (perReq) {
        rows.push({
          label: "按次计费",
          unit: perPrice != null ? fmtBillUsd(perPrice) + " / 次" : "—",
          tokens: (units || 1) + " 次",
          sub: listCost != null ? fmtBillUsd(listCost) : "—",
        });
      } else if (hasTokens) {
        if (iTok > 0 || !segs.length) {
          const p = px?.i;
          rows.push({
            label: crTok > 0 || cwTok > 0 ? "输入 · 未命中" : "输入",
            unit: fmtUnitPx(p),
            tokens: nf(iTok),
            sub: p != null ? fmtBillUsd((iTok * Number(p)) / 1e6) : "—",
          });
        }
        if (crTok > 0) {
          const p = px?.cr ?? px?.i;
          rows.push({
            label: "输入 · 缓存读",
            unit: fmtUnitPx(p),
            tokens: nf(crTok),
            sub: p != null ? fmtBillUsd((crTok * Number(p)) / 1e6) : "—",
          });
        }
        for (const part of writes ?? cacheWriteParts({cacheWrite:cwTok, px})) {
          rows.push({
            label: part.label,
            unit: fmtUnitPx(part.price),
            tokens: nf(part.tokens),
            sub: part.price != null ? fmtBillUsd((part.tokens * part.price) / 1e6) : "—",
          });
        }
        if (oTok > 0 || !segs.length) {
          const p = px?.o;
          rows.push({
            label: "输出",
            unit: fmtUnitPx(p),
            tokens: nf(oTok),
            sub: p != null ? fmtBillUsd((oTok * Number(p)) / 1e6) : "—",
          });
        }
      }
      const tps = oTok > 0 && ms > 0 ? (oTok / (ms / 1000)) : null;
      const ctxPct = ctxMax && ctxTok > 0 ? Math.min(100, (ctxTok / ctxMax) * 100) : null;
      const badge = !settled ? "估算" : free ? "免费" : "已结算";
      const costText = free ? "免费" : fmtBillUsd(actualCost);
      const listText = listCost != null && actualCost != null && listCost !== actualCost ? fmtBillUsd(listCost) : "";
      const shortCost = free || actualCost != null ? costText : (oTok || iTok ? kf(iTok + crTok + cwTok + oTok) + " tok" : "账单");
      return {
        settled, mode, free, perReq, ratio, tier, badge, shortCost, costText,
        listText: listText === costText ? "" : listText,
        segs, rows, iTok, oTok, crTok, cwTok, ctxTok, ctxMax, ctxPct,
        frt, ms, tps, loading: billLoading.has(t.rid),
      };
    };
    const turnBills = computed(() => turns.value.map((t) =>
      (t.role === "assistant" && t.ms != null && t.bill?.mode !== "unmetered"
        && (t.usage || (t.rid && !t.err) || t.bill)) ? billOf(t) : null
    ));
    const sheetBill = computed(() => billSheetTurn.value ? billOf(billSheetTurn.value) : null);
    watch(() => billSheetTurn.value?.bill?.mode, mode => {
      if (mode === "unmetered") billSheetTurn.value = null;
    });
    watch([() => history.storageKey, () => history.activeId], () => { billSheetTurn.value = null; });
    onUnmounted(() => {
      disposed = true;
      requests.abort();
      billTimers.forEach((id) => clearTimeout(id));
      billTimers.clear();
      if (mobileMq) {
        if (mobileMq.removeEventListener) mobileMq.removeEventListener("change", onMobileChange);
        else if (mobileMq.removeListener) mobileMq.removeListener(onMobileChange);
      }
    });
    return { turnBills, sheetBill, fetchTurnBill, billSheetTurn, mobileView, openBillSheet, scheduleBill };
  }
  UI.components.TurnBillCard = TurnBillCard;
  UI.useTurnBills = useTurnBills;
  UI.usageLink = usageLink;
})();
