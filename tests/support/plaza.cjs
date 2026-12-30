'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');

module.exports = async function verifyPlaza(root) {
  const read = name => fs.readFileSync(path.join(root, 'static', name), 'utf8');
  const ctx = vm.createContext({console,window:{}, TokenRates:{},Load:{},SectionHead:{},Ic:{},PIcon:{},ModelStatus:{},
    MODE:{token:'Token'},MODE_TAG:{},SRC_TEXT:{},SORT_OPTS:[],MONO:{},fmt:String,copy(){},priceBrief(){},
    go(){},tryModel(){},guideLink(){},absTime:String,unitPrice:String,prov:()=>({n:'Vendor'})});
  vm.runInContext(read('vue.global.prod.js'),ctx);
  const {ref,computed,reactive,watch} = ctx.Vue;
  const model = (id,provider,...channels)=>({model:id,provider,channels,variants:[],chat:true,billing_mode:'token'});
  let data = [model('one','A','east','west'),model('two','A','west'),model('three','B','east')];
  Object.assign(ctx,{ref,computed,reactive,watch,onUnmounted:ctx.Vue.onUnmounted,useFetch:(loader,apply)=>({reload:async()=>{
    const result=await loader();
    apply?.(result);
  }}),
    api:async()=>({groups:[{group:'公开',group_id:1,data,show_status:true,price_access:'visible'}],show_status:true,price_access:'visible'})});
  const source = read('portal-pages.js');
  const body = source.slice(source.indexOf('  const Plaza = {'),source.indexOf('  /* ---- 在线体验 ----'));
  const p = vm.runInContext(body+'\nPlaza.setup({requestedView:"card"})',ctx);
  await p.reload();
  const names = ()=>Array.from(p.list.value,p.modelPath);
  p.toggle('channel','west');
  assert.deepEqual(names(),['west/one','west/two']);
  assert.equal(p.list.value[0].model,'one');
  p.toggle('channel','east');
  assert.equal(p.list.value.length,3);
  p.toggle('vendor','A');
  const counts = p.facets.value.find(f=>f.id==='channel').options;
  assert.deepEqual(Array.from(counts,o=>[o.value,o.count]),[['east',1],['west',2]]);
  p.reset();
  p.q.value='WEST/ONE';
  assert.deepEqual(names(),['west/one']);
  p.toggle('channel','east');
  assert.deepEqual(names(),[]);
  assert.deepEqual(Array.from(p.facets.value.find(f=>f.id==='channel').options,o=>o.count),[0,1]);
  p.reset();
  assert.equal(p.filterCount.value,0);
  p.toggle('channel','west');
  data = [model('three','B','east')];
  await p.reload();
  assert.deepEqual(names(),['east/three']);
};
