"use strict";
// What the screens decide, without the page: `node` tests these (`console/test.mjs`).
// No text goes anywhere as HTML; these only answer data.
const STATUS={idle:"대기",running:"실행 중",waiting:"응답 대기",error:"오류",archived:"보관됨"};
const LOG_LINES=100;
const MAX_TEXT=2000;
const KEEP_LINES=2000;
const RESEND_MS=10*60*1000;
const READ_MS=5000,WRITE_MS=15000;
const PATIENCE_MS=15000;
const TRUST_MS=15000;

// ── routes ──
// `#/`, `#/questions`, `#/g/{graph}`, `#/g/{graph}/a/{agent}`; anything else is the graph list.
function parseRoute(hash){
  const p=String(hash||"").replace(/^#\/?/,"").split("/").filter(Boolean);
  const text=s=>{try{return decodeURIComponent(s);}catch(e){return null;}};
  if(p[0]==="questions"&&p.length===1)return {screen:"questions",graph:null,agent:null};
  if(p[0]==="g"&&p[1]){
    const graph=text(p[1]);
    if(graph===null)return {screen:"graphs",graph:null,agent:null};
    if(p[2]==="a"&&/^\d+$/.test(p[3]||""))return {screen:"chat",graph,agent:Number(p[3])};
    return {screen:"agents",graph,agent:null};
  }
  return {screen:"graphs",graph:null,agent:null};
}
function routeHash(r){
  if(r.screen==="questions")return "#/questions";
  if(r.screen==="chat")return `#/g/${encodeURIComponent(r.graph)}/a/${r.agent}`;
  if(r.screen==="agents")return `#/g/${encodeURIComponent(r.graph)}`;
  return "#/";
}
// One step up from a screen: what `‹` goes to, however the page was entered.
function parentRoute(r){
  if(r.screen==="chat")return {screen:"agents",graph:r.graph,agent:null};
  return {screen:"graphs",graph:null,agent:null};
}

// ── lists ──
// `실행 중 3 · 질문 1 · 오류 1` for a graph's status in `/api/graphs`; none: not opened yet.
function graphLine(s){
  if(!s)return "아직 열지 않음";
  const parts=[];
  if(s.paused)parts.push("멈춤");
  if(s.running)parts.push(`실행 중 ${s.running}`);
  if(s.questions)parts.push(`질문 ${s.questions}`);
  if(s.errors)parts.push(`오류 ${s.errors}`);
  // `retrying` counts those a limit holds too; `limited` here only those held for long.
  const limited=s.limited||0,again=Math.max(0,(s.retrying||0)-limited);
  if(again)parts.push(`재시도 ${again}`);
  if(limited)parts.push(`한도 ${limited}`);
  return parts.length?parts.join(" · "):"쉬는 중";
}
// An agent's badge: its class and its words.
function agentBadge(n){
  if(n.waiting_for_user)return ["interrupted","질문 대기"];
  if(n.limited)return ["interrupted","한도 대기"];
  if(retrying(n))return ["interrupted","재시도 대기"];
  return [n.status,STATUS[n.status]||n.status];
}
// The connection failed and it tries again by itself in a moment.
function retrying(n){return !n.limited&&n.retry_at_ms!=null&&n.status!=="running";}
function failed(n){return n.status==="error"&&!n.limited&&!retrying(n);}
// Questions, then errors, then running, then the rest, each in the graph's order. The list is
// ordered when the screen is entered and keeps that order while it is looked at.
function agentOrder(nodes){
  const rank=n=>n.waiting_for_user?0:failed(n)?1:n.status==="running"?2:3;
  return nodes.map((n,i)=>[rank(n),i,n.id]).sort((a,b)=>a[0]-b[0]||a[1]-b[1]).map(x=>x[2]);
}
// `order` for the agents there are now: gone ones out, new ones at the end.
function keepOrder(order,nodes){
  const ids=nodes.map(n=>n.id),have=new Set(ids);
  const kept=order.filter(id=>have.has(id)),known=new Set(kept);
  return kept.concat(ids.filter(id=>!known.has(id)));
}

// ── the chat's band ──
// `15:40`, with the day when that isn't today: a weekly limit resets days from now.
function clock(ms,now){
  const d=new Date(ms),time=`${String(d.getHours()).padStart(2,"0")}:${String(d.getMinutes()).padStart(2,"0")}`;
  return d.toDateString()===new Date(now).toDateString()?time:`${d.getMonth()+1}월 ${d.getDate()}일 ${time}`;
}
// One band at a time, the first that applies: paused, usage limit, about to try again, error.
function chatBand(paused,n,retryRequest,now){
  if(paused)return {kind:"paused",text:"그래프가 멈춰 있어요",button:"이어서 진행"};
  if(!n)return null;
  if(n.limited)return {kind:"limit",text:n.retry_at_ms!=null&&n.retry_at_ms>now?`사용 한도를 다 썼어요. ${clock(n.retry_at_ms,now)}에 다시 시작해요`:"사용 한도가 풀리면 다시 시작해요"};
  if(retrying(n))return {kind:"retrying",text:"연결 오류가 났어요. 곧 다시 시도해요"};
  if(!failed(n))return null;
  const text={auth:"로그인이 필요해요. PC의 Wovi에서 로그인해 주세요","not-installed":"CLI가 없어요. PC의 Wovi에서 설치해 주세요"}[n.failure_kind]||"오류로 멈췄어요";
  return {kind:"error",text,button:retryRequest!=null?"다시 시도":null,request:retryRequest};
}

// ── the log ──
// What a log answer changes: `entries` (by seq) with the lines of `j`, asked for from `since`.
// `null` for `since`: older lines, or one line in full; they join what is there.
function mergeLog(entries,j,since){
  const by=new Map();
  if(since===null||!j.reset)for(const e of entries)if(since===null||e.seq<since)by.set(e.seq,e);
  for(const e of j.entries)by.set(e.seq,e);
  return [...by.values()].sort((a,b)=>a.seq-b.seq);
}
// Where to ask the log from: the lines of a turn seen running are judged when it is over, so
// they are asked for again from its first line, or from the first one here: what is above that
// comes judged when it is asked for. `null`: nothing new.
function refoldFrom(log){return Math.max(Math.min(log.foldFrom,log.next),log.entries.length?log.entries[0].seq:log.next);}
function logSince(log,node){
  if(!log.loaded)return null;
  const over=log.foldFrom!==null&&node.running_from!==log.foldFrom;
  if(over)return refoldFrom(log);
  return node.log_next_seq!==log.next?log.next:null;
}
const STEP={Thinking:1,Tool:1,ToolResult:1,System:1};
const PEER={SendOut:"→",RequestIn:"←",ReplyIn:"←"};
// A sent or received message without the head its log line carries (`→ qa (req 5): …`).
function messageBody(e){
  const arrow=e.text.startsWith("→ ")||e.text.startsWith("← ");
  if(!arrow)return e.text;
  const rest=e.text.slice(2);
  if(e.peer&&rest.startsWith(e.peer)){const at=rest.indexOf(": ",e.peer.length);if(at>=0)return rest.slice(at+2);}
  const at=rest.indexOf(": ");
  return at>=0?rest.slice(at+2):rest;
}
function firstLine(s){return String(s||"").trim().split("\n")[0];}
// The one line a step is known by.
function stepLine(e){
  if(e.kind==="Thinking")return firstLine(e.text)||"생각 중";
  if(e.kind==="Tool")return firstLine(e.note||e.text)||e.tool_name||"도구";
  return firstLine(e.text);
}
// The log as the chat shows it: messages, and runs of steps as one block each. `folded_into`
// (reply-rules spec 5.2) puts a line under the one it goes with if that one is here; else it
// shows as a line of its own, so nothing goes missing.
function logBlocks(entries,running){
  const here=new Set(entries.map(e=>e.seq));
  const folds=new Map(),lastEdit=new Map();
  for(const e of entries){
    // An edited waiting message comes again under its request: the old text was never delivered.
    if(e.kind==="UserIn"&&e.req_id&&!e.joined)lastEdit.set(e.req_id,e.seq);
  }
  const blocks=[];
  for(const e of entries){
    if(e.kind==="ToolResult"&&!e.text)continue;
    if(e.kind==="UserIn"&&e.req_id&&!e.joined&&lastEdit.get(e.req_id)!==e.seq)continue;
    if(e.folded_into!=null&&here.has(e.folded_into)){
      if(e.fold_kind==="same")continue;
      if(!folds.has(e.folded_into))folds.set(e.folded_into,[]);
      folds.get(e.folded_into).push(e);
      continue;
    }
    if(STEP[e.kind]){
      const last=blocks[blocks.length-1];
      if(last&&last.type==="steps")last.steps.push(e);
      else blocks.push({type:"steps",key:"g"+e.seq,steps:[e]});
      continue;
    }
    if(e.kind==="UserIn")blocks.push({type:"user",key:"e"+e.seq,entry:e,text:e.text});
    else if(PEER[e.kind])blocks.push({type:"peer",key:"e"+e.seq,entry:e,head:`${PEER[e.kind]} ${e.peer||"?"}`,text:messageBody(e)});
    else if(e.kind==="Error")blocks.push({type:"error",key:"e"+e.seq,entry:e,text:e.text});
    else blocks.push({type:"answer",key:"e"+e.seq,entry:e,text:e.kind==="ReplyOut"?messageBody(e):e.text,to:e.kind==="ReplyOut"?e.peer||null:null});
  }
  for(const b of blocks){
    if(b.entry&&folds.has(b.entry.seq))b.folds=folds.get(b.entry.seq);
    if(b.type==="steps"){
      // A tool and its result are one step.
      const own=b.steps.filter(e=>e.kind!=="ToolResult");
      b.count=own.length;
      b.line=own.length?stepLine(own[own.length-1]):"";
    }
  }
  const last=blocks[blocks.length-1];
  if(last&&last.type==="steps"&&running)last.live=true;
  return blocks;
}

// ── sending ──
// What the composer's text goes as: the answer to the questions its band showed, else a new
// request (ask-user spec 4.6). `asNew`: the user chose `새 요청으로 보내기`.
function messageFor(text,questions,asNew){
  const body={content:text};
  if(questions.length&&!asNew)body.answer_to=questions.map(q=>q.id);
  else body.new_request=true;
  return body;
}
// The band over the composer; `null`: none. `closed`: the answer came too late (409).
function questionBand(questions,asNew,closed){
  if(closed)return {text:"질문이 이미 닫혔어요. 새 요청으로 보낼까요?",button:"새 요청으로 보내기",act:"send"};
  if(!questions.length)return null;
  if(asNew)return {text:"새 요청으로 보내요",button:"질문에 답하기",act:"answer"};
  const text=questions.length>1?`질문 ${questions.length}개에 한 번에 답해요`:`질문에 답해요: ${firstLine(questions[0].text)}`;
  return {text,button:"새 요청으로 보내기",act:"new"};
}
// A press of `보내기`. `tried`: this text was sent before and no answer came. The backend knows
// its `client_id` for ten minutes and until it restarts; then only the user can tell whether it
// arrived (mobile spec 2.4, 3.4).
function sendPlan(tried,body,now,startedMs,newId){
  if(!tried)return {tried:{client_id:newId(),body,first_ms:now,started_ms:startedMs}};
  if(tried.started_ms!==startedMs||now-tried.first_ms>=RESEND_MS)return {unsure:true};
  return {tried};
}
// Whether a failed change may have been done all the same: no answer, a gateway's, or the
// backend's own while it stops.
function maybeDone(e){return e.kind==="none"||e.kind==="offline"||e.kind==="gone"||e.kind==="stopping"||e.kind==="other";}

// Whether a failed change is certain not to have been done: it never went out, or the phones'
// port turned it away before it did anything (mobile spec 4.6).
function neverDone(e){return !!e.unsent||e.code==="stopped"||e.code==="preparing"||e.code==="busy";}

// ── the connection ──
// What kind of failure an answer is; `null`: the backend answered. `stopping` and `stopped`
// bring their own words.
function answerFailure(status,isJson,code){
  if(status===502||status===504||(status===503&&!isJson))return "gone";
  if(status===503)return "stopping";
  if(status===403&&code==="stopped")return "stopped";
  return null;
}
const RETRY_S=[1,2,4,8,15];
function retryDelay(failures){return RETRY_S[Math.min(Math.max(failures,1),RETRY_S.length)-1]*1000;}
function agoMin(ms,now){const m=Math.floor((now-ms)/60000);return m<1?null:m<60?`${m}분 전`:m<1440?`${Math.floor(m/60)}시간 전`:`${Math.floor(m/1440)}일 전`;}
// The strip under the header while the backend can't be reached; `null` when it can.
// `c`: {since, kind, message, okAt}, `since` the first failure. `phone`: on the phones' port.
const OTHER_SERVER="이 주소에서 다른 프로그램이 답하고 있어요. PC의 Wovi에서 휴대폰 연결을 확인해 주세요";
function noAnswer(phone){return "PC에 연결할 수 없어요"+(phone?". PC가 켜져 있는지, 휴대폰의 Tailscale이 켜져 있는지 확인해 주세요":"");}
function connText(kind,message,phone){
  return {offline:"휴대폰이 인터넷에 연결되어 있지 않아요",gone:"PC에는 닿았는데 Wovi 백엔드가 꺼져 있어요. PC에서 Wovi를 열어 주세요",stopping:message,stopped:message,other:OTHER_SERVER}[kind]||noAnswer(phone);
}
function connBand(c,now,phone){
  if(c.since===null)return null;
  if(now-c.since<PATIENCE_MS)return {thin:true,text:"다시 연결하는 중…"};
  const text=connText(c.kind,c.message,phone);
  const old=c.okAt!=null?agoMin(c.okAt,now):null;
  return {thin:false,text,old:old?`${old} 내용이에요`:null,button:"다시 시도"};
}

// ── a phone connected by a code (mobile spec 4.3, 4.5) ──
const DISCONNECTED="이 기기의 연결이 끊겼어요. PC의 Wovi에서 새 코드를 만들어 다시 연결해 주세요";
const LEFT_ON_PC="PC의 기기 목록에는 남아 있어요. PC에서도 끊어 주세요";
// A code as the backend reads it: eight letters, however typed; `null`: that is none.
function readCode(text){
  const code=String(text||"").toUpperCase().replace(/[\s\-\u2010-\u2015\u2212]/g,"").replace(/O/g,"0").replace(/[IL]/g,"1");
  return /^[0-9A-HJKMNP-TV-Z]{8}$/.test(code)?code:null;
}
// The code an address brings (`#pair=K7QM3XWD`). `null`: not such an address; `{code:null}`: one
// with no code that can be read.
function pairOf(hash){
  const m=/^#\/?pair=(.*)$/s.exec(String(hash||""));if(!m)return null;
  let text=m[1];try{text=decodeURIComponent(text);}catch(e){}
  return {code:readCode(text)};
}
// `iPhone · Safari`: what the PC lists this browser as unless another name is written.
// `touch`: how many fingers it feels; an iPad says it is a Mac.
function deviceName(agent,touch){
  const ua=String(agent||""),has=r=>r.test(ua);
  const android=/Android[^;)]*;\s*([^;)]+)/.exec(ua);
  const model=android?android[1].replace(/\s+Build\/.*$/,"").trim():"";
  const on=has(/iPhone|iPod/)?"iPhone":has(/iPad/)||has(/Macintosh/)&&touch>1?"iPad":has(/Android/)?(/^(K|Mobile|Tablet|wv|rv:.*)?$/.test(model)?"Android":model):has(/Windows/)?"Windows":has(/Macintosh/)?"Mac":has(/CrOS/)?"Chromebook":has(/Linux/)?"Linux":"";
  const by=has(/SamsungBrowser/)?"삼성 인터넷":has(/Edg(A|iOS)?\//)?"Edge":has(/OPR\/|OPT\//)?"Opera":has(/Firefox\/|FxiOS\//)?"Firefox":has(/Chrome\/|CriOS\//)?"Chrome":has(/Safari\//)?"Safari":"";
  return nameToSend([on,by].filter(Boolean).join(" · "));
}
function nameToSend(text){return [...String(text||"").trim()].slice(0,40).join("")||"휴대폰";}
// Whether the server has to show who it is before it gets the token. `ok`: when the last request
// it answered well went out, by two clocks: a phone asleep may stop the one, a wrong date moves
// the other. `null`: none since the page was opened or shown, or since a failure.
function needsHello(ok,now){
  if(ok===null)return true;
  return [now.wall-ok.wall,now.steady-ok.steady].some(ms=>!(ms>=0&&ms<TRUST_MS));
}
function hex(bytes){return [...new Uint8Array(bytes)].map(b=>b.toString(16).padStart(2,"0")).join("");}
// What the backend that knows `token` answers to `nonce`: HMAC-SHA256 with the SHA-256 of the
// token's letters as its key, as the backend keeps only that.
async function helloProof(subtle,token,nonce){
  const text=s=>new TextEncoder().encode(s),sha={name:"HMAC",hash:"SHA-256"};
  const key=await subtle.importKey("raw",await subtle.digest("SHA-256",text(token)),sha,false,["sign"]);
  return hex(await subtle.sign("HMAC",key,text("wovi-hello:"+nonce)));
}

// ── the timeline ──
// The newest page over the cards there are (both `{requests, older}`): older cards stay only if
// the page reaches them.
function mergeRequests(have,page){
  const list=page.requests;
  if(!page.older||!list.length||!have.requests.length)return {requests:list,older:page.older};
  const low=list[list.length-1].id;
  if(have.requests[0].id<low)return {requests:list,older:true};
  const rest=have.requests.filter(r=>r.id<low);
  return {requests:list.concat(rest),older:rest.length?have.older:true};
}
// How many of the newest requests to read again: down to the oldest card still open, which is the
// last that can change; a few more for those that came since.
function requestsToRead(cards){
  const open=cards.findLastIndex(r=>r.status==="Open");
  return open<30?30:Math.min(open+6,200);
}
