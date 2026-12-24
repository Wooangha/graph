// The graph as a phone shows it (phone screens spec 10): faces where `mapPlaces` puts them, the
// lines between them, and under it who does what. `map` is what `GET …/map` said, asked for again
// only when `brief` names another `rev`. `view`: where everything is, worked out again only for
// another `rev`, width or name (`key`), so that no work moves anything. `pick`: the place chosen, or
// an agent in it; `rest`: those at rest in the order they had when they were unfolded; `kept`: the
// archived are unfolded.
function emptyPlan(){return {map:null,failed:false,key:null,view:null,pick:null,rest:null,kept:false};}
let plan=emptyPlan();
function mapShown(){return S.phone&&S.route.screen==="map"&&!S.closed;}
// A failure here is the map's own: the screen still has its cards, and the next look tries again.
async function lookAtMap(){
  if(plan.map&&plan.map.rev===S.brief.map)return;
  const mine=plan;
  try{const j=await api("GET",graphPath(S.route.graph,"map"));if(mine===plan){plan.map=j;plan.failed=false;}}
  catch(e){if(e.kind==="auth")throw e;if(mine===plan)plan.failed=true;}
}
// How wide what is in the page may be, also before it shows.
function pageRoom(){
  const box=$("page"),was=box.hidden;
  box.hidden=false;
  const all=box.clientWidth||390,s=typeof getComputedStyle==="function"?getComputedStyle(box):null,side=s?parseFloat(s.paddingLeft)+parseFloat(s.paddingRight):32;
  box.hidden=was;
  return {all,inner:all-side};
}
// How much larger than ours the phone shows words: its own setting for them.
function letterSize(){
  const e=el("span","p-name","가"),box=$("screen");
  e.style.position="absolute";e.style.visibility="hidden";box.append(e);
  const high=e.offsetHeight||17;e.remove();
  return Math.max(1,Math.round((high-2)/1.5)/10);
}
// Lying on its side a phone has the picture beside the cards.
function lying(){return innerHeight<=500&&innerWidth>=600;}
function mapView(here){
  const beside=lying(),room=pageRoom(),letters=plan.letters=letterSize(),width=Math.min(520,beside?Math.floor((room.inner-16)/2)+16:room.all);
  const key=JSON.stringify([plan.map.rev,width,beside,letters,here.map(n=>[n.id,n.name])]);
  if(plan.key!==key){
    plan.key=key;
    // The head and the floor are 46 and 52 high then.
    plan.view=mapPlaces(plan.map,here.map(n=>n.id),width,(unit,folded)=>placeName(unit,nameOf,folded),beside?innerHeight-104:undefined,letters);
  }
  return plan.view;
}

// ── the screen ──
function mapPage(b){
  const here=b.nodes.filter(n=>!n.archived),head=h("h1",{class:"p-unseen",key:"head",tabindex:"-1"},"그래프");
  if(!here.length)return [greet("에이전트가 없어요","PC의 Wovi에서 추가하면 여기에 보여요"),keptOnes(b)];
  if(!plan.map)return [head,h("div",{class:"p-wait",key:"none"},h("p",null,plan.failed?"그래프를 받지 못했어요":"불러오는 중…"),plan.failed&&h("button",{class:"p-again p-press",on:()=>kick()},"다시 시도")),calmCards(b)];
  const p=mapView(here);
  if(plan.pick!==null)plan.pick=p.at.get(plan.pick)??null;
  const picture=p.spots.length>0&&mapPicture(p,b),grid=p.apart.length>0&&[p.kind!=="none"&&title("따로 있는 에이전트"),h("div",{class:"p-apart",key:"apart",css:{"--n":p.width<=340?3:4}},p.apart.map(id=>placeButton(p,{id,folded:[]})))];
  return [head,h("div",{class:"p-graph"+(lying()?" p-beside":""),key:"graph"},
    // A press beside the faces lets go.
    h("div",{key:"picture",on:e=>{if(plan.pick!==null&&!e.target.closest("button"))unpick();}},picture,grid),
    h("div",{class:"p-side",key:"side"},plan.pick===null?calmCards(b):pickedCard(p)))];
}
function mapPicture(p,b){
  const lit=mapLinks(p,b),pick=plan.pick,on=new Set(lit.flatMap(l=>[`${l.a} ${l.b}`,`${l.b} ${l.a}`])),mid=new Set(p.spots.filter(s=>s.mid).map(s=>s.id));
  const how=(a,b)=>pick===null?"":a===pick||b===pick?" p-sel":" p-dim";
  const lines=p.links.map(([a,b])=>s("path",{key:`${a} ${b}`,class:"p-ln"+(on.has(`${a} ${b}`)?" p-hot":p.kind==="star"&&!mid.has(a)&&!mid.has(b)?" p-far":"")+how(a,b),d:wayPath(linkWay(p,a,b))}));
  const tips=lit.map(l=>{const at=wayPoint(linkWay(p,l.a,l.b),.55);return s("path",{key:`tip ${l.a} ${l.b}`,class:"p-tip"+how(l.a,l.b),d:"M-6-7L4 0L-6 7",transform:`translate(${at.x} ${at.y}) rotate(${at.turn})`});});
  // Two on a line while there are few, so that the cards below have some left.
  const runs=pick===null?lit.filter(l=>l.runs):[],drops=runs.flatMap((l,i)=>(runs.length>2?[.4]:[.4,1.5]).map(k=>[l,k+i*.6])).filter(()=>beads.room-->0);
  return h("div",{class:"p-map"+(p.kind==="rows"?" p-rows":""),key:"map",css:{"--w":p.width+"px",height:p.height+"px"}},
    s("svg",{class:"p-lines",key:"lines",viewBox:`0 0 ${p.width} ${p.height}`,width:p.width,height:p.height,"aria-hidden":"true"},lines,tips),
    drops.map(([l,k])=>h("i",{class:"p-bead",key:`bead ${l.a} ${l.b} ${k}`,"aria-hidden":"true",css:{"offset-path":`path("${wayPath(linkWay(p,l.a,l.b))}")`,"animation-delay":`${-k}s`}})),
    p.spots.map(s=>placeButton(p,s)));
}
// Whom a place shows: who asks, then who failed, who works, who is held up, else its first.
const PLACE_SAYS=["질문이 있어요","오류","일하는 중","한도 대기","쉬는 중"];
function urgency(n){return !n?4:n.waiting_for_user?0:{error:1,run:2,held:3}[faceState(n)]??4;}
function placeButton(p,at){
  const ids=p.units.get(at.id).members.concat(at.folded),who=ids.reduce((a,b)=>urgency(nodeOf(b))<urgency(nodeOf(a))?b:a),n=nodeOf(who),how=urgency(n);
  const name=placeName(p.units.get(at.id),nameOf,at.folded.length),again=how===3&&!n.limited,word=how===1?"오류":again?"재시도":how===3?"한도":null,pick=plan.pick;
  const parts=word||p.units.get(at.id).members.length+at.folded.length<2?null:nameParts(name,plan.letters);
  const dim=pick!==null&&pick!==at.id&&!p.near.get(pick).has(at.id);
  return h("button",{class:"p-spot p-press"+(how<4||at.mid?"":" p-calm")+(dim?" p-dim":""),key:"at "+at.id,"data-at":at.id,"aria-pressed":String(pick===at.id),"aria-label":`${name}, ${again?"곧 다시 시도":PLACE_SAYS[how]}`,on:()=>pickPlace(at.id),
      ...(at.x==null?{}:{css:{left:px(at.x)+"px",top:px(at.y-(at.mid?MAP.mid:MAP.face)/2-8)+"px"}})},
    h("span",{class:"p-faces"+(ids.length>1?" p-pack":"")},face(who,at.mid?MAP.mid:MAP.face,{state:faceState(n),asks:how===0})),
    h("span",{class:"p-name",css:at.room?{"max-width":at.room+"px"}:{}},parts?[h("span",{key:"name",class:"p-one"},parts[0]),h("span",{key:"many",class:"p-none"},parts[1])]:h("span",{class:word?"p-one":"p-two",whole:name},()=>nameWords(name)),word&&h("b",{class:how===1?"p-bad":"p-warn"},word)));
}
// A name may go on in the next line after what joins its parts, not only after a space.
function nameWords(name){return name.match(/[^-_./]*[-_./]|[^-_./]+/g).flatMap((part,i)=>i?[el("wbr"),part]:[part]);}

// ── choosing ──
function pickPlace(id){
  plan.pick=plan.pick===id?null:id;buzz(8);render();
  if(plan.pick!==null)showPicked();
}
function unpick(){
  const at=$("page").querySelector(`[data-at="${plan.pick}"]`);
  plan.pick=null;render();
  if(at)at.focus({preventScroll:true});
}
function glide(){return matchMedia("(prefers-reduced-motion:reduce)").matches?"auto":"smooth";}
// Under a high picture the card may be out of sight: as much of it comes up as leaves what was
// chosen there.
function showPicked(){
  const box=$("page"),card=box.querySelector(".p-picked"),at=box.querySelector(`[data-at="${plan.pick}"]`);
  if(!card||!at)return;
  const view=box.getBoundingClientRect(),c=card.getBoundingClientRect(),by=Math.min(c.top+Math.min(c.height,170)+12-view.bottom,at.getBoundingClientRect().top-view.top-8);
  if(by>0)box.scrollBy({top:by,behavior:glide()});
}
// From a chat: the graph with this agent's place chosen.
function showOnMap(agent){
  go({screen:"map",graph:S.route.graph,agent:null});plan.pick=agent;render();
  const at=$("page").querySelector('[aria-pressed="true"]');
  if(at)at.scrollIntoView({block:"nearest"});
  showPicked();
}

// ── under the picture ──
function toAgent(n){return ()=>openAgent(S.route.graph,n.id);}
function pickedCard(p){
  const id=plan.pick,unit=p.units.get(id),spot=p.spots.find(s=>s.id===id),folded=spot?spot.folded:[],name=placeName(unit,nameOf,folded.length);
  // By their names alone, and none that is in this place itself.
  const called=ids=>[...new Set(ids)].filter(x=>x!==id&&p.units.has(x)&&!folded.includes(x)).sort((a,b)=>a-b).map(x=>placeName({...p.units.get(x),members:[x]},nameOf)).join(" · ");
  const from=called(plan.map.edges.filter(e=>e[1]===id).map(e=>e[0])),to=called(plan.map.edges.filter(e=>e[0]===id).map(e=>e[1]));
  return h("section",{class:"p-card p-picked",key:"pick "+id,"aria-label":name},
    h("div",{class:"p-headline"},h("h2",{class:"p-grow p-one"},name),h("button",{class:"p-icon p-press","aria-label":"닫기",on:unpick},icon("close",20,2.2))),
    unit.members.concat(folded).map(nodeOf).filter(Boolean).map(n=>personRow(n,toAgent(n),{said:waitsWords(n)})),
    h("p",{class:"p-by p-ways"},from&&h("span",null,`일을 받는 곳  ${from}`),to&&h("span",null,`일을 맡기는 곳  ${to}`),!from&&!to&&h("span",null,"이어진 곳이 없어요")));
}
// Given work of its own, which others are at.
function waitsWords(n){return faceState(n)===null&&n.asks==null&&(S.brief.jobs||[]).some(j=>j.to===n.id&&j.end==null)?stateLine(n,S.brief.jobs,pcNow()):null;}
function foldRow(n){return personRow(n,toAgent(n),{said:waitsWords(n)});}
function fold(key,text,on,press){return h("button",{class:"p-rest p-press",key,"aria-expanded":String(on),on:()=>{press();render();}},h("span",{class:"p-grow"},text),icon(on?"less":"down",18,2.2));}
// The only place where the archived ones are (8.8), also when there is nobody else.
function keptOnes(b){
  const kept=b.nodes.filter(n=>n.archived);
  return kept.length>0&&[fold("kept",`보관한 에이전트 ${kept.length}명`,plan.kept,()=>{plan.kept=!plan.kept;}),h("div",{key:"the archived"},unfold(plan.kept,plan.kept&&kept.map(foldRow)))];
}
function calmCards(b){
  const now=workNow(b,pcNow(),true),last=repliesHere()[0],rest=b.nodes.filter(n=>!n.archived&&urgency(n)===4);
  const lately=list=>[...list].sort((a,b)=>(b.line_ms||0)-(a.line_ms||0)||a.id-b.id).map(n=>n.id);
  const seats=plan.rest&&new Map(plan.rest.map((id,i)=>[id,i])),seat=n=>seats.get(n.id)??Infinity;
  return [now.cards.map(workCard),now.other&&workCard(now.other),
    !now.cards.length&&!now.other&&last&&h("section",{class:"p-card p-list",key:"last"},replyRow(last)),
    rest.length>0&&[fold("rest",`쉬는 에이전트 ${rest.length}명`,!!plan.rest,()=>{plan.rest=plan.rest?null:lately(rest);}),h("div",{key:"those at rest"},unfold(!!plan.rest,plan.rest&&[...rest].sort((a,b)=>{const x=seat(a),y=seat(b);return x===y?a.id-b.id:x-y;}).map(foldRow)))],
    keptOnes(b)];
}
