// The `자(PC)` criteria 7, 8 and 13 of docs/mobile-spec.md 8, stage 2a, on this PC's Firefox:
//   cargo build --no-default-features && node scripts/console-check/phone.mjs target/debug/ai-graph [7,8,13]
// The backend is one of its own (as in check.mjs) and the phones' port in front of it a stand-in
// (phoneport.mjs). With a backend that is running, and its own phones' port:
//   node scripts/console-check/phone.mjs --page http://127.0.0.1:PORT --host NAME --app http://127.0.0.1:PORT --token TOKEN [7,8,13]
// NAME: what the backend takes as `Host`. That backend has to be one for tests: a graph is made in it.
import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import fs from "node:fs";
import {parseArgs} from "node:util";
import {Backend,Browser,until,wait} from "./world.mjs";
import {FakePort,Front,OTHERS,RealPort} from "./phoneport.mjs";
const {values:arg,positionals}=parseArgs({allowPositionals:true,options:{page:{type:"string"},host:{type:"string"},app:{type:"string"},token:{type:"string"}}});
const real=!!arg.page,bin=real?null:positionals.shift(),only=positionals[0]?positionals[0].split(","):null;
const TOKEN=real?arg.token:null;
const b=real?{dir:process.cwd(),async call(method,p,body){
  const r=await fetch(new URL(p,arg.app),{method,headers:{Authorization:"Bearer "+TOKEN,"Content-Type":"application/json"},body:body===undefined?undefined:JSON.stringify(body)});
  const t=await r.text();if(!r.ok)throw new Error(`${method} ${p} ${r.status} ${t}`);return JSON.parse(t);}}:new Backend(bin);
const port=real?new RealPort({...arg,backend:b}):new FakePort(b),fx=new Browser();
fx.kind="window";
const fronts=[];
// What still comes in isn't yet where it will be pressed.
const come=p=>p.js(()=>Promise.all(document.getAnimations().filter(a=>a.effect.getComputedTiming().endTime<Infinity).map(a=>a.finished.catch(()=>{}))).then(()=>1));
const plainPage=fx.page.bind(fx);
fx.page=async(...a)=>{const p=await plainPage(...a),{press}=p;p.press=async(...b)=>{await come(p);return press.apply(p,b);};return p;};
const front=async()=>{const f=new Front(port);await f.start();fronts.push(f);return f;};
const ok=(n,what)=>console.log(`기준 2a.${n} ✓ ${what}`);
const LOST="이 기기의 연결이 끊겼어요. PC의 Wovi에서 새 코드를 만들어 다시 연결해 주세요";
const kept=p=>p.js(()=>({device:JSON.parse(localStorage.getItem("wovi.device")),local:Object.keys(localStorage),session:JSON.stringify({...sessionStorage})}));
// The backend has one code at a time: whoever has it keeps it until it is used.
let turn=Promise.resolve();
const withCode=use=>{const mine=turn.then(async()=>use(await port.code()));turn=mine.catch(()=>{});return mine;};
const NAME="휴대폰 시험 그래프";
let graph;
const HEAD="#topbar h1";
// A page that says what it thought when something didn't show.
async function page(f,...how){
  const p=await fx.page(...how),{shows}=p;
  p.shows=(...a)=>shows.apply(p,a).catch(async e=>{throw new Error(`${e.message} ${JSON.stringify(await p.js(()=>[document.body.className,document.hidden,location.hash,$("connBand").textContent,{connect,conn,trust,looking,again,now:Date.now()}]))} ${JSON.stringify(f.log.slice(-6))}`);});
  return p;
}
async function connect(f,{width=390,height=844,hash="",preload,user}={}){
  const p=await page(f,width,height,preload,user);
  await withCode(async code=>{await p.open(`${f.url}#pair=${code}`);await p.tap("#pairGo");await until("연결됨",async()=>(await kept(p)).device);});
  await p.shows(width<761?"#topbar":"#agents",width<761?NAME:"dev");
  if(hash){await p.js(h=>{location.hash=h;},hash);await p.shows(HEAD,"dev");await p.shows("#log",/./);}
  return p;
}
const write=async(p,text)=>{await p.tap("#msg");await p.type(text);assert.equal(await p.value("#msg"),text);};
const hide=(p,on)=>p.js(on=>{Object.defineProperty(document,"hidden",{configurable:true,get:()=>on});document.dispatchEvent(new Event("visibilitychange"));},on);
// Nothing sticks out, and everything pressed is thumb-sized.
const looks=async(p,phone=true)=>{await come(p);return p.js(phone=>{
  const bad=[];if(document.scrollingElement.scrollWidth>innerWidth)bad.push("wider than the screen");
  for(const e of document.querySelectorAll("button,input,select,textarea,p,h2")){const r=e.getClientRects()[0];if(!r||!r.width||e.closest("dialog:not([open])"))continue;
    if(r.right>innerWidth+0.5||r.left<-0.5)bad.push("out: "+e.id);
    if(phone&&e.matches("button,input:not([type=radio])")&&(r.height<43.9||r.width<43.9))bad.push(`small: ${e.id} ${r.width}×${r.height}`);
    if(phone&&e.matches("input:not([type=radio]),textarea")&&parseFloat(getComputedStyle(e).fontSize)<16)bad.push("small text: "+e.id);}
  return bad;},phone);};

const parts={
async 7(){
  const f=await front(),pages=[["휴대폰 포트",f.url],["앱의 포트",real?new URL("/",arg.app).href:`http://127.0.0.1:${b.port}/`]];
  for(const [name,url] of pages){
    const r=await fetch(url),policy=r.headers.get("content-security-policy"),html=await r.text();
    const scripts=policy.split(";").map(x=>x.trim()).find(x=>x.startsWith("script-src")),body=html.split("<script>")[1].split("</script>")[0];
    assert.equal(scripts,`script-src 'sha256-${createHash("sha256").update(body).digest("base64")}'`,name);
  }
  const p=await connect(f);
  // The page's own script ran under the policy; one put in afterwards doesn't.
  await p.js(()=>{const s=document.createElement("script");s.textContent="window.slipped=1";document.body.append(s);});
  assert.equal(await p.js(()=>window.slipped===undefined),true);
  await p.tap(".p-where");await p.tap("#sheet .p-line",NAME);await p.shows("#talkGo","dev에게 말하기");await p.tap("#moreGo");await p.shows("#sheet",/Wovi \d/);await p.shows("#sheet","이 기기 연결 끊기");
  assert.deepEqual(await looks(p),[]);await p.shot("390-휴대폰-더-보기");
  // The graph comes through this port too, and is drawn under the policy.
  await p.tap("#sheet .p-grab");await p.tap("[data-to=map]");await p.shows("#page .p-map","dev");
  assert.ok(await p.js(()=>document.querySelector(".p-spot").getBoundingClientRect().width>=44));assert.deepEqual(await looks(p),[]);await p.close();
  ok(7,"정책이 스크립트의 해시만 허락하고(두 포트), 페이지가 돌고, 끼워 넣은 스크립트는 돌지 않음");
},
async 8(){
  const f=await front(),p=await page(f,390,844);
  await withCode(async code=>{
  await p.open(`${f.url}#pair=${code}`);
  assert.ok(!(await p.js(()=>location.href)).includes(code));
  await p.shows("#connect","이 휴대폰을 PC의 Wovi에 연결할까요?");assert.match(await p.value("#deviceName"),/Firefox$/);
  for(const [w,h] of [[320,640],[844,390],[1200,800],[390,844]]){await p.size(w,h);await until("크기",()=>p.js(phone=>document.body.classList.contains(phone?"phone":"wide"),w<=844));assert.deepEqual(await looks(p,w<=844),[],`연결 화면 ${w}`);await p.shot(`${w}-연결-화면`);}
  await hide(p,true);await hide(p,false);await wait(1200);
  assert.deepEqual(f.api(),[],"누르기 전에는 요청이 없음");
  await p.tap("#pairGo");await p.shows("#topbar",NAME);
  });
  const one=await kept(p);assert.match(one.device.token,/^[0-9a-f]{64}$/);assert.ok(!one.session.includes(one.device.token));
  assert.deepEqual(f.api().slice(0,3).map(e=>[e.path,e.auth]),[["/api/pair",false],["/api/phone/hello",false],["/api/graphs",true]]);
  // Another code, in the tab that is open.
  await p.js(h=>{location.hash=h;},"#pair=00000000");await p.shows("#connect","앞서 연결한 기록이 있어요");assert.deepEqual(await looks(p),[]);
  assert.ok(!(await p.js(()=>location.hash)).includes("pair"));const n=f.api().length;await wait(700);
  await p.tap("#pairKeep");await p.shows("#topbar",NAME);assert.equal((await kept(p)).device.token,one.device.token);assert.ok(f.api().length>n);
  // By hand: a code that is none, a wrong one, the right one.
  const q=await page(f,390,844);await q.open(f.url);await q.shows("#connect","연결 코드");assert.deepEqual(await looks(q),[]);await q.shot("390-연결-코드-칸");
  await q.tap("#pairCode");await q.type("0000");await q.tap("#pairGo");await q.shows("#pairFail","여덟 글자");
  await q.tap("#pairCode");await q.type("0000");await q.tap("#pairGo");await q.shows("#pairFail","코드가 맞지 않거나 시간이 지났어요");assert.deepEqual(await looks(q),[]);await q.shot("390-코드-틀림");
  await withCode(async code=>{const typed=code.toLowerCase().replace("-","");await q.js(()=>{document.querySelector("#pairCode").value="";});await q.tap("#pairCode");await q.type(typed.slice(0,4)+" - "+typed.slice(4)+"\uE007");await q.shows("#topbar",NAME);});await q.close();
  // A question of a graph that isn't open.
  if(!real){
    await p.shows("#page .p-asks","아직 열지 않은 그래프예요");await p.shot("390-열지-않은-그래프의-질문");assert.deepEqual(await looks(p),[]);
    const sends=()=>p.js(()=>[...document.querySelectorAll("#page button,#bottom button")].some(b=>b.textContent==="보내기"&&b.getClientRects().length));
    assert.equal(await sends(),false);await p.tap("#page .p-from");await p.shows("#bottom","아직 열지 않은 그래프예요");assert.deepEqual(await looks(p),[]);assert.equal(await sends(),false);
    await p.tap("#askText");await p.type("쓰던 답");assert.equal(port.unopened.size,1);
    await p.tap("#bottom .p-big","열기");await until("열림",()=>!port.unopened.size);
    await until("보내기가 보임",()=>p.js(()=>[...document.querySelectorAll("#bottom .p-big")].some(b=>b.textContent==="보내기"&&!b.disabled)));
    assert.equal(await p.value("#askText"),"쓰던 답");await p.tap("#bottom .p-big","보내기");await p.shows("#toast","답을 보냈어요");await p.shows("#topbar",NAME);
    await until("답이 됨",async()=>!(await b.call("GET","/api/inbox")).questions.length);
  }else console.log("  열지 않은 그래프의 질문 카드는 흉내 포트로만 봐요: 보지 않음");
  // Two tabs of one browser. One disconnects: the other hears of it, and forgets too.
  const t=await page(f,390,844,null,p.user);await t.open(f.url);await t.shows("#topbar",NAME);
  await t.js(h=>{location.hash=h;},`#/g/${graph}/a/1`);await t.shows(HEAD,"dev");await write(t,"남으면 안 되는 글");
  await p.js(()=>{location.hash="#/";});await p.shows("#topbar",NAME);await p.tap("#moreGo");await p.tap("#sheet .p-line","이 기기 연결 끊기");await p.shows("#sheet","이 기기의 연결을 끊을까요?");assert.deepEqual(await looks(p),[]);await p.shot("390-연결-끊기-확인");await p.tap("#sheet .p-big","연결 끊기");
  await p.shows("#connect","이 기기의 연결을 끊었어요");await t.shows("#connect",LOST);
  assert.equal(await port.known(one.device.id),false);
  const left=async(p,...texts)=>{const k=await kept(p);assert.deepEqual([k.local,k.session],[[],"{}"]);const all=await p.js(()=>document.body.textContent.split("const $=")[0]+[...document.querySelectorAll("input,textarea")].map(e=>e.value).join());for(const x of texts)assert.ok(!all.includes(x),x);};
  await left(p,NAME);await left(t,NAME,"남으면 안 되는 글");await t.shut();
  // Disconnected on the PC: the next look is a 401.
  await p.js(()=>{document.querySelector("#pairCode").value="";});await p.tap("#pairCode");await withCode(async code=>{await p.type(code);await p.tap("#pairGo");await p.shows("#topbar",NAME);});
  await p.js(h=>{location.hash=h;},`#/g/${graph}/a/1`);await p.shows(HEAD,"dev");await write(p,"쓰던 글");
  await port.drop((await kept(p)).device.id);await p.shows("#connect",LOST,9000);assert.equal(await p.js(()=>document.querySelector("#helloAgain").hidden),true);
  await left(p,NAME,"쓰던 글");await p.shot("390-끊긴-뒤");await p.close();
  // The wide page.
  const w=await connect(f,{width:1200,height:800});await w.shows("#agents","dev");await w.tap("#agents button","dev");await w.shows("#nodeBar","중지");
  assert.doesNotMatch(await w.text("#app"),/터미널|세션 초기화|보관|\+ 추가/);await w.shot("넓은-화면-휴대폰-포트");
  await w.tap("#more");await w.shows("#sheet","이 기기 연결 끊기");await w.close();
  ok(8,`주소의 코드는 바로 지워지고 누르기 전 요청 0번, 토큰은 localStorage, 끊으면(여기서·다른 탭에서·PC에서) 모두 지워짐${real?"":", 열지 않은 그래프의 질문은 [열기] 뒤에 답함"}, 넓은 화면에는 뺀 것이 없음`);
},
async 13(){
  // Timers stop when told to: the page as a phone leaves it, looking no more, but in sight.
  const still="()=>{const set=setTimeout;window.setTimeout=(f,ms)=>set(()=>{if(!document.documentElement.dataset.still)f();},ms);}";
  const clean=(f,token,why)=>{assert.ok(f.strange.length,why+": 다른 서버에 닿음");for(const r of f.strange){assert.doesNotMatch(r.head,/authorization/i,why);assert.ok(!(r.path+r.head+r.body).includes(token),why);assert.equal(r.path,"/api/phone/hello",why);}};
  const hash=`#/g/${graph}/a/1`;
  const cases={
    async "요청이 실패한 뒤"(f,p,kind){await f.stop();await p.shows("#connBand","다시 연결하는 중…",20000);await f.other(kind);await until("두 번 물음",()=>f.strange.length>=2,20000);},
    async "가린 사이 바뀌고 다시 보임"(f,p,kind){await hide(p,true);await wait(300);await f.other(kind);const n=f.log.length;await wait(500);assert.equal(f.strange.length,0);await hide(p,false);await until("물음",()=>f.strange.length>=1,5000);assert.equal(f.log.length,n);},
    async "마지막 성공에서 15초 뒤 보내기"(f,p,kind){
      await p.js(()=>{document.documentElement.dataset.still="1";});await wait(400);const last=f.api().at(-1).at;await f.other(kind);
      await wait(last+15600-Date.now());assert.equal(f.strange.length,0);await p.tap("#send");await p.shows("#sendFail","보내지 못했어요");
      await p.js(()=>{delete document.documentElement.dataset.still;kick();});},
  };
  await Promise.all(Object.entries(cases).map(async([name,run],i)=>{
    const kind=Object.keys(OTHERS)[i],f=await front(),p=await connect(f,{hash,preload:still}),text=`지킬 글 ${i}`;
    await write(p,text);const {device}=await kept(p);
    await run(f,p,kind);clean(f,device.token,name);
    await p.shows("#connBand","이 주소에서 다른 프로그램이 답하고 있어요. PC의 Wovi에서 휴대폰 연결을 확인해 주세요",20000);
    assert.equal(await p.value("#msg"),text);assert.equal((await kept(p)).device.token,device.token);if(!i){assert.deepEqual(await looks(p),[]);await p.shot("390-다른-프로그램");}
    // The backend is back: pressed again, it goes on, and the text goes out.
    await f.back();clean(f,device.token,name);
    // By itself, or by the button where it is still there.
    await until("이어짐",()=>p.js(()=>{if(!$("connBand").getClientRects().length)return true;const b=$("connBand").querySelector("button");if(b&&!b.disabled)b.click();return false;}),20000);
    await p.tap("#send");await until("보냄",async()=>await p.value("#msg")==="");await p.shows("#log",text,9000);await p.close();
    console.log(`  ${name} (${kind}): 다른 서버가 받은 요청 ${f.strange.length}번, 모두 hello, 토큰 없음`);
  }).concat([(async()=>{
    // `hello` itself says 401: covered, but nothing is erased.
    const f=await front(),p=await connect(f,{hash});await write(p,"남을 글");const {device}=await kept(p);
    await hide(p,true);await port.drop(device.id);const n=f.log.length;await hide(p,false);
    await p.shows("#connect",LOST);assert.deepEqual(f.api(n).map(e=>[e.path,e.auth]),[["/api/phone/hello",false]]);
    assert.equal(await p.text("#log"),null);assert.equal(await p.value("#msg"),"남을 글");assert.equal((await kept(p)).device.token,device.token);
    assert.deepEqual(await looks(p),[]);await p.shot("390-끊겼는지-다시-확인");await p.tap("#helloAgain");await until("다시 물음",()=>f.api(n).length===2);await p.shows("#connect",LOST);
    await p.tap("#pairCode");await withCode(async code=>{await p.type(code);await p.tap("#pairGo");await p.shows(HEAD,"dev");});await p.shows("#log",/./);
    assert.equal(await p.value("#msg"),"남을 글");assert.notEqual((await kept(p)).device.token,device.token);await p.close();
    console.log("  hello가 401: 가리기만 하고 토큰과 쓰던 글이 남음, 새로 연결해도 글이 남음");
  })()]));
  ok(13,"같은 포트의 다른 서버가 받은 머리말과 본문에 토큰이 없음(세 경우), 그 뒤 다시 이어짐, hello의 401은 글을 지우지 않음");
},
};

let failed=0;const t0=Date.now();
try{
  await Promise.all([b.start?.(),port.start(),fx.start()]);
  const ws=real?(await b.call("GET","/api/graphs")).index.graphs[0]?.workspace||b.dir:b.dir+"/work";
  const make=(name,agent)=>b.call("POST","/api/store/create_graph",{workspace:ws,name,project:{graph:{workspace:ws,nodes:[{id:1,name:agent,runtime:"ClaudeCli",x:0,y:0,description:"",system_prompt:""}]}}}).then(j=>j.graph);
  graph=await make(NAME,"dev");
  if(!real){
    const other=await make("묻는 그래프","asker");await b.call("GET",`/api/g/${other}/state`);
    await b.call("POST",`/api/g/${other}/node/1/message`,{content:"물어봐 주세요",new_request:true});
    await until("질문",async()=>(await b.call("GET","/api/graphs")).status[other].questions===1);
    // The backend opens a graph with a question as it starts, so the stand-in says it isn't open.
    await b.call("POST","/api/store/set_active",{id:graph});port.unopened.add(other);
  }
  await b.call("GET",`/api/g/${graph}/state`);await b.call("POST",`/api/g/${graph}/node/1/message`,{content:"안녕하세요",new_request:true});
  console.log(`  준비 ${Date.now()-t0}`);
  // Side by side, each with an address and pages of its own.
  await Promise.all(Object.entries(parts).map(async([n,run])=>{
    if(only&&!only.includes(n))return;
    const at=Date.now();
    try{await run();console.log(`  ${n}: ${((Date.now()-at)/1000).toFixed(0)}초`);}catch(e){failed++;console.log(`기준 2a.${n} ✗ ${e.stack}`);}
  }));
  const errors=[...new Set(fx.errors)].filter(e=>!/Content-Security-Policy|Content Security Policy/.test(e));
  if(errors.length){failed++;console.log("페이지 오류:",errors.slice(0,8));}
}catch(e){failed++;console.log("준비 실패",e.stack);}
finally{
  await Promise.all([b.stop?.(),fx.stop().catch(()=>{}),port.stop(),...fronts.map(f=>f.stop())]);
  if(!real){if(!failed)fs.rmSync(b.dir,{recursive:true,force:true});else console.log("백엔드의 폴더:",b.dir);}
}
console.log(`${((Date.now()-t0)/1000).toFixed(0)}초, 실패 ${failed}`);
process.exit(failed?1:0);
