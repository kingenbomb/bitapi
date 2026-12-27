// Worker for a single trusted package. No platform secrets, DB access or listening socket.
import { readFileSync } from "node:fs";
import { resolve, sep } from "node:path";
import { pathToFileURL } from "node:url";
import { createInterface } from "node:readline";
import { registerHooks } from "node:module";

const dir = resolve(process.argv[2], "package");
const kind = process.argv[3];
const manifest = JSON.parse(readFileSync(resolve(dir, "package.json"), "utf8"));
const meta = manifest.magpie || {};
const write = process.stdout.write.bind(process.stdout);
process.stdout.write = () => true;
const jobs = new Map();
const allowedHooks = ["onRequest","onAccount","onProvider","onEvent","onResponse"];
let loaded;
if (kind !== "tools") {
  // Gateway filters and configuration generators have no reason to contact an upstream.
  globalThis.fetch = undefined;
  globalThis.WebSocket = undefined;
  registerHooks({resolve(name, ctx, next) {
    const result = next(name, ctx);
    if (!result.url.startsWith(pathToFileURL(dir + sep).href)) throw Error("local imports only");
    return result;
  }});
}
function entry(v) {
  return typeof v === "string" ? v : v?.import || v?.node || v?.default || v?.file;
}
async function load() {
  let file = kind === "middleware" ? entry(meta.middleware || meta.hooks)
    : kind === "agent" ? entry(meta.agent) : entry(meta.tools);
  file ||= entry(manifest.exports?.["."] || manifest.exports) || manifest.main || "./index.js";
  const path = resolve(dir,file);
  if (!path.startsWith(dir + sep)) throw Error("invalid entry");
  const mod = await import(pathToFileURL(path).href);
  const api = {...(typeof mod.default === "object" ? mod.default : {}), ...mod};
  if (kind === "agent") {
    const agent = api.agent || (api.id && api);
    if (!agent || !/^[a-z0-9_.-]{1,96}$/.test(agent.id) || typeof agent.config !== "string")
      throw Error("invalid agent");
    const {id, name, config, format, model, startup, prefix, notice} = agent;
    return {api, details:{agent:{id, name, config, format, model, startup, prefix, notice}}};
  }
  if (kind === "middleware") {
    const hooks = allowedHooks.filter(h => typeof api[h] === "function");
    if (!hooks.length) throw Error("no supported hook");
    return {api, details: {hooks}};
  }
  const tools = new Map();
  const init = {directory:dir, worktree:dir, project:{id:"bit-api", worktree:dir},
    client:{app:{log:async()=>({})}}};
  const candidates = [api, ...new Set(Object.values(mod).filter(f=>typeof f === "function"))];
  for (const candidate of candidates) {
    let value = candidate;
    if (typeof value === "function") {
      try { value = await value(init); } catch { continue; }
    }
    for (const [name,tool] of Object.entries(value?.tool || value?.tools || {})) {
      if (typeof tool?.execute==="function" && /^[\w.-]{1,100}$/.test(name)) tools.set(name,tool);
    }
    if (tools.size) break;
  }
  if (!tools.size) throw Error("empty tool set");
  const specs = [...tools].slice(0,128).map(([name,t])=>{
    const args = t.args || t.inputSchema || {};
    const schema = typeof args.toJSONSchema==="function" ? args.toJSONSchema() : args.type==="object"
      ? args : {type:"object",properties:Object.fromEntries(Object.entries(args).map(([k,z])=>[k,{
        type:z?.type || "string", description:z?.description}]))};
    return {name, description:String(t.description || "").slice(0,600), schema};
  });
  return {tools, details:{tools:specs}};
}
function validate(schema,v) {
  if (!schema) return;
  const type = Array.isArray(v) ? "array" : v===null ? "null" : typeof v;
  const types=Array.isArray(schema.type) ? schema.type : [schema.type];
  if (schema.type && !types.includes(type) &&
      !(types.includes("integer") && Number.isInteger(v))) throw Error("argument type");
  if (Array.isArray(schema.enum) && !schema.enum.includes(v)) throw Error("enum");
  if (type==="object") {
    for (const key of schema.required || []) if (!Object.hasOwn(v,key)) throw Error("required");
    for (const key of Object.keys(v)) {
      if (schema.additionalProperties===false && !Object.hasOwn(schema.properties||{},key)) throw Error("unknown");
      validate(schema.properties?.[key],v[key]);
    }
  }
  if (type==="array" && schema.items) for (const item of v) validate(schema.items,item);
}
async function run(req,controller,id) {
  const {api,details,tools} = await (loaded ||= load());
  if (req.operation==="inspect") return details;
  const args=req.input || {}, options=req.options || {};
  if (kind==="agent") {
    const a=details.agent;
    const {model,models,gateway}=args;
    const keys=api.connect ? await api.connect({agent:a,model,models,gateway,options,decisionModels:[]}) : {};
    const result={...keys};
    if (a.model && model) result[a.model]=(a.prefix||"")+model.id;
    return {file:a.config,format:a.format,keys:result, startup:a.startup && {
      file:a.startup.config,keys:{...a.startup.keys,[a.startup.model]:(a.prefix||"")+model.id}}};
  }
  if (kind==="tools") {
    const tool=tools.get(args.name);
    if (!tool) throw Error("unknown tool");
    const schema=tool.args || tool.inputSchema || {};
    let input=args.arguments || {};
    if (typeof schema.parseAsync==="function") input=await schema.parseAsync(input);
    else if (schema.type==="object") validate(schema,input);
    else for (const [k,z] of Object.entries(schema))
      if (typeof z?.parseAsync==="function") input[k]=await z.parseAsync(input[k]);
    return await tool.execute(input,{agent:"bit-api",abort:controller.signal,options,directory:dir,
      worktree:dir,sessionID:"market",messageID:String(id),metadata(){}});
  }
  const hook=args.hook || "onRequest";
  if (!details.hooks.includes(hook)) throw Error("unknown hook");
  let rejection;
  const state=args.state || {};
  const ctx={state,options,protocol:args.protocol||"openai",agent:"bit-api",status:args.status||200,
    provider:args.provider, reject(code,message) {
      rejection={status:Number.isInteger(code)&&code>=400&&code<500?code:403,
        message:String(message || (typeof code==="string" ? code : "请求被中间件拒绝")).slice(0,300)};
    }};
  const value=await api[hook](args.body,ctx);
  return {body:value===undefined ? args.body : value, state, rejection};
}
async function handle({id,request,cancel}) {
  if (cancel!==undefined) {jobs.get(cancel)?.abort();return;}
  const controller=new AbortController();
  jobs.set(id,controller);
  try {
    const result=await run(request,controller,id);
    const line=JSON.stringify({id,result:result??null});
    if (Buffer.byteLength(line)>2*1024*1024) throw Error("too large");
    write(line+"\n");
  } catch {
    write(JSON.stringify({id,error:422,message:"扩展运行失败，请检查入口、参数和运行依赖"})+"\n");
  } finally {jobs.delete(id);}
}
for await (const line of createInterface({input:process.stdin})) {
  try { void handle(JSON.parse(line)); } catch { break; }
}
