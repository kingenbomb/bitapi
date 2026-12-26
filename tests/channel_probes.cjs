// Exercise the production target selection and queue without a network.
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const source = fs.readFileSync(require.resolve("../static/portal-admin.js"), "utf8");
function probes(api) {
  const context = { api };
  vm.runInNewContext(source.slice(source.indexOf("  function probePlan("), source.indexOf("  const ChannelTests =")), context);
  return context;
}
const channels = [
  {name:"demo", models:["paused","image","first","first","next"], test_models:["paused","first","next"], paused_models:["paused"]},
  {name:"offline", models:["first"], disabled:true},
  {name:"shared", models:["first"], type:"openai", source:"data", shared_key:true},
  {name:"blocked", models:["first"], plugin_blocked:true},
  {name:"empty", models:["first"], pool:{total:0}},
  {name:"other", models:["first"]},
];
const ready = plan => Array.from(plan.rows).filter(r=>!r.skip).map(r=>r.channel+"/"+r.model);

test("health checks target one eligible model per channel or all distinct channel/model pairs", ()=>{
  const {probePlan} = probes();
  assert.deepEqual(ready(probePlan(channels,"first")), ["demo/first","shared/first","other/first"]);
  assert.equal(probePlan([channels[2]],"channel").override,false);
  assert.deepEqual(ready(probePlan(channels,"all")), ["demo/first","demo/next","shared/first","other/first"]);
  assert.deepEqual(ready(probePlan([channels[1]],"channel")), ["offline/first"]);
});

test("channel checks skip models without a matching key and preserve active status counts", ()=>{
  const {probePlan, availableCount} = probes();
  const west = { name:"west", models:["alpha","beta"], available_models:["beta"], pool:{active:2,available:1} };
  const east = { name:"east", models:["beta"], available_models:[], pool:{active:1,available:0} };
  assert.equal(availableCount(west), 1);
  assert.equal(availableCount(east), 0);
  assert.equal(availableCount({pool:{active:3}}), 3);
  for (const scope of ["first","all","channel"]) {
    const plan = probePlan([west,east], scope);
    assert.deepEqual(ready(plan), ["west/beta"]);
    assert.equal(plan.rows.find(r=>r.channel==="east").skip, "无可用账号");
  }
  assert.equal(west.pool.active, 2);
});

test("injected probe models replace inventory for manual and bulk plans without changing counts", ()=>{
  const {probePlan, availableCount} = probes();
  const mount = {name:"mounted", models:["alpha","beta","beta","gamma"], source:"plugin",
    pool:{total:0,available:0}, available_models:[], probe_models:["beta","gamma"]};
  const withdrawn = {name:"withdrawn", models:["alpha"], source:"plugin", proxy:true,
    pool:{active:1,available:1}, available_models:["alpha"], probe_models:[]};
  for (const scope of ["first","all","channel"]) {
    const plan = probePlan([mount,withdrawn],scope);
    assert.deepEqual(ready(plan), scope==="first" ? ["mounted/beta"] : ["mounted/beta","mounted/gamma"]);
    assert.equal(plan.rows.find(r=>r.channel==="withdrawn").skip, "无可用账号");
    assert.equal(plan.rows.find(r=>r.primary).model, "beta");
  }
  const offline = {...mount,disabled:true};
  assert.deepEqual(ready(probePlan([offline],"first")), []);
  assert.deepEqual(ready(probePlan([offline],"channel")), ["mounted/beta","mounted/gamma"]);
  assert.equal(availableCount(mount), 0);
  assert.equal(availableCount(withdrawn), 1);
});

test("channel checks respect the concurrency cap, retain failures and stop dispatching queued probes",async ()=>{
  const active = new Set(), calls = [];
  let peak = 0;
  const {runProbes} = probes(async (_,path,body)=>{
    calls.push(body.model);
    assert(!active.has(path));
    active.add(path);
    peak = Math.max(peak,active.size);
    await new Promise(resolve=>setImmediate(resolve));
    active.delete(path);
    if (body.model==="bad") throw Error("timeout");
    return {ok:true};
  });
  const rows = ["a","a","b","c","d"].map((channel,i)=>({channel,model:i===0?"bad":String(i)}));
  const batch = {passed:0,failed:0};
  await runProbes(rows,{},batch);
  assert.equal(peak,3);
  assert.deepEqual(batch,{passed:4,failed:1});
  assert.equal(rows[0].result.error,"timeout");
  calls.length=0;
  const retry=runProbes(rows.slice(0,2),{},batch);
  batch.stopping=true;
  await retry;
  assert.deepEqual(calls,["bad"]);
  assert.equal(rows[1].status,"stopped");
});
