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
// `#/`, `#/questions` (the wide page's), `#/g/{graph}` and under it `a/{agent}` (`?r=` the request
// whose answer it opens at), `map`, `requests`, `q/{question}`; anything else is `#/`.
function parseRoute(hash){
  const [path,also]=String(hash||"").replace(/^#\/?/,"").split("?"),p=path.split("/").filter(Boolean);
  const text=s=>{try{return decodeURIComponent(s);}catch(e){return null;}};
  if(p[0]==="questions"&&p.length===1)return {screen:"questions",graph:null,agent:null};
  if(p[0]==="g"&&p[1]){
    const graph=text(p[1]);
    if(graph===null)return {screen:"graphs",graph:null,agent:null};
    if(p[2]==="a"&&/^\d+$/.test(p[3]||"")){
      const at=/(?:^|&)r=(\d{1,15})(?:&|$)/.exec(also||"");
      return {screen:"chat",graph,agent:Number(p[3]),...(at?{at:Number(at[1])}:{})};
    }
    if(p[2]==="map"||p[2]==="requests")return {screen:p[2],graph,agent:null};
    if(p[2]==="q"&&/^\d{1,15}$/.test(p[3]||""))return {screen:"ask",graph,agent:null,ask:Number(p[3])};
    return {screen:"home",graph,agent:null};
  }
  return {screen:"graphs",graph:null,agent:null};
}
function routeHash(r){
  if(r.screen==="questions")return "#/questions";
  if(r.screen==="chat")return `#/g/${encodeURIComponent(r.graph)}/a/${r.agent}${r.at!=null?`?r=${r.at}`:""}`;
  if(r.screen==="ask")return `#/g/${encodeURIComponent(r.graph)}/q/${r.ask}`;
  if(r.graph!==null)return `#/g/${encodeURIComponent(r.graph)}${r.screen==="home"?"":"/"+r.screen}`;
  return "#/";
}
// One step up from a screen: what `‹` goes to, however the page was entered.
function parentRoute(r){
  if(r.graph!==null&&r.screen!=="home")return {screen:"home",graph:r.graph,agent:null};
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
// The line that ends a turn, as the app knows it; `null`: another one. Its words go with the turn's
// answer (mobile spec 11.5).
function turnEnd(e){return e.kind==="System"&&e.text.startsWith("턴 종료 ·")?e.text.slice(6).trim():null;}
// The block that says how `turn` ended: its last answer, or else its last steps; `null`: neither is
// here. In logs from before turns had numbers a turn begins at the message that started it.
function endedBlock(blocks,turn){
  let steps=null;
  for(let i=blocks.length-1;i>=0;i--){
    const b=blocks[i],e=b.entry||b.steps[b.steps.length-1];
    if(turn!=null){
      // One that waits for its own turn has no number yet.
      if(e.turn_id==null)continue;
      if(e.turn_id!==turn)break;
    }else if(b.ended!=null||b.type==="user"&&!e.joined||b.type==="peer"&&e.kind!=="SendOut")break;
    if(b.type==="answer")return b;
    if(!steps&&b.type==="steps")steps=b;
  }
  return steps;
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
// shows as a line of its own, so nothing goes missing. How a turn ended is `ended` of its answer.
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
    const end=turnEnd(e);
    if(end!==null){
      const b=endedBlock(blocks,e.turn_id);
      if(b)b.ended=end;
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
      b.line=own.length?stepLine(own[own.length-1]):firstLine(b.steps[0].text);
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
// A press of `보내기`, or with `how` `steer` of `지금 전하기`. `tried`: this text was sent before and
// no answer came. The backend knows its `client_id` for ten minutes and until it restarts; then,
// and when it went the other way before, only the user can tell whether it arrived (mobile spec
// 2.4, 3.4, 11.4).
function sendPlan(tried,body,now,startedMs,newId,how="message"){
  if(!tried)return {tried:{client_id:newId(),body,first_ms:now,started_ms:startedMs,how}};
  if(tried.started_ms!==startedMs||now-tried.first_ms>=RESEND_MS||(tried.how||"message")!==how)return {unsure:true};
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

// ── the graph and the list (mobile spec 11.2, 11.5) ──
// What an agent does now: what it said last in its turn, else what it uses. A phone's port tells
// `says` and `does` (phone-screens spec 2.3); `now` is all that a backend before them has.
function doingOf(n){return n.says??n.does??n.now??null;}
// What the graph says about an agent: its question, else what it does, else what it said last.
function agentLine(n){return n.asks!=null?`질문: ${n.asks}`:doingOf(n)??n.last??null;}
// Which answers were read on this phone (`wovi.read`, phone screens spec 8.3): for each graph
// `since`, when it was first seen here, before which nothing is new, and the `ids` of those read.
function readMarks(text){
  let v=null;try{v=JSON.parse(text);}catch(e){}
  const out={};
  if(v&&typeof v==="object"&&!Array.isArray(v))for(const [g,of] of Object.entries(v))if(of&&Number.isFinite(of.since))out[g]={since:of.since,ids:Array.isArray(of.ids)?of.ids.filter(Number.isInteger):[]};
  return out;
}
function isUnread(marks,r){const of=marks[r.graph];return !!of&&r.kind!=="default"&&r.finished_ms>of.since&&!of.ids.includes(r.id);}
// The line of the log an answer begins with: the last said by the time the request was closed.
function answerLine(entries,r){
  const said=entries.filter(e=>(e.kind==="Assistant"||e.kind==="ReplyOut")&&e.ms&&e.ms<=r.finished_ms+1500&&e.ms>=r.created_ms&&e.folded_into==null);
  return said.length?said[said.length-1].seq:null;
}
// Where everything of the graph goes on a screen this wide. A box is a group, or an agent in none;
// `here` has the agents that aren't archived. The PC's left to right is top to bottom here: boxes
// whose places there are less than half a card apart make a layer, and a layer has as many rows as
// it needs. Nothing about an agent's state is known here, so no change of it moves a box.
const MAP={side:16,gap:12,rowGap:28,slot:150,most:4,near:116,head:44,agent:48,title:36,arrow:7};
function mapLayout(map,width,here){
  const groups=new Map(map.groups.map(g=>[g.id,g])),boxes=[];
  for(const [id,x,y] of map.places){
    const g=groups.get(id),members=(g?g.members:[id]).filter(m=>!here||here.has(m));
    if(members.length)boxes.push({id,members,name:g?g.name:null,leader:g?g.members[0]:null,pc:{x,y}});
  }
  const by=new Map(boxes.map(b=>[b.id,b])),edges=new Map();
  for(const [from,to] of map.edges){
    if(from===to||!by.has(from)||!by.has(to))continue;
    const back=edges.get(`${to} ${from}`);
    if(back)back.two=true;else edges.set(`${from} ${to}`,{from,to,two:false});
  }
  const joined=new Set([...edges.values()].flatMap(e=>[e.from,e.to]));
  const across=(a,b)=>a.pc.x-b.pc.x||a.pc.y-b.pc.y||a.id-b.id,down=(a,b)=>a.pc.y-b.pc.y||a.id-b.id;
  const layers=[];
  for(const b of boxes.filter(b=>joined.has(b.id)).sort(across)){
    const last=layers[layers.length-1];
    if(last&&b.pc.x-last[0].pc.x<MAP.near)last.push(b);else layers.push([b]);
  }
  const inRow=Math.min(Math.max(Math.floor((width-2*MAP.side+MAP.gap)/MAP.slot),1),MAP.most);
  const w=Math.floor((width-2*MAP.side-MAP.gap*(inRow-1))/inRow);
  const placed=[];let y=MAP.side;
  const put=layer=>{
    layer.sort(down);
    for(let i=0;i<layer.length;i+=inRow){
      const row=layer.slice(i,i+inRow),wide=row.length*w+(row.length-1)*MAP.gap;
      row.forEach((b,k)=>{
        Object.assign(b,{x:Math.round((width-wide)/2)+k*(w+MAP.gap),y,w,h:(b.name===null?0:MAP.head)+b.members.length*MAP.agent});
        placed.push(b);
      });
      y+=Math.max(...row.map(b=>b.h))+MAP.rowGap;
    }
  };
  layers.forEach(put);
  const alone=boxes.filter(b=>!joined.has(b.id));let title=null;
  if(alone.length){if(layers.length){title=y;y+=MAP.title;}put(alone);}
  return {width,height:placed.length?y-MAP.rowGap+MAP.side:0,title,boxes:placed,edges:[...edges.values()].map(e=>({...e,...edgeLine(by.get(e.from),by.get(e.to),e.two)}))};
}
// An edge's line and arrow heads, as SVG paths: out of the bottom into the top of a box below, out
// of the top into the bottom of one above, and sideways in a row.
function edgeLine(a,b,two){
  const n=MAP.arrow,mid=o=>o.x+o.w/2;
  const head=(x,y,dx,dy)=>`M${x} ${y}L${x-dx*n-dy*n/1.6} ${y-dy*n-dx*n/1.6}L${x-dx*n+dy*n/1.6} ${y-dy*n+dx*n/1.6}Z`;
  if(a.y===b.y){
    const d=b.x>a.x?1:-1,y=a.y+Math.min(a.h,b.h)/2,from=d>0?a.x+a.w:a.x,to=d>0?b.x:b.x+b.w;
    return {line:`M${from+(two?d*n:0)} ${y}L${to-d*n} ${y}`,heads:head(to,y,d,0)+(two?head(from,y,-d,0):"")};
  }
  const d=b.y>a.y?1:-1,from=d>0?a.y+a.h:a.y,to=d>0?b.y:b.y+b.h,bend=d*Math.min(60,Math.abs(to-from)/2);
  const start=from+(two?d*n:0),end=to-d*n;
  return {line:`M${mid(a)} ${start}C${mid(a)} ${start+bend} ${mid(b)} ${end-bend} ${mid(b)} ${end}`,heads:head(mid(b),to,0,d)+(two?head(mid(a),from,0,-d):"")};
}

// ── attachments (mobile spec 4.8, 11.3) ──
const KB=1024,MB=KB*KB;
const MAX_FILE=20*MB,MAX_FILES=10,MAX_TOTAL=50*MB;
const PIECE=256*KB,LEAST_PIECE=32*KB;
const MAX_SIDE=2560,LARGE_PHOTO=3*MB;
function fileSize(n){return n<KB?`${n} B`:n<MB?`${Math.max(1,Math.min(1023,Math.round(n/KB)))} KB`:`${(n/MB).toFixed(1)} MB`;}
// Why `file` can't join those there are; `null`: it can. `count`: its size isn't known yet.
function fileRefusal(have,file,count){
  if(count)return have.length>=MAX_FILES?"한 번에 10개까지 첨부할 수 있어요":null;
  if(file.size>MAX_FILE)return `${file.name}은(는) 20MB보다 커서 첨부할 수 없어요`;
  if(have.reduce((sum,f)=>sum+f.size,file.size)>MAX_TOTAL)return "첨부한 파일이 모두 50MB를 넘어요";
  return null;
}
// What a photo is made smaller to; `null`: it stays as it is.
function smallerSize(width,height,bytes){
  const side=Math.max(width,height);
  if(side<=MAX_SIDE&&bytes<=LARGE_PHOTO)return null;
  const by=Math.min(1,MAX_SIDE/side);
  return {width:Math.max(1,Math.round(width*by)),height:Math.max(1,Math.round(height*by))};
}
// How much of these is on the PC, in whole percent; 100 only when all is.
function uploadPercent(files){
  const all=files.reduce((sum,f)=>sum+f.size,0),there=files.reduce((sum,f)=>sum+(f.state==="done"?f.size:f.offset),0);
  return files.every(f=>f.state==="done")?100:Math.min(99,all?Math.floor(100*there/all):0);
}
// The letters of a chip without a picture, as the app's `chip_kind`.
function fileKind(name){
  const dot=name.lastIndexOf(".");
  return dot>0&&[...name.slice(dot+1)].slice(0,4).join("").toUpperCase()||"FILE";
}
// What a page that was thrown away lost: the photo being taken, and `lost` files on their way.
function lostWords(camera,lost){
  if(camera)return lost?`사진을 받지 못했고, 올리다 만 첨부 ${lost}개도 빠졌어요. 다시 붙여 주세요`:"사진을 받지 못했어요. 다시 찍어 주세요";
  return lost?`올리다 만 첨부 ${lost}개가 빠졌어요. 다시 붙여 주세요`:null;
}
function fileState(f,online){
  if(f.state==="failed")return !f.file?"다시 붙여 주세요":f.gone?"PC에 없어요":"올리지 못했어요";
  if(f.state==="done")return fileSize(f.size);
  if(!online)return "연결되면 이어서 올려요";
  return f.state==="up"?`올리는 중 ${uploadPercent([f])}%`:"기다리는 중";
}
// What to do about a piece that failed: `again` from the start, as the PC doesn't know the file;
// `later` on from where it was; `no`: it won't have it.
function uploadFailure(e){
  if(e.status===404)return "again";
  return maybeDone(e)||neverDone(e)||e.status===408||e.status>=500?"later":"no";
}
// A user's text with the attachments at its end as `{file, image}` instead of their addresses, as
// `compose_message` writes them; the rest as text. Only the PC's copies, and pictures of its disk:
// other links are the user's own words. `cut`: the text may end in the middle of one.
function attachmentParts(text,cut){
  const parts=[];let at=0;
  const say=t=>{if(t)parts.push(t);};
  // Most texts have none, and the search is slow in one that is full of brackets.
  for(const m of !/\]\(<file:/i.test(text)?[]:text.matchAll(/(!?)\[((?:\\.|[^\\[\]\n])*)\]\(<([^<>\r\n]*)>\)/g)){
    const image=!!m[1],copy=isCopy(m[3]);
    if(!(copy||image&&/^file:/i.test(m[3])))continue;
    say(text.slice(at,m.index));at=m.index+m[0].length;
    const name=m[2].replace(/\\(.)/g,"$1");
    parts.push({file:copy?name.replace(/^\d{13}-\d+-(?=.)/,""):name,image});
  }
  let rest=text.slice(at);
  if(cut){
    // Each has a line of its own.
    const line=rest.lastIndexOf("\n")+1,end=rest.slice(line).replace(/…$/,"");
    if(/^!?\[(\d{0,13}|\d{13}-\d*|\d{13}-\d+-(\\.|[^\\[\]])*(\\|\](\(?|\(<[^<>]*>?))?)$/.test(end)){say(rest.slice(0,line));parts.push({file:"첨부",image:false});rest="";}
  }
  say(rest);
  return parts;
}
// `text` before an attachment without the empty line `compose_message` puts there.
function oneBreak(text){
  let end=text.length;while(end>1&&text[end-1]==="\n"&&text[end-2]==="\n")end--;
  return text.slice(0,end);
}
// `…-attachments/YYYY-MM/<file>` on some PC (attachments spec 5b).
function isCopy(url){
  if(!/^file:\/\//i.test(url))return false;
  let path;try{path=decodeURIComponent(url.slice(7).split(/[?#]/)[0]);}catch(e){return false;}
  const at=path.split(/[\\/]/),n=at.length;
  return n>=3&&!at.includes("..")&&at[n-1]!==""&&/^\d{4}-(0[1-9]|1[0-2])$/.test(at[n-2])&&/.-attachments$/.test(at[n-3]);
}

// ── `지금 전하기` (mobile spec 11.4, steer spec 2·3) ──
// The band over the composer while the agent works; `null`: none. `any`: there is something to
// send. `asking`: the band of a question is there.
// `going`: {how, waits} while something goes, or waits for its files: then there is no button.
function steerBand(node,any,asking,going){
  if(going&&going.how==="steer")return {text:going.waits?"첨부가 다 올라가면 바로 전해요":"전하는 중이에요"};
  if(!node||!node.steer||!any||asking)return null;
  if(node.steer==="standin")return {text:"대신 실행 중이라 끝난 뒤에 읽어요"};
  return {text:`${node.working_for?node.working_for+"의 일을 하는":"일하는"} 중이라 끝난 뒤에 읽어요`,...(going?{}:{button:"지금 전하기"})};
}
// What a steer answered, for the user.
function steered(j){return j.queued!=null?`작업이 막 끝나서 새 요청 #${j.queued}으로 보냈어요`:"하던 단계를 멈추고 전했어요";}
