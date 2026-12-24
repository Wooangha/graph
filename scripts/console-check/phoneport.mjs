// The phones' port as docs/mobile-spec.md 4 has it, small: enough for the page, in front of a real
// backend. The page is put together from the source as `src/remote/server.rs` does. And `Front`:
// the address the browser opens, behind which the server can be taken away or be another one.
import {createHash,createHmac,randomBytes} from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import path from "node:path";
const source=path.join(import.meta.dirname,"../../src/remote/console");
const read=n=>fs.readFileSync(path.join(source,n),"utf8");
// The files of the script in the page's order, as `CONSOLE_SCRIPT` names them.
const files=[...fs.readFileSync(path.join(source,"../server.rs"),"utf8").matchAll(/include_str!\("console\/(\w+\.js)"\)/g)].map(m=>m[1]);
export function phonePage(){
  const script="\n"+files.map(read).join("").replaceAll("__UNLIMITED__","4294967295").replaceAll("__PHONE_PORT__","true").replaceAll("__BUILD__","");
  // As text: a `$` in the script means nothing.
  const html=read("page.html").replace("/*STYLE*/\n",()=>read("style.css")+read("phone.css")).replace("\n/*SCRIPT*/\n",()=>script);
  const hash=createHash("sha256").update(script).digest("base64");
  return {html,policy:`default-src 'none'; script-src 'sha256-${hash}'; style-src 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; manifest-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'`};
}
const ALLOWED=[["GET",/^\/api\/(ping|graphs|inbox)$/],["GET",/^\/api\/g\/[^/]+\/(brief|map|requests|request\/\d+(\/flow)?|node\/\d+\/log)$/],["POST",/^\/api\/g\/[^/]+\/(open|node\/\d+\/(message|steer|stop)|question\/\d+\/answer|request\/\d+\/(cancel|retry)|stop_all|continue)$/],["POST",/^\/api\/(uploads|drawing\/flow)$/],["PUT",/^\/api\/uploads\/\w+$/],["DELETE",/^\/api\/uploads\/\w+$/]];
const STATUS=["running","questions","errors","retrying","limited","paused"];
const only=(o,keys)=>Object.fromEntries(keys.filter(k=>k in o).map(k=>[k,o[k]]));
const listen=(server,port)=>new Promise((ok,no)=>{server.once("error",no);server.listen(port,"127.0.0.1",()=>ok(server.address().port));});
const shut=server=>new Promise(r=>{server.close(r);server.closeAllConnections();});

export class FakePort{
  // `backend.call(method, path, body)` asks the backend with the master token. `unopened`: the
  // graphs to show as not opened yet.
  constructor(backend){this.backend=backend;this.devices=new Map();this.codes=new Set();this.turned=null;this.unopened=new Set();
    this.server=http.createServer((q,s)=>{const parts=[];q.on("data",c=>parts.push(c));q.on("end",()=>this.answer(q,Buffer.concat(parts)).catch(e=>[500,{error:"백엔드에서 오류가 났어요",code:"error",why:String(e)}]).then(([status,body,head])=>{
      s.writeHead(status,{"Cache-Control":"no-store","X-Content-Type-Options":"nosniff","Referrer-Policy":"no-referrer","Content-Type":"application/json",...head});s.end(typeof body==="string"?body:JSON.stringify(body));}));});}
  async start(){this.host=`127.0.0.1:${await listen(this.server,0)}`;}
  stop(){return shut(this.server);}
  async code(){const code=[...randomBytes(8)].map(b=>"0123456789ABCDEFGHJKMNPQRSTVWXYZ"[b%32]).join("");this.codes.clear();this.codes.add(code);return code;}
  async drop(id){this.devices.delete(id);}
  async known(id){return this.devices.has(id);}
  async answer(q,bytes){
    const piece=q.headers["content-type"]==="application/octet-stream",text=piece?"":bytes.toString();
    const no=(status,code,error)=>[status,{error,code}],p=q.url.split("?")[0];
    // `turned`: every request is turned away, as while stopped or getting ready.
    if(this.turned)return no(...this.turned);
    if(p==="/"){const {html,policy}=phonePage();return [200,html,{"Content-Type":"text/html; charset=utf-8","Content-Security-Policy":policy,"X-Frame-Options":"DENY"}];}
    const json=()=>{if(q.headers["content-type"]!=="application/json")return null;return JSON.parse(text);};
    if(p==="/api/pair"&&q.method==="POST"){
      const j=json();if(!j)return no(415,"type","application/json이 아니에요");
      if(!this.codes.delete(j.code))return no(403,"code","코드가 맞지 않거나 시간이 지났어요. PC에서 새 코드를 만들어 주세요");
      const id=randomBytes(8).toString("hex"),token=randomBytes(32).toString("hex");
      this.devices.set(id,{name:j.name,key:createHash("sha256").update(token).digest()});return [200,{device:id,name:j.name,token}];
    }
    const gone=no(401,"disconnected","이 기기의 연결이 끊겼어요");
    if(p==="/api/phone/hello"&&q.method==="POST"){
      const j=json();if(!j)return no(415,"type","application/json이 아니에요");
      if(!/^[A-Za-z0-9_-]{16,128}$/.test(j.nonce))return no(400,"nonce","nonce가 어긋나요");
      const d=this.devices.get(j.device);return d?[200,{proof:createHmac("sha256",d.key).update("wovi-hello:"+j.nonce).digest("hex")}]:gone;
    }
    const key=createHash("sha256").update((q.headers.authorization||"").replace(/^Bearer /,"")).digest("hex");
    const me=[...this.devices].find(([,d])=>d.key.toString("hex")===key);
    if(!me)return gone;
    if(p==="/api/phone/me"&&q.method==="DELETE"){this.devices.delete(me[0]);return [200,{ok:true}];}
    if(!ALLOWED.some(([m,r])=>m===q.method&&r.test(p)))return no(403,"not_allowed","휴대폰에서는 할 수 없어요");
    const graph=(p.match(/^\/api\/g\/([^/]+)\//)||[])[1],shut=this.unopened.has(graph);
    if(shut&&p.endsWith("/open"))this.unopened.delete(graph);
    else if(shut&&p.endsWith("/brief"))return [200,{open:false,name:"열지 않은 그래프",auto_resume:true}];
    else if(shut)return no(409,"graph_closed","아직 열지 않은 그래프예요");
    let j;
    try{j=await this.backend.call(q.method,q.url,piece?bytes:text?JSON.parse(text):undefined);}
    catch(e){const m=/ (\d{3}) (\{.*)$/s.exec(e.message);if(!m)throw e;return [+m[1],{code:"refused",...JSON.parse(m[2])}];}
    if(p==="/api/ping")j={...only(j,["ok","started_ms","build_id","app_version"]),access:"phone"};
    if(p==="/api/graphs")j={index:{graphs:j.index.graphs.map(g=>only(g,["id","name"]))},status:Object.fromEntries(Object.entries(j.status).filter(([id])=>!this.unopened.has(id)).map(([id,s])=>[id,only(s,STATUS)])),inbox_rev:j.inbox_rev,started_ms:j.started_ms};
    if(p==="/api/inbox")j={questions:j.questions,replies:(j.replies||[]).map(r=>only(r,["graph","graph_name","id","node","name","kind","finished_ms","created_ms","title","first","jobs","agents","who"]))};
    return [200,j];
  }
}
// The phones' port of a backend that is running: `page` its address, `host` the name it is asked
// by, `app` and `token` the address of the app's own port and the master token.
export class RealPort{
  constructor({page,host,backend}){this.upstream=new URL(page).host;this.host=host||this.upstream;this.backend=backend;}
  async start(){} async stop(){}
  async code(){return (await this.backend.call("POST","/api/phone/code",{})).code;}
  async drop(id){await this.backend.call("DELETE",`/api/phone/device/${id}`);}
  async known(id){return JSON.stringify(await this.backend.call("GET","/api/phone?card=1&again=0")).includes(id);}
}
export const OTHERS={
  html:(q,s)=>{s.writeHead(200,{"Content-Type":"text/html"});s.end("<h1>it works</h1>");},
  json:(q,s)=>{s.writeHead(200,{"Content-Type":"application/json"});s.end('{"ok":true,"proof":"'+"0".repeat(64)+'"}');},
  "404":(q,s)=>{s.writeHead(404,{"Content-Type":"application/json"});s.end('{"error":"not found"}');},
};
export class Front{
  // `meddle(q)` may answer what becomes of a request: `lose` (done, but its answer never comes),
  // `cut` (it never arrives), a number: it is held up that many ms, or [status, body]: that is the answer.
  constructor(port){this.to=port;this.log=[];this.strange=[];this.meddle=()=>null;}
  async start(){this.server=http.createServer((q,s)=>this.pass(q,s));this.port=await listen(this.server,this.port||0);this.url=`http://127.0.0.1:${this.port}/`;}
  stop(){const s=this.server;this.server=null;return s?shut(s):null;}
  // Another program takes the port. All it is told is kept, as it came.
  async other(kind){
    await this.stop();
    this.server=http.createServer((q,s)=>{const parts=[];q.on("data",c=>parts.push(c));q.on("end",()=>{this.strange.push({method:q.method,path:q.url,head:q.rawHeaders.join("\n"),body:Buffer.concat(parts).toString()});OTHERS[kind](q,s);});});
    await listen(this.server,this.port);
  }
  async back(){await this.stop();await this.start();}
  api(since=0){return this.log.slice(since).filter(e=>e.path.startsWith("/api/"));}
  async pass(q,s){
    const how=this.meddle(q);
    if(how==="cut"){q.socket.destroy();return;}
    if(Array.isArray(how)){this.log.push({at:Date.now(),method:q.method,path:q.url,auth:!!q.headers.authorization});q.resume();q.on("end",()=>{s.writeHead(how[0],{"Content-Type":"application/json"});s.end(JSON.stringify(how[1]));});return;}
    if(typeof how==="number")await new Promise(r=>setTimeout(r,how));
    this.log.push({at:Date.now(),method:q.method,path:q.url,auth:!!q.headers.authorization});
    const [host,port]=(this.to.upstream||this.to.host).split(":");
    const up=http.request({host,port,method:q.method,path:q.url,headers:{...q.headers,host:this.to.host},agent:false},u=>{
      // Cut off within the answer: a connection closed before it makes Firefox send it again by itself.
      if(how==="lose"){s.writeHead(u.statusCode,{"Content-Type":"application/json","Content-Length":999});s.write("{");u.resume();setTimeout(()=>q.socket.destroy(),30);return;}
      s.writeHead(u.statusCode,u.headers);u.pipe(s);});
    up.on("error",()=>q.socket.destroy());q.pipe(up);
  }
}
