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
