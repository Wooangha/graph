// A backend of its own in ~/.cache, a proxy in front of it that can break, and Firefox over
// WebDriver BiDi. Everything it starts, it ends by its pid.
import {spawn} from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
export const wait=ms=>new Promise(r=>setTimeout(r,ms));
const here=import.meta.dirname;
// Not in the temp folder: that is memory on some machines.
const root=path.join(os.homedir(),".cache/wovi-mobile-test");
// `SHOTS`: another folder in ~/.cache for the pictures.
const shots=path.join(os.homedir(),".cache",process.env.SHOTS||"wovi-mobile-shots");
for(const d of [root,shots])fs.mkdirSync(d,{recursive:true});
export const TOKEN="mobile-test-token";
export async function until(what,f,ms=15000){const end=Date.now()+ms;let last;while(Date.now()<end){try{last=await f();if(last)return last;}catch(e){last=e;}await wait(60);}throw new Error(`기다렸지만 안 됐어요: ${what} (${last instanceof Error?last.message:JSON.stringify(last)})`);}

export class Backend{
  constructor(bin){
    this.dir=fs.mkdtempSync(path.join(root,"run-"));this.bin=path.resolve(bin);this.port=20000+Math.floor(Math.random()*20000);
    for(const d of ["home","store","work","tmp"])fs.mkdirSync(path.join(this.dir,d));
    fs.writeFileSync(path.join(this.dir,"store","settings.json"),JSON.stringify({auto_resume:true}));
  }
  async start(){
    this.child=spawn(this.bin,["daemon",`127.0.0.1:${this.port}`,"--token",TOKEN],{cwd:path.join(this.dir,"work"),env:{HOME:path.join(this.dir,"home"),AI_GRAPH_STORE:path.join(this.dir,"store"),TMPDIR:path.join(this.dir,"tmp"),PATH:path.join(here,"fakebin")+":/usr/bin:/bin",LANG:"C.UTF-8"},stdio:"ignore"});
    // A new binary on a busy PC takes its time.
    await until("백엔드가 켜짐",()=>this.call("GET","/api/ping"),30000);
  }
  // As the app stops it: everything is saved first. A signal would lose what isn't on the disk yet.
  async stop(){
    const c=this.child;if(!c)return;
    const gone=new Promise(r=>c.once("exit",r));
    this.child=null;
    try{await this.call("POST","/api/shutdown",{});}catch(e){c.kill("SIGKILL");}
    await Promise.race([gone,wait(8000).then(()=>c.kill("SIGKILL"))]);await gone;
  }
  async call(method,p,body){
    const r=await fetch(`http://127.0.0.1:${this.port}${p}`,{method,headers:{Authorization:"Bearer "+TOKEN,"Content-Type":"application/json"},body:body===undefined?undefined:JSON.stringify(body)});
    const t=await r.text();if(!r.ok)throw new Error(`${method} ${p} ${r.status} ${t}`);return JSON.parse(t);
  }
}
// Modes: pass, down (no answer at all), hang, 502, 503html, 503json. `lose`: a pattern whose next
// match is done, but whose answer never arrives.
export class Proxy{
  constructor(backend){this.backend=backend;this.mode="pass";this.lose=null;this.log=[];
    this.server=http.createServer((q,s)=>this.handle(q,s));}
  start(){return new Promise(r=>this.server.listen(0,"127.0.0.1",()=>{this.port=this.server.address().port;r();}));}
  stop(){this.server.closeAllConnections();return new Promise(r=>this.server.close(r));}
  handle(q,s){
    const entry={at:Date.now(),method:q.method,path:q.url,bytes:0,status:0,body:""};this.log.push(entry);
    const chunks=[];q.on("data",c=>chunks.push(c));q.on("end",()=>{
      const body=Buffer.concat(chunks);entry.body=body.toString();
      if(this.mode==="down"){q.socket.destroy();return;}
      if(this.mode==="hang")return;
      if(this.mode==="502"||this.mode==="503html"){s.writeHead(+this.mode.slice(0,3),{"Content-Type":"text/html"});s.end("<h1>bad gateway</h1>");return;}
      if(this.mode==="503json"){s.writeHead(503,{"Content-Type":"application/json"});s.end(JSON.stringify({error:"백엔드를 종료하는 중이라 받지 못했어요. 백엔드가 다시 켜지면 다시 시도해 주세요"}));return;}
      const lost=this.lose&&this.lose.test(q.url);if(lost)this.lose=null;
      const up=http.request({host:"127.0.0.1",port:this.backend.port,method:q.method,path:q.url,headers:{...q.headers,connection:"close"},agent:false},u=>{
        const parts=[];u.on("data",c=>parts.push(c));u.on("end",()=>{
          const all=Buffer.concat(parts);entry.bytes=all.length;entry.status=u.statusCode;
          // Cut off within the answer: a connection closed before it makes Firefox send it again by itself.
          if(lost){entry.lost=true;s.writeHead(u.statusCode,{"Content-Type":"application/json","Content-Length":all.length+9});s.write(all);setTimeout(()=>q.socket.destroy(),30);return;}
          s.writeHead(u.statusCode,u.headers);s.end(all);});});
      up.on("error",()=>q.socket.destroy());up.end(body);
    });
  }
  api(since=0){return this.log.slice(since).filter(e=>e.path.startsWith("/api/"));}
}
export class Browser{
  // A tab hides the one opened before it; pages used side by side need a `window` each.
  kind="tab";
  // More of Firefox's own settings, before `start`.
  prefs={};
  async start(){
    this.dir=fs.mkdtempSync(path.join(root,"fx-"));
    fs.writeFileSync(path.join(this.dir,"user.js"),'user_pref("browser.shell.checkDefaultBrowser",false);user_pref("datareporting.policy.dataSubmissionEnabled",false);user_pref("app.update.enabled",false);user_pref("browser.startup.page",0);user_pref("network.captive-portal-service.enabled",false);user_pref("network.connectivity-service.enabled",false);user_pref("browser.tabs.unloadOnLowMemory",false);\n'+Object.entries(this.prefs).map(([k,v])=>`user_pref(${JSON.stringify(k)},${JSON.stringify(v)});\n`).join(""));
    this.child=spawn("/usr/bin/firefox",["--headless","--no-remote","--profile",this.dir,"--remote-debugging-port=0"],{env:{...process.env,HOME:this.dir,MOZ_HEADLESS:"1"},stdio:["ignore","pipe","pipe"]});
    const url=await new Promise((ok,no)=>{let t="";const see=d=>{t+=d;const m=t.match(/WebDriver BiDi listening on (ws:\S+)/);if(m)ok(m[1]);};this.child.stderr.on("data",see);this.child.stdout.on("data",see);setTimeout(()=>no(new Error("Firefox가 안 켜졌어요 "+t)),40000);});
    this.ws=new WebSocket(url+"/session");await new Promise((ok,no)=>{this.ws.onopen=ok;this.ws.onerror=no;});
    this.id=0;this.waiting=new Map();
    this.ws.onmessage=m=>{const j=JSON.parse(m.data);const w=this.waiting.get(j.id);if(w){this.waiting.delete(j.id);j.type==="error"?w.no(new Error(j.error+": "+j.message)):w.ok(j.result);}else if(j.method==="log.entryAdded"&&j.params.level==="error"){if(!(this.fast.has(j.params.source?.context)&&/Permission denied to access/.test(j.params.text)))this.errors.push(j.params.text);}};
    this.errors=[];
    // Pages with a clock of the test's own: Firefox reports its script for the page there.
    this.fast=new Set();
    await this.send("session.new",{capabilities:{}});
    await this.send("session.subscribe",{events:["log.entryAdded"]});
  }
  send(method,params={}){const id=++this.id;return new Promise((ok,no)=>{this.waiting.set(id,{ok,no});this.ws.send(JSON.stringify({id,method,params}));});}
  async stop(){try{await this.send("browser.close");}catch(e){}const c=this.child;await Promise.race([new Promise(r=>c.exitCode!==null?r():c.once("exit",r)),wait(6000).then(()=>c.kill("SIGKILL"))]);fs.rmSync(this.dir,{recursive:true,force:true});}
  // A page in a user context of its own: no storage shared with the others.
  // `user`: that of another page, to be a second tab beside it.
  async page(width,height,preload,user){
    const userContext=user||(await this.send("browser.createUserContext")).userContext;
    const {context}=await this.send("browsingContext.create",{type:this.kind,userContext});
    const p=new Page(this,context,userContext);await p.size(width,height);
    if(preload)this.fast.add(context);
    if(preload)await this.send("script.addPreloadScript",{functionDeclaration:preload,contexts:[context]});
    return p;
  }
}
class Page{
  constructor(b,context,user){this.b=b;this.context=context;this.user=user;}
  size(width,height){return this.b.send("browsingContext.setViewport",{context:this.context,viewport:{width,height}});}
  open(url){return this.b.send("browsingContext.navigate",{context:this.context,url,wait:"complete"});}
  reload(){return this.b.send("browsingContext.reload",{context:this.context,wait:"complete"});}
  history(delta){return this.b.send("browsingContext.traverseHistory",{context:this.context,delta});}
  async js(f,...args){
    const code=typeof f==="string"?f:`(${f})(...${JSON.stringify(args)})`;
    const r=await this.b.send("script.evaluate",{expression:`(async()=>JSON.stringify(await (${code})))()`,target:{context:this.context},awaitPromise:true});
    if(r.type==="exception")throw new Error(r.exceptionDetails.text);
    return r.result.value===undefined?undefined:JSON.parse(r.result.value);
  }
  async shot(name){const {data}=await this.b.send("browsingContext.captureScreenshot",{context:this.context});fs.writeFileSync(path.join(shots,name+".png"),Buffer.from(data,"base64"));}
  // A tap in the middle of what `sel` (or the button with `text`) shows: a real pointer event.
  // What is out of sight, or behind a bar, is scrolled to first.
  // On a busy PC the finger may stay down for longer than a tap takes, and Firefox makes no click
  // of that, on any page: only then it is done again.
  async tap(sel,text){
    for(;;){
      await this.js(()=>{const t=window.lastTap={down:0,held:0,click:false};const on=(n,f)=>addEventListener(n,f,{capture:true,once:true});on("pointerdown",()=>{t.down=performance.now();});on("pointerup",()=>{t.held=performance.now()-t.down;});on("click",()=>{t.click=true;});});
      await this.press(sel,text);
      const long=await this.js(async()=>{const t=window.lastTap;if(!t||t.click||t.held<250)return false;await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));return !t.click;}).catch(()=>false);
      if(!long)return;
    }
  }
  async press(sel,text){
    const at=await until(`${sel} ${text||""} 보임`,()=>this.js((sel,text)=>{const e=[...document.querySelectorAll(sel)].find(e=>e.getClientRects().length&&!e.disabled&&(!text||e.textContent.includes(text)));if(!e)return null;const at=()=>{const r=e.getBoundingClientRect();return [r.left+r.width/2,r.top+Math.min(r.height/2,40)];},hit=document.elementFromPoint(...at());if(!hit||!e.contains(hit))e.scrollIntoView({block:"center"});return at();},sel,text));
    const [x,y]=at.map(Math.round);
    await this.b.send("input.performActions",{context:this.context,actions:[{type:"pointer",id:"f",parameters:{pointerType:"touch"},actions:[{type:"pointerMove",x,y},{type:"pointerDown",button:0},{type:"pointerUp",button:0}]}]});
  }
  async type(text){const actions=[];for(const c of text)actions.push({type:"keyDown",value:c},{type:"keyUp",value:c});await this.b.send("input.performActions",{context:this.context,actions:[{type:"key",id:"k",actions}]});}
  text(sel){return this.js(sel=>{const e=document.querySelector(sel);return e&&e.getClientRects().length?e.innerText:null;},sel);}
  value(sel){return this.js(sel=>document.querySelector(sel).value,sel);}
  shows(sel,what,ms){return until(`${sel}에 ${what}`,async()=>{const t=await this.text(sel);return t!==null&&(what instanceof RegExp?what.test(t):t.includes(what))&&(t||" ");},ms);}
  // This tab only, or with all that share its storage.
  async shut(){await this.b.send("browsingContext.close",{context:this.context});}
  async close(){await this.b.send("browser.removeUserContext",{userContext:this.user});}
}
