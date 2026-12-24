// The `자(PC)` criteria 5 to 7 of docs/phone-screens-spec.md 12.6, on this PC's Firefox, with a backend
// of its own, its real port for phones, and a stand-in for Tailscale (fakebin):
//   cargo build --no-default-features && node scripts/console-check/flow.mjs target/debug/ai-graph [part,…]
// Pictures: ~/.cache/$SHOTS, else ~/.cache/wovi-phone2-shots.
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
process.env.SHOTS||="wovi-phone2-shots";
const {Backend,Browser,until,wait}=await import("./world.mjs");
const {Front,RealPort}=await import("./phoneport.mjs");
const [bin,names]=process.argv.slice(2),only=names?names.split(","):null;
const PATH="/api/drawing/flow";
const count=(n,f)=>Array.from({length:n},(_,i)=>f(i)).join("");
const CHARTS={
  "위에서-아래":'flowchart TD\n a("결제하기") --> b["창고에 남은 물건 확인"]\n b --> c{"남아 있나요?"}\n c -->|"예"| d["포장하기"]\n c -->|"아니요"| e["손님께 알리기"]\n e -.-> f["들어오면 다시 알리기"]\n d --> g("보내기")',
  "가로로-아홉":"flowchart LR\n"+["주문 받기","재고 확인","결제 확인","포장","송장 붙이기","택배 넘기기","배송 알림","후기 부탁"].map((t,i)=>`n${i}["${t}"] --> n${i+1}`).join("\n"),
  "일곱-갈래":'flowchart TD\n a["총괄"]\n'+count(7,i=>`a --> w${i}["담당 ${i}: 자료 모으기"]\nw${i} --> z["정리"]\n`),
  "가장-큼":"flowchart TD\n"+count(40,i=>`n${i}["맡은 일 ${i} 정리하고 넘기기"]\n`)+count(80,i=>`n${i%39} -->|"조건 ${i}"| n${Math.min(i%39+1+Math.floor(i/39)*3,39)}\n`),
  "글자-그대로":'flowchart TD\n a["<b>굵게</b> <img src=x onerror=alert(1)>"] -->|"javascript:alert(1)"| b{"한\u202e글\u200b </text><script>alert(2)</script>"}\n b <--> c("WWWWWWWWMMMMMM@@@@%%%% 👩‍👩‍👧 ✅→① é")\n c --- d["첫 줄<br/>둘째 줄은 조금 더 길어요"]\n d -.->|"다시"| a',
};
const NAMES=Object.keys(CHARTS),fence=c=>"```mermaid\n"+c+"\n```";
const para=n=>count(n,i=>`${i+1}째 문단이에요. 보던 글이 움직이지 않는지 보려고 조금 길게 적어 둔 글이에요. 줄이 두세 번 바뀔 만큼 적어요.\n\n`);
const TEXTS=[...NAMES.map(n=>`주문은 결제가 끝나면 창고로 넘어가요.\n\n${fence(CHARTS[n])}\n\n사진의 단추는 바탕과 색이 비슷해서 안 보여요. 더 진한 색으로 바꿀게요.`),
  // Something to read on both sides of it.
  `${para(8)}${fence(CHARTS["위에서-아래"])}\n\n${para(30)}끝이에요.`,
  // Something to read, and it at the end.
  `${para(8)}${fence(CHARTS["위에서-아래"].replaceAll("결제","계산"))}`,
  `그릴 수 없어요.\n\n${fence('flowchart TD\n a["하나"]\n a["둘"]')}\n\n다른 그림은 코드예요.\n\n${fence("sequenceDiagram\n A->>B: 안녕")}`];
const LATE=NAMES.length+1,END=LATE+1,WRONG=END+1;
const b=new Backend(bin),fx=new Browser();fx.kind="window";
const agent=id=>({id,name:`agent-${id}`,x:id*300,y:0,group:null,runtime:"ClaudeCli",description:"",system_prompt:""});
const logs=Object.fromEntries(TEXTS.map((text,i)=>[i+1,[{time:"14:20:31",ms:Date.now()-6e4,kind:"UserIn",text:"주문은 어떤 순서로 처리돼?",seq:0,turn_id:1,req_id:1},{time:"14:21:09",ms:Date.now()-2e4,kind:"Assistant",text,seq:1,turn_id:1},{time:"14:21:09",ms:Date.now()-2e4,kind:"System",text:"턴 종료 · Opus 5.6 · 비용 $0.01",seq:2,turn_id:1}]]));
const project={graph:{workspace:b.dir+"/work",nodes:TEXTS.map((_,i)=>agent(i+1)),groups:[],edges:[]},logs,next_seq:Object.fromEntries(TEXTS.map((_,i)=>[i+1,3]))};
let graph,port;
const fronts=[],violations=[];
let pairing=Promise.resolve();
// A phone of its own, with a way to the port of its own.
async function phone(width,height){
  const front=new Front(port);await front.start();fronts.push(front);
  const p=await fx.page(width,height,`()=>{window.broken=[];document.addEventListener("securitypolicyviolation",e=>window.broken.push(e.violatedDirective+" "+e.blockedURI));}`);
  const before=pairing;let done;pairing=new Promise(r=>done=r);await before;
  try{const {code}=await b.call("POST","/api/phone/code",{});await p.open(`${front.url}#pair=${code}`);await p.tap("#pairGo");await until("연결됨",()=>p.js(()=>!!localStorage.getItem("wovi.device")&&online()&&S.graphs!==null));}finally{done();}
  p.front=front;p.asked=since=>front.log.slice(since||0).filter(e=>e.path===PATH);
  p.to=async id=>{await p.js(h=>{location.hash=h;},`#/g/${graph}/a/${id}`);await p.shows("#topbar",`agent-${id}`);await p.shows("#log",/./);};
  p.drawn=()=>until("그림",()=>p.js(()=>!!document.querySelector("#log .flow svg")));
  const close=p.close.bind(p);p.close=async()=>{violations.push(...await p.js(()=>window.broken));await close();};
  return p;
}
const settle=p=>p.js(()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r))));
// What a picture may not do, wherever it is.
const wrong=p=>p.js(()=>{
  const bad=[],log=document.querySelector("#log");
  if(document.scrollingElement.scrollWidth>innerWidth)bad.push("the page is wider than the screen");
  if(log.scrollWidth>log.clientWidth)bad.push("the log goes sideways");
  for(const card of document.querySelectorAll("#log .flow")){
    const c=card.getBoundingClientRect(),wide=card.querySelector(".flow-wide"),svg=card.querySelector("svg");
    if(c.left<0||c.right>innerWidth)bad.push("the card sticks out");
    const w=wide.getBoundingClientRect();if(w.left<c.left||w.right>c.right)bad.push("the picture sticks out of its card");
    const s=svg.getBoundingClientRect();if(s.width>w.width+1&&wide.scrollWidth<=wide.clientWidth)bad.push("it doesn't go sideways");
    if(s.width<w.width&&Math.abs((s.left-w.left)-(w.right-s.right))>1.5)bad.push("not in the middle");
    for(const b of card.querySelectorAll("button")){const r=b.getBoundingClientRect();if(r.height<43.9||r.width<43.9)bad.push(`small ${r.width}×${r.height} ${b.textContent}`);}
  }
  return bad;
});
// The texts against what is around them, in the picture's own numbers.
const tight=(p,sel="#log .flow svg")=>p.js(sel=>{
  const bad=[],svg=document.querySelector(sel);let pressed=0,small=0,cut=0,all=0;
  const shapes=[...svg.querySelectorAll(".box,.diamond,.behind")].map(e=>({e,r:e.getBBox()}));
  for(const t of svg.querySelectorAll("text")){
    all++;const w=t.getComputedTextLength(),r=t.getBBox(),x=r.x+r.width/2,y=+t.getAttribute("y")-4.8;
    if(t.hasAttribute("textLength"))pressed++;if(t.style.fontSize)small++;if(t.textContent.endsWith("…"))cut++;
    if(parseFloat(getComputedStyle(t).fontSize)<10.5)bad.push("too small: "+t.textContent);
    const s=shapes.find(({r})=>x>=r.x&&x<=r.x+r.width&&y>=r.y&&y<=r.y+r.height);
    if(!s){bad.push("in no box: "+t.textContent);continue;}
    const half=Math.abs(y-s.r.y-s.r.height/2)+4,room=s.e.matches(".diamond")?s.r.width*(1-2*half/s.r.height):s.r.width-(s.e.matches(".box")?4:0);
    if(w>room+1)bad.push(`${w.toFixed(1)} > ${room.toFixed(1)}: ${t.textContent}`);
  }
  return {bad,pressed,small,cut,all};
},sel);
const ok=(n,what)=>console.log(`12.6.${n} ✓ ${what}`);

const parts={
async sizes(){
  const pages=await Promise.all([[320,640],[390,844]].map(s=>phone(...s)));
  await Promise.all(pages.map(async(p,k)=>{
    const w=[320,390][k];
    for(const [i,name] of NAMES.entries()){
      const from=p.front.log.length;await p.to(i+1);await p.drawn();await settle(p);
      assert.deepEqual(await wrong(p),[],`${w} ${name}`);
      const t=await tight(p);assert.deepEqual(t.bad,[],`${w} ${name}`);assert.equal(t.cut,0,`${w} ${name}`);
      assert.equal(p.asked(from).length,1);
      await p.js(()=>{document.querySelector("#log .flow").scrollIntoView({block:"start"});});await settle(p);await p.shot(`순서도-${w}-${name}`);
      const big=await p.js(()=>{const w=document.querySelector(".flow-wide");return w.scrollWidth-w.clientWidth;});
      assert.equal(big>1,name==="가장-큼"||name==="일곱-갈래"&&w===320&&big>1,`${w} ${name} ${big}`);
      if(name==="가장-큼"){
        const at=await p.js(()=>{const w=document.querySelector(".flow-wide"),l=document.querySelector("#log");w.scrollLeft=200;return [w.scrollLeft,l.scrollLeft,scrollX,w.className];});await settle(p);
        assert.deepEqual(at.slice(0,3),[200,0,0]);assert.ok(await p.js(()=>document.querySelector(".flow-wide").matches(".before.after")));await p.shot(`순서도-${w}-가장-큼-옆으로`);
      }
    }
    // As written, and nothing of it did anything.
    await p.to(5);await p.drawn();
    const said=await p.js(()=>[...document.querySelectorAll("#log .flow text")].map(t=>t.textContent).join(" "));
    for(const word of ["<b>굵게</b>","<img src=x","onerror=alert(1)>","javascript:alert(1)","한글","</text><script>alert(2)</script>"])assert.ok(said.replace(/ /g,"").includes(word.replace(/ /g,"")),`${word} / ${said}`);
    assert.equal(await p.js(()=>document.querySelectorAll("#log .md img,#log .md script,#log .md a,#log .md b").length),0);
    // The source, as it was written.
    await p.tap("#log .flow .more","원문 보기");await p.shows("#log .flow pre","javascript:alert(1)");await p.js(()=>{document.querySelector("#log .flow pre").scrollIntoView({block:"center"});});await settle(p);assert.deepEqual(await wrong(p),[]);await p.shot(`순서도-${w}-원문`);
    await p.close();
  }));
  ok(6,"320·390에서 다섯 가지 모두 카드 안, 큰 것은 카드 안에서만 옆으로");
  ok(5,"태그, javascript:, 숨은 문자가 든 글은 글자 그대로");
},
async font(){
  const p=await phone(320,640);
  // Every letter 1.4 times as wide, whatever its size.
  await p.js(()=>{const s=document.createElement("style");s.textContent='@font-face{font-family:Wide;src:local("Noto Sans CJK KR"),local("NotoSansCJKkr-Regular"),local("Noto Sans CJK JP");size-adjust:140%}svg text{font-family:Wide!important}';document.head.append(s);});
  const plain=await p.js(async()=>{const m=f=>{const c=document.createElement("canvas").getContext("2d");c.font="100px "+f;return c.measureText("창고에 남은 물건").width;};await document.fonts.load("13px Wide","가");return [m("Wide"),m('"Noto Sans CJK KR"')];});
  assert.ok(plain[0]>plain[1]*1.35,`넓은 글꼴 ${plain}`);
  const seen=[];
  for(const [i,name] of NAMES.entries()){
    await p.to(i+1);await p.drawn();await settle(p);const t=await tight(p);assert.deepEqual(t.bad,[],name);seen.push(t);
    assert.deepEqual(await wrong(p),[]);await p.js(()=>{document.querySelector("#log .flow").scrollIntoView({block:"start"});});await settle(p);await p.shot(`순서도-320-넓은-글꼴-${name}`);
  }
  assert.ok(seen.some(t=>t.pressed)&&seen.some(t=>t.small),JSON.stringify(seen));
  // Far too wide: cut, and still inside. The whole of it is in the picture's name.
  await p.js(()=>{const s=document.createElement("style");s.textContent='@font-face{font-family:Wider;src:local("Noto Sans CJK KR"),local("NotoSansCJKkr-Regular"),local("Noto Sans CJK JP");size-adjust:230%}svg text{font-family:Wider!important}';document.head.append(s);return document.fonts.load("13px Wider","가").then(()=>1);});
  await p.to(1);await p.drawn();await settle(p);const wider=await tight(p);assert.deepEqual(wider.bad,[]);assert.ok(wider.cut>0,JSON.stringify(wider));
  assert.match(await p.js(()=>document.querySelector("#log .flow svg").getAttribute("aria-label")),/결제하기에서 창고에 남은 물건 확인으로/);await p.shot("순서도-320-끊은-글");
  // And as large as can be.
  await p.to(1);await p.drawn();await p.tap("#log .flow .more","크게 보기");await p.shows(".flow-big","100%");assert.deepEqual((await tight(p,".flow-big svg")).bad,[]);
  await p.close();ok(5,`1.4배 넓은 글꼴: 글이 모두 상자 안(좁힘 ${seen.reduce((n,t)=>n+t.pressed,0)}, 줄임 ${seen.reduce((n,t)=>n+t.small,0)}, 끊음 ${seen.reduce((n,t)=>n+t.cut,0)} / ${seen.reduce((n,t)=>n+t.all,0)})`);
},
async late(){
  await Promise.all([[320,640],[390,844]].map(async([w,h])=>{
    const p=await phone(w,h);let hold=null;
    p.front.meddle=q=>q.url===PATH?hold:null;
    // The end of the log, followed: it stays the end.
    hold=2500;await p.to(END);await p.shows("#log","그리는 중…");await p.shot(`순서도-${w}-받는-중`);await p.drawn();await settle(p);
    const end=await p.js(()=>{const l=document.querySelector("#log");return l.scrollHeight-l.clientHeight-l.scrollTop;});assert.ok(end<=1,`${w}: 끝에서 ${end}`);
    // Far from it nothing is asked for; near it is, and the line at the top doesn't move.
    const from=p.front.log.length;await p.to(LATE);await p.shows("#log","끝이에요");await wait(300);assert.equal(p.asked(from).length,0,"멀리 있을 때");
    const top=()=>p.js(()=>{const l=document.querySelector("#log"),e=[...l.querySelectorAll(".md>.txt")].find(e=>e.textContent.startsWith("3째")&&e.previousSibling.textContent.startsWith("2째")&&e.compareDocumentPosition(l.querySelector(".flow-slot"))&2);return e.getBoundingClientRect().top-l.getBoundingClientRect().top;});
    await p.js(()=>{const l=document.querySelector("#log"),e=[...l.querySelectorAll(".md>.txt")].filter(e=>e.textContent.startsWith("3째")).pop();l.scrollTop+=e.getBoundingClientRect().top-l.getBoundingClientRect().top+7;});await settle(p);
    const was=await top();assert.ok(Math.abs(was+7)<=1,String(was));
    await until("부름",()=>p.asked(from).length===1||p.js(()=>flows.busy===1));
    assert.equal(await p.js(()=>!!document.querySelector("#log .flow svg")),false);
    await p.drawn();await settle(p);const now=await top();assert.ok(Math.abs(now-was)<=1,`${w}: ${was} → ${now}`);
    // Back later it is there at once, in the same place.
    const at=await p.js(()=>document.querySelector("#log").scrollTop),n=p.front.log.length;await p.js(()=>goToPeer(1));await p.shows("#topbar","agent-1");await p.drawn();await p.history(-1);await p.shows("#topbar",`agent-${LATE}`);await settle(p);
    assert.equal(p.asked(n).length,0,"아는 그림은 다시 부르지 않음");const again=await p.js(()=>document.querySelector("#log").scrollTop);assert.ok(Math.abs(again-at)<=2,`${w}: ${at} → ${again}`);assert.ok(await p.js(()=>!!document.querySelector("#log .flow svg")));
    // Turned: asked for anew.
    hold=null;await p.js(()=>{document.querySelector("#log .flow").scrollIntoView({block:"center"});});await settle(p);const t=p.front.log.length;
    await p.size(h,w);await until("다시 부름",()=>p.asked(t).length===1);await wait(200);assert.deepEqual(await wrong(p),[]);if(w===390)await p.shot("순서도-844-가로로");
    await p.close();
  }));
  ok(6,"늦게 온 그림이 보던 줄과 끝을 움직이지 않음, 멀면 부르지 않음, 돌리면 다시 부름");
},
async without(){
  const p=await phone(390,844);let how=null;p.front.meddle=q=>q.url===PATH?how:null;
  const source=async()=>{assert.equal(await p.js(()=>!!document.querySelector("#log .flow svg")),false);await p.tap("#log .flow-slot .more","원문 보기");await p.shows("#log .flow-slot pre","flowchart ");};
  const again=()=>p.js(()=>[...document.querySelectorAll("#log .flow-slot button")].some(b=>b.textContent==="다시 시도"));
  let id=1;
  for(const [what,answer] of [["404",[404,{error:"찾을 수 없어요",code:"missing"}]],["403",[403,{error:"휴대폰에서는 할 수 없어요",code:"not_allowed"}]]]){
    how=answer;const from=p.front.log.length;await p.to(id++);await until("부름",()=>p.asked(from).length===1);await wait(600);await source();assert.equal(await again(),false,what);await p.shot(`순서도-390-옛-백엔드-${what}`);
  }
  how="cut";await p.to(id++);await p.shows("#log","그림을 받지 못했어요");await p.shot("순서도-390-끊김");await source();assert.ok(await again());
  how=null;await until("다시 닿음",()=>p.js(()=>online()));await p.tap("#log .flow-slot button","다시 시도");await p.drawn();
  // What can't be drawn, by the real backend.
  await p.to(WRONG);await p.shows("#log",/3번째 줄: 같은 id/);await p.shows("#log","A->>B: 안녕");await p.js(()=>{document.querySelector("#log .flow-slot").scrollIntoView({block:"center"});});await settle(p);await p.shot("순서도-390-그릴-수-없음");
  const n=p.front.log.length;await p.to(1);await p.to(WRONG);await wait(400);assert.equal(p.asked(n).filter(e=>e).length<=1,true);
  await p.close();ok(7,"404, 403, 끊김에서 원문이 보이고, 앞의 둘에는 다시 시도가 없음. 422는 까닭과 원문");
},
async big(){
  const p=await phone(390,844);await p.to(LATE);await until("자리",()=>p.js(()=>!!document.querySelector("#log .flow-slot")));await p.js(()=>{document.querySelector("#log .flow-slot").scrollIntoView({block:"center"});});await p.drawn();await p.js(()=>{document.querySelector("#log .flow-foot").scrollIntoView({block:"center"});});await settle(p);
  const at=()=>p.js(()=>[document.querySelector("#log").scrollTop,location.hash]),was=await at(),open=()=>p.js(()=>!!document.querySelector(".flow-big[open]"));
  const show=async()=>{await p.tap("#log .flow .more","크게 보기");await until("크게",open);};
  // The phone's own back, `×` and Esc, each back to where one was, and none of them twice.
  const shut={"뒤로":()=>p.history(-1),"×":()=>p.tap(".flow-bar button","×"),"Esc":()=>p.b.send("input.performActions",{context:p.context,actions:[{type:"key",id:"k",actions:[{type:"keyDown",value:"\uE00C"},{type:"keyUp",value:"\uE00C"}]}]})};
  for(const [name,close] of Object.entries(shut)){await show();const n=await p.js(()=>history.length);await close();await until(name,async()=>!await open());await wait(200);assert.deepEqual(await at(),was,name);assert.equal(await p.js(()=>!!(history.state&&history.state.sheet)),false,name);assert.equal(await p.js(()=>history.length),n);}
  // The address of a code, typed in while it is open, is heard all the same.
  const other=await phone(320,640);await other.to(1);await other.drawn();await other.tap("#log .flow .more","크게 보기");await other.shows(".flow-big","100%");
  await other.js(()=>{location.hash="#pair=K7QM3XWD";});await until("연결 화면",()=>other.js(()=>connect.on&&!!connect.code&&!location.hash.includes("pair")&&!document.querySelector(".flow-big[open]")));await other.close();
  await p.to(4);await p.drawn();await show();
  const view=()=>p.js(()=>{const r=document.querySelector(".flow-room");return [r.clientWidth,r.clientHeight,r.scrollWidth,r.scrollHeight,document.querySelector(".flow-size").textContent];});
  let v=await view();assert.ok(v[2]>v[0]&&v[3]>v[1]&&v[4]==="100%",v.join());await p.shot("순서도-390-크게");
  assert.deepEqual(await p.js(()=>[...document.querySelectorAll(".flow-bar button")].map(b=>{const r=b.getBoundingClientRect();return r.width>=44&&r.height>=44&&r.right<=innerWidth;})),[true,true,true]);
  const middle=()=>p.js(()=>{const r=document.querySelector(".flow-room"),s=r.querySelector("svg").getBoundingClientRect(),q=r.getBoundingClientRect();return [(q.left+q.width/2-s.left)/s.width,(q.top+q.height/2-s.top)/s.height];});
  await p.js(()=>{const r=document.querySelector(".flow-room");r.scrollTop=1500;r.scrollLeft=600;});const m=await middle();
  for(const want of ["125%","150%","200%"]){await p.tap(".flow-bar button","＋");await p.shows(".flow-size",want);}
  const k=await middle();assert.ok(Math.abs(k[0]-m[0])<.02&&Math.abs(k[1]-m[1])<.02,`${m} → ${k}`);
  assert.equal(await p.js(()=>document.querySelectorAll(".flow-bar button")[1].disabled),true);
  for(const want of ["150%","125%","100%","75%","50%"]){await p.tap(".flow-bar button","－");await p.shows(".flow-size",want);}
  await p.shot("순서도-390-크게-작게");
  // Disconnected while it is open: nothing of it stays.
  const id=(await p.js(()=>device.id));await port.drop(id);await until("끊김",async()=>!await open(),20000);assert.equal(await p.js(()=>flows.known.length),0);
  await p.close();
  const q=await phone(320,640);await q.to(1);await q.drawn();await q.tap("#log .flow .more","크게 보기");await q.shows(".flow-big","100%");await q.shot("순서도-320-크게");await q.close();
  ok("4",`크게 보기: 뒤로 가기, ×, Esc로 닫히고 보던 자리 그대로, 0.5~2배, 끊기면 지워짐`);
},
};
let failed=0;const t0=Date.now();
try{
  fs.writeFileSync(path.join(b.dir,"store","phone.json"),JSON.stringify({port:b.port+1}));
  fs.writeFileSync(path.join(b.dir,"home","serve-port"),String(b.port+1));
  await Promise.all([b.start(),fx.start()]);
  graph=(await b.call("POST","/api/store/create_graph",{workspace:b.dir+"/work",name:"순서도 시험",project})).graph;
  await b.call("POST",`/api/g/${graph}/open`,{});await b.call("PUT","/api/phone",{enabled:true});
  await until("휴대폰 포트",async()=>{const s=await b.call("GET","/api/phone?card=1&again=1");return s.link==="ready"||s.link&&s.link.state==="ready"||null;},20000);
  port=new RealPort({page:`http://127.0.0.1:${b.port+1}`,host:"pc.tail1.ts.net",backend:b});
  const left=Object.entries(parts).filter(([n])=>!only||only.includes(n));
  const next=async()=>{for(;;){const one=left.shift();if(!one)return;const at=Date.now();try{await one[1]();}catch(e){failed++;console.log(`✗ ${one[0]}: ${e.stack}`);}console.log(`  ${one[0]}: ${((Date.now()-at)/1000).toFixed(0)}초`);}};
  await Promise.all([next(),next()]);
  const broken=[...violations,...fx.errors.filter(e=>/Content.Security.Policy/i.test(e))];if(broken.length){failed++;console.log("CSP 위반:",broken);}
  const errors=[...new Set(fx.errors)];if(errors.length){failed++;console.log("페이지 오류:",errors.slice(0,8));}
}catch(e){failed++;console.log("준비 실패",e.stack);}
finally{
  await Promise.all([fx.stop().catch(()=>{}),...fronts.map(f=>f.stop()),b.stop()]);
  if(!failed)fs.rmSync(b.dir,{recursive:true,force:true});else console.log("백엔드의 폴더:",b.dir);
}
console.log(`${((Date.now()-t0)/1000).toFixed(0)}초, 실패 ${failed}`);
process.exit(failed?1:0);
