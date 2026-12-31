// Execute production normalization without a browser or generated screenshots.
const fs = require("fs");
const vm = require("vm");
const assert = require("assert/strict");
const path = require("path");
const source = fs.readFileSync(path.join(__dirname, "../static/portal-shared.js"), "utf8");
const context = {};
vm.createContext(context);
vm.runInContext(source.slice(source.indexOf("  function normUsage("), source.indexOf("  const tpsOf =")), context);
const row = { input_tokens: 179, output_tokens: 19, pricing_snapshot: { total_ctx: 32179, cache_read_tokens: 32000, cache_write_tokens: 0 } };
const old = context.normUsage(row);
assert.equal(old.cacheRead, 32000);
assert.equal(old.cacheWrite, null, "old default zero must not pretend to be a reported write counter");
assert.equal(old.cache, 32000);
const measured = context.normUsage({ ...row, token_source: "upstream",
  pricing_snapshot: { cache_usage_version: 4, total_ctx: 179, cache_read_tokens: 0, cache_write_tokens: null } });
assert.equal(measured.cacheRead, 0);
assert.equal(measured.cacheWrite, null);
assert.equal(measured.cacheMissing, "无有效上报");
assert.equal(measured.legacyCache, false);
assert.equal(old.cacheMissing, "未记录");
for (const write of [0, 100, null]) {
  const current = context.normUsage({ ...row, pricing_snapshot: { ...row.pricing_snapshot, cache_usage_version: 2, cache_write_tokens: write } });
  assert.equal(current.cacheWrite, write);
}
assert.equal(context.normUsage({ ...row, pricing_snapshot: { cache_usage_version: 2, cache_read_tokens: null, cache_write_tokens: null } }).cacheRead, null);
const split = context.normUsage({ input_tokens: 1000, output_tokens: 20,
  pricing_snapshot: { cache_usage_version: 3, mode: "token", cache_read_tokens: 4000,
    cache_write_tokens: 7000, cache_write_ttl_valid: true, cache_write_30m_tokens: 3000,
    cache_write_12h_tokens: 4000, cache_write_unclassified_tokens: 0,
    input_price: 1, output_price: 2, cache_read_price: .1, cache_write_price: 1.25,
    cache_write_30m_price: 1.25, cache_write_12h_price: 2.5 } });
assert.equal(split.cacheWrite30m, 3000);
assert.equal(split.cacheWrite12h, 4000);
assert.equal(split.cacheWriteUnclassified, 0);
assert.equal((split.i * split.px.i + split.o * split.px.o + split.cacheRead * split.px.cr +
  split.cacheWrite30m * split.px.cw30 + split.cacheWrite12h * split.px.cw12) / 1e6, .01519);
assert.equal(old.cacheWrite30m, null);
assert.equal(context.normUsage({ ...row, pricing_snapshot: { cache_write_ttl_valid: false } }).cacheWrite12h, null);
const hourly = (source, five, hour, valid=true) => context.normUsage({ pricing_snapshot: {
  input_price:.3, cache_write_tokens:100, cache_write_ttl_valid:valid, cache_write_ttl_source:source,
  cache_write_5m_tokens:five, cache_write_1h_tokens:hour, cache_write_unclassified_tokens:0,
  cache_write_price:.3, cache_write_5m_price:.3, cache_write_1h_price:0,
} });
const requested = hourly("request",0,100);
assert.deepEqual(Array.from(requested.writeTiers,t=>[t.label,t.tokens,t.price]),[["写入 · 1 小时（按请求）",100,0]]);
assert.deepEqual(Array.from(hourly("default",100,0).writeTiers,t=>t.label),["写入 · 5 分钟（默认）"]);
assert.deepEqual(Array.from(hourly("upstream",30,70).writeTiers,t=>t.label),["写入 · 5 分钟","写入 · 1 小时"]);
assert.equal(context.cacheWriteParts(hourly("request",0,100,false))[0].price,.3);
console.log("Cache reads/writes, unknown counters and frozen 30m/12h billing display passed.");

function loadLogs() {
  // Use the shipped Vue components and URL encoder. Only the HTTP replies and browser services are fixtures.
  const warnings = [];
  const env = vm.createContext({
    console, URLSearchParams, AbortController, location: { hash: "#/admin?tab=logs&model=cache-demo" },
    window: { BitCommerce: {}, BitGovernance: {}, matchMedia: () => ({ matches: false, addEventListener() {} }) },
    naive: { NButton: "button", NText: "span", createDiscreteApi: () => ({ message: { success() {}, warning: s => warnings.push(s) } }) },
    localStorage: { getItem() {}, setItem() {}, removeItem() {} }, setInterval() {}, clearInterval() {},
  });
  const load = file => vm.runInContext(fs.readFileSync(path.join(__dirname, "../static", file), "utf8"), env);
  load("vue.global.prod.js");
  env.document = { cookie: "bitapi_csrf=fixture", documentElement: { classList: { toggle() {} } } };
  load("portal-shared.js");
  const P = env.window.BitPortal;
  P.UI = { components: {} };
  load("ui/logs.js");
  return { env, P, load, warnings };
}

require("node:test")("personal and admin Token cells show writes then measured read hit rate", () => {
  const { P } = loadLogs();
  for (const user of [null, () => {}]) {
    const column = P.usageColumns(() => {}, user, { value: true }, () => {}, !!user).find(c => c.key === "i");
    const render = (snapshot, source = "upstream") => column.render(P.normUsage({
      input_tokens: 71, output_tokens: 299, token_source: source,
      pricing_snapshot: { cache_usage_version: 4, total_ctx: 55111, cache_read_tokens: 55040, ...snapshot },
    }));
    const values = cell => Array.from(cell.children.default().children, data => data.children[1].children);
    const hit = render({});
    assert.deepEqual(values(hit), ["71", "299", "—", "99.9%"]);
    assert.match(hit.props.label, /缓存写 无有效上报；缓存命中率 99\.9%；缓存读取 55,040/);
    const tips = hit.children.tip().slice(2, 5);
    assert.deepEqual(Array.from(tips, row => row.children[1].children), ["无有效上报", "99.9%", "55,040"]);
    assert.deepEqual(values(render({ total_ctx: 100, cache_write_tokens: 9, cache_read_tokens: 20 })),
      ["71", "299", "9", "20.0%"]);
    assert.deepEqual(values(render({ total_ctx: 71, cache_write_tokens: 0, cache_read_tokens: 0 })),
      ["71", "299", "0", "0.0%"]);
    for (const fields of [{ cache_read_tokens: null }, { cache_read_tokens: -1 }, { cache_read_tokens: 55112 },
      { total_ctx: null }, { total_ctx: 0, cache_read_tokens: 0 }, { end_reason: "idle_timeout" }, { end_reason: "" }]) {
      assert.equal(values(render(fields))[3], "—");
    }
    assert.equal(values(render({}, "estimate"))[3], "—");
  }
});

require("node:test")("admin cache account rows open and export exactly the selected calls", async () => {
  const { env, P, load, warnings } = loadLogs();
  const high = "9007199254740993", long = "9".repeat(80);
  const cases = [
    ["库存 #0", "account_id", "0", { upstream_account_id: 0 }],
    ["注入 #0", "injected_account_id", "0", { injected_account_id: "0" }],
    ["库存 #" + high, "account_id", high, { upstream_account_id: Number(high), upstream_account_id_str: high }],
    ["注入 #" + high, "injected_account_id", high, { injected_account_id: high }],
    ["注入 #-07", "injected_account_id", "-07", { injected_account_id: "-07" }],
    ["注入 #7", "injected_account_id", "7", { injected_account_id: "7" }],
    ['注入 #" 7 "', "injected_account_id", " 7 ", { injected_account_id: " 7 " }],
    ["注入 #" + long, "injected_account_id", long, { injected_account_id: long }],
    ["注入 #all", "injected_account_id", "all", { injected_account_id: "all" }],
    ["注入 #7+8&=", "injected_account_id", "7+8&=", { injected_account_id: "7+8&=" }],
    ["未记录", "account_source", "unknown", {}],
  ];
  const items = cases.map(([, , , id]) => ({ channel: "east", upstream_account_id: null, injected_account_id: null,
    requests: 1, reported: 1, cache_read_tokens: 1, total_input_tokens: 2, ...id }));
  let selected, request, download;
  P.api = async (_, url) => {
    const target = new URL(url, "https://fixture.invalid");
    if (target.pathname === "/admin/usage/cache/upstreams") return { items: structuredClone(items), since: 10, until: 30 };
    assert.equal(target.pathname, "/admin/usage");
    request = target.searchParams;
    const total = items[selected].injected_account_id === " 7 " ? 51 : 1;
    const offset = Number(request.get("offset"));
    const logs = Array.from({ length: Math.min(50, total - offset) }, (_, i) => ({
      id: offset + i + 1, ...items[selected], channel: request.get("channel"),
    }));
    return { total, totals: { requests: total }, limit: 50, offset, logs };
  };
  P.download = async url => { download = new URL(url, "https://fixture.invalid"); };
  load("portal-admin.js");
  const { Logs } = env.window.BitPortalAdmin, { UpstreamCache } = Logs.components;
  for (const component of [Logs, UpstreamCache]) {
    env.Vue.compile(component.template, { decodeEntities: text => text, onError: error => { throw error; } });
  }
  const page = Logs.setup();
  const cache = UpstreamCache.setup({ filters: page.params() }, {
    emit(event, row, range) { assert.equal(event, "inspect"); return page.inspectCache(row, range); },
  });
  await cache.reload();
  assert.equal(cache.error.value, "");
  const channel = cache.rows.value[0];
  assert.equal(channel.requests, cases.length);
  cache.columns.value[0].render(channel).props.onClick();
  assert.equal(new Set(cache.rows.value.map(cache.rowKey)).size, cases.length);
  for (const [i, [name, field, value]] of cases.entries()) {
    selected = i;
    const row = cache.rows.value[i];
    assert.equal(cache.columns.value[0].render(row), name);
    await cache.columns.value.find(c => c.key === "action").render(row).props.onClick();
    assert.equal(page.error.value, "");
    assert.equal(page.accountFilter.value, name);
    const filters = { model: "cache-demo", channel: "east", since: "10", until: "30", end_reason: "done", [field]: value };
    assert.deepEqual(Object.fromEntries(request), { ...filters, limit: "50", offset: "0" });
    const log = page.rows.value[0];
    assert.equal(page.cols.value.find(c => c.key === "channel").render(log).children[0], name);
    page.openDetail(log);
    assert.equal(page.detail.value.accountName, name);
    if (value === " 7 ") {
      await page.jump(2);
      assert.deepEqual(Object.fromEntries(request), { ...filters, limit: "50", offset: "50" });
      assert.equal(page.rows.value[0].id, 51);
    }
    await page.exportCsv();
    assert.equal(download.pathname, "/admin/usage/export.csv");
    assert.deepEqual(Object.fromEntries(download.searchParams), filters);
  }
  const link = raw => {
    env.location.hash = "#/admin?tab=logs&channel=legacy-csv&injected_account_id=" + encodeURIComponent(raw);
    return Logs.setup();
  };
  for (const [i, [name, field, raw]] of cases.entries()) {
    if (field !== "injected_account_id") continue;
    selected = i;
    const linked = link(raw);
    await linked.reload();
    assert.equal(linked.error.value, "");
    assert.equal(linked.accountFilter.value, name);
    assert.equal(linked.rows.value[0].accountName, name);
    const filters = { channel: "legacy-csv", injected_account_id: raw };
    assert.deepEqual(Object.fromEntries(request), { ...filters, limit: "50", offset: "0" });
    if (raw === " 7 ") {
      await linked.jump(2);
      assert.deepEqual(Object.fromEntries(request), { ...filters, limit: "50", offset: "50" });
      assert.equal(linked.rows.value[0].id, 51);
    }
    await linked.exportCsv();
    assert.deepEqual(Object.fromEntries(download.searchParams), filters);
    if (raw === "7") {
      const previous = request, file = download;
      linked.setAccount(field, " 7 ");
      await linked.query();
      assert.match(warnings.pop(), /注入账号 ID/);
      assert.equal(request, previous);
      assert.equal(linked.exportDisabled.value, true);
      await linked.exportCsv();
      assert.equal(download, file);
    }
  }
  assert.deepEqual(warnings, []);
  for (const blank of ["", " \t\u3000"]) {
    const previous = request, invalid = link(blank);
    await invalid.reload();
    assert.match(invalid.error.value, /注入账号 ID/);
    assert.equal(request, previous);
    assert.equal(invalid.exportDisabled.value, true);
    await page.inspectCache({ channel: "east", injected_account_id: blank }, cache.result.value);
    assert.equal(request.get("account_source"), "unknown");
    assert.equal(request.has("injected_account_id"), false);
  }
  // Manual edits must not inherit the historical selection's validation exception.
  for (const raw of ["-07", long, "  ", " 7 ", "7\t", "\u30007"]) {
    const previous = request;
    page.setAccount("injected_account_id", raw);
    await page.query();
    assert.match(warnings.pop(), /注入账号 ID/);
    assert.equal(request, previous);
  }
  // A channel total must retain the submitted account filter, never turn into an unknown-account row.
  page.setAccount("injected_account_id", high);
  await page.inspectCache(channel, cache.result.value);
  assert.equal(request.get("injected_account_id"), high);
  assert.equal(request.has("account_source"), false);
});
