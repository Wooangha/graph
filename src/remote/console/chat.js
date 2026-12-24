// The chat: an agent's log, what waits, the bands and the composer.
function emptyLog(){return {loaded:false,entries:[],next:0,foldFrom:null,older:false,dropped:false,follow:true,top:null,reading:null,end:-1,open:new Set(),groups:new Set(),shown:new Map(),loadingOlder:false};}
let log=emptyLog();
// What is written for the agent shown, kept per agent for as long as the tab lives:
// {text, asNew, closed, tried}. `tried`: this text went out and no answer came.
let draft={text:""};
let sending=false,queueOpen=false;
// By graph and request: each graph counts its requests by itself.
const canceled=new Set();
function draftKey(){return `wovi.draft.${S.route.graph}/${S.route.agent}`;}
function saveDraft(){if(S.route.agent!==null)store.set(draftKey(),draft.text||draft.tried?draft:null);}
function openChat(){
  log=emptyLog();queueOpen=false;
  draft=(S.route.agent!==null&&store.get(draftKey()))||{text:""};
  $("log").replaceChildren();$("newLines").hidden=true;
  $("msg").value=draft.text;fail(null);growComposer();
}
function logPath(rest){return graphPath(S.route.graph,`node/${S.route.agent}/log?${rest}`);}
async function lookAtLog(node){
  const mine=log;
  const ask=async rest=>{const j=await api("GET",logPath(rest));return mine===log?j:null;};
  let since=null,j=null;
  if(log.loaded){
    since=logSince(log,node);
    if(since===null)return;
    j=await ask(`since=${since}&max_text=${MAX_TEXT}`);
    // The turn ended between the two calls: its lines are judged now, from its first one.
    if(j&&log.foldFrom!==null&&refoldFrom(log)<since&&(j.running_from??null)!==log.foldFrom){since=refoldFrom(log);j=await ask(`since=${since}&max_text=${MAX_TEXT}`);}
    if(!j)return;
    if(j.reset||j.next_seq<log.next){log.loaded=false;log.entries=[];}
  }
  if(!log.loaded){
    since=null;j=await ask(`last=${LOG_LINES}&max_text=${MAX_TEXT}`);
    if(!j)return;
    log.older=!!j.older;log.dropped=j.dropped_entries>0;
  }
  log.entries=mergeLog(log.entries,j,since);
  log.loaded=true;log.next=j.next_seq;log.foldFrom=j.running_from??null;
  if(log.entries.length>KEEP_LINES&&log.follow){log.entries=log.entries.slice(-KEEP_LINES);log.older=true;}
}
async function loadOlder(){
  if(log.loadingOlder||!log.entries.length)return;
  const mine=log;log.loadingOlder=true;renderLog();
  try{
    const j=await api("GET",logPath(`before=${log.entries[0].seq}&limit=${LOG_LINES}&max_text=${MAX_TEXT}`));
    if(mine!==log)return;
    log.entries=mergeLog(log.entries,j,null);log.older=!!j.older;
  }catch(e){if(e.kind!=="auth")toast("이전 내용을 받지 못했어요. 다시 눌러 주세요");}
  finally{if(mine===log){log.loadingOlder=false;renderLog(true);}}
}
// Opens a line that shows in part; one the backend cut is asked for in full first.
async function openLine(e){
  const mine=log;
  if(e.cut){
    try{const j=await api("GET",logPath(`only=${e.seq}`));if(mine!==log)return;log.entries=mergeLog(log.entries,j,null);}
    catch(err){if(err.kind!=="auth")toast("전체 글을 받지 못했어요. 다시 눌러 주세요");return;}
  }
  log.open.add(e.seq);renderLog();
}
function closeLine(e){log.open.delete(e.seq);renderLog();}

function atBottom(){const b=$("log");return b.scrollHeight-b.scrollTop-b.clientHeight<60;}
// `log.follow`: the end was looked at last, and stays in sight. Whatever here changes the room or
// the lines calls `noteScroll` first and `keepEnd` last. So a place other than `log.top` is
// somebody's scrolling, also when its event hasn't come yet. (The browser moves the place only
// when the room grows at the end, and then it is still the end.) Another width moves everything:
// that is no scrolling, and the lines are laid out again. A log out of sight has no place at all.
let logWidth=0;
function noteScroll(){
  const b=$("log"),width=b.offsetWidth;
  if(!width)return;
  if(width!==logWidth){logWidth=width;layAgain();return;}
  const top=b.scrollTop;
  if(log.top===null||top===log.top)return;
  log.top=top;log.follow=atBottom();
  if(log.follow)$("newLines").hidden=true;else noteReading();
}
function toBottom(){
  const b=$("log");log.follow=true;$("newLines").hidden=true;
  if(b.offsetWidth){b.scrollTop=b.scrollHeight;log.top=b.scrollTop;}
}
// The piece at the top of what is read, and where it stands: pixels below the edge, or the part
// of it that is above.
function noteReading(){
  const edge=$("log").getBoundingClientRect().top;
  for(const [key,{e}] of log.shown){
    const r=e.getBoundingClientRect();
    if(r.bottom>edge){log.reading={key,below:Math.max(r.top-edge,0),above:Math.max(edge-r.top,0)/(r.height||1)};return;}
  }
}
// Folded text is measured, so at another width all of it is made again. What was read stays.
function layAgain(){
  const b=$("log"),more=$("newLines").hidden,was=log.reading;
  log.top=null;log.shown=new Map();b.replaceChildren();renderLog();
  if(log.follow)return;
  $("newLines").hidden=more;
  const at=was&&log.shown.get(was.key);
  if(at){const r=at.e.getBoundingClientRect();b.scrollTop+=r.top-b.getBoundingClientRect().top-was.below+was.above*r.height;}
  log.top=b.scrollTop;noteReading();
}
function keepEnd(){if(log.follow)toBottom();}
// Text of `e`, folded to `lines` until it is opened. Folded ones that turn out to fit lose
// their button (`fitFolds`), so this doesn't guess at the width.
function foldable(e,cls,text,lines){
  const open=log.open.has(e.seq);
  const box=el("div","fold-box");
  box.append(el("div",cls+(open?"":` clamp c${lines}`),text));
  const b=button("more",open?"접기 ▴":"전체 보기 ▾",()=>open?closeLine(e):openLine(e));
  b.setAttribute("aria-expanded",String(open));
  if(!open&&!e.cut)b.dataset.fit="1";
  if(!open&&e.cut)needs(b);
  box.append(b);
  return box;
}
function fitFolds(root){
  for(const b of root.querySelectorAll("button.more[data-fit]")){const t=b.previousSibling;if(t.clientHeight&&t.scrollHeight<=t.clientHeight+1)b.remove();}
}
const STEP_NAME={Thinking:"생각",Tool:"도구",ToolResult:"결과",System:"알림"};
function stepText(e){
  const text=e.kind==="Tool"&&e.note?`${e.note}\n${e.text}`:e.text||e.tool_name||"";
  return e.details?`${text}\n\n${e.details}`:text;
}
function stepRow(e,lines){
  const d=el("div","step "+e.kind);
  d.append(el("span","k",`${e.time} ${STEP_NAME[e.kind]||e.kind}`),foldable(e,"txt",stepText(e),lines));
  return d;
}
function blockElement(b){
  const e=b.entry;
  if(b.type==="steps"){
    if(b.count<=1){const d=el("div","msg steps");for(const s of b.steps)d.append(stepRow(s,2));return d;}
    const open=b.steps.some(s=>log.groups.has(s.seq));
    const d=el("div","msg steps"+(b.live?" live":""));
    const head=button("group",null,()=>{if(open)for(const s of b.steps)log.groups.delete(s.seq);else for(const s of b.steps)log.groups.add(s.seq);renderLog();});
    head.setAttribute("aria-expanded",String(open));
    head.append(el("span","n",`작업 ${b.count}단계 ${open?"▾":"▸"}`));
    if(b.live)head.append(el("span","now",b.line));
    d.append(head);
    if(open)for(const s of b.steps)d.append(stepRow(s,12));
    return d;
  }
  const d=el("div","msg "+b.type);d.dataset.seq=e.seq;
  if(b.type==="user"){
    const bubble=el("div","bubble");bubble.append(foldable(e,"txt",b.text,12));
    d.append(bubble,el("div","when",e.time+(e.joined?" · 작업 중에 덧붙임":"")));
  }else if(b.type==="peer"){
    d.append(el("div","head",`${b.head} · ${e.time}`),foldable(e,"txt",b.text,2));
  }else if(b.type==="error"){
    d.append(el("div","head",`오류 · ${e.time}`),foldable(e,"txt",b.text,12));
  }else{
    d.append(el("div","head",(b.to&&b.to!=="user"&&b.to!=="사용자"?`→ ${b.to}에게 답장 · `:"")+e.time),el("div","txt",b.text));
  }
  for(const f of b.folds||[]){
    if(f.fold_kind==="delivered"){d.append(el("div","mark",f.req_id!=null?`답장 보냄 · req ${f.req_id}`:"답장 보냄"));continue;}
    const c=el("details","closing");c.append(el("summary",null,"마무리 글 보기"),el("div","txt",f.text));d.append(c);
  }
  return d;
}
// Everything a block's element shows: the element is made again only when this changes.
function blockLook(b){
  const line=e=>[e.seq,e.cut?1:0,e.text.length,log.open.has(e.seq)?1:0];
  if(b.type!=="steps")return JSON.stringify([b.type,line(b.entry),(b.folds||[]).map(f=>[f.seq,f.fold_kind])]);
  return JSON.stringify([b.count,b.live?b.line:null,b.steps.some(s=>log.groups.has(s.seq)),b.steps.map(line)]);
}
// `keep`: older lines came in above; what is being read stays where it is.
function renderLog(keep){
  const box=$("log"),node=nodeShown();
  if(S.route.agent===null){box.replaceChildren(el("div","empty","선택된 에이전트가 없어요"));return;}
  if(!log.loaded){if(!box.childNodes.length)box.append(el("div","empty","받는 중…"));return;}
  // Steps unfolded, or a line in full, make the log longer too: that is nothing new.
  const end=log.entries.length?log.entries[log.entries.length-1].seq:-1,came=end>log.end;log.end=end;
  noteScroll();const follow=log.follow;
  const height=box.scrollHeight,top=box.scrollTop;
  const agent=agentShown();
  const running=!!agent&&agent.status==="running";
  const blocks=logBlocks(log.entries,running);
  const shown=new Map(),made=[],row=[];
  if(log.older)row.push(topRow("older",()=>needs(button("older",log.loadingOlder?"받는 중…":"이전 내용 보기",loadOlder)),String(log.loadingOlder)));
  else if(log.dropped)row.push(topRow("lost",()=>el("div","mark center","더 오래된 내용은 PC에서 볼 수 있어요"),""));
  function topRow(key,make,look){return piece(key,look,make);}
  function piece(key,look,make){
    const was=log.shown.get(key);
    const e=was&&was.look===look?was.e:make();
    if(!was||was.e!==e)made.push(e);
    shown.set(key,{look,e});return e;
  }
  for(const b of blocks)row.push(piece(b.key,blockLook(b),()=>blockElement(b)));
  const writing=running&&node&&node.draft;
  if(writing)row.push(piece("draft",node.draft,()=>{const d=el("div","msg answer draft");d.append(el("div","txt",node.draft));return d;}));
  if(!row.length)row.push(piece("empty","",()=>el("div","empty","아직 나눈 말이 없어요. 아래에 할 일을 적어 보세요")));
  // Put in place without touching what already is: a selection or an open part stays.
  let at=box.firstChild;
  for(const e of row){if(e===at)at=at.nextSibling;else box.insertBefore(e,at);}
  while(at){const next=at.nextSibling;at.remove();at=next;}
  log.shown=shown;
  for(const e of made)fitFolds(e);
  if(keep){box.scrollTop=top+box.scrollHeight-height;noteScroll();}
  else if(follow)toBottom();
  else if(came)$("newLines").hidden=false;
  if(!log.follow&&log.top!==null)noteReading();
}
$("log").addEventListener("scroll",noteScroll,{passive:true});
if(window.ResizeObserver)new ResizeObserver(keepEnd).observe($("log"));
$("newLines").onclick=toBottom;

// ── bands ──
function band(box,b,press){
  const key=b?JSON.stringify([b.text,b.button||""]):"";
  if(box.dataset.key!==key){
    noteScroll();box.dataset.key=key;box.classList.toggle("on",!!b);box.replaceChildren();
    if(b){box.append(el("span","txt",b.text));if(b.button)box.append(needs(button(null,b.button,()=>box.press())));}
    keepEnd();
  }
  box.press=press;
}
const retryIds=new Map();
function renderChatBand(){
  const node=nodeShown(),agent=agentShown();
  const b=S.brief?chatBand(S.brief.paused,agent,node?node.retry_request:null,Date.now()):null;
  band($("chatBand"),b,()=>{
    if(b.kind==="paused")return goOn();
    const id=b.request;
    if(!retryIds.has(id))retryIds.set(id,newId());
    act("POST",graphPath(S.route.graph,`request/${id}/retry`),{client_id:retryIds.get(id)},"다시 보냈어요");
  });
}
function goOn(){act("POST",graphPath(S.route.graph,"continue"),{},"이어서 진행해요");}

// ── the messages that wait ──
function renderQueue(){
  const box=$("queue"),node=nodeShown(),graph=S.route.graph;
  const waiting=(node&&node.waiting||[]).filter(w=>!canceled.has(`${graph}/${w.id}`));
  const key=JSON.stringify([graph,queueOpen,waiting]);
  if(box.dataset.key===key)return;
  noteScroll();box.dataset.key=key;box.hidden=!waiting.length;box.replaceChildren();
  if(!waiting.length){queueOpen=false;keepEnd();return;}
  const head=button("group",`내 메시지 ${waiting.length}개가 기다려요 ${queueOpen?"▾":"▸"}`,()=>{queueOpen=!queueOpen;renderQueue();});
  head.setAttribute("aria-expanded",String(queueOpen));
  box.append(head);
  if(!queueOpen){keepEnd();return;}
  for(const w of waiting){
    const row=el("div","row");
    const b=needs(button(null,"취소",async()=>{needs(b,true);if(await act("POST",graphPath(graph,`request/${w.id}/cancel`),{},"취소했어요")){canceled.add(`${graph}/${w.id}`);renderQueue();}else needs(b);}));
    row.append(el("div","txt clamp c2",w.text),b);box.append(row);
  }
  keepEnd();
}

// ── the composer ──
function questionsHere(){const node=nodeShown();return node&&node.questions||[];}
function fail(b,press){band($("sendFail"),b,press);}
function renderComposer(){
  const q=questionsHere();
  // `새 요청으로 보내기` was for the questions there were.
  if(nodeShown()&&!q.length&&draft.asNew){draft.asNew=false;saveDraft();}
  const b=questionBand(q,!!draft.asNew,!!draft.closed);
  band($("askBand"),b,()=>{
    if(b.act==="send"){draft.closed=false;draft.asNew=true;draft.tried=null;send();return;}
    draft.asNew=b.act==="new";draft.tried=null;saveDraft();renderComposer();
  });
  syncSend();
  if($("msg").offsetWidth!==msgWidth)growComposer();
}
function canSend(){return online()&&S.route.agent!==null&&S.brief!==null;}
function syncSend(){
  const b=$("send");
  b.disabled=sending||!canSend()||!$("msg").value.trim();
  b.textContent=sending?"보내는 중…":"보내기";
  $("composer").hidden=S.route.agent===null;
}
// Out of sight it can't be measured: `renderComposer` does it once it is back, or has another width.
let msgWidth=0;
function growComposer(){
  const t=$("msg");msgWidth=t.offsetWidth;
  if(!msgWidth)return;
  noteScroll();t.style.height="auto";t.style.height=t.scrollHeight+t.offsetHeight-t.clientHeight+"px";keepEnd();
}
$("msg").oninput=()=>{
  // Other words are another message.
  if($("msg").value!==draft.text){draft.text=$("msg").value;draft.tried=null;draft.closed=false;fail(null);}
  saveDraft();growComposer();renderComposer();
};
// Enter sends only with a keyboard of its own: on a phone it is the only way to a new line.
function enterSends(){return !S.phone&&!matchMedia("(pointer: coarse)").matches;}
$("msg").onkeydown=e=>{if(e.key==="Enter"&&!e.shiftKey&&!e.isComposing&&enterSends()){e.preventDefault();send();}};
$("send").onclick=()=>send();
async function send(anyway){
  const text=$("msg").value;
  if(!text.trim()||sending||!canSend())return;
  const {graph,agent}=S.route,key=draftKey(),mine=draft,was=life;
  if(anyway)mine.tried=null;
  let started=S.startedMs;
  if(mine.tried){
    // It may have been started again since the last look: then it has forgotten the id.
    sending=true;fail(null);syncSend();
    let error=null;
    try{started=(await api("GET","/api/ping")).started_ms;}catch(e){error=e;}
    sending=false;syncSend();
    if(draft!==mine||mine.text!==text)return;
    if(error){if(error.kind!=="auth")fail({text:`보내지 못했어요. 다시 보내 주세요: ${error.message}`});kick();return;}
  }
  const plan=sendPlan(mine.tried,messageFor(text,questionsHere(),!!mine.asNew),Date.now(),started,newId);
  if(plan.unsure){fail({text:"이미 갔을 수 있어요. 대화를 확인해 주세요",button:"그래도 보내기"},()=>send(true));return;}
  const before=mine.tried;
  mine.tried=plan.tried;store.set(key,mine);
  sending=true;fail(null);syncSend();
  let error=null;
  try{await api("POST",graphPath(graph,`node/${agent}/message`),{...mine.tried.body,client_id:mine.tried.client_id});}
  catch(e){error=e;}
  sending=false;
  // Disconnected meanwhile, and everything erased: it stays so.
  if(was!==life){syncSend();return;}
  // The chat may have been left, and come back to, meanwhile: what counts is what is written for
  // the agent now.
  const here=S.route.agent!==null&&draftKey()===key,now=here?draft:store.get(key)||mine;
  const ours=!now.tried||now.tried.client_id===mine.tried.client_id;
  if(!error){
    // Written on while it went out: that stays.
    if(now.text===text){now.text="";if(here)$("msg").value="";}
    now.asNew=false;now.closed=false;if(ours)now.tried=null;
  }else if(error.status===409&&error.message.startsWith("질문이 이미 닫혔어요")){now.closed=true;now.tried=null;}
  else if(neverDone(error)){if(ours)now.tried=before;}
  else if(!maybeDone(error)&&ours)now.tried=null;
  store.set(key,now.text||now.tried?now:null);
  if(here){
    if(error&&!now.closed&&error.kind!=="auth")fail({text:`보내지 못했어요. 다시 보내 주세요: ${error.message}`});
    if(!error)toBottom();
    growComposer();renderComposer();
  }else syncSend();
  kick();
}
