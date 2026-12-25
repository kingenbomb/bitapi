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

test('upstream cache affinity, read accounting and measured coverage survive failover', async t => {
  const {start,listen}=fixture(t), seen=[];
  let report={}, reject=0;
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req) raw+=chunk;
    const body=JSON.parse(raw);
    seen.push(req.headers.authorization);
    if(reject){
      res.writeHead(reject,{'content-type':'application/json'});
      reject=0;
      return res.end('{"error":{"code":"not_available"}}');
    }
    const usage={prompt_tokens:10000,completion_tokens:100,total_tokens:10100,...report};
    const model=body.model;
    if(body.stream){
      assert.equal(body.stream_options.include_usage,true);
      res.writeHead(200,{'content-type':'text/event-stream'});
      const event=data=>'data: '+JSON.stringify(data)+'\n\n';
      return res.end(event({model,choices:[{index:0,delta:{content:'ok'},finish_reason:'stop'}]})+
        event({model,choices:[],usage})+'data: [DONE]\n\n');
    }
    res.writeHead(200,{'content-type':'application/json'});
    res.end(JSON.stringify({model,choices:[{message:{role:'assistant',content:'ok'},finish_reason:'stop'}],usage}));
  }));
  const login={email:'fixture@example.org',password:'login-screen-demo-1'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const model='cache-demo', account={group_ids:[1]}, endpoint='/api/admin/usage/cache/upstreams';
  await api('/api/admin/channels',{name:'ag',models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
    api_key:'fixture-primary',account},token);
  const imported=await api('/api/admin/channels/ag/keys',{keys:['fixture-secondary','fixture-third']},token);
  for(const id of imported.account_ids)await api('/api/admin/pool/accounts/'+id,account,token,200,'PATCH');
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'token',input_price:0.3,output_price:1.2,
    cache_read_price:0.03,cache_write_price:0.3},token);
  const key=(await api('/api/keys',{name:'fixture'},token)).key;
  const send=async (id,fields,stream=false)=>{
    report=fields;
    const answer=await api('/v1/chat/completions',{model,messages:[{role:'user',content:'fixed prefix '+id}],
      ...(stream?{stream,stream_options:{}}:{})},key,200,'POST',{'X-Request-ID':id});
    if(stream) assert.match(answer,/\[DONE\]/);
    const {logs}=await api('/api/admin/usage?request_id='+id,null,token);
    assert.equal(logs.length,1);
    return logs[0];
  };
  const flat={prompt_cache_hit_tokens:8000,prompt_cache_miss_tokens:2000};
  const a=await send('flat',flat);
  const b=await send('mixed',{...flat,prompt_tokens_details:{cached_tokens:0}},true);
  for(const log of [a,b]){
    assert.equal(log.input_tokens,2000);
    assert.equal(log.token_source,'upstream');
    assert.equal(log.pricing_snapshot.cache_read_field,'prompt_cache_hit_tokens');
    assert.equal(log.pricing_snapshot.cache_read_tokens,8000);
    assert.equal(log.pricing_snapshot.cache_write_tokens,null);
    assert.equal(log.pricing_snapshot.total_ctx,10000);
    assert.ok(Math.abs(log.cost-0.00096)<1e-10);
  }
  const missing=await send('missing',{});
  assert.equal(missing.pricing_snapshot.cache_read_tokens,null);
  const zero=await send('zero',{prompt_tokens_details:{cached_tokens:0}});
  assert.equal(zero.pricing_snapshot.cache_read_tokens,0);
  assert.ok(Math.abs(zero.cost-0.00312)<1e-10);
  assert.equal(new Set(seen).size,1);
  for(const status of [429,503]){
    reject=status;
    const fallback=await send('fallback-'+status,{});
    assert.notEqual(fallback.upstream_account_id,a.upstream_account_id);
    assert.equal(seen.at(-2),seen[0]);
    assert.notEqual(seen.at(-1),seen[0]);
  }
  await api(endpoint,null,null,401);
  const {items}=await api(endpoint+'?channel=ag&model='+model,null,token);
  assert.equal(items.length,2);
  const [first,second]=items;
  assert.equal(first.upstream_account_id,a.upstream_account_id);
  assert.deepEqual([first.requests,first.reported,first.cache_read_tokens,first.total_input_tokens],[4,3,16000,30000]);
  assert.deepEqual([second.requests,second.reported,second.cache_read_tokens,second.total_input_tokens],[2,0,null,null]);
  assert.deepEqual((await api(endpoint+'?account_id='+first.upstream_account_id,null,token)).items,[first]);
  assert.deepEqual((await api(endpoint+'?model=other',null,token)).items,[]);
});

test('channel groups apply to new keys, bound individual edits and replace overrides on save', async t => {
  const {start,listen}=fixture(t), calls=[];
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req)raw+=chunk;
    const {model}=JSON.parse(raw);
    calls.push([req.headers.authorization,model]);
    res.setHeader('Content-Type','application/json');
    res.end(JSON.stringify({model,choices:[{message:{role:'assistant',content:'ok'},finish_reason:'stop'}],
      usage:{prompt_tokens:2,completion_tokens:1}}));
  }));
  const credentials={email:'channel-groups@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:credentials.email,ADMIN_PASSWORD:credentials.password});
  const {token}=await api('/api/login',credentials);
  const channels='/api/admin/channels', groups='/api/admin/groups', pool='/api/admin/pool';
  const get=p=>api(p,null,token), post=(p,b,code=200)=>api(p,b,token,code);
  const patch=(p,b,code=200)=>api(p,b,token,code,'PATCH');
  const remove=(p,code=200)=>api(p,{},token,code,'DELETE');
  const path=id=>pool+'/accounts/'+id;
  const row=async id=>(await get(path(id))).account;
  const {id:extra}=await post(groups,{name:'extra'}), {id:other}=await post(groups,{name:'other'});
  const group_ids=[1,extra], west=channels+'/west';
  const config={base_url:'http://127.0.0.1:'+port+'/v1',models:['alpha','beta'],group_ids};
  await post(channels,{...config,name:'west',group_ids:[1,1]},400);
  await post(channels,{...config,name:'west',group_ids:[987654]},400);
  await post(channels,{...config,name:'west'});
  await remove(groups+'/'+extra,409);
  assert.deepEqual((await get(channels)).channels.find(c=>c.name==='west').config.group_ids,group_ids);
  assert.deepEqual((await get(pool+'/options')).channels.find(c=>c.name==='west').group_ids,group_ids);
  const {account_ids:[a,b]}=await post(west+'/keys',{key:'demo-a, demo-b'});
  for(const id of [a,b])assert.deepEqual((await row(id)).group_ids,group_ids);
  await post(channels,{...config,name:'east',group_ids:[other],api_key:'demo-c',account:{priority:23}});
  const east=(await get(pool+'?channel=east')).accounts[0];
  assert.deepEqual(east.group_ids,[other]);
  await patch(path(a),{group_ids:[extra],model_routes:{beta:'beta'},priority:33});
  await patch(path(b),{group_ids:[],paused:true});
  assert.equal((await post(west+'/keys',{key:'demo-a'})).skipped,1);
  await patch(path(a),{group_ids:[other]},400);
  await patch(groups+'/'+other,{account_ids:[east.id,a]},400);
  assert.deepEqual((await get(groups+'/'+other+'/bindings')).accounts.map(r=>r.id),[east.id]);
  const preview=await post(pool+'/preview',{ids:[a],filters:{pool_kind:'key'}});
  const bulk=await post(pool+'/bulk',{ids:[a],pool_kind:'key',versions:{[a]:preview.targets[0].version},action:'edit',changes:{group_ids:[other]}});
  assert.equal(bulk.failed,1);
  assert.match(bulk.results[0].message,/渠道/);
  const file={channel:'west',content:JSON.stringify([{api_key:'demo-outside',group_ids:[other]}])};
  for(const route of ['/import/preview','/import'])assert.equal((await post(pool+route,file)).failed,1);
  assert.deepEqual((await row(a)).group_ids,[extra]);
  await post('/api/admin/pricing',{model_pattern:'alpha',billing_mode:'token',input_price:1,output_price:2});
  const {key}=await post('/api/keys',{name:'consumer'});
  const chat=code=>api('/v1/chat/completions',{model:'alpha',messages:[{role:'user',content:'test'}]},key,code);
  await chat(503);
  await patch(west+'/routing',{priority:1,weight:2});
  await patch(west,{...config,group_ids:[other],pricing_links:[{model:'alpha',version:'stale'}]},409);
  assert.deepEqual((await row(a)).group_ids,[extra]);
  assert.deepEqual((await row(b)).group_ids,[]);
  await patch(west,{...config,notes:'reset'});
  assert.deepEqual((await row(a)).group_ids,group_ids);
  assert.equal((await row(a)).priority,33);
  assert.equal((await row(a)).model_routes,null);
  assert.deepEqual((await row(b)).group_ids,group_ids);
  assert.equal((await row(b)).paused,true);
  await chat(200);
  assert.deepEqual(calls,[['Bearer demo-a','alpha']]);
  await patch(path(a),{group_ids:[extra],expected_group_ids:[extra]},409);
  await patch(west,{...config,group_ids:[extra],expected_group_ids:group_ids});
  await patch(west,{...config,expected_group_ids:group_ids},409);
  await chat(503);
  const {account_ids:[added]}=await post(pool+'/import',{channel:'west',content:'demo-file'});
  assert.deepEqual((await row(added)).group_ids,[extra]);
  const counts=(await get(groups)).groups.find(g=>g.id===extra).account_channels;
  assert.deepEqual(counts,{west:3});
  const catalog='/api/admin/models';
  const bindings=()=>get(catalog+'/bindings?model=beta');
  const remap=({version,revision},code)=>api(catalog,{model:'beta',original_model:'beta',version,revision,
    published:true,display_order:0,disabled_channels:[],route_changes:[{channel:'west',upstream:'new-beta'}]},token,code,'PUT');
  const snapshot=await bindings();
  await patch(path(added),{group_ids:[]});
  await remap(snapshot,409);
  assert.deepEqual((await row(added)).group_ids,[]);
  await remap(await bindings(),200);
  assert.deepEqual((await row(added)).group_ids,[extra]);
  await patch(west,{...config,group_ids:[]});
  await patch(path(a),{group_ids:[extra]},400);
  const {account_ids:[last]}=await post(west+'/keys',{key:'demo-last'});
  for(const id of [a,b,added,last])assert.deepEqual((await row(id)).group_ids,[]);
  assert.deepEqual((await row(east.id)).group_ids,[other]);
  await remove(groups+'/'+extra);
  await patch(west,config,400);
  await remove(channels+'/east');
  await remove(groups+'/'+other);
  await post(channels,{...config,name:'east',group_ids:[1],api_key:'demo-again'});
  assert.deepEqual((await get(pool+'?channel=east')).accounts[0].group_ids,[1]);
});

test('channel models bound every key and editing the channel resets only its own selections', async t => {
  const {start,listen,dir}=fixture(t), calls=[];
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req) raw+=chunk;
    const {model}=JSON.parse(raw);
    calls.push([req.headers.authorization,model]);
    res.setHeader('content-type','application/json');
    res.end(JSON.stringify({model,choices:[{message:{role:'assistant',content:'ok'},finish_reason:'stop'}],
      usage:{prompt_tokens:3,completion_tokens:1}}));
  }));
  const login={email:'models@example.org',password:'local-fixture-test'};
  const env={AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password};
  const site=await start(env);
  const admin=(await site.api('/api/login',login)).token;
  const channels='/api/admin/channels', pool='/api/admin/pool/accounts/';
  const config={base_url:'http://127.0.0.1:'+port+'/v1',models:['alpha','beta'],model_map:{alpha:'remote-a'}};
  for(const name of ['west','east'])await site.api(channels,{...config,name},admin);
  const imported=await site.api(channels+'/west/keys',{key:'demo-first, demo-next\ndemo-last'},admin);
  assert.equal(imported.imported,3);
  const [first,next,last]=imported.account_ids;
  const [invalid]=(await site.api(channels+'/west/keys',{key:'legacy-invalid'},admin)).account_ids;
  const [east]=(await site.api(channels+'/east/keys',{key:'demo-east'},admin)).account_ids;
  await site.stop();
  const {DatabaseSync}=require('node:sqlite');
  const db=new DatabaseSync(path.join(dir,'fixture.db'));
  try {
    db.prepare('UPDATE accounts SET meta=? WHERE id=?').run(JSON.stringify({
      model_routes:{alpha:'remote-a',beta:'other-target',extra:'legacy'}
    }),first);
    db.prepare('UPDATE accounts SET meta=?,group_ids=? WHERE id=?')
      .run(JSON.stringify({model_routes:'invalid'}),'[1]',invalid);
  } finally {db.close();}
  const {api}=await start(env);
  const {token}=await api('/api/login',login);
  const account=async id=>(await api(pool+id,null,token)).account;
  const patch=(target,body,code=200)=>api(target,body,token,code,'PATCH');
  const inventory=async()=>(await api(channels,null,token)).channels.find(ch=>ch.name==='west').models;
  assert.deepEqual(await inventory(),config.models);
  assert.deepEqual((await account(first)).models,['alpha']);
  assert.deepEqual((await account(invalid)).models,[]);
  for(const id of [next,last,east]) {
    const row=await account(id);
    assert.deepEqual(row.models,config.models);
    assert.equal(row.model_routes,null);
    assert.equal(row.status,'active');
    assert.deepEqual(row.group_ids,[]);
  }
  const subset={beta:'beta'};
  await patch(pool+next,{model_routes:subset,paused:true,note:'preserve',priority:23});
  await patch(pool+east,{model_routes:subset});
  await patch(pool+first,{group_ids:[1]});
  await api(channels+'/west/keys',{key:'demo-stale',account:{group_ids:[1]},setup_models:true},token,400);
  const again=await api(channels+'/west/keys',{key:'demo-next'},token);
  assert.equal(again.skipped,1);
  assert.equal(again.pool.total,4);
  for(const model_pattern of ['alpha','beta','extra','new-model']) {
    await api('/api/admin/pricing',{model_pattern,billing_mode:'token',input_price:1,output_price:2},token);
  }
  const {key}=await api('/api/keys',{name:'consumer'},token);
  const list=async()=>(await api('/v1/models',null,key)).data.map(m=>m.id);
  const chat=(model,status=200)=>api('/v1/chat/completions',{model,messages:[{role:'user',content:'check'}]},key,status);
  assert.deepEqual(await list(),['alpha']);
  await chat('alpha');
  await chat('beta',503);
  await chat('extra',503);
  assert.deepEqual(calls,[['Bearer demo-first','remote-a']]);
  await patch(pool+invalid,{group_ids:[]});
  const edit={base_url:config.base_url,models:['beta','new-model'],model_map:{beta:'new-b'}};
  await patch(channels+'/west/routing',{priority:1,weight:2});
  await patch(channels+'/west',{...edit,pricing_links:[{model:'beta',version:'stale'}]},409);
  assert.deepEqual(await inventory(),config.models);
  assert.deepEqual((await account(next)).model_routes,subset);
  await patch(channels+'/west',edit);
  assert.deepEqual(await inventory(),edit.models);
  for(const id of [first,next,last,invalid]) {
    const row=await account(id);
    assert.deepEqual(row.models,edit.models);
    assert.equal(row.model_routes,null);
  }
  const saved=await account(next);
  assert.equal(saved.paused,true);
  assert.equal(saved.priority,23);
  assert.equal(saved.note,'preserve');
  assert.deepEqual((await account(first)).group_ids,[1]);
  assert.deepEqual((await account(east)).model_routes,subset);
  assert.deepEqual(await list(),edit.models);
  await chat('alpha',503);
  await chat('beta');
  assert.deepEqual(calls.at(-1),['Bearer demo-first','new-b']);
  await patch(pool+next,{expected_model_routes:subset,model_routes:subset},409);
  await patch(pool+first,{model_routes:{beta:'new-b'}});
  assert.deepEqual(await list(),['beta']);
  await patch(channels+'/west',{...edit,notes:'save again'});
  assert.deepEqual(await list(),edit.models);
});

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
    api_key:'test-private-key',account:{group_ids:[1]},model_map:{other:'vendor/original'}},token);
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
  await api('/api/admin/pool/accounts/'+account_id,{model_routes:{[dest]:'vendor/replaced'}},token,400,'PATCH');
  await api('/api/admin/pool/accounts/'+account_id,{model_routes:{[dest]:'vendor/example',other:'vendor/original'}},token,200,'PATCH');
  await post(stale,'DELETE',409);
  await patch('other',{account_id,allowed:false,expected_model_routes:(await acct()).model_routes,...await version('other')});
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
  await patch('single',{account_id,allowed:true,expected_model_routes:{},upstream:'vendor/single',...await version('single')},400);
  const west=(await read('single')).channels.find(ch=>ch.name==='west');
  assert.equal(west.default,false);
  assert.equal(west.overrides,0);
  assert.deepEqual((await acct()).model_routes,{});
  await edit('single',{route_changes:[{channel:'west',upstream:'vendor/single'}]});
  assert.equal((await acct()).model_routes,null);
  await patch('single',{account_id,allowed:false,expected_model_routes:null,...await version('single')});
  await patch('single',{account_id,allowed:true,expected_model_routes:{},upstream:'vendor/other',...await version('single')},400);
  await patch('single',{account_id,allowed:true,expected_model_routes:{},...await version('single')});
  assert.equal((await read('single')).channels.find(ch=>ch.name==='west').overrides,1);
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

test('model batch deletion checks one snapshot before removing routes, grants and replacement references', async t => {
  const {start,listen}=fixture(t);
  const port=await listen(http.createServer((req,res)=>res.end('{"data":[]}')));
  const login={email:'batch@example.org',password:'batch-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const path='/api/admin/models';
  const list=()=>api(path,null,token);
  const remove=(models,version,status=200)=>api(path,{models,version},token,status,'DELETE');
  const bindings=model=>api(path+'/bindings?model='+model,null,token);
  const upstream={name:'west',base_url:'http://127.0.0.1:'+port+'/v1',models:['one','two','key-only','other'],
    model_map:{one:'r1',two:'r2','key-only':'r3',other:'keep'},api_key:'demo-batch'};
  await api('/api/admin/channels',upstream,token);
  const basic={revision:0,published:false,display_order:0,disabled_channels:[],replacement:'one'};
  await api(path,{...basic,model:'held'},token);
  await api(path,{...basic,model:'also-removed'},token);
  const names=['one','two','also-removed','key-only'];
  const account=async()=>(await api('/api/admin/pool?channel=west',null,token)).accounts[0];
  const group=(await api('/api/admin/groups',{name:'special',supported_models:[...names,'other']},token)).id;
  await api('/api/admin/pricing',{model_pattern:'one',billing_mode:'token',input_price:1,output_price:2},token);
  const stale=(await list()).delete_version;
  await api('/api/admin/pool/accounts/'+(await account()).id,{model_routes:{one:'r1',two:'r2','key-only':'r3',other:'keep'}},token,200,'PATCH');
  await remove(names,stale,409);
  const {delete_version:version}=await list();
  await api(path,{models:names,version},null,401,'DELETE');
  await remove([],version,400);
  await remove(['one','one'],version,400);
  await remove(['one','missing'],version,409);
  assert.equal((await list()).delete_version,version);
  assert.equal((await account()).model_routes.one,'r1');
  assert.equal((await remove(names,version)).deleted,4);
  const result=await list();
  assert.deepEqual(result.models.map(r=>r.model).sort(),['held','other']);
  assert.equal(result.models.find(r=>r.model==='held').replacement,null);
  assert.deepEqual((await account()).model_routes,{other:'keep'});
  const remaining=await bindings('other');
  assert.deepEqual(remaining.groups.find(g=>g.id===group).supported_models,['other']);
  assert.equal(remaining.channels.find(ch=>ch.name==='west').upstream,'keep');
  assert.equal((await bindings('one')).prices,1);
  for (const name of names) {
    const history=await api('/api/admin/catalog/history?kind=model&target='+name,null,token);
    assert.equal(history.changes[0].after,null);
  }
  const {revision,version:single}=await bindings('other');
  await api(path,{model:'other',revision,version:single},token,200,'DELETE');
  assert.deepEqual((await account()).model_routes,{});
  const {deleted}=await api(path+'/options',{models:names},token);
  const addKey=(key,extra={},status=200)=>api('/api/admin/channels/west/keys',{key,...extra},token,status);
  const removed={account:{model_routes:{one:'new-1'}},restore_models:{one:deleted.one}};
  await addKey('demo-batch',removed,400);
  assert.equal((await addKey('demo-batch')).skipped,1);
  assert.deepEqual((await list()).models.map(m=>m.model),['held']);
  const originalId=(await account()).id;
  await addKey('demo-other',removed,400);
  assert.equal((await addKey('demo-other')).imported,1);
  await api('/api/admin/pool/accounts/'+originalId,{model_routes:{two:'new-2'},
    restore_models:{two:deleted.two}},token,400,'PATCH');
  assert.deepEqual((await list()).models.map(m=>m.model),['held']);
  const restore={base_url:upstream.base_url,models:['one','two'],model_map:{one:'new-1',two:'new-2'},
    restore_models:{one:deleted.one,two:deleted.two}};
  await api('/api/admin/channels/west',{...restore,model_map:{extra:'invalid'}},token,400,'PATCH');
  assert.deepEqual((await list()).models.map(m=>m.model),['held']);
  await api('/api/admin/channels/west',restore,token,200,'PATCH');
  assert.deepEqual((await account()).models,['one','two']);
  assert.equal((await account()).model_routes,null);
  const updated=(await list()).models;
  assert.deepEqual(updated.map(m=>m.model).sort(),['held','one','two']);
  assert.equal(updated.find(m=>m.model==='held').published,false);
  assert.equal(updated.find(m=>m.model==='one').price.input_price,1);
});

test('model availability distinguishes a paused account from missing pricing in a free group', async t => {
  const {start,listen}=fixture(t);
  const port=await listen(http.createServer((req,res)=>res.end('{"data":[]}')));
  const login={email:'access@example.org',password:'access-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const model='example-flash',path='/api/admin/models';
  await api('/api/admin/channels',{name:'west',base_url:'http://127.0.0.1:'+port+'/v1',models:[model],api_key:'fixture-only',account:{group_ids:[1]}},token);
  const account=(await api('/api/admin/pool?channel=west',null,token)).accounts[0];
  const pause=paused=>api('/api/admin/pool/accounts/'+account.id,{paused},token,200,'PATCH');
  const {group}=await api(path,null,token);
  const {id}=await api('/api/admin/groups',{name:'demo-free',billing_policy:'free',key_access:'public',account_ids:[account.id],supported_models:[model]},token);
  const {key}=await api('/api/keys',{name:'viewer',route_group_id:id},token);
  const list=async()=>(await api('/v1/models',null,key)).data.map(m=>m.id);
  const read=async gid=>(await api(path+'?group_id='+gid,null,token)).models.find(r=>r.model===model);
  await api('/api/admin/pricing',{model_pattern:model,group_id:group.id,billing_mode:'token',input_price:1,output_price:2},token);
  await pause(true);
  const inactive=await read(id);
  assert.equal(inactive.state,'offline');
  assert.equal(inactive.account_issue,'pending');
  assert.equal(inactive.routes[0].active,false);
  assert.equal(inactive.price,null);
  assert.equal((await read(group.id)).price.source,'group');
  assert.deepEqual(await list(),[]);
  await pause(false);
  assert.equal((await read(id)).state,'unpriced');
  assert.deepEqual(await list(),[]);
  await api('/api/admin/pricing',{model_pattern:model,group_id:id,billing_mode:'free'},token);
  assert.equal((await read(id)).state,'listed');
  assert.deepEqual(await list(),[model]);
  await pause(true);
  assert.deepEqual(await list(),[]);
});

test('account groups follow explicit bindings and per-user rates override rather than grant access',async t=>{
  const {start,listen}=fixture(t);
  let calls=0;
  const port=await listen(http.createServer((req,res)=>{
    calls++;
    res.setHeader('Content-Type','application/json');
    res.end(JSON.stringify({model:'dynamic',choices:[{message:{role:'assistant',content:'hi'},finish_reason:'stop'}],
      usage:{prompt_tokens:1,completion_tokens:1}}));
  }));
  const login={email:'group@example.org',password:'group-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const base='/api/admin/groups',adminPath='/api/admin/channels';
  const patch=(id,body,status=200)=>api(base+'/'+id,body,token,status,'PATCH');
  const groups=async()=>(await api(base,null,token)).groups;
  const {id:gid}=(await groups())[0];
  const listing=async key=>(await api('/v1/models',null,key)).data.map(m=>m.id);
  const {key}=await api('/api/keys',{name:'base'},token);
  const first={name:'west',base_url:'http://127.0.0.1:'+port+'/v1',models:['dynamic'],api_key:'fixture-0'};
  await api(adminPath,first,token);
  await api(adminPath+'/west/keys',{keys:Array.from({length:41},(_,i)=>'fixture-'+(i+1))},token);
  await api(adminPath,{...first,name:'east',models:['unbound'],api_key:'other-fixture'},token);
  for (const model_pattern of ['dynamic','unbound','changed']) {
    await api('/api/admin/pricing',{model_pattern,billing_mode:'per_request',per_request_price:1},token);
  }
  assert.deepEqual(await listing(key),[]);
  const rows=await api(base+'/accounts?channel=west',null,token);
  assert.equal(rows.accounts.length,42);
  assert.doesNotMatch(JSON.stringify(rows),/fixture-|secret|api_key/);
  const ids=rows.accounts.map(a=>a.id);
  await patch(gid,{supported_models:['unbound'],account_ids:ids,expected_account_ids:[],user_rates:{1:0.5},rate_multiplier:3});
  assert.deepEqual(await listing(key),['dynamic']);
  assert.deepEqual((await groups())[0].account_channels,{west:42});
  const billing=await api('/api/billing',null,token);
  assert.equal(billing.rate_multiplier,0.5);
  assert.deepEqual(billing.supported_models,['dynamic']);
  assert.equal((await api('/api/models/estimate',{models:['dynamic']},token)).results[0].amount,0.5);
  assert.equal((await api('/api/models')).rate_multiplier,3);
  await api('/api/admin/pool/accounts/'+ids[0],{model_routes:{changed:'vendor/name'}},token,400,'PATCH');
  await api(adminPath+'/west',{base_url:first.base_url,models:['dynamic','changed'],model_map:{changed:'vendor/name'}},token,200,'PATCH');
  for(const account of ids)await api('/api/admin/pool/accounts/'+account,{model_routes:{dynamic:'dynamic'}},token,200,'PATCH');
  assert.deepEqual(await listing(key),['dynamic']);
  await api('/api/admin/pool/accounts/'+ids[0],{model_routes:{changed:'vendor/name'}},token,200,'PATCH');
  assert.deepEqual(await listing(key),['changed','dynamic']);
  const spec={name:'dedicated',key_access:'exclusive',account_ids:ids.slice(1),user_rates:{1:0.25},
    billing_policy:'balance',rate_multiplier:2};
  const {id}=await api(base,spec,token);
  await api('/api/keys',{name:'forbidden',route_group_id:id},token,403);
  await patch(id,{key_user_ids:[1],expected_key_user_ids:[]});
  const personal=await api('/api/keys',{name:'personal',route_group_id:id},token);
  assert.deepEqual(await listing(personal.key),['dynamic']);
  const summary=await api('/api/keys',null,token);
  assert.equal(summary.route_groups[0].rate_multiplier,0.25);
  assert.doesNotMatch(JSON.stringify(summary),/user_rates|key_user_ids/);
  assert.equal((await api('/api/models?api_key_id='+personal.id,null,token)).rate_multiplier,0.25);
  await api('/api/admin/users/1/balance',{amount:10,notes:'fixture'},token);
  const chat=()=>api('/v1/chat/completions',{model:'dynamic',messages:[{role:'user',content:'check '+calls}]},personal.key);
  const balance=async()=>(await api('/api/billing',null,token)).balance;
  const previous=await balance();
  await chat();
  assert.equal(await balance(),previous-0.25);
  await patch(id,{expected_user_rates:{},user_rates:{},account_ids:[]},409);
  await patch(id,{expected_user_rates:spec.user_rates,user_rates:{1:-1}},400);
  await patch(id,{expected_user_rates:spec.user_rates,user_rates:{999999:1}},400);
  assert.deepEqual(await listing(personal.key),['dynamic']);
  await patch(id,{expected_user_rates:spec.user_rates,user_rates:{1:0}});
  assert.equal((await api('/api/models?api_key_id='+personal.id,null,token)).rate_multiplier,0);
  await chat();
  assert.equal(await balance(),previous-0.25);
  await patch(id,{expected_user_rates:{1:0},user_rates:{}});
  await chat();
  assert.equal(await balance(),previous-2.25);
  await patch(id,{key_user_ids:[],expected_key_user_ids:[1]});
  await api('/v1/models',null,personal.key,403);
  await patch(gid,{account_ids:[],expected_account_ids:ids});
  assert.deepEqual(await listing(key),[]);
  assert.deepEqual((await api('/api/models',null,token)).data,[]);
  await api('/v1/chat/completions',{model:'dynamic',messages:[{role:'user',content:'denied'}]},key,503);
  assert.equal(calls,3);
});

test('pricing batch preview binds the exact rules and routes, deletion keeps per-rule history', async t => {
  const {start}=fixture(t);
  const login={email:'batch@example.org',password:'batch-price-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const path='/api/admin/pricing';
  const list=()=>api(path,null,token);
  const price=(model_pattern,group_id=null)=>({model_pattern,group_id,billing_mode:'token',input_price:1,output_price:2});
  const {group}=await api('/api/admin/models/options',{models:['test-price']},token);
  const rules=[price('test-price'),price('test-price',group.id),price('keep')];
  await api(path+'/import',{pricing:rules},token);
  const {pricing,version}=await list();
  const ids=pricing.filter(r=>r.model_pattern==='test-price').map(r=>r.id_str ?? r.id);
  assert.equal(ids.length,2);
  const preview=(remove_ids,status=200)=>api(path+'/preview',{remove_ids,version},token,status);
  const remove=(remove_ids,delete_version,status=200)=>api(path,{remove_ids,delete_version},token,status,'DELETE');
  await api(path,{remove_ids:ids},null,401,'DELETE');
  await preview([],400);
  await preview([String(ids[0])],400);
  await preview([ids[0],ids[0]],400);
  await preview([...ids,999],409);
  const first=await preview(ids);
  await remove(ids.slice(1),first.delete_version,409);
  await api('/api/admin/channels',{name:'batch',base_url:'http://127.0.0.1:9900/v1',
    models:['test-price'],api_key:'fixture',account:{group_ids:[group.id]}},token);
  await remove(ids,first.delete_version,409);
  assert.equal((await list()).pricing.length,3);
  const fresh=await preview(ids);
  assert.equal(fresh.impacts.length,1);
  assert.equal(fresh.impacts[0].model,'test-price');
  assert.equal(fresh.impacts[0].after,null);
  assert.equal((await remove(ids,fresh.delete_version)).deleted,2);
  await remove(ids,fresh.delete_version,409);
  assert.deepEqual((await list()).pricing.map(r=>r.model_pattern),['keep']);
  const {changes}=await api('/api/admin/catalog/history?kind=price',null,token);
  assert.deepEqual(changes.filter(r=>!r.after && r.before?.model_pattern==='test-price').map(r=>r.target).sort(),ids.map(String).sort());
});

test('official pricing updates bound models only, preserves previous bills and rejects stale changes', async t => {
  const {start,listen}=fixture(t);
  const port=await listen(http.createServer((req,res)=>{
    req.resume();
    res.setHeader('Content-Type','application/json');
    res.end(JSON.stringify({model:'public-demo',choices:[{message:{role:'assistant',content:'ok'},finish_reason:'stop'}],
      usage:{prompt_tokens:4,completion_tokens:1}}));
  }));
  const login={email:'official@example.org',password:'official-pricing-test'};
  const env={AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password};
  const {api,stop}=await start(env);
  const {token}=await api('/api/login',login);
  const path='/api/admin/pricing', official=path+'/official', models='/api/admin/models';
  const list=()=>api(official,null,token);
  const active=async()=> (await api(path,null,token)).pricing;
  const model='public-demo', name='vendor/reference';
  const source=async()=> (await list()).pricing.find(r=>r.model_pattern===name);
  const prepare=async(rule,removing=false,status=200)=>api(official+'/preview',
    {rule,version:(await list()).version,removing},token,status);
  const save=(rule,{version,confirmation},status=200,method='POST')=>
    api(official,{rule,version,confirmation},token,status,method);
  const rule={model_pattern:name,provider:'Demo',source_url:'https://example.org/prices',
    billing_mode:'token',input_price:3,output_price:2,cache_read_price:0.5,cache_write_price:4};
  await api(official,null,null,401);
  await prepare({...rule,model_pattern:'demo*'},false,400);
  await prepare({...rule,source_url:'javascript:void(0)'},false,400);
  await prepare({...rule,output_price:-1},false,400);
  await prepare({...rule,group_id:1},false,400);
  const first=await prepare(rule);
  await save({...rule,input_price:8},first,409);
  await save(rule,first);
  assert.deepEqual(await active(),[]);
  const original=await source();
  assert.equal(original.bound_count,0);
  const ref={official_model:name,official_revision:original.revision};
  const create={model,revision:0,published:true,display_order:0,disabled_channels:[],official_binding:ref};
  await api(models,{...create,official_binding:{...ref,official_revision:'outdated'}},token,409);
  assert.deepEqual((await api(models,null,token)).models,[]);
  await api(models,create,token);
  const before=await api(models,null,token);
  await api(models,{models:[model],version:before.delete_version},token,200,'DELETE');
  const preview=()=>api(models+'/options',{models:[model]},token);
  const {group,deleted,options}=await preview();
  assert.ok(deleted[model]>0);
  assert.equal(options.find(o=>o.id===model).price.official_model,name);
  const channel={name:'west',base_url:'http://127.0.0.1:'+port+'/v1',models:[model],
    api_key:'fixture',account:{group_ids:[group.id]}};
  const connect=(extra,status)=>api('/api/admin/channels',{...channel,...extra},token,status);
  await connect({},409);
  await connect({restore_models:{[model]:deleted[model]+1}},409);
  await connect({restore_models:deleted,models:['other']},400);
  await connect({restore_models:deleted,model_map:{missing:'vendor'}},400);
  assert.deepEqual((await preview()).deleted,deleted);
  assert.deepEqual((await api(models,null,token)).models,[]);
  await connect({restore_models:deleted},200);
  const restored=(await api(models,null,token)).models[0];
  assert.equal(restored.state,'listed');
  assert.equal(restored.price.price_rules.official_model,name);
  assert.equal((await preview()).deleted[model],undefined);
  const {key}=await api('/api/keys',{name:'demo'},token);
  const chat=content=>api('/v1/chat/completions',{model,messages:[{role:'user',content}]},key);
  const logs=async()=> (await api('/api/admin/usage',null,token)).logs;
  await chat('first');
  const past=(await logs())[0];
  assert.equal(past.cost,14/1e6);
  assert.equal(past.pricing_snapshot.official_model,name);
  const changed={...rule,input_price:7};
  const stale=await prepare(changed);
  assert.equal(stale.impacts[0].model,model);
  const manual={model_pattern:model,billing_mode:'token',input_price:1,output_price:2,group_id:group.id};
  await api(path,manual,token);
  await save(changed,stale,409);
  assert.equal((await prepare(changed)).impacts.length,0);
  await api(path,{...manual,price_rules:ref,input_price:99},token);
  assert.equal((await active()).find(r=>r.group_id).input_price,3);
  assert.equal((await source()).bound_count,2);
  await prepare(rule,true,409);
  const fresh=await prepare(changed);
  assert.equal(fresh.bound.length,2);
  assert.equal((await save(changed,fresh)).updated,2);
  assert.ok((await active()).every(r=>r.input_price===7));
  await api(path,{...manual,price_rules:ref},token,409);
  await chat('later');
  const later=await logs();
  assert.equal(later.find(r=>r.id!==past.id).cost,30/1e6);
  assert.deepEqual(later.find(r=>r.id===past.id),past);
  await api(path,manual,token);
  await api(path,{...manual,group_id:null},token);
  await save(changed,await prepare(changed,true),200,'DELETE');
  assert.equal(await source(),undefined);
  const builtin=(await list()).pricing.find(r=>r.model_pattern==='deepseek-flash');
  assert.equal(builtin.price_rules.windows.length,2);
  await save(builtin,await prepare(builtin,true),200,'DELETE');
  await stop();
  const next=await start(env);
  const again=(await next.api('/api/login',login)).token;
  assert.ok((await next.api(official,null,again)).pricing.every(r=>r.model_pattern!==builtin.model_pattern));
  assert.ok((await next.api(path,null,again)).pricing.every(r=>r.input_price===1));
});

test('official pricing sync imports vendor costs once, protects manual edits and refreshes bindings atomically', async t => {
  const { start, listen, dir } = fixture(t);
  const login = {email:'price-sync@example.org',password:'price-sync-fixture'};
  const price = '/api/admin/pricing', path = price+'/official';
  const demo = 'demo-source';
  const quote = (name,n) => ({name, platform:'openai', pricing:{input_price:99},
    official_pricing:{pricing_currency:'USD',input_price:n/1e6,output_price:8e-6}});
  const model = {litellm_provider:'openai',mode:'chat',source:'https://developers.openai.com/api/docs/pricing',
    input_cost_per_token:2e-6, output_cost_per_token:10e-6, cache_read_input_token_cost:1e-7,
    input_cost_per_token_above_272k_tokens:4e-6,output_cost_per_token_above_272k_tokens:15e-6};
  const long=quote('tiered-test',1);
  long.official_pricing.intervals=[{min_tokens:0,max_tokens:200000,input_price:1e-6,output_price:8e-6},
    {min_tokens:200000,max_tokens:null,input_price:3e-6,output_price:12e-6}];
  const plaza = {data:{groups:[
    {rate_multiplier:0.1,models:[quote(demo,77),quote('duplicate',3),quote('conflict',1),long]},
    {models:[quote('duplicate',3),quote('conflict',2),quote('invalid',-1),{name:'no-rate',pricing:{input_price:27}}]}
  ]}};
  let fail='',block,notify;
  const port = await listen(http.createServer(async(req,res)=>{
    req.resume();
    if (block) {notify();await block;}
    res.setHeader('content-type','application/json');
    res.end(JSON.stringify(fail.includes(req.url) ? {} : req.url==='/lite' ?
      {[demo]:model,['openai/'+demo]:{...model,cache_creation_input_token_cost:0},
        duplicate:{...model,input_cost_per_token:3e-6},
        'tiered-test':{...model,input_cost_per_token_above_272k_tokens:3e-6},
        conflict:model,'openai/conflict':{...model,input_cost_per_token:9e-6},
        invalid:{...model,source:'https://example.org/reseller'},
        'no-rate':{...model,source:'https://fakeopenai.com/pricing'}} : plaza));
  }));
  const base='http://127.0.0.1:'+port;
  const env={AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password,
    BITAPI_OFFICIAL_LITELLM_URL:base+'/lite',BITAPI_OFFICIAL_XINGDU_URL:base+'/plaza'};
  const { api, stop }=await start(env);
  const { token }=await api('/api/login',login);
  const list=()=>api(path,null,token);
  const row=(data,n=demo)=>data.pricing.find(x=>x.model_pattern===n);
  const sync=(status=200)=>api(path+'/sync',{},token,status);
  const schedule=(interval_hours,status=200)=>api(path+'/schedule',{interval_hours},token,status,'PUT');
  const change=async(rule,removing=false)=>{
    const {version}=await list();
    const {confirmation}=await api(path+'/preview',{rule,removing,version},token);
    await api(path,{version,rule,confirmation},token,200,removing?'DELETE':'POST');
  };
  await api(path+'/sync',{},null,401);
  await api(path+'/schedule',{interval_hours:0},null,401,'PUT');
  let first=await list();
  for(let i=0;!first.sync.last_at && i<60;i++){
    await new Promise(resolve=>setTimeout(resolve,50));
    first=await list();
  }
  assert.ok(first.pricing.length>300);
  assert.equal(first.sync.automatic,true);
  assert.equal(first.sync.next_at-first.sync.last_at,86400);
  assert.equal(first.sync.added,3);
  assert.equal(first.sync.plaza_total,6);
  assert.deepEqual(first.sync.missing.map(x=>x.model),['conflict']);
  assert.equal(first.sync.excluded,2);
  for(const name of ['conflict','invalid','no-rate'])assert.equal(row(first,name),undefined);
  assert.ok(first.pricing.every(r=>r.sync_source!=='xingdu'));
  plaza.data.groups[0].models.push(quote('plaza-only',3));
  assert.equal((await sync()).excluded,3);
  assert.equal(row(await list(),'plaza-only'),undefined);
  assert.equal(row(first).input_price,2);
  assert.equal(row(first).cache_read_price,0.1);
  assert.equal(row(first).long_threshold,272000);
  assert.equal(row(first).long_output_price,15);
  assert.equal(row(first,'tiered-test').long_input_price,3);
  assert.equal(row(first,'duplicate').input_price,3);
  assert.equal((await sync()).changed,0);
  assert.equal((await list()).version,first.version);
  assert.deepEqual((await api(price,null,token)).pricing,[]);
  await schedule(-1,400);
  const interval=await schedule(6);
  assert.equal(interval.next_at-interval.last_at,21600);
  assert.equal((await schedule(0)).next_at,null);
  const rule={model_pattern:'demo-alias',price_rules:{official_model:demo,official_revision:row(first).revision}};
  await api(price,rule,token);
  const active=async()=> (await api(price,null,token)).pricing[0];
  await change({...row(first,'duplicate'),input_price:9});
  await change(row(first,'tiered-test'),true);
  model.input_cost_per_token=5e-6;
  let release;
  block=new Promise(resolve=>{release=resolve;});
  const started=new Promise(resolve=>{notify=resolve;});
  const running=sync();
  try{
    await started;
    await sync(409);
  }finally{release();}
  const result=await running;
  assert.equal(result.changed,1);
  assert.equal(result.updated,1);
  assert.equal((await active()).input_price,5);
  assert.equal((await active()).model_pattern,'demo-alias');
  await api(price,rule,token,409);
  const updated=await list();
  assert.equal(row(updated,'duplicate').input_price,9);
  assert.equal(row(updated,'duplicate').manual,true);
  assert.equal(row(updated,'tiered-test'),undefined);
  delete model.cache_read_input_token_cost;
  assert.equal((await sync()).changed,0);
  assert.equal((await active()).cache_read_price,0.1);
  model.cache_read_input_token_cost=1e-7;
  fail='/lite';
  await sync(502);
  assert.deepEqual((await list()).sync.errors,['LiteLLM']);
  assert.equal((await active()).input_price,5);
  fail='/lite/plaza';
  await sync(502);
  assert.equal((await list()).version,updated.version);
  fail='';
  await change({...row(updated,'duplicate'),follow_sync:true});
  assert.equal((await sync()).changed,1);
  assert.equal(row(await list(),'duplicate').input_price,3);
  await stop();
  const {DatabaseSync}=require('node:sqlite');
  const db=new DatabaseSync(require('node:path').join(dir,'fixture.db'));
  try {
    db.prepare("INSERT INTO catalog_changes(kind,target,actor_id,after_json,created_at) VALUES('official_price','plaza-only',1,?,1)")
      .run(JSON.stringify({model_pattern:'plaza-only',sync_source:'xingdu',input_price:3}));
  } finally { db.close(); }
  const next=await start(env);
  const again=(await next.api('/api/login',login)).token;
  const restarted=await next.api(path,null,again);
  assert.equal(restarted.sync.interval_hours,0);
  assert.equal(restarted.sync.automatic,false);
  assert.equal(row(restarted,'tiered-test'),undefined);
  assert.equal(row(restarted,'plaza-only'),undefined);
  assert.equal(row(restarted).input_price,5);
});

test('linked pricing follows changes by group without renaming the upstream model or repricing history', async t => {
  const {start,listen}=fixture(t),seen=[];
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await (const chunk of req) raw+=chunk;
    const {model}=JSON.parse(raw);
    seen.push(model);
    res.setHeader('Content-Type','application/json');
    res.end(JSON.stringify({model,choices:[{message:{role:'assistant',content:'ok'},finish_reason:'stop'}],
      usage:{prompt_tokens:4,completion_tokens:1}}));
  }));
  const login={email:'pricing@example.org',password:'pricing-fixture-test'};
  const env={AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password};
  const {api,stop}=await start(env);
  const {token}=await api('/api/login',login);
  const path='/api/admin/models',pricing='/api/admin/pricing';
  const options=()=>api(path+'/options',{models:['public-a','price-b']},token);
  const catalog=async()=> (await api(path,null,token)).models;
  const rule=(model_pattern,input_price,group_id=null)=>({model_pattern,billing_mode:'token',input_price,output_price:2,group_id});
  await api(pricing,rule('price-b',3),token);
  await api(pricing,rule('public-a',9),token);
  const {group,version}=await options();
  const link={model:'public-a',pricing_model:'price-b',version,group_id:group.id};
  const channel={name:'west',base_url:'http://127.0.0.1:'+port+'/v1',models:['public-a','price-b','key-alias','import-alias'],
    model_map:{'public-a':'vendor/target','key-alias':'remote','import-alias':'remote-another'},api_key:'pricing-test',account:{group_ids:[group.id]}};
  const create=(links,status)=>api('/api/admin/channels',{...channel,pricing_links:links},token,status);
  await create([{...link,pricing_model:'unknown-price'}],400);
  await create([{...link,model:'outside'}],400);
  await create([link,{...link,model:'price-b',pricing_model:'public-a'}],400);
  await create([{...link,version:'old'}],409);
  assert.deepEqual(await catalog(),[]);
  await create([link],200);
  const option=(await options()).options.find(r=>r.id==='public-a');
  assert.equal(option.pricing_model,'price-b');
  assert.equal(option.price.input_price,3);
  assert.equal(option.own_price.input_price,9);
  const {key}=await api('/api/keys',{name:'demo'},token);
  const chat=content=>api('/v1/chat/completions',{model:'public-a',messages:[{role:'user',content}]},key);
  const logs=async()=> (await api('/api/admin/usage',null,token)).logs;
  await chat('first');
  const original=(await logs())[0];
  assert.equal(original.model,'public-a');
  assert.equal(original.pricing_snapshot.pricing_model,'price-b');
  assert.equal(original.cost,14/1e6);
  const change=rule('price-b',7,group.id);
  const preview=await api(pricing+'/preview',{rule:change},token);
  assert.ok(preview.impacts.some(r=>r.model==='public-a' && r.group.id===group.id));
  await api(pricing+'?version='+preview.version,change,token);
  assert.equal((await catalog()).find(r=>r.model==='public-a').price.input_price,7);
  await chat('second');
  const later=await logs();
  assert.equal(later.find(r=>r.id!==original.id).cost,30/1e6);
  assert.deepEqual(later.find(r=>r.id===original.id),original);
  assert.deepEqual(seen,['vendor/target','vendor/target']);
  const account=(await api('/api/admin/pool?channel=west',null,token)).accounts[0];
  const accountPath='/api/admin/pool/accounts/'+account.id;
  const mapping={model_routes:{'key-alias':'remote','public-a':'vendor/target'}};
  await api(accountPath,{...mapping,pricing_links:[{...link,model:'key-alias'}]},token,409,'PATCH');
  assert.equal((await api(accountPath,null,token)).account.model_routes,null);
  await api(accountPath,{...mapping,pricing_links:[{...link,model:'key-alias',version:(await options()).version}]},token,200,'PATCH');
  assert.equal((await catalog()).find(r=>r.model==='key-alias').price.input_price,7);
  const b=await api(path+'/bindings?model=price-b',null,token);
  await api(path,{model:'new-price',original_model:'price-b',revision:b.revision,version:b.version,
    published:true,display_order:0,disabled_channels:[]},token,200,'PUT');
  assert.equal((await catalog()).find(r=>r.model==='public-a').pricing_model,'new-price');
  const own={...rule('public-a',4),use_own_price:true};
  const ownPreview=await api(pricing+'/preview',{rule:own},token);
  assert.ok(ownPreview.impacts.some(r=>r.model==='public-a'));
  await api(pricing+'?version='+ownPreview.version,own,token);
  const wildcard=await api(pricing,rule('remote-*',6),token);
  const available=await options();
  assert.equal(available.options.find(r=>r.id==='remote-*').known,false);
  const keyPath='/api/admin/channels/west/keys';
  const selection={model_routes:{'import-alias':'remote-another'}};
  const pricing_links=[{...link,model:'import-alias',pricing_model:'remote-*',version:available.version}];
  await api(keyPath,{key:'test-key-import',account:selection,pricing_links},token,400);
  const added=await api(keyPath,{key:'test-key-import'},token);
  assert.equal(added.imported,1);
  await api('/api/admin/pool/accounts/'+added.account_ids[0],{...selection,pricing_links},token,200,'PATCH');
  assert.equal((await catalog()).find(r=>r.model==='import-alias').price.input_price,6);
  await api(pricing+'/'+wildcard.id,null,token,200,'DELETE');
  assert.equal((await catalog()).find(r=>r.model==='import-alias').price,null);
  await stop();
  const restart=await start(env);
  const next=(await restart.api('/api/login',login)).token;
  const saved=(await restart.api(path,null,next)).models;
  assert.equal(saved.find(r=>r.model==='public-a').price.input_price,4);
  assert.equal(saved.find(r=>r.model==='public-a').pricing_model,null);
  assert.equal(saved.find(r=>r.model==='key-alias').price.input_price,7);
});

test('catalog lists only enabled channels and preserves callable model IDs', async t => {
  const { start, listen } = fixture(t);
  const port = await listen(http.createServer((req, res) => res.end('{"data":[]}')));
  const login = {email:'catalog@example.org', password:'catalog-fixture'};
  const {api} = await start({AUTO_SETUP:'true', ADMIN_EMAIL:login.email, ADMIN_PASSWORD:login.password});
  const {token} = await api('/api/login', login);
  for (const name of ['south','north','paused','offline']) {
    await api('/api/admin/channels', {name, type:'openai', models:['chat-1'],
      base_url:'http://127.0.0.1:'+port+'/v1',api_key:'fixture-key',account:{group_ids:[1]},model_map:{'chat-1':'internal-alias'}},token);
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
    api_key: 'fixture-key', account:{group_ids:[group.id]}, models: ['local']}, admin);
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
  await api('/api/admin/usage/cache/upstreams',null,buyer,403);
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
  await chat("second",503);
  const shared=(await api('/api/admin/pool?channel=fixture',null,token)).accounts.find(row=>row.shared_key);
  await api('/api/admin/groups/1',{account_ids:[shared.id],expected_account_ids:[]},token,200,'PATCH');
  await chat("first",503);
  assert.equal(calls.length,before);
  await chat("second",200);
  assert.deepEqual(calls.at(-1),["Bearer fixture-share","beta"]);
  await api('/api/admin/channels/fixture',{base_url:'http://127.0.0.1:'+port+'/v1',models:['first','second'],
    model_map:{first:'alpha',second:'beta'}},token,200,'PATCH');
  assert.deepEqual((await api('/api/admin/pool/accounts/'+shared.id,null,token)).account.models,['second']);
  await chat("first",503);
  await chat("third",503);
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

test('official pricing charges actual image tokens and preserves modality rates on sync', async t => {
  const {start,listen}=fixture(t);
  const model='image-alias', id='gpt-image-2.6-flare';
  const names=["gpt-image-2","gpt-image-2.5-flare","gpt-image-2.5-sunburst","gpt-image-2.6-flare","gpt-image-2.6-sunburst"];
  const excluded=['quick-fast','quick-smart','quick-balanced','gpt-image-1k-th','gpt-image-2.5','gpt-image-2.6'];
  const tariff={litellm_provider:'openai',mode:'image_generation',source:'https://developers.openai.com/api/docs/pricing',input_cost_per_token:5e-6,
    cache_read_input_token_cost:1.25e-6,input_cost_per_image_token:8e-6,
    cache_read_input_image_token_cost:2e-6,output_cost_per_image_token:30e-6,output_cost_per_image_token_batches:15e-6};
  const lite={[id]:tariff,'gpt-image-2.5':tariff};
  const models=[...excluded,...names].map(name=>({name,official_pricing:{pricing_currency:'USD',input_price:1,output_price:2}}));
  let usage={input_tokens:100,output_tokens:500,input_tokens_details:{text_tokens:30,image_tokens:70,
    cached_tokens:20,cached_tokens_details:{text_tokens:10,image_tokens:10}}};
  const port=await listen(http.createServer((req,res)=>{
    req.resume();
    res.setHeader('Content-Type','application/json');
    res.end(JSON.stringify(req.url==='/lite'?lite:req.url==='/plaza'?{data:{groups:[{models}]}}:
      {data:[{b64_json:'iVBORw0KGgo='},{b64_json:'iVBORw0KGgo='}],usage}));
  }));
  const login={email:'image-rates@example.org',password:'image-pricing-test'};
  const base='http://127.0.0.1:'+port;
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password,
    BITAPI_OFFICIAL_LITELLM_URL:base+'/lite',BITAPI_OFFICIAL_XINGDU_URL:base+'/plaza'});
  const {token}=await api('/api/login',login);
  const path='/api/admin/pricing',official=path+'/official';
  const list=()=>api(official,null,token);
  const sync=()=>api(official+'/sync',{},token);
  for(let i=0;i<60 && !(await list()).sync.last_at;i++) await new Promise(resolve=>setTimeout(resolve,50));
  assert.equal((await list()).sync.changed,0);
  const report=await sync();
  assert.deepEqual([report.excluded,report.plaza_total,report.missing,report.changed],[6,11,[],0]);
  const {pricing,version}=await list();
  const find=n=>pricing.find(r=>r.model_pattern===n);
  for(const n of names){
    const r=find(n);
    assert.equal(r.source_url,'https://developers.openai.com/api/docs/models/'+n);
    assert.deepEqual([r.input_price,r.cache_read_price,r.output_price],[5,1.25,30]);
    assert.deepEqual(r.price_rules.image_tokens,{input_price:8,cache_read_price:2});
  }
  assert.ok(excluded.every(n=>!find(n)));
  assert.deepEqual((await api(path,null,token)).pricing,[]);
  const rule=find(id);
  const sample={in_tok:20,cache_read:10,image_input:60,image_cache_read:10,out_tok:500,units:2};
  const original=(20*5+10*1.25+60*8+10*2+500*30)/1e6;
  const preview=await api(official+'/preview',{version,rule,...sample},token);
  assert.equal(preview.image_sample,original);
  await api(official+'/preview',{version,rule:{...rule,price_rules:{image_tokens:{input_price:4}}}},token,400);
  const group=await api('/api/admin/groups',{name:'images',billing_policy:'balance',rate_multiplier:0.5},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:2,notes:'fixture'},token);
  await api('/api/admin/channels',{name:'image-price',type:'openai',api_key:'local-test',base_url:base+'/v1',
    models:[model],model_map:{[model]:id},account:{group_ids:[group.id]}},token);
  await api(path,{model_pattern:model,price_rules:{official_model:id,official_revision:rule.revision}},token);
  const {key}=await api('/api/keys',{name:'image-test',quota:1,allowed_models:[model]},token);
  const call=(rid,status=200)=>api('/v1/images/generations',{model,prompt:'fixture',n:2},key,status,'POST',{'X-Request-ID':rid});
  const log=async rid=>(await api('/api/usage?request_id='+rid,null,token)).recent[0];
  await call('original');
  const first=await log('original');
  assert.equal(first.actual_cost,original*0.5);
  assert.equal(first.token_source,'upstream');
  const snap=first.pricing_snapshot;
  assert.deepEqual([first.input_tokens,first.output_tokens,snap.total_ctx,snap.image_input_tokens,
    snap.text_input_tokens,snap.cache_read_tokens,snap.image_cache_read_tokens,snap.text_cache_read_tokens],[80,500,100,60,20,20,10,10]);
  tariff.input_cost_per_image_token=10e-6;
  assert.equal((await sync()).updated,1);
  delete tariff.cache_read_input_image_token_cost;
  lite['gpt-image-2']={...tariff,input_cost_per_image_token:8e-6,cache_read_input_image_token_cost:2e-6};
  assert.equal((await sync()).updated,0);
  await call('updated');
  const latest=await log('updated');
  assert.equal(latest.pricing_snapshot.image_input_price,10);
  assert.equal(latest.actual_cost,(20*5+10*1.25+60*10+10*2+500*30)/2e6);
  assert.equal((await log('original')).pricing_snapshot.image_input_price,8);
  const bill=(await api('/api/wallet?query=original',null,token)).items[0];
  assert.deepEqual([bill.image_input_price,bill.image_cache_read_price,bill.cache_read_price],[8,2,1.25]);
  delete usage.input_tokens_details.cached_tokens_details;
  await call('ambiguous',502);
  usage=undefined;
  await call('absent',502);
  assert.equal((await log('absent')).actual_cost,0);
  assert.ok(Math.abs((await api('/api/billing',null,token)).balance-(2-first.actual_cost-latest.actual_cost))<1e-9);
  const edit={kind:'image',model,prompt:'edit',images:[{filename:'ref.png',data:'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aWXkAAAAASUVORK5CYII='}]};
  usage={input_tokens:50,output_tokens:50,input_tokens_details:{text_tokens:10,image_tokens:40}};
  const result=await api('/api/playground/media',edit,token);
  assert.equal((await log(result.request_id)).actual_cost,(10*5+40*10+50*30)/2e6);
  delete usage.input_tokens_details;
  await api('/api/playground/media',edit,token,502);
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
  await api('/api/admin/channels',{name:'test-edits',type:'image',api_key:'test-key',account:{group_ids:[group.id]},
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
