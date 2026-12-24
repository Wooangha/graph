// The console's script under `node`: `cargo test console_script_tests` runs it where there is
// one. `node test.mjs` runs it by hand. The page itself is looked at with a browser
// (docs/mobile-spec.md 8); here a page of plain objects stands in for it.
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const here=path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/,"$1"));
const read=n=>fs.readFileSync(path.join(here,n),"utf8").replaceAll("__UNLIMITED__","4294967295").replaceAll("__BUILD__","b1").replaceAll("__PHONE_PORT__","false");
// Values made in the script's own world compare by what they hold.
const same=(got,want,why)=>assert.deepEqual(got===undefined?undefined:JSON.parse(JSON.stringify(got)),want,...(why?[why]:[]));
const tests=[];
const test=(name,run)=>tests.push([name,run]);

const lib=vm.createContext({});
vm.runInContext(read("lib.js"),lib);

test("a screen's address leads back to it, and up",()=>{
  for(const [hash,want] of [
    ["",{screen:"graphs",graph:null,agent:null}],
    ["#/questions",{screen:"questions",graph:null,agent:null}],
    ["#/g/g1",{screen:"agents",graph:"g1",agent:null}],
    ["#/g/a%2Fb/a/7",{screen:"chat",graph:"a/b",agent:7}],
    ["#/g/g1/a/x",{screen:"agents",graph:"g1",agent:null}],
    ["#/g/%E0%A4%A",{screen:"graphs",graph:null,agent:null}],
    ["#/what",{screen:"graphs",graph:null,agent:null}],
  ]){
    const r=lib.parseRoute(hash);
    same(r,want,hash);
    same(lib.parseRoute(lib.routeHash(r)),want,hash);
  }
  const chat=lib.parseRoute("#/g/g1/a/7"),up=lib.parentRoute(chat);
  assert.equal(lib.routeHash(up),"#/g/g1");
  assert.equal(lib.routeHash(lib.parentRoute(up)),"#/");
});

test("a graph's line says what there is, and only that",()=>{
  assert.equal(lib.graphLine({running:3,questions:1,errors:1}),"실행 중 3 · 질문 1 · 오류 1");
  assert.equal(lib.graphLine({running:0,questions:0,errors:0}),"쉬는 중");
  assert.equal(lib.graphLine({paused:true,running:1}),"멈춤 · 실행 중 1");
  assert.equal(lib.graphLine({retrying:3,limited:2}),"재시도 1 · 한도 2");
  assert.equal(lib.graphLine({retrying:1,limited:2}),"한도 2");
  assert.equal(lib.graphLine(undefined),"아직 열지 않음");
});

test("agents are ordered once, then only come and go",()=>{
  const n=(id,status,more)=>({id,status,...more});
  const nodes=[n(1,"idle"),n(2,"running"),n(3,"error"),n(4,"waiting",{waiting_for_user:true}),n(5,"running"),n(6,"error",{retry_at_ms:9}),n(7,"error",{limited:true})];
  const order=lib.agentOrder(nodes);
  same(order,[4,3,2,5,1,6,7]);
  same(nodes.map(x=>lib.agentBadge(x)[1]),["대기","실행 중","오류","질문 대기","실행 중","재시도 대기","한도 대기"]);
  same(lib.keepOrder(order,[n(1,"error"),n(2,"idle"),n(5,"idle"),n(6,"idle"),n(9,"error"),n(4,"idle")]),[4,2,5,1,6,9]);
});

test("the chat has one band: paused, then the limit, then the error",()=>{
  const at=new Date(2026,0,2,15,40).getTime();
  const band=(paused,n,retry,now=at-60000)=>lib.chatBand(paused,n,retry,now);
  assert.equal(band(true,{limited:true,status:"error"},4).button,"이어서 진행");
  assert.equal(band(false,{limited:true,retry_at_ms:at,status:"error"},4).text,"사용 한도를 다 썼어요. 15:40에 다시 시작해요");
  assert.equal(band(false,{limited:true,retry_at_ms:at},4,at-864e5).text,"사용 한도를 다 썼어요. 1월 2일 15:40에 다시 시작해요");
  for(const n of [{limited:true,retry_at_ms:null,status:"waiting"},{limited:true,retry_at_ms:at-60000}])assert.equal(band(false,n,4).text,"사용 한도가 풀리면 다시 시작해요");
  same(band(false,{status:"error",failure_kind:"network",retry_at_ms:at},4),{kind:"retrying",text:"연결 오류가 났어요. 곧 다시 시도해요"});
  const error=(failure_kind,retry)=>band(false,{status:"error",failure_kind},retry);
  assert.match(error("auth").text,/PC의 Wovi에서 로그인/);
  assert.match(error("not-installed").text,/PC의 Wovi에서 설치/);
  same(error("other",31),{kind:"error",text:"오류로 멈췄어요",button:"다시 시도",request:31});
  assert.equal(error("other",null).button,null);
  assert.equal(band(false,{status:"running"},4),null);
});

const line=(seq,kind,text,more)=>({seq,kind,text,time:"10:00:00",...more});
test("steps are one block, a tool and its result one step",()=>{
  const entries=[
    line(1,"UserIn","해 주세요",{req_id:1}),
    line(2,"Thinking","음"),
    line(3,"Tool","$ ls",{call_id:"a",note:"파일 보기"}),line(4,"ToolResult","x",{call_id:"a"}),
    line(5,"Tool","$ cargo test",{call_id:"b"}),line(6,"ToolResult","",{call_id:"b"}),
    line(7,"Assistant","다 됐어요"),
    line(8,"SendOut","→ qa: web (req 5): 봐 주세요: 지금",{peer:"qa: web",req_id:5}),
    line(9,"System","턴 끝"),
  ];
  const blocks=lib.logBlocks(entries,true);
  same(blocks.map(b=>b.type),["user","steps","answer","peer","steps"]);
  assert.equal(blocks[1].count,3);
  assert.equal(blocks[1].live,undefined);
  assert.equal(blocks[3].head,"→ qa: web");
  assert.equal(blocks[3].text,"봐 주세요: 지금");
  assert.equal(blocks[4].live,true);
  assert.equal(lib.logBlocks(entries,false)[4].live,undefined);
  assert.equal(lib.logBlocks(entries.slice(0,5),true)[1].line,"$ cargo test");
  // A page that starts between a tool and its result.
  same(lib.logBlocks(entries.slice(3,4),false).map(b=>[b.count,b.line]),[[0,""]]);
});

test("folded lines go under theirs, or show by themselves when it isn't here",()=>{
  const entries=[
    line(1,"Assistant","결과"),
    line(2,"ReplyOut","→ user (req 4): 결과",{req_id:4,peer:"user",folded_into:1,fold_kind:"delivered"}),
    line(3,"ReplyOut","→ lead (req 5): 답",{req_id:5,peer:"lead"}),
    line(4,"Assistant","마무리",{folded_into:3,fold_kind:"closing"}),
    line(5,"Assistant","답",{folded_into:3,fold_kind:"same"}),
  ];
  const blocks=lib.logBlocks(entries,false);
  same(blocks.map(b=>[b.entry.seq,(b.folds||[]).map(f=>f.seq)]),[[1,[2]],[3,[4]]]);
  same(lib.logBlocks(entries.slice(3),false).map(b=>b.entry.seq),[4,5]);
});

test("an edited waiting message shows once, a joined one apart",()=>{
  const entries=[line(1,"UserIn","옛",{req_id:3}),line(2,"UserIn","새",{req_id:3}),line(3,"UserIn","덧",{req_id:3,joined:true})];
  same(lib.logBlocks(entries,false).map(b=>b.text),["새","덧"]);
});

test("a log answer replaces what it covers, and a turn that is over is read again",()=>{
  const old=[line(1,"UserIn","a"),line(2,"Assistant","b"),line(3,"Assistant","c")];
  const merged=(j,since)=>lib.mergeLog(old,j,since).map(e=>e.seq+e.text);
  same(merged({entries:[line(2,"Assistant","B")]},2),["1a","2B"]);
  same(merged({entries:[line(4,"Assistant","d")]},4),["1a","2b","3c","4d"]);
  same(merged({reset:true,entries:[line(9,"Assistant","z")]},4),["9z"]);
  same(merged({entries:[line(0,"Assistant","y")]},null),["0y","1a","2b","3c"]);
  const at=(log,node)=>lib.logSince({loaded:true,entries:[{seq:1}],...log},node);
  assert.equal(at({foldFrom:null,next:5},{log_next_seq:5,running_from:null}),null);
  assert.equal(at({foldFrom:null,next:5},{log_next_seq:8,running_from:null}),5);
  assert.equal(at({foldFrom:3,next:5},{log_next_seq:5,running_from:null}),3);
  assert.equal(at({foldFrom:3,next:5},{log_next_seq:9,running_from:7}),3);
  // Of a long turn only the lines that are here.
  assert.equal(at({foldFrom:3,next:500,entries:[{seq:400}]},{log_next_seq:500,running_from:null}),400);
  assert.equal(at({foldFrom:3,next:5},{log_next_seq:6,running_from:3}),5);
});

test("a text answers the questions its band showed, or is a new request",()=>{
  const q=[{id:31,text:"첫 화면에 무엇을?\n둘째 줄"},{id:32,text:"둘"}];
  same(lib.messageFor("네",q,false),{content:"네",answer_to:[31,32]});
  same(lib.messageFor("네",q,true),{content:"네",new_request:true});
  same(lib.messageFor("네",[],false),{content:"네",new_request:true});
  assert.equal(lib.questionBand([],false,false),null);
  assert.equal(lib.questionBand(q.slice(0,1),false,false).text,"질문에 답해요: 첫 화면에 무엇을?");
  assert.equal(lib.questionBand(q,false,false).text,"질문 2개에 한 번에 답해요");
  assert.equal(lib.questionBand(q,true,false).button,"질문에 답하기");
  assert.match(lib.questionBand([],false,true).text,/이미 닫혔어요/);
});

test("a text sent again keeps its id while the backend remembers it",()=>{
  let n=0;const id=()=>"id"+(++n),body={content:"a",new_request:true};
  const first=lib.sendPlan(null,body,1000,7,id).tried;
  same(first,{client_id:"id1",body,first_ms:1000,started_ms:7});
  assert.equal(lib.sendPlan(first,{content:"a",answer_to:[1]},2000,7,id).tried,first);
  same(lib.sendPlan(first,body,1000+10*60*1000,7,id),{unsure:true});
  same(lib.sendPlan(first,body,2000,8,id),{unsure:true});
  for(const [kind,want] of [["none",true],["offline",true],["gone",true],["stopping",true],["refused",false],["auth",false]])assert.equal(lib.maybeDone({kind}),want,kind);
});

test("what is wrong with the connection is said after 15 seconds",()=>{
  same([[502,false],[504,true],[503,false],[503,true],[500,true],[409,true]].map(a=>lib.answerFailure(...a)),["gone","gone","gone","stopping",null,null]);
  same([1,2,3,4,5,6,50].map(lib.retryDelay),[1000,2000,4000,8000,15000,15000,15000]);
  const c=(kind,message)=>({since:100000,kind,message,okAt:99000});
  assert.equal(lib.connBand({since:null},0),null);
  same(lib.connBand(c("none"),114999),{thin:true,text:"다시 연결하는 중…"});
  assert.equal(lib.connBand(c("none"),115000).text,"PC에 연결할 수 없어요");
  assert.equal(lib.connBand(c("gone"),99000+3*60000).text,"PC에는 닿았는데 Wovi 백엔드가 꺼져 있어요. PC에서 Wovi를 열어 주세요");
  assert.equal(lib.connBand(c("gone"),99000+3*60000).old,"3분 전 내용이에요");
  assert.equal(lib.connBand(c("gone"),99000+59000).old,null);
  assert.equal(lib.connBand(c("offline"),115000).text,"휴대폰이 인터넷에 연결되어 있지 않아요");
  assert.equal(lib.connBand(c("stopping","종료하는 중"),115000).text,"종료하는 중");
});

test("a newer page of requests keeps the older cards it reaches",()=>{
  const p=(ids,older)=>({requests:ids.map(id=>({id})),older});
  const merged=(have,page)=>{const m=lib.mergeRequests(have,page);return [m.requests.map(r=>r.id),m.older];};
  same(merged(p([9,8,7,6,5],false),p([10,9,8],true)),[[10,9,8,7,6,5],false]);
  same(merged(p([9,8,7],true),p([30,29],true)),[[30,29],true]);
  same(merged(p([9,8,7],true),p([10,9],false)),[[10,9],false]);
  same(merged(p([],false),p([3],true)),[[3],true]);
});

// ── the whole script on a page of plain objects ──
class FakeElement{
  constructor(tag){this.tag=tag;this.childNodes=[];this.dataset={};this.style={setProperty(){}};this.className="";this.value="";this.hidden=false;this.parent=null;this.own=null;this.scrollTop=this.scrollHeight=this.clientHeight=this.offsetHeight=0;
    const names=()=>this.className.split(" ").filter(Boolean);
    this.classList={contains:c=>names().includes(c),add:c=>this.classList.toggle(c,true),remove:c=>this.classList.toggle(c,false),toggle:(c,on=!names().includes(c))=>{this.className=names().filter(x=>x!==c).concat(on?[c]:[]).join(" ");}};}
  get children(){return this.childNodes;}
  get firstChild(){return this.childNodes[0]||null;}
  get nextSibling(){return this.parent.childNodes[this.parent.childNodes.indexOf(this)+1]||null;}
  get previousSibling(){return this.parent.childNodes[this.parent.childNodes.indexOf(this)-1]||null;}
  get textContent(){return this.own??this.childNodes.map(c=>c.textContent).join("");}
  set textContent(t){this.childNodes=[];this.own=String(t);}
  insertBefore(e,at){e.remove();const i=at?this.childNodes.indexOf(at):this.childNodes.length;this.childNodes.splice(i,0,e);e.parent=this;}
  append(...all){for(const e of all)this.insertBefore(typeof e==="string"?Object.assign(new FakeElement("#text"),{own:e}):e,null);}
  prepend(e){this.insertBefore(e,this.firstChild);}
  replaceChildren(...all){this.childNodes=[];this.own=null;this.append(...all);}
  remove(){if(this.parent){this.parent.childNodes=this.parent.childNodes.filter(c=>c!==this);this.parent=null;}}
  contains(){return false;}
  querySelector(){return null;}
  querySelectorAll(){return [];}
  setAttribute(){} removeAttribute(){} addEventListener(){} focus(){} blur(){}
  find(text){return this.childNodes.map(c=>c.tag==="button"&&c.textContent===text?c:c.find(text)).find(Boolean)||null;}
}
// A page at `hash` whose backend is `answer(method, path, body)`: {status, body} or a throw.
async function openPage({hash,answer,phone=true,session=new Map(),clock={now:1e12}}){
  const ids=new Map(),calls=[],timers=[];
  const get=id=>{if(!ids.has(id))ids.set(id,new FakeElement("div"));return ids.get(id);};
  const storage=m=>({getItem:k=>m.has(k)?m.get(k):null,setItem:(k,v)=>m.set(k,v),removeItem:k=>m.delete(k)});
  session.set("wovi.token",'"t"');
  class FakeDate extends Date{constructor(...a){a.length?super(...a):super(clock.now);}static now(){return clock.now;}}
  const world={
    console,URL,AbortController,Map,Set,JSON,Date:FakeDate,crypto:{randomUUID:()=>crypto.randomUUID()},
    location:{href:"http://x/"+hash,hash},history:{state:null,replaceState(s,_,h){this.state=s;if(h)world.location.hash=h;},pushState(s,_,h){this.state=s;world.location.hash=h;}},
    sessionStorage:storage(session),localStorage:storage(new Map()),navigator:{onLine:true},innerWidth:390,
    setTimeout:(f,ms)=>{timers.push([f,ms]);return timers.length;},clearTimeout:t=>{if(timers[t-1])timers[t-1][0]=null;},
    matchMedia:q=>({matches:q.includes("max-width")?phone:false,addEventListener(){}}),
    document:{hidden:false,activeElement:null,body:get("body"),documentElement:new FakeElement("html"),getElementById:get,createElement:t=>new FakeElement(t),querySelectorAll:()=>[],addEventListener(){}},
    addEventListener(){},
    fetch:async(url,o)=>{const body=o.body?JSON.parse(o.body):undefined;calls.push({method:o.method,path:url,body});const a=await answer(o.method,url,body);return {status:a.status||200,ok:(a.status||200)<300,text:async()=>typeof a.body==="string"?a.body:JSON.stringify(a.body)};},
  };
  world.window=world;
  vm.createContext(world);
  vm.runInContext(["lib.js","net.js","lists.js","chat.js","app.js"].map(read).join(""),world);
  const settle=async()=>{for(let i=0;i<60;i++)await null;await new Promise(r=>setImmediate(r));};
  await settle();
  return {get,calls,settle,world,session,clock,
    posts:()=>calls.filter(c=>c.method==="POST"),
    async press(id){await get(id).onclick();await settle();},
    async write(t){get("msg").value=t;get("msg").oninput();await settle();},
    // The next look is due.
    async look(){vm.runInContext("kick()",world);await settle();}};
}
const QUESTION={id:31,text:"첫 화면에 무엇을?"};
function backend(state={}){
  const s=Object.assign({questions:[],started:5,status:"waiting",message:()=>({body:{ok:true,request_id:9}})},state);
  return Object.assign(s,{answer(method,path,body){
    if(path.includes("/brief"))return {body:{open:true,tag:"t"+Math.random(),build:s.build||"b1",started_ms:s.started,name:"그래프",paused:false,total_turns:1,max_total_turns:9,questions:0,inbox_rev:1,nodes:[{id:7,name:"dev",runtime_label:"Claude",status:s.status,archived:false,queued:0,turns:1}],node:{id:7,log_next_seq:2,running_from:null,usage:{},draft:"",waiting:[],questions:s.questions,retry_request:null}}};
    if(path.includes("/log?"))return {body:{entries:[line(1,"UserIn","안녕")],next_seq:2,older:false,reset:false,dropped_entries:0}};
    if(path.endsWith("/message"))return s.message(body);
    if(path==="/api/ping")return {body:{started_ms:s.started}};
    throw new Error("unexpected "+path);
  }});
}

test("the band decides what a text goes as (criterion 10)",async()=>{
  const b=backend({questions:[QUESTION]});
  const p=await openPage({hash:"#/g/g1/a/7",answer:b.answer});
  assert.match(p.get("askBand").textContent,/질문에 답해요: 첫 화면에 무엇을\?/);
  await p.write("장바구니");await p.press("send");
  same(p.posts().map(c=>[c.path,c.body.answer_to,c.body.new_request]),[["/api/g/g1/node/7/message",[31],null]].map(([a,x])=>[a,x,undefined]).map(a=>JSON.parse(JSON.stringify(a))));
  assert.equal(p.get("msg").value,"");
  // `새 요청으로 보내기`, then with no question at all.
  p.get("askBand").find("새 요청으로 보내기").onclick();
  await p.write("다른 일");await p.press("send");
  b.questions=[];await p.look();
  assert.equal(p.get("askBand").textContent,"");
  await p.write("또");await p.press("send");
  same(p.posts().slice(1).map(c=>[c.body.new_request,"answer_to" in c.body]),[[true,false],[true,false]]);
});

test("a question closed meanwhile leaves the text, and asks (criterion 10)",async()=>{
  const b=backend({questions:[QUESTION],message:body=>body.answer_to?{status:409,body:{error:"질문이 이미 닫혔어요 (#31): 이미 답했어요"}}:{body:{ok:true,request_id:9}}});
  const p=await openPage({hash:"#/g/g1/a/7",answer:b.answer});
  await p.write("장바구니");b.questions=[];await p.press("send");
  assert.equal(p.get("msg").value,"장바구니");
  assert.match(p.get("askBand").textContent,/질문이 이미 닫혔어요\. 새 요청으로 보낼까요\?/);
  await p.get("askBand").find("새 요청으로 보내기").onclick();await p.settle();
  const [first,second]=p.posts();
  assert.equal(second.body.new_request,true);
  assert.notEqual(first.body.client_id,second.body.client_id);
  assert.equal(p.get("msg").value,"");
});

test("a lost answer is asked for again with the same id, also by a new page",async()=>{
  const b=backend({message:()=>{throw new TypeError("network");}});
  const p=await openPage({hash:"#/g/g1/a/7",answer:b.answer});
  await p.write("해 주세요");await p.press("send");
  assert.equal(p.get("msg").value,"해 주세요");
  assert.match(p.get("sendFail").textContent,/^보내지 못했어요\. 다시 보내 주세요/);
  await p.press("send");
  // The page is thrown away and opened again: the text and its id are there.
  p.world.document.hidden=true;
  b.message=()=>({body:{ok:true,request_id:9}});
  const again=await openPage({hash:"#/g/g1/a/7",answer:b.answer,session:p.session,clock:p.clock});
  assert.equal(again.get("msg").value,"해 주세요");
  await again.press("send");
  const sent=[...p.posts(),...again.posts()].map(c=>c.body.client_id);
  assert.equal(sent.length,3);
  assert.equal(new Set(sent).size,1);
  assert.equal(again.get("msg").value,"");
});

test("after a restart, or ten minutes, a lost text is not sent without asking",async()=>{
  for(const [later,look] of [[b=>{b.started=6;},true],[b=>{b.started=6;},false],[(b,p)=>{p.clock.now+=10*60*1000;},true]]){
    const b=backend({message:()=>{throw new TypeError("network");}});
    const p=await openPage({hash:"#/g/g1/a/7",answer:b.answer});
    await p.write("해 주세요");await p.press("send");
    b.message=()=>({body:{ok:true,request_id:9}});later(b,p);
    // With or without a look since: the page asks before it sends again.
    if(look)await p.look();
    await p.press("send");
    assert.equal(p.posts().length,1);
    assert.match(p.get("sendFail").textContent,/이미 갔을 수 있어요\. 대화를 확인해 주세요/);
    await p.get("sendFail").find("그래도 보내기").onclick();await p.settle();
    assert.equal(p.posts().length,2);
    assert.notEqual(p.posts()[0].body.client_id,p.posts()[1].body.client_id);
  }
});

test("a refused text is a new one the next time",async()=>{
  const b=backend({message:()=>({status:409,body:{error:"보관된 에이전트예요"}})});
  const p=await openPage({hash:"#/g/g1/a/7",answer:b.answer});
  await p.write("해 주세요");await p.press("send");
  assert.match(p.get("sendFail").textContent,/보관된 에이전트예요/);
  b.started=6;await p.look();await p.press("send");
  assert.equal(p.posts().length,2);
});

test("a graph that isn't open is only shown, on every way in",async()=>{
  const answer=(method,path)=>{
    if(path.includes("/brief"))return {body:{open:false,name:"쉬는 그래프",auto_resume:true}};
    throw new Error("unexpected "+method+" "+path);
  };
  for(const hash of ["#/g/g1","#/g/g1/a/7"]){
    const p=await openPage({hash,answer});await p.look();
    same(p.posts(),[]);
    assert.match(p.get("v-closed").textContent,/아직 열지 않은 그래프예요열면 남은 작업이 이어져요/);
    assert.ok(p.get("v-closed").find("열기"));
    assert.ok(p.calls.every(c=>c.path.includes("/brief")));
  }
});

// Two agents that failed, in two graphs that count their requests alike.
function twoAgents(){
  const s={seen:[],hold:null,waiting:{"g1/7":[{id:12,text:"일곱의 말"}],"g1/8":[],"g2/7":[{id:12,text:"다른 그래프의 말"}]},requests:[],whole:null};
  s.answer=async(method,path)=>{
    if(path==="/api/graphs")return {body:{index:{graphs:[{id:"g1",name:"g1"},{id:"g2",name:"g2"}],active_graph:"g1"},status:{g1:{},g2:{}},started_ms:5,inbox_rev:1}};
    const [,graph]=path.match(/^\/api\/g\/([^/]+)/)||[],id=Number((path.match(/node=(\d+)/)||[])[1]);
    if(path.includes("/brief")){
      if(s.hold===id)await new Promise(()=>{});
      const agent=n=>({id:n,name:"a"+n,runtime_label:"Claude",status:"error",failure_kind:"other"});
      return {body:{open:true,tag:"t"+Math.random(),build:"b1",started_ms:5,name:graph,paused:false,total_turns:1,max_total_turns:9,questions:0,inbox_rev:1,nodes:[agent(7),agent(8)],
        ...(id?{node:{id,log_next_seq:0,running_from:null,usage:{has_usage:true,input_tokens:id,output_tokens:0},draft:null,waiting:s.waiting[`${graph}/${id}`],questions:[],retry_request:id+4}}:{})}};
    }
    if(path.includes("/log?"))return {body:{entries:[],next_seq:0,older:false,reset:false,dropped_entries:0}};
    if(path.includes("/requests?"))return {body:{requests:s.requests,older:false}};
    if(/\/request\/\d+$/.test(path))return {body:s.whole};
    return {body:{ok:true}};
  };
  return s;
}
const goTo=async(p,hash)=>{p.world.location.hash=hash;vm.runInContext("enter(parseRoute(location.hash))",p.world);await p.settle();};

test("nothing of the agent looked at before stays under the next one (review 511)",async()=>{
  for(const phone of [true,false]){
    const b=twoAgents(),p=await openPage({hash:"#/g/g1/a/7",answer:b.answer,phone});
    assert.ok(p.get("chatBand").find("다시 시도"));
    assert.match(p.get("queue").textContent,/내 메시지 1개/);
    // The other agent's answer is slow.
    b.hold=8;await goTo(p,"#/g/g1/a/8");
    assert.equal(p.get("chatBand").find("다시 시도"),null);
    assert.equal(p.get("queue").textContent,"");
    assert.doesNotMatch(p.get("nodeBar").textContent,/토큰/);
  }
});

test("a cancelled message hides none of another graph's (review 511)",async()=>{
  const b=twoAgents(),p=await openPage({hash:"#/g/g1/a/7",answer:b.answer});
  p.get("queue").childNodes[0].onclick();
  await p.get("queue").find("취소").onclick();await p.settle();
  assert.equal(p.posts()[0].path,"/api/g/g1/request/12/cancel");
  assert.equal(p.get("queue").textContent,"");
  await goTo(p,"#/g/g2/a/7");
  assert.match(p.get("queue").textContent,/내 메시지 1개/);
});

test("a card opened in full shows what came to it since (review 511)",async()=>{
  const b=twoAgents();
  const card={id:4,from_name:"user",to:7,to_name:"a7",status:"Open",created_at:"10:00:00",created_ms:1,content:"긴 요청",content_cut:true,added:["첫째"],added_from:[null]};
  b.requests=[card];b.whole={content:"긴 요청 전부",reply:null,added:["첫째"]};
  const p=await openPage({hash:"#/g/g1",answer:b.answer});
  vm.runInContext('S.sub="timeline"',p.world);await p.look();
  await p.get("timeline").find("전체 보기 ▾").onclick();await p.settle();
  assert.match(p.get("timeline").textContent,/긴 요청 전부/);
  assert.equal(p.get("timeline").find("전체 보기 ▾"),null);
  await p.look();
  assert.match(p.get("timeline").textContent,/긴 요청 전부/,"nothing came: it stays open");
  b.requests=[{...card,status:"Answered",added:["첫째","둘째"],added_from:[null,null],reply:"긴 답",reply_cut:true}];await p.look();
  assert.match(p.get("timeline").textContent,/둘째/);
  b.whole={content:"긴 요청 전부",reply:"긴 답 전부",added:["첫째","둘째"]};
  await p.get("timeline").find("전체 보기 ▾").onclick();await p.settle();
  assert.match(p.get("timeline").textContent,/긴 요청 전부.*둘째.*긴 답 전부/s);
});

test("older cards that are open are read again",()=>{
  const cards=(n,open)=>Array.from({length:n},(_,i)=>({id:n-i,status:open.includes(i)?"Open":"Answered"}));
  same([[],cards(90,[]),cards(90,[3]),cards(90,[3,40]),cards(400,[350])].map(c=>lib.requestsToRead(c)),[30,30,30,46,200]);
});

test("a text sent is gone from the box also when its chat was left meanwhile (review 511)",async()=>{
  let arrive;const b=twoAgents(),slow=new Promise(r=>{arrive=r;});
  const p=await openPage({hash:"#/g/g1/a/7",answer:async(m,path)=>{if(path.endsWith("/message"))await slow;return b.answer(m,path);}});
  await p.write("해 주세요");const sent=p.get("send").onclick();await p.settle();
  await goTo(p,"#/g/g1/a/8");await goTo(p,"#/g/g1/a/7");
  assert.equal(p.get("msg").value,"해 주세요");
  arrive();await sent;await p.settle();
  assert.equal(p.get("msg").value,"");
  assert.equal(p.session.has("wovi.draft.g1/7"),false);
  // Left for good: the next time the box is empty too.
  assert.equal(p.posts().length,1);
});

let failed=0;
for(const [name,run] of tests){
  try{await run();console.log("ok   "+name);}
  catch(e){failed++;console.log("FAIL "+name+"\n"+(e.stack||e));}
}
process.exit(failed?1:0);
