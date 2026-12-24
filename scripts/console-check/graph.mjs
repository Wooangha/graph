// The `자(PC)` criteria of docs/phone-screens-spec.md 10.6 and 11 in this PC's Firefox:
//   node scripts/console-check/graph.mjs [shapes,shapes390,large,states,keeps,lying,moves,keys,ways,course]
// As home.mjs: the page is put together from the source and speaks to a `Shop`, so nothing is built
// and no backend runs. All of them run side by side, in about a minute. Pictures go to
// ~/.cache/wovi-mobile-shots, or the folder `SHOTS` names.
import assert from "node:assert/strict";
import {Browser,until,wait} from "./world.mjs";
import {Stage} from "./stage.mjs";
import * as hand from "./hand.mjs";
import {SHAPES} from "./shapes.mjs";
const {same}=hand;
// `change` is done to the shop before the phone looks at it.
async function on(fx,state,hash="#/g/g1/map",{width,height,change}={}){
  const stage=await new Stage(state).start();if(change)change(stage.shop);
  const p=await hand.on(fx,state,hash,{width,height,stage}),end=p.end;p.end=async()=>{await end();await stage.stop();};
  p.look=()=>p.js(()=>new Promise(r=>{kick();setTimeout(r,250);}));
  return p;
}
// Of the faces and the names as they are drawn: over one another, over the edge, cut, or too small
// for a finger; and of the page, too wide.
const looks=async p=>{await hand.still(p);return p.js(()=>{
  const bad=[],spots=[...document.querySelectorAll(".p-spot")].map(e=>{const words=[...e.querySelectorAll(".p-name>*")].map(x=>x.getBoundingClientRect()),f=e.querySelector(".p-av").getBoundingClientRect();return {e,name:e.getAttribute("aria-label").split(",")[0],r:e.getBoundingClientRect(),boxes:[f,...words]};});
  const hit=(a,b)=>a.left<b.right-1&&b.left<a.right-1&&a.top<b.bottom-1&&b.top<a.bottom-1;
  const page=document.querySelector("#page .p-page")||$("page");if(document.documentElement.scrollWidth>innerWidth||page.scrollWidth>page.clientWidth)bad.push("페이지가 옆으로 넘침");
  const map=document.querySelector(".p-map"),edge=map&&map.getBoundingClientRect();
  spots.forEach((a,i)=>{
    if(a.r.width<44||a.r.height<44)bad.push(`작음 ${a.name}`);
    for(const b of a.boxes)if(b.left<-.5||b.right>innerWidth+.5||a.e.closest(".p-map")&&b.bottom>edge.bottom+.5)bad.push(`벗어남 ${a.name}`);
    for(const b of spots.slice(i+1))if(a.boxes.some(x=>b.boxes.some(y=>hit(x,y))))bad.push(`겹침 ${a.name} / ${b.name}`);
  });
  for(const e of document.querySelectorAll("#page *")){
    if(e.closest("svg,[inert]")||!e.getClientRects().length)continue;
    const r=e.getBoundingClientRect();
    if(r.right>innerWidth+1&&!e.parentElement.closest(".p-one"))bad.push(`넘침 ${e.className} ${e.textContent.slice(0,16)}`);
    if(e.matches("button")&&(r.height<43.5||r.width<43.5))bad.push(`작은 단추 ${e.className} ${e.textContent.slice(0,16)} ${Math.round(r.width)}×${Math.round(r.height)}`);
  }
  return bad.slice(0,6);
});};
const spot=name=>`.p-spot[aria-label^="${name},"]`;
const picked=p=>p.js(()=>[...document.querySelectorAll('.p-spot[aria-pressed=true]')].map(e=>e.getAttribute("aria-label")));
const seats=p=>p.js(()=>[...document.querySelectorAll(".p-spot")].map(e=>[e.dataset.at,e.style.left,e.style.top].join()));
const top=p=>p.js(()=>document.querySelector("#page").scrollTop);
const turning=p=>p.js(()=>document.getAnimations().filter(a=>a.playState==="running"&&a.effect.getTiming().iterations===Infinity).length);
const beads=p=>p.js(()=>[...document.querySelectorAll(".p-bead")].filter(e=>e.getClientRects().length).length);

async function shaped(fx,width,height){
  for(const name of Object.keys(SHAPES)){
    const p=await on(fx,name,"#/g/g1/map",{width,height});same(await looks(p),[],`${width} ${name}`);await p.shot(`${width}-지도-모양-${name}`);
    for(const n of p.s.shop.people)n.limited=true;p.s.shop.tag++;await p.look();same(await looks(p),[],`${width} ${name} 한도`);await p.end();
  }
  return `17가지 모양이 ${width}에서 겹치지도 벗어나지도 않음. 모두 한도에 걸려도 같음`;
}

const parts={
  // 10.6.1 as it is drawn, at rest and with a word of trouble under every name.
  shapes:fx=>shaped(fx,320,640),
  shapes390:fx=>shaped(fx,390,844),

  // 3.7.2: only the letters twice as large.
  async large(fx){
    for(const name of ["base","06-고리-여덟","09-둘레-아홉","16-긴-이름-여덟"]){
      const p=await on(fx,name);
      await p.js(()=>{const s=document.createElement("style");s.textContent=".phone .p-name{font-size:25px}.phone .p-course1 text{font-size:24px}.phone .p-names>div{font-size:25px}";document.head.append(s);});await p.look();same((await looks(p)).filter(x=>/겹침|벗어남|페이지/.test(x)),[],name);
      if(name==="base"){
        await p.shot("390-지도-글자-200");await p.js(()=>flowTo(536)());await p.shows("#page","맡긴 일 12개");await wait(300);
        same(await p.js(()=>{const t=[...document.querySelectorAll(".p-course1 text")].map(e=>e.getBoundingClientRect());return t.some((a,i)=>a.right>innerWidth||t.some((b,j)=>j>i&&a.left<b.right&&b.left<a.right&&a.top<b.bottom-10&&b.top<a.bottom-10));}),false);await p.shot("390-흐름-글자-200");
      }
      await p.end();
    }
    return "글자 200%에서 이름과 시각이 겹치지 않음";
  },
  async states(fx){
    for(const [state,name] of [["base","지도"],["busy","지도-7명이-함께"],["quiet","지도-조용함"],["limit","지도-한도"],["error","지도-오류"],["halt","지도-멈춤"],["crowd","지도-붐빔"]]){
      const p=await on(fx,state);same(await looks(p),[],state);await p.shot(`390-${name}`);
      if(state==="halt"){const on=()=>p.js(()=>$("mapBand").classList.contains("on"));await p.shows("#mapBand","그래프가 멈춰 있어요");await p.size(1200,900);await until("넓은 화면에는 띠가 없음",async()=>!await on());await p.size(390,844);await hand.go(p,"#/g/g1/map");await until("띠가 다시 있음",on);same(await turning(p),0);await p.press("#mapBand button","이어서 진행");await until("진행",()=>p.s.shop.posts.some(x=>x.path==="continue"));await until("띠가 없어짐",()=>p.js(()=>!$("mapBand").classList.contains("on")));}
      if(state==="base")for(const [who,file] of [["qa 2명","지도-고름"],["researcher 4명","지도-접은-곳-고름"]]){await p.press(spot(who));await p.shows(".p-picked",who);await wait(300);same(await looks(p),[],who);await p.shot(`390-${file}`);}
      await p.end();
    }
    const p=await on(fx,"empty");await p.shows("#page","에이전트가 없어요");assert.equal(await p.text("#talkGo"),null);await p.end();
    return "일하는 중, 한도, 오류, 멈춤, 붐빔에서 넘침 없음. 멈춘 그래프는 띠에서 이어서 진행";
  },
  // 10.6.3: what is chosen and looked at stays while work comes and goes, and when the graph changes.
  async keeps(fx){
    const p=await on(fx,"11-둘레-열일곱"),shop=p.s.shop,was=await seats(p);
    await p.js(()=>{window.kept=document.querySelector(".p-spot");});
    // The card of one far up in a high picture comes into sight, and the one chosen stays there.
    await p.press(spot("출고"));await p.shows(".p-picked","출고");await wait(500);
    const seen=await p.js(()=>{const v=$("page").getBoundingClientRect(),c=document.querySelector(".p-picked").getBoundingClientRect(),s=document.querySelector(".p-spot[aria-pressed=true]").getBoundingClientRect();return [Math.min(c.height,v.bottom-c.top)>=100,s.top>=v.top];});same(seen,[true,true]);
    const at=await top(p);assert.ok(at>0);
    shop.set(5,{status:"running",does:"명령 실행 중"});shop.jobs.push({id:20,root:9,up:9,from:1,to:5,title:"더",ms:shop.now,state:"running"});await p.look();
    for(const n of shop.people)Object.assign(n,{status:"idle",does:undefined,says:undefined});shop.jobs=[];shop.tag++;await p.look();
    same(await picked(p),["출고, 쉬는 중"]);assert.equal(await top(p),at);same(await seats(p),was);assert.ok(await p.js(()=>window.kept.isConnected));
    assert.equal(shop.log.filter(x=>/\/map$/.test(x.url)).length,1);
    // One more: the picture is another, what was chosen isn't.
    shop.people.push({...shop.people[1],id:60,name:"새 사람"});shop.map={...shop.map,rev:"m2",edges:[...shop.map.edges,[1,60]],places:[...shop.map.places,[60,0,0]]};shop.tag++;await p.look();
    await until("새 사람",()=>p.js(()=>!!document.querySelector('.p-spot[data-at="60"]')));same(await picked(p),["출고, 쉬는 중"]);
    // To the chat and back, by the phone's own way: the same choice and place.
    const here=await top(p);await p.press(".p-picked .p-pal");await until("대화",async()=>/\/a\/\d+$/.test(await p.at()));await wait(350);await p.history(-1);await p.shows(".p-picked","출고");await wait(300);assert.equal(await top(p),here);same(await picked(p),["출고, 쉬는 중"]);
    await p.press('.p-picked [aria-label="닫기"]');same(await picked(p),[]);await p.end();
    return "일이 시작되고 끝나도, 에이전트가 늘어도, 대화에 다녀와도 고른 것과 스크롤이 남음. map은 한 번";
  },
  // 10.6.4
  async lying(fx){
    for(const state of ["base","busy"]){
      const p=await on(fx,state,"#/g/g1/map",{width:844,height:390});same(await looks(p),[],state);
      same(await p.js(()=>{const v=$("page").getBoundingClientRect(),m=document.querySelector(".p-map").getBoundingClientRect();return [document.querySelectorAll(".p-map .p-spot").length,m.top>=v.top,m.bottom<=v.bottom+.5];}),[8,true,true],state);
      if(state==="base"){await p.shot("844-지도");await p.press(spot("qa 2명"));await p.shows(".p-picked","qa-lead");await wait(300);await p.shot("844-지도-고름");same(await picked(p),["qa 2명, 쉬는 중"]);await p.size(390,844);await wait(300);same(await picked(p),["qa 2명, 쉬는 중"]);same(await looks(p),[]);}
      await p.end();
    }
    return "844×390에서 둘레 일곱인 지도가 스크롤 없이 보임. 돌려도 고른 것이 남음";
  },
  // 10.6.5 and 3.5
  async moves(fx){
    const p=await on(fx,"busy"),shop=p.s.shop,was=shop.people.map(x=>x.status);let n=await beads(p);assert.ok(n>0&&n<=8,`${n}`);assert.ok(await turning(p)>4);
    // Everybody at work for the middle: still no more.
    shop.jobs=shop.people.map((x,i)=>shop.job(800+i,553,553,x.id===1?null:1,x.id,"함께",3,"running"));for(const x of shop.people)x.status="running";shop.tag++;await p.look();n=await beads(p);assert.ok(n>4&&n<=8,`${n}`);
    await p.press(spot("dev 3명"));await wait(100);same(await p.js(()=>document.querySelectorAll(".p-map .p-bead").length),0);await p.press(spot("dev 3명"));
    // Given, and nobody at it: a lit line with its arrow and nothing running along.
    shop.busy();shop.jobs=shop.jobs.map(j=>({...j,state:"waiting"}));for(const x of shop.people)x.status="waiting";shop.tag++;await p.look();same([await beads(p),await turning(p)],[0,0]);assert.ok(await p.js(()=>document.querySelectorAll(".p-tip").length)>0);
    shop.busy();shop.people.forEach((x,i)=>{x.status=was[i];});shop.tag++;await p.look();n=await turning(p);assert.ok(n>4,`${n}`);
    await p.js(()=>{Object.defineProperty(document,"hidden",{value:true,configurable:true});document.dispatchEvent(new Event("visibilitychange"));});same([await turning(p),await beads(p)],[0,0],"안 보이는 페이지");
    await p.js(()=>{delete document.hidden;document.dispatchEvent(new Event("visibilitychange"));});await until("다시 돔",async()=>await turning(p)>4);
    p.s.down=true;await p.js(()=>{kick();});await until("끊김",()=>p.js(()=>document.body.classList.contains("offline")));same([await turning(p),await beads(p)],[0,0],"끊긴 페이지");assert.ok(await p.js(()=>document.querySelectorAll(".p-spot").length)>7);await p.shot("390-지도-끊김");await p.end();
    const q=await on(fx,"quiet");same([await turning(q),await beads(q)],[0,0],"쉬는 그래프");await q.end();
    const still=new Browser();still.prefs={"ui.prefersReducedMotion":1};await still.start();
    try{const r=await on(still,"busy");same(await r.js(()=>document.getAnimations().length),0);same(await beads(r),0);assert.ok(await r.js(()=>document.querySelectorAll(".p-tip").length)>0);await r.press(spot("qa 2명"));await wait(60);same(await r.js(()=>document.getAnimations().length),0);await r.end();}finally{await still.stop();}
    return "점은 8개까지, 기다리는 일과 쉬는 그래프에는 없음. 안 보이거나 끊기거나 움직임을 줄이면 멈춤";
  },
  async keys(fx){
    const p=await on(fx,"13-두-덩어리"),focus=()=>p.js(()=>document.activeElement.getAttribute("aria-label")||document.activeElement.textContent);
    await fx.send("browsingContext.activate",{context:p.context});await p.js(()=>document.querySelector("#moreGo").focus());
    const order=[];for(let i=0;i<9;i++){await p.type("\uE004");order.push((await focus()).split(",")[0]);}
    // Firefox stops at what scrolls first, where something does.
    const list=order.filter(x=>["총무","기획","디자인","개발","검토","번역","자료","상담"].includes(x));
    same(list[0],"총무");same(list.slice(-3),["번역","자료","상담"]);
    const round=await p.js(()=>{const s=[...document.querySelectorAll(".p-map .p-spot")].map(e=>[parseFloat(e.style.left),parseFloat(e.style.top)]),[c,...o]=s;return o.map(([x,y])=>(Math.atan2(y-c[1],x-c[0])+Math.PI*2.5)%(Math.PI*2));});same(round,[...round].sort((a,b)=>a-b));
    await p.js(()=>document.querySelector('.p-spot[data-at="3"]').focus());await p.type("\uE007");same(await picked(p),["디자인, 쉬는 중"]);
    await p.type("\uE00C");same(await picked(p),[]);assert.equal(await focus(),"디자인, 쉬는 중");
    // The cross, and beside the faces.
    await p.press(spot("디자인"));await p.press('.p-picked [aria-label="닫기"]');same(await picked(p),[]);assert.equal(await focus(),"디자인, 쉬는 중");
    await p.press(spot("디자인"));const [x,y]=await p.js(()=>{const r=document.querySelector(".p-map").getBoundingClientRect();return [r.left+12,r.top+r.height/2];});
    await fx.send("input.performActions",{context:p.context,actions:[{type:"pointer",id:"f",parameters:{pointerType:"touch"},actions:[{type:"pointerMove",x:Math.round(x),y:Math.round(y)},{type:"pointerDown",button:0},{type:"pointerUp",button:0}]}]});
    await until("빈 곳을 눌러 놓음",async()=>(await picked(p)).length===0);
    // What reads aloud hears neither lines nor beads, and what a place is.
    same(await p.js(()=>[...document.querySelectorAll(".p-map>:not(button)")].every(e=>e.getAttribute("aria-hidden")==="true")),true);await p.end();
    return "Tab은 가운데, 둘레 시계 방향, 따로 있는 것. Enter로 고르고 Esc, ×, 빈 곳으로 놓음";
  },
  // 11: from an answer and from what goes on, and back to where one was reading.
  async ways(fx){
    for(const [state,hash,press,words,to] of [["quiet","#/g/g1/a/1","#log .p-head","head와 7명이","#/g/g1/r/536"],["busy","#/g/g1/a/1","#log .p-nowcard button.p-rest","끝난 일","#/g/g1/r/553"]]){
      const p=await on(fx,state,hash,{width:390,height:640});await p.shows("#log",words);
      const where=()=>p.js((sel,words)=>{const e=[...document.querySelectorAll(sel)].find(e=>e.textContent.includes(words));return [$("log").scrollTop,Math.round(e.getBoundingClientRect().top)];},press,words);
      await p.js((sel,words)=>{[...document.querySelectorAll(sel)].find(e=>e.textContent.includes(words)).scrollIntoView({block:"center"});},press,words);await wait(300);
      for(const back of [()=>p.press("#backGo"),()=>p.history(-1)]){
        const was=await where();await p.press(press,words);await hand.reach(p,to);await p.shows("#page","맡긴 일");same(await looks(p),[],state);await p.shot(`390-흐름-${state==="quiet"?"답에서":"하는-일에서"}`);
        await back();await until("대화",async()=>(await p.at()).startsWith("#/g/g1/a/1"));await p.shows("#log",words);await wait(500);const now=await where();assert.ok(Math.abs(now[1]-was[1])<=2,`${state} ${was} → ${now}`);
      }
      await p.end();
    }
    return "답의 머리와 끝난 일을 누르면 흐름으로 가고, ‹와 뒤로 가기로 읽던 자리에 돌아옴";
  },
  // 11
  async course(fx){
    for(const [width,height] of [[320,640],[390,844],[844,390]]){
      const p=await on(fx,"long","#/g/g1/r/700",{width,height});same(await looks(p),[],`${width}`);await p.shows("#page","맡긴 일 211개");await p.shows("#page","나머지 12개는 보이지 않아요");
      same(await p.js(()=>{const v=document.querySelector(".p-course1 svg").getBoundingClientRect();return [...document.querySelectorAll(".p-course1 rect,.p-course1 text")].filter(e=>{const r=e.getBoundingClientRect();return r.left<v.left-.5||r.right>v.right+.5||r.bottom>v.bottom+3||e.matches(".p-bar")&&r.width<6.9;}).length;}),0,`${width}`);
      same(await p.js(()=>{const t=[...document.querySelectorAll(".p-course1 text")].map(e=>e.getBoundingClientRect());return t.some((a,i)=>t.some((b,j)=>j>i&&a.left<b.right&&b.left<a.right&&a.top<b.bottom-5&&b.top<a.bottom-5));}),false,`${width}`);
      await p.shows("#page","지운 에이전트");await p.shows("#page","오류로 끝남");await p.shot(`${width}-흐름-긴-것`);
      if(width===390){
        // From the picture to the row, all of it in sight, and to the chat.
        const [x,y]=await p.js(()=>{const r=document.querySelectorAll(".p-bar")[30].getBoundingClientRect();return [r.left+r.width/2,r.top+r.height/2];});
        await fx.send("input.performActions",{context:p.context,actions:[{type:"pointer",id:"f",parameters:{pointerType:"touch"},actions:[{type:"pointerMove",x:Math.round(x),y:Math.round(y)},{type:"pointerDown",button:0},{type:"pointerUp",button:0}]}]});
        await p.shows(".p-step.p-on","대화 보기");await wait(900);
        same(await p.js(()=>{const v=$("page").getBoundingClientRect(),r=document.querySelector(".p-step.p-on").getBoundingClientRect();return [r.top>=v.top,r.bottom<=v.bottom,[...document.querySelectorAll(".p-bar")].filter(e=>getComputedStyle(e.parentElement).opacity==="1").length];}),[true,true,1]);
        // Read again: the choice and the place stay.
        const at=await top(p),said=await p.text(".p-step.p-on");p.s.shop.set(3,{last:"x"});await p.look();assert.equal(p.s.shop.log.filter(x=>/flow$/.test(x.url)).length,2);assert.equal(await top(p),at);assert.equal(await p.text(".p-step.p-on"),said);
        await p.press(".p-step.p-on .p-rest");await until("대화",async()=>/\/a\/\d+$/.test(await p.at()));
      }
      await p.end();
      const q=await on(fx,"quiet","#/g/g1/r/536",{width,height});same(await looks(q),[]);await q.shot(`${width}-흐름`);
      if(width===390){await q.press(".p-step .p-item","시험 모두 돌리기");await q.shows(".p-step.p-on","대화 보기");await wait(300);await q.shot("390-흐름-고름");await q.press("#backGo");await until("답",async()=>await q.at()==="#/g/g1/a/1?r=536");}
      await q.end();
      // How each piece ended or what it waits for is never cut, only the names. Those that nobody is at are paler.
      const r=await on(fx,"busy","#/g/g1/r/553",{width,height});r.s.shop.jobs.push(r.s.shop.job(590,553,553,41,43,"고친 것 다시 검토",1,"queued"));r.s.shop.tag++;await r.look();await r.shows("#page","· 기다리는 중");await r.shows("#page","· 시작 전");same(await looks(r),[]);
      same(await r.js(()=>[...document.querySelectorAll(".p-way")].filter(e=>{const w=e.getBoundingClientRect(),x=e.lastElementChild.getBoundingClientRect();return x.right>w.right+.5&&!e.lastElementChild.matches(".p-one");}).length),0);
      same(await r.js(()=>["live","idle"].map(k=>getComputedStyle(document.querySelector(".p-bar.p-"+k)).fillOpacity)),["1","0.45"]);await r.shot(`${width}-흐름-하는-중`);await r.end();
    }
    return "200개와 20명이 320·390·844에서 넘치지 않음. 막대와 줄이 서로 밝히고, 다시 받아도 고른 것과 스크롤이 남음";
  },
};
await hand.run(parts);
