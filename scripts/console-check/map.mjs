// The `자(PC)` criteria 4, 5 and 6 of docs/mobile-spec.md 11.9 가, on this PC's Firefox, at the
// places docs/phone-screens-spec.md 8.8 gives them:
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
// What still comes in isn't yet where it will be pressed.
const come=p=>p.js(()=>Promise.all(document.getAnimations().filter(a=>a.effect.getComputedTiming().endTime<Infinity).map(a=>a.finished.catch(()=>{}))).then(()=>1));
const plainPage=fx.page.bind(fx);
fx.page=async(...a)=>{const p=await plainPage(...a),{press}=p;p.press=async(...b)=>{await come(p);return press.apply(p,b);};return p;};
const HEAD="#topbar h1";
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
const looks=async p=>{await come(p);return p.js(()=>{
  const bad=[],shown=e=>{const r=e.getClientRects()[0];return r&&r.width>0&&r.height>0;};
  if(document.scrollingElement.scrollWidth>innerWidth)bad.push("wider than the screen");
  for(const e of document.querySelectorAll("body *")){
    if(!shown(e)||e.closest("dialog:not([open])")||e.closest("svg"))continue;
    const r=e.getBoundingClientRect(),s=getComputedStyle(e),name=`${e.tagName}.${e.className} "${(e.innerText||"").slice(0,20)}"`;
    // Words that end in `…` are longer than what shows of them.
    if((r.right>innerWidth+0.5||r.left<-0.5)&&!e.parentElement.closest(".p-one"))bad.push("out: "+name);
    if(/auto|scroll/.test(s.overflowX)&&e.scrollWidth>e.clientWidth+1)bad.push("sideways: "+name);
    if(e.matches("button")&&(r.height<43.9||r.width<43.9))bad.push(`small ${r.width}×${r.height}: ${name}`);
    if([...e.childNodes].some(c=>c.nodeType===3&&c.data.trim())&&!e.closest("[aria-hidden=true]")&&parseFloat(s.fontSize)<(e.closest("#bottom .p-tab2")?11.5:12))bad.push("text "+s.fontSize+": "+name);
    if(e.matches(".mrow .name")&&s.fontSize!=="14px")bad.push("name "+s.fontSize);
  }
  const boxes=[...document.querySelectorAll(".mbox")].map(e=>e.getBoundingClientRect());
  boxes.forEach((a,i)=>boxes.slice(i+1).forEach(c=>{if(a.left<c.right&&c.left<a.right&&a.top<c.bottom&&c.top<a.bottom)bad.push("boxes over each other");}));
  return bad;
});};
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
    // What each does, waits for and did last: at home, and by name where one is chosen to speak to.
    await p.shows("#page","첫 화면에 무엇을");await p.shows("#page","명령 실행 중");await p.shows("#page","오류로 멈췄어요");assert.deepEqual(await looks(p),[]);await p.shot(`${size}-홈`);
    await p.tap(".p-whom");await p.shows("#sheet","dev-lead");assert.deepEqual(await looks(p),[]);await p.shot(`${size}-말할-상대`);
    const list=await p.text("#sheet");
    for(const said of ["정해 주실 것이 있어요","일하는 중","오류로 멈췄어요","3시간 전에 일했어요","아직 한 일이 없어요"])assert.ok(list.includes(said),`${said}: ${list}`);
    assert.match(list,/dev-lead\s+1[4-9]분 전에 일했어요/);
    await p.tap("#sheet .p-grab");await p.tap("[data-to=map]");await p.shows("#mapBox","moderator");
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
    // What one said last, or asks, in its panel.
    for(const [name,said] of [["dev-lead","결론: 통과"],["release","코드"],["dev-core","질문: 첫 화면에 무엇을"]]){await choose(p,name);await p.shows("#mapPanel",said);}
    await choose(p,"head");await p.shows("#mapPanel","명령 실행 중");await p.shot(`${size}-head를-고름`);
    // To one it is joined to, which is far below; then to a member.
    await p.tap("#mapPanel .chip","qa");assert.deepEqual(await chosen(p),["qa 그룹, 2명"]);assert.ok(await inView(p));
    await p.shows("#mapPanel","멤버");await p.shot(`${size}-그룹을-고름`);assert.deepEqual(await looks(p),[]);
    await p.tap("#mapPanel .chip","qa-test");assert.deepEqual(await chosen(p),["qa-test, 대기, qa 그룹"]);
    // The chat and back, by the phone's own way: the same tab, place and choice.
    const at=await top(p);assert.ok(at>0);
    await p.tap("#mapPanel button","채팅 열기");await p.shows(HEAD,"qa-test");await p.shows("#v-log","보내기");
    await p.history(-1);await p.shows("#mapBox","qa-test");
    assert.equal(await top(p),at);assert.deepEqual(await chosen(p),["qa-test, 대기, qa 그룹"]);
    // `×`, and a press beside the boxes.
    await p.tap("#mapPanel .x");assert.equal(await p.text("#mapPanel"),null);assert.deepEqual(await chosen(p),[]);
    await choose(p,"qa-lead");await p.shows("#mapPanel","qa-lead");
    await p.js(()=>{const v=document.querySelector("#mapScroll").getBoundingClientRect();window.gap=[v.left+5,v.top+v.height/2];});
    const [x,y]=await p.js(()=>window.gap);
    await fx.send("input.performActions",{context:p.context,actions:[{type:"pointer",id:"f",parameters:{pointerType:"touch"},actions:[{type:"pointerMove",x:Math.round(x),y:Math.round(y)},{type:"pointerDown",button:0},{type:"pointerUp",button:0}]}]});
    await until("빈 곳을 눌러 닫힘",async()=>await p.text("#mapPanel")===null);
    // The graph keeps its place while the home is looked at, and the home its own on the way back
    // from a chat.
    const map0=await top(p);await p.tap("[data-to=home]");await p.shows("#page","첫 화면에 무엇을");
    await p.js(()=>{document.querySelector("#page").scrollTop=150;});await wait(100);
    const list0=await p.js(()=>document.querySelector("#page").scrollTop);assert.ok(list0>0);
    await p.tap("#talkGo");await p.shows("#log",/./);await p.tap("#backGo");await p.shows("#page","첫 화면에 무엇을");
    assert.equal(await p.js(()=>document.querySelector("#page").scrollTop),list0);
    await p.tap("[data-to=map]");await p.shows("#mapBox","head");assert.equal(await top(p),map0);
    // The keyboard: from top to bottom and left to right, Enter opens, Esc closes and leaves it there.
    // One window at a time: only the one in front gets a key's click.
    const mine=keys;let over;keys=new Promise(r=>{over=r;});await mine;
    await fx.send("browsingContext.activate",{context:p.context});await p.js(()=>{document.querySelector("#mapScroll").scrollTop=0;document.querySelector("#moreGo").focus();});
    // Firefox stops at what scrolls first.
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
  const p=await enter(390,844,`#/g/${g.none}`);await p.shows("#page","에이전트가 없어요");assert.equal(await p.text("#talkGo"),null);
  await p.tap("[data-to=map]");await p.shows("#mapBox","에이전트가 없어요");await p.shot("390x844-에이전트-없음");
  await p.js(h=>{location.hash=h;},`#/g/${g.loose}/map`);await p.shows("#mapBox","연결 없음");await p.shot("390x844-연결-없음");
  await p.js(h=>{location.hash=h;},`#/g/${g.shut}/map`);await p.shows("#page","아직 열지 않은 그래프예요");await p.tap("#page .p-big","열기");await p.shows("#mapBox","혼자");
  await p.close();
  ok(4,"세 크기에서 넘침 없음, 이름 14px, 44px, 고른 것이 보임, 이어진 곳으로 옮김, 채팅에서 돌아온 자리, Tab·Enter·Esc, 빈 곳과 ×");
},
async 5(g){
  const asked=()=>own.log.filter(e=>e.path.endsWith(`${g.calm}/map`)).length;
  const p=await enter(390,844,`#/g/${g.calm}`,own);await p.tap("[data-to=map]");await p.shows("#mapBox","moderator");
  const was=await places(p);
  // Work, a question, an error and their ends: every one is written into the boxes that are there.
  await p.js(()=>{window.boxes=[...document.querySelectorAll(".mbox")];});
  await say(g.calm,1,"천천히 16 해 주세요");await say(g.calm,3,"물어봐 주세요");await say(g.calm,30,"오류 내 주세요");
  await p.shows(named("head"),"실행 중",9000);await p.shows(named("head"),"명령 실행 중",9000);await p.shows(named("dev-lead"),"질문 대기",9000);await p.shows(named("idea-codex"),"오류",9000);await p.shows(named("head"),"대기",15000);
  assert.deepEqual(await places(p),was);assert.ok(await p.js(()=>window.boxes.every(e=>e.isConnected)));assert.equal(asked(),1);
  await p.close();
  // Ten minutes of looks, one every 5 seconds, without the seconds between them.
  const before=asked(),q=await enter(390,844,`#/g/${g.calm}`,own,"()=>{const set=setTimeout;window.setTimeout=(f,ms)=>set(f,ms===5000&&/look/.test(f.name||'')?20:ms);}");
  await q.tap("[data-to=map]");await q.shows("#mapBox","moderator");
  const n=own.log.length;await until("조회 120번(5초마다 10분)",()=>own.log.length-n>=120,40000);
  const idle=own.api(n);// Another graph's answer (criterion 6 runs beside this) has the inbox read once more.
  const other=idle.filter(e=>!e.path.includes("/brief")).map(e=>e.path);assert.ok(other.length<=6&&other.every(p=>p==="/api/inbox"),JSON.stringify(other.slice(0,5)));assert.equal(asked()-before,1);
  console.log(`  brief ${idle.length}번, ${idle.reduce((s,e)=>s+e.bytes,0)}바이트`);
  // Cut off: the picture stays under the band.
  own.mode="down";await q.shows("#connBand","PC에 연결할 수 없어요",30000);await q.shows("#mapBox","moderator");await choose(q,"head");await q.shows("#mapPanel","채팅 열기");await q.shot("390x844-끊김");own.mode="pass";
  await q.close();
  ok(5,"상태가 바뀌어도 상자가 그대로, 10분 동안 map 한 번, 끊겨도 그림이 남음");
},
async 6(g){
  // An answer from before this phone knew the graph isn't new to it.
  await say(g.news,7,"해 주세요");await until("옛 답",async()=>(await b.call("GET","/api/inbox")).replies.some(r=>r.graph===g.news));
  const p=await enter(390,844,`#/g/${g.news}`);await p.shows("#page","다 했어요");
  const marks=(q=p)=>q.js(()=>[...document.querySelectorAll("#page .p-item")].filter(e=>e.querySelector(".p-news")).map(e=>e.querySelector(".p-by").textContent.split(" · ")[0]));
  assert.deepEqual(await marks(),[],"처음 연 휴대폰");await p.shows("#page","지난 답");assert.ok(!(await p.text("#page")).includes("새 답"));
  await say(g.news,3,"해 주세요");await until("첫 답",async()=>(await marks()).join()==="dev-lead");await say(g.news,10,"해 주세요");
  await until("새 답 둘",async()=>(await marks()).length===2);assert.deepEqual(await marks(),["qa-lead","dev-lead"]);await p.shows("#page","새 답이 2개 있어요");await p.shot("390x844-새-답");
  // Read once its first line was in sight for a second; the other one stays new.
  await p.tap("#page .p-item","dev-lead");await p.shows(HEAD,"dev-lead");await p.shows("#log","다 했어요");
  await until("읽음",()=>p.js(g=>JSON.parse(localStorage.getItem("wovi.read"))[g].ids.length===1,g.news),6000);await p.tap("#backGo");await p.shows("#page","qa-lead");
  assert.deepEqual(await marks(),["qa-lead"]);await p.shows("#page","새 답이 하나 있어요");
  await p.reload();await p.shows("#page","qa-lead");await until("하나 남음",async()=>(await marks()).join()==="qa-lead");
  // Looked at from another graph: how many there are is beside the graph's name (criterion 5 beside
  // this has answers too), and in the row of each.
  await p.js(h=>{location.hash=h;},`#/g/${g.none}`);await p.shows("#topbar .p-count",/^[1-9]$/);await p.tap(".p-where");assert.match(await p.js(()=>[...document.querySelectorAll("#sheet .p-line")].find(e=>e.textContent.includes("답이 오는 그래프")).textContent),/새 답 1개/);
  // Anew on another phone.
  const q=await enter(390,844,`#/g/${g.news}`);await q.shows("#page","qa-lead");assert.deepEqual(await marks(q),[]);
  await q.close();await p.close();
  ok(6,"새 답의 점과 수, 채팅에서 첫 줄이 1초 보이면 없어짐, 새로고침해도 그대로, 처음 연 휴대폰에는 없음");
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
