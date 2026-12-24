// The graph as a phone shows it (mobile spec 11.2): laid out again for its width, top to bottom.
// `map` is what `GET …/map` said, asked for again only when `brief` names another `rev`. The boxes
// are made once for a layout, and a change of state is written into them: nothing moves, and what
// a finger or the keyboard is on stays there. `pick`: the box chosen, and the agent in it (`null`:
// the group's head).
function emptyPlan(){return {map:null,failed:false,pick:null,drawn:null,layout:null,rows:new Map(),boxes:new Map(),lines:[],panel:null};}
let plan=emptyPlan();
function mapShown(){return S.phone&&S.route.screen==="agents"&&S.route.graph!==null&&S.sub==="map"&&!S.closed;}
// A failure here is the map's own: the screen still has its states, and the next look tries again.
async function lookAtMap(){
  if(plan.map&&plan.map.rev===S.brief.map)return;
  const mine=plan;
  try{const j=await api("GET",graphPath(S.route.graph,"map"));if(mine===plan){plan.map=j;plan.failed=false;}}
  catch(e){if(e.kind==="auth")throw e;if(mine===plan)plan.failed=true;}
}
function svg(tag,cls,look){const e=document.createElementNS("http://www.w3.org/2000/svg",tag);e.setAttribute("class",cls);for(const k in look)e.setAttribute(k,look[k]);return e;}
function setText(e,text){if(e.textContent!==text)e.textContent=text;}
function renderMap(){
  if(!mapShown())return;
  const b=S.brief,box=$("mapBox"),here=new Set(b?b.nodes.filter(n=>!n.archived).map(n=>n.id):[]);
  band($("mapBand"),b&&b.paused?{text:"그래프가 멈춰 있어요",button:"이어서 진행"}:null,goOn);
  const none=b&&!here.size?"에이전트가 없어요":!b||!plan.map&&!plan.failed?"받는 중…":plan.map?null:"그래프를 받지 못했어요";
  if(none!==null){
    if(plan.drawn!==none){
      const said=el("div","empty");said.append(el("div",null,none));
      if(plan.failed&&!plan.map&&here.size)said.append(button(null,"다시 시도",()=>kick()));
      plan.drawn=none;plan.layout=null;box.style.height="";box.replaceChildren(said);
    }
    plan.pick=null;renderPanel();return;
  }
  const width=box.clientWidth;
  if(!width)return;
  const turned=!!plan.layout&&plan.layout.width!==width,key=JSON.stringify([plan.map.rev,width,[...here].sort((x,y)=>x-y)]);
  if(plan.drawn!==key){plan.drawn=key;drawMap(mapLayout(plan.map,width,here));}
  const by=new Map(b.nodes.map(n=>[n.id,n]));
  keepPick();writeRows(by);markMap(b.live||[]);renderPanel();
  // Turned around: what is chosen shows again, once `fitKeyboard` has set the new height.
  if(turned)requestAnimationFrame(reveal);
}
function drawMap(layout){
  const box=$("mapBox"),held=box.contains(document.activeElement)?document.activeElement.dataset.row:null;
  plan.layout=layout;plan.rows=new Map();plan.boxes=new Map();
  const lines=svg("svg","lines",{width:layout.width,height:layout.height,"aria-hidden":"true"});
  plan.lines=layout.edges.map(e=>{const g=svg("g","edge",{});g.append(svg("path","line",{d:e.line}),svg("path","tip",{d:e.heads}));lines.append(g);return {edge:e,g};});
  box.style.height=layout.height+"px";box.replaceChildren(lines);
  if(layout.title!==null){const t=el("h2",null,"연결 없음");t.style.top=layout.title+"px";box.append(t);}
  for(const b of layout.boxes){
    const card=el("div","mbox");
    for(const k of ["left","top","width","height"])card.style[k]={left:b.x,top:b.y,width:b.w,height:b.h}[k]+"px";
    if(b.name!==null){
      const head=button("mhead",`${b.name} · ${b.members.length}명`,()=>pick(b.id,null));
      head.dataset.row="g"+b.id;head.setAttribute("aria-label",`${b.name} 그룹, ${b.members.length}명`);
      plan.rows.set(head.dataset.row,{row:head,box:b,agent:null});card.append(head);
    }
    for(const id of b.members){
      const row=button("mrow",null,()=>pick(b.id,id)),top=el("span","top"),name=el("span","name"),state=el("span"),now=el("span","now");
      top.append(name,state);row.append(top,now);row.dataset.row="a"+id;
      plan.rows.set(row.dataset.row,{row,box:b,agent:id,name,state,now});card.append(row);
    }
    plan.boxes.set(b.id,card);box.append(card);
  }
  if(held&&plan.rows.has(held))plan.rows.get(held).row.focus({preventScroll:true});
}
// The row the pick is on, its agent possibly in another box by now; one that is gone is let go.
function rowOf(p){return p&&plan.rows.get(p.agent===null?"g"+p.box:"a"+p.agent)||null;}
function keepPick(){const r=rowOf(plan.pick);plan.pick=r?{box:r.box.id,agent:r.agent}:null;}
function writeRows(by){
  for(const [id,card] of plan.boxes){
    const members=plan.layout.boxes.find(b=>b.id===id).members;
    card.classList.toggle("running",members.some(m=>by.get(m).status==="running"));
  }
  for(const r of plan.rows.values()){
    const on=!!plan.pick&&plan.pick.box===r.box.id&&plan.pick.agent===r.agent;
    r.row.setAttribute("aria-pressed",String(on));
    if(r.agent===null)continue;
    const n=by.get(r.agent),[cls,text]=agentBadge(n),now=n.status==="running"&&doingOf(n)||"";
    setText(r.name,(r.box.leader===r.agent?"★ ":"")+n.name);setText(r.state,text);r.state.className="st "+cls;
    setText(r.now,now);r.now.hidden=!now;
    r.row.setAttribute("aria-label",[n.name,text,r.box.name!==null?r.box.name+" 그룹":null].filter(Boolean).join(", "));
  }
}
// What is chosen, what it is joined to, and the edges with a request that is open.
function markMap(live){
  const at=plan.pick?plan.pick.box:null,near=new Set([at]),lit=new Set(live.map(([a,b])=>a+" "+b));
  for(const {edge:e} of plan.lines)if(e.from===at||e.to===at)near.add(e.from).add(e.to);
  for(const [id,card] of plan.boxes){card.classList.toggle("sel",id===at);card.classList.toggle("dim",at!==null&&!near.has(id));}
  for(const {edge:e,g} of plan.lines){
    const own=e.from===at||e.to===at,busy=lit.has(e.from+" "+e.to)||e.two&&lit.has(e.to+" "+e.from);
    g.setAttribute("class","edge"+(own?" on":at!==null?" dim":"")+(busy?" live":""));
  }
}

// ── the panel of what is chosen ──
function pick(box,agent){plan.pick={box,agent};renderMap();reveal();}
function unpick(){
  const r=rowOf(plan.pick);if(!r)return;
  plan.pick=null;renderMap();r.row.focus({preventScroll:true});
}
// The chosen box in full where there is room, else its row.
function reveal(){
  const r=rowOf(plan.pick),view=$("mapScroll");if(!r)return;
  const room=view.clientHeight,edge=8,at=r.agent===null?0:(r.box.name===null?0:MAP.head)+r.box.members.indexOf(r.agent)*MAP.agent;
  const whole=r.box.h+2*edge<=room,top=whole?r.box.y:r.box.y+at,bottom=whole?top+r.box.h:top+(r.agent===null?MAP.head:MAP.agent);
  if(top-edge<view.scrollTop)view.scrollTop=top-edge;
  else if(bottom+edge>view.scrollTop+room)view.scrollTop=bottom+edge-room;
}
function renderPanel(){
  const box=$("mapPanel"),p=plan.pick,r=rowOf(p);
  box.hidden=!r;
  if(!r){plan.panel=null;if(box.childNodes.length)box.replaceChildren();return;}
  const by=new Map(S.brief.nodes.map(n=>[n.id,n])),n=p.agent===null?null:by.get(p.agent);
  const called=id=>{const b=plan.layout.boxes.find(b=>b.id===id);return b.name!==null?b.name:by.get(id).name;};
  const out=[],into=[];
  for(const {edge:e} of plan.lines){
    if(e.from===p.box||e.two&&e.to===p.box)out.push(e.from===p.box?e.to:e.from);
    if(e.to===p.box||e.two&&e.from===p.box)into.push(e.to===p.box?e.from:e.to);
  }
  const names=ids=>ids.map(id=>[id,called(id)]);
  const members=n?[]:r.box.members.map(id=>[id,by.get(id).name]);
  const key=JSON.stringify([S.route.graph,p,n?n.name:null,r.box.name,members,names(out),names(into)]);
  if(!plan.panel||plan.panel.key!==key){
    const held=box.contains(document.activeElement),state=el("span"),sub=el("p","sub"),line=el("p","line");
    const x=button("x","×",unpick);x.setAttribute("aria-label","닫기");
    const head=el("div","hd");head.append(el("b",null,n?n.name:r.box.name),state,el("span","spacer"),x);
    box.replaceChildren(head,sub,line);
    // A name leads to its box: to the agent, or to the group's head.
    const go=id=>{pick(id,plan.layout.boxes.find(b=>b.id===id).name!==null?null:id);rowOf(plan.pick).row.focus({preventScroll:true});};
    const list=(what,ids)=>{if(!ids.length)return;const d=el("div","to");d.append(el("span","lbl",what),...names(ids).map(([id,name])=>button("chip",name,()=>go(id))));box.append(d);};
    list("보내는 곳",out);list("받는 곳",into);
    if(!out.length&&!into.length)box.append(el("p","sub","연결된 곳이 없어요"));
    if(n)box.append(button("primary","채팅 열기",()=>openAgent(S.route.graph,n.id)));
    else{const d=el("div","to");d.append(el("span","lbl","멤버"),...members.map(([id,name])=>button("chip",name,()=>{pick(p.box,id);rowOf(plan.pick).row.focus({preventScroll:true});})));box.append(d);}
    box.setAttribute("aria-label",n?n.name:r.box.name+" 그룹");
    plan.panel={key,state,sub,line};box.scrollTop=0;
    if(held&&!box.contains(document.activeElement)&&document.activeElement!==r.row)x.focus({preventScroll:true});
  }
  const {state,sub,line}=plan.panel,said=n?agentLine(n):null;
  const [cls,text]=n?agentBadge(n):["",`${r.box.members.length}명`];
  setText(state,text);state.className="st "+cls;
  setText(sub,n?[n.runtime_label,r.box.name!==null?r.box.name+" 그룹":null].filter(Boolean).join(" · "):"그룹");
  setText(line,said||"");line.hidden=!said;
}
$("mapScroll").onclick=e=>{if(plan.pick&&!(e.target.closest&&e.target.closest("button")))unpick();};
document.addEventListener("keydown",e=>{if(e.key==="Escape"&&plan.pick&&mapShown()&&!$("sheet").open&&!$("confirm").open)unpick();});
