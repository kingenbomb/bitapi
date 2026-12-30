'use strict';

// Manual HTTP load test. Only fixture databases and a loopback completion provider.
const test = require('node:test');
const assert = require('node:assert/strict');
const http = require('node:http');
const path = require('node:path');
const { DatabaseSync } = require('node:sqlite');
const fixture = process.env.BITAPI_LOAD_ROWS && require('./server_e2e.cjs').fixture;

function seed(db, n, single) {
  const series = size => `WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<${size})`;
  db.exec(`PRAGMA cache_size=-65536;
    BEGIN;
    ${series(1000)}
    INSERT INTO users(email,password_hash,aff_code,group_id,created_at)
    SELECT 'sample'||i||'@example.org','-', 'SAMPLE'||i,1,unixepoch() FROM seq;
    INSERT INTO api_keys(user_id,key,name,route_group_id,created_at) SELECT id,'fake-'||id,'demo',1,unixepoch() FROM users WHERE id>1;
    ${series(50000)}
    INSERT INTO staff_requests(actor_id,target_id,action,note,version,created_at,state)
    SELECT 2+i%40,2+i%1000,'freeze','test','v',unixepoch()-i,
      CASE WHEN i%97=0 THEN 'pending' ELSE 'approved' END FROM seq;
    ${series(n)}
    INSERT INTO usage_logs(user_id,api_key_id,model,channel,input_tokens,output_tokens,
      actual_cost,cost,duration_ms,created_at,pricing_snapshot)
    SELECT CASE WHEN i%5=0 THEN 1 ELSE 2+i%1000 END, CASE WHEN i%5<>0 THEN 1+i%1000 END,
      ${single ? "'0','0'" : "'demo-'||(i%12), 'ch-'||(i%3)"},100,20,0.0125,0.025,500,unixepoch()-i*12,
      json_object('request_id','history-'||i, 'policy','balance','total_ctx',160,
      'cache_read_tokens',60,'frt_ms',80,'end_reason',CASE WHEN i%100=0 THEN 'error' ELSE 'done' END,
      'attempts',json_array(hex(zeroblob(400)))) FROM seq;
    INSERT INTO credit_ledger(user_id,amount,reason,idem_key,created_at)
    SELECT user_id,0,'usage','synthetic-'||id,created_at FROM usage_logs;
    INSERT INTO wallet_holds(user_id,request_id,model,policy,quote,created_at,units,estimate,reserved,
        gift_reserved,key_reserved,state,settled_at,released_at,usage_id,paid)
    SELECT user_id,'history-'||id,model,'free','{}',created_at,1,0,0,0,0,'settled',created_at,created_at,id,0 FROM usage_logs;
    COMMIT;`);
}

test('report load', {skip: !process.env.BITAPI_LOAD_ROWS}, async t => {
  const n = Number(process.env.BITAPI_LOAD_ROWS);
  assert.ok(Number.isSafeInteger(n) && n >= 100 && n <= 2000000);
  const { start, dir, listen } = fixture(t);
  const port = await listen(http.createServer((req, res) => {
    req.resume();
    res.setHeader('content-type', 'application/json');
    res.end(JSON.stringify({id:'mock', object:'chat.completion', model:'local',
      choices:[{index:0,message:{role:'assistant',content:'ok'},finish_reason:'stop'}],
      usage:{prompt_tokens:10, completion_tokens:5,total_tokens:15}}));
  }));
  const options = {AUTO_SETUP:'true',ADMIN_EMAIL:'admin@example.org',ADMIN_PASSWORD:'Local-load-test-1',BITAPI_PAYMENT_PROVIDERS:'mock'};
  const init = await start(options);
  await init.stop();
  const db = new DatabaseSync(path.join(dir,'fixture.db'));
  const single = process.env.BITAPI_LOAD_SINGLE === '1';
  try {
    // Only the new, empty fixture can enter this path. Exercise the one-time
    // backfill on startup as well as the trigger on live gateway calls.
    if (process.env.BITAPI_LOAD_UPGRADE==='1') {
      assert.equal(db.prepare("SELECT count(*) n FROM usage_logs").get().n,0);
      db.exec(`DROP TRIGGER usage_added; DROP TRIGGER usage_removed;
        DROP TRIGGER usage_changed; DROP TRIGGER usage_moved;
        DROP TABLE usage_totals; DROP TABLE usage_daily; DROP VIEW usage_samples;`);
    }
    seed(db, n, single);
  } finally { db.close(); }
  const boot = performance.now();
  const { api, stop, root } = await start(options);
  console.log('rows',n,'boot ms',Math.round(performance.now()-boot));
  const {token} = await api('/api/login',{email:options.ADMIN_EMAIL,password:options.ADMIN_PASSWORD});
  const get = route => api('/api/'+route,null,token);
  const post = (route,b,method) => api('/api/'+route,b,token,200,method);
  const group = await post('admin/groups',{name:'paid',key_access:'public',billing_policy:'balance',rate_multiplier:1,supported_models:['*'],concurrency_limit:0});
  await post('admin/users/1',{group_id:group.id},'PATCH');
  await post('admin/users/1/balance',{amount:500,notes:'fixture'});
  await post('admin/channels',{name:'demo',type:'openai',base_url:'http://127.0.0.1:'+port+'/v1',api_key:'fixture-key',models:['local'],account:{group_ids:[group.id]}});
  await post('admin/pricing',{model_pattern:'local',billing_mode:'per_request',per_request_price:1});
  const {key} = await post('keys',{route_group_id:group.id,name:'metered',quota:500,allowed_models:['local']});
  const send = (id,status=200) => api('/v1/chat/completions',
    {model:'local',messages:[{role:'user',content:'hi'}],max_tokens:20},key,status,'POST',{'X-Request-ID':id});
  const measurements = new Map();
  async function measure(label, fn) {
    const t0 = performance.now();
    const result = await fn();
    if (!measurements.has(label)) measurements.set(label, []);
    measurements.get(label).push(performance.now()-t0);
    return result;
  }
  function print() {
    for (const [label,values] of measurements) {
      const cold = values[0];
      values.sort((a,b)=>a-b);
      const pct = p => values[Math.ceil(p*values.length)-1];
      console.log(label, values.length, 'first / p50 / p95 / max ms', [cold,pct(.5),pct(.95),pct(1)].map(v=>v.toFixed(1)).join(' / '));
    }
    measurements.clear();
  }
  for (const route of ['admin/usage','admin/stats','admin/usage/metrics','admin/usage?request_id=history-99',
    'admin/usage?model=demo-2','admin/usage?end_reason=failed','ops/customers','ops/requests','ops/staff',
    'service/cases?staff=true&scope=tickets','service/cases?staff=true&scope=invoices',
    'admin/users?include_activity=true&include_context=true','admin/channels','admin/ledger/records',
    'overview','usage?range=all','usage/cache?range=all','usage/live','wallet','wallet?query=history-5','keys','billing','orders',
    'ops/finance','ops/funds','admin/usage/cache?range=week','admin/usage?limit=1']) {
    for (let i=0;i<Number(process.env.BITAPI_LOAD_RUNS||5);i++) {
      const r = await measure(route,()=>get(route));
      if (route==='admin/usage') {
        assert.equal(r.total,n);
        assert.equal(r.totals.tokens,n*180);
        assert.equal(r.totals.failed,Math.floor(n/100));
      }
      if (route==='admin/stats') assert.equal(r.total_usage.requests,n);
      if (route==='admin/usage?request_id=history-99') assert.equal(r.total,1);
      if (route==='admin/usage?model=demo-2') assert.equal(r.total,single ? 0 : Math.floor((n+10)/12));
      if (route==='admin/usage?end_reason=failed') assert.equal(r.total,Math.floor(n/100));
      if (route==='ops/customers') {
        assert.equal(r.items.length,30);
        assert.equal(r.items[0].keys.length,1);
        assert.equal(r.items[0].keys[0].key,undefined);
      }
    }
    print();
  }
  for(let i=0;i<10;i++) await measure('settlement',()=>send('solo-'+i));
  print();
  for(let cycle=0;cycle<3;cycle++) {
    const reports = Array.from({length:8},(_,i)=>measure('mixed reports',()=>get(i%2?'admin/stats':'admin/usage')));
    await new Promise(resolve=>setTimeout(resolve,15));
    await Promise.all([...reports,...Array.from({length:8},(_,i)=>measure('mixed light',()=>get(i%2?'ops/requests':'ops/customers'))),
      ...Array.from({length:8},(_,i)=>measure('mixed write',()=>post('wallet/warning',{warning:i},'PUT'))),
      ...Array.from({length:8},(_,i)=>measure('mixed settlement',()=>send('mixed-'+cycle+'-'+i)))]);
  }
  print();
  await send('solo-0',409);
  assert.equal((await get('billing')).balance,466);
  assert.equal((await get('admin/usage')).total,n+34);
  assert.equal((await get('admin/stats')).total_usage.requests,n+34);
  const {key:small} = await post('keys',{route_group_id:group.id,name:'limited',quota:5,allowed_models:['local']});
  const hit = async (credential,rid) => {
    const r = await fetch(root+'/v1/chat/completions',{
      method:'POST', signal:AbortSignal.timeout(15000), headers:{Authorization:'Bearer '+credential,
        'Content-Type':'application/json','X-Request-ID':rid},
      body:JSON.stringify({model:'local',messages:[{role:'user',content:'hi'}],max_tokens:20})});
    const body=await r.json();
    if (r.status===402) assert.equal(body.detail.code,'KEY_QUOTA_EXHAUSTED');
    return r.status;
  };
  const parallel = (size,fn) => Promise.all(Array.from({length:size},(_,i)=>fn(i)));
  const [duplicates,limited]=await Promise.all([
    parallel(32,()=>measure('same request ID',()=>hit(key,'duplicate'))),
    parallel(32,i=>measure('key quota',()=>hit(small,'quota-'+i)))
  ]);
  assert.equal(duplicates.filter(x=>x===200).length,1);
  assert.equal(duplicates.filter(x=>x===409).length,31);
  assert.equal(limited.filter(x=>x===200).length,5);
  assert.equal(limited.filter(x=>x===402).length,27);
  const rejected = await get('admin/usage?end_reason=rejected');
  assert.equal(rejected.total,27);
  assert.ok(rejected.logs.every(r=>r.actual_cost===0 && r.pricing_snapshot.http_status===402));
  const logged = n+40+rejected.total;
  print();
  const burst = Number(process.env.BITAPI_LOAD_BURST||96);
  assert.ok(Number.isInteger(burst) && burst>0 && burst<=256);
  const [statuses] = await Promise.all([
    parallel(burst,i=>measure('report burst',async()=>{
      const r=await fetch(root+'/api/admin/usage?limit=1&offset='+i,{
        headers:{Authorization:'Bearer '+token},signal:AbortSignal.timeout(15000)});
      const body=await r.json();
      assert.ok(r.status===200 || r.status===429, 'unexpected status '+r.status);
      if (r.ok) assert.equal(body.total,logged);
      return r.status;
    })),
    parallel(8,i=>measure('write during burst',()=>post('wallet/warning',{warning:i},'PUT'))),
  ]);
  console.log('report burst 200 / 429',statuses.filter(x=>x===200).length,statuses.filter(x=>x===429).length);
  print();
  assert.equal((await get('billing')).balance,460);
  assert.equal((await get('admin/usage')).total,logged);
  assert.equal((await get('admin/stats')).total_usage.requests,logged);
  const writers=64, perWriter=6, calls=writers*perWriter;
  const begin=performance.now();
  await parallel(writers,async i=>{
    for(let j=0;j<perWriter;j++) {
      await measure('sustained settlement',()=>send('paid-'+i+'-'+j));
    }
  });
  console.log('mock completions/s',Math.round(calls*1000/(performance.now()-begin)));
  print();
  assert.equal((await get('billing')).balance,460-calls);
  assert.equal((await get('admin/usage')).total,logged+calls);
  assert.equal((await get('admin/stats')).total_usage.requests,logged+calls);
  await stop();
  const check = new DatabaseSync(path.join(dir,'fixture.db'),{readOnly:true});
  try {
    const count = sql => check.prepare(sql).get().n;
    assert.equal(count("SELECT count(*) n FROM wallet_holds WHERE state<>'settled'"),0);
    assert.equal(count("SELECT count(*) n FROM credit_ledger WHERE reason='usage' AND amount=-1"),40+calls);
    assert.equal(count("SELECT used_quota n FROM api_keys WHERE name='metered'"),35+calls);
    assert.equal(count("SELECT used_quota n FROM api_keys WHERE name='limited'"),5);
    assert.equal(count("SELECT count(*) n FROM wallet_holds h JOIN usage_logs l ON h.usage_id=l.id WHERE h.request_id LIKE 'paid-%' AND h.paid=1 AND l.actual_cost=1"),calls);
  } finally {check.close();}
});

const loadOnly={skip: !process.env.BITAPI_LOAD_ROWS};
test('concurrent late usage after disconnect', loadOnly, t=>lateUsage(t,false));
test('concurrent late usage through a sustained write outage', loadOnly, t=>lateUsage(t,true));

async function lateUsage(t,outage) {
  const {start,listen,dir}=fixture(t), release=Promise.withResolvers();
  t.after(() => release.resolve());
  const n=32, seen=new Map();
  const port=await listen(http.createServer(async(req,res)=>{
    let raw='';for await (const chunk of req) raw+=chunk;
    const id=JSON.parse(raw).messages.at(-1).content;
    const index=Number(id.split('-')[1]);
    seen.set(id,(seen.get(id)||0)+1);
    const event=v=>'data: '+JSON.stringify(v)+'\n\n';
    res.writeHead(200,{'content-type':'text/event-stream'});
    res.write(event({choices:[{index:0,delta:{content:'delivered'}}],usage:{prompt_tokens:100}}));
    await release.promise;
    const usage={completion_tokens:(index+1)*11};
    res.end(event(index%4===3?{error:{code:'server_error'},usage}:{choices:[],usage})+'data: [DONE]\n\n');
  }));
  const login={email:'parallel@example.org',password:'local-fixture-password'};
  const {api,root}=await start({AUTO_SETUP:'true',ADMIN_EMAIL:login.email,ADMIN_PASSWORD:login.password});
  const {token}=await api('/api/login',login);
  const group=await api('/api/admin/groups',{name:'paid',key_access:'public',billing_policy:'balance',rate_multiplier:1,supported_models:['*'],concurrency_limit:0},token);
  await api('/api/admin/users/1',{group_id:group.id},token,200,'PATCH');
  await api('/api/admin/users/1/balance',{amount:50,notes:'fixture'},token);
  await api('/api/admin/channels',{name:'demo',type:'openai',models:['local'],base_url:'http://127.0.0.1:'+port+'/v1',api_key:'fixture',account:{group_ids:[group.id]}},token);
  await api('/api/admin/pricing',{model_pattern:'local',billing_mode:'token',input_price:10,output_price:1000},token);
  const {key}=await api('/api/keys',{route_group_id:group.id,name:'fixture',quota:50},token);
  const ids=Array.from({length:n},(_,i)=>'late-'+i);
  const call=id=>fetch(root+'/v1/chat/completions',{
    method:'POST',signal:AbortSignal.timeout(5000),
    headers:{Authorization:'Bearer '+key,'X-Request-ID':id,'Content-Type':'application/json'},
    body:JSON.stringify({model:'local',stream:true,max_tokens:1,messages:[{role:'user',content:id}]}),
  });
  // Each stream returns a real segment before the client goes away. Keep
  // every usage tail in flight until the same-ID retries have raced it.
  const readers=await Promise.all(ids.map(async id=>{
    const res=await call(id);
    assert.equal(res.status,200);
    const reader=res.body.getReader();
    assert.match(Buffer.from((await reader.read()).value).toString(),/delivered/);
    return reader;
  }));
  await Promise.all(readers.map(r=>r.cancel()));
  const duplicates=await Promise.all(ids.map(async id=>{const res=await call(id);await res.body.cancel();return res.status;}));
  assert.ok(duplicates.every(code=>code===409),JSON.stringify(duplicates));
  if(outage) {
    const fault=new DatabaseSync(path.join(dir,'fixture.db'));
    const journal=new DatabaseSync(path.join(dir,'fixture.db.meter.sqlite3'),{readOnly:true});
    const waiting=()=>journal.prepare("SELECT count(*) n FROM deliveries").get().n;
    const pause=ms=>new Promise(r=>setTimeout(r,ms));
    try {
      fault.exec(`PRAGMA busy_timeout=3000;
        CREATE TRIGGER block_meter BEFORE UPDATE OF state ON wallet_holds
        WHEN NEW.state='pending' BEGIN SELECT RAISE(ABORT,'simulated reject'); END;`);
      await pause(1300);
      release.resolve();
      for(let i=0;waiting()!==n&&i<100;i++) await pause(50);
      assert.equal(waiting(),n);
      // Keep rejecting through a recovery cycle, then let the independent
      // worker complete all handoffs without restarting or manual retries.
      await pause(5200);
      assert.equal(waiting(),n);
      const bill=await api('/api/billing',null,token);
      assert.deepEqual([bill.meter_pending,bill.balance,bill.available],[true,50,0]);
      assert.equal(fault.prepare("SELECT count(*) n FROM credit_ledger WHERE reason='usage'").get().n,0);
      fault.exec("DROP TRIGGER block_meter");
      for(let i=0;waiting()&&i<200;i++) await pause(50);
      assert.equal(waiting(),0);
      assert.equal((await api('/api/billing',null,token)).meter_pending,false);
    } finally {fault.close();journal.close()}
  } else {
    await new Promise(r=>setTimeout(r,50));
    release.resolve();
  }
  const db=new DatabaseSync(path.join(dir,'fixture.db'),{readOnly:true});
  try {
    const pending=()=>db.prepare("SELECT count(*) n FROM wallet_holds WHERE state<>'settled'").get().n;
    for(let i=0;pending()&&i<100;i++)await new Promise(r=>setTimeout(r,25));
    assert.equal(pending(),0);
    assert.equal(seen.size,n);
    assert.ok([...seen.values()].every(v=>v===1));
    const rows=db.prepare(`SELECT h.request_id,h.paid,l.output_tokens,l.actual_cost,l.token_source,
      json_extract(l.pricing_snapshot,'$.end_reason') AS reason
      FROM wallet_holds h JOIN usage_logs l ON l.id=h.usage_id`).all();
    assert.equal(rows.length,n);
    assert.deepEqual(new Set(rows.map(r=>r.request_id)),new Set(ids));
    let expected=0;
    for(const r of rows){
      const i=Number(r.request_id.split('-')[1]),tokens=(i+1)*11,fee=i%4===3?0:(1+tokens)/1000;
      assert.deepEqual([r.token_source,r.reason,r.output_tokens],['upstream',i%4===3?'error':'client_gone',tokens]);
      assert.ok(Math.abs(r.paid-fee)<1e-9&&Math.abs(r.actual_cost-fee)<1e-9);
      expected+=fee;
    }
    const ledger=db.prepare("SELECT count(*) n,sum(-amount) debited FROM credit_ledger WHERE reason='usage'").get();
    assert.equal(ledger.n,24);
    assert.ok(Math.abs(ledger.debited-expected)<1e-9);
    assert.ok(Math.abs((await api('/api/billing',null,token)).balance-(50-expected))<1e-9);
    assert.ok(Math.abs((await api('/api/keys',null,token)).keys[0].used_quota-expected)<1e-9);
    console.log({unique:seen.size,duplicates409:duplicates.length,zeroFee:8,settled:rows.length,ledger,pending:pending()});
  } finally {db.close()}
}
