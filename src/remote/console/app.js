// The screens: which one shows, on a phone and on a wide page, and what each looks at.
// `route` is the graph and the agent looked at, and on a phone the screen (`home.js`). `tab` is the
// wide page's. `graphsDue`: the list of graphs is asked for at the next look. `base`: the graph a
// question was opened from. `titled`: the heading of the screen entered had the focus.
const S={route:{screen:"graphs",graph:null,agent:null},phone:false,tab:"log",graphs:null,graphsAt:0,graphsDue:false,inbox:null,answered:new Set(),opening:null,brief:null,tag:"",closed:null,startedMs:null,briefAt:0,depth:0,base:null,titled:true};
const PHONE=matchMedia("(max-width:760px),(max-height:500px)");
function agentShown(){return S.brief&&S.brief.nodes.find(n=>n.id===S.route.agent)||null;}
// What `brief` says besides about the agent shown: not that of the one looked at before.
function nodeShown(){const node=S.brief&&S.brief.node;return node&&node.id===S.route.agent?node:null;}
function chatShown(){return S.route.agent!==null&&(S.phone?S.route.screen==="chat":S.tab==="log");}
function timelineShown(){return S.route.graph!==null&&(S.phone?S.route.screen==="requests":S.tab==="timeline");}
function questionsShown(){return !S.phone&&S.tab==="ask";}

// ── moving ──
// An entry of the history knows how deep in it is (`d`) and where it was opened from (`from`):
// `‹` steps back as the phone's own back does, and a screen opened by its address leads up.
function go(r,replace){
  const from=routeHash(S.route),to=routeHash(r),held=sheet.render!==null;
  // Out of a sheet: its step becomes the screen's.
  if(held&&to===from&&!replace){closeSheet();return;}
  if(held){hideSheet();sheetOver();}
  if(replace)history.replaceState({from:history.state&&history.state.from,d:depth()},"",to);
  else if(held)history.replaceState({from,d:depth()},"",to);
  else if(to!==location.hash)history.pushState({from,d:depth()+1},"",to);
  enter(r);
}
function back(){
  if(depth()>0){history.back();return;}
  const up=S.route.screen==="flow"&&flowParent()||parentRoute(S.route);
  history.replaceState({d:0},"",routeHash(up));enter(up);
}
window.addEventListener("popstate",()=>{
  if(sheetStep())return;
  closeDialogs();
  // Another code opened in this tab: only the address changed.
  const pair=PHONE_PORT?takePair():null;
  if(pair){history.replaceState({d:depth()},"",routeHash(S.route));showConnect({code:pair.code});return;}
  enter(parseRoute(location.hash),true);
});
// The screens this page has: a phone has no list of questions, a wide page only tabs.
function fitting(r){
  if(S.phone)return r.screen==="questions"?homeOf(lastRoute()):r;
  if(r.screen==="questions")S.tab="ask";
  return r.graph===null?lastRoute()||{screen:"graphs",graph:null,agent:null}:r.screen==="chat"?r:homeOf(r);
}
function homeOf(r){return r?{screen:"home",graph:r.graph,agent:null}:{screen:"graphs",graph:null,agent:null};}
// `back`: the browser went there, not a press here.
function enter(r,back){
  const was=S.route,deeper=depth()>=S.depth;
  S.depth=depth();
  if(was.agent!==null)saveDraft();
  if(was.graph!==null)leavePage(was);
  if(S.phone&&was.agent!==null&&log.loaded&&(r.agent!==was.agent||r.graph!==was.graph))leaveChat();
  r=fitting(r);
  S.route=r;
  if(r.graph!==was.graph){leaveGraph(was.graph);S.brief=null;S.tag="";S.closed=null;timeline=emptyTimeline();plan=emptyPlan();tops.clear();archivedOpen=false;knownGraph(r.graph);}
  if(r.graph!==was.graph||r.agent!==was.agent||r.at!==was.at)openChat(back);
  if(r.screen==="graphs")remember(null);
  else if(r.graph!==null&&r.screen!=="ask"){S.base=r.graph;remember({graph:r.graph,agent:r.agent});}
  const moves=S.phone&&routeHash(r)!==routeHash(was);
  if(moves&&was.graph!==null)S.titled=false;
  // Measured where it shows: only now is the screen the one it is on.
  render();growComposer();
  if(moves){atPlace(r,back);moveScreen(comes(was,r,deeper));}
  kick();
}
// Where the page was last, to come back to: ids only.
function remember(v){try{if(v)localStorage.setItem("wovi.last",JSON.stringify(v));else localStorage.removeItem("wovi.last");}catch(e){}}
function lastRoute(){
  let v=null;try{v=JSON.parse(localStorage.getItem("wovi.last"));}catch(e){}
  if(!v||typeof v.graph!=="string")return null;
  return {screen:Number.isInteger(v.agent)?"chat":"home",graph:v.graph,agent:Number.isInteger(v.agent)?v.agent:null};
}

// ── looking ──
async function lookAtGraphs(){
  const g=await api("GET","/api/graphs");
  const restarted=S.graphs&&S.graphs.started_ms!==g.started_ms;
  S.graphs=g;S.graphsAt=Date.now();
  if(S.phone)meetGraphs(g.index.graphs.map(g=>g.id));
  // The lists have no `build`; a new backend started, or the page doesn't know its own yet.
  if(restarted||!builtAs)await ping();
}
// `of`: what says how new it is now, `/api/graphs` or `brief`.
async function lookAtInbox(of){
  const key=`${of.started_ms}:${of.inbox_rev}`;
  if(key===inboxKey)return;
  const j=await api("GET","/api/inbox"),was=S.inbox;
  inboxKey=key;S.inbox={questions:j.questions||[],replies:j.replies||[]};
  if(S.phone){tidyAnswers();tellNews(was&&was.replies,S.inbox.replies);}else renderQuestions(S.inbox.questions);
  S.asks=(j.questions||[]).filter(q=>q.blocking).length;
}
async function lookAtBrief(){
  const r=S.route,graph=r.graph,agent=r.agent;
  let j;
  try{j=await api("GET",graphPath(graph,`brief?tag=${encodeURIComponent(S.tag)}${agent!==null?`&node=${agent}`:""}`));}
  catch(e){
    if(e.status!==404||S.route!==r)throw e;
    // Else a wide page would go back to the graph looked at last: this one.
    toast("없어진 그래프예요");S.graphs=null;remember(null);go({screen:"graphs",graph:null,agent:null},true);return false;
  }
  if(S.route!==r)return false;
  if(j.same)return true;
  S.closed=j.open===false?{name:j.name,auto_resume:!!j.auto_resume}:null;
  if(S.closed){S.brief=null;S.tag="";leftGraphs.delete(graph);return true;}
  // The backend was started again: its log is read from the start.
  if(S.startedMs!==null&&j.started_ms!==S.startedMs){log.loaded=false;log.entries=[];leftChats.clear();timeline.loaded=false;}
  S.brief=j;S.tag=j.tag;S.startedMs=j.started_ms;S.asks=j.questions;checkBuild(j.build);
  if(agent!==null&&!j.node){toast("없어진 에이전트예요");go({screen:"home",graph,agent:null},true);return false;}
  return true;
}
// One look at what the screen shows; answers when the next one is due.
async function lookAtScreen(){
  if(S.phone)return lookOnPhone();
  const lists=S.tab==="ask";
  if(lists||!S.graphs||S.closed||Date.now()-S.graphsAt>60000)await lookAtGraphs();
  if(lists)await lookAtInbox(S.graphs);
  if(S.route.graph===null){
    const g=S.graphs.index.graphs;
    $("setupModal").classList.toggle("on",!g.length&&!limited());
    // A phone isn't told which graph is the PC's: the first that is open.
    const first=g.find(x=>x.id===S.graphs.index.active_graph)||g.find(x=>S.graphs.status[x.id])||g[0];
    if(first)go({screen:"home",graph:first.id,agent:null},true);
  }else $("setupModal").classList.remove("on");
  // The terminal is read every second; the rest keeps its pace beside it.
  const term=S.tab==="term",due=!term||!S.brief||Date.now()-S.briefAt>=5000;
  if(due&&S.route.graph!==null&&await lookAtBrief()&&S.brief){
    S.briefAt=Date.now();
    if(timelineShown())await lookAtTimeline();
    if(chatShown()&&nodeShown())await lookAtLog(nodeShown());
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
  Object.assign(S,{tab:"log",graphs:null,graphsAt:0,graphsDue:false,inbox:null,answered:new Set(),opening:null,brief:null,tag:"",closed:null,startedMs:null,briefAt:0,asks:0,depth:0,base:null,titled:true});
  answers.clear();places.clear();leftGraphs.clear();opened={text:null,by:{}};version="";
  timeline=emptyTimeline();plan=emptyPlan();course=emptyCourse();tops.clear();archivedOpen=false;inboxKey=null;cards.clear();canceled.clear();retryIds.clear();steerIds.clear();written.clear();leftChats.clear();
  openChat();
  for(const id of ["askBand","steerBand","chatBand","mapBand"])band($(id),null);
  for(const id of ["questions","graphPick","v-closed","agents","timeline","nodeBar","queue","confirmText","toast"]){$(id).replaceChildren();delete $(id).dataset.key;}
  for(const id of ["topbar","page","bottom","sheet","above"])wipe($(id));
  render();
}

// ── showing ──
const STEERING="덧붙인 말로 바꾸는 중…";
function setHead(){
  if(S.phone)return;
  $("more").hidden=!limited();
  $("stats").textContent=!S.brief?"":`에이전트 ${S.brief.nodes.length} · 실행 중 ${S.brief.nodes.filter(x=>x.status==="running").length} · 턴 ${S.brief.max_total_turns===__UNLIMITED__?S.brief.total_turns:`${S.brief.total_turns}/${S.brief.max_total_turns}`}`;
}
function showViews(){
  const r=S.route,p=S.phone,closed=!!S.closed;
  const view=p?{requests:"timeline",chat:"log"}[r.screen]:S.tab;
  const showClosed=!p&&closed&&(S.tab==="log"||S.tab==="timeline");
  $("side").hidden=p;
  $("work").hidden=p&&(!view||closed);
  $("v-closed").hidden=!showClosed;
  for(const v of ["log","timeline","term","ask"])$("v-"+v).hidden=showClosed||v!==view;
  for(const b of document.querySelectorAll(".tab")){const on=b.dataset.tab===S.tab;b.classList.toggle("on",on);b.setAttribute("aria-pressed",String(on));}
}
// What moves by itself does so only while somebody looks and what it tells is so (3.5).
function stillWhenAway(){document.body.classList.toggle("p-asleep",document.hidden||!online()||!!(S.brief&&S.brief.paused));}
function render(){
  document.body.className=(S.phone?"phone":"wide")+(online()?"":" offline")+(limited()?" limited":"")+(connect.on?" connecting":"");
  $("connect").hidden=!connect.on;
  setHead();showViews();renderPhone();stillWhenAway();showCount(S.asks);
  // It isn't looked at any more: nothing goes by itself.
  if(!chatShown())stopWaiting();
  if(!S.phone)renderPick();
  if(questionsShown())openCards();
  renderClosed();renderAgents();
  if(timelineShown())renderTimeline();
  backToPlace();
  if(!S.phone)renderNodeBar();
  if(!$("v-log").hidden){renderChatBand();renderQueue();renderComposer();renderLog();if(!S.phone)keepEnd();}
  seatToast();
  watchAnswers();
}
// Where each of a graph's tabs was scrolled to: one that isn't shown loses that.
const tops=new Map(),shownTabs=new Set();
for(const id of ["agents","timeline"])$(id).addEventListener("scroll",()=>{if(shownTabs.has(id)&&$(id).clientHeight)tops.set(id,$(id).scrollTop);});
function backToPlace(){
  const shows={agents:!$("side").hidden,timeline:timelineShown()};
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
  if(node&&node.steering)bar.append(el("span","stat",STEERING));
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
  const at=text.indexOf("? ")+1;
  if(S.phone)return askSheet({title:at?text.slice(0,at):text,text:at?text.slice(at+1):null,yes});
  $("confirmText").textContent=text;$("confirmYes").textContent=yes;$("confirm").showModal();
  return new Promise(done=>{confirmDone=done;});
}
$("confirm").onclose=()=>{const done=confirmDone;confirmDone=null;if(done)done($("confirm").returnValue==="yes");$("confirm").returnValue="";};
$("confirmNo").onclick=()=>$("confirm").close("no");
$("confirmYes").onclick=()=>$("confirm").close("yes");
function closeDialogs(){if($("confirm").open)$("confirm").close("");if(sheet.render!==null){hideSheet();sheetOver();}else if($("sheet").open)$("sheet").close("");}
async function stopAll(){
  const graph=S.route.graph;if(graph===null||S.closed)return;
  if(await confirmBox("이 그래프의 에이전트를 모두 중지할까요? 기다리던 메시지도 사라져요","모두 중지"))act("POST",graphPath(graph,"stop_all"),{},"모두 중지했어요");
}
$("stopAll").onclick=stopAll;
// A browser that can put the page on the home screen says so (mobile spec 11.6): kept for `⋯`, so
// that nothing offers it by itself.
let installer=null;
if(PHONE_PORT){
  window.addEventListener("beforeinstallprompt",e=>{e.preventDefault();installer=e;});
  window.addEventListener("appinstalled",()=>{installer=null;});
}
// The wide page's `⋯`; a phone's is `openMore`.
$("more").onclick=()=>{
  const d=$("sheet");wipe(d);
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
for(const id of ["stopAll","addAgent"])needs($(id));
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
// The agent looked at and what is written stay; a tab of the wide page that isn't the chat becomes
// the home, and a screen the wide page doesn't have its nearest tab.
function setLayout(){
  const phone=PHONE.matches;
  if(phone===S.phone)return false;
  // The step of an open sheet goes first, or the way back would have one too many.
  if(sheet.render!==null&&history.state&&history.state.sheet){const over=sheet.over;sheet.over=()=>{if(over)over();setLayout();};closeSheet();return false;}
  closeDialogs();
  let r=S.route;
  if(phone)r=S.tab==="log"?r:homeOf(r.graph===null?null:r);
  else S.tab="log";
  S.phone=phone;
  // Each shows what the inbox says in a way of its own.
  inboxKey=null;S.inbox=null;
  go(r,true);
  return true;
}
function refit(){fitKeyboard();noteScroll();growComposer();if(mapShown()||S.route.screen==="flow")renderPhone();}
PHONE.addEventListener("change",setLayout);
window.addEventListener("resize",refit);
// iOS has no `interactive-widget`: the keyboard covers the page, and only `visualViewport` says
// how much is left. Not while the user zooms with two fingers, which changes it too.
// A keyboard on the screen is known by the height it takes from a page as wide as before.
let tall={width:0,height:0};
function fitKeyboard(){
  const v=window.visualViewport;if(!v||Math.abs(v.scale-1)>0.01)return;
  const height=Math.min(innerHeight,v.height);
  tall={width:innerWidth,height:innerWidth===tall.width?Math.max(tall.height,height):height};
  document.documentElement.classList.toggle("typing",tall.height-height>120);
  noteScroll();
  const root=document.documentElement.style;
  root.setProperty("--vh",v.height+"px");root.setProperty("--vtop",v.offsetTop+"px");
  keepEnd();
}
if(window.visualViewport){visualViewport.addEventListener("resize",fitKeyboard);visualViewport.addEventListener("scroll",fitKeyboard);fitKeyboard();}

(function start(){
  S.phone=PHONE.matches;drafts.tidy();
  // What an earlier connection left in this tab isn't for the next one.
  if(PHONE_PORT&&!device)forget(null);else tidyPhotos();
  if(openedWith)showConnect({code:openedWith.code});
  // The page was closed with a sheet over it: that is one step too many.
  if(history.state&&history.state.sheet){sheet.stepping=true;history.back();}
  if(location.hash){enter(parseRoute(location.hash));return;}
  // A phone begins with the home of the graph looked at last, a wide page where it was.
  const last=lastRoute(),to=S.phone?homeOf(last):last||homeOf(null);
  history.replaceState({d:0},"",routeHash(to));
  enter(to);
})();
