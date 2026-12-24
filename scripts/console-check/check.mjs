// The `자(PC)` criteria of docs/mobile-spec.md 8, stage 1, on this PC's Firefox, at the places
// docs/phone-screens-spec.md 8.8 gives them:
//   cargo build --no-default-features && node scripts/console-check/check.mjs target/debug/ai-graph [4,5,…]
// A backend, a store, a home folder and a Firefox profile of its own, all in
// ~/.cache/wovi-mobile-test; the agents are `fakebin/claude`, so no account is used. Pictures go
// to ~/.cache/wovi-mobile-shots. Without criteria all of them run, in about two minutes; parts can
// run side by side: 4 and 11 in the same one, `4,11`.
import assert from "node:assert/strict";
import fs from "node:fs";
import {Backend,Proxy,Browser,TOKEN,until,wait} from "./world.mjs";
const results=[];
const ok=(n,what)=>{results.push([n,what]);console.log(`기준 ${n} ✓ ${what}`);};
const b=new Backend(process.argv[2]),proxy=new Proxy(b),fx=new Browser();
const only=process.argv[3]?process.argv[3].split(","):null;
const measures={};
// What still comes in isn't yet where it will be pressed.
const come=p=>p.js(()=>Promise.all(document.getAnimations().filter(a=>a.effect.getComputedTiming().endTime<Infinity).map(a=>a.finished.catch(()=>{}))).then(()=>1));
const plain=fx.page.bind(fx);
fx.page=async(...a)=>{const p=await plain(...a),{press}=p;p.press=async(...b)=>{await come(p);return press.apply(p,b);};return p;};

// ── the graphs ──
const now=Date.now();
const node=(id,name,more={})=>({id,name,runtime:"ClaudeCli",x:0,y:id*80,description:"",system_prompt:"비밀 지시사항 ".repeat(100),...more});
const logLine=(seq,kind,text,more={})=>({time:"10:00:00",ms:now-1e6+seq,kind,text,seq,...more});
function bigProject(ws){
  // As large as the biggest one here: 20 agents, 500 requests, 2,000 long lines on one agent.
  const nodes=Array.from({length:20},(_,i)=>node(i+1,i?`agent-${i+1}-이름이 아주 긴 에이전트예요`:"head"));
  const long=n=>"긴 결과예요 0123456789 /home/me/project/src/remote/console/app.js ".repeat(n);
  const log=[];
  for(let i=0;log.length<1990;i++){const s=log.length;
    log.push(logLine(s,"UserIn","할 일 "+i,{req_id:i+1}));
    for(let k=0;k<6;k++)log.push(logLine(s+1+2*k,"Tool","$ cargo test "+k,{call_id:`c${i}_${k}`,tool_name:"Bash",note:"시험을 돌려요"}),logLine(s+2+2*k,"ToolResult",long(34),{call_id:`c${i}_${k}`}));
    log.push(logLine(s+13,"Thinking",long(12)),logLine(s+14,"SendOut",`→ agent-2 (req ${i}): ${long(30)}`,{peer:"agent-2"}),logLine(s+15,"Assistant","정리한 답이에요. "+long(10)));
  }
  const requests=Array.from({length:500},(_,i)=>({id:i+1,from:"User",to:1+i%20,content:long(16),parent:null,pending:0,open:false,status:"Answered",reply:long(36),created_at:"10:00:00",created_ms:now-1e7+i*1000,finished_ms:now-1e7+i*1000+500,late_replies:0,waited_ms:0,usage:{}}));
  return {graph:{nodes,workspace:ws},logs:{1:log},next_seq:{1:log.length},requests,next_req:500};
}
async function makeGraphs(){
  const ws=b.dir+"/work";
  const make=async(name,project)=>(await b.call("POST","/api/store/create_graph",{workspace:ws,name,project})).graph;
  const g={};
  g.shop=await make("웹 상점",{graph:{workspace:ws,nodes:[node(1,"head"),node(2,"dev",{x:1}),node(3,"qa"),node(4,"design"),node(5,"아주아주 긴 이름을 가진 에이전트가 있으면 줄임표가 나와야 해요"),node(6,"옛 담당",{archived:true})]}});
  g.big=await make("큰 그래프",bigProject(ws));
  // Work is left in it, and `auto_resume` is on: opening it starts a turn.
  g.rest=await make("쉬는 그래프",{graph:{workspace:ws,nodes:[node(1,"worker")]},requests:[{id:1,from:"User",to:1,content:"남은 일",parent:null,pending:0,open:true,status:"Open",reply:null,created_at:"10:00:00",created_ms:now,finished_ms:null,late_replies:0,waited_ms:0,usage:{}}],next_req:1,queues:{1:{running:null,inbox:[{Request:1}]}}});
  await b.call("POST","/api/store/set_active",{id:g.shop});
  await b.call("GET",`/api/g/${g.shop}/state`);
  return g;
}
const say=(g,n,content,more={})=>b.call("POST",`/api/g/${g}/node/${n}/message`,{content,new_request:true,...more});
const status=(g,n)=>b.call("GET",`/api/g/${g}/state`).then(s=>s.nodes.find(x=>x.id===n).status);
const requests=(g,text)=>b.call("GET",`/api/g/${g}/state`).then(s=>s.requests.filter(r=>r.content===text).length);
// Has agent `n` ask, and gives that question once it is there: others may have been left open.
const open=async(g,n)=>(await b.call("GET","/api/inbox")).questions.filter(q=>q.graph===g&&q.node===n);
async function asks(g,n){
  const before=(await open(g,n)).map(q=>q.id);
  await say(g,n,"물어봐 주세요");
  return until("질문",async()=>(await open(g,n)).find(q=>!before.includes(q.id)));
}
const home=()=>`http://127.0.0.1:${proxy.port}/`;
const enter=p=>p.open(home()+`?token=${TOKEN}`);

// ── what the page looks like ──
const looks=async page=>{await come(page);return page.js(()=>{
  const bad=[],shown=e=>{const r=e.getClientRects()[0];return r&&r.width>0&&r.height>0&&getComputedStyle(e).visibility!=="hidden";};
  const name=e=>`${e.tagName.toLowerCase()}#${e.id}.${e.className} "${(e.innerText||"").slice(0,20)}"`;
  if(document.scrollingElement.scrollWidth>innerWidth)bad.push("page wider than the screen");
  for(const e of document.querySelectorAll("body *")){
    if(!shown(e)||e.closest("dialog:not([open])"))continue;
    const r=e.getBoundingClientRect(),s=getComputedStyle(e);
    // Words that end in `…` are longer than what shows of them.
    if((r.right>innerWidth+0.5||r.left<-0.5)&&!e.parentElement.closest(".p-one"))bad.push("out of the screen: "+name(e));
    if(/auto|scroll/.test(s.overflowX)&&e.scrollWidth>e.clientWidth+1)bad.push("scrolls sideways: "+name(e));
    if(e.matches("button,a,select,summary,textarea,label.opt,input:not([type=radio])")&&(r.height<43.9||r.width<43.9))bad.push(`small ${r.width.toFixed()}×${r.height.toFixed()}: `+name(e));
    if(e.matches("input:not([type=radio]),textarea,select")&&parseFloat(s.fontSize)<16)bad.push("input text "+s.fontSize+": "+name(e));
    // The names of the floor's tabs may be a little smaller, and a face's letters are a picture.
    if([...e.childNodes].some(c=>c.nodeType===3&&c.data.trim())&&!e.closest("[aria-hidden=true]")&&parseFloat(s.fontSize)<(e.closest("#bottom .p-tab2")?11.5:12))bad.push("text "+s.fontSize+": "+name(e));
  }
  return bad;
});};
const SIZES=[[320,640],[390,844],[760,1000],[844,390],[932,430]];
const go=(p,hash)=>p.js(h=>{location.hash=h;},hash);
const reach=(p,hash)=>until("주소 "+hash,()=>p.js(()=>location.hash).then(h=>h===hash));
const HEAD="#topbar h1";
// What comes up from below at a press, and away again.
// What an agent does is stopped from `⋯`; it is offered while there is something to stop.
const stop=async p=>{await p.tap("#moreGo");await p.tap("#sheet button","하던 일 중지");};
const sheet=async(p,press,title)=>{await p.tap(press);await p.shows("#sheet",title);};
const shut=async p=>{await p.tap("#sheet .p-grab");await until("창이 닫힘",async()=>await p.text("#sheet")===null);};

const parts={
async 4(g){
  const {id}=await asks(g.shop,3);
  await say(g.shop,2,"천천히 3 해 주세요\n긴 경로: /home/me/project/src/remote/console/averyveryverylongpathwithoutanybreaksatall/console/app.js");
  await say(g.shop,2,"기다리는 말 하나");await say(g.shop,4,"오류 내 주세요");
  await until("dev 끝",async()=>await status(g.shop,2)==="idle");
  const p=await fx.page(390,844);await enter(p);await p.shows("#topbar","웹 상점");
  for(const [w,h] of SIZES){
    await p.size(w,h);
    const at=`#/g/${g.shop}`,S=[["홈",at,"#page","첫 화면에 무엇을"],["질문",`${at}/q/${id}`,"#page","지금과 같아요"],["그래프",at+"/map","#page .p-spot","head"],["타임라인",at+"/requests","#timeline","응답함"],["채팅",at+"/a/2","#log","다 했어요"],["채팅의 질문 띠",at+"/a/3","#askBand","질문에 답해요"],["큰 홈",`#/g/${g.big}`,"#page","지난 답"],["큰 채팅",`#/g/${g.big}/a/1`,"#log","정리한 답"]];
    if(w===390)await b.call("POST",`/api/g/${g.big}/open`,{});
    if(w===320)await b.call("POST",`/api/g/${g.big}/open`,{});
    for(const [name,hash,sel,text] of S){
      await go(p,hash);await p.shows(sel,text);await wait(80);
      assert.equal(await p.js(()=>document.body.classList.contains("phone")),true);
      assert.deepEqual(await looks(p),[],`${name} ${w}×${h}`);
      if(w<=390||w===844)await p.shot(`${w}-${name.replaceAll(" ","-")}`);
      if(name.includes("채팅")){
        const box=await p.js(()=>{const r=document.querySelector("#msg").getBoundingClientRect();return [r.top,r.bottom,innerHeight];});
        assert.ok(box[0]>=0&&box[1]<=box[2],`입력 칸이 보임 ${name} ${w}×${h}: ${box}`);
      }
    }
    // The steps opened, and all that comes up from below.
    await go(p,at+"/a/2");await p.shows("#log","다 했어요");await p.tap("#log .p-between .p-fold");await wait(80);
    assert.deepEqual(await looks(p),[],`펼친 단계 ${w}×${h}`);if(w===390)await p.shot("390-채팅-펼친-단계");
    await sheet(p,"#moreGo","실행 환경");assert.deepEqual(await looks(p),[],`채팅의 더 보기 ${w}×${h}`);await shut(p);
    await go(p,at);await p.shows("#page","첫 화면에 무엇을");
    for(const [name,press,text] of [["그래프-고르기",".p-where","쉬는 그래프"],["말할-상대",".p-whom","다른 에이전트"],["더-보기","#moreGo",/Wovi \d/]]){
      await sheet(p,press,text);assert.deepEqual(await looks(p),[],`${name} ${w}×${h}`);if(w<=390)await p.shot(`${w}-${name}`);await shut(p);
    }
  }
  await p.size(761,900);await until("넓은 화면",()=>p.js(()=>document.body.classList.contains("wide")&&!document.querySelector("#side").hidden&&!document.querySelector("#work").hidden&&getComputedStyle(document.querySelector("main")).gridTemplateColumns.split(" ").length===2));
  assert.deepEqual(await p.js(()=>["#topbar","#page","#bottom"].filter(s=>document.querySelector(s).getClientRects().length)),[],"넓은 화면에 휴대폰의 것");
  // The chat, then narrow: the same chat, with what was written.
  await p.size(1200,800);await p.tap("#agents button","dev");await p.shows("#log","다 했어요");
  await p.tap("#msg");await p.type("쓰던 글");await p.shot("넓은-화면-1200");
  await p.size(390,844);await reach(p,`#/g/${g.shop}/a/2`);await p.shows("#log","다 했어요");assert.equal(await p.value("#msg"),"쓰던 글");
  // From another tab: the home, and what was written is in its chat.
  await p.size(1200,800);await until("로그 탭",()=>p.js(()=>!document.querySelector("#v-log").hidden&&document.querySelector(".tab.on").dataset.tab==="log"));assert.equal(await p.value("#msg"),"쓰던 글");
  await p.tap(".tab","터미널");await until("터미널",()=>p.js(()=>!document.querySelector("#v-term").hidden));
  await p.size(390,844);await reach(p,`#/g/${g.shop}`);await p.shows("#page","첫 화면에 무엇을");
  await go(p,`#/g/${g.shop}/a/2`);await p.shows("#log","다 했어요");assert.equal(await p.value("#msg"),"쓰던 글");
  await p.size(1200,800);await until("로그 탭",()=>p.js(()=>!document.querySelector("#v-log").hidden&&document.querySelector(".tab.on").dataset.tab==="log"));assert.equal(await p.value("#msg"),"쓰던 글");
  await p.close();
  // No agent chosen: the home of the same graph.
  const q=await fx.page(1200,800);await enter(q);await q.shows("#agents","head");await wait(100);await q.size(390,844);await reach(q,`#/g/${g.shop}`);await q.shows("#topbar","웹 상점");await q.shows("#page h1",/./);await q.close();
  ok(4,"다섯 크기의 모든 화면과 창이 넘치지 않고 44px·16px·12px(탭의 이름 11.5px) 이상, 761×900은 두 칸, 채팅에서 좁히면 그 채팅이고 다른 탭이나 고른 것이 없으면 홈, 쓰던 글이 남음");
},
async 5(g){
  // Of an agent that no other part has ask: its chat answers all that it asked.
  const mine=await asks(g.shop,5),at=`#/g/${g.shop}`;
  const p=await fx.page(390,844);await enter(p);await reach(p,at);
  let taps=0;const tap=async(...a)=>{taps++;await p.tap(...a);};
  // See: 0 who works and what each does, 1 the log.
  await say(g.shop,2,"천천히 60 해 주세요");
  await p.shows("#page .p-hello","dev가 일하고 있어요",20000);await p.shows("#page","dev · 명령 실행 중",20000);assert.equal(taps,0);
  await tap("#page .p-job","dev");await p.shows("#log .p-alone",/\d+단계/);assert.equal(taps,1);
  await p.size(320,640);assert.deepEqual(await looks(p),[]);await p.shot("320-실행-중-채팅");await p.size(390,844);
  // How many run is with the names of the graphs.
  await go(p,at);await sheet(p,".p-where","실행 중 1");await shut(p);await b.call("POST",`/api/g/${g.shop}/node/2/stop`,{});
  // Talk: whom, a name, send. The box is ready to be written in.
  taps=0;await tap(".p-whom");await tap("#sheet .p-pal","design");await p.shows(HEAD,"design");await p.type("세 번에 말 걸기");await tap("#send");assert.equal(taps,3);
  await p.shows("#log","세 번에 말 걸기");await until("보냄",async()=>await requests(g.shop,"세 번에 말 걸기")===1);
  // Again to the same one: the floor names it.
  await go(p,at);await p.shows("#talkGo","design에게 말하기",20000);taps=0;
  await tap("#talkGo");await p.shows(HEAD,"design");await p.type("두 번에 말 걸기");await tap("#send");assert.equal(taps,2);
  await until("보냄",async()=>await requests(g.shop,"두 번에 말 걸기")===1);
  // Answer: a choice, send. The longest open comes first, and after it the next.
  await go(p,at);
  const asked=async()=>(await b.call("GET","/api/inbox")).questions.sort((x,y)=>x.created_ms-y.created_ms||x.id-y.id);
  const all=await asked();assert.ok(all.some(q=>q.id===mine.id));
  for(const q of all){
    await p.shows("#page .p-asks",q.name);taps=0;
    await tap("#page .p-asks .p-pill","장바구니");assert.ok((await asked()).some(x=>x.id===q.id),"고르기만 하면 보내지 않음");
    await tap("#page .p-asks .p-big","보내기");assert.equal(taps,2);
    await until("답이 됨",async()=>!(await asked()).some(x=>x.id===q.id));await p.shows("#toast","답을 보냈어요");
    const sent=proxy.api().findLast(e=>e.path.endsWith("/answer"));assert.ok(sent.path.includes(`/question/${q.id}/`));assert.equal(JSON.parse(sent.body).choice,"장바구니");
  }
  await until("카드 없음",async()=>await p.text("#page .p-asks")===null);
  // From the last agent: the question's band, the box, send.
  const {id}=await asks(g.shop,5);
  await go(p,`${at}/a/5`);await p.shows("#askBand","질문에 답해요",20000);await p.shot("390-질문-띠");taps=0;
  await tap("#msg");await p.type("상품 목록으로 해 주세요");await tap("#send");assert.equal(taps,2);
  await until("답이 됨",async()=>!(await open(g.shop,5)).some(q=>q.id===id));
  // Reload stays, `‹` and the phone's back go to where it was opened.
  await p.reload();await p.shows(HEAD,"아주아주 긴 이름");await reach(p,`${at}/a/5`);
  await p.tap("#backGo");await reach(p,at);await p.shows("#page h1",/./);
  const head=async()=>{await p.tap(".p-whom");await p.tap("#sheet .p-pal","head");await reach(p,`${at}/a/1`);await p.shows(HEAD,"head");};
  await head();await p.history(-1);await reach(p,at);await head();
  const deep=await p.js(()=>history.length);await p.tap("#backGo");await reach(p,at);assert.equal(await p.js(()=>history.length),deep,"‹ makes no new entry");
  // The home and the graph take each other's place; the chat goes back to whichever it was.
  await p.tap("[data-to=map]");await reach(p,at+"/map");await p.shows("#page .p-spot","head");
  await p.tap("#moreGo");await p.tap("#sheet button","주고받은 일 모두 보기");await reach(p,at+"/requests");await p.shows("#timeline","응답함");await p.tap("#backGo");await reach(p,at+"/map");
  const long=await p.js(()=>history.length);await p.tap("[data-to=home]");await reach(p,at);assert.equal(await p.js(()=>history.length),long);
  // Straight in by an address: `‹` still goes to the screen above, and that is the last one.
  await p.open("about:blank");await p.open(home()+`${at}/a/2`);await p.shows(HEAD,"dev");await p.tap("#backGo");await reach(p,at);await p.shows("#page h1",/./);assert.equal(await p.text("#backGo"),null);
  // Opened again: the home of the last graph, whatever was looked at of it.
  await go(p,`${at}/a/2`);await p.shows(HEAD,"dev");await p.open("about:blank");await p.open(home());await reach(p,at);await p.shows("#page h1",/./);assert.equal(await p.text("#log"),null);
  await go(p,`#/g/${g.big}`);await p.shows("#topbar","큰 그래프");await p.open("about:blank");await p.open(home());await reach(p,`#/g/${g.big}`);
  assert.equal(await p.js(()=>localStorage.getItem("wovi.token")),null);
  // The questions have no list of their own any more.
  await go(p,at);await p.shows("#topbar","웹 상점");await go(p,"#/questions");await p.shows("#page h1",/./);await p.shows("#topbar","웹 상점");
  // Gone ones: as far as there is.
  await p.js(id=>localStorage.setItem("wovi.last",JSON.stringify({graph:id,agent:99})),g.shop);await p.open("about:blank");await p.open(home());await reach(p,at);
  await p.js(()=>localStorage.setItem("wovi.last",JSON.stringify({graph:"no-such",agent:1})));await p.open("about:blank");await p.open(home());await reach(p,at);
  await go(p,"#/g/no-such/a/1");await reach(p,at);await go(p,`${at}/a/99`);await reach(p,at);await p.shows("#page h1",/./);
  await p.close();
  ok(5,"보기 0번(채팅은 1번), 말 걸기 2번(상대를 고르면 3번), 질문 답 2번, 새로고침·‹·뒤로·다시 열면 홈, 없어진 그래프와 에이전트");
},
async 6(g){
  const p=await fx.page(390,844);await enter(p);await go(p,`#/g/${g.shop}/a/4`);await p.shows(HEAD,"design");
  await p.tap("#msg");await p.type("첫 줄\uE007둘째 줄");assert.equal(await p.value("#msg"),"첫 줄\n둘째 줄");
  await wait(200);assert.equal(await requests(g.shop,"첫 줄"),0);
  await p.reload();await p.shows(HEAD,"design");assert.equal(await p.value("#msg"),"첫 줄\n둘째 줄");
  // Up to five lines, then it scrolls inside.
  const height=()=>p.js(()=>document.querySelector("#msg").offsetHeight);
  const two=await height();await p.tap("#msg");await p.type("\uE007셋\uE007넷\uE007다섯");const five=await height();await p.type("\uE007여섯\uE007일곱");const seven=await height();
  assert.ok(two<five&&Math.abs(seven-five)<=2,`높이 ${two} ${five} ${seven}`);
  await p.close();
  const w=await fx.page(1200,800);await enter(w);await w.tap("#agents button","design");await w.shows("#nodeBar","design");await w.tap("#msg");await w.type("넓은 화면에서 Enter\uE007");
  await until("보내짐",async()=>await requests(g.shop,"넓은 화면에서 Enter")===1);await until("빈 칸",async()=>await w.value("#msg")==="");await w.close();
  ok(6,"휴대폰 화면의 Enter는 줄바꿈, 넓은 화면은 보내기, 새로고침해도 쓰던 글이 남음, 다섯 줄까지 커짐");
},
async 7(g){
  const p=await fx.page(390,844);await enter(p);await go(p,`#/g/${g.shop}/a/1`);await p.shows(HEAD,"head");
  await say(g.shop,1,"끊기 전 말");await p.shows("#log","끊기 전 말",20000);await until("끝",async()=>await status(g.shop,1)==="idle");
  const lines=()=>p.js(()=>log.entries.filter(e=>["UserIn","Assistant","ReplyOut","Error"].includes(e.kind)&&e.folded_into==null).map(e=>e.seq));
  await p.tap("#msg");await p.type("쓰던 글");
  // When the band said what, by the page itself: the backend may take a while to end.
  await p.js(()=>{window.said=[];const e=document.querySelector("#connBand"),see=()=>{const t=e.textContent;if(!said.length||said.at(-1)[1]!==t)said.push([Date.now(),t]);};see();new MutationObserver(see).observe(e,{childList:true,subtree:true,characterData:true});});
  await b.stop();const t0=Date.now();
  await p.shows("#connBand","다시 연결하는 중…",12000);
  assert.equal(await p.js(()=>document.querySelector("#send").disabled),true);
  await p.shot("390-끊김-첫-띠");
  await p.shows("#connBand","PC에 연결할 수 없어요",25000);const said=await p.js(()=>window.said),at=text=>said.find(([,t])=>t.includes(text))[0],full=at("PC에 연결할 수 없어요")-at("다시 연결하는 중…");
  assert.ok(full>13000&&full<18000,`띠가 바뀐 때 ${full}`);
  assert.match(await p.text("#log"),/끊기 전 말/);assert.equal(await p.value("#msg"),"쓰던 글");await p.type("!");assert.equal(await p.value("#msg"),"쓰던 글!");
  assert.deepEqual(await looks(p),[],"끊김 띠");await p.shot("390-끊김-띠");await p.size(320,640);assert.deepEqual(await looks(p),[],"끊김 띠 320");await p.shot("320-끊김-띠");await p.size(390,844);
  const gaps=proxy.api().filter(e=>e.at>=t0-100).map(e=>e.at).filter((t,i,a)=>!i||t-a[i-1]>300);console.log("  다시 하는 간격(초):",gaps.slice(1).map((t,i)=>((t-gaps[i])/1000).toFixed(1)).join(" "));
  // The button looks at once, not when the wait of up to 15 seconds is over.
  await until("막 다시 해 봄",async()=>Date.now()-proxy.api().at(-1).at<400,17000);const tries=proxy.api().length;await p.tap("#connBand button","다시 시도");await until("바로 조회",async()=>proxy.api().length>tries,1500);
  await b.start();await b.call("GET",`/api/g/${g.shop}/state`);await say(g.shop,1,"다시 켠 뒤 말");
  // 15 seconds after the last try, and a second try would come only after 30.
  const on=Date.now();await until("띠 없음",async()=>await p.text("#connBand")===null,20000).catch(e=>{throw new Error(e.message+" "+JSON.stringify(proxy.api().filter(e=>e.at>on-500).map(e=>[e.at-on,e.status,e.path])));});
  await p.shows("#log","다시 켠 뒤 말",20000);await until("끝",async()=>await status(g.shop,1)==="idle");await wait(5500);
  const seen=await lines(),there=(await b.call("GET",`/api/g/${g.shop}/node/1/log`)).entries.filter(e=>["UserIn","Assistant","ReplyOut","Error"].includes(e.kind)&&e.folded_into==null).map(e=>e.seq);
  assert.deepEqual(seen,there,"줄이 빠지거나 겹치지 않음");
  for(const words of ["끊기 전 말","다시 켠 뒤 말"])assert.equal(await p.js(words=>[...document.querySelectorAll("#log .p-me")].filter(e=>e.textContent===words).length,words),1,words);
  // Lost answers: pressed again, also on a new page, it is one request.
  const lost=async text=>{await p.js(()=>{const m=document.querySelector("#msg");m.value="";m.oninput();});await p.tap("#msg");await p.type(text);proxy.lose=/\/message$/;await p.tap("#send");await p.shows("#sendFail","보내지 못했어요. 다시 보내 주세요");assert.equal(await p.value("#msg"),text);};
  await lost("답을 잃은 말");await p.shot("390-보내지-못함");await until("이어짐",async()=>await p.text("#connBand")===null);await p.tap("#send");await until("보냄",async()=>await p.value("#msg")==="");assert.equal(await requests(g.shop,"답을 잃은 말"),1);
  await lost("새 페이지에서 다시");await p.reload();await p.shows(HEAD,"head");assert.equal(await p.value("#msg"),"새 페이지에서 다시");await p.tap("#send");await until("보냄",async()=>await p.value("#msg")==="");assert.equal(await requests(g.shop,"새 페이지에서 다시"),1);
  await lost("다시 켠 뒤에 누르기");await until("끝",async()=>await status(g.shop,1)==="idle");await b.stop();await b.start();await b.call("GET",`/api/g/${g.shop}/state`);
  await until("이어짐",async()=>await p.text("#connBand")===null,20000);const n=proxy.log.length;await p.tap("#send");await p.shows("#sendFail","이미 갔을 수 있어요. 대화를 확인해 주세요");
  assert.equal(proxy.api(n).filter(e=>e.path.endsWith("/message")).length,0);assert.equal(await p.value("#msg"),"다시 켠 뒤에 누르기");assert.deepEqual(await looks(p),[]);const end=()=>p.js(()=>{const l=document.querySelector("#log");return l.scrollHeight-l.scrollTop-l.clientHeight;});assert.ok(await end()<=2,"띠가 생겨도 맨 아래를 봄");
  // Looking above: nothing moves, and a dot on the way down says there is more.
  // Also when the room changes before the scroll event comes. Low enough that 40 is far from the end.
  assert.equal(await requests(g.shop,"다시 켠 뒤에 누르기"),1);await p.size(390,560);await wait(200);
  for(const what of ["band","composer","render"]){
    const top=await p.js(what=>{toBottom();const l=document.querySelector("#log"),m=document.querySelector("#msg"),was=m.value;l.scrollTop=40;
      if(what==="band"){fail({text:"띠"});fail(null);}else if(what==="composer"){m.value="가\n나\n다";growComposer();m.value=was;growComposer();}else render();return l.scrollTop;},what);
    await wait(100);assert.equal(top,40,what);assert.equal(await p.js(()=>document.querySelector("#log").scrollTop),40,what);
    await p.js(()=>toBottom());
  }
  await p.js(()=>{document.querySelector("#log").scrollTop=40;});await say(g.shop,1,"위를 볼 때 온 말");await until("새 글",()=>p.js(()=>log.came),20000);assert.equal(await p.js(()=>document.querySelector("#log").scrollTop),40);
  // The round button leads there once nothing is written in the box.
  await p.js(()=>{const m=document.querySelector("#msg");m.value="";m.oninput();});assert.deepEqual(await p.js(()=>[document.querySelector("#send").getAttribute("aria-label"),!!document.querySelector("#send .p-news")]),["맨 아래로",true]);await p.tap("#send");await wait(100);assert.ok(await end()<=2);await p.size(390,844);await wait(200);
  await p.shot("390-이미-갔을-수-있어요");
  await p.close();
  // The words of the other failures, side by side in time: each needs its 15 seconds.
  for(const [mode,text] of [["hang","PC에 연결할 수 없어요"],["502","PC에는 닿았는데 Wovi 백엔드가 꺼져 있어요. PC에서 Wovi를 열어 주세요"],["503html","PC에는 닿았는데 Wovi 백엔드가 꺼져 있어요"],["503json","백엔드를 종료하는 중이라 받지 못했어요"]]){
    // Time five times as fast; the page's own clock and timers go together.
    const q=await fx.page(390,844,"()=>{const set=setTimeout,t0=Date.now(),real=Date.now.bind(Date);Date.now=()=>t0+(real()-t0)*5;window.setTimeout=(f,ms)=>set(f,ms/5);}");
    await enter(q);await q.shows("#topbar","웹 상점");await q.shows("#page h1",/./);proxy.mode=mode;await q.shows("#connBand","다시 연결하는 중…");await q.shows("#connBand",text,20000);assert.match(await q.text("#topbar"),/웹 상점/);assert.ok(await q.text("#page h1"));
    proxy.mode="pass";await until("이어짐",async()=>await q.text("#connBand")===null,20000);await q.close();
  }
  ok(7,"끊김 글의 차례와 15초, 내용·쓰던 글이 남음, 다시 켜면 줄이 그대로, 답만 잃은 전송은 하나, 다시 켠 뒤에는 묻고, 응답 없음·502·503의 글");
},
async 8(g){
  await b.call("POST",`/api/g/${g.big}/open`,{});
  const p=await fx.page(390,844);await enter(p);await p.shows("#page h1",/./);
  let n=proxy.log.length;await go(p,`#/g/${g.big}/a/1`);await p.shows("#log","정리한 답");await wait(300);
  const first=proxy.api(n).reduce((s,e)=>s+e.bytes,0);measures["큰 그래프의 채팅을 처음 열 때"]=first;assert.ok(first<=300*1024,`처음 열 때 ${first}`);
  measures["에이전트 20개 brief"]=Buffer.byteLength(JSON.stringify(await b.call("GET",`/api/g/${g.big}/brief`)));
  measures["에이전트 20개 brief?node="]=Buffer.byteLength(JSON.stringify(await b.call("GET",`/api/g/${g.big}/brief?node=1`)));
  measures["전의 /api/state (큰 그래프)"]=Buffer.byteLength(JSON.stringify(await b.call("GET",`/api/g/${g.big}/state`)));
  const hide=on=>p.js(on=>{Object.defineProperty(document,"hidden",{configurable:true,get:()=>on});document.dispatchEvent(new Event("visibilitychange"));},on);
  await wait(200);await hide(true);await wait(300);n=proxy.log.length;await wait(11000);assert.equal(proxy.log.length-n,0,"숨긴 동안 요청 0번");
  await hide(false);await wait(1000);const back=proxy.api(n).length;assert.equal(back,1,`다시 보이면 1초 안에 한 번 (${back})`);
  await p.close();
  // Ten minutes of looks, one every 5 seconds, without the seconds between them.
  const q=await fx.page(390,844,"()=>{const set=setTimeout,t0=Date.now(),real=Date.now.bind(Date);window.setTimeout=(f,ms)=>set(f,ms===5000&&/look/.test(f.name||'')?20:ms);}");
  await enter(q);await go(q,`#/g/${g.big}/a/1`);await q.shows("#log","정리한 답");await wait(400);n=proxy.log.length;await until("조회 120번(5초마다 10분)",()=>proxy.log.length-n>=120,40000);
  const idle=proxy.api(n).slice(0,120);measures["가만히 둔 채팅 10분"]=idle.reduce((s,e)=>s+e.bytes,0);measures["  그동안의 조회 횟수"]=idle.length;
  assert.ok(idle.every(e=>e.path.includes("/brief")));assert.ok(measures["가만히 둔 채팅 10분"]<=20*1024);await q.close();
  // Older lines: what is read stays in place.
  const r=await fx.page(390,844);await enter(r);await go(r,`#/g/${g.big}/a/1`);await r.shows("#log","정리한 답");
  const place=()=>r.js(()=>{const l=document.querySelector("#log"),e=[...l.querySelectorAll("[data-seq]")].find(e=>e.getBoundingClientRect().bottom>l.getBoundingClientRect().top+60);return [e.dataset.seq,Math.round(e.getBoundingClientRect().top)];});
  await r.js(()=>{document.querySelector("#log").scrollTop=0;});await wait(100);const before=await place();const count=await r.js(()=>document.querySelectorAll("#log>*").length);
  await r.js(()=>document.querySelector("#log button.older").click());await until("앞의 줄",async()=>await r.js(()=>document.querySelectorAll("#log>*").length)>count);
  const after=await r.js(seq=>Math.round(document.querySelector(`#log [data-seq="${seq}"]`).getBoundingClientRect().top),before[0]);assert.ok(Math.abs(after-before[1])<=60,`보던 자리 ${before[1]} → ${after}`);
  // Turned, and with the keyboard: what is read stays at the top, and the end at the end.
  const edge=q=>q.js(()=>{const l=document.querySelector("#log"),t=l.getBoundingClientRect().top,e=[...l.children].find(e=>e.getBoundingClientRect().bottom>t),b=e.getBoundingClientRect();return [e.dataset.seq||e.innerText.slice(0,40),b.top>=t?0:Math.round((t-b.top)/b.height*100)];});
  const left=q=>q.js(()=>{const l=document.querySelector("#log");return Math.round(l.scrollHeight-l.scrollTop-l.clientHeight);});
  const near=(a,b,what)=>assert.ok(a[0]===b[0]&&Math.abs(a[1]-b[1])<=8,`${what}: ${a} → ${b}`);
  const half=async q=>{await q.js(()=>{const l=document.querySelector("#log");l.scrollTop=(l.scrollHeight-l.clientHeight)/2;});await wait(150);assert.ok(await left(q)>300);return edge(q);};
  const read=await half(r);
  for(const [w,h] of [[844,390],[390,844],[320,568],[1200,800],[390,844]]){await r.size(w,h);await wait(400);near(read,await edge(r),`돌린 뒤 ${w}×${h}`);assert.equal(await r.text("#newLines"),null);}
  assert.equal(await r.js(()=>{const l=document.querySelector("#log");toBottom();l.scrollTop-=400;const at=l.scrollTop;fitKeyboard();return l.scrollTop-at;}),0,"키보드가 뜰 때 올린 자리");
  await r.js(()=>toBottom());for(const [w,h] of [[844,390],[390,844]]){await r.size(w,h);await wait(400);assert.ok(await left(r)<=2,`끝을 보다가 ${w}×${h}`);}
  await r.close();
  // The wide page: its size changes while another tab is shown.
  const v=await fx.page(1200,800);await enter(v);await v.js(id=>{location.hash=`#/g/${id}/a/1`;},g.big);await v.shows("#log","정리한 답");await wait(300);
  const tall=()=>v.js(()=>document.querySelector("#msg").offsetHeight),away=async(w,h)=>{await v.tap(".tab","타임라인");await wait(150);await v.size(w,h);await wait(150);await v.tap(".tab","로그");await wait(300);};
  const empty=await tall();await away(1150,800);assert.equal(await tall(),empty,"빈 입력 칸");assert.ok(await left(v)<=2,"폭이 바뀌고 돌아온 끝");
  await away(1150,600);assert.ok(await left(v)<=2,"낮아지고 돌아온 끝");await away(1150,800);assert.ok(await left(v)<=2,"높아지고 돌아온 끝");
  await v.js(()=>{const m=document.querySelector("#msg");m.value="가\n나\n다\n라";m.oninput();});const four=await tall();assert.ok(four>empty+40);await away(1200,800);assert.equal(await tall(),four,"넉 줄 쓴 입력 칸");
  const mid=await half(v);await away(1200,700);near(mid,await edge(v),"낮아지고 돌아온 자리");await away(1000,800);near(mid,await edge(v),"좁아지고 돌아온 자리");assert.equal(await tall(),four);
  await v.close();
  ok(8,"숨기면 0번, 보이면 한 번, 가만히 둔 10분·처음 열 때의 크기, 이전 내용 보기·돌리기·키보드·다른 탭에서 바뀐 크기에도 보던 자리와 입력 칸을 지킴");
},
async 9(g){
  const p=await fx.page(390,844);await enter(p);await p.shows("#talkGo",/./);
  const who=()=>sheet(p,".p-whom","다른 에이전트"),order=()=>p.js(()=>[...document.querySelectorAll("#sheet .p-pal .p-b")].map(e=>e.textContent));
  // The last of them works, as nobody here asked it to: its line says so, and none moves.
  await say(g.shop,1,"천천히 4 해 주세요");await until("head가 상대",async()=>/head/.test(await p.text("#talkGo")),20000);await until("끝",async()=>await status(g.shop,1)==="idle",20000);await p.shows("#page","다 했어요",20000);
  await who();const was=await order();assert.equal(was.length,5);assert.equal(was[0],"head");
  await say(g.shop,1,"천천히 16 해 주세요");await p.shows("#sheet .p-pal","일하는 중",20000);
  assert.deepEqual(await order(),was);await p.shot("390-에이전트-실행-중");await until("쉼",async()=>/일했어요/.test(await p.text("#sheet .p-pal")),20000);assert.deepEqual(await order(),was);await shut(p);
  // Whom one spoke to last is at the top when it is opened again.
  const last=was.at(-1),ids=(await b.call("GET",`/api/g/${g.shop}/brief`)).nodes;await say(g.shop,ids.find(n=>n.name===last).id,"해 주세요");
  await until("새 상대",async()=>(await p.text("#talkGo")).includes(last),20000);await who();assert.equal((await order())[0],last);
  // The archived ones are at the end of the graph, folded, and can still be read.
  assert.ok(!(await p.text("#sheet")).includes("옛 담당"));await p.type("\uE00C");await p.tap("[data-to=map]");await p.shows("#page .p-spot","head");assert.ok(!(await p.text("#page")).includes("옛 담당"));
  await p.tap("#page .p-rest","보관한 에이전트 1명");await p.tap("#page .p-pal","옛 담당");await p.shows(HEAD,"옛 담당");await reach(p,`#/g/${g.shop}/a/6`);await p.close();
  ok(9,"말할 상대 창에서 상태가 바뀌어도 줄 순서가 그대로, 다시 열면 요즘 말한 이가 위, 보관은 접힘");
},
async 11(g){
  const p=await fx.page(390,844);await enter(p);
  const at=`#/g/${g.shop}`,{id}=await asks(g.shop,3);
  const words=async where=>assert.doesNotMatch(await p.js(()=>[...document.querySelectorAll("button,select,input,textarea")].filter(e=>e.getClientRects().length).map(e=>e.innerText||e.placeholder||e.id).join("|")),/터미널|세션 초기화|보관(\||$)|복원|추가|버리기|로그 지우기|설정|설치|명령(?! 실행 중)/,where);
  for(const hash of [at,`${at}/q/${id}`,at+"/map",at+"/requests",at+"/a/2"]){await go(p,hash);await wait(400);await words(hash);}
  await sheet(p,"#moreGo","실행 환경");await words("채팅의 ⋯");await shut(p);await go(p,at);
  for(const [press,text] of [[".p-where","쉬는 그래프"],[".p-whom","다른 에이전트"],["#moreGo",/Wovi \d/]]){await sheet(p,press,text);await words(press);await shut(p);}
  // Stop, with its question: no and yes.
  await go(p,at+"/a/2");await say(g.shop,2,"천천히 40 해 주세요");await p.shows("#log .p-alone","",20000);await stop(p);await p.shows("#sheet","dev의 일을 중지할까요?");await p.shows("#sheet .p-given","천천히 40 해 주세요");await p.shows("#sheet","기다리던 메시지도 사라져요. 지금까지 한 것은 남아요.");assert.deepEqual(await looks(p),[]);await p.shot("390-중지-확인");
  let n=proxy.log.length;await p.type("\uE00C");await until("닫힘",async()=>await p.text("#sheet")===null);await stop(p);await p.tap("#sheet button","계속하기");await until("닫힘",async()=>await p.text("#sheet")===null);await wait(200);await reach(p,at+"/a/2");assert.equal(proxy.api(n).filter(e=>e.method==="POST").length,0);
  // A message that waits, and its cancel.
  await p.tap("#msg");await p.type("기다리는 내 말");await p.tap("#send");await p.shows("#queue","내 메시지 1개가 기다려요 ▸",20000);await p.tap("#queue button.group");await p.shows("#queue","기다리는 내 말");assert.deepEqual(await looks(p),[]);await p.shot("390-기다리는-메시지");
  await p.tap("#queue .row button","취소");await until("줄 없음",async()=>await p.text("#queue")===null);
  await stop(p);await p.tap("#sheet .p-big","중지");await until("멈춤",async()=>await status(g.shop,2)!=="running");
  // The same from the line of what it does.
  await sheet(p,"#moreGo","실행 환경");await until("멈출 것이 없음",async()=>!/하던 일 중지/.test(await p.text("#sheet")),20000);await shut(p);await say(g.shop,2,"천천히 40 해 주세요");await p.shows("#log .p-alone","중지",20000);await p.tap("#log .p-alone button","중지");await p.shows("#sheet","dev의 일을 중지할까요?");await p.tap("#sheet .p-big","중지");await until("멈춤",async()=>await status(g.shop,2)!=="running");
  await p.tap("#backGo");await reach(p,at);await say(g.shop,2,"천천히 40 해 주세요");await p.shows("#page","dev · 명령 실행 중",20000);await p.tap("#moreGo");await p.tap("#sheet .p-line","모두 중지");await p.shows("#sheet","이 그래프의 에이전트를 모두 중지할까요?");await p.shows("#sheet","기다리던 메시지도 사라져요");n=proxy.log.length;await p.tap("#sheet .p-big","모두 중지");
  await until("모두 멈춤",async()=>await status(g.shop,2)!=="running");
  assert.equal(proxy.api(n).filter(e=>e.method==="POST").length,1);
  // Not opened: nothing but the button opens it, and there is nobody to speak to.
  await go(p,`#/g/${g.rest}/a/1`);await p.shows("#page","아직 열지 않은 그래프예요");assert.equal(await p.text("#composer"),null);
  await go(p,at);await p.tap(".p-where");await p.shows("#sheet","아직 열지 않음");await p.tap("#sheet .p-line","쉬는 그래프");await reach(p,`#/g/${g.rest}`);await p.shows("#page","아직 열지 않은 그래프예요");await p.shows("#page","열면 남은 작업이 이어져요");await p.shows("#bottom","그래프");assert.equal(await p.text("#talkGo"),null);assert.deepEqual(await looks(p),[]);await p.shot("390-열지-않은-그래프");
  await p.reload();await p.shows("#page","아직 열지 않은 그래프예요");await p.open("about:blank");await p.open(home());await p.shows("#page","아직 열지 않은");assert.equal((await b.call("GET","/api/graphs")).status[g.rest],undefined);
  await p.tap("#page .p-big","열기");await p.shows("#page","다 했어요",12000);await p.shows("#talkGo","worker에게 말하기");await go(p,`#/g/${g.rest}/a/1`);await p.shows("#log","다 했어요");await p.close();
  // The wide page: its four tabs.
  const w=await fx.page(1200,800);await enter(w);await w.shows("#agents","head");
  await w.tap(".tab","타임라인");await w.shows("#timeline","응답함");await w.shot("넓은-화면-타임라인");
  await w.tap(".tab","터미널");await w.tap("#cmd");await w.type("echo wide-$((40+2))\uE007");await w.shows("#term","wide-42",20000);
  await w.tap(".tab","질문");await w.shows("#questions",/질문|확인할 것이 없어요/);
  await w.tap("#agents button","qa");await w.shows("#nodeBar","세션 초기화");assert.match(await w.text("#stopAll"),/모두 중지/);
  await w.js(id=>{const s=document.querySelector("#graphPick");s.value=id;s.dispatchEvent(new Event("change"));},g.rest);await w.shows("#agents","worker");
  await w.js(id=>{const s=document.querySelector("#graphPick");s.value=id;s.dispatchEvent(new Event("change"));},g.shop);await w.shows("#agents","qa");
  await w.js(()=>{document.querySelector("#newName").value="새 담당";});await w.tap("#addAgent");await w.shows("#nodeBar","새 담당");
  await w.close();
  ok(11,"뺀 것이 없음, 중지·모두 중지는 확인을 거침, 내 메시지 취소, 열지 않은 그래프는 [열기]로만, 넓은 화면의 네 탭·그래프 고르기·추가");
},
};

let failed=0;
const t0=Date.now();
try{
  await Promise.all([b.start(),proxy.start(),fx.start()]);
  console.log(`  준비 ${Date.now()-t0}`);const g=await makeGraphs();
  for(const [n,run] of Object.entries(parts)){
    if(only&&!only.includes(n))continue;
    const at=Date.now();
    try{await run(g);console.log(`  ${((Date.now()-at)/1000).toFixed(0)}초`);}catch(e){failed++;console.log(`기준 ${n} ✗ ${e.stack}`);proxy.mode="pass";proxy.lose=null;if(!b.child)await b.start();}
  }
  if(fx.errors.length){failed++;console.log("페이지 오류:",[...new Set(fx.errors)].slice(0,8));}
}catch(e){failed++;console.log("준비 실패",e.stack);}
finally{
  const e0=Date.now();await Promise.all([b.stop().then(()=>console.log("  백엔드 끝",Date.now()-e0)),fx.stop().catch(()=>{}).then(()=>console.log("  Firefox 끝",Date.now()-e0)),proxy.stop()]);
  if(!failed)fs.rmSync(b.dir,{recursive:true,force:true});else console.log("백엔드의 폴더:",b.dir);
}
for(const [k,v] of Object.entries(measures))console.log(`${k}: ${v.toLocaleString("en")}${k.includes("횟수")?"번":"바이트"}`);
console.log(`${((Date.now()-t0)/1000).toFixed(0)}초, 실패 ${failed}`);
process.exit(failed?1:0);
