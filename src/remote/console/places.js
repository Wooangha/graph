// Where everything is on the graph's screen (phone screens spec 10) and in the course of an answer
// (11). Like `work.js` without the page, so that `node` tests it. Nothing about an agent's state is
// known here but in `mapLinks`: no change of it moves anything.

// ── the graph (10.1 to 10.3) ──
// The widths of the letters are a guess, a little too wide: a name isn't measured.
const MAP={face:42,mid:60,least:72,label:88,line:15,side:8,low:200,high:600,around:14,step:108};
function nameWidth(text){return seenLetters(text).reduce((w,c)=>w+(/[\u1100-\uFFDC]/.test(c)?.95:.58)*12.5,12);}
// Of a place: `이름`, or `이름 N명` with those folded into it.
function placeName(unit,nameOf,folded=0){
  const n=unit.members.length+folded,name=unit.name===null?nameOf(unit.id):unit.name;
  return n>1?`${name} ${n}명`:name;
}
// The two parts of it, one under the other, where larger `letters` leave no room for both: how many
// there are is what a name that is cut would lose. Else null.
function nameParts(name,letters){
  const many=letters>1.15&&letters*nameWidth(name)>MAP.label&&name.match(/^(.*) (\d+명)$/s);
  return many?[many[1],many[2]]:null;
}
// A place is a group, or an agent in none; `here`: the numbers of the agents that aren't archived.
// {units: Map(id → {id, name (of a group), members}), links: [[a, b]] with one for both ways, near:
// Map(id → Set), into: those that are given work}.
function mapUnits(map,here){
  const alive=new Set(here),grouped=new Set(map.groups.flatMap(g=>g.members)),units=new Map();
  for(const g of map.groups){const members=g.members.filter(id=>alive.has(id));if(members.length)units.set(g.id,{id:g.id,name:g.name,members});}
  for(const id of alive)if(!grouped.has(id))units.set(id,{id,name:null,members:[id]});
  const near=boxLinks(map,alive),links=[];
  for(const [a,of] of near)for(const b of of)if(a<b)links.push([a,b]);
  return {units,near,links:links.sort((a,b)=>a[0]-b[0]||a[1]-b[1]),into:new Set(map.edges.filter(([a,b])=>a!==b&&near.has(a)&&near.has(b)).map(e=>e[1]))};
}
// `kind`: `one`, `none` (nobody is joined to anybody), `star` (one in the middle), `ring`, `rows`
// (from top to bottom). `spots`: [{id, x, y, mid, room, folded}] in the order of `Tab`, of which
// `room` is how wide its name may be; `apart`: the places under the picture, in columns; `at`:
// Map(agent or place → the place it is shown at). `names(unit, folded)`: what stands under a place;
// `letters`: how much larger than ours the phone shows words.
function mapPlaces(map,here,width,names,height=MAP.high,letters=1){
  const u=mapUnits(map,here),{near}=u,ids=[...u.units.keys()].sort((a,b)=>a-b);
  const seen=new Set(),parts=[];
  for(const id of ids){
    if(seen.has(id))continue;
    const part=[id];seen.add(id);
    for(const at of part)for(const n of near.get(at))if(!seen.has(n)){seen.add(n);part.push(n);}
    parts.push(part.sort((a,b)=>a-b));
  }
  // The largest that hangs together is the picture.
  parts.sort((a,b)=>b.length-a.length||a[0]-b[0]);
  const main=parts.length&&(parts[0].length>1||ids.length===1)?parts[0]:[],folded=new Map();
  const mid=middleOf(near,u.into,main),apart=parts.filter(p=>p!==main).flat();
  for(const id of main){
    if(id===mid)continue;
    const ends=[...near.get(id)].filter(n=>u.units.get(n).name===null&&near.get(n).size===1).sort((a,b)=>a-b);
    if(ends.length>=3)folded.set(id,ends);
  }
  const gone=new Set([...folded.values()].flat()),shown=main.filter(id=>!gone.has(id));
  const at=new Map();
  for(const id of [...shown,...apart])for(const m of [id,...u.units.get(id).members,...(folded.get(id)||[])])at.set(m,id);
  const wide=new Map(shown.map(id=>[id,letters*nameWidth(names(u.units.get(id),(folded.get(id)||[]).length))]));
  const room=id=>Math.max(MAP.least,Math.min(MAP.label,wide.get(id))),under=id=>MAP.line*(letters*(wide.get(id)>MAP.label?2:1)-1);
  const spot=(id,x,y,more)=>({id,x,y,mid:false,room:room(id),folded:folded.get(id)||[],...more});
  const all={...u,width,at,apart,links:u.links.filter(([a,b])=>shown.includes(a)&&shown.includes(b)),middle:null};
  if(!shown.length)return {...all,kind:"none",height:0,spots:[]};
  if(shown.length===1)return {...all,kind:"one",height:168,spots:[spot(mid,width/2,72,{mid:true})]};

  const around=shown.filter(id=>id!==mid),joined=around.filter(id=>near.get(mid).has(id)).length;
  const clear=around.length<=2?joined===around.length:joined*2>around.length&&joined>=3;
  const line=shown.length>=4&&all.links.length===shown.length-1&&shown.every(id=>[...near.get(id)].filter(n=>shown.includes(n)).length<=2);
  const pc=new Map(map.places.map(([id,x,y])=>[id,[x,y]])),seat=id=>pc.get(id)||[0,0];
  if(!line&&around.length<=MAP.around&&(clear||all.links.length>=shown.length)){
    const order=inCircle(clear?around:shown,all.links,seat,clear?seat(mid):null);
    const placed=circle(order,clear?mid:null,width,height,spot,s=>under(s.id));
    if(placed)return {...all,...placed,kind:clear?"star":"ring"};
  }
  // From top to bottom, each as far down as it is steps away.
  const from=clear?mid:shown.find(id=>!u.into.has(id))??mid,deep=new Map([[from,0]]);
  for(const [id,d] of deep)for(const n of [...near.get(id)].sort((a,b)=>a-b))if(shown.includes(n)&&!deep.has(n))deep.set(n,d+1);
  const inRow=width<350?3:4,step=MAP.step+MAP.line*2*(letters-1),spots=[];let y=14+MAP.face/2,end=0;
  for(let d=0;d<=Math.max(...deep.values());d++){
    const layer=shown.filter(id=>deep.get(id)===d).sort((a,b)=>seat(a)[1]-seat(b)[1]||a-b);
    for(let i=0;i<layer.length;i+=inRow){
      const row=layer.slice(i,i+inRow);
      row.forEach((id,k)=>spots.push(spot(id,width*(k+.5)/row.length,y,{room:Math.floor(width/inRow)-8})));
      end=y+MAP.face/2+34+Math.max(...row.map(under));y+=step;
    }
  }
  return {...all,kind:"rows",height:end,spots};
}
// The order around the middle: as on the PC, but for two that change places where that crosses fewer
// lines. Always tried in the same order, so that a graph always looks the same.
function inCircle(ids,links,seat,middle){
  const c=middle||ids.reduce((s,id)=>[s[0]+seat(id)[0]/ids.length,s[1]+seat(id)[1]/ids.length],[0,0]);
  const angle=new Map(ids.map(id=>[id,Math.atan2(seat(id)[1]-c[1],seat(id)[0]-c[0])]));
  let order=[...ids].sort((a,b)=>angle.get(a)-angle.get(b)||a-b);
  const n=order.length,own=links.filter(([a,b])=>angle.has(a)&&angle.has(b));
  // A line across the circle is worse than one to the next, but never as bad as a crossing.
  const crossings=o=>{
    const at=new Map(o.map((id,i)=>[id,i])),l=own.map(([a,b])=>{const x=at.get(a),y=at.get(b);return x<y?[x,y]:[y,x];});
    let sum=0;
    for(let i=0;i<l.length;i++){
      const [a,b]=l[i];sum+=Math.min(b-a,n-b+a);
      for(let j=i+1;j<l.length;j++){const [p,q]=l[j];if(a<p&&p<b&&b<q||p<a&&a<q&&q<b)sum+=10;}
    }
    return sum;
  };
  let least=crossings(order);
  for(let turn=0,better=true;better&&turn<20;turn++){
    better=false;
    for(let i=0;i<n;i++)for(let j=i+1;j<n;j++){
      const o=order.slice();[o[i],o[j]]=[o[j],o[i]];
      const now=crossings(o);if(now<least){order=o;least=now;better=true;}
    }
  }
  return order;
}
// Seats on an oval as high as it takes; `null`: they don't fit.
function circle(order,mid,width,height,spot,under){
  const n=order.length,half=s=>Math.max(s.mid?MAP.mid:MAP.face,s.room)/2+3,face=s=>(s.mid?MAP.mid:MAP.face)/2;
  const box=s=>[s.x-half(s),s.y-face(s)-6,s.x+half(s),s.y+face(s)+26+under(s)];
  const hit=(a,b)=>a[0]<b[2]&&b[0]<a[2]&&a[1]<b[3]&&b[1]<a[3];
  for(let high=Math.max(MAP.low,Math.min(height,n<=2?MAP.low:n<=5?340:n<=7?400:460));high<=MAP.high;high+=20){
    const cx=width/2,cy=n<=2?high/2-16:high/2-8,ry=n<=2?0:high/2-MAP.face/2-22;
    const spots=order.map((id,i)=>{
      const t=n===1?0:n===2?(i?0:Math.PI):-Math.PI/2+(i+(n%2?0:.5))*2*Math.PI/n,s=spot(id,0,cy+ry*Math.sin(t));
      return {...s,x:cx+(width/2-MAP.side-Math.max(MAP.face,s.room)/2)*Math.cos(t)};
    });
    if(mid!==null)spots.unshift(spot(mid,cx,cy,{mid:true}));
    const boxes=spots.map(box);
    if(boxes.every((b,i)=>b[0]>=0&&b[2]<=width&&!boxes.some((o,j)=>j>i&&hit(b,o))))return {spots,height:Math.max(high,...boxes.map(b=>Math.ceil(b[3]))),middle:[cx,cy]};
  }
  return null;
}
// The way from one place to another: [from, bend or `null`, to].
function linkWay(p,a,b){
  const of=new Map(p.spots.map(s=>[s.id,s])),A=of.get(a),B=of.get(b),from=[A.x,A.y],to=[B.x,B.y],mx=(A.x+B.x)/2,my=(A.y+B.y)/2;
  if(p.kind==="rows"){
    if(A.y===B.y)return [from,[mx,A.y-52],to];
    if(!p.spots.some(s=>s.y>Math.min(A.y,B.y)&&s.y<Math.max(A.y,B.y)))return [from,null,to];
    return [from,[Math.max(12,Math.min(p.width-12,mx+(mx<p.width/2?-80:80))),my],to];
  }
  if(A.mid||B.mid||p.kind==="ring")return [from,null,to];
  const [cx,cy]=p.middle;
  // Both ends of three in a row: over the one in the middle.
  if(p.spots.length===3)return [from,[cx,cy-120],to];
  return [from,[mx+(mx-cx)*.34,my+(my-cy)*.34],to];
}
const px=n=>Math.round(n*10)/10;
function wayPath([a,c,b]){return `M${px(a[0])} ${px(a[1])}${c?`Q${px(c[0])} ${px(c[1])} `:"L"}${px(b[0])} ${px(b[1])}`;}
// Where the arrow is on its way, and how it is turned.
function wayPoint([a,c,b],t){
  const m=c||[(a[0]+b[0])/2,(a[1]+b[1])/2],at=k=>(1-t)*(1-t)*a[k]+2*t*(1-t)*m[k]+t*t*b[k],to=k=>(1-t)*(m[k]-a[k])+t*(b[k]-m[k]);
  return {x:px(at(0)),y:px(at(1)),turn:Math.round(Math.atan2(to(1),to(0))*180/Math.PI)};
}
// The lines with work on them: [{a, b, runs}] from who gave it to whose it is; `runs`, somebody is
// at it. `live` (pairs of places) only fills in for what is missing of `jobs`.
function mapLinks(p,brief){
  const out=new Map(),there=new Set(p.links.flatMap(([a,b])=>[`${a} ${b}`,`${b} ${a}`]));
  const add=(a,b,runs)=>{const k=`${a} ${b}`;if(a===b||!there.has(k))return;const l=out.get(k)||{a,b,runs:false};l.runs=l.runs||runs;out.set(k,l);};
  for(const j of brief.jobs||[])if(j.end==null&&j.from!=null)add(p.at.get(j.from),p.at.get(j.to),j.state==="running");
  if(brief.more_jobs)for(const [a,b] of brief.live||[])add(p.at.get(a),p.at.get(b),false);
  return [...out.values()];
}

// ── the course of an answer (11) ──
const COURSE={row:42,bar:18,least:7,near:40,many:40,day:864e5};
// Who had a part in it: the one asked, then the others as they were first given something.
function courseAgents(jobs){return [...new Set(jobs.map(j=>j.to))];}
// The picture in time. {left, width, height, agents, whole: [x, w], bars: [{id, row, x, w, from
// (row), look}], marks: [{x, y, ms, at}], days: whether the times need their dates}. With large
// `letters` there is room for the first and the last mark only, one under the other, and the names
// have more of it.
function courseBars(jobs,now,width,letters=1){
  const first=jobs[0],given=jobs.slice(1),agents=courseAgents(jobs),side=width<300?104:120,left=Math.round(Math.max(side,Math.min(side*letters,width*.45))),right=width-4;
  const begin=first.ms,end=Math.max(first.end??now,...given.map(j=>j.end??now),begin+1),x=ms=>left+(right-left)*Math.max(0,Math.min(1,(ms-begin)/(end-begin)));
  const span=(from,to,least)=>{const w=Math.max(least,x(to)-x(from));return [Math.min(x(from),right-w),w];};
  const bars=given.map(j=>{
    const [at,w]=span(j.ms,j.end??now,COURSE.least),row=agents.indexOf(j.to),from=agents.indexOf(j.from);
    return {id:j.id,row,x:at,w,from:from<0||from===row?null:from,look:j.state==="failed"?"bad":j.state==="stopped"?"off":j.end!=null?"done":j.state==="running"?"live":"idle"};
  });
  const days=end-begin>=COURSE.day,high=16*letters*(days?2:1),large=letters>1.15;
  return {left,width,height:Math.ceil(agents.length*COURSE.row+8+high*(large?2:1)),agents,whole:span(begin,first.end??now,COURSE.least),bars,marks:(large?[0,1]:[0,.5,1]).map((k,i)=>({x:left+(right-left)*k,ms:begin+(end-begin)*k,at:["start","middle","end"][k*2],y:agents.length*COURSE.row+4+high*(large?i+1:1)})),days,line:16*letters};
}
// The bar a finger means: the nearest of that row, unless all are far.
function barAt(c,x,y){
  let best=null,least=COURSE.near;
  for(const b of c.bars){if(b.row!==Math.floor(y/COURSE.row))continue;const far=Math.max(0,b.x-x,x-b.x-b.w);if(far<least){least=far;best=b.id;}}
  return best;
}
// `head와 7명이 3시간 8분 동안 했어요`. `others`: as an answer counts them (`agents`).
function courseWords(first,name,others){
  const who=others?`${name}${closedSound(name)?"과":"와"} ${others}명이`:subject(name);
  return first.end==null?`${who} 하고 있어요`:`${who} ${tookWords(first.end-first.ms)} 동안 했어요`;
}
