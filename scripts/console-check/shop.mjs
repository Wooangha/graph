// A backend that is only its answers, for looking at the phone's screens (docs/phone-screens-spec.md
// 8): a shop with 17 agents, all of it invented. `Shop.call` is what `FakePort` asks.
import {SHAPES,peopleOf} from "./shapes.mjs";
const MIN=60000;
const GROUPS=[{id:2,name:"dev",members:[3,4,5]},{id:6,name:"design",members:[7,8]},{id:9,name:"qa",members:[10,11]},{id:40,name:"back",members:[41,42,43]}];
const EDGES=[[1,2],[1,6],[1,9],[1,40],[1,12],[1,20],[2,6],[2,9],[6,9],[40,9],[40,6],[28,29],[28,30],[28,31],[28,1]];
const PLACES=[[1,400,300],[2,700,80],[6,60,260],[9,120,420],[40,680,460],[12,380,60],[20,400,560],[28,560,40],[29,900,20],[30,900,70],[31,900,120]];
const PEOPLE=[[1,"head","Claude","배송 조회 화면을 가게에 올렸어요.",15],[3,"dev-lead","Claude","주문 목록을 나눠 받게 했어요.",95],[4,"dev-core","Codex","주문을 찾는 속도를 줄였어요.",130],[5,"dev-ui","Codex","단추의 색과 간격을 맞췄어요.",150],
  [7,"design-lead","Claude","배송 조회 화면의 규칙을 정했어요.",190],[8,"design-check","Antigravity","규칙과 지금 화면이 같은지 봤어요.",200],[10,"qa-lead","Claude","배송 조회 화면은 내보내도 돼요.",40],[11,"qa-test","Codex","시험 214개가 모두 통과했어요.",45],
  [12,"release","Codex","1.8.0을 내보냈어요.",16],[20,"docs","Claude","도움말에 배송 조회를 더했어요.",70],[28,"researcher","Claude","다른 가게 일곱 곳의 결제를 비교했어요.",600],[29,"market","Claude","요즘 많이 쓰는 결제 방법을 모았어요.",620],
  [30,"reviews","Codex","손님이 불편해한 점을 모았어요.",625],[31,"prices","Antigravity","배송비를 비교했어요.",630],[41,"back-lead","Claude","주소 찾기를 새로 붙였어요.",120],[42,"back-dev","Codex","결제 기록을 남기게 했어요.",125],[43,"back-review","Claude","고친 곳이 모두 맞아요.",121]];
const CART="장바구니에서 결제까지 더 쉽게 만들어 줘";
const TASK="손님이 결제를 끝내기까지 누르는 횟수를 줄이고 싶어요.\n지금은 주소, 배송, 결제, 확인 네 단계예요. 두 단계로 줄인 화면을 그려 주세요.\n- 주소는 지난번 것을 먼저 보여 주기\n- 배송 날짜는 고르지 않아도 되게 하기";
const ANSWER="배송 조회 화면을 가게에 올렸어요.\n\n주문 내역에서 `배송 조회`를 누르면 물건이 어디쯤 있는지 보여요. 택배사 화면으로 나가지 않아도 돼요.\n\n## 새로 되는 것\n- **지금 위치:** 물건이 있는 곳과 도착할 날을 맨 위에 보여 줘요.\n- **나눠서 오는 주문:** 상자마다 따로 볼 수 있어요.\n- **문의:** 늦어지면 `문의하기`가 나와요.\n\n## 아직 안 되는 것\n- 해외 배송은 택배사 화면으로 이어져요.\n\n## 확인한 것\n시험 214개가 모두 통과했어요. **실제 택배 번호로는 세 건만** 봤어요. 오늘 나가는 주문에서 한 번 눌러 봐 주세요.\n\n"+Array.from({length:14},(_,i)=>`${i+1}. ${i+1}번째로 고친 곳: 배송이 멈춘 까닭을 한 줄로 알려 줘요`).join("\n");
const FAR="환불은 사흘 안에 돼요.\n\n카드사에 따라 하루가 더 걸릴 때가 있어요.";
const runs=(does,says)=>({status:"running",does,says,last:undefined,line_ms:undefined});

// Places for a flowchart written simply, one box after the other: down, or to the side with `LR`.
function pictureOf(code){
  const names=[...code.matchAll(/"([^"]+)"/g)].map(m=>m[1]),side=/^flowchart LR/.test(code),w=170,h=40,at=i=>side?[4+i*(w+40),4]:[4,4+i*(h+40)],end=at(names.length-1);
  return {width:end[0]+w+4,height:end[1]+h+4,nodes:names.map((name,i)=>({x:at(i)[0],y:at(i)[1],w,h,lines:[name],...(i?{}:{shape:"round"})})),
    edges:names.slice(1).map((_,i)=>{const [x,y]=at(i);return {points:side?[[x+w,y+h/2],[x+w+40,y+h/2]]:[[x+w/2,y+h],[x+w/2,y+h+40]]};})};
}

export class Shop{
  constructor(state="base"){
    this.now=Date.now();this.tag=0;this.rev=1;this.posts=[];this.log=[];this.hold=0;
    // What was sent up, by its number, and the lines of what was said to somebody here.
    this.ups=new Map();this.said=[];this.nextId=600;this.kept=new Map();this.far=[];this.drafts={};
    // A picture comes once this promise is kept.
    this.easel=null;
    const ago=m=>this.now-m*MIN,job=(id,root,up,from,to,title,min,state,x={})=>({id,root,...(up?{up}:{}),...(from?{from}:{}),to,title,ms:ago(min),state,...x});
    this.ago=ago;this.job=job;
    const reply=(id,node,name,asked,done,title,first,more="g1",graph=typeof more==="string"?more:"g1")=>({...(typeof more==="string"?{}:more),graph,graph_name:{g1:"온라인 가게",g2:"여름 할인 준비",g3:"새 이름 짓기"}[graph],id,node,name,kind:"reply",created_ms:ago(asked),finished_ms:ago(done),title,first});
    this.graphs=[["g1","온라인 가게"],["g2","여름 할인 준비"],["g3","새 이름 짓기"]].map(([id,name])=>({id,name}));
    this.open=new Set(["g1","g2"]);
    this.people=PEOPLE.map(([id,name,runtime_label,last,min])=>({id,name,runtime_label,status:"idle",archived:false,queued:0,turns:3,last,line_ms:ago(min)}));
    this.set(1,{status:"waiting",waiting_for_user:true});this.set(7,runs("파일 고치는 중","결제 단계를 넷에서 둘로 줄여 보고 있어요"));this.set(41,runs("명령 실행 중","가끔 실패하는 결제 시험을 되풀이해 보고 있어요"));
    this.jobs=[job(553,553,null,null,1,CART,13,"waiting",{done:2}),job(555,553,553,1,7,"결제 화면을 두 단계로 다시 그리기",12,"running"),job(556,553,553,1,41,"가끔 실패하는 결제 시험 고치기",11,"running")];
    this.talk=1;this.paused=false;this.map={rev:"m1",groups:GROUPS,edges:EDGES,places:PLACES};
    this.replies=[reply(536,1,"head",204,15,"배송이 어디쯤인지 볼 수 있게 해 줘","배송 조회 화면을 가게에 올렸어요.",{jobs:13,agents:7,who:[7,3,41]}),reply(530,1,"head",300,296,"사진을 여러 장 올릴 수 있어?","네, 한 상품에 열 장까지 올릴 수 있어요."),reply(521,20,"docs",1500,1490,"도움말 맞춤법 봐 줘","틀린 곳 열두 군데를 고쳤어요."),
      reply(31,2,"planner",60,50,"할인할 물건을 골라 줘","스무 가지를 골랐어요.","g2"),reply(12,1,"namer",4400,4380,"가게 이름 후보를 더 줘","부르기 쉬운 이름 여덟 개를 골랐어요.","g3")];
    this.unread=[536,31];
    this.asks=[this.ask({})];
    this.flows={536:this.shipped()};
    if(SHAPES[state])this.shaped(SHAPES[state][0]);else this[state]();
  }
  ask(more){return {graph:"g1",graph_name:"온라인 가게",id:554,node:1,name:"head",created_ms:this.ago(12),blocking:true,upstream_closed:false,paused:false,path:{first_line:CART,agents:["head"]},
    ask:{question:"회원이 아닌 손님도 주문할 수 있게 할까요?",context:"지금은 가입해야 주문할 수 있어요. 결제를 그만둔 손님 열 명 가운데 네 명이 가입 화면에서 나갔어요. 나머지 일은 답과 상관없이 이어서 해요.",recommend:"주문할 수 있게 하기",options:[{label:"주문할 수 있게 하기",detail:"휴대폰 번호로 주문을 찾아요. 가입은 주문한 뒤에 권해요"},{label:"지금처럼 가입 먼저",detail:"회원 할인은 그대로 쉽게 줄 수 있어요"},{label:"나중에 정하기",detail:"결제 화면만 먼저 고쳐요"}]},...more};}
  set(id,x){Object.assign(this.people.find(n=>n.id===id),x);this.tag++;}
  rest(){for(const n of this.people)if(n.status!=="idle")Object.assign(n,{status:"idle",waiting_for_user:false,does:undefined,says:undefined,last:PEOPLE.find(p=>p[0]===n.id)[3],line_ms:this.ago(PEOPLE.find(p=>p[0]===n.id)[4])});this.jobs=[];this.asks=[];}
  told(){this.unread=this.unread.filter(id=>id!==536);}

  // ── what is so ──
  base(){}
  fresh(){this.rest();}
  quiet(){this.rest();this.told();}
  busy(){
    this.asks=[];this.set(1,{waiting_for_user:false});this.told();this.set(3,{status:"waiting"});this.set(10,{status:"waiting"});
    for(const [id,...x] of [[4,"파일 고치는 중","주문을 만드는 곳을 하나로 모으고 있어요"],[5,"파일 고치는 중","큰 글씨에서도 단추가 보이게 고쳐요"],[11,"명령 실행 중","결제 시험 34개를 돌리고 있어요"],[12,"생각하는 중"],[43,"파일 읽는 중","고친 시험을 하나씩 읽고 있어요"]])this.set(id,runs(...x));
    const j=this.job;
    this.jobs=[j(553,553,null,null,1,CART,13,"waiting",{done:5}),j(555,553,553,1,7,"결제 화면을 두 단계로 다시 그리기",12,"running"),j(556,553,553,1,41,"가끔 실패하는 결제 시험 고치기",11,"running"),j(557,553,553,1,3,"결제 화면 구현하기",9,"waiting"),j(558,553,557,3,4,"주문 만드는 곳 정리",8,"running"),j(559,553,557,3,5,"결제 단추와 입력 칸",7,"running"),
      j(560,553,557,3,10,"결제 화면 검토",5,"waiting"),j(561,553,560,10,11,"결제 시험 돌리기",4,"running"),j(562,553,556,41,43,"고친 시험 검토",3,"running"),j(563,553,553,1,12,"미리 볼 가게 띄우기",2,"running"),j(564,564,null,null,20,"도움말에 결제 방법도 적어 줘",1,"queued")];
    this.set(20,{queued:1});
  }
  many(){
    this.asks=[this.ask({}),this.ask({id:565,node:20,name:"docs",created_ms:this.ago(4),path:{first_line:"도움말 맞춤법 봐 줘",agents:["docs"]},ask:{question:"옛 도움말 열두 쪽은 지울까요, 아니면 ‘옛 자료’로 옮겨 둘까요?",options:[]}}),
      this.ask({graph:"g2",graph_name:"여름 할인 준비",id:31,node:2,name:"planner",created_ms:this.ago(20),path:{first_line:"여름 할인을 준비해 줘",agents:["planner"]},ask:{question:"할인은 며칠 동안 할까요?",options:[{label:"일주일"},{label:"이주일"}]}}),
      this.ask({id:566,node:12,name:"release",blocking:false,created_ms:this.ago(3),ask:{question:"내보내기 전에 백업을 하나 더 만들까요?",default:"만들기",options:[{label:"만들기"},{label:"만들지 않기"}]}})];
  }
  limit(){this.asks=[];this.set(1,{waiting_for_user:false});this.told();this.set(41,{status:"waiting",limited:true,retry_at_ms:this.now+70*MIN,does:undefined,says:undefined});this.jobs[2].state="waiting";}
  error(){this.rest();this.told();this.set(1,{status:"error",failure_kind:"auth",retry_request:553});}
  halt(){const jobs=this.jobs;this.rest();this.told();this.paused=true;this.set(1,{status:"waiting"});this.jobs=jobs.map(j=>({...j,state:j.id===553?"waiting":"queued"}));}
  first(){this.rest();this.bare=true;this.talk=undefined;this.replies=this.replies.filter(r=>r.graph!=="g1");for(const n of this.people)Object.assign(n,{last:undefined,line_ms:undefined,turns:0});}
  none(){this.graphs=[];this.asks=[];this.replies=[];}
  empty(){this.rest();this.people=[];this.replies=[];this.talk=undefined;}
  // Long names and words, seven at work, three questions, an error: the most a screen has to hold.
  crowd(){
    this.busy();this.unread=[536,31,530];const three=this.asks;this.many();
    for(const n of this.people)if([4,5,7,11,41].includes(n.id))n.name=("checkout-"+n.name+"-for-the-shop").slice(0,20);
    for(const j of this.jobs)j.title=(j.title+" 그리고 배송 날짜와 쿠폰까지 한 번에 정리하기").slice(0,31)+"…";
    this.set(8,{status:"error",failure_kind:"other"});
    this.asks[0].ask.options[0].label="주문할 수 있게 하고 전화번호로 찾게 하기";void three;
  }

  // A graph of another shape: one at work for another, where anybody is joined.
  shaped(s){
    this.people=peopleOf(s).map((n,i)=>({...n,line_ms:this.ago(30+i)}));this.map=s.map;this.asks=[];this.replies=[];this.talk=1;this.jobs=[];
    const first=[...s.map.edges].sort((a,b)=>a[0]-b[0])[0],of=id=>(s.map.groups.find(g=>g.id===id)||{members:[id]}).members[0];
    if(!first)return;
    const [a,b]=first.map(of);this.talk=a;this.set(b,runs("파일 고치는 중","맡은 일을 하고 있어요"));
    this.jobs=[this.job(9,9,null,null,a,"첫 일",5,"waiting"),this.job(10,9,9,a,b,"둘째 일 정리하기",4,"running")];
  }
  // The course of the answer 536, and of others that are harder to show.
  shipped(){
    const j=(id,up,from,to,title,begun,over,state="done")=>this.job(id,536,up,from,to,title,begun,state,over===null?{}:{end:this.ago(over)});
    return {id:536,jobs:[j(536,null,null,1,"배송이 어디쯤인지 볼 수 있게 해 줘",204,15),j(537,536,1,7,"배송 조회 화면의 규칙 정하기",203,186),j(538,537,7,8,"규칙과 지금 화면 대조",195,189),j(539,536,1,3,"배송 조회 화면 구현",184,60),j(540,539,3,4,"택배사에서 위치 받아 오기",180,130),j(541,539,3,5,"화면 만들기",178,120),
      j(542,536,1,41,"배송 자료를 저장할 곳 만들기",183,121),j(543,542,41,43,"저장하는 곳 검토",140,132),j(544,539,3,10,"배송 조회 검토",110,62),j(545,544,10,11,"시험 모두 돌리기",105,88,"failed"),j(546,544,10,11,"시험 다시 돌리기",86,66),j(547,536,1,20,"도움말에 배송 조회 더하기",58,45),j(548,536,1,12,"가게에 올리기",40,16)]};
  }
  // As many pieces of work as an answer tells of, by 20 agents, one of them gone, over two days.
  long(){
    this.quiet();
    const to=[1,3,4,5,7,8,10,11,12,20,28,29,30,31,41,42,43,51,52,99],ends=["done","done","failed","done","stopped"];
    for(const [id,name] of [[51,"checkout-planner-one"],[52,"긴 이름을 가진 디자이너"]])this.people.push({id,name,runtime_label:"Codex",status:"idle",archived:false,queued:0,turns:1});
    this.flows[700]={id:700,more:12,jobs:[this.job(700,700,null,null,1,"가게를 새로 만들어 줘",3000,"done",{end:this.ago(20)}),
      ...Array.from({length:199},(_,i)=>{const at=2990-i*14.8;return this.job(701+i,700,700,to[i%7],to[i%19+1],"가게의 "+(i+1)+"번째 화면을 손님이 쓰기 쉽게 다시 만들고 시험하기",at,ends[i%5],{end:this.ago(at-[.01,3,60,14][i%4])});})]};
  }
  // By itself at a turn that is longer than what a phone asks for of the log at first.
  deep(){this.quiet();this.set(1,runs("명령 실행 중","시험을 하나씩 돌리고 있어요"));this.jobs=[this.job(553,553,null,null,1,CART,40,"running")];this.longTurn=74;}
  // An answer 600 lines back, and one of a request that is there no more.
  farBack=0;purged=null;
  distant(){this.quiet();this.farBack=330;this.replies.push(this.replyOf(300),this.replyOf(299));this.purged=299;}
  replyOf(id){return {graph:"g1",graph_name:"온라인 가게",id,node:1,name:"head",kind:"reply",created_ms:this.ago(960),finished_ms:this.ago(900),title:"환불은 며칠 걸려?",first:FAR.split("\n")[0],whole:FAR};}

  // ── what it answers ──
  status(){
    const run=this.people.filter(n=>n.status==="running").length,by={g1:{running:run,questions:this.asks.filter(q=>q.graph==="g1"&&q.blocking).length,errors:this.people.filter(n=>n.status==="error").length,retrying:0,limited:this.people.filter(n=>n.limited).length,paused:this.paused},
      g2:{running:0,questions:this.asks.filter(q=>q.graph==="g2"&&q.blocking).length,errors:0,retrying:0,limited:0,paused:false},g3:{running:0,questions:0,errors:0,retrying:0,limited:0,paused:false}};
    return Object.fromEntries(Object.entries(by).filter(([id])=>this.open.has(id)));
  }
  refuse(status,body){throw new Error(`x ${status} ${JSON.stringify(body)}`);}
  async call(method,url,body){
    // Some time, or until a promise is kept.
    if(this.hold)await (this.hold.then?this.hold:new Promise(r=>setTimeout(r,this.hold)));
    const [path,query]=url.split("?"),ask=new URLSearchParams(query);this.log.push({method,url,body});
    if(path==="/api/ping")return {ok:true,started_ms:5,build_id:"",app_version:"0.3.10"};
    if(path==="/api/graphs")return {index:{graphs:this.graphs},status:this.status(),inbox_rev:this.rev,started_ms:5};
    if(path==="/api/drawing/flow"){if(this.easel)await this.easel;return pictureOf(body.code);}
    if(path==="/api/inbox")return {questions:this.asks,replies:this.replies};
    if(path.startsWith("/api/uploads"))return this.upload(method,path.split("/")[3],body);
    const [,graph,rest]=/^\/api\/g\/([^/]+)\/(.+)$/.exec(path);
    if(method==="POST"){this.posts.push({graph,path:rest,body});return this.change(graph,rest,body);}
    if(!this.graphs.some(g=>g.id===graph))this.refuse(404,{error:"없는 그래프예요"});
    if(rest==="brief")return this.brief(graph,ask);
    if(!this.open.has(graph))this.refuse(409,{error:"아직 열지 않은 그래프예요",code:"graph_closed"});
    if(rest==="map")return graph==="g1"?this.map:{rev:"m1",groups:[],edges:[],places:[[2,0,0]]};
    if(rest==="requests")return {requests:this.requests(graph),older:false};
    const flow=/^request\/(\d+)\/flow$/.exec(rest);if(flow){const id=Number(flow[1]),open=this.jobs.filter(j=>j.root===id);if(!this.flows[id]&&!open.length)this.refuse(404,{error:"없는 요청이에요",code:"not_found"});return this.flows[id]||{id,jobs:open};}
    const one=/^request\/(\d+)$/.exec(rest);if(one){
      const id=+one[1],r=this.replies.find(r=>r.graph===graph&&r.id===id);if(id===this.purged)this.refuse(404,{error:"없는 요청이에요"});
      return {id,content:r?r.title:id===553?CART:TASK,title:r?r.title:"결제 화면을 두 단계로 다시 그리기",...(r?{reply:r.whole||r.first}:{})};
    }
    const log=/^node\/(\d+)\/log$/.exec(rest);if(log)return this.pageOf(graph,+log[1],ask);
    this.refuse(404,{error:"없어요"});
  }
  brief(graph,ask){
    const name=this.graphs.find(g=>g.id===graph).name;
    if(!this.open.has(graph))return {open:false,name,auto_resume:true,started_ms:5,inbox_rev:this.rev};
    const tag=`${graph}-${this.tag}-${this.rev}-${ask.get("node")}`;
    if(ask.get("tag")===tag)return {same:true};
    const nodes=graph==="g1"?this.people:[{id:2,name:"planner",runtime_label:"Claude",status:"idle",archived:false,queued:0,turns:2,last:"스무 가지를 골랐어요.",line_ms:this.ago(50)}];
    const n=nodes.find(n=>n.id===Number(ask.get("node"))),job=n&&this.jobs.find(j=>j.to===n.id&&j.state!=="queued");
    return {open:true,tag,build:"",started_ms:5,inbox_rev:this.rev,name,paused:graph==="g1"&&this.paused,total_turns:40,max_total_turns:4294967295,questions:this.asks.filter(q=>q.blocking).length,map:graph==="g1"?this.map.rev:"m1",nodes,
      ...(graph==="g1"?{talk:this.talk,jobs:this.jobs,...(this.more?{more_jobs:this.more}:{}),live:[]}:{jobs:[]}),
      ...(n?{node:{id:n.id,log_next_seq:this.nextSeq(graph,n.id),running_from:n.status==="running"?this.logOf(graph,n.id).find(e=>e.turn_id===9)?.seq??null:null,usage:{},draft:this.drafts[n.id]||"",waiting:n.queued?[{id:564,text:"도움말에 결제 방법도 적어 줘"}]:[],questions:this.asks.filter(q=>q.graph===graph&&q.node===n.id).map(q=>({id:q.id,text:q.ask.question})),retry_request:n.retry_request??null,...(job&&n.status==="running"?{working_on:job.id,working_for:"head",steer:"ready"}:{})}}:{})};
  }
  requests(graph){return this.replies.filter(r=>r.graph===graph).map(r=>({id:r.id,from:0,from_name:"사용자",to:r.node,to_name:r.name,status:"Answered",content:r.title,title:r.title,reply:r.first,created_ms:r.created_ms,finished_ms:r.finished_ms,created_at:"20:16:02"}));}
  // ── the logs ──
  // What was said to and by `id` before anything is sent here: whole requests, each a turn or two,
  // with the numbers that the backend gives (`turn_req` on the lines that open and close a turn).
  lines(graph,id){
    const out=[],time=ms=>new Date(ms).toTimeString().slice(0,8),n=graph==="g1"?this.people.find(n=>n.id===id):null;
    const at=(kind,text,min,x={})=>out.push({seq:out.length+1,kind,text,ms:this.ago(min),time:time(this.ago(min)),...x});
    const steps=(count,from,to,turn_id)=>{for(let i=0;i<count;i++){const min=from+(to-from)*i/count;at("Tool",i%3?`cargo test part_${i}`:"src/checkout.rs",min,{turn_id,tool_name:i%3?"Bash":"Edit",note:i%3?"시험을 돌려요":"결제 화면을 고쳐요",call_id:"c"+out.length});at("ToolResult","끝났어요",min-.01,{turn_id,call_id:"c"+(out.length-1)});}};
    const answer=(text,min,turn_id,req,to="user")=>{at("Assistant",text,min,{turn_id});at("System","턴 종료 · Opus 5.6 · 비용 $0.0123",min,{turn_id,turn_req:req});at("ReplyOut",`→ ${to} (req ${req}): ${text}`,min,{turn_id,turn_req:req,peer:to,req_id:req,folded_into:out.length-1,fold_kind:"delivered"});};
    if(this.bare)return out;
    if(id===1&&graph==="g1"){
      if(this.farBack){answer(FAR,900,1,300);steps(this.farBack,890,310,2);}
      at("UserIn","사진을 여러 장 올릴 수 있어?",300,{turn_id:3,turn_req:530,req_id:530});answer("네, 한 상품에 열 장까지 올릴 수 있어요.\n\n순서는 끌어서 바꿔요.",296,3,530);
      at("UserIn","배송이 어디쯤인지 볼 수 있게 해 줘",204,{turn_id:4,turn_req:536,req_id:536});at("Assistant","화면은 dev-lead에게, 자료를 둘 곳은 back-lead에게 맡겼어요.",203,{turn_id:4});
      at("SendOut","→ design-lead (req 537): 배송 조회 화면의 규칙을 정해 주세요.",203,{turn_id:4,peer:"design-lead",req_id:537});steps(6,202,190,4);
      at("ReplyIn","← design-lead 답장 (req 537): 규칙을 정했어요. **상자마다** 따로 보여 줘요.",186,{turn_id:5,turn_req:536,peer:"design-lead",req_id:537});at("Assistant","규칙이 나와서 화면을 만들기 시작해요.",185,{turn_id:5});steps(6,120,20,5);
      answer(ANSWER,15.01,5,536);
      if(this.longTurn){at("UserIn",CART,40,{turn_id:9,turn_req:553,req_id:553});steps(this.longTurn,39,1,9);return out;}
      if(this.jobs.some(j=>j.id===553)){
        at("UserIn",CART,13,{turn_id:6,turn_req:553,req_id:553});at("Assistant","지금 결제 화면부터 볼게요.",12.8,{turn_id:6});steps(5,12.7,12.1,6);
        at("SendOut",`→ design-lead (req 555): ${TASK}`,12,{turn_id:6,peer:"design-lead",req_id:555});at("SendOut","→ back-lead (req 556): 가끔 실패하는 결제 시험을 고쳐 주세요.",11,{turn_id:6,peer:"back-lead",req_id:556});
        if(this.asks.some(q=>q.id===554))at("SendOut","→ 사용자 (req 554): 회원이 아닌 손님도 주문할 수 있게 할까요?",11,{turn_id:6,peer:"사용자",req_id:554});
        at("Assistant","결제가 네 단계라 중간에 그만두는 손님이 많아요. **두 단계로 줄이는 안**을 design-lead가 그리고 있어요.\n\n가끔 실패하던 결제 시험은 back-lead가 함께 고쳐요.",10.9,{turn_id:6});at("System","턴 종료 · Opus 5.6 · 비용 $0.0123",10.9,{turn_id:6,turn_req:553});
      }
      return out;
    }
    const mine=graph==="g1"?this.jobs.filter(j=>j.to===id&&j.state!=="queued"):[],r=this.replies.find(r=>r.graph===graph&&r.node===id);
    if(r){at("UserIn",r.title,(this.now-r.created_ms)/MIN,{turn_id:3,turn_req:r.id,req_id:r.id});answer(r.first,(this.now-r.finished_ms)/MIN+.01,3,r.id);}
    for(const j of mine){
      const from=j.from?this.people.find(n=>n.id===j.from).name:null,ago=(this.now-j.ms)/MIN;
      at(from?"RequestIn":"UserIn",from?`← ${from} (req ${j.id}): ${j.id===555?TASK:j.title}`:j.title,ago,{turn_id:9,turn_req:j.id,req_id:j.id,...(from?{peer:from}:{})});
      if(n.says)at("Assistant","먼저 지금 화면에서 손님이 멈추는 곳을 봐요.",ago*.9,{turn_id:9});
      steps(3,ago*.8,ago*.3,9);
      if(n.says){at("Assistant",n.says,ago*.25,{turn_id:9});steps(3,ago*.2,ago*.1,9);}
    }
    return out;
  }
  // What is written down stays, whatever becomes of the work.
  written(graph,id){const key=`${graph}/${id}`;if(!this.kept.has(key))this.kept.set(key,this.lines(graph,id));return this.kept.get(key);}
  logOf(graph,id){return this.written(graph,id).concat(this.linesOf(graph,id));}
  pageOf(graph,id,ask){
    const all=this.logOf(graph,id),num=k=>ask.has(k)?Number(ask.get(k)):null,since=num("since"),before=num("before"),only=num("only");
    let entries=since!==null?all.filter(e=>e.seq>=since):only!==null?all.filter(e=>e.seq===only):all.filter(e=>before===null||e.seq<before).slice(-(before===null?num("last"):num("limit")));
    const max=num("max_text"),long=e=>max!==null&&["ToolResult","SendOut","RequestIn","ReplyIn"].includes(e.kind)&&e.text.length>max;
    entries=entries.map(e=>long(e)?{...e,text:e.text.slice(0,max),cut:true}:e);
    const n=graph==="g1"&&this.people.find(n=>n.id===id);
    return {entries,next_seq:this.nextSeq(graph,id),older:entries.length>0&&entries[0].seq>1,reset:false,dropped_entries:0,running_from:n&&n.status==="running"?all.find(e=>e.turn_id===9)?.seq??null:null};
  }
  // `id` answers what the user asked it: the lines, the reply, and nothing left to do.
  finish(node,req,text,first=text.split("\n")[0]){
    const now=Date.now(),time=new Date(now).toTimeString().slice(0,8),n=this.people.find(n=>n.id===node),job=this.jobs.find(j=>j.id===req);
    const put=(kind,text,x={})=>{const seq=this.nextSeq("g1",node);this.said.push({graph:"g1",node,e:{seq,kind,text,ms:now,time,turn_id:19,...x}});return seq;};
    const seq=put("Assistant",text);put("System","턴 종료 · Opus 5.6 · 비용 $0.0123",{turn_req:req});put("ReplyOut",`→ user (req ${req}): ${text}`,{turn_req:req,peer:"user",req_id:req,folded_into:seq,fold_kind:"delivered"});
    this.jobs=this.jobs.filter(j=>j.id!==req&&j.root!==req);delete this.drafts[node];
    Object.assign(n,{status:"idle",waiting_for_user:false,does:undefined,says:undefined,last:first,line_ms:now});this.asks=this.asks.filter(q=>q.node!==node);
    this.replies.unshift({graph:"g1",graph_name:"온라인 가게",id:req,node,name:n.name,kind:"reply",created_ms:job?job.ms:now-60000,finished_ms:now,title:job?job.title:"",first});this.tag++;this.rev++;
  }
  // ── what is sent to it ──
  upload(method,id,body){
    if(method==="POST"){id="u"+(this.ups.size+1);this.ups.set(id,{name:body.name,size:body.size,at:0});return {upload:id,offset:0,size:body.size};}
    const up=this.ups.get(id);if(!up)this.refuse(404,{error:"찾을 수 없어요",code:"missing"});
    if(method==="PUT")up.at+=body.length;
    return {offset:up.at};
  }
  linesOf(graph,id){return this.said.filter(l=>l.graph===graph&&l.node===id).map(l=>l.e);}
  nextSeq(graph,id){return 1+this.written(graph,id).length+this.linesOf(graph,id).length;}
  // As the PC writes it down: the pictures after the words, and then the other files. `joined`: the
  // request that the words went into.
  sayTo(graph,node,text,ids,joined){
    const now=Date.now(),req_id=joined??this.nextId++,files=(ids||[]).map((id,n)=>({name:this.ups.get(id).name,n})),picture=f=>/\.(png|jpe?g|webp|gif|bmp)$/i.test(f.name);
    const links=[...files.filter(picture),...files.filter(f=>!picture(f))].map(f=>`${picture(f)?"!":""}[${now}-${f.n}-${f.name}](<file:///home/me/.ai-graph-attachments/2026-12/${now}-${f.n}-${encodeURIComponent(f.name)}>)`);
    this.said.push({graph,node,e:{seq:this.nextSeq(graph,node),kind:"UserIn",text:[text,links.join("\n")].filter(Boolean).join("\n\n"),ms:now,time:new Date(now).toTimeString().slice(0,8),turn_id:19,turn_req:req_id,req_id,...(joined?{joined:true}:{})}});
    return req_id;
  }
  change(graph,rest,body){
    const said={ok:true};
    if(rest==="open"){this.open.add(graph);this.rev++;return said;}
    if(!this.open.has(graph))this.refuse(409,{error:"아직 열지 않은 그래프예요",code:"graph_closed"});
    const answer=/^question\/(\d+)\/answer$/.exec(rest);
    if(answer){
      const at=this.asks.findIndex(q=>q.graph===graph&&q.id===Number(answer[1]));
      if(at<0)this.refuse(409,{error:"질문이 이미 닫혔어요: 다른 곳에서 답했어요"});
      this.asks.splice(at,1);this.rev++;return {...said,paused:this.paused};
    }
    if(rest==="continue"){this.paused=false;this.tag++;return said;}
    if(rest==="stop_all"){this.rest();this.tag++;this.rev++;return said;}
    const stop=/^node\/(\d+)\/stop$/.exec(rest);if(stop){this.set(Number(stop[1]),{status:"idle",does:undefined,says:undefined});return said;}
    const to=/^node\/(\d+)\/message$/.exec(rest);if(to){this.talk=Number(to[1]);this.tag++;const q=body.answer_to||[];return {...said,queued:false,request_id:q[0]??this.sayTo(graph,Number(to[1]),body.content,body.attachments),answered:q};}
    const again=/^request\/(\d+)\/retry$/.exec(rest);if(again){for(const n of this.people)if(n.status==="error")Object.assign(n,{status:"idle",failure_kind:undefined,retry_request:undefined});this.tag++;return said;}
    if(/^request\/\d+\/cancel$/.test(rest)){this.jobs=this.jobs.filter(j=>j.state!=="queued");for(const n of this.people)n.queued=0;this.tag++;return said;}
    // `over`: the work had just ended.
    const steer=/^node\/(\d+)\/steer$/.exec(rest);
    if(steer){this.tag++;const id=this.sayTo(graph,Number(steer[1]),body.text||"",body.attachments,this.over?null:body.working_on);return this.over?{queued:id}:{joined:id};}
    this.refuse(404,{error:"없어요"});
  }
}
