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
    window, console, AbortController, Event, File, setTimeout, clearTimeout,
    localStorage:{getItem:k=>storage.get(k) ?? null,setItem:(k,v)=>storage.set(k,v),removeItem:k=>storage.delete(k)},
    FileReader:class { readAsDataURL(file) {
      reads.push(()=>{ this.result='data:'+file.type+';base64,AQID'; this.onload(); });
    }},
    fetch:async (url,init)=>{sent.push(JSON.parse(init.body));return {ok:true,headers:{get:()=>null}};},
    readSSE:async (_response,delta)=>delta('reply',false),
    routeParams:()=>new URLSearchParams(), POLICY:{}, qs:()=>'?id', listStart:'', Load:{}, SectionHead:{}, Ic:{}, PIcon:{},
    MONO:{}, SUBSTY:{}, nf:String, kf:String, go(){}, copy(){}, usageLink(){}, guideLink(){},
    priceBrief(){}, BASE:'', msg:{success(){},warning(){},error(err){throw Error(err);}},
    async api(method,url,body) {
      if(url==='/keys')return info;
      if(url==='/subscriptions')return {items:[]};
      if(url.startsWith('/models'))return {policy:'balance',rate_multiplier:rate,data:[model]};
      if(url==='/media/models')return {items:[model]};
      if(url==='/playground/media'){sent.push(body);return {request_id:'demo',data:[]};}
      if(url.startsWith('/usage'))return {recent:[context.row]};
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
  vm.runInContext(shared.slice(shared.indexOf('  function normUsage('),shared.indexOf('  const tpsOf =')),context);
  window.BitPortal = context.P = { UI:{components:{}}, nf:String, kf:String, api:context.api, qs:()=>'?id', keyRecords:context.keyRecords, loadKeys:context.loadKeys,
    msg:context.msg, authHeaders:()=>({}), normUsage:context.normUsage, cacheWriteParts:context.cacheWriteParts };
  context.useFetch=(loader,apply)=>{
    mounted.push(async()=>{const result=await loader();apply?.(result);});
    return {};
  };
  for(const file of ['chat-history','turn-bill','image-references'])vm.runInContext(read('ui/'+file+'.js'),context);
  const pages=read('portal-pages.js');
  const source=pages.slice(pages.indexOf('  const '+name+' = {'),pages.indexOf(name==='Media'?'  window.BitPortalPages =':'  const Security ='));
  const view=vm.runInContext(source+'\n'+name+'.setup()',context);
  for(const init of mounted)await init();
  await context.Vue.nextTick();
  return {view,sent,events,reads,fetched,context,storage};
}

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

test('a zero rate remains zero in the playground and its provisional bill',async()=>{
  const {view:p}=await page('Playground',new Map(),[],0);
  assert.equal(p.multiplier.value,0);
  p.turns.value=[{role:'assistant',model:'fixture',ms:30,usage:{prompt_tokens:1000000}}];
  const bill=p.turnBills.value[0];
  assert.equal(bill.ratio,0);
  assert.equal(bill.listText,'$1');
  assert.equal(bill.costText,'$0');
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
