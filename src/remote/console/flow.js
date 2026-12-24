// The course of an answer (phone screens spec 11): who did what when, for one request of the user's.
// `data`: what `GET …/request/{id}/flow` said, asked for again when `brief` names another `tag`;
// `gone`: the request was tidied away; `pick`: the piece of work chosen, in both the picture and the
// list.
function emptyCourse(){return {graph:null,id:null,data:null,tag:null,gone:false,failed:false,pick:null};}
let course=emptyCourse();
function openFlow(request){go({screen:"flow",graph:S.route.graph,agent:null,flow:request});}
async function lookAtFlow(){
  const r=S.route;
  if(course.graph!==r.graph||course.id!==r.flow)course={...emptyCourse(),graph:r.graph,id:r.flow};
  if(course.tag===S.tag)return;
  const mine=course,tag=S.tag;
  try{const j=await api("GET",graphPath(r.graph,`request/${r.flow}/flow`));if(mine===course)Object.assign(course,{data:j,tag,gone:false,failed:false});}
  catch(e){
    if(e.kind==="auth")throw e;
    if(mine!==course)return;
    if(e.status===404)Object.assign(course,{data:null,tag,gone:true});else course.failed=true;
  }
}
function courseShown(){const r=S.route;return course.graph===r.graph&&course.id===r.flow?course:emptyCourse();}
// Up from here is the answer it is of (8.1).
function flowParent(){const d=courseShown().data;return d&&nodeOf(d.jobs[0].to)?{screen:"chat",graph:S.route.graph,agent:d.jobs[0].to,at:d.id}:null;}
function flowHead(){
  const d=courseShown().data,first=d&&d.jobs[0];
  return topInside({key:"flow",quiet:true,name:first?`“${first.title||"맡긴 일"}”`:"답의 흐름",sub:first?`${timeWords(first.ms,pcNow())}에 부탁했어요`:graphName()});
}

function flowPage(){
  const c=courseShown(),d=c.data;
  if(c.gone)return [greet("정리된 일이라 볼 수 없어요")];
  if(!d)return [h("div",{class:"p-wait",key:"wait"},h("p",null,c.failed?"답의 흐름을 받지 못했어요":"불러오는 중…"),c.failed&&h("button",{class:"p-again p-press",on:()=>kick()},"다시 시도"))];
  const now=pcNow(),first=d.jobs[0],given=d.jobs.slice(1),name=nameOf(first.to);
  // What the list was too long for, the answer still counts.
  const said=d.more&&repliesHere().find(r=>r.id===d.id),others=Math.max(courseAgents(d.jobs).length-1,said?said.agents||0:0);
  if(!given.length)return [greet("맡긴 일 없이 혼자 했어요")];
  const bars=courseBars(d.jobs,now,Math.min(600,pageRoom().inner),letterSize()),count=given.length+(d.more||0);
  return [h("div",{class:"p-hello p-course",key:"hello"},h("h1",{tabindex:"-1"},courseWords(first,name,others))),
    coursePicture(bars),
    title(`맡긴 일 ${count}개`),
    h("div",{class:"p-steps",key:"steps"},given.map(j=>courseRow(j,bars.days))),
    d.more>0&&h("p",{class:"p-by p-note",key:"more"},`나머지 ${d.more}개는 보이지 않아요`)];
}
// All of it is in the list, too.
function coursePicture(c){
  const pick=course.pick,many=c.bars.length>COURSE.many,mid=row=>row*COURSE.row+COURSE.row/2;
  const off=b=>pick!==null&&pick!==b.id?" p-off":"";
  // Under all the bars: from whose work it came. Of so many that they would hide the bars, only that
  // of the one chosen.
  const drop=b=>b.from!=null&&s("path",{key:"from "+b.id,class:"p-drop p-job1"+off(b),d:`M${px(b.x+2)} ${mid(b.from)}V${mid(b.row)}`});
  const bar=b=>{
    // Of a short one that failed the cross is as large as there is room for.
    const y=mid(b.row),r=Math.min(4,b.w/2-1),x=b.w>18?b.x+b.w-9:b.x+b.w/2,n=nodeOf(c.agents[b.row]);
    return s("g",{key:b.id,class:"p-job1"+off(b)},
      s("rect",{class:"p-bar p-"+b.look,x:px(b.x),y:y-COURSE.bar/2,width:px(b.w),height:COURSE.bar,rx:Math.min(6,b.w/2),...(b.look==="done"&&n?{style:`fill:hsl(${faceHue(faceBook.units.get(n.id)??n.id)} 38% 54%)`}:{})}),
      b.look==="bad"&&s("path",{class:"p-cross",d:`M${px(x-r)} ${y-r}l${2*r} ${2*r}m0 ${-2*r}l${-2*r} ${2*r}`}));
  };
  const words=(m,i)=>{
    const at={x:px(m.x),"text-anchor":m.at},[day,time]=momentWords(m.ms);
    return [c.days&&s("text",{key:"day"+i,...at,y:px(m.y-c.line)},day),s("text",{key:"time"+i,...at,y:px(m.y)},time)];
  };
  return h("div",{class:"p-course1",key:"course","aria-hidden":"true",css:{height:c.height+"px"}},
    s("svg",{key:"bars",viewBox:`0 0 ${c.width} ${c.height}`,width:c.width,height:c.height,on:e=>{const at=e.currentTarget.getBoundingClientRect(),id=barAt(c,e.clientX-at.left,e.clientY-at.top);if(id!==null)pickStep(id,true);}},
      c.agents.map((id,i)=>s("path",{key:"row "+id,class:"p-row",d:`M${c.left} ${mid(i)}H${c.width}`})),
      s("rect",{key:"whole",class:"p-whole1",x:px(c.whole[0]),y:mid(0)-6,width:px(c.whole[1]),height:12,rx:6}),
      (many?c.bars.filter(b=>b.id===pick):c.bars).map(drop),c.bars.map(bar),c.marks.map(words)),
    h("div",{class:"p-names",key:"names",css:{width:c.left-4+"px"}},c.agents.map(id=>h("div",{key:id},faceOf(id,26,true),h("span",{class:"p-one"},nameOf(id))))));
}
// The day and the time of a moment, apart.
function momentWords(ms){return [dayWords(ms),timeWords(ms,ms)];}
function courseRow(j,days){
  const on=course.pick===j.id,open=j.end==null,[day,time]=momentWords(j.ms),end={failed:h("span",{class:"p-bad"}," · 오류로 끝남"),stopped:h("span",null," · 중지됨"),waiting:h("span",null," · 기다리는 중"),queued:h("span",null," · 시작 전")}[j.state];
  return h("div",{class:"p-step"+(on?" p-on":""),key:j.id,"data-step":j.id},
    h("button",{class:"p-item p-press","aria-expanded":String(on),on:()=>pickStep(j.id)},face(j.to,34,{state:open?faceState(nodeOf(j.to)):null}),
      h("span",{class:"p-grow"},h("span",{class:"p-what p-two"},j.title||"맡긴 일"),h("span",{class:"p-by p-way"},h("span",{class:"p-one"},`${nameOf(j.from)} → ${nameOf(j.to)}`),end)),
      h("span",{class:"p-by p-none p-num p-took"},h("span",open?{class:j.state==="running"?"p-live":"",live:()=>tookWords(pcNow()-j.ms)}:null,open?null:tookWords(j.end-j.ms)),days&&h("span",null,day),h("span",null,time))),
    nodeOf(j.to)&&unfold(on,on&&h("button",{class:"p-rest p-press",on:()=>openAgent(S.route.graph,j.to)},h("span",{class:"p-grow"},"대화 보기"),icon("next",16,2.2))));
}
// `far`: it was chosen in the picture, so that its row may be out of sight.
function pickStep(id,far){
  course.pick=course.pick===id?null:id;buzz(8);render();
  const row=far&&course.pick!==null&&$("page").querySelector(`[data-step="${id}"]`);
  if(row)row.scrollIntoView({block:"nearest",behavior:glide()});
}
