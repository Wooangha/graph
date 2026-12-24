// The photos a phone sent (docs/phone-screens-spec.md 9.5 and 9.7.5) in this PC's Firefox:
//   node scripts/console-check/photos.mjs [shown,steer,…]
// The page is put together from the source and speaks to a `Shop`, so nothing is built and no
// backend runs. The photos are drawn here. One Firefox, two pages at a time, in under a minute.
// Pictures go to ~/.cache/wovi-mobile-shots.
import assert from "node:assert/strict";
import {Browser,until,wait} from "./world.mjs";
import {Stage} from "./stage.mjs";
const only=process.argv[2]?process.argv[2].split(","):null;
const same=(a,b,...why)=>assert.deepEqual(JSON.parse(JSON.stringify(a??null)),b,...why);
const CHAT="#/g/g1/a/1",asked=[];
// A phone on a stage of its own, in the chat with head. `user`: another tab of that one.
async function on(fx,{stage,user,before,hash=CHAT}={}){
  const s=stage||await new Stage("quiet").start(),p=await s.phone(fx,390,844,user);
  if(!stage)s.port.server.on("request",(q,r)=>{r.on("finish",()=>{if(q.url!=="/favicon.ico")asked.push([q.method,q.url.split("?")[0],r.statusCode]);});});
  if(before)await fx.send("script.addPreloadScript",{functionDeclaration:before,contexts:[p.context]});
  p.s=s;p.end=async()=>{await p.close();if(!stage)await s.stop();};
  await p.open(s.url+hash);await p.shows("#log",/배송이 어디쯤인지/);await still(p);return p;
}
const still=p=>until("멈춤",()=>p.js(()=>!document.getAnimations().some(a=>a.playState==="running"&&a.effect.getTiming().iterations!==Infinity)));
// Photos chosen as with a finger: a red one of `width` by `height`, of which `clear` is seen through.
async function pick(p,...photos){
  await p.js(async photos=>{
    const all=new DataTransfer();
    for(const {name,width=1200,height=900,color="#c33",type="image/jpeg",clear=0} of photos){
      const c=document.createElement("canvas");c.width=width;c.height=height;const g=c.getContext("2d");g.fillStyle=color;g.fillRect(0,height*clear,width,height);
      all.items.add(new File([await new Promise(r=>c.toBlob(r,type,.9))],name,{type}));
    }
    // All but the window of the system's that asks which.
    const input=$("fromPhotos");input.click=()=>{};openInput("fromPhotos");input.files=all.files;input.dispatchEvent(new Event("change"));
  },photos);
  await until("다 올라감",()=>p.js(n=>filesOf(draft).length===n&&!unfinished(draft)&&!hasFailed(draft),photos.length));
}
const said=p=>p.s.shop.said.length;
async function send(p,...photos){
  const n=said(p);await pick(p,...photos);await p.tap("#send");
  await until("보냄",()=>said(p)>n);await until("칸이 빔",()=>p.js(()=>!filesOf(draft).length));
}
// What is seen over the messages: how many pictures over each that has some.
const seen=p=>p.js(()=>[...document.querySelectorAll("#log .p-photos")].filter(e=>e.getClientRects().length).map(e=>[...e.querySelectorAll("img")].filter(i=>i.complete&&i.naturalWidth).length));
const shows=(p,want)=>until("그림 "+JSON.stringify(want),async()=>JSON.stringify(await seen(p))===JSON.stringify(want)).catch(async e=>{throw new Error(`${e.message} ${JSON.stringify(await seen(p))}`);});
// The store itself, past the page: [request, at, name] of each, the oldest first.
const kept=p=>p.js(()=>new Promise((ok,no)=>{const q=indexedDB.open("wovi",1);q.onerror=()=>no(q.error);q.onupgradeneeded=()=>q.result.createObjectStore("thumbs",{keyPath:["device","graph","agent","request","at"]});q.onsuccess=()=>{const db=q.result,a=db.transaction("thumbs").objectStore("thumbs").getAll();a.onsuccess=()=>{db.close();ok(a.result.sort((a,b)=>a.ms-b.ms||a.request-b.request||a.at-b.at).map(x=>[x.request,x.at,x.name]));};};}));
const empty=(p,why)=>until("비었음 "+why,async()=>!(await kept(p)).length&&!(await seen(p)).length&&!await p.js(()=>!!document.querySelector("#log img")||thumbs.by.size>0));
// Put there past the page: `n` photos of a day ago, each with `size` letters.
const fill=(p,n,size=0)=>p.js((n,size)=>new Promise((ok,no)=>{const q=indexedDB.open("wovi",1);q.onerror=()=>no(q.error);q.onsuccess=()=>{const db=q.result,t=db.transaction("thumbs","readwrite"),s=t.objectStore("thumbs"),start="data:image/jpeg;base64,";
  for(let i=0;i<n;i++)s.put({device:device.id,graph:"g1",agent:1,request:100+i,at:0,name:"old.jpg",ms:Date.now()-864e5+i,data:start+"A".repeat(size?size-start.length:8)});t.oncomplete=()=>{db.close();ok();};t.onabort=()=>no(t.error);};}),n,size);
const bubble=p=>p.js(()=>[...document.querySelectorAll("#log .p-me")].at(-1).textContent);

const ONE={name:"a.jpg"};
async function leave(p){
  await p.js(()=>{document.activeElement.blur();location.hash="#/g/g1";});await p.shows("#page h1",/./);await still(p);await p.tap("#moreGo");await still(p);
  await p.tap("#sheet button","이 기기 연결 끊기");await still(p);await p.tap("#sheet .p-big","연결 끊기");await p.shows("#connect","연결 코드");
}

const parts={
  // Sent, it shows; opened again, it still does. Pressed, it fills the screen, and goes again.
  async shown(fx){
    const p=await on(fx);await p.js(()=>{$("msg").value="이렇게 바꿔 주세요";$("msg").oninput();});
    await send(p,{name:"영수증.png",width:900,height:1500,type:"image/png",clear:.5});await shows(p,[1]);
    const look=()=>p.js(()=>{const i=[...document.querySelectorAll("#log .p-photos img")].at(-1),b=i.closest("button"),r=b.getBoundingClientRect(),c=document.createElement("canvas");c.width=i.naturalWidth;c.height=i.naturalHeight;const g=c.getContext("2d");g.drawImage(i,0,0);const at=y=>[...g.getImageData(9,y,1,1).data].map(v=>Math.round(v/16));
      return {start:i.getAttribute("src").slice(0,23),size:[i.naturalWidth,i.naturalHeight],wide:Math.round(r.width),round:getComputedStyle(b).borderRadius,top:at(9),end:at(c.height-9)};});
    // White where it was seen through.
    same(await look(),{start:"data:image/jpeg;base64,",size:[288,480],wide:168,round:"18px",top:[16,16,16,16],end:[13,3,3,16]});
    assert.match(await bubble(p),/이렇게 바꿔 주세요/);assert.doesNotMatch(await bubble(p),/영수증/);
    await p.js(()=>toBottom());await p.shot("390-보낸-사진");
    // Several stand in pairs.
    await send(p,...["a","b","c"].map((n,i)=>({name:n+".jpg",color:["#36c","#3a6","#a63"][i]})));await shows(p,[1,3]);
    const at=()=>p.js(()=>[...[...document.querySelectorAll("#log .p-photos")].at(-1).children].map(e=>e.getBoundingClientRect()).map((r,_,all)=>[r.left-all[0].left>9,r.top-all[0].top>9,r.right<=innerWidth,Math.round(r.width)<=168]));
    same(await at(),[[false,false,true,true],[true,false,true,true],[false,true,true,true]]);
    await p.js(()=>toBottom());await p.shot("390-보낸-사진-여러-장");
    await p.reload();await shows(p,[1,3]);same((await kept(p)).map(x=>x[2]),["영수증.png","a.jpg","b.jpg","c.jpg"]);
    await still(p);const steps=await p.js(()=>[location.hash,history.length]);
    for(const [n,shut] of [()=>p.tap("#sheet .p-view"),()=>p.js(()=>{history.back();}),()=>p.type("\uE00C")].entries()){
      await p.tap("#log .p-photo");await until("크게",()=>p.js(()=>{const i=document.querySelector("#sheet[open] img"),r=$("sheet").getBoundingClientRect();return !!i&&i.naturalWidth>0&&r.top===0&&r.left===0&&r.width===innerWidth&&r.height===innerHeight;}));await still(p);
      if(!n)await p.shot("390-사진-크게");
      await shut();await until("닫힘",()=>p.js(()=>!$("sheet").open&&!$("sheet").classList.contains("p-full")));await until("제자리",()=>p.js(()=>!(history.state&&history.state.sheet)));same((await p.js(()=>[location.hash])),[steps[0]]);
    }
    // A sheet opened after it is a sheet as before.
    await p.tap("#moreGo");await until("창",()=>p.js(()=>$("sheet").open&&!$("sheet").classList.contains("p-full")));await p.end();
    return "보이고, 투명한 곳은 희고, 둘씩 서고, 새로고침해도 남고, 크게 보고 닫힘";
  },
  // Another photo put into the request a photo made: the first message keeps its own.
  async steer(fx){
    const p=await on(fx);await send(p,{name:"image.jpg",color:"#36c"});await shows(p,[1]);
    const src=()=>p.js(()=>document.querySelector("#log .p-photos img").getAttribute("src")),was=await src(),shop=p.s.shop,req=shop.said[0].e.req_id;
    shop.set(1,{status:"running",does:"파일 고치는 중"});shop.jobs=[shop.job(req,req,null,null,1,"사진",1,"running")];await p.js(()=>{kick();});
    // The same name, as a phone gives it.
    await pick(p,{name:"image.jpg",color:"#3a6"});await p.tap("#steerBand button","지금 전하기");await until("전함",()=>said(p)===2);
    same([shop.said[1].e.joined,shop.said[1].e.req_id],[true,req]);await until("줄이 옴",()=>p.js(()=>log.entries.filter(e=>e.joined).length===1));
    await wait(300);same([await src(),await seen(p),await kept(p)],[was,[1],[[req,0,"image.jpg"]]]);assert.match(await bubble(p),/▣ image\.jpg/);
    // Too late for it, it is a request of its own.
    shop.over=true;shop.jobs.push(shop.job(req+1,req+1,null,null,1,"사진 또",0,"queued"));await pick(p,{name:"image.jpg",color:"#a63"});await p.tap("#steerBand button","지금 전하기");await shows(p,[1,1]);
    same([await src(),(await kept(p)).map(x=>x[0])],[was,[req,req+1]]);await p.reload();await shows(p,[1,1]);same(await src(),was);await p.end();
    return "같은 이름의 사진을 지금 전해도 앞 그림이 그대로고, 새 요청이 된 것만 따로 남음";
  },
  // Whatever ends the connection ends the photos: disconnected here,
  async cut(fx){
    const p=await on(fx);await send(p,ONE);await shows(p,[1]);await leave(p);await empty(p,"연결 끊기");await p.end();return "연결을 끊으면 하나도 안 남음";
  },
  // on the PC,
  async refused(fx){
    const p=await on(fx);await send(p,ONE);await shows(p,[1]);p.s.port.devices.clear();await p.js(()=>{kick();});await p.shows("#connect","연결 코드");await empty(p,"401");await p.end();return "401에 하나도 안 남음";
  },
  // or in another tab.
  async tabs(fx){
    const p=await on(fx);await send(p,ONE);await shows(p,[1]);const q=await on(fx,{stage:p.s,user:p.user});await shows(q,[1]);
    await leave(q);await until("앞 탭도",()=>p.js(()=>!$("connect").hidden));await empty(p,"다른 탭");await q.shut();await p.end();return "다른 탭에서 끊으면 하나도 안 남음";
  },
  // Connected anew over the old one: another device from now on.
  async anew(fx){
    const p=await on(fx);await send(p,ONE);await shows(p,[1]);const old=await p.js(()=>device.id),code=await p.s.port.code();
    await p.js(h=>{location.hash=h;},"#pair="+code);await p.tap("#pairGo");await until("다른 기기",()=>p.js(old=>!!device&&device.id!==old&&$("connect").hidden,old));await empty(p,"다른 기기");
    await p.js(h=>{location.hash=h;},CHAT);await p.shows("#log","▣ a.jpg");await send(p,ONE);await shows(p,[1]);same((await kept(p)).length,1);await p.end();return "다른 기기로 연결하면 앞의 것이 안 남고, 새로 보낸 것은 보임";
  },
  // The oldest make room.
  async room(fx){
    const p=await on(fx);await send(p,{name:"first.jpg"});await shows(p,[1]);
    await fill(p,199);same((await kept(p)).length,200);await send(p,{name:"b.jpg"});await shows(p,[1,1]);
    let all=await kept(p);same([all.length,all[0][0],all.some(x=>x[0]===100),all.at(-1)[2]],[200,101,false,"b.jpg"]);
    // 10 MB: eleven of a megabyte, less the three small ones that are newer.
    await p.js(()=>new Promise(r=>{inThumbs(s=>{s.clear();}).then(r);}));await fill(p,10,1024*1024);await send(p,{name:"c.jpg"});await until("자리",async()=>(await kept(p)).some(x=>x[2]==="c.jpg"));
    all=await kept(p);same([all.length,all[0][0],all.at(-1)[2]],[10,101,"c.jpg"]);await p.end();
    return "201장째와 10MB를 넘은 만큼 오래된 것부터 없어짐";
  },
  // A browser that has no store, and one that refuses it: names, and nothing else is different.
  async without(fx){
    for(const [why,before] of [["없음",`()=>{Object.defineProperty(window,"indexedDB",{value:undefined});}`],["거절",`()=>{IDBFactory.prototype.open=()=>{throw new DOMException("no","SecurityError");};}`]]){
      const p=await on(fx,{before});await send(p,{name:"a.jpg"});await p.shows("#log","▣ a.jpg");await wait(200);
      same([await seen(p),await p.js(()=>[$("sendFail").textContent,$("toast").textContent,$("msg").value])],[[],["","",""]],why);
      await p.reload();await p.shows("#log","▣ a.jpg");same(await seen(p),[],why);await p.end();
    }
    return "이름이 보이고 보내기는 그대로고 아무 말도 없음";
  },
};
const names=Object.keys(parts).filter(n=>!only||only.includes(n)),left=names.slice(),failed=[],fx=new Browser();
// A tab over another would stop that one.
fx.kind="window";await fx.start();
try{
  await Promise.all([0,1].map(async()=>{for(let name;name=left.shift();){
    try{console.log(`${name} ✓ ${await parts[name](fx)}`);}
    catch(e){failed.push(name);console.log(`${name} ✗ ${e.stack.split("\n").slice(0,14).join("\n")}`);}
  }}));
}finally{await fx.stop();}
// Nothing the page's policy refuses, and no error.
const errors=fx.errors.filter(e=>!/NetworkError|network/i.test(e));if(errors.length){failed.push("오류");console.log("오류 ✗ "+errors.join("\n"));}
// What the page asked for: the same as without photos, but for the ways an attachment goes up by, and nothing
// that is refused. The icon is asked for by the browser itself.
const ways=[...new Set(asked.map(([m,path])=>`${m} ${path.replace(/\/g\/[^/]+/,"/g/…").replace(/\/(\d+|u\d+)(?=\/|$)/g,"/…")}`))].sort();
const KNOWN=["DELETE /api/phone/me","GET /","GET /api/g/…/brief","GET /api/g/…/map","GET /api/g/…/node/…/log","GET /api/graphs","GET /api/inbox","GET /api/ping","POST /api/g/…/node/…/message","POST /api/g/…/node/…/steer","POST /api/pair","POST /api/phone/hello","POST /api/uploads","PUT /api/uploads/…"];
try{same(ways.filter(w=>!KNOWN.includes(w)),[]);same(asked.filter(a=>a[2]>=400&&a[2]!==401),[]);console.log(`길 ✓ 부른 길 ${ways.length}가지가 모두 전부터 있던 것`);}catch(e){failed.push("길");console.log("길 ✗ "+e.message);}
console.log(failed.length?`실패 ${failed.join(", ")}`:`모두 ${names.length}개 통과`);process.exit(failed.length?1:0);
