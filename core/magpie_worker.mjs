// Private stdio bridge for Magpie's OpenCode v1 providers. One installed
// provider per process. There is no site database, admin session or browser here.
import { AsyncLocalStorage } from "node:async_hooks";
import { once } from "node:events";
import { readFile, stat } from "node:fs/promises";
import { registerHooks } from "node:module";
import { resolve, sep } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";
import { Failure, login, methodsOf } from "./magpie_login.mjs";

// A local authorization conflict can have the same code as a provider reply.
class UpstreamHttpFailure extends Failure {
  constructor(status, credentialMatches, headers) {
    super(status,"喜鹊插件上游请求失败");
    this.credentialMatches=credentialMatches;
    // Only forward scheduling metadata, never credentials or the response body.
    if (status === 429 && headers instanceof Headers) {
      this.limits=Object.fromEntries([...headers].filter(([name,value]) =>
        value.length <= 128 && /^(retry-after|x-ratelimit-(reset|remaining)-(requests|tokens)|x-codex-(primary|secondary)-(used-percent|reset-at|reset-after-seconds)|anthropic-ratelimit-(requests|tokens|input-tokens|output-tokens)-(remaining|reset)|anthropic-ratelimit-unified-(5h|7d)-(utilization|surpassed-threshold|status|reset))$/.test(name)));
    }
  }
}

const root = resolve(process.argv[2], "package");
const target = process.argv[3];
if (process.argv[4]) process.env.HOME=process.env.USERPROFILE=process.argv[4];
// Bun-compatible TS sources often use the emitted .js suffix in relative imports.
registerHooks({
  resolve(name, ctx, next) {
    try { return next(name, ctx); }
    catch (e) {
      if (e.code !== "ERR_MODULE_NOT_FOUND" || !/^\.{1,2}\//.test(name) ||
          !ctx.parentURL?.startsWith(pathToFileURL(root + sep).href)) throw e;
      const stem = name.replace(/\.js$/, "");
      for (const ext of [".ts", ".mts", ".mjs", ".js", "/index.ts", "/index.js"]) {
        try { return next(stem+ext, ctx); }
        catch (other) { if (other.code !== "ERR_MODULE_NOT_FOUND") throw other; }
      }
      throw e;
    }
  }
});
const write = process.stdout.write.bind(process.stdout);
process.stdout.write = () => true; // Plugin logging cannot enter the RPC stream.
const send = async (id, fields) => {
  if (!write(JSON.stringify({id, ...fields}) + "\n")) await once(process.stdout, "drain");
};
const running = new Map();
const pendingDispatch = new Map();

// The parent must commit every preceding credential update before this
// request is allowed to reach the model. Cancellation never grants access.
async function waitForDispatch(id, signal) {
  signal.throwIfAborted();
  const {promise,resolve,reject} = Promise.withResolvers();
  const abort = () => reject(signal.reason);
  pendingDispatch.set(id,resolve);
  signal.addEventListener("abort",abort,{once:true});
  try {
    await Promise.all([send(id,{ready:true}),promise]);
    signal.throwIfAborted();
  } finally {
    pendingDispatch.delete(id);
    signal.removeEventListener("abort",abort);
  }
}

const scope = new AsyncLocalStorage();
const getAuth = async () => scope.getStore()?.auth;
function credentialHeader(current, messages, override) {
  const key=override ?? (current.type==="oauth" ? current.access : current.key);
  const api=messages && current.type==="api";
  const field=api ? "x-api-key" : "authorization";
  const value=api ? key : key && "Bearer "+key;
  if (!value) return [field,value];
  // Compare the value fetch actually sends, including HTTP whitespace rules.
  // A stored value may still be replaced by a loader refresh or override.
  try { return [field,new Headers([[field,value]]).get(field)]; }
  catch { return [field,value]; }
}
function credentialState(auth, messages) {
  const [field,value]=credentialHeader(auth,messages);
  return {field,value,messages,matched:new WeakSet()};
}
const context = {
  client: {
    auth: {
      get: async () => ({data: await getAuth()}),
      set: async ({path,body}) => {
        const state=scope.getStore();
        if (!state?.managed || path?.id!==target || state.signal.aborted ||
            !["api","oauth"].includes(body?.type)) throw new Error("invalid account");
        state.auth=body;
        if (state.persist) {
          // Pending fetches keep their original set, even if the same key
          // is installed again before their responses arrive.
          state.credential=credentialState(body,state.credential.messages);
          await send(state.id,{auth:body});
        }
        return {data:true};
      }
    },
    app: { log: async () => ({}) }
  },
  directory: root, worktree: root, project: {id:"bit-api", worktree:root}
};
const network = globalThis.fetch;
// A custom fetch can send several requests and return any one of their
// responses. Only the actual response proves which credential was rejected.
async function modelFetch(input, init, credential) {
  // Explicit init.headers replaces, rather than extends, Request.headers.
  // Normalize once so an iterable is not consumed twice.
  if (init.headers!==undefined) init.headers=new Headers(init.headers);
  const headers=init.headers ?? (input instanceof Request ? input.headers : undefined);
  const {field,value,matched}=credential;
  const other=field==="authorization" ? "x-api-key" : "authorization";
  const matches=value && headers?.get(field)===value && !headers.has(other);
  const response=await network(input,init);
  if (matches) matched.add(response);
  return response;
}
globalThis.fetch = (input, init = {}) => {
  const active = scope.getStore();
  if (!active) throw new Error("network unavailable during inspection");
  const signals = [active.signal, init.signal, input?.signal].filter(Boolean);
  const options={...init, redirect:"error", signal:AbortSignal.any(signals)};
  return active.dispatched && active.credential ?
    modelFetch(input,options,active.credential) : network(input,options);
};

function entry(value) {
  return typeof value === "string" ? value : value?.import || value?.default || value?.node || value?.require;
}
function protocol(info) {
  return info?.api?.npm || info?.provider?.npm || info?.npm;
}
function compatible(npm) {
  return !npm || npm === "@ai-sdk/openai-compatible" || npm === "@ai-sdk/openai";
}
function available(models, messages=false) {
  return Object.keys(models || {}).filter(key=>{
    const sdk=protocol(models[key]);
    return !models[key]?.disabled && (!sdk || (messages?sdk==="@ai-sdk/anthropic":compatible(sdk)));
  });
}
function asProvider(id, config) {
  const provider = {...config, id, options:{...config.options}, models:{}};
  const url = config.api || config.options?.baseURL || "";
  for (const [key, model] of Object.entries(config.models || {})) {
    const details = model.provider || {};
    provider.models[key] = {...model, id:key, providerID:id, options:model.options || {},
      api:{id:model.id || key, url:details.api || url, npm:details.npm || config.npm,
        ...(typeof model.api === "object" ? model.api : {})}};
  }
  return provider;
}

// An explicit assignment of the old value still overrides the default.
// Keep the hook's objects cloneable. Deleting or redefining the property
// removes the getter, while writing even the same value sets the flag.
async function applyHeaderHook(hooks, input, headers, field) {
  const output={headers};
  let value=headers[field], written=false;
  const read=()=>value;
  const hadDefault=Object.hasOwn(headers,field);
  if (hadDefault) {
    Object.defineProperty(headers,field,{
      configurable:true,enumerable:true,get:read,
      set(next) { written=true; value=next; }
    });
  }
  await hooks["chat.headers"](input,output);
  const final=output.headers;
  const overridden=final!==headers || written ||
    (hadDefault ? Object.getOwnPropertyDescriptor(headers,field)?.get!==read : Object.hasOwn(headers,field)) ||
    Object.keys(headers).some(name=>name!==field && name.toLowerCase()===field);
  if (final instanceof Headers || Array.isArray(final))
    return {headers:Object.fromEntries(new Headers(final)),overridden};
  // A hook may put Authorization before ...headers. Mixed-case fields
  // override lowercase defaults in their original enumeration order.
  const defaults=[], overrides=[];
  for (const [name,v] of Object.entries(final ?? {})) {
    const key=name.toLowerCase();
    (key===name ? defaults : overrides).push([key,v]);
  }
  return {headers:Object.fromEntries(defaults.concat(overrides)),overridden};
}

async function load() {
  const pkg = JSON.parse(await readFile(resolve(root,"package.json"),"utf8"));
  const files = [entry(pkg.exports?.["./server"]), pkg.main, entry(pkg.exports?.["."]), entry(pkg.exports),
    ...["index","src/index","dist/index"].flatMap(p=>["js","mjs","ts","cjs","mts"].map(ext=>p+"."+ext))];
  const providers = new Map();
  let reason = "entry";
  for (const name of new Set(files)) {
    if (!name || typeof name !== "string") continue;
    const file = resolve(root,name);
    if (!file.startsWith(root+sep) || !(await stat(file).catch(()=>null))?.isFile()) continue;
    const exports = await import(pathToFileURL(file).href);
    const factories = new Set([exports.default?.server, exports.default, ...Object.values(exports)]);
    for (const fn of factories) {
      if (typeof fn !== "function") continue;
      let hooks;
      try { hooks = await fn(context, {}); } catch { reason="load"; continue; }
      const id = hooks?.auth?.provider || hooks?.provider?.id;
      if (!id || (target && target!==id) || providers.has(id)) continue;
      const methods = methodsOf(hooks);
      if (!methods.length) {
        reason = "login"; continue;
      }
      const cfg = {provider:{}};
      await hooks.config?.(cfg);
      const info = cfg.provider[id] || {};
      const messages=info.npm==="@ai-sdk/anthropic";
      if ((!messages && !compatible(info.npm)) || info.passthrough) {reason="protocol"; continue;}
      const api = info.api || info.options?.baseURL || "";
      const meta = {id, name:info.name || id, base_url:api, methods, messages,
        custom_url:methods.some(m=>m.fields.some(f=>f.key==="baseURL")),
        refresh_lead:hooks.auth?.refresh ? (hooks.auth.refreshLead ?? 60000) : null,
        concurrency:hooks.auth?.maxConcurrency ?? pkg.magpie?.maxConcurrency ?? 0,
        models:available(info.models,messages).slice(0,500)};
      providers.set(id,{meta, hooks, info});
    }
    if (providers.size || reason==="login" || reason==="protocol") break;
  }
  return {providers,reason};
}

// Match the gateway's event boundaries even when CRLF or UTF-8 spans chunks.
async function* eventData(body) {
  let line="", data="", size=0, afterCR=false;
  for await (const text of body.pipeThrough(new TextDecoderStream("utf-8",{fatal:true}))) {
    for (const [part] of text.matchAll(/[^\r\n]+|[\r\n]/g)) {
      const crlf=afterCR && part==="\n";
      afterCR=part==="\r";
      if (crlf) continue;
      if (part!=="\n" && part!=="\r") {
        size+=Buffer.byteLength(part);
        if (size>4*1024*1024) throw new Error("invalid frame");
        line+=part;
        continue;
      }
      if (!line) {
        if (data.trim()) yield data.trim();
        data="";
        size=0;
      } else if (line.startsWith("data:")) {
        if (data) data+="\n";
        data+=line.slice(line[5]===" " ? 6 : 5);
      }
      line="";
    }
  }
}

async function call(request, id, signal, provider) {
  const {info,hooks,meta} = provider;
  const spec = asProvider(meta.id, info);
  if (request.operation === "refresh") {
    const auth = await getAuth();
    const update=await hooks.auth.refresh(auth,spec);
    if (!update) return null;
    return {...auth,...update,type:"oauth"};
  }
  if (request.operation === "models") {
    const auth = await getAuth();
    const models = await hooks.provider?.models?.(spec, {auth,signal}) ?? spec.models;
    return available(models,meta.messages).slice(0,1000);
  }
  const model = spec.models[request.upstream_model] ?? {
    id:request.upstream_model, providerID:meta.id, options:{},
    api:{id:request.upstream_model, url:request.base_url, npm:info.npm}
  };
  if (model.disabled || !available({model},meta.messages).length)
    throw new Failure(400,"该模型的原生协议暂不兼容");
  const options = await hooks.auth?.loader?.(getAuth,spec) || {};
  const base = options.baseURL || (meta.custom_url ? request.base_url : model.api.url) || request.base_url;
  const path = base.replace(/\/+$/,"") + (meta.messages?"/messages":"/chat/completions");
  const body = {...request.body, model:model.api.id || request.upstream_model, stream:request.stream};
  if (request.stream && !meta.messages) body.stream_options={...body.stream_options,include_usage:true};
  else delete body.stream_options;
  // Apply case-insensitive overrides in order. Never forward the caller's site credentials.
  const baseHeaders = new Headers({"Content-Type":"application/json",
    "Accept":request.stream?"text/event-stream":"application/json"});
  // The loader may have replaced the managed credential via client.auth.set.
  const auth=await getAuth();
  const [field,credential]=credentialHeader(auth,meta.messages,options.apiKey);
  if (meta.messages) baseHeaders.set("anthropic-version","2023-06-01");
  let overridden=options.apiKey!=null;
  for (const extra of [info.options?.headers, model.headers, options.headers]) {
    if (extra) new Headers(extra).forEach((value,key)=>{
      if (key===field) overridden=true;
      baseHeaders.set(key,value);
    });
  }
  if (credential && !baseHeaders.has(field)) baseHeaders.set(field,credential);
  let headers=Object.fromEntries(baseHeaders);
  if (hooks["chat.headers"]) {
    const result=await applyHeaderHook(hooks,
      {model,agent:"build",provider:{info:spec}},headers,field);
    headers=result.headers;
    overridden ||= result.overridden;
  }
  // The headers hook can also rotate auth. Replace only an untouched default.
  const [nextField,nextValue]=credentialHeader(await getAuth(),meta.messages);
  if (!overridden && headers[field]===credential &&
      (nextField!==field || nextValue!==credential)) {
    delete headers[field];
    if (nextValue) headers[nextField] ??= nextValue;
  }
  const fetchModel = options.fetch || fetch;
  const init = {method:"POST",headers,body:JSON.stringify(body),signal};
  if (typeof fetchModel !== "function") throw new Error("invalid fetch");
  await waitForDispatch(id,signal);
  const state=scope.getStore();
  state.dispatched=true;
  const response = await fetchModel(path,init);
  if (!response.ok) {
    const status = response.status;
    try { await response.body?.cancel(); } catch { /* The HTTP status is already known. */ }
    if (Number.isInteger(status) && status>=400 && status<=599)
      throw new UpstreamHttpFailure(status,state.credential?.matched.has(response)===true,response.headers);
    throw new Failure(502,"喜鹊插件上游请求失败");
  }
  if (!request.stream) {
    const reply = await response.json();
    if (meta.messages) return reply;
    if (!reply?.choices?.[0]?.message || reply.error) throw new Error("invalid response");
    return {...reply, model:request.model};
  }
  let tailBytes=0;
  const tail=[];
  for await (const data of eventData(response.body)) {
    if (meta.messages) {
      const event=JSON.parse(data);
      if (event.type==="error") throw new Error("invalid response");
      await send(id,{chunk:event});
      if (event.type==="message_stop") return null;
      continue;
    }
    if (data==="[DONE]") {
      if (!tail.length) throw new Error("missing finish");
      for (const chunk of tail) await send(id,{chunk});
      return null;
    }
    const event=JSON.parse(data);
    if (event.error || !Array.isArray(event.choices)) throw new Error("invalid response");
    const chunk={...event, model:request.model};
    // The gateway considers finish_reason terminal. Release that frame and
    // its usage trailer only when the upstream has actually sent [DONE].
    if (tail.length || event.choices.some(c=>c.finish_reason)) {
      tailBytes+=Buffer.byteLength(data);
      if (tail.length>=128 || tailBytes>4*1024*1024) throw new Error("invalid trailer");
      tail.push(chunk);
    } else await send(id,{chunk});
  }
  throw new Error("incomplete stream");
}

let loaded;
async function dispatch(id, request) {
  const ctrl = new AbortController();
  running.set(id,ctrl);
  const timer = setTimeout(()=>ctrl.abort(), request.timeout * 1000);
  try {
    const {providers,reason} = await (loaded ??= load());
    if (request.operation==="inspect") {
      await send(id,{result:{providers:Array.from(providers.values(),v=>v.meta),reason}});
      return;
    }
    const provider = providers.get(target);
    if (!provider) throw new Error("missing provider");
    const state = {id,auth:request.auth||{type:"api", key:request.key},signal:ctrl.signal,
      managed:!!request.auth,persist:!!request.persist};
    if (state.persist) state.credential=credentialState(state.auth,provider.meta.messages);
    if (["begin","finish"].includes(request.operation)) {
      const result=await scope.run(state,()=>login(provider,request,ctrl.signal));
      await send(id,{result});
      return;
    }
    if (!request.auth && provider.meta.custom_url) {
      const validate = provider.hooks.auth.methods.find(m=>m.type==="api"&&!m.authorize)
        ?.prompts?.find(p=>p.key==="baseURL")?.validate;
      if (validate && await validate(request.base_url)) throw new Failure(400,"插件不接受这个上游地址");
      state.auth.metadata = {baseURL:request.base_url};
    }
    const result = await scope.run(state,()=>call(request,id,ctrl.signal,provider));
    await send(id,{result:request.connect?{models:result,auth:state.auth}:result});
  } catch (e) {
    const failure = e instanceof Failure ? e : ctrl.signal.aborted ?
      new Failure(504,"插件请求超时") : new Failure(502,"喜鹊插件加载失败或返回了不完整的响应");
    await send(id,{error:failure.code,message:failure.message,upstream_http:failure instanceof UpstreamHttpFailure,
      credential_matches:failure.credentialMatches,limits:failure.limits});
  } finally {
    clearTimeout(timer);
    running.delete(id);
  }
}

const lines = createInterface({input:process.stdin,crlfDelay:Infinity});
for await (const line of lines) {
  const command = JSON.parse(line);
  if ("cancel" in command) running.get(command.cancel)?.abort();
  else if ("dispatch" in command) pendingDispatch.get(command.dispatch)?.();
  else void dispatch(command.id, command.request);
}
for (const ctrl of running.values()) ctrl.abort();
process.exit(0);
