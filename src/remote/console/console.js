"use strict";
const $=s=>document.getElementById(s);
let token=null,sel=null,tab="log",st=null,busy=false;
let logNode=null,logNext=0,termNext=0;
// The node's state when its log was last asked for, and the first line of the turn it was
// running then (`running_from`): those lines are asked for again when that turn is over.
let logRun=false,foldFrom=null;
const KIND={UserIn:"사용자",RequestIn:"요청 수신",ReplyIn:"답장 수신",Assistant:"응답",Thinking:"생각",Tool:"도구",ToolResult:"도구 결과",SendOut:"요청 전송",ReplyOut:"답장",System:"시스템",Error:"오류"};
const STATUS={idle:"대기",running:"실행 중",waiting:"답장 대기",error:"오류",archived:"보관됨"};
(function(){const u=new URL(location.href);const t=u.searchParams.get("token");if(t){token=t;u.searchParams.delete("token");history.replaceState(null,"",u.pathname+u.search+u.hash);}})();
function el(tag,cls,text){const e=document.createElement(tag);if(cls)e.className=cls;if(text!=null)e.textContent=text;return e;}
let toastT=null;
function toast(m){const t=$("toast");t.textContent=m;t.classList.add("on");clearTimeout(toastT);toastT=setTimeout(()=>t.classList.remove("on"),3500);}
function askToken(m){$("tokMsg").textContent=m||"서버를 띄운 콘솔에 표시된 토큰을 입력하세요.";$("tokModal").classList.add("on");$("tokIn").focus();}
$("tokOk").onclick=()=>{const v=$("tokIn").value.trim();if(!v)return;token=v;$("tokIn").value="";$("tokModal").classList.remove("on");poll();};
$("tokIn").onkeydown=e=>{if(e.key==="Enter")$("tokOk").click();};
async function api(method,path,body){
  const h={"Authorization":"Bearer "+token};
  if(body!==undefined)h["Content-Type"]="application/json";
  const r=await fetch(path,{method,headers:h,body:body!==undefined?JSON.stringify(body):undefined,cache:"no-store"});
  if(r.status===401){token=null;askToken("토큰이 올바르지 않아요. 다시 입력하세요.");throw new Error("401");}
  const j=await r.json().catch(()=>({}));
  if(!r.ok)throw new Error(j.error||("HTTP "+r.status));
  return j;
}
async function act(method,path,body,ok){try{await api(method,path,body);if(ok)toast(ok);poll();}catch(e){if(e.message!=="401")toast("실패: "+e.message);}}
function setConn(on){$("conn").className="dot "+(on?"on":"off");}
function node(id){return st&&st.nodes.find(n=>n.id===id);}
// An agent that waits for the user's answer to its question: `질문 대기` in amber (ask-user 4.1).
function statusBadge(n){return n.waiting_for_user?el("span","badge interrupted","질문 대기"):el("span","badge "+n.status,STATUS[n.status]||n.status);}
function renderHeader(){
  const run=st.nodes.filter(n=>n.status==="running").length;
  const turns=st.max_total_turns===__UNLIMITED__?`${st.total_turns}`:`${st.total_turns}/${st.max_total_turns}`;
  $("stats").textContent=`에이전트 ${st.nodes.length} · 실행 중 ${run} · 턴 ${turns} · v${st.version}`;
}
function renderAgents(){
  const box=$("agents");box.replaceChildren();
  if(!st.nodes.length){box.append(el("div","empty","에이전트가 없어요"));return;}
  for(const n of st.nodes){
    const a=el("div","agent"+(n.id===sel?" sel":"")+(n.archived?" archived":""));
    const t=el("div","nm");t.append(el("div",null,n.name));t.append(el("div","rt",n.runtime_label+(n.queued?` · 대기열 ${n.queued}`:"")+(n.turns?` · ${n.turns}턴`:"")));
    a.append(t,statusBadge(n));
    a.onclick=()=>{sel=n.id;setTab("log");renderAgents();poll();};
    box.append(a);
  }
}
function renderNodeBar(n){
  const bar=$("nodeBar");bar.replaceChildren();
  if(!n){bar.append(el("span","stat","왼쪽에서 에이전트를 선택하세요."));return;}
  bar.append(el("span","title",n.name),statusBadge(n));
  if(n.usage&&n.usage.has_usage)bar.append(el("span","stat",`토큰 ${n.usage.input_tokens}/${n.usage.output_tokens}`+(n.usage.has_cost?` · $${n.usage.cost_usd.toFixed(3)}`:"")));
  bar.append(el("span","spacer"));
  const b1=el("button","danger","■ 중지");b1.onclick=()=>act("POST",`/api/node/${n.id}/stop`,{},"중지했어요");
  const b2=el("button",null,"세션 초기화");b2.onclick=()=>{if(confirm(n.name+" 의 세션을 초기화할까요?"))act("POST",`/api/node/${n.id}/reset`,{},"세션을 초기화했어요");};
  const b3=el("button",null,n.archived?"복원":"보관");b3.onclick=()=>act("POST",`/api/node/${n.id}/archive`,{archived:!n.archived});
  bar.append(b1,b2,b3);
}
async function pollLog(){
  const n=sel!=null?node(sel):null;renderNodeBar(n);
  const box=$("log");
  if(!n){if(logNode!==null){box.replaceChildren();logNode=null;}if(!box.childNodes.length)box.append(el("div","empty","선택된 에이전트가 없어요"));return;}
  const running=n.status==="running";
  if(logNode!==sel){box.replaceChildren();logNode=sel;logNext=0;foldFrom=null;}
  // A turn seen running is over: its lines are judged now.
  const refold=foldFrom!==null&&!running;
  if(!refold&&running===logRun&&n.log_next_seq===logNext&&box.childNodes.length)return;
  logRun=running;
  let since=refold?Math.min(foldFrom,logNext):logNext;
  let j=await api("GET",`/api/node/${sel}/log?since=${since}`);
  if(logNode!==sel)return;
  // It ended between two looks (another may have begun): ask again from its first line.
  if(foldFrom!==null&&foldFrom<since&&j.running_from!==foldFrom){since=foldFrom;j=await api("GET",`/api/node/${sel}/log?since=${since}`);if(logNode!==sel)return;}
  if(j.reset||j.next_seq<logNext){box.replaceChildren();}
  else if(since<logNext){for(const o of [...box.querySelectorAll("[data-seq],[data-from]")])if(+(o.dataset.seq??o.dataset.from)>=since)o.remove();}
  foldFrom=j.running_from??null;
  const atBottom=box.scrollHeight-box.scrollTop-box.clientHeight<60;
  const empty=box.querySelector(".empty");if(empty&&j.entries.length)empty.remove();
  for(const e of j.entries){if(e.kind==="ToolResult"&&!e.text)continue;
    // Folded by the backend (reply-rules spec 5.2): under the line it goes with, if that is still
    // here; else shown as a line of its own, so nothing goes missing.
    const into=e.folded_into!=null?box.querySelector(`.e[data-seq="${e.folded_into}"]`):null;
    if(into&&e.fold_kind==="same")continue;
    if(into&&e.fold_kind==="closing"){let f=into.querySelector(":scope > details.fold");
      if(!f){f=el("details","fold");f.dataset.from=e.seq;f.append(el("summary",null,"마무리 글 보기"));into.append(f);}
      const t=el("div","fold-text",e.text);t.dataset.from=e.seq;f.append(t);continue;}
    if(into&&e.fold_kind==="delivered"){const f=el("span","fold",e.req_id!=null?`답장 보냄 · req ${e.req_id}`:"답장 보냄");f.dataset.from=e.seq;into.append(f);continue;}
    const d=el("div","e "+e.kind);d.dataset.seq=e.seq;
    // An edited waiting message comes again under its request: the old text was never delivered.
    if(e.kind==="UserIn"&&e.req_id){for(const o of box.querySelectorAll(`.UserIn[data-rid="${e.req_id}"]`))o.remove();d.dataset.rid=e.req_id;}
    d.append(el("span","k",`${e.time} ${KIND[e.kind]||e.kind}${e.joined?" (작업 중에 덧붙임)":""}`),document.createTextNode(e.text));box.append(d);}
  while(box.childNodes.length>2000)box.firstChild.remove();
  if(!box.childNodes.length)box.append(el("div","empty","로그가 없어요"));
  logNext=j.next_seq;
  if(atBottom||j.entries.length===box.childNodes.length)box.scrollTop=box.scrollHeight;
}
function short(s,n){s=s||"";return s.length>n?s.slice(0,n)+"…":s;}
function renderTimeline(){
  const box=$("timeline");box.replaceChildren();
  const reqs=st.requests.slice().reverse();
  if(!reqs.length){box.append(el("div","empty","요청이 아직 없어요"));return;}
  const LBL={Open:"진행 중",Answered:"응답함",Error:"오류",Interrupted:"중단"};
  for(const r of reqs){
    // A waiting message that joined a request shows inside that one.
    if(r.shown_in!=null)continue;
    const c=el("div","req");const hd=el("div","hd");
    const asking=r.status==="Open"&&r.ask&&r.ask.to_user;
    hd.append(el("b",null,`#${r.id}`),el("span",null,`${r.from_name} → ${r.to_name}`),asking?el("span","badge interrupted","답 기다림"):el("span","badge "+String(r.status).toLowerCase(),r.joined_into?`#${r.joined_into}에 덧붙임`:LBL[r.status]||r.status),el("span","spacer"),el("span",null,r.created_at+(r.finished_ms&&r.created_ms?` · ${((r.finished_ms-r.created_ms)/1000).toFixed(1)}s`:"")));
    c.append(hd,el("div","c",short(r.content,600)));
    (r.added||[]).forEach((t,i)=>{const from=(r.added_from||[])[i];c.append(el("div","a",`덧붙임${from!=null?` #${from}`:""} · ${short(t,600)}`));});
    if(r.reply)c.append(el("div","r",short(r.reply,800)));
    box.append(c);
  }
}
async function pollTerm(){
  const j=await api("GET",`/api/terminal?since=${termNext}`);
  $("termCwd").textContent=j.cwd;const s=$("termState");s.textContent=j.running?"실행 중":"대기";s.className="badge "+(j.running?"running":"idle");
  const box=$("term");
  if(j.next_seq<termNext){box.replaceChildren();termNext=0;return;}
  const atBottom=box.scrollHeight-box.scrollTop-box.clientHeight<60;
  for(const l of j.lines){box.append(el("div",l.kind,(l.kind==="command"?"> ":"")+l.text));}
  while(box.childNodes.length>3000)box.firstChild.remove();
  termNext=j.next_seq;
  if(atBottom)box.scrollTop=box.scrollHeight;
}
async function poll(){
  if(!token){askToken();return;}
  if(busy)return;busy=true;
  try{
    const s=await api("GET","/api/state");setConn(true);
    $("setupModal").classList.toggle("on",s.graph===null);
    if(s.graph===null){st=null;$("stats").textContent="그래프 없음";$("agents").replaceChildren(el("div","empty","그래프가 없어요"));return;}
    st=s;renderHeader();renderAgents();
    if(tab==="log")await pollLog();else if(tab==="timeline")renderTimeline();else if(tab==="term")await pollTerm();
  }catch(e){if(e.message!=="401")setConn(false);}
  finally{busy=false;}
}
function setTab(t){
  // Leaving the questions: what was answered or closed here has been seen.
  if(t!=="ask")for(const [k,c] of cards)if(c.dataset.answered||c.dataset.closed){c.remove();cards.delete(k);}
  tab=t;for(const b of document.querySelectorAll(".tab"))b.classList.toggle("on",b.dataset.tab===t);for(const v of ["log","timeline","term","ask"])$("v-"+v).classList.toggle("on",v===t);}
for(const b of document.querySelectorAll(".tab"))b.onclick=()=>{setTab(b.dataset.tab);poll();};
async function send(){
  const t=$("msg").value;if(!t.trim())return;
  if(sel==null){toast("먼저 에이전트를 선택하세요");return;}
  try{await api("POST",`/api/node/${sel}/message`,{content:t});$("msg").value="";poll();}catch(e){if(e.message!=="401")toast("전송 실패: "+e.message);}
}
$("send").onclick=send;
$("msg").onkeydown=e=>{if(e.key==="Enter"&&!e.shiftKey&&!e.isComposing){e.preventDefault();send();}};
$("stopAll").onclick=()=>{if(confirm("모든 에이전트와 터미널을 정지할까요?"))act("POST","/api/stop_all",{},"모두 정지했어요");};
$("addAgent").onclick=async()=>{
  const name=$("newName").value.trim();
  try{const j=await api("POST","/api/agent",{runtime:$("newRt").value,name:name||undefined});$("newName").value="";sel=j.id;toast(`${j.name} 을(를) 추가했어요`);poll();}catch(e){if(e.message!=="401")toast("추가 실패: "+e.message);}
};
async function runCmd(){const c=$("cmd").value;if(!c.trim())return;try{await api("POST","/api/terminal/run",{command:c});$("cmd").value="";poll();}catch(e){if(e.message!=="401")toast("실행 실패: "+e.message);}}
$("run").onclick=runCmd;
$("cmd").onkeydown=e=>{if(e.key==="Enter"&&!e.isComposing){e.preventDefault();runCmd();}};
$("termStop").onclick=()=>act("POST","/api/terminal/stop",{},"터미널을 중지했어요");
$("setupOk").onclick=()=>{const w=$("setupWs").value.trim();if(!w){toast("작업 폴더를 입력하세요");return;}act("POST","/api/store/open_workspace",{workspace:w},"그래프를 만들었어요");};
$("setupWs").onkeydown=e=>{if(e.key==="Enter"&&!e.isComposing)$("setupOk").click();};
// Questions agents ask the user (ask-user spec 3, stage 3): from `/api/inbox`, asked again only
// when `/api/graphs` says its `inbox_rev` (or the backend) changed. A card stays while its
// question is open, so what is being written survives every refresh. Every text goes in as text.
let inboxKey=null,inboxBusy=false;
const cards=new Map();
function ago(ms){const m=Math.max(0,Math.round((Date.now()-ms)/60000));return m<1?"방금":m<60?`${m}분 전`:m<1440?`${Math.floor(m/60)}시간 전`:`${Math.floor(m/1440)}일 전`;}
function qKey(q){return q.graph+"/"+q.id;}
function questionCard(q){
  const c=el("div","q");c.dataset.key=qKey(q);
  const hd=el("div","hd");hd.append(el("b",null,q.name),el("span",null,`${q.graph_name} · ${ago(q.created_ms)}`));
  c.append(hd);
  const p=q.path||{};const steps=[];if(p.first_line)steps.push(`"${p.first_line}"`);for(const a of p.agents||[])steps.push(a);
  if(steps.length>1)c.append(el("div","path",steps.join(" › ")));
  if(q.upstream_closed)c.append(el("div","gone","맡긴 요청은 이미 끝났어요. 답하면 이 에이전트만 이어서 일해요"));
  const quote=el("div","quote");quote.append(el("div","lbl","에이전트의 질문"),el("div","txt",q.ask.question));
  if(q.ask.context)quote.append(el("div","ctx",q.ask.context));
  c.append(quote);
  if(!q.blocking&&q.ask.default!=null)c.append(el("div","gone",`기본값으로 진행 중: ${q.ask.default}`));
  let choice=null;
  const opts=q.ask.options||[];
  const name="q-"+qKey(q);
  for(const o of opts){
    const row=el("label","opt");const r=el("input");r.type="radio";r.name=name;r.value=o.label;
    r.onchange=()=>{choice=o.label;sync();};
    const t=el("div");const l=el("span",null,o.label);t.append(l);
    if(q.ask.recommend===o.label)t.append(el("span","rec","추천"));
    if(o.detail)t.append(el("div","d",o.detail));
    row.append(r,t);c.append(row);
  }
  const ta=el("textarea");ta.placeholder="직접 쓰거나 덧붙이기 (비밀번호나 키는 적지 마세요)";
  ta.oninput=sync;c.append(ta);
  const acts=el("div","acts");
  const free=el("button",null,"알아서 해 주세요");
  const send=el("button","primary","보내기");send.title="답은 에이전트에게 글로만 전해져요. 앱의 권한은 바뀌지 않아요";
  const fail=el("div","fail");
  acts.append(free,el("span","spacer"),send);c.append(acts,fail);
  function sync(){send.disabled=!(choice||ta.value.trim());}
  sync();
  async function answer(body,shown){
    send.disabled=free.disabled=ta.disabled=true;send.textContent="보내는 중…";fail.textContent="";
    try{
      const j=await api("POST",`/api/g/${encodeURIComponent(q.graph)}/question/${q.id}/answer`,body);
      const done=el("div","done",j.paused?"✓ 답했어요. 그래프가 멈춰 있어서 이어서 진행하면 전해져요":`✓ 답했어요: ${shown}`);
      c.replaceChildren(hd,done);c.dataset.answered="1";inboxKey=null;
    }catch(e){
      send.textContent="보내기";free.disabled=ta.disabled=false;sync();
      if(e.message!=="401")fail.textContent=`보내지 못했어요. 다시 보내 주세요: ${e.message}`;
    }
  }
  send.onclick=()=>{const text=ta.value.trim();const body={};if(choice)body.choice=choice;if(text)body.text=text;answer(body,[choice,text].filter(Boolean).join(" · "));};
  free.onclick=()=>answer({delegate:true},"알아서 해 주세요");
  return c;
}
function renderQuestions(list){
  const box=$("questions");
  const open=new Set(list.map(qKey));
  // Answered here: kept, folded. Closed elsewhere: dropped unless something was written in it.
  for(const [k,c] of cards){if(open.has(k)||c.dataset.answered)continue;const ta=c.querySelector("textarea");
    if(ta&&ta.value.trim()){if(!c.dataset.closed){c.dataset.closed="1";for(const i of c.querySelectorAll("button,input,textarea"))i.disabled=true;c.append(el("div","gone","질문이 닫혔어요. 쓴 글은 복사해서 채팅으로 보낼 수 있어요"));}continue;}
    c.remove();cards.delete(k);}
  // New ones go below: nothing moves under what is being written (oldest first the first time).
  for(const q of list){const k=qKey(q);if(cards.has(k))continue;const c=questionCard(q);cards.set(k,c);box.append(c);}
  const blocking=list.filter(q=>q.blocking).length,defaults=list.length-blocking;
  for(const e of [...box.children])if(!e.classList.contains("q"))e.remove();
  if(!cards.size){box.append(el("div","empty","확인할 것이 없어요"),el("div","empty","에이전트가 물으면 여기에 모여요"));}
  else box.prepend(el("div","qsec",`질문 ${blocking}`+(defaults?` · 기본값으로 진행 중 ${defaults}`:"")));
  $("askCount").textContent=blocking?String(blocking):"";
}
async function pollInbox(){
  if(!token||inboxBusy)return;inboxBusy=true;
  try{
    const g=await api("GET","/api/graphs");
    const key=`${g.started_ms}:${g.inbox_rev}`;
    if(key!==inboxKey){const j=await api("GET","/api/inbox");inboxKey=key;renderQuestions(j.questions||[]);}
  }catch(e){}
  finally{inboxBusy=false;}
}
setInterval(poll,1000);
setInterval(pollInbox,2000);
poll();pollInbox();
