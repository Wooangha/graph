// The `자(PC)` criterion 3 of docs/mobile-spec.md 11.9 다, on this PC's Firefox:
//   cargo build --no-default-features && node scripts/console-check/read.mjs target/debug/ai-graph
// As check.mjs: a backend, a store and a profile of its own in ~/.cache/wovi-mobile-test, and
// `fakebin/claude`. Pictures: ~/.cache/wovi-phone2-shots.
process.env.SHOTS||="wovi-phone2-shots";
import assert from "node:assert/strict";
import fs from "node:fs";
const {Backend,Proxy,Browser,TOKEN,until,wait}=await import("./world.mjs");
const b=new Backend(process.argv[2]),proxy=new Proxy(b),fx=new Browser();
fx.kind="window";
const CODE=Array.from({length:32},(_,i)=>`    let row_${i} = table.rows().filter(|row| row.is_open()).map(|row| row.title.clone()).collect::<Vec<_>>(); // ${i}`).join("\n");
const CHART='{"type":"line","title":"주간 사용량","unit":"%","x":["월","화","수"],"series":[{"name":"Claude","values":[1200.5,null,64]},{"name":"Codex","values":[31,35,52]}]}';
const ANSWER=`# 휴대폰 화면을 고쳤어요
고친 곳은 **두 군데**예요. \`lists.js\`의 순서와 *brief.rs*의 크기를 바꿨고, ~~예전 방식~~은 뺐어요.

## 바뀐 것
- 질문이 있는 에이전트가 맨 위에 와요
  - 그다음은 오류, 실행 중이에요
    - 나머지는 그래프의 순서 그대로예요
- [x] 시험을 더했어요
- [ ] 휴대폰에서 직접 보기
1. 먼저 목록을 읽고
2. 그다음 https://doc.rust-lang.org/std/ 를 봐요. 자세한 것은 [설명서](https://example.com/guide), [github.com](https://example.net/x)에 있어요

> 크기는 2,000바이트를 넘지 않아야 해요

\`\`\`rust
${CODE}
\`\`\`

### 여덟 칸 표
| 화면 | 폭 | 높이 | 요청 수 | 바이트 | 걸린 시간 | 결과 | 비고 |
|---|---|---|---|---|---|---|---|
| 목록 | 320 | 640 | 12 | 1,894 | 0.2초 | 통과 | 질문이 위에 와요. 긴 설명은 칸 안에서 줄을 바꿔요 |
| 그래프 | 390 | 844 | 1 | 4,120 | 0.4초 | 통과 | 상자가 겹치지 않아요 |

\`\`\`chart
${CHART}
\`\`\`

\`\`\`mermaid
flowchart TD
  a[받은 글] --> b{표인가}
  b -->|예| c[표]
  b -->|아니요| d[문단]
\`\`\`

앱은 http://localhost:3000 에서 떠요. 사진: ![첫 화면](https://example.com/a.png) <script>alert(1)</script>
---
끝이에요. ${"아주긴한낱말".repeat(20)} ${"a".repeat(120)}`;
const now=Date.now();let seq=0;
const line=(kind,text,turn,more)=>({time:"14:20:31",ms:now-60000,kind,text,seq:seq++,turn_id:turn,...more});
const tale=Array.from({length:12},(_,i)=>[line("UserIn",`${i+1}번째 부탁이에요`,i+1,{req_id:i+101}),line("Tool","$ ls",i+1,{note:"파일을 살펴봤어요",call_id:"c"+i}),line("Assistant",`${i+1}번째 답이에요. **다 했어요**`,i+1),line("System",`턴 종료 · Opus 5.6 · 비용 $0.0${10+i}`,i+1)]).flat();
const LINES=[...tale,
  line("UserIn","qa에게 물어봐 줘",13,{req_id:139}),
  line("SendOut","→ qa (req 40): ## 봐 주세요\n**기준 3**을 `read.mjs`로 봐 주세요\n- 320\n- 390\n- 844",13,{peer:"qa",req_id:40}),
  line("ReplyIn","← qa (req 40): 통과예요. `턴 종료` 줄이 보이지 않아요",13,{peer:"qa",req_id:40}),
  line("System","■ 중지됨",13),
  line("UserIn","**이대로** 보여요 https://example.com/mine",14,{req_id:141}),
  line("Assistant",ANSWER,14),line("System","턴 종료 · Opus 5.6 · 비용 $0.0123",14)];
const agent=(id,name,x)=>({id,name,x,y:0,group:null,runtime:"ClaudeCli",description:"",system_prompt:""});
const project={graph:{workspace:b.dir+"/work",nodes:[agent(1,"dev-lead",0),agent(2,"qa",400)],groups:[],edges:[{from:1,to:2}]},
  logs:{1:LINES,2:[{time:"14:00:00",ms:now,kind:"Assistant",text:"qa의 말이에요",seq:0}]},next_seq:{1:LINES.length,2:1}};
// What still comes in isn't yet where it will be pressed.
const come=p=>p.js(()=>Promise.all(document.getAnimations().filter(a=>a.effect.getComputedTiming().endTime<Infinity).map(a=>a.finished.catch(()=>{}))).then(()=>1));
const plainPage=fx.page.bind(fx);
fx.page=async(...a)=>{const p=await plainPage(...a),{press}=p;p.press=async(...b)=>{await come(p);return press.apply(p,b);};return p;};
// Nothing sticks out; only code and tables go sideways, in their own boxes; what is pressed is
// thumb-sized (links are part of a text), and there is no small print.
const looks=async p=>{await come(p);return p.js(()=>{
  const bad=[];
  if(document.scrollingElement.scrollWidth>innerWidth)bad.push("wider than the screen");
  for(const e of document.querySelectorAll("body *")){
    const r=e.getClientRects()[0];if(!r||!r.width||!r.height||e.closest("dialog:not([open])"))continue;
    const s=getComputedStyle(e),name=`${e.tagName}.${e.className} "${(e.textContent||"").slice(0,20)}"`,own=e.closest("pre,.wide");
    const box=e.getBoundingClientRect();
    if(!own&&(box.right>innerWidth+0.5||box.left<-0.5))bad.push("out: "+name);
    if(/auto|scroll/.test(s.overflowX)&&e.scrollWidth>e.clientWidth+1&&e!==own)bad.push("sideways: "+name);
    if(e.matches("button")&&(box.height<43.9||box.width<43.9))bad.push(`small ${box.width}×${box.height}: ${name}`);
    if([...e.childNodes].some(c=>c.nodeType===3&&c.data.trim())&&!e.closest("[aria-hidden=true]")&&parseFloat(s.fontSize)<12)bad.push(`text ${s.fontSize}: ${name}`);
  }
  return bad;
});};
// Pressed where it can be seen: a tap doesn't know that the message box covers the end of the log.
const press=async(p,sel,what)=>{await p.js(sel=>{document.querySelector(sel).scrollIntoView({block:"center"});},sel);await wait(100);await p.tap(sel,what);};
const answer=`#log .p-answer[data-seq="${LINES.length-2}"] `;
let failed=0;const t0=Date.now();
async function look(g,[w,h]){
  const p=await fx.page(w,h),size=`${w}x${h}`,shot=what=>p.shot(`${size}-읽기-${what}`);
  await p.open(`http://127.0.0.1:${proxy.port}/?token=${TOKEN}`);await p.js(h=>{location.hash=h;},`#/g/${g}/a/1`);
  await p.shows("#log","끝이에요");
  // Each part of the answer in a picture.
  const see=async(sel,what)=>{await p.js(sel=>{document.querySelector(sel).scrollIntoView({block:"start"});},sel);await wait(120);assert.deepEqual(await looks(p),[],`${size} ${what}`);await shot(what);};
  await see(answer,"제목과-목록");await see(answer+".code","코드");await see(answer+".tbl","표");await see(answer+".chart","차트");await p.js(sel=>{document.querySelector(sel+".flow-slot").scrollIntoView();},answer);await until("순서도 그림",()=>p.js(sel=>!!document.querySelector(sel+".flow svg"),answer));await see(answer+".flow","순서도");
  // One long word anywhere in a drawing's words doesn't widen the page.
  const words=await p.js(sel=>[...document.querySelectorAll(sel)].map(e=>{const was=e.textContent;e.textContent="a".repeat(400);return was;}),answer+".chart>.h,"+answer+".unit");
  assert.ok(words.length===2);assert.deepEqual(await looks(p),[],`${size} 긴 단위`);assert.ok(await p.js(()=>{const l=document.querySelector("#log");return l.scrollWidth<=l.clientWidth;}));
  await p.js((sel,words)=>{[...document.querySelectorAll(sel)].forEach((e,i)=>{e.textContent=words[i];});},answer+".chart>.h,"+answer+".unit",words);
  await p.js(()=>{document.querySelector("#log").scrollTop=1e9;});await wait(100);await shot("끝");
  await press(p,"#log .p-between .p-fold","주고받은 말 2개");await p.shows("#log .msg.peer","봐 주세요");await see("#log .msg.peer","한-줄-알림");
  const page=await p.text("#log");
  assert.ok(!page.includes("턴 종료 ·")&&!page.includes("비용"),"턴 종료 줄");
  assert.deepEqual(await p.js(sel=>[...document.querySelectorAll(sel)].map(a=>[a.textContent,a.href,a.target,a.rel]),answer+"a"),
    [["https://doc.rust-lang.org/std/","https://doc.rust-lang.org/std/"],["설명서","https://example.com/guide"],["github.com","https://example.net/x"],["그림: 첫 화면","https://example.com/a.png"]].map(a=>[...a,"_blank","noopener noreferrer"]));
  assert.deepEqual(await p.js(()=>[document.querySelectorAll("#log img,#log script").length,[...document.querySelectorAll("#log .p-me a")].at(-1).textContent]),[0,"https://example.com/mine"]);
  // Really a copy, and of what was received.
  await p.js(()=>{window.copied=[];const real=navigator.clipboard.writeText.bind(navigator.clipboard);navigator.clipboard.writeText=t=>{copied.push(t);return real(t);};});
  await press(p,answer+".p-tail .copy");await p.shows(answer+".p-tail .copy","복사했어요");
  await press(p,answer+".code .copy");await p.shows(answer+".code .copy","복사했어요");
  assert.deepEqual(await p.js(()=>window.copied),[ANSWER,CODE]);
  await p.shows(answer+".p-tail .copy",/^답 복사$/,4000);
  // How the turn ended.
  await press(p,answer+".p-tail .p-fold","실행 정보");await p.shows(answer+".p-run","Opus 5.6 · 비용 $0.0123");await see(answer,"턴-끝");
  // Opened parts, a selection and the place stay when new lines come.
  await press(p,answer+".code .more","전체 보기");await press(p,answer+".flow .more","원문 보기");await p.shows(answer+".flow pre","flowchart TD");await see(answer+".flow","순서도-원문");
  await press(p,"#log .p-between .p-fold","작업 1단계");await p.shows("#log .p-steps .step","$ ls");await see("#log .p-steps","한-단계-펼침");
  const state=()=>p.js(sel=>({top:document.querySelector("#log").scrollTop,said:String(getSelection()),code:document.querySelector(sel+".code pre").textContent.split("\n").length,open:document.querySelectorAll("#log .more[aria-expanded=true]").length,step:document.querySelector("#log .p-steps .step").textContent}),answer);
  await p.js(sel=>{const q=document.querySelector(sel+".quoted");q.scrollIntoView({block:"center"});getSelection().selectAllChildren(q);},answer);await wait(150);
  const was=await state();
  assert.equal(was.code,32);assert.equal(was.open,2);assert.ok(was.top>0&&was.said.includes("2,000바이트"),JSON.stringify(was));
  return {p,size,see,shot,state,was};
}
async function after({p,size,see,shot,state,was}){
  await until("새 줄",()=>p.js(()=>[...document.querySelectorAll("#log .p-answer")].at(-1).textContent.includes("다 했어요")&&log.came));
  assert.deepEqual(await state(),was,`${size} 새 줄이 온 뒤`);assert.deepEqual(await p.js(()=>[document.querySelector("#send").getAttribute("aria-label"),!!document.querySelector("#send .p-news")]),["맨 아래로",true]);
  assert.deepEqual(await looks(p),[]);await shot("새-글이-와도");
  // Turned: laid out anew, with the same parts open and the same text at the top.
  const seen=()=>p.js(()=>log.reading.key);
  const key=await seen(),[w,h]=size.split("x").map(Number);await p.size(h,w);await wait(400);await p.size(w,h);await wait(400);
  const turned=await state();assert.equal(await seen(),key);assert.deepEqual([turned.code,turned.open,turned.step],[was.code,was.open,was.step]);
  // To the agent the words went to, and back to the place by the phone's own way.
  await p.js(()=>{document.querySelector("#log .msg.peer").scrollIntoView({block:"start"});});await wait(150);
  const at=await p.js(()=>document.querySelector("#log").scrollTop);
  assert.match(await p.text("#log .msg.peer .txt"),/^봐 주세요\n기준 3을 read\.mjs로/);
  await p.tap("#log .msg.peer .more");assert.deepEqual(await p.js(()=>[...document.querySelector("#log .msg.peer").querySelectorAll(".h,b,code,.li")].map(e=>e.textContent)),["봐 주세요","기준 3","read.mjs","•320","•390","•844"]);
  await see("#log .msg.peer","펼친-말");
  await p.tap("#log .msg.peer button.head");await p.shows("#topbar h1","qa");await p.shows("#log","qa의 말이에요");
  await p.history(-1);await p.shows("#log","끝이에요");await wait(200);
  const back=await p.js(()=>document.querySelector("#log").scrollTop);assert.ok(Math.abs(back-at)<=2,`${at} → ${back}`);
  assert.equal((await state()).code,32);
  await p.close();
}
try{
  await Promise.all([b.start(),proxy.start(),fx.start()]);
  const g=(await b.call("POST","/api/store/create_graph",{workspace:b.dir+"/work",name:"읽기",project})).graph;
  await b.call("POST",`/api/g/${g}/open`,{});
  const pages=await Promise.all([[320,640],[390,844]].map(s=>look(g,s)));
  await b.call("POST",`/api/g/${g}/node/1/message`,{content:"해 주세요",new_request:true});
  await Promise.all(pages.map(after));
  // The wide page has the same answers.
  const p=await fx.page(1200,800);await p.open(`http://127.0.0.1:${proxy.port}/?token=${TOKEN}`);await p.js(h=>{location.hash=h;},`#/g/${g}/a/1`);await p.shows("#log","끝이에요");
  await p.js(()=>{document.querySelector("#log .chart").scrollIntoView({block:"center"});});await wait(150);await p.shot("1200x800-읽기");await p.close();
  if(fx.errors.length)throw new Error("페이지 오류: "+[...new Set(fx.errors)].slice(0,8));
  console.log("기준 다.3 ✓ 320·390에서 넘침 없음, 복사한 글이 받은 글과 같음, 새 줄이 와도 펼친 것·고른 글·자리가 그대로, 에이전트로 갔다 돌아온 자리");
}catch(e){failed++;console.log("기준 다.3 ✗",e.stack);}
finally{
  await Promise.all([b.stop(),fx.stop().catch(()=>{}),proxy.stop()]);
  if(!failed)fs.rmSync(b.dir,{recursive:true,force:true});else console.log("백엔드의 폴더:",b.dir);
}
console.log(`${((Date.now()-t0)/1000).toFixed(0)}초, 실패 ${failed}`);
process.exit(failed?1:0);
