// The page's own state, the calls to the backend, and when they are made. One look at a time:
// the next is planned when the last one is over (mobile spec 3.3).
const $=s=>document.getElementById(s);
const BUILD="__BUILD__";
// Served by the port for phones (mobile spec 4): a device's token instead of the master token.
const PHONE_PORT=__PHONE_PORT__;
const store={
  get(k){try{return JSON.parse(sessionStorage.getItem(k));}catch(e){return null;}},
  set(k,v){try{if(v==null)sessionStorage.removeItem(k);else sessionStorage.setItem(k,JSON.stringify(v));}catch(e){}},
};
// What is being written, by graph and agent (`draftKey`). A phone's page forgets its tab when it is swiped away, so
// there it is kept for a week (mobile spec 11.3).
const DRAFT_MS=7*864e5;
const drafts={
  get(of){if(!PHONE_PORT)return store.get("wovi.draft."+of);try{return JSON.parse(localStorage.getItem("wovi.draft."+of));}catch(e){return null;}},
  set(of,v){
    if(!PHONE_PORT)return store.set("wovi.draft."+of,v);
    try{if(v==null)localStorage.removeItem("wovi.draft."+of);else localStorage.setItem("wovi.draft."+of,JSON.stringify({...v,at:Date.now()}));}catch(e){}
  },
  tidy(){
    if(!PHONE_PORT)return;
    try{
      const all=[];for(let i=0;i<localStorage.length;i++)all.push(localStorage.key(i));
      for(const k of all.filter(k=>k.startsWith("wovi.draft."))){const v=drafts.get(k.slice(11)),age=v?Date.now()-v.at:NaN;if(!(age<DRAFT_MS))localStorage.removeItem(k);}
    }catch(e){}
  },
};
// Who the backend knows this page as. The master token lives as long as the tab: never in
// `localStorage`. A device's token (mobile spec 4.5) stays there, with the device's number, and
// belongs to every tab: `device` is what this one last read.
let token=null,device=null,unsaved=false;
// `#pair=…` goes out of the address before anything else is done with the page.
const openedWith=PHONE_PORT?takePair():null;
if(PHONE_PORT){device=readDevice();token=device&&device.token;}
else{
  token=store.get("wovi.token");
  const u=new URL(location.href),t=u.searchParams.get("token");
  if(t){token=t;store.set("wovi.token",t);u.searchParams.delete("token");history.replaceState(history.state,"",u.pathname+u.search+u.hash);}
}
function el(tag,cls,text){const e=document.createElement(tag);if(cls)e.className=cls;if(text!=null)e.textContent=text;return e;}
function button(cls,text,press){const b=el("button",cls,text);b.type="button";b.onclick=press;return b;}
// A button that asks the backend for something: grey while it can't be reached. `off`: grey for
// a reason of its own.
function needs(b,off){b.dataset.needs=off?"off":"on";b.disabled=!!off||!online();return b;}
let toastT=null;
function toast(m,ms=3500,more){
  const t=$("toast");
  if(S.phone)dressToast(t,m,more);else{t.style.bottom="";t.textContent=m;}
  t.classList.remove("on");void t.offsetWidth;t.classList.add("on");clearTimeout(toastT);toastT=setTimeout(()=>t.classList.remove("on"),ms);
}
function askToken(m){
  $("tokMsg").textContent=m||"서버를 띄운 콘솔에 표시된 토큰을 입력하세요.";
  if(!$("tokModal").classList.contains("on")){$("tokModal").classList.add("on");$("tokIn").focus();}
}
$("tokOk").onclick=()=>{const v=$("tokIn").value.trim();if(!v)return;token=v;store.set("wovi.token",v);$("tokIn").value="";$("tokModal").classList.remove("on");kick();};
$("tokIn").onkeydown=e=>{if(e.key==="Enter")$("tokOk").click();};

// A failed call: `kind` is why (`none`, `offline`, `gone`, `stopping`, `stopped`, `other`: no
// answer from the backend proper; `auth`; `refused`: it answered no), `message` for people,
// `code` the backend's word for it. `unsent`: the request itself never went out.
class CallError extends Error{constructor(kind,message,status,code){super(message);this.kind=kind;this.status=status||0;this.code=code||null;this.unsent=false;}}
// One request as it is, for `api`, `hello` and `pair` only: every other goes through `api`.
async function call(method,path,body,headers){
  const h={...headers};
  // A piece of a file, or what JSON says.
  const bytes=ArrayBuffer.isView(body);
  if(body!==undefined)h["Content-Type"]=bytes?"application/octet-stream":"application/json";
  const stop=new AbortController();
  const timer=setTimeout(()=>stop.abort(),method==="GET"||path==="/api/phone/hello"?READ_MS:WRITE_MS);
  let r,text;
  try{
    r=await fetch(path,{method,headers:h,body:body===undefined||bytes?body:JSON.stringify(body),cache:"no-store",redirect:PHONE_PORT?"error":"follow",signal:stop.signal});
    noteClock(r.headers&&r.headers.get("Date"));
    text=await r.text();
  }catch(e){throw navigator.onLine===false?new CallError("offline","휴대폰이 인터넷에 연결되어 있지 않아요"):new CallError("none","PC에서 답이 없어요");}
  finally{clearTimeout(timer);}
  let json=null;try{json=JSON.parse(text);}catch(e){}
  return {status:r.status,ok:r.ok,json};
}
// Why an answer is a failure; `null`: it is none.
function failureOf(r){
  const code=r.json&&typeof r.json.code==="string"?r.json.code:null;
  const said=String(r.json&&r.json.error||"HTTP "+r.status);
  const kind=answerFailure(r.status,r.json!==null,code);
  if(kind==="gone")return new CallError("gone","PC에는 닿았는데 Wovi 백엔드가 꺼져 있어요",r.status);
  if(kind)return new CallError(kind,said,r.status,code);
  return r.ok?null:new CallError("refused",said,r.status,code);
}
async function api(method,path,body){
  const was=life,mine=PHONE_PORT?await knownServer():{token};
  if(was!==life)throw notSent(new CallError("auth","연결이 끊겼어요"));
  const sent=now(),look=trust.look;
  let r;
  try{r=await call(method,path,body,{"Authorization":"Bearer "+mine.token});}
  catch(e){distrust();throw e;}
  if(!PHONE_PORT){
    if(r.status===401){
      // Not if another was typed in meanwhile.
      if(token===mine.token){token=null;store.set("wovi.token",null);askToken("토큰이 올바르지 않아요. 다시 입력하세요.");}
      throw new CallError("auth","401",401);
    }
    const e=failureOf(r);if(e)throw e;
    return r.json||{};
  }
  if(!r.ok||r.json===null)distrust();
  syncDevice();
  if(!device||device.token!==mine.token){
    // The answer to who this was before: only what it did still counts.
    if(device&&was===life&&r.ok&&r.json!==null&&method!=="GET")return r.json;
    throw new CallError("auth","401",401);
  }
  if(r.status===401&&r.json&&r.json.code==="disconnected"){forget(DISCONNECTED);throw new CallError("auth","401",401);}
  if(r.json===null&&r.ok||r.status===401)throw new CallError("other",OTHER_SERVER);
  const e=failureOf(r);
  // `upload_gone` says which attachments.
  if(e){if(Array.isArray(r.json&&r.json.uploads))e.uploads=r.json.uploads;throw e;}
  if(look===trust.look)trust.ok=sent;
  return r.json;
}

// ── is it the backend that answers there? (mobile spec 4.5) ──
// Something else may have taken the port while the backend was off: it must not get the token.
// `ok`: when the last request answered well went out. `look` counts what ends that trust: a
// failure, and the page hidden or shown; a check begun before it says nothing any more.
const trust={ok:null,look:0};
let checking=null;
// Counts the times everything here was erased: what began before that must leave nothing behind.
let life=0;
function now(){return {wall:Date.now(),steady:performance.now()};}
function distrust(){trust.ok=null;trust.look++;}
function notSent(e){e.unsent=true;return e;}
// The device whose token may go out now. Requests at the same time share one check.
async function knownServer(){
  for(;;){
    syncDevice();
    // Before `연결하기` is pressed nothing goes out at all.
    if(!device||connect.asking)throw notSent(new CallError("auth","연결되어 있지 않아요"));
    if(!needsHello(trust.ok,now()))return device;
    if(!checking||checking.look!==trust.look||checking.device!==device){
      const c={look:trust.look,device,over:null};
      c.over=hello(c).then(()=>null,e=>e).finally(()=>{if(checking===c)checking=null;});
      checking=c;
    }
    const c=checking,e=await c.over;
    if(c.look!==trust.look||c.device!==device)continue;
    if(!e)continue;
    if(e.denied)showDenied();
    throw notSent(e);
  }
}
async function hello(c){
  const nonce=hex(crypto.getRandomValues(new Uint8Array(32))),sent=now();
  const r=await call("POST","/api/phone/hello",{device:c.device.id,nonce});
  if(r.status===401&&r.json!==null){const e=new CallError("auth","401",401);e.denied=true;throw e;}
  const e=failureOf(r);
  if(e&&e.kind!=="refused")throw e;
  const proof=r.ok&&r.json?r.json.proof:null;
  // Without a secure context there is no `subtle`, and then no token goes out either.
  if(typeof proof!=="string"||!crypto.subtle||proof!==await helloProof(crypto.subtle,c.device.token,nonce))throw new CallError("other",OTHER_SERVER);
  if(c.look!==trust.look||c.device!==device)return;
  trust.ok=sent;
  if(connect.denied)hideConnect();
}

// ── this phone's connection to the PC (mobile spec 4.3, 4.6) ──
function takePair(){
  const p=pairOf(location.hash);
  if(p)history.replaceState(null,"",location.pathname+location.search);
  return p;
}
function readDevice(){
  try{const d=JSON.parse(localStorage.getItem("wovi.device"));return d&&typeof d.id==="string"&&typeof d.token==="string"&&d.token?{id:d.id,token:d.token}:null;}
  catch(e){return null;}
}
function keepDevice(d){
  device=d;token=d.token;distrust();
  try{localStorage.setItem("wovi.device",JSON.stringify(d));}catch(e){}
  // A browser that keeps nothing: connected for as long as this page is open.
  const kept=readDevice();unsaved=!kept||kept.token!==d.token;
  tidyPhotos();
}
// Another tab may have disconnected, or connected anew, also while this one was asleep.
function syncDevice(){
  if(!PHONE_PORT||unsaved)return;
  const kept=readDevice();
  if((kept&&kept.token)===(device&&device.token))return;
  if(!kept){forget(DISCONNECTED);return;}
  device=kept;token=kept.token;distrust();tidyPhotos();
  if(connect.on){if(connect.code)renderConnect();else hideConnect();}
}
// Erases what is kept and shown here: the token, what was being written, where the page was, the
// photos sent.
function forget(message){
  life++;device=null;token=null;unsaved=false;distrust();
  for(const kept of ["localStorage","sessionStorage"])try{
    const all=window[kept],ours=[];
    for(let i=0;i<all.length;i++)if(all.key(i).startsWith("wovi."))ours.push(all.key(i));
    for(const k of ours)all.removeItem(k);
  }catch(e){}
  forgetPhotos();
  Object.assign(conn,{since:null,kind:null,message:"",okAt:null,failures:0});
  clearTimeout(timer);dropFlows();clearScreen();
  showConnect({message:connect.code?null:message,code:connect.code});renderConn();
}
// The screen that connects. `asking`: it waits for `연결하기`, and nothing goes out before.
// `denied`: the server that answers doesn't know this device, but hasn't shown that it is the
// backend: what is shown is only covered.
const connect={on:false,asking:false,denied:false,code:null,message:null,fail:null,busy:false};
function showConnect(what){
  Object.assign(connect,{on:true,asking:true,denied:false,code:null,message:null,fail:null},what);
  if(!$("deviceName").value)$("deviceName").value=deviceName(navigator.userAgent,navigator.maxTouchPoints);
  closeDialogs();renderConnect();
}
function showDenied(){
  Object.assign(conn,{since:null,kind:null,message:"",failures:0});
  if(!connect.on||!connect.denied)showConnect({message:DISCONNECTED,asking:false,denied:true});
  renderConn();
}
function hideConnect(){Object.assign(connect,{on:false,asking:false,denied:false,code:null,message:null,fail:null});$("pairCode").value="";renderConnect();}
function renderConnect(){
  const c=connect,again=c.asking&&!!device;
  $("connectText").textContent=c.message||"이 휴대폰을 PC의 Wovi에 연결할까요?";
  $("connectNote").hidden=!again;$("pairKeep").hidden=!again;
  $("pairCodeRow").hidden=!!c.code;$("helloAgain").hidden=!c.denied;
  $("pairFail").textContent=c.fail||"";
  $("pairGo").disabled=c.busy;$("pairGo").textContent=c.busy?"연결하는 중…":"연결하기";
  render();
}
async function pair(){
  if(connect.busy)return;
  const code=connect.code||readCode($("pairCode").value);
  if(!code){connect.fail="PC의 Wovi에 보이는 코드 여덟 글자를 적어 주세요";renderConnect();return;}
  connect.busy=true;connect.fail=null;renderConnect();
  let fail=null;
  try{
    const r=await call("POST","/api/pair",{code,name:nameToSend($("deviceName").value)}),j=r.json||{};
    fail=failureOf(r);
    if(!fail&&(typeof j.device!=="string"||typeof j.token!=="string"||!j.token))fail=new CallError("other",OTHER_SERVER);
    if(!fail)keepDevice({id:j.device,token:j.token});
  }catch(e){fail=e;}
  connect.busy=false;
  if(!fail){hideConnect();kick();return;}
  // A code works once: the next one is written by hand.
  if(fail.kind==="refused")connect.code=null;
  connect.fail=fail.kind==="refused"?fail.message:connText(fail.kind,fail.message,true);
  renderConnect();
}
if(PHONE_PORT){
  $("pairGo").onclick=pair;
  for(const id of ["pairCode","deviceName"])$(id).onkeydown=e=>{if(e.key==="Enter"&&!e.isComposing)pair();};
  $("helloAgain").onclick=()=>kick();
  $("pairKeep").onclick=()=>{hideConnect();kick();};
  window.addEventListener("storage",e=>{if(e.key===null||e.key==="wovi.device"){syncDevice();kick();}});
}
function newId(){
  if(crypto.randomUUID)return crypto.randomUUID();
  // Plain http on another address than localhost has no `randomUUID`.
  return [...crypto.getRandomValues(new Uint8Array(16))].map(b=>b.toString(16).padStart(2,"0")).join("");
}
function graphPath(graph,rest){return `/api/g/${encodeURIComponent(graph)}/${rest}`;}
// A change from a button: says what went wrong, and looks again at once.
async function act(method,path,body,ok){
  try{const j=await api(method,path,body);if(ok)toast(ok);kick();return j;}
  catch(e){if(e.kind!=="auth")toast(e.kind==="refused"?e.message:"하지 못했어요. 다시 눌러 주세요: "+e.message);return null;}
}

// ── the connection ──
const conn={since:null,kind:null,message:"",okAt:null,failures:0};
function online(){return conn.since===null;}
function answered(){
  const back=!online();
  conn.since=null;conn.failures=0;conn.okAt=Date.now();renderConn();
  if(back)resumeUploads();else pump();
  sendWaiting();
}
function unanswered(e){
  if(conn.since===null)conn.since=Date.now();
  conn.kind=e.kind;conn.message=e.message;conn.failures++;renderConn();
}
function renderConn(){
  const box=$("connBand"),b=connBand(conn,Date.now(),PHONE_PORT);
  $("conn").className="dot "+(token&&!connect.on&&conn.okAt!==null&&online()?"on":"off");
  document.body.classList.toggle("offline",!online());stillWhenAway();
  const key=b?JSON.stringify(b):"";
  if(box.dataset.key===key)return;
  noteScroll();box.dataset.key=key;
  box.className="band conn"+(b?" on":"")+(b&&b.thin?" thin":"");
  box.replaceChildren();
  for(const x of document.querySelectorAll("[data-needs]"))x.disabled=x.dataset.needs==="off"||!online();
  if(b){const t=el("span","txt",b.text);if(b.old)t.append(el("span","old",S.phone?b.old:` · ${b.old}`));box.append(t);if(b.button)box.append(button(null,b.button,()=>kick()));}
  renderChips();syncSend();keepEnd();
}
// The page is older than the backend: days on a home screen. Never reloads by itself. The phones'
// page names no build (mobile spec 4.2): there it is the first the backend told.
let builtAs=BUILD;
function checkBuild(build){
  if(build&&!builtAs)builtAs=build;
  if(!build||build===builtAs||$("newBand").classList.contains("on"))return;
  $("newBand").classList.add("on");
  $("newBand").replaceChildren(el("span","txt","새 버전이 있어요"),button(null,"새로고침",()=>location.reload()));
}

// What this token may do here: `full`, or `phone` (mobile spec 4.4).
let access=PHONE_PORT?"phone":"full";
function limited(){return access==="phone";}
async function ping(){const j=await api("GET","/api/ping");access=j.access||access;checkBuild(j.build_id);return j;}

// ── looking ──
let looking=false,again=false,timer=null;
function kick(){if(looking){again=true;return;}clearTimeout(timer);look();}
async function look(){
  clearTimeout(timer);
  if(document.hidden)return;
  syncDevice();
  if(PHONE_PORT&&connect.asking)return;
  if(!token){if(PHONE_PORT)showConnect();else askToken();return;}
  looking=true;again=false;
  let wait=5000;
  try{wait=await lookAtScreen();answered();}
  catch(e){
    // Unless there is another token by now.
    if(e.kind==="auth"&&!(again&&token)){looking=false;return;}
    if(!(e instanceof CallError))console.error(e);
    // The backend answered no: it is there.
    if(e.kind==="auth")wait=0;
    else if(!(e instanceof CallError)||e.kind==="refused"){answered();}
    else{unanswered(e);wait=retryDelay(conn.failures);}
  }
  looking=false;
  if(document.hidden)return;
  if(again){look();return;}
  // The strip changes to why when its time comes, not only at the next try.
  if(conn.since!==null){const left=conn.since+PATIENCE_MS-Date.now();if(left>0&&left<wait)setTimeout(renderConn,left+20);}
  timer=setTimeout(look,wait);
}
document.addEventListener("visibilitychange",()=>{distrust();stillWhenAway();if(document.hidden)clearTimeout(timer);else kick();});
window.addEventListener("pageshow",e=>{if(e.persisted){distrust();kick();}});
window.addEventListener("online",()=>kick());
window.addEventListener("offline",()=>kick());
