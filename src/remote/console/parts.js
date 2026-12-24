// The parts the phone's screens are made of (phone screens spec 3). A screen is written as what it
// should be (`h`), and `morph` turns what is there into that: only what differs is touched, so that
// a finger, a selection, the focus and what moves stay as they are.

// ── making and changing ──
// An element: `props` are its attributes, and `on` (a press), `keys` (one of the keyboard), `css`, `key` (whose it is among its
// neighbours), `needs` (it asks the backend: `true`, or `"off"` for a reason of its own), `live`
// (words that change with the time), `swap` (new words come in moving), `whole` (what is in it is
// made by the function given, and again only when this changes). Words go in as text only.
function h(tag,props,...kids){return dress(document.createElement(tag),tag,props,kids);}
function s(tag,props,...kids){return dress(document.createElementNS("http://www.w3.org/2000/svg",tag),tag,props,kids);}
const NOT_ATTR={on:1,keys:1,css:1,key:1,needs:1,live:1,swap:1,whole:1};
function dress(e,tag,props,kids){
  const p=props||{},made={tag,p,attrs:{},kids:null,text:null};e.made=made;
  for(const k in p)if(!NOT_ATTR[k]&&p[k]!=null&&p[k]!==false)made.attrs[k]=p[k]===true?"":String(p[k]);
  if(tag==="button")made.attrs.type="button";
  for(const k in made.attrs)e.setAttribute(k,made.attrs[k]);
  if(p.whole!=null)e.append(...[].concat(kids[0]()));
  else{
    const all=kids.flat(9).filter(k=>k!=null&&k!==false&&k!=="");
    if(p.live)made.text=p.live();
    else if(all.length===1&&typeof all[0]!=="object")made.text=String(all[0]);
    else made.kids=all.map(k=>typeof k==="object"?k:h("span",null,k));
    if(made.kids)e.append(...made.kids);else e.textContent=made.text;
  }
  lively(e,p);return e;
}
const ticking=new Set();
// What isn't an attribute: written again each time, as a press may know newer things.
function lively(e,p){
  if(p.on)e.onclick=p.on;else if(e.onclick)e.onclick=null;
  if(p.keys)e.onkeydown=p.keys;else if(e.onkeydown)e.onkeydown=null;
  for(const k in p.css)e.style.setProperty(k,p.css[k]);
  if(p.needs)needs(e,p.needs==="off");else if(e.dataset.needs){delete e.dataset.needs;e.disabled="disabled" in e.made.attrs;}
  if(p.live)ticking.add(e);else ticking.delete(e);
}
function morph(e,want){
  const was=e.made,now=want.made;
  if(!was||was.tag!==now.tag||was.p.key!==now.p.key){e.replaceWith(want);return want;}
  for(const k in was.attrs)if(!(k in now.attrs))e.removeAttribute(k);
  for(const k in now.attrs)if(was.attrs[k]!==now.attrs[k])e.setAttribute(k,now.attrs[k]);
  for(const k in was.p.css)if(!now.p.css||!(k in now.p.css))e.style.removeProperty(k);
  if(now.p.whole!=null||was.p.whole!=null){if(was.p.whole!==now.p.whole)e.replaceChildren(...want.childNodes);}
  else if(now.kids){if(!was.kids)e.textContent="";morphKids(e,was.kids||[],now);}
  else if(was.kids||was.text!==now.text||now.p.live)write(e,now.text,!was.kids&&now.p.swap&&was.text!==now.text);
  e.made=now;lively(e,now.p);return e;
}
function morphKids(e,had,now){
  const keyed=new Map(),plain=[];
  for(const k of had)if(k.made.p.key!=null)keyed.set(k.made.p.key,k);else plain.push(k);
  const like=(a,b)=>a.made.tag===b.made.tag&&(a.made.attrs.class||"").split(" ")[0]===(b.made.attrs.class||"").split(" ")[0];
  const kept=[];let from=0;
  now.kids=now.kids.map(k=>{
    let was=null;
    if(k.made.p.key!=null){was=keyed.get(k.made.p.key)||null;keyed.delete(k.made.p.key);if(was&&was.made.tag!==k.made.tag)was=null;}
    else{const at=plain.findIndex((x,i)=>i>=from&&like(x,k));if(at>=0){was=plain[at];from=at+1;}}
    if(was)kept.push(was);
    return was?[was,k]:k;
  });
  const stays=new Set(kept);
  for(const k of had)if(!stays.has(k))k.remove();
  let at=e.firstChild;
  now.kids=now.kids.map(k=>{
    const [was,want]=Array.isArray(k)?k:[null,k],here=was||want;
    if(here===at)at=at.nextSibling;else e.insertBefore(here,at);
    return was?morph(was,want):want;
  });
}
function write(e,text,moves){
  if(e.textContent===text)return;
  e.textContent=text;
  if(moves){e.classList.remove("p-swapped");void e.offsetWidth;e.classList.add("p-swapped");}
}
// What a box shows, from `kids`. Whatever was in it that wasn't made here goes.
function show(box,...kids){
  const want=h("div",null,h("i"),h("i"),kids);
  if(!box.made){box.replaceChildren();box.made={tag:"div",p:{},attrs:{},kids:[],text:null};}
  want.made.kids=want.made.kids.slice(2);
  morphKids(box,box.made.kids,want.made);box.made={...box.made,kids:want.made.kids};
}
function wipe(box){box.replaceChildren();box.made=null;}
// Each second the words that tell a time; while nobody looks, or the PC can't be reached, none.
function tick(){
  if(document.hidden)return;
  for(const e of ticking){if(!e.isConnected){ticking.delete(e);continue;}const t=e.made.p.live();if(t!==e.made.text){e.made.text=t;e.textContent=t;}}
}
if(typeof setInterval==="function")setInterval(tick,1000);

// ── the time of the PC (3.6) ──
// How far this phone's clock is ahead of the PC's, as the answers tell it (`Date`, whole seconds).
let ahead=0;
function noteClock(date){
  const at=Date.parse(date||"");
  if(Number.isFinite(at)){const by=Date.now()-at;if(Math.abs(by-ahead)>2000)ahead=by;}
}
function pcNow(){return (online()?Date.now():conn.okAt??Date.now())-ahead;}

// ── pictures ──
const ICON={back:"M15 5l-7 7 7 7",more:"M5 12h.01M12 12h.01M19 12h.01",home:"M4 11l8-7 8 7v8a1 1 0 0 1-1 1h-4v-6H9v6H5a1 1 0 0 1-1-1z",
  graph:"M12 4.5v5M12 9.5L6 15M12 9.5l6 5.5M12 6a2 2 0 1 0 0-4 2 2 0 0 0 0 4zM5.5 21a2.5 2.5 0 1 0 0-5 2.5 2.5 0 0 0 0 5zM18.5 21a2.5 2.5 0 1 0 0-5 2.5 2.5 0 0 0 0 5z",
  up:"M12 19V6M6 11.5L12 5.5l6 6",plus:"M12 5v14M5 12h14",down:"M6 9l6 6 6-6",next:"M9 5l7 7-7 7",check:"M5 12.5l4.5 4.5L19 7.5",into:"M7 17V7h10M7 7l10 10",less:"M6 15l6-6 6 6",stop:"M6.5 6.5h11v11h-11z",close:"M6 6l12 12M18 6L6 18"};
function icon(name,size=24,w=2){return s("svg",{class:"p-ico",viewBox:"0 0 24 24",width:size,height:size,fill:"none",stroke:"currentColor","stroke-width":w,"stroke-linecap":"round","stroke-linejoin":"round","aria-hidden":"true"},s("path",{d:ICON[name]}));}
// `docs/logo-ideas/wovi/mark.svg` in its colours for a dark ground.
let marks=0;
function logo(size){
  const n=++marks,hole=(id,at)=>s("mask",{id,maskUnits:"userSpaceOnUse",x:0,y:0,width:64,height:64},s("rect",{width:64,height:64,fill:"#fff"}),at.map(([x,y])=>s("rect",{x,y,width:11.9,height:11.9})));
  return s("svg",{class:"logo",viewBox:"0 0 64 64",width:size,height:size,"aria-hidden":"true"},s("g",{transform:"rotate(-45 32 32) translate(2.56 2.56) scale(.92)"},
    hole("logoA"+n,[[18.05,34.05],[34.05,18.05]]),hole("logoB"+n,[[18.05,18.05],[34.05,34.05]]),
    s("g",{fill:"none","stroke-width":7.5,"stroke-linecap":"round"},s("path",{d:"M24 12.75V51.25M40 12.75V51.25",stroke:"#F5F1E8",mask:`url(#logoA${n})`}),s("path",{d:"M9.75 24H46.25A8 8 0 0 1 46.25 40H9.75",stroke:"#E5482D",mask:`url(#logoB${n})`}))));
}

// ── faces (3.3) ──
// The letters and colours of the agents of the graph shown, made anew only when a name or a group
// changed.
let faceBook={key:null,letters:new Map(),units:new Map()};
function facesOf(nodes,groups){
  const key=JSON.stringify([nodes.map(n=>[n.id,n.name]),groups]);
  if(faceBook.key!==key){
    const units=new Map(nodes.map(n=>[n.id,n.id]));
    for(const g of groups||[])for(const m of g.members)units.set(m,g.id);
    faceBook={key,letters:faceLetters(nodes),units};
  }
  return faceBook;
}
// `state`: `faceState`'s. `asks`: it waits for the user. Its name stands beside it, so it says none.
function face(id,size,{state,asks}={}){
  const letters=faceBook.letters.get(id),gone=letters===undefined,wide=!gone&&(seenLetters(letters).length>2||/\p{Script=Hangul}{2}/u.test(letters));
  const hue=gone?0:faceHue(faceBook.units.get(id)??id);
  const ring=state&&s("svg",{class:"p-ring p-"+state,viewBox:"0 0 50 50"},state==="run"&&s("circle",{class:"p-rail",cx:25,cy:25,r:23.4}),s("circle",{class:"p-arc",cx:25,cy:25,r:23.4}));
  return h("span",{class:"p-av"+(gone?" p-gone":"")+(wide?" p-wide":""),"aria-hidden":"true",css:{"--s":size+"px",...(gone?{}:{"--b":`hsl(${hue} 32% 27%)`,"--c":`hsl(${hue} 72% 84%)`})}},
    h("b",null,gone?"–":letters),ring,asks&&h("i",{class:"p-tag",key:"tag"},"질문"));
}
// Somebody of another graph, of whom only the name is known.
function strangeFace(name,size){return h("span",{class:"p-av","aria-hidden":"true",css:{"--s":size+"px"}},h("b",null,[...faceLetters([{id:1,name}]).values()][0]));}
function nodeOf(id){return S.brief&&S.brief.nodes.find(n=>n.id===id)||null;}
function nameOf(id){const n=nodeOf(id);return n?n.name:"지운 에이전트";}
function faceOf(id,size,quiet){const n=nodeOf(id);return face(id,size,quiet?{}:{state:faceState(n),asks:!!n&&!!n.waiting_for_user});}

// ── rows and cards (3.4) ──
function title(text){return h("h2",{class:"p-sec",key:"sec "+text},text);}
// Work given to others, tied by a thread. `rows`: of `workNow` or `givenWork`; `lines`: how much of
// what one says. The beads run on the threads of those at work, up to `room` of them on a screen.
const beads={room:8};
function workRows(rows,lines=1){
  const w=26,y=33,turn=`M9 0V${y-12}Q9 ${y} 21 ${y}H${w}`;
  return h("div",{class:"p-tree",key:"tree"},rows.map((r,i)=>{
    const n=nodeOf(r.to),over=r.end!=null,state=over?null:faceState(n),runs=state==="run",held=!over&&heldWords(n,pcNow());
    const below=rows.slice(i+1),color=over?"done":held?"held":runs||r.state==="waiting"?"live":"idle",next=below.some(x=>x.end==null)?"live":"done";
    const bead=runs&&beads.room-->0;
    return h("button",{class:"p-kid p-press",key:r.id,on:()=>openAgent(S.route.graph,r.to)},
      s("svg",{class:"p-thread",width:w+4,height:"100%"},below.length>0&&s("path",{class:"p-"+next,d:"M9 0V400"}),s("path",{class:"p-"+color,d:turn})),
      bead&&h("i",{class:"p-bead",css:{"offset-path":`path("${turn}")`,"animation-delay":`${-(i*.8+.9)}s`}}),
      face(r.to,38,{state}),
      h("span",{class:"p-grow"},
        h("span",{class:"p-by p-one"},h("span",null,nameOf(r.to)+" · "),
          over?h("span",{class:"p-ok"},`${tookWords(r.end-r.ms)} 만에 끝냈어요`):h("span",{class:"p-num"+(runs?" p-live":""),live:()=>tookWords(pcNow()-r.ms)}),
          r.from!=null&&h("span",null,` · ${subject(nameOf(r.from))} 맡김`)),
        h("span",{class:"p-what p-two"},r.title||"맡긴 일"),
        !over&&(held?h("span",{class:"p-by "+(state==="error"?"p-bad":"p-warn")},held):r.doing&&h("span",{class:"p-by "+(lines>1?"p-two":"p-one"),swap:true},r.doing))));
  }));
}
// `r`: {key, who or face, name, text, when, ask, fresh, on}: an answer, with what was asked. Without
// `on` there is nothing to press.
function answerRow(r){
  return h(r.on?"button":"div",{class:"p-item"+(r.on?" p-press":""),key:r.key,on:r.on},r.face||face(r.who,38),
    h("span",{class:"p-grow"},h("span",{class:"p-said p-two"+(r.fresh?" p-b":"")},r.text),h("span",{class:"p-by p-one"},`${r.name} · `,h("span",{live:r.when}),r.ask&&` · “${r.ask}”`)),
    r.fresh&&h("i",{class:"p-news",role:"img","aria-label":"새 답"}));
}
// An agent in a list: its last words, or what it does; or `said`, and the time; or `line`, and `side`
// at its end.
function personRow(n,on,{line,side,said:told}={}){
  const state=faceState(n),held=heldWords(n,pcNow()),said=line||told||(n.asks!=null?`질문: ${n.asks}`:held||(state==="run"?doingOf(n)||"일하는 중":n.last)||(n.line_ms==null?"아직 한 일이 없어요":n.runtime_label));
  return h("button",{class:"p-pal p-press",key:n.id,on},face(n.id,38,{state}),
    h("span",{class:"p-grow"},h("span",{class:"p-b p-one"},n.name),h("span",{class:"p-by p-one"+(n.asks!=null||state==="held"?" p-warn":state==="error"?" p-bad":""),swap:state==="run"},said)),
    line?side:[n.queued>0?h("span",{class:"p-by p-none p-num"},`대기열 ${n.queued}`):n.line_ms!=null&&state!=="run"&&h("span",{class:"p-by p-none",live:()=>pastWords(n.line_ms,pcNow())}),icon("next",15,2.2)]);
}
// One of a question's choices: a pill. `into`: whether `Tab` comes to it.
function pill(text,on,best,press,into){return h("button",{class:"p-pill p-press",key:text,"aria-pressed":String(on),tabindex:into?"0":"-1",needs:true,on:press},h("span",null,text),best&&h("span",{class:"p-best"},"추천"));}
// The one thing to do on a screen. `why`: what is missing until it can be done.
function bigButton(text,press,{why,bad,key}={}){return h("button",{class:"p-big"+(bad?" p-bad":""),key:key||"big",needs:why?"off":true,on:press},why||text);}
function unfold(on,...kids){return h("div",{class:"p-unfold"+(on?" p-on":""),...(on?{}:{inert:true})},h("div",null,...kids));}

// ── head and floor ──
function mark(size){return h("span",{class:"p-logo",key:"logo",whole:size},()=>logo(size));}
// `news`: how many answers of other graphs weren't read.
function topHome(name,press,more,news){
  return h("div",{class:"p-top",key:"home"},
    press?h("button",{class:"p-where p-press","aria-label":`그래프 바꾸기, 지금은 ${name}`+(news?`, 다른 그래프에 새 답 ${news}개`:""),on:press},mark(27),h("span",{class:"p-one"},name),icon("down",16,2.4),news>0&&h("span",{class:"p-count p-num",key:"news"},String(news))):h("span",{class:"p-where"},mark(27),h("span",{class:"p-one"},name)),
    h("span",{class:"p-grow"}),moreButton(more));
}
function moreButton(more){return more&&h("button",{class:"p-icon p-press",id:"moreGo",key:"more","aria-label":"더 보기",on:more},icon("more",24,3));}
// A screen that was gone into. `who`: an agent's number, or a face; `sub`: the line under the name;
// `now`: words that are told as they come; `side`: what stands before `⋯`; `quiet`: the screen has a
// heading of its own.
function topInside({who,name,sub,now,side,more,press,key,quiet}){
  const words=[h(quiet?"p":"h1",{class:"p-n p-one",...(quiet?{}:{tabindex:"-1"})},name),h("span",{class:"p-s p-one"},now?null:sub),h("span",{class:"p-s p-one",role:"status"},now||null)];
  return h("div",{class:"p-top p-in",key:key||"in"},h("button",{class:"p-icon p-press",id:"backGo","aria-label":"뒤로",on:back},icon("back",25,2.3)),
    who!=null&&(typeof who==="number"?face(who,36,{state:faceState(nodeOf(who))}):who),
    press?h("button",{class:"p-who p-press",key:"who",on:press},words):h("div",{class:"p-who",key:"who"},words),side,moreButton(more));
}
// `talk`: whom the middle leads to, `null`: nobody. `open(where)`: `home`, `map`, `talk`, `who`.
function dock(at,talk,open){
  const tab=(id,name,text)=>h("button",{class:"p-tab2 p-press",key:id,"data-to":id,"aria-current":at===id?"page":null,on:()=>open(id)},icon(name,23,at===id?2.3:1.9),h("span",null,text));
  return [tab("home","home","홈"),
    talk===null?h("span",{class:"p-grow",key:"nobody"}):h("div",{class:"p-talk",key:"talk"},
      h("button",{class:"p-whom p-press","aria-label":`말할 상대 바꾸기, 지금은 ${nameOf(talk)}`,on:()=>open("who")},faceOf(talk,32,true),icon("down",13,2.6)),
      h("button",{class:"p-say p-press p-one",id:"talkGo",on:()=>open("talk")},`${nameOf(talk)}에게 말하기`)),
    tab("map","graph","그래프")];
}
function buzz(pattern){if(navigator.vibrate)try{navigator.vibrate(pattern);}catch(e){}}

// ── the sheet (3.4) ──
// A step of the history, so that the phone's own back closes it. `render` makes what is in it, and
// again while it is open when something changed; `over` is called once it is closed and the history
// is where it was.
// `stepping`: one was closed here, and the step back is on its way.
const sheet={render:null,over:null,stepping:false};
function openSheet(label,render,over){
  const d=$("sheet"),open=sheet.render!==null,was=sheet.over;
  sheet.render=render;sheet.over=over||null;if(was)was();
  d.setAttribute("aria-label",label);wipe(d);
  if(!open&&!sheet.stepping)pushSheet();
  renderSheet();
  if(open)d.scrollTop=0;else d.showModal();
  d.focus({preventScroll:true});
}
function pushSheet(){history.pushState({...history.state,d:depth()+1,sheet:true},"");}
function renderSheet(){
  if(sheet.render===null)return;
  show($("sheet"),h("button",{class:"p-grab",key:"grab","aria-label":"닫기",on:closeSheet}),h("div",{class:"p-in",key:"in"},sheet.render()));
}
function depth(){return history.state&&history.state.d||0;}
function closeSheet(){
  if(sheet.render===null)return;
  hideSheet();
  if(sheet.stepping)return;
  if(history.state&&history.state.sheet){sheet.stepping=true;history.back();}else sheetOver();
}
// The history is moved by whoever calls this.
function hideSheet(){sheet.render=null;const d=$("sheet");d.style.transform="";if(d.open)d.close();}
function sheetOver(){const over=sheet.over;sheet.over=null;if(over)over();}
// The history moved: whether that was no more than the sheet's own step. Somewhere else, as with the
// address of a code, is the page's to see.
function sheetStep(){
  if(sheet.stepping){
    sheet.stepping=false;
    // Another was opened before the step back was done: it gets one of its own.
    if(sheet.render!==null)pushSheet();else sheetOver();
    return location.hash===routeHash(S.route);
  }
  if(sheet.render!==null){hideSheet();sheetOver();return location.hash===routeHash(S.route);}
  // Forward into one that was closed, or a page opened anew on one.
  if(history.state&&history.state.sheet){sheet.stepping=true;history.back();return true;}
  return false;
}
// Closed by the browser: Esc, or the back of a phone that closes dialogs by itself.
$("sheet").addEventListener("cancel",e=>{if(sheet.render!==null){e.preventDefault();closeSheet();}});
$("sheet").addEventListener("close",()=>{if(!$("sheet").open)closeSheet();});
$("sheet").addEventListener("click",e=>{if(e.target===$("sheet"))closeSheet();});
// Pulled down by its handle; a press on the handle closes it as well.
let pull=null;
$("sheet").addEventListener("pointerdown",e=>{const grab=e.target.closest(".p-grab");if(!grab)return;pull={y:e.clientY,by:0,grab};grab.setPointerCapture(e.pointerId);});
$("sheet").addEventListener("pointermove",e=>{if(!pull)return;pull.by=Math.max(pull.by,Math.abs(e.clientY-pull.y));$("sheet").style.transform=`translateY(${Math.max(0,e.clientY-pull.y)}px)`;});
$("sheet").addEventListener("pointerup",e=>{
  if(!pull)return;
  const {y,by,grab}=pull;pull=null;
  if(e.clientY-y>70){closeSheet();return;}
  $("sheet").style.transform="";
  // The press that ends a short pull means nothing.
  if(by>6)grab.addEventListener("click",c=>{c.stopImmediatePropagation();},{capture:true,once:true});
});
$("sheet").addEventListener("pointercancel",()=>{pull=null;$("sheet").style.transform="";});
// A question before something that can't be taken back: Promise(whether it was pressed). `given`:
// the words that were handed over, `null` while they come; `job`, their title.
function askSheet({title,job,given,text,yes,no}){
  let sure=false,all=false;
  return new Promise(done=>openSheet(title,()=>[h("h2",{key:"title"},title),
    given!==undefined&&h("div",{class:"p-given",key:"given"},job&&h("p",{class:"p-b"},job),
      h("p",{class:"p-by p-whole"+(all?"":" p-cut")},given().text??given().fail??"받는 중…"),
      !all&&given().long&&h("button",{class:"p-all p-press",on:()=>{all=true;renderSheet();}},"모두 보기",icon("down",14,2.4))),
    text&&h("p",{key:"text"},text),
    bigButton(yes,()=>{sure=true;closeSheet();},{bad:true}),
    h("button",{class:"p-plain p-press",key:"no",on:closeSheet},no||"취소")],()=>done(sure)));
}
