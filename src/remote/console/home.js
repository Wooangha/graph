// The phone's own screens (phone screens spec 3, 4, 8): the home, a question, the head and the
// floor around every screen, and what comes up from below. The chat, the requests and the graph
// are shown between these by their own files.

// ── looking ──
// `S.inbox`: what `/api/inbox` said last. `S.answered`: questions answered here that it may still
// have.
async function lookOnPhone(){
  const r=S.route,here=()=>S.route===r;
  // The names of the graphs: to choose one, and now and then where they are shown.
  if(!S.graphs||S.closed||r.graph===null||S.graphsDue||(r.screen==="home"||r.screen==="map")&&Date.now()-S.graphsAt>60000){await lookAtGraphs();S.graphsDue=false;if(!here())return 0;}
  if(r.graph===null){
    const first=graphToShow();
    if(first!==null)go({screen:"home",graph:first,agent:null},true);
    render();return 5000;
  }
  if(!await lookAtBrief()||!here())return 0;
  // Before the log, so that what is new in it is known to be there.
  await lookAtInbox(S.brief||S.graphs);
  if(S.brief&&here()){
    await lookAtMap();
    if(r.screen==="requests")await lookAtTimeline();
    if(r.screen==="flow")await lookAtFlow();
    if(r.screen==="chat"&&nodeShown()){await lookAtLog(nodeShown());if(here())await reachAnswer();}
  }
  render();
  const n=agentShown();
  return r.screen==="chat"&&n&&n.status==="running"?2000:5000;
}
// The graph looked at last if it is still there, else the first that is open.
function graphToShow(){
  const all=S.graphs.index.graphs,last=lastRoute(),there=id=>all.find(g=>g.id===id);
  const g=last&&there(last.graph)||there(S.graphs.index.active_graph)||all.find(g=>S.graphs.status[g.id])||all[0];
  return g?g.id:null;
}
// What was known of the graphs left, to begin with on the way back: {brief, map}.
const leftGraphs=new Map();
function leaveGraph(graph){if(S.phone&&graph!==null&&S.brief)leftGraphs.set(graph,{brief:S.brief,map:plan.map});}
function knownGraph(graph){
  const was=S.phone&&graph!==null&&leftGraphs.get(graph);
  if(was&&was.brief.started_ms===S.startedMs){S.brief=was.brief;plan.map=was.map;}
}
// Those of the graph questions are looked at from come first, and of each the oldest.
function openQuestions(){
  const near=q=>q.graph===(S.base??S.route.graph)?0:1;
  return (S.inbox?S.inbox.questions:[]).filter(q=>!S.answered.has(qKey(q))).sort((a,b)=>near(a)-near(b)||a.created_ms-b.created_ms||a.id-b.id);
}
// The question holds its agent up; the others go on with their default.
function holding(){return openQuestions().filter(q=>q.blocking);}
function repliesHere(){return (S.inbox?S.inbox.replies:[]).filter(r=>r.graph===S.route.graph);}

// ── which answers were read (8.3) ──
let opened={text:null,by:{}};
// Another tab of this phone may have written there.
function marksHere(){
  let text="";try{text=String(localStorage.getItem("wovi.read")||"");}catch(e){}
  if(text&&text!==opened.text)opened={text,by:readMarks(text)};
  return opened.by;
}
function keepMarks(){opened.text=JSON.stringify(opened.by);try{localStorage.setItem("wovi.read",JSON.stringify(opened.by));}catch(e){}}
// What a graph said before this phone first saw it isn't new. One used before this was kept goes on
// from what it had (`wovi.seen`).
function meetGraphs(ids){
  const by=marksHere(),met=ids.filter(id=>!by[id]);
  if(!met.length)return;
  let since=pcNow();
  try{const was=JSON.parse(localStorage.getItem("wovi.seen"));if(was&&Number.isFinite(was.since))since=was.since;}catch(e){}
  for(const id of met)by[id]={since,ids:[]};
  keepMarks();
}
// An agent that is no more has no chat to read its answer in.
function isGone(r){return /^#\d+$/.test(r.name)||!!S.brief&&r.graph===S.route.graph&&!nodeOf(r.node);}
function isNews(r){return !isGone(r)&&isUnread(marksHere(),r);}
function wasRead(r){
  const of=marksHere()[r.graph],there=new Set(S.inbox.replies.filter(x=>x.graph===r.graph).map(x=>x.id));
  if(!of||of.ids.includes(r.id))return;
  of.ids=of.ids.filter(id=>there.has(id)).concat(r.id);keepMarks();
}
// An answer is read once its first line was in sight for a second.
const inSight=new Map();
function watchAnswers(){
  const at=new Map();
  if(S.phone&&S.route.screen==="chat"&&S.inbox&&log.loaded&&!document.hidden){
    const box=$("log").getBoundingClientRect();
    for(const r of repliesHere())if(r.node===S.route.agent&&isNews(r)){
      const line=log.shown.get("e"+answerLine(log.entries,r)),top=line&&(line.e.querySelector(".md")||line.e).getBoundingClientRect().top;
      if(line&&box.height&&top>=box.top-2&&top+20<=box.bottom)at.set(r.id,r);
    }
  }
  for(const id of inSight.keys())if(!at.has(id))inSight.delete(id);
  let read=false,waits=false;
  for(const [id,r] of at){
    if(!inSight.has(id))inSight.set(id,Date.now());
    if(Date.now()-inSight.get(id)>=1000){inSight.delete(id);wasRead(r);read=true;}else waits=true;
  }
  if(waits)setTimeout(watchAnswers,300);
  if(read)renderPhone();
}
$("log").addEventListener("scroll",watchAnswers,{passive:true});
// The answer the address names is looked for in the log, also further back.
async function reachAnswer(){
  const mine=log,at=S.route.at;
  for(let i=0;i<5&&log.jump&&answerAt(at)===null&&log.older;i++){await loadOlder();if(mine!==log)return;}
  if(log.jump&&answerAt(at)===null){log.jump=false;const r=repliesHere().find(r=>r.id===at);if(r)wasRead(r);}
}
function answerAt(request){
  const r=repliesHere().find(r=>r.id===request);
  return r?answerLine(log.entries,r):null;
}

// ── the screen ──
// While a finger is on the page it stays as it is.
let finger={on:false,due:false};
function touched(e){
  finger.on=e.touches.length>0;
  if(!finger.on&&finger.due)setTimeout(()=>{if(finger.due&&!finger.on)renderPhone();},60);
  // What is pressed may be taken off the page meanwhile: then only it is told of the end.
  if(e.type==="touchstart"&&e.target&&e.target!==window)for(const kind of ["touchend","touchcancel"])e.target.addEventListener(kind,touched,{once:true,passive:true});
}
for(const kind of ["touchstart","touchend","touchcancel"])window.addEventListener(kind,touched,{capture:true,passive:true});
let pageOf=null;
function renderPhone(){
  $("topbar").hidden=!S.phone;
  if(!S.phone){$("page").hidden=$("bottom").hidden=true;hideSheet();return;}
  facesOf(S.brief?S.brief.nodes:[],plan.map?plan.map.groups:[]);
  beads.room=8;
  const route=routeHash(S.route),held=finger.on&&pageOf===route;
  finger.due=held;
  if(!held){
    pageOf=route;
    show($("topbar"),headNow());
    $("page").classList.toggle("p-full",mapShown());
    const page=pageNow(),floor=floorNow();
    $("page").hidden=page===null;if(page)inPlace(()=>show($("page"),page));
    $("bottom").hidden=floor===null;show($("bottom"),floor);
    band($("mapBand"),mapShown()&&S.brief&&S.brief.paused?{text:"그래프가 멈춰 있어요",button:"이어서 진행"}:null,goOn);
  }
  renderSheet();
  if(!S.titled)focusTitle();
}
// What is read stays where it is when something above it comes or goes; at the top, the new shows.
function inPlace(change){
  const box=$("page"),top=box.scrollTop;
  if(top<=24){change();return;}
  const edge=box.getBoundingClientRect().top,held=[...box.querySelectorAll(KEEPS)].find(e=>e.getBoundingClientRect().bottom>edge),was=held&&held.getBoundingClientRect().top;
  change();
  if(held&&held.isConnected){const by=held.getBoundingClientRect().top-was;if(by)box.scrollTop+=by;}
}
const KEEPS=".p-map,.p-item,.p-pal,.p-kid,.p-job,.p-sec,.p-q,.p-pills,.p-rest,.p-first,.p-option,.p-field";
// For one who listens: what the new screen is. Not when something else took the focus already.
function focusTitle(){
  const title=document.querySelector("#screen h1"),on=document.activeElement;
  if(on&&on!==document.body&&on.id==="msg"){S.titled=true;return;}
  if(title&&sheet.render===null){S.titled=true;title.focus({preventScroll:true});}
}
function graphName(){
  if(S.brief)return S.brief.name;
  if(S.closed)return S.closed.name;
  const g=S.graphs&&S.graphs.index.graphs.find(g=>g.id===S.route.graph);
  return g?g.name:"Wovi";
}
function headNow(){
  const r=S.route,b=S.brief,n=agentShown();
  if(connect.on||r.graph===null)return topHome("Wovi",null,connect.on?null:openMore);
  if(r.screen==="chat"){
    const node=nodeShown(),running=n&&n.status==="running";
    return topInside({key:"chat",who:n?n.id:null,name:n?n.name:graphName(),sub:n&&b?h("span",{key:"sub",live:()=>stateLine(n,b.jobs,pcNow())}):null,now:node&&node.steering?STEERING:null,
      side:running&&h("button",{class:"p-icon p-press",id:"stopGo",key:"stop",needs:true,"aria-label":`${n.name} 중지`,on:()=>stopAgent(n)},icon("stop",22,2.4)),more:openMore});
  }
  if(r.screen==="ask"){
    const q=askShown(),list=holding(),at=q?list.findIndex(x=>qKey(x)===qKey(q)):-1;
    return topInside({key:"ask",quiet:true,who:q?askFace(q,36):null,name:q?q.name:"질문",sub:q&&(q.path&&q.path.first_line?`“${q.path.first_line}”`:q.graph_name),press:q?()=>openAgent(q.graph,q.node):null,
      side:list.length>1&&at>=0&&h("span",{class:"p-by p-num p-none p-at",key:"at","aria-label":`질문 ${list.length}개 가운데 ${at+1}번째`},`${at+1}/${list.length}`)});
  }
  if(r.screen==="flow")return flowHead();
  if(r.screen==="requests")return topInside({key:"requests",name:"주고받은 일",sub:graphName()});
  const other=S.inbox?S.inbox.replies.filter(x=>x.graph!==r.graph&&isNews(x)).length:0;
  return topHome(graphName(),openGraphs,openMore,other);
}
function floorNow(){
  const r=S.route;
  if(connect.on)return null;
  if(r.screen==="ask")return askFloor();
  if(BESIDE[r.screen]&&S.graphs)return dock(r.screen==="map"?"map":"home",S.brief&&r.graph!==null?talkTo(S.brief,plan.map):null,openFloor);
  return null;
}
function openFloor(to){
  const r=S.route;
  if(to==="who"){openWho();return;}
  if(to==="talk"){speakTo(talkTo(S.brief,plan.map));return;}
  if(to===r.screen||r.graph===null){$("page").scrollTo({top:0,behavior:glide()});return;}
  // The one takes the place of the other: from both the phone's back leaves.
  if(r.graph!==null)go({screen:to,graph:r.graph,agent:null},true);
}
function speakTo(agent){openAgent(S.route.graph,agent);$("msg").focus();}
// `null`: another file's part of the page shows.
function pageNow(){
  const r=S.route;
  if(connect.on)return null;
  if(r.screen==="ask")return askPage();
  if(S.graphs&&!S.graphs.index.graphs.length)return [greet("아직 그래프가 없어요","PC의 Wovi에서 만들면 여기에 보여요")];
  if(S.closed)return closedPage(S.closed);
  if(r.screen==="map"||r.screen==="flow")return S.brief?r.screen==="map"?mapPage(S.brief):flowPage():[h("p",{class:"p-wait",key:"wait"},"불러오는 중…")];
  if(r.screen!=="home"&&r.graph!==null)return null;
  return S.brief?homePage(S.brief):[h("p",{class:"p-wait",key:"wait"},"불러오는 중…")];
}
function greet(one,rest,...more){return h("div",{class:"p-hello",key:"hello"},h("h1",{key:"one",tabindex:"-1","aria-live":"polite"},one),rest&&h("p",{key:"rest"},rest),more);}
// Opening it can start work again, so only the button does.
function closedPage(c){
  const graph=S.route.graph,busy=S.opening===graph;
  return [greet("아직 열지 않은 그래프예요",c.auto_resume?"열면 남은 작업이 이어져요":"열면 에이전트와 이야기할 수 있어요",
    h("div",{class:"p-do",key:"do"},bigButton(busy?"여는 중…":"열기",()=>openGraph(graph),busy?{why:"여는 중…"}:{}))),pastAnswers(10)];
}
async function openGraph(graph){
  S.opening=graph;render();
  const done=await act("POST",graphPath(graph,"open"),{});
  S.opening=null;S.graphsDue=true;render();kick();return done;
}

// ── the home ──
function homePage(b){
  if(!b.nodes.some(n=>!n.archived))return [greet("에이전트가 없어요","PC의 Wovi에서 추가하면 여기에 보여요")];
  const replies=repliesHere(),news=replies.filter(isNews),asks=holding(),later=openQuestions().filter(q=>!q.blocking);
  const now=workNow(b,pcNow()),bad=b.nodes.filter(n=>!n.archived&&faceState(n)==="error");
  const [one,rest]=headline(b,{news:news.length,asks:asks.length,last:replies.length?replies[0].finished_ms:null,now:pcNow(),links:!!plan.map&&plan.map.edges.length>0});
  const cards=now.cards.length+(now.other?1:0);
  return [greet(one,rest,b.paused&&h("div",{class:"p-do",key:"do"},bigButton("이어서 진행",goOn))),
    bad.map(troubleCard),
    asks.length>0&&askCard(asks[0]),
    asks.length>1&&restRow("asks",`질문 ${asks.length-1}개 더`,()=>openQuestion(asks[1])),
    news.length>0&&[title("새 답"),h("section",{class:"p-card p-list",key:"news"},news.slice(0,3).map(replyRow))],
    news.length>3&&restRow("news",`새 답 ${news.length-3}개 더`,openRequests),
    cards>0&&[title("지금 하는 일"),now.cards.map(workCard),now.other&&workCard(now.other)],
    now.rest>0&&restRow("jobs",`하는 일 ${now.rest}개 더`,()=>openFloor("map")),
    later.length>0&&[title("이렇게 정하고 하는 중"),h("div",{key:"later"},later.map(q=>h("button",{class:"p-item p-press",key:qKey(q),on:()=>openQuestion(q)},askFace(q,38),
      h("span",{class:"p-grow"},h("span",{class:"p-said p-two"},mdBare(q.ask.question)),h("span",{class:"p-by p-one"},[q.name,q.graph!==S.route.graph&&q.graph_name,`답이 없으면 “${q.ask.default}”`].filter(Boolean).join(" · "))),h("span",{class:"p-mid"},icon("next",16,2.2)))))],
    !replies.length&&!cards&&!asks.length&&!bad.length&&!b.paused&&[title("이렇게 시작해 보세요"),h("div",{key:"first"},FIRST.map(text=>h("button",{class:"p-first p-press",key:text,on:()=>startWith(text)},h("span",{class:"p-grow"},text),icon("into",17,2.2)))),
      h("p",{class:"p-by p-note",key:"how"},"누르면 입력 칸에 들어가요. 고친 뒤 보낼 수 있어요")],
    pastAnswers(news.length||cards?3:10)];
}
const FIRST=["작업 폴더에 무엇이 있는지 알려 줘","지금 할 만한 일을 세 가지 골라 줘"];
// Into the box of the chat, not sent: unless something is being written there.
function startWith(text){
  const to=talkTo(S.brief,plan.map);if(to===null)return;
  openAgent(S.route.graph,to);writeIn(text);$("msg").focus();
}
function writeIn(text){
  const was=$("msg").value;
  $("msg").value=was.trim()&&was!==text?`${was}\n${text}`:text;$("msg").oninput();
}
// Why an agent stopped, and what helps.
function trouble(n){return {auth:"로그인이 필요해요. PC의 Wovi에서 로그인해 주세요","not-installed":"CLI가 없어요. PC의 Wovi에서 설치해 주세요"}[n.failure_kind]||"오류로 멈췄어요";}
function troubleCard(n){
  const more=n.retry_request;
  return h("section",{class:"p-card p-work",key:"bad "+n.id},h("button",{class:"p-job p-press",key:"top",on:()=>openAgent(S.route.graph,n.id)},faceOf(n.id,38),
    h("span",{class:"p-grow"},h("span",{class:"p-by"},n.name),h("span",{class:"p-b p-why2"},trouble(n))),icon("next",18,2.2)),
    more!=null&&h("button",{class:"p-again p-press",key:"again",needs:true,on:()=>tryAgain(more)},{auth:"로그인했으면 다시 시도","not-installed":"설치했으면 다시 시도"}[n.failure_kind]||"다시 시도"));
}
function restRow(key,text,on){return h("button",{class:"p-rest p-press",key:"rest "+key,on},h("span",{class:"p-grow"},text),icon("next",16,2.2));}
function workCard(c){
  const graph=S.route.graph;
  return h("section",{class:"p-card p-work",key:"work "+(c.id??"other")},
    c.id==null?h("p",{class:"p-t",key:"top"},"그 밖에 하는 일"):h("button",{class:"p-job p-press",key:"top",on:()=>openAgent(graph,c.to)},face(c.to,38,{state:faceState(nodeOf(c.to))}),
      h("span",{class:"p-grow"},h("span",{class:"p-t p-one"},c.title||"맡긴 일"),h("span",{class:"p-by p-one"},h("span",null,`${nameOf(c.to)} · `),h("span",{swap:true},c.sub))),icon("next",18,2.2)),
    c.rows.length>0&&workRows(c.rows),
    c.more>0&&restRow("more",`${c.more}명이 더 일해요`,()=>c.id==null?openFloor("map"):openAgent(graph,c.to)));
}
function replyRow(r){
  const told=r.kind==="default",gone=isGone(r),known=S.brief&&nodeOf(r.node);
  return answerRow({key:"r"+r.id,who:r.node,face:known||S.brief&&gone?null:strangeFace(r.name,38),name:gone?"지운 에이전트":r.name,
    text:told?`답이 없어서 “${r.first||""}”로 했어요`:r.first||"답했어요",ask:r.title,when:()=>answeredWords(r.finished_ms,pcNow()),fresh:isNews(r),on:known?()=>openAgent(r.graph,r.node,told?null:r.id):null});
}
function pastAnswers(most){
  const old=repliesHere().filter(r=>!isNews(r)||S.closed);
  return old.length>0&&[title("지난 답"),h("div",{key:"past"},old.slice(0,most).map(replyRow)),!S.closed&&restRow("past","주고받은 일 모두 보기",openRequests)];
}
function openRequests(){go({screen:"requests",graph:S.route.graph,agent:null});}

// ── questions ──
// What is being answered, by question: {pick, text, tried, busy, fail, closed, q}. It
// outlives every refresh, and the question itself (mobile spec 2.5).
const answers=new Map();
function answerOf(q){const k=qKey(q);if(!answers.has(k))answers.set(k,{pick:null,text:"",tried:null,busy:false,fail:null,q});return answers.get(k);}
function openQuestion(q){go({screen:"ask",graph:q.graph,agent:null,ask:q.id});}
function askKey(){return `${S.route.graph}/${S.route.ask}`;}
// The question of this screen, also one that was closed since it was opened.
function askShown(){return openQuestions().find(q=>qKey(q)===askKey())||(answers.get(askKey())||{}).q||null;}
function askOpen(){return openQuestions().some(q=>qKey(q)===askKey())&&!(answers.get(askKey())||{}).closed;}
function askFace(q,size){return q.graph===S.route.graph&&nodeOf(q.node)?faceOf(q.node,size,true):strangeFace(q.name,size);}
function askShut(q){return limited()&&!!S.graphs&&!S.graphs.status[q.graph];}
function choose(q,label){const a=answerOf(q);if(a.busy)return;a.pick=a.pick===label?null:label;a.fail=null;buzz(8);render();}
// Among the choices the arrows go from one to the next.
function choices(e){
  const by={ArrowDown:1,ArrowRight:1,ArrowUp:-1,ArrowLeft:-1}[e.key],all=[...e.currentTarget.querySelectorAll("button:not(:disabled)")],at=all.indexOf(e.target);
  if(!by||at<0)return;
  e.preventDefault();all[(at+by+all.length)%all.length].focus();
}
function askCard(q){
  const a=answerOf(q),options=q.ask.options||[],picked=options.find(o=>o.label===a.pick);
  const wide=options.length>5||options.some(o=>seenLetters(o.label).length>18);
  return h("section",{class:"p-card p-asks",key:"ask "+qKey(q),"aria-label":`${q.name}의 질문`},
    h("button",{class:"p-from p-press",key:"from",on:()=>openQuestion(q)},askFace(q,34),
      h("span",{class:"p-grow"},h("span",{class:"p-by p-one"},h("b",null,q.name),h("span",{live:()=>` · ${q.graph!==S.route.graph?q.graph_name+" · ":""}${pastWords(q.created_ms,pcNow())}`})),q.path&&q.path.first_line&&h("span",{class:"p-by p-one"},`“${q.path.first_line}”`)),
      h("span",{class:"p-more"},"자세히"),icon("next",16,2.4)),
    h("p",{class:"p-q",key:"q"},mdBare(q.ask.question)),
    askShut(q)?openFirst(q):options.length?[h("div",{class:"p-pills"+(wide?" p-tall":""),key:"pills",role:"group","aria-label":"선택지",keys:choices},options.map((o,i)=>pill(o.label,a.pick===o.label,q.ask.recommend===o.label,()=>choose(q,o.label),picked?o===picked:!i))),
      unfold(!!picked,picked&&picked.detail&&h("p",{class:"p-what2"},picked.detail),a.text.trim()&&h("p",{class:"p-what2"},`쓴 글도 함께 보내요: ${a.text.trim()}`),bigButton(a.busy?"보내는 중…":"보내기",()=>answerQuestion(q),a.busy?{why:"보내는 중…"}:{}))]
      :bigButton("답하기",()=>{openQuestion(q);const t=$("askText");if(t)t.focus();}),
    a.fail&&h("p",{class:"p-by p-fail",key:"fail",role:"status"},a.fail));
}
// A phone can't answer for a graph that isn't open (mobile spec 4.4): it opens it first.
function openFirst(q){return h("div",{key:"open"},h("p",{class:"p-what2"},"아직 열지 않은 그래프예요"),bigButton(S.opening===q.graph?"여는 중…":"열기",()=>openGraph(q.graph),S.opening===q.graph?{why:"여는 중…"}:{}));}
// What to know before answering.
function askNotes(q){
  const now=pcNow(),status=S.graphs&&S.graphs.status[q.graph],paused=S.brief?S.brief.paused:status?status.paused:q.paused;
  const n=q.graph===S.route.graph&&S.brief?S.brief.nodes.find(n=>n.id===q.node):null,at=n?n.retry_at_ms:null;
  return [n&&n.limited&&`답해도 ${at!=null&&at>now?timeWords(at,now)+"에":"한도가 풀리면"} 이어서 해요`,paused&&"그래프가 멈춰 있어서 이어서 진행하면 전해져요",
    q.upstream_closed&&"맡긴 일은 이미 끝났어요. 답하면 이 에이전트만 이어서 일해요",!q.blocking&&q.ask.default!=null&&`답이 없으면 “${q.ask.default}”로 해요`].filter(Boolean);
}
function askPage(){
  const q=askShown();
  if(!q)return S.inbox?[greet("이미 닫힌 질문이에요","다른 곳에서 답했거나 일이 끝났어요")]:[h("p",{class:"p-wait",key:"wait"},"불러오는 중…")];
  const a=answerOf(q),open=askOpen(),options=q.ask.options||[],steps=(q.path&&q.path.agents||[]);
  return [h("h1",{class:"p-ask md",key:"q",tabindex:"-1",whole:qKey(q)},()=>[mdElement(q.ask.question)]),
    q.ask.context&&h("div",{class:"p-why",key:"why",whole:qKey(q)},()=>[mdElement(q.ask.context)]),
    steps.length>1&&h("p",{class:"p-by",key:"path"},steps.join(" › ")),
    open&&askNotes(q).map(text=>h("p",{class:"p-by p-warn p-note",key:text},text)),
    options.length>0&&h("div",{class:"p-options",key:"options",role:"radiogroup","aria-label":"선택지",keys:choices},options.map((o,i)=>h("button",{class:"p-option p-press",key:o.label,role:"radio",disabled:!open,needs:open?true:null,"aria-checked":String(a.pick===o.label),tabindex:(a.pick===null?!i:a.pick===o.label)?"0":"-1",on:()=>choose(q,o.label)},
      h("i",{class:"p-radio"}),h("span",{class:"p-grow"},h("span",{class:"p-b"},o.label,q.ask.recommend===o.label&&h("i",{class:"p-best"},"추천")),o.detail&&h("span",{class:"p-by"},o.detail))))),
    h("div",{class:"p-field",key:"field",whole:qKey(q)},()=>askField(q)),
    h("p",{class:"p-by p-note",key:"note"},"비밀번호나 키는 적지 마세요")];
}
function askField(q){
  const a=answerOf(q),t=el("textarea");
  t.rows=1;t.id="askText";t.value=a.text;t.placeholder=(q.ask.options||[]).length?"직접 쓰거나 덧붙이기":"답을 적어 주세요";t.setAttribute("aria-label","답");
  t.oninput=()=>{a.text=t.value;a.fail=null;t.style.height="auto";t.style.height=t.scrollHeight+"px";render();};
  return t;
}
function askFloor(){
  const q=askShown();
  if(!q||!askOpen()){
    if(!S.inbox)return null;
    const words=q&&answerOf(q).text.trim(),lost=q&&answerOf(q).lost;
    return h("div",{class:"p-foot",key:"gone"},q&&h("p",{class:"p-by p-fail",key:"fail",role:"status"},lost?"답이 이미 전해졌을 수 있어요":"질문이 이미 닫혔어요"),lost?bigButton("대화 보기",()=>openAgent(q.graph,q.node)):words?bigButton("대화로 보내기",()=>{answers.delete(qKey(q));openAgent(q.graph,q.node);writeIn(words);$("msg").focus();}):bigButton("홈으로",()=>go({screen:"home",graph:S.base??S.route.graph,agent:null},true)));
  }
  if(askShut(q))return h("div",{class:"p-foot",key:"shut"},openFirst(q));
  const a=answerOf(q),any=a.pick!==null||!!a.text.trim();
  return h("div",{class:"p-foot",key:"send"},a.fail&&h("p",{class:"p-by p-fail",key:"fail",role:"status"},a.fail),
    bigButton("보내기",()=>answerQuestion(q),{why:a.busy?"보내는 중…":any?null:(q.ask.options||[]).length?"하나를 골라 주세요":"답을 적어 주세요"}),
    h("button",{class:"p-plain p-press",key:"free",needs:a.busy?"off":true,on:()=>answerQuestion(q,true)},"알아서 해 주세요"));
}
async function answerQuestion(q,free){
  const k=qKey(q),a=answerOf(q),text=a.text.trim(),body=free?{delegate:true}:{...(a.pick!==null?{choice:a.pick}:{}),...(text?{text}:{})};
  if(a.busy||!Object.keys(body).length)return;
  // The same answer pressed again after a lost one goes with the same id.
  const look=JSON.stringify(body),was=life;
  if(!a.tried||a.tried.look!==look)a.tried={look,id:newId()};
  a.busy=true;a.fail=null;render();
  let done=null,error=null;
  try{done=await api("POST",graphPath(q.graph,`question/${q.id}/answer`),{...body,client_id:a.tried.id});}catch(e){error=e;}
  a.busy=false;
  if(was!==life)return;
  // Nobody said whether it arrived.
  if(error&&!error.unsent&&(!error.status||error.status>=500))a.lost=true;
  if(error){
    if(error.code==="graph_closed"){delete S.graphs.status[q.graph];S.graphsDue=true;}
    else if(error.status===409&&error.message.startsWith("질문이 이미 닫혔어요"))a.closed=true;
    else if(error.kind!=="auth")a.fail=error.status===409?error.message:"보내지 못했어요. 다시 보내 주세요";
    render();kick();return;
  }
  S.answered.add(k);answers.delete(k);buzz([10,40,14]);
  toast(done.paused?"답했어요. 이어서 진행하면 전해져요":"답을 보냈어요",4000,{face:askFace(q,34),sub:free?"알아서 해 주세요":[a.pick,text].filter(Boolean).join(" · "),on:()=>openAgent(q.graph,q.node)});
  // The next one that somebody waits for, else back to where it was opened.
  if(S.route.screen==="ask"&&askKey()===k){const next=holding()[0];if(next)go({screen:"ask",graph:next.graph,agent:null,ask:next.id},true);else back();}
  render();kick();
}
// Those no longer in the inbox are forgotten, but for one with words in it that is looked at.
function tidyAnswers(){
  const open=new Set(S.inbox.questions.map(qKey));
  for(const k of S.answered)if(!open.has(k))S.answered.delete(k);
  for(const [k,a] of answers)if(!open.has(k)&&!a.busy&&!(S.route.screen==="ask"&&k===askKey()&&(a.text.trim()||a.pick!==null)))answers.delete(k);
}

// ── what comes up from below ──
function sheetTitle(text){return h("h2",{key:"title"},text);}
function sheetRow(key,text,on,{sub,side,bad,needs,current}={}){
  return h("button",{class:"p-line p-press"+(bad?" p-bad":""),key,"aria-current":current?"true":null,needs,on},h("span",{class:"p-grow"},h("span",{class:"p-one"+(current?" p-b":"")},text),sub&&h("span",{class:"p-by p-one"},sub)),side,current&&icon("check",20,2.4));
}
function openGraphs(){
  S.graphsDue=true;kick();
  openSheet("그래프",()=>[sheetTitle("그래프"),S.graphs?S.graphs.index.graphs.map(g=>{
    const news=S.inbox?S.inbox.replies.filter(r=>r.graph===g.id&&isNews(r)).length:0;
    return sheetRow("g "+g.id,g.name,()=>go({screen:"home",graph:g.id,agent:null}),{sub:graphLine(S.graphs.status[g.id]),side:news>0&&g.id!==S.route.graph&&h("span",{class:"p-by p-new p-none p-num"},`새 답 ${news}개`),current:g.id===S.route.graph});
  }):h("p",{key:"wait"},"받는 중…")]);
}
let keptOpen=false;
function openWho(){
  keptOpen=false;
  openSheet("누구에게 말할까요?",()=>{
    const all=S.brief?S.brief.nodes:[],here=all.filter(n=>!n.archived),kept=all.filter(n=>n.archived),talk=S.brief?talkTo(S.brief,plan.map):null;
    const recent=[...new Set([talk,...repliesHere().map(r=>r.node)])].filter(id=>here.some(n=>n.id===id)).slice(0,3),rest=here.filter(n=>!recent.includes(n.id));
    const row=n=>personRow(n,()=>speakTo(n.id),{line:stateLine(n,S.brief.jobs,pcNow()),side:[n.queued>0&&h("span",{class:"p-by p-none p-num"},`대기열 ${n.queued}`),n.id===talk&&icon("check",20,2.4)]});
    return [sheetTitle("누구에게 말할까요?"),recent.map(id=>row(nodeOf(id))),rest.length>0&&[h("p",{class:"p-sec",key:"others"},"다른 에이전트"),rest.map(row)],
      kept.length>0&&[h("button",{class:"p-rest p-press",key:"kept","aria-expanded":String(keptOpen),on:()=>{keptOpen=!keptOpen;renderSheet();}},h("span",{class:"p-grow"},`보관한 에이전트 ${kept.length}명`),icon(keptOpen?"less":"down",16,2.2)),keptOpen&&kept.map(row)]];
  });
}
let version="";
function openMore(){
  const chat=S.route.screen==="chat",who=chat?agentShown():null;
  ping().then(j=>{version=`Wovi ${j.app_version}`;renderSheet();},()=>{});
  openSheet(who?who.name:"더 보기",()=>{const n=who&&(nodeOf(who.id)||who),busy=S.brief&&S.brief.nodes.some(n=>n.status==="running"||n.queued);return [
    n&&h("div",{class:"p-line",key:"who"},faceOf(n.id,52),h("span",{class:"p-grow"},h("span",{class:"p-n2 p-one"},n.name),h("span",{class:"p-by",live:()=>stateLine(n,S.brief?S.brief.jobs:[],pcNow())}))),
    n&&sheetRow("map","그래프에서 보기",()=>showOnMap(n.id)),
    S.brief&&!chat&&sheetRow("requests","주고받은 일 모두 보기",openRequests),
    n&&n.status==="running"&&sheetRow("stop","하던 일 중지",()=>stopAgent(n),{bad:true,needs:true}),
    busy&&!chat&&sheetRow("all","모두 중지",stopAll,{bad:true,needs:true}),
    installer&&!chat&&sheetRow("install","홈 화면에 추가",()=>{const e=installer;installer=null;closeSheet();e.prompt();}),
    // Also while the PC can't be reached: then only this phone forgets.
    PHONE_PORT&&!chat&&sheetRow("leave","이 기기 연결 끊기",disconnect,{bad:true}),
    n?h("p",{class:"p-by p-note",key:"runs"},`실행 환경: ${n.runtime_label}`):[h("p",{class:"p-by p-note",key:"note"},"터미널, 세션 초기화, 에이전트 추가는 PC에서 할 수 있어요"),h("p",{class:"p-by p-note",key:"version"},version)]];});
}
// Asks with what was given to it, as it was written: its short name may say something else.
async function stopAgent(n){
  const graph=S.route.graph,node=nodeShown(),id=node&&node.id===n.id?node.working_on:null,job=id!=null&&S.brief.jobs?S.brief.jobs.find(j=>j.id===id):null;
  const given={text:null,long:false,fail:null},gave=S.brief&&S.brief.jobs?S.brief.jobs.filter(j=>j.from===n.id&&j.end==null).length:0;
  if(id!=null)api("GET",graphPath(graph,`request/${id}`)).then(j=>{given.text=String(j.content||"");given.long=seenLetters(given.text.slice(0,400)).length>60||given.text.split("\n").length>2;renderSheet();},()=>{given.fail="맡긴 글을 받지 못했어요";renderSheet();});
  if(await askSheet({title:`${n.name}의 일을 중지할까요?`,job:job&&job.title,given:id!=null?()=>given:undefined,
    text:(gave?`맡긴 일 ${gave}개와 기다리던 메시지도 함께 중지돼요.`:"기다리던 메시지도 사라져요.")+" 지금까지 한 것은 남아요.",yes:"중지",no:"계속하기"}))act("POST",graphPath(graph,`node/${n.id}/stop`),{},"중지했어요");
}

// ── from one screen to the next (3.5) ──
// How the screen comes: `p-push` further in, `p-pop` back, `p-fade` beside it.
const BESIDE={graphs:1,home:1,map:1};
function comes(was,r,deeper){return was.screen==="ask"&&r.screen==="ask"||was.graph!==r.graph&&BESIDE[r.screen]||BESIDE[was.screen]&&BESIDE[r.screen]?"p-fade":deeper?"p-push":"p-pop";}
function moveScreen(how){
  const e=$("screen");
  e.classList.remove("p-push");e.classList.remove("p-pop");e.classList.remove("p-fade");
  void e.offsetWidth;e.classList.add(how);
}
$("screen").addEventListener("animationend",e=>{if(e.target===$("screen"))for(const c of ["p-push","p-pop","p-fade"])$("screen").classList.remove(c);});
// Where each screen of ours was scrolled to, for whoever comes back to it.
const places=new Map();
function leavePage(r){if(!$("page").hidden)places.set(routeHash(r),$("page").scrollTop);}
function atPlace(r,back){$("page").scrollTop=back&&places.get(routeHash(r))||0;}

// ── what is said for a moment (3.4) ──
// On a phone: over the floor, or over what one writes in. `more`: {face, sub, on}.
// Over the floor, and over what stands on it (a band over the box, what the graph says of the one
// chosen): the buttons there stay in reach.
function seatToast(){
  if(!S.phone)return;
  const tops=["queue","askBand","steerBand","sendFail","chips","composer","bottom"].map(id=>$(id).getBoundingClientRect()).filter(r=>r.height).map(r=>r.top);
  $("toast").style.bottom=(tops.length?Math.max(0,innerHeight-Math.min(...tops)):0)+10+"px";
}
function dressToast(t,text,more){
  const {face:who,sub,on}=more||{};
  seatToast();
  t.replaceChildren(h(on?"button":"div",{class:"p-toast"+(on?" p-press":""),on:on&&(()=>{t.classList.remove("on");on();})},who,h("span",{class:"p-grow"},h("span",{class:"p-b"+(sub?" p-one":"")},text),sub&&h("span",{class:"p-by p-one"},sub))));
}
// What ended while something else was looked at. `was`: the replies known before.
function tellNews(was,now){
  if(!was||!S.phone||document.hidden)return;
  const known=new Set(was.map(r=>r.graph+"/"+r.id)),r=now.find(r=>!known.has(r.graph+"/"+r.id)&&isNews(r));
  // It is there to be seen already.
  if(!r||S.route.graph===r.graph&&(S.route.screen==="home"||S.route.agent===r.node))return;
  toast(`${subject(r.name)} 답했어요`,4000,{face:r.graph===S.route.graph&&nodeOf(r.node)?faceOf(r.node,34,true):strangeFace(r.name,34),sub:r.first,on:()=>openAgent(r.graph,r.node,r.id)});
}

// Esc closes one thing after the other: the sheet (`cancel`), what was chosen, the screen.
document.addEventListener("keydown",e=>{
  if(!S.phone||e.key!=="Escape"||e.isComposing||e.defaultPrevented||connect.on||sheet.render!==null||$("sheet").open)return;
  const on=document.activeElement,q=S.route.screen==="ask"?askShown():S.route.screen==="home"?holding()[0]:null,a=q&&answers.get(qKey(q));
  if(on&&on.tagName==="TEXTAREA")on.blur();
  else if(mapShown()&&plan.pick!==null)unpick();
  else if(a&&a.pick!==null&&!a.busy){a.pick=null;render();}
  else if(S.route.graph!==null&&S.route.screen!=="home")back();
});
