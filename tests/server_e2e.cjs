'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const fs = require('node:fs');
const http = require('node:http');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');

const repo = path.resolve(__dirname, '..');
const binary = process.env.BITAPI_TEST_BIN
  ? path.resolve(process.env.BITAPI_TEST_BIN)
  : path.join(repo, 'target', 'debug', process.platform === 'win32' ? 'bit-api.exe' : 'bit-api');

function fixture(t) {
  const dir = fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), 'bitapi-e2e-'));
  const cleanup = [];
  t.after(async () => {
    for (const close of cleanup.reverse()) await close();
    assert.equal(fs.realpathSync(dir), dir);
    fs.rmSync(dir, { recursive: true });
  });

  async function listen(server) {
    const clients = new Set();
    server.on('connection', socket => {
      clients.add(socket);
      socket.once('close', () => clients.delete(socket));
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    cleanup.push(async () => {
      const done = once(server, 'close');
      server.close();
      for (const socket of clients) socket.destroy();
      await done;
    });
    return server.address().port;
  }

  async function start(options = {}) {
    // Do not inherit credentials, database paths, external proxies or any runtime on PATH.
    const env = {
      TEMP: dir, TMP: dir, TMPDIR: dir, HOME: dir, PATH: dir,
      BITAPI_HOST: '127.0.0.1', BITAPI_PORT: '0', BITAPI_DB: path.join(dir, 'fixture.db'),
      BITAPI_PRICING_URL: '', BITAPI_PRICING_PATH: path.join(dir, 'prices.json'),
      BITAPI_MCP_KEY_GLOB: path.join(dir, '*.none'),
      BITAPI_MAX_REQUEST_BYTES: '32768', AUTO_SETUP: 'false', ...options,
    };
    for (const key of ['SYSTEMROOT', 'WINDIR']) if (process.env[key]) env[key] = process.env[key];
    const child = spawn(binary, [], { cwd: repo, env, windowsHide: true, stdio: ['ignore','pipe','pipe'] });
    let exited = false;
    const done = new Promise(resolve => child.once('close', code => { exited = true; resolve(code); }));
    async function stop() {
      if (!exited) child.kill('SIGTERM');
      await done;
    }
    cleanup.push(stop);
    let log = '', errors = '';
    child.stderr.on('data', b => { errors += b; });
    const root = await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('Server start timeout ' + errors)), 30000);
      child.once('error', reject);
      done.then(code => { clearTimeout(timer); reject(new Error('Server exited ' + code + ' ' + errors)); });
      child.stdout.on('data', b => {
        log += b;
        const match = log.match(/listening on (127\.0\.0\.1:\d+)/);
        if (match) { clearTimeout(timer); resolve('http://' + match[1]); }
      });
    });

    async function api(route, body, token, expected = 200, method = body ? 'POST' : 'GET', headers = {}) {
      const url = new URL(route, root);
      assert.equal(url.origin, root);
      const res = await fetch(url, {
        method, redirect: 'manual', signal: AbortSignal.timeout(15000),
        headers: { ...(token ? { Authorization: 'Bearer ' + token } : {}),
          ...(body ? { 'Content-Type': 'application/json' } : {}), ...headers },
        body: body && JSON.stringify(body),
      });
      const reply = res.headers.get('content-type')?.includes('application/json') ? await res.json() : await res.text();
      assert.equal(res.status, expected, method + ' ' + url.pathname + ' ' + res.status + ' ' +
        (typeof reply?.detail === 'string' ? reply.detail : ''));
      return reply;
    }
    return { root, log, api, stop };
  }
  return { start, listen, dir };
}

module.exports = { fixture };

test('model CRUD keeps explicit Key routes, grants, prices and past usage consistent', async t => {
  const {start, listen}=fixture(t), calls=[];
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await (const chunk of req) raw+=chunk;
    const {model}=JSON.parse(raw);
    calls.push(model);
    res.setHeader('Content-Type','application/json');
    res.end(JSON.stringify({model,choices:[{message:{role:'assistant',content:'ok'},finish_reason:'stop'}],
      usage:{prompt_tokens:4,completion_tokens:1}}));
  }));
  const login={email:'models@example.org',password:'local-fixture-test'};
  const env={AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password};
  const {api,stop}=await start(env);
  const {token}=await api('/api/login',login);
  const path='/api/admin/models';
  const read=async model=>api(path+'/bindings?model='+encodeURIComponent(model),null,token);
  const catalog=async()=> (await api(path,null,token)).models;
  const post=(body,method='POST',code=200)=>api(path,body,token,code,method);
  const version=async model=>{const {revision,version}=await read(model);return {revision,version};};
  const basic={revision:0,published:true,display_order:0,disabled_channels:[]};
  const patch=(model,body,status)=>api(path+'/key',{...body,model},token,status,'PATCH');
  const price=model_pattern=>api('/api/admin/pricing',{model_pattern,billing_mode:'token',input_price:1,output_price:2},token);
  const source='demo/model',dest='demo/renamed';
  await api(path+'/bindings',null,null,401);
  await api('/api/admin/channels',{name:'west',base_url:'http://127.0.0.1:'+port+'/v1',models:['other'],
    api_key:'test-private-key',model_map:{other:'vendor/original'}},token);
  const gid=(await api(path,null,token)).group.id;
  const other=(await api('/api/admin/groups',{name:'custom',supported_models:[]},token)).id;
  const options=await read('');
  assert.doesNotMatch(JSON.stringify(options),/test-private-key|127\.0\.0\.1/);
  const create={...basic,model:source,version:options.version,route_changes:[{channel:'west',upstream:'vendor/example'}],
    group_changes:[{id:other,allowed:true}]};
  await post(create);
  await post(create,'POST',409);
  await price(source);
  await price('other');
  const key=(await api('/api/keys',{name:'consumer'},token)).key;
  const list=async()=> (await api('/v1/models',null,key)).data.map(m=>m.id);
  const chat=(model,status=200)=>api('/v1/chat/completions',{model,messages:[{role:'user',content:'hello'}]},key,status);
  assert.deepEqual(await list(),[source,'other']);
  await chat(source);
  const originalLog=(await api('/api/usage',null,token)).recent[0];
  assert.equal(originalLog.model,source);
  const edit=async (model,extra,code=200)=>post({...basic,...await version(model),model,original_model:model,...extra},'PUT',code);
  await edit(source,{group_changes:[{id:gid,allowed:false}]});
  assert.deepEqual(await list(),['other']);
  assert.equal((await catalog()).find(r=>r.model===source).state,'denied');
  await chat(source,403);
  assert.deepEqual(calls,['vendor/example']);
  const groups=async()=> (await api('/api/admin/groups',null,token)).groups.find(g=>g.id===gid);
  assert.deepEqual((await groups()).excluded_models,[source]);
  await api('/api/admin/groups/'+gid,{supported_models:['*',source]},token,200,'PATCH');
  assert.deepEqual((await groups()).excluded_models,[]);
  assert.deepEqual(await list(),[source,'other']);
  await edit(source,{group_changes:[{id:gid,allowed:false}]});
  await edit(source,{group_changes:[{id:gid,allowed:true}]});
  assert.deepEqual(await list(),[source,'other']);
  const acct=async()=> (await api('/api/admin/pool?channel=west',null,token)).accounts[0];
  const account_id=(await acct()).id;
  const detach={account_id,allowed:false,expected_model_routes:null,...await version(source)};
  await patch(source,detach);
  await patch(source,detach,409);
  assert.deepEqual((await acct()).model_routes,{other:'vendor/original'});
  await patch('other',{account_id,allowed:false,expected_model_routes:(await acct()).model_routes,...await version('other')});
  assert.deepEqual((await acct()).model_routes,{});
  assert.deepEqual(await list(),[]);
  await patch(source,{account_id,allowed:true,expected_model_routes:{},...await version(source)});
  assert.deepEqual(await list(),[source]);
  await edit(source,{model:'other'},409);
  await edit(source,{model:dest,disabled_channels:['nonexistent']},400);
  assert.deepEqual((await acct()).model_routes,{[source]:'vendor/example'});
  await edit(source,{model:dest,title:'Renamed'});
  assert.deepEqual(await list(),[dest]);
  assert.deepEqual((await acct()).model_routes,{[dest]:'vendor/example'});
  assert.deepEqual((await read(dest)).groups.find(g=>g.id===other).supported_models,[dest]);
  assert.equal((await catalog()).find(r=>r.model===dest).price.input_price,1);
  await chat(dest);
  assert.deepEqual(calls,['vendor/example','vendor/example']);
  const remove=async model=>({model,confirm:model,...await version(model)});
  const stale=await remove(dest);
  await post({...stale,confirm:'wrong'},'DELETE',400);
  await api('/api/admin/pool/accounts/'+account_id,{model_routes:{[dest]:'vendor/replaced'}},token,200,'PATCH');
  await post(stale,'DELETE',409);
  await post(await remove(dest),'DELETE');
  await chat(dest,403);
  await api('/api/admin/pool/accounts/'+account_id,{model_routes:{[dest]:'vendor/stale'}},token,409,'PATCH');
  await post({...basic,model:dest},'PUT',409);
  assert.deepEqual((await acct()).model_routes,{});
  assert.deepEqual((await catalog()).map(r=>r.model),['other']);
  assert.deepEqual((await read(dest)).groups.find(g=>g.id===other).supported_models,[]);
  assert.equal((await read(dest)).prices,1);
  const log=await api('/api/admin/catalog/history?kind=model&target='+encodeURIComponent(dest),null,token);
  assert.equal(log.changes[0].after,null);
  assert.equal(log.changes[1].after.title,'Renamed');
  assert.doesNotMatch(JSON.stringify(log),/test-private-key/);
  assert.deepEqual((await api('/api/usage',null,token)).recent.find(r=>r.id===originalLog.id),originalLog);
  await post(await remove('other'),'DELETE');
  await post({...basic,model:'single'});
  await patch('single',{account_id,allowed:true,expected_model_routes:{},upstream:'vendor/single',...await version('single')});
  const west=(await read('single')).channels.find(ch=>ch.name==='west');
  assert.equal(west.default,false);
  assert.equal(west.overrides,1);
  assert.deepEqual((await acct()).model_routes,{single:'vendor/single'});
  await post(await remove('single'),'DELETE');
  assert.deepEqual((await acct()).model_routes,{});
  await api('/api/admin/channels',{name:'east',base_url:'http://127.0.0.1:'+port+'/v1',models:['auto','automatic'],api_key:'test-east'},token);
  await edit('auto',{model:'renamed-auto'});
  assert.equal((await read('renamed-auto')).channels.find(ch=>ch.name==='east').upstream,'auto');
  await post(await remove('renamed-auto'),'DELETE');
  assert.equal((await read('automatic')).revision,0);
  await post(await remove('automatic'),'DELETE');
  await stop();
  const restarted=await start(env);
  const session=(await restarted.api('/api/login',login)).token;
  assert.deepEqual((await restarted.api(path,null,session)).models,[]);
  await restarted.api(path,{...basic,model:dest},session);
  assert.equal((await restarted.api(path,null,session)).models[0].state,'unbound');
});

test('catalog lists only enabled channels and preserves callable model IDs', async t => {
  const { start, listen } = fixture(t);
  const port = await listen(http.createServer((req, res) => res.end('{"data":[]}')));
  const login = {email:'catalog@example.org', password:'catalog-fixture'};
  const {api} = await start({AUTO_SETUP:'true', ADMIN_EMAIL:login.email, ADMIN_PASSWORD:login.password});
  const {token} = await api('/api/login', login);
  for (const name of ['south','north','paused','offline']) {
    await api('/api/admin/channels', {name, type:'openai', models:['chat-1'],
      base_url:'http://127.0.0.1:'+port+'/v1',api_key:'fixture-key',model_map:{'chat-1':'internal-alias'}},token);
  }
  await api('/api/admin/pricing',{model_pattern:'chat-1',billing_mode:'token',input_price:1,output_price:2},token);
  await api('/api/admin/channels/offline/switch',{disabled:true},token,200,'PATCH');
  await api('/api/admin/models',{model:'chat-1',revision:0,published:true,display_order:0,disabled_channels:['paused']},token,200,'PUT');
  for (const user of [null,token]) {
    const {data} = await api('/api/models', null, user);
    assert.equal(data.length,1);
    assert.equal(data[0].model,'chat-1');
    assert.deepEqual(data[0].channels,['north','south']);
    assert.doesNotMatch(JSON.stringify(data),/internal-alias|127\.0\.0\.1|fixture-key|"routes"/);
  }
  for (const name of ['north','south']) {
    await api('/api/admin/channels/'+name+'/switch',{disabled:true},token,200,'PATCH');
  }
  assert.deepEqual((await api('/api/models')).data,[]);
});

test('setup wizard is single-use and a restart preserves the existing administrator', async t => {
  const { start } = fixture(t);
  const site = await start();
  assert.equal((await site.api('/api/setup/status')).needs_setup, true);
  await site.api('/portal', null, null, 303);
  assert.match(await site.api('/setup'), /portal-app\.js/);
  const account = { email: 'wizard@example.org', password: 'wizard-password' };
  const code = site.log.match(/setup code: (\S+)/)[1];
  await site.api('/api/setup', { ...account, setup_code: 'invalid' }, null, 403);
  await site.api('/api/setup', { ...account, setup_code: code });
  await site.api('/api/setup', { ...account, setup_code: code }, null, 409);
  await site.stop();
  const next = await start({ AUTO_SETUP: 'true', ADMIN_EMAIL: account.email, ADMIN_PASSWORD: 'another-password' });
  assert.doesNotMatch(next.log, /admin password|setup code/);
  assert.equal((await next.api('/api/setup/status')).needs_setup, false);
  assert.equal((await next.api('/api/login', account)).role, 'admin');
  await next.api('/api/login', { ...account, password: 'another-password' }, null, 401);
});

function mailbox(messages) {
  return net.createServer(socket => {
    socket.setEncoding('utf8');
    socket.write('220 localhost ESMTP\r\n');
    let pending = '', data = false, mail = '';
    socket.on('data', chunk => {
      pending += chunk;
      while (pending.includes('\r\n')) {
        const i = pending.indexOf('\r\n');
        const line = pending.slice(0, i);
        pending = pending.slice(i + 2);
        if (data && line !== '.') { mail += line + '\n'; continue; }
        if (data) { messages.push(mail); data = false; mail = ''; }
        if (line === 'QUIT') { socket.end('221 Bye\r\n'); return; }
        if (line === 'DATA') data = true;
        socket.write(data ? '354 Continue\r\n' : '250 OK\r\n');
      }
    });
  });
}

test('first boot, registration, recharge replay, redemption, quotas, request deduplication and ledger', async t => {
  const { start, listen } = fixture(t);
  const messages = [];
  const smtpPort = await listen(mailbox(messages));
  const requests = [];
  const upstream = await listen(http.createServer((req, res) => {
    requests.push([req.url, req.headers.authorization]);
    req.resume();
    res.setHeader('x-request-id', 'vendor-trace-789');
    res.setHeader('Content-Type', 'application/json');
    res.end(JSON.stringify({ id: 'local-test', object: 'chat.completion', model: 'local',
      choices: [{ index: 0, message: {role: 'assistant', content: 'ok'}, finish_reason: 'stop' }],
      usage: {prompt_tokens: 10, completion_tokens: 5, total_tokens: 15} }));
  }));
  const { root, log, api } = await start({
    AUTO_SETUP: 'true', ADMIN_EMAIL: 'admin@example.org',
    BITAPI_PAYMENT_PROVIDERS: 'mock', BITAPI_PLUGINS: 'affiliate_percent',
  });
  assert.equal((await api('/health')).ok, true);
  assert.equal((await api('/api/setup/status')).needs_setup, false);
  await api('/api/login', { email: 'admin@example.org', password: 'x'.repeat(33000) }, null, 413);
  const password = log.match(/admin password: (\S+)/)[1];
  const { token: admin } = await api('/api/login', {email: 'admin@example.org', password});
  const me = await api('/api/me', null, admin);
  assert.equal(me.role, 'admin');
  assert.ok(me.aff_code);
  assert.equal(messages.length, 0);

  await api('/api/admin/settings', {
    mail_enabled: true, smtp_host: '127.0.0.1', smtp_port: smtpPort, smtp_from: 'noreply@example.org',
    smtp_security: 'none', smtp_user: '', smtp_pass: '', email_domains: ['example.org'],
    signup_bonus: 0, require_invite: false, site_url: root,
  }, admin, 200, 'PATCH');
  const prefs = (await api('/api/admin/site/mail', null, admin)).current;
  prefs.subjects.verify = 'verification {code}';
  prefs.bodies.verify = 'Code {code} for {minutes} minutes';
  await api('/api/admin/site/mail', prefs, admin, 200, 'PUT');
  const site = (await api('/api/admin/site', null, admin)).current;
  site.features.recharge = true;
  await api('/api/admin/site', site, admin, 200, 'PUT');
  const email = 'buyer@example.org';
  await api('/api/register/code', { email });
  const verification = messages.join('\n').match(/Subject: verification (\d+)/i);
  assert.ok(verification, 'the confirmation code was delivered to the mock server');
  const { token: buyer, user_id: id } = await api('/api/register', {
    email, verification_code: verification[1], password: 'buyer-password', invite_code: me.aff_code,
  });
  assert.ok(id > me.id);
  const group = await api('/api/admin/groups', {name: 'paid', billing_policy: 'balance', rate_multiplier: 1,
    supported_models: ['*'], concurrency_limit: 0}, admin);
  const user = '/api/admin/users/' + id;
  await api(user, {group_id: group.id}, admin, 200, 'PATCH');
  await api(user + '/balance', {amount: 5}, buyer, 403);
  const balance = async () => (await api('/api/billing', null, buyer)).balance;
  const ledger = async () => (await api('/api/ledger', null, buyer)).entries;
  const rewards = async () => (await api('/api/admin/ledger?user_id=' + me.id, null, admin))
    .entries.filter(e => e.reason === 'affiliate').map(e => e.amount).sort();
  assert.equal(await balance(), 0);

  const order = await api('/api/orders', {amount: 20, provider: 'mock'}, buyer);
  assert.equal(order.order.status, 'pending');
  const pay = new URL(order.payment.pay_url);
  assert.equal(pay.origin, root);
  assert.equal(pay.pathname, '/pay/notify/mock');
  for (const [field, value] of [['amount', '19.99'], ['pid', 'wrong'], ['payer', String(me.id)]]) {
    const changed = new URL(pay);
    changed.searchParams.set(field, value);
    await api(changed, null, null, 400);
  }
  assert.equal(await balance(), 0);
  assert.deepEqual(await rewards(), []);
  assert.match(await api(pay), /success/);
  assert.equal(await balance(), 20);
  assert.equal((await ledger())[0].reason, 'recharge');
  assert.equal((await api('/api/orders', null, buyer)).orders[0].status, 'completed');
  assert.deepEqual(await rewards(), [4]);
  await Promise.all(Array.from({length: 10}, () => api(pay)));
  assert.equal(await balance(), 20);
  assert.deepEqual(await rewards(), [4]);
  const { codes } = await api('/api/admin/codes', {count: 2, value: 5}, admin);
  assert.equal(codes.length, 2);
  await api('/api/redeem', { code: codes[0] }, buyer);
  await api('/api/redeem', { code: codes[0] }, buyer, 400);
  assert.equal(await balance(), 25);
  assert.deepEqual(await rewards(), [1, 4]);

  await api('/api/admin/channels', {name: 'demo', type: 'openai', base_url: 'http://127.0.0.1:' + upstream + '/v1',
    api_key: 'fixture-key', models: ['local']}, admin);
  await api('/api/admin/pricing', {model_pattern: 'local', billing_mode: 'per_request', per_request_price: 1}, admin);
  const key = async quota => (await api('/api/keys', { name: 'local-' + quota, quota, allowed_models: ['local'] }, buyer)).key;
  const send = (credential, rid, status) => api('/v1/chat/completions',
    {model: 'local', messages: [{role: 'user', content: 'hi'}], max_tokens: 20},
    credential, status, 'POST', {'X-Request-ID': rid, 'User-Agent':'fixture-client/1.0'});
  const restricted = await key(0.25);
  const limited = (await send(restricted, 'limited', 402)).detail;
  assert.equal(limited.code, 'KEY_QUOTA_EXHAUSTED');
  assert.equal(limited.quota, 0.25);
  assert.equal(limited.used, 0);
  const credential = await key(0);
  assert.match(credential, /^sk-/);
  assert.equal((await send(credential, 'once', 200)).choices[0].message.content, 'ok');
  await send(credential, 'once', 409);
  assert.equal(await balance(), 24);
  const own = await api('/api/usage?request_id=once',null,buyer);
  const siteLogs = await api('/api/admin/usage?request_id=once',null,admin);
  for (const entry of [own.recent[0],siteLogs.logs[0]]) {
    const snap=entry.pricing_snapshot;
    assert.equal(snap.request_id,'once');
    assert.equal(snap.user_agent,'fixture-client/1.0');
    assert.equal(snap.endpoint,'/v1/chat/completions');
    assert.equal(snap.upstream_endpoint,'/v1/chat/completions');
    assert.ok(snap.client_ip);
  }
  assert.equal(siteLogs.logs[0].pricing_snapshot.upstream_request_id,'vendor-trace-789');
  assert.doesNotMatch(JSON.stringify(own),/upstream_request_id|vendor-trace-789/);
  assert.doesNotMatch(await api('/api/usage/export.csv?request_id=once',null,buyer),/upstream_request_id|vendor-trace-789/);
  assert.match(await api('/api/admin/usage/export.csv?request_id=once',null,admin),/vendor-trace-789/);
  const stats = await api('/api/admin/stats?days=14', null, admin);
  const latest = stats.latest_call_detail;
  assert.equal(typeof stats.latest_call, 'number');
  assert.equal(latest.created_at, stats.latest_call);
  assert.deepEqual([latest.user_id, latest.model, latest.actual_cost, latest.request_id], [id, 'local', 1, 'once']);
  assert.equal((await api('/api/overview', null, admin)).latest_call_detail, null);
  assert.deepEqual((await api('/api/overview', null, buyer)).latest_call_detail, latest);
  await api(user + '/balance', {amount: -25, notes: 'too much'}, admin, 400);
  assert.equal((await api(user + '/balance', {amount: -24, notes: 'fixture'}, admin)).balance, 0);
  const empty = (await send(credential, 'empty', 402)).detail;
  assert.equal(empty.code, 'INSUFFICIENT_BALANCE');
  assert.equal(empty.balance, 0);
  assert.deepEqual(requests, [['/v1/chat/completions', 'Bearer fixture-key']]);
  assert.deepEqual((await ledger()).map(e => e.reason).sort(), ['admin', 'recharge', 'redeem', 'usage']);

  // A saved switch takes precedence over the deployment default on both payout paths.
  const config = '/api/admin/checkout/referrals';
  async function rate(percent) {
    const { global_rule: rule, fixed } = await api(config, null, admin);
    await api(config + '/defaults', {revision: rule.revision, trigger: 'registration',
      rate: percent, fixed, previous_fixed: fixed}, admin, 200, 'PUT');
  }
  await rate(0);
  await api('/api/redeem', { code: codes[1] }, buyer);
  const off = await api('/api/orders', {amount: 10, provider: 'mock'}, buyer);
  await api(off.payment.pay_url);
  assert.deepEqual(await rewards(), [1, 4]);
  assert.equal((await api('/api/referrals', null, admin)).available, 0);
  await rate(15);
  const managed = await api('/api/orders', {amount: 10, provider: 'mock'}, buyer);
  await api(managed.payment.pay_url);
  await api(managed.payment.pay_url);
  assert.deepEqual(await rewards(), [1, 4]);
  const fees = await api('/api/referrals', null, admin);
  assert.equal(fees.available, 1.5);
  assert.equal(fees.rebates.length, 1);
  assert.equal(fees.rebates[0].amount, 1.5);
  const transfer = '/api/referrals/' + fees.rebates[0].id + '/transfer';
  const receipt = await api(transfer, {}, admin);
  assert.ok(receipt.ledger_id > 0);
  assert.equal((await api(transfer, {}, admin)).ledger_id, receipt.ledger_id);
  assert.deepEqual(await rewards(), [1, 1.5, 4]);
  assert.equal((await api('/api/referrals', null, admin)).available, 0);
  assert.equal(await balance(), 25);
});

test('shared keys discover aliases, probe one model without rewards and only route verified selections', async t => {
  const {start,listen}=fixture(t);
  const calls=[];
  const port=await listen(http.createServer(async(req,res)=>{
    const key=req.headers.authorization;
    res.setHeader("content-type","application/json");
    if(req.url==="/v1/models") {
      const ids=key==="Bearer fixture-second"?["alpha"]:["beta","gamma","reject","external","fixture-share","beta"];
      return res.end(JSON.stringify({data:ids.map(id=>({id}))}));
    }
    assert.equal(req.url,"/v1/chat/completions");
    let body="";
    for await(const chunk of req) body+=chunk;
    const {model}=JSON.parse(body);
    calls.push([key,model]);
    if(model==="reject") {
      res.statusCode=403;
      return res.end(JSON.stringify({error:"fixture-share"}));
    }
    res.end(JSON.stringify({model,choices:[{message:{role:"assistant",content:"ok"},finish_reason:"stop"}],
      usage:{prompt_tokens:5,completion_tokens:1}}));
  }));
  const login={email:"share@example.org",password:"self-contained-fixture"};
  const {api}=await start({AUTO_SETUP:"true",ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api("/api/login",login);
  const plugin="/api/admin/plugins/shared-key",path="/api/share/keys";
  const models=["first","second","third","blocked"];
  await api("/api/admin/channels",{name:"fixture",base_url:"http://127.0.0.1:"+port+"/v1",type:"openai",
    models,model_map:{first:"alpha",second:"beta",third:"gamma",blocked:"reject"}},token);
  for(const model_pattern of models) await api("/api/admin/pricing",{model_pattern,billing_mode:"token",input_price:1,output_price:2},token);
  const body={channel:"fixture",key:"fixture-share"};
  const read=()=>api(path,null,token);
  const probe=(model,status=200)=>api(path+"/test",{...body,model},token,status);
  await api(path+"/models",body,null,401);
  await probe("second",400);
  const state=await api(plugin,{action:"install"},token);
  await api(plugin,{action:"enable",policy:state.policy},token);
  const self={...body,channel:"newchannel",endpoint:"https://127.0.0.1:9443/v1",model:"alpha"};
  for(const suffix of ["/models","/test"]) await api(path+suffix,self,token,400);
  const found=await api(path+"/models",body,token);
  assert.deepEqual(found.models,["second","third","blocked"]);
  assert.deepEqual((await api(path+"/models",{...body,key:"fixture-second"},token)).models,["first"]);
  const report=await probe("second");
  assert.equal(report.ok,true);
  assert.equal(report.probe_model,"second");
  assert(!JSON.stringify(report).includes("fixture-share"));
  await probe("external",400);
  assert.deepEqual(calls,[["Bearer fixture-share","beta"]]);
  const failed=await probe("blocked",400);
  assert(!JSON.stringify(failed).includes("fixture-share"));
  await api(path,{...body,models:[]},token,400);
  await api(path,{...body,models:["second"],model:"first"},token,400);
  await api(path,{...body,models:["second","blocked"]},token,400);
  assert.equal((await read()).rewarded_count,0);
  assert.deepEqual((await read()).items,[]);
  const posted=await api(path,{...body,models:["second","third"],model:"third"},token);
  assert.deepEqual(calls.slice(-2),[["Bearer fixture-share","gamma"],["Bearer fixture-share","beta"]]);
  assert.deepEqual(posted.shared_models,["third","second"]);
  await api(path,{...body,models:["second"]},token,409);
  const summary=await read();
  assert.equal(summary.rewarded_count,1);
  assert.equal(summary.earned,state.policy.amount);
  assert.deepEqual(summary.items[0].shared_models,posted.shared_models);
  assert(!JSON.stringify(summary).includes("fixture-share"));
  const {key}=await api("/api/keys",{name:"consumer"},token);
  const chat=(model,status)=>api("/v1/chat/completions",{model,messages:[{role:"user",content:"check"}]},key,status);
  const before=calls.length;
  await chat("first",503);
  assert.equal(calls.length,before);
  await chat("second",200);
  assert.deepEqual(calls.at(-1),["Bearer fixture-share","beta"]);
  await api(plugin,{action:"delete",confirm:"other"},token,400);
  assert.equal((await read()).rewarded_count,1);
  await api(plugin,{action:"delete",confirm:"shared-key"},token);
  await api(plugin,{action:"install"},token,409);
  assert.equal((await api("/api/admin/plugins",null,token)).shared,null);
  await probe("second",400);
  assert.equal((await api("/api/admin/share/contributions",null,token)).contributions.length,1);
  await chat("second",200);
});

test('permanent plugin deletion survives restart and blocks stale actions',async t=>{
  const {start}=fixture(t);
  const env={AUTO_SETUP:'true',ADMIN_EMAIL:'plugin@example.org',ADMIN_PASSWORD:'plugin-test-only',BITAPI_PLUGINS:'alert_webhook'};
  const {api,stop}=await start(env);
  const {token}=await api('/api/login',{email:env.ADMIN_EMAIL,password:env.ADMIN_PASSWORD});
  const root='/api/admin/plugins', deployed=root+'/deployed', id='alert_webhook';
  const remove={id,action:'delete',confirm:id};
  await api(deployed,remove,null,401);
  await api(deployed,{...remove,id:'unknown'},token,404);
  await api(deployed,{id,action:'disable'},token);
  assert((await api(root,null,token)).deployed.find(p=>p.id===id).disabled);
  await api(deployed,{id,action:'enable'},token);
  await api(deployed,{id,action:'delete'},token,400);
  await api(deployed,remove,token);
  const provider='anthropic-messages', path=root+'/providers/'+provider;
  await api(path,{action:'delete',confirm:provider},token);
  await stop();
  const next=await start(env);
  const items=await next.api(root,null,token);
  assert(!items.deployed.some(p=>p.id===id));
  assert(!items.providers.some(p=>p.id===provider));
  await next.api(deployed,{id,action:'enable'},token,404);
  await next.api(path,{action:'install'},token,404);
});

test('image edits preserve files, charge once and never fall back to generation on bad input', async t => {
  const {start, listen} = fixture(t);
  const seen = [];
  const png = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aWXkAAAAASUVORK5CYII=', 'base64');
  const upstream = await listen(http.createServer(async (req, res) => {
    const data = await new Request('http://127.0.0.1/', {
      method: 'POST', headers: req.headers, body:req, duplex:'half',
    }).formData();
    const files = await Promise.all([...data.values()].filter(v => typeof v !== 'string')
      .map(async file => Buffer.from(await file.arrayBuffer())));
    seen.push({path:req.url, model:data.get('model'), prompt:data.get('prompt'),
      count:data.getAll('image[]').length, single:data.has('image'), mask:data.has('mask'), files});
    res.writeHead(200, {'content-type':'application/json'});
    res.end(JSON.stringify({data:[{b64_json:png.toString('base64')}]}));
  }));
  const login = {email:'edits@example.org',password:'image-test-only'};
  const {root,api} = await start({AUTO_SETUP:'true', ADMIN_EMAIL:login.email, ADMIN_PASSWORD:login.password,
    BITAPI_PAYMENT_PROVIDERS:'mock', BITAPI_MEDIA_TTL:'0'});
  const {token} = await api('/api/login',login);
  const group = await api('/api/admin/groups',{name:'images',billing_policy:'balance',rate_multiplier:1,
    supported_models:['*'],concurrency_limit:0},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:5,notes:'fixture'},token);
  const model = 'local-image';
  await api('/api/admin/channels',{name:'test-edits',type:'image',api_key:'test-key',
    base_url:'http://127.0.0.1:'+upstream+'/v1',models:[model]},token);
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'per_request',per_request_price:1},token);
  const {key} = await api('/api/keys',{name:'image-test',quota:2,allowed_models:[model]},token);
  const request = () => {
    const body = new FormData();
    body.append('prompt','masked');
    body.append('model',model);
    for (const name of ['image[]','image[]','mask']) body.append(name,new Blob([png]),'fixture.png');
    return fetch(root+'/v1/images/edits', {method:'POST', body,
      headers:{Authorization:'Bearer '+key,'X-Request-ID':'edit-1'},signal:AbortSignal.timeout(15000)});
  };
  const first = await request();
  assert.equal(first.status,200,await first.text());
  assert.equal((await request()).status,409);
  const body = {kind:'image',model,prompt:'single',images:[{filename:'sample.png',data:png.toString('base64')}]};
  const result = await api('/api/playground/media',body,token);
  assert.equal(result.data.length,1);
  assert.ok(result.request_id);
  for (const images of ['bad', ['bm90LXBuZw=='], Array(5).fill(body.images[0])]) {
    await api('/api/playground/media',{...body,images},token,400);
  }
  assert.deepEqual(seen, [
    {path:'/v1/images/edits',model,prompt:'masked',count:2,single:false,mask:true,files:[png,png,png]},
    {path:'/v1/images/edits',model,prompt:'single',count:0,single:true,mask:false,files:[png]},
  ]);
  assert.equal((await api('/api/billing',null,token)).balance,3);
  for (const rid of ['edit-1',result.request_id]) {
    const usage = await api('/api/usage?request_id='+rid,null,token);
    assert.equal(usage.total,1);
    assert.equal(usage.recent[0].actual_cost,1);
  }
});
