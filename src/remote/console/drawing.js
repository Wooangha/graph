// A flowchart of an answer as a picture, on the phone's screens (docs/phone-screens-spec.md 12). The
// backend reads it and says where everything goes (`POST /api/drawing/flow`, the app's own
// `flow_layout.rs`); here it is only drawn. Every word is put in as text, and every number is
// checked before it goes into a shape.
//
// `source`: bytes, as the backend has it. `gap`: around the picture in its card. `kept`: pictures
// the page remembers. `letters`: the smallest a text that turned out too wide gets. `same`: a card that is no more
// wider or narrower than this, as by a scroll bar, keeps its picture.
const FLOW={source:16384,node:13.5,edge:12.5,nodeLine:18,edgeLine:16,letters:10.5,same:24,narrow:.85,least:.8,gap:12,kept:30,atOnce:2,slow:400,again:1000,said:20,zooms:[.5,.75,1,1.25,1.5,2]};

// Whether a `mermaid` block is another of its diagrams: that stays code (`flow::is_other_diagram`).
function flowIsOther(code){
  const lines=code.split(/[\n\r;]/).map(l=>l.trim()).filter(l=>l&&!l.startsWith("%%"));
  const head=l=>/^(flowchart|graph)$/i.test(l.split(/\s/)[0]);
  return lines.length>0&&!head(lines[0])&&!lines.some(l=>head(l)&&/^(TD|TB|LR|BT|RL)$/i.test(l.split(/\s+/)[1]||""));
}

// ── asking for it ──
// `known`: what the backend said, {code, width} and {picture} or {reason}, the last used last.
// `asked`: what it is being asked now. `width`: a card's inside, as it was measured last.
const flows={known:[],asked:new Map(),line:[],busy:0,width:0,shown:new Set()};
function flowSame(a,b){return Math.abs(a-b)<=FLOW.same;}
function flowKnown(code,width){
  const at=flows.known.findIndex(k=>k.code===code&&flowSame(k.width,width));if(at<0)return null;
  const [was]=flows.known.splice(at,1);flows.known.push(was);return was;
}
// Promise({picture}, {reason}: it can't be drawn, {old}: no such thing on this backend, or
// {failed}). Two are asked for at a time, those that are still `wanted`; `null`: it wasn't.
function flowAsk(code,width,wanted){
  const key=width+"\n"+code,was=flowKnown(code,width);
  if(was)return Promise.resolve(was);
  const same=flows.asked.get(key);
  if(same){same.wanted.push(wanted);return same.answer;}
  const ask={wanted:[wanted]},mine=life;
  ask.answer=new Promise(done=>{ask.go=async()=>{
    let said=null;
    if(ask.wanted.some(w=>w()))try{said=await flowCall(code,width);}catch(e){said={failed:true};}
    flows.busy--;flows.asked.delete(key);
    // Of a connection that has ended nothing stays.
    if(said&&(said.picture||said.reason)&&mine===life){flows.known.push(Object.assign(said,{code,width}));flows.known.splice(0,flows.known.length-FLOW.kept);}
    done(said);flowNext();
  };});
  flows.asked.set(key,ask);flows.line.push(ask);flowNext();
  return ask.answer;
}
function flowNext(){while(flows.busy<FLOW.atOnce&&flows.line.length){flows.busy++;flows.line.shift().go();}}
async function flowCall(code,width){
  if(new TextEncoder().encode(code).length>FLOW.source)return {reason:"그림 원문은 16,384바이트까지예요"};
  for(let again=false;;again=true){
    try{
      const picture=flowPicture(await api("POST","/api/drawing/flow",{code,width}));
      return picture?{picture}:{failed:true};
    }catch(e){
      if(e.status===422)return {reason:e.message};
      if(e.status===404||e.status===403&&e.code==="not_allowed")return {old:true};
      if(e.code!=="busy"||again)return {failed:true};
      await new Promise(go=>setTimeout(go,FLOW.again));
    }
  }
}
// The answer if all of it is as it should be, else `null`: numbers, and lines of text.
function flowPicture(p){
  const num=(...all)=>all.every(n=>Number.isFinite(n)&&Math.abs(n)<1e6),list=(a,ok)=>Array.isArray(a)&&a.every(ok);
  const block=b=>!!b&&num(b.x,b.y,b.w,b.h)&&b.w>0&&b.h>0&&list(b.lines,l=>typeof l==="string");
  const edge=e=>!!e&&list(e.points,q=>Array.isArray(q)&&q.length===2&&num(...q))&&e.points.length>1&&(e.text===undefined||block(e.text));
  return p&&num(p.width,p.height)&&p.width>0&&p.height>0&&list(p.nodes,block)&&list(p.edges,edge)?p:null;
}
// Everything of the last connection is forgotten, and what shows it closed.
function dropFlows(){flows.known=[];flows.shown.clear();flows.width=0;flowShut();}

// ── the block in an answer ──
// What a block shows, by what is known of it: `code` the text, `lines` how many it has.
function flowBlock(b,view){
  const box=el("div","flow-slot"),me={box,b,view,said:null,width:0,timer:null,asking:0,fitted:false,seen:false};
  if(!b.closed&&view.writing){box.append(flowNote("순서도를 쓰는 중…"));return box;}
  // Never closed, and nothing more comes: it is no drawing in the app either.
  if(!b.closed){box.append(mdCard(b,"mermaid",view));return box;}
  // One that was here already is there at once, so nothing moves when a conversation is opened again.
  me.said=flowKnown(b.code,flows.width);me.width=me.said?me.said.width:0;
  flowShow(me);flowWatch(me);
  return box;
}
function flowNote(text){const card=el("div","flow");card.append(el("div","flow-note",text));return card;}
function flowShow(me){
  const {b,view,said}=me;me.fitted=false;
  if(said&&said.picture){me.box.replaceChildren(flowCard(me,said.picture));flowFit(me);return;}
  const card=mdCard(b,"mermaid",view,said&&(said.reason||said.failed&&"그림을 받지 못했어요")||(said?null:""));
  if(said&&said.failed)card.append(needs(button("flow-again","다시 시도",()=>{me.said=null;flowPlace(me.box,()=>flowShow(me));flowLook(me,true);})));
  me.box.replaceChildren(card);
}
function flowCard(me,picture){
  const {b,view}=me,card=el("div","flow"),wide=el("div","flow-wide"),foot=el("div","flow-foot"),source=el("div");
  // As wide as the card, but never larger than it is, nor too small to read: then it goes sideways.
  const svg=flowDraw(picture);
  Object.assign(svg.style,{width:"100%",maxWidth:picture.width+"px",minWidth:picture.width*FLOW.least+"px",aspectRatio:`${picture.width} / ${picture.height}`});
  wide.append(svg);
  // An end that goes on is faded.
  const ends=()=>{const left=wide.scrollLeft,more=wide.scrollWidth-wide.clientWidth;wide.classList.toggle("before",left>1);wide.classList.toggle("after",more>1&&left<more-1);};
  wide.addEventListener("scroll",ends,{passive:true});me.ends=ends;
  if(picture.width*FLOW.least>me.width){wide.tabIndex=0;wide.setAttribute("role","group");wide.setAttribute("aria-label","옆으로 밀어 보는 순서도");}
  foot.append(mdToggle(view,"source",["원문 보기","원문 접기"],open=>source.replaceChildren(...(open?[mdCodeBox(b,{...view,key:view.key+"/code"})]:[]))),
    button("more","크게 보기",()=>flowOpen(picture)));
  card.append(wide,foot,source);return card;
}
// Once it is on the page, and has a width: the texts that turned out too wide are made to fit.
function flowFit(me){
  const svg=me.box.querySelector("svg");
  if(!svg||me.fitted||!svg.getBoundingClientRect().width)return;
  me.fitted=true;flowTexts(svg);flowBegin(svg.parentNode,svg,me.said.picture);me.ends();
}

// The first box in the middle of what shows, as far as there is more on its left.
function flowBegin(room,svg,picture){
  const n=picture.nodes[0];if(!n)return;
  const r=svg.getBoundingClientRect();
  room.scrollLeft+=r.left+(n.x+n.w/2)*r.width/picture.width-room.getBoundingClientRect().left-room.clientWidth/2;
}

// ── what is near enough to be drawn ──
// By the box it scrolls in: only there does a margin count.
const flowEyes=new WeakMap();
function flowScroller(e){
  for(let at=e.parentElement;at;at=at.parentElement)if(/auto|scroll/.test(getComputedStyle(at).overflowY))return at;
  return document.scrollingElement;
}
function flowWatch(me){
  flows.shown.add(me);
  // It is put on the page right after it was made.
  requestAnimationFrame(()=>{
    if(!me.box.isConnected){flows.shown.delete(me);return;}
    const box=flowScroller(me.box);
    if(!flowEyes.has(box))flowEyes.set(box,new IntersectionObserver((all,eye)=>{
      for(const {target,isIntersecting} of all){
        const me=[...flows.shown].find(m=>m.box===target);
        if(!me||!target.isConnected){eye.unobserve(target);flows.shown.delete(me);continue;}
        me.seen=isIntersecting;if(isIntersecting)flowLook(me);
      }
    },{root:box,rootMargin:"100% 0px"}));
    flowEyes.get(box).observe(me.box);
  });
}
// Measures the card, and asks for the picture of that width if it hasn't got it.
async function flowLook(me,again){
  const width=Math.floor(me.box.clientWidth-2*FLOW.gap);
  if(width<=0)return;
  flows.width=width;flowFit(me);
  // What failed waits for its button, and what can't be drawn can't be at any width.
  if(!again&&(me.asking===width||me.said&&(flowSame(me.width,width)||!me.said.picture)))return;
  me.asking=width;
  clearTimeout(me.timer);
  // Said only when it takes a while.
  if(!me.said)me.timer=setTimeout(()=>{const note=me.box.querySelector(".unit");if(note&&!me.said)note.textContent="그리는 중…";},FLOW.slow);
  const said=await flowAsk(me.b.code,width,()=>me.box.isConnected&&me.seen);
  if(me.asking!==width)return;
  clearTimeout(me.timer);me.asking=0;
  if(!me.box.isConnected)return;
  // It went out of sight before its turn: when it is near again.
  if(!said){if(me.seen)flowLook(me);return;}
  // A picture for another width is better than none.
  if(!said.picture&&!said.reason&&me.said&&me.said.picture)return;
  me.said=said;me.width=width;
  flowPlace(me.box,()=>flowShow(me));
}
window.addEventListener("resize",()=>{for(const me of [...flows.shown]){if(!me.box.isConnected)flows.shown.delete(me);else if(me.seen)flowLook(me);}});
// Changes `e`, whose height changes with it: what is read stays where it is. That is the end of the
// log as long as it is followed, else what is at the top, or what is below if `e` goes out there.
function flowPlace(e,change){
  const log_=$("log"),inLog=log_.contains(e);
  if(inLog)noteScroll();
  // Laid out anew at another width: `e` is gone.
  if(!e.isConnected){change();return;}
  const box=flowScroller(e),edge=box.getBoundingClientRect().top,was=e.getBoundingClientRect();
  change();
  if(inLog&&log.follow){toBottom();return;}
  const is=e.getBoundingClientRect(),moved=was.top<edge?is.bottom-was.bottom:is.top-was.top;
  if(moved)box.scrollTop+=moved;
  if(inLog&&box===log_){log.top=box.scrollTop;noteReading();}
}

// ── the picture ──
function flowShape(tag,has,...inside){
  const e=document.createElementNS("http://www.w3.org/2000/svg",tag);
  for(const k in has)e.setAttribute(k,String(has[k]));
  e.append(...inside);return e;
}
function flowDraw(p){
  const svg=flowShape("svg",{viewBox:`0 0 ${p.width} ${p.height}`,role:"img"});
  svg.setAttribute("aria-label",flowSaid(p));
  const heads=[];
  for(const e of p.edges){
    svg.append(flowShape("path",{class:"line"+(e.kind==="dotted"?" dotted":""),d:flowPath(e.points)}));
    if(e.kind!=="plain")heads.push(flowHead(e.points));
    if(e.kind==="both")heads.push(flowHead([...e.points].reverse()));
  }
  // An edge runs straight through its own text, and no other does: it stops behind it.
  for(const {text:t} of p.edges)if(t)svg.append(flowShape("rect",{class:"behind",x:t.x-4,y:t.y-2,width:t.w+8,height:t.h+4}),...flowLines(t,FLOW.edge,FLOW.edgeLine,"said",()=>t.w+8));
  svg.append(...heads);
  for(const n of p.nodes){
    const x=n.x+n.w/2,y=n.y+n.h/2,diamond=n.shape==="diamond";
    svg.append(diamond?flowShape("path",{class:"diamond",d:`M${x} ${n.y}L${n.x+n.w} ${y}L${x} ${n.y+n.h}L${n.x} ${y}Z`}):
      flowShape("rect",{class:"box",x:n.x,y:n.y,width:n.w,height:n.h,rx:n.shape==="round"?n.h/2:11}),
      // In a diamond, where the letters are farthest from its middle.
      ...flowLines(n,FLOW.node,FLOW.nodeLine,"name",off=>diamond?n.w*Math.max(.2,1-2*(Math.abs(off)+FLOW.node/2)/n.h):n.w-12));
  }
  return svg;
}
// Lines in the middle of their block. `room(off)`: how wide one may be whose middle is `off` it.
function flowLines(b,size,line,cls,room){
  return b.lines.map((text,i)=>{
    const off=(i-(b.lines.length-1)/2)*line,t=flowShape("text",{class:cls,x:b.x+b.w/2,y:b.y+b.h/2+off+size*.355,"text-anchor":"middle"});
    t.textContent=text;t.flowRoom=room(off);t.flowSize=size;return t;
  });
}
// A line through these points, its corners a little round.
function flowPath(points){
  const last=points.length-1;let d=`M${points[0].join(" ")}`;
  points.forEach(([x,y],i)=>{
    if(!i)return;
    if(i===last){d+=`L${x} ${y}`;return;}
    const to=([a,b])=>{const far=Math.hypot(a-x,b-y)||1,r=Math.min(8,far/2)/far;return `${x+(a-x)*r} ${y+(b-y)*r}`;};
    d+=`L${to(points[i-1])}Q${x} ${y} ${to(points[i+1])}`;
  });
  return d;
}
function flowHead(points){
  const [x,y]=points[points.length-1],from=points.findLast(([a,b])=>a!==x||b!==y)||[x,y-1];
  return flowShape("path",{class:"line",d:"M-7 -4.5L0 0L-7 4.5",transform:`translate(${x} ${y}) rotate(${Math.atan2(y-from[1],x-from[0])*180/Math.PI})`});
}
// The widths were guessed without a font: a line wider than its place is pressed together, then
// made smaller, then cut. The whole of it is in the picture's name and in the source.
function flowTexts(svg){
  for(const t of svg.querySelectorAll("text")){
    const room=t.flowRoom,wide=()=>t.getComputedTextLength(),press=()=>{t.setAttribute("textLength",String(room));t.setAttribute("lengthAdjust","spacingAndGlyphs");};
    const now=wide();
    if(now<=room)continue;
    if(now*FLOW.narrow<=room){press();continue;}
    const size=Math.max(FLOW.letters,Math.floor(t.flowSize*room/now*10)/10);
    t.style.fontSize=size+"px";
    if(wide()<=room)continue;
    if(size>FLOW.letters){press();continue;}
    const letters=flowLetters(t.textContent);
    let some=0,all=letters.length;
    while(some<all){const k=Math.ceil((some+all)/2);t.textContent=letters.slice(0,k).join("").trimEnd()+"…";if(wide()<=room)some=k;else all=k-1;}
    t.textContent=letters.slice(0,some).join("").trimEnd()+"…";
    if(wide()>room)press();
  }
}
function flowLetters(s){return self.Intl&&Intl.Segmenter?[...new Intl.Segmenter("ko").segment(s)].map(g=>g.segment):[...s];}
// What the picture says to who doesn't see it. Its lines are told by where they end.
function flowSaid(p){
  const name=b=>b.lines.join(" ");
  const at=([x,y])=>p.nodes.find(n=>x>=n.x-1.5&&x<=n.x+n.w+1.5&&y>=n.y-1.5&&y<=n.y+n.h+1.5);
  const said=[];
  for(const e of p.edges){
    const from=at(e.points[0]),to=at(e.points[e.points.length-1]);
    if(from&&to)said.push(`${name(from)}에서 ${name(to)}${flowTo(name(to))}${e.text?`: ${name(e.text)}`:""}`);
  }
  if(!p.edges.length)said.push(...p.nodes.map(name));
  const more=said.length-FLOW.said;
  return ["순서도",...said.slice(0,FLOW.said),...(more>0?[`외 ${more}개`]:[])].join(". ")+".";
}
// `로`, or `으로` after a letter or a digit that ends in a consonant other than `ㄹ`.
function flowTo(word){
  if(/[036]$/.test(word))return "으로";
  const c=word.charCodeAt(word.length-1)-0xac00,end=c>=0&&c<11172?c%28:0;
  return end&&end!==8?"으로":"로";
}

// ── all over the screen ──
// A step of the history, so that the phone's own back closes it. `stepping`: it was closed here,
// and the step back is on its way.
const flowBig={box:null,picture:null,zoom:1,stepping:false};
function flowOpen(picture){
  if(!flowBig.box){
    const d=flowBig.box=el("dialog","flow-big");
    d.addEventListener("cancel",e=>{e.preventDefault();flowClose();});
    // Closed by the browser itself.
    d.addEventListener("close",()=>flowClose());
    d.addEventListener("keydown",e=>{const by={"+":1,"=":1,"-":-1}[e.key];if(by)flowZoom(by);});
    document.body.append(d);
  }
  const d=flowBig.box,bar=el("div","flow-bar"),room=el("div","flow-room"),out=button(null,"－",()=>flowZoom(-1)),into=button(null,"＋",()=>flowZoom(1)),shut=button(null,"×",flowClose);
  out.setAttribute("aria-label","작게");into.setAttribute("aria-label","크게");shut.setAttribute("aria-label","닫기");
  const size=el("span","flow-size");size.setAttribute("role","status");
  bar.append(el("b",null,"순서도"),out,size,into,shut);
  const svg=flowDraw(picture);room.append(svg);room.tabIndex=0;
  d.setAttribute("aria-label","순서도 크게 보기");d.tabIndex=-1;d.replaceChildren(bar,room);
  Object.assign(flowBig,{picture,zoom:1,svg,room,out,into,size});
  history.pushState({...history.state,d:(history.state&&history.state.d||0)+1,flow:true},"");
  d.showModal();d.focus({preventScroll:true});
  flowTexts(svg);flowZoom(0);flowBegin(room,svg,picture);
}
// One step more or less, about the middle of what shows.
function flowZoom(by){
  const f=flowBig,at=FLOW.zooms.indexOf(f.zoom)+by;
  if(!f.picture||at<0||at>=FLOW.zooms.length)return;
  const r=f.room,mid=(from,seen,all)=>all>seen?(from+seen/2)/all:.5,x=mid(r.scrollLeft,r.clientWidth,r.scrollWidth),y=mid(r.scrollTop,r.clientHeight,r.scrollHeight);
  f.zoom=FLOW.zooms[at];
  f.svg.setAttribute("width",String(f.picture.width*f.zoom));f.svg.setAttribute("height",String(f.picture.height*f.zoom));
  if(by){r.scrollLeft=x*r.scrollWidth-r.clientWidth/2;r.scrollTop=y*r.scrollHeight-r.clientHeight/2;}
  f.size.textContent=Math.round(f.zoom*100)+"%";
  f.out.disabled=at===0;f.into.disabled=at===FLOW.zooms.length-1;
}
function flowClose(){
  if(!flowBig.picture)return;
  flowShut();
  if(history.state&&history.state.flow){flowBig.stepping=true;history.back();}
}
// The history is moved by whoever calls this.
function flowShut(){
  const d=flowBig.box;if(!flowBig.picture)return;
  Object.assign(flowBig,{picture:null,svg:null,room:null});
  if(d.open)d.close();d.replaceChildren();
}
// Heard before the page's own (`app.js`), which doesn't get to hear of a step that was only this.
window.addEventListener("popstate",e=>{
  if(flowBig.picture){
    flowShut();
    // Somewhere else, as with the address of a code: that is the page's to see.
    if(location.hash!==routeHash(S.route))return;
  }
  else if(flowBig.stepping)flowBig.stepping=false;
  // Forward into one that was closed.
  else if(history.state&&history.state.flow){flowBig.stepping=true;history.back();}
  else return;
  e.stopImmediatePropagation();
});
// The page was opened anew on one.
if(history.state&&history.state.flow){flowBig.stepping=true;history.back();}
