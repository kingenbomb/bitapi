// Run the production Vue compiler and account component with a minimal renderer.
// Fixtures below are fictional. This checks rendering/handlers, not browser layout.
const fs = require("fs");
const vm = require("vm");
const assert = require("assert/strict");
const path = require("path");
const repo = path.resolve(__dirname, "..");
let poll;
process.on("uncaughtException", error => { console.error(error.stack); process.exit(1); });
const context = { console, window: {}, URLSearchParams, location: { hash:"#/admin?tab=pool" },
  localStorage: { getItem: () => null, setItem() {} },
  setTimeout, clearTimeout, AbortController, TextDecoder, setInterval: fn => { poll = fn; return 1; }, clearInterval() {} };
vm.createContext(context);
vm.runInContext(fs.readFileSync(path.join(repo, "static/vue.global.prod.js"), "utf8"), context);
const V = context.Vue;
context.document = { hidden: false };
const passthrough = { render() { return V.h("div", null, this.$slots.default ? this.$slots.default() : []); } };
const modal = { props: ["show"], render() {
  return this.show ? V.h("div", null, [...(this.$slots.default?.() || []), ...(this.$slots.footer?.() || [])]) : null;
} };
const table = { props: ["data", "columns"], render() {
  return V.h("table", null, (this.data || []).map(row => V.h("tr", { key: row.id },
    (this.columns || []).map(col => V.h("td", null, col.render ? col.render(row) : String(row[col.key] ?? ""))))));
} };
const image = { props: ["src", "alt"], render() { return V.h("img", { src: this.src, alt: this.alt }); } };
const naive = new Proxy({ NModal: modal, NDrawer: modal, NDataTable: table, NImage: image }, {
  get(object, key) { return object[key] || passthrough; }
});
context.naive = context.window.naive = naive;
const usage = n => ({ requests: n, tokens: n * 100, cost: n / 10, user_cost: n / 5 });
const row = (id, requests) => ({ id, name: "Fixture account " + id, identity: "fixture-" + id + "@example.test",
  channel: "gpt", channel_type: "gpt", account_type: "oauth", pool_kind: "account", status: "active", status_label: "可用", paused: false,
  priority: 50, concurrency: 2, inflight: 0, rate_multiplier: 1, group_ids: [], created_at: 1,
  today: usage(requests), week: usage(requests), total_usage: usage(requests), capabilities: ["chat"], models: ["fixture-model"],
  credential_fields: ["api_key"], note: "", auto_pause_on_expired: true, account_expires_at: 0,
  quota_limit: 0, quota_daily_limit: 0, quota_weekly_limit: 0, proxy_id: null,
  email: "fixture-" + id + "@example.test", plan_type: "plus", can_usage: true,
  gpt_sync: { attempted_at: Math.floor(Date.now() / 1000), updated_at: Math.floor(Date.now() / 1000) },
  upstream_usage: { five_hour: null, seven_day: { utilization: 18, reset_at: Math.floor(Date.now() / 1000) + 86400 },
    credits: { has_credits: false, unlimited: false, balance: null }, allowed: true, limit_reached: false },
  gpt_reset_credits: { available_count: 1, expirations: [1930000000] },
  account_expires_at: 1900000000, subscription_expires_at: 1910000000, expires_at: 1920000000 });
const fixtures = [row(1, 892), row(2, 7), row(3, 0)];
fixtures[0].last_error = "HTTP 503 from upstream: Our servers are currently overloaded";
fixtures[0].last_error_kind = "capacity";
const keyFixture = { ...row(4, 0), channel: "fixture", channel_type: "openai", pool_kind: "key", account_type: "apikey", can_usage: false };
const allFixtures = [...fixtures, keyFixture];
const calls = [];
const warnings = [];
let nextPreview = null;
let selectionFixture = null, bulkResponse = null;
let savedPlan = { model: "removed", interval_seconds: 1800, enabled: 1 };
let savedGptPlan = { ...savedPlan };
let planAccount = fixtures[1], nextPlanAccount, nextPlanDetection, failedDetection = false;
let manualCatalog, nextList;
let nextPause = null;
const pendingSchedule = new Map();
let nextSync = null, nextStats = null, nextHistory = null;
let actionCompleted = false;
let nextTest = null, nextCatalog = null, nextProxyTest = null, nextProxySave = null;
let availableModels = [{ id: "fixture-model", test_status: "verified" }, { id: "fixture-new-model", test_status: "busy" },
  ...Array.from({ length: 6 }, (_, index) => ({ id: "fixture-upstream-" + index, test_status: "untested" })),
  { id: "gpt-reserve", hidden: true, test_status: "verified" }, { id: "codex-auto-review", hidden: true, test_status: "untested" }];
const api = async (method, url, body, options) => {
  calls.push({ method, url, body, options });
  const pathname = url.split("?")[0];
  const query = new URLSearchParams(url.split("?")[1]);
  if (pathname.endsWith("/gpt-actions/preview")) return { action: body.action, request_id: "fixture-review" };
  if (pathname.endsWith("/gpt-actions/execute")) {
    assert.equal(body.request_id, "fixture-review");
    assert.equal(body.confirmed, true);
    actionCompleted = true;
    return { ok: true };
  }
  if (pathname.endsWith("/gpt-actions")) {
    if (actionCompleted) throw new Error("fixture history unavailable");
    return { history: [] };
  }
  const matching = allFixtures.filter(r => (!query.get("pool_kind") || r.pool_kind === query.get("pool_kind")) &&
    (!query.get("channel") || r.channel === query.get("channel")));
  if (pathname.endsWith("/options")) return { channels: [{ name: "gpt", channel_type: "gpt", pool_kinds: ["account"], loaded: true, can_proxy: true },
    { name: "fixture", channel_type: "openai", pool_kinds: ["key"], loaded: true, can_proxy: true }], groups: [], proxies: [] };
  if (pathname.endsWith("/summary")) return { totals: { total: matching.length, active: matching.length },
    categories: { account: 3, key: 1 }, channels: [], unassigned_today: 1, tracking_since: 1 };
  if (pathname.endsWith("/preview")) {
    if (nextPreview) { const pending = nextPreview; nextPreview = null; return pending; }
    if (selectionFixture) {
      if (body.ids_only) return { count:selectionFixture.length, ids:selectionFixture };
      return { count:body.ids.length,targets:body.ids.map(id=>({id,name:"fixture-"+id,version:"opening-"+id})) };
    }
    const targets = allFixtures.filter(r => (!body.ids || body.ids.includes(r.id)) &&
      (!body.filters?.pool_kind || body.filters.pool_kind === r.pool_kind)).map(r => ({ id: r.id, name: r.name, version: "v" }));
    if (body.ids_only) return { count: targets.length, ids: targets.map(t => t.id) };
    return { count: targets.length, targets };
  }
  if (pathname.endsWith("/bulk") && selectionFixture) {
    if (bulkResponse) return bulkResponse(body.ids);
    return { results: body.ids.map(id=>({id,ok:id!==selectionFixture[500],message:"fixture"})) };
  }
  if (pathname.endsWith("/bulk")) return { results: body.ids.map(id => ({ id, ok: true })), success: body.ids.length, failed: 0 };
  if (method === "PATCH" && body.temp_until && nextPause) {
    const pending = nextPause; nextPause = null; return pending;
  }
  if (method === "PATCH" && pendingSchedule.has(pathname)) return pendingSchedule.get(pathname).promise;
  if (nextStats && pathname.endsWith("/stats")) { const pending=nextStats; nextStats=null; return pending; }
  if (pathname.endsWith("/stats")) return { summary: usage(892), series: [{ day: "2026-11-02", requests: 892 }], models: [], recent: [], windows: { "5h": usage(1), "7d": usage(2) } };
  if (method === "PUT" && (pathname.endsWith("/4/plan") || pathname.endsWith("/2/plan"))) {
    const { expected_plan, ...plan } = JSON.parse(JSON.stringify(body));
    const gpt = pathname.endsWith("/2/plan");
    assert.deepEqual(expected_plan, gpt ? savedGptPlan : savedPlan);
    if (gpt) savedGptPlan = plan;
    else savedPlan = plan;
    return { ok: true };
  }
  if (pathname.endsWith("/tests") && nextHistory) { const pending = nextHistory; nextHistory = null; return pending; }
  if (pathname.endsWith("/tests")) return { history: [], plan: pathname.endsWith("/4/tests") ? savedPlan : pathname.endsWith("/2/tests") ? savedGptPlan : null };
  if (pathname.endsWith("/accounts/2") && method === "GET") {
    if (nextPlanAccount) { const pending=nextPlanAccount; nextPlanAccount=null; return pending; }
    return { account: planAccount };
  }
  if (pathname.endsWith("/2/models/detect")) {
    if (nextPlanDetection) { const pending=nextPlanDetection; nextPlanDetection=null; return pending; }
    if (failedDetection) throw new Error("fixture detection failed");
    return { models: planAccount.models.map(id => ({id})), allow_custom: false };
  }
  if (pathname.endsWith("/2/models")) return manualCatalog || { models: [{ id:"removed" }], allow_custom: false };
  if (pathname.endsWith("/accounts/4") && method === "GET") return { account: { ...keyFixture, test_models: [] } };
  if (pathname.endsWith("/models/detect")) {
    return { models: availableModels, source: "upstream", verified_count: 2, allow_custom: true, scan: { running: false, done: 10, total: 10 } };
  }
  if (pathname.endsWith("/models") && nextCatalog) { const pending = nextCatalog; nextCatalog = null; return pending; }
  if (pathname.endsWith("/models")) return { models: availableModels, source: "upstream", verified_count: 2, allow_custom: true, scan: { running: false }, fetched_at: 1 };
  if (method === "POST" && pathname.endsWith("/proxies")) return nextProxySave || { ok: true };
  if (/\/proxies\/\d+\/test$/.test(pathname)) {
    if (nextProxyTest) { const pending = nextProxyTest; nextProxyTest = null; return pending; }
    return { ok: true, latency_ms: 123, elapsed_ms: 123, http_status: 401, message: "Connected fixture" };
  }
  if (pathname.endsWith("/test") && nextTest) { const pending = nextTest; nextTest = null; return pending; }
  if (pathname.endsWith("/test")) return { ok: true, reply: "Hello from the selected model!", prompt: "hi", model: body.model, elapsed_ms: 125 };
  if (pathname.endsWith("/sync")) {
    if (nextSync) { const pending = nextSync; nextSync = null; return pending; }
    return { ok: true, account: fixtures[0] };
  }
  if (/\/accounts\/\d+$/.test(pathname)) return { account: fixtures[0] };
  if (nextList) return nextList(matching);
  return { accounts: matching, total: matching.length, generated_at: 1 };
};
const shared = fs.readFileSync(path.join(repo, "static/portal-shared.js"), "utf8");
const queryStart = shared.indexOf("  function qs(");
const downloadStart = shared.indexOf("  function download(", queryStart);
assert.ok(queryStart >= 0 && downloadStart > queryStart);
vm.runInContext(shared.slice(queryStart, downloadStart), context);
vm.runInContext(shared.slice(shared.indexOf("  function adminPath("), shared.indexOf("  const OPS_NAV")), context);
context.window.BitPortal = { api, narrow: V.ref(false), qs: context.qs, msg: { success() {}, warning(e) { warnings.push(e); }, error(e) { throw Error(e); } },
  adminPath: context.adminPath, useAdminDraftGuard() {},
  BASE: "", token: () => "cookie", authHeaders: () => ({ "X-CSRF-Token": "fixture-csrf" }), clearToken() {},
  nf: n => String(n || 0), usd: n => "$" + Number(n || 0).toFixed(4), MONO: {}, C: {},
  poolStateLabel: row => row.status_label,
  ic: name => V.h("svg", { "data-icon": name }),
  Ic: { props: ["name"], render() { return V.h("svg", { "data-icon": this.name }); } },
  usageHint: (label, content, options = {}) => V.h("button", { "aria-label": label, class: options.class }, content),
  stack: (a, b) => V.h("div", null, [a, V.h("small", null, String(b ?? ""))]),
  tag: (type, label) => { assert(["success", "warning", "error", "info", "default"].includes(type)); return V.h("span", null, label); },
  absTime: n => String(n), relTime: n => String(n), BarChart: passthrough };
context.window.BitPortalPages = { Load: passthrough };
context.window.BitPortalAdmin = { AdminIntro: passthrough, Channels: {
  props:["poolKind","channel"], data:()=>({busy:false,view:[{name:"empty-upstream"}]}),
  methods:{ openNew(){ this.busy=true; }, reload(){} },
  render() { return V.h("section",null,this.busy ? "Fixture connect" : this.poolKind+" upstream "+(this.channel||"all")); }
}, Admin: { components: {} } };
vm.runInContext(fs.readFileSync(path.join(repo, "static/portal-gpt.js"), "utf8"), context);
vm.runInContext(fs.readFileSync(path.join(repo, "static/portal-pool.js"), "utf8"), context);
const component = context.window.BitPortalPool.Pool;
assert.equal(context.window.BitPortalAdmin.Admin.components.Pool, component);
for (const entry of [component, context.window.BitPortalGPT.Operations]) {
  entry.render = V.compile(entry.template, { decodeEntities: text => text });
}
const node = (type, text = "") => ({ type, text, children: [], props: {}, parent: null });
const renderer = V.createRenderer({
  createElement: type => node(type), createText: text => node("text", text), createComment: text => node("comment", text),
  setText: (n, text) => { n.text = text; }, setElementText: (n, text) => { n.text = text; n.children = []; },
  patchProp: (n, key, oldValue, value) => { n.props[key] = value; },
  insert(n, parent, anchor = null) {
    if (n.parent) { const i = n.parent.children.indexOf(n); if (i >= 0) n.parent.children.splice(i, 1); }
    n.parent = parent; const i = anchor ? parent.children.indexOf(anchor) : -1;
    if (i < 0) parent.children.push(n); else parent.children.splice(i, 0, n);
  },
  remove(n) { if (n.parent) { const i = n.parent.children.indexOf(n); if (i >= 0) n.parent.children.splice(i, 1); } },
  parentNode: n => n.parent, nextSibling: n => n.parent?.children[n.parent.children.indexOf(n) + 1] || null,
});
const app = renderer.createApp(component);
const segmentSource = shared.slice(shared.indexOf("  const RubberSegment ="), shared.indexOf("  window.BitPortal = {"));
app.component("RubberSegment", vm.runInContext(segmentSource + "\nRubberSegment", context));
for (const name of new Set((component.template.match(/<n-[a-z-]+/g) || []).map(x => x.slice(1)))) {
  const pascal = name.split("-").map(s => s[0].toUpperCase() + s.slice(1)).join("");
  app.component(name, naive[pascal]);
}
app.config.errorHandler = error => { throw error; };
const target = node("root");
const textOf = n => n.text + n.children.map(textOf).join(" ");
(async () => {
  const apiSource = shared.slice(shared.indexOf("  const transportErrors ="), queryStart);
  for (const phase of ["headers", "body"]) {
    const timed = { BASE: "", Blob, AbortController, setTimeout, clearTimeout, token: () => "cookie", authHeaders: () => ({}), clearToken() {}, location: {} };
    timed.fetch = (_, options) => phase === "headers"
      ? new Promise((_, reject) => options.signal.addEventListener("abort", () => reject(new Error("aborted"))))
      : Promise.resolve({ ok: true, status: 200, json: () => new Promise((_, reject) => options.signal.addEventListener("abort", () => reject(new Error("aborted body")))) });
    vm.createContext(timed); vm.runInContext(apiSource, timed);
    await assert.rejects(timed.api("POST", "/fixture", {}, { timeout: 10 }), /测试请求等待超时/);
  }
  const instance = app.mount(target);
  await new Promise(resolve => setImmediate(resolve)); await V.nextTick();
  assert(textOf(target).includes("Fixture account 1"), "account name must render");
  assert(textOf(target).includes("account upstream all"));
  instance.channelPanel.openNew();
  await V.nextTick();
  assert(textOf(target).includes("Fixture connect"));
  instance.channelPanel.busy=false;
  await V.nextTick();
  assert(!textOf(target).includes("Fixture connect"));
  assert.equal(context.location.hash,"#/admin?tab=pool");
  assert(textOf(target).includes("892"));
  assert(textOf(target).includes("7"));
  for (const expected of ["账号池", "Key 池", "Plus", "5h", "7d", "18%", "1910000000", "1920000000"]) {
    assert(textOf(target).includes(expected), "GPT row must render " + expected);
  }
  assert(!textOf(target).includes("次窗口未提供"));
  const nodesOf = n => [n, ...n.children.flatMap(nodesOf)];
  const initialNodes = nodesOf(target);
  assert.equal(initialNodes.filter(n => n.props.class === "pool-gpt-window-hint").length, 3,
    "only the three actual 7d windows should render bars; missing 5h must not get a fake bar");
  assert(initialNodes.some(n => String(n.props["aria-label"]).includes("可用额度重置券：1 张")));
  assert(initialNodes.some(n => String(n.props["aria-label"]).includes("Codex 积分余额：0")));
  assert(initialNodes.some(n => String(n.props["aria-label"]).includes("未返回 5h")));
  assert.equal(calls.filter(call => call.url.endsWith("/sync")).length, 0, "fresh snapshot must not refetch upstream");
  assert.equal(instance.total, 3);
  const schedule = id => nodesOf(target).find(n => n.props["aria-label"] === "Fixture account " + id + "的调度开关");
  const first = Promise.withResolvers(), second = Promise.withResolvers();
  pendingSchedule.set("/admin/pool/accounts/1", first);
  pendingSchedule.set("/admin/pool/accounts/2", second);
  const firstChange = schedule(1).props.onUpdateValue(false);
  const secondChange = schedule(2).props.onUpdateValue(false);
  await V.nextTick();
  assert.equal(schedule(1).props.loading, true);
  assert.equal(schedule(2).props.loading, true);
  first.resolve({ ok: true });
  await firstChange; await V.nextTick();
  assert.equal(schedule(1).props.loading, false);
  assert.equal(schedule(2).props.loading, true);
  second.resolve({ ok: true });
  await secondChange; await V.nextTick();
  assert.equal(schedule(2).props.loading, false);
  pendingSchedule.clear();
  // A cooling account can still be enabled by the administrator. Keep
  // the same switch locked in either layout until its new state arrives.
  context.window.BitPortal.narrow.value = true;
  instance.layout = "cards";
  const cooling = { ...fixtures[0], schedulable:false, status:"cooldown", status_label:"冷却", group_ids:[9] };
  instance.rows[0] = cooling;
  await V.nextTick();
  assert.ok(schedule(1), "narrow account cards need the scheduling switch");
  assert.equal(schedule(1).props.value, true);
  assert.ok(textOf(target).includes("不可调度"));
  const heldScheduleList = Promise.withResolvers();
  nextList = () => heldScheduleList.promise;
  const beforeToggle = calls.length;
  const pauseFromCard = schedule(1).props.onUpdateValue(false);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(instance.loading, true);
  assert.equal(schedule(1).props.loading, true);
  assert.equal(schedule(2).props.loading, false);
  instance.layout = "list";
  await V.nextTick();
  assert.equal(schedule(1).props.disabled, true);
  await schedule(1).props.onUpdateValue(false);
  const toggles = calls.slice(beforeToggle).filter(call => call.method === "PATCH");
  assert.equal(toggles.length, 1);
  assert.equal(toggles[0].url, "/admin/pool/accounts/1");
  assert.deepEqual(JSON.parse(JSON.stringify(toggles[0].body)), { paused:true, expected_paused:false, expected_group_ids:[9] });
  nextList = null;
  heldScheduleList.resolve({accounts:[{ ...cooling, paused:true, status_label:"已停用" },...fixtures.slice(1)],total:3});
  await pauseFromCard;
  instance.layout = "cards";
  await V.nextTick();
  assert.equal(schedule(1).props.value, false);
  assert.equal(schedule(1).props.disabled, false);
  await schedule(1).props.onUpdateValue(true);
  assert.equal(calls.findLast(call=>call.method==="PATCH").body.expected_paused,true);
  assert.equal(schedule(1).props.value, true);
  nextList = async () => { throw new Error("schedule readback unavailable"); };
  await schedule(1).props.onUpdateValue(false);
  await V.nextTick();
  assert.equal(instance.error, "schedule readback unavailable");
  assert.equal(schedule(1).props.disabled, true);
  const beforeReadback = calls.length;
  await schedule(1).props.onUpdateValue(false);
  assert.equal(calls.length, beforeReadback, "stale rows must not submit after a failed readback");
  nextList = null;
  const recovering = instance.reload();
  await V.nextTick();
  assert.equal(schedule(1).props.disabled, true);
  await recovering;
  await V.nextTick();
  assert.equal(schedule(1).props.disabled, false);
  // Mobile cards have no table headers. Sorting there must still request
  // the full server-side order and feed the same state back to the table.
  const ordering = () => nodesOf(target).find(n => n.props["aria-label"] === "接入排序");
  const resetList = () => nodesOf(target).find(n => n.props.onClick && textOf(n).trim() === "重置");
  assert.ok(ordering(), "card users need an independent account sort control");
  assert.equal(ordering().props.value, "id.desc");
  instance.filters.q = "fixture";
  instance.page = 2;
  nextList = accounts => ({ accounts, total:43 });
  await V.nextTick();
  await instance.reload(false,false);
  instance.selected = [1,3];
  await V.nextTick();
  const byLimit = ordering().props.options.find(o => o.label === "并发上限降序");
  ordering().props["onUpdate:value"](byLimit.value);
  await V.nextTick();
  assert.equal(instance.page, 1);
  await instance.reload(false,false);
  const sorted = new URLSearchParams(calls.findLast(c=>c.url.startsWith("/admin/pool?")).url.split("?")[1]);
  assert.deepEqual(["sort","order","q","offset"].map(k=>sorted.get(k)),["concurrency","desc","fixture","0"]);
  assert.deepEqual(Array.from(instance.selected), [1,3]);
  instance.layout = "list";
  await V.nextTick();
  assert.equal(instance.columns.find(c=>c.key==="concurrency").sortOrder, "descend");
  const grid = nodesOf(target).find(n => n.props["onUpdate:sorter"]);
  grid.props["onUpdate:sorter"]({columnKey:"name",order:"ascend"});
  instance.layout = "cards";
  await V.nextTick();
  assert.equal(ordering().props.value, "name.asc");
  nextList = null;
  resetList().props.onClick();
  await V.nextTick();
  assert.equal(instance.filters.q, "");
  assert.equal(ordering().props.value, "id.desc");
  ordering().props["onUpdate:value"]("priority.asc");
  await V.nextTick();
  await instance.reload(false,false);
  assert.equal(resetList().props.disabled, false, "sort alone can be reset");
  assert.ok(textOf(target).includes("优先级（越小越优先）"));
  resetList().props.onClick();
  await V.nextTick();
  await instance.reload(false,false);
  assert.equal(resetList().props.disabled,true);
  context.window.BitPortal.narrow.value = false;
  instance.autoSecs = 5;
  const pauses = () => calls.filter(c => c.method === "PATCH" && c.body.temp_until);
  for (const layout of ["list", "cards"]) {
    instance.layout = layout;
    await V.nextTick();
    const menu = nodesOf(target).find(n => n.props.options?.some(o => o.key === "pause_temp"));
    assert.ok(menu, layout + " needs the temporary pause action");
    let finishSelection, selecting;
    if (layout === "cards") {
      nextPreview = new Promise(resolve => { finishSelection = resolve; });
      selecting = instance.selectAllResults();
    }
    menu.props.onSelect("pause_temp");
    await V.nextTick();
    const dialog = nodesOf(target).find(n => n.props.title === "临时暂停调度");
    assert.ok(dialog, layout + " must open the pause dialog");
    const before = instance.countdown;
    poll();
    assert.equal(instance.countdown, before);
    const button = label => nodesOf(dialog).find(n => n.props.onClick && textOf(n).trim() === label);
    if (layout === "list") {
      button("取消").props.onClick();
      assert.equal(pauses().length, 0);
    } else {
      const inputs = nodesOf(dialog).filter(n => n.props["onUpdate:value"]);
      inputs.find(n => n.props.min === 1).props["onUpdate:value"](15);
      inputs.find(n => n.props.placeholder === "暂停原因").props["onUpdate:value"]("maintenance");
      const earliest = Math.floor(Date.now() / 1000) + 900;
      const submit = button("确认暂停").props.onClick;
      let complete;
      nextPause = new Promise(resolve => { complete = resolve; });
      const saving = submit();
      await submit();
      finishSelection({ ids: [], count: 0 });
      await selecting;
      await V.nextTick();
      assert.equal(button("取消").props.disabled, true);
      assert.equal(dialog.props.closable, false);
      await submit();
      complete({ ok: true });
      await saving;
      instance.clearSelection();
      assert.equal(pauses().length, 1);
      const [{url, body}] = pauses();
      assert.equal(url, "/admin/pool/accounts/" + instance.rows[0].id);
      assert.equal(body.temp_reason, "maintenance");
      assert(body.temp_until >= earliest && body.temp_until <= Math.floor(Date.now() / 1000) + 900);
    }
    await V.nextTick();
    assert.equal(instance.pausing.show, false);
    poll();
    assert.equal(instance.countdown, before - 1);
  }
  instance.autoSecs = 0;
  instance.layout = "list";
  await V.nextTick();
  instance.options.proxies = [{ id: 77, name: "Fixture proxy", address: "http://proxy.example.test:8080", accounts: 0 }];
  instance.proxy.show = true; await V.nextTick();
  assert(!textOf(target).includes("输入格式"));
  assert(!textOf(target).includes("代理协议"));
  assert.equal(instance.proxy.name, "");
  instance.proxy.name = "  My proxy  ";
  instance.proxy.url = "proxy.example.test:8080:fixture:secret";
  await instance.saveProxy();
  const savedProxy = calls.find(call => call.url.endsWith("/proxies") && call.method === "POST");
  assert.deepEqual(JSON.parse(JSON.stringify(savedProxy.body)), { name: "My proxy", url: "proxy.example.test:8080:fixture:secret" });
  assert.equal(instance.proxy.name, "");
  assert.equal(instance.proxy.url, "");
  instance.options.proxies = [{ id: 77, name: "Fixture proxy", address: "http://proxy.example.test:8080", accounts: 0 }];
  await V.nextTick();
  assert(textOf(target).includes("测试 GPT"));
  let resolveProxy;
  nextProxyTest = new Promise(resolve => { resolveProxy = resolve; });
  const proxyRequest = instance.testProxy(77);
  assert.equal(instance.proxyTests[77].running, true);
  await instance.testProxy(77);
  assert.equal(calls.filter(call => call.url.endsWith("/proxies/77/test")).length, 1);
  assert.equal(calls.find(call => call.url.endsWith("/proxies/77/test")).options.timeout, 15000);
  resolveProxy({ ok: true, latency_ms: 123, message: "Connected fixture" });
  await proxyRequest; await V.nextTick();
  assert.equal(instance.proxyTests[77].running, false);
  assert.equal(instance.proxyTests[77].latency_ms, 123);
  nextProxyTest = Promise.reject(new Error("fixture connection failure"));
  await instance.testProxy(77); await V.nextTick();
  assert.equal(instance.proxyTests[77].running, false);
  assert.equal(instance.proxyTests[77].ok, false);
  assert(textOf(target).includes("fixture connection failure"));
  const pendingProxy = Promise.withResolvers();
  nextProxySave = pendingProxy.promise;
  Object.assign(instance.proxy, { name: "first", url: "http://one.example.test:3128" });
  const savingProxy = instance.saveProxy();
  Object.assign(instance.proxy, { name: "second", url: "http://two.example.test:3128" });
  pendingProxy.resolve({ ok: true });
  await savingProxy;
  assert.equal(instance.proxy.name, "second");
  assert.equal(instance.proxy.url, "http://two.example.test:3128");
  nextProxySave = null;
  await instance.saveProxy();
  assert.equal(instance.proxy.name, "");
  assert.equal(instance.proxy.url, "");
  instance.proxy.show = false;
  await instance.selectAllResults();
  assert.equal(instance.selected.length, 3);
  instance.openEditor(instance.rows[0]); await V.nextTick();
  assert(textOf(target).includes("访问凭据") || textOf(target).includes("更新凭据"));
  instance.editor.show = false;
  await instance.openBatch("pause"); await V.nextTick();
  assert.equal(instance.batch.targets.length, 3);
  await instance.runBatch(); await V.nextTick();
  assert.equal(instance.batch.done, 3);
  assert.equal(instance.selected.length, 0);
  const request = calls.find(call => call.url.endsWith("/bulk"));
  assert.equal(request.body.ids.length, 3);
  assert.equal(Object.keys(request.body.versions).length, 3);
  assert.equal(request.body.pool_kind, "account");
  instance.batch.show = false;
  await instance.openBatch("edit", [1]);
  Object.assign(instance.batchFields, { priority: true, note: true, group_ids: true, proxy_id: true });
  Object.assign(instance.batchForm, { priority: 12, note: "first draft", group_ids: [11], proxy_id: 77 });
  instance.batch.show = false;
  await instance.openBatch("edit", [2]);
  assert.equal(Object.values(instance.batchFields).some(Boolean), false, "cancelled edits must not follow a new selection");
  assert.equal(instance.batchForm.note, "");
  assert.equal(instance.batchForm.proxy_id, null);
  const beforeInvalidEdit = calls.length;
  await instance.runBatch();
  assert.match(instance.batch.error, /至少一个/);
  assert.equal(calls.length, beforeInvalidEdit, "invalid local edits should not refresh the pool");
  assert.equal(instance.selected.length, 0);
  instance.batchFields.concurrency = true;
  instance.batchForm.concurrency = 4;
  await instance.runBatch();
  const secondEdit = calls.findLast(call => call.url.endsWith("/bulk")).body;
  assert.deepEqual(Array.from(secondEdit.ids), [2]);
  assert.deepEqual({ ...secondEdit.changes }, { concurrency: 4 });
  instance.batch.show = false;
  await instance.openBatch("edit", [1, 2]);
  await V.nextTick();
  const numericEdit = () => nodesOf(target).find(n => n.props.class === "pool-batch-fields");
  const editSubmit = () => nodesOf(target).find(n => n.props.onClick && textOf(n).trim() === "确认批量编辑");
  const beforeLimits = calls.length;
  for (const [label, key, invalid, valid] of [
    ["最大并发", "concurrency", [1.5, 10001], 0],
    ["优先级", "priority", [-1, 100001], 100000],
    ["每分钟请求上限", "base_rpm", [1.5, 100001, "-1", "0.1", "100001"], "100000"],
    ["账号倍率", "rate_multiplier", [10000.1, NaN], 0.25],
    ["每日成本额度", "quota_daily_limit", [-1, Infinity], 0],
  ]) {
    const check = nodesOf(numericEdit()).find(n => n.props["onUpdate:checked"] && textOf(n).trim() === label);
    check.props["onUpdate:checked"](true);
    await V.nextTick();
    assert.equal(instance.batchForm[key], null, "checking " + label + " must not apply an implicit default");
    assert.equal(editSubmit().props.disabled, true);
    assert.ok(textOf(numericEdit()).includes("请填写" + label));
    const input = nodesOf(numericEdit()).find(n => n.props["input-props"]?.["aria-label"] === label);
    for (const value of [null, "", "  ", "1e-9999", ...invalid]) {
      input.props["onUpdate:value"](value);
      await V.nextTick();
      assert.equal(instance.batchForm[key], value, "preserve invalid text until corrected");
      assert.equal(editSubmit().props.disabled, true);
      await instance.runBatch();
      assert.equal(calls.length, beforeLimits, "invalid values must not write or refresh the account list");
    }
    input.props["onUpdate:value"](valid);
    await V.nextTick();
    assert.equal(editSubmit().props.disabled, false);
  }
  await editSubmit().props.onClick();
  const explicitLimits = calls.findLast(call => call.url.endsWith("/bulk")).body;
  assert.deepEqual(Array.from(explicitLimits.ids), [1, 2]);
  assert.deepEqual({ ...explicitLimits.changes }, {
    priority:100000, concurrency:0, base_rpm:100000, rate_multiplier:0.25, quota_daily_limit:0,
  });
  instance.batch.show = false;
  instance.selected = [1, 2];
  for (const item of [fixtures[2], fixtures[1]]) {
    await instance.rowAction("delete", item);
    await instance.runBatch();
    assert.deepEqual(Array.from(instance.selected), item.id === 3 ? [1, 2] : [1], "single-row removal preserves other checked rows");
    instance.batch.show = false;
  }
  instance.clearSelection();
  await instance.openDetails(instance.rows[0], "stats"); await V.nextTick();
  assert.equal(instance.detail.stats.summary.requests, 892);
  instance.detail.stats.summary.requests = 0; await V.nextTick();
  assert(textOf(target).includes("还没有本站调用记录"));
  assert(!nodesOf(target).some(n => n.type === "h3" && textOf(n).includes("模型分布")));
  assert(!nodesOf(target).some(n => n.type === "h3" && textOf(n).includes("最近请求")));
  assert(textOf(target).includes("上游繁忙"));
  const noModels = { ...keyFixture, test_models: [] };
  assert(!instance.menuOptions(noModels).find(option => option.key === "plan").disabled);
  await instance.rowAction("plan", noModels); await V.nextTick();
  const planAction = label => nodesOf(target).find(n => n.props.onClick && textOf(n).trim() === label);
  assert.equal(instance.planForm.model, "removed");
  assert.equal(planAction("测试一次").props.disabled, true);
  assert.equal(planAction("保存计划").props.disabled, true);
  assert(textOf(target).includes("可以关闭原计划"));
  instance.planForm.enabled = false;
  instance.planForm.interval_seconds = 300;
  await V.nextTick();
  assert.equal(planAction("测试一次").props.disabled, true);
  assert.equal(planAction("保存计划").props.disabled, false);
  await planAction("保存计划").props.onClick(); await V.nextTick();
  assert.deepEqual(savedPlan, { model: "removed", interval_seconds: 1800, enabled: false });
  assert.equal(planAction("保存计划").props.disabled, true);
  await instance.openDetails(fixtures[1], "tests"); await V.nextTick();
  assert.equal(instance.planForm.model, "removed");
  assert.equal(planAction("测试一次").props.disabled, true);
  assert.equal(planAction("保存计划").props.disabled, true);
  assert(!instance.modelHint(fixtures[1]).includes("输入模型 ID"));
  assert.deepEqual(Array.from(instance.planOptions, option => option.value), ["fixture-model"]);
  instance.planForm.interval_seconds = 300;
  instance.planForm.enabled = false;
  await V.nextTick();
  assert.equal(planAction("保存计划").props.disabled, false);
  await planAction("保存计划").props.onClick(); await V.nextTick();
  assert.deepEqual(savedGptPlan, { model: "removed", interval_seconds: 1800, enabled: false });
  instance.planForm.enabled = true;
  instance.planForm.model = "fixture-model";
  await V.nextTick();
  assert.equal(planAction("测试一次").props.disabled, false);
  await planAction("保存计划").props.onClick(); await V.nextTick();
  assert.deepEqual(savedGptPlan, { model: "fixture-model", interval_seconds: 1800, enabled: true });
  const switching = instance.openDetails(instance.rows[0], "stats");
  assert.equal(instance.detail.plan, null);
  assert.equal(instance.planForm.model, "");
  await switching;
  const donatedAccount = {id: 88, channel: "contributed", identity: "demo", shared_key: true, capabilities: ["chat"], models: ["paused", "chat"], test_models: ["chat"]};
  instance.openTest(donatedAccount); await V.nextTick();
  assert.equal(instance.test.model, "chat");
  assert.equal(instance.modelsFor(donatedAccount).length, 1);
  assert(textOf(target).includes("贡献者的上游额度"));
  assert.equal(instance.canTest({...donatedAccount, test_models: []}), false);
  instance.openTest(instance.rows[0]);
  await new Promise(resolve => setImmediate(resolve)); await V.nextTick();
  assert.equal(instance.modelsFor(instance.test.row).length, 10);
  assert.equal(instance.test.model, "fixture-model");
  const hiddenOption = instance.modelsFor(instance.test.row).find(option => option.value === "codex-auto-review");
  assert(hiddenOption);
  assert.equal(hiddenOption.disabled, undefined);
  assert(textOf(target).includes("可选 10 个型号"));
  assert(!calls.some(call => call.url.endsWith("/models/detect")));
  await instance.loadTestModels(instance.test.row, true); await V.nextTick();
  assert.equal(instance.modelsFor(instance.test.row).length, 10);
  assert.equal(instance.test.model, "fixture-model");
  assert.equal(calls.find(call => call.url.endsWith("/models/detect")).method, "POST");
  instance.test.model = "manual-fixture-model";
  await instance.runTest(); await V.nextTick();
  assert.equal(instance.test.result.reply, "Hello from the selected model!");
  assert(textOf(target).includes("Hello from the selected model!"));
  assert.equal(calls.find(call => /\/accounts\/\d+\/test$/.test(call.url)).body.model, "manual-fixture-model");
  assert.equal(calls.find(call => /\/accounts\/\d+\/test$/.test(call.url)).options.timeout, 35000);
  assert.equal(instance.detail.tab, "stats");
  const testsTab = nodesOf(target).find(n => n.type === "button" && textOf(n).trim() === "测试与计划");
  testsTab.props.onClick();
  await V.nextTick();
  assert.equal(instance.detail.tab, "tests");
  assert.equal(testsTab.props["aria-pressed"], true);
  for (const reopen of [false, true]) {
    const oldHistory = Promise.withResolvers();
    nextHistory = oldHistory.promise;
    const previousTest = instance.runTest();
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(nextHistory, null);
    assert.equal(instance.test.running, false);
    nextHistory = { history: [{ id: 2, ok: true, reply: "newest answer", elapsed_ms: 125 }] };
    if (reopen) {
      instance.test.show = false;
      instance.detail.show = false;
      await instance.openDetails(instance.rows[0], "tests");
      await instance.openTest(instance.rows[0]);
      oldHistory.reject(new Error("obsolete history error"));
    } else {
      await instance.runTest();
      oldHistory.resolve({ history: [{ id: 1, ok: true, reply: "obsolete answer", elapsed_ms: 200 }] });
    }
    await previousTest; await V.nextTick();
    assert.equal(instance.detail.error, "");
    assert.equal(instance.detail.history[0].reply, "newest answer");
    assert.ok(textOf(target).includes("newest answer"));
  }
  let finishTest, finishCatalog;
  nextTest = new Promise(resolve => { finishTest = resolve; });
  const testing = instance.runTest();
  await V.nextTick();
  assert.equal(instance.test.running, true);
  instance.test.elapsed = 12; await V.nextTick();
  assert(textOf(target).includes("测试中 · 12 秒"));
  nextCatalog = new Promise(resolve => { finishCatalog = resolve; });
  finishTest({ ok: false, error: "账号测试超时", error_code: 408 });
  await testing; await V.nextTick();
  assert.equal(instance.test.running, false, "a stalled catalog refresh must not keep the test spinning");
  assert(textOf(target).includes("账号测试超时"));
  finishCatalog({ models: availableModels, image_models: [{ id: "gpt-image-2-web", name: "ChatGPT Web 生图", backend: "web", test_status: "untested" }], source: "verified", scan: { running: false } });
  await new Promise(resolve => setImmediate(resolve));
  instance.setTestKind("image");
  assert.equal(instance.test.model, "gpt-image-2-web");
  assert(instance.modelsFor(instance.test.row, "image")[0].label.includes("ChatGPT Web 生图"));
  assert(!instance.modelsFor(instance.test.row).some(option => option.value === "gpt-image-2-web"));
  instance.test.prompt = "A fictional orange cat";
  let imageRequest;
  context.fetch = async (url, options) => {
    imageRequest = { url, options };
    const frames = ': keepalive\n\nevent: progress\ndata: {"message":"正在生成图片"}\n\nevent: result\ndata: ' +
      JSON.stringify({ ok: true, kind: "image", model: "fixture-model", elapsed_ms: 37000, images: [{ mime_type: "image/png", b64_json: "fixture-pixels" }] }) + '\n\n';
    const bytes = new TextEncoder().encode(frames); let position = 0;
    return { ok: true, body: { getReader: () => ({ read: async () => position >= bytes.length ? { done: true } :
      { done: false, value: bytes.slice(position, position += 7) }, cancel: async () => {} }) } };
  };
  await instance.runTest(); await V.nextTick();
  assert.equal(instance.test.running, false);
  assert.equal(imageRequest.url, "/api/admin/pool/accounts/1/test-image");
  assert.equal(JSON.parse(imageRequest.options.body).prompt, "A fictional orange cat");
  assert.equal(JSON.parse(imageRequest.options.body).model, "gpt-image-2-web");
  assert(nodesOf(target).some(n => n.type === "img" && n.props.src === "data:image/png;base64,fixture-pixels"));
  assert(textOf(target).includes("点击图片放大查看"));
  assert(!textOf(nodesOf(target).find(n => n.props.class === "pool-test-conversation")).includes("hi"));
  context.fetch = async () => ({ ok: true, body: { getReader: () => ({ read: async () => ({ done: true }), cancel: async () => {} }) } });
  await instance.runTest(); await V.nextTick();
  assert.equal(instance.test.running, false, "an interrupted image stream must release the test button");
  assert(instance.test.error.includes("未收到测试结果"));
  assert.equal(instance.test.result, null);
  instance.setTestKind("chat"); await V.nextTick();
  assert.equal(instance.test.result, null);
  instance.test.show = false;
  // A sync started before opening the drawer must not displace the newer
  // account read, even if stats keep the drawer in its loading state.
  for (const release of ["before-stats", "after-stats"]) {
    const oldSync=Promise.withResolvers(), stats=Promise.withResolvers();
    nextSync=oldSync.promise;
    const earlier=instance.syncAccount(fixtures[1],true);
    assert.equal(nextSync,null);
    planAccount={...fixtures[1],models:["current"],test_models:["current"]};
    nextStats=stats.promise;
    const opening=instance.openDetails(fixtures[1],"tests");
    await new Promise(resolve=>setImmediate(resolve));
    assert.equal(instance.detail.loading,true);
    const completeSync=async()=>{
      planAccount={...planAccount,plan_type:"pro",gpt_sync:{updated_at:1987654321}};
      oldSync.resolve({ok:true,account:{...fixtures[1],models:["stale"],test_models:["stale"]}});
      await earlier; await V.nextTick();
      for (const visible of [instance.detail.row,instance.rows.find(r=>r.id===2)]) {
        assert.equal(visible.plan_type,"pro");
        assert.equal(visible.gpt_sync.updated_at,1987654321);
        assert.deepEqual(Array.from(visible.test_models),["current"]);
      }
    };
    if(release==="before-stats") await completeSync();
    stats.resolve({summary:usage(892),series:[],models:[],recent:[],windows:{"5h":usage(1),"7d":usage(2)}});
    await opening; await V.nextTick();
    instance.planForm.interval_seconds=900;
    if(release==="after-stats") await completeSync();
    assert.deepEqual(Array.from(instance.planOptions,o=>o.value),["current"]);
    assert.equal(instance.planForm.interval_seconds,900);
    instance.detail.show=false;
  }
  planAccount=fixtures[1];
  await instance.openDetails(fixtures[1], "tests");
  const detectPlan = () => instance.loadTestModels(instance.detail.row, true);
  instance.planForm.interval_seconds = 300;
  // A sync started on this same open account can arrive after model detection.
  const slowSync=Promise.withResolvers();
  nextSync=slowSync.promise;
  const loadingOldSync=instance.syncAccount(instance.detail.row,true);
  planAccount={...fixtures[1],models:["detected"],test_models:["detected"]};
  await detectPlan();
  slowSync.resolve({ok:true,account:{...fixtures[1],models:["stale"],test_models:["stale"]}});
  await loadingOldSync;
  instance.detail.tab="info"; await V.nextTick();
  instance.detail.tab="tests"; await V.nextTick();
  await new Promise(resolve=>setImmediate(resolve));
  assert.deepEqual(Array.from(instance.planOptions,o=>o.value),["detected"]);
  assert.equal(instance.planForm.interval_seconds,300);
  assert.equal(instance.planForm.enabled,true);
  // Switching tabs within the same drawer must not strand a committed
  // manifest behind the model cache. Test both sides of the detail request.
  for (const stage of ["detection", "detail"]) {
    const gate=Promise.withResolvers();
    const id="fresh-"+stage;
    planAccount={...fixtures[1],models:[id,"paused"],test_models:[id]};
    if (stage==="detection") nextPlanDetection=gate.promise;
    else nextPlanAccount=gate.promise;
    const detecting=detectPlan();
    await new Promise(resolve=>setImmediate(resolve)); await V.nextTick();
    assert.equal(instance.planBusy,true);
    instance.detail.tab="info"; await V.nextTick();
    gate.resolve(stage==="detection" ? {models:planAccount.models.map(id=>({id}))} : {account:planAccount});
    await detecting; await V.nextTick();
    instance.detail.tab="tests"; await V.nextTick();
    await new Promise(resolve=>setImmediate(resolve));
    assert.deepEqual(Array.from(instance.planOptions,o=>o.value),[id]);
    assert.equal(instance.planForm.model,"fixture-model");
    assert.equal(instance.planForm.interval_seconds,300);
    assert.equal(instance.planForm.enabled,true);
    assert.equal(planAction("测试一次").props.disabled,true);
    assert.equal(planAction("保存计划").props.disabled,true);
    instance.planForm.model=id; await V.nextTick();
    assert.equal(planAction("保存计划").props.disabled,false);
    instance.planForm.model="fixture-model";
  }
  planAccount = { ...fixtures[1], models: ["paused", "replacement"], test_models: ["replacement"] };
  await detectPlan(); await V.nextTick();
  assert.deepEqual(Array.from(instance.planOptions, o => o.value), ["replacement"]);
  manualCatalog = { models: [{ id:"replacement" }], allow_custom:false };
  await instance.openTest(instance.detail.row); await V.nextTick();
  assert.deepEqual(Array.from(instance.modelsFor(instance.test.row), o => o.value), ["replacement"]);
  assert.equal(instance.test.model, "replacement");
  assert.match(instance.modelHint(instance.test.row), /可选 1 个型号/);
  instance.test.show = false;
  assert.equal(instance.planForm.model, "fixture-model");
  assert.equal(instance.planForm.interval_seconds, 300);
  assert.equal(instance.planForm.enabled, true);
  assert.equal(planAction("测试一次").props.disabled, true);
  assert.equal(planAction("保存计划").props.disabled, true);
  instance.planForm.model = "replacement";
  await V.nextTick();
  await planAction("保存计划").props.onClick(); await V.nextTick();
  assert.deepEqual(savedGptPlan, { model: "replacement", interval_seconds: 300, enabled: true });
  planAccount = { ...planAccount, test_models: [] };
  await detectPlan(); await V.nextTick();
  assert.equal(instance.planOptions.length, 0);
  instance.planForm.enabled = false;
  instance.planForm.interval_seconds = 3600;
  await V.nextTick();
  await planAction("保存计划").props.onClick(); await V.nextTick();
  assert.deepEqual(savedGptPlan, { model: "replacement", interval_seconds: 300, enabled: false });
  failedDetection = true;
  await detectPlan(); await V.nextTick();
  assert(textOf(target).includes("fixture detection failed"));
  failedDetection = false;
  const detailGate = Promise.withResolvers();
  nextPlanAccount = detailGate.promise;
  const reloading = detectPlan();
  await new Promise(resolve => setImmediate(resolve)); await V.nextTick();
  assert.equal(nextPlanAccount, null);
  assert.equal(planAction("保存计划").props.disabled, true);
  await instance.openDetails(fixtures[0], "tests");
  detailGate.resolve({ account: { ...fixtures[1], models: ["late"] } });
  await reloading; await V.nextTick();
  assert.equal(instance.detail.row.id, 1);
  assert.deepEqual(Array.from(instance.planOptions, o => o.value), ["fixture-model"]);
  instance.detail.show = false;
  // Manual detection without a drawer must refresh the account's eligible
  // choices as well, even when the cached catalog describes an older model.
  manualCatalog = { models: [{ id:"fixture-model" }], allow_custom:false };
  await instance.openTest(fixtures[1]); await V.nextTick();
  assert.equal(instance.test.model, "fixture-model");
  planAccount = { ...fixtures[1], models: ["paused", "manual"], test_models: ["manual"] };
  await instance.loadTestModels(instance.test.row, true);
  assert.deepEqual(Array.from(instance.modelsFor(instance.test.row), o => o.value), ["manual"]);
  assert.equal(instance.test.model, "manual");
  planAccount = { ...planAccount, test_models: [] };
  await instance.loadTestModels(instance.test.row, true);
  assert.equal(instance.modelsFor(instance.test.row).length, 0);
  assert.equal(instance.test.model, null);
  instance.test.show = false;
  const staleRow = { ...fixtures[1], models: ["paused", "usable"] };
  // A list replacement during sync triggers a second account read. A model
  // detection completing later must win even if the drawer has closed.
  for (const drawer of ["closed","opened-then-closed","switched"]) {
    instance.test.show=false;
    instance.detail.show=false;
    const before={...fixtures[1],models:["before"],test_models:[]};
    planAccount=before;
    manualCatalog={models:[{id:"before"}],allow_custom:false};
    await instance.openTest(staleRow);
    const job=Promise.withResolvers(),oldRead=Promise.withResolvers();
    nextSync=job.promise;
    const syncing=instance.syncAccount(staleRow,true);
    if (drawer==="closed") {
      const index=instance.rows.findIndex(r=>r.id===2);
      instance.rows[index]={...before};
    } else await instance.openDetails(staleRow,"tests");
    nextPlanAccount=oldRead.promise;
    job.resolve({ok:true,account:before});
    await new Promise(resolve=>setImmediate(resolve));
    assert.equal(nextPlanAccount,null);
    planAccount={...fixtures[1],models:["after"],test_models:["after"]};
    await instance.loadTestModels(instance.test.row,true);
    if(drawer==="switched") await instance.openDetails(fixtures[0]);
    else instance.detail.show=false;
    oldRead.resolve({account:before});
    await syncing;await V.nextTick();
    const current=instance.rows.find(r=>r.id===2);
    assert.deepEqual(Array.from(current.test_models),["after"],drawer);
    assert.equal(instance.canTest(current),true);
    assert.equal(instance.test.model,"after");
  }
  instance.detail.show=false;
  instance.test.show=false;
  // The detection result also feeds the manual modal. If sync has already
  // read a newer account, its filtered model list must win in all three views.
  planAccount={...fixtures[1],models:["alpha","beta"],test_models:["alpha","beta"]};
  manualCatalog={models:planAccount.models.map(id=>({id})),allow_custom:false};
  await instance.openDetails(staleRow,"tests");
  await instance.openTest(staleRow);
  const prePauseAccount=planAccount,syncReply=Promise.withResolvers(),detectRead=Promise.withResolvers();
  nextSync=syncReply.promise;
  const pendingSync=instance.syncAccount(staleRow,true);
  nextPlanAccount=detectRead.promise;
  const detectingWhileSyncing=instance.loadTestModels(instance.test.row,true);
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(nextPlanAccount,null);
  planAccount={...prePauseAccount,test_models:["beta"]};
  syncReply.resolve({ok:true,account:planAccount});
  await pendingSync;
  detectRead.resolve({account:prePauseAccount});
  await detectingWhileSyncing;
  await V.nextTick();
  for(const view of [instance.detail.row,instance.rows.find(r=>r.id===2),instance.test.row])
    assert.deepEqual(Array.from(view.test_models),["beta"]);
  assert.deepEqual(Array.from(instance.planOptions,o=>o.value),["beta"]);
  assert.deepEqual(Array.from(instance.modelsFor(instance.test.row),o=>o.value),["beta"]);
  assert.equal(instance.test.model,"beta");
  instance.detail.show=false;
  instance.test.show=false;
  manualCatalog={models:[{id:"alpha"},{id:"beta"}],allow_custom:false};
  await instance.openTest(staleRow);
  instance.test.model="beta";
  const retryRead=Promise.withResolvers();
  manualCatalog=retryRead.promise;
  await instance.runTest(); await V.nextTick();
  retryRead.reject(new Error("background unavailable"));
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(instance.test.result.ok,true);
  assert.equal(instance.test.model,"beta");
  assert.equal(instance.modelCatalog[2].error,"background unavailable");
  assert.deepEqual(Array.from(instance.modelsFor(instance.test.row),o=>o.value),["alpha","beta"]);
  instance.test.show=false;
  await instance.openTest(staleRow);await V.nextTick();
  assert.equal(instance.test.model,null);
  assert.equal(planAction("发送测试请求").props.disabled,true);
  instance.test.show=false;

  // A dashboard already read the previous selection when detection committed.
  // Return it after closing both dialogs. A re-read must cover filters and totals too.
  const pendingPage=Promise.withResolvers();
  let pageReads=0;
  const oldAccount={...fixtures[1],models:["before"],test_models:[]};
  planAccount=oldAccount;
  manualCatalog={models:[{id:"before"}],allow_custom:false};
  await instance.openDetails(oldAccount,"tests");
  await instance.openTest(staleRow);
  nextList=matching=>{
    if (++pageReads===1) return pendingPage.promise;
    return {accounts:matching.map(r=>r.id===2?planAccount:r),total:matching.length,
      summary:{totals:{total:matching.length},channels:[]},generated_at:2};
  };
  const pendingReload=instance.reload();
  await V.nextTick();
  assert.equal(pageReads,1);
  planAccount={...fixtures[1],models:["new"],test_models:["new"]};
  await instance.loadTestModels(instance.test.row,true);
  assert.deepEqual(Array.from(instance.planOptions,o=>o.value),["new"]);
  assert.equal(instance.test.model,"new");
  instance.detail.show=false;
  instance.test.show=false;
  pendingPage.resolve({accounts:[oldAccount],total:1,summary:{totals:{total:1}},generated_at:1});
  await pendingReload;
  nextList=null;
  await V.nextTick();
  const newAccount=instance.rows.find(r=>r.id===2);
  assert.deepEqual(Array.from(newAccount.test_models),["new"]);
  assert.deepEqual(Array.from(newAccount.models),["new"]);
  assert.equal(instance.canTest(newAccount),true);
  assert.equal(pageReads,2);
  assert.equal(instance.total,instance.rows.length);
  assert.equal(instance.summary.totals.total,instance.total);

  // A manual read or a tab change can observe an external pause without a detection.
  for(const entry of ["manual","tab"]) {
    savedGptPlan={model:"alpha",interval_seconds:3600,enabled:true};
    planAccount={...fixtures[1],models:["alpha","beta"],test_models:["alpha","beta"]};
    manualCatalog={models:planAccount.models.map(id=>({id})),allow_custom:false};
    await instance.openDetails(planAccount,entry==="tab"?"info":"tests");
    await V.nextTick();
    await new Promise(resolve=>setImmediate(resolve));
    instance.planForm.interval_seconds=300;
    planAccount={...planAccount,test_models:["beta"]};
    manualCatalog={models:[{id:"beta"}],allow_custom:false};
    if(entry==="manual") {
      await instance.openTest(instance.detail.row,"alpha");
      assert.equal(instance.test.model,"beta");
      instance.test.show=false;
    } else {
      instance.detail.tab="tests"; await V.nextTick();
      await new Promise(resolve=>setImmediate(resolve));
    }
    await V.nextTick();
    assert.deepEqual(Array.from(instance.planOptions,o=>o.value),["beta"],entry);
    assert.equal(instance.planForm.interval_seconds,300);
    assert.equal(instance.planForm.model,"alpha");
    assert.equal(planAction("测试一次").props.disabled,true);
    instance.planForm.enabled=false;
    await V.nextTick();
    await instance.savePlan();
    assert.deepEqual(savedGptPlan,{model:"alpha",interval_seconds:3600,enabled:false});
    instance.detail.show=false;
  }

  // The model GET can precede a policy change and the following account GET.
  for(const allowed of [["beta"],[]]) {
    planAccount={...fixtures[1],models:["alpha","beta"],test_models:["alpha","beta"]};
    manualCatalog={models:planAccount.models.map(id=>({id})),allow_custom:false};
    await instance.openDetails(planAccount,"tests");
    await instance.openTest(instance.detail.row);
    const late=Promise.withResolvers();
    nextPlanAccount=late.promise;
    await instance.runTest();
    await new Promise(resolve=>setImmediate(resolve));
    assert.equal(nextPlanAccount,null);
    planAccount={...planAccount,test_models:allowed};
    late.resolve({account:planAccount});
    await new Promise(resolve=>setImmediate(resolve));
    await V.nextTick();
    assert.deepEqual(Array.from(instance.planOptions,o=>o.value),allowed);
    assert.deepEqual(Array.from(instance.modelsFor(instance.test.row),o=>o.value),allowed);
    assert.equal(instance.test.model,allowed[0]??null);
    assert.equal(instance.test.result.ok,true);
    assert.equal(!!planAction("发送测试请求").props.disabled,!allowed.length);
    instance.test.show=false;
    instance.detail.show=false;
  }

  // A settings save has its own GET. It must follow the same per-account ordering.
  for (const newer of ["drawer","detection"]) {
    const oldSetup=Promise.withResolvers();
    planAccount={...fixtures[1],models:["alpha"],test_models:["alpha"]};
    const originalSetup=planAccount;
    manualCatalog={models:[{id:"alpha"}],allow_custom:false};
    await instance.openDetails(planAccount,"tests");
    await new Promise(resolve=>setImmediate(resolve));
    nextPlanAccount=oldSetup.promise;
    const savedSetup=instance.syncMappings(fixtures[1].id);
    await new Promise(resolve=>setImmediate(resolve));
    assert.equal(nextPlanAccount,null);
    instance.planForm.interval_seconds=900;
    instance.planForm.enabled=true;
    if(newer==="drawer") await instance.openDetails(fixtures[0]);
    else {
      planAccount={...fixtures[1],models:["beta"],test_models:["beta"]};
      await instance.loadTestModels(instance.detail.row,true);
    }
    oldSetup.resolve({account:originalSetup});
    await savedSetup;
    if (newer==="drawer") assert.equal(instance.detail.row.id,fixtures[0].id);
    else {
      assert.deepEqual(Array.from(instance.planOptions,o=>o.value),["beta"]);
      assert.deepEqual(Array.from(instance.rows.find(r=>r.id===2).test_models),["beta"]);
      assert.equal(instance.planForm.interval_seconds,900);
      assert.equal(instance.planForm.enabled,true);
    }
    instance.detail.show=false;
  }

  // Opening a plan starts two reads. Either may fall on the far side of
  // a model pause, independently of the order their responses arrive in.
  const priorPlan=savedGptPlan;
  savedGptPlan=null;
  for (const cached of [false,true]) for (const stale of ["account","catalog","neither"]) {
    instance.detail.tab="info";
    await V.nextTick();
    if (cached) instance.modelCatalog[2]={models:[{id:"obsolete"}],allow_custom:false};
    else delete instance.modelCatalog[2];
    const before={...fixtures[1],models:["alpha","beta"],test_models:["alpha","beta"]};
    planAccount={...before,test_models:["beta"]};
    const oldAccount=Promise.withResolvers(),oldCatalog=Promise.withResolvers();
    nextPlanAccount=oldAccount.promise;
    manualCatalog=oldCatalog.promise;
    const start=calls.length;
    const opening=instance.openDetails(before,"tests");
    await V.nextTick();
    const publishAccount=()=>oldAccount.resolve({account:stale==="account"?before:planAccount});
    const publishCatalog=()=>oldCatalog.resolve({allow_custom:false,
      models:(stale==="catalog"?before:planAccount).test_models.map(id=>({id}))});
    if (cached !== (stale==="account")) {
      publishCatalog();
      await V.nextTick();
      publishAccount();
    } else {
      publishAccount();
      await V.nextTick();
      publishCatalog();
    }
    await opening;
    await new Promise(resolve=>setImmediate(resolve));
    assert.deepEqual(Array.from(instance.planOptions,o=>o.value),["beta"],stale);
    assert.deepEqual(Array.from(instance.modelsFor(instance.detail.row),o=>o.value),["beta"],stale);
    assert.equal(instance.planForm.model,"beta");
    assert.equal(calls.slice(start).filter(c=>c.url.endsWith("/accounts/2/models")).length,1);
    assert.equal(calls.slice(start).filter(c=>c.url.endsWith("/accounts/2")).length,stale==="neither"?1:2);
    instance.detail.show=false;
  }
  savedGptPlan=priorPlan;

  const firstCatalog = Promise.withResolvers();
  manualCatalog = firstCatalog.promise;
  const checking = instance.openTest(staleRow);
  await V.nextTick();
  assert.equal(planAction("发送测试请求").props.disabled, true);
  firstCatalog.resolve({models:[{id:"usable"}], allow_custom:false});
  await checking; await V.nextTick();
  assert.equal(instance.test.model, "usable");
  assert.deepEqual(Array.from(instance.modelsFor(instance.test.row),o=>o.value), ["usable"]);
  for (const stage of ["old-first", "old-last", "background-failed"]) {
    const old=Promise.withResolvers(),fresh=Promise.withResolvers();
    manualCatalog=old.promise;
    const previous=stage==="background-failed" ? instance.loadTestModels(instance.test.row,false,"refresh") : instance.openTest(staleRow);
    instance.test.show=false;
    await V.nextTick();
    manualCatalog=fresh.promise;
    const reopened=instance.openTest(staleRow);
    await V.nextTick();
    const oldResult={models:[{id:"paused"}],allow_custom:false};
    if (stage==="old-first") {
      old.resolve(oldResult);
      await previous; await V.nextTick();
      assert.equal(instance.test.checking,true);
      assert.equal(instance.modelLoading[2],true);
      assert.equal(planAction("发送测试请求").props.disabled,true);
    }
    fresh.resolve({models:[{id:"usable"}],allow_custom:false});
    if (stage!=="old-first") {
      await new Promise(resolve=>setImmediate(resolve));
      assert.equal(instance.test.model,"usable");
      if (stage==="old-last") old.resolve(oldResult);
      else old.reject(new Error("earlier catalog failed"));
    }
    await Promise.all([previous,reopened]); await V.nextTick();
    assert.equal(instance.test.model,"usable");
    assert.equal(instance.test.checking,false);
    assert.equal(instance.modelCatalog[2].error,undefined);
    assert.deepEqual(Array.from(instance.modelsFor(instance.test.row),o=>o.value),["usable"]);
  }
  const pendingDetect=Promise.withResolvers();
  nextPlanDetection=pendingDetect.promise;
  const detectingOnClose=instance.loadTestModels(instance.test.row,true);
  instance.test.show=false;
  await V.nextTick();
  const afterDetect=Promise.withResolvers();
  manualCatalog=afterDetect.promise;
  const openingDuringDetect=instance.openTest(staleRow);
  pendingDetect.resolve({models:[{id:"paused"}],allow_custom:false});
  await detectingOnClose; await V.nextTick();
  assert.equal(planAction("发送测试请求").props.disabled,true);
  afterDetect.resolve({models:[{id:"usable"}],allow_custom:false});
  await openingDuringDetect;
  assert.equal(instance.test.model,"usable");
  for (const stage of ["detection", "detail"]) {
    const gate = Promise.withResolvers(), id = "manual-" + stage;
    planAccount = { ...fixtures[1], models: ["paused", id], test_models: [id] };
    if (stage === "detection") nextPlanDetection = gate.promise;
    else nextPlanAccount = gate.promise;
    const detecting = instance.loadTestModels(instance.test.row,true);
    await new Promise(resolve=>setImmediate(resolve)); await V.nextTick();
    assert.equal(planAction("发送测试请求").props.disabled, true);
    instance.test.show = false;
    await V.nextTick();
    gate.resolve(stage === "detection" ? {models:planAccount.models.map(id=>({id})),allow_custom:false} : {account:planAccount});
    await detecting;
    assert.deepEqual(Array.from(instance.rows.find(r=>r.id===2).test_models), [id]);
    manualCatalog = {models:[{id}],allow_custom:false};
    await instance.openTest(staleRow); await V.nextTick();
    assert.deepEqual(Array.from(instance.modelsFor(instance.test.row),o=>o.value), [id]);
    assert.equal(instance.test.model,id);
  }
  await instance.runTest();
  assert.equal(calls.findLast(call=>call.url.endsWith("/accounts/2/test")).body.model,"manual-detail");
  await new Promise(resolve=>setImmediate(resolve));
  instance.test.show = false;
  manualCatalog = {models:[], allow_custom:false};
  await instance.openTest(staleRow); await V.nextTick();
  assert.equal(instance.test.model,null);
  assert.equal(planAction("发送测试请求").props.disabled,true);
  instance.test.show = false;
  instance.clearSelection();
  // A delayed select-all must not re-enable bulk actions after clearing
  // or overwrite a new set of individually selected rows.
  instance.selected = [1];
  await V.nextTick();
  const hasSelectionBar = () => nodesOf(target).some(n => n.props.class === "pool-selection-bar");
  assert.ok(hasSelectionBar());
  const pendingAll = Promise.withResolvers();
  nextPreview = pendingAll.promise;
  const clearing = instance.selectAllResults();
  assert.equal(instance.selectingAll, true);
  await V.nextTick();
  const beforePendingSelection = calls.length;
  assert.equal(planAction("批量编辑").props.disabled, true);
  await instance.openBatch("edit");
  await instance.exportAccounts();
  assert.equal(instance.batch.show, false);
  assert.equal(calls.length, beforePendingSelection, "pending select-all must not use the old selection");
  instance.clearSelection();
  assert.equal(instance.selectingAll, false);
  pendingAll.resolve({ ids: [1,2,3], count: 3 });
  await clearing;
  assert.equal(instance.selected.length, 0);
  assert.equal(instance.allResults, false);
  await V.nextTick();
  assert.ok(!hasSelectionBar());
  instance.selected = [1];
  const oldAll = Promise.withResolvers(), newAll = Promise.withResolvers();
  nextPreview = oldAll.promise;
  const earlier = instance.selectAllResults();
  instance.selected = [2];
  assert.equal(instance.selectingAll, false);
  nextPreview = newAll.promise;
  const later = instance.selectAllResults();
  oldAll.resolve({ ids: [1,2,3], count: 3 });
  await earlier;
  assert.deepEqual(Array.from(instance.selected), [2]);
  assert.equal(instance.selectingAll, true);
  newAll.resolve({ ids: [2,3], count: 2 });
  await later;
  assert.deepEqual(Array.from(instance.selected), [2,3]);
  assert.equal(instance.allResults, true);
  assert.equal(instance.selectingAll, false);
  instance.clearSelection();
  const oldPage = Promise.withResolvers();
  nextList = () => oldPage.promise;
  const listing = instance.reload(false, false);
  nextList = null;
  let resolveStaleSelection;
  nextPreview = new Promise(resolve => { resolveStaleSelection = resolve; });
  const selecting = instance.selectAllResults();
  instance.filters.q = "changed filter";
  await V.nextTick();
  assert.equal(instance.rows.length, 0, "previous filter results must not remain selectable during debounce");
  oldPage.resolve({ accounts: [fixtures[1]], total: 1, generated_at: 2 });
  await listing; await V.nextTick();
  assert.equal(instance.rows.length, 0, "a previous page must not repopulate the new filter");
  assert.equal(instance.total, 0);
  assert.equal(instance.loading, true);
  resolveStaleSelection({ ids: [99], count: 1 });
  await selecting;
  assert.equal(instance.selected.length, 0, "stale selection must not cross filter scopes");
  instance.filters.q = "all";
  await V.nextTick();
  const startSearch = calls.length;
  await instance.reload(false, false);
  await V.nextTick();
  assert.ok(planAction("批量修改筛选结果"), "filtered edits do not require selecting a seed row");
  await planAction("全选筛选结果").props.onClick();
  const search = calls.slice(startSearch);
  for (const path of ["/admin/pool", "/admin/pool/summary"]) {
    const request = search.find(call => call.url.split("?")[0] === path);
    assert.equal(new URLSearchParams(request.url.split("?")[1]).get("q"), "all");
  }
  assert.equal(search.find(call => call.url.endsWith("/preview")).body.filters.q, "all");
  assert.deepEqual(Array.from(instance.selected), [1,2,3]);
  await V.nextTick();
  assert.equal(planAction("批量修改筛选结果"), undefined);
  instance.clearSelection();
  await V.nextTick();
  const pendingScope = Promise.withResolvers();
  nextPreview = pendingScope.promise;
  const editingScope = planAction("批量修改筛选结果").props.onClick();
  await V.nextTick();
  assert.equal(planAction("全选筛选结果").props.disabled, true);
  instance.selected = [2];
  pendingScope.resolve({ids:[1,2,3],count:3});
  await editingScope;
  assert.equal(instance.batch.show, false, "a delayed scope must not supersede a manual selection");
  assert.deepEqual(Array.from(instance.selected), [2]);
  instance.clearSelection();
  await V.nextTick();
  nextPreview = Promise.resolve({ids:[1,2,99], count:3});
  await planAction("批量修改筛选结果").props.onClick();
  assert.match(warnings.at(-1), /筛选结果已变化/);
  assert.equal(instance.batch.show, false, "a replaced visible account must invalidate a same-size result");
  selectionFixture = [...Array.from({ length:22 }, (_,i)=>i+1), "9007199254740993"];
  nextList = accounts => ({accounts,total:selectionFixture.length});
  await instance.reload(false, false);
  nextList = null;
  const beforeScope = calls.length;
  await planAction("批量修改筛选结果").props.onClick();
  await V.nextTick();
  const scopeCalls = calls.slice(beforeScope);
  assert.deepEqual(scopeCalls.map(c=>c.url), ["/admin/pool/preview","/admin/pool/preview"]);
  assert.equal(scopeCalls[0].body.ids_only, true);
  assert.equal(scopeCalls[0].body.filters.q, "all");
  assert.deepEqual(Array.from(scopeCalls[1].body.ids), selectionFixture);
  assert.deepEqual(Array.from(instance.batch.targets,r=>r.id), selectionFixture);
  assert.ok(instance.batch.ready && instance.batch.edit);
  planAction("取消").props.onClick();
  assert.equal(instance.batch.show, false);
  assert.equal(instance.selected.length, 0, "cancelling filtered edits must not leave all accounts selected");
  selectionFixture = null;
  instance.filters.q = "";
  await V.nextTick();
  await instance.reload(false, false);
  assert.equal(instance.rows.length, 3);
  assert.equal(instance.loading, false);
  let resolveOldPreview;
  nextPreview = new Promise(resolve => { resolveOldPreview = resolve; });
  const oldPreview = instance.openBatch("delete", [1]);
  await instance.openBatch("pause", [2]);
  resolveOldPreview({ targets: [{ id: 1 }], count: 1 });
  await oldPreview;
  assert.equal(instance.batch.action, "pause");
  assert.equal(instance.batch.targets[0].id, 2, "late preview must not replace the current operation targets");
  instance.batch.show = false;
  for (const replaced of [false, true]) {
    const firstChunk = Promise.withResolvers(), start = calls.length;
    nextPreview = firstChunk.promise;
    const abandoned = instance.openBatch("edit", Array.from({ length: 1001 }, (_, i) => i + 1));
    instance.batch.show = false;
    if (replaced) await instance.openBatch("pause", [2]);
    firstChunk.resolve({ targets: [{ id: 1 }], count: 1 });
    await abandoned;
    const previewSizes = calls.slice(start).filter(call => call.url.endsWith("/preview")).map(call => call.body.ids.length);
    assert.deepEqual(previewSizes, replaced ? [500, 1] : [500], "closed previews must stop requesting subsequent chunks");
    assert.deepEqual(Array.from(instance.batch.targets, row => row.id), replaced ? [2] : []);
    instance.batch.show = false;
  }
  let resolveSync;
  nextSync = new Promise(resolve => { resolveSync = resolve; });
  const syncing = instance.syncAccount(instance.rows[0], true);
  instance.page = 3; instance.selected = [1];
  instance.switchPool("key");
  assert.equal(instance.rows.length, 0, "category change must immediately clear stale rows");
  await V.nextTick(); await instance.reload();
  assert.equal(instance.page, 1);
  assert.equal(instance.selected.length, 0);
  assert.equal(instance.total, 1);
  assert.equal(instance.rows[0].id, 4);
  assert.equal(instance.channelOptions.length, 1);
  assert.equal(instance.typeOptions[0].value, "apikey");
  resolveSync({ ok: true, account: fixtures[0] });
  await syncing; await V.nextTick();
  assert.equal(instance.rows[0].id, 4, "late GPT sync must not reinsert an account into key pool");
  const current = { ...instance.rows[0], can_map_models: true, model_version: "opening", model_routes: { a: "a" }, group_ids: [] };
  instance.openEditor(current);
  instance.editor.form.group_ids = [1];
  current.model_routes = null;
  current.model_version = "new";
  await instance.saveEditor();
  const edit = calls.find(c => c.method === "PATCH" && c.url.endsWith("/accounts/4")).body;
  assert.deepEqual(JSON.parse(JSON.stringify(edit.expected_model_routes)), { a: "a" });
  assert.equal(edit.expected_model_version, "opening");
  assert.equal(edit.expected_paused, false);
  assert.deepEqual(Array.from(edit.expected_group_ids), []);
  assert.deepEqual(Array.from(edit.group_ids), [1]);
  await instance.setPaused({ ...current, paused: true, group_ids: [1] }, false);
  const resume = calls.findLast(c => c.method === "PATCH" && c.url.endsWith("/accounts/4")).body;
  assert.deepEqual(JSON.parse(JSON.stringify(resume)), {
    paused: false, expected_paused: true, expected_model_version: "new", expected_model_routes: null, expected_group_ids: [1],
  });
  const namedGpt={ ...current, channel:"gpt", channel_type:"openai", models:["ordinary"] };
  instance.openEditor(namedGpt);
  assert.equal(instance.editingGpt,false);
  assert.equal(instance.menuOptions(namedGpt).find(o=>o.key==="oauth").disabled,true);
  const prior=calls.length;
  instance.queueVisibleSync([namedGpt],true);
  await instance.saveEditor();
  assert.equal(calls.slice(prior).some(c=>c.url.endsWith("/sync")),false);
  const namedEdit=calls.slice(prior).find(c=>c.method==="PATCH").body;
  assert.equal(namedEdit.expected_model_version,"new");
  assert.equal(namedEdit.gpt_settings,undefined);
  for (const enabled of [true, false]) {
    const legacy = { ...current, proxy_id: 17, channel: "mp-fixture", can_proxy: false, can_duplicate: true };
    const copyDisabled = r => instance.menuOptions(r).find(o => o.key === "duplicate").disabled;
    assert.equal(copyDisabled(legacy), false);
    assert.equal(copyDisabled({ ...legacy, account_type: "apikey", can_duplicate: false }), true);
    const openLegacy = async () => {
      instance.options.channels.push({ name: legacy.channel, pool_kinds: ["key"], loaded: true, can_proxy: false });
      instance.options.proxies.push({ id:17, name:"fixture", enabled });
      instance.openEditor(legacy);
      await V.nextTick();
    };
    const lastEdit = () => calls.findLast(c => c.method === "PATCH" && c.url.endsWith("/accounts/4")).body;
    await openLegacy();
    assert.equal(instance.proxyOptions.find(o => o.value === 17).label, "fixture");
    instance.editor.form.note = "keep existing proxy";
    await instance.saveEditor();
    assert.equal(Object.hasOwn(lastEdit(), "proxy_id"), false);
    await openLegacy();
    const clear = nodesOf(target).find(n => n.props.onClick && textOf(n).trim() === "恢复直连");
    assert(clear);
    clear.props.onClick();
    await instance.saveEditor();
    assert.equal(lastEdit().proxy_id, null);
    instance.openEditor({ ...legacy, managed: true, can_map_models: false, can_duplicate: false });
    instance.editor.form.proxy_id = null;
    await instance.saveEditor();
    assert.equal(lastEdit().proxy_id, null);
    assert.equal(lastEdit().expected_model_version, "new");
    assert.equal(lastEdit().expected_model_routes, null);
    instance.options.channels.push({ name: legacy.channel, pool_kinds: ["key"], loaded: true, can_proxy: false });
    await instance.rowAction("duplicate", legacy);
    assert.equal(instance.editor.form.proxy_id, null);
    instance.editor.form.identity = "direct-copy";
    await instance.saveEditor();
    const copy = calls.findLast(c => c.method === "POST" && c.url.endsWith("/accounts/4/duplicate"));
    assert.equal(copy.body.proxy_id, null);
    assert.equal(legacy.proxy_id, 17);
  }
  const previewCalls = () => calls.filter(c => c.url.endsWith("/preview"));
  const beforeAll = previewCalls().length;
  await instance.selectAllResults();
  assert.deepEqual(Array.from(instance.selected), [4]);
  assert.equal(previewCalls().length, beforeAll + 1);
  assert.equal(previewCalls().at(-1).body.ids_only, true);
  await instance.openBatch("edit", Array.from({length: 1001}, (_,i) => i + 1));
  assert.deepEqual(previewCalls().slice(beforeAll + 1).map(c => c.body.ids.length), [500,500,1]);
  assert.deepEqual(Array.from(instance.batch.targets, t => t.id), [4]);
  await V.nextTick();
  assert.match(instance.batch.error, /1001.*1.*重新选择/);
  assert.equal(planAction("确认批量编辑").props.disabled, true);
  const beforeMismatch = calls.length;
  instance.batchFields.priority = true;
  instance.batchForm.priority = 12;
  await instance.runBatch();
  assert.equal(calls.length, beforeMismatch, "missing IDs must not silently shrink a batch");
  instance.batch.show = false;
  for (const ids of [[4, 4], [4, 6]]) {
    nextPreview = Promise.resolve({targets:ids.map(id => ({id, name:"fixture", version:"v"}))});
    await instance.openBatch("delete", [4, 5]);
    await V.nextTick();
    assert.equal(planAction("确认删除账号").props.disabled, true);
    const beforeDelete = calls.length;
    await instance.runBatch();
    assert.equal(calls.length, beforeDelete, "matching counts alone are insufficient");
    instance.batch.show = false;
  }
  await instance.openBatch("pause");
  instance.clearSelection();
  const beforeClear = calls.length;
  await instance.runBatch();
  assert.equal(calls.length, beforeClear, "clearing a selection must invalidate its preview");
  assert.match(instance.batch.error, /重新选择/);
  instance.batch.show = false;
  selectionFixture = Array.from({length:1001},(_,i)=>2000-i);
  selectionFixture.splice(500,2,"9007199254740993","9007199254740992");
  const previous = calls.length;
  await instance.selectAllResults();
  await instance.openBatch("pause");
  assert.deepEqual(Array.from(instance.batch.targets, t=>t.id),selectionFixture);
  await V.nextTick();
  const visibleTargets = () => nodesOf(target).find(n => n.props.class === "pool-target-list");
  const targetNames = () => nodesOf(visibleTargets()).filter(n => n.type === "strong").map(n => n.text);
  assert.equal(targetNames().length, 100, "large previews render one page at a time");
  const turnPreview = p => nodesOf(target).find(n => n.props["aria-label"] === "操作预览分页").props["onUpdate:page"](p);
  turnPreview(6);
  await V.nextTick();
  assert.deepEqual(targetNames(), selectionFixture.slice(500, 600).map(id => "fixture-" + id));
  turnPreview(11);
  await V.nextTick();
  assert.deepEqual(targetNames(), ["fixture-" + selectionFixture.at(-1)]);
  await instance.runBatch();
  const sent = calls.slice(previous);
  assert.deepEqual(sent.filter(c=>c.url.endsWith("/preview")).map(c=>c.body.ids_only?"select":c.body.ids.length),["select",500,500,1]);
  const applied = sent.filter(c=>c.url.endsWith("/bulk"));
  assert.equal(applied.length,11);
  assert.deepEqual(applied.flatMap(c=>Array.from(c.body.ids)),selectionFixture);
  for(const {body} of applied) for(const id of body.ids) assert.equal(body.versions[id],"opening-"+id);
  assert.deepEqual(Array.from(instance.selected),[selectionFixture[500]]);
  instance.batch.show=false;
  selectionFixture=[selectionFixture[500]];
  await instance.openBatch("pause");
  const pendingBatch = Promise.withResolvers();
  bulkResponse = () => pendingBatch.promise;
  await V.nextTick();
  const confirmPause = planAction("确认停用调度").props.onClick;
  const beforeRetry = calls.length;
  const retry = confirmPause();
  const duplicate = confirmPause();
  await instance.openBatch("delete");
  assert.equal(calls.length, beforeRetry + 1, "a running batch cannot be submitted twice or replaced");
  assert.equal(instance.batch.action, "pause");
  pendingBatch.resolve({results:[{id:selectionFixture[0],ok:true}]});
  await Promise.all([retry, duplicate]);
  bulkResponse = null;
  const afterRetry = calls.length;
  await confirmPause();
  assert.equal(calls.length, afterRetry, "a completed preview cannot be replayed");
  const retried=calls.filter(c=>c.url.endsWith("/bulk")).at(-1).body;
  assert.deepEqual(Array.from(retried.ids),["9007199254740993"]);
  assert.deepEqual(Object.keys(retried.versions),["9007199254740993"]);
  assert.equal(instance.selected.length,0);
  instance.batch.show = false;
  // Model choices come from the entire preview, including accounts off the current page.
  selectionFixture = ["9007199254740993", 798, 799];
  await instance.selectAllResults();
  const testTargets = selectionFixture.map((id, i) => ({
    id, name:"fixture-" + id, version:"v" + id, channel:"fixture",
    test_models:i === 1 ? ["alpha"] : ["alpha","second"],
  }));
  nextPreview = { targets:testTargets, count:3 };
  await instance.openBatch("test");
  await V.nextTick();
  assert.equal(calls.at(-1).body.action,"test");
  const modelPicker = nodesOf(target).find(n => n.props["aria-label"] === "批量测试模型");
  assert.deepEqual(Array.from(modelPicker.props.options, o => [o.value,o.count]), [["alpha",3],["second",2]]);
  modelPicker.props["onUpdate:value"]("second");
  await V.nextTick();
  assert.match(textOf(target),/1 个账号不支持此模型/);
  assert.equal(instance.batchTargets.length,2);
  const startTest = calls.length;
  await planAction("确认测试 2 个账号").props.onClick();
  await V.nextTick();
  const tested = calls.slice(startTest).filter(c=>c.url.endsWith("/bulk")).map(c=>c.body);
  assert.deepEqual(tested.map(b=>[b.ids[0],b.model,b.versions[b.ids[0]]]),[
    ["9007199254740993","second","v9007199254740993"], [799,"second","v799"],
  ]);
  assert.equal(instance.batch.done,2);
  assert.match(textOf(target),/已完成 2 \/ 2/);
  assert.deepEqual(Array.from(instance.selected),[798]);
  instance.batch.show=false;
  // Losing the first response is not proof that the upstream test never ran.
  selectionFixture = [800, 801];
  await instance.selectAllResults();
  await instance.openBatch("test");
  await V.nextTick();
  bulkResponse = () => { throw new Error("fixture connection lost"); };
  assert.equal(instance.batch.model,null);
  const confirmTest = planAction("确认测试账号").props.onClick;
  await confirmTest();
  await V.nextTick();
  assert.equal(instance.batch.done, 0);
  assert.equal(instance.batch.error, "fixture connection lost");
  assert.equal(Object.hasOwn(calls.findLast(c=>c.url.endsWith("/bulk")).body,"model"),false);
  assert.match(textOf(target), /2 个账号未确认执行结果/);
  assert.deepEqual(Array.from(instance.selected), selectionFixture);
  assert.equal(planAction("确认测试账号"), undefined);
  const afterDisconnect = calls.length;
  await confirmTest();
  assert.equal(calls.length, afterDisconnect, "an interrupted test requires a new preview");
  instance.batch.show = false;
  // Re-open only the edits that failed, without applying the previously
  // submitted settings to successful accounts or a newer account version.
  selectionFixture = [804, "9007199254740993", "9007199254740992"];
  await instance.selectAllResults();
  await instance.openBatch("edit");
  Object.assign(instance.batchFields, { priority:true, note:true });
  Object.assign(instance.batchForm, { priority:12, note:"keep this edit" });
  bulkResponse = ids => ({ results:ids.map((id,i)=>({id,ok:i===0,message:"fixture"})) });
  await instance.runBatch();
  await V.nextTick();
  const failedEdits = selectionFixture.slice(1);
  assert.deepEqual(Array.from(instance.selected), failedEdits);
  const review = planAction("重新预览失败项");
  assert.ok(review, "a failed edit should not require retyping the draft");
  nextPreview = Promise.reject(new Error("preview offline"));
  await review.props.onClick();
  await V.nextTick();
  assert.equal(instance.batch.error, "preview offline");
  assert.deepEqual(Array.from(instance.failedResults, r => r.id), failedEdits);
  assert.equal(planAction("确认批量编辑"), undefined);
  assert.ok(planAction("重新预览失败项"), "a read failure should allow another preview");
  const delayedReview = Promise.withResolvers();
  nextPreview = delayedReview.promise;
  const beforeReview = calls.length;
  const reviewing = review.props.onClick();
  await review.props.onClick();
  assert.equal(calls.length, beforeReview + 1);
  assert.deepEqual(Array.from(previewCalls().at(-1).body.ids), failedEdits);
  const editTargets = failedEdits.map(id=>({id, name:"fixture-"+id, version:"opening-"+id}));
  delayedReview.resolve({targets:editTargets});
  await reviewing;
  await V.nextTick();
  assert.equal(calls.length, beforeReview + 1, "re-preview must not submit edits");
  assert.deepEqual(Array.from(instance.batch.targets, row=>row.id), failedEdits);
  assert.equal(instance.batch.done, 0);
  assert.equal(instance.failedResults.length, 0);
  assert.equal(instance.batchForm.note, "keep this edit");
  assert.equal(instance.batchFields.priority, true);
  await planAction("确认批量编辑").props.onClick();
  await V.nextTick();
  const edited = calls.findLast(c=>c.url.endsWith("/bulk")).body;
  assert.deepEqual(Array.from(edited.ids), failedEdits);
  assert.deepEqual({...edited.changes}, {priority:12,note:"keep this edit"});
  assert.deepEqual(Object.keys(edited.versions), failedEdits);
  const beforeConflict = calls.length;
  nextPreview = Promise.resolve({targets:[{...editTargets[1],version:"newer"}]});
  await planAction("重新预览失败项").props.onClick();
  await V.nextTick();
  assert.match(instance.batch.error, /9007199254740992.*变更/);
  assert.equal(planAction("确认批量编辑"), undefined);
  assert.equal(planAction("重新预览失败项"), undefined);
  await instance.runBatch();
  assert.equal(calls.length, beforeConflict + 1, "changed versions require checking current settings");
  instance.batch.show = false;
  await instance.openBatch("edit");
  assert.equal(instance.batchForm.note, "", "unrelated previews never inherit the retry draft");
  instance.batchFields.concurrency = true;
  instance.batchForm.concurrency = 0;
  bulkResponse = () => { throw new Error("edit result unknown"); };
  await instance.runBatch();
  await V.nextTick();
  assert.equal(instance.batch.error, "edit result unknown");
  assert.equal(planAction("重新预览失败项"), undefined, "an unknown result is not a confirmed failure");
  instance.batch.show = false;
  selectionFixture = Array.from({length: 201}, (_, i) => 800 + i);
  let okReads = 0;
  bulkResponse = ids => ({ results: ids.map(id => ({ id, get ok() { okReads++; return false; }, message: "retry" })) });
  await instance.selectAllResults();
  await instance.openBatch("pause");
  assert.equal(instance.targetPage, 1);
  await instance.runBatch();
  await V.nextTick();
  assert.equal(okReads, 201, "classify each result once, without scanning previous chunks again");
  assert.deepEqual(Array.from(instance.selected), selectionFixture);
  assert.equal(instance.visibleFailures.length, 100);
  nodesOf(target).find(n => n.props["aria-label"] === "失败结果分页").props["onUpdate:page"](3);
  await V.nextTick();
  assert.deepEqual(Array.from(instance.visibleFailures, item => item.id), [1000]);
  instance.batch.show = false;
  bulkResponse = ids => {
    if (ids[0] === 900) throw new Error("second batch offline");
    return { results: ids.map(id => ({ id, ok: id !== 805, message: "retry" })) };
  };
  await instance.openBatch("pause");
  assert.equal(instance.failurePage, 1);
  await instance.runBatch();
  assert.equal(instance.batch.error, "second batch offline");
  assert.equal(instance.batch.done, 100);
  assert.deepEqual(Array.from(instance.selected), [805, ...selectionFixture.slice(100)]);
  bulkResponse = null;
  instance.clearSelection();
  selectionFixture = null;
  instance.batch.show = false;
  instance.filters.status="dead";
  await instance.channelsChanged("empty-upstream");
  await V.nextTick();
  assert(textOf(target).includes("key upstream empty-upstream"));
  assert(!textOf(target).includes("还没有添加 Key"));
  assert(!textOf(target).includes("新建 Key") && !textOf(target).includes("渠道设置"));
  assert.equal(instance.filters.status,null);
  assert.equal(instance.total,0);
  assert.equal(instance.selected.length,0);
  assert(instance.channelsOnly);
  instance.focusChannel(null);
  await instance.reload();
  assert.equal(instance.total,1);
  assert(!instance.channelsOnly);
  // A completed operation must refresh its account even if history is unavailable.
  instance.switchPool("account");
  await instance.reload();
  await instance.openDetails(instance.rows[0], "gpt");
  await new Promise(resolve => setImmediate(resolve));
  const actionButton = label => nodesOf(target).find(n => n.props.onClick && textOf(n).trim() === label);
  await actionButton("预览使用 1 张重置券").props.onClick();
  await V.nextTick();
  const confirmation = nodesOf(target).find(n => n.props["onUpdate:checked"] && textOf(n).includes("确认执行并消耗"));
  confirmation.props["onUpdate:checked"](true);
  await V.nextTick();
  const beforeExecution = calls.length;
  await actionButton("确认执行").props.onClick();
  await new Promise(resolve => setImmediate(resolve));
  assert.ok(!actionButton("确认执行"), "a completed review must no longer offer execution");
  assert.ok(textOf(target).includes("操作已完成"));
  assert.ok(textOf(target).includes("fixture history unavailable"));
  assert.ok(calls.slice(beforeExecution).some(c => c.method === "GET" && c.url.endsWith("/accounts/1")));
  app.unmount();
  console.log("Production Vue compile, GPT row fields, category scope, late sync, cross-page selection, preview, batch execution and details passed.");
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
