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
// The master token lives as long as the tab: never in `localStorage`.
let token=store.get("wovi.token");
(function(){const u=new URL(location.href);const t=u.searchParams.get("token");if(t){token=t;store.set("wovi.token",t);u.searchParams.delete("token");history.replaceState(history.state,"",u.pathname+u.search+u.hash);}})();
function el(tag,cls,text){const e=document.createElement(tag);if(cls)e.className=cls;if(text!=null)e.textContent=text;return e;}
function button(cls,text,press){const b=el("button",cls,text);b.type="button";b.onclick=press;return b;}
// A button that asks the backend for something: grey while it can't be reached. `off`: grey for
// a reason of its own.
function needs(b,off){b.dataset.needs=off?"off":"on";b.disabled=!!off||!online();return b;}
let toastT=null;
function toast(m){const t=$("toast");t.textContent=m;t.classList.add("on");clearTimeout(toastT);toastT=setTimeout(()=>t.classList.remove("on"),3500);}
function askToken(m){
  $("tokMsg").textContent=m||"서버를 띄운 콘솔에 표시된 토큰을 입력하세요.";
  if(!$("tokModal").classList.contains("on")){$("tokModal").classList.add("on");$("tokIn").focus();}
}
$("tokOk").onclick=()=>{const v=$("tokIn").value.trim();if(!v)return;token=v;store.set("wovi.token",v);$("tokIn").value="";$("tokModal").classList.remove("on");kick();};
$("tokIn").onkeydown=e=>{if(e.key==="Enter")$("tokOk").click();};

// A failed call: `kind` is why (`none`, `offline`, `gone`, `stopping`: no answer from the
// backend proper; `auth`; `refused`: it answered no), `message` for people.
class CallError extends Error{constructor(kind,message,status){super(message);this.kind=kind;this.status=status||0;}}
async function api(method,path,body){
  const h={"Authorization":"Bearer "+token};
  if(body!==undefined)h["Content-Type"]="application/json";
  const stop=new AbortController();
  const timer=setTimeout(()=>stop.abort(),method==="GET"?READ_MS:WRITE_MS);
  let r,text;
  try{
    r=await fetch(path,{method,headers:h,body:body!==undefined?JSON.stringify(body):undefined,cache:"no-store",signal:stop.signal});
    text=await r.text();
  }catch(e){throw navigator.onLine===false?new CallError("offline","휴대폰이 인터넷에 연결되어 있지 않아요"):new CallError("none","PC에서 답이 없어요");}
  finally{clearTimeout(timer);}
  let j=null;try{j=JSON.parse(text);}catch(e){}
  if(r.status===401){token=null;store.set("wovi.token",null);askToken("토큰이 올바르지 않아요. 다시 입력하세요.");throw new CallError("auth","401",401);}
  const failure=answerFailure(r.status,j!==null);
  if(failure==="gone")throw new CallError("gone","PC에는 닿았는데 Wovi 백엔드가 꺼져 있어요",r.status);
  if(failure)throw new CallError(failure,(j&&j.error)||"HTTP "+r.status,r.status);
  if(!r.ok)throw new CallError("refused",(j&&j.error)||"HTTP "+r.status,r.status);
  return j||{};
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
function answered(){conn.since=null;conn.failures=0;conn.okAt=Date.now();renderConn();}
function unanswered(e){
  if(conn.since===null)conn.since=Date.now();
  conn.kind=e.kind;conn.message=e.message;conn.failures++;renderConn();
}
function renderConn(){
  const box=$("connBand"),b=connBand(conn,Date.now());
  $("conn").className="dot "+(token&&conn.okAt!==null&&online()?"on":"off");
  document.body.classList.toggle("offline",!online());
  const key=b?JSON.stringify(b):"";
  if(box.dataset.key===key)return;
  noteScroll();box.dataset.key=key;
  box.className="band conn"+(b?" on":"")+(b&&b.thin?" thin":"");
  box.replaceChildren();
  for(const x of document.querySelectorAll("[data-needs]"))x.disabled=x.dataset.needs==="off"||!online();
  if(b){const t=el("span","txt",b.text);if(b.old)t.append(el("span","old",` · ${b.old}`));box.append(t);if(b.button)box.append(button(null,b.button,()=>kick()));}
  syncSend();keepEnd();
}
// The page is older than the backend: days on a home screen. Never reloads by itself.
function checkBuild(build){
  if(!build||!BUILD||build===BUILD||$("newBand").classList.contains("on"))return;
  $("newBand").classList.add("on");
  $("newBand").replaceChildren(el("span","txt","새 버전이 있어요"),button(null,"새로고침",()=>location.reload()));
}

// ── looking ──
let looking=false,again=false,timer=null;
function kick(){if(looking){again=true;return;}clearTimeout(timer);look();}
async function look(){
  clearTimeout(timer);
  if(document.hidden)return;
  if(!token){askToken();return;}
  looking=true;again=false;
  let wait=5000;
  try{wait=await lookAtScreen();answered();}
  catch(e){
    if(e.kind==="auth"){looking=false;return;}
    if(!(e instanceof CallError))console.error(e);
    // The backend answered no: it is there.
    if(!(e instanceof CallError)||e.kind==="refused"){answered();}
    else{unanswered(e);wait=retryDelay(conn.failures);}
  }
  looking=false;
  if(document.hidden)return;
  if(again){look();return;}
  // The strip changes to why when its time comes, not only at the next try.
  if(conn.since!==null){const left=conn.since+PATIENCE_MS-Date.now();if(left>0&&left<wait)setTimeout(renderConn,left+20);}
  timer=setTimeout(look,wait);
}
document.addEventListener("visibilitychange",()=>{if(document.hidden)clearTimeout(timer);else kick();});
window.addEventListener("online",()=>kick());
window.addEventListener("offline",()=>kick());
