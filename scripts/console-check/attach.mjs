// The `자(PC)` criterion 나.9 of docs/mobile-spec.md 11.9, on this PC's Firefox, with a backend of
// its own, its real port for phones, and a stand-in for Tailscale (fakebin):
//   cargo build --no-default-features && node scripts/console-check/attach.mjs target/debug/ai-graph [part,…]
import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import fs from "node:fs";
import path from "node:path";
process.env.SHOTS||="wovi-phone2-shots";
const {Backend,Browser,until,wait}=await import("./world.mjs");
const {Front,RealPort}=await import("./phoneport.mjs");
const [bin,names]=process.argv.slice(2),only=names?names.split(","):null;
const HOST="pc.tail1.ts.net",MB=1024*1024;
const all=[];
// A backend with the phone link on; everything of it is in a folder of its own.
async function world(){
  const b=new Backend(bin),home=path.join(b.dir,"home"),w={b,dir:path.join(b.dir,"store-attachments")};all.push(w);
  fs.writeFileSync(path.join(b.dir,"store","phone.json"),JSON.stringify({port:b.port+1}));
  fs.writeFileSync(path.join(home,"serve-port"),String(b.port+1));
  await b.start();
  const ws=b.dir+"/work";
  w.graph=(await b.call("POST","/api/store/create_graph",{workspace:ws,name:"첨부 시험",project:{graph:{workspace:ws,nodes:[{id:1,name:"dev",runtime:"ClaudeCli",x:0,y:0,description:"",system_prompt:""}]}}})).graph;
  await b.call("GET",`/api/g/${w.graph}/state`);
  await b.call("PUT","/api/phone",{enabled:true});
  w.ready=()=>until("휴대폰 포트",async()=>{const s=await b.call("GET","/api/phone?card=1&again=1");return s.link==="ready"||s.link&&s.link.state==="ready"||null;},20000);
  await w.ready();
  w.port=new RealPort({page:`http://127.0.0.1:${b.port+1}`,host:HOST,backend:b});
  w.front=new Front(w.port);await w.front.start();
  w.files=()=>{const out=[];for(const d of fs.existsSync(w.dir)?fs.readdirSync(w.dir):[])for(const f of fs.readdirSync(path.join(w.dir,d)))out.push(path.join(w.dir,d,f));return out;};
  w.sent=()=>w.files().filter(f=>!f.includes("/uploads/"));
  w.requests=async()=>(await b.call("GET",`/api/g/${w.graph}/requests?limit=50`)).requests;
  return w;
}
const fx=new Browser();fx.kind="window";
// What still comes in isn't yet where it will be pressed.
const come=p=>p.js(()=>Promise.all(document.getAnimations().filter(a=>a.effect.getComputedTiming().endTime<Infinity).map(a=>a.finished.catch(()=>{}))).then(()=>1));
const plainPage=fx.page.bind(fx);
fx.page=async(...a)=>{const p=await plainPage(...a),{press}=p;p.press=async(...b)=>{await come(p);return press.apply(p,b);};return p;};
const violations=[];
const HEAD="#topbar h1";
// What the round button is for, to one who can't see it.
const says=p=>p.js(()=>document.querySelector("#send").getAttribute("aria-label"));
async function chat(w,width=390,height=844,user){
  const p=await fx.page(width,height,`()=>{window.broken=[];document.addEventListener("securitypolicyviolation",e=>window.broken.push(e.violatedDirective+" "+e.blockedURI));}`,user);
  if(!user){
    // There is one code at a time.
    const before=w.pairing;let done;w.pairing=new Promise(r=>done=r);await before;
    const {code}=await w.b.call("POST","/api/phone/code",{});
    await p.open(`${w.front.url}#pair=${code}`);await p.tap("#pairGo");await p.shows("#topbar","첨부 시험").finally(done);
  }else await p.open(w.front.url);
  await p.js(h=>{location.hash=h;},`#/g/${w.graph}/a/1`);await p.shows(HEAD,"dev");await p.shows("#log",/./);
  const shut=p.close.bind(p);
  p.close=async()=>{violations.push(...await p.js(()=>window.broken));await shut();};
  return p;
}
// Bytes that show it if a piece is missing or doubled.
const make=`(name,size,seed)=>{const a=new Uint32Array(Math.ceil(size/4));let x=seed;for(let i=0;i<a.length;i++){x=(Math.imul(x,1664525)+1013904223)|0;a[i]=x;}return new File([new Uint8Array(a.buffer,0,size)],name);}`;
const same=(size,seed)=>{const a=new Uint32Array(Math.ceil(size/4));let x=seed;for(let i=0;i<a.length;i++){x=(Math.imul(x,1664525)+1013904223)|0;a[i]=x;}return createHash("sha256").update(Buffer.from(a.buffer,0,size)).digest("hex");};
const sum=f=>createHash("sha256").update(fs.readFileSync(f)).digest("hex");
// As the picker does it.
const give=(p,input,files)=>p.js(`(async()=>{const make=${make};const d=new DataTransfer();for(const f of [${files}])d.items.add(await f);pick=((was)=>i=>{picking={key:draftKey(),mine:draft,life};})(pick);pick();const e=document.getElementById(${JSON.stringify(input)});e.files=d.files;e.dispatchEvent(new Event("change"));})()`);
const plain=(p,...files)=>give(p,"fromFiles",files.map(([n,s,seed=1])=>`make(${JSON.stringify(n)},${s},${seed})`).join());
const photo=(w,h,type,name)=>`(async()=>{const c=document.createElement("canvas");c.width=${w};c.height=${h};const g=c.getContext("2d");for(let i=0;i<60;i++){g.fillStyle="hsl("+i*37%360+" 60% 50%)";g.fillRect(i*97%${w},i*61%${h},${w}/4,${h}/5);}return new File([await new Promise(r=>c.toBlob(r,${JSON.stringify(type)},.9))],${JSON.stringify(name)},{type:${JSON.stringify(type)}});})()`;
const write=async(p,text)=>{await p.tap("#msg");await p.type(text);assert.equal(await p.value("#msg"),text);};
const chips=p=>p.js(()=>[...document.querySelectorAll(".chip")].map(c=>[...c.children].filter(e=>e.getClientRects().length&&e.matches(".name,.state,.again")).map(e=>e.textContent).join("|")));
const looks=async p=>{await come(p);return p.js(()=>{
  const bad=[];if(document.scrollingElement.scrollWidth>innerWidth)bad.push("wider than the screen");
  for(const e of document.querySelectorAll("button,textarea,.chip,.file,.band.on .txt")){const r=e.getClientRects()[0];if(!r||!r.width||e.closest("dialog:not([open])"))continue;
    if(r.right>innerWidth+0.5||r.left<-0.5)bad.push("out: "+(e.id||e.className)+e.textContent);
    if(e.matches("button")&&(r.height<43.9||r.width<43.9))bad.push(`small: ${e.id||e.className} ${e.textContent} ${r.width}×${r.height}`);}
  return bad;});};
const size=f=>{const b=fs.readFileSync(f);if(b[0]===0x89)return [b.readUInt32BE(16),b.readUInt32BE(20)];for(let i=2;i<b.length;){if(b[i]!==0xff)return null;const m=b[i+1];if(m>=0xc0&&m<=0xc3)return [b.readUInt16BE(i+7),b.readUInt16BE(i+5)];i+=2+b.readUInt16BE(i+2);}};
const ok=what=>console.log(`나.9 ✓ ${what}`);

const parts={
async restart(){
  const w=await world(),p=await chat(w),n=4*MB+77;
  w.front.meddle=q=>q.method==="PUT"?150:null;
  await plain(p,["보고서.bin",n,7],["작은.txt",10]);
  await until("올리는 중",async()=>/올리는 중 [1-9]/.test((await chips(p))[0]));
  // The network goes for a while: on from where it was.
  await w.front.stop();await until("끊김",async()=>/연결되면 이어서 올려요/.test((await chips(p))[0]),30000);await p.shot("390-첨부-끊김");
  const at=w.front.log.length;await w.front.start();await until("이어서",async()=>/올리는 중/.test((await chips(p))[0]),30000);
  await until("조각",()=>w.front.log.slice(at).some(e=>e.method==="PUT"));
  assert.ok(!w.front.log.slice(at).some(e=>e.path==="/api/uploads"),"새로 만들지 않고 잇는다");
  assert.ok(+/at=(\d+)/.exec(w.front.log.slice(at).find(e=>e.method==="PUT").path)[1]>0);
  // The backend is started again: from the beginning, as it knows nothing of it.
  await w.b.stop();await until("끊김",async()=>/연결되면 이어서 올려요/.test((await chips(p))[0]),30000);
  await w.b.start();await w.ready();
  w.front.meddle=()=>null;
  await until("끝까지",async()=>(await chips(p)).join()==="보고서.bin|4.0 MB,작은.txt|10 B",60000);
  await p.tap("#send");await until("보냄",async()=>!(await chips(p)).length);
  const [big]=w.sent().filter(f=>f.endsWith("보고서.bin"));
  assert.equal(sum(big),same(n,7));assert.equal(w.files().length,2);
  await p.close();ok("올리는 중에 망이 끊기면 이어서, 백엔드가 다시 켜지면 처음부터 끝까지 가고 내용이 같음");
},
async early(){
  const w=await world();
  await Promise.all([false,true].map(async leaves=>{
    const p=await chat(w,leaves?320:390),text=leaves?"떠난 글":"머문 글";
    let slow=true;const was=w.front.meddle;w.front.meddle=q=>q.method==="PUT"?(slow?250:0):was(q);
    await write(p,text);await plain(p,[text+".bin",2*MB,leaves?3:4]);
    await p.tap("#send");await until("기다림",async()=>/^올리는 중 \d+%$/.test(await says(p))&&/^\d+%$/.test(await p.text("#send")));
    assert.deepEqual(await looks(p),[]);await p.shot(`${leaves?320:390}-올리는-중에-보내기`);
    if(leaves){await p.js(()=>{go({screen:"home",graph:S.route.graph,agent:null});});await p.shows("#topbar","첨부 시험");await p.tap("#talkGo","dev에게 말하기");await p.shows(HEAD,"dev");}
    slow=false;await until("다 올림",async()=>{const c=await chips(p);return leaves?/2\.0 MB/.test(c[0]):!c.length;},30000);
    if(leaves){await wait(1500);assert.equal(await says(p),"보내기");assert.equal(await p.value("#msg"),text);assert.ok(!(await w.requests()).some(r=>r.content.startsWith(text)));}
    else {assert.equal(await p.value("#msg"),"");await until("요청",async()=>(await w.requests()).filter(r=>r.content.startsWith(text)).length===1);}
    await p.close();
  }));
  ok("다 올리기 전에 누르면 저절로 가고, 그 사이 다른 화면으로 가면 가지 않음");
},
async lost(){
  const w=await world();
  for(const arrived of [true,false]){
    const p=await chat(w),n=(await w.requests()).length;
    await write(p,"첫 글");await plain(p,["a.txt",10]);await until("다 올림",async()=>/10 B/.test((await chips(p))[0]));
    w.front.meddle=q=>q.url.endsWith("/message")?arrived?"lose":"cut":null;
    await p.tap("#send");await p.shows("#sendFail","보내지 못했어요");w.front.meddle=()=>null;
    await until("이어짐",async()=>await p.text("#connBand")===null,20000);
    await write2(p," 고침");await p.tap("#send");
    if(arrived){await p.shows("#sendFail","이미 갔을 수 있어요. 대화를 확인해 주세요");assert.doesNotMatch(await p.text("#sendFail"),/그래도/);assert.match((await chips(p))[0],/PC에 없어요/);assert.deepEqual(await looks(p),[]);await p.shot("390-이미-갔을-수-있음");}
    else await until("보냄",async()=>await p.value("#msg")==="");
    assert.equal((await w.requests()).length,n+1);await p.close();
  }
  ok("답만 잃은 전송 뒤에는 이미 갔을 수 있다고 하고, 닿지 않은 전송이었으면 그냥 감");
},
async again(){
  const w=await world(),p=await chat(w);
  await write(p,"쓰던 글");await plain(p,["다 올린 것.pdf",300000,5]);await until("다 올림",async()=>/293 KB/.test((await chips(p))[0]));
  w.front.meddle=q=>q.method==="PUT"?60000:null;await plain(p,["올리다 만 것.bin",MB]);await until("둘",async()=>(await chips(p)).length===2);
  // A tab beside it keeps the browser's storage while this one is closed.
  const next=await fx.page(390,844,null,p.user);await p.shut();w.front.meddle=()=>null;await next.shut();
  const q=await chat(w,390,844,p.user);
  assert.equal(await q.value("#msg"),"쓰던 글");assert.deepEqual(await chips(q),["다 올린 것.pdf|293 KB"]);
  await q.shows("#sendFail","올리다 만 첨부 1개가 빠졌어요. 다시 붙여 주세요");await q.shot("390-다시-연-뒤");
  await q.tap("#send");await until("보냄",async()=>!(await chips(q)).length);
  assert.equal(sum(w.sent()[0]),same(300000,5));
  // Thrown away while the camera is open.
  await write(q,"사진과");await q.js(()=>{HTMLInputElement.prototype.click=()=>{};});
  await q.tap("#attach");await q.shows("#sheet","사진 찍기");assert.deepEqual(await looks(q),[]);await q.shot("390-첨부-고르기");await q.tap("#sheet button","사진 찍기");
  await q.reload();await q.shows("#sendFail","사진을 받지 못했어요. 다시 찍어 주세요");assert.equal(await q.value("#msg"),"사진과");
  await q.close();ok("닫았다 열어도 글과 다 올린 첨부가 남고, 올리다 만 것과 못 받은 사진은 말함");
},
async photos(){
  const w=await world(),p=await chat(w,320,640);
  await give(p,"fromPhotos",[photo(4000,3000,"image/jpeg","풍경.jpg"),photo(4000,500,"image/png","화면.png"),photo(600,400,"image/jpeg","작은 사진.jpg")].join());
  await until("다 올림",async()=>{const c=await chips(p);return c.length===3&&c.every(x=>/[KM]B$/.test(x));},40000);
  assert.equal(await p.js(()=>document.querySelectorAll(".chip canvas").length),3);assert.deepEqual(await looks(p),[]);await p.shot("320-사진-칩");
  await p.size(390,844);await wait(200);assert.deepEqual(await looks(p),[]);await p.shot("390-사진-칩");
  await p.tap("#send");await until("보냄",async()=>!(await chips(p)).length);
  const of=end=>size(w.sent().find(f=>f.endsWith(end)));
  assert.deepEqual([of("풍경.jpg"),of("화면.png"),of("작은 사진.jpg")],[[2560,1920],[4000,500],[600,400]]);
  await until("작은 그림 셋",()=>p.js(()=>[...document.querySelectorAll("#log .p-photos img")].filter(i=>i.naturalWidth).length===3));assert.doesNotMatch(await p.text("#log"),/file:|store-attachments/);
  assert.deepEqual(await looks(p),[]);await p.shot("390-보낸-첨부");await p.size(320,640);await wait(200);await p.shot("320-보낸-첨부");
  // Ten of them: two rows, and the rest behind.
  await plain(p,...Array.from({length:11},(_,i)=>[`이름이 꽤 긴 파일 ${i}.pdf`,2000+i]));await p.shows("#sendFail","한 번에 10개까지");
  await until("열 개",async()=>(await chips(p)).filter(x=>/2 KB/.test(x)).length===10);assert.deepEqual(await looks(p),[]);
  assert.ok(await p.js(()=>{const c=document.querySelector("#chips");return c.scrollHeight>c.clientHeight&&c.clientHeight<=140&&new Set([...c.children].map(e=>e.offsetLeft)).size===2;}));await p.shot("320-열-개");
  await p.js(()=>{go({screen:"requests",graph:S.route.graph,agent:null});});await p.shows("#timeline","▣ 풍경.jpg");await p.size(390,844);await wait(200);assert.deepEqual(await looks(p),[]);await p.shot("390-타임라인의-첨부");
  await p.close();ok("4,000px JPEG는 2,560px가 되고 PNG와 작은 사진은 그대로, 보낸 뒤에는 작은 그림이 보임");
},
async steer(){
  const w=await world(),p=await chat(w,320,640),path=`/api/g/${w.graph}/node/1/message`;
  await w.b.call("POST",path,{content:"천천히 60",new_request:true});await w.b.call("POST",path,{content:"기다리는 말이에요. 조금 길게 적어서 두 줄이 되는지 봐요",new_request:true});
  await p.shows("#queue","내 메시지 1개가 기다려요",9000);assert.equal(await p.text("#steerBand"),null);
  await write(p,"표부터 고쳐 (천천히 60)");await plain(p,["참고.pdf",2000]);await p.shows("#steerBand","일하는 중이라 끝난 뒤에 읽어요");
  await p.tap("#queue button.group");await p.shows("#queue","지금 전하기");
  await p.js(()=>{S.brief.node.steering=true;render();});assert.deepEqual(await looks(p),[]);await p.shot("320-지금-전하기");await p.size(390,844);await wait(200);
  await p.js(()=>{S.brief.node.steering=true;render();});assert.deepEqual(await looks(p),[]);await p.shot("390-지금-전하기");
  await p.js(()=>{S.brief.node.working_for="head-of-design";render();});await p.shows("#steerBand","head-of-design의 일을");assert.deepEqual(await looks(p),[]);
  await p.tap("#steerBand button");await p.shows("#toast","하던 단계를 멈추고 전했어요");assert.equal(await p.value("#msg"),"");
  const first=()=>w.requests().then(rs=>rs.at(-1));
  await until("덧붙음",async()=>(await first()).added.length===1);assert.match((await first()).added[0],/^표부터 고쳐 \(천천히 60\)\n\n\[\d{13}-0-참고\.pdf\]/);
  await p.shows("#queue","내 메시지 1개",9000);await until("다시 일함",async()=>(await p.js(()=>S.brief.node.steer))==="ready",15000);
  await p.tap("#queue button","지금 전하기");await until("둘째도 덧붙음",async()=>(await first()).added.length===2);await until("기다리는 것이 없음",async()=>await p.text("#queue")===null,9000);
  await p.close();ok("일하는 중에 지금 전하기가 그 요청에 덧붙고(첨부도), 기다리는 메시지도 전함");
},
};
let failed=0;const t0=Date.now();
const write2=async(p,text)=>{await p.tap("#msg");await p.type(text);};
try{
  await fx.start();
  // Two at a time: each has a backend of its own.
  const left=Object.entries(parts).filter(([n])=>!only||only.includes(n));
  const next=async()=>{for(;;){const one=left.shift();if(!one)return;const at=Date.now();
    try{await one[1]();}catch(e){failed++;console.log(`✗ ${one[0]}: ${e.stack}`);}console.log(`  ${one[0]}: ${((Date.now()-at)/1000).toFixed(0)}초`);}};
  await Promise.all([next(),next(),next()]);
  const broken=[...violations,...fx.errors.filter(e=>/Content.Security.Policy/i.test(e))];
  if(broken.length){failed++;console.log("CSP 위반:",broken);}else ok("CSP 위반 없음");
  const errors=[...new Set(fx.errors)];if(errors.length){failed++;console.log("페이지 오류:",errors.slice(0,8));}
}catch(e){failed++;console.log("준비 실패",e.stack);}
finally{
  await Promise.all([fx.stop().catch(()=>{}),...all.map(async w=>{await w.front?.stop();await w.b.stop();if(!failed)fs.rmSync(w.b.dir,{recursive:true,force:true});else console.log("백엔드의 폴더:",w.b.dir);})]);
}
console.log(`${((Date.now()-t0)/1000).toFixed(0)}초, 실패 ${failed}`);
process.exit(failed?1:0);
