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

  async function start(options = {}, {meterStore=false}={}) {
    // Do not inherit credentials, database paths, external proxies or any runtime on PATH.
    const site = meterStore ? {} : {
      BITAPI_HOST: '127.0.0.1', BITAPI_PORT: '0', BITAPI_DB: path.join(dir, 'fixture.db'),
      BITAPI_PRICING_URL: '', BITAPI_PRICING_PATH: path.join(dir, 'prices.json'),
      BITAPI_MCP_KEY_GLOB: path.join(dir, '*.none'),
      BITAPI_MAX_REQUEST_BYTES: '32768', AUTO_SETUP: 'false',
    };
    const env = {TEMP: dir, TMP: dir, TMPDIR: dir, HOME: dir, PATH: dir, ...site, ...options};
    for (const key of ['SYSTEMROOT', 'WINDIR']) if (process.env[key]) env[key] = process.env[key];
    const child = spawn(binary, meterStore?['--meter-store']:[], {
      cwd:meterStore?path.dirname(env.BITAPI_METER_STORE_DB):repo, env, windowsHide:true, stdio:['ignore','pipe','pipe'],
    });
    let exited = false;
    const done = new Promise(resolve => child.once('close', code => { exited = true; resolve(code); }));
    async function stop({force=false}={}) {
      if (!exited) child.kill(force?'SIGKILL':'SIGTERM');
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
        const match = log.match(meterStore ? /\[bitapi\] Meter store listening on (127\.0\.0\.1:\d+)/ :
          /listening on (127\.0\.0\.1:\d+)/);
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
    return { root, log, api, stop, stderr: () => errors };
  }
  return { start, listen, dir };
}

module.exports = { fixture };

test('empty replies never settle as delivered, including finish-only SSE and native Responses', async t => {
  const {start,listen,dir}=fixture(t);
  let message, output;
  const port=await listen(http.createServer(async (req,res)=>{
    let raw='';
    for await (const chunk of req) raw+=chunk;
    const b=JSON.parse(raw);
    const event=data=>'data: '+JSON.stringify(data)+'\n\n';
    if (req.url==='/v1/responses') {
      res.writeHead(200,{'content-type':'text/event-stream'});
      return res.end(event({type:'response.completed',response:{id:'resp_fixture',status:'completed',output,
        usage:{input_tokens:4,output_tokens:2}}}));
    }
    const usage={prompt_tokens:4,completion_tokens:2};
    if (b.stream) {
      res.writeHead(200,{'content-type':'text/event-stream'});
      if (b.messages[0].content.startsWith('cancel-before-finish')) {
        res.write(event({choices:[{delta:message}],usage}));
        return;
      }
      return res.end(event({choices:[{delta:{role:'assistant'}}]})+
        event({choices:[{delta:message,finish_reason:'stop'}],usage})+'data: [DONE]\n\n');
    }
    res.writeHead(200,{'content-type':'application/json'});
    res.end(JSON.stringify({choices:[message?{message,finish_reason:'stop'}:{}],usage}));
  }));
  const login={email:'delivery@example.org',password:'local-fixture-token'};
  const {api,root}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const group=await api('/api/admin/groups',{name:'paid',key_access:'public',billing_policy:'balance',rate_multiplier:1},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:20,notes:'fixture'},token);
  for (const [model,chat_path] of [['chat','/chat/completions'],['native','/responses']]) {
    await api('/api/admin/channels',{name:model+'-provider',models:[model],chat_path,timeout:2,
      base_url:'http://127.0.0.1:'+port+'/v1',api_key:'fixture-'+model,account:{group_ids:[group.id]}},token);
    await api('/api/admin/pricing',{model_pattern:model,billing_mode:'per_request',per_request_price:1},token);
  }
  const {key}=await api('/api/keys',{route_group_id:group.id,name:'client',quota:20},token);
  const send=async (id,model,stream,valid,native=false)=>{
    const body=native?{model,input:id,stream}:{model,messages:[{role:'user',content:id}],stream};
    const answer=await api(native?'/v1/responses':'/v1/chat/completions',body,key,
      valid||stream?200:502,'POST',{'X-Request-ID':id});
    if (stream && !valid) {
      assert.match(answer,/"error"/);
      assert.doesNotMatch(answer,/\[DONE\]|response\.completed|"finish_reason":"stop"/);
    }
    const {logs}=await api('/api/admin/usage?request_id='+id,null,token);
    assert.deepEqual(logs.map(r=>[r.pricing_snapshot.end_reason,r.actual_cost]),[valid?['done',1]:['error',0]]);
    return answer;
  };
  await send('no-message','chat',false,false);
  message={role:'assistant'};
  await send('role-stop','chat',false,false);
  message={};
  await send('empty-sse','chat',true,false);
  message={content:[{type:'text',text:' '}],audio:{},function_call:{}};
  await send('empty-fields','chat',false,false);
  output=[];
  for (const stream of [false,true]) {
    await send('empty-native-'+stream,'native',stream,false,true);
    await send('empty-translated-'+stream,'native',stream,false);
  }
  output=[{type:'message',role:'assistant',content:[]},{type:'reasoning',summary:[]},
    {type:'web_search_call',status:'failed'}];
  await send('native-no-result','native',false,false,true);
  assert.equal((await api('/api/billing',null,token)).balance,20);
  const validMessages=[
    {refusal:'declined'}, {reasoning_content:'reason'}, {audio:{data:'YQ=='}},
    {tool_calls:[{id:'call',type:'function',function:{name:'lookup',arguments:'{}'}}]},
    {function_call:{name:'lookup',arguments:'{}'}},
  ];
  for (const [i,value] of validMessages.entries()) {
    message=value;
    const answer=await send('valid-'+i,'chat',false,true);
    assert.deepEqual(answer.choices[0].message,value);
  }
  message={refusal:'declined'};
  assert.match(await send('valid-sse','chat',true,true),/\[DONE\]/);
  output=[{type:'web_search_call',status:'completed'}];
  assert.deepEqual((await send('native-tool','native',false,true,true)).output,output);
  output=[{type:'reasoning',summary:[],encrypted_content:'fixture'}];
  assert.match(await send('native-reasoning','native',true,true,true),/response\.completed/);
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'),{readOnly:true});
  try {
    assert.equal(db.prepare("SELECT used_quota FROM api_keys WHERE name='client'").get().used_quota,8);
    assert.deepEqual(db.prepare("SELECT amount FROM credit_ledger WHERE reason='usage'").all().map(r=>r.amount),Array(8).fill(-1));
  } finally {db.close();}
  assert.equal((await api('/api/billing',null,token)).balance,12);
  // The upstream can send usage before the first real token. Only a forwarded
  // answer may use the partial-delivery exception when the caller disconnects.
  for (const delivered of [false,true]) {
    const id='cancel-before-finish-'+delivered;
    message=delivered?{content:'partial'}:{role:'assistant'};
    const started=performance.now();
    const res=await fetch(root+'/v1/chat/completions',{
      method:'POST',signal:AbortSignal.timeout(5000),
      headers:{Authorization:'Bearer '+key,'Content-Type':'application/json','X-Request-ID':id},
      body:JSON.stringify({model:'chat',stream:true,messages:[{role:'user',content:id}]}),
    });
    assert.equal(res.status,200);
    const reader=res.body.getReader();
    assert.equal((await reader.read()).done,false);
    await reader.cancel();
    let rows=[];
    for (let i=0;i<100 && !rows.length;i++) {
      await new Promise(r=>setTimeout(r,50));
      rows=(await api('/api/admin/usage?request_id='+id,null,token)).logs;
    }
    assert.deepEqual(rows.map(r=>[r.pricing_snapshot.end_reason,r.actual_cost]),[['client_gone',delivered?1:0]]);
    // The mock never sends EOF. A delivered response waits for the 2s provider
    // timeout before settling the last measured usage, even after cancellation.
    if (delivered) {
      assert.ok(performance.now()-started>=1800);
      assert.deepEqual([rows[0].token_source,rows[0].output_tokens],['upstream',2]);
    }
  }
  assert.equal((await api('/api/billing',null,token)).balance,11);
});

test('Chat meters missing dimensions independently and settles late usage once after cancellation',async t=>{
  const {start,listen,dir}=fixture(t);
  const input={prompt_tokens:1000,prompt_tokens_details:{cached_tokens:300}};
  let usage,finish,tail;
  const port=await listen(http.createServer((req,res)=>{
    req.resume();
    if(!finish){
      res.writeHead(200,{'content-type':'application/json'});
      return res.end(JSON.stringify({choices:[{index:0,message:{role:'assistant',content:'ok'},finish_reason:'stop'}],usage}));
    }
    const event=v=>'data: '+JSON.stringify(v)+'\n\n';
    res.writeHead(200,{'content-type':'text/event-stream'});
    res.write(event({choices:[{index:0,delta:{content:'ok'}}],usage:input}));
    const last=tail;
    finish.promise.then(({large})=>{
      // Each frame is legal. Only the cumulative size before usage exceeds 4 MiB.
      const content=large?'x'.repeat(128*1024):'never forwarded';
      const hidden=event({choices:[{index:0,delta:{content}}]}).repeat(large?33:1);
      res.end(hidden+event(last)+'data: [DONE]\n\n');
    });
  }));
  const login={email:'chat-meter@example.org',password:'local-fixture-password'};
  const {api,root}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const group=await api('/api/admin/groups',{name:'paid',key_access:'public',billing_policy:'balance',rate_multiplier:1},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:10,notes:'fixture'},token);
  await api('/api/admin/channels',{name:'chat-meter',models:['tokens'],base_url:'http://127.0.0.1:'+port+'/v1',
    api_key:'fixture',account:{group_ids:[group.id]}},token);
  await api('/api/admin/pricing',{model_pattern:'tokens',billing_mode:'token',
    input_price:3,output_price:10,cache_read_price:1},token);
  const {key}=await api('/api/keys',{route_group_id:group.id,name:'chat-client',quota:10},token);
  const logs=async id=>(await api('/api/admin/usage?request_id='+id,null,token)).logs;
  const body={model:'tokens',messages:[{role:'user',content:'hello'}],max_tokens:12};
  for(const [id,counters] of [['input-only',input],['output-only',{completion_tokens:7}],['total-only',{total_tokens:10000}]]){
    usage=counters;
    const result=await api('/v1/messages',body,key,200,'POST',{'X-Request-ID':id});
    const [log]=await logs(id);
    assert.equal(log.token_source,'estimate');
    assert.equal(log.output_tokens,id==='output-only'?7:1);
    assert.ok(log.input_tokens>0 && log.input_tokens<1000);
    if(id==='input-only')assert.deepEqual([log.input_tokens,log.pricing_snapshot.cache_read_tokens],[700,300]);
    assert.deepEqual([result.usage.input_tokens,result.usage.output_tokens],[log.input_tokens,log.output_tokens]);
  }
  for(const [id,visible,total,billed] of [
    ['separate',9,1103,103],['included',103,1103,103],['partial-gap',9,1012,12],
    ['no-total',9,undefined,9],['stale-total',9,900,9],['other-usage',9,1500,103],
  ]){
    usage={...input,completion_tokens:visible,total_tokens:total,completion_tokens_details:{reasoning_tokens:94}};
    const reply=await api('/v1/responses',{model:'tokens',input:'hi',max_output_tokens:12},key,200,'POST',
      {'X-Request-ID':id});
    const [log]=await logs(id);
    assert.deepEqual([log.token_source,log.input_tokens,log.output_tokens,log.pricing_snapshot.cache_read_tokens],
      ['upstream',700,billed,300]);
    assert.equal(log.pricing_snapshot.separate_reasoning_tokens,billed>visible?billed-visible:undefined);
    assert.deepEqual([reply.usage.output_tokens,reply.usage.total_tokens],[billed,1000+billed]);
    assert.ok(Math.abs(log.actual_cost-(2400+billed*10)/1e6)<1e-10);
  }
  for(const [id,last,count,source,reason] of [
    ['chat-late',{choices:[],usage:{completion_tokens:7}},7,'upstream','client_gone'],
    ['chat-estimate',{choices:[]},1,'estimate','client_gone'],
    ['chat-failed',{error:{code:'failed'},usage:{completion_tokens:9}},9,'upstream','error'],
  ]){
    tail=last;
    finish=Promise.withResolvers();
    const res=await fetch(root+'/v1/chat/completions',{method:'POST',signal:AbortSignal.timeout(5000),
      headers:{Authorization:'Bearer '+key,'Content-Type':'application/json','X-Request-ID':id},
      body:JSON.stringify({...body,stream:true})});
    assert.equal(res.status,200);
    const reader=res.body.getReader();
    assert.match(Buffer.from((await reader.read()).value).toString(),/"content":"ok"/);
    await reader.cancel();
    await new Promise(r=>setTimeout(r,60));
    finish.resolve({large:id==='chat-late'});
    let rows=[];
    for(let i=0;i<200 && !rows.length;i++){
      await new Promise(r=>setTimeout(r,25));
      rows=await logs(id);
    }
    assert.deepEqual(rows.map(r=>[r.token_source,r.input_tokens,r.output_tokens,r.pricing_snapshot.end_reason]),
      [[source,700,count,reason]]);
    assert.ok(Math.abs(rows[0].actual_cost-(reason==='error'?0:(2400+count*10)/1e6))<1e-10);
  }
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'),{readOnly:true});
  try{
    const totals=db.prepare("SELECT count(*) n,sum(paid) paid FROM wallet_holds WHERE state='settled'").get();
    const charges=db.prepare("SELECT count(*) n,sum(-amount) paid FROM credit_ledger WHERE reason='usage'").get();
    assert.equal(totals.n,12);
    assert.equal(charges.n,11);
    assert.ok(Math.abs(charges.paid-totals.paid)<1e-10);
    assert.ok(Math.abs(db.prepare("SELECT used_quota FROM api_keys WHERE name='chat-client'").get().used_quota-totals.paid)<1e-10);
  }finally{db.close();}
});

test('admin catalog opens the exact subscribed version and checks the original listing and checkout revisions',async t=>{
  const {start,dir}=fixture(t);
  const login={email:'versions@example.org',password:'fixture-only-password'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
  try {
    db.exec(`INSERT INTO sales_versions VALUES
      (9007199254740992,'service','alpha','Alpha','{}',1,1),
      (9007199254740993,'service','beta','Beta','{}',1,1),
      (9007199254740995,'product','demo','Demo','{"service_id":9007199254740993}',1,1);
      INSERT INTO sales_listings SELECT kind,code,id,9007199254740993,1,0 FROM sales_versions;
      INSERT INTO checkout_rules(id,spec,actor,created_at) VALUES(9007199254740993,'{}',1,1);`);
  } finally {db.close();}
  const catalog=()=>api('/api/admin/catalog',null,token);
  const {versions,rules}=await catalog();
  const product=versions.find(v=>v.kind==='product');
  const beta=versions.find(v=>v.code==='beta');
  assert.equal(beta.id_str,'9007199254740993');
  assert.equal(product.spec.service_id_str,beta.id_str);
  assert.equal(beta.revision_str,rules.revision_str);
  const listing='/api/admin/catalog/listings/'+beta.id_str;
  const change={revision:beta.revision_str,position:2,enabled:true};
  await api(listing,{...change,revision:beta.revision},token,409,'PUT');
  await api(listing,change,token,200,'PUT');
  const payment={revision:rules.revision_str,ttl:600,title:'Test',pending_limit:0,cancel_limit:0,
    subscription_channels:[],recharge_channels:[]};
  await api('/api/admin/checkout/rules',{...payment,revision:rules.revision},token,409,'PUT');
  await api('/api/admin/checkout/rules',payment,token,200,'PUT');
  const after=await catalog();
  assert.equal(after.versions.find(v=>v.code==='alpha').position,0);
  assert.equal(after.versions.find(v=>v.code==='beta').position,2);
  assert.equal(after.rules.revision_str,'9007199254740994');
});

test('native Responses retain measured usage across cumulative events, errors and disconnects', async t => {
  const {start,listen}=fixture(t);
  const input={input_tokens:1000,input_tokens_details:{cached_tokens:300}};
  const output=[{type:'message',content:[{type:'output_text',text:'ok'}]}];
  const calls=[];
  let mode,finish;
  const port=await listen(http.createServer(async(req,res)=>{
    req.resume();
    res.writeHead(200,{'content-type':'text/event-stream'});
    const emit=value=>res.write('data: '+JSON.stringify(value)+'\n\n');
    const id=mode;
    calls.push(id);
    if(id.startsWith('reasoning-')){
      emit({type:'response.output_text.delta',delta:'ok',usage:{...input,output_tokens:9,
        output_tokens_details:{reasoning_tokens:110}}});
      emit({type:'response.completed',response:{status:'completed',output,usage:{total_tokens:1119}}});
      return res.end();
    }
    if(id.startsWith('mixed-tools-')){
      const tool={type:'custom_tool_call',id:'tool',name:'tool',input:' longer'.repeat(80)};
      emit({type:'response.custom_tool_call_input.delta',output_index:0,item_id:tool.id,delta:tool.input});
      emit({type:'response.output_text.delta',output_index:1,delta:'ok'});
      emit({type:'response.completed',response:{status:'completed',output:[tool,...output],usage:input}});
      return res.end();
    }
    if(id==='late-tool' || id==='late-zero' || id==='late-alias-zero' || id==='late-error'){
      const item={type:'function_call',id:'fc_1',call_id:'call_1',name:'lookup',arguments:'{}',status:'completed'};
      emit({type:'response.output_item.done',output_index:0,item,usage:{...input,output_tokens:5}});
      await finish.promise;
      if(id==='late-error'){
        emit({type:'error',code:'server_error'});
        emit({type:'response.failed',response:{status:'failed',usage:{...input,output_tokens:7}}});
        return res.end();
      }
      emit({type:'response.completed',response:{id:'resp_'+id,status:'completed',output:[item],
        usage:id==='late-alias-zero'?{prompt_tokens:1000,completion_tokens:0}:{...input,output_tokens:id==='late-zero'?0:7}}});
      return res.end();
    }
    if(id.startsWith('bare-error-')){
      emit({type:'error',code:'server_error',message:'fixture failure'});
      await new Promise(r=>setTimeout(r,40));
      emit({type:'response.failed',response:{status:'failed',usage:{...input,output_tokens:7}}});
      return res.end();
    }
    if (mode.startsWith('disconnect-')) {
      const usage={...input,output_tokens:5};
      if (mode==='disconnect-before') emit({type:'response.in_progress',response:{usage}});
      else emit({type:'response.output_text.done',text:'ok',usage});
      return;
    }
    emit({type:'response.in_progress',response:{usage:input}});
    for (const [delta,count] of [['o',2],['k',5]]) {
      emit({type:'response.output_text.delta',delta,usage:mode==='input-only'?undefined:{output_tokens:count}});
    }
    if (mode==='failed' || mode==='cancelled') {
      emit({type:'response.'+mode,response:{status:mode,usage:{output_tokens:7}}});
    } else {
      const usage=mode==='zero'?{input_tokens:1000,output_tokens:0,input_tokens_details:{cached_tokens:0}}:undefined;
      emit({type:mode==='done'?'response.done':'response.completed',usage:mode==='envelope'?{output_tokens:7}:undefined,
        response:{status:'completed',id:'resp_'+mode,output,usage}});
    }
    res.end();
  }));
  const login={email:'responses-usage@example.org',password:'local-fixture-token'};
  const {api,root}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const group=await api('/api/admin/groups',{name:'paid',key_access:'public',billing_policy:'balance',rate_multiplier:1},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:10,notes:'fixture'},token);
  await api('/api/admin/channels',{name:'responses-provider',models:['tokens','once'],chat_path:'/responses',timeout:3,
    base_url:'http://127.0.0.1:'+port+'/v1',api_key:'fixture',account:{group_ids:[group.id]}},token);
  await api('/api/admin/pricing',{model_pattern:'tokens',billing_mode:'token',
    input_price:3,output_price:10,cache_read_price:1},token);
  await api('/api/admin/pricing',{model_pattern:'once',billing_mode:'per_request',per_request_price:1},token);
  const {key}=await api('/api/keys',{route_group_id:group.id,name:'responses-client',quota:10},token);
  const logs=async id=>(await api('/api/admin/usage?request_id='+id,null,token)).logs;
  const send=async (id,stream,native)=>{
    mode=id;
    const body=native?{input:'hello'}:{messages:[{role:'user',content:'hello'}]};
    const reply=await api(native?'/v1/responses':'/v1/chat/completions',{...body,model:'tokens',stream},
      key,200,'POST',{'X-Request-ID':id});
    const rows=await logs(id);
    assert.equal(rows.length,1);
    return {reply,log:rows[0]};
  };
  for (const stream of [false,true]) for (const native of [false,true]) {
    const {reply,log}=await send('usage-'+stream+'-'+native,stream,native);
    assert.deepEqual([log.token_source,log.input_tokens,log.output_tokens,log.pricing_snapshot.cache_read_tokens],
      ['upstream',700,5,300]);
    assert.ok(Math.abs(log.actual_cost-0.00245)<1e-10);
    if (stream) assert.match(reply,native?/"output_tokens":5/:/"completion_tokens":5/);
    else assert.equal(reply.usage[native?'output_tokens':'completion_tokens'],5);
  }
  const {log:zero}=await send('zero',true,false);
  assert.deepEqual([zero.input_tokens,zero.output_tokens,zero.pricing_snapshot.cache_read_tokens],[1000,0,0]);
  assert.equal((await send('envelope',false,true)).reply.usage.output_tokens,7);
  assert.equal((await send('done',false,true)).reply.usage.output_tokens,5);
  const {log:estimated}=await send('input-only',true,true);
  assert.equal(estimated.token_source,'estimate');
  assert.ok(estimated.output_tokens>0);
  assert.deepEqual([estimated.input_tokens,estimated.pricing_snapshot.cache_read_tokens],[700,300]);
  const mixed=(await send('mixed-tools-stream',true,true)).log;
  const collectedTools=(await send('mixed-tools-collected',false,true)).log;
  assert.equal(mixed.token_source,'estimate');
  assert.ok(mixed.output_tokens>=80 && mixed.output_tokens<90);
  assert.equal(mixed.output_tokens,collectedTools.output_tokens);
  for(const stream of [true,false]){
    const {log}=await send('reasoning-'+stream,stream,true);
    assert.deepEqual([log.token_source,log.input_tokens,log.output_tokens,log.pricing_snapshot.separate_reasoning_tokens],
      ['upstream',700,119,110]);
    assert.ok(Math.abs(log.actual_cost-0.00359)<1e-10);
  }
  for (const id of ['failed','cancelled']) {
    const {reply,log}=await send(id,true,id==='failed');
    assert.match(reply,/"error"/);
    assert.deepEqual([log.pricing_snapshot.end_reason,log.token_source,log.input_tokens,log.output_tokens,log.actual_cost],
      ['error','upstream',700,7,0]);
    const collected='collected-'+id;
    await api('/v1/responses',{model:'tokens',input:'hello'},key,502,'POST',{'X-Request-ID':collected});
    const [row]=await logs(collected);
    assert.deepEqual([row.pricing_snapshot.end_reason,row.token_source,row.input_tokens,row.output_tokens,row.actual_cost],
      ['error','upstream',700,7,0]);
  }
  for (const id of ['disconnect-before','disconnect-after']) {
    mode=id;
    const res=await fetch(root+'/v1/responses',{method:'POST',signal:AbortSignal.timeout(5000),
      headers:{Authorization:'Bearer '+key,'Content-Type':'application/json','X-Request-ID':id},
      body:JSON.stringify({model:'once',input:'hello',stream:true})});
    assert.equal(res.status,200);
    const reader=res.body.getReader();
    assert.equal((await reader.read()).done,false);
    await reader.cancel();
    let rows=[];
    for (let i=0;i<120 && !rows.length;i++) {
      await new Promise(r=>setTimeout(r,50));
      rows=await logs(id);
    }
    assert.deepEqual(rows.map(r=>[r.pricing_snapshot.end_reason,r.token_source,r.output_tokens,r.actual_cost]),
      [['client_gone','upstream',5,id==='disconnect-after'?1:0]]);
  }
  const balance=async()=>(await api('/api/billing',null,token)).balance;
  const quota=async()=>(await api('/api/keys',null,token)).keys[0].used_quota;
  const before=await balance(),used=await quota();
  for(const id of ['late-tool','late-zero','late-alias-zero','late-error']){
    mode=id;
    finish=Promise.withResolvers();
    const body={model:'tokens',input:'hello',stream:true},headers={'X-Request-ID':id};
    try {
      const res=await fetch(root+'/v1/responses',{method:'POST',signal:AbortSignal.timeout(5000),
        headers:{Authorization:'Bearer '+key,'Content-Type':'application/json',...headers},
        body:JSON.stringify(body)});
      assert.equal(res.status,200);
      const reader=res.body.getReader();
      let event='';
      while(!event.includes('\n\n')){
        const {value,done}=await reader.read();
        assert.equal(done,false);
        event+=Buffer.from(value).toString();
      }
      assert.match(event,/response\.output_item\.done/);
      assert.match(event,/"name":"lookup"/);
      await reader.cancel();
      // A late count, correction or failure must supersede the 5-token observation.
      const delay=id==='late-alias-zero'?40:1250;
      await new Promise(r=>setTimeout(r,delay));
      assert.deepEqual(await logs(id),[]);
      await api('/v1/responses',body,key,409,'POST',headers);
    } finally {finish.resolve();}
    let rows=[];
    for(let i=0;i<80 && !rows.length;i++){
      await new Promise(r=>setTimeout(r,25));
      rows=await logs(id);
    }
    const corrected=id.endsWith('zero');
    assert.deepEqual(rows.map(r=>[r.pricing_snapshot.end_reason,r.token_source,r.input_tokens,r.output_tokens,
      r.pricing_snapshot.cache_read_tokens]),[[id==='late-error'?'error':'client_gone','upstream',700,corrected?0:7,300]]);
    assert.ok(Math.abs(rows[0].actual_cost-(id==='late-tool'?0.00247:0))<1e-10);
    await api('/v1/responses',body,key,409,'POST',headers);
    assert.equal((await logs(id)).length,1);
    assert.equal(calls.filter(v=>v===id).length,1);
  }
  for(const stream of [true,false]){
    const id='bare-error-'+stream;
    mode=id;
    const reply=await api('/v1/responses',{model:'tokens',input:'hello',stream},key,stream?200:502,
      'POST',{'X-Request-ID':id});
    if(stream) assert.match(reply,/"error"/);
    assert.deepEqual((await logs(id)).map(r=>[r.pricing_snapshot.end_reason,r.token_source,r.input_tokens,
      r.output_tokens,r.pricing_snapshot.cache_read_tokens,r.actual_cost]),[['error','upstream',700,7,300,0]]);
    assert.equal(calls.filter(v=>v===id).length,1);
  }
  assert.ok(Math.abs(before-(await balance())-0.00247)<1e-10);
  assert.ok(Math.abs((await quota())-used-0.00247)<1e-10);
});

test('in-band provider errors override partial Chat, translation, stream-required retry and Responses completion', async t => {
  const {start,listen}=fixture(t), calls=[];
  const detail={code:'rate_limit_exceeded',message:'private-provider-detail'};
  let failure, forceStream;
  const port=await listen(http.createServer(async (req,res)=>{
    let raw='';
    for await (const chunk of req) raw+=chunk;
    const b=JSON.parse(raw);
    calls.push(b.stream===true);
    const event=data=>'data: '+JSON.stringify(data)+'\n\n';
    if (req.url==='/v1/responses') {
      res.writeHead(200,{'content-type':'text/event-stream'});
      return res.end(event({type:'response.output_text.delta',delta:'partial'})+event(failure)+
        event({type:'response.completed',response:{id:'resp_invalid',status:'completed',
          output:[{type:'message',content:[{type:'output_text',text:'partial'}]}]}}));
    }
    if (forceStream && !b.stream) {
      res.writeHead(400,{'content-type':'application/json'});
      return res.end(JSON.stringify({error:{code:'stream_required'}}));
    }
    if (!b.stream) {
      res.writeHead(200,{'content-type':'application/json'});
      return res.end(JSON.stringify({choices:[{message:{content:'partial'},finish_reason:'stop',...failure}]}));
    }
    res.writeHead(200,{'content-type':'text/event-stream'});
    const partial={id:'chat_fixture',choices:[{index:0,delta:{content:'partial'}}]};
    if (forceStream) {
      partial.usage={prompt_tokens:100,completion_tokens:2,prompt_tokens_details:{cached_tokens:30},
        extra:'private-provider-detail'};
      if (failure==='eof') return res.end(event(partial));
    }
    const stop={choices:[{index:0,delta:{},finish_reason:'stop'}]};
    const failed=typeof failure==='string'?failure:event(failure);
    res.end(event(partial)+failed+event(stop)+'data: [DONE]\n\n');
  }));
  const login={email:'inband@example.org',password:'local-fixture-token'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const group=await api('/api/admin/groups',{name:'paid',key_access:'public',billing_policy:'balance',rate_multiplier:1},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:10,notes:'fixture'},token);
  for (const [model,chat_path] of [['chat','/chat/completions'],['native','/responses']]) {
    await api('/api/admin/channels',{name:model+'-provider',models:[model],chat_path,
      base_url:'http://127.0.0.1:'+port+'/v1',api_key:'fixture-'+model,account:{group_ids:[group.id]}},token);
    await api('/api/admin/pricing',{model_pattern:model,billing_mode:'per_request',per_request_price:1},token);
  }
  const {key}=await api('/api/keys',{route_group_id:group.id,name:'inband',quota:10},token);
  const send=async (id,endpoint,stream,error,model='chat',retryOutput=null)=>{
    const retry=retryOutput!==null;
    failure=error;
    forceStream=retry;
    calls.length=0;
    const input=endpoint==='responses'?{input:id}:{messages:[{role:'user',content:id}],max_tokens:32};
    const reply=await api('/v1/'+endpoint,{model,...input,stream},key,stream?200:502,'POST',{'X-Request-ID':id});
    assert.deepEqual(calls,retry?[false,true]:[model==='native'||stream]);
    assert.doesNotMatch(JSON.stringify(reply),/private-provider-detail/);
    if (stream) {
      assert.match(reply,/partial/);
      assert.match(reply,/"error"/);
      assert.doesNotMatch(reply,/\[DONE\]|response\.completed|message_stop|"finish_reason":"stop"/);
    }
    const {logs}=await api('/api/admin/usage?request_id='+id,null,token);
    assert.deepEqual(logs.map(r=>[r.pricing_snapshot.end_reason,r.actual_cost]),[['error',0]]);
    assert.doesNotMatch(JSON.stringify(logs),/private-provider-detail/);
    if (retry) {
      const [log]=logs;
      assert.deepEqual([log.token_source,log.input_tokens,log.output_tokens,log.pricing_snapshot.cache_read_tokens],
        ['upstream',70,retryOutput,30]);
    }
    return logs[0].pricing_snapshot.failure_reason;
  };
  const chat='chat/completions', bare={type:'error',...detail};
  assert.equal(await send('choice-error',chat,false,{error:detail}),'上游请求频率超限');
  await send('message-error',chat,false,{message:{content:'partial',error:detail}});
  await send('choice-cancel',chat,false,{finish_reason:'cancelled'});
  assert.equal(await send('bare-error',chat,true,bare),'上游请求频率超限');
  await send('bare-messages','messages',true,bare);
  await send('delta-error','responses',true,{choices:[{delta:{error:detail}}]});
  await send('event-only',chat,true,'event: error\ndata: '+JSON.stringify(detail)+'\n\n');
  await send('retry-error',chat,false,{...bare,usage:{completion_tokens:7}},'chat',7);
  await send('retry-choice',chat,false,{choices:[{index:0,delta:{},error:detail}]},'chat',2);
  assert.equal(await send('retry-array',chat,false,[],'chat',2),'上游事件不是有效的 JSON 对象');
  await send('retry-eof',chat,false,'eof','chat',2);
  const cancelled={type:'response.canceled',message:detail.message};
  await send('cancel-native','responses',true,cancelled,'native');
  await send('cancel-translated',chat,true,cancelled,'native');
  await send('cancel-collected','responses',false,cancelled,'native');
  await send('failed-native','responses',true,{type:'response.failed',response:{error:detail}},'native');
  await send('limited-collected','responses',false,{type:'response.failed',response:{error:detail}},'native');
  const faults=async ()=>(await api('/api/admin/channels',null,token)).channels.find(c=>c.name==='native-provider').circuit.failures;
  assert.equal(await faults(),0);
  for (const stream of [true,false]) {
    await send('fault-'+stream,'responses',stream,{type:'response.failed',response:{error:{code:'server_error'}}},'native');
    assert.equal(await faults(),stream?1:2);
  }
  assert.equal((await api('/api/billing',null,token)).balance,10);
  assert.equal((await api('/api/keys',null,token)).keys[0].used_quota,0);
  failure={error:detail};
  for (const stream of [false,true]) {
    if (stream) failure={choices:[{delta:{},error:detail}]};
    const report=await api('/api/admin/channels/chat-provider/test',{model:'chat',stream},token);
    assert.equal(report.ok,false);
    assert.doesNotMatch(JSON.stringify(report),/private-provider-detail/);
  }
});

test('503 failover counts each rejected attempt once and backs off a failed half-open probe', async t => {
  const {start,listen,dir}=fixture(t), seen=[];
  const port=await listen(http.createServer((req,res)=>{
    const account=req.headers.authorization.split(' ').at(-1);
    seen.push(account);
    const fail=account==='primary';
    res.writeHead(fail?503:200,{'content-type':'application/json'});
    res.end(JSON.stringify(fail?{error:{message:'unavailable'}}:{choices:[{message:{content:'ok'}}]}));
  }));
  const login={email:'circuit@example.org',password:'local-fixture-token'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const channels='/api/admin/channels', model='retry-model';
  for (const [name,priority] of [['primary',2],['backup',1]]) {
    await api(channels,{name,models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
      api_key:name,account:{group_ids:[1]}},token);
    await api(channels+'/'+name+'/routing',{priority,weight:1},token,200,'PATCH');
  }
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'per_request',per_request_price:1},token);
  const {key}=await api('/api/keys',{route_group_id:1,name:'retry'},token);
  const send=async (id,status=200)=>{
    await api('/v1/chat/completions',{model,messages:[{role:'user',content:id}]},key,
      status,'POST',{'X-Request-ID':id});
    const {logs}=await api('/api/admin/usage?request_id='+id,null,token);
    assert.deepEqual(logs.map(r=>[r.channel,r.actual_cost]),[status===200?['backup',1]:['primary',0]]);
    const snap=logs[0].pricing_snapshot;
    assert.equal(snap.upstream_http_status,status===200?undefined:503);
    if(status!==200) {
      assert.equal(snap.http_status,502);
      for (const view of ['usage','admin/usage']) {
        const csv=await api('/api/'+view+'/export.csv?request_id='+id,null,token);
        const [fields,line]=csv.trimEnd().split('\r\n').map(s=>s.split(','));
        assert.equal(line[fields.indexOf('upstream_http_status')],'503');
      }
    }
  };
  const circuit=async ()=>(await api(channels,null,token)).channels.find(row=>row.name==='primary').circuit;
  for (let i=0;i<6;i++) await send('fallback-'+i);
  assert.deepEqual(seen,[...Array(5).fill(['primary','backup']).flat(),'backup']);
  let state=await circuit();
  assert.deepEqual([state.state,state.failures,state.cooldown],['open',5,60]);
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
  try {
    db.exec("UPDATE settings SET value=json_set(value,'$.primary.open_until',0) WHERE key='channel_circuits'");
  } finally {db.close();}
  await send('probe');
  assert.deepEqual(seen.slice(-2),['primary','backup']);
  state=await circuit();
  assert.deepEqual([state.state,state.failures,state.cooldown,state.probe_claimed_at],['open',6,120,0]);
  await api(channels+'/primary/circuit/reset',{},token);
  await api(channels+'/backup/switch',{disabled:true},token,200,'PATCH');
  await send('no-backup',502);
  assert.equal((await circuit()).failures,1);
});

test('disconnect before upstream rejection settles the original attempt without replay', async t => {
  const {start,listen,dir}=fixture(t), seen=[];
  let started,release;
  const port=await listen(http.createServer(async (req,res)=>{
    let raw='';
    for await (const chunk of req) raw+=chunk;
    const body=JSON.parse(raw), id=body.messages[0].content;
    const account=req.headers.authorization.split(' ').at(-1);
    seen.push([id,account,!!body.stream]);
    if (account==='backup' || body.stream) {
      res.writeHead(200,{'content-type':'application/json'});
      return res.end(JSON.stringify({choices:[{message:{content:'unexpected replay'}}]}));
    }
    const status=Number(id.split('-').at(-1));
    res.writeHead(status,{'content-type':'application/json'});
    // Also disconnect after the gateway has started reading a 422 body.
    if (status===422) res.flushHeaders();
    started.resolve();
    await release.promise;
    res.end(JSON.stringify({error:{code:'stream_required',resets_in_seconds:600}}));
  }));
  const login={email:'disconnect-retry@example.org',password:'local-fixture-token'};
  const {api,root}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const channels='/api/admin/channels',model='disconnect-retry';
  for(const [name,priority] of [['primary',2],['backup',1]]) {
    await api(channels,{name,models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
      api_key:name,account:{group_ids:[1]}},token);
    await api(channels+'/'+name+'/routing',{priority,weight:1},token,200,'PATCH');
  }
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'per_request',per_request_price:1},token);
  const {key}=await api('/api/keys',{route_group_id:1,name:'disconnect',quota:10},token);
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'),{readOnly:true});
  const pause=ms=>new Promise(r=>setTimeout(r,ms));
  try {
    for(const status of [400,422,503,429]) {
      const id='disconnect-retry-'+status, controller=new AbortController();
      started=Promise.withResolvers();
      release=Promise.withResolvers();
      const response=fetch(root+'/v1/chat/completions',{
        method:'POST',signal:AbortSignal.any([controller.signal,AbortSignal.timeout(5000)]),
        headers:{Authorization:'Bearer '+key,'Content-Type':'application/json','X-Request-ID':id},
        body:JSON.stringify({model,messages:[{role:'user',content:id}]}),
      });
      try {
        await Promise.race([started.promise,response.then(()=>assert.fail('primary not selected'))]);
        controller.abort();
        await assert.rejects(response,{name:'AbortError'});
        await pause(100);
      } finally {release.resolve();}
      const hold=db.prepare('SELECT state,paid FROM wallet_holds WHERE request_id=?');
      for(let i=0;i<100 && hold.get(id)?.state!=='settled';i++) await pause(30);
      assert.deepEqual(hold.all(id).map(r=>[r.state,r.paid]),[['settled',0]]);
      const {logs}=await api('/api/admin/usage?request_id='+id,null,token);
      assert.deepEqual(logs.map(r=>[r.channel,r.pricing_snapshot.upstream_http_status,r.actual_cost]),
        [['primary',status,0]]);
      assert.deepEqual(seen.splice(0),[[id,'primary',false]]);
    }
    assert.ok(db.prepare("SELECT upstream_until FROM accounts WHERE channel='primary'").get().upstream_until>Date.now()/1000+550);
    const {circuit}=(await api(channels,null,token)).channels.find(row=>row.name==='primary');
    assert.equal(circuit.failures,1);
    assert.equal((await api('/api/keys',null,token)).keys[0].used_quota,0);
  } finally {db.close();}
});

test('disconnect during a stalled 400 or 422 body frees the pinned account for its waiter', async t => {
  const {start,listen,dir}=fixture(t),seen=[],closed=[];
  let started;
  const port=await listen(http.createServer(async (req,res)=>{
    let raw='';
    for await(const chunk of req) raw+=chunk;
    const body=JSON.parse(raw),id=body.messages[0].content;
    seen.push([id,!!body.stream]);
    if(id.startsWith('reject-')) {
      res.once('close',()=>closed.push(id));
      res.writeHead(Number(id.slice(7)),{'content-type':'application/json','x-request-id':'vendor-'+id});
      res.write('{"error":');
      started.resolve();
      return; // Never finish the body. The gateway must close the connection.
    }
    res.writeHead(200,{'content-type':'application/json'});
    res.end(JSON.stringify({choices:[{message:{content:'ok'}}]}));
  }));
  const login={email:'stalled-rejection@example.org',password:'local-fixture-token'};
  const {api,root}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const model='stalled-rejection',chat='/v1/chat/completions';
  await api('/api/admin/channels',{name:'only',models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
    api_key:'fixture',account:{group_ids:[1]}},token);
  await api('/api/admin/pool/accounts/1',{concurrency:1,base_rpm:5},token,200,'PATCH');
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'per_request',per_request_price:1},token);
  const {key}=await api('/api/keys',{route_group_id:1,name:'waiter',quota:10},token);
  const body=id=>({model,messages:[{role:'user',content:id}]});
  const headers=id=>({'x-session-id':'pinned','x-request-id':id});
  const send=id=>api(chat,body(id),key,200,'POST',headers(id));
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'),{readOnly:true});
  try {
    await send('pin');
    assert.deepEqual(seen.splice(0),[['pin',false]]);
    for(const status of [400,422]) {
      const id='reject-'+status,waiter='waiting-'+status,controller=new AbortController();
      started=Promise.withResolvers();
      const response=fetch(root+chat,{method:'POST',signal:AbortSignal.any([controller.signal,AbortSignal.timeout(5000)]),
        headers:{Authorization:'Bearer '+key,'content-type':'application/json',...headers(id)},
        body:JSON.stringify(body(id))});
      await Promise.race([started.promise,response.then(()=>assert.fail('upstream did not stall'))]);
      const pending=send(waiter);
      await new Promise(resolve=>setTimeout(resolve,150));
      assert.equal(db.prepare('SELECT count(*) n FROM wallet_holds WHERE request_id=?').get(waiter).n,0);
      controller.abort();
      await assert.rejects(response,{name:'AbortError'});
      await pending;
      assert.deepEqual(seen.splice(0),[[id,false],[waiter,false]]);
      const {logs}=await api('/api/admin/usage?request_id='+id,null,token);
      assert.deepEqual(logs.map(r=>[r.pricing_snapshot.upstream_http_status,r.pricing_snapshot.upstream_request_id,r.actual_cost]),
        [[status,'vendor-'+id,0]]);
      assert.deepEqual(db.prepare('SELECT state,paid FROM wallet_holds WHERE request_id=?').all(id)
        .map(r=>[r.state,r.paid]),[['settled',0]]);
      assert.deepEqual(closed.splice(0),[id]);
    }
    assert.equal((await api('/api/keys',null,token)).keys[0].used_quota,3);
  } finally {db.close();}
});

test('stream-required retry rechecks the original account without spending a second RPM slot', async t => {
  const {start,listen,dir}=fixture(t), seen=[];
  let started,release;
  const port=await listen(http.createServer(async (req,res)=>{
    let raw='';
    for await(const chunk of req) raw+=chunk;
    const body=JSON.parse(raw), id=body.messages[0].content;
    const account=req.headers.authorization.split(' ').at(-1);
    seen.push([id,account,!!body.stream]);
    if(body.stream) {
      res.writeHead(200,{'content-type':'text/event-stream'});
      return res.end('data: {"id":"chat-retry","choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n');
    }
    if(account==='backup') {
      res.writeHead(200,{'content-type':'application/json'});
      return res.end(JSON.stringify({choices:[{message:{content:'backup'}}]}));
    }
    if(id==='cool') {
      res.writeHead(429,{'content-type':'application/json','retry-after':'600'});
      return res.end('{}');
    }
    res.writeHead(id==='wait'?422:400,{'content-type':'application/json'});
    if(id!=='ready') {
      res.flushHeaders();
      started.resolve();
      await release.promise;
    }
    res.end(JSON.stringify({error:{code:'stream_required'}}));
  }));
  const login={email:'recheck-stream@example.org',password:'local-fixture-token'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const channels='/api/admin/channels',model='check-stream';
  for(const [name,priority] of [['primary',2],['backup',1]]) {
    await api(channels,{name,models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
      api_key:name,account:{group_ids:[1]}},token);
    await api(channels+'/'+name+'/routing',{priority,weight:1},token,200,'PATCH');
  }
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'per_request',per_request_price:1},token);
  const {key}=await api('/api/keys',{route_group_id:1,name:'retry',quota:10},token);
  const edit=body=>api('/api/admin/pool/accounts/1',body,token,200,'PATCH');
  const send=(id,status)=>api('/v1/chat/completions',{model,messages:[{role:'user',content:id}]},
    key,status,'POST',{'X-Request-ID':'retry-'+id});
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
  try {
    // Five admissions, including a probe and a concurrent rejection.
    await edit({base_rpm:5,concurrency:2});
    db.prepare("INSERT INTO settings(key,value) VALUES('channel_circuits',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value")
      .run(JSON.stringify({primary:{state:'open',failures:5,open_until:0,cooldown:60}}));
    assert.equal((await send('ready',200)).choices[0].message.content,'ok');
    assert.deepEqual(seen.splice(0),[['ready','primary',false],['ready','primary',true]]);
    for(const id of ['pause','probe','wait']) {
      started=Promise.withResolvers();
      release=Promise.withResolvers();
      const pending=id==='probe'
        ? api(channels+'/primary/test',{model,prompt:id},token,409)
        : send(id,502);
      try {
        await Promise.race([started.promise,pending.then(()=>assert.fail('primary not selected'))]);
        if(id==='wait') {
          assert.equal((await send('cool',200)).choices[0].message.content,'backup');
          assert.ok(db.prepare('SELECT upstream_until FROM accounts WHERE id=1').get().upstream_until>Date.now()/1000+550);
        } else await edit({paused:true});
      } finally {release.resolve();}
      await pending;
      const expected=[[id,'primary',false]];
      if(id==='wait') expected.push(['cool','primary',false],['cool','backup',false]);
      else await edit({paused:false});
      assert.deepEqual(seen.splice(0),expected);
      if(id==='probe') continue;
      const {logs}=await api('/api/admin/usage?request_id=retry-'+id,null,token);
      assert.deepEqual(logs.map(r=>[r.channel,r.pricing_snapshot.upstream_http_status,r.actual_cost]),
        [['primary',id==='wait'?422:400,0]]);
      assert.deepEqual(db.prepare('SELECT state,paid FROM wallet_holds WHERE request_id=?').all('retry-'+id)
        .map(r=>[r.state,r.paid]),[['settled',0]]);
    }
    assert.equal((await api('/api/keys',null,token)).keys[0].used_quota,2);
  } finally {db.close();}
});

test('half-open failover can reuse the channel and only a primary 503 preserves affinity', async t => {
  const {start,listen,dir}=fixture(t);
  const seen=[], failures=[];
  const port=await listen(http.createServer((req,res)=>{
    const id=Number(req.headers.authorization.at(-1));
    seen.push(id);
    const status=failures.shift() ?? 200;
    res.writeHead(status,{'content-type':'application/json'});
    res.end(JSON.stringify(status===200
      ? {choices:[{message:{content:'ok'},finish_reason:'stop'}]}
      : {error:{resets_in_seconds:3600}}));
  }));
  const login={email:'chain@example.org',password:'local-fixture-token'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const channels='/api/admin/channels', model='chain-model', account={group_ids:[1]};
  await api(channels,{name:'chain',models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
    api_key:'fixture-1',account},token);
  const {account_ids}=await api(channels+'/chain/keys',{keys:['fixture-2','fixture-3']},token);
  assert.deepEqual(account_ids,[2,3]);
  for(const id of account_ids) await api('/api/admin/pool/accounts/'+id,account,token,200,'PATCH');
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'per_request',per_request_price:1},token);
  const {key}=await api('/api/keys',{route_group_id:1,name:'chain'},token);
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
  try {
    const send=async (id,...statuses)=>{
      seen.length=0;
      failures.push(...statuses);
      await api('/v1/chat/completions',{model,messages:[{role:'user',content:id}]},key,
        200,'POST',{'X-Request-ID':id,'X-Session-ID':'chain'});
      assert.equal(seen.length,statuses.length+1);
      assert.equal(new Set(seen).size,seen.length);
      const {logs}=await api('/api/admin/usage?request_id='+id,null,token);
      assert.deepEqual(logs.map(r=>[r.upstream_account_id,r.actual_cost]),[[seen.at(-1),1]]);
      assert.equal(db.prepare('SELECT count(*) n FROM wallet_holds WHERE request_id=?').get(id).n,1);
      if(statuses.length) {
        assert.deepEqual(logs[0].pricing_snapshot.attempts.map(r=>[Number(r.id),r.status ?? r.result]),
          seen.map((n,i)=>[n,statuses[i] ?? 'done']));
      }
      return seen.slice();
    };
    const recover=id=>{
      assert.equal(db.prepare('UPDATE accounts SET upstream_until=0 WHERE id=? AND upstream_until>unixepoch()')
        .run(id).changes,1);
    };
    db.prepare(`INSERT INTO settings(key,value) VALUES('channel_circuits',?)
      ON CONFLICT(key) DO UPDATE SET value=excluded.value`).run(JSON.stringify({
        chain:{state:'open',failures:5,open_until:0,cooldown:60}
      }));
    const [limited,primary]=await send('probe-limited',429);
    const {circuit}=(await api(channels,null,token)).channels.find(r=>r.name==='chain');
    assert.deepEqual([circuit.state,circuit.failures,circuit.probe_claimed_at],['closed',0,0]);
    recover(limited);
    const [old,,winner]=await send('permanent-switch',429,503);
    assert.equal(old,primary);
    recover(old);
    assert.deepEqual(await send('after-recovery'),[winner]);
    const [bound,temporary]=await send('temporary-switch',503,429);
    assert.equal(bound,winner);
    recover(temporary);
    assert.deepEqual(await send('after-transient'),[winner]);
  } finally {db.close();}
});

test('missing output caps reserve each choice across keys and freeze the estimate without imposing a cap', async t => {
  const {start,listen}=fixture(t);
  const seen=[],started=Promise.withResolvers(),release=Promise.withResolvers();
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await (const chunk of req) raw+=chunk;
    const body=JSON.parse(raw);
    seen.push(body);
    if(body.n===2 && seen.length===1) {started.resolve(); await release.promise;}
    res.writeHead(200,{'content-type':'application/json'});
    res.end(JSON.stringify({model:body.model,choices:Array.from({length:body.n||1},(_,index)=>({
      index,message:{role:'assistant',content:'ok'},finish_reason:'stop'
    })),usage:{prompt_tokens:1,completion_tokens:2,total_tokens:3}}));
  }));
  const login={email:'reserve@example.org',password:'local-fixture-token'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const group=await api('/api/admin/groups',{name:'paid',key_access:'public',billing_policy:'balance',rate_multiplier:1,concurrency_limit:4},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:2,notes:'fixture'},token);
  const model='reserve-chat',messages=[{role:'user',content:'x'}];
  await api('/api/admin/channels',{name:'reserve',models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
    api_key:'fixture',account:{group_ids:[group.id],concurrency:4}},token);
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'token',input_price:0,output_price:100},token);
  const {key:first}=await api('/api/keys',{route_group_id:group.id,name:'first',quota:1.7},token);
  const {key:second}=await api('/api/keys',{route_group_id:group.id,name:'second'},token);
  const chat=(id,key,options={},code=200)=>api('/v1/chat/completions',{model,messages,...options},key,code,'POST',{'X-Request-ID':id});
  const bill=async id=>(await api('/api/wallet?query='+id,null,token)).items[0];
  const {key:small}=await api('/api/keys',{route_group_id:group.id,name:'small',quota:0.01},token);
  await chat('first-short',second,{n:3},402);
  await chat('small-short',small,{},402);
  assert.equal(seen.length,0);
  assert.equal(await bill('first-short'),undefined);
  assert.equal((await api('/api/billing',null,token)).balance,2);
  const pending=chat('uncapped',first,{n:2});
  try {
    await Promise.race([started.promise,pending.then(()=>assert.fail('expected in-flight hold'))]);
    const h=await bill('uncapped');
    assert.deepEqual([h.state,h.output_limit,h.output_estimate,h.default_output_tokens,h.reserved],['held',null,16384,8192,1.6384]);
    for (const name of ['max_tokens','max_completion_tokens','max_output_tokens']) assert.ok(!(name in seen[0]));
    await chat('cash-short',second,{},402);
    await chat('key-short',first,{max_completion_tokens:1000},402);
    for(const value of [0,1.5,128001]) await api('/api/admin/settings',{default_output_tokens:value},token,400,'PATCH');
    const setting='/api/admin/settings',reset=setting+'/default_output_tokens';
    const patch=(value,expected,status)=>api(setting,{default_output_tokens:value,expected_default_output_tokens:expected},token,status,'PATCH');
    await patch(1000,0,400);
    await api(setting,{expected_default_output_tokens:null},token,400,'PATCH');
    assert.deepEqual((await patch(8192,null,200)).updated,['default_output_tokens']);
    await patch(1000,null,409);
    await patch(1000,8192,200);
    await api(reset,{expected_default_output_tokens:8192},token,409,'DELETE');
    await chat('zero-cap',second,{max_tokens:0});
    assert.ok(!('max_tokens' in seen[1]));
    assert.equal((await bill('zero-cap')).reserved,0.1);
    assert.equal((await bill('uncapped')).reserved,1.6384);
  } finally {release.resolve();await pending;}
  const h=await bill('uncapped');
  assert.deepEqual([h.state,h.paid,h.output_limit,h.output_estimate],['settled',0.0002,null,16384]);
  assert.ok(Math.abs(h.released-1.6382)<1e-9);
  await chat('explicit',first,{max_completion_tokens:500});
  assert.equal((await bill('explicit')).output_limit,500);
  for(const [route,body] of [['responses',{input:'x'}],['messages',{messages}]]) {
    await api('/v1/'+route,{model,...body},second,200,'POST',{'X-Request-ID':route});
    assert.equal((await bill(route)).output_estimate,1000);
  }
  assert.equal(seen.length,5);
  assert.ok(Math.abs((await api('/api/billing',null,token)).balance-1.999)<1e-9);
  await api('/api/admin/settings/default_output_tokens',{expected_default_output_tokens:1000},token,200,'DELETE');
  const settings=await api('/api/admin/settings',null,token);
  assert.deepEqual([settings.default_output_tokens,settings.from_db.default_output_tokens],[8192,false]);
  await chat('small-explicit',small,{max_tokens:50});
  const explicit=await bill('small-explicit');
  assert.deepEqual([explicit.output_limit,explicit.reserved,explicit.paid],[50,0.005,0.0002]);
  assert.equal(seen.at(-1).max_tokens,50);
});

test('multi-output billing reserves the full limit and settles only delivered units', async t => {
  const {start,listen,dir}=fixture(t);
  const seen=[];
  const port=await listen(http.createServer(async (req,res)=>{
    let raw='';
    for await (const chunk of req) raw+=chunk;
    const b=JSON.parse(raw);
    seen.push(b.model);
    if (b.stream) {
      res.writeHead(200,{'content-type':'text/event-stream'});
      for (const [index,delta] of [[0,{role:'assistant'}],[1,{content:'A'}],[1,{content:'B'}],[2,{content:'C'}]]) {
        res.write('data: '+JSON.stringify({choices:[{index,delta}]})+'\n\n');
      }
      res.write('data: '+JSON.stringify({choices:[{index:0,delta:{},finish_reason:'stop'}]})+'\n\n');
      return res.end('data: [DONE]\n\n');
    }
    res.writeHead(200,{'content-type':'application/json'});
    if (b.prompt==='empty') return res.end(JSON.stringify({data:[{url:' '},{b64_json:''}]}));
    res.end(JSON.stringify(b.model==='gpt-image-2' || b.model==='video-test'
      ? {data:[{b64_json:'YQ=='},{b64_json:'Yg=='},{url:''}]} :
      {choices:[{index:0,message:{content:'one'}},{index:2,message:{content:'two'}}]}));
  }));
  const login={email:'multi@example.org',password:'local-fixture-token'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const group=await api('/api/admin/groups',{name:'paid',key_access:'public',billing_policy:'balance',rate_multiplier:1},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:24,notes:'fixture'},token);
  await api('/api/admin/channels',{name:'multi',models:['gpt-image-2','chat','tokens'],
    base_url:'http://127.0.0.1:'+port+'/v1',api_key:'fixture',account:{group_ids:[group.id]}},token);
  await api('/api/admin/channels',{name:'video',type:'video',models:['video-test'],
    base_url:'http://127.0.0.1:'+port+'/v1',api_key:'fixture-video',account:{group_ids:[group.id]}},token);
  for (const model_pattern of ['gpt-image-2','chat','video-test']) {
    await api('/api/admin/pricing',{model_pattern,billing_mode:'per_request',per_request_price:2},token);
  }
  await api('/api/admin/pricing',{model_pattern:'tokens',billing_mode:'token',input_price:0,output_price:100},token);
  const {key}=await api('/api/keys',{route_group_id:group.id,name:'user',quota:23},token);
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'),{readOnly:true});
  const messages=[{role:'user',content:'hello'}];
  const costs=[];
  try {
    for (const id of ['gpt-image-2','video-test','chat','stream']) {
      const endpoint={'gpt-image-2':'images','video-test':'videos'}[id];
      await api(endpoint?'/v1/'+endpoint+'/generations':'/v1/chat/completions',
        endpoint?{model:id,prompt:'fixture',n:3}:{model:'chat',messages,n:3,stream:id==='stream'},
        key,200,'POST',{'X-Request-ID':id});
      const {logs}=await api('/api/admin/usage?request_id='+id,null,token);
      const hold=db.prepare('SELECT units,estimate FROM wallet_holds WHERE request_id=?').get(id);
      costs.push([hold.units,hold.estimate,logs.length,logs[0].pricing_snapshot.units,logs[0].actual_cost]);
    }
    await api('/v1/chat/completions',{model:'chat',messages,n:3},key,409,'POST',{'X-Request-ID':'chat'});
    for (const n of [1,3]) {
      await api('/v1/images/generations',{model:'gpt-image-2',n,prompt:'empty'},key,502,'POST',{'X-Request-ID':'empty-'+n});
      const {logs}=await api('/api/admin/usage?request_id=empty-'+n,null,token);
      assert.deepEqual(logs.map(r=>[r.pricing_snapshot.end_reason,r.actual_cost]),[['error',0]]);
    }
    assert.equal(db.prepare("SELECT used_quota FROM api_keys WHERE name='user'").get().used_quota,16);
    assert.deepEqual(db.prepare("SELECT amount FROM credit_ledger WHERE reason='usage'").all().map(r=>r.amount),[-4,-4,-4,-4]);
  } finally {db.close();}
  assert.deepEqual(costs,Array(4).fill([3,6,1,2,4]));
  assert.equal((await api('/api/billing',null,token)).balance,8);
  await api('/v1/chat/completions',{model:'tokens',messages,n:3,max_tokens:25000},key,402);
  assert.deepEqual(seen,['gpt-image-2','video-test','chat','chat','gpt-image-2','gpt-image-2']);
});

test('failover rechecks disabled channels before dispatch and uses one hold', async t => {
  const {start,listen,dir}=fixture(t);
  const seen=[],started=Promise.withResolvers(),release=Promise.withResolvers();
  const port=await listen(http.createServer(async (req,res)=>{
    const name=req.headers.authorization.split(' ').at(-1);
    seen.push(name);
    if (name==='first') {
      started.resolve();
      await release.promise;
      res.writeHead(429,{'content-type':'application/json'});
      return res.end(JSON.stringify({error:{resets_in_seconds:'3600'}}));
    }
    res.writeHead(200,{'content-type':'application/json'});
    res.end(JSON.stringify({choices:[{message:{content:name},finish_reason:'stop'}]}));
  }));
  const login={email:'retry@example.org',password:'local-fixture-token'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const model='retry-model';
  for (const [name,priority] of [['first',3],['paused',2],['last',1]]) {
    await api('/api/admin/channels',{name,models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
      api_key:name,account:{group_ids:[1]}},token);
    await api('/api/admin/channels/'+name+'/routing',{priority,weight:1},token,200,'PATCH');
  }
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'per_request',per_request_price:1},token);
  const {key}=await api('/api/keys',{route_group_id:1,name:'retry'},token);
  const request=api('/v1/chat/completions',{model,messages:[{role:'user',content:'hello'}]},key,
    200,'POST',{'X-Request-ID':'switch-route'});
  try {
    await Promise.race([started.promise,request.then(()=>assert.fail('primary not selected'))]);
    await api('/api/admin/channels/paused/switch',{disabled:true},token,200,'PATCH');
  } finally {release.resolve();}
  const answer=await request;
  assert.deepEqual(seen,['first','last']);
  assert.equal(answer.choices[0].message.content,'last');
  const {logs}=await api('/api/admin/usage?request_id=switch-route',null,token);
  assert.deepEqual(logs.map(r=>[r.channel,r.actual_cost]),[['last',1]]);
  assert.deepEqual(logs[0].pricing_snapshot.attempts,[
    {channel:'first',id:'1',injected:false,status:429},
    {channel:'last',id:'3',injected:false,result:'done'},
  ]);
  const personal=await api('/api/usage?request_id=switch-route',null,token);
  assert.equal(personal.recent[0].pricing_snapshot.attempts,undefined);
  await api('/v1/chat/completions',{model,messages:[{role:'user',content:'again'}]},key,
    200,'POST',{'X-Request-ID':'no-switch'});
  const switched=await api('/api/admin/usage?failover=1',null,token);
  // Both schema variants expose the request ID in the normalized pricing snapshot.
  assert.deepEqual([switched.total,switched.totals.requests,switched.logs[0].pricing_snapshot.request_id],[1,1,'switch-route']);
  const source=await api('/api/admin/usage?switched_from=1',null,token);
  assert.deepEqual([source.total,source.totals.requests,source.logs[0].upstream_account_id],[1,1,3]);
  assert.equal((await api('/api/admin/usage?switched_from=3',null,token)).total,0);
  await api('/api/admin/usage?switched_from=1.5',null,token,400);
  const csv=await api('/api/admin/usage/export.csv?failover=1',null,token);
  assert.match(csv,/switch-route/);
  assert.doesNotMatch(csv,/no-switch/);
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'),{readOnly:true});
  try {
    if (db.prepare('PRAGMA table_info(usage_logs)').all().some(c=>c.name==='request_id')) {
      assert.equal(switched.logs[0].request_id,'switch-route');
    }
    assert.equal(db.prepare('SELECT count(*) n FROM wallet_holds WHERE request_id=?').get('switch-route').n,1);
    assert.ok(db.prepare('SELECT upstream_until FROM accounts WHERE channel=?').get('first').upstream_until>Date.now()/1000+3500);
  } finally {db.close();}
});

test('failover rechecks busy original accounts across retries without replaying dispatched ones', async t => {
  const {start,listen,dir}=fixture(t);
  const seen=[],occupied=Promise.withResolvers(),release=Promise.withResolvers();
  const retrying=Promise.withResolvers(),reject=Promise.withResolvers();
  const port=await listen(http.createServer(async (req,res)=>{
    let raw='';
    for await (const chunk of req) raw+=chunk;
    const id=JSON.parse(raw).messages[0].content;
    const account=req.headers.authorization.split(' ').at(-1);
    seen.push([id,account]);
    if (id==='hold') {
      occupied.resolve();
      await release.promise;
    } else if (account==='limited') {
      retrying.resolve();
      await reject.promise;
    }
    const status=account==='offline'?503:account==='limited'?429:200;
    res.writeHead(status,{'content-type':'application/json'});
    res.end(JSON.stringify(status===200?{choices:[{message:{content:account},finish_reason:'stop'}]}:
      {error:{message:'unavailable'}}));
  }));
  const login={email:'busy-retry@example.org',password:'local-fixture-token'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const channels='/api/admin/channels',model='busy-retry';
  const rank=(name,priority)=>api(channels+'/'+name+'/routing',{priority,weight:1},token,200,'PATCH');
  const add=async (name,priority)=>{
    await api(channels,{name,models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
      api_key:name,account:{group_ids:[1],concurrency:1}},token);
    await rank(name,priority);
  };
  await add('busy',3);
  await add('offline',2);
  await add('limited',1);
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'per_request',per_request_price:1},token);
  const {key}=await api('/api/keys',{route_group_id:1,name:'retry'},token);
  const send=id=>api('/v1/chat/completions',{model,messages:[{role:'user',content:id}]},key,
    200,'POST',{'X-Request-ID':id,'X-Session-ID':id});
  const hold=send('hold');
  let request;
  try {
    await Promise.race([occupied.promise,hold.then(()=>assert.fail('primary not held'))]);
    request=send('retry');
    await Promise.race([retrying.promise,request.then(()=>assert.fail('second attempt not reached'))]);
    release.resolve();
    await hold;
    // Neither a newly added account nor an already dispatched one can take
    // precedence over the original candidate which now has a free slot.
    await rank('offline',4);
    await add('newcomer',5);
  } finally {
    release.resolve();
    reject.resolve();
  }
  assert.equal((await request).choices[0].message.content,'busy');
  assert.deepEqual(seen,[['hold','busy'],['retry','offline'],['retry','limited'],['retry','busy']]);
  const {logs}=await api('/api/admin/usage?request_id=retry',null,token);
  assert.deepEqual(logs.map(r=>[r.channel,r.actual_cost]),[['busy',1]]);
  assert.deepEqual(logs[0].pricing_snapshot.attempts.map(a=>[a.channel,a.status??a.result]),
    [['offline',503],['limited',429],['busy','done']]);
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'),{readOnly:true});
  try {
    assert.equal(db.prepare('SELECT count(*) n FROM wallet_holds WHERE request_id=?').get('retry').n,1);
  } finally {db.close();}
});

function meterDatabases(dir) {
  const {DatabaseSync}=require('node:sqlite');
  const options={BITAPI_METER_DIR:path.join(dir,'local'),BITAPI_METER_RESCUE_DIR:path.join(dir,'rescue')};
  for (const folder of Object.values(options)) fs.mkdirSync(folder);
  const primary=path.join(dir,'fixture.db');
  const local=path.join(options.BITAPI_METER_DIR,'fixture.db.meter.sqlite3');
  const rescue=path.join(options.BITAPI_METER_RESCUE_DIR,'fixture.db.meter-rescue.sqlite3');
  function withDb(file,run) {
    assert.ok(fs.statSync(file).isFile());
    const db=new DatabaseSync(file,{timeout:2000});
    try {return run(db);} finally {db.close();}
  }
  const receipts=file=>withDb(file,db=>db.prepare('SELECT hold,payer,nonce,payload FROM deliveries').all());
  return {options,primary,local,rescue,withDb,receipts};
}

async function meterRestart(t, {missing=false,lookup}={}) {
  const {start,listen,dir}=fixture(t);
  const {options,primary,local,rescue,withDb,receipts}=meterDatabases(dir);
  if(lookup) options.BITAPI_STORED_CHAT_CHANNELS='other,meter-provider';
  const arrived=Promise.withResolvers(),release=Promise.withResolvers();
  const id='meter-overrun', model='local-meter', calls=[], traffic=[];
  const metadata={project:'fixture-job'};
  let stored, ambiguous=lookup==='ambiguous';
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req) raw+=chunk;
    traffic.push({method:req.method,url:req.url,auth:req.headers.authorization,raw});
    if(req.method==='GET'){
      const data=ambiguous?[stored,{...stored,id:'chatcmpl-second'}]:[stored];
      res.writeHead(200,{'content-type':'application/json'});
      return res.end(JSON.stringify({object:'list',has_more:false,data}));
    }
    const body=JSON.parse(raw),content=body.messages[0].content;
    calls.push(content);
    if(calls.length===1){
      arrived.resolve();
      await release.promise;
    }
    if(lookup && !stored){
      stored={id:'chatcmpl-original',object:'chat.completion',model:body.model,created:Math.floor(Date.now()/1000),
        metadata:body.metadata,usage:{prompt_tokens:10,completion_tokens:1500,total_tokens:1510,prompt_tokens_details:{cached_tokens:0}},
        choices:[{index:0,finish_reason:'stop',message:{role:'assistant',content:'private-answer'}}]};
    }
    const event=v=>'data: '+JSON.stringify(v)+'\n\n';
    res.writeHead(200,{'content-type':'text/event-stream'});
    res.end(event({choices:[{index:0,delta:{content:'private-answer'}}]})+
      event({choices:[{index:0,delta:{},finish_reason:'stop'}],
        usage:{prompt_tokens:10,completion_tokens:content==='private-other'?125:1500}})+'data: [DONE]\n\n');
  }));
  const login={email:'meter@example.org',password:'local-meter-test'};
  const original=await start({...options,AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await original.api('/api/login',login);
  const group=await original.api('/api/admin/groups',{name:'paid',key_access:'public',billing_policy:'balance',rate_multiplier:1},token);
  await original.api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await original.api('/api/admin/users/1/balance',{amount:1,notes:'fixture'},token);
  await original.api('/api/admin/channels',{name:'meter-provider',models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
    api_key:'fixture',account:{group_ids:[group.id]}},token);
  await original.api('/api/admin/pricing',{model_pattern:model,billing_mode:'token',input_price:0,output_price:1000},token);
  const {key}=await original.api('/api/keys',{route_group_id:group.id,name:'payer',quota:3},token);
  const send=(api,credential,rid,status=200)=>api('/v1/chat/completions',{model,max_tokens:125,stream:true,
    ...(lookup?{store:true,metadata}:{}),
    messages:[{role:'user',content:credential===key?'private-payer':'private-other'}]},
    credential,status,'POST',{'X-Request-ID':rid});

  // Only the handoff fails. Booking the original hold and reading the
  // delivered response must still work. Keep the faults until the child dies.
  const faults=[primary,local];
  if(missing || lookup) faults.push(rescue);
  const request=send(original.api,key,id);
  try {
    await Promise.race([arrived.promise,request.then(()=>assert.fail('expected an active upstream request'))]);
    for(const file of faults) {
      const action=file===primary?"UPDATE OF state ON wallet_holds WHEN OLD.state='held' AND NEW.state='pending'":
        'INSERT ON deliveries';
      withDb(file,db=>db.exec("CREATE TRIGGER reject_meter BEFORE "+action+" BEGIN SELECT RAISE(ABORT,'fixture'); END"));
    }
  } finally {release.resolve();}
  const reply=await request;
  assert.match(reply,/private-answer/);
  assert.match(reply,/"error"/);
  assert.doesNotMatch(reply,/\[DONE\]/);
  const checkHeld=()=>withDb(primary,db=>{
    const hold=db.prepare("SELECT id,state,reserved,released_at,usage_id,payload,json_extract(quote,'$.meter_id') nonce "+
      'FROM wallet_holds WHERE user_id=1 AND request_id=?').get(id);
    assert.deepEqual([hold.state,hold.reserved,hold.released_at,hold.usage_id,hold.payload],['held',0.125,null,null,null]);
    return hold;
  });
  const hold=checkHeld();
  assert.equal(receipts(local).length,0);
  if(!missing && !lookup) {
    for(let i=0;i<80 && !receipts(rescue).length;i++) await new Promise(r=>setTimeout(r,25));
    const saved=receipts(rescue);
    assert.deepEqual(saved.map(r=>[r.hold,r.payer,r.nonce]),[[hold.id,1,hold.nonce]]);
    const log=JSON.parse(saved[0].payload);
    assert.deepEqual([log.token_source,log.output_tokens,log.actual_cost],['upstream',1500,1.5]);
    assert.doesNotMatch(saved[0].payload,/private-payer|private-answer/);
  } else assert.equal(receipts(rescue).length,0);
  if(lookup){
    assert.equal(traffic.length,1);
    const post=traffic[0];
    assert.deepEqual([post.method,post.url,post.auth,JSON.parse(post.raw).store,stored.model],
      ['POST','/v1/chat/completions','Bearer fixture',true,model]);
    const match=stored.metadata.bitapi_lookup;
    assert.match(match,/^[a-f0-9]{32}$/);
    assert.deepEqual(stored.metadata,{...metadata,bitapi_lookup:match});
    // The receipt must be priced from the hold even if the live rate doubles.
    await original.api('/api/admin/pricing',{model_pattern:model,billing_mode:'token',input_price:0,output_price:2000},token);
  }
  await original.stop();
  for(const file of faults) withDb(file,db=>db.exec('DROP TRIGGER reject_meter'));

  async function secondPayer(api) {
    const email='other-meter@example.org';
    const uid=withDb(primary,db=>db.prepare("INSERT INTO users(email,password_hash,group_id,aff_code,created_at) "+
      "SELECT ?,password_hash,group_id,'fixture-other',unixepoch() FROM users WHERE id=1").run(email).lastInsertRowid);
    await api('/api/admin/users/'+uid+'/balance',{amount:1,notes:'fixture'},token);
    return (await api('/api/login',{...login,email})).token;
  }
  async function raceConfirmation(root,route,confirm) {
    const attempts=await Promise.all(Array.from({length:8},()=>fetch(root+route,{
      method:'POST',signal:AbortSignal.timeout(10000),headers:{Authorization:'Bearer '+token,'Content-Type':'application/json'},
      body:JSON.stringify(confirm)
    }).then(async res=>{await res.text();return res.status})));
    assert.deepEqual(attempts.sort(),[200,409,409,409,409,409,409,409]);
  }
  let otherToken,afterRecovery;
  for(let boot=0;boot<2;boot++){
    const {api,stop,root}=await start(options);
    if(lookup && !boot) {
      for(let i=0;i<240;i++){
        if(traffic.length>1 && (ambiguous || (await api('/api/wallet?query='+id,null,token)).items[0].state==='settled')) break;
        await new Promise(r=>setTimeout(r,25));
      }
      assert.equal(traffic.length,2);
      if(ambiguous){
        const review=await api('/api/ops/funds/1?view=missing',null,token);
        assert.deepEqual(review.items.map(h=>[h.id,h.state,h.meter_missing,h.meter_lookup]),[[hold.id,'held',1,1]]);
        assert.deepEqual([review.summary.meter_pending,review.summary.available],[true,0]);
        assert.equal((await api('/api/ops/funds?queue=missing&request_id='+id,null,token)).total,1);
        const route='/api/ops/funds/lookup/'+hold.id,confirm={user_id:1,request_id:id,confirm:true};
        await api(route,confirm,await secondPayer(api),403);
        await api(route,{...confirm,user_id:2},token,409);
        assert.equal(traffic.length,2);
        assert.equal(checkHeld().id,hold.id);
        ambiguous=false;
        await raceConfirmation(root,route,confirm);
        assert.ok(traffic.length>=3);
        await api(route,confirm,token,409);
      }
      afterRecovery=traffic.length;
    }
    await send(api,key,id,409);
    const queue=await api('/api/ops/funds?queue=missing&request_id='+id,null,token);
    assert.equal(queue.total,missing?1:0);
    if(missing) {
      assert.deepEqual(queue.items.map(row=>row.missing),[1]);
      for(const route of ['/api/ops/funds/1?view=missing','/api/wallet?view=missing']){
        const {summary,total,items}=await api(route,null,token);
        assert.deepEqual([summary.meter_pending,summary.meter_missing,summary.balance,summary.available,summary.reserved],
          [true,1,1,0,0.125]);
        assert.equal(total,1);
        assert.deepEqual(items.map(h=>[h.id,h.request_id,h.state,h.meter_missing]),[[hold.id,id,'held',1]]);
      }
      await send(api,key,'blocked-'+boot,503);
      if(!boot){
        otherToken=await secondPayer(api);
        const other=(await api('/api/keys',{route_group_id:group.id,name:'other'},otherToken)).key;
        assert.match(await send(api,other,id),/\[DONE\]/);
      }
      const other=await api('/api/wallet?view=missing',null,otherToken);
      assert.deepEqual([other.total,other.summary.meter_pending,other.summary.meter_missing,other.summary.available],
        [0,false,0,0.875]);
      assert.equal(checkHeld().id,hold.id);
    } else {
      const {summary,items}=await api('/api/wallet?query='+id,null,token);
      assert.deepEqual([summary.balance,summary.debt,summary.available,summary.meter_pending,summary.meter_missing],
        [-0.5,0.5,0,false,0]);
      assert.deepEqual(items.map(h=>[h.id,h.state,h.reserved,h.paid,h.output_tokens,h.debt_increase,h.debt]),
        [[hold.id,'settled',0.125,1.5,1500,0.5,0.5]]);
      if(lookup){
        assert.deepEqual([items[0].reconciliation_outcome,items[0].token_source,items[0].output_price],
          ['upstream','upstream',1000]);
        assert.doesNotMatch(JSON.stringify(items),/private-payer|private-answer|fixture-job|bitapi_lookup/);
        assert.ok(!JSON.stringify(items).includes(stored.metadata.bitapi_lookup));
      }
      const blocked=await send(api,key,'overdue-'+boot,402);
      assert.equal(blocked.detail.debt,0.5);
    }
    assert.deepEqual(calls,missing?['private-payer','private-other']:['private-payer']);
    assert.deepEqual([receipts(local).length,receipts(rescue).length],[0,0]);
    withDb(primary,db=>{
      const logs=db.prepare("SELECT token_source,output_tokens,actual_cost FROM usage_logs WHERE user_id=1 "+
        "AND json_extract(pricing_snapshot,'$.request_id')=?").all(id);
      assert.deepEqual(logs.map(r=>[r.token_source,r.output_tokens,r.actual_cost]),missing?[]:[['upstream',1500,1.5]]);
      const debits=db.prepare("SELECT amount FROM credit_ledger WHERE user_id=1 AND reason='usage'").all();
      assert.deepEqual(debits.map(r=>r.amount),missing?[]:[-1.5]);
      assert.equal(db.prepare("SELECT used_quota FROM api_keys WHERE name='payer'").get().used_quota,missing?0:1.5);
    });
    if(missing && boot===1) {
      const route='/api/ops/funds/reconcile/'+hold.id;
      const evidence={user_id:'1',request_id:id,outcome:'measured',units:1,confirm:false,
        usage:{prompt_tokens:10,completion_tokens:1500},reference:'fixture-provider-receipt'};
      await api(route,evidence,otherToken,403);
      await api(route,{...evidence,user_id:2},token,409);
      await api(route,{...evidence,usage:{completion_tokens:1500}},token,400);
      await api(route,{...evidence,amount:0.1},token,400);
      await api('/api/admin/pricing',{model_pattern:model,billing_mode:'token',input_price:0,output_price:2000},token);
      const preview=await api(route,evidence,token);
      assert.deepEqual([preview.paid,preview.actual_cost,preview.output_tokens,preview.confirmed],[1.5,1.5,1500,false]);
      await api(route,{...evidence,confirm:true,expected_cost:0.125},token,409);
      assert.equal(checkHeld().id,hold.id);
      const confirm={...evidence,confirm:true,expected_cost:preview.actual_cost};
      await raceConfirmation(root,route,confirm);
      const result=await api('/api/wallet?query='+id,null,token);
      assert.deepEqual([result.summary.meter_missing,result.summary.debt,result.items[0].paid,result.items[0].token_source],
        [0,0.5,1.5,'manual']);
      assert.doesNotMatch(JSON.stringify(result),/fixture-provider-receipt/);
      assert.equal((await api('/api/ops/funds?queue=missing',null,token)).total,0);
      assert.equal((await api('/api/keys',null,token)).keys[0].used_quota,1.5);
      withDb(primary,db=>{
        assert.equal(db.prepare("SELECT count(*) n FROM credit_ledger WHERE user_id=1 AND reason='usage'").get().n,1);
        assert.equal(db.prepare("SELECT count(*) n FROM usage_logs WHERE user_id=1 AND json_extract(pricing_snapshot,'$.request_id')=?").get(id).n,1);
      });
    }
    await stop();
    if(lookup){
      assert.equal(traffic.length,afterRecovery);
      for(const request of traffic.slice(1)){
        const url=new URL(request.url,'http://127.0.0.1:'+port);
        assert.deepEqual([request.method,url.pathname,request.auth,request.raw],
          ['GET','/v1/chat/completions','Bearer fixture','']);
        assert.deepEqual([...url.searchParams].sort(),[['limit','2'],['metadata[bitapi_lookup]',stored.metadata.bitapi_lookup]]);
      }
    }
  }
}

test('meter rescue replays an overrun once across restarts', t=>meterRestart(t));
test('meter missing preserves the payer hold across restarts', t=>meterRestart(t,{missing:true}));
test('meter lookup recovers a stored Chat at its original price without replay', t=>meterRestart(t,{lookup:'auto'}));
test('meter lookup leaves duplicate results for an authorized retry', t=>meterRestart(t,{lookup:'ambiguous'}));

for(const only of ['primary','local','rescue','remote']){
  test('meter admission rejects unwritable storage then accepts '+only+' alone', async t=>{
    const {start,listen,dir}=fixture(t);
    const {options,primary,local,rescue,withDb,receipts}=meterDatabases(dir);
    const remote=only==='remote' && await meterStoreFixture(start,dir,listen,'admission');
    const arrived=Promise.withResolvers(),release=Promise.withResolvers(),calls=[];
    const port=await listen(http.createServer(async(req,res)=>{
      let raw='';
      for await(const chunk of req) raw+=chunk;
      const rid=JSON.parse(raw).messages[0].content;
      calls.push(rid);
      if(rid==='recovered' && calls.length===1){
        arrived.resolve();
        await release.promise;
      }
      res.writeHead(200,{'content-type':'application/json'});
      res.end(JSON.stringify({choices:[{index:0,message:{role:'assistant',content:'ok'},finish_reason:'stop'}],
        usage:{prompt_tokens:3,completion_tokens:2,total_tokens:5}}));
    }));
    const login={email:'admission@example.org',password:'local-admission-fixture'},model='admission-model';
    const {api}=await start({...options,...remote?.options,AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
    const {token}=await api('/api/login',login);
    const group=await api('/api/admin/groups',{name:'paid',key_access:'public',billing_policy:'balance',rate_multiplier:1,concurrency_limit:8},token);
    await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
    await api('/api/admin/users/1/balance',{amount:5,notes:'fixture'},token);
    await api('/api/admin/channels',{name:'admission',models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
      api_key:'fixture',account:{group_ids:[group.id],concurrency:8}},token);
    await api('/api/admin/pricing',{model_pattern:model,billing_mode:'per_request',per_request_price:1},token);
    const {key}=await api('/api/keys',{route_group_id:group.id,name:'meter-admission',quota:5},token);
    const send=(rid,status=200)=>api('/v1/chat/completions',{model,messages:[{role:'user',content:rid}]},
      key,status,'POST',{'X-Request-ID':rid});
    const journal=withDb(local,db=>db.prepare('SELECT id FROM journal').get().id);
    const probes=()=>remote.history.filter(r=>r.method==='PUT' && r.probe &&
      new RegExp('^/v1/meters/'+journal+'/[a-f0-9]{32}$').test(r.path));
    const active=()=>withDb(primary,db=>db.prepare("SELECT request_id,state,payload FROM wallet_holds "+
      "WHERE user_id=1 AND state IN ('held','pending') AND released_at IS NULL").all().map(r=>[r.request_id,r.state,r.payload]));
    const financial=()=>withDb(primary,db=>{
      const user=db.prepare('SELECT balance,total_spent FROM users WHERE id=1').get();
      const key=db.prepare("SELECT used_quota FROM api_keys WHERE name='meter-admission'").get();
      const ledger=db.prepare("SELECT amount FROM credit_ledger WHERE user_id=1 AND reason='usage'").all();
      return [user.balance,user.total_spent,key.used_quota,ledger.map(r=>r.amount)];
    });
    // A reservation INSERT can still commit. The handoff to pending cannot.
    for(const file of [primary,local,rescue]){
      const operation=file===primary?'UPDATE OF payload ON wallet_holds':'INSERT ON deliveries';
      withDb(file,db=>db.exec("CREATE TRIGGER deny_write BEFORE "+operation+" BEGIN SELECT RAISE(ABORT,'fixture'); END"));
    }
    const restore=file=>withDb(file,db=>db.exec('DROP TRIGGER deny_write'));
    assert.equal((await send('unwritable',503)).code,'meter_unavailable');
    assert.deepEqual(calls,[]);
    assert.deepEqual(active(),[]);
    assert.deepEqual(financial(),[5,0,0,[]]);
    if(remote){
      assert.ok(probes().some(r=>r.status===503));
      assert.ok(remote.history.filter(r=>r.status===503).every(r=>r.method==='PUT'));
      // The sole remaining store can disappear while booking is requeued.
      // Do not reuse a prior success as authorization to send the request.
      remote.enableProbe(1);
      assert.equal((await send('lost-during-rebooking',503)).code,'meter_unavailable');
      assert.deepEqual(probes().slice(-2).map(r=>r.status),[204,503]);
      assert.deepEqual(calls,[]);
      assert.deepEqual(active(),[]);
      assert.deepEqual(financial(),[5,0,0,[]]);
      remote.enableProbe();
    } else restore({primary,local,rescue}[only]);

    // Rejections retain their own ID. Race a new request against duplicates
    // while the real response is pending and the probe writes are rolled back.
    const request=send('recovered');
    try {
      await Promise.race([arrived.promise,request.then(()=>assert.fail('expected the recovered request upstream'))]);
      await Promise.all(Array.from({length:6},()=>send('recovered',409)));
      assert.deepEqual(calls,['recovered']);
      assert.deepEqual(active(),[['recovered','held',null]]);
      assert.deepEqual(financial(),[5,0,0,[]]);
      assert.deepEqual([receipts(local),receipts(rescue)],[[],[]]);
      if(remote){
        const accepted=probes().find(r=>r.status===204 && r.marker==='writable');
        assert.ok(accepted);
        assert.notEqual(accepted.path,probes().find(r=>r.status===503).path);
        assert.deepEqual(await remote.list(journal),[]);
      }
      if(only!=='primary') restore(primary);
    } finally {release.resolve();}
    assert.equal((await request).choices[0].message.content,'ok');
    assert.deepEqual(active(),[]);
    assert.deepEqual(financial(),[4,1,1,[-1]]);
    assert.deepEqual([receipts(local),receipts(rescue)],[[],[]]);
    const rows=(await api('/api/admin/usage?request_id=recovered',null,token)).logs;
    assert.deepEqual(rows.map(r=>[r.actual_cost,r.pricing_snapshot.end_reason]),[[1,'done']]);
    if(only!=='local'){
      // A failed real local insert still pauses admissions until repair.
      await send('repair-required',503);
      assert.deepEqual(financial(),[4,1,1,[-1]]);
    }
    assert.deepEqual(calls,['recovered']);
  });
}

async function meterRetryAdmission(t,limitedRemote=false){
  const {start,listen,dir}=fixture(t);
  const {options,primary,local,rescue,withDb,receipts}=meterDatabases(dir);
  const remote=limitedRemote && await meterStoreFixture(start,dir,listen,'admission');
  const calls=[],model='meter-retry';
  let arrived,release;
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req) raw+=chunk;
    const body=JSON.parse(raw),id=body.messages[0].content,name=req.headers.authorization.slice('Bearer '.length);
    calls.push([id,name,!!body.stream]);
    if(name==='backup' || body.stream){
      res.writeHead(200,{'content-type':'application/json'});
      return res.end(JSON.stringify({choices:[{message:{content:'unexpected replay'},finish_reason:'stop'}]}));
    }
    const status=Number(id.split('-').at(-1));
    arrived.resolve();
    await release.promise;
    res.writeHead(status,{'content-type':'application/json'});
    res.end(JSON.stringify({error:status===429?{resets_in_seconds:600}:{code:'stream_required'}}));
  }));
  const login={email:'meter-retry@example.org',password:'local-retry-fixture'};
  const {api}=await start({...options,...remote?.options,AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const group=await api('/api/admin/groups',{name:'paid',key_access:'public',billing_policy:'balance',rate_multiplier:1},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:5,notes:'fixture'},token);
  const accounts=[];
  for(const [name,priority] of [['first',2],['backup',1]]){
    await api('/api/admin/channels',{name,models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
      api_key:name,account:{group_ids:[group.id]}},token);
    await api('/api/admin/channels/'+name+'/routing',{priority,weight:1},token,200,'PATCH');
    const aid=withDb(primary,db=>db.prepare('SELECT id FROM accounts WHERE channel=?').get(name).id);
    const path='/api/admin/pool/accounts/'+aid;
    await api(path,{base_rpm:5},token,200,'PATCH');
    accounts.push(path);
  }
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'per_request',per_request_price:1},token);
  const {key}=await api('/api/keys',{route_group_id:group.id,name:'meter-retry',quota:5},token);
  for(const [index,status] of (limitedRemote?[429]:[400,422,429]).entries()){
    const id='meter-retry-'+status;
    arrived=Promise.withResolvers();
    release=Promise.withResolvers();
    const request=api('/v1/chat/completions',{model,messages:[{role:'user',content:id}]},key,503,'POST',{'X-Request-ID':id});
    try {
      await Promise.race([arrived.promise,request.then(()=>assert.fail('first attempt did not reach the provider'))]);
      // The upstream rejected before delivery. Leave only the unused hold's
      // release path writable, never a pending handoff or a zero-cost receipt.
      for(const file of [primary,local,rescue]){
        const transition=file===primary?
          "UPDATE OF state,payload ON wallet_holds WHEN OLD.state='held' AND NEW.state='pending'":
          'INSERT ON deliveries';
        withDb(file,db=>db.exec("CREATE TRIGGER deny_replay BEFORE "+transition+
          " BEGIN SELECT RAISE(ABORT,'fixture'); END"));
      }
      // Allow selection of the backup, then fail its final dispatch check.
      if(remote) remote.enableProbe(1);
    } finally {release.resolve();}
    assert.equal((await request).code,'meter_unavailable');
    if(remote){
      const writes=remote.history.filter(r=>r.method==='PUT');
      assert.deepEqual(writes.map(r=>[r.probe,r.status]),[[true,204],[true,503]]);
      assert.equal(writes[0].marker,'writable');
      assert.notEqual(writes[0].path,writes[1].path);
    }
    for(const file of [primary,local,rescue]) withDb(file,db=>db.exec('DROP TRIGGER deny_replay'));
    assert.deepEqual(calls.splice(0),[[id,'first',false]]);
    const current=await Promise.all(accounts.map(async route=>(await api(route,null,token)).account));
    assert.deepEqual(current.map(a=>[a.current_rpm,a.inflight]),[[index+1,0],[0,0]]);
    assert.deepEqual((await api('/api/admin/usage?request_id='+id,null,token)).logs,[]);
    withDb(primary,db=>{
      const holds=db.prepare('SELECT state,release_reason,reserved,released,released_at,paid,usage_id,payload '+
        'FROM wallet_holds WHERE user_id=1 AND request_id=?').all(id);
      assert.deepEqual(holds.map(h=>[h.state,h.release_reason,h.reserved,h.released,h.paid,h.usage_id,h.payload]),
        [['released','no_usage',1,1,null,null,null]]);
      assert.ok(holds[0].released_at>0);
      assert.equal(db.prepare("SELECT count(*) n FROM credit_ledger WHERE reason='usage'").get().n,0);
      assert.equal(db.prepare("SELECT used_quota FROM api_keys WHERE name='meter-retry'").get().used_quota,0);
      const user=db.prepare('SELECT balance,total_spent FROM users WHERE id=1').get();
      assert.deepEqual([user.balance,user.total_spent],[5,0]);
    });
    assert.deepEqual([receipts(local),receipts(rescue)],[[],[]]);
  }
  assert.equal((await api('/api/keys',null,token)).keys[0].used_quota,0);
  assert.equal((await api('/api/billing',null,token)).balance,5);
}

test('meter admission rechecks storage before switching accounts or retrying as a stream', t=>meterRetryAdmission(t));
test('meter admission blocks a 429 backup when remote writes fail after selection', t=>meterRetryAdmission(t,true));

test('meter lookup requires caller consent and rebinds on 429 failover', async t=>{
  const {start,listen,dir}=fixture(t);
  const seen=[],nonces=new Set();
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req) raw+=chunk;
    const name=req.headers.authorization.slice('Bearer '.length),body=JSON.parse(raw);
    // Capture the committed binding while each upstream attempt is active.
    seen.push({name,body,hold:hold.get(body.messages[0].content)});
    if(name.startsWith('first-')){
      res.writeHead(429,{'content-type':'application/json'});
      return res.end(JSON.stringify({error:{resets_in_seconds:600}}));
    }
    const {model,metadata}=body,usage={prompt_tokens:4,completion_tokens:2,total_tokens:6};
    if(body.stream){
      const event=v=>'data: '+JSON.stringify({model,metadata,...v})+'\n\n';
      res.writeHead(200,{'content-type':'text/event-stream'});
      return res.end(event({choices:[{index:0,delta:{content:name}}]})+
        event({choices:[{index:0,delta:{},finish_reason:'stop'}],usage})+'data: [DONE]\n\n');
    }
    res.writeHead(200,{'content-type':'application/json'});
    res.end(JSON.stringify({model,metadata,usage,choices:Array.from({length:body.n||1},(_,index)=>({
      index,message:{role:'assistant',content:name},finish_reason:'stop'
    }))}));
  }));
  const login={email:'marker@example.org',password:'local-marker-fixture'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password,
    BITAPI_STORED_CHAT_CHANNELS:'plain,forced,first-a,next-a,first-b'});
  const {token}=await api('/api/login',login);
  const routes=[['plain','ordinary'],['forced','override'],['first-a','both'],['next-a','both'],
    ['first-b','first-only'],['next-b','first-only']];
  for(const [name,model] of routes){
    await api('/api/admin/channels',{name,models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
      api_key:name,account:{group_ids:[1]},param_override:name==='forced'?{store:true}:{}},token);
    await api('/api/admin/channels/'+name+'/routing',{priority:name.startsWith('first-')?3:1,weight:1},token,200,'PATCH');
  }
  for(const model of new Set(routes.map(([,model])=>model))){
    await api('/api/admin/pricing',{model_pattern:model,billing_mode:'per_request',per_request_price:1},token);
  }
  const {key}=await api('/api/keys',{route_group_id:1,name:'marker'},token);
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'),{readOnly:true});
  const hold=db.prepare('SELECT id,state,quote FROM wallet_holds WHERE user_id=1 AND request_id=?');
  const account=db.prepare('SELECT id FROM accounts WHERE channel=?');
  async function send(id,model,options,plan){
    const input={model,messages:[{role:'user',content:id}],temperature:0.4,max_tokens:25,...options};
    const reply=await api('/v1/chat/completions',input,key,200,'POST',{'X-Request-ID':id});
    const attempts=seen.splice(0),settled=hold.get(id);
    assert.deepEqual(attempts.map(a=>a.name),plan.map(([name])=>name),id);
    assert.equal(settled.state,'settled');
    for(const [i,{name,body,hold:active}] of attempts.entries()){
      assert.deepEqual([active.id,active.state],[settled.id,'held']);
      const quote=JSON.parse(active.quote);
      assert.deepEqual([body.model,body.messages,body.temperature,body.max_tokens,body.n,body.store],
        [model,input.messages,0.4,25,input.n,name==='forced'?true:input.store]);
      if(plan[i][1]){
        const nonce=body.metadata.bitapi_lookup;
        assert.match(nonce,/^[a-f0-9]{32}$/);
        assert.ok(!nonces.has(nonce),'each dispatched attempt needs its own marker');
        nonces.add(nonce);
        assert.deepEqual(body.metadata,{...input.metadata,bitapi_lookup:nonce});
        const proof=quote.lookup;
        assert.deepEqual([proof.nonce,proof.channel,proof.account,proof.model,proof.meter_id],
          [nonce,name,account.get(name).id,model,quote.meter_id]);
        assert.ok(!JSON.stringify(reply).includes(nonce));
      } else {
        assert.deepEqual(body.metadata,input.metadata);
        assert.equal(quote.lookup,undefined);
      }
    }
    assert.deepEqual(JSON.parse(settled.quote).lookup,JSON.parse(attempts.at(-1).hold.quote).lookup);
    const winner=attempts.at(-1).name;
    if(input.stream){
      assert.match(reply,/\[DONE\]/);
      const events=reply.split(/\r?\n/).filter(line=>line.startsWith('data: {')).map(line=>JSON.parse(line.slice(6)));
      assert.deepEqual(events.map(e=>e.metadata),[input.metadata,input.metadata]);
      assert.equal(events[0].choices[0].delta.content,winner);
    } else {
      assert.deepEqual(reply.metadata,input.metadata);
      assert.deepEqual(reply.choices.map(c=>c.message.content),Array(input.n||1).fill(winner));
    }
  }
  try {
    const metadata={project:'caller'},full=n=>Object.fromEntries(Array.from({length:n},(_,i)=>['key'+i,'value']));
    for(const [id,options] of [
      ['absent',{}],['disabled',{store:false,metadata}],['multi',{store:true,n:2,metadata}],
      ['collision',{store:true,metadata:{...metadata,bitapi_lookup:'a'.repeat(32)}}],
      ['full',{store:true,metadata:full(16)}],
    ]) await send(id,'ordinary',options,[['plain',false]]);
    await send('one-slot','ordinary',{store:true,n:1,metadata:full(15)},[['plain',true]]);
    // An existing channel override still applies on the wire, but it cannot grant lookup consent.
    await send('forced-default','override',{metadata},[['forced',false]]);
    await send('forced-false','override',{store:false,metadata},[['forced',false]]);
    await send('two-markers','both',{store:true,metadata,stream:true},[['first-a',true],['next-a',true]]);
    await send('cleared','first-only',{store:true,metadata},[['first-b',true],['next-b',false]]);
  } finally {db.close();}
});

test('storage admission blocks new usage without dropping billing data or writing rejection logs', async t => {
  const { start, listen } = fixture(t);
  const login = {email:'storage@example.org', password:'storage-fixture-only'};
  let calls = 0;
  const port = await listen(http.createServer((req, res) => {
    calls++;
    req.resume();
    res.writeHead(200, {'content-type':'application/json'});
    res.end(JSON.stringify({model:'demo',choices:[{message:{role:'assistant',content:'ok'},finish_reason:'stop'}],
      usage:{prompt_tokens:10,completion_tokens:5,total_tokens:15}}));
  }));
  const original = await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const { token } = await original.api('/api/login', login);
  await original.api('/api/admin/channels', {name:'storage-local', models:['demo'], base_url:'http://127.0.0.1:'+port+'/v1',
    api_key:'local-fixture',account:{group_ids:[1]}}, token);
  await original.api('/api/admin/pricing', {model_pattern:'demo',billing_mode:'token',input_price:1,output_price:2}, token);
  const key = (await original.api('/api/keys', {route_group_id:1,name:'test'}, token)).key;
  const body = {model:'demo',messages:[{role:'user',content:'fixture'}]};
  await original.api('/v1/chat/completions', body, key, 200, 'POST', {'X-Request-ID':'before'});
  const prior = (await original.api('/api/admin/usage?request_id=before', null, token)).logs;
  assert.equal(prior.length, 1);
  const balance = (await original.api('/api/billing', null, token)).balance;
  await original.stop();
  for (const settings of [{BITAPI_DB_MAX_BYTES:'1'}, {BITAPI_DISK_RESERVE_BYTES:'9007199254740991'}]) {
    const { api, stop } = await start(settings);
    const {storage} = await api('/api/admin/resources', null, token);
    assert.equal(storage.blocked, true);
    assert.ok(storage.database_bytes > 0);
    const response = await api('/v1/chat/completions', body, key, 507, 'POST', {'X-Request-ID':'blocked'});
    assert.equal(response.code, 'storage_capacity');
    await api('/mcp', {method:'tools/call',params:{name:'fixture'}}, key, 507);
    await api('/api/admin/channels/storage-local/keys', {keys:['extra']}, token, 507);
    await api('/api/admin/pricing/import', {pricing:[]}, token, 507);
    assert.equal(calls, 1);
    assert.equal((await api('/api/billing', null, token)).balance, balance);
    assert.deepEqual((await api('/api/admin/usage?request_id=before', null, token)).logs, prior);
    assert.equal((await api('/api/admin/usage?request_id=blocked', null, token)).total, 0);
    await stop();
  }
  const restored = await start();
  await restored.api('/v1/chat/completions', body, key, 200, 'POST', {'X-Request-ID':'after'});
  assert.equal(calls, 2);
});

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
  const key=(await api('/api/keys',{route_group_id:1,name:'fixture'},token)).key;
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
  // A transient 503 borrows capacity without moving the binding. A 429
  // now cools the original account, so exercise that rejection last.
  for(const status of [503,429]){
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
  const afterLimit=await send('after-429',{});
  assert.equal(afterLimit.upstream_account_id,second.upstream_account_id);
  assert.notEqual(seen.at(-1),seen[0]);
  assert.equal(seen.length,9);
});

test('upstream cache affinity binds both levels, queues before billing and observes cooldown', async t => {
  const {start,listen,dir}=fixture(t);
  const seen=[], holds=new Map();
  let reject;
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req) raw+=chunk;
    const body=JSON.parse(raw), id=body.messages.at(-1).content;
    const account=req.headers.authorization.slice(-1);
    seen.push({id,account});
    const hold=holds.get(id);
    if(hold) {
      hold.started.resolve();
      await hold.release.promise;
    }
    if(reject) {
      const {headers,error}=reject;
      reject=null;
      res.writeHead(429,{'content-type':'application/json',...headers});
      return res.end(JSON.stringify({error}));
    }
    res.writeHead(200,{'content-type':'application/json'});
    res.end(JSON.stringify({model:body.model,choices:[{index:0,message:{role:'assistant',content:'ok'},finish_reason:'stop'}],
      usage:{prompt_tokens:20,completion_tokens:3,total_tokens:23}}));
  }));
  const login={email:'session@example.org',password:'local-fixture-token'};
  const {api,root}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const model='session-demo', account={group_ids:[1],concurrency:1};
  const patch=(path,body)=>api('/api/admin/'+path,body,token,200,'PATCH');
  const priority=(name,n)=>patch('channels/'+name+'/routing',{priority:n,weight:1});
  const channel=id=>id<=2?'west':'east';
  for(const [name,first,next] of [['west',1,2],['east',3,4]]) {
    await api('/api/admin/channels',{name,models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
      api_key:'fixture-'+first,account},token);
    const {account_ids}=await api('/api/admin/channels/'+name+'/keys',{keys:['fixture-'+next]},token);
    assert.deepEqual(account_ids,[next]);
    await patch('pool/accounts/'+next,account);
    await priority(name,1);
  }
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'token',input_price:1,output_price:2},token);
  const key=(await api('/api/keys',{route_group_id:1,name:'conversation'},token)).key;
  const pathChat='/v1/chat/completions';
  const body=id=>({model,messages:[{role:'user',content:id}],max_tokens:16});
  const send=(id,thread='shared')=>api(pathChat,body(id),key,200,'POST',{'x-request-id':id,'x-session-id':thread});
  const calls=id=>seen.filter(v=>v.id===id).map(v=>Number(v.account));
  const pause=ms=>new Promise(resolve=>setTimeout(resolve,ms));
  const hold=async id=>{
    const started=Promise.withResolvers(),release=Promise.withResolvers();
    holds.set(id,{started,release});
    const done=send(id);
    await Promise.race([started.promise,done.then(()=>assert.fail('upstream did not hold'))]);
    return async()=>{release.resolve();await done;};
  };
  await send('initial');
  const [primary]=calls('initial'), home=channel(primary), other=home==='west'?'east':'west';
  for(let i=0;i<12;i++)await send('repeat-'+i);
  assert.deepEqual(seen.map(v=>Number(v.account)),Array(13).fill(primary));
  const withDb=fn=>{
    const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
    try {return fn(db);} finally {db.close();}
  };
  const reserved=id=>withDb(db=>db.prepare('SELECT count(*) n FROM wallet_holds WHERE request_id=?').get(id).n);
  const release=await hold('holding');
  const queued=send('queued');
  await pause(180);
  assert.deepEqual(calls('queued'),[]);
  assert.equal(reserved('queued'),0);
  await release();
  await queued;
  assert.deepEqual(calls('queued'),[primary]);
  assert.equal(reserved('queued'),1);

  const free=await hold('full');
  const startWait=Date.now();
  await send('spill');
  assert.ok(Date.now()-startWait>=2800);
  assert.notEqual(calls('spill')[0],primary);
  assert.equal(channel(calls('spill')[0]),home);
  await free();
  await send('back');
  assert.deepEqual(calls('back'),[primary]);

  const resume=await hold('pause-window');
  const aborted=new AbortController();
  const cancelled=fetch(root+pathChat,{method:'POST',signal:aborted.signal,headers:{
    authorization:'Bearer '+key,'content-type':'application/json','x-request-id':'cancelled','x-session-id':'shared'
  },body:JSON.stringify(body('cancelled'))});
  await pause(150);
  aborted.abort();
  await assert.rejects(cancelled,{name:'AbortError'});
  const waiting=send('recheck');
  await pause(150);
  assert.deepEqual(calls('recheck'),[]);
  await patch('pool/accounts/'+primary,{paused:true});
  await resume();
  await waiting;
  assert.deepEqual(calls('cancelled'),[]);
  assert.equal(reserved('cancelled'),0);
  const [alternate]=calls('recheck');
  assert.notEqual(alternate,primary);
  assert.equal(channel(alternate),home);
  await patch('pool/accounts/'+primary,{paused:false});
  await send('kept');
  assert.deepEqual(calls('kept'),[alternate]);

  const before=Math.floor(Date.now()/1000);
  reject={headers:{'retry-after':'60'},error:{resets_in_seconds:7200}};
  await send('limited');
  assert.deepEqual(calls('limited'),[alternate,primary]);
  const row=async id=>(await api('/api/admin/pool/accounts/'+id,null,token)).account;
  const cooled=await row(alternate);
  assert.equal(cooled.schedulable,false);
  assert.equal(cooled.status,'active');
  assert.equal(cooled.status_label,'上游限流');
  assert.equal(cooled.upstream_limited,true);
  assert.equal(cooled.upstream_reason,'上游 HTTP 429');
  assert.ok(cooled.upstream_until>=before+60&&cooled.upstream_until<=Math.floor(Date.now()/1000)+60);
  const pool='/api/admin/pool';
  const filters={channel:home,pool_kind:'key',group_id:1,status:'upstream'};
  const scope=new URLSearchParams(filters);
  const limitedPage=()=>api(pool+'?view=dashboard&limit=1&'+scope,null,token);
  const page=await limitedPage();
  assert.equal(page.total,1);
  assert.deepEqual(page.accounts.map(a=>a.id),[alternate]);
  assert.equal(page.summary.totals.total,2);
  assert.equal(page.summary.totals.upstream,1);
  assert.equal(page.summary.channels.find(ch=>ch.channel===home).upstream,1);
  const counts=(await api(pool+'/summary?'+scope,null,token)).totals;
  assert.equal(counts.total,1);
  assert.equal(counts.active,1);
  assert.equal(counts.schedulable,0);
  assert.equal((await api(pool+'?'+scope+'&schedulable=true',null,token)).total,0);
  assert.equal((await api(pool+'?'+scope+'&schedulable=false',null,token)).total,1);
  const targets=await api(pool+'/preview',{filters},token);
  assert.deepEqual(targets.targets.map(a=>a.id),[alternate]);
  const allLimited=()=>api(pool+'/preview',{filters,ids_only:true},token);
  assert.deepEqual((await allLimited()).ids,[alternate]);
  const exported=await api(pool+'/export',{filters},token);
  assert.deepEqual(exported.accounts.map(a=>a.identity),[cooled.identity]);
  assert.equal((await api('/api/admin/pool?channel='+home+'&schedulable=true',null,token)).total,1);
  assert.equal((await api('/api/admin/usage?request_id=limited',null,token)).total,1);
  await send('cooling');
  assert.deepEqual(calls('cooling'),[primary]);
  withDb(db=>db.prepare('UPDATE accounts SET upstream_until=unixepoch()-1 WHERE id=?').run(alternate));
  const restored=await row(alternate);
  assert.equal(restored.schedulable,true);
  assert.equal(restored.upstream_limited,false);
  const expiredPage=await limitedPage();
  assert.equal(expiredPage.total,0);
  assert.equal(expiredPage.summary.totals.upstream,0);
  assert.deepEqual((await allLimited()).ids,[]);
  await send('recovered');
  assert.deepEqual(calls('recovered'),[primary]);
  await priority(other,2);
  await send('priority');
  assert.equal(channel(calls('priority')[0]),other);
  await priority(other,1);
  await send('still-bound');
  assert.deepEqual(calls('still-bound'),calls('priority'));

  // Both attempts start with the same two accounts available. The later
  // request cools the first request's backup while it is still on the wire.
  await priority(other,2);
  const releaseStale=await hold('stale');
  const [original]=calls('stale');
  const started=Math.floor(Date.now()/1000);
  reject={headers:{},error:{resets_in_seconds:71}};
  await send('overlap','separate-thread');
  assert.equal(calls('overlap').length,2);
  const [sibling,backup]=calls('overlap');
  assert.equal(channel(sibling),other);
  assert.notEqual(sibling,original);
  assert.equal(channel(backup),home);
  const reset=(await row(sibling)).upstream_until;
  assert.ok(reset>=started+71&&reset<=Math.floor(Date.now()/1000)+71);
  reject={headers:{},error:{}};
  await releaseStale();
  assert.equal(calls('stale').length,2);
  assert.equal(channel(calls('stale')[1]),home);
  const until=(await row(original)).upstream_until;
  assert.ok(until>=started+30&&until<=Math.floor(Date.now()/1000)+30);
  await send('settled');
  assert.deepEqual(calls('settled'),[calls('stale')[1]]);
});

test('cache switch subsidy preserves real usage, caps the net debit and survives concurrent settlement', async t => {
  const {start,listen,dir}=fixture(t);
  const attempts=new Map(), replies=new Map();
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req)raw+=chunk;
    const body=JSON.parse(raw),id=body.messages.at(-1).content;
    const {reject,read}=replies.get(id);
    const calls=attempts.get(id)||[];
    attempts.set(id,calls);
    calls.push(req.headers.authorization);
    if(reject&&calls.length===1){
      res.writeHead(reject,{'content-type':'application/json'});
      return res.end('{}');
    }
    const usage={prompt_tokens:12000,completion_tokens:100};
    if(read!==null)usage.prompt_tokens_details={cached_tokens:read};
    if(body.stream){
      res.writeHead(200,{'content-type':'text/event-stream'});
      const event=x=>'data: '+JSON.stringify(x)+'\n\n';
      return res.end(event({choices:[{index:0,delta:{content:'ok'},finish_reason:'stop'}]})+
        event({choices:[],usage})+'data: [DONE]\n\n');
    }
    res.writeHead(200,{'content-type':'application/json'});
    res.end(JSON.stringify({choices:[{message:{role:'assistant',content:'ok'},finish_reason:'stop'}],usage}));
  }));
  const login={email:'switch@example.org',password:'local-subsidy-fixture'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const model='subsidy-demo',config='/api/admin/pricing/cache-switch-subsidy';
  const get=()=>api(config,null,token);
  const save=(revision,per_request_usd,daily_budget_usd,status=200,protection={})=>api(config,
    {revision,per_request_usd,daily_budget_usd,...protection},token,status,'PUT');
  const group=await api('/api/admin/groups',{name:'paid',key_access:'public',billing_policy:'balance',rate_multiplier:0.5,concurrency_limit:12},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:5,notes:'fixture'},token);
  const account={group_ids:[group.id],concurrency:8};
  await api('/api/admin/channels',{name:'subsidy',models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
    api_key:'fixture-first',account},token);
  const {account_ids}=await api('/api/admin/channels/subsidy/keys',{keys:['fixture-second']},token);
  await api('/api/admin/pool/accounts/'+account_ids[0],account,token,200,'PATCH');
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'token',input_price:3,
    output_price:2,cache_read_price:1},token);
  const {key}=await api('/api/keys',{route_group_id:group.id,name:'subsidy',quota:4},token);
  const log=async id=>(await api('/api/admin/usage?request_id='+id,null,token)).logs[0];
  const send=async(thread,id,read,reject=0,{prefix=thread,stream=false,status=200}={})=>{
    const messages=[{role:'user',content:'private-'+prefix}];
    if(reject)messages.push({role:'assistant',content:'ok'},{role:'user',content:id});
    replies.set(messages.at(-1).content,{reject,read});
    await api('/v1/chat/completions',{model,messages,stream},key,status,'POST',{'x-request-id':id,'x-session-id':thread});
    if(status!==200)return;
    if(reject){
      const calls=attempts.get(id);
      assert.equal(calls.length,2);
      assert.notEqual(calls[0],calls[1]);
    }
    return log(id);
  };
  const warm=thread=>send(thread,'warm-'+thread,8000);
  const subsidy=row=>row.pricing_snapshot.cache_switch_subsidy??0;
  const close=(a,b)=>assert.ok(Math.abs(a-b)<1e-10,a+' vs '+b);
  const balance=async()=>(await api('/api/billing',null,token)).balance;
  const withDb=fn=>{
    const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
    try{return fn(db);}finally{db.close();}
  };
  const quota=()=>withDb(db=>db.prepare("SELECT used_quota FROM api_keys WHERE name='subsidy'").get().used_quota);
  await api(config,null,null,401);
  const defaults=await get();
  assert.deepEqual([defaults.enabled,defaults.min_margin_percent,defaults.max_profit_share_percent],[false,15,30]);
  await warm('off');
  assert.equal(subsidy(await send('off','disabled',2000,503)),0);
  for(const invalid of [-1,null,'1',1e-9])await save(0,invalid,1,400);
  for(const field of ['min_margin_percent','max_profit_share_percent']){
    for(const invalid of [-1,100.01,0.001,null,'10'])await save(0,0.01,1,400,{[field]:invalid});
  }
  const original=await save(0,0.01,1);
  assert.deepEqual([original.enabled,original.min_margin_percent,original.max_profit_share_percent],[true,15,30]);
  await save(0,1,1,409);
  const changeRate=rate_multiplier=>api('/api/admin/groups/'+group.id,{rate_multiplier},token,200,'PATCH');
  const accounts=withDb(db=>db.prepare("SELECT id FROM accounts WHERE channel='subsidy'").all().map(r=>r.id));
  const costRate=async rate_multiplier=>{
    for(const aid of accounts)await api('/api/admin/pool/accounts/'+aid,{rate_multiplier},token,200,'PATCH');
  };
  const switchCall=async name=>{
    await warm(name);
    return send(name,'switch-'+name,2000,503);
  };
  // A legacy 1x fallback would look profitable here. Only a confirmed
  // multiplier on the actual fallback account may unlock compensation.
  await changeRate(2);
  assert.equal(subsidy(await switchCall('unknown')),0);
  await costRate(0);
  assert.equal(subsidy(await switchCall('zero-cost')),0);
  await costRate(1);
  assert.equal(subsidy(await switchCall('confirmed')),0.00966);
  await changeRate(0.5);
  const spent=(await get()).spent_usd;
  assert.equal(subsidy(await switchCall('loss')),0);
  await costRate(0.5);
  assert.equal(subsidy(await switchCall('break-even')),0);
  await costRate(0.45);
  assert.equal(subsidy(await switchCall('below-margin')),0);
  assert.equal((await get()).spent_usd,spent);
  await costRate(0.4);
  const protectedRow=await switchCall('margin');
  close(protectedRow.account_cost,0.01288);
  assert.equal(subsidy(protectedRow),0.00094705);
  assert.ok((protectedRow.actual_cost-protectedRow.account_cost)/protectedRow.actual_cost>=0.15);
  await costRate(0.1);
  assert.equal(subsidy(await switchCall('profit-share')),0.003864);
  // The gift reduces cash revenue first. It must be spent just once even
  // when the remaining cash qualifies for a small discount.
  await warm('gift');
  await api('/api/admin/users/1/balance',{amount:0.01,notes:'fixture-grant'},token);
  withDb(db=>db.exec(`INSERT INTO wallet_grants(user_id,amount,remaining,model,expires_at,reason,ledger_id)
    SELECT 1,0.01,0.01,'subsidy-demo',unixepoch()+86400,'fixture',max(id) FROM credit_ledger WHERE user_id=1`));
  const gifted=await send('gift','with-gift',2000,503);
  const giftBill=(await api('/api/wallet?query=with-gift',null,token)).items[0];
  close(giftBill.gift_used,0.01);
  assert.equal(subsidy(gifted),0.000864);
  close(giftBill.paid-giftBill.gift_used,0.005236);
  // Reserve the original commission for protection, but pay the inviter
  // only on the actual, discounted debit.
  withDb(db=>db.exec(`INSERT INTO users(email,password_hash,aff_code) VALUES('inviter@example.org','mock','fixture-aff');
    UPDATE users SET inviter_id=(SELECT id FROM users WHERE aff_code='fixture-aff') WHERE id=1;
    INSERT INTO settings(key,value) VALUES('referral_consumption','{"enabled":true,"percent":10,"revision":1}')
      ON CONFLICT(key) DO UPDATE SET value=excluded.value`));
  const invited=await switchCall('invited');
  assert.equal(subsidy(invited),0.003381);
  close(withDb(db=>db.prepare("SELECT amount FROM credit_ledger WHERE idem_key=?").get('aff:usage:'+invited.id).amount),
    invited.actual_cost*0.1);
  withDb(db=>db.exec('UPDATE users SET inviter_id=NULL WHERE id=1'));
  const custom=await save(original.revision,0.01,1,200,{min_margin_percent:20.25,max_profit_share_percent:12.5});
  assert.deepEqual([custom.min_margin_percent,custom.max_profit_share_percent],[20.25,12.5]);
  assert.equal(subsidy(await switchCall('custom-share')),0.00161);
  const stopped=await save(custom.revision,0.01,1,200,{max_profit_share_percent:0});
  assert.equal(stopped.enabled,false);
  assert.equal(stopped.min_margin_percent,20.25);
  assert.equal(subsidy(await switchCall('no-share')),0);
  const fullRetention=await save(stopped.revision,0.01,1,200,{min_margin_percent:100,max_profit_share_percent:100});
  assert.equal(fullRetention.enabled,false);
  assert.equal(subsidy(await switchCall('full-retention')),0);
  assert.equal((await get()).spent_usd,stopped.spent_usd);
  const resetDay=()=>withDb(db=>db.exec("UPDATE settings SET value=json_set(value,'$.day',json_extract(value,'$.day')-86400) WHERE key='cache_switch_subsidy'"));
  resetDay();
  // Keep the original full-difference and budget cases, now with a
  // verified cost and enough headroom for the entire 0.006 difference.
  const enabled=await save(fullRetention.revision,0.01,0.015,200,{min_margin_percent:15,max_profit_share_percent:100});
  assert.equal(enabled.enabled,true);
  await warm('matched');
  const previous=await balance(),used=quota();
  const paid=await send('matched','paid',2000,503,{stream:true});
  const snap=paid.pricing_snapshot;
  assert.deepEqual([paid.input_tokens,snap.cache_read_tokens,snap.total_ctx,snap.cache_switch_tokens],[10000,2000,12000,6000]);
  close(paid.cost,0.0322);
  close(snap.before_subsidy_cost,0.0161);
  close(subsidy(paid),0.006);
  close(paid.actual_cost,0.0101);
  close(previous-await balance(),paid.actual_cost);
  close(quota()-used,paid.actual_cost);
  close(-paid.ledger_amount,paid.actual_cost);
  const bill=(await api('/api/wallet?query=paid',null,token)).items[0];
  close(bill.paid,paid.actual_cost);
  close(bill.cache_switch_subsidy,0.006);
  const mine=(await api('/api/usage?request_id=paid',null,token)).recent[0];
  assert.equal(subsidy(mine),0.006);
  assert.doesNotMatch(JSON.stringify(mine),/private-matched|switch_quote|upstream_account_id/);
  for(const path of ['/api/usage','/api/admin/usage']){
    const [fields,line]=(await api(path+'/export.csv?request_id=paid',null,token)).trim().split(/\r?\n/);
    assert.equal(Number(line.split(',')[fields.split(',').indexOf('cache_switch_subsidy')]),0.006);
  }
  assert.equal(subsidy(await send('matched','repeated',0,503)),0);
  await warm('missing');
  assert.equal(subsidy(await send('missing','no-read',null,503)),0);
  await warm('different');
  assert.equal(subsidy(await send('different','changed',0,503,{prefix:'edited'})),0);
  await warm('same');
  assert.equal(subsidy(await send('same','same-account',0)),0);
  assert.equal((await get()).spent_usd,0.006);
  const reduced=await save(enabled.revision,0.004,0.015);
  await warm('concurrent');
  const pair=await Promise.all(['fork-a','fork-b'].map(id=>send('concurrent',id,2000,503)));
  assert.deepEqual(pair.map(subsidy).sort(),[0,0.004]);
  for(const id of ['budget-a','budget-b','budget-c'])await warm(id);
  const charged=await Promise.all(['budget-a','budget-b','budget-c'].map(id=>send(id,id,2000,503)));
  assert.deepEqual(charged.map(subsidy).sort(),[0,0.001,0.004]);
  assert.equal((await get()).remaining_usd,0);
  const paused=await save(reduced.revision,0,0.001);
  assert.equal(paused.spent_usd,0.015);
  assert.equal(paused.remaining_usd,0);
  const restored=await save(paused.revision,0.01,0.02);
  assert.equal(restored.remaining_usd,0.005);
  // Fail the final insert after the subsidy and ledger writes. The frozen
  // metering event must survive and be safe to retry without a second debit.
  await warm('recover');
  const beforeRetry=await balance(),quotaBefore=quota();
  withDb(db=>db.exec(`CREATE TRIGGER fail_subsidy BEFORE INSERT ON usage_logs
    WHEN json_extract(NEW.pricing_snapshot,'$.request_id')='recover-once'
    BEGIN SELECT RAISE(ABORT,'fixture'); END`));
  await send('recover','recover-once',2000,503,{status:409});
  const pending=withDb(db=>db.prepare("SELECT id,state,payload FROM wallet_holds WHERE request_id='recover-once'").get());
  assert.equal(pending.state,'pending');
  assert.doesNotMatch(pending.payload,/private-recover/);
  assert.equal((await get()).spent_usd,0.015);
  close(await balance(),beforeRetry);
  close(quota(),quotaBefore);
  withDb(db=>db.exec('DROP TRIGGER fail_subsidy'));
  const retry=()=>api('/api/ops/funds/retry/'+pending.id,{},token);
  assert.deepEqual(await retry(),await retry());
  const recovered=await log('recover-once');
  assert.equal(subsidy(recovered),0.005);
  close(beforeRetry-await balance(),recovered.actual_cost);
  close(quota()-quotaBefore,recovered.actual_cost);
  assert.equal((await get()).spent_usd,0.02);
  // Move the fixture's last spend to the preceding budget day.
  resetDay();
  assert.equal((await get()).spent_usd,0);
  assert.equal((await get()).remaining_usd,0.02);
  await save(restored.revision,0.01,0.005);
  await warm('last');
  const last=await send('last','rate-limit',0,429);
  assert.equal(subsidy(last),0.005);
  assert.equal((await get()).spent_usd,0.005);
  assert.equal(subsidy(await send('last','follow',0)),0);
  await send('last','rate-limit',0,0,{status:409});
  assert.equal((await get()).spent_usd,0.005);
});

test('admin upstream cache, usage and CSV distinguish inventory, injected and unknown accounts', async t => {
  const {start,dir}=fixture(t);
  const login={email:'reports@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const email='reader@example.org', high='9007199254740993';
  const groups=[[0,null],[7,null],[high,null],[null,'0'],[null,'7'],[null,'8'],[null,high],
    [null,'-7'],[null,'-9223372036854775808'],[null,null]];
  const blank=['','  ','\t\r\n','\u3000\u00a0\ufeff\u0085'];
  const guarded=['-07','-9223372036854775809','-7+1','=1+2',' -07 '];
  const historical=[...guarded,'7',' 7 ','9'.repeat(80),'all','7+8&='];
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
  try {
    const uid=db.prepare(`INSERT INTO users(email,password_hash,group_id,aff_code,created_at)
      SELECT ?,password_hash,group_id,'reader',unixepoch() FROM users WHERE email=?`).run(email,login.email).lastInsertRowid;
    const add=db.prepare(`INSERT INTO usage_logs(user_id,channel,model,created_at,upstream_account_id,token_source,pricing_snapshot)
      VALUES(?,'shared','local',unixepoch(),?,'upstream',?)`);
    for (const [stock,injected] of groups) {
      const snap={total_ctx:100,cache_read_tokens:20};
      if (injected!==null) snap.injected_account_id=injected;
      add.run(uid,stock===high?BigInt(high):stock,JSON.stringify(snap));
    }
    add.run(uid,null,'{');
    add.run(uid,null,'{"injected_account_id":7}');
    for (const injected_account_id of blank) add.run(uid,null,JSON.stringify({injected_account_id}));
    const legacy=db.prepare(`INSERT INTO usage_logs(user_id,channel,created_at,pricing_snapshot)
      SELECT id,'legacy-csv',unixepoch(),? FROM users WHERE email=?`);
    for (const injected_account_id of historical) legacy.run(JSON.stringify({injected_account_id}),login.email);
  } finally { db.close(); }

  const usage='/api/admin/usage', cache=usage+'/cache/upstreams', scope='?channel=shared&end_reason=done';
  const get=path=>api(path,null,token);
  const {items}=await get(cache+scope);
  assert.equal(items.length,groups.length);
  const identity=row=>[row.upstream_account_id_str??row.upstream_account_id,row.injected_account_id];
  for (const [stock,injected] of groups) {
    const unknown=stock===null && injected===null;
    const filter=stock!==null?'account_id='+stock:unknown?'account_source=unknown':'injected_account_id='+injected;
    const query=scope+'&'+filter;
    const {items:filtered}=await get(cache+query);
    assert.equal(filtered.length,1,filter);
    const [row]=filtered;
    assert.deepEqual(items.filter(item=>identity(item)[0]===stock && item.injected_account_id===injected),filtered,filter);
    assert.deepEqual(identity(row),[stock,injected],filter);
    const count=unknown?3+blank.length:1;
    assert.deepEqual([row.requests,row.reported,row.cache_read_tokens,row.total_input_tokens],[count,1,20,100]);
    const {logs,total,totals}=await get(usage+query);
    assert.deepEqual([logs.length,total,totals.requests],[count,count,count],filter);
    for (const log of logs) {
      assert.deepEqual(identity(log),[stock,injected],filter);
      if (injected!==null) assert.equal(log.pricing_snapshot.injected_account_id,injected);
    }
    const [header,...rows]=(await get(usage+'/export.csv'+query)).trimEnd().split('\r\n');
    const fields=header.split(',');
    // Keep the original injected-account column in place when appending cache detail.
    assert.deepEqual(fields.slice(61),['injected_account_id','upstream_http_status','cache_read_price','cache_write_price',
      'cache_write_30m_tokens','cache_write_12h_tokens','cache_write_30m_price','cache_write_12h_price',
      'cache_write_unclassified_tokens','cache_write_ttl_valid']);
    assert.ok(fields.includes('upstream_account_id'));
    assert.equal(rows.length,count,filter);
    for (const line of rows) {
      const cells=line.split(',').map(cell=>cell.replace(/^"|"$/g,''));
      assert.equal(cells[fields.indexOf('upstream_account_id')],String(stock??''));
      assert.equal(cells[61],injected??'');
      assert.deepEqual(cells.slice(62),Array(9).fill(''));
      if (injected!==null) assert.ok(line.endsWith(','+injected+','.repeat(9)));
    }
  }
  const legacyCsv=await get(usage+'/export.csv?channel=legacy-csv');
  for (const raw of guarded) assert.ok(legacyCsv.includes(`,"'${raw}"${','.repeat(9)}\r\n`),raw);
  const legacyGroups=(await get(cache+'?channel=legacy-csv')).items;
  assert.deepEqual(legacyGroups.map(r=>r.injected_account_id).sort(),[...historical].sort());
  for (const raw of historical) {
    const query='?channel=legacy-csv&injected_account_id='+encodeURIComponent(raw);
    const {total,logs}=await get(usage+query);
    assert.equal(total,1,raw);
    assert.equal(logs[0].injected_account_id,raw);
    assert.equal((await get(usage+'/export.csv'+query)).split('\r\n')[1],legacyCsv.split('\r\n').find(line=>line.startsWith(logs[0].id+',')));
  }
  for (const raw of blank) await api(usage+'?injected_account_id='+encodeURIComponent(raw),null,token,400);
  await api(usage+'?account_id=0&injected_account_id=0',null,token,400);
  await api(cache+'?account_source=unknown&injected_account_id=7',null,token,400);
  const {token:reader}=await api('/api/login',{...login,email});
  await api(cache,null,reader,403);
  const own=await api('/api/usage?range=all',null,reader);
  assert.equal(own.recent.length,groups.length+2+blank.length);
  const privateData=/injected_account_id|upstream_account_id|9007199254740993/;
  assert.doesNotMatch(JSON.stringify(own),privateData);
  assert.doesNotMatch(await api('/api/usage/export.csv?range=all',null,reader),privateData);

  const traces='/api/ops/traces?channel=shared';
  await api(traces,null,reader,403);
  const expected=(await get(usage+'?channel=shared')).logs.map(identity);
  for (const [revision,profile,denied,canSee] of [
    [0,'support',[],false],[1,'engineer',[],true],[2,'operations',['services'],false],[3,'finance',[],false],
  ]) {
    await api('/api/ops/staff/'+own.recent[0].user_id,{profiles:[profile],denied,revision,reason:'trace fixture'},token,200,'PUT');
    const {items}=await api(traces,null,reader);
    assert.equal(items.length,expected.length);
    if (canSee) {
      assert.deepEqual(items.map(r=>[r.account_id_str??r.account_id,r.injected_account_id]),expected);
    } else {
      for (const row of items) for (const field of ['account_id','account_id_str','injected_account_id','attempts']) {
        assert.equal(Object.hasOwn(row,field),false,profile+' '+field);
      }
    }
  }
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
  const {key}=await post('/api/keys',{route_group_id:1,name:'consumer'});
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
  const {key}=await api('/api/keys',{route_group_id:1,name:'consumer'},token);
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
  await patch(pool+next,{expected_model_routes:subset,group_ids:[1],expected_group_ids:[]},409);
  assert.deepEqual((await account(next)).group_ids,[]);
  await patch(pool+first,{model_routes:{beta:'new-b'}});
  assert.deepEqual(await list(),['beta']);
  await patch(pool+last,{model_routes:{beta:'new-b'},status:'unchecked'});
  await patch(channels+'/west',{...edit,notes:'save again'});
  assert.deepEqual(await list(),edit.models);
  await patch(pool+last,{expected_model_routes:{beta:'new-b'},status:'active',group_ids:[1]},409);
  assert.equal((await account(last)).status,'unchecked');
  assert.deepEqual((await account(last)).group_ids,[]);
  const version=async()=>(await api('/api/admin/pool/options',null,token)).channels.find(ch=>ch.name==='west').model_version;
  const previous=await version();
  assert.ok(previous);
  await patch(channels+'/west',{...edit,models:[...edit.models,'another']});
  const bind={expected_model_routes:null,expected_group_ids:[],group_ids:[1],status:'active'};
  await patch(pool+last,{...bind,expected_model_version:previous},409);
  assert.equal((await account(last)).status,'unchecked');
  assert.deepEqual((await account(last)).group_ids,[]);
  await patch(pool+last,{...bind,expected_model_version:await version()});
  assert.equal((await account(last)).status,'active');
  assert.deepEqual((await account(last)).group_ids,[1]);
});

test('channel models and account editors reject stale resets, copies and batch assignments', async t => {
  const {start}=fixture(t);
  const login={email:'model-snapshots@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const channels='/api/admin/channels', pool='/api/admin/pool', west=channels+'/west';
  const patch=(path,body,code=200)=>api(path,body,token,code,'PATCH');
  const current=async()=>(await api(channels,null,token)).channels.find(c=>c.name==='west');
  const config={base_url:'http://127.0.0.1:1/v1',models:['alpha','beta']};
  await api(channels,{...config,name:'west'},token);
  await api(channels,{...config,name:'east'},token);
  const empty=await current();
  assert.ok(empty.key_version);
  await patch(west,{...config,notes:'empty channel',expected_key_version:empty.key_version});
  await patch(west,{...config,expected_key_version:empty.key_version},409);
  const emptyKeys=await current();
  const [id]=(await api(west+'/keys',{key:'demo-west'},token)).account_ids;
  const [other]=(await api(channels+'/east/keys',{key:'demo-east'},token)).account_ids;
  const path=pool+'/accounts/'+id;
  const account=async()=>(await api(path,null,token)).account;
  const loaded=await current();
  await patch(path,{model_routes:{alpha:'alpha'}});
  const selected=await account();
  assert.ok(selected.model_version);
  const edited={...config,notes:'edited'};
  const previous=await current();
  for (const model_map of ['alpha=\nalpha=remote','alpha=bad id\nalpha=remote',
    'alpha=old\nalpha=remote','alpha:one\n ALPHA :two']) {
    await patch(west,{...edited,model_map,expected_key_version:previous.key_version},400);
    const after=await current();
    assert.equal(after.key_version,previous.key_version);
    assert.deepEqual(after.config.model_map,previous.config.model_map);
    assert.deepEqual((await account()).model_routes,selected.model_routes);
    assert.deepEqual((await account()).group_ids,selected.group_ids);
  }
  for (const invalid of ['', 'invalid model', 'upstream*', 'a,b']) {
    await patch(west,{...edited,model_map:{alpha:invalid}},400);
    assert.deepEqual((await current()).config.model_map,{});
    assert.deepEqual((await account()).model_routes,{alpha:'alpha'});
  }
  for(const version of [empty.key_version,emptyKeys.key_version,loaded.key_version]) {
    await patch(west,{...edited,expected_key_version:version},409);
    assert.notEqual((await current()).config.notes,'edited');
    assert.deepEqual((await account()).model_routes,{alpha:'alpha'});
  }
  const fresh=await current();
  await patch(pool+'/accounts/'+other,{model_routes:{beta:'beta'}});
  await patch(west,{...edited,expected_key_version:fresh.key_version});
  assert.equal((await account()).model_routes,null);
  const stale={expected_model_routes:selected.model_routes,expected_model_version:selected.model_version,
    expected_group_ids:[],group_ids:[1]};
  await patch(path,stale,409);
  await api(path+'/duplicate',{...stale,identity:'stale-copy'},token,409);
  const ids=[id,other];
  const {targets}=await api(pool+'/preview',{ids,filters:{pool_kind:'key'}},token);
  const versions=Object.fromEntries(targets.map(t=>[t.id,t.version]));
  const alpha=()=>api('/api/admin/models/bindings?model=alpha',null,token);
  const original=await alpha();
  await patch(west,{...config,models:['alpha','beta','gamma']});
  const detach=version=>({account_id:id,model:'alpha',allowed:false,expected_model_routes:null,version});
  for (const version of [original.version,original.details_version]) {
    await patch('/api/admin/models/key',detach(version),409);
    assert.equal((await account()).model_routes,null);
  }
  const batch=await api(pool+'/bulk',{action:'edit',ids,pool_kind:'key',versions,changes:{group_ids:[1]}},token);
  assert.deepEqual(batch.results.map(r=>r.ok),[false,true]);
  assert.deepEqual((await account()).group_ids,[]);
  await patch('/api/admin/models/key',detach((await alpha()).version));
  assert.deepEqual((await account()).model_routes,{beta:'beta',gamma:'gamma'});
  await patch(path,{model_routes:null,paused:true});
  await patch(path,{paused:false,expected_model_routes:null,expected_model_version:selected.model_version,expected_group_ids:[]},409);
  assert.equal((await account()).paused,true);
  const updated=await account();
  await patch(path,{...stale,expected_model_routes:null,expected_model_version:updated.model_version});
  assert.deepEqual((await account()).group_ids,[1]);
  const models='/api/admin/models';
  const gamma=()=>api(models+'/bindings?model=gamma',null,token);
  const before=await gamma();
  assert.ok(before.details_version);
  assert.match(before.details_version,/^details-[a-f0-9]{64}$/);
  await patch(pool+'/accounts/'+other,{model_routes:{alpha:'alpha'}});
  const title={model:'gamma',original_model:'gamma',published:true,title:'Gamma',display_order:0,disabled_channels:[],
    revision:before.revision,version:before.details_version};
  await api(models,title,token,200,'PUT');
  const editing=await gamma();
  await patch(path,{model_routes:{alpha:'alpha'}});
  const rebind={...title,revision:editing.revision,route_changes:[{channel:'west',upstream:'other-gamma'}]};
  const currentDetails=(await gamma()).details_version;
  for(const version of [editing.version,editing.details_version,currentDetails,currentDetails.slice('details-'.length)])
    await api(models,{...rebind,version},token,409,'PUT');
  assert.deepEqual((await account()).model_routes,{alpha:'alpha'});
  await api(models,{...rebind,version:(await gamma()).version},token,200,'PUT');
  assert.equal((await account()).model_routes,null);
  const compatibility=await gamma();
  await api(models,{...title,title:'Legacy details',revision:compatibility.revision,
    version:compatibility.details_version.slice('details-'.length)},token,200,'PUT');
  const file=await api(pool+'/export',{ids:[id]},token);
  assert.equal(file.accounts[0].model_routes,null);
  await patch(path,{model_routes:{alpha:'alpha'}});
  const content=JSON.stringify(file);
  const preview=await api(pool+'/import/preview',{content,update_existing:true},token);
  assert.equal(preview.updated,1);
  assert.deepEqual((await account()).model_routes,{alpha:'alpha'});
  const imported=await api(pool+'/import',{content,update_existing:true},token);
  assert.equal(imported.updated,1);
  assert.equal((await account()).model_routes,null);
  // Inheriting accounts do not change when the channel's mappings change.
  const inherited=await current();
  const smaller={...config,models:['beta']};
  await patch(west,{...smaller,expected_key_version:inherited.key_version});
  await patch(west,{...config,notes:'stale',expected_key_version:inherited.key_version},409);
  const onlyBeta=await current();
  assert.deepEqual(onlyBeta.models,['beta']);
  const mapped={...smaller,model_map:{beta:'beta-v2'}};
  await patch(west,{...mapped,expected_key_version:onlyBeta.key_version});
  await patch(west,{...smaller,notes:'stale',expected_key_version:onlyBeta.key_version},409);
  const latest=await current();
  assert.deepEqual(latest.config.model_map,mapped.model_map);
  await patch(path,{temp_until:Math.floor(Date.now()/1000)+300});
  await patch(west,{...mapped,notes:'current',expected_key_version:latest.key_version});
  assert.equal((await current()).config.notes,'current');
});

test('empty channel group changes invalidate only its own editor version', async t => {
  const {start}=fixture(t);
  const login={email:'channel-empty@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const channels='/api/admin/channels';
  const config={base_url:'http://127.0.0.1:1/v1',models:['alpha','beta']};
  for(const name of ['west','east']) await api(channels,{...config,name},token);
  const read=async()=>Object.fromEntries((await api(channels,null,token)).channels.map(c=>[c.name,c]));
  const edit=(group_ids,expected_key_version,status=200)=>
    api(channels+'/west',{...config,group_ids,expected_key_version},token,status,'PATCH');
  await api(channels+'/east/routing',{priority:7,weight:2},token,200,'PATCH');
  let before=await read();
  const routing=await api(channels+'?view=routing',null,token);
  assert.deepEqual(routing.channels,Object.values(before).map(({name,priority,weight})=>({name,priority,weight})));
  // Two editors read west before either writes. A change on east is independent.
  const updateRoute=(name,body,status=200)=>api(channels+'/'+name+'/routing',body,token,status,'PATCH');
  const opening={expected_priority:0,expected_weight:1};
  await updateRoute('east',{priority:8,weight:2,expected_priority:7,expected_weight:2});
  await updateRoute('west',{priority:0,weight:0,...opening});
  await updateRoute('west',{priority:3,weight:1,...opening},409);
  await updateRoute('west',{priority:3,weight:0,expected_priority:1,expected_weight:0},409);
  const change={priority:4,weight:3};
  for(const body of [
    {},{weight:1},{priority:1},{priority:1,weight:null},{priority:'1',weight:2},
    {priority:1.5,weight:1},{priority:1,weight:false},{priority:1,weight:-1},{priority:1001,weight:0},
    {...change,expected_priority:0},{...change,expected_weight:0},
    {...change,expected_priority:0,expected_weight:'0'},
  ]) await updateRoute('west',body,400);
  const current=(await updateRoute('west',{priority:-1,weight:1,expected_priority:0,expected_weight:0})).routing;
  assert.deepEqual(current.west,{priority:-1,weight:1});
  assert.deepEqual(current.east,{priority:8,weight:2});
  assert.equal(before.west.group_ids,null);
  for(const groups of [[],[1]]) {
    await edit(groups,before.west.key_version);
    const after=await read();
    assert.notEqual(after.west.key_version,before.west.key_version);
    assert.equal(after.east.key_version,before.east.key_version);
    await edit([],before.west.key_version,409);
    assert.deepEqual((await read()).west.group_ids,groups);
    before=after;
  }
  const [id]=(await api(channels+'/west/keys',{key:'mock-key-west'},token)).account_ids;
  const account='/api/admin/pool/accounts/'+id;
  assert.deepEqual((await api(account,null,token)).account.group_ids,[1]);
  await api(account,{group_ids:[]},token,200,'PATCH');
  const keyVersion=(await read()).west.key_version;
  await edit([],keyVersion);
  await edit([1],keyVersion,409);
  assert.deepEqual((await api(account,null,token)).account.group_ids,[]);
  assert.deepEqual((await read()).west.group_ids,[]);
});

test('ordinary channel inventory uses the working API key despite legacy refresh metadata',async t=>{
  const {start,listen,dir}=fixture(t);
  const calls=[];
  const port=await listen(http.createServer(async(req,res)=>{
    let input='';
    for await (const chunk of req) input+=chunk;
    calls.push(JSON.parse(input).model);
    res.setHeader('content-type','application/json');
    res.end(JSON.stringify({choices:[{message:{content:'ok'},finish_reason:'stop'}]}));
  }));
  const login={email:'legacy-key@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const token=(await api('/api/login',login)).token, channels='/api/admin/channels', pool='/api/admin/pool';
  await api(channels,{name:'west',type:'openai',base_url:'http://127.0.0.1:'+port+'/v1',models:['classic']},token);
  const [id]=(await api(channels+'/west/keys',{key:'fixture-active'},token)).account_ids;
  const {DatabaseSync}=require('node:sqlite');
  const db=new DatabaseSync(path.join(dir,'fixture.db'));
  const check=async n=>{
    const report=await api(channels,null,token);
    const west=report.channels.find(c=>c.name==='west');
    const filters={channel:'west',pool_kind:'account',schedulable:true};
    assert.equal(west.pool.available,n);
    assert.deepEqual(west.available_models,n?['classic']:[]);
    const row=(await api(pool+'/accounts/'+id,null,token)).account;
    assert.equal(row.schedulable,!!n);
    assert.equal(row.can_duplicate,false);
    for(const view of ['page','dashboard']){
      const list=await api(pool+'?'+new URLSearchParams({...filters,view}),null,token);
      assert.equal(list.total,n);
      assert.equal(list.summary.totals.schedulable,n);
    }
    const selected=await api(pool+'/preview',{ids_only:true,filters},token);
    assert.deepEqual(selected.ids,n?[id]:[]);
  };
  try{
    for(const type of ['','oauth']){
      const update=(credentials,routes)=>db.prepare("UPDATE accounts SET account_type=?,secret=?,meta=? WHERE id=?")
        .run(type,JSON.stringify({refresh_token:'fixture-old',...credentials}),JSON.stringify({model_routes:routes}),id);
      update({api_key:'fixture-active'},{classic:'classic'});
      await check(1);
      const probe=await api(channels+'/west/test',{},token);
      assert.equal(probe.model,'classic');
      update({api_key:'fixture-active'},{classic:'retired'});
      await check(0);
      update({},null);
      await check(0);
      for(const api_key of [false,0,42,[],{},null,'']){
        update({api_key},null);
        await check(0);
        await api(channels+'/west/test',{model:'classic'},token,503);
      }
    }
    assert.deepEqual(calls,['classic','classic']);
  }finally{db.close();}
});

test('an OpenAI channel named gpt retains ordinary Key inventory and default probes', async t => {
  const {start,listen,dir}=fixture(t);
  const calls=[];
  const port=await listen(http.createServer(async(req,res)=>{
    let input='';
    for await (const part of req) input+=part;
    calls.push(JSON.parse(input).model);
    res.setHeader('content-type','application/json');
    res.end(JSON.stringify({choices:[{message:{content:'OK'},finish_reason:'stop'}]}));
  }));
  const login={email:'named-channel@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const root='/api/admin/channels', channel=root+'/gpt', pool='/api/admin/pool';
  await api(root,{name:'gpt',type:'openai',base_url:'http://127.0.0.1:'+port+'/v1',models:['classic'],api_key:'fixture-first'},token);
  const [id]=(await api(channel+'/keys',{key:'fixture-next'},token)).account_ids;
  const {DatabaseSync}=require('node:sqlite');
  const db=new DatabaseSync(path.join(dir,'fixture.db'));
  try {
    assert.equal(db.prepare("SELECT count(*) n FROM accounts WHERE account_type='apikey'").get().n,2);
    db.prepare("UPDATE accounts SET account_type='' WHERE id=?").run(id);
  } finally {db.close();}
  const entry=(await api(root,null,token)).channels.find(c=>c.name==='gpt');
  assert.equal(entry.type,'openai');
  assert.equal(entry.pool.available,2);
  assert.deepEqual(entry.available_models,['classic']);
  const option=(await api(pool+'/options',null,token)).channels.find(c=>c.name==='gpt');
  assert.equal(option.discoverable,true);
  assert.equal(option.channel_type,'openai');
  assert.deepEqual(option.pool_kinds,['key']);
  const filters={channel:'gpt',pool_kind:'key',schedulable:true};
  const query='?'+new URLSearchParams(filters);
  const list=await api(pool+query,null,token);
  assert.equal(list.total,2);
  for(const row of list.accounts) {
    assert.equal(row.channel_type,'openai');
    assert.equal(row.account_type,'apikey');
    assert.equal(row.can_map_models,true);
    assert.ok(row.model_version);
  }
  assert.equal((await api(pool+'/summary'+query,null,token)).totals.schedulable,2);
  assert.deepEqual((await api(pool+'/preview',{filters,ids_only:true},token)).ids,list.accounts.map(row=>row.id));
  assert.equal((await api(channel+'/test',{},token)).ok,true);
  assert.equal((await api(channel+'/test',{model:'classic'},token)).ok,true);
  const all=await api(root+'/health-check-all',{},token);
  assert.equal(all.results.find(r=>r.channel==='gpt').ok,true);
  assert.deepEqual(calls,['classic','classic','classic']);
  const file={channel:'gpt',content:'fixture-imported',setup_models:true};
  assert.equal((await api(pool+'/import/preview',file,token)).imported,1);
  const imported=await api(pool+'/import',file,token);
  assert.equal(imported.imported,1);
  const target=pool+'/accounts/'+imported.account_ids[0];
  const pending=(await api(target,null,token)).account;
  assert.equal(pending.status,'unchecked');
  assert.equal(pending.account_type,'apikey');
  assert.equal((await api(pool+query,null,token)).total,2);
  await api(target,{status:'active',expected_model_routes:null,expected_model_version:pending.model_version},token,200,'PATCH');
  assert.equal((await api(pool+query,null,token)).total,3);
  const record=pool+'/accounts/'+id;
  const detail=async()=>(await api(record,null,token)).account;
  const legacy=new DatabaseSync(path.join(dir,'fixture.db'));
  try{
    // A residual OAuth field does not change the configured channel protocol.
    for(const [oldToken,extra] of [['fixture-legacy',{}],['',{access_token:'fixture-legacy'}]]){
      legacy.prepare("UPDATE accounts SET account_type='',secret=?,token=?,status='active',meta='{}' WHERE id=?")
        .run(JSON.stringify({api_key:'fixture-next',...extra}),oldToken,id);
      const current=await detail();
      const guard={expected_model_routes:null,expected_model_version:current.model_version};
      assert.equal(current.channel_type,'openai');
      assert.equal(current.can_map_models,true);
      await api(record,{...guard,paused:true},token,200,'PATCH');
      await api(record,{...guard,note:'kept'},token,200,'PATCH');
      await api(record,{...guard,note:'lost',expected_model_version:'stale'},token,409,'PATCH');
      assert.equal((await detail()).note,'kept');
      assert.equal((await detail()).paused,true);
      legacy.prepare("UPDATE accounts SET status='unchecked',meta=? WHERE id=?").run('{"model_routes":{}}',id);
      await api(record,{status:'active'},token,400,'PATCH');
      const {targets}=await api(pool+'/preview',{ids:[id]},token);
      const result=await api(pool+'/bulk',{action:'edit',changes:{status:'active'},ids:[id],pool_kind:'key',
        versions:{[id]:targets[0].version}},token);
      assert.equal(result.results[0].ok,false);
      assert.equal((await detail()).status,'unchecked');
    }
    legacy.prepare("UPDATE accounts SET status='active',secret=?,token=NULL WHERE id=?").run('{"api_key":"fixture-next"}',id);
    // Empty historical account_type and the legacy integer switch must
    // survive both API copies and file updates on a channel named gpt.
    for(const value of [1,true,0,false]){
      const paused=!!value;
      legacy.prepare("UPDATE accounts SET account_type='',meta=? WHERE id=?").run(JSON.stringify({admin_paused:value}),id);
      const original=await detail();
      assert.equal(original.paused,paused);
      const exported=await api(pool+'/export',{ids:[id]},token);
      const filtered=await api(pool+'/export',{filters:{channel:'gpt',q:original.identity}},token);
      assert.equal(exported.accounts[0].paused,paused);
      assert.equal(filtered.accounts.find(a=>a.identity===original.identity).paused,paused);
      const copy=(await api(record+'/duplicate',{identity:'copy-'+value},token)).account;
      const update={content:JSON.stringify(exported),update_existing:true};
      assert.equal((await api(pool+'/import/preview',update,token)).updated,1);
      assert.equal((await detail()).paused,paused);
      assert.equal((await api(pool+'/import',update,token)).updated,1);
      for(const item of [copy,await detail()]){
        assert.equal(item.paused,paused);
        assert.equal(item.schedulable,!paused);
      }
    }
  }finally{legacy.close()}
});

test('stale pending activation cannot overwrite a probe failure or a concurrent pause',async t=>{
  const {start,listen}=fixture(t);
  const login={email:'pending-snapshot@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const ch='/api/admin/channels',pool='/api/admin/pool';
  let status = 200;
  const port=await listen(http.createServer((req,res)=>{
    req.resume();
    res.writeHead(status,{'Content-Type':'application/json'});
    res.end(JSON.stringify({error:{message:'mock'}}));
  }));
  await api(ch,{name:'west',base_url:'http://127.0.0.1:'+port+'/v1',models:['alpha','beta']},token);
  for(const [failure,state] of [[403,'cooldown'],[402,'exhausted'],['pause','unchecked'],[null,'active']]){
    const {account_ids:[id]}=await api(pool+'/import',{channel:'west',content:'fixture-activate-'+failure,setup_models:true},token);
    const path=pool+'/accounts/'+id;
    const row=async()=>(await api(path,null,token)).account;
    const initial=await row();
    assert.equal(initial.status,'unchecked');
    assert.equal(initial.paused,false);
    const patch={status:'active',group_ids:[1],model_routes:{alpha:'alpha'},
      expected_group_ids:initial.group_ids,expected_model_version:initial.model_version,
      expected_model_routes:initial.model_routes,expected_status:initial.status,expected_paused:initial.paused};
    if(failure==='pause')await api(path,{paused:true},token,200,'PATCH');
    else if(failure){
      status=failure;
      await api(path+'/test',{model:'alpha'},token);
    }
    const current=await row();
    assert.equal(current.status,failure?state:'unchecked');
    await api(path,patch,token,failure?409:200,'PATCH');
    const saved=await row();
    assert.equal(saved.status,state);
    assert.equal(saved.paused,failure==='pause');
    if(failure==='pause') {
      await api(path,{paused:false,expected_paused:false,note:'old window'},token,409,'PATCH');
      assert.equal((await row()).paused,true);
    }
    assert.deepEqual(saved.group_ids,failure?initial.group_ids:patch.group_ids);
    assert.deepEqual(saved.model_routes,failure?initial.model_routes:patch.model_routes);
  }
});

test('unchecked Keys require a matching model to activate through edits, detection or scan',async t=>{
  const {start,listen,dir}=fixture(t);
  const port=await listen(http.createServer((req,res)=>{
    res.setHeader('Content-Type','application/json');
    res.end(JSON.stringify({data:[{id:'remote'}]}));
  }));
  const credentials={email:'pending@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:credentials.email,ADMIN_PASSWORD:credentials.password});
  const {token}=await api('/api/login',credentials);
  const ch='/api/admin/channels',pool='/api/admin/pool';
  const config={name:'west',base_url:'http://127.0.0.1:'+port+'/v1',models:['alpha','beta'],model_map:{alpha:'remote'}};
  await api(ch,config,token);
  const file={channel:'west',pool_kind:'key',setup_models:true,
    content:JSON.stringify({accounts:[{},{},{alpha:'remote'},null,{beta:'beta'}].map((model_routes,i)=>
      ({identity:'pending-'+i,api_key:'fixture-'+i,model_routes}))})};
  const {account_ids:ids}=await api(pool+'/import',file,token);
  assert.equal(ids.length,5);
  const [empty,stale,mapped,inherit,missing]=ids;
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
  try{
    db.prepare('UPDATE accounts SET meta=? WHERE id=?').run(JSON.stringify({model_routes:{alpha:'old'}}),stale);
  }finally{db.close()}
  const accountPath=id=>pool+'/accounts/'+id;
  const row=async id=>(await api(accountPath(id),null,token)).account;
  const patch=(id,body,code=200)=>api(accountPath(id),body,token,code,'PATCH');
  for(const id of [empty,stale]){
    const before=await row(id);
    const expected={expected_model_version:before.model_version,expected_group_ids:before.group_ids,
      expected_model_routes:before.model_routes,group_ids:[1]};
    await patch(id,{...expected,status:'active'},400);
    assert.deepEqual((await row(id)).group_ids,before.group_ids);
    await patch(id,expected);
    assert.deepEqual((await row(id)).model_routes,before.model_routes);
    assert.equal((await row(id)).status,'unchecked');
    const preview=await api(accountPath(id)+'/models/detect',{preview:true},token);
    assert.deepEqual(preview.upstream_models,['remote']);
    await api(accountPath(id)+'/sync',{},token,400);
    await api(accountPath(id)+'/models/detect',{},token,400);
  }
  const batch=[empty,stale,mapped];
  const {targets}=await api(pool+'/preview',{ids:batch},token);
  const op=await api(pool+'/bulk',{action:'edit',ids:batch,changes:{status:'active'},pool_kind:'key',
    versions:Object.fromEntries(targets.map(t=>[t.id,t.version]))},token);
  assert.deepEqual(op.results.map(v=>v.ok),[false,false,true]);
  const scan=await api('/admin/scan?channel=west',{},token);
  assert.deepEqual(scan.result,{total:5,ok:2,failed:3});
  for(const id of [empty,stale,missing])assert.equal((await row(id)).status,'unchecked');
  for(const id of [mapped,inherit])assert.equal((await row(id)).status,'active');
  await patch(empty,{model_routes:{alpha:'remote'},status:'active'});
  await patch(stale,{model_routes:null,status:'active'});
  assert.equal((await row(empty)).status,'active');
  assert.equal((await row(stale)).status,'active');
});

test('native Messages probes discard success and failures after channel changes', async t => {
  const {start,listen,dir}=fixture(t);
  const login={email:'provider-check@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const auth=(await api('/api/login',login)).token;
  const ch='/api/admin/channels',pool='/api/admin/pool';
  const {DatabaseSync}=require('node:sqlite');
  let gate;
  const port=await listen(http.createServer(async(req,res)=>{
     req.resume();
     assert.equal(req.url,'/v1/messages');
     assert.equal(req.headers['x-api-key'],'fixture-west');
     const held=gate;
     held.started.resolve();
     await held.done.promise;
     res.setHeader('Content-Type','application/json');
     if(held.code===403){
       res.writeHead(403);res.end('{"error":{"message":"mock-denial"}}');
     }else res.end(JSON.stringify({type:'message',role:'assistant',content:[{type:'text',text:'fixture reply'}],stop_reason:'end_turn',usage:{input_tokens:1,output_tokens:1}}));
  }));
  const config={name:'west',type:'anthropic-messages',base_url:'https://127.0.0.1:'+port,models:['alpha']};
  const toggle=disabled=>api(ch+'/west/switch',{disabled},auth,200,'PATCH');
  const {channel}=await api(ch,{...config,api_key:'fixture-west'},auth);
  assert.equal(channel.disabled,true);
  assert.equal(channel.plugin_blocked,false);
  assert.equal(channel.chat_path,'/messages');
  assert.equal(channel.base_url,config.base_url+'/v1');
  // Only the isolated HTTP mock needs an exception to HTTPS configuration.
  const useMock=()=>{
    const db=new DatabaseSync(path.join(dir,'fixture.db'));
    try{db.prepare("UPDATE channels SET base_url=? WHERE name='west'").run('http://127.0.0.1:'+port+'/v1')}
    finally{db.close()}
  };
  useMock();
  await toggle(false);
  const [row]=(await api(pool+'?channel=west',null,auth)).accounts;
  const account=pool+'/accounts/'+row.id;
  const read=async()=>{
    const data=(await api(account,null,auth)).account;
    return {status:data.status,last_check:data.last_check,history:(await api(account+'/tests',null,auth)).history.length};
  };
  const before=await read();
  for(const [path,code] of [[account+'/test',200],[ch+'/health-check-all',200],[ch+'/health-check-all',403],[account+'/test',403]]){
    gate={code,started:Promise.withResolvers(),done:Promise.withResolvers()};
    const bulk=path.endsWith('/health-check-all');
    const reply=api(path,{},auth,bulk?200:409);
    try {
      await Promise.race([gate.started.promise,reply.then(()=>assert.fail('probe skipped the mock'))]);
      // Manual diagnostics allow offline channels. Change their endpoint instead.
      if(bulk) await toggle(true);
      else await api(ch+'/west',config,auth,200,'PATCH');
    } finally {gate.done.resolve();}
    const result=await reply;
    if(bulk){
      const report=result.results.find(c=>c.channel==='west');
      assert.equal(report.ok,false);
      assert.match(report.error,/变化/);
    }
    assert.deepEqual(await read(),before);
    if(bulk) await toggle(false);
    else useMock();
  }
});

test('channel probes stop at the first free Key and dashboard shares limits with offline stock', async t => {
  const {start,listen,dir}=fixture(t);
  const calls=[];
  const port=await listen(http.createServer(async (req,res)=>{
    let body='';
    for await(const chunk of req)body+=chunk;
    const {model}=JSON.parse(body);
    calls.push([req.headers.authorization,model]);
    res.setHeader('content-type','application/json');
    res.end(JSON.stringify({choices:[{message:{content:'OK'},finish_reason:'stop'}]}));
  }));
  const credentials={email:'probe-choice@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:credentials.email,ADMIN_PASSWORD:credentials.password});
  const {token}=await api('/api/login',credentials);
  const root='/api/admin/channels',west=root+'/west',pool='/api/admin/pool';
  const config={base_url:'http://127.0.0.1:'+port+'/v1',models:['alpha','beta','gamma','delta','epsilon']};
  await api(root,{...config,name:'west'},token);
  const [first,next,last,other]=(await api(west+'/keys',{key:'fixture-first,fixture-next,fixture-last,fixture-other'},token)).account_ids;
  const edit=(id,body)=>api(pool+'/accounts/'+id,body,token,200,'PATCH');
  await edit(first,{priority:1,quota_limit:1});
  await edit(next,{priority:2,model_routes:{alpha:'alpha'},base_rpm:1});
  await edit(last,{priority:3,model_routes:{alpha:'alpha'},base_rpm:1});
  await edit(other,{priority:4,model_routes:{delta:'delta',beta:'beta'}});
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
  try {
    db.prepare("INSERT INTO usage_logs(user_id,upstream_account_id,account_cost,created_at,model) VALUES(1,?,1,unixepoch(),'alpha')").run(first);
  }finally{db.close()}
  const dashboard=async(schedulable,count,stock)=>{
    const path=pool+'?view=dashboard&channel=west&schedulable='+schedulable;
    const data=await api(path,null,token);
    assert.equal(data.total,count);
    assert.equal(data.summary.totals.total,count);
    assert.equal(data.summary.totals.schedulable,schedulable?count:0);
    const full=data.channel_report.channels.find(ch=>ch.name==='west');
    assert.equal(full.pool.available,stock);
    const summary=(await api(root+'?view=stock',null,token)).channels.find(ch=>ch.name==='west');
    assert.deepEqual(summary,{name:full.name,model_count:full.models.length,disabled:full.disabled,pool:full.pool});
    if(data.accounts.some(a=>a.id===other))assert.deepEqual(data.accounts.find(a=>a.id===other).models,['beta','delta']);
  };
  await dashboard(true,3,3);
  await dashboard(false,1,3);
  const probe=(status=200)=>api(west+'/test',{},token,status);
  assert.equal((await probe()).model,'alpha');
  assert.equal((await probe()).model,'alpha');
  await probe(429);
  assert.deepEqual(calls,[['Bearer fixture-next','alpha'],['Bearer fixture-last','alpha']]);
  await edit(next,{paused:true});
  await edit(last,{paused:true});
  assert.equal((await probe()).model,'beta');
  await api(west+'/switch',{disabled:true},token,200,'PATCH');
  await dashboard(false,4,1);
  assert.equal((await probe()).model,'beta');
  assert.equal((await api(root+'/health-check-all',{},token)).results.find(ch=>ch.channel==='west').skipped,true);
  assert.equal(calls.length,4);
  await api(west+'/switch',{disabled:false},token,200,'PATCH');
  const ids=[first];
  const {targets}=await api(pool+'/preview',{ids},token);
  const versions={ [first]:targets[0].version };
  assert.equal((await api(pool+'/bulk',{action:'reset_quota',pool_kind:'key',ids,versions},token)).success,1);
  await dashboard(true,2,2);
  assert.equal((await probe()).model,'alpha');
  assert.deepEqual(calls.at(-1),['Bearer fixture-first','alpha']);
  // Channel order wins over Key priority. A busy beta must not probe gamma.
  await edit(first,{model_routes:{gamma:'gamma'}});
  await edit(other,{base_rpm:1});
  assert.equal((await probe()).model,'beta');
  await probe(429);
  assert.equal(calls.length,6);
  assert.deepEqual(calls.at(-1),['Bearer fixture-other','beta']);
  const busyHealth=(await api(root+'/health-check-all',{},token)).results.find(ch=>ch.channel==='west');
  assert.equal(busyHealth.ok,false);
  assert.equal(busyHealth.model,'beta');
  assert.equal(calls.length,6);

  await edit(other,{paused:true});
  assert.equal((await probe()).model,'gamma');
});

test('GPT reauthorization updates only the selected large account ID', async t => {
  const {start,listen,dir}=fixture(t);
  let email, revision=0;
  const port=await listen(http.createServer((req,res)=>{
    req.resume();
    res.setHeader('content-type','application/json');
    res.end(JSON.stringify({access_token:'fixture-'+(++revision),email,account_id:email,expires_in:3600}));
  }));
  const mock='http://127.0.0.1:'+port;
  const login={email:'account-ids@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password,
    BITAPI_GPT_BASE_URL:mock,BITAPI_GPT_BACKEND_URL:mock,BITAPI_GPT_AUTHORIZE_URL:mock+'/auth',
    BITAPI_GPT_TOKEN_URL:mock+'/token',BITAPI_GPT_MODELS:'mock-model'});
  const {token}=await api('/api/login',login);
  const pool='/api/admin/pool', root=pool+'/oauth/gpt/';
  const authorize=async (who,id,status=200)=>{
    email=who+'@example.org';
    const {session_id,auth_url}=await api(root+'start',{account_id:id},token);
    const params=new URL(auth_url).searchParams;
    const callback=new URL(params.get('redirect_uri'));
    callback.searchParams.set('state',params.get('state'));
    callback.searchParams.set('code',params.get('code_challenge'));
    return api(root+'finish',{session_id,callback_url:callback.href},token,status);
  };
  const low='9007199254740992', high='9007199254740993';
  const first=await authorize('first',null);
  assert.equal(first.action,'imported');
  assert.equal(first.account.channel_type,'gpt');
  const ordinaryId=await authorize('first',first.account.id);
  assert.equal(ordinaryId.action,'updated');
  assert.equal(ordinaryId.account.id,first.account.id);
  const {DatabaseSync}=require('node:sqlite');
  const db=new DatabaseSync(path.join(dir,'fixture.db'));
  try {db.prepare("UPDATE accounts SET id=? WHERE id=?").run(BigInt(low),first.account.id);}
  finally {db.close();}
  const second=await authorize('second');
  assert.equal(second.account.id_str,high);
  for (const [who,id] of [['second',high],['first',low]]) {
    const updated=await authorize(who,id);
    assert.equal(updated.action,'updated');
    assert.equal(updated.account.id_str,id);
  }
  await authorize('other',high,409);
  assert.equal((await api(pool+'?channel=gpt',null,token)).total,2);
  for(const id of [0,-1,1.5,'1','0'+high,'9223372036854775808']) {
    await api(root+'start',{account_id:id},token,400);
  }
});

test('pricing preserves adjacent large group IDs across save, preview, merge and model selection', async t => {
  const { start, dir } = fixture(t);
  const login = {email:'pricing-group@example.org',password:'pricing-group-local'};
  const {api} = await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token} = await api('/api/login', login);
  const low = '9007199254740992', high = '9007199254740993';
  const { DatabaseSync } = require('node:sqlite');
  const db = new DatabaseSync(path.join(dir,'fixture.db'));
  try {
    db.prepare('INSERT INTO groups(id,name) VALUES(?,?),(?,?)').run(BigInt(low),'lower',BigInt(high),'higher');
  } finally { db.close(); }
  const price = '/api/admin/pricing', model_pattern = 'precise-demo';
  const rule = {model_pattern, billing_mode:'token', output_price:7};
  await api('/api/admin/channels',{name:'local-price',base_url:'http://127.0.0.1:1/v1',models:[model_pattern]},token);
  for (const [group_id,input_price] of [[null,1],[low,2],[high,3]]) {
    await api(price, {...rule,group_id,input_price},token);
  }
  const {previous} = await api(price+'/preview',{rule:{...rule,group_id:high,input_price:4}},token);
  assert.equal(previous.group_id_str, high);
  assert.equal(previous.input_price, 3);
  const merged = await api(price+'/import',{pricing:[{model_pattern,group_id:high,notes:'only higher'}]},token);
  assert.equal(merged.imported, 1);
  for (const [gid,name,amount] of [[low,'lower',2],[high,'higher',3]]) {
    const {pricing} = await api(price+'?group_id='+gid, null, token);
    assert.equal(pricing.length,1);
    assert.equal(pricing[0].group_id_str,gid);
    assert.equal(pricing[0].input_price,amount);
    assert.equal(pricing[0].output_price,7);
    assert.equal(pricing[0].notes==='only higher',gid===high);
    const {group,models} = await api('/api/admin/models?group_id='+gid,null,token);
    assert.equal(group.id_str,gid);
    assert.equal(group.name,name);
    assert.equal(models.find(r=>r.model===model_pattern).price.group_id_str,gid);
  }
  const all = (await api(price,null,token)).pricing;
  assert.equal(all.find(r=>r.model_pattern===model_pattern && r.group_id==null).input_price,1);
  const history = '/api/admin/catalog/history?kind=price';
  const {changes} = await api(history,null,token);
  assert.equal(changes[0].before.group_id_str,high);
  assert.equal(changes[0].after.group_id_str,high);
  const cursor = '9223372036854775807';
  const archive = new DatabaseSync(path.join(dir,'fixture.db'));
  try {
    archive.prepare('UPDATE catalog_changes SET id=? WHERE id=?').run(BigInt(cursor),changes[0].id);
  } finally { archive.close(); }
  assert.equal((await api(history+'&limit=1',null,token)).changes[0].id_str,cursor);
  assert.equal((await api(history+'&before='+cursor,null,token)).changes[0].id,changes[1].id);
});

test('pool selections keep adjacent large IDs through preview, retry and execution', async t => {
  const {start,dir}=fixture(t);
  const login={email:'precise-account@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const channels='/api/admin/channels', pool='/api/admin/pool', preview=pool+'/preview';
  await api(channels,{name:'west',base_url:'http://127.0.0.1:1/v1',models:['alpha','beta']},token);
  const low='9007199254740992', high='9007199254740993';
  const {DatabaseSync}=require('node:sqlite');
  const db=new DatabaseSync(path.join(dir,'fixture.db'));
  try {
    db.prepare("INSERT INTO accounts(id,channel,identity,status,secret) VALUES(?,'west','other','active',?)")
      .run(BigInt(low),JSON.stringify({api_key:'fixture-left'}));
    db.prepare('INSERT INTO groups(id,name) VALUES(?,?),(?,?)').run(BigInt(low),'lower',BigInt(high),'higher');
  } finally {db.close();}
  const added=await api(channels+'/west/keys',{key:'fixture-right'},token);
  assert.deepEqual(added.account_ids_str,[high]);
  const account=id=>pool+'/accounts/'+id;
  const patch=(body)=>api(account(high),body,token,200,'PATCH');
  await patch({name:'target-only'});
  const list=await api(pool+'?channel=west',null,token);
  assert.deepEqual(list.accounts.map(a=>a.id_str),[high,low]);
  const filters={pool_kind:'key',channel:'west',q:'target-only'};
  const scope=await api(preview,{ids_only:true,filters},token);
  assert.deepEqual(scope.ids_str,[high]);
  assert.equal(scope.count,1);
  const ids=scope.ids_str;
  const batch=async()=>{
    const page=await api(preview,{ids,filters},token);
    assert.deepEqual(page.targets.map(row=>row.id_str),[high]);
    return {action:'pause',ids,pool_kind:'key',versions:{[high]:page.targets[0].version}};
  };
  const before=await batch();
  await patch({note:'newer'});
  const stale=await api(pool+'/bulk',before,token);
  assert.equal(stale.results[0].ok,false);
  assert.equal(stale.results[0].id_str,high);
  const fresh=await api(pool+'/bulk',await batch(),token);
  assert.equal(fresh.results[0].ok,true);
  assert.equal(fresh.results[0].id_str,high);
  for (const id of [low,high]) {
    const result=(await api(account(id),null,token)).account;
    assert.equal(result.id_str,id);
    assert.equal(result.paused,id===high);
  }
  const {details_version}=await api('/api/admin/models/bindings?model=alpha',null,token);
  await api('/api/admin/models/key',{account_id:high,model:'alpha',allowed:false,
    expected_model_routes:null,version:details_version},token,200,'PATCH');
  assert.deepEqual((await api(account(high),null,token)).account.models,['beta']);
  assert.deepEqual((await api(account(low),null,token)).account.models,['alpha','beta']);
  const channelBody={base_url:'http://127.0.0.1:1/v1',models:['alpha','beta'],group_ids:[low,high]};
  const edit=body=>api(channels+'/west',body,token,200,'PATCH');
  const saved=await edit({...channelBody,expected_group_ids:null});
  assert.deepEqual(saved.channel.group_ids_str,[low,high]);
  const board=await api(pool+'?view=dashboard&channel=west',null,token);
  const west=board.channel_report.channels.find(c=>c.name==='west');
  for(const row of [west,west.config,...board.accounts]) assert.deepEqual(row.group_ids_str,[low,high]);
  const options=await api(pool+'/options',null,token);
  assert.deepEqual(options.groups.filter(g=>g.id_str).map(g=>g.id_str),[low,high]);
  assert.deepEqual(options.channels.find(c=>c.name==='west').group_ids_str,[low,high]);
  await edit({...channelBody,expected_group_ids:west.config.group_ids_str});
  await api(channels+'/west',{...channelBody,expected_group_ids:[high]},token,409,'PATCH');
  const restricted=await patch({group_ids:[high],expected_group_ids:[low,high]});
  assert.deepEqual(restricted.account.group_ids_str,[high]);
  await patch({paused:false,expected_group_ids:restricted.account.group_ids_str});
  await api(account(high),{paused:true,expected_group_ids:[low]},token,409,'PATCH');
  const copied=await api(account(high)+'/duplicate',{identity:'copy',expected_group_ids:[high],group_ids:[low]},token);
  assert.deepEqual(copied.account.group_ids_str,[low]);
  const bulk=await api(pool+'/bulk',{...await batch(),action:'edit',changes:{group_ids:[low]}},token);
  assert.equal(bulk.results[0].ok,true);
  assert.deepEqual((await api(account(high),null,token)).account.group_ids_str,[low]);
  const matches=await api(preview,{ids_only:true,filters:{channel:'west',group_id:high}},token);
  assert.deepEqual(matches.ids_str,[low]);
  const file=await api(pool+'/export',{ids:[high]},token);
  assert.deepEqual(file.accounts[0].group_ids_str,[low]);
  const target=await api('/api/admin/models/options',{group_id:high,models:['alpha']},token);
  assert.equal(target.group.name,'higher');
  assert.equal(target.group.id_str,high);
  for(const bad of [['1'],[high,high],['0'+high],['9223372036854775808']]) {
    await api(account(high),{group_ids:bad},token,400,'PATCH');
  }
  for(const bad of ['1','0'+high,'9223372036854775808']) await api(preview,{ids:[bad]},token,400);
});

test('copies of historical static provider keys use a direct connection and preserve the source', async t => {
  const {start,dir}=fixture(t);
  const login={email:'static-copy@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const root='/api/admin/channels', accounts='/api/admin/pool/accounts/';
  await api(root,{name:'legacy',base_url:'http://127.0.0.1:1/v1',models:['alpha','beta']},token);
  const ids=(await api(root+'/legacy/keys',{keys:['fixture-first','fixture-second']},token)).account_ids;
  const {DatabaseSync}=require('node:sqlite');
  const db=new DatabaseSync(path.join(dir,'fixture.db'));
  const routes={alpha:'alpha'};
  try {
    db.exec("UPDATE channels SET type='mp-fixture' WHERE name='legacy'");
    for(const [i,id] of ids.entries()) {
      db.prepare("INSERT INTO pool_proxies(name,url,enabled) VALUES('fixture',?,?)").run('http://127.0.0.1:'+(i+1),i);
      db.prepare("UPDATE accounts SET proxy_id=?,meta=? WHERE id=?").run(i+1,JSON.stringify({model_routes:routes}),id);
    }
  } finally {db.close();}
  for (const [i,id] of ids.entries()) {
    const duplicate=accounts+id+'/duplicate';
    const body={identity:'copy-'+id,pool_kind:'key'};
    await api(duplicate,{...body,proxy_id:i+1},token,400);
    const copy=(await api(duplicate,body,token)).account;
    assert.equal(copy.proxy_id,null);
    assert.deepEqual(copy.model_routes,routes);
    const original=(await api(accounts+id,null,token)).account;
    assert.equal(original.can_duplicate,true);
    assert.equal(original.proxy_id,i+1);
    assert.deepEqual(original.model_routes,routes);
    const pool='/api/admin/pool';
    const file=await api(pool+'/export',{ids:[id]},token);
    assert.deepEqual(file.proxies,[]);
    const [entry]=file.accounts;
    assert.equal(entry.proxy_key,undefined);
    entry.identity='file-'+id;
    const bodyForFile=()=>({pool_kind:'key',content:JSON.stringify(file)});
    assert.equal((await api(pool+'/import/preview',bodyForFile(),token)).imported,1);
    const imported=await api(pool+'/import',bodyForFile(),token);
    assert.equal(imported.imported,1);
    const restored=(await api(accounts+imported.account_ids[0],null,token)).account;
    assert.equal(restored.proxy_id,null);
    assert.deepEqual(restored.model_routes,routes);
    entry.identity='rejected-'+id;
    entry.proxy_key='old';
    file.proxies.push({proxy_key:'old',name:'unused',host:'127.0.0.1',port:9000+i,protocol:'http'});
    const rejected=await api(pool+'/import',bodyForFile(),token);
    assert.equal(rejected.failed,1);
    assert.match(rejected.items[0].message,/直连/);
    assert.equal((await api(pool+'/options',null,token)).proxies.length,2);
    assert.equal((await api(accounts+id,null,token)).account.proxy_id,i+1);
  }
});

test('batch updates isolate one failed statement without changing other accounts or their history', async t=>{
  const {start,dir}=fixture(t);
  const login={email:'bulk-write@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const channels='/api/admin/channels', pool='/api/admin/pool';
  await api(channels,{name:'west',base_url:'http://127.0.0.1:1/v1',models:['alpha','beta']},token);
  const {account_ids:ids}=await api(channels+'/west/keys',{keys:['mock-first','mock-second','mock-third']},token);
  const {DatabaseSync}=require('node:sqlite');
  const db=new DatabaseSync(path.join(dir,'fixture.db'));
  const list=()=>api(pool+'?channel=west',null,token);
  const apply=async (action,changes={})=>{
    const p=await api(pool+'/preview',{ids},token);
    const versions=Object.fromEntries(p.targets.map(t=>[t.id,t.version]));
    return api(pool+'/bulk',{action,changes,pool_kind:'key',ids,versions},token);
  };
  try {
    db.exec(`UPDATE accounts SET meta='{"note":"unchanged","model_routes":{"alpha":"alpha"},"external":{"history":[1,2]}}';
    CREATE TRIGGER fail_one_update BEFORE UPDATE OF meta ON accounts
      WHEN OLD.id=${ids[1]} BEGIN SELECT RAISE(ABORT,'fixture'); END;`);
    const result=await apply('pause');
    assert.deepEqual(result.results.map(r=>[r.id,r.ok]),[[ids[0],true],[ids[1],false],[ids[2],true]]);
    const rows=(await list()).accounts;
    assert.equal(rows.length,3);
    for(const row of rows){
      assert.equal(row.paused,row.id!==ids[1]);
      assert.deepEqual(row.model_routes,{alpha:'alpha'});
      assert.equal(row.note,'unchanged');
    }
    db.exec('DROP TRIGGER fail_one_update');
    assert.equal((await apply('resume')).success,3);
    assert.equal((await apply('edit',{priority:13,group_ids:[1],note:'updated'})).success,3);
    const add=db.prepare("INSERT INTO usage_logs(user_id,upstream_account_id,account_cost,created_at) VALUES(1,?,0.1,unixepoch())");
    const resetIds=ids.map(id=>add.run(id).lastInsertRowid);
    assert.equal((await apply('reset_quota')).success,3);
    assert.equal((await apply('recover')).success,3);
    const after=db.prepare("SELECT id,meta,priority,status,quota_reset_log_id FROM accounts ORDER BY id").all();
    assert.deepEqual(after.map(a=>a.quota_reset_log_id),resetIds);
    for(const row of after){
      const meta=JSON.parse(row.meta);
      assert.equal(meta.admin_paused,false);
      assert.equal(meta.note,'updated');
      assert.deepEqual(meta.external.history,[1,2]);
      assert.equal(row.priority,13);
      assert.equal(row.status,'unchecked');
    }
    db.exec(`INSERT INTO pool_test_plans(account_id,model,interval_seconds,enabled,next_run)
        SELECT id,'alpha',300,0,0 FROM accounts;
      CREATE TRIGGER fail_one_delete BEFORE DELETE ON accounts
        WHEN OLD.id=${ids[1]} BEGIN SELECT RAISE(ABORT,'fixture'); END;`);
    const deleted=await apply('delete');
    assert.deepEqual(deleted.results.map(r=>[r.id,r.ok]),[[ids[0],true],[ids[1],false],[ids[2],true]]);
    assert.deepEqual(db.prepare("SELECT id FROM accounts").all().map(r=>r.id),[ids[1]]);
    assert.deepEqual(db.prepare("SELECT account_id FROM pool_test_plans").all().map(r=>r.account_id),[ids[1]]);
    assert.deepEqual(db.prepare("SELECT id FROM usage_logs ORDER BY id").all().map(r=>r.id),resetIds);
  } finally {db.close();}
});

test('native batch deletes respect child order, failed deletions and pending actions', async t => {
  const {start,dir}=fixture(t);
  const {DatabaseSync}=require('node:sqlite');
  const login={email:'batch-order@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const db=new DatabaseSync(path.join(dir,'fixture.db'));
  try {
    db.exec("INSERT INTO channels(name,type,base_url,models) VALUES('gpt','gpt','http://127.0.0.1:1/v1','[]') ON CONFLICT(name) DO NOTHING");
    const add=db.prepare("INSERT INTO accounts(id,identity,channel,status,secret,meta) VALUES(?,?,'gpt','unchecked',?,?)");
    for(let i=1;i<=4;i++) {
      add.run(i,'parent-'+i,'{"native":"fixture"}','{}');
      add.run(i+10,'shadow-'+i,'{}',JSON.stringify({parent_account_id:i}));
    }
    db.exec(`CREATE TRIGGER keep_child BEFORE DELETE ON accounts WHEN OLD.id=13
      BEGIN SELECT RAISE(ABORT,'keep this shadow'); END;
      INSERT INTO gpt_actions(request_id,account_id,admin_id,action,state,created_at,intent)
        VALUES('fixture-action',14,1,'reset','unknown',unixepoch(),'{}');`);
    const remove=async ids=>{
      const root='/api/admin/pool';
      const {targets}=await api(root+'/preview',{ids,filters:{pool_kind:'account'}},token);
      const versions=Object.fromEntries(targets.map(t=>[t.id,t.version]));
      const r=await api(root+'/bulk',{action:'delete',ids,pool_kind:'account',versions},token);
      assert.deepEqual(r.results.map(t=>t.id),ids);
      return r.results.map(t=>t.ok);
    };
    const remaining=()=>db.prepare("SELECT id FROM accounts WHERE channel='gpt' ORDER BY id").all().map(r=>r.id);
    assert.deepEqual(await remove([11,1,2,12,13,3,14,4]),[true,true,false,true,false,false,false,false]);
    assert.deepEqual(remaining(),[2,3,4,13,14]);
    db.exec("DROP TRIGGER keep_child; UPDATE gpt_actions SET state='acknowledged' WHERE request_id='fixture-action'");
    assert.deepEqual(await remove([2,13,3,14,4]),[true,true,true,true,true]);
    assert.deepEqual(remaining(),[]);
  } finally {db.close();}
});

test('native batch deletes rebuild once per committed chunk and roll back failed rebuilds', async t => {
  const {start,dir}=fixture(t);
  const {DatabaseSync}=require('node:sqlite');
  const login={email:'batch-native@example.org',password:'local-fixture-test'};
  const env={AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password};
  const initial=await start(env);
  await initial.stop();
  const database=()=>new DatabaseSync(path.join(dir,'fixture.db'));
  const db=database();
  try {
    db.exec("BEGIN; INSERT INTO channels(name,type,base_url,models) VALUES('gpt','gpt','http://127.0.0.1:1/v1','[]') ON CONFLICT(name) DO NOTHING;");
    const add=db.prepare("INSERT INTO accounts(identity,channel,status,secret,meta) VALUES(?,'gpt','unchecked',?,?)");
    for(let i=1;i<=36;i++) add.run('fixture-'+i,JSON.stringify({native:'mock-'+i}),JSON.stringify({pool_gpt_manifest:{models:['m'+i]}}));
    add.run('fixture-shadow','{}',JSON.stringify({parent_account_id:2,gpt_settings:{model_whitelist:['special']}}));
    db.exec(`CREATE TABLE fixture_rebuilds(n INTEGER NOT NULL);
      CREATE TRIGGER count_refresh AFTER UPDATE OF models ON channels WHEN new.name='gpt'
      BEGIN INSERT INTO fixture_rebuilds(n) VALUES(1); END;
      CREATE TRIGGER fail_refresh BEFORE UPDATE OF models ON channels
      WHEN new.name='gpt' AND (SELECT count(*) FROM fixture_rebuilds)>=2
      BEGIN SELECT RAISE(ABORT,'fixture rebuild failed'); END;
      COMMIT;`);
  } finally { db.close(); }
  const {api,stop}=await start(env);
  const {token}=await api('/api/login',login);
  const remove=async ids=>{
    const {targets}=await api('/api/admin/pool/preview',{ids,filters:{pool_kind:'account'}},token);
    const versions=Object.fromEntries(targets.map(t=>[t.id,t.version]));
    if(ids.includes(7)) versions[7]='stale';
    return api('/api/admin/pool/bulk',{action:'delete',ids,pool_kind:'account',versions},token);
  };
  const first=await remove(Array.from({length:34},(_,i)=>i+1));
  assert.equal(first.success,32);
  assert.deepEqual(first.results.filter(t=>!t.ok).map(t=>t.id),[2,7]);
  const last=await remove([35,36]);
  assert.equal(last.success,0);
  assert.deepEqual(last.results.filter(t=>!t.ok).map(t=>t.id),[35,36]);
  await stop();
  const result=database();
  try {
    assert.equal(result.prepare("SELECT count(*) n FROM fixture_rebuilds").get().n,2);
    assert.deepEqual(result.prepare("SELECT id FROM accounts WHERE channel='gpt' ORDER BY id").all().map(r=>r.id),[2,7,35,36,37]);
    const models=JSON.parse(result.prepare("SELECT models FROM channels WHERE name='gpt'").get().models);
    assert.deepEqual(models.sort(),['m2','m35','m36','m7','special']);
  } finally { result.close(); }
});

async function setModelAvailability(api, token, model, {published=true,disabled_channels=[]}={}) {
  const root='/api/admin/models';
  const {revision,details_version}=await api(root+'/bindings?model='+encodeURIComponent(model),null,token);
  await api(root,{model,original_model:model,revision,version:details_version,
    published,disabled_channels,display_order:0},token,200,'PUT');
}

test('Key imports reject a changed destination and allow concurrent additions', async t=>{
  const {start}=fixture(t);
  const login={email:'import-version@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const auth=(await api('/api/login',login)).token;
  const ch='/api/admin/channels',pool='/api/admin/pool';
  const config={name:'west',base_url:'http://127.0.0.1:1/v1',models:['alpha','beta']};
  const first=await api(ch,config,auth);
  const current=async()=>(await api(ch,null,auth)).channels.find(c=>c.name==='west');
  assert.ok(first.channel.import_version);
  assert.equal((await current()).import_version,first.channel.import_version);
  const send=(version,key,status=200)=>api(ch+'/west/keys?expected_import_version='+version,{key},auth,status);
  for(const patch of [
    {base_url:'http://127.0.0.1:1/v2'}, {chat_path:'/responses'}, {headers:{'X-Example':'new'}},
    {model_map:{alpha:'vendor-a'}}, {group_ids:[1]},
  ]){
    const version=(await current()).import_version;
    Object.assign(config,patch);
    await api(ch+'/west',config,auth,200,'PATCH');
    const next=await current();
    assert.notEqual(next.import_version,version);
    await send(version,'fixture-stale',409);
    assert.equal((await api(pool+'?channel=west',null,auth)).total,0);
  }
  const version=(await current()).import_version;
  assert.equal((await send(version,'fixture-first')).imported,1);
  assert.equal((await send(version,'fixture-second')).imported,1);
  assert.equal((await send(version,'fixture-first')).skipped,1);
  assert.equal((await api(pool+'?channel=west',null,auth)).total,2);
});

test('historical Key metadata accepts null on catalog, account, batch and report writes', async t=>{
  const {start,dir}=fixture(t);
  const login={email:'history-null@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const pool='/api/admin/pool',root='/api/admin/models';
  await api('/api/admin/channels',{name:'west',base_url:'http://127.0.0.1:1/v1',
    models:['alpha'],api_key:'fixture-key'},token);
  const {id,identity}=(await api(pool+'?channel=west',null,token)).accounts[0];
  const pathForAccount=pool+'/accounts/'+id;
  const read=async()=>(await api(pathForAccount,null,token)).account;
  const {DatabaseSync}=require('node:sqlite');
  const db=new DatabaseSync(path.join(dir,'fixture.db'));
  try{
    const set=db.prepare('UPDATE accounts SET meta=? WHERE id=?');
    for(const raw of [null,'{}','null']){
      set.run(raw,id);
      const {version}=await api(root+'/bindings?model=alpha',null,token);
      await api(root+'/key',{account_id:id,model:'alpha',allowed:false,expected_model_routes:null,version},token,200,'PATCH');
      const row=await read();
      assert.deepEqual(row.model_routes,{});
      assert.deepEqual(row.models,[]);
      assert.deepEqual(row.test_models??row.models,[]);
      assert.equal(row.schedulable,false);
      set.run(raw,id);
      await api(pathForAccount,{note:'edit',model_routes:{alpha:'alpha'},expected_model_routes:null},token,200,'PATCH');
      assert.deepEqual((await read()).model_routes,{alpha:'alpha'});
      set.run(raw,id);
      const {targets}=await api(pool+'/preview',{ids:[id]},token);
      const result=await api(pool+'/bulk',{ids:[id],versions:{[id]:targets[0].version},action:'pause'},token);
      assert.equal(result.success,1);
      assert.equal((await read()).paused,true);
      set.run(raw,id);
      await api('/admin/accounts',{channel:'west',identity,secret:{api_key:'fixture-rotated'},meta:{model_routes:{alpha:'alpha'}}},token);
      assert.deepEqual((await read()).model_routes,{alpha:'alpha'});
    }
  }finally{db.close();}
});

test('test plan saves reject stale changes and preserve the replacement schedule', async t=>{
  const {start}=fixture(t);
  const login={email:'schedule@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  await api('/api/admin/channels',{name:'west',base_url:'http://127.0.0.1:1/v1',
    models:['alpha','beta'],api_key:'fixture-schedule'},token);
  const id=(await api('/api/admin/pool?channel=west',null,token)).accounts[0].id;
  const root='/api/admin/pool/accounts/'+id;
  const read=()=>api(root+'/tests',null,token);
  const save=(body,code=200)=>api(root+'/plan',body,token,code,'PUT');
  const original={enabled:true,model:'alpha',interval_seconds:1800};
  const next={enabled:true,model:'beta',interval_seconds:3600};
  await save({...original,expected_plan:null});
  const first=await read();
  await save({...next,expected_plan:null},409);
  await save({...next,expected_plan:first.plan});
  const current=await read();
  await save({...original,enabled:false,expected_plan:first.plan},409);
  await save({...next,interval_seconds:300,expected_plan:first.plan},409);
  assert.deepEqual(await read(),current);
  await save({enabled:false,expected_plan:current.plan});
  const stopped=await read();
  assert.equal(stopped.plan.enabled,0);
  assert.deepEqual(stopped,{...current,plan:{...current.plan,enabled:0}});
  await save({...next,expected_plan:current.plan},409);
  assert.deepEqual(await read(),stopped);
});

test('channel resets discard in-flight key checks even when timestamps have not changed', async t => {
  const {start,listen,dir}=fixture(t);
  let gate;
  const port=await listen(http.createServer(async (req,res)=>{
    for await (const _ of req) { /* drain request */ }
    const current=gate;
    current.started.resolve();
    await current.finish.promise;
    res.statusCode=current.code??200;
    res.setHeader('content-type','application/json');
    res.end(JSON.stringify(req.method==='GET' ? {data:(current.models??['alpha','beta']).map(id=>({id}))}
      : {choices:[{message:{role:'assistant',content:'ok'},finish_reason:'stop'}]}));
  }));
  const login={email:'checks@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const root='/api/admin/channels', west=root+'/west';
  const config={name:'west',base_url:'http://127.0.0.1:'+port+'/v1',models:['alpha','beta']};
  await api(root,config,token);
  const [id]=(await api(west+'/keys',{key:'demo-detect'},token)).account_ids;
  const account='/api/admin/pool/accounts/'+id;
  const {DatabaseSync}=require('node:sqlite');
  const db=new DatabaseSync(path.join(dir,'fixture.db'));
  try {
    const state=()=>db.prepare("SELECT status,updated_at,json_extract(meta,'$.detected_models') detected FROM accounts WHERE id=?").get(id);
    for(const action of ['models/detect','sync','scan','test']) {
      await api(account,{status:'unchecked',model_routes:{alpha:'alpha'}},token,200,'PATCH');
      const before=state();
      gate={started:Promise.withResolvers(),finish:Promise.withResolvers()};
      const pending=action==='scan' ? api('/admin/scan?channel=west',{},token)
        : api(account+'/'+action,{},token,409);
      try {
        await Promise.race([gate.started.promise,pending.then(()=>assert.fail('probe did not reach mock upstream'))]);
        await api(west,{...config,notes:action},token,200,'PATCH');
        // Deterministically reproduce two writes in a single clock tick.
        db.prepare('UPDATE accounts SET updated_at=? WHERE id=?').run(before.updated_at,id);
      } finally { gate.finish.resolve(); }
      const response=await pending;
      if(action==='scan') assert.deepEqual(response.result,{total:1,ok:0,failed:1});
      assert.deepEqual(state(),before);
      assert.equal((await api(account,null,token)).account.model_routes,null);
    }
    const synced=await api(account+'/sync',{},token);
    assert.equal(synced.account.status,'active');
    assert.deepEqual(synced.account.models,config.models);
    // A note edit can re-encode a legacy json_patch object in sorted order.
    db.prepare("UPDATE accounts SET meta=? WHERE id=?").run(JSON.stringify({model_routes:{beta:'beta',alpha:'alpha'}}),id);
    const version=async()=>(await api(root,null,token)).channels.find(c=>c.name==='west').key_version;
    const history=async()=>(await api(account+'/tests',null,token)).history;
    for(const edit of [{note:'review'},{model_routes:{alpha:'alpha'}}]){
      const changed=!!edit.model_routes;
      const before=await version(),count=(await history()).length;
      gate={started:Promise.withResolvers(),finish:Promise.withResolvers()};
      const pending=api(account+'/test',{model:'alpha'},token,changed?409:200);
      try{
        await Promise.race([gate.started.promise,pending.then(()=>assert.fail('no in-flight test'))]);
        await api(account,edit,token,200,'PATCH');
      }finally{gate.finish.resolve()}
      const result=await pending;
      if(!changed)assert.equal(result.ok,true);
      assert.equal((await version())!==before,changed);
      assert.equal((await history()).length,count+Number(!changed));
      assert.equal((await api(account,null,token)).account.note,'review');
    }
    // Overlapping detections on an already-active Key do not change status.
    // Even identical responses must not let a later writer replace the winner.
    for(const meta of ['{}',null,'null'])for(const action of ['models/detect','sync','scan']) {
      db.prepare("UPDATE accounts SET meta=? WHERE id=?").run(meta,id);
      const late=gate={started:Promise.withResolvers(),finish:Promise.withResolvers(),models:action==='sync'?['beta']:['alpha']};
      const pending=action==='scan'?api('/admin/scan?channel=west',{},token):api(account+'/'+action,{},token,409);
      let saved;
      try {
        await Promise.race([late.started.promise,pending.then(()=>assert.fail('no overlapping request'))]);
        gate={started:Promise.withResolvers(),finish:Promise.withResolvers(),models:['beta']};
        gate.finish.resolve();
        const previous=state();
        await api(account+'/models/detect',{preview:true},token);
        assert.deepEqual(state(),previous);
        await api(account+'/models/detect',{},token);
        saved=state();
        assert.deepEqual(JSON.parse(saved.detected).models.map(m=>m.id),['beta']);
        assert.ok(JSON.parse(saved.detected).revision);
      } finally { late.finish.resolve(); }
      const response=await pending;
      if(action==='scan') assert.deepEqual(response.result,{total:1,ok:0,failed:1});
      assert.deepEqual(state(),saved);
    }
    for(const bulk of [false,true]) {
      await api(account,{status:'active',model_routes:{beta:'beta'}},token,200,'PATCH');
      const before=(await api(account,null,token)).account;
      gate={started:Promise.withResolvers(),finish:Promise.withResolvers(),code:bulk?402:403};
      const pending=bulk?api(root+'/health-check-all',{},token):api(west+'/test',{},token,409);
      try {
        await Promise.race([gate.started.promise,pending.then(()=>assert.fail('channel did not reach mock upstream'))]);
        await api(west,{...config,models:['alpha']},token,200,'PATCH');
      } finally { gate.finish.resolve(); }
      const result=await pending;
      if(bulk) {
        const westResult=result.results.find(c=>c.channel==='west');
        assert.equal(westResult.model,'beta');
        assert.match(westResult.error,/已变化/);
      }
      const after=(await api(account,null,token)).account;
      for(const field of ['status','last_check','last_error']) assert.equal(after[field],before[field]);
      assert.deepEqual(after.models,['alpha']);
      await api(west,config,token,200,'PATCH');
    }
    // A cosmetic edit may cross the timestamp boundary. Conversely a pause
    // or expiry can take effect without changing that timestamp at all.
    for (const change of ['note','temp_until','account_expires_at','auto_pause_on_expired']) {
      const before=await history(), original=state(), note=change==='note';
      const row=(await api(account,null,token)).account;
      gate={started:Promise.withResolvers(),finish:Promise.withResolvers(),code:note?200:403};
      const pending=api(account+'/test',{model:'alpha'},token,note?200:409);
      const at=Math.floor(Date.now()/1000);
      const values={note:'note during probe',temp_until:at+600,account_expires_at:at-60,auto_pause_on_expired:!row.auto_pause_on_expired};
      try {
        await Promise.race([gate.started.promise,pending.then(()=>assert.fail('expected pending account test'))]);
        await api(account,{[change]:values[change]},token,200,'PATCH');
        db.prepare('UPDATE accounts SET updated_at=? WHERE id=?').run(original.updated_at+(note?5:0),id);
      } finally { gate.finish.resolve(); }
      await pending;
      if(note)assert.equal((await history()).length,before.length+1);
      else {
        assert.deepEqual(await history(),before);
        assert.equal(state().status,original.status);
        await api(account,{[change]:change==='auto_pause_on_expired'?!values[change]:0},token,200,'PATCH');
      }
    }

    const publish=options=>setModelAvailability(api,token,'alpha',options);
    for(const [mode,change] of [
      ['channel',{param_override:{temperature:0.2}}],
      ['bulk',{timeout:12}],
      ['account',{disabled_channels:['west']}],
      ['bulk',{published:false}],
    ]) {
      const before=(await api(account,null,token)).account, original=await history();
      assert.equal(before.status,'active');
      assert.equal(before.model_routes,null);
      gate={started:Promise.withResolvers(),finish:Promise.withResolvers(),code:mode==='bulk'?402:403};
      const pending=mode==='bulk'?api(root+'/health-check-all',{},token)
        :api((mode==='account'?account:west)+'/test',{model:'alpha'},token,409);
      const policy='published' in change || 'disabled_channels' in change;
      try {
        await Promise.race([gate.started.promise,pending.then(()=>assert.fail('expected pending probe'))]);
        if(policy) await publish(change);
        else await api(west,{...config,...change},token,200,'PATCH');
      } finally { gate.finish.resolve(); }
      const result=await pending;
      if(mode==='bulk') assert.match(result.results.find(c=>c.channel==='west').error,/已变化/);
      const after=(await api(account,null,token)).account;
      for(const field of ['status','last_check','last_error']) assert.equal(after[field],before[field]);
      assert.deepEqual(await history(),original);
      gate.code=200;
      assert.equal((await api(west+'/test',{model:'beta'},token)).ok,true);
      if(policy) await publish();
      else await api(west,config,token,200,'PATCH');
    }
  } finally { db.close(); }
});

async function meterStoreFixture(start,dir,listen,mode) {
  const {randomBytes}=require('node:crypto');
  const token=randomBytes(32).toString('hex'),key=randomBytes(32).toString('base64url')+'=';
  const folder=path.join(dir,'meter-store'),file=path.join(folder,'remote.db');
  fs.mkdirSync(folder);
  const init=require('node:child_process').spawnSync(binary,['--init-meter-store'],{
    cwd:folder,windowsHide:true,encoding:'utf8',timeout:15000,
    env:{BITAPI_METER_STORE_DB:file,SYSTEMROOT:process.env.SYSTEMROOT,WINDIR:process.env.WINDIR},
  });
  assert.equal(init.status,0,init.stderr);
  let server,bind='127.0.0.1:0';
  async function launch(){
    server=await start({BITAPI_METER_STORE_BIND:bind,BITAPI_METER_STORE_DB:file,
      BITAPI_METER_REMOTE_TOKEN:token},{meterStore:true});
    bind=new URL(server.root).host;
  }
  await launch();
  const options={BITAPI_METER_REMOTE_URL:server.root,BITAPI_METER_REMOTE_TOKEN:token,BITAPI_METER_REMOTE_KEY:key};
  const history=[];
  let heldUpload,recovering=false,allowSeal=false,probesLeft=0;
  if(mode==='absent' || mode==='list-down' || mode==='admission'){
    // Only the gateway sees these faults. Assertions below always query the
    // real store directly, even when the gateway cannot list its receipts.
    const port=await listen(http.createServer(async(req,res)=>{
      const event={method:req.method,path:req.url.split('?')[0],at:performance.now()};
      history.push(event);
      const unavailable=()=>{
        event.status=503;
        res.writeHead(503);
        res.end();
      };
      let upload;
      if(req.method==='PUT' && (mode==='admission' || (mode==='absent' && !recovering))){
        const parts=[];
        for await(const part of req) parts.push(part);
        upload=Buffer.concat(parts);
        event.probe=req.url===event.path+'?probe=1' && upload.equals(Buffer.alloc(4096));
        // A proxy can allow GET and POST but refuse every object PUT.
        if(mode==='admission' && probesLeft--<=0) return unavailable();
        if(mode==='absent' && !event.probe){
          heldUpload??=upload;
          return unavailable();
        }
      }
      const directory=/^\/v1\/meters\/[^/]+$/.test(event.path);
      if((mode==='absent' && req.method==='POST' && !directory && !allowSeal) ||
          (mode==='list-down' && recovering && req.method==='GET' && directory)){
        req.resume();
        return unavailable();
      }
      const upstream=http.request(server.root,{method:req.method,path:req.url,agent:false,
        headers:{...req.headers,host:bind,connection:'close'}},reply=>{
        event.status=reply.statusCode;
        event.marker=reply.headers['x-bitapi-meter'];
        res.writeHead(reply.statusCode,reply.headers);
        reply.pipe(res);
      });
      upstream.on('error',()=>{if(!res.headersSent) unavailable();});
      if(upload) upstream.end(upload);
      else req.pipe(upstream);
    }));
    options.BITAPI_METER_REMOTE_URL='http://127.0.0.1:'+port;
  }
  async function lateUpload(journal,nonce){
    const res=await fetch(server.root+'/v1/meters/'+journal+'/'+nonce,{method:'PUT',body:heldUpload,
      headers:{Authorization:'Bearer '+token,Connection:'close'},signal:AbortSignal.timeout(5000),redirect:'error'});
    await res.arrayBuffer();
    assert.equal(res.status,409);
  }
  const stop=()=>server.stop({force:true});
  const list=journal=>server.api('/v1/meters/'+journal+'?after=',null,token,200,'GET',{Connection:'close'});
  async function get(journal,nonce,status=200){
    const res=await fetch(server.root+'/v1/meters/'+journal+'/'+nonce,{redirect:'error',signal:AbortSignal.timeout(5000),
      headers:{Authorization:'Bearer '+token,Connection:'close'}});
    assert.equal(res.status,status);
    return Buffer.from(await res.arrayBuffer());
  }
  function checkPrivate(bytes) {
    for(const value of ['private-prompt','private-answer','private-oauth','req-native-1','interrupted-native',
      'fixture-native-progress','output_tokens','pricing_snapshot','actual_cost',token,key]){
      assert.ok(!bytes.includes(value),'remote storage must not contain plaintext receipts or credentials');
    }
  }
  function checkDisk(){
    for(const location of [file,file+'-wal']) if(fs.existsSync(location)) checkPrivate(fs.readFileSync(location));
  }
  return {options,stop,launch,list,get,checkPrivate,checkDisk,history,lateUpload,upload:()=>heldUpload,
    beginRecovery(){recovering=true;history.length=0;},enableSeal(){allowSeal=true;},enableProbe(n=Infinity){probesLeft=n;}};
}

async function nativeMeterRestart(t,stream,loseFinal=false,remoteMode) {
  const {start,listen,dir}=fixture(t);
  const {DatabaseSync}=require('node:sqlite');
  const primary=path.join(dir,'fixture.db'),local=primary+'.meter.sqlite3',rescue=primary+'.meter-rescue.sqlite3';
  const remote=remoteMode && await meterStoreFixture(start,dir,listen,remoteMode);
  const outage=remoteMode==='outage',absent=remoteMode==='absent';
  const model='fixture-native-progress',id='interrupted-native',calls=[];
  const usage=(output,cached=20,reasoning=8)=>({input_tokens:100,output_tokens:output,total_tokens:100+output,
    input_tokens_details:{cached_tokens:cached},output_tokens_details:{reasoning_tokens:reasoning}});
  const first=usage(80,25,9),corrected=usage(64),verified=usage(outage?1500:100);
  let active;
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req) raw+=chunk;
    res.setHeader('Content-Type','application/json');
    if(req.url==='/token')return res.end(JSON.stringify({access_token:'private-oauth',refresh_token:'private-refresh',
      email:'mock@example.org',account_id:'mock-account',expires_in:3600}));
    if(req.url.startsWith('/models'))return res.end(JSON.stringify({models:[{id:model}]}));
    const body=JSON.parse(raw);
    calls.push([req.url,body.stream,body.store]);
    const responseId='resp_native_'+calls.length;
    res.setHeader('x-request-id','req-native-'+calls.length);
    res.setHeader('Content-Type','text/event-stream');
    const emit=v=>res.write('data: '+JSON.stringify(v)+'\n\n');
    const report=u=>emit({type:'response.in_progress',response:{status:'in_progress',
      metadata:{note:'private-metadata'},usage:{...u,raw:'private-usage',
        input_tokens_details:{...u.input_tokens_details,opaque:'private-input'},
        output_tokens_details:{...u.output_tokens_details,text:'private-output'}}}});
    emit({type:'response.created',response:{id:responseId,model,status:'in_progress',instructions:'private-instructions'}});
    emit({type:'response.output_text.delta',output_index:0,content_index:0,delta:'private-answer'});
    if(!remote) report(first);
    active={
      correct:()=>report(corrected),
      complete:()=>{
        emit({type:'response.completed',response:{id:responseId,model,status:'completed',usage:verified,
          output:[{type:'message',role:'assistant',content:[{type:'output_text',text:'private-answer'}]}]}});
        res.end();
      },
    };
    if(calls.length>2) setTimeout(active.complete,60);
  }));
  const mock='http://127.0.0.1:'+port,login={email:'native-meter@example.org',password:'local-fixture-test'};
  const options={...remote?.options,BITAPI_GPT_BASE_URL:mock,BITAPI_GPT_BACKEND_URL:mock,BITAPI_GPT_AUTHORIZE_URL:mock+'/auth',
    BITAPI_GPT_TOKEN_URL:mock+'/token',BITAPI_GPT_MODELS:model};
  const site=await start({...options,AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await site.api('/api/login',login);
  const group=await site.api('/api/admin/groups',{name:'paid',key_access:'public',billing_policy:'balance',rate_multiplier:1},token);
  await site.api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await site.api('/api/admin/users/1/balance',{amount:1,notes:'fixture'},token);
  const oauth='/api/admin/pool/oauth/gpt/';
  const {session_id,auth_url}=await site.api(oauth+'start',{},token);
  const params=new URL(auth_url).searchParams,callback=new URL(params.get('redirect_uri'));
  callback.searchParams.set('state',params.get('state'));
  callback.searchParams.set('code',params.get('code_challenge'));
  const {account}=await site.api(oauth+'finish',{session_id,callback_url:callback.href},token);
  await site.api('/api/admin/pool/accounts/'+account.id,{group_ids:[group.id]},token,200,'PATCH');
  await site.api('/api/admin/pricing',{model_pattern:model,billing_mode:'token',input_price:0,output_price:1000},token);
  const {key}=await site.api('/api/keys',{route_group_id:group.id,name:'native-meter',quota:remote?3:1},token);
  const request={model,stream,input:'private-prompt',max_output_tokens:125};
  const send=(api,rid,code=200)=>api('/v1/responses',request,key,code,'POST',{'X-Request-ID':rid});
  function read(file,sql,...args){
    const db=new DatabaseSync(file,{readOnly:true,timeout:2000});
    try {return db.prepare(sql).get(...args);} finally {db.close();}
  }
  function fault(enabled){
    for(const file of [local,rescue]){
      const db=new DatabaseSync(file,{timeout:2000});
      try {
        db.exec(enabled?"CREATE TRIGGER deny_progress BEFORE INSERT ON meter_progress BEGIN SELECT RAISE(ABORT,'fixture'); END":
          'DROP TRIGGER deny_progress');
      } finally {db.close();}
    }
  }
  function finalFault(enabled) {
    fault(enabled);
    for(const file of [primary,local,rescue]){
      const db=new DatabaseSync(file,{timeout:2000});
      try {
        const operation=file===primary?'UPDATE OF quote,state ON wallet_holds':'INSERT ON deliveries';
        db.exec(enabled?"CREATE TRIGGER reject_final BEFORE "+operation+" BEGIN SELECT RAISE(ABORT,'fixture'); END":
          'DROP TRIGGER reject_final');
      } finally {db.close();}
    }
  }
  const hold=rid=>read(primary,'SELECT id,state,quote FROM wallet_holds WHERE user_id=1 AND request_id=?',rid);
  const journalSizes=()=>[local,rescue].map(file=>read(file,'SELECT count(*) n FROM meter_progress').n);
  async function waitProgress(rid,expected,fallback=false){
    for(let i=0;i<240;i++){
      const h=hold(rid);
      if(h){
        assert.equal(h.state,'held');
        const quote=JSON.parse(h.quote);
        const row=read(local,'SELECT hold,payer,nonce,seq,payload FROM meter_progress WHERE hold=?',h.id);
        const snapshot=fallback?quote.native_progress:row && JSON.parse(row.payload);
        if(snapshot?.usage?.output_tokens===expected.output_tokens){
          assert.deepEqual(snapshot.usage,expected);
          assert.doesNotMatch(JSON.stringify(snapshot),/private-/);
          if(fallback) assert.deepEqual(journalSizes(),[0,0]);
          else assert.deepEqual([row.hold,row.payer,row.nonce,row.seq],[h.id,1,quote.meter_id,snapshot.seq]);
          return {id:h.id,seq:snapshot.seq};
        }
      }
      await new Promise(r=>setTimeout(r,25));
    }
    assert.fail('no durable native progress for '+rid+' at output '+expected.output_tokens);
  }
  // The collected request still uses an upstream stream. Reject only its
  // progress writes on both volumes so the original hold must retain it.
  if(!stream) fault(true);
  const started=Math.floor(Date.now()/1000);
  let original,status,partial='',journal,nonce,sealed;
  const interrupted=fetch(site.root+'/v1/responses',{method:'POST',signal:AbortSignal.timeout(15000),
    headers:{Authorization:'Bearer '+key,'Content-Type':'application/json','X-Request-ID':id},
    body:JSON.stringify(request)
  }).then(async response=>{
    status=response.status;
    for await(const chunk of response.body) partial+=Buffer.from(chunk).toString();
  }).then(()=>null,error=>error);
  try {
    if(!remote){
      original=await waitProgress(id,first,!stream);
      active.correct();
      const updated=await waitProgress(id,corrected,!stream);
      assert.equal(updated.id,original.id);
      assert.ok(updated.seq>original.seq);
    }
    if(stream) {
      for(let i=0;i<80 && !partial.includes('private-answer');i++) await new Promise(r=>setTimeout(r,25));
      assert.equal(status,200);
      assert.match(partial,/private-answer/);
    }
    if(loseFinal) {
      if(remote){
        // Only the terminal event will contain usage. Change the live tariff
        // after admission, then deny all local writes of the final receipt.
        original=hold(id);
        const quote=JSON.parse(original.quote);
        journal=quote.journal_id;
        nonce=quote.meter_id;
        assert.deepEqual(await remote.list(journal),[]);
        if(remoteMode==='delayed') await remote.stop();
        await site.api('/api/admin/pricing',{model_pattern:model,billing_mode:'token',input_price:0,output_price:2000},token);
      }
      finalFault(true);
      active.complete();
      assert.equal(await interrupted,null);
      assert.match(partial,/计费结算未完成/);
      assert.doesNotMatch(partial,/response\.completed/);
      assert.equal(hold(id).state,'held');
      assert.deepEqual([local,rescue].map(file=>read(file,'SELECT count(*) n FROM deliveries').n),[0,0]);
      if(remote){
        if(remoteMode==='delayed'){
          // Only the remote service comes back. Both journals and the primary
          // still reject this exact receipt until after the gateway is killed.
          await remote.launch();
          const until=Date.now()+15000;
          while(!(await remote.list(journal)).length && Date.now()<until){
            await new Promise(resolve=>setTimeout(resolve,100));
          }
          assert.equal(hold(id).state,'held');
        }
        if(absent){
          assert.deepEqual(await remote.list(journal),[]);
          sealed=remote.upload();
        } else {
          assert.deepEqual(await remote.list(journal),[nonce]);
          sealed=await remote.get(journal,nonce);
        }
        assert.ok(sealed.length>64);
        remote.checkPrivate(sealed);
        assert.equal(read(primary,"SELECT count(*) n FROM credit_ledger WHERE reason='usage'").n,0);
      }
    }
  } finally {
    // SIGTERM drains active responses on Unix, which would mask a crash.
    await site.stop({force:true});
  }
  const interruption=await interrupted;
  if(loseFinal) finalFault(false);
  else assert.ok(interruption && interruption.name!=='TimeoutError');
  if(!stream) assert.equal(partial,'');
  if(!stream) fault(false);
  if(remote){
    await remote.stop();
    remote.checkDisk();
    remote.beginRecovery();
    const itemPath='/v1/meters/'+journal+'/'+nonce;
    const cost=outage?1.5:0.1,debt=outage?0.5:0;
    async function checkRemoteLock(api,admin,conflict){
      const until=Date.now()+15000;
      const review=()=>api('/api/ops/funds/1?view=missing',null,admin);
      let page=await review();
      while(conflict && page.items[0]?.remote_conflict!==1 && Date.now()<until){
        await new Promise(r=>setTimeout(r,100));
        page=await review();
      }
      assert.deepEqual(page.items.map(r=>[r.id,r.state,r.remote_pending,r.remote_conflict]),
        [[original.id,'held',1,conflict?1:0]]);
      const confirm={user_id:1,request_id:id,confirm:true};
      const reconcile='/api/ops/funds/reconcile/'+original.id;
      await api(reconcile,{...confirm,outcome:'no_charge',reference:'fixture-waiver',units:0,expected_cost:0},admin,409);
      await api(reconcile,{...confirm,outcome:'measured',reference:'fixture-paid',units:1,
        usage:usage(100),expected_cost:0.1},admin,409);
      await api('/api/ops/funds/lookup/'+original.id,confirm,admin,409);
      assert.equal(hold(id).state,'held');
      assert.equal(read(primary,"SELECT count(*) n FROM credit_ledger WHERE reason='usage'").n,0);
      assert.equal((await api('/api/keys',null,admin)).keys[0].used_quota,0);
    }
    if(absent){
      await remote.launch();
      const {api,stop}=await start(options);
      const admin=(await api('/api/login',login)).token;
      const deadline=performance.now()+35000;
      const attempts=(method,status)=>remote.history.filter(r=>r.path===itemPath && r.method===method && r.status===status);
      async function until(predicate){
        while(performance.now()<deadline){
          if(await predicate()) return;
          await new Promise(r=>setTimeout(r,100));
        }
        assert.fail('remote absence verification did not finish before the deadline');
      }
      await checkRemoteLock(api,admin,false);
      // Two negative reads do not give the operator permission to replace
      // an upload still in flight. The store must first close this nonce.
      await until(()=>attempts('POST',503).length>0);
      const missing=attempts('GET',404).filter(r=>r.marker==='missing');
      assert.ok(missing.length>=2);
      assert.ok(missing.at(-1).at-missing[0].at>=14000); // Server clock uses whole seconds.
      await checkRemoteLock(api,admin,false);
      remote.enableSeal();
      await until(()=>attempts('POST',204).some(r=>r.marker==='absent'));
      await until(async()=>{
        const page=await api('/api/ops/funds/1?view=missing',null,admin);
        return page.items[0]?.remote_pending===0;
      });
      assert.equal(hold(id).state,'held');
      await remote.lateUpload(journal,nonce);
      await remote.get(journal,nonce,404);
      assert.deepEqual(await remote.list(journal),[]);
      const route='/api/ops/funds/reconcile/'+original.id;
      const evidence={user_id:1,request_id:id,outcome:'measured',reference:'fixture-paid',units:1,usage:verified,confirm:false};
      const preview=await api(route,evidence,admin);
      assert.deepEqual([preview.output_tokens,preview.paid,preview.confirmed],[100,0.1,false]);
      const confirm={...evidence,confirm:true,expected_cost:preview.actual_cost};
      await api(route,confirm,admin);
      await api(route,confirm,admin,409);
      const wallet=await api('/api/wallet?query='+id,null,admin);
      assert.deepEqual(wallet.items.map(r=>[r.id,r.state,r.token_source,r.paid]),[[original.id,'settled','manual',0.1]]);
      assert.deepEqual([wallet.summary.meter_missing,wallet.summary.balance,(await api('/api/keys',null,admin)).keys[0].used_quota],
        [0,0.9,0.1]);
      assert.equal(read(primary,"SELECT count(*) n FROM credit_ledger WHERE reason='usage'").n,1);
      assert.deepEqual(calls,[['/responses',true,false]]);
      await stop({force:true});
      await remote.stop();
      await remote.launch();
      await remote.lateUpload(journal,nonce);
      assert.deepEqual(await remote.list(journal),[]);
      await remote.stop();
      return;
    }
    for(let boot=0;boot<2;boot++){
      if(!outage || boot){
        await remote.launch();
        assert.deepEqual(await remote.list(journal),boot?[]:[nonce]);
        if(!boot) assert.ok(sealed.equals(await remote.get(journal,nonce)));
      }
      if(!boot && remoteMode==='wrong-key'){
        // Keep the store and its token intact. Only the reader's key is wrong.
        const wrongKey=require('node:crypto').randomBytes(32).toString('base64url')+'=';
        const wrong=await start({...options,BITAPI_METER_REMOTE_KEY:wrongKey});
        try {
          const admin=(await wrong.api('/api/login',login)).token;
          await checkRemoteLock(wrong.api,admin,true);
        } finally {await wrong.stop({force:true});}
        assert.deepEqual(await remote.list(journal),[nonce]);
        assert.ok(sealed.equals(await remote.get(journal,nonce)));
      }
      const {api,stop}=await start(options);
      const admin=(await api('/api/login',login)).token;
      if(outage && !boot){
        // The control plane must remain usable until the next recovery sweep.
        const waiting=await api('/api/wallet?query='+id,null,admin);
        assert.deepEqual([waiting.summary.balance,waiting.items[0].state],[1,'held']);
        await checkRemoteLock(api,admin,false);
        await remote.launch();
      }
      const until=Date.now()+15000;
      while(Date.now()<until){
        if(hold(id).state==='settled' && !(await remote.list(journal)).length) break;
        await new Promise(r=>setTimeout(r,100));
      }
      await send(api,id,409);
      const {summary,items}=await api('/api/ops/funds/1?query='+id,null,admin);
      assert.deepEqual([summary.balance,summary.debt,summary.available,summary.meter_pending,summary.meter_missing],
        [1-cost,debt,Math.max(0,1-cost),false,0]);
      assert.deepEqual(items.map(r=>[r.id,r.state,r.remote_recovered,r.reserved,r.paid,r.debt_increase,
        r.token_source,r.input_tokens,r.output_tokens,r.output_price]),
        [[original.id,'settled',1,0.125,cost,debt,'upstream',80,verified.output_tokens,1000]]);
      assert.deepEqual([items[0].remote_pending,items[0].remote_conflict],[0,0]);
      if(outage) assert.equal((await send(api,'overdue-'+boot,402)).detail.debt,debt);
      const ledger=read(primary,"SELECT count(*) n,sum(-amount) paid FROM credit_ledger WHERE user_id=1 AND reason='usage'");
      assert.deepEqual([ledger.n,ledger.paid,(await api('/api/keys',null,admin)).keys[0].used_quota],[1,cost,cost]);
      const logs=await api('/api/admin/usage?user_id=1&request_id='+id,null,admin);
      assert.deepEqual(logs.logs.map(r=>[r.id,r.channel,r.upstream_account_id,r.actual_cost,r.token_source,r.output_tokens,
        r.pricing_snapshot.cache_read_tokens]),[[items[0].usage_id,'gpt',account.id,cost,'upstream',verified.output_tokens,20]]);
      assert.deepEqual(calls,[['/responses',true,false]]);
      assert.deepEqual(journalSizes(),[0,0]);
      assert.deepEqual(await remote.list(journal),[]);
      await remote.get(journal,nonce,404);
      if(remoteMode==='list-down' && !boot){
        const lists=remote.history.filter(r=>r.method==='GET' && r.path==='/v1/meters/'+journal);
        assert.ok(lists.length>0 && lists.every(r=>r.status===503));
        assert.ok(remote.history.some(r=>r.method==='GET' && r.path===itemPath && r.status===200));
      }
      await stop({force:true});
      await remote.stop();
    }
    return;
  }
  const {api,stop,root:siteAfter}=await start(options);
  const admin=await api('/api/ops/funds/1?view=missing',null,token);
  assert.deepEqual(admin.items.map(r=>[r.id,r.request_id,r.state,r.meter_missing]),[[original.id,id,'held',1]]);
  const progress=admin.items[0].native_progress;
  assert.ok(Number.isSafeInteger(progress.at) && progress.at>=started && progress.at<=Math.floor(Date.now()/1000));
  assert.deepEqual(progress,{at:progress.at,channel:'gpt',account_id:account.id,upstream_request_id:'req-native-1',
    response_id:'resp_native_1',phase:'partial',usage:corrected});
  assert.doesNotMatch(JSON.stringify(admin),/private-/);
  const mine=await api('/api/wallet?view=missing',null,token);
  assert.deepEqual(mine.items.map(r=>[r.id,r.state]),[[original.id,'held']]);
  assert.doesNotMatch(JSON.stringify(mine),/native_progress|req-native-1|resp_native_1|private-/);
  assert.deepEqual([mine.summary.balance,mine.summary.available,mine.summary.meter_pending,mine.summary.meter_missing],
    [1,0,true,1]);
  assert.deepEqual(journalSizes(),[0,0]);
  await send(api,id,409);
  await send(api,'native-blocked',503);
  assert.deepEqual(calls,[['/responses',true,false]]);
  const debits=()=>read(primary,"SELECT count(*) n FROM credit_ledger WHERE user_id=1 AND reason='usage'").n;
  assert.equal(debits(),0);
  assert.equal((await api('/api/keys',null,token)).keys[0].used_quota,0);
  // A later, separately verified receipt supersedes the partial observation.
  const route='/api/ops/funds/reconcile/'+original.id;
  const evidence={user_id:1,request_id:id,outcome:'measured',units:1,confirm:false,usage:verified,reference:'fixture-final'};
  const preview=await api(route,evidence,token);
  assert.deepEqual([preview.output_tokens,preview.paid,preview.confirmed],[100,0.1,false]);
  assert.equal(debits(),0);
  const confirm={...evidence,confirm:true,expected_cost:preview.actual_cost};
  await api(route,confirm,token);
  await api(route,confirm,token,409);
  const recovered=await api('/api/wallet?query='+id,null,token);
  assert.deepEqual(recovered.items.map(r=>[r.id,r.state,r.output_tokens,r.token_source,r.paid]),
    [[original.id,'settled',100,'manual',0.1]]);
  assert.deepEqual([debits(),recovered.summary.meter_missing,recovered.summary.balance],[1,0,0.9]);
  assert.equal((await api('/api/keys',null,token)).keys[0].used_quota,0.1);
  const normal=send(api,'native-normal').then(reply=>({reply}),error=>({error}));
  try {
    await waitProgress('native-normal',first);
    active.complete();
    const {reply,error}=await normal;
    if(error) throw error;
    if(stream) assert.match(reply,/response\.completed/);
    else assert.equal(reply.usage.output_tokens,100);
    assert.deepEqual(journalSizes(),[0,0]);
    assert.equal(JSON.parse(hold('native-normal').quote).native_progress,undefined);
    assert.deepEqual([calls.length,debits(),(await api('/api/billing',null,token)).balance],[2,2,0.8]);
    if(stream && !loseFinal) {
      // Six more ten-cent receipts. Binary addition used to leave the
      // reported spend and key limit just below the exact ledger sum.
      const statuses=await Promise.all(Array.from({length:12},async(_,i)=>{
        const r=await fetch(siteAfter+'/v1/responses',{method:'POST',signal:AbortSignal.timeout(15000),
          headers:{Authorization:'Bearer '+key,'Content-Type':'application/json','X-Request-ID':'native-parallel-'+(i%6)},
          body:JSON.stringify(request)});
        const answer=await r.text();
        if(r.status===200) assert.match(answer,/response\.completed/);
        return r.status;
      }));
      assert.deepEqual(statuses.sort(),[200,200,200,200,200,200,409,409,409,409,409,409]);
      assert.deepEqual([calls.length,debits(),...journalSizes()],[8,8,0,0]);
      const user=read(primary,'SELECT balance,total_spent FROM users WHERE id=1');
      assert.deepEqual([user.balance,user.total_spent,(await api('/api/keys',null,token)).keys[0].used_quota],
        [0.2,0.8,0.8]);
    }
  } finally {
    await stop({force:true});
    await normal;
  }
}

test('native meter retains only corrected GPT progress across a forced restart', t=>nativeMeterRestart(t,true));
test('native meter falls back to the primary for interrupted collected GPT', t=>nativeMeterRestart(t,false));
test('native meter keeps the last durable observation when every final write fails', t=>nativeMeterRestart(t,true,true));
test('remote meter restores terminal GPT usage once after both processes crash', t=>nativeMeterRestart(t,true,true,'startup'));
test('remote meter retries unsaved receipts while every local write still fails', t=>nativeMeterRestart(t,true,true,'delayed'));
test('remote meter recovers debt after an outage without blocking login', t=>nativeMeterRestart(t,true,true,'outage'));
test('remote meter preserves the receipt on a wrong key until the original key returns', t=>nativeMeterRestart(t,true,true,'wrong-key'));
test('remote meter requires confirmed absence and a sealed nonce before manual review', t=>nativeMeterRestart(t,true,true,'absent'));
test('remote meter restores a bound receipt when listing is unavailable', t=>nativeMeterRestart(t,true,true,'list-down'));

test('native GPT preserves HTTP caps and isolates unbounded usage from other wallet callers', async t => {
  const {start,listen}=fixture(t);
  const model='fixture-gpt',seen=[];
  let gate;
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req) raw+=chunk;
    res.setHeader('Content-Type','application/json');
    if(req.url==='/token')return res.end(JSON.stringify({access_token:'fixture-local',refresh_token:'fixture-refresh',
      email:'mock@example.org',account_id:'mock-account',expires_in:3600}));
    if(req.url.startsWith('/models'))return res.end(JSON.stringify({models:[{id:model}]}));
    const b=JSON.parse(raw);
    seen.push([req.url,b.max_output_tokens,b.max_tokens,b.max_completion_tokens]);
    const pending=gate;
    if(pending){gate=null;pending.started.resolve();await pending.finish.promise;}
    if(b.max_output_tokens===7) {
      res.statusCode=400;
      return res.end(JSON.stringify({error:{code:'unsupported_parameter',param:'max_output_tokens'}}));
    }
    const compact=req.url.endsWith('/compact');
    const result={id:'resp_native_'+seen.length,model,status:'completed',
      output:compact?[{type:'compaction',encrypted_content:'sample'}]:
        [{type:'message',role:'assistant',content:[{type:'output_text',text:'ok'}]}],
      usage:{input_tokens:1,output_tokens:pending?.actual??2}};
    if(compact)return res.end(JSON.stringify(result));
    res.setHeader('Content-Type','text/event-stream');
    res.end('data: '+JSON.stringify({type:'response.completed',response:result})+'\n\n');
  }));
  const login={email:'native-billing@example.org',password:'local-fixture-test'};
  const mock='http://127.0.0.1:'+port;
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password,
    BITAPI_GPT_BASE_URL:mock,BITAPI_GPT_BACKEND_URL:mock,BITAPI_GPT_AUTHORIZE_URL:mock+'/auth',
    BITAPI_GPT_TOKEN_URL:mock+'/token',BITAPI_GPT_MODELS:model});
  const {token}=await api('/api/login',login);
  const group=await api('/api/admin/groups',{name:'paid',key_access:'public',billing_policy:'balance',rate_multiplier:1,concurrency_limit:6},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:1,notes:'fixture'},token);
  const oauth='/api/admin/pool/oauth/gpt/';
  const {session_id,auth_url}=await api(oauth+'start',{},token);
  const params=new URL(auth_url).searchParams,callback=new URL(params.get('redirect_uri'));
  callback.searchParams.set('state',params.get('state'));
  callback.searchParams.set('code',params.get('code_challenge'));
  const {account}=await api(oauth+'finish',{session_id,callback_url:callback.href},token);
  await api('/api/admin/pool/accounts/'+account.id,{group_ids:[group.id],concurrency:6},token,200,'PATCH');
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'token',input_price:0,output_price:1000},token);
  const {key:a}=await api('/api/keys',{route_group_id:group.id,name:'a'},token);
  const {key:b}=await api('/api/keys',{route_group_id:group.id,name:'b'},token);
  const send=(id,key,options={},code=200,compact=false)=>api('/v1/responses'+(compact?'/compact':''),
    {model,input:id,...options},key,code,'POST',{'X-Request-ID':id});
  const wallet=id=>api('/api/wallet?query='+id,null,token);
  const block=async(actual,request,check)=>{
    const active=gate={started:Promise.withResolvers(),finish:Promise.withResolvers(),actual};
    const result=request();
    try {
      await Promise.race([active.started.promise,result.then(()=>assert.fail('expected an in-flight request'))]);
      await check();
    } finally {active.finish.resolve();await result;}
  };
  await send('compact-too-small',a,{max_output_tokens:1},402,true);
  assert.equal(seen.length,0);
  await api('/api/admin/settings',{default_output_tokens:100},token,200,'PATCH');
  await block(2,()=>send('bounded',a,{max_completion_tokens:25}),async()=>{
    await send('compact-busy',b,{max_tokens:1},429,true);
    await send('parallel-bounded',b,{max_tokens:17});
  });
  await block(800,()=>send('compact',a,{max_tokens:3,max_output_tokens:2,max_completion_tokens:1},200,true),async()=>{
    const {items:[hold],summary}=await wallet('compact');
    assert.deepEqual([hold.output_estimate,hold.output_limit,hold.ignored_output_limit,hold.reserved],[100,null,3,0.1]);
    assert.deepEqual([summary.unbounded_active,summary.available],[true,0]);
    await send('blocked-other-key',b,{max_output_tokens:300},429);
    await send('blocked-no-cap',a,{},429);
    assert.equal((await wallet('blocked-other-key')).total,0);
  });
  const {items:[hold],summary}=await wallet('compact');
  assert.deepEqual([hold.state,hold.paid,hold.debt,summary.unbounded_active],['settled',0.8,0,false]);
  assert.ok(Math.abs(summary.available-0.196)<1e-9);
  await send('after-excess',b,{max_output_tokens:300},402);
  await send('duplicate',a,{max_output_tokens:7},400);
  await send('after-error',b,{max_output_tokens:12});
  assert.deepEqual(seen,[
    ['/responses',25,undefined,undefined],['/responses',17,undefined,undefined],
    ['/responses/compact',undefined,undefined,undefined],['/responses',7,undefined,undefined],
    ['/responses',12,undefined,undefined],
  ]);
  assert.ok(Math.abs((await api('/api/billing',null,token)).balance-0.194)<1e-9);
  // Without a balance charge, only callers sharing an actual limit conflict.
  const groupPath='/api/admin/groups/'+group.id;
  await api(groupPath,{billing_policy:'quota',limit_unit:'tokens',daily_limit:10000},token,200,'PATCH');
  const publicGroup=await api('/api/admin/groups',{name:'alternate',billing_policy:'balance',
    key_access:'public',account_ids:[account.id],supported_models:[model]},token);
  const {key:alternate}=await api('/api/keys',{name:'alternate',route_group_id:publicGroup.id},token);
  await block(2,()=>send('group-compact',a,{max_output_tokens:250},200,true),async()=>{
    const [hold]=(await wallet('group-compact')).items;
    assert.deepEqual([hold.output_estimate,hold.output_limit,hold.default_output_tokens],[250,null,100]);
    await send('group-blocked',b,{max_tokens:10},429);
    await send('group-blocked-alternate',alternate,{max_tokens:10},429);
  });
  await block(2,()=>send('group-bounded',a,{max_tokens:5}),async()=>{
    await send('group-blocked-alternate-unbounded',alternate,{},429);
    await send('group-allowed-alternate-bounded',alternate,{max_tokens:10});
  });
  await api(groupPath,{limit_unit:'requests'},token,200,'PATCH');
  const {key:limited}=await api('/api/keys',{route_group_id:group.id,name:'limited',quota:1},token);
  await block(2,()=>send('limited-open',limited),async()=>{
    await send('same-key',limited,{max_tokens:10},429);
    await send('other-key',b,{max_tokens:10});
  });
  assert.equal(seen.length,10);
  assert.ok(Math.abs((await api('/api/billing',null,token)).balance-0.192)<1e-9);
  await api('/v1/messages',{model,messages:[{role:'user',content:'aliases'}],
    max_tokens:13,max_output_tokens:60},a);
  assert.deepEqual(seen.at(-1),['/responses',13,undefined,undefined]);
  // The final compact meter can exceed even the entire available balance.
  // Bill the actual usage once, then reject further wallet calls until paid.
  const {key:second}=await api('/api/keys',{name:'another',route_group_id:publicGroup.id},token);
  const count=seen.length;
  await block(600,()=>send('single-overdraft',alternate,{max_output_tokens:1},200,true),async()=>{
    await send('before-overdraft',second,{max_tokens:5},429);
  });
  const overdue=await wallet('single-overdraft');
  const debt=overdue.items[0];
  assert.deepEqual([debt.reserved,debt.paid,debt.output_tokens,debt.debt_increase,debt.debt],
    [0.1,0.6,600,0.408,0.408]);
  assert.deepEqual([overdue.summary.balance,overdue.summary.available],[-0.408,0]);
  const recovered=await api('/api/ops/funds/retry/'+debt.id,{},token);
  assert.equal(recovered.usage_id,debt.usage_id);
  assert.equal((await wallet('single-overdraft')).summary.balance,-0.408);
  await send('single-overdraft',alternate,{},409,true);
  const blocked=await send('during-overdraft',second,{max_tokens:5},402);
  assert.equal(blocked.detail.debt,0.408);
  const topup=amount=>api('/api/admin/users/1/balance',{amount,notes:'fixture repayment'},token);
  await topup(0.4);
  assert.equal((await send('partial-repayment',second,{max_tokens:5},402)).detail.debt,0.008);
  assert.equal(seen.length,count+1);
  await topup(0.1);
  await send('paid-again',second,{max_tokens:5});
  const after=await wallet('single-overdraft');
  assert.deepEqual([after.summary.balance,after.summary.debt,after.items[0].debt_increase],[0.09,0,0.408]);
  assert.equal((await api('/api/admin/usage?request_id=single-overdraft',null,token)).total,1);
  assert.equal(seen.length,count+2);
});

test('GPT probes discard stale results after reauthorization or policy changes', async t => {
  const {start,listen}=fixture(t);
  let gate, delayedList, times=0;
  const port=await listen(http.createServer(async(req,res)=>{
    req.resume();
    if(req.url==='/token'){
      res.setHeader('Content-Type','application/json');
      res.end(JSON.stringify({access_token:'fixture-local-'+(++times),refresh_token:'fixture-refresh',email:'mock@example.org',account_id:'mock-account',expires_in:times===1?30:3600}));
      return;
    }
    if(req.url.startsWith('/models')){
      const pending=delayedList;
      if(pending){pending.started.resolve();await pending.finish.promise}
      res.setHeader('Content-Type','application/json');
      return res.end(JSON.stringify({models:[{id:pending?'retired-model':'new-model'}]}));
    }
    if(!gate){
      res.setHeader('Content-Type','application/json');
      res.end(JSON.stringify({output:[{type:'image_generation_call',result:'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+lmNEAAAAASUVORK5CYII='}]}));
      return;
    }
    gate.started.resolve();
    await gate.finish.promise;
    res.writeHead(403,{'Content-Type':'application/json'});
    res.end('{"error":{"message":"fixture"}}');
  }));
  const login={email:'probe-scope@example.org',password:'local-fixture-test'};
  const mock='http://127.0.0.1:'+port;
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password,
    BITAPI_GPT_BASE_URL:mock,BITAPI_GPT_BACKEND_URL:mock,BITAPI_GPT_AUTHORIZE_URL:mock+'/auth',
    BITAPI_GPT_TOKEN_URL:mock+'/token',BITAPI_GPT_MODELS:'fixture-gpt,fixture-other'});
  const {token}=await api('/api/login',login);
  const oauth='/api/admin/pool/oauth/gpt/';
  const authorize=async body=>{
    const {session_id,auth_url}=await api(oauth+'start',body,token);
    const params=new URL(auth_url).searchParams;
    const callback=new URL(params.get('redirect_uri'));
    callback.searchParams.set('state',params.get('state'));
    callback.searchParams.set('code',params.get('code_challenge'));
    return api(oauth+'finish',{session_id,callback_url:callback.href},token);
  };
  const native=await authorize({});
  const gpt='/api/admin/pool/accounts/'+native.account.id;
  const img=await api(gpt+'/test-image',{model:'fixture-gpt',prompt:'local'},token);
  assert.equal(times,2);
  assert.equal(JSON.parse(img.trim().split('data: ').at(-1)).ok,true);
  assert.equal((await api(gpt+'/tests',null,token)).history.length,1);
  const beforeGpt=(await api(gpt,null,token)).account;
  const historyGpt=(await api(gpt+'/tests',null,token)).history;
  const change=async gpt_settings=>api(gpt,{gpt_settings},token,200,'PATCH');
  const unchanged=async()=>{
    const after=(await api(gpt,null,token)).account;
    for(const k of ['status','last_check','last_error'])assert.equal(after[k],beforeGpt[k]);
    assert.deepEqual((await api(gpt+'/tests',null,token)).history,historyGpt);
  };
  const hold=async (image,edit)=>{
    gate={started:Promise.withResolvers(),finish:Promise.withResolvers()};
    const request=api(gpt+(image?'/test-image':'/test'),{model:'fixture-gpt',prompt:'fixture'},token,image?200:409);
    try {
      await Promise.race([gate.started.promise,request.then(()=>assert.fail('expected pending GPT probe'))]);
      await edit();
    }finally{gate.finish.resolve()}
    const result=await request;
    if(image){
      assert.match(result,/event: result/);
      const data=JSON.parse(result.trim().split('data: ').at(-1));
      assert.equal(data.ok,false);
      assert.equal(data.error_code,409);
      assert.match(data.error,/已变化/);
    }
    await unchanged();
  };
  const refresh=()=>api(gpt+'/action/refresh',{},token);
  await hold(false,refresh);
  await hold(true,refresh);
  assert.equal(times,4);
  await hold(false,async()=>{
    const done=await authorize({account_id:native.account.id});
    assert.equal(done.action,'updated');
  });
  await hold(false,()=>change({model_whitelist:['fixture-other']}));
  await change({});
  await hold(false,()=>change({model_mapping:{'fixture-gpt':'fixture-other'}}));
  await change({});
  await hold(true,()=>change({image_tool:'disabled'}));
  await change({});
  await hold(true,()=>setModelAvailability(api,token,'fixture-gpt',{published:false}));
  await setModelAvailability(api,token,'fixture-gpt',{published:true});
  await hold(false,()=>setModelAvailability(api,token,'fixture-gpt',{published:false}));
  await setModelAvailability(api,token,'fixture-gpt',{published:true});
  const plan={model:'fixture-gpt',interval_seconds:1800,enabled:true};
  await api(gpt+'/plan',plan,token,200,'PUT');
  let shadow;
  await hold(false,async()=>{
    const {account}=await api(gpt+'/spark',{models:['fixture-gpt']},token);
    shadow='/api/admin/pool/accounts/'+account.id;
  });
  const checkChoices=async (path,expected)=>{
    const row=(await api(path,null,token)).account;
    assert.deepEqual(row.test_models??row.models,expected);
    assert.deepEqual((await api(path+'/models',null,token)).models.map(m=>m.id),expected);
  };
  await checkChoices(gpt,['fixture-other']);
  await checkChoices(shadow,['fixture-gpt']);
  await api(gpt+'/plan',plan,token,400,'PUT');
  await api(shadow+'/plan',plan,token,200,'PUT');
  await api(gpt+'/plan',{enabled:false},token,200,'PUT');
  const stopped=await api(gpt+'/tests',null,token);
  assert.equal(stopped.plan.model,'fixture-gpt');
  assert.equal(Number(stopped.plan.enabled),0);
  assert.deepEqual(stopped.history,historyGpt);

  // A newer list or a new authorization must survive a late response.
  const detect=(code=200)=>api(gpt+'/models/detect',{},token,code);
  for(const change of ['refresh','reauthorize','detect']){
    const previous=(await api(gpt,null,token)).account.models;
    const pending=delayedList={started:Promise.withResolvers(),finish:Promise.withResolvers()};
    const earlier=detect(409);
    try{
      await Promise.race([pending.started.promise,earlier.then(()=>assert.fail('expected pending model detection'))]);
      delayedList=null;
      if(change==='reauthorize')assert.equal((await authorize({account_id:native.account.id})).action,'updated');
      else if(change==='refresh')await refresh();
      else assert.deepEqual((await detect()).models.map(m=>m.id),['new-model']);
    }finally{pending.finish.resolve()}
    await earlier;
    const account=(await api(gpt,null,token)).account;
    assert.deepEqual(account.models,change==='detect'?['new-model']:previous);
    const channel=(await api('/api/admin/channels',null,token)).channels.find(c=>c.type==='gpt');
    assert.ok(!channel.models.includes('retired-model'));
    if(change==='detect')assert.ok(channel.models.includes('new-model'));
  }
});

test('paused models narrow scheduling without rewriting inherited or explicit selections', async t => {
  const {start}=fixture(t);
  const login={email:'model-pause@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const channels='/api/admin/channels', pool='/api/admin/pool';
  await api(channels,{name:'west',base_url:'http://127.0.0.1:1/v1',models:['alpha','beta']},token);
  const [id]=(await api(channels+'/west/keys',{key:'demo-availability'},token)).account_ids;
  const account=pool+'/accounts/'+id;
  const select=model_routes=>api(account,{model_routes,group_ids:[1]},token,200,'PATCH');
  const policy=(model,paused)=>setModelAvailability(api,token,model,{disabled_channels:paused?['west']:[]});
  const {key}=await api('/api/keys',{route_group_id:1,name:'visible'},token);
  for(const model_pattern of ['alpha','beta'])
    await api('/api/admin/pricing',{model_pattern,billing_mode:'token',input_price:1,output_price:2},token);
  const check=async(routes,expected)=>{
    const ch=(await api(channels,null,token)).channels.find(c=>c.name==='west');
    const n=Number(expected.length>0), ids=n?[id]:[];
    assert.equal(ch.pool.active,1);
    assert.equal(ch.pool.available,n);
    assert.deepEqual(ch.available_models,expected);
    const row=(await api(account,null,token)).account;
    assert.equal(row.schedulable,!!n);
    assert.deepEqual(row.model_routes,routes);
    assert.deepEqual(row.test_models??row.models,expected);
    assert.deepEqual((await api(pool+'/export',{ids:[id]},token)).accounts[0].model_routes,routes);
    assert.equal((await api(pool+'?channel=west&schedulable=true',null,token)).total,n);
    assert.equal((await api(pool+'/summary?channel=west',null,token)).totals.schedulable,n);
    const filters={channel:'west',schedulable:true};
    assert.deepEqual((await api(pool+'/preview',{filters},token)).targets.map(r=>r.id),ids);
    assert.deepEqual(await api(pool+'/preview',{filters,ids_only:true},token),{ids,count:n});
    assert.deepEqual((await api('/v1/models',null,key)).data.map(m=>m.id).sort(),expected);
  };
  const explicit={alpha:'alpha'};
  await select(explicit);
  await check(explicit,['alpha']);
  const {targets}=await api(pool+'/preview',{ids:[id],filters:{pool_kind:'key'}},token);
  await policy('alpha',true);
  await check(explicit,[]);
  const stale=await api(pool+'/bulk',{ids:[id],pool_kind:'key',action:'delete',
    versions:{[id]:targets[0].version}},token);
  assert.equal(stale.results[0].ok,false);
  assert.match(stale.results[0].message,/重新预览/);
  await policy('alpha',false);
  await check(explicit,['alpha']);
  await select(null);
  await policy('alpha',true);
  await policy('beta',true);
  await check(null,[]);
  await policy('beta',false);
  await check(null,['beta']);
});

test('legacy key selections survive reads, copies and catalog-only changes without expanding', async t => {
  const {start,listen,dir}=fixture(t), calls=[];
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req)raw+=chunk;
    const {model}=JSON.parse(raw);
    calls.push([req.headers.authorization,model]);
    res.setHeader('content-type','application/json');
    res.end(JSON.stringify({model,choices:[{message:{role:'assistant',content:'ok'},finish_reason:'stop'}],
      usage:{prompt_tokens:1,completion_tokens:1}}));
  }));
  const login={email:'legacy-models@example.org',password:'local-fixture-test'};
  const env={AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password};
  const site=await start(env);
  const admin=(await site.api('/api/login',login)).token;
  const channel='/api/admin/channels', pool='/api/admin/pool/accounts/', catalog='/api/admin/models';
  const config={name:'west',base_url:'http://127.0.0.1:'+port+'/v1',models:['alpha','beta'],model_map:{beta:'remote'}};
  await site.api(channel,config,admin);
  const {account_ids}=await site.api(channel+'/west/keys',{keys:['demo-text','demo-old','demo-none','demo-report']},admin);
  const [serialized,legacy,empty,report]=account_ids;
  const old={alpha:'alpha',legacy:'remote'};
  await site.stop();
  const {DatabaseSync}=require('node:sqlite');
  const db=new DatabaseSync(path.join(dir,'fixture.db'));
  try {
    const set=db.prepare('UPDATE accounts SET meta=?,group_ids=? WHERE id=?');
    set.run(JSON.stringify({model_routes:JSON.stringify({alpha:'alpha'})}),'[1]',serialized);
    set.run(JSON.stringify({model_routes:old}),'[]',legacy);
    set.run(JSON.stringify({model_routes:{beta:'mismatch',extra:'unlisted'}}),'[]',empty);
    db.prepare("INSERT INTO pool_test_plans(account_id,model,enabled,interval_seconds,next_run) VALUES(?,?,1,3600,?)")
      .run(empty,'extra',Math.floor(Date.now()/1000)+3600);
  } finally {db.close();}
  let {api,stop}=await start(env);
  let {token}=await api('/api/login',login);
  const account=async id=>(await api(pool+id,null,token)).account;
  const copy=async id=>(await api(pool+id+'/duplicate',{identity:'copy-'+id,pool_kind:'key'},token)).account;
  const bind=(id,group_ids)=>api(pool+id,{group_ids},token,200,'PATCH');
  const {key}=await api('/api/keys',{route_group_id:1,name:'fixture'},token);
  for(const model_pattern of config.models)
    await api('/api/admin/pricing',{model_pattern,billing_mode:'token',input_price:1,output_price:2},token);
  const chat=(model,code=200)=>api('/v1/chat/completions',{model,messages:[{role:'user',content:'call '+calls.length}]},key,code);
  const models=async()=>(await api('/v1/models',null,key)).data.map(r=>r.id);
  assert.deepEqual((await account(serialized)).models,['alpha']);
  assert.equal((await account(serialized)).schedulable,true);
  assert.equal((await account(empty)).schedulable,false);
  await api(pool+empty+'/plan',{enabled:false},token,200,'PUT');
  const disabledPlan=(await api(pool+empty+'/tests',null,token)).plan;
  assert.equal(disabledPlan.enabled,0);
  assert.equal(disabledPlan.model,'extra');
  assert.equal(disabledPlan.interval_seconds,3600);
  const ready='/api/admin/pool?channel=west&schedulable=true';
  assert.equal((await api(ready+'&limit=1',null,token)).total,3);
  const summary=await api('/api/admin/pool/summary?channel=west',null,token);
  assert.equal(summary.totals.schedulable,3);
  const selected=await api('/api/admin/pool/preview',{filters:{channel:'west',schedulable:true}},token);
  assert.deepEqual(selected.targets.map(r=>r.id),[report,legacy,serialized]);
  const selectAll=body=>api('/api/admin/pool/preview',{ids_only:true,filters:{channel:'west',...body}},token);
  assert.deepEqual(await selectAll({schedulable:true}),{ids:[report,legacy,serialized],count:3});
  assert.deepEqual(await selectAll({schedulable:false}),{ids:[empty],count:1});
  const onlyEmpty={pool_kind:'key',account_type:'apikey',status:'active',group_id:'ungrouped',q:String(empty),schedulable:false};
  assert.deepEqual(await selectAll(onlyEmpty),{ids:[empty],count:1});
  const query=new URLSearchParams({...onlyEmpty,channel:'west'});
  assert.deepEqual((await api('/api/admin/pool?'+query,null,token)).accounts.map(a=>a.id),[empty]);
  assert.equal((await api('/api/admin/pool/summary?'+query,null,token)).totals.total,1);
  assert.deepEqual(await selectAll({...onlyEmpty,status:'dead'}),{ids:[],count:0});
  await api('/api/admin/pool/preview',{ids_only:true,ids:[report]},token,400);
  for (const filters of [null, false, 42, ['west'], '{"channel":"west"}', {channel:{}}, {schedulable:[]}, {schedulable:'maybe'}]) {
    for (const ids_only of [false,true]) await api('/api/admin/pool/preview',{ids_only,filters},token,400);
    await api('/api/admin/pool/export',{filters},token,400);
  }
  assert.deepEqual(await selectAll({schedulable:'0',group_id:null}),{ids:[empty],count:1});
  assert.deepEqual((await api(pool+serialized+'/models',null,token)).models.map(r=>r.id),['alpha']);
  assert.deepEqual(await models(),['alpha']);
  await chat('alpha');
  await chat('beta',503);
  assert.deepEqual(calls,[['Bearer demo-text','alpha']]);
  const stock=async()=>(await api(channel,null,token)).channels.find(c=>c.name==='west');
  const change=(id,body)=>api(pool+id,body,token,200,'PATCH');
  for (const id of [serialized,legacy,report]) await change(id,{paused:true});
  const unavailable=await stock();
  assert.equal(unavailable.pool.active,4);
  assert.equal(unavailable.pool.available,0);
  assert.deepEqual(unavailable.available_models,[]);
  const health=async()=>(await api(channel+'/health-check-all',{},token)).results.find(c=>c.channel==='west');
  for(const body of [{},{model:'alpha'}]) {
    const result=await api(channel+'/west/test',body,token,503);
    assert.equal(result.detail,'暂无可用上游账号');
  }
  assert.equal((await health()).skipped,true);
  assert.equal(calls.length,1);
  await change(report,{paused:false,model_routes:{beta:'remote'}});
  const partial=await stock();
  assert.deepEqual(partial.available_models,['beta']);
  assert.equal(partial.pool.available,1);
  assert.equal((await health()).model,'beta');
  assert.equal((await api(channel+'/west/test',{},token)).model,'beta');
  assert.deepEqual(calls.slice(1),[['Bearer demo-report','remote'],['Bearer demo-report','remote']]);
  const plan={enabled:true,model:'beta',interval_seconds:1800};
  const savePlan=(body,code=200)=>api(pool+report+'/plan',body,token,code,'PUT');
  const history=()=>api(pool+report+'/tests',null,token);
  await savePlan(plan);
  await api(pool+report+'/test',{model:'beta'},token);
  const original=await history();
  assert.equal(original.history.length,1);
  await change(report,{model_routes:{alpha:'alpha'}});
  await savePlan({...plan,enabled:false,interval_seconds:600},400);
  await savePlan({...plan,enabled:false});
  await savePlan({enabled:false});
  await savePlan(plan,400);
  await api(pool+empty+'/plan',{...plan,enabled:false},token,400,'PUT');
  assert.deepEqual(await history(),{...original,plan:{...original.plan,enabled:0}});
  await change(report,{model_routes:null});
  assert.deepEqual(await history(),{...original,plan:{...original.plan,enabled:0}});
  for (const id of [serialized,legacy]) await change(id,{paused:false});
  assert.equal((await stock()).pool.available,3);
  await bind(serialized,[]);
  assert.deepEqual((await copy(legacy)).model_routes,{alpha:'alpha'});
  const noModels=await copy(empty);
  assert.deepEqual(noModels.model_routes,{});
  assert.equal(noModels.schedulable,false);
  await api(pool+noModels.id,{model_routes:null},token,200,'PATCH');
  assert.equal((await account(noModels.id)).schedulable,true);
  assert.deepEqual((await account(legacy)).model_routes,old);
  const exported=await api('/api/admin/pool/export',{ids:[serialized,legacy,empty],filters:{pool_kind:'key'}},token);
  assert.equal(exported.accounts.length,3);
  assert(exported.accounts.every(a=>a.account_type==='apikey'));
  const copies=exported.accounts.map((a,i)=>({...a,identity:'round-trip-'+i}));
  copies[0].account_type=''; // Legacy channel export, before the derived type was serialized.
  const file={content:JSON.stringify({...exported,accounts:copies}),pool_kind:'key'};
  const preview=await api('/api/admin/pool/import/preview',file,token);
  assert.equal(preview.imported,3,JSON.stringify(preview.items));
  const imported=await api('/api/admin/pool/import',file,token);
  assert.equal(imported.imported,3);
  assert.equal(imported.account_ids.length,3);
  for(const id of imported.account_ids) {
    const row=await account(id);
    const index=copies.findIndex(a=>a.identity===row.identity);
    assert.notEqual(index,-1);
    assert.deepEqual(row.model_routes,copies[index].credentials.api_key==='demo-none'?{}:{alpha:'alpha'});
  }
  const updateIds=[...imported.account_ids,noModels.id];
  const subset={alpha:'alpha'};
  for(const id of updateIds) await change(id,{model_routes:subset});
  const mixed=await api('/api/admin/pool/export',{ids:updateIds},token);
  mixed.accounts[0].model_routes=null;
  mixed.accounts[1].model_routes={};
  delete mixed.accounts[2].model_routes;
  mixed.accounts[3].model_routes={beta:'old'};
  mixed.accounts[3].note='invalid-update';
  mixed.accounts[3].proxy_key='only-on-failure';
  mixed.proxies=[{proxy_key:'only-on-failure',name:'unused',protocol:'http',host:'127.0.0.1',port:3141}];
  const proxies=async()=>(await api('/api/admin/pool/options',null,token)).proxies;
  const initialProxies=await proxies();
  const updateFile={content:JSON.stringify(mixed),pool_kind:'key',update_existing:true};
  const readSelections=async()=>Promise.all(updateIds.map(async id=>(await account(id)).model_routes));
  const dry=await api('/api/admin/pool/import/preview',updateFile,token);
  assert.deepEqual([dry.updated,dry.failed],[3,1]);
  assert.deepEqual(await proxies(),initialProxies);
  assert.deepEqual(await readSelections(),[subset,subset,subset,subset]);
  const done=await api('/api/admin/pool/import',updateFile,token);
  assert.deepEqual(done.items,dry.items);
  assert.deepEqual(await readSelections(),[null,{},subset,subset]);
  assert.notEqual((await account(updateIds[3])).note,'invalid-update');
  assert.deepEqual(await proxies(),initialProxies);
  assert.equal((await account(updateIds[3])).proxy_id,null);
  await stop();
  ({api,stop}=await start(env));
  ({token}=await api('/api/login',login));
  assert.deepEqual(await readSelections(),[null,{},subset,subset]);
  assert.deepEqual((await api(pool+empty+'/tests',null,token)).plan,disabledPlan);
  assert.deepEqual(await proxies(),initialProxies);
  const bindings=id=>api(catalog+'/bindings?model='+id,null,token);
  const edit=async (original_model,changes,code=200)=>{
    const {version,revision}=await bindings(original_model);
    await api(catalog,{model:original_model,original_model,version,revision,published:true,display_order:0,
      disabled_channels:[],...changes},token,code,'PUT');
  };
  await edit('alpha',{route_changes:[{channel:'west',upstream:'alpha'}]});
  assert.deepEqual((await account(legacy)).model_routes,old);
  await api(catalog,{model:'unbound',revision:0,published:false,display_order:0,disabled_channels:[]},token);
  await edit('unbound',{published:false,route_changes:[{channel:'west',upstream:null}]});
  assert.deepEqual((await account(legacy)).model_routes,old);
  const toggle=async allowed=>{
    const {version}=await bindings('beta');
    const expected_model_routes=(await account(legacy)).model_routes;
    await api(catalog+'/key',{model:'beta',account_id:legacy,allowed,version,
      channel:'west',expected_model_routes},token,200,'PATCH');
  };
  await toggle(true);
  assert.deepEqual((await account(legacy)).model_routes,{...old,beta:'remote'});
  assert.deepEqual((await account(legacy)).models,['alpha','beta']);
  await toggle(false);
  assert.deepEqual((await account(legacy)).model_routes,old);
  assert.deepEqual((await account(legacy)).models,['alpha']);

  await edit('beta',{model:'legacy'},409);
  const originalWest=(await api(channel,null,token)).channels.find(c=>c.name==='west');
  await edit('beta',{model:'legacy',route_changes:[{channel:'west',upstream:'changed'}]},409);
  const currentWest=(await api(channel,null,token)).channels.find(c=>c.name==='west');
  assert.equal(currentWest.key_version,originalWest.key_version);
  assert.deepEqual(currentWest.config.model_map,originalWest.config.model_map);
  assert.deepEqual((await account(legacy)).models,['alpha']);
  assert.deepEqual((await account(legacy)).model_routes,old);
  const unchanged=await bindings('beta');
  assert.equal(unchanged.channels.find(c=>c.name==='west').bound,true);
  assert.equal(unchanged.prices,1);
  assert.equal((await bindings('legacy')).prices,0);
  assert.deepEqual((await account(legacy)).group_ids,[]);
  await edit('beta',{model:'renamed'});
  assert.deepEqual((await account(legacy)).models,['alpha']);
  await bind(report,[1]);
  const identity=(await account(report)).identity;
  const send=(secret,model_routes,code=200)=>api('/admin/accounts',
    {channel:'west',identity,secret:{api_key:secret},meta:{model_routes}},token,code);
  await send('demo-updated',{alpha:'alpha'});
  await send('demo-rejected',{alpha:'wrong'},400);
  assert.deepEqual((await account(report)).model_routes,{alpha:'alpha'});
  assert.deepEqual(await models(),['alpha']);
  await chat('alpha');
  assert.deepEqual(calls.at(-1),['Bearer demo-updated','alpha']);
  await edit('alpha',{route_changes:[{channel:'west',upstream:'new-alpha'}]});
  assert.equal((await account(report)).model_routes,null);
});

test('pool export keeps historical keys from missing channels without widening model selection', async t => {
  const {start,dir}=fixture(t);
  const {DatabaseSync}=require('node:sqlite');
  const login={email:'missing-channel@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  await api('/api/admin/channels',{name:'west',base_url:'http://127.0.0.1:1/v1',models:['a','b']},token);
  const db=new DatabaseSync(path.join(dir,'fixture.db'));
  try {
    const add=db.prepare("INSERT INTO accounts(identity,channel,status,secret,meta) VALUES(?,?,'active',?,?)");
    const cases=[['inherited','west',null],['explicit','west',{a:'a'}],['empty','missing',{}],['old','missing',{retired:'upstream'}],['default','missing',null]];
    const ids=cases.map(([id,ch,model_routes])=>add.run(id,ch,JSON.stringify({api_key:'mock-'+id}),JSON.stringify({model_routes})).lastInsertRowid);
    for(const scope of [{ids},{filters:{pool_kind:'key'}}]){
      const {accounts}=await api('/api/admin/pool/export',scope,token);
      assert.equal(accounts.length,5);
      const byName=Object.fromEntries(accounts.map(a=>[a.identity,a]));
      assert.equal(byName.inherited.model_routes,null);
      assert.deepEqual(byName.explicit.model_routes,{a:'a'});
      assert.deepEqual(byName.empty.model_routes,{});
      assert.deepEqual(byName.old.model_routes,{});
      assert.equal(byName.default.model_routes,null);
    }
    assert.deepEqual(JSON.parse(db.prepare("SELECT meta FROM accounts WHERE identity='old'").get().meta).model_routes,{retired:'upstream'});
  } finally {db.close();}
});

test('incremental legacy reports merge valid mappings and roll back invalid changes', async t => {
  const {start,dir}=fixture(t);
  const login={email:'report-mapping@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  await api('/api/admin/channels',{name:'west',base_url:'http://127.0.0.1:1/v1',models:['alpha','beta']},token);
  const send=(api_key,model_routes,code=200)=>api('/admin/accounts',
    {channel:'west',identity:'script',secret:{api_key},meta:{model_routes}},token,code);
  const {id}=await send('fixture-first',{alpha:'alpha'});
  const detail=async()=>(await api('/api/admin/pool/accounts/'+id,null,token)).account;
  await send('fixture-second',{beta:'beta'});
  assert.deepEqual((await detail()).models,['alpha','beta']);
  await send('fixture-rejected',{alpha:null,beta:'wrong'},400);
  await send('fixture-rejected','{invalid',400);
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
  try {
    assert.equal(JSON.parse(db.prepare('SELECT secret FROM accounts WHERE id=?').get(id).secret).api_key,'fixture-second');
  } finally {db.close();}
  assert.deepEqual((await detail()).model_routes,{alpha:'alpha',beta:'beta'});
  await send('fixture-third',{beta:null});
  await send('fixture-fourth');
  assert.deepEqual((await detail()).model_routes,{alpha:'alpha'});
  await send('fixture-fifth',{alpha:null});
  assert.deepEqual((await detail()).model_routes,{});
  assert.deepEqual((await detail()).models,[]);
  await send('fixture-last',null);
  assert.equal((await detail()).model_routes,null);
  assert.deepEqual((await detail()).models,['alpha','beta']);
});

test('pending legacy reports rotate credentials without activating unmatched protected selections', async t => {
  const {start,dir}=fixture(t);
  const login={email:'pending-usage@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  await api('/api/admin/channels',{name:'west',base_url:'http://127.0.0.1:1/v1',models:['alpha','beta']},token);
  const usage={requests:23};
  const send=(key,meta,code=200)=>api('/admin/accounts',
    {channel:'west',identity:'history',secret:{api_key:key},meta},token,code);
  const {id}=await send('fixture-old',{usage,model_routes:{}});
  const accountPath='/api/admin/pool/accounts/'+id;
  await api(accountPath,{status:'unchecked',paused:true},token,200,'PATCH');
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
  try{
    const state=()=>db.prepare("SELECT status,secret,meta FROM accounts WHERE id=?").get(id);
    for(const routes of [{},{alpha:'retired'}]) {
      db.prepare('UPDATE accounts SET meta=? WHERE id=?').run(JSON.stringify({usage,admin_paused:true,model_routes:routes}),id);
      for(const [key,meta] of [['fixture-first',undefined],['fixture-second',{model_routes:{beta:'beta'}}]]) {
        await send(key,meta);
        const saved=state();
        assert.equal(saved.status,'unchecked');
        assert.equal(JSON.parse(saved.secret).api_key,key);
        assert.deepEqual(JSON.parse(saved.meta),{usage,admin_paused:true,model_routes:routes});
        await send('fixture-invalid',{model_routes:{beta:'wrong'}},400);
        await api(accountPath,{status:'active'},token,400,'PATCH');
        assert.deepEqual(state(),saved);
      }
    }
    await api(accountPath,{paused:false,model_routes:null},token,200,'PATCH');
    await send('fixture-matched');
    assert.equal(state().status,'active');
  }finally{db.close();}
});

test('legacy key reports validate routes but preserve existing usage and its model scope', async t => {
  const {start,dir}=fixture(t);
  const {DatabaseSync}=require('node:sqlite');
  const login={email:'legacy-usage@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  await api('/api/admin/channels',{name:'west',base_url:'http://127.0.0.1:1/v1',models:['alpha','beta']},token);
  const send=(key,meta,code=200)=>api('/admin/accounts',
    {channel:'west',identity:'history',secret:{api_key:key},meta},token,code);
  const usage={requests:12}, model_routes={alpha:'alpha'};
  const {id}=await send('fixture-a',{usage,model_routes});
  const detail=async()=>(await api('/api/admin/pool/accounts/'+id,null,token)).account;
  assert.deepEqual((await detail()).model_routes,model_routes);
  await send('fixture-b',{usage:{requests:0},model_routes:null});
  assert.deepEqual((await detail()).model_routes,model_routes);
  await send('fixture-c',{model_routes:{beta:'beta'}});
  await send('fixture-invalid',{model_routes:{beta:'wrong'}},400);
  assert.deepEqual((await detail()).models,['alpha']);
  const db=new DatabaseSync(path.join(dir,'fixture.db'));
  try {
    const stored=db.prepare("SELECT secret,meta FROM accounts WHERE id=?").get(id);
    assert.equal(JSON.parse(stored.secret).api_key,'fixture-c');
    assert.deepEqual(JSON.parse(stored.meta).usage,usage);
  } finally {db.close();}
});

test('catalog renames reject Unicode collisions on object and serialized Key selections', async t=>{
  const {start,dir}=fixture(t);
  const login={email:'rename@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const catalog='/api/admin/models',channel='/api/admin/channels';
  const bindings=name=>api(catalog+'/bindings?model='+encodeURIComponent(name),null,token);
  await api(channel,{name:'west',base_url:'http://127.0.0.1:1/v1',models:['alpha','beta']},token);
  await api('/api/admin/pricing',{model_pattern:'alpha',billing_mode:'token',input_price:1,output_price:2},token);
  const [id]=(await api(channel+'/west/keys',{key:'fixture-unicode'},token)).account_ids;
  const row=async()=>(await api('/api/admin/pool/accounts/'+id,null,token)).account;
  const rename=async(model,code)=>{
    const {revision,version}=await bindings('alpha');
    return api(catalog,{original_model:'alpha',model,revision,version,published:true,display_order:0,
      disabled_channels:[]},token,code,'PUT');
  };
  const current={alpha:'alpha','Ä':'obsolete'};
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
  try{
    const raw=()=>db.prepare('SELECT id,meta,group_ids,updated_at FROM accounts WHERE id=?').get(id);
    for(const model_routes of [JSON.stringify(current),current]){
      db.prepare('UPDATE accounts SET meta=?,group_ids=? WHERE id=?').run(JSON.stringify({model_routes}),'[1]',id);
      const before=await bindings('alpha'),stored=raw();
      await rename('ä',409);
      assert.deepEqual(raw(),stored);
      const after=await bindings('alpha');
      assert.equal(after.version,before.version);
      assert.equal(after.prices,1);
      assert.equal((await bindings('ä')).prices,0);
      assert.deepEqual((await row()).model_routes,current);
    }
    await rename('Alpha',200);
    const {version}=await bindings('beta');
    await api(catalog+'/key',{model:'beta',channel:'west',account_id:id,allowed:true,
      expected_model_routes:(await row()).model_routes,version},token,200,'PATCH');
    assert.deepEqual((await row()).model_routes,{Alpha:'alpha','Ä':'obsolete',beta:'beta'});
    assert.equal((await bindings('Alpha')).prices,1);
  }finally{db.close()}
});

test('catalog mapping changes validate the resulting channel before clearing Key selections', async t => {
  const {start}=fixture(t);
  const login={email:'route-scope@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const channels='/api/admin/channels', root='/api/admin/models', pool='/api/admin/pool';
  const config={name:'west',base_url:'http://127.0.0.1:1/v1',models:['alpha','beta','gamma']};
  await api(channels,config,token);
  const {account_ids:[id]}=await api(channels+'/west/keys',{keys:['mock-scope']},token);
  const account=async()=>(await api(pool+'/accounts/'+id,null,token)).account;
  const pick={alpha:'alpha',beta:'beta'};
  await api(pool+'/accounts/'+id,{model_routes:pick},token,200,'PATCH');
  const add=async(model,code)=>{
    const {version}=await api(root+'/bindings',null,token);
    return api(root,{model,revision:0,published:true,display_order:0,disabled_channels:[],version,
      route_changes:[{channel:'west',upstream:'remote'}]},token,code);
  };
  await add('Alpha',400);
  assert.deepEqual((await account()).model_routes,pick);
  const snapshot=async()=>(await api(channels,null,token)).channels.find(c=>c.name==='west');
  const before=await snapshot(),original=await account();
  for(const duplicate of [
    [...config.models,''],[' ','alpha','beta'],['alpha',null,'beta'],['alpha',1,'beta'],
    Array.from({length:1001},(_,i)=>'oversize-'+i),
    [...config.models,'alpha'],[...config.models,' alpha '],[...config.models,'Alpha'],
    'alpha,beta,gamma,alpha','alpha\nbeta\ngamma\n ALPHA ',
  ]){
    await api(channels+'/west',{...config,models:duplicate,expected_key_version:before.key_version},token,400,'PATCH');
    const after=await snapshot();
    assert.equal(after.key_version,before.key_version);
    assert.deepEqual(after.models,before.models);
    const row=await account();
    assert.deepEqual(row.model_routes,pick);
    assert.deepEqual(row.group_ids,original.group_ids);
  }
  await api(channels+'/west',{...config,models:[...config.models,'Alpha']},token,400,'PATCH');
  assert.deepEqual((await account()).model_routes,pick);
  await add('delta',200);
  assert.equal((await account()).model_routes,null);
  const {version}=await api(root+'/bindings?model=beta',null,token);
  await api(root+'/key',{account_id:id,model:'beta',allowed:false,expected_model_routes:null,version},token,200,'PATCH');
  assert.deepEqual((await account()).model_routes,{alpha:'alpha',gamma:'gamma',delta:'remote'});
  const models=Array.from({length:1000},(_,i)=>'m'+i);
  await api(channels+'/west',{...config,models},token,200,'PATCH');
  await api(pool+'/accounts/'+id,{model_routes:{m0:'m0'}},token,200,'PATCH');
  const full=await snapshot(),limited=await account();
  await add('overflow',400);
  await api(channels+'/west',{...config,models:[...models,'m999']},token,400,'PATCH');
  await api(channels+'/west',{...config,models:[...models,'overflow']},token,400,'PATCH');
  const unchanged=await snapshot();
  assert.equal(unchanged.key_version,full.key_version);
  assert.deepEqual(unchanged.models,models);
  assert.deepEqual((await account()).group_ids,limited.group_ids);
  assert.deepEqual((await account()).model_routes,{m0:'m0'});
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
  const key=(await api('/api/keys',{route_group_id:gid,name:'consumer'},token)).key;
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
  await patch(source,{...detach,upstream:'wrong'},400);
  assert.deepEqual(await version(source),{version:detach.version,revision:detach.revision});
  assert.equal((await acct()).model_routes,null);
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
  const {key}=await api('/api/keys',{route_group_id:gid,name:'base'},token);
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
  assert.deepEqual(summary.route_groups.map(g=>[g.id,g.key_access,g.rate_multiplier]),
    [[gid,'public',0.5],[id,'exclusive',0.25]]);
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
  const {key}=await api('/api/keys',{route_group_id:group.id,name:'demo'},token);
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

test('reasoning effort in the frozen price matches dispatch across aliases and overrides',async t=>{
  const {start,listen}=fixture(t);
  const calls=[];
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req)raw+=chunk;
    const b=JSON.parse(raw);
    calls.push([req.url,b.reasoning_effort,b.reasoning]);
    res.writeHead(200,{'content-type':'application/json'});
    res.end(JSON.stringify(req.url.endsWith('/responses')?
      {id:'resp_test',status:'completed',output:[{type:'message',role:'assistant',content:[{type:'output_text',text:'ok'}]}],
        usage:{input_tokens:20,output_tokens:2}}:
      {choices:[{message:{role:'assistant',content:'ok'},finish_reason:'stop'}],usage:{prompt_tokens:20,completion_tokens:2}}));
  }));
  const login={email:'effort@example.org',password:'fixture-efforts'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const group=await api('/api/admin/groups',{name:'effort',key_access:'public',billing_policy:'balance',rate_multiplier:1},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:2,notes:'fixture'},token);
  const {key}=await api('/api/keys',{route_group_id:group.id,name:'effort',quota:2},token);
  for(const [model,chat_path,param_override] of [
    ['flat','/chat/completions',{}],['nested','/responses',{}],
    ['flat-over','/chat/completions',{reasoning:{effort:'high'}}],
    ['nested-over','/responses',{reasoning_effort:'high'}],
    ['clear','/responses',{reasoning_effort:null}],
  ]){
    await api('/api/admin/channels',{name:model+'-provider',models:[model],chat_path,param_override,
      api_key:'fixture',account:{group_ids:[group.id]},base_url:'http://127.0.0.1:'+port+'/v1'},token);
    await api('/api/admin/pricing',{model_pattern:model,billing_mode:'token',input_price:3,output_price:10,
      price_rules:{effort:{low:1,high:3}}},token);
  }
  for(const [index,[model,native,top,nested,expected]] of [
    ['flat',true,'low','high','high'],['flat',true,'high',undefined,'high'],
    ['flat',true,null,'high','high'],['flat-over',false,'low',undefined,'high'],
    ['nested',false,'high','low','high'],['nested',true,'high',undefined,'high'],
    ['nested-over',true,undefined,'low','high'],['clear',true,undefined,'high',undefined],
  ].entries()){
    const id='effort-'+index;
    const body=native?{input:'test',max_output_tokens:10}:{messages:[{role:'user',content:'test'}],max_tokens:10};
    await api(native?'/v1/responses':'/v1/chat/completions',{...body,model,reasoning_effort:top,
      reasoning:{effort:nested,summary:'auto'}},key,200,'POST',{'X-Request-ID':id});
    const [url,flat,options]=calls.shift();
    const responses=url.endsWith('/responses');
    assert.equal(responses?options?.effort:flat,expected,id);
    if(responses)assert.equal(options.summary,'auto');
    const row=(await api('/api/admin/usage?request_id='+id,null,token)).logs[0];
    assert.equal(row.pricing_snapshot.reasoning_effort,expected,id);
    assert.ok(Math.abs(row.actual_cost-(expected?0.00024:0.00008))<1e-12,id);
  }
});

test('Messages counts and reserves tool history once and replays a skipped usage insert', async t=>{
  const {start,listen,dir}=fixture(t);
  const model='meter-tools', calls=[];
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req)raw+=chunk;
    calls.push(JSON.parse(raw));
    res.writeHead(200,{'content-type':'application/json'});
    res.end(JSON.stringify({choices:[{message:{role:'assistant',content:'hello'},finish_reason:'stop'}],
      usage:{completion_tokens:5}}));
  }));
  const login={email:'tools@example.org',password:'local-tool-fixture'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const group=await api('/api/admin/groups',{name:'tools',key_access:'public',billing_policy:'balance',rate_multiplier:1},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:5,notes:'fixture'},token);
  await api('/api/admin/channels',{name:'tools',models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
    api_key:'fixture',account:{group_ids:[group.id]}},token);
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'token',input_price:1000,output_price:2000},token);
  const {key}=await api('/api/keys',{route_group_id:group.id,name:'meter-tools',quota:5},token);
  const request={model,max_tokens:10,system:'answer the question',messages:[
    {role:'user',content:'what is it?'},
    {role:'assistant',content:[{type:'tool_use',id:'call_test',name:'lookup',input:{text:'long input '.repeat(120)}}]},
    {role:'user',content:[{type:'tool_result',tool_use_id:'call_test',content:'large output '.repeat(120)}]},
  ]};
  const {input_tokens:count}=await api('/v1/messages/count_tokens',request,key);
  assert.ok(count>400);
  const send=(id,expected=200)=>api('/v1/messages',request,key,expected,'POST',{'X-Request-ID':id});
  const database=require('node:sqlite').DatabaseSync;
  const db=new database(path.join(dir,'fixture.db'),{timeout:3000});
  try {
    const hold=id=>db.prepare('SELECT id,state,input_estimate,usage_id FROM wallet_holds WHERE request_id=?').get(id);
    const cost=(count+10)/1000;
    const check=async n=>{
      const used=(await api('/api/keys',null,token)).keys[0].used_quota;
      assert.ok(Math.abs(used-n*cost)<1e-10);
      assert.ok(Math.abs((await api('/api/billing',null,token)).balance-(5-n*cost))<1e-10);
      assert.equal(db.prepare("SELECT count(*) n FROM credit_ledger WHERE reason='usage'").get().n,n);
      assert.equal(db.prepare("SELECT count(*) n FROM usage_logs WHERE model=?").get(model).n,n);
    };
    const reply=await send('history');
    assert.equal(calls[0].messages.filter(m=>m.role==='tool').length,1);
    assert.equal(hold('history').input_estimate,count);
    assert.equal(reply.usage.input_tokens,count);
    const row=(await api('/api/admin/usage?request_id=history',null,token)).logs[0];
    assert.deepEqual([row.input_tokens,row.output_tokens,row.token_source],[count,5,'estimate']);
    await check(1);
    db.exec("CREATE TRIGGER skip_usage BEFORE INSERT ON usage_logs BEGIN SELECT RAISE(IGNORE); END");
    await send('skip-log',500);
    const pending=hold('skip-log');
    assert.deepEqual([pending.state,pending.usage_id],['pending',null]);
    await check(1);
    db.exec('DROP TRIGGER skip_usage');
    const [first,second]=await Promise.all([1,2].map(()=>api('/api/ops/funds/retry/'+pending.id,{},token)));
    assert.deepEqual(first,second);
    await check(2);
    assert.equal(hold('skip-log').state,'settled');
    assert.equal(calls.length,2);
  } finally {db.close();}
});

test('header-only cache writes bill the same prompt once through Chat and Messages',async t=>{
  const {start,listen,dir}=fixture(t);
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req)raw+=chunk;
    const body=JSON.parse(raw);
    const native=body.model==='messages-cache';
    res.setHeader('Msh-Usage-Cache-Write-Tokens-5m','30');
    res.setHeader('Msh-Usage-Cache-Write-Tokens-1h','0');
    const usage=native?{input_tokens:50,cache_read_input_tokens:20,output_tokens:10}:
      {prompt_tokens:100,prompt_tokens_details:{cached_tokens:20},completion_tokens:10};
    if(body.stream){
      const event=value=>'data: '+JSON.stringify(value)+'\n\n';
      res.writeHead(200,{'content-type':'text/event-stream'});
      if(native) return res.end([
        {type:'message_start',message:{id:'fixture',usage:{input_tokens:50,cache_read_input_tokens:20}}},
        {type:'content_block_start',index:0,content_block:{type:'text',text:'ok'}},
        {type:'content_block_stop',index:0},
        {type:'message_delta',delta:{stop_reason:'end_turn'},usage:{output_tokens:10}},
        {type:'message_stop'},
      ].map(event).join(''));
      return res.end(event({choices:[{index:0,delta:{content:'ok'},finish_reason:'stop'}]})+
        event({choices:[],usage})+'data: [DONE]\n\n');
    }
    res.writeHead(200,{'content-type':'application/json'});
    res.end(JSON.stringify(native?
      {id:'fixture',type:'message',role:'assistant',content:[{type:'text',text:'ok'}],stop_reason:'end_turn',usage}:
      {choices:[{message:{role:'assistant',content:'ok'},finish_reason:'stop'}],usage}));
  }));
  const login={email:'cache-headers@example.org',password:'cache-header-fixture'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const group=await api('/api/admin/groups',{name:'cache',key_access:'public',billing_policy:'balance',rate_multiplier:1},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:2,notes:'fixture'},token);
  const {key}=await api('/api/keys',{route_group_id:group.id,name:'cache',quota:2},token);
  for(const model of ['chat-cache','messages-cache']){
    const native=model==='messages-cache';
    await api('/api/admin/channels',{name:model+'-provider',models:[model],api_key:'fixture',
      type:native?'anthropic-messages':'openai',base_url:(native?'https':'http')+'://127.0.0.1:'+port+'/v1',
      account:{group_ids:[group.id]}},token);
    await api('/api/admin/pricing',{model_pattern:model,billing_mode:'token',input_price:2,output_price:4,
      cache_read_price:0.5,cache_write_price:6,...(model==='messages-cache'?{price_rules:{cache_write_1h_price:12}}:{})},token);
  }
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
  try{db.prepare("UPDATE channels SET base_url=? WHERE name='messages-cache-provider'").run('http://127.0.0.1:'+port+'/v1');}
  finally{db.close();}
  await api('/api/admin/channels/messages-cache-provider/switch',{disabled:false},token,200,'PATCH');
  // Chat reports all 100 input tokens together. Messages separates them into 50 + 20 + 30.
  // Both cost (50*2 + 20*0.5 + 30*6 + 10*4) / 1e6, despite the requested one-hour TTL.
  for(const model of ['chat-cache','messages-cache'])for(const stream of [false,true]){
    const id=model+'-'+stream;
    const reply=await api('/v1/chat/completions',{model,messages:[{role:'user',content:'ok'}],
      prompt_cache_options:{mode:'implicit',ttl:'1h'},stream},key,200,'POST',{'X-Request-ID':id});
    if(stream)assert.match(reply,/\[DONE\]/);
    const row=(await api('/api/admin/usage?request_id='+id,null,token)).logs[0];
    const snap=row.pricing_snapshot;
    assert.deepEqual([row.input_tokens,row.output_tokens,snap.cache_read_tokens,snap.cache_write_tokens,
      snap.total_ctx,row.token_source],[50,10,20,30,100,'upstream'],id);
    if(model==='messages-cache')assert.deepEqual([snap.cache_write_5m_tokens,snap.cache_write_1h_tokens],[30,0]);
    assert.ok(Math.abs(row.actual_cost-0.00033)<1e-12);
    assert.ok(Math.abs(row.ledger_amount+0.00033)<1e-12);
  }
  assert.ok(Math.abs((await api('/api/billing',null,token)).balance-1.99868)<1e-12);
  assert.ok(Math.abs((await api('/api/keys',null,token)).keys[0].used_quota-0.00132)<1e-12);
  const converted=await api('/v1/messages',{model:'chat-cache',max_tokens:10,
    messages:[{role:'user',content:'test'}]},key);
  assert.deepEqual([converted.usage.input_tokens,converted.usage.cache_read_input_tokens,
    converted.usage.cache_creation_input_tokens],[50,20,30]);
});

test('official pricing bills Kimi Flash 1h writes once, with measured TTLs overriding the requested duration', async t => {
  const {start,listen}=fixture(t);
  const model='flash-alias', source='kimi-k3.2-flash', plain='plain-model';
  const seen=[];
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req)raw+=chunk;
    const body=JSON.parse(raw), id=body.messages.at(-1).content;
    seen.push([body.model,body.prompt_cache_options?.ttl]);
    const usage={prompt_tokens:20000,completion_tokens:500,
      prompt_tokens_details:{cached_tokens:2000,cache_write_tokens:id==='no-write'?0:6000}};
    if(id==='mixed'||id==='locked'){
      res.setHeader('Msh-Usage-Cache-Write-Tokens-5m',id==='mixed'?2000:6000);
      res.setHeader('Msh-Usage-Cache-Write-Tokens-1h',id==='mixed'?4000:0);
    }
    if(body.stream){
      res.setHeader('Content-Type','text/event-stream');
      const event=v=>'data: '+JSON.stringify(v)+'\n\n';
      return res.end(event({choices:[{index:0,delta:{content:'ok'},finish_reason:'stop'}]})+
        event({choices:[],usage})+'data: [DONE]\n\n');
    }
    res.setHeader('Content-Type','application/json');
    res.end(JSON.stringify({choices:[{message:{role:'assistant',content:'ok'},finish_reason:'stop'}],usage}));
  }));
  const login={email:'kimi-ttl@example.org',password:'local-kimi-ttl-fixture'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const path='/api/admin/pricing',official=path+'/official';
  const {pricing,version}=await api(official,null,token);
  const rule=pricing.find(r=>r.model_pattern===source);
  assert.equal(rule.price_rules.cache_write_1h_price,0.6);
  const preview=await api(official+'/preview',{version,rule,in_tok:12000,out_tok:500,cache_read:2000,
    cache_write:2000,cache_write_1h:4000},token);
  const close=(a,b)=>assert.ok(Math.abs(a-b)<1e-12,a+' vs '+b);
  close(preview.cache_write_sample,0.007212);
  const group=await api('/api/admin/groups',{name:'flash',key_access:'public',billing_policy:'balance',rate_multiplier:0.5},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:2,notes:'fixture'},token);
  await api('/api/admin/channels',{name:'kimi-local',base_url:'http://127.0.0.1:'+port+'/v1',api_key:'fixture',
    models:[model,plain],model_map:{[model]:source},account:{group_ids:[group.id]}},token);
  await api(path,{model_pattern:model,price_rules:{official_model:source,official_revision:rule.revision}},token);
  await api(path,{model_pattern:plain,billing_mode:'token',input_price:0.3,output_price:1.2,cache_read_price:0.006,cache_write_price:0.3},token);
  const {key}=await api('/api/keys',{route_group_id:group.id,name:'flash-ttl',quota:1},token);
  let balance=2;
  // Prompt totals already include all reads and writes. The last three
  // cases have no chargeable 1h writes despite an explicit 1h request.
  for(const [id,cost] of [['default',0.006012],['hour',0.007812],['mixed',0.007212],
    ['locked',0.006012],['no-write',0.006012],['plain',0.006012]]){
    const options=id==='default'?undefined:{mode:'implicit',ttl:'1h'};
    await api('/v1/chat/completions',{model:id==='plain'?plain:model,messages:[{role:'user',content:id}],
      prompt_cache_options:options,stream:id==='mixed'},key,200,'POST',{'x-request-id':id});
    assert.deepEqual(seen.shift(),[id==='plain'?plain:source,options?.ttl]);
    const row=(await api('/api/admin/usage?request_id='+id,null,token)).logs[0];
    close(row.cost,cost);
    close(row.actual_cost,cost*0.5);
    close(-row.ledger_amount,cost*0.5);
    balance-=cost*0.5;
    const s=row.pricing_snapshot;
    assert.deepEqual([s.total_ctx,s.cache_write_tokens,s.cache_read_tokens],[20000,id==='no-write'?0:6000,2000]);
    if(id==='hour')assert.equal(s.cache_write_1h_tokens,6000);
    if(id==='mixed')assert.deepEqual([s.cache_write_5m_tokens,s.cache_write_1h_tokens,
      s.cache_write_5m_price,s.cache_write_1h_price],[2000,4000,0.3,0.6]);
  }
  close((await api('/api/billing',null,token)).balance,balance);
  const bill=(await api('/api/wallet?query=mixed',null,token)).items[0];
  assert.deepEqual([bill.cache_write_1h_tokens,bill.cache_write_1h_price],[4000,0.6]);
  const [fields,line]=(await api('/api/usage/export.csv?request_id=mixed',null,token)).trim().split(/\r?\n/);
  assert.equal(Number(line.split(',')[fields.split(',').indexOf('cache_write_1h_tokens')]),4000);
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
  const flash = {litellm_provider:'moonshot',mode:'chat',source:'https://platform.kimi.ai/docs/pricing/chat',
    input_cost_per_token:3e-7,output_cost_per_token:1.2e-6,cache_read_input_token_cost:6e-9,
    cache_creation_input_token_cost:3e-7};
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
        'moonshot/kimi-k3.2-flash':flash,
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
  assert.equal(row(first,'kimi-k3.2-flash').price_rules.cache_write_1h_price,0.6);
  flash.cache_creation_input_token_cost_above_1hr=6e-7;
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
  const {key}=await api('/api/keys',{route_group_id:group.id,name:'demo'},token);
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

async function checkServerResources(root, api, admin, buyer) {
  const route = '/api/admin/resources';
  for (const path of [route, route + '?window=24h']) {
    await api(path, null, null, 401);
    await api(path, null, buyer, 403);
  }
  await api(route + '?window=', null, admin, 400);
  await api(route + '?window=7d', null, admin, 400);
  const response = await fetch(root + route, {
    headers: { Authorization: 'Bearer ' + admin }, redirect: 'manual', signal: AbortSignal.timeout(15000),
  });
  assert.equal(response.status, 200);
  assert.equal(response.headers.get('cache-control'), 'no-store');
  let report = await response.json();
  // A freshly started server may still be waiting for its first OS read.
  for (let attempt = 0; report.samples?.length === 0 && attempt < 30; ++attempt) {
    assert.equal(report.latest, null);
    await new Promise(resolve => setTimeout(resolve, 100));
    report = await api(route, null, admin);
  }
  assertResourceWindow(report, 300, 5);
  for (const [window, seconds, step] of [['5m', 300, 5], ['1h', 3600, 30], ['24h', 86400, 300]]) {
    assertResourceWindow(await api(route + '?window=' + window, null, admin), seconds, step);
  }
}

function assertResourceWindow(report, seconds, step) {
  const { server_time, interval_secs, window_secs, sample_secs, samples, latest } = report;
  assert.ok(Number.isInteger(server_time) && server_time > 0);
  assert.equal(interval_secs, 5);
  assert.equal(window_secs, seconds);
  assert.equal(sample_secs, step);
  assert.ok(Array.isArray(samples) && samples.length > 0 && samples.length <= seconds / step + 1);
  assert.equal(latest.at, samples.at(-1).at);
  if (step === interval_secs) assert.deepEqual(latest, samples.at(-1));
  let previous = server_time - window_secs - 1;
  for (const sample of samples) {
    assert.ok(Number.isInteger(sample.at) && sample.at > previous && sample.at <= server_time);
    previous = sample.at;
    for (const key of ['cpu_percent', 'logical_cpus', 'memory_total', 'memory_used', 'swap_total',
      'swap_used', 'disk_total', 'disk_available', 'rx_bps', 'tx_bps', 'uptime_secs']) {
      const value = sample[key];
      assert.ok(value === null || (Number.isFinite(value) && value >= 0), key);
    }
    if (sample.cpu_percent !== null) assert.ok(sample.cpu_percent <= 100);
  }
}

test('resource history survives restart and respects the disk reserve', async t => {
  const { start, dir } = fixture(t);
  const route = '/api/admin/resources';
  const file = path.join(dir, 'fixture.db.resources');
  const login = {email:'resources@example.org', password:'resources-fixture-only'};
  const original = await start({AUTO_SETUP:'true', ADMIN_EMAIL:login.email, ADMIN_PASSWORD:login.password});
  const { token } = await original.api('/api/login', login);

  async function readings(app, ready) {
    const deadline = Date.now() + 15000;
    do {
      const report = await app.api(route, null, token);
      if (ready(report)) {
        assertResourceWindow(report, 300, 5);
        return report;
      }
      await new Promise(resolve => setTimeout(resolve, 250));
    } while (Date.now() < deadline);
    assert.fail('Timed out waiting for a new resource sample');
  }
  function historyBytes() {
    const { size } = fs.statSync(file);
    assert.ok(size > 0 && size < 9 * 1024 * 1024);
    return fs.readFileSync(file);
  }

  const before = await readings(original, r => r.samples.length >= 2);
  assert.equal(before.history_persistent, true);
  await original.stop();
  const stored = historyBytes();
  function assertHistoryRestored(report) {
    for (const old of before.samples) {
      const sample = report.samples.find(s => s.at === old.at);
      assert.ok(sample, 'missing pre-restart sample at ' + old.at);
      assert.equal(sample.memory_used, old.memory_used);
      assert.equal(sample.disk_available, old.disk_available);
    }
  }

  // Restored samples alone must not count as evidence that the live probe still works.
  const low = await start({BITAPI_DISK_RESERVE_BYTES:'9007199254740991'});
  const fallback = await readings(low, r => r.latest?.at > before.latest.at);
  assert.equal(fallback.history_persistent, false);
  assertHistoryRestored(fallback);
  assert.equal((await low.api('/health')).ok, true);
  await low.stop();
  assert.ok(historyBytes().equals(stored), 'low space must leave recent persisted readings intact');

  const restored = await start();
  const after = await readings(restored, r => r.latest?.at > fallback.latest.at);
  assert.equal(after.history_persistent, true);
  assertHistoryRestored(after);
  for (const [window, seconds, step] of [['1h', 3600, 30], ['24h', 86400, 300]]) {
    const report = await restored.api(route + '?window=' + window, null, token);
    assertResourceWindow(report, seconds, step);
    assert.equal(report.history_persistent, true);
    assert.equal(Math.floor(report.samples[0].at / step), Math.floor(before.samples[0].at / step));
  }
  await restored.stop();
  assert.ok(!historyBytes().equals(stored), 'persistence must resume after space recovers');
});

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
  const group = await api('/api/admin/groups', {name: 'paid', key_access: 'public', billing_policy: 'balance', rate_multiplier: 1,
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
  const key = async quota => (await api('/api/keys', { route_group_id: group.id, name: 'local-' + quota, quota, allowed_models: ['local'] }, buyer)).key;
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
  await checkServerResources(root, api, admin, buyer);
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
  const {key}=await api("/api/keys",{route_group_id:1,name:"consumer"},token);
  const chat=(model,status)=>api("/v1/chat/completions",{model,messages:[{role:"user",content:"check"}]},key,status);
  const before=calls.length;
  await chat("second",503);
  const shared=(await api('/api/admin/pool?channel=fixture',null,token)).accounts.find(row=>row.shared_key);
  await api('/api/admin/groups/1',{account_ids:[shared.id],expected_account_ids:[]},token,200,'PATCH');
  await chat("first",503);
  assert.equal(calls.length,before);
  await chat("second",200);
  assert.deepEqual(calls.at(-1),["Bearer fixture-share","beta"]);
  const preview=await api('/api/admin/pool/preview',{ids:[shared.id],filters:{pool_kind:'key'}},token);
  const countBeforeChange=calls.length;
  await api('/api/admin/channels/fixture',{base_url:'http://127.0.0.1:'+port+'/v1',models:['first','second'],
    model_map:{first:'alpha',second:'beta'}},token,200,'PATCH');
  const stale=await api('/api/admin/pool/bulk',{action:'test',ids:[shared.id],pool_kind:'key',
    versions:{[shared.id]:preview.targets[0].version}},token);
  assert.equal(stale.results[0].ok,false);
  assert.match(stale.results[0].message,/重新预览/);
  assert.equal(calls.length,countBeforeChange);
  assert.deepEqual((await api('/api/admin/pool/accounts/'+shared.id,null,token)).account.models,['second']);
  await chat("first",503);
  await chat("third",503);
  const bindings=async id=>api('/api/admin/models/bindings?model='+id,null,token);
  const changeTarget=target=>api('/api/admin/channels/fixture',{base_url:'http://127.0.0.1:'+port+'/v1',
    models:['first','second'],model_map:{first:'alpha',second:target}},token,200,'PATCH');
  await changeTarget('new-beta');
  await chat('second',503);
  const snapshot=await bindings('second');
  assert.equal(snapshot.channels.find(c=>c.name==='fixture').overrides,0);
  assert.equal(snapshot.rename_locked,true);
  const saved={original_model:'second',version:snapshot.version,revision:snapshot.revision,
    published:true,display_order:0,disabled_channels:[],title:'Shared model'};
  await api('/api/admin/models',{...saved,model:'renamed'},token,409,'PUT');
  await api('/api/admin/models',{...saved,model:'second'},token,200,'PUT');
  await changeTarget('beta');
  await api(plugin,{action:"delete",confirm:"other"},token,400);
  assert.equal((await read()).rewarded_count,1);
  await api(plugin,{action:"delete",confirm:"shared-key"},token);
  await api(plugin,{action:"install"},token,409);
  assert.equal((await api("/api/admin/plugins",null,token)).shared,null);
  await probe("second",400);
  assert.equal((await api("/api/admin/share/contributions",null,token)).contributions.length,1);
  await chat("second",200);
});

test('Messages configuration and channel state survive restart independently of plugins',async t=>{
  const {start}=fixture(t);
  const login={email:'native-channel@example.org',password:'local-fixture-test'};
  const env={AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password};
  const {api,stop}=await start(env);
  const {token}=await api('/api/login',login);
  const root='/api/admin/plugins',type='anthropic-messages',old=root+'/providers/'+type;
  assert(!(await api(root,null,token)).providers.some(p=>p.id===type));
  for(const action of ['install','enable','disable','delete'])await api(old,{action,confirm:type},token,404);
  await api(old+'/models',{},token,404);
  const channels='/api/admin/channels',west=channels+'/west';
  const spec={name:'west',type,base_url:'https://127.0.0.1:1',models:['alpha'],model_map:{alpha:'beta'}};
  await api(channels,{...spec,base_url:'http://127.0.0.1:1'},token,400);
  await api(channels,{...spec,api_key:'fixture-west'},token);
  await api(west,{...spec,type:'openai'},token,409,'PATCH');
  const edited=await api(west,{...spec,base_url:spec.base_url+'/proxy/v1'},token,200,'PATCH');
  assert.equal(edited.channel.disabled,true);
  await stop();
  const next=await start(env);
  const read=async()=>(await next.api(channels,null,token)).channels.find(c=>c.name==='west');
  const row=await read();
  assert.equal(row.type,type);
  assert.equal(row.kind,'chat');
  assert.equal(row.streaming,true);
  assert.deepEqual(row.test_models,['alpha']);
  assert.equal(row.config.base_url,spec.base_url+'/proxy/v1');
  assert.deepEqual(row.config.model_map,spec.model_map);
  assert.equal(row.disabled,true);
  assert.equal(row.plugin_blocked,false);
  await next.api(west+'/switch',{disabled:false},token,200,'PATCH');
  assert.equal((await read()).disabled,false);
  assert(!(await next.api(root,null,token)).providers.some(p=>p.id===type));
});

test('permanent plugin deletion survives restart and blocks stale actions',async t=>{
  const {start,dir}=fixture(t);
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
  const pkg='github:example/probe',integrity='fixture';
  const provider='mp-'+require('node:crypto').createHash('sha256').update(pkg+'/chat').digest('hex').slice(0,24);
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
  try{
    db.prepare("INSERT INTO settings(key,value) VALUES('magpie_packages',?)")
      .run(JSON.stringify({[pkg]:{version:'1.0.0',integrity,providers:{[provider]:{remote:'chat'}}}}));
  }finally{db.close()}
  const providerPath=root+'/providers/'+provider;
  await api(providerPath,{action:'delete',confirm:provider,integrity},token);
  await stop();
  const next=await start(env);
  const items=await next.api(root,null,token);
  assert(!items.deployed.some(p=>p.id===id));
  assert(!items.providers.some(p=>p.id===provider));
  await next.api(deployed,{id,action:'enable'},token,404);
  await next.api(providerPath,{action:'install'},token,404);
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
  const group=await api('/api/admin/groups',{name:'images',key_access:'public',billing_policy:'balance',rate_multiplier:0.5},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:2,notes:'fixture'},token);
  await api('/api/admin/channels',{name:'image-price',type:'openai',api_key:'local-test',base_url:base+'/v1',
    models:[model],model_map:{[model]:id},account:{group_ids:[group.id]}},token);
  await api(path,{model_pattern:model,price_rules:{official_model:id,official_revision:rule.revision}},token);
  const {key}=await api('/api/keys',{route_group_id:group.id,name:'image-test',quota:1,allowed_models:[model]},token);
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
  const group = await api('/api/admin/groups',{name:'images',key_access:'public',billing_policy:'balance',rate_multiplier:1,
    supported_models:['*'],concurrency_limit:0},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:5,notes:'fixture'},token);
  const model = 'local-image';
  await api('/api/admin/channels',{name:'test-edits',type:'image',api_key:'test-key',account:{group_ids:[group.id]},
    base_url:'http://127.0.0.1:'+upstream+'/v1',models:[model]},token);
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'per_request',per_request_price:1},token);
  const {key} = await api('/api/keys',{route_group_id:group.id,name:'image-test',quota:2,allowed_models:[model]},token);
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

test('adding a missing Key checks the groups retained on a historical account', async t=>{
  const {start,dir}=fixture(t);
  const login={email:'retained@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const auth=(await api('/api/login',login)).token;
  const ch='/api/admin/channels',pool='/api/admin/pool';
  const config={type:'openai',base_url:'http://127.0.0.1:1/v1',models:['alpha']};
  await api(ch,{...config,name:'west'},auth);
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
  try {
    db.prepare("INSERT INTO groups(id,name) VALUES(?,?)").run(50000,'secondary');
    db.prepare("INSERT INTO accounts(id,channel,identity,status,account_type,secret,group_ids) VALUES(1,'west','unassigned','active','apikey','{}','[1]')").run();
    await api(ch+'/west',{...config,group_ids:[50000]},auth,200,'PATCH');
    const row=()=>db.prepare("SELECT secret,group_ids FROM accounts WHERE id=1").get();
    const update={credentials:{api_key:'fixture-new'},expected_group_ids:[1]};
    for(const secret of ['{}','{"api_key":false}']){
      db.prepare("UPDATE accounts SET secret=? WHERE id=1").run(secret);
      await api(pool+'/accounts/1',update,auth,400,'PATCH');
      assert.deepEqual({...row()},{secret,group_ids:'[1]'});
    }
    await api(pool+'/accounts/1',{...update,group_ids:[50000]},auth,200,'PATCH');
    assert.equal(row().group_ids,'[50000]');
    await api('/api/admin/pricing',{model_pattern:'alpha',billing_mode:'token',input_price:1,output_price:2},auth);
    const {key}=await api('/api/keys',{route_group_id:1,name:'original group'},auth);
    assert.deepEqual((await api('/v1/models',null,key)).data,[]);
  } finally {db.close();}
});

test('first binding confirmation includes unbound channel models before resetting existing choices',async t=>{
  const {start}=fixture(t);
  const login={email:'first-binding@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const channels='/api/admin/channels', cat='/api/admin/models';
  const bindings=model=>api(cat+'/bindings?model='+model,null,token);
  const basic={revision:0,published:true,display_order:0,disabled_channels:[]};
  await api(channels,{name:'west',base_url:'http://127.0.0.1:1/v1',models:['a','b']},token);
  const {account_ids:[id]}=await api(channels+'/west/keys',{key:'fixture-first-binding'},token);
  const path='/api/admin/pool/accounts/'+id;
  const row=async()=>(await api(path,null,token)).account;
  await api(path,{model_routes:{a:'a'}},token,200,'PATCH');
  await api(cat,{...basic,model:'x'},token);
  const initial=await bindings('x'),empty=await bindings(''),other=await bindings('b');
  await api(cat,{...basic,model:'c',original_model:'b',revision:other.revision,version:other.version},token,200,'PUT');
  const current=await bindings('x');
  assert.equal(current.details_version,initial.details_version);
  const bind=(version,code)=>api(cat,{...basic,model:'x',original_model:'x',revision:initial.revision,version,
    route_changes:[{channel:'west',upstream:'remote-x'}]},token,code,'PUT');
  await bind(initial.version,409);
  await api(cat,{...basic,model:'new-model',version:empty.version,route_changes:[{channel:'west',upstream:'new'}]},token,409);
  assert.notEqual(current.version,initial.version);
  assert.deepEqual((await row()).model_routes,{a:'a'});
  const west=async()=>(await api(channels,null,token)).channels.find(c=>c.name==='west');
  assert.deepEqual((await west()).models,['a','c']);
  await bind(current.version,200);
  assert.equal((await row()).model_routes,null);
  assert.deepEqual((await west()).models,['a','c','x']);
});

test('unchecked historical ordinary Keys need credentials and a model for individual and bulk activation',async t=>{
  const {start,dir}=fixture(t);
  const login={email:'pending-legacy@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const pool='/api/admin/pool', accountPath=id=>pool+'/accounts/'+id;
  await api('/api/admin/channels',{name:'west',base_url:'http://127.0.0.1:1/v1',models:['alpha']},token);
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
  try{
    const seed=db.prepare("INSERT INTO accounts(id,channel,identity,status,account_type,secret,meta) VALUES(?,'west',?,'unchecked','apikey',?,?)");
    const bad=[{}, {api_key:false}, {api_key:''}, {api_key:5}, {api_key:[]}];
    const ids=bad.map((secret,i)=>{
      seed.run(i+1,'missing-'+i,JSON.stringify(secret),i%2?'{}':'{"model_routes":{}}');
      return i+1;
    });
    const changes={status:'active',group_ids:[1]};
    const patch=(id,body,status)=>api(accountPath(id),body,token,status,'PATCH');
    const before=()=>db.prepare('SELECT status,group_ids,meta,secret FROM accounts ORDER BY id').all();
    const initial=before();
    for(const id of ids)await patch(id,changes,400);
    const {targets}=await api(pool+'/preview',{ids},token);
    const bulk=await api(pool+'/bulk',{action:'edit',pool_kind:'key',ids,changes,
      versions:Object.fromEntries(targets.map(t=>[t.id,t.version]))},token);
    assert.deepEqual(bulk.results.map(r=>r.ok),ids.map(()=>false));
    assert.deepEqual(before(),initial);
    const credentials={api_key:'fixture-filled'};
    await patch(1,{credentials,status:'active'},400);
    await patch(1,{credentials},200);
    await patch(1,{status:'active'},400);
    await patch(1,{model_routes:null,status:'active'},200);
    await patch(2,{credentials:{api_key:'fixture-new'},status:'active'},200);
    assert.deepEqual(before().map(r=>r.status),['active','active','unchecked','unchecked','unchecked']);
  }finally{db.close();}
});

test('manual probes distinguish a missing Key from an unavailable model',async t=>{
  const {start}=fixture(t);
  const login={email:'missing-key@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const root='/api/admin/channels';
  await api(root,{name:'empty',base_url:'http://127.0.0.1:1/v1',models:['alpha']},token);
  const probe=(body,code)=>api(root+'/empty/test',body,token,code);
  const sweep=async()=>(await api(root+'/health-check-all',{},token)).results.find(r=>r.channel==='empty');
  for(const body of [{},{model:'alpha'}])assert.equal((await probe(body,503)).detail,'暂无可用上游账号');
  const empty=await sweep();
  assert.equal(empty.skipped,true);
  assert.equal(empty.error,'暂无可用上游账号');
  await setModelAvailability(api,token,'alpha',{published:false});
  await probe({},400);
  await probe({model:'alpha'},400);
  assert.equal((await sweep()).skipped,true);
});

test('donated Keys stop serving after an ordinary channel changes protocol',async t=>{
  const {start,listen,dir}=fixture(t);
  const login={email:'switch-provider@example.org',password:'local-fixture-test'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const ch='/api/admin/channels',pool='/api/admin/pool';
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
  try{
    const calls=[];
    const port=await listen(http.createServer(async(req,res)=>{
       let payload='';for await(const chunk of req)payload+=chunk;
       const {model}=JSON.parse(payload);
       calls.push([req.url,model,req.headers['x-api-key']==='mock-direct'||req.headers.authorization==='Bearer mock-direct'?'direct':'other']);
       res.setHeader('content-type','application/json');
       res.end(JSON.stringify(req.url.endsWith('/messages')
         ? {type:'message',role:'assistant',model,content:[{type:'text',text:'mock response'}],stop_reason:'end_turn',usage:{input_tokens:1,output_tokens:1}}
         : {model,choices:[{message:{role:'assistant',content:'ok'},finish_reason:'stop'}],usage:{prompt_tokens:1,completion_tokens:1}}));
    }));
    const base_url='http://127.0.0.1:'+port+'/v1';
    const models=['alpha','beta'];
    await api(ch,{name:'west',base_url,type:'openai',models},token);
    await api('/api/admin/pricing',{model_pattern:'beta',billing_mode:'token',input_price:1,output_price:2},token);
    const share='/api/admin/plugins/shared-key';
    const installed=await api(share,{action:'install'},token);
    await api(share,{action:'enable',policy:installed.policy},token);
    await api('/api/share/keys',{channel:'west',key:'mock-share',models:['beta'],model:'beta'},token);
    const shared=(await api(pool+'?channel=west',null,token)).accounts.find(a=>a.shared_key);
    await api('/api/admin/groups/1',{account_ids:[shared.id],expected_account_ids:[]},token,200,'PATCH');
    const {key}=await api('/api/keys',{route_group_id:1,name:'consumer'},token);
    const chat=code=>api('/v1/chat/completions',{model:'beta',messages:[{role:'user',content:'mock'}]},key,code);
    const stock=async()=>(await api(ch,null,token)).channels.find(c=>c.name==='west');
    const listed=async()=>(await api('/v1/models',null,key)).data.some(m=>m.id==='beta');
    await chat(200);
    assert.equal(await listed(),true);
    assert.equal((await stock()).pool.available,1);
    await api(ch+'/west',{base_url:base_url.replace('http:','https:'),models,type:'anthropic-messages'},token,200,'PATCH');
    // The provider requires HTTPS in its configuration. Only the local fixture uses HTTP.
    db.prepare("UPDATE channels SET base_url=? WHERE name='west'").run(base_url);
    calls.length=0;
    const current=await stock();
    assert.equal(current.pool.available,0);assert.deepEqual(current.available_models,[]);
    const channelTest=ch+'/west/test';
    const accountTest=pool+'/accounts/'+shared.id+'/test';
    assert.equal(await listed(),false);
    assert.deepEqual((await api(pool+'/accounts/'+shared.id,null,token)).account.test_models,[]);
    await chat(503);
    await api(channelTest,{},token,503);
    await api(channelTest,{model:'beta'},token,503);
    await api(accountTest,{model:'beta'},token,400);
    const sweep=(await api(ch+'/health-check-all',{},token)).results.find(c=>c.channel==='west');
    assert.equal(sweep.skipped,true);
    assert.deepEqual(calls,[]);
    const [direct]=(await api(ch+'/west/keys',{key:'mock-direct'},token)).account_ids;
    await api(pool+'/accounts/'+direct,{group_ids:[1],model_routes:{beta:'beta'}},token,200,'PATCH');
    assert.equal((await stock()).pool.available,1);
    assert.equal(await listed(),true);
    await chat(200);
    assert.equal((await api(channelTest,{},token)).model,'beta');
    assert.deepEqual(calls,[['/v1/messages','beta','direct'],['/v1/messages','beta','direct']]);
  }finally{db.close()}
});

test('group edits reject stale billing, deletion and competing default changes', async t => {
  const {start}=fixture(t);
  const login={email:'group-edit@example.org',password:'local-group-edit'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const path='/api/admin/groups';
  const read=async()=>new Map((await api(path,null,token)).groups.map(row=>[row.id,row]));
  const create=async(name,fields={})=>(await api(path,{name,...fields},token)).id;
  const patch=(id,fields,status=200)=>api(path+'/'+id,fields,token,status,'PATCH');
  const a=await create('group-a',{is_default:1,billing_policy:'balance',rate_multiplier:1});
  const b=await create('group-b'), c=await create('group-c');
  const before=await read(), version=id=>before.get(id).config_version;
  assert.equal(before.get(a).key_access,'exclusive');
  assert.deepEqual((await api('/api/keys',null,token)).route_groups.map(g=>g.id),[1]);
  await api(path,{name:'legacy',key_access:'assigned'},token,400);
  await patch(c,{listed:1,price:20,duration_hours:24},400);
  assert.ok(version(a));
  const updated=await patch(a,{expected_config_version:version(a),rate_multiplier:2});
  await patch(a,{expected_config_version:version(a),rate_multiplier:1,notes:'stale'},409);
  const changed=await read();
  assert.notEqual(changed.get(a).config_version,version(a));
  assert.equal(updated.config_version,changed.get(a).config_version);
  assert.equal(changed.get(a).rate_multiplier,2);
  assert.notEqual(changed.get(a).notes,'stale');
  await patch(b,{expected_config_version:version(b),is_default:1,expected_default_group_id:a});
  await patch(a,{expected_config_version:changed.get(a).config_version,is_default:1},409);
  await patch(c,{expected_config_version:version(c),is_default:1,expected_default_group_id:a},409);
  await api(path,{name:'stale-default',is_default:1,expected_default_group_id:a},token,409);
  // A write by a legacy client must also invalidate any open delete confirmation.
  await patch(c,{user_rates:{1:0.4},expected_user_rates:{}});
  await api(path+'/'+c,{expected_config_version:version(c)},token,409,'DELETE');
  const latest=await read();
  assert.deepEqual([...latest.values()].filter(g=>g.is_default).map(g=>g.id),[b]);
  assert.equal([...latest.values()].some(g=>g.name==='stale-default'),false);
  assert.equal(latest.get(c).user_rates[1],0.4);
  await patch(c,{expected_config_version:latest.get(c).config_version,is_default:1,expected_default_group_id:b});
  assert.equal((await read()).get(c).is_default,1);
  const d=await create('group-d',{key_access:'exclusive'});
  const exclusive=(await read()).get(d);
  await patch(d,{key_access:'public'});
  await patch(d,{expected_config_version:exclusive.config_version,expected_key_user_ids:[],key_user_ids:[1]},409);
  assert.deepEqual((await read()).get(d).key_user_ids,[]);
});

test('group quota admits only fitting token reservations across keys and counts each request once', async t => {
  const {start,listen,dir}=fixture(t);
  const seen=[],started=Promise.withResolvers(),release=Promise.withResolvers();
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req) raw+=chunk;
    const {model,messages,n,max_tokens}=JSON.parse(raw);
    const prompt=messages[0].content;
    seen.push([prompt,n,max_tokens]);
    if(prompt==='A'){
      started.resolve();
      await release.promise;
    }
    res.writeHead(200,{'content-type':'application/json'});
    res.end(JSON.stringify({model,choices:Array.from({length:n},(_,index)=>({
      index,message:{role:'assistant',content:'x'},finish_reason:'stop'
    })),usage:{prompt_tokens:1,completion_tokens:n,total_tokens:1+n}}));
  }));
  const login={email:'group-quota@example.org',password:'local-fixture-token'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const model='group-chat';
  const group=await api('/api/admin/groups',{name:'limited',key_access:'public',billing_policy:'quota',limit_unit:'tokens',
    daily_limit:10,concurrency_limit:4},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/channels',{name:'limited',models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
    api_key:'fixture',account:{group_ids:[group.id],concurrency:4},param_override:{max_tokens:5}},token);
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'token',input_price:1,output_price:1},token);
  const {key:first}=await api('/api/keys',{route_group_id:group.id,name:'first'},token);
  const {key:second}=await api('/api/keys',{route_group_id:group.id,name:'second'},token);
  const send=(key,content,n,max_tokens,status=200)=>api('/v1/chat/completions',
    {model,messages:[{role:'user',content}],n,max_tokens},key,status,'POST',{'X-Request-ID':'quota-'+content});
  const used=async()=>(await api('/api/billing',null,token)).daily_used;
  const pending=send(first,'A',1,100);
  try {
    await Promise.race([started.promise,pending.then(()=>assert.fail('expected an in-flight request'))]);
    // A holds 1 + 5 after the channel cap. B needs 1 + 2*2, C fits exactly.
    await send(second,'B',2,2,429);
    await send(second,'C',1,3);
    assert.equal(await used(),2);
  } finally {
    release.resolve();
    await pending;
  }
  assert.equal(await used(),4);
  await send(second,'D',2,2);
  assert.equal(await used(),7);
  await api('/api/admin/groups/'+group.id,{limit_unit:'requests',daily_limit:4},token,200,'PATCH');
  assert.equal(await used(),3);
  await send(first,'E',2,5);
  await send(second,'F',1,1,429);
  assert.equal(await used(),4);
  assert.deepEqual(seen,[['A',1,5],['C',1,3],['D',2,2],['E',2,5]]);
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'),{readOnly:true});
  try {
    const holds=db.prepare('SELECT request_id,state FROM wallet_holds ORDER BY id').all();
    assert.deepEqual(holds.map(h=>[h.request_id,h.state]),['A','C','D','E'].map(c=>['quota-'+c,'settled']));
  } finally {db.close();}
});

test('translated Chat bills only delivered output and preserves refusal parts across SSE frames', async t => {
  const {start,listen}=fixture(t);
  const port=await listen(http.createServer(async (req,res)=>{
    let raw='';
    for await (const chunk of req) raw+=chunk;
    const {messages,stream}=JSON.parse(raw);
    const valid=messages[0].content==='refuse';
    const message=valid?{content:[{type:'refusal',refusal:'declined'}]}:{audio:{data:'YQ=='}};
    const usage={prompt_tokens:3,completion_tokens:2};
    if (stream) {
      const event=v=>'data: '+JSON.stringify(v)+'\n\n';
      res.writeHead(200,{'content-type':'text/event-stream'});
      return res.end(event({choices:[{delta:message}]})+
        event({choices:[{delta:{},finish_reason:'stop'}]})+event({choices:[],usage})+'data: [DONE]\n\n');
    }
    res.writeHead(200,{'content-type':'application/json'});
    res.end(JSON.stringify({choices:[{message,finish_reason:'stop'}],usage}));
  }));
  const login={email:'translate@example.org',password:'local-fixture-token'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const model='translate';
  await api('/api/admin/channels',{name:'translated',models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
    api_key:'local',account:{group_ids:[1]}},token);
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'per_request',per_request_price:1},token);
  const {key}=await api('/api/keys',{route_group_id:1,name:'client',quota:10},token);
  for (const wire of ['messages','responses']) for (const stream of [false,true]) {
    for (const content of ['refuse','audio']) {
      const valid=content==='refuse', id=[wire,stream,content].join('-');
      const input=wire==='messages'?{messages:[{role:'user',content}],max_tokens:16}:{input:content};
      const reply=await api('/v1/'+wire,{model,stream,...input},key,stream||valid?200:502,'POST',{'X-Request-ID':id});
      if (stream) {
        if (valid) {
          assert.match(reply,/declined/);
          assert.match(reply,/message_stop|response\.completed/);
        } else {
          assert.match(reply,/"error"/);
          assert.doesNotMatch(reply,/message_stop|response\.completed/);
        }
      } else if (valid) {
        assert.equal(wire==='messages'?reply.content[0].text:reply.output[0].content[0].text,'declined');
      }
      const {logs}=await api('/api/admin/usage?request_id='+id,null,token);
      assert.deepEqual(logs.map(r=>[r.pricing_snapshot.end_reason,r.actual_cost]),[valid?['done',1]:['error',0]]);
    }
  }
});

test('token quota settles unreported text usage independently of free and per-request prices', async t => {
  const {start,listen}=fixture(t);
  const seen=[];
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await (const chunk of req) raw+=chunk;
    const {model,n=1}=JSON.parse(raw);
    seen.push(model);
    res.writeHead(200,{'content-type':'application/json'});
    if(model==='gpt-image-2') return res.end(JSON.stringify({data:[{b64_json:'YQ=='}]}));
    const choices=Array.from({length:n},(_,index)=>({
      index,message:{role:'assistant',content:index?' y':'x'},finish_reason:'stop'
    }));
    res.end(JSON.stringify({model,choices}));
  }));
  const login={email:'estimate-quota@example.org',password:'local-fixture-token'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const group=await api('/api/admin/groups',{name:'estimated',key_access:'public',billing_policy:'quota',limit_unit:'tokens',
    daily_limit:8193},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  const models=['fixed-chat','free-chat','gpt-image-2'];
  await api('/api/admin/channels',{name:'estimated',models,base_url:'http://127.0.0.1:'+port+'/v1',
    api_key:'fixture',account:{group_ids:[group.id]}},token);
  for(const model_pattern of models){
    const price=model_pattern==='free-chat'?{billing_mode:'free'}:{billing_mode:'per_request',per_request_price:0.5};
    await api('/api/admin/pricing',{model_pattern,...price},token);
  }
  const {key}=await api('/api/keys',{route_group_id:group.id,name:'client'},token);
  const used=async()=>(await api('/api/billing',null,token)).daily_used;
  const messages=[{role:'user',content:'A'}];
  const send=async(id,route,body,expected)=>{
    await api('/v1/'+route,body,key,200,'POST',{'X-Request-ID':id});
    const {logs}=await api('/api/admin/usage?request_id='+id,null,token);
    assert.deepEqual(logs.map(r=>[r.token_source,r.input_tokens,r.output_tokens,r.actual_cost]),[expected]);
  };
  // One input token plus the default 8192 fits only while the window is empty.
  const chat={model:'fixed-chat',messages};
  await send('fixed','chat/completions',chat,['estimate',1,1,0.5]);
  assert.equal(await used(),2);
  await api('/v1/chat/completions',chat,key,429,'POST',{'X-Request-ID':'too-large'});
  await send('multi','chat/completions',{...chat,max_tokens:3,n:2},['estimate',1,2,1]);
  await send('free','messages',{model:'free-chat',messages,max_tokens:3},['estimate',1,1,0]);
  await send('translated','responses',{model:'fixed-chat',input:'A',max_output_tokens:3},['estimate',1,1,0.5]);
  await send('media','images/generations',{model:'gpt-image-2',prompt:'A'},['per_request',0,0,0.5]);
  assert.equal(await used(),9);
  assert.deepEqual(seen,['fixed-chat','fixed-chat','free-chat','fixed-chat','gpt-image-2']);
});

test('admin user concurrency limits apply across keys, independently per user and within the group cap', async t => {
  const {start,listen,dir}=fixture(t);
  const held=new Map(['A1','B1','B2'].map(id=>[id,Promise.withResolvers()]));
  const release=Promise.withResolvers(),pending=[],seen=[];
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';
    for await(const chunk of req) raw+=chunk;
    const {model,messages}=JSON.parse(raw);
    const id=messages[0].content;
    seen.push(id);
    if(held.has(id)){
      held.get(id).resolve();
      await release.promise;
    }
    res.writeHead(200,{'content-type':'application/json'});
    res.end(JSON.stringify({model,choices:[{index:0,message:{role:'assistant',content:'ok'},finish_reason:'stop'}],
      usage:{prompt_tokens:1,completion_tokens:1,total_tokens:2}}));
  }));
  const login={email:'limits@example.org',password:'local-fixture-token'};
  const {api}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const model='concurrency-chat';
  await api('/api/admin/groups/1',{concurrency_limit:2},token,200,'PATCH');
  const alternate=await api('/api/admin/groups',{name:'alternate',key_access:'public',billing_policy:'free',
    concurrency_limit:5},token);
  await api('/api/admin/channels',{name:'limits',models:[model],base_url:'http://127.0.0.1:'+port+'/v1',
    api_key:'fixture',account:{group_ids:[1,alternate.id],concurrency:6}},token);
  await api('/api/admin/pricing',{model_pattern:model,billing_mode:'token',input_price:1,output_price:1},token);
  const db=new (require('node:sqlite').DatabaseSync)(path.join(dir,'fixture.db'));
  const users=[];
  try {
    const insert=db.prepare(`INSERT INTO users(email,password_hash,group_id,aff_code,created_at)
      SELECT ?,password_hash,1,?,unixepoch() FROM users WHERE email=?`);
    for(const name of ['alice','bob']){
      const email=name+'@example.org';
      users.push({email,uid:insert.run(email,name,login.email).lastInsertRowid});
    }
  } finally {db.close();}
  for(const user of users){
    const session=await api('/api/login',{email:user.email,password:login.password});
    user.token=session.token;
    user.createKey=async (name,route_group_id)=>(await api('/api/keys',{route_group_id,name},session.token)).key;
  }
  const [alice,bob]=users;
  const first=await alice.createKey('first',1),second=await alice.createKey('second',alternate.id);
  const other=await bob.createKey('other',1);
  const bobInflight=async ()=>(await api('/api/admin/users/'+bob.uid+'/keys',null,token)).keys[0].inflight;
  async function setLimit({uid,token:session},previous,concurrent,effective){
    const path='/api/admin/users/'+uid+'/keys/limits';
    const {limits:expected}=await api(path,null,token);
    assert.deepEqual(expected,previous);
    const limits={concurrent,rpm:60};
    assert.deepEqual((await api(path,{...limits,expected},token,200,'PUT')).limits,limits);
    const {users}=await api('/api/admin/users?include_activity=true&user_id='+uid,null,token);
    assert.equal(users.length,1);
    const {activity}=users[0];
    assert.equal(activity.concurrent,concurrent);
    assert.equal(activity.concurrency,effective);
    assert.equal(activity.rpm,limits.rpm);
    for(const route of ['/api/me','/api/billing']){
      assert.equal((await api(route,null,session)).concurrency_limit,effective,route);
    }
  }
  await setLimit(alice,{concurrent:0,rpm:0},1,1);
  await setLimit(bob,{concurrent:0,rpm:0},4,2);
  const send=(key,id,status=200)=>api('/v1/chat/completions',{model,messages:[{role:'user',content:id}]},
    key,status,'POST',{'X-Request-ID':'concurrency-'+id});
  async function hold(key,id){
    const request=send(key,id);
    pending.push(request);
    await Promise.race([held.get(id).promise,request.then(()=>assert.fail('expected in-flight request '+id))]);
  }
  try {
    await hold(first,'A1');
    await send(second,'A2',429);
    await hold(other,'B1');
    await hold(other,'B2');
    await send(other,'B3',429);
    assert.equal(await bobInflight(),2);
    // Clearing Alice's override takes effect on existing keys while A1 is still in flight.
    await setLimit(alice,{concurrent:1,rpm:60},0,2);
    await send(second,'A3');
  } finally {
    release.resolve();
    await Promise.all(pending);
  }
  await send(other,'B4');
  assert.equal(await bobInflight(),0);
  assert.deepEqual(seen,['A1','B1','B2','A3','B4']);
});
