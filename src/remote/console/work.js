// What the user asked for, and who is at it now (phone screens spec 3.3, 3.6, 4). Like `lib.js`:
// without the page, so that `node` tests it. The words that tell of other people's work are made
// here, once, for every screen.

// ── faces (3.3) ──
const HUES=[14,205,95,330,48,262,170,300,75,225,28,350];
function faceHue(unit){return HUES[unit%HUES.length];}
// The letters of `text` as they are seen, not as they are kept.
const seenLetters=(()=>{
  const by=typeof Intl==="object"&&Intl.Segmenter?new Intl.Segmenter("ko",{granularity:"grapheme"}):null;
  return text=>by?[...by.segment(text)].map(x=>x.segment):Array.from(text);
})();
// One or two letters for each of `agents` ({id, name}, the archived ones too), no two alike:
// Map(id → letters). The smaller number is first to choose, so that a new agent changes nobody's.
function faceLetters(agents){
  const taken=new Map(),out=new Map(),up=s=>s.toUpperCase();
  for(const n of [...agents].sort((a,b)=>a.id-b.id)){
    const name=String(n.name||"").normalize("NFC"),words=name.split(/[^\p{L}\p{N}\p{M}]+/u).filter(Boolean);
    const own=seenLetters(words.join("")),first=own[0]||seenLetters(name.trim())[0]||"?";
    const tries=[];
    if(words.length){
      const last=words[words.length-1],number=/^\d+$/.test(words.join(""))?null:/(?:^|\D)(\d{1,2})$/.exec(last);
      if(number)tries.push(first+number[1]);
      else if(words.length>1)tries.push(first+seenLetters(last)[0]);
      else tries.push(first);
      // Where it first differs from the one that has these letters.
      const other=taken.get(up(tries[0]));
      if(other){let i=0;while(i<own.length&&i<other.length&&up(own[i])===up(other[i]))i++;if(i&&own[i])tries.push(first+own[i]);}
      for(const c of own.slice(1))tries.push(first+c);
    }else tries.push(first);
    for(let k=2;k<100;k++)tries.push(first+k);
    tries.push(String(n.id));
    let mine=tries.map(up).find(s=>!taken.has(s));
    while(mine===undefined||taken.has(mine))mine=(mine||String(n.id))+"'";
    taken.set(mine,own);out.set(n.id,mine);
  }
  return out;
}
// Of an agent: its group's number, or its own (`groups`: those of `GET …/map`).
function unitOf(id,groups){const g=(groups||[]).find(g=>g.members.includes(id));return g?g.id:id;}

// ── times (3.6) ──
function pastWords(ms,now){
  const m=Math.floor((now-ms)/60000);
  return m<1?"방금":m<60?`${m}분 전`:m<1440?`${Math.floor(m/60)}시간 전`:`${Math.floor(m/1440)}일 전`;
}
function dayWords(ms){const d=new Date(ms);return `${d.getMonth()+1}월 ${d.getDate()}일`;}
// When an answer came: older than a day, its date.
function answeredWords(ms,now){return now-ms<864e5?pastWords(ms,now):dayWords(ms);}
function tookWords(ms){
  const s=Math.max(1,Math.floor(ms/1000)),m=Math.floor(s/60),h=Math.floor(m/60);
  return m<1?`${s}초`:h<1?`${m}분`:h<24?`${h}시간${m%60?` ${m%60}분`:""}`:`${Math.floor(h/24)}일`;
}
function timeWords(ms,now){
  const d=new Date(ms),h=d.getHours(),time=`${h<12?"오전":"오후"} ${h%12||12}:${String(d.getMinutes()).padStart(2,"0")}`;
  return d.toDateString()===new Date(now).toDateString()?time:`${dayWords(ms)} ${time}`;
}

// ── words ──
const COUNTS=["","하나","둘","셋","넷"],HEADS=["","한","두","세","네"];
function countWords(n){return COUNTS[n]||`${n}개`;}
function peopleWords(n){return HEADS[n]?`${HEADS[n]} 명`:`${n}명`;}
// A name with what follows it by its last sound; of a name in other letters as it is usually read.
function closedSound(name){
  const c=name.trim().slice(-1),code=c.charCodeAt(0);
  return code>=0xAC00&&code<=0xD7A3?(code-0xAC00)%28>0:/[013678lmn]/i.test(c);
}
function subject(name){return name+(closedSound(name)?"이":"가");}
function topic(name){return name+(closedSound(name)?"은":"는");}

// ── an agent now ──
// `run`, `held` (a limit, or it tries again soon), `error`; `null`: nothing its face tells.
function faceState(n){
  if(!n)return null;
  if(n.status==="running")return "run";
  if(n.limited||retrying(n))return "held";
  return failed(n)?"error":null;
}
// Why it stands still; `null`: it doesn't.
function heldWords(n,now){
  const state=faceState(n);
  if(state==="error")return "오류로 멈췄어요";
  if(state!=="held")return null;
  if(!n.limited)return "곧 다시 시도해요";
  return n.retry_at_ms!=null&&n.retry_at_ms>now?`한도를 다 썼어요. ${timeWords(n.retry_at_ms,now)}에 이어서 해요`:"한도를 다 썼어요. 풀리면 이어서 해요";
}
// What it is at, in the line under its name.
function stateLine(n,jobs,now){
  const held=heldWords(n,now);if(held)return held;
  if(n.waiting_for_user)return "정해 주실 것이 있어요";
  if(n.status==="running")return "일하는 중";
  if((jobs||[]).some(j=>j.to===n.id&&j.end==null&&j.state==="waiting"))return "다른 에이전트의 답을 기다려요";
  return n.line_ms!=null?`${answeredWords(n.line_ms,now)}에 일했어요`:"아직 한 일이 없어요";
}

// ── the home's one sentence ──
// [what matters most, the rest in short] (8.2). `news`: answers not read yet; `asks`: questions
// that hold somebody up; `last`: when the last answer came; `links`: agents are joined.
function headline(brief,{news,asks,last,now,links}){
  const here=brief.nodes.filter(n=>!n.archived),busy=here.filter(n=>n.status==="running"),bad=here.filter(n=>faceState(n)==="error"),held=here.filter(n=>n.limited);
  const open=(brief.jobs||[]).some(j=>j.end==null),people=n=>peopleWords(n)+"이",also=(...said)=>said.filter(Boolean).join(" · ");
  const work=busy.length?`${busy.length===1?subject(busy[0].name):people(busy.length)} 일하고 있어요`:"";
  const answers=news===1?"새 답이 하나 있어요":news?`새 답이 ${news}개 있어요`:"";
  if(asks)return [asks===1?"정해 주실 것이 하나 있어요":`정해 주실 것이 ${asks}개 있어요`,also(work,answers)];
  if(brief.paused)return ["그래프가 멈춰 있어요",answers];
  if(bad.length)return [`${bad.length===1?subject(bad[0].name):`${bad.length}명이`} 오류로 멈췄어요`,also(work,answers)];
  if(news)return busy.length||held.length||open?[news===1?"새 답이 왔어요":`새 답이 ${news}개 왔어요`,work]:["다 됐어요",answers];
  if(busy.length)return [work,held.length?`${held.length===1?topic(held[0].name):`${held.length}명은`} 한도가 풀리면 이어서 해요`:""];
  if(held.length){const at=Math.min(...held.map(n=>n.retry_at_ms??Infinity));return ["한도가 풀리면 이어서 해요",at<Infinity&&at>now?`${timeWords(at,now)}쯤`:""];}
  if(open)return ["곧 이어서 해요",""];
  return last!=null?["지금은 모두 쉬고 있어요",`마지막 일은 ${answeredWords(last,now)}에 끝났어요`]:["무엇을 맡겨 볼까요?",links?"할 일을 적으면 이어진 에이전트와 나눠서 해요":"할 일을 적으면 바로 시작해요"];
}

// ── whom to speak to ──
// Of a graph's boxes (a group, or an agent in none) those joined to each: Map(id → Set).
function boxLinks(map,here){
  const near=new Map(),boxOf=new Map();
  for(const g of map.groups)for(const m of g.members)boxOf.set(m,g.id);
  for(const id of here){const box=boxOf.get(id)??id;if(!near.has(box))near.set(box,new Set());}
  for(const [a,b] of map.edges)if(a!==b&&near.has(a)&&near.has(b)){near.get(a).add(b);near.get(b).add(a);}
  return near;
}
// The one in the middle of `ids` (10.2): joined to most of those that are joined to others
// themselves, and never an end while there is another.
function middleOf(near,into,ids){
  const rank=id=>{const n=[...near.get(id)];return [n.length<2?-1:n.filter(x=>near.get(x).size>1).length,n.length,into.has(id)?0:1,-id];};
  return ids.map(id=>({id,rank:rank(id)})).sort((a,b)=>{const i=a.rank.findIndex((v,k)=>v!==b.rank[k]);return i<0?0:b.rank[i]-a.rank[i];}).map(x=>x.id)[0]??null;
}
// The agent the middle of the floor leads to: whom the user spoke to last, else the one in the
// middle of the graph; of a graph in one line, the one it begins with.
function talkTo(brief,map){
  const here=brief.nodes.filter(n=>!n.archived).map(n=>n.id);
  if(brief.talk!=null&&here.includes(brief.talk))return brief.talk;
  if(!map||!here.length)return here.length?Math.min(...here):null;
  const near=boxLinks(map,here),into=new Set(map.edges.filter(([a,b])=>a!==b).map(e=>e[1]));
  let best=middleOf(near,into,[...near.keys()]);
  const ends=[...near.keys()].filter(id=>near.get(id).size===1),joints=[...near.values()].reduce((n,x)=>n+x.size,0)/2;
  if(near.size>2&&ends.length===2&&joints===near.size-1&&[...near.values()].every(n=>n.size===1||n.size===2))best=ends.find(id=>!into.has(id))??best;
  const g=map.groups.find(g=>g.id===best);
  return g?g.members.find(m=>here.includes(m)):best;
}

// ── what is being done (4) ──
// The cards of `지금 하는 일`. `brief`: with `jobs` (2.3), of which some may be missing (`more_jobs`).
// {cards: [{id, to, title, ms, state, sub, rows, more}], other, rest}: `other`, the same without a
// request of the user's over it; `rest`, how many more requests of the user's are open. A row is
// one at work, or held up at it ({id, to, from, title, ms, doing}), or one just done ({…, end}).
// `all`: every card, and in each every row that is at work (10.4).
const WORK={cards:2,rows:[3,1]};
function workNow(brief,now,all){
  const jobs=brief.jobs||[],by=new Map(brief.nodes.map(n=>[n.id,n]));
  const asked=jobs.filter(j=>j.from==null&&j.end==null).sort((a,b)=>(a.state==="queued")-(b.state==="queued")||b.id-a.id),mine=new Set(asked.map(j=>j.id));
  const works=j=>j.state==="running",stuck=j=>j.state==="waiting"&&j.end==null&&/held|error/.test(faceState(by.get(j.to)));
  const atWork=jobs.filter(j=>(works(j)||stuck(j))&&!mine.has(j.id)).sort((a,b)=>works(b)-works(a)||a.ms-b.ms||a.id-b.id);
  const row=(j,over)=>({id:j.id,to:j.to,from:j.from!=null&&j.from!==over?j.from:null,title:j.title||null,ms:j.ms,...(j.end!=null?{end:j.end}:{doing:doingOf(by.get(j.to))})});
  const shown=all?asked:asked.slice(0,WORK.cards);
  let room=all?Infinity:WORK.rows[0];
  const cards=shown.map(r=>{
    const under=atWork.filter(j=>j.root===r.id);
    const done=jobs.filter(j=>j.root===r.id&&j.end!=null&&j.id!==r.id).sort((a,b)=>b.end-a.end||b.id-a.id);
    const rows=under.slice(0,room);
    const told=rows.concat(under.length>rows.length?[]:done.slice(0,Math.max(0,(all?WORK.rows[0]:room)-rows.length)));
    // Only one card has many.
    if(told.length&&!all)room=WORK.rows[1];
    return {id:r.id,to:r.to,title:r.title||null,ms:r.ms,state:r.state,done:r.done||0,sub:waitsFor(r,jobs,by,now),rows:told.map(j=>row(j,r.to)),more:under.length-rows.length};
  });
  const loose=atWork.filter(j=>!mine.has(j.root)),free=room;
  const other=loose.length?{rows:loose.slice(0,free).map(j=>row(j,null)),more:Math.max(0,loose.length-free)}:null;
  // Not all of them came: those at work are counted by their faces.
  if(brief.more_jobs&&(cards[0]||other)){
    const seen=new Set([...cards,...(other?[other]:[])].flatMap(c=>[c.to,...c.rows.map(r=>r.to)]));
    const missed=brief.nodes.filter(n=>n.status==="running"&&!seen.has(n.id)).length,told=cards.reduce((n,c)=>n+c.more,other?other.more:0);
    (cards[0]||other).more+=Math.max(0,missed-told);
  }
  return {cards,other,rest:asked.length-shown.length};
}
// The line under a request of the user's: what its agent does, or what it waits for.
function waitsFor(r,jobs,by,now){
  const n=by.get(r.to);
  if(r.state==="running")return doingOf(n)||"일하는 중";
  if(r.state==="queued")return "앞의 일이 끝나면 시작해요";
  const held=heldWords(n,now);if(held)return held;
  if(n&&n.waiting_for_user)return "답을 기다리고 있어요";
  const others=new Set(jobs.filter(j=>j.up===r.id&&j.end==null).map(j=>j.to)).size;
  return others?`${others}명의 답을 기다려요`:"곧 이어서 해요";
}
// In a chat: what `agent` gave to others itself and is still open (4, `대화`). A row that waits says
// who is at it further down. `under`: only what belongs to this request.
function givenWork(brief,agent,now,under){
  const jobs=brief.jobs||[],by=new Map(brief.nodes.map(n=>[n.id,n])),kids=new Map();
  for(const j of jobs)if(j.up!=null)kids.set(j.up,(kids.get(j.up)||[]).concat(j));
  return jobs.filter(j=>j.from===agent&&j.end==null&&(under==null||j.up===under)).sort((a,b)=>a.id-b.id).map(j=>{
    const n=by.get(j.to),r={id:j.id,to:j.to,from:null,title:j.title||null,ms:j.ms,state:j.state,doing:j.state==="running"?doingOf(n):null};
    if(j.state==="running")return r;
    if(j.state==="queued")return {...r,doing:"앞의 일이 끝나면 시작해요"};
    // The deepest of those at work below; each is looked at once.
    let deepest=null;const busy=new Set(),seen=new Set([j.id]);
    for(let level=[j];level.length;){
      const next=[];
      for(const up of level)for(const k of kids.get(up.id)||[]){if(seen.has(k.id))continue;seen.add(k.id);next.push(k);}
      const at=next.filter(k=>k.state==="running");
      if(at.length)deepest=at.sort((a,b)=>a.ms-b.ms||a.id-b.id)[0];
      for(const k of at)busy.add(k.to);
      level=next;
    }
    const who=deepest&&by.get(deepest.to);
    if(who)return {...r,doing:busy.size>1?`${who.name} 외 ${busy.size-1}명이 하는 중`:`${subject(who.name)} 하는 중${deepest.title?` · ${deepest.title}`:""}`};
    return {...r,doing:heldWords(n,now)||(n&&n.waiting_for_user?"답을 기다리고 있어요":(kids.get(j.id)||[]).some(k=>k.end==null)?"답을 기다려요":"곧 이어서 해요")};
  });
}

// ── a chat by its requests (9.1) ──
// The user in the log's own words: of an answered question, and of an answer.
const USER_NAME="사용자",ENDS=/^■ */;
// The log as the phone shows it, one group for each request:
// {key, request, first, ms, open, answer, parts}, in the order they were answered, and what isn't done last.
// `open`: the requests that aren't over; `alone`: the one its agent is at by itself, whose last
// words are told elsewhere; `running`: for a log without numbers. `now`: {from, request} of the
// turn that runs, as the line that says whose it is may be further back than the log here.
// `waits`: its agent waits for others, and nobody said for which request: for the last one.
//
// A part is what was said to it (`user`, `given` by an agent), what it did meanwhile (`between`),
// an `error`, how it was stopped (`stop`), the last it said so far (`words`), or its `answer`.
// Whose a line is, the turn says (`turn_req` of the lines that open and close it): in a turn that
// reads another agent's answer `req_id` is the number of what was given to that one.
function talkGroups(entries,{open=new Set(),alone=null,running=false,now:turnNow=null,waits=false}={}){
  const here=new Map(entries.map(e=>[e.seq,e])),asked=new Map(),began=new Map(),edits=new Map(),folds=new Map(),over=new Map(),questions=new Map();
  for(const e of entries){
    if(e.turn_id!=null){
      if(e.turn_req!=null&&!asked.has(e.turn_id))asked.set(e.turn_id,e.turn_req);
      if(!began.has(e.turn_id))began.set(e.turn_id,e.seq);
    }
    // An edited waiting message comes again under its request: the old text was never delivered.
    if(e.kind==="UserIn"&&e.req_id!=null&&!e.joined)edits.set(e.req_id,e.seq);
    if(e.folded_into!=null&&here.has(e.folded_into)&&e.fold_kind!=="same")folds.set(e.folded_into,(folds.get(e.folded_into)||[]).concat(e));
    if((e.kind==="ReplyOut"||e.kind==="Error"&&e.text.startsWith("→ "))&&e.req_id!=null)over.set(e.req_id,e);
    if(e.kind==="SendOut"&&e.peer===USER_NAME&&e.req_id!=null)questions.set(e.req_id,messageBody(e));
  }
  const groups=[],by=new Map();let now=null;
  const group=(id,e,request)=>{let g=by.get(id);if(!g){g={key:request!==null?"q"+request:"r"+e.seq,request,first:null,lines:[]};groups.push(g);by.set(id,g);}return g;};
  for(const e of entries){
    if(e.kind==="ToolResult"&&!e.text)continue;
    if(e.folded_into!=null&&here.has(e.folded_into))continue;
    if(e.kind==="UserIn"&&e.req_id!=null&&!e.joined&&edits.get(e.req_id)!==e.seq)continue;
    const turn=e.turn_id??null,request=(turn!==null?asked.get(turn):undefined)??e.turn_req??(turnNow&&turn!==null&&e.seq>=turnNow.from?turnNow.request:null);
    if(e.kind==="RequestIn"||e.kind==="UserIn"&&!e.joined&&(request===null||request===e.req_id)){
      now=group(e.req_id??"line "+e.seq,e,e.req_id??null);
      if(!now.first)now.first=e;
    }else if(over.get(e.req_id)===e)now=group(e.req_id,e,e.req_id);
    else if(request!==null){
      // Words of others that came after the answer: what is made of them stands by itself.
      const end=over.get(request),late=end&&turn!==null&&began.get(turn)>end.seq;
      now=group(late?"turn "+turn:request,e,late?null:request);
    }else now=turn!==null&&by.get("turn "+turn)||now||group("line "+e.seq,e,null);
    if(turn!==null&&request===null)by.set("turn "+turn,now);
    if(now.first!==e)now.lines.push(e);
  }
  const held=waits&&!open.size?groups.findLast(g=>g.request!==null&&!over.has(g.request)&&!g.lines.some(e=>e.kind==="System"&&ENDS.test(e.text))):null;
  for(const g of groups){
    const end=g.request!==null?over.get(g.request):undefined;
    g.open=!end&&(g.request!==null?open.has(g.request)||g===held:running&&g===groups[groups.length-1]);
    g.answer=null;
    // What was sent as the answer may be the words themselves, with a mark that they were. One that
    // ended otherwise has the words after the last of the work; a failure another agent told of (`← `)
    // is part of the work.
    g.done=!!end&&end.kind==="ReplyOut";
    if(g.done)g.answer=here.get(end.folded_into)||end;
    else if(!g.open)for(let i=g.lines.length-1;i>=0&&!g.answer;i--){
      const e=g.lines[i];
      if(e.kind==="Assistant")g.answer=e;
      else if(!(e.kind==="System"||e.kind==="Thinking"||e.kind==="Error"&&!e.text.startsWith("← ")))break;
    }
    g.ms=(g.first||g.lines[0]||{}).ms;
    g.parts=talkParts(g,folds,questions,g.open&&(g.request===null||g.request!==alone));
    delete g.lines;
  }
  const at=g=>g.open?Infinity:g.answer?g.answer.seq:g.last;
  return groups.map((g,i)=>[at(g),i,g]).sort((a,b)=>a[0]===b[0]?a[1]-b[1]:a[0]-b[0]).map(x=>x[2]);
}
const DOES={Assistant:"said",Tool:"steps",SendOut:"mail",ReplyIn:"mail",ReplyOut:"mail",RequestIn:"mail",Thinking:"thoughts"};
function talkParts(g,folds,questions,tells){
  const parts=[],lines=g.lines,last=tells?lines.findLast(e=>e.kind==="Assistant")||null:null;
  let run=null;
  const put=p=>{run=null;parts.push(p);},step=e=>{if(!run)parts.push(run={type:"between",key:"b"+e.seq,lines:[]});run.lines.push(e);};
  if(g.first)put({type:g.first.kind==="UserIn"?"user":"given",entry:g.first,text:g.first.kind==="UserIn"?g.first.text:messageBody(g.first)});
  let ended=null;
  for(const e of lines){
    if(e===g.answer)put({type:"answer",entry:e,text:e.kind==="ReplyOut"?messageBody(e):e.text,ended:null,folds:(folds.get(e.seq)||[]).filter(f=>f.fold_kind!=="delivered"),notes:[]});
    else if(e===last)continue;
    else if(e.kind==="UserIn")put({type:"user",entry:e,text:e.text,joined:true});
    else if(e.kind==="ReplyIn"&&e.peer===USER_NAME)put({type:"user",entry:e,text:messageBody(e),asked:questions.get(e.req_id)??null});
    else if(e.kind==="Error"){
      const text=(e.text.startsWith("→ ")||e.text.startsWith("← ")?messageBody(e):e.text).replace(/^\[system_error\]\s*/,"");
      // The request's own end says again what stopped the turn.
      if(!parts.some(p=>p.type==="error"&&p.text.includes(text)))put({type:"error",entry:e,text});
    }else if(e.kind==="System"&&ENDS.test(e.text)&&!(g.answer&&g.done&&e.seq>g.answer.seq))put({type:"stop",entry:e,text:e.text.replace(ENDS,"")});
    else step(e);
    if(turnEnd(e)!==null)ended=e;
  }
  if(last)parts.push({type:"words",entry:last,text:last.text});
  g.last=Math.max(g.first?g.first.seq:0,...lines.filter(e=>e.kind!=="System").map(e=>e.seq),...(g.first?[]:lines.slice(0,1).map(e=>e.seq)));
  const answer=parts.find(p=>p.type==="answer");
  const told=p=>p.lines.some(e=>DOES[e.kind]);
  for(const p of parts)if(p.type==="between")countPart(p);
  if(!answer)return parts;
  // How the turn ended, and other notes of the app, go with the answer.
  const own=e=>turnEnd(e)!==null&&(answer.entry.turn_id!=null?e.turn_id===answer.entry.turn_id:e===ended);
  for(const p of parts)if(p.type==="between"){
    const end=p.lines.find(own);if(!end)continue;
    answer.ended=turnEnd(end);p.lines=p.lines.filter(e=>e!==end);
  }
  for(const p of parts)if(p.type==="between"&&!told(p))answer.notes.push(...p.lines);
  return parts.filter(p=>p.type!=="between"||told(p));
}
function countPart(p){
  p.said=0;p.steps=0;p.mail=0;p.thoughts=0;
  for(const e of p.lines)if(DOES[e.kind])p[DOES[e.kind]]++;
}
// `그 사이에 한 말 3개 · 작업 12단계`
function betweenWords(p){
  const some=[p.said&&`그 사이에 한 말 ${p.said}개`,p.steps&&`작업 ${p.steps}단계`].filter(Boolean);
  return some.length?some.join(" · "):p.mail?`주고받은 말 ${p.mail}개`:p.thoughts?`생각 ${p.thoughts}번`:`알림 ${p.lines.length}개`;
}
// Whether these words stand out over what follows: one short sentence.
function oneSentence(text){
  const t=text.trim();
  return t!==""&&!t.includes("\n")&&seenLetters(t).length<=60&&!/[.!?。！？…]["'”’)\]]*\s/.test(t);
}
// What was given, in one line, when nobody gave it a name.
function shortTitle(text){
  const line=text.split("\n").map(l=>l.replace(/^[\s#>*\-+\d.)\]\[]+(?=\S)/,"").trim()).find(Boolean)||"맡긴 일";
  const all=seenLetters(line);return all.length>60?all.slice(0,59).join("")+"…":line;
}
function withWords(name){return name+(closedSound(name)?"과":"와");}
function clockWords(ms){return timeWords(ms,ms);}
// Over the first of a day: `오늘`, `어제`, or its date.
function daySaid(ms,now){
  const day=t=>new Date(t).toDateString(),d=new Date(now);
  if(day(ms)===day(now))return "오늘";
  d.setDate(d.getDate()-1);
  return day(ms)===d.toDateString()?"어제":dayWords(ms);
}
