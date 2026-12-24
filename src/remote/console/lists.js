// The lists: graphs, agents, the timeline and the questions of every graph.
function short(s,n){s=s||"";return s.length>n?s.slice(0,n)+"…":s;}
function badge(n){const [cls,text]=agentBadge(n);return el("span","badge "+cls,text);}

// ── graphs ──
const NO_GRAPHS="아직 그래프가 없어요. PC의 Wovi에서 만들어 주세요";
function renderGraphs(){
  const box=$("v-graphs");
  if(!S.graphs){if(!box.childNodes.length)box.append(el("div","empty","받는 중…"));return;}
  const list=S.graphs.index.graphs;
  const key=JSON.stringify(list.map(g=>[g.id,g.name,graphLine(S.graphs.status[g.id])]));
  if(box.dataset.key===key)return;
  box.dataset.key=key;box.replaceChildren();
  if(!list.length){box.append(el("div","empty",NO_GRAPHS));return;}
  for(const g of list){
    const s=S.graphs.status[g.id];
    const b=button("rowbtn",null,()=>go({screen:"agents",graph:g.id,agent:null}));
    const t=el("div","nm");t.append(el("div","name",g.name),el("div","rt",graphLine(s)));
    b.append(t);
    if(s&&s.questions)b.append(el("span","badge interrupted","질문"));
    else if(s&&s.errors)b.append(el("span","badge error","오류"));
    b.append(el("span","go","›"));box.append(b);
  }
}
function renderPick(){
  const p=$("graphPick");
  if(!S.graphs||document.activeElement===p)return;
  const list=S.graphs.index.graphs,key=JSON.stringify([S.route.graph,list.map(g=>[g.id,g.name,!S.graphs.status[g.id]])]);
  if(p.dataset.key===key)return;
  p.dataset.key=key;p.replaceChildren();
  for(const g of list){const o=el("option",null,g.name+(S.graphs.status[g.id]?"":" (아직 열지 않음)"));o.value=g.id;p.append(o);}
  p.value=S.route.graph??"";
}
$("graphPick").onchange=()=>{const id=$("graphPick").value;$("graphPick").blur();go({screen:"agents",graph:id,agent:null});};

// ── a graph that isn't open ──
// Opening it can start work again, so only the button does.
function renderClosed(){
  const box=$("v-closed"),c=S.closed,key=c?JSON.stringify(c):"";
  if(box.dataset.key===key)return;
  box.dataset.key=key;box.replaceChildren();
  if(!c)return;
  const card=el("div","closed");card.append(el("p",null,"아직 열지 않은 그래프예요"));
  if(c.auto_resume)card.append(el("p","rt","열면 남은 작업이 이어져요"));
  const graph=S.route.graph;
  const b=needs(button("primary","열기",async()=>{needs(b,true);if(!await act("POST",graphPath(graph,"open"),{}))needs(b);}));
  card.append(b);box.append(card);
}

// ── agents ──
let archivedOpen=false;
function renderAgents(){
  const box=$("agents"),b=S.brief;
  if(!b&&limited()&&S.graphs&&!S.graphs.index.graphs.length){box.replaceChildren(el("div","empty",NO_GRAPHS));delete box.dataset.key;return;}
  if(!b){if(!S.closed&&S.route.graph!==null){if(!box.childNodes.length)box.append(el("div","empty","받는 중…"));}else{box.replaceChildren();delete box.dataset.key;}return;}
  if(S.phone)S.order=keepOrder(S.order||agentOrder(b.nodes),b.nodes);
  const by=new Map(b.nodes.map(n=>[n.id,n]));
  const all=(S.phone?S.order:b.nodes.map(n=>n.id)).map(id=>by.get(id));
  const news=S.phone?all.filter(hasNews).map(n=>n.id):[],now=Date.now();
  const when=n=>S.phone&&n.line_ms&&n.status!=="running"?agoShort(n.line_ms,now):"";
  const key=JSON.stringify([S.phone,S.route.agent,archivedOpen,all,news,all.map(when)]);
  if(box.dataset.key===key)return;
  box.dataset.key=key;
  const focused=box.contains(document.activeElement)?document.activeElement.dataset.id:null;
  const top=box.scrollTop;box.replaceChildren();
  const row=n=>{
    const a=button("rowbtn agent"+(n.id===S.route.agent?" sel":"")+(n.archived?" archived":""),null,()=>openAgent(S.route.graph,n.id));
    a.dataset.id=n.id;
    const t=el("div","nm"),waits=n.queued?`대기열 ${n.queued}`:null;
    if(!S.phone){
      // The wide list keeps `now`, in the CLI's own words.
      t.append(el("div","name",n.name),el("div","rt",[n.runtime_label,n.last!=null?null:n.asks!=null?agentLine(n):n.now,waits,n.turns?`${n.turns}턴`:null].filter(Boolean).join(" · ")));
      a.append(t,badge(n));return a;
    }
    const top=el("div","l1"),low=el("div","l2");
    if(news.includes(n.id)){const dot=el("span","new");dot.setAttribute("role","img");dot.setAttribute("aria-label","새 답");top.append(dot);}
    top.append(el("span","name",n.name));
    if(waits)top.append(el("span","rt",waits));
    top.append(el("span","spacer"),badge(n));
    low.append(el("span","rt line",agentLine(n)||n.runtime_label));
    if(when(n))low.append(el("span","rt",when(n)));
    t.append(top,low);a.append(t);return a;
  };
  const live=all.filter(n=>!n.archived),kept=all.filter(n=>n.archived);
  if(!all.length)box.append(el("div","empty","에이전트가 없어요"));
  box.append(...live.map(row));
  if(kept.length){
    const head=button("group",`보관 ${kept.length} ${archivedOpen?"▾":"▸"}`,()=>{archivedOpen=!archivedOpen;renderAgents();});
    head.setAttribute("aria-expanded",String(archivedOpen));box.append(head);
    if(archivedOpen)box.append(...kept.map(row));
  }
  box.scrollTop=top;
  if(focused){const f=[...box.children].find(c=>c.dataset.id===focused);if(f)f.focus();}
}
function openAgent(graph,agent){
  if(!S.phone)S.tab="log";
  go({screen:"chat",graph,agent});
}

// ── new answers (mobile spec 11.5) ──
// `latest`: for each graph when its agents last answered, as far as `brief` told; an agent at work
// or asking something keeps what it had. `seen`: what is kept on this phone, or what would be if it
// could.
let latest=new Map(),seen=null;
function seenHere(){
  let kept=null;try{kept=readSeen(localStorage.getItem("wovi.seen"));}catch(e){}
  if(kept)seen=kept;
  else if(!seen){seen={since:Date.now(),graphs:{}};keepSeen();}
  return seen;
}
function keepSeen(){try{localStorage.setItem("wovi.seen",JSON.stringify(seen));}catch(e){}}
function noteAnswers(){
  seenHere();
  const was=latest.get(S.route.graph)||new Map(),now=new Map();latest.set(S.route.graph,now);
  for(const n of S.brief.nodes){const ms=n.last!=null?n.line_ms:doingOf(n)!=null||n.asks!=null?was.get(n.id):0;if(ms)now.set(n.id,ms);}
}
function answeredAt(id){const of=latest.get(S.route.graph);return of&&of.get(id)||0;}
function hasNews(n){const ms=answeredAt(n.id);return !!ms&&isNewAnswer(seenHere(),S.route.graph,n.id,ms);}
// The chat of `n` shows all it said, also in a turn that still runs, of which `brief` tells no
// answer. Agents that are gone are forgotten with it.
function sawAnswers(n){
  const graph=S.route.graph,said=log.entries.findLast(e=>e.kind==="ReplyOut"||e.kind==="Assistant"),ms=Math.max(answeredAt(n.id),said&&said.ms||0);
  if(!ms||!isNewAnswer(seenHere(),graph,n.id,ms))return;
  const of=seen.graphs[graph]||{},now={};
  for(const {id} of S.brief.nodes)if(of[id])now[id]=of[id];
  now[n.id]=ms;seen.graphs[graph]=now;keepSeen();
}

// ── timeline ──
const TL_LABEL={Open:"진행 중",Answered:"응답함",Error:"오류",Interrupted:"중단",Cancelled:"취소됨"};
function emptyTimeline(){return {tag:null,page:{requests:[],older:false},loaded:false,full:new Map(),loadingOlder:false};}
let timeline=emptyTimeline();
async function lookAtTimeline(){
  if(timeline.loaded&&timeline.tag===S.tag)return;
  const mine=timeline,tag=S.tag;
  const j=await api("GET",graphPath(S.route.graph,`requests?limit=${requestsToRead(timeline.page.requests)}`));
  if(mine!==timeline)return;
  timeline.page=mergeRequests(timeline.page,j);timeline.tag=tag;timeline.loaded=true;
}
async function olderRequests(){
  if(timeline.loadingOlder)return;
  const mine=timeline,list=timeline.page.requests;timeline.loadingOlder=true;renderTimeline();
  try{
    const j=await api("GET",graphPath(S.route.graph,`requests?before=${list[list.length-1].id}&limit=30`));
    if(mine!==timeline)return;
    const have=new Set(timeline.page.requests.map(r=>r.id));
    timeline.page={requests:timeline.page.requests.concat(j.requests.filter(r=>!have.has(r.id))),older:j.older};
  }catch(e){if(e.kind!=="auth")toast("이전 요청을 받지 못했어요. 다시 눌러 주세요");}
  finally{if(mine===timeline){timeline.loadingOlder=false;renderTimeline();}}
}
// A card in full, as long as the request is what it was then (`look`).
async function wholeRequest(id,look){
  const mine=timeline;
  try{const j=await api("GET",graphPath(S.route.graph,`request/${id}`));if(mine!==timeline)return;timeline.full.set(id,{look,j});renderTimeline();}
  catch(e){if(e.kind!=="auth")toast(e.status===404?"정리된 요청이라 앞부분만 남아 있어요":"전체 글을 받지 못했어요. 다시 눌러 주세요");}
}
function requestCard(r){
  const c=el("div","req");const hd=el("div","hd");
  const look=JSON.stringify(r),whole=timeline.full.get(r.id);
  const full=whole&&whole.look===look?whole.j:null;
  const asking=r.status==="Open"&&r.ask_user;
  const state=asking?el("span","badge interrupted","답 기다림"):el("span","badge "+String(r.status).toLowerCase(),r.joined_into?`#${r.joined_into}에 덧붙임`:TL_LABEL[r.status]||r.status);
  hd.append(el("b",null,`#${r.id}`),el("span","who",`${r.from_name} → ${r.to_name}`),state,el("span","spacer"),el("span",null,r.created_at+(r.finished_ms&&r.created_ms?` · ${((r.finished_ms-r.created_ms)/1000).toFixed(1)}s`:"")));
  const cut=(text,was)=>text+(was?"…":"");
  c.append(hd,full&&full.content!=null?withFiles(el("div","c"),full.content):withFiles(el("div","c"),cut(r.content,r.content_cut),r.content_cut));
  const added=full&&full.added||r.added||[];
  added.forEach((t,i)=>{const from=(r.added_from||[])[i];c.append(withFiles(el("div","a",`덧붙임${from!=null?` #${from}`:""} · `),t,!full&&r.added_cut));});
  if(r.reply)c.append(el("div","r",full&&full.reply!=null?full.reply:cut(r.reply,r.reply_cut)));
  if((r.content_cut||r.reply_cut||r.added_cut)&&!full)c.append(needs(button("more","전체 보기 ▾",()=>wholeRequest(r.id,look))));
  return c;
}
function renderTimeline(){
  const box=$("timeline"),t=timeline;
  const key=JSON.stringify([S.route.graph,t.loaded,t.page,t.loadingOlder,[...t.full].map(([id,w])=>[id,w.look])]);
  if(box.dataset.key===key)return;
  box.dataset.key=key;const top=box.scrollTop;box.replaceChildren();
  if(!t.loaded){box.append(el("div","empty","받는 중…"));return;}
  if(!t.page.requests.length){box.append(el("div","empty","요청이 아직 없어요"));return;}
  for(const r of t.page.requests)box.append(requestCard(r));
  if(t.page.older)box.append(needs(button("older",t.loadingOlder?"받는 중…":"이전 요청 보기",olderRequests)));
  box.scrollTop=top;
}

// ── questions ──
// From `/api/inbox`, asked again only when `/api/graphs` says its `inbox_rev` (or the backend)
// changed. A card stays while its question is open, so what is being written survives every
// refresh.
let inboxKey=null;
const cards=new Map();
function ago(ms){const m=Math.max(0,Math.round((Date.now()-ms)/60000));return m<1?"방금":m<60?`${m}분 전`:m<1440?`${Math.floor(m/60)}시간 전`:`${Math.floor(m/1440)}일 전`;}
function qKey(q){return q.graph+"/"+q.id;}
function questionCard(q){
  const c=el("div","q");c.dataset.key=qKey(q);
  const hd=el("div","hd");hd.append(button("name",q.name,()=>openAgent(q.graph,q.node)),el("span",null,`${q.graph_name} · ${ago(q.created_ms)}`));
  c.append(hd);
  const p=q.path||{};const steps=[];if(p.first_line)steps.push(`"${p.first_line}"`);for(const a of p.agents||[])steps.push(a);
  if(steps.length>1)c.append(el("div","path",steps.join(" › ")));
  if(q.upstream_closed)c.append(el("div","gone","맡긴 요청은 이미 끝났어요. 답하면 이 에이전트만 이어서 일해요"));
  const quote=el("div","quote");quote.append(el("div","lbl","에이전트의 질문"),mdElement(q.ask.question));
  if(q.ask.context){const ctx=el("div","ctx");ctx.append(mdElement(q.ask.context));quote.append(ctx);}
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
  const free=button(null,"알아서 해 주세요");
  const send=button("primary","보내기");send.title="답은 에이전트에게 글로만 전해져요. 앱의 권한은 바뀌지 않아요";
  const fail=el("div","fail");
  acts.append(free,el("span","spacer"),send);
  // A phone can't answer for a graph that isn't open (mobile spec 4.4): it opens it first.
  const shut=el("div","acts shut"),open=button("primary","열기",async()=>{needs(open,true);await act("POST",graphPath(q.graph,"open"),{});needs(open);});
  shut.append(el("span","txt","아직 열지 않은 그래프예요"),el("span","spacer"),needs(open));shut.hidden=true;
  c.shut=yes=>{acts.hidden=yes;shut.hidden=!yes;};
  c.graph=q.graph;
  c.append(acts,shut,fail);
  function sync(){needs(send,!(choice||ta.value.trim()));}
  needs(free);
  sync();
  // The same answer pressed again after a lost one goes with the same id.
  let tried={look:"",id:null};
  async function answer(body,shown){
    const look=JSON.stringify(body);if(tried.look!==look)tried={look,id:newId()};
    needs(send,true);needs(free,true);ta.disabled=true;send.textContent="보내는 중…";fail.textContent="";
    try{
      const j=await api("POST",graphPath(q.graph,`question/${q.id}/answer`),{...body,client_id:tried.id});
      const done=el("div","done",j.paused?"✓ 답했어요. 그래프가 멈춰 있어서 이어서 진행하면 전해져요":`✓ 답했어요: ${shown}`);
      c.replaceChildren(hd,done);c.dataset.answered="1";inboxKey=null;kick();
    }catch(e){
      send.textContent="보내기";needs(free);ta.disabled=false;sync();
      if(e.code==="graph_closed"){delete S.graphs.status[q.graph];c.shut(true);kick();}
      else if(e.kind!=="auth")fail.textContent=`보내지 못했어요. 다시 보내 주세요: ${e.message}`;
    }
  }
  send.onclick=()=>{const text=ta.value.trim();const body={};if(choice)body.choice=choice;if(text)body.text=text;answer(body,[choice,text].filter(Boolean).join(" · "));};
  free.onclick=()=>answer({delegate:true},"알아서 해 주세요");
  return c;
}
// Blocking questions above, those that go on with their default below; in each the oldest first.
function renderQuestions(list){
  const box=$("questions");
  const open=new Set(list.map(qKey));
  // Answered here: kept, folded. Closed elsewhere: dropped unless something was written in it.
  for(const [k,c] of cards){if(open.has(k)||c.dataset.answered)continue;const ta=c.querySelector("textarea");
    if(ta&&ta.value.trim()){if(!c.dataset.closed){c.dataset.closed="1";for(const i of c.querySelectorAll("button:not(.name),input,textarea")){i.disabled=true;delete i.dataset.needs;}c.append(el("div","gone","질문이 닫혔어요. 쓴 글은 복사해서 채팅으로 보낼 수 있어요"));}continue;}
    c.remove();cards.delete(k);}
  const blocking=list.filter(q=>q.blocking).length,defaults=list.length-blocking;
  for(const e of [...box.children])if(!e.classList.contains("q"))e.remove();
  // New ones go below their kind: nothing moves under what is being written.
  for(const q of list){const k=qKey(q);if(cards.has(k))continue;
    const c=questionCard(q);c.dataset.kind=q.blocking?"wait":"default";cards.set(k,c);
    box.insertBefore(c,q.blocking?box.querySelector('.q[data-kind="default"]'):null);}
  if(!cards.size){box.append(el("div","empty","확인할 것이 없어요"),el("div","empty","에이전트가 물으면 여기에 모여요"));}
  else box.prepend(el("div","qsec",`질문 ${blocking}`+(defaults?` · 기본값으로 진행 중 ${defaults}`:"")));
}
function openCards(){for(const c of cards.values())c.shut(limited()&&!!S.graphs&&!S.graphs.status[c.graph]);}
function dropDoneCards(){for(const [k,c] of cards)if(c.dataset.answered||c.dataset.closed){c.remove();cards.delete(k);}}
function showCount(n){for(const id of ["askCount","askCountPhone"])$(id).textContent=n?String(n):"";}
