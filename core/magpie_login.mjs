// The authorization callback lives only in the short-lived login worker.
import { timingSafeEqual } from "node:crypto";

export class Failure extends Error {
  constructor(code, message) { super(message); this.code=code; }
}

const text = (value, size=160) => typeof value === "string" ? value.trim().slice(0,size) : "";
function prompt(p) {
  if (!["select","text","password"].includes(p.type) || !/^[\w.-]{1,80}$/.test(p.key) ||
      ["constructor","prototype","__proto__"].includes(p.key)) return null;
  const field = {key:p.key,type:p.type,label:text(p.message || p.label) || p.key,
    placeholder:text(p.placeholder)};
  if (p.type==="select") {
    field.options=(p.options||[]).filter(o=>typeof o.value==="string" && o.value.length<=256)
      .slice(0,100).map(o=>({label:text(o.label)||o.value,value:o.value}));
    if (!field.options.length) return null;
  }
  if (p.when && ["eq","neq"].includes(p.when.op))
    field.when={key:text(p.when.key),op:p.when.op,value:text(p.when.value,256)};
  return field;
}

export function methodsOf(hooks) {
  const methods = hooks.auth?.methods;
  if (!methods?.length) {
    const direct=!!hooks.auth && !Array.isArray(methods);
    return [{id:0,type:direct?"api":"none",label:direct?"API Key":"无需登录",direct,fields:[]}];
  }
  const result=[];
  for (const [id,m] of methods.entries()) {
    if (!["api","oauth"].includes(m.type)) continue;
    if (m.type==="oauth" && typeof m.authorize!=="function") continue;
    // Never invoke a desktop credential importer on the server.
    if (m.type==="api" && m.authorize && !m.prompts?.length) continue;
    const fields=(m.prompts||[]).map(prompt);
    if (fields.length>16 || fields.some(f=>!f)) continue;
    result.push({id,type:m.type,label:text(m.label,80) || (m.type==="api"?"API Key":"OAuth"),
      fields,direct:m.type==="api" && !m.authorize});
  }
  return result;
}

function account(value, remote) {
  if (!value || value.type!=="success" || (value.provider && value.provider!==remote))
    throw new Failure(400,"供应商未授权，请重新连接");
  const {type,provider, ...data}=value;
  if (typeof data.access==="string" && data.access)
    return {...data,type:"oauth"};
  if (typeof data.key==="string" && data.key) return {...data,type:"api"};
  throw new Failure(400,"授权没有返回可用的账号");
}

function loginURL(value) {
  let url;
  try { url=new URL(value); } catch {}
  if (!url || url.protocol!=="https:" || url.username || url.password || url.href.length>8192)
    throw new Failure(400,"插件没有返回有效的 HTTPS 登录地址");
  return url;
}

// A native loopback redirect lands on the administrator's device, not a remote VPS.
// For plugins accepting a code, bind it to the original PKCE flow. Never fetch a pasted URL.
function redirectOf(url) {
  const params=url.searchParams;
  const destination=params.get("redirect_uri");
  if (!destination) return null;
  const callback=new URL(destination);
  if (!["127.0.0.1","localhost","[::1]"].includes(callback.hostname)) return null;
  const state=params.get("state");
  if (!state || callback.username || callback.password || callback.hash ||
      !params.get("code_challenge") || params.get("code_challenge_method")!=="S256")
    throw new Failure(400,"本机回调需要 state 与 PKCE，请改用其他登录方式");
  return input=>{
    let value;
    try { value=new URL(input); } catch {}
    const got=Buffer.from(value?.searchParams.get("state")||"");
    const expected=Buffer.from(state);
    if (!value || value.username || value.password || value.hash || value.origin!==callback.origin ||
        value.pathname!==callback.pathname || value.searchParams.has("error") ||
        value.searchParams.getAll("state").length!==1 || value.searchParams.getAll("code").length!==1 ||
        !value.searchParams.get("code") || got.length!==expected.length || !timingSafeEqual(got,expected))
      throw new Failure(400,"回调地址与本次授权不匹配，请重新连接");
    return value.searchParams.get("code");
  };
}

let flow;
export async function login(provider,request,signal) {
  const {meta,hooks}=provider;
  if (request.operation==="begin") {
    const method=meta.methods.find(m=>m.id===request.method);
    if (!method || flow) throw new Failure(400,"登录方式已变化，请刷新页面");
    if (method.type==="none") return {auth:{type:"none"}};
    const hook=hooks.auth.methods?.[method.id] || {};
    const values=Object.create(null);
    for (const field of hook.prompts||[]) {
      const w=field.when;
      if (w && (w.op==="eq")!==(values[w.key]===w.value)) continue;
      if (field.condition && !await field.condition(values)) continue;
      const v=request.inputs[field.key]??"";
      if ((field.type==="select" && !field.options.some(o=>o.value===v)) ||
          (field.validate && await field.validate(v)))
        throw new Failure(400,"请检查登录参数后重试");
      values[field.key]=v;
    }
    if (!hook.authorize) {
      if (!request.key || !/^[\x21-\x7e]+$/.test(request.key)) throw new Failure(400,"请填写有效的 API Key");
      return {auth:{type:"api",key:request.key,metadata:values}};
    }
    const start=await hook.authorize(hook.prompts?.length?values:undefined,{signal});
    if (start?.type==="success") return {auth:account(start,meta.id)};
    if (!start?.callback || !["auto","code"].includes(start.method))
      throw new Failure(400,"无法开始授权，请检查插件及登录方式");
    const url=loginURL(start.url);
    const redirect=redirectOf(url);
    const manual=redirect && !request.local;
    const mode=manual?"redirect":start.method;
    flow={start,mode,redirect};
    if (mode==="auto") {
      // Poll only the local result. Do not run the provider callback on each poll.
      Promise.resolve().then(()=>start.callback(undefined,{signal})).then(
        result=>{flow.result=result; flow.done=true;},
        ()=>{flow.done=true;});
    }
    return {mode,url:url.href,instructions:text(start.instructions,600)};
  }
  if (!flow) throw new Failure(409,"授权已失效，请重新连接");
  if (flow.mode==="auto") {
    if (!flow.done) return {mode:"auto"};
    return {auth:account(flow.result,meta.id)};
  }
  const input=request.code?.trim();
  if (!input) throw new Failure(400,"请先完成供应商授权");
  const code=flow.redirect?flow.redirect(input):input;
  return {auth:account(await flow.start.callback(code,{signal}),meta.id)};
}
