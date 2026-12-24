// The chat: an agent's log, what waits, the bands and the composer.
// Of a phone's (`talk.js`): `jump`: the request to go to, `fresh`: nobody was shown it yet, `say`:
// opened to write, `talk`: its groups, `wasOpen`: those that weren't over, `went`: what was just
// sent, `single`: one request by itself, `came`: something new is further down, `free`: what is
// being written is followed to its end, `landed`: it shows an answer from its first line, and nobody
// moved it since.
function emptyLog(){return {fresh:true,say:false,talk:null,wasOpen:new Set(),went:null,single:null,came:false,free:false,landed:false,readOn:false,loaded:false,entries:[],next:0,foldFrom:null,older:false,dropped:false,follow:true,top:null,reading:null,end:-1,jump:null,open:new Set(),groups:new Set(),ends:new Set(),parts:new Set(),shown:new Map(),loadingOlder:false};}
let log=emptyLog();
// What is written for the agent shown, kept per agent (`drafts`): {text, asNew, closed, tried,
// files}. `tried`: this went out and no answer came. `files`: see attach.js.
let draft={text:"",files:[]};
// `sending`: {how, key} of what is on its way: `send`'s `how`, and whose chat it is.
let sending=null,queueOpen=false;
// By graph and request: each graph counts its requests by itself.
const canceled=new Set();
function draftKey(){return `${S.route.graph}/${S.route.agent}`;}
function saveDraft(){if(S.route.agent!==null)keepDraft(draftKey(),draft);}
// Chats left for that of an agent named in them, to come back to as they were (mobile spec 11.5).
const leftChats=new Map();
function leaveChat(){
  noteScroll();log.loadingOlder=false;leftChats.delete(draftKey());leftChats.set(draftKey(),log);
  if(leftChats.size>8)leftChats.delete(leftChats.keys().next().value);
}
function goToPeer(agent){
  leaveChat();
  go({screen:"chat",graph:S.route.graph,agent});
}
// The one agent of that name; `null`: none, or it can't be told which.
function peerAgent(name){
  const named=(S.brief?S.brief.nodes:[]).filter(n=>n.name===name);
  return named.length===1&&named[0].id!==S.route.agent?named[0].id:null;
}
// `toWrite`: the next chat is opened to write in it.
let toWrite=false;
// `back`: with the browser's own way back.
function openChat(back){
  const key=S.route.agent!==null?draftKey():null,was=back&&leftChats.get(key);
  if(!back||was)leftChats.delete(key);
  log=was||emptyLog();
  if(!was&&S.phone){log.jump=S.route.at??null;log.say=toWrite;}
  toWrite=false;
  // Laid out anew where it shows, at what was read.
  if(was)logWidth=0;
  queueOpen=false;waiting=null;
  draft=S.route.agent!==null?draftAt(draftKey()):{text:"",files:[]};
  $("log").replaceChildren();$("newLines").hidden=true;
  $("msg").value=draft.text;
  // Once: what a page thrown away lost, or why a file didn't get there.
  const said=draft.said||(filesOf(draft).find(f=>f.state==="failed"&&f.why)||{}).why;
  fail(said?{text:said}:null);
  if(draft.said){draft.said=null;saveDraft();}
  renderChips();growComposer();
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
  log.top=top;log.follow=atBottom();log.free=true;log.landed=false;
  if(log.follow){log.came=false;$("newLines").hidden=true;}else noteReading();
  if(S.phone){renderAbove();syncSend();}
}
function toBottom(){
  const b=$("log");log.follow=true;log.came=false;log.free=true;log.landed=false;$("newLines").hidden=true;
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
  log.top=null;log.landed=false;log.shown=new Map();b.replaceChildren();renderLog();
  if(log.follow)return;
  if(!S.phone)$("newLines").hidden=more;
  const at=was&&log.shown.get(was.key);
  // What was read is something else by now.
  if(!at&&S.phone){toBottom();return;}
  if(at){const r=at.e.getBoundingClientRect();b.scrollTop+=r.top-b.getBoundingClientRect().top-was.below+was.above*r.height;}
  log.top=b.scrollTop;noteReading();
}
function keepEnd(){if(log.follow){if(S.phone)settle();else toBottom();}}
// Text of `e`, folded to `lines` until it is opened. Folded ones that turn out to fit lose
// their button (`fitFolds`), so this doesn't guess at the width.
// `whole`: what shows once all of it does, if that isn't the text as it is. `skip`: names of
// attachments that needn't be told.
function foldable(e,cls,text,lines,whole,skip){
  const open=log.open.has(e.seq);
  const box=el("div","fold-box"),part=el("div",cls+(open?"":` clamp c${lines}`));
  if(open&&whole)box.append(whole());
  else{if(PLAIN[e.kind])part.append(text);else withFiles(part,text,e.cut,e.kind==="UserIn",skip);box.append(part);}
  const b=button("more",open?"접기 ▴":"전체 보기 ▾",()=>open?closeLine(e):openLine(e));
  b.setAttribute("aria-expanded",String(open));
  if(!open&&!e.cut){b.dataset.fit="1";b.whole=whole;}
  if(!open&&e.cut)needs(b);
  box.append(b);
  return box;
}
// `text` into `box`, its attachments by their names only: the page can't open the PC's files.
// `links`: with its addresses to press.
function withFiles(box,text,cut,links,skip){
  attachmentParts(text,cut).filter(p=>typeof p==="string"||!skip||!skip.has(p.file)).forEach((p,i,all)=>{
    if(typeof p!=="string"){box.append(el("span","file",`${p.image?"▣":"▤"} ${p.file}`));return;}
    const said=all[i+1]?oneBreak(p):p;
    box.append(...(links?mdWords(said):[said]));
  });
  return box;
}
function fitFolds(root){
  for(const b of root.querySelectorAll("button.more[data-fit]")){const t=b.previousSibling;if(t.clientHeight&&t.scrollHeight<=t.clientHeight+1){if(b.whole)t.replaceWith(b.whole());b.remove();}}
}
const PLAIN={Thinking:1,Tool:1,ToolResult:1,System:1,Error:1};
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
// A change of what is open in the lines: what is read stays where it is.
function around(change){
  noteScroll();change();
  const b=$("log");if(b.offsetWidth){log.top=b.scrollTop;log.follow=atBottom();if(log.follow)$("newLines").hidden=true;else noteReading();}
}
// `text` of the line `e` with its marks.
function marked(e,text,part){return mdElement(text,{open:log.parts,key:e.seq+(part||""),around});}
function toggled(set,seqs,open){for(const seq of seqs)if(open)set.delete(seq);else set.add(seq);renderLog();}
// `14:20` of `14:20:31`.
function minute(e){return e.time.split(":").slice(0,2).join(":");}
function stepsElement(b){
  const seqs=b.steps.map(s=>s.seq),open=seqs.some(seq=>log.groups.has(seq)),single=b.count<=1;
  const d=el("div","msg steps"+(b.live?" live":"")+(single?" one":""));
  const head=button("group",null,()=>toggled(log.groups,seqs,open));
  head.setAttribute("aria-expanded",String(open));
  if(single)head.append(el("span","n",minute(b.steps[0])),el("span","now",b.line),el("span","n",open?"▾":"▸"));
  else{
    head.append(el("span","n",`작업 ${b.count}단계 ${open?"▾":"▸"}`));
    if(b.live)head.append(el("span","now",b.line));
  }
  d.append(head);
  if(open){
    for(const s of b.steps)d.append(stepRow(s,12));
    if(b.ended)d.append(el("div","mark",b.ended));
  }
  return d;
}
function answerElement(b,d){
  const e=b.entry,head=el("div","head"),open=log.ends.has(e.seq);
  const to=b.to&&b.to!=="user"&&b.to!=="사용자"?`→ ${b.to}에게 답장 · `:"";
  if(b.ended){
    const when=button("at",to+minute(e),()=>toggled(log.ends,[e.seq],open));
    when.setAttribute("aria-expanded",String(open));head.append(when);
  }else head.append(el("span","at",to+minute(e)));
  head.append(copyButton(b.text));d.append(head);
  if(b.ended&&open)d.append(el("div","mark",b.ended));
  d.append(marked(e,b.text));
}
function blockElement(b){
  if(b.type==="steps")return stepsElement(b);
  const e=b.entry,d=el("div","msg "+b.type);d.dataset.seq=e.seq;
  if(b.type==="user"){
    const bubble=el("div","bubble");bubble.append(foldable(e,"txt",b.text,12));
    d.append(bubble,el("div","when",minute(e)+(e.joined?" · 작업 중에 덧붙임":"")));
  }else if(b.type==="peer"){
    const to=peerAgent(e.peer),head=`${b.head} · ${minute(e)}`;
    d.append(to!==null?button("head",head,()=>goToPeer(to)):el("div","head",head),foldable(e,"txt",log.open.has(e.seq)?b.text:mdBare(b.text),2,()=>marked(e,b.text)));
  }else if(b.type==="error"){
    d.append(el("div","head",`오류 · ${minute(e)}`),foldable(e,"txt",b.text,12));
  }else answerElement(b,d);
  for(const f of b.folds||[]){
    if(f.fold_kind==="delivered"){d.append(el("div","mark",f.req_id!=null?`답장 보냄 · req ${f.req_id}`:"답장 보냄"));continue;}
    const c=el("details","closing");c.append(el("summary",null,"마무리 글 보기"),marked(f,f.text,"closing"));d.append(c);
  }
  return d;
}
// Everything a block's element shows: the element is made again only when this changes.
function blockLook(b){
  const line=e=>[e.seq,e.cut?1:0,e.text.length,log.open.has(e.seq)?1:0];
  if(b.type!=="steps")return JSON.stringify([b.type,line(b.entry),(b.folds||[]).map(f=>[f.seq,f.fold_kind]),b.ended||"",log.ends.has(b.entry.seq),b.type==="peer"?peerAgent(b.entry.peer):null]);
  return JSON.stringify([b.count,b.live?1:0,b.live||b.count<=1?b.line:null,b.ended||"",b.steps.some(s=>log.groups.has(s.seq)),b.steps.map(line)]);
}
// Put in place without touching what already is: a selection or an open part stays. What goes is
// stepped over and taken out last; if it held its place, all that follows it would be moved.
function placeRows(box,row){
  const stays=new Set(row),staying=e=>{while(e&&!stays.has(e))e=e.nextSibling;return e;};
  let at=staying(box.firstChild);
  for(const e of row){if(e===at)at=staying(at.nextSibling);else box.insertBefore(e,at);}
  for(const e of [...box.childNodes])if(!stays.has(e))e.remove();
}
// `keep`: older lines came in above; what is being read stays where it is.
function renderLog(keep){
  if(S.phone){renderTalk();return;}
  const box=$("log"),node=nodeShown();
  if(S.route.agent===null){box.replaceChildren(el("div","empty","선택된 에이전트가 없어요"));return;}
  if(!log.loaded){if(!box.childNodes.length)box.append(el("div","empty","받는 중…"));return;}
  // Steps unfolded, or a line in full, make the log longer too: that is nothing new.
  const last=log.entries.findLast(e=>turnEnd(e)===null),end=last?last.seq:-1,came=end>log.end;log.end=end;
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
  placeRows(box,row);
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
    tryAgain(id);
  });
}
function tryAgain(id){
  if(!retryIds.has(id))retryIds.set(id,newId());
  act("POST",graphPath(S.route.graph,`request/${id}/retry`),{client_id:retryIds.get(id)},"다시 보냈어요");
}
function goOn(){act("POST",graphPath(S.route.graph,"continue"),{},"이어서 진행해요");}

// ── the messages that wait ──
function renderQueue(){
  const box=$("queue"),node=nodeShown(),graph=S.route.graph;
  const waiting=(node&&node.waiting||[]).filter(w=>!canceled.has(`${graph}/${w.id}`));
  const steer=PHONE_PORT&&node&&node.steer==="ready"?node.working_on:null;
  const key=JSON.stringify([graph,queueOpen,waiting,steer]);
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
    row.append(withFiles(el("div","txt clamp c2"),w.text,[...w.text].length>=200));
    if(steer!=null)row.append(needs(button(null,"지금 전하기",e=>steerWaiting(e.currentTarget,graph,w.id,steer))));
    row.append(b);box.append(row);
  }
  keepEnd();
}

// A waiting message joins what the agent works on. The same id for the same press: an answer that
// was lost is asked for again.
const steerIds=new Map();
async function steerWaiting(b,graph,request,onto){
  const key=`${graph}/${request}/${onto}`,agent=S.route.agent;
  if(!steerIds.has(key))steerIds.set(key,newId());
  needs(b,true);
  const j=await act("POST",graphPath(graph,`node/${agent}/steer`),{request,working_on:onto,client_id:steerIds.get(key)});
  if(j){toast(steered(j),3000);if(j.joined!=null){canceled.add(`${graph}/${request}`);renderQueue();}}
  needs(b);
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
  // While it goes, or waits for its files, there is one thing to press: `보내기` says how far it is.
  const going=waiting?{how:waiting.how}:sending&&(sending.key===draftKey()?sending:{});
  const steer=PHONE_PORT?steerBand(nodeShown(),hasWords(),!!b,going&&{how:going.how,waits:!!waiting}):null;
  band($("steerBand"),steer,()=>send("steer"));
  renderChips();syncSend();
  if($("msg").offsetWidth!==msgWidth)growComposer();
  seatToast();
}
function hasWords(){return !!$("msg").value.trim()||filesOf(draft).length>0;}
function canSend(){return online()&&S.route.agent!==null&&S.brief!==null;}
function syncSend(){
  const b=$("send");
  b.disabled=!waiting&&(!!sending||!canSend()||!hasWords());
  const says=waiting?`올리는 중 ${uploadPercent(filesOf(draft))}%`:sending?"보내는 중…":"보내기";
  $("msg").readOnly=!!waiting;
  const n=agentShown(),away=S.phone&&!!n&&!!n.archived;
  $("composer").hidden=S.route.agent===null||away;$("putAway").hidden=!away;
  if(S.phone){dressSend(b,says);$("msg").classList.toggle("p-gone",leavesBox());$("msg").placeholder=n?`${n.name}에게 말하기`:"메시지 보내기…";}
  else b.textContent=says;
  if(!S.phone&&b.dataset.look){delete b.dataset.look;b.classList.remove("p-down");b.removeAttribute("aria-label");$("msg").placeholder="메시지 보내기…";$("msg").classList.remove("p-gone");}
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
$("msg").onkeydown=e=>{if(e.key==="Enter"&&!e.shiftKey&&!e.isComposing&&enterSends()){e.preventDefault();if(!waiting)send();}};
$("send").onclick=()=>{if(leadsDown())toBottom();else if(waiting)stopWaiting();else send();};
// `how`: `message`, or `steer` into the request `onto`, which is the one shown when it is pressed.
async function send(how="message",anyway,onto){
  const text=$("msg").value,files=filesOf(draft);
  if(!hasWords()||sending||waiting||!canSend())return;
  if(how==="steer"&&onto===undefined){const node=nodeShown();if(!node||node.working_on==null)return;onto=node.working_on;}
  if(hasFailed(draft)){fail({text:"올리지 못한 첨부가 있어요. 다시 올리거나 빼 주세요"});return;}
  if(unfinished(draft)){waiting={mine:draft,how,onto,anyway};fail(null);renderComposer();pump();return;}
  const {graph,agent}=S.route,key=draftKey(),mine=draft,was=life;
  if(anyway)mine.tried=null;
  let started=S.startedMs;
  if(mine.tried){
    // It may have been started again since the last look: then it has forgotten the id.
    sending={how,key};fail(null);renderComposer();
    let error=null;
    try{started=(await api("GET","/api/ping")).started_ms;}catch(e){error=e;}
    sending=null;renderComposer();
    if(draft!==mine||mine.text!==text||!mine.tried)return;
    if(error){if(error.kind!=="auth")fail({text:`보내지 못했어요. 다시 보내 주세요: ${error.message}`});kick();return;}
  }
  const body=how==="steer"?{text,working_on:onto}:messageFor(text,questionsHere(),!!mine.asNew);
  if(files.length)body.attachments=files.map(f=>f.id);
  const plan=sendPlan(mine.tried,body,Date.now(),started,newId,how);
  if(plan.unsure){fail({text:"이미 갔을 수 있어요. 대화를 확인해 주세요",button:"그래도 보내기"},()=>send(how,true));return;}
  const before=mine.tried;
  mine.tried=plan.tried;keepDraft(key,mine);
  const from=log.next;
  sending={how,key,text,shown:how==="message"?shownText(text,files):null};fail(null);renderComposer();
  if(S.phone&&how==="message"){log.single=null;toBottom();renderLog();}
  let error=null,done=null;
  try{done=await api("POST",graphPath(graph,`node/${agent}/${how}`),{...mine.tried.body,client_id:mine.tried.client_id});}
  catch(e){error=e;}
  sending=null;
  // Disconnected meanwhile, and everything erased: it stays so.
  if(was!==life){renderComposer();return;}
  // The chat may have been left, and come back to, meanwhile: what counts is what is written for
  // the agent now.
  const here=S.route.agent!==null&&draftKey()===key,now=here?draft:draftAt(key);
  const ours=!now.tried||now.tried.client_id===mine.tried.client_id;
  const went=new Set(files.map(f=>f.id));
  let why=null;
  if(!error){
    // Written on while it went out: that stays.
    if(now.text===text){now.text="";if(here)$("msg").value="";}
    now.files=filesOf(now).filter(f=>!went.has(f.id));
    now.asNew=false;now.closed=false;if(ours)now.tried=null;
    keepPhotos(graph,agent,requestMade(how,done),files);
    if(how==="steer")toast(steered(done),3000);
    else if(here&&S.phone)log.went={key,from,text:shownText(text,files),ms:pcNow()};
  }else if(error.code==="upload_gone"){
    if(ours)now.tried=null;
    const gone=filesOf(now).filter(f=>(error.uploads||[]).includes(f.id));
    // They went with the message whose answer was lost, or that is how it looks.
    why=gone.some(f=>f.maybe)?"이미 갔을 수 있어요. 대화를 확인해 주세요":error.message;
    for(const f of gone)Object.assign(f,{state:"failed",gone:true,id:null,maybe:false,why:null});
  }else if(error.status===409&&error.message.startsWith("질문이 이미 닫혔어요")){now.closed=true;now.tried=null;}
  else if(neverDone(error)){if(ours)now.tried=before;}
  else if(maybeDone(error)){for(const f of filesOf(now))if(went.has(f.id))f.maybe=true;}
  else if(ours)now.tried=null;
  keepDraft(key,now);
  if(here){
    if(error&&!now.closed&&error.kind!=="auth")fail({text:why||(how==="steer"&&error.kind==="refused"?error.message:`보내지 못했어요. 다시 보내 주세요: ${error.message}`)});
    if(!error)toBottom();
    growComposer();
  }
  renderComposer();
  if(S.phone)renderLog();
  kick();
}
