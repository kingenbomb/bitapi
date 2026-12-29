'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const read = name => fs.readFileSync(path.join(__dirname,'../static',name),'utf8');

// Run the actual Vue state and page handlers. Only browser I/O is simulated.
async function page(name, storage = new Map(), keys, rate) {
  const mounted = [], sent = [], events = {}, reads = [], fetched = [];
  const model = {model:'fixture',chat:true,kind:'image',formats:[],billing_mode:'token',input_price:1};
  const info = {project:{id:'personal-1'}, keys:keys ?? [7,8].map(id=>({
    id, team_id:id, team:'test-'+id, status:'active', allowed_models:[],
  }))};
  const window = {
    BitSite:{features:{teams:true}},
    addEventListener(type, fn) { events[type] = fn; },
    removeEventListener(){}, dispatchEvent(){},
    async fetch(url) {
      fetched.push(url);
      return new Response(new Uint8Array([1,2,3]), {headers:{'content-type':'image/png'}});
    },
  };
  const context = vm.createContext({
    window, console, AbortController, Event, File, TextDecoder, setTimeout, clearTimeout,
    localStorage:{getItem:k=>storage.get(k) ?? null,setItem:(k,v)=>storage.set(k,v),removeItem:k=>storage.delete(k)},
    FileReader:class { readAsDataURL(file) {
      reads.push(()=>{ this.result='data:'+file.type+';base64,AQID'; this.onload(); });
    }},
    fetch:async (url,init)=>{
      sent.push(JSON.parse(init.body));
      const frame={choices:[context.choice ?? {delta:{content:'reply'}}],usage:context.usage};
      return new Response('data: '+JSON.stringify(frame)+'\n\ndata: [DONE]\n\n');
    },
    routeParams:()=>new URLSearchParams(), POLICY:{}, qs:()=>'?id', listStart:'', Load:{}, SectionHead:{}, Ic:{}, PIcon:{},
    MONO:{}, SUBSTY:{}, nf:String, kf:String, go(){}, copy(){}, usageLink(){}, guideLink(){},
    priceBrief(){}, BASE:'', msg:{success(){},warning(){},error(err){throw Error(err);}},
    async api(method,url,body,options) {
      if(url==='/keys')return info;
      if(url==='/subscriptions')return {items:[]};
      if(url.startsWith('/models'))return {policy:'balance',rate_multiplier:rate,data:[model]};
      if(url==='/media/models')return {items:[model]};
      if(url==='/playground/media'){sent.push(body);return {request_id:'demo',data:[]};}
      if(url.startsWith('/usage'))return context.loadBill ? context.loadBill(options) : {recent:[context.row]};
      throw Error(url);
    },
  });
  vm.runInContext(read('vue.global.prod.js'),context);
  const {ref,computed,reactive,watch} = context.Vue;
  const onUnmounted = ()=>{};
  Object.assign(context,{ref,computed,reactive,watch,onUnmounted});
  context.Vue = {...context.Vue,onUnmounted};
  const shared = read('portal-shared.js');
  vm.runInContext(shared.slice(shared.indexOf('  function isRecordId('),shared.indexOf('  function userLookup(')),context);
  vm.runInContext(shared.slice(shared.indexOf('  const chargeFormat ='),shared.indexOf('  const tpsOf =')),context);
  window.BitPortal = context.P = { UI:{components:{}}, nf:String, kf:String, api:context.api, qs:()=>'?id', keyRecords:context.keyRecords, loadKeys:context.loadKeys,
    msg:context.msg, authHeaders:()=>({}), normUsage:context.normUsage, cacheWriteParts:context.cacheWriteParts, usageAmount:context.usageAmount };
  context.useFetch=(loader,apply)=>{
    mounted.push(async()=>{const result=await loader();apply?.(result);});
    return {};
  };
  for(const file of ['chat-history','turn-bill','image-references'])vm.runInContext(read('ui/'+file+'.js'),context);
  const pages=read('portal-pages.js');
  const source=pages.slice(pages.indexOf(name==='Media'?'  const Media = {':'  async function readSSE('),pages.indexOf(name==='Media'?'  window.BitPortalPages =':'  const Security ='));
  const view=vm.runInContext(source+'\n'+name+'.setup()',context);
  for(const init of mounted)await init();
  await context.Vue.nextTick();
  return {view,sent,events,reads,fetched,context,storage};
}

test('playground preserves refusal text and displays each reasoning delta once',async()=>{
  const {view,context}=await page('Playground');
  context.choice={delta:{content:null,refusal:'declined',reasoning:'trace'},finish_reason:'content_filter'};
  view.draft.value='first';
  await view.send();
  assert.equal(view.turns.value.at(-1).text,'declined');
  assert.equal(view.turns.value.at(-1).reasoning,'trace');
  context.choice={message:{content:'reply',refusal:'other',reasoning:'alias',reasoning_content:'trace'}};
  view.draft.value='second';
  await view.send();
  assert.equal(view.turns.value.at(-1).text,'reply');
  assert.equal(view.turns.value.at(-1).reasoning,'trace');
});

test('playground sends the selected key without rounding adjacent 64-bit IDs',async()=>{
  const ids=['9007199254740992','9007199254740993'];
  const keys=ids.map(id=>({id:Number(id),id_str:id,status:'active',allowed_models:[]}));
  const {view,sent}=await page('Playground',new Map(),keys);
  for(const id of ids) {
    view.key.value=id;
    view.draft.value='fixture';
    await view.send();
    assert.equal(sent.at(-1).api_key_id,id);
  }
});

test('personal, team and key changes never forward another payer’s chat history',async()=>{
  const {view:p,sent,context,storage}=await page('Playground');
  const send=async text=>{p.draft.value=text;await p.send();};
  await send('personal');
  p.key.value='7';
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(p.modelProblem.value,'');
  assert.equal(p.switching.value,false);
  assert.equal(p.turns.value.length,0);
  assert.equal(p.history.enabled,false);
  p.history.setEnabled(true);
  await send('team only');
  assert.equal(sent[1].messages.length,1);
  p.key.value='8';
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(p.history.sessions.length,0);
  assert.equal(p.turns.value.length,0);
  const {view:q}=await page('Playground',storage);
  assert.equal(q.turns.value[0].text,'personal');
  assert.equal(q.history.sessions.length,1);
  q.history.setEnabled(false);
  q.clear();
  q.draft.value='private';
  await q.send();
  assert.ok(!Array.from(storage.values()).some(s=>s.includes('private')));
});

test('tab deletion survives delayed saves, late bills and another turn',async()=>{
  const {view:p,storage}=await page('Playground');
  p.draft.value='deleted';
  await p.send();
  const {view:q,events,sent}=await page('Playground',storage);
  const ticket=q.history.ticket();
  p.history.clearAllSessions();
  events.storage({key:ticket.scope});
  assert.equal(q.turns.value.length,0);
  q.history.save(ticket);
  q.history.attachBill(ticket,'rid',{cost:3});
  assert.equal(storage.has(ticket.scope),false);
  q.draft.value='new';
  await q.send();
  assert.equal(sent[0].messages.length,1);
  const active=q.history.ticket();
  p.history.removeSession(active.id);
  q.draft.value='before storage event';
  await q.send();
  assert.equal(sent.length,1);
  assert.equal(storage.has(active.scope),false);
});

test('reopening the same conversation while settlement is loading refreshes its visible reply',async()=>{
  const {view:p,context,storage}=await page('Playground');
  p.draft.value='first';
  await p.send();
  const reply=p.turns.value[1];
  reply.rid='late';
  p.history.save();
  context.row={billing_mode:'token',cost:0.25,actual_cost:0.25};
  const pending=p.fetchTurnBill(reply);
  p.clear();
  p.history.selectSession(p.history.sessions[0]);
  assert.notEqual(p.turns.value[1],reply);
  await pending;
  assert.equal(p.turnBills.value[1].settled,true);
  assert.equal(p.turnBills.value[1].costText,'$0.25');
  const reopened=await page('Playground',storage);
  assert.equal(reopened.view.turnBills.value[1].costText,'$0.25');
});

test('a full browser store cannot evict conversations while renaming or attaching bills',async()=>{
  const {view:p,context,storage}=await page('Playground');
  for(const text of ['first','second']){
    p.clear();
    p.draft.value=text;
    await p.send();
  }
  p.turns.value[1].rid='fee';
  const ticket=p.history.save();
  const before=storage.get(ticket.scope);
  context.localStorage.setItem=(key,value)=>{
    if(value.length>before.length)throw new DOMException('full','QuotaExceededError');
    storage.set(key,value);
  };
  const oldest=p.history.sessions[1];
  p.history.startRename(oldest);
  p.history.renameDraft='longer than the original name';
  p.history.commitRename(oldest);
  assert.equal(storage.get(ticket.scope),before);
  p.history.attachBill(ticket,'fee',{cost:1});
  assert.equal(storage.get(ticket.scope),before);
  assert.equal(p.turns.value[1].bill.cost,1);
});

test('a failed history read cannot turn a one-session removal into clear-all',async()=>{
  const {view:p,context,storage}=await page('Playground');
  for(const text of ['first','second']){
    p.clear();
    p.draft.value=text;
    await p.send();
  }
  const {scope,id}=p.history.ticket();
  const before=storage.get(scope);
  const read=context.localStorage.getItem;
  context.localStorage.getItem=k=>{if(k===scope)throw Error('read failed');return read(k);};
  p.history.removeSession(id);
  assert.equal(storage.get(scope),before);
  context.localStorage.getItem=read;
  p.history.removeSession(id);
  assert.deepEqual(JSON.parse(storage.get(scope)).map(s=>s.title),['first']);
});

test('a bill lookup has a deadline and a failed lookup can be retried',async()=>{
  const {view:p,context}=await page('Playground');
  let timeout,fail,calls=0;
  context.loadBill=options=>new Promise((resolve,reject)=>{
    calls++;
    timeout=options?.timeout;
    fail=reject;
  });
  p.turns.value=[{role:'assistant',ms:10,rid:'retry',model:'fixture'}];
  const reply=p.turns.value[0];
  const pending=p.fetchTurnBill(reply);
  await p.fetchTurnBill(reply);
  assert.equal(calls,1);
  assert.equal(p.turnBills.value[0].loading,true);
  fail(Error('timeout'));
  await pending;
  assert.equal(timeout,20000);
  assert.equal(p.turnBills.value[0].loading,false);
  context.loadBill=()=>({recent:[{billing_mode:'token',actual_cost:0.12}]});
  await p.fetchTurnBill(reply);
  assert.equal(p.turnBills.value[0].costText,'$0.12');
});

test('pending picker, paste, drop and URL reuse block generation until bytes are ready',async()=>{
  const {view:m,reads,sent,fetched}=await page('Media');
  const file=new File(['abc'],'ref.png',{type:'image/png'});
  m.prompt.value='change the background';
  const images=m.images;
  for (const start of [
    ()=>images.onPick({target:{files:[file]}}),
    ()=>images.onPaste({clipboardData:{files:[file]},preventDefault(){}}),
    ()=>images.onDrop({dataTransfer:{files:[file]}}),
    ()=>images.useAsRef('/media/gen/example.png'),
  ]) {
    const pending=start();
    assert.equal(images.loading,true);
    await m.send();
    assert.equal(sent.length,0);
    await new Promise(resolve=>setImmediate(resolve));
    reads.shift()();
    await pending;
    assert.equal(images.loading,false);
  }
  assert.deepEqual(fetched,['/media/gen/example.png']);
  await m.send();
  assert.equal(sent[0].images.length,4);
  assert.ok(sent[0].images.every(x=>x.data==='AQID'));
  images.clear();
  const pending=images.onPick({target:{files:[file]}});
  m.kind.value='video';
  m.kind.value='image';
  reads.shift()();
  await pending;
  assert.equal(images.refs.length,0);
});

test('a stalled result download unlocks the image editor and allows another reference',async()=>{
  const {view:m,context,reads}=await page('Media');
  const errors=[];
  context.msg.error=message=>errors.push(message);
  let expire;
  context.setTimeout=(fn,ms)=>{assert.equal(ms,20000);expire=fn;return 1;};
  const fetch=context.window.fetch;
  context.window.fetch=async (_url,{signal})=>new Response(new ReadableStream({
    start(controller){signal.addEventListener('abort',()=>controller.error(signal.reason));},
  }),{headers:{'content-type':'image/png'}});
  const pending=m.images.useAsRef('/media/gen/stalled');
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(m.images.locked,true);
  assert.equal(typeof expire,'function');
  expire();
  await pending;
  assert.match(errors[0],/超时/);
  assert.equal(m.images.locked,false);
  assert.equal(m.images.refs.length,0);
  context.window.fetch=fetch;
  const retry=m.images.useAsRef('/media/gen/ok');
  await new Promise(resolve=>setImmediate(resolve));
  reads.shift()();
  await retry;
  assert.equal(m.images.refs.length,1);
});

test('reference downloads accept media type parameters and stop at the remaining total limit',async()=>{
  const {view:m,context,reads}=await page('Media');
  context.window.fetch=async()=>new Response('demo',{headers:{'content-type':'IMAGE/PNG ; charset=binary'}});
  const pending=m.images.useAsRef('/media/gen/one');
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(reads.length,1);
  reads.shift()();
  await pending;
  assert.equal(m.images.refs[0].mime,'image/png');
  m.images.clear();
  const MiB=1024*1024;
  for(const size of [4*MiB,4*MiB-1]){
    const upload=m.images.onPick({target:{files:[new File([new Uint8Array(size)],'image.png',{type:'image/png'})]}});
    reads.shift()();
    await upload;
  }
  let cancelled=false,notice='';
  context.msg.error=context.msg.warning=message=>notice=message;
  context.window.fetch=async()=>new Response(new ReadableStream({
    start(controller){controller.enqueue(new Uint8Array(2));controller.enqueue(new Uint8Array(2));controller.close();},
    cancel(){cancelled=true;},
  }),{headers:{'content-type':'image/png'}});
  await m.images.useAsRef('/media/gen/two');
  assert.equal(cancelled,true);
  assert.match(notice,/8 MB/);
  assert.equal(m.images.refs.length,2);
  assert.equal(reads.length,0);
});

test('a zero rate remains zero in the playground and its provisional bill',async()=>{
  const {view:p}=await page('Playground',new Map(),[],0);
  assert.equal(p.multiplier.value,0);
  p.turns.value=[{role:'assistant',model:'fixture',ms:30,usage:{prompt_tokens:1000000}}];
  const bill=p.turnBills.value[0];
  assert.equal(bill.ratio,0);
  assert.equal(bill.listText,'$1');
  assert.equal(bill.costText,'$0');
});

test('a small settled charge remains visible in the turn total, trigger and breakdown',async()=>{
  const {view:p,context}=await page('Playground');
  context.row={billing_mode:'token',input_tokens:1,cost:0.00000015,actual_cost:0.00000015,
    pricing_snapshot:{input_price:0.15,output_price:0.6,rate_multiplier:1}};
  const turn={role:'assistant',rid:'small',ms:30,model:'fixture'};
  await p.fetchTurnBill(turn);
  p.turns.value=[turn];
  const bill=p.turnBills.value[0];
  assert.equal(bill.costText,'$0.00000015');
  assert.equal(bill.shortCost,bill.costText);
  assert.equal(bill.rows[0].sub,bill.costText);
});

test('historical context without a frozen total excludes completion tokens',async()=>{
  const {view:p}=await page('Playground');
  p.models.value[0].context_length=1000;
  p.turns.value=[{role:'assistant',model:'fixture',ms:30,
    bill:{settled:true,mode:'token',i:100,cacheRead:80,cacheWrite:20,o:300}}];
  const bill=p.turnBills.value[0];
  assert.equal(bill.ctxTok,200);
  assert.equal(bill.ctxPct,20);
  assert.equal(bill.oTok,300);
});

test('a stream without usage keeps cost unknown until settlement or a measured zero',async()=>{
  const {view:p}=await page('Playground');
  p.turns.value=[{role:'assistant',model:'fixture',ms:30,rid:'no-usage'}];
  for(const usage of [null,{}, {prompt_tokens:0,completion_tokens:0}]){
    p.turns.value[0].usage=usage;
    const bill=p.turnBills.value[0];
    const measured=usage?.prompt_tokens===0;
    assert.equal(bill.costText,measured?'$0':'—');
    assert.equal(bill.rows.length,measured?2:0);
  }
});

test('late unmetered results dismiss the mobile estimate as well as the inline bill',async()=>{
  const {view:p,context}=await page('Playground');
  p.turns.value=[{role:'assistant',model:'fixture',ms:30,rid:'unmetered',usage:{prompt_tokens:20}}];
  context.row={billing_mode:'unmetered',actual_cost:0};
  p.openBillSheet(p.turns.value[0]);
  assert.equal(p.sheetBill.value.badge,'估算');
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(p.turnBills.value[0],null);
  assert.equal(p.billSheetTurn.value,null);
  assert.equal(p.sheetBill.value,null);
});

test('streaming estimates keep cache reads, writes and uncached input separate',async()=>{
  const {view:p,context}=await page('Playground');
  Object.assign(p.models.value[0],{cache_read_price:0.1,cache_write_price:2});
  const estimate=async usage=>{
    context.usage=usage;
    p.draft.value='price';
    await p.send();
    assert.equal(p.turns.value.at(-1).text,'reply');
    return p.turnBills.value.at(-1);
  };
  for(const usage of [
    {prompt_tokens:100,prompt_tokens_details:{cached_tokens:80,cache_write_tokens:10}},
    {prompt_tokens:100,prompt_tokens_details:{cached_tokens:0},prompt_cache_hit_tokens:80,prompt_cache_miss_tokens:20,cache_write_tokens:10},
    {input_tokens:10,cache_read_input_tokens:80,cache_creation_input_tokens:10},
  ]){
    const b=await estimate(usage);
    assert.deepEqual([b.iTok,b.crTok,b.cwTok,b.ctxTok],[10,80,10,100]);
    assert.equal(b.costText,'$0.000038');
  }
  const invalid=await estimate({prompt_tokens:100,prompt_cache_hit_tokens:80,prompt_cache_miss_tokens:30});
  assert.deepEqual([invalid.iTok,invalid.crTok,invalid.cwTok],[100,0,0]);
  const input={input_tokens:100,cache_write_tokens:10};
  const zero=await estimate({...input,prompt_cache_hit_tokens:0});
  assert.deepEqual([zero.iTok,zero.crTok,zero.cwTok,zero.ctxTok],[90,0,10,100]);
  assert.equal(zero.costText,'$0.00011');
  const missing=await estimate(input);
  assert.deepEqual([missing.iTok,missing.crTok,missing.cwTok,missing.ctxTok],[100,0,10,110]);
  assert.equal(missing.costText,'$0.00012');
  const split=await estimate({prompt_tokens:100,prompt_tokens_details:{
    cache_write_tokens_details:{ttl_30m_tokens:30,ttl_12h_tokens:50}}});
  assert.deepEqual([split.iTok,split.cwTok],[20,80]);
  assert.deepEqual(Array.from(split.rows,r=>r.sub),['$0.00002','$0.00006','$0.0002']);
  assert.equal(split.costText,'$0.00028');
});

test('hourly cache estimates charge only measured writes and defer to the settled bill',async()=>{
  const {view:p,context}=await page('Playground');
  const model=p.models.value[0];
  Object.assign(model,{input_price:0.3,cache_write_price:0.3,price_rules:{cache_write_1h_price:0.6}});
  const estimate=usage=>{
    p.turns.value=[{role:'assistant',ms:30,model:'fixture',usage}];
    return p.turnBills.value[0];
  };
  const native={input_tokens:20,cache_creation_input_tokens:80,
    cache_creation:{ephemeral_5m_input_tokens:30,ephemeral_1h_input_tokens:40}};
  const split=estimate(native);
  assert.deepEqual([split.iTok,split.cwTok,split.ctxTok],[20,80,100]);
  assert.deepEqual(Array.from(split.rows,r=>r.sub),['$0.000006','$0.000009','$0.000024','$0.000003']);
  assert.equal(split.costText,'$0.000042');
  const details=(parts,total)=>({prompt_tokens:100,prompt_tokens_details:{
    cache_write_tokens:total,cache_write_tokens_details:parts}});
  assert.equal(estimate(details({ttl_5m_tokens:40,ttl_1h_tokens:40})).costText,'$0.000042');
  assert.equal(estimate({...native,cache_write_tokens_details:{ttl_5m_tokens:30,ttl_1h_tokens:40}}).costText,'$0.000042');
  assert.equal(estimate({...native,cache_write_tokens_details:{ttl_5m_tokens:40,ttl_1h_tokens:30}}).costText,'$0.00003');
  const partial=estimate(details({ttl_1h_tokens:40},80));
  assert.deepEqual(Array.from(partial.rows,r=>r.sub),['$0.000006','$0.000024','$0.000012']);
  assert.equal(estimate(details({ttl_1h_tokens:40})).cwTok,0);
  const conflicting=details({ttl_5m_tokens:40,ttl_1h_tokens:40});
  conflicting.prompt_tokens_details.cached_tokens=30;
  const retained=estimate(conflicting);
  assert.deepEqual([retained.iTok,retained.crTok,retained.cwTok],[70,30,0]);
  for(const parts of [undefined,{ttl_5m_tokens:41,ttl_1h_tokens:40},{ttl_1h_tokens:'40'},
    {ttl_5m_tokens:-1,ttl_1h_tokens:40},{ttl_30m_tokens:20,ttl_12h_tokens:60},
    {ttl_30m_tokens:20,ttl_12h_tokens:20,ttl_1h_tokens:40}]){
    assert.equal(estimate(details(parts,80)).costText,'$0.00003');
  }
  model.price_rules.cache_write_1h_price=0.9;
  assert.equal(estimate(native).costText,'$0.000054');
  delete model.price_rules.cache_write_1h_price;
  assert.equal(estimate(native).costText,'$0.00003');
  context.row={billing_mode:'token',cost:.000042,actual_cost:.000042,input_tokens:20,output_tokens:0,
    pricing_snapshot:{total_ctx:100,input_price:0.3,output_price:1.2,cache_write_ttl_valid:true,cache_write_tokens:80,
      cache_write_price:0.3,cache_write_5m_tokens:30,cache_write_5m_price:0.3,cache_write_1h_tokens:40,
      cache_write_1h_price:0.6,cache_write_unclassified_tokens:10,rate_multiplier:1}};
  const turn={role:'assistant',rid:'hourly',ms:30,model:'fixture',usage:native};
  await p.fetchTurnBill(turn);
  p.turns.value=[turn];
  assert.equal(p.turnBills.value[0].settled,true);
  assert.equal(p.turnBills.value[0].costText,'$0.000042');
  assert.deepEqual(Array.from(p.turnBills.value[0].rows,r=>r.sub),Array.from(split.rows,r=>r.sub));
});

test('bill rows use frozen 30m and 12h rates, with base-price fallback for invalid splits',async()=>{
  const {view:p,context}=await page('Playground');
  context.row={billing_mode:'token',cost:.00013,actual_cost:.00013,input_tokens:30,output_tokens:0,
    pricing_snapshot:{total_ctx:110,input_price:0,output_price:0,cache_write_ttl_valid:true,cache_write_tokens:80,
      cache_write_price:1,cache_write_30m_tokens:30,cache_write_30m_price:1,cache_write_12h_tokens:50,
      cache_write_12h_price:2,cache_write_unclassified_tokens:0,rate_multiplier:1}};
  const turn={role:'assistant',rid:'turn-1',ms:30,model:'fixture'};
  await p.fetchTurnBill(turn);
  p.turns.value=[turn];
  const bill=p.turnBills.value[0];
  assert.equal(bill.costText,'$0.00013');
  assert.deepEqual(Array.from(bill.rows,r=>r.sub),['$0','$0.00003','$0.0001']);
  context.row.pricing_snapshot.cache_write_ttl_valid=false;
  const unsplit=context.cacheWriteParts(context.normUsage(context.row));
  assert.equal(unsplit.length,1);
  assert.equal(unsplit[0].tokens,80);
  assert.equal(unsplit[0].price,1);
});
