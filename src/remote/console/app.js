// The screens: which one shows, on a phone and on a wide page, and what each looks at.
// `route` is the graph and the agent looked at, and on a phone the screen. `tab` is the wide
// page's, `sub` the phone's `목록 · 그래프 · 타임라인`, the same for every graph. `order`: the agents as the phone lists them.
const S={route:{screen:"graphs",graph:null,agent:null},phone:false,tab:"log",sub:"agents",graphs:null,graphsAt:0,brief:null,tag:"",closed:null,order:null,startedMs:null,briefAt:0};
const PHONE=matchMedia("(max-width:760px),(max-height:500px)");
function agentShown(){return S.brief&&S.brief.nodes.find(n=>n.id===S.route.agent)||null;}
// What `brief` says besides about the agent shown: not that of the one looked at before.
function nodeShown(){const node=S.brief&&S.brief.node;return node&&node.id===S.route.agent?node:null;}
function chatShown(){return S.route.agent!==null&&(S.phone?S.route.screen==="chat":S.tab==="log");}
function timelineShown(){return S.route.graph!==null&&(S.phone?S.route.screen==="agents"&&S.sub==="timeline":S.tab==="timeline");}
function questionsShown(){return S.phone?S.route.screen==="questions":S.tab==="ask";}

// ── moving ──
// An entry of the history knows where it was opened from, so `‹` can step back to it when that
// is the screen above, and the phone's own back does the same.
function go(r,replace){
  const from=routeHash(S.route),to=routeHash(r);
  if(replace)history.replaceState(history.state,"",to);
  else if(to!==location.hash)history.pushState({from},"",to);
  enter(r);
}
function back(){
  const up=parentRoute(S.route),to=routeHash(up);
  if(history.state&&history.state.from===to)history.back();
  else{history.replaceState(null,"",to);enter(up);}
}
window.addEventListener("popstate",()=>{
  closeDialogs();
  // Another code opened in this tab: only the address changed.
  const pair=PHONE_PORT?takePair():null;
  if(pair){history.replaceState(null,"",routeHash(S.route));showConnect({code:pair.code});return;}
  enter(parseRoute(location.hash),true);
});
// `back`: the browser went there, not a press here.
function enter(r,back){
  const was=S.route;
  if(was.agent!==null)saveDraft();
  if(was.screen==="questions"&&r.screen!=="questions")dropDoneCards();
  if(!S.phone&&r.screen==="questions"){S.tab="ask";r=lastRoute()||{screen:"graphs",graph:null,agent:null};}
  S.route=r;
  if(r.graph!==was.graph){S.brief=null;S.tag="";S.closed=null;S.order=null;timeline=emptyTimeline();plan=emptyPlan();tops.clear();archivedOpen=false;}
  if(r.screen==="agents"&&was.screen!=="agents")S.order=null;
  if(r.graph!==was.graph||r.agent!==was.agent)openChat(back);
  if(r.screen==="graphs")remember(null);
  else if(r.graph!==null)remember({graph:r.graph,agent:r.agent});
  // Measured where it shows: only now is the screen the one it is on.
  render();growComposer();kick();
}
// Where the page was last, to come back to: ids only.
function remember(v){try{if(v)localStorage.setItem("wovi.last",JSON.stringify(v));else localStorage.removeItem("wovi.last");}catch(e){}}
function lastRoute(){
  let v=null;try{v=JSON.parse(localStorage.getItem("wovi.last"));}catch(e){}
  if(!v||typeof v.graph!=="string")return null;
  return {screen:Number.isInteger(v.agent)?"chat":"agents",graph:v.graph,agent:Number.isInteger(v.agent)?v.agent:null};
}

// Which of a graph's tabs was chosen last (mobile spec 11.1).
const SUBS=["agents","map","timeline"];
function chooseSub(sub){S.sub=sub;try{localStorage.setItem("wovi.sub",sub);}catch(e){}}
function lastSub(){try{return SUBS.find(sub=>localStorage.getItem("wovi.sub")===sub)||"agents";}catch(e){return "agents";}}

// ── looking ──
async function lookAtGraphs(){
  const g=await api("GET","/api/graphs");
  const restarted=S.graphs&&S.graphs.started_ms!==g.started_ms;
  S.graphs=g;S.graphsAt=Date.now();
  // The lists have no `build`; a new backend started, or the page doesn't know its own yet.
  if(restarted||!builtAs)await ping();
}
async function lookAtInbox(){
  const key=`${S.graphs.started_ms}:${S.graphs.inbox_rev}`;
  if(key===inboxKey)return;
  const j=await api("GET","/api/inbox");
  inboxKey=key;renderQuestions(j.questions||[]);
  S.asks=(j.questions||[]).filter(q=>q.blocking).length;
}
async function lookAtBrief(){
  const r=S.route,graph=r.graph,agent=r.agent;
  let j;
  try{j=await api("GET",graphPath(graph,`brief?tag=${encodeURIComponent(S.tag)}${agent!==null?`&node=${agent}`:""}`));}
  catch(e){
    if(e.status!==404||S.route!==r)throw e;
    toast("없어진 그래프예요");S.graphs=null;go({screen:"graphs",graph:null,agent:null},true);return false;
  }
  if(S.route!==r)return false;
  if(j.same)return true;
  S.closed=j.open===false?{name:j.name,auto_resume:!!j.auto_resume}:null;
  if(S.closed){S.brief=null;S.tag="";return true;}
  // The backend was started again: its log is read from the start.
  if(S.startedMs!==null&&j.started_ms!==S.startedMs){log.loaded=false;log.entries=[];leftChats.clear();timeline.loaded=false;}
  S.brief=j;S.tag=j.tag;noteAnswers();S.startedMs=j.started_ms;S.asks=j.questions;checkBuild(j.build);
  if(agent!==null&&!j.node){toast("없어진 에이전트예요");go({screen:"agents",graph,agent:null},true);return false;}
  return true;
}
// One look at what the screen shows; answers when the next one is due.
async function lookAtScreen(){
  const lists=S.phone?S.route.screen==="graphs"||S.route.screen==="questions":S.tab==="ask";
  if(lists||(!S.phone&&(!S.graphs||S.closed||Date.now()-S.graphsAt>60000)))await lookAtGraphs();
  if(lists)await lookAtInbox();
  if(!S.phone&&S.route.graph===null){
    const g=S.graphs.index.graphs;
    $("setupModal").classList.toggle("on",!g.length&&!limited());
    // A phone isn't told which graph is the PC's: the first that is open.
    const first=g.find(x=>x.id===S.graphs.index.active_graph)||g.find(x=>S.graphs.status[x.id])||g[0];
    if(first)go({screen:"agents",graph:first.id,agent:null},true);
  }else $("setupModal").classList.remove("on");
  // The terminal is read every second; the rest keeps its pace beside it.
  const term=!S.phone&&S.tab==="term",due=!term||!S.brief||Date.now()-S.briefAt>=5000;
  if(due&&S.route.graph!==null&&!(S.phone&&lists)&&await lookAtBrief()&&S.brief){
    S.briefAt=Date.now();
    if(timelineShown())await lookAtTimeline();
    if(mapShown())await lookAtMap();
    if(chatShown()&&nodeShown()){const graph=S.route.graph,n=agentShown();await lookAtLog(nodeShown());if(S.route.graph===graph&&agentShown()===n&&chatShown())sawAnswers(n);}
  }
  if(term)await pollTerm();
  render();
  if(term)return 1000;
  const n=agentShown();
  return chatShown()&&n&&n.status==="running"?2000:5000;
}

// Nothing of the graphs stays, on the screen or behind it.
function clearScreen(){
  closeDialogs();
  S.route={screen:"graphs",graph:null,agent:null};history.replaceState(null,"","#/");
  Object.assign(S,{tab:"log",sub:"agents",graphs:null,graphsAt:0,brief:null,tag:"",closed:null,order:null,startedMs:null,briefAt:0,asks:0});
  timeline=emptyTimeline();plan=emptyPlan();latest=new Map();seen=null;tops.clear();archivedOpen=false;inboxKey=null;cards.clear();canceled.clear();retryIds.clear();steerIds.clear();written.clear();leftChats.clear();
  openChat();
  for(const id of ["askBand","steerBand","chatBand","mapBand"])band($(id),null);
  for(const id of ["questions","v-graphs","graphPick","v-closed","agents","timeline","mapBox","mapPanel","nodeBar","queue","sheet","confirmText","toast"]){$(id).replaceChildren();delete $(id).dataset.key;}
  render();
}

// ── showing ──
function setHead(){
  const r=S.route,title=$("title"),n=agentShown();
  const name=S.brief?S.brief.name:S.closed?S.closed.name:"";
  const text=connect.on||!S.phone||r.screen==="graphs"||r.screen==="questions"?null:r.screen==="chat"?(n?n.name:name):name;
  const key=JSON.stringify([S.phone,text]);
  if(title.dataset.key!==key){title.dataset.key=key;if(text===null)title.replaceChildren("Wovi ",el("span",null,S.phone?"":"원격"));else title.replaceChildren(text);}
  $("titleBadge").replaceChildren(...(S.phone&&r.screen==="chat"&&n?[badge(n)]:[]));
  $("steering").hidden=!(n&&nodeShown()&&nodeShown().steering&&S.phone&&r.screen==="chat");
  $("back").hidden=!S.phone||r.screen==="graphs"||r.screen==="questions";
  $("more").hidden=S.phone?r.screen==="questions":!limited();
  $("stopOne").hidden=!(S.phone&&r.screen==="chat"&&n&&n.status==="running");
  $("stopAll").hidden=S.phone;
  $("stats").textContent=S.phone||!S.brief?"":`에이전트 ${S.brief.nodes.length} · 실행 중 ${S.brief.nodes.filter(x=>x.status==="running").length} · 턴 ${S.brief.max_total_turns===__UNLIMITED__?S.brief.total_turns:`${S.brief.total_turns}/${S.brief.max_total_turns}`}`;
}
function showViews(){
  const r=S.route,p=S.phone,closed=!!S.closed;
  const lists=r.screen==="graphs"||r.screen==="questions";
  const view=p?{questions:"ask",agents:"timeline",chat:"log"}[r.screen]:S.tab;
  const showClosed=closed&&(p?!lists:S.tab==="log"||S.tab==="timeline");
  $("v-graphs").hidden=!(p&&r.screen==="graphs");
  $("subTabs").hidden=!(p&&r.screen==="agents"&&!closed);
  $("side").hidden=p&&!(r.screen==="agents"&&S.sub==="agents"&&!closed);
  $("v-map").hidden=!mapShown();
  $("work").hidden=p&&!showClosed&&(r.screen==="graphs"||r.screen==="agents"&&S.sub!=="timeline");
  $("v-closed").hidden=!showClosed;
  for(const v of ["log","timeline","term","ask"])$("v-"+v).hidden=showClosed||v!==view;
  $("bottom").hidden=!p||r.screen==="chat";
  for(const b of document.querySelectorAll("#subTabs button")){const on=b.dataset.sub===S.sub;b.classList.toggle("on",on);b.setAttribute("aria-pressed",String(on));}
  for(const b of document.querySelectorAll(".tab")){const on=b.dataset.tab===S.tab;b.classList.toggle("on",on);b.setAttribute("aria-pressed",String(on));}
  for(const b of document.querySelectorAll("#bottom button")){const on=(b.dataset.to==="questions")===(r.screen==="questions");b.classList.toggle("on",on);if(on)b.setAttribute("aria-current","page");else b.removeAttribute("aria-current");}
}
function render(){
  document.body.className=(S.phone?"phone":"wide")+(online()?"":" offline")+(limited()?" limited":"")+(connect.on?" connecting":"");
  $("connect").hidden=!connect.on;
  setHead();showViews();showCount(S.asks);
  // It isn't looked at any more: nothing goes by itself.
  if(!chatShown())stopWaiting();
  if(S.phone&&S.route.screen==="graphs")renderGraphs();
  if(!S.phone)renderPick();
  if(questionsShown())openCards();
  renderClosed();renderAgents();
  band($("pausedBand"),S.phone&&S.brief&&S.brief.paused?{text:"그래프가 멈춰 있어요",button:"이어서 진행"}:null,goOn);
  if(timelineShown())renderTimeline();
  renderMap();backToPlace();
  if(!S.phone)renderNodeBar();
  if(!$("v-log").hidden){renderChatBand();renderQueue();renderComposer();renderLog();keepEnd();}
}
// Where each of a graph's tabs was scrolled to: one that isn't shown loses that.
const tops=new Map(),shownTabs=new Set();
for(const id of ["agents","timeline","mapScroll"])$(id).addEventListener("scroll",()=>{if(shownTabs.has(id)&&$(id).clientHeight)tops.set(id,$(id).scrollTop);});
function backToPlace(){
  const shows={agents:!$("side").hidden,timeline:timelineShown(),mapScroll:mapShown()};
  for(const id in shows){
    if(!shows[id])shownTabs.delete(id);
    else if(!shownTabs.has(id)){shownTabs.add(id);$(id).scrollTop=tops.get(id)||0;}
  }
}
function renderNodeBar(){
  const bar=$("nodeBar"),n=agentShown(),node=nodeShown();
  const usage=node&&node.usage&&node.usage.has_usage?node.usage:null;
  const key=JSON.stringify(n?[n.id,n.name,n.status,n.waiting_for_user,n.archived,n.limited,n.retry_at_ms,usage,node&&node.steering]:null);
  if(bar.dataset.key===key)return;
  bar.dataset.key=key;bar.replaceChildren();
  if(!n){bar.append(el("span","stat","왼쪽에서 에이전트를 선택하세요"));return;}
  bar.append(el("span","title",n.name),badge(n));
  if(node&&node.steering)bar.append(el("span","stat",$("steering").textContent));
  if(usage)bar.append(el("span","stat",`토큰 ${usage.input_tokens}/${usage.output_tokens}`+(usage.has_cost?` · $${usage.cost_usd.toFixed(3)}`:"")));
  const path=rest=>graphPath(S.route.graph,`node/${n.id}/${rest}`);
  bar.append(el("span","spacer"),
    needs(button("danger","■ 중지",()=>act("POST",path("stop"),{},"중지했어요"))));
  if(!limited())bar.append(
    needs(button(null,"세션 초기화",async()=>{if(await confirmBox(n.name+"의 세션을 초기화할까요?","세션 초기화"))act("POST",path("reset"),{},"세션을 초기화했어요");})),
    needs(button(null,n.archived?"복원":"보관",()=>act("POST",path("archive"),{archived:!n.archived}))));
}

// ── dialogs ──
let confirmDone=null;
function confirmBox(text,yes){
  $("confirmText").textContent=text;$("confirmYes").textContent=yes;$("confirm").showModal();
  return new Promise(done=>{confirmDone=done;});
}
$("confirm").onclose=()=>{const done=confirmDone;confirmDone=null;if(done)done($("confirm").returnValue==="yes");$("confirm").returnValue="";};
$("confirmNo").onclick=()=>$("confirm").close("no");
$("confirmYes").onclick=()=>$("confirm").close("yes");
function closeDialogs(){for(const d of [$("confirm"),$("sheet")])if(d.open)d.close("");}
async function stopAll(){
  const graph=S.route.graph;if(graph===null||S.closed)return;
  if(await confirmBox("이 그래프의 에이전트를 모두 중지할까요? 기다리던 메시지도 사라져요","모두 중지"))act("POST",graphPath(graph,"stop_all"),{},"모두 중지했어요");
}
$("stopAll").onclick=stopAll;
$("stopOne").onclick=async()=>{
  const {graph,agent}=S.route;
  if(await confirmBox("지금 턴과 대기 중인 요청, 하위 에이전트가 모두 멈춰요. 중지할까요?","중지"))act("POST",graphPath(graph,`node/${agent}/stop`),{},"중지했어요");
};
// A browser that can put the page on the home screen says so (mobile spec 11.6): kept for `⋯`, so
// that nothing offers it by itself.
let installer=null;
if(PHONE_PORT){
  window.addEventListener("beforeinstallprompt",e=>{e.preventDefault();installer=e;});
  window.addEventListener("appinstalled",()=>{installer=null;});
}
$("more").onclick=()=>{
  const d=$("sheet"),n=agentShown();d.replaceChildren();
  // What the list has no room for (mobile spec 11.5).
  if(S.phone&&S.route.screen==="chat"&&n)d.append(el("b",null,n.name),el("p",null,`실행 환경: ${n.runtime_label}`));
  if(S.phone&&S.route.screen==="agents"&&!S.closed)d.append(needs(button("danger","■ 모두 중지",()=>{d.close();stopAll();})));
  d.append(el("p",null,"터미널, 세션 초기화, 에이전트 추가는 PC에서 할 수 있어요"));
  if(installer)d.append(button(null,"홈 화면에 추가",()=>{const e=installer;installer=null;d.close();e.prompt();}));
  // Also while the PC can't be reached: then only this phone forgets.
  if(PHONE_PORT)d.append(button("danger","이 기기 연결 끊기",()=>{d.close();disconnect();}));
  const v=el("p","rt","");d.append(v,button(null,"닫기",()=>d.close()));
  d.showModal();
  ping().then(j=>{v.textContent=`Wovi ${j.app_version}`;},()=>{});
};
async function disconnect(){
  if(!await confirmBox("이 기기의 연결을 끊을까요? 다시 쓰려면 PC의 Wovi에서 새 코드를 만들어야 해요","연결 끊기"))return;
  const was=life;let told=true;
  try{await api("DELETE","/api/phone/me");}catch(e){told=e.kind==="auth"&&!e.unsent;}
  // `unsent`: only `hello` said so, and that may be another program (mobile spec 4.6).
  // Known as disconnected already, here or in another tab: that has been said.
  if(was===life)forget(told?"이 기기의 연결을 끊었어요":LEFT_ON_PC);
}
for(const id of ["stopAll","stopOne","addAgent"])needs($(id));
$("back").onclick=back;
for(const b of document.querySelectorAll("#bottom button"))b.onclick=()=>go({screen:b.dataset.to,graph:null,agent:null});
for(const b of document.querySelectorAll("#subTabs button"))b.onclick=()=>{chooseSub(b.dataset.sub);render();kick();};
for(const b of document.querySelectorAll(".tab"))b.onclick=()=>{
  // Leaving the questions: what was answered or closed here has been seen.
  if(S.tab==="ask"&&b.dataset.tab!=="ask")dropDoneCards();
  S.tab=b.dataset.tab;render();kick();
};

// ── the wide page's own: agents, the terminal, the first graph ──
$("addAgent").onclick=async()=>{
  if(S.route.graph===null||S.closed)return;
  const name=$("newName").value.trim();
  const j=await act("POST",graphPath(S.route.graph,"agent"),{runtime:$("newRt").value,name:name||undefined});
  if(j){$("newName").value="";toast(`${j.name}을(를) 추가했어요`);openAgent(S.route.graph,j.id);}
};
let termNext=0;
async function pollTerm(){
  const j=await api("GET",`/api/terminal?since=${termNext}`);
  $("termCwd").textContent=j.cwd;const s=$("termState");s.textContent=j.running?"실행 중":"대기";s.className="badge "+(j.running?"running":"idle");
  const box=$("term");
  if(j.next_seq<termNext){box.replaceChildren();termNext=0;return;}
  const atEnd=box.scrollHeight-box.scrollTop-box.clientHeight<60;
  for(const l of j.lines){box.append(el("div",l.kind,(l.kind==="command"?"> ":"")+l.text));}
  while(box.childNodes.length>3000)box.firstChild.remove();
  termNext=j.next_seq;
  if(atEnd)box.scrollTop=box.scrollHeight;
}
async function runCmd(){const c=$("cmd").value;if(!c.trim())return;if(await act("POST","/api/terminal/run",{command:c}))$("cmd").value="";}
$("run").onclick=runCmd;
$("cmd").onkeydown=e=>{if(e.key==="Enter"&&!e.isComposing){e.preventDefault();runCmd();}};
$("termStop").onclick=()=>act("POST","/api/terminal/stop",{},"터미널을 중지했어요");
$("setupOk").onclick=async()=>{const w=$("setupWs").value.trim();if(!w){toast("작업 폴더를 입력하세요");return;}if(await act("POST","/api/store/open_workspace",{workspace:w},"그래프를 만들었어요")){S.graphs=null;kick();}};
$("setupWs").onkeydown=e=>{if(e.key==="Enter"&&!e.isComposing)$("setupOk").click();};

// ── phone or wide ──
// The agent looked at and what is written stay; a tab the phone has no screen for goes to the
// chat, or to the graphs when no agent was chosen.
function setLayout(){
  const phone=PHONE.matches;
  if(phone===S.phone)return false;
  S.phone=phone;closeDialogs();
  let r=S.route;
  if(phone){
    if(S.tab==="ask")r={screen:"questions",graph:null,agent:null};
    else if(S.tab==="timeline"&&r.graph!==null){r={screen:"agents",graph:r.graph,agent:null};}
    else if(r.agent===null&&S.tab==="term")r={screen:"graphs",graph:null,agent:null};
  }else{
    S.tab=r.screen==="questions"?"ask":r.screen==="agents"&&S.sub==="timeline"?"timeline":"log";
    if(r.graph===null)r=lastRoute()||r;
  }
  const timelineToo=phone&&S.tab==="timeline";
  go(r,true);
  if(timelineToo){S.sub="timeline";render();}
  return true;
}
function refit(){noteScroll();growComposer();renderMap();}
PHONE.addEventListener("change",setLayout);
window.addEventListener("resize",refit);
// iOS has no `interactive-widget`: the keyboard covers the page, and only `visualViewport` says
// how much is left. Not while the user zooms with two fingers, which changes it too.
function fitKeyboard(){
  const v=window.visualViewport;if(!v||Math.abs(v.scale-1)>0.01)return;
  noteScroll();
  const root=document.documentElement.style;
  root.setProperty("--vh",v.height+"px");root.setProperty("--vtop",v.offsetTop+"px");
  keepEnd();
}
if(window.visualViewport){visualViewport.addEventListener("resize",fitKeyboard);visualViewport.addEventListener("scroll",fitKeyboard);fitKeyboard();}

(function start(){
  S.phone=PHONE.matches;S.sub=lastSub();drafts.tidy();
  // What an earlier connection left in this tab isn't for the next one.
  if(PHONE_PORT&&!device)forget(null);
  if(openedWith)showConnect({code:openedWith.code});
  if(location.hash){enter(parseRoute(location.hash));return;}
  // Back to the last screen, with the ones above it to step back to.
  const last=lastRoute();
  history.replaceState(null,"","#/");
  if(last&&S.phone){
    const up=parentRoute(last);
    if(up.screen!=="graphs"){history.pushState({from:"#/"},"",routeHash(up));}
    history.pushState({from:routeHash(up)},"",routeHash(last));
  }else if(last)history.replaceState(null,"",routeHash(last));
  enter(last||{screen:"graphs",graph:null,agent:null});
})();
