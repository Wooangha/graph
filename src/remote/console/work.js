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
    const own=seenLetters(words.join("")),first=own[0]||seenLetters(name.trim())[0]||"?",latin=/^\p{Script=Latin}/u.test(first);
    const tries=[];
    if(words.length){
      const last=words[words.length-1],number=/^\d+$/.test(words.join(""))?null:/(?:^|\D)(\d{1,2})$/.exec(last);
      if(number)tries.push(first+number[1]);
      else if(words.length>1)tries.push(first+seenLetters(last)[0]);
      else tries.push(latin?first:own.slice(0,2).join(""));
      // Where it first differs from the one that has these letters.
      const other=taken.get(up(tries[0]));
      if(other){let i=0;while(i<own.length&&i<other.length&&up(own[i])===up(other[i]))i++;if(i&&own[i])tries.push(first+own[i]);}
      for(const c of own.slice(1))tries.push(first+c);
      if(latin||own.length===1)tries.push(first);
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
// `가` or `이` after a name, by its last sound; of a name in other letters as it is usually read.
function subject(name){
  const c=name.slice(-1),code=c.charCodeAt(0);
  const closed=code>=0xAC00&&code<=0xD7A3?(code-0xAC00)%28>0:/[013678lmn]/i.test(c);
  return name+(closed?"이":"가");
}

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
// What it says it does, else what it is seen doing.
function doing(n){return n&&(n.says??n.does??n.now)||null;}

// ── what is being done (4) ──
// The cards of `지금 하는 일`. `brief`: with `jobs` (2.3), of which some may be missing (`more_jobs`).
// {cards: [{id, to, title, ms, state, sub, rows, more}], other, rest}: `other`, the same without a
// request of the user's over it; `rest`, how many more requests of the user's are open. A row is
// one at work ({id, to, from, title, ms, doing}) or one just done ({…, end}).
const WORK={cards:2,rows:[3,1]};
function workNow(brief,now){
  const jobs=brief.jobs||[],by=new Map(brief.nodes.map(n=>[n.id,n]));
  const asked=jobs.filter(j=>j.from==null&&j.end==null).sort((a,b)=>b.id-a.id),mine=new Set(asked.map(j=>j.id));
  const longest=(a,b)=>a.ms-b.ms||a.id-b.id;
  const atWork=jobs.filter(j=>j.state==="running"&&!mine.has(j.id)).sort(longest);
  const row=(j,over)=>({id:j.id,to:j.to,from:j.from!=null&&j.from!==over?j.from:null,title:j.title||null,ms:j.ms,...(j.end!=null?{end:j.end}:{doing:doing(by.get(j.to))})});
  const shown=asked.slice(0,WORK.cards);
  const cards=shown.map((r,i)=>{
    const room=WORK.rows[i],under=atWork.filter(j=>j.root===r.id);
    const done=jobs.filter(j=>j.root===r.id&&j.end!=null&&j.id!==r.id).sort((a,b)=>b.end-a.end||b.id-a.id);
    const rows=under.slice(0,room);
    return {id:r.id,to:r.to,title:r.title||null,ms:r.ms,state:r.state,done:r.done||0,sub:waitsFor(r,jobs,by,now),
      rows:rows.concat(done.slice(0,room-rows.length)).map(j=>row(j,r.to)),more:under.length-rows.length};
  });
  const loose=atWork.filter(j=>!mine.has(j.root)),free=WORK.rows[cards.length?1:0];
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
  if(r.state==="running")return doing(n)||"일하는 중";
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
    const n=by.get(j.to),r={id:j.id,to:j.to,from:null,title:j.title||null,ms:j.ms,state:j.state,doing:j.state==="running"?doing(n):null};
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
// Whom the map names for a group at work (4, `지도`): the first of its members at it.
function busyWords(names){return names.length>1?`${names[0]} 외 ${names.length-1}명`:names[0]||null;}
