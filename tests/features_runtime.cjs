'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

function portal(dialog = {}) {
  const env = vm.createContext({
    console, Event, URLSearchParams, AbortController,
    location: { pathname: '/portal', hash: '#/admin?tab=settings&section=features' },
    window: { matchMedia: () => ({ matches: false, addEventListener() {} }) },
    localStorage: { getItem() {}, setItem() {}, removeItem() {} },
    naive: { createDiscreteApi: () => ({ message: { success() {}, error(e) { throw Error(e); } }, dialog }) },
  });
  const load = file => vm.runInContext(fs.readFileSync(path.join(__dirname, '../static', file), 'utf8'), env, { filename: file });
  load('vue.global.prod.js');
  env.document = { cookie: 'bitapi_csrf=fixture', documentElement: { classList: { toggle() {} } } };
  load('portal-shared.js');
  const { BitPortal, BitSite } = env.window;
  BitPortal.UI = { components: {} };
  load('portal-pages.js');
  return { env, BitPortal, BitSite, load };
}

test('saving console switches publishes their values without changing guest access or other site fields', async () => {
  let dialog;
  const { env, BitPortal, load } = portal({ create(options) { dialog = options; } });
  const keys = ['plaza', 'status', 'invite', 'orders', 'invoices', 'purchases'];
  const flags = on => Object.fromEntries(keys.map(k => [k, on]));
  let site = { name: 'fixture', features: { public_models: true, public_status: false, ...flags(true) } };
  const events = [];
  env.window.dispatchEvent = e => events.push(e.type);
  BitPortal.api = async (method, url, body) => {
    if (method === 'GET' && url === '/admin/settings') return { site: structuredClone(site) };
    assert.equal(method, 'PUT');
    assert.equal(url, '/admin/site');
    site = JSON.parse(JSON.stringify(body));
  };
  load('portal-admin.js');
  const view = env.window.BitPortalAdmin.Settings.setup({ requestedSection: 'features' });
  await view.reload();
  assert.equal(view.error.value, '');
  const entries = view.featureGroups.flatMap(([, group]) => group);
  for (const key of keys) {
    assert.equal(entries.filter(k => k === key).length, 1, key);
    assert.ok(view.flags[key][0], key);
    view.features[key] = false;
  }
  view.review();
  assert.deepEqual(events, []);
  assert.equal(dialog.type ?? 'default', 'default');
  assert.equal(dialog.positiveButtonProps?.type ?? 'primary', 'primary');
  await dialog.onPositiveClick();
  assert.deepEqual(site, { name: 'fixture', features: { public_models: true, public_status: false, ...flags(false) } });
  assert.deepEqual(events, ['bitapi:site-changed']);
  assert.equal(view.changed.value.length, 0);
});

test('balance quick link stops offering orders when both recharge and order management close', () => {
  const { env, BitSite } = portal();
  const { metrics } = env.window.BitPortalPages.Dashboard.setup();
  const balance = () => metrics.value.find(item => item.label === '可用余额');
  assert.equal(balance().href, '#/recharge');
  BitSite.features.recharge = false;
  assert.equal(balance().href, '#/orders');
  BitSite.features.orders = false;
  assert.ok(!balance().href);
  BitSite.features.recharge = true;
  assert.equal(balance().href, '#/recharge');
});
