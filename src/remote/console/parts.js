// The parts the phone's screens are made of (phone screens spec 3). A screen is written as what it
// should be (`h`), and `morph` turns what is there into that: only what differs is touched, so that
// a finger, a selection, the focus and what moves stay as they are.

// ── making and changing ──
// An element: `props` are its attributes, and `on` (a press), `css`, `key` (whose it is among its
// neighbours), `needs` (it asks the backend: `true`, or `"off"` for a reason of its own), `live`
// (words that change with the time), `swap` (new words come in moving), `whole` (what is in it is
// made by the function given, and again only when this changes). Words go in as text only.
function h(tag,props,...kids){return dress(document.createElement(tag),tag,props,kids);}
function s(tag,props,...kids){return dress(document.createElementNS("http://www.w3.org/2000/svg",tag),tag,props,kids);}
const NOT_ATTR={on:1,css:1,key:1,needs:1,live:1,swap:1,whole:1};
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
  up:"M12 19V6M6 11.5L12 5.5l6 6",plus:"M12 5v14M5 12h14",down:"M6 9l6 6 6-6",next:"M9 5l7 7-7 7",check:"M5 12.5l4.5 4.5L19 7.5",close:"M6 6l12 12M18 6L6 18"};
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
    h("b",null,gone?"–":letters),ring,asks&&h("i",{class:"p-tag"},"질문"));
}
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
    const below=rows.slice(i+1),color=over?"done":held?"held":runs?"live":"idle",next=below.some(x=>x.end==null)?"live":"done";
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
// `r`: {key, who, name, text, when, ask, fresh, on}: an answer, with what was asked.
function answerRow(r){
  return h("button",{class:"p-item p-press",key:r.key,on:r.on},face(r.who,38),
    h("span",{class:"p-grow"},h("span",{class:"p-said p-two"+(r.fresh?" p-b":"")},r.text),h("span",{class:"p-by p-one"},`${r.name} · `,h("span",{live:r.when}),r.ask&&` · “${r.ask}”`)),
    r.fresh&&h("i",{class:"p-news",role:"img","aria-label":"새 답"}));
}
// An agent in a list: its last words, or what it does.
function personRow(n,on){
  const state=faceState(n),held=heldWords(n,pcNow()),said=n.asks!=null?`질문: ${n.asks}`:held||(state==="run"?doing(n):n.last)||n.runtime_label;
  return h("button",{class:"p-pal p-press",key:n.id,on},faceOf(n.id,38),
    h("span",{class:"p-grow"},h("span",{class:"p-b p-one"},n.name),h("span",{class:"p-by p-one"+(n.asks!=null||state==="held"?" p-warn":state==="error"?" p-bad":""),swap:state==="run"},said)),
    n.line_ms!=null&&state!=="run"&&h("span",{class:"p-by p-none",live:()=>pastWords(n.line_ms,pcNow())}),icon("next",15,2.2));
}
// One of a question's choices: a pill.
function pill(text,on,best,press){return h("button",{class:"p-pill p-press",key:text,"aria-pressed":String(on),on:press},h("span",null,text),best&&h("span",{class:"p-best"},"추천"));}
// The one thing to do on a screen. `why`: what is missing until it can be done.
function bigButton(text,press,{why,bad,key}={}){return h("button",{class:"p-big"+(bad?" p-bad":""),key:key||"big",needs:why?"off":true,on:press},why||text);}
function unfold(on,...kids){return h("div",{class:"p-unfold"+(on?" p-on":""),...(on?{}:{inert:true})},h("div",null,...kids));}

// ── head and floor ──
function topHome(name,press,more){
  return h("div",{class:"p-top",key:"home"},h("button",{class:"p-where p-press","aria-label":`그래프 바꾸기, 지금은 ${name}`,on:press},logo(27),h("span",{class:"p-one"},name),icon("down",16,2.4)),h("span",{class:"p-grow"}),moreButton(more));
}
function moreButton(more){return more&&h("button",{class:"p-icon p-press",id:"moreGo",key:"more","aria-label":"더 보기",on:more},icon("more",24,3));}
// `who`: an agent's number; `sub`: the line under the name.
function topInside({who,name,sub,more,key}){
  return h("div",{class:"p-top p-in",key:key||"in"},h("button",{class:"p-icon p-press",id:"backGo","aria-label":"뒤로",on:back},icon("back",25,2.3)),who!=null&&faceOf(who,36),
    h("div",{class:"p-who"},h("h1",{class:"p-n p-one"},name),sub&&h("div",{class:"p-s p-one",role:"status"},sub)),moreButton(more));
}
// `talk`: whom the middle leads to; `null`: nobody yet.
function dock(at,talk,open){
  const tab=(id,name,text)=>h("button",{class:"p-tab2 p-press",key:id,"data-to":id,"aria-current":at===id?"page":null,on:()=>open(id)},icon(name,23,at===id?2.3:1.9),h("span",null,text));
  return [tab("home","home","홈"),h("button",{class:"p-talk p-press",key:"talk",disabled:talk===null,on:()=>open("talk")},talk!==null&&face(talk,34),h("span",{class:"p-one"},talk===null?"에이전트가 없어요":`${nameOf(talk)}에게 말하기`)),tab("map","graph","그래프")];
}
function buzz(pattern){if(navigator.vibrate)try{navigator.vibrate(pattern);}catch(e){}}

// ── the sheet (3.4) ──
// A step of the history, so that the phone's own back closes it. `render` makes what is in it, and
// again while it is open when something changed.
const sheet={render:null,left:false};
function openSheet(label,render){
  const d=$("sheet"),open=sheet.render!==null;
  sheet.render=render;
  d.setAttribute("aria-label",label);
  if(open){d.made=null;renderSheet();d.scrollTop=0;return;}
  sheet.left=false;history.pushState({...history.state,d:depth()+1,sheet:true},"");
  d.made=null;renderSheet();d.showModal();
  const first=d.querySelector(".p-in button:not(:disabled)");if(first)first.focus({preventScroll:true});
}
function renderSheet(){
  if(!sheet.render)return;
  show($("sheet"),h("button",{class:"p-grab","aria-label":"닫기",on:()=>closeSheet()}),h("div",{class:"p-in"},sheet.render()));
}
function depth(){return history.state&&history.state.d||0;}
// `stay`: the history has moved already, or is about to.
function closeSheet(stay){
  if(sheet.render===null)return;
  sheet.render=null;sheet.left=true;
  const d=$("sheet");d.style.transform="";if(d.open)d.close();
  if(!stay&&history.state&&history.state.sheet)history.back();
}
