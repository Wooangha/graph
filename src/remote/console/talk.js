// The phone's chat (phone screens spec 9): the log by its requests, what goes on now, and where one
// comes in. `chat.js` asks for the log and sends; a wide page shows it in its own way there.

// ── what is so ──
// The requests to the agent shown that aren't over.
function openHere(){
  const id=S.route.agent,node=nodeShown(),open=new Set((S.brief&&S.brief.jobs||[]).filter(j=>j.to===id&&j.end==null).map(j=>j.id));
  if(node){if(node.working_on!=null)open.add(node.working_on);for(const w of node.waiting||[])open.add(w.id);}
  for(const id of [...open])if(canceled.has(`${S.route.graph}/${id}`))open.delete(id);
  return open;
}
function jobOf(request){return request!==null&&S.brief&&(S.brief.jobs||[]).find(j=>j.id===request)||null;}
function queuedHere(request){
  const job=jobOf(request),node=nodeShown();
  return !!job&&job.state==="queued"||!!node&&(node.waiting||[]).some(w=>w.id===request);
}
function givenHere(under){return S.brief?givenWork(S.brief,S.route.agent,pcNow(),under):[];}
// The request its agent works on now; `null`: it doesn't, or on nothing that is asked for.
function workedOn(){
  const n=agentShown(),node=nodeShown();
  if(!n||n.status!=="running")return null;
  if(node&&node.working_on!=null)return node.working_on;
  const job=(S.brief.jobs||[]).find(j=>j.to===n.id&&j.state==="running");
  return job?job.id:null;
}
function aloneAt(){const at=workedOn();return at!==null&&!givenHere(at).length?at:null;}
// The log's groups, made anew only when a line or what is open changed.
function talkNow(){
  const n=agentShown(),at=workedOn(),how={open:openHere(),alone:aloneAt(),running:!!n&&n.status==="running",now:at!==null&&log.foldFrom!==null?{from:log.foldFrom,request:at}:null,
    // No more than some of the work is told.
    waits:!!n&&n.status==="waiting"&&S.brief.more_jobs>0},key=JSON.stringify([[...how.open],how.alone,how.running,how.now,how.waits]);
  if(!log.talk||log.talk.entries!==log.entries||log.talk.key!==key)log.talk={entries:log.entries,key,groups:talkGroups(log.entries,how)};
  return log.talk.groups;
}
// Logs from before lines had the numbers of their requests are known by their times.
function groupHere(request){
  const all=talkNow(),own=all.find(g=>g.request===request&&(g.answer||g.first));if(own)return own;
  const r=repliesHere().find(r=>r.id===request),seq=r?answerLine(log.entries,r):null;
  return seq!==null&&all.find(g=>g.request===null&&g.answer&&g.answer.seq===seq)||null;
}
// The line of the log that the answer of a request is; `null`: it isn't here.
function answerAt(request){
  const g=groupHere(request);return g&&g.answer?g.answer.seq:null;
}
// What all of an answer came of; `null`: there is no such screen.
function flowTo(request){
  const r=parseRoute(`#/g/${encodeURIComponent(S.route.graph)}/r/${request}`);
  return r.screen==="home"?null:()=>go(r);
}

// ── the pieces ──
// Changes what is folded: what is read stays where it is, also at the end.
function unfoldTalk(change){noteScroll();log.follow=false;change();renderLog();if($("log").offsetWidth){log.top=$("log").scrollTop;log.follow=atBottom();syncSend();}}
function flip(set,keys,open){unfoldTalk(()=>{for(const k of keys)if(open)set.delete(k);else set.add(k);});}
function foldButton(text,open,press,cls="p-fold"){
  const b=button(cls+" p-press",null,press);
  b.append(el("span",null,text),icon(open?"less":"down",15,2.2));b.setAttribute("aria-expanded",String(open));return b;
}
// What the user said: its photos over it, and when under it, or `note`.
function mineElement(p,note,photos){
  const e=p.entry,d=el("div","p-mine"),skip=photos?photos.names:new Set();
  if(p.asked)d.append(el("div","p-by p-asked p-one",`“${firstLine(mdBare(p.asked))}”`));
  if(photos)d.append(photos);
  if(attachmentParts(p.text,e.cut).some(x=>typeof x==="string"?x.trim():!skip.has(x.file))){
    const bubble=el("div","p-me");bubble.append(foldable(e,"txt",p.text,12,null,skip));d.append(bubble);
  }
  const when=[note||e.ms&&clockWords(e.ms),p.joined&&"작업 중에 덧붙임"].filter(Boolean).join(" · ");
  if(when)d.append(el("div","p-stamp",when));
  return d;
}
// What another agent gave it.
function givenElement(p,day){
  const e=p.entry,d=el("section","p-card p-gave"),open=log.open.has(e.seq),to=peerAgent(e.peer),job=jobOf(e.req_id??null);
  const by=e.peer||"다른 에이전트",line=to!==null?button("p-peer p-by p-press",null,()=>goToPeer(to)):el("div","p-by");
  line.append(el("b",null,by),`${subject(by).slice(by.length)} 맡긴 일${e.ms?` · ${day?day+" ":""}${clockWords(e.ms)}`:""}`);
  const title=job&&job.title||shortTitle(mdBare(p.text));
  d.append(line,el("p","p-t",title));
  if(open)d.append(marked(e,p.text,"given"));
  if(open||e.cut||p.text.trim()!==title){const b=foldButton(open?"맡긴 글 접기":"맡긴 글 모두 보기",open,()=>open?unfoldTalk(()=>log.open.delete(e.seq)):openLine(e));if(!open&&e.cut)needs(b);d.append(b);}
  return d;
}
function betweenOpen(p){return p.lines.some(e=>log.groups.has(e.seq));}
function betweenElement(p){
  const open=betweenOpen(p),d=el("div","p-between");
  d.append(foldButton(betweenWords(p),open,()=>flip(log.groups,p.lines.map(e=>e.seq),open)));
  if(!open)return d;
  const box=el("div","p-steps");
  for(const e of p.lines){
    const end=turnEnd(e);
    if(e.kind==="Assistant"){const said=el("div","p-saidthen");said.append(marked(e,e.text));box.append(said);}
    else if(PEER[e.kind])box.append(blockElement({type:"peer",entry:e,head:`${e.kind==="ReplyOut"||PEER[e.kind]==="→"?"→":"←"} ${e.peer||"?"}`,text:messageBody(e)}));
    else if(e.kind==="ReplyOut")box.append(blockElement({type:"peer",entry:e,head:`→ ${e.peer||"?"}`,text:messageBody(e)}));
    else if(end!==null)box.append(el("div","p-by",end));
    else box.append(stepRow(e,12));
  }
  d.append(box);return d;
}
function errorElement(p){const d=el("div","p-error");d.append(el("div","p-by",`오류${p.entry.ms?` · ${clockWords(p.entry.ms)}`:""}`),foldable(p.entry,"txt",p.text,12));return d;}
// The last it said while others work: six lines of it.
function wordsElement(p){
  const e=p.entry,d=el("div","p-words"),open=log.open.has(e.seq),box=el("div",open?"":"p-clip"),b=foldButton(open?"접기":"더 보기",open,()=>flip(log.open,[e.seq],open));
  box.append(marked(e,p.text));d.append(box,b);
  if(!open)d.fits=()=>{if(box.scrollHeight<=box.clientHeight+2){box.className="";b.remove();}};
  return d;
}
// The first sentence of an answer, if it is one that says it all.
function leadOut(body){
  const [first,second]=body.childNodes;
  if(first&&second&&first.className==="txt"&&oneSentence(first.textContent))first.className="txt p-lead";
}
function saidElement(p,fresh){
  const e=p.entry,d=el("div","p-answer"+(fresh?" p-came":"")),body=marked(e,p.text),tail=el("div","p-tail"),open=log.ends.has(e.seq),closing=p.folds.length>0,more=log.ends.has("c"+e.seq);
  d.dataset.seq=e.seq;leadOut(body);
  const copy=copyButton(p.text,"답 복사");copy.className="copy p-again p-press";tail.append(copy);
  if(p.ended||p.notes.length)tail.append(foldButton("실행 정보",open,()=>flip(log.ends,[e.seq],open)));
  d.append(body,tail);
  if(open)for(const text of [p.ended,...p.notes.map(n=>n.text)])if(text)d.append(el("div","p-by p-run",text));
  if(closing){
    d.append(foldButton("마무리 글 보기",more,()=>flip(log.ends,["c"+e.seq],more)));
    if(more)for(const f of p.folds)d.append(marked(f,f.text,"closing"));
  }
  return d;
}
// Whose answer it is: of many, with the way to what each did.
function answerHead(request,ms){
  const id=S.route.agent,r=repliesHere().find(r=>r.id===request&&r.node===id),took=r&&tookWords(r.finished_ms-r.created_ms);
  if(!r||!r.agents)return h("div",{class:"p-head",key:"one"},face(id,28),h("span",{class:"p-by"},[ms&&clockWords(ms),r&&`${took} 만에`].filter(Boolean).join(" · ")));
  const to=flowTo(request),who=(r.who&&r.who.length?r.who:[id]).slice(0,3);
  return h(to?"button":"div",{class:"p-head"+(to?" p-press":""),key:"many",on:to},h("span",{class:"p-stack"},who.map(x=>face(x,28))),h("span",{class:"p-by p-grow"},`${withWords(nameOf(id))} ${r.agents}명이 ${took} 동안 했어요`),to&&icon("next",17,2.2));
}
// What is being written, as it will look: a table or a drawing only once it is whole.
const DRAWN={table:"표를 그리는 중…",chart:"그림을 그리는 중…"};
// `was`: the one of the words so far, of which every block that is still the same stays.
function draftElement(text,was){
  const d=was||el("div","p-answer p-draft"),body=was?d.firstChild:el("div","md"),blocks=mdBlocks(text),looks=blocks.map(b=>JSON.stringify(b)),had=d.looks||[];
  let same=0;while(same<had.length&&had[same]===looks[same])same++;
  while(body.childNodes.length>same)body.lastChild.remove();
  d.looks=looks;
  blocks.forEach((b,i)=>{
    if(i<same)return;
    const drawn=DRAWN[b.type==="code"?b.lang.toLowerCase():b.type];
    body.append(drawn?el("div","p-by",drawn):mdBlock(b,{open:log.parts,key:"draft/"+i,around,writing:true}));
  });
  leadOut(body);if(!was)d.append(body);return d;
}

// ── what goes on now ──
function nowCard(key,given,job){
  const n=agentShown(),done=job?job.done||(S.brief.jobs||[]).filter(j=>j.up===job.id&&j.end!=null).length:0,to=job&&flowTo(job.id);
  const runs=n.status==="running"&&job&&workedOn()===job.id;
  return h("section",{class:"p-card p-work p-nowcard",key},
    h("p",{class:"p-t",key:"what",swap:true},runs?n.does||"일하는 중":heldWords(n,pcNow())||`${new Set(given.map(r=>r.to)).size}명의 답을 기다려요`),
    job&&h("p",{class:"p-by p-num",key:"since",live:()=>`시작한 지 ${tookWords(pcNow()-job.ms)}`}),
    workRows(given,2),
    done>0&&(to?h("button",{class:"p-rest p-press",key:"done",on:to},h("span",{class:"p-grow"},`끝난 일 ${done}개`),icon("next",16,2.2)):h("p",{class:"p-rest",key:"done"},`끝난 일 ${done}개`)));
}
function aloneRow(request){
  const n=agentShown(),job=jobOf(request),from=log.foldFrom,steps=from===null?0:log.entries.filter(e=>e.seq>=from&&e.kind==="Tool").length,more=steps>0&&log.entries[0].seq>from?" 넘게":"";
  return h("div",{class:"p-alone",key:"alone"},face(n.id,36,{state:"run"}),
    h("div",{class:"p-grow"},h("p",{class:"p-two",key:"says",swap:true},n.says??"메시지를 읽고 있어요"),
      h("p",{class:"p-by p-num",key:"does",live:()=>[job&&tookWords(pcNow()-job.ms),steps&&`${steps}단계${more}`,n.does].filter(Boolean).join(" · ")})),
    h("button",{class:"p-again p-press",key:"stop",needs:true,"aria-label":`${n.name} 중지`,on:()=>stopAgent(n)},"중지"));
}

// ── all of it ──
function renderTalk(){
  const box=$("log"),agent=agentShown(),node=nodeShown();
  if(S.route.agent===null){box.replaceChildren();return;}
  if(!log.loaded){if(!box.childNodes.length)box.append(el("div","empty","불러오는 중…"));return;}
  beads.room=8;
  const last=log.entries.findLast(e=>turnEnd(e)===null),end=last?last.seq:-1,came=end>log.end;log.end=end;
  noteScroll();
  // Something new to follow, also where the next request came together with the answer.
  if(came||node&&node.draft)log.landed=false;
  const follow=log.follow&&!log.landed,held=follow?null:heldPlace(box),shown=new Map(),made=[],row=[];
  const piece=(key,look,make)=>{
    const was=log.shown.get(key),e=was&&was.look===look?was.e:make();
    if(!was||was.e!==e)made.push(e);
    shown.set(key,{look,e});row.push(e);return e;
  };
  // Made in place, as what it tells changes all the time.
  const alive=(key,...kids)=>show(piece(key,"live",()=>el("div","p-piece")),...kids);
  const at=log.single?null:workedOn(),draft=wholeDraft(at!==null||agent&&agent.status==="running"?node&&node.draft:null);
  let drawn=!draft,day=null,until=0;
  const write=()=>{if(drawn)return;drawn=true;alive("h draft",h("div",{class:"p-head",key:"one"},face(S.route.agent,28,{state:"run"}),h("span",{class:"p-by"},"쓰는 중…")));piece("written",draft,()=>draftElement(draft,(log.shown.get("written")||{}).e));};
  const line=e=>[e.seq,e.cut?1:0,e.text.length,log.open.has(e.seq)?1:0];
  // What began on an earlier day than what stands over it says so itself: the days don't go back.
  const dated=(key,ms)=>{
    if(!ms)return null;
    const text=daySaid(ms,pcNow());
    if(text===day)return null;
    if(ms<until)return text;
    piece("day "+key,text,()=>el("div","p-day",text));day=text;until=ms;return null;
  };
  const tell=(g,fresh)=>{
    const before=dated(g.key,g.ms),wait=g.open&&queuedHere(g.request)?"앞의 일이 끝나면 시작해요":null;
    for(const p of g.parts){
      const e=p.entry;
      if(p.type==="user"){const photos=photosOf(S.route.graph,S.route.agent,e),note=e!==g.first?null:wait||before&&`${before} ${clockWords(e.ms)}`;piece("e"+e.seq,JSON.stringify([line(e),note,photos&&photos.look,p.asked]),()=>mineElement(p,note,photos));}
      else if(p.type==="given")piece("e"+e.seq,JSON.stringify([line(e),peerAgent(e.peer),(jobOf(e.req_id??null)||{}).title,before]),()=>givenElement(p,before));
      else if(p.type==="between")piece(p.key,JSON.stringify([betweenWords(p),betweenOpen(p)?p.lines.map(x=>[line(x),peerAgent(x.peer)]):0]),()=>betweenElement(p));
      else if(p.type==="error")piece("e"+e.seq,JSON.stringify(line(e)),()=>errorElement(p));
      else if(p.type==="stop")piece("e"+e.seq,"",()=>el("div","p-stopped",p.text));
      else if(p.type==="words")piece("w"+e.seq,JSON.stringify(line(e)),()=>wordsElement(p));
      else{
        alive("h"+e.seq,answerHead(g.request,e.ms));
        piece("e"+e.seq,JSON.stringify([line(e),p.ended,p.notes.length,p.folds.map(f=>f.seq),log.ends.has(e.seq),log.ends.has("c"+e.seq)]),()=>saidElement(p,fresh));
      }
    }
    if(!g.open||g.request===null)return;
    const given=givenHere(g.request),job=jobOf(g.request);
    if(at===g.request&&draft)write();
    if(given.length)alive("now "+g.request,nowCard("card",given,job));
    else if(at===g.request){if(!draft)alive("now "+g.request,aloneRow(g.request));}
    else if(job&&!wait&&agent&&!agent.waiting_for_user&&!heldWords(agent,pcNow())&&!S.brief.paused&&agent.status!=="running")alive("now "+g.request,h("p",{class:"p-by p-soon"},waitsFor(job,S.brief.jobs,new Map(S.brief.nodes.map(n=>[n.id,n])),pcNow())));
  };
  const one=log.single&&singleTalk(),groups=log.single?(one?[one]:[]):talkNow();
  if(!log.single&&log.older)piece("older page",String(log.loadingOlder),()=>needs(button("older p-press",log.loadingOlder?"받는 중…":"이전 내용 보기",loadOlder)));
  else if(!log.single&&log.dropped)piece("lost page","",()=>el("div","p-lost","더 오래된 내용은 PC에서 볼 수 있어요"));
  // An answer that came while its request was looked at.
  const arrived=groups.filter(g=>g.answer&&log.wasOpen.has(g.key));
  for(const g of groups)tell(g,arrived.includes(g));
  if(log.single)alive("single",!one&&h("p",{class:"p-lost p-empty",key:"gone"},"정리된 답이라 볼 수 없어요"),h("button",{class:"p-again p-press p-back",key:"now",on:()=>{log.single=null;toBottom();renderLog();}},"지금 대화 보기"));
  else{
    write();
    const under=new Set(groups.filter(g=>g.open&&g.request!==null).flatMap(g=>givenHere(g.request).map(r=>r.id))),loose=givenHere().filter(r=>!under.has(r.id));
    if(loose.length)alive("now",nowCard("card",loose,null));
    for(const q of holding().filter(q=>q.graph===S.route.graph&&q.node===S.route.agent))alive("ask "+q.id,askCard(q));
    const going=goingOut();
    if(going){dated("going",going.ms);piece("going",going.note||"",()=>{const e=mineElement({entry:{seq:"going",kind:"UserIn",text:going.text,ms:going.ms},text:going.text},going.note,null);e.classList.add(going.rises?"p-rise":"p-still");return e;});}
    if(!groups.length&&!going&&row.length<1)piece("empty page","",()=>el("div","p-lost p-empty","아직 나눈 말이 없어요. 아래에 할 일을 적어 보세요"));
  }
  // Whoever read on in what was being written is at its end now, and stays there.
  // The answer may come a look later than the end of the writing.
  if(draft)log.readOn=false;else if(log.free&&log.shown.has("written"))log.readOn=true;
  const readOn=log.readOn;if(arrived.length)log.readOn=false;
  placeRows(box,row);
  log.shown=shown;log.wasOpen=new Set(groups.filter(g=>g.request!==null&&!g.answer).map(g=>g.key));
  if(!draft)log.free=false;
  for(const e of made){fitFolds(e);if(e.fits)e.fits();}
  if(came&&!follow)log.came=true;
  if(!box.offsetWidth)return;
  const goal=log.single?!log.single.placed&&one:log.jump!==null&&groupHere(log.jump);
  if(log.single)log.single.placed=true;
  if(goal){log.jump=null;goToGroup(goal);}
  else if(follow&&arrived.length&&!readOn)goToGroup(arrived[arrived.length-1]);
  else if(follow)settle();
  else if(held){
    const now=key=>shown.get(key)||key==="written"&&arrived.length&&shown.get("e"+arrived[arrived.length-1].answer.seq),was=held.find(p=>now(p.key));
    if(was){const by=now(was.key).e.getBoundingClientRect().top-box.getBoundingClientRect().top-was.top;if(Math.abs(by)>=1)box.scrollTop+=by;}
    log.top=box.scrollTop;
  }
  if(!log.follow)noteReading();
  renderAbove();syncSend();
}
// What is being written, from its beginning: the backend tells the last 2000 letters of it.
function wholeDraft(text){
  const was=log.written;
  if(text&&text.length>=1900&&was&&!text.startsWith(was.slice(0,200))){const at=was.indexOf(text.slice(0,200));if(at>0)text=was.slice(0,at)+text;}
  return log.written=text||null;
}
// What is in sight and below, from the top: [{key, top}]. More than one, as older lines may join the
// first and make another of it.
function heldPlace(box){
  if(!box.offsetWidth)return null;
  const edge=box.getBoundingClientRect().top,held=[];
  for(const [key,{e}] of log.shown){
    if(/^(older|lost|day)/.test(key))continue;
    const r=e.getBoundingClientRect();
    if(r.bottom>edge+1)held.push({key,top:r.top-edge});
  }
  return held;
}
// The end; of an answer that is being written its beginning, until somebody scrolls on.
function settle(){
  const b=$("log"),d=!log.free&&log.shown.get("h draft");
  if(!b.offsetWidth)return;
  b.scrollTop=b.scrollHeight;
  if(d){const by=d.e.getBoundingClientRect().top-b.getBoundingClientRect().top-12;if(by<0)b.scrollTop+=by;}
  log.top=b.scrollTop;
}
// An answer from its first line (9.3): with what it answers, if all of it is in sight then.
function goToGroup(g){
  const box=$("log"),of=key=>{const p=log.shown.get(key);return p?p.e.getBoundingClientRect():null;},edge=box.getBoundingClientRect().top;
  const mine=g.first&&of("e"+g.first.seq),head=g.answer&&of("h"+g.answer.seq),body=g.answer&&of("e"+g.answer.seq);
  const to=mine&&(!body||body.bottom-mine.top<=box.clientHeight-24)?mine:head||mine;
  if(!to)return;
  box.scrollTop+=to.top-edge-12;
  log.top=box.scrollTop;log.follow=atBottom();log.came=false;log.landed=true;
}

// ── one that is too far back (9.3) ──
async function showSingle(request){
  const mine=log,graph=S.route.graph,r=repliesHere().find(r=>r.id===request);let data=null;
  try{data=await api("GET",graphPath(graph,`request/${request}`));}
  catch(e){if(mine!==log)return;if(e.status!==404){if(e.kind!=="auth")toast("그 답을 받지 못했어요. 다시 눌러 주세요");return;}}
  if(mine!==log)return;
  if(r)wasRead(r);
  log.single={request,data,placed:false};
}
function singleTalk(){
  const {request,data}=log.single;if(!data)return null;
  const r=repliesHere().find(r=>r.id===request),first={seq:"q"+request,kind:"UserIn",req_id:request,text:String(data.content||""),ms:r&&r.created_ms},answer=data.reply!=null?{seq:"a"+request,kind:"ReplyOut",text:String(data.reply),ms:r&&r.finished_ms}:null;
  return {key:"single",request,first,open:false,ms:first.ms,answer,parts:[{type:"user",entry:first,text:first.text},...(answer?[{type:"answer",entry:answer,text:answer.text,ended:null,folds:[],notes:[]}]:[])]};
}

// ── coming in ──
// Once, when the log is first there: at an answer nobody has read, if nothing goes on.
function whereToOpen(){
  if(!log.fresh||!log.loaded)return;
  log.fresh=false;
  if(log.jump!==null||log.say||openHere().size)return;
  const r=repliesHere().find(r=>r.node===S.route.agent&&r.kind!=="default"&&isNews(r));
  if(r)log.jump=r.id;
}
// The answer looked for may be further back.
async function reachAnswer(){
  const mine=log,at=log.jump;if(at===null)return;
  for(let i=0;i<5&&!groupHere(at)&&log.older;i++){const from=log.entries[0].seq;await loadOlder();if(mine!==log)return;if(log.entries[0].seq===from)break;}
  if(!groupHere(at)){log.jump=null;await showSingle(at);}
}
async function seekAnswer(request){log.single=null;log.jump=request;await reachAnswer();render();}
// An answer not read yet that is above what is looked at: told in a line of its own, over nothing.
function renderAbove(){
  const row=$("above");let up=null;
  if(S.phone&&chatShown()&&log.loaded&&!log.single&&log.jump===null){
    const edge=$("log").getBoundingClientRect().top;
    up=repliesHere().find(r=>{
      if(r.node!==S.route.agent||r.kind==="default"||!isNews(r))return false;
      const seq=answerAt(r.id),p=seq!==null&&log.shown.get("e"+seq);
      return p?p.e.getBoundingClientRect().top<edge-2:log.older;
    })||null;
  }
  if(!up&&row.hidden)return;
  row.hidden=!up;
  show(row,up&&h("button",{class:"p-above p-press",key:"r"+up.id,on:()=>seekAnswer(up.id)},h("i",{class:"p-news","aria-hidden":"true"}),h("span",{class:"p-one p-grow"},up.first||"답했어요"),h("span",{class:"p-none"},"새 답"),icon("less",16,2.4)));
}

// ── on its way ──
// What was just sent, until the log has it: {text, ms, note, rises}.
function goingOut(){
  const key=S.route.agent!==null?draftKey():null;
  if(leavesBox())return {text:sending.shown,ms:null,note:"보내는 중…",rises:true};
  const w=log.went;
  if(!w||w.key!==key)return null;
  if(log.entries.some(e=>e.seq>=w.from&&(e.kind==="UserIn"||e.kind==="ReplyIn"&&e.peer===USER_NAME))){log.went=null;return null;}
  return {text:w.text,ms:w.ms,note:null,rises:false};
}
// The box is empty to look at while what was in it goes: it may have to come back.
function leavesBox(){return S.phone&&!!sending&&sending.shown!=null&&S.route.agent!==null&&sending.key===draftKey()&&$("msg").value===sending.text;}
function shownText(text,files){return [...files.map(f=>`${f.image?"▣":"▤"} ${f.name}`),...(text.trim()?[text]:[])].join("\n");}
function farFromEnd(){const b=$("log");return b.scrollHeight-b.scrollTop-b.clientHeight>120;}
// One round button: to the end while there is nothing to send and the end is far.
function leadsDown(){return S.phone&&!waiting&&!sending&&!hasWords()&&log.loaded&&farFromEnd();}
function dressSend(b,says){
  const down=leadsDown(),part=waiting?`${uploadPercent(filesOf(draft))}%`:null,look=part||(down?"down"+(log.came?" new":""):sending?"going":"up");
  if(down)b.disabled=false;
  b.setAttribute("aria-label",down?"맨 아래로":says);
  if(b.dataset.look===look)return;
  b.dataset.look=look;b.classList.toggle("p-down",down);
  b.replaceChildren(part?el("span","p-num",part):icon(down?"down":"up",23,2.6),...(down&&log.came?[el("i","p-news")]:[]));
}
