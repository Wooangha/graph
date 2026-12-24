// The `자(PC)` criteria 4, 5 and 6 of docs/mobile-spec.md 11.9 가, on this PC's Firefox:
//   cargo build --no-default-features && node scripts/console-check/map.mjs target/debug/ai-graph [4,5,6]
// As check.mjs: a backend, a store and a profile of its own in ~/.cache/wovi-mobile-test, and
// `fakebin/claude`. The graph is the shape of one of 20 agents that is in use
// (`src/remote/console/twenty.json`). Pictures: ~/.cache/wovi-phone2-shots.
process.env.SHOTS||="wovi-phone2-shots";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
const {Backend,Proxy,Browser,TOKEN,until,wait}=await import("./world.mjs");
const TWENTY=JSON.parse(fs.readFileSync(path.join(import.meta.dirname,"../../src/remote/console/twenty.json"),"utf8"));
const b=new Backend(process.argv[2]),proxy=new Proxy(b),own=new Proxy(b),fx=new Browser(),only=process.argv[3]?process.argv[3].split(","):null;
const now=Date.now(),MIN=60000;
fx.kind="window";
const ok=(n,what)=>console.log(`기준 가.${n} ✓ ${what}`);
const project=({agents,groups,edges},lasts={})=>({
  graph:{workspace:b.dir+"/work",
    nodes:agents.map(([id,name,x,y,group])=>({id,name,x,y,group,runtime:"ClaudeCli",description:"",system_prompt:""})),
    groups:groups.map(([id,name,members])=>({id,kind:"Array",name,members})),edges:edges.map(([from,to])=>({from,to}))},
  logs:Object.fromEntries(Object.entries(lasts).map(([id,[text,ms]])=>[id,[{time:"10:00:00",ms:now-ms,kind:"Assistant",text,seq:0}]])),
  next_seq:Object.fromEntries(Object.keys(lasts).map(id=>[id,1])),
});
const LASTS={1:["확인했어요. 다음 단위를 맡길게요",9*MIN],3:["## 결론: **통과**\n시험을 모두 돌렸어요",14*MIN],7:["규약 11.2절을 고쳤어요. 띠의 글이 바뀌었으니 다시 봐 주세요",3*60*MIN],10:["통과입니다. 막는 문제 없음",2*24*60*MIN],12:["```sh\ngit tag\n```",40*MIN],28:["정리해서 보냈어요",70*MIN]};
const make=async(name,p)=>(await b.call("POST","/api/store/create_graph",{workspace:b.dir+"/work",name,project:p})).graph;
const say=(g,n,content)=>b.call("POST",`/api/g/${g}/node/${n}/message`,{content,new_request:true});
const agent=async(g,n)=>(await b.call("GET",`/api/g/${g}/brief`)).nodes.find(x=>x.id===n);
// `at`: through which of the two; one of them is taken away for a while.
const enter=async(w,h,hash,at=proxy,preload)=>{const p=await fx.page(w,h,preload);await p.open(`http://127.0.0.1:${at.port}/?token=${TOKEN}`);await p.js(h=>{location.hash=h;},hash);return p;};
const SIZES=[[320,640],[390,844],[844,390]];
// Nothing sticks out, everything pressed is thumb-sized, no small print, and no box over another.
const looks=p=>p.js(()=>{
  const bad=[],shown=e=>{const r=e.getClientRects()[0];return r&&r.width>0&&r.height>0;};
  if(document.scrollingElement.scrollWidth>innerWidth)bad.push("wider than the screen");
  for(const e of document.querySelectorAll("body *")){
    if(!shown(e)||e.closest("dialog:not([open])")||e.closest("svg"))continue;
    const r=e.getBoundingClientRect(),s=getComputedStyle(e),name=`${e.tagName}.${e.className} "${(e.innerText||"").slice(0,20)}"`;
    if(r.right>innerWidth+0.5||r.left<-0.5)bad.push("out: "+name);
    if(/auto|scroll/.test(s.overflowX)&&e.scrollWidth>e.clientWidth+1)bad.push("sideways: "+name);
    if(e.matches("button")&&(r.height<43.9||r.width<43.9))bad.push(`small ${r.width}×${r.height}: ${name}`);
    if([...e.childNodes].some(c=>c.nodeType===3&&c.data.trim())&&parseFloat(s.fontSize)<12)bad.push("text "+s.fontSize+": "+name);
    if(e.matches(".mrow .name")&&s.fontSize!=="14px")bad.push("name "+s.fontSize);
  }
  const boxes=[...document.querySelectorAll(".mbox")].map(e=>e.getBoundingClientRect());
  boxes.forEach((a,i)=>boxes.slice(i+1).forEach(c=>{if(a.left<c.right&&c.left<a.right&&a.top<c.bottom&&c.top<a.bottom)bad.push("boxes over each other");}));
  return bad;
});
// Where the boxes are, and what is chosen.
const places=p=>p.js(()=>[...document.querySelectorAll(".mbox")].map(e=>e.getAttribute("style")));
const chosen=p=>p.js(()=>[...document.querySelectorAll('#mapBox [aria-pressed=true]')].map(e=>e.getAttribute("aria-label")));
const inView=p=>p.js(()=>{const v=document.querySelector("#mapScroll").getBoundingClientRect(),r=document.querySelector('#mapBox [aria-pressed=true]').getBoundingClientRect();return r.top>=v.top-0.5&&r.bottom<=v.bottom+0.5;});
const top=p=>p.js(()=>document.querySelector("#mapScroll").scrollTop);
const named=name=>`.mrow[aria-label^="${name},"]`;
// A tap on a row that is at the lower end of what shows, where the panel then comes up.
const choose=async(p,name)=>{await p.js(sel=>document.querySelector(sel).scrollIntoView({block:"end"}),named(name));await p.tap(named(name));};
const focus=p=>p.js(()=>document.activeElement.getAttribute("aria-label")||document.activeElement.textContent);

let keys=Promise.resolve();

const parts={
async 4(g){
  await Promise.all([say(g.team,4,"물어봐 주세요"),say(g.team,139,"오류 내 주세요"),say(g.team,1,"천천히 400 해 주세요"),say(g.team,138,"천천히 400 해 주세요")]);
  await until("상태",async()=>{const s=(await b.call("GET",`/api/g/${g.team}/brief`)).nodes,of=id=>s.find(n=>n.id===id);return of(4).asks&&of(139).status==="error"&&of(1).now&&of(138).now;});
  await say(g.team,1,"기다리는 말");
  await Promise.all(SIZES.map(async([w,h])=>{
    const p=await enter(w,h,`#/g/${g.team}`),size=`${w}x${h}`;
    await p.shows("#agents","dev-lead");assert.deepEqual(await looks(p),[]);await p.shot(`${size}-목록`);
    const list=await p.text("#agents");
    for(const said of ["질문: 첫 화면에 무엇을","번째 파일을 살펴봐요","대기열 1","결론: 통과","14분","3시간","2일","코드"])assert.ok(list.includes(said),`${said}: ${list}`);
    await p.tap("#subTabs button","그래프");await p.shows("#mapBox","moderator");
    assert.deepEqual(await looks(p),[]);await p.shot(`${size}-그래프`);
    assert.equal((await places(p)).length,14);assert.equal(await p.js(()=>document.querySelectorAll(".edge.live").length),1);
    // The whole of it in one picture.
    const whole=await p.js(()=>document.querySelector("#mapBox").offsetHeight);
    // Choosing: what is chosen shows beside the panel, wherever it is.
    for(const name of ["head","b-review","qa-test","moderator","dev-core"]){
      await choose(p,name);await p.shows("#mapPanel",name);
      assert.ok(await inView(p),`${size} ${name}`);assert.deepEqual(await looks(p),[],`${size} ${name}`);
      const tall=await p.js(()=>document.querySelector("#mapPanel").getBoundingClientRect().height/innerHeight);assert.ok(tall<=0.451,`${tall}`);
      if(name==="b-review")await p.shot(`${size}-그래프-고름`);
    }
    await choose(p,"head");await p.shot(`${size}-head를-고름`);
    // To one it is joined to, which is far below; then to a member.
    await p.tap("#mapPanel .chip","qa");assert.deepEqual(await chosen(p),["qa 그룹, 2명"]);assert.ok(await inView(p));
    await p.shows("#mapPanel","멤버");await p.shot(`${size}-그룹을-고름`);assert.deepEqual(await looks(p),[]);
    await p.tap("#mapPanel .chip","qa-test");assert.deepEqual(await chosen(p),["qa-test, 대기, qa 그룹"]);
    // The chat and back, by the phone's own way: the same tab, place and choice.
    const at=await top(p);assert.ok(at>0);
    await p.tap("#mapPanel button","채팅 열기");await p.shows("#title","qa-test");await p.shows("#v-log","보내기");
    await p.history(-1);await p.shows("#mapBox","qa-test");
    assert.equal(await top(p),at);assert.deepEqual(await chosen(p),["qa-test, 대기, qa 그룹"]);
    // `×`, and a press beside the boxes.
    await p.tap("#mapPanel .x");assert.equal(await p.text("#mapPanel"),null);assert.deepEqual(await chosen(p),[]);
    await choose(p,"qa-lead");await p.shows("#mapPanel","qa-lead");
    await p.js(()=>{const v=document.querySelector("#mapScroll").getBoundingClientRect();window.gap=[v.left+5,v.top+v.height/2];});
    const [x,y]=await p.js(()=>window.gap);
    await fx.send("input.performActions",{context:p.context,actions:[{type:"pointer",id:"f",parameters:{pointerType:"touch"},actions:[{type:"pointerMove",x:Math.round(x),y:Math.round(y)},{type:"pointerDown",button:0},{type:"pointerUp",button:0}]}]});
    await until("빈 곳을 눌러 닫힘",async()=>await p.text("#mapPanel")===null);
    // The other tabs keep their places too.
    await p.tap("#subTabs button","목록");await p.js(()=>{document.querySelector("#agents").scrollTop=150;});await wait(100);
    const list0=await p.js(()=>document.querySelector("#agents").scrollTop);assert.ok(list0>0);
    await p.tap("#subTabs button","그래프");await p.shows("#mapBox","head");await p.tap("#subTabs button","목록");
    assert.equal(await p.js(()=>document.querySelector("#agents").scrollTop),list0);
    // The keyboard: from top to bottom and left to right, Enter opens, Esc closes and leaves it there.
    // One window at a time: only the one in front gets a key's click.
    await p.tap("#subTabs button","그래프");const mine=keys;let over;keys=new Promise(r=>{over=r;});await mine;
    await fx.send("browsingContext.activate",{context:p.context});await p.js(()=>{document.querySelector("#mapScroll").scrollTop=0;document.querySelector("#subTabs button:last-child").focus();});
    // Firefox stops at what scrolls first, as in the other tabs.
    await p.type("\uE004");assert.equal(await p.js(()=>document.activeElement.id),"mapScroll");
    const order=[];for(let i=0;i<5;i++){await p.type("\uE004");order.push(await focus(p));}
    const [first,second,third]=order.map(o=>o.split(",")[0]);assert.deepEqual([first,second,third],["moderator","head","idea-claude"]);
    const spots=await p.js(()=>[...document.querySelectorAll("#mapBox button")].map(e=>{const r=e.closest(".mbox").getBoundingClientRect();return [r.top,r.left,e.getBoundingClientRect().top];}));
    assert.deepEqual(spots,[...spots].sort((a,b)=>a[0]-b[0]||a[1]-b[1]||a[2]-b[2]));
    await p.type("\uE007");await p.shows("#mapPanel",order[4].split(",")[0]);
    await p.type("\uE00C");await until("Esc로 닫힘",async()=>await p.text("#mapPanel")===null);assert.equal(await focus(p),order[4]);over();
    // As high as that, a wide one is no phone any more.
    if(w===390){
      // Turned: what is chosen still shows.
      await choose(p,"qa-test");await p.size(844,390);await wait(300);assert.ok(await inView(p));await p.size(390,844);await wait(300);assert.ok(await inView(p));await p.tap("#mapPanel .x");
    }
    if(w<=760){await p.size(w,whole+200);await wait(300);await p.shot(`${size}-그래프-전체`);await choose(p,"head");await p.shot(`${size}-그래프-전체-고름`);}
    await p.close();
  }));
  // The other states of the screen.
  const p=await enter(390,844,`#/g/${g.none}`);await p.js(()=>chooseSub("map"));await p.js(()=>kick());
  await p.shows("#mapBox","에이전트가 없어요");await p.shot("390x844-에이전트-없음");
  await p.js(h=>{location.hash=h;},`#/g/${g.loose}`);await p.shows("#mapBox","연결 없음");await p.shot("390x844-연결-없음");
  await p.js(h=>{location.hash=h;},`#/g/${g.shut}`);await p.shows("#v-closed","아직 열지 않은 그래프예요");await p.tap("#v-closed button","열기");await p.shows("#mapBox","혼자");
  await p.close();
  ok(4,"세 크기에서 넘침 없음, 이름 14px, 44px, 고른 것이 보임, 이어진 곳으로 옮김, 채팅에서 돌아온 자리, Tab·Enter·Esc, 빈 곳과 ×");
},
async 5(g){
  const asked=()=>own.log.filter(e=>e.path.endsWith(`${g.calm}/map`)).length;
  const p=await enter(390,844,`#/g/${g.calm}`,own);await p.tap("#subTabs button","그래프");await p.shows("#mapBox","moderator");
  const was=await places(p);
  // Work, a question, an error and their ends: every one is written into the boxes that are there.
  await p.js(()=>{window.boxes=[...document.querySelectorAll(".mbox")];});
  await say(g.calm,1,"천천히 16 해 주세요");await say(g.calm,3,"물어봐 주세요");await say(g.calm,30,"오류 내 주세요");
  await p.shows(named("head"),"실행 중",9000);await p.shows(named("head"),"파일을 살펴봐요",9000);await p.shows(named("dev-lead"),"질문 대기",9000);await p.shows(named("idea-codex"),"오류",9000);await p.shows(named("head"),"대기",15000);
  assert.deepEqual(await places(p),was);assert.ok(await p.js(()=>window.boxes.every(e=>e.isConnected)));assert.equal(asked(),1);
  await p.close();
  // Ten minutes of looks, one every 5 seconds, without the seconds between them.
  const before=asked(),q=await enter(390,844,`#/g/${g.calm}`,own,"()=>{const set=setTimeout;window.setTimeout=(f,ms)=>set(f,ms===5000&&/look/.test(f.name||'')?20:ms);}");
  await q.js(()=>{chooseSub("map");kick();});await q.shows("#mapBox","moderator");
  const n=own.log.length;await until("조회 120번(5초마다 10분)",()=>own.log.length-n>=120,40000);
  const idle=own.api(n);assert.ok(idle.every(e=>e.path.includes("/brief")),JSON.stringify(idle.map(e=>e.path).slice(0,5)));assert.equal(asked()-before,1);
  console.log(`  brief ${idle.length}번, ${idle.reduce((s,e)=>s+e.bytes,0)}바이트`);
  // Cut off: the picture stays under the band.
  own.mode="down";await q.shows("#connBand","PC에 연결할 수 없어요",30000);await q.shows("#mapBox","moderator");await choose(q,"head");await q.shows("#mapPanel","채팅 열기");await q.shot("390x844-끊김");own.mode="pass";
  await q.close();
  ok(5,"상태가 바뀌어도 상자가 그대로, 10분 동안 map 한 번, 끊겨도 그림이 남음");
},
async 6(g){
  const p=await enter(390,844,`#/g/${g.news}`);await p.shows("#agents","moderator");
  const marks=()=>p.js(()=>[...document.querySelectorAll("#agents .rowbtn")].filter(e=>e.querySelector(".new")).map(e=>e.querySelector(".name").textContent));
  assert.deepEqual(await marks(),[],"처음 연 휴대폰");
  await say(g.news,3,"해 주세요");await say(g.news,10,"해 주세요");
  await until("●",async()=>(await marks()).length===2);assert.deepEqual(await marks(),["dev-lead","qa-lead"]);await p.shot("390x844-새-답");
  await p.tap("#agents button","dev-lead");await p.shows("#log","다 했어요");await wait(300);await p.tap("#back");await p.shows("#agents","qa-lead");
  assert.deepEqual(await marks(),["qa-lead"]);
  await p.reload();await p.shows("#agents","qa-lead");assert.deepEqual(await marks(),["qa-lead"]);
  // Anew on another phone.
  const q=await enter(390,844,`#/g/${g.news}`);await q.shows("#agents","qa-lead");assert.equal(await q.js(()=>document.querySelectorAll("#agents .new").length),0);
  await q.close();await p.close();
  ok(6,"새 답의 ●, 채팅을 보면 없어짐, 처음 연 휴대폰에는 없음");
},
};

let failed=0;const t0=Date.now();
try{
  await Promise.all([b.start(),proxy.start(),own.start(),fx.start()]);
  const alone=(list)=>project({agents:list,groups:[],edges:[]}),g={};
  // A request that stays open, from head to claude-2: its edge is lit.
  const open=(id,from,to)=>({id,from:{Node:from},to,content:"천천히 400 해 주세요",parent:null,pending:0,open:true,status:"Open",reply:null,created_at:"10:00:00",created_ms:now,finished_ms:null,late_replies:0,waited_ms:0,usage:{}});
  g.team=await make("Wovi",{...project(TWENTY,LASTS),requests:[open(1,1,23)],next_req:1});g.calm=await make("조용한 그래프",project(TWENTY));g.news=await make("답이 오는 그래프",project(TWENTY,LASTS));
  g.none=await make("빈 그래프",alone([]));
  const few={agents:[[1,"하나",0,0,null],[2,"둘",400,0,null],[3,"아주아주 긴 이름을 가진 에이전트",0,200,null],[4,"넷",0,300,null]],groups:[],edges:[[1,2],[2,1]]};g.loose=await make("연결이 없는 것도 있는 그래프",project(few));
  g.shut=await make("쉬는 그래프",alone([[1,"혼자",0,0,null]]));
  for(const id of [g.team,g.calm,g.news,g.none,g.loose])await b.call("POST",`/api/g/${id}/open`,{});
  const go=async n=>{if(!only||only.includes(n))try{await parts[n](g);}catch(e){failed++;console.log(`기준 가.${n} ✗ ${e.stack}`);}};
  // 4 by itself: a window that another one opens over gets Tab, but its Enter presses nothing.
  await Promise.all([go("5"),go("6")]);await go("4");
  if(fx.errors.length){failed++;console.log("페이지 오류:",[...new Set(fx.errors)].slice(0,8));}
}catch(e){failed++;console.log("준비 실패",e.stack);}
finally{
  await Promise.all([b.stop(),fx.stop().catch(()=>{}),proxy.stop(),own.stop()]);
  if(!failed)fs.rmSync(b.dir,{recursive:true,force:true});else console.log("백엔드의 폴더:",b.dir);
}
console.log(`${((Date.now()-t0)/1000).toFixed(0)}초, 실패 ${failed}`);
process.exit(failed?1:0);
