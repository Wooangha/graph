// The `자(PC)` criteria of docs/phone-screens-spec.md 3.7, 4 and 8.9 in this PC's Firefox:
//   node scripts/console-check/home.mjs [sizes,sheets,…]
// The page is put together from the source and speaks to a `Shop`, so nothing is built and no
// backend runs. Without a name all of them run, side by side, in about a minute. Pictures go to
// ~/.cache/wovi-mobile-shots.
import assert from "node:assert/strict";
import {Browser,until,wait} from "./world.mjs";
import {Stage} from "./stage.mjs";
const only=process.argv[2]?process.argv[2].split(","):null,done=[];
const same=(a,b,...why)=>assert.deepEqual(JSON.parse(JSON.stringify(a??null)),b,...why);
// Until nothing is on its way in any more.
const still=p=>until("멈춤",()=>p.js(()=>!document.getAnimations().some(a=>a.playState==="running"&&a.effect.getTiming().iterations!==Infinity)));
// A phone on a stage of its own, at `hash`.
async function on(fx,state,hash="#/",{width=390,height=844,user,stage}={}){
  const s=stage||await new Stage(state).start(),p=await s.phone(fx,width,height,user);
  await p.open(s.url+hash);await until("그려짐",()=>p.js(()=>!!document.querySelector("#topbar .p-top")&&!connect.on&&(!!document.querySelector("#page .p-hello,#page .p-ask")||!$("work").hidden||!!document.querySelector(".p-graph,.p-course1"))));
  await p.js(()=>document.fonts.ready.then(()=>new Promise(r=>setTimeout(r,320))));
  // Not while a sheet or a page is still coming in: what is pressed moves.
  const press=p.press.bind(p),tap=p.tap,js=p.js.bind(p);p.press=async(...a)=>{await still(p);return tap.call({js,press},...a);};
  p.at=()=>p.js(()=>location.hash);p.s=s;
  p.end=async()=>{await p.close();if(!stage)await s.stop();};
  return p;
}
const reach=(p,hash)=>until("주소 "+hash,async()=>await p.at()===hash).catch(async e=>{throw new Error(`${e.message} ${await p.at()} ${(await p.text("#app")||"").slice(0,500)}`);});
const go=async(p,hash)=>{await p.js(h=>{location.hash=h;},hash);await wait(350);await still(p);};
const back=async p=>{await p.js(()=>{history.back();});await wait(350);};
const home=p=>p.shows("#page h1",/./);
// What is wrong with what shows: too wide, too small for a finger, or words over words.
const looks=p=>p.js(()=>{
  const seen=e=>e.getClientRects().length>0&&getComputedStyle(e).visibility!=="hidden",cut=e=>{for(let x=e.parentElement;x&&x.id!=="app";x=x.parentElement)if(getComputedStyle(x).overflowX!=="visible")return x;return null;};
  const bad=[],roots=$("sheet").open?[$("sheet")]:[$("screen")];
  if(document.documentElement.scrollWidth>innerWidth)bad.push("페이지가 옆으로 넘침");
  for(const root of roots)for(const e of root.querySelectorAll("*")){
    if(!seen(e)||e.closest("svg"))continue;
    const r=e.getBoundingClientRect();
    if(r.right>innerWidth+1&&!cut(e))bad.push(`넘침 ${e.className} ${e.textContent.slice(0,16)}`);
    if(e.scrollWidth>e.clientWidth+1&&getComputedStyle(e).overflowX==="hidden"&&getComputedStyle(e).textOverflow!=="ellipsis"&&e.clientWidth>1&&/p-|page/.test(e.className+e.id))bad.push(`잘림 ${e.className||e.id} ${e.textContent.slice(0,16)}`);
    if(e.matches("button,textarea,input")&&r.height&&(r.height<43.5||r.width<43.5))bad.push(`작음 ${e.className} ${e.textContent.slice(0,16)} ${Math.round(r.width)}×${Math.round(r.height)}`);
  }
  // Words of two different places on the same spot.
  const lines=[];
  for(const root of roots){const walk=document.createTreeWalker(root,NodeFilter.SHOW_TEXT);while(walk.nextNode()){const t=walk.currentNode,e=t.parentElement;if(!t.data.trim()||!seen(e)||e.closest("[inert],svg"))continue;
    const q=document.createRange();q.selectNodeContents(t);
    const cuts=[];for(let x=e;x&&x!==document.body;x=x.parentElement)if(getComputedStyle(x).overflow!=="visible")cuts.push(x.getBoundingClientRect());
    for(const r of q.getClientRects()){const top=Math.max(r.top,...cuts.map(c=>c.top)),bottom=Math.min(r.bottom,...cuts.map(c=>c.bottom)),left=Math.max(r.left,...cuts.map(c=>c.left)),right=Math.min(r.right,...cuts.map(c=>c.right));if(bottom-top>4&&right-left>2)lines.push({e,top:top+2,bottom:bottom-2,left:left+1,right:right-1,text:t.data.trim().slice(0,14)});}}}
  for(let i=0;i<lines.length;i++)for(let j=0;j<i;j++){const a=lines[i],b=lines[j];if(a.e!==b.e&&a.top<b.bottom-1&&b.top<a.bottom-1&&a.left<b.right-1&&b.left<a.right-1)bad.push(`겹침 ${a.text} / ${b.text}`);}
  return bad.slice(0,8);
});

const parts={
  // 3.7.2 and 8.9.9: three sizes, the most a screen has to hold, and letters twice as large.
  async sizes(fx){
    for(const [width,height] of [[320,640],[390,844],[844,390]])for(const state of ["crowd","many","error","first"]){
      const p=await on(fx,state,"#/",{width,height});same(await looks(p),[],`${width} ${state}`);
      if(state==="crowd"){
        await p.shot(`${width}-붐비는-홈`);
        for(const hash of ["#/g/g1/q/554","#/g/g1/a/7","#/g/g1/map","#/g/g1/requests","#/g/g3"]){await go(p,hash);same(await looks(p),[],`${width} ${hash}`);}
        await go(p,"#/g/g1");
        for(const open of [".p-where",".p-whom","#moreGo"]){await p.press(open);await wait(330);same(await looks(p),[],`${width} ${open}`);await p.type("\uE00C");await wait(120);}
      }
      await p.end();
    }
    // Only text grows: Firefox's own setting for it, as the phone's would.
    for(const hash of ["#/g/g1","#/g/g1/q/554"]){
      const p=await on(fx,"crowd",hash);
      await p.js(()=>{for(const e of document.querySelectorAll("#screen *")){const s=parseFloat(getComputedStyle(e).fontSize);e.dataset.was=s;}for(const e of document.querySelectorAll("#screen [data-was]"))e.style.fontSize=e.dataset.was*2+"px";});
      await wait(100);same((await looks(p)).filter(x=>/겹침|페이지/.test(x)),[],"200% "+hash);await p.shot("390-글자-200-"+(hash.includes("q")?"질문":"홈"));await p.end();
    }
    return "320·390·844×390에서 넘침, 작은 단추, 겹친 글이 없음. 글자 200%에서도 겹치지 않음";
  },
  // 3.7.3: what goes round and round, and when it doesn't.
  async moves(fx){
    const p=await on(fx,"busy"),turns=()=>p.js(()=>document.getAnimations().filter(a=>a.playState==="running"&&a.effect.getTiming().iterations===Infinity).length);
    assert.ok(await turns()>4);
    // Not more beads than eight, and none for one who waits.
    assert.ok(await p.js(()=>document.querySelectorAll(".p-bead").length)<=8);
    await p.js(()=>{Object.defineProperty(document,"hidden",{value:true,configurable:true});document.dispatchEvent(new Event("visibilitychange"));});same(await turns(),0,"안 보이는 페이지");
    await p.js(()=>{delete document.hidden;document.dispatchEvent(new Event("visibilitychange"));});await until("다시 돔",async()=>await turns()>4);
    p.s.down=true;await p.js(()=>{kick();});await until("끊김",()=>p.js(()=>document.body.classList.contains("offline")));same(await turns(),0,"끊긴 페이지");
    // Changed, or opened, while cut off: it shows, though nothing turns.
    await p.press("[data-to=map]");await wait(400);await p.press("[data-to=home]");await wait(400);
    same(await p.js(()=>[getComputedStyle($("screen")).opacity,!!document.querySelector("#page h1").getClientRects().length]),["1",true]);await p.end();
    for(const state of ["quiet","halt"]){const q=await on(fx,state);same(await q.js(()=>document.getAnimations().filter(a=>a.playState==="running"&&a.effect.getTiming().iterations===Infinity).length),0,state);same(await q.js(()=>getComputedStyle($("screen")).opacity),"1");await q.end();}
    return "일하는 곳만 돌고(점 8개까지) 안 보임·끊김·멈춤·쉼에서는 없음. 끊긴 채 옮긴 화면도 보임";
  },
  // 3.7.3 again, for one who wants no motion.
  async still(){
    const fx=new Browser();fx.prefs={"ui.prefersReducedMotion":1};await fx.start();
    try{const p=await on(fx,"busy");same(await p.js(()=>[matchMedia("(prefers-reduced-motion:reduce)").matches,document.getAnimations().length]),[true,0]);await p.press(".p-whom");same(await p.js(()=>document.getAnimations().length),0);await p.type("\uE00C");await wait(100);await p.press("[data-to=map]");same(await p.js(()=>document.getAnimations().length),0);await p.end();same(fx.errors,[]);}finally{await fx.stop();}
    return "움직임 줄이기에서 움직임이 하나도 없음";
  },
  // 3.7.4 and 8.9.6: every way to close a sheet, and where the focus and the history go.
  async sheets(fx){
    const p=await on(fx,"busy"),open=async()=>{await p.press(".p-where");await until("창",()=>p.js(()=>$("sheet").open));await wait(320);},shut=()=>until("닫힘",()=>p.js(()=>!$("sheet").open)),deep=()=>p.js(()=>[location.hash,history.length]);
    const focus=()=>p.js(()=>document.activeElement.className.split(" ")[0]);
    await open();const at=await deep();same(await p.js(()=>[$("sheet").contains(document.activeElement)||document.activeElement===$("sheet"),document.activeElement.tagName]),[true,"DIALOG"]);
    const mouse=(...actions)=>p.b.send("input.performActions",{context:p.context,actions:[{type:"pointer",id:"m",parameters:{pointerType:"touch"},actions}]});
    const ways={막:()=>mouse({type:"pointerMove",x:200,y:60},{type:"pointerDown",button:0},{type:"pointerUp",button:0}),"Esc":()=>p.type("\uE00C"),"뒤로 가기":()=>back(p),손잡이:()=>p.press("#sheet .p-grab"),
      끌기:async()=>{const y=await p.js(()=>Math.round(document.querySelector("#sheet .p-grab").getBoundingClientRect().top+20));await mouse({type:"pointerMove",x:195,y},{type:"pointerDown",button:0},{type:"pointerMove",x:195,y:y+40},{type:"pointerMove",x:195,y:y+90},{type:"pointerUp",button:0});}};
    for(const [name,way] of Object.entries(ways)){await way();await shut();await wait(150);same(await focus(),"p-where",name);same(await deep(),at,name);await open();}
    // Pulled a little, it comes back; new data leaves the focus and the place.
    const y=await p.js(()=>Math.round(document.querySelector("#sheet .p-grab").getBoundingClientRect().top+20));await mouse({type:"pointerMove",x:195,y},{type:"pointerDown",button:0},{type:"pointerMove",x:195,y:y+40},{type:"pointerUp",button:0});await wait(150);same(await p.js(()=>[$("sheet").open,$("sheet").style.transform]),[true,""]);
    await ways.Esc();await shut();await p.press(".p-whom");await wait(320);
    await p.js(()=>{$("sheet").scrollTop=200;document.querySelectorAll("#sheet .p-pal")[9].focus();});const was=await p.js(()=>[document.activeElement.textContent.slice(0,6),$("sheet").scrollTop]);
    p.s.shop.set(4,{says:"다른 말을 해요"});await p.js(()=>{kick();});await wait(250);same(await p.js(()=>[document.activeElement.textContent.slice(0,6),$("sheet").scrollTop]),was);
    // Choosing goes on from there: back leads home, not into the sheet. And from the home, out.
    await p.press("#sheet .p-pal","docs");await reach(p,"#/g/g1/a/20");same(await p.js(()=>document.activeElement.id),"msg");await p.js(()=>document.activeElement.blur());await back(p);await reach(p,"#/g/g1");same(await p.js(()=>$("sheet").open),false);
    const n=await p.js(()=>history.length);await p.press("[data-to=map]");await reach(p,"#/g/g1/map");await p.press("[data-to=home]");await reach(p,"#/g/g1");same(await p.js(()=>[history.length,depth()]),[n,0]);
    // The place on the home is there again.
    await p.js(()=>{$("page").scrollTop=120;});await p.press("#page .p-item","네, 한 상품");await wait(300);assert.match(await p.at(),/a\/1\?r=530$/);await p.press("#backGo");await reach(p,"#/g/g1");await wait(300);same(await p.js(()=>$("page").scrollTop),120);
    await p.end();return "막·손잡이·끌기·Esc·뒤로 가기로 닫히고 초점과 기록이 제자리. 홈↔그래프는 한 자리, 스크롤이 남음";
  },
  // 4 ③, and 8.3's place that doesn't move.
  async home(fx){
    const p=await on(fx,"busy");
    assert.ok(await p.js(()=>document.querySelectorAll("#page .p-kid").length+document.querySelectorAll("#page .p-work").length)<=5);
    assert.match(await p.text("#page"),/7명이 일하고 있어요[\s\S]*4명이 더 일해요/);
    const top=t=>p.js(t=>[...document.querySelectorAll("#page .p-item")].find(e=>e.textContent.includes(t)).getBoundingClientRect().top,t);
    await p.js(()=>{$("page").scrollTop=230;});const was=await top("틀린 곳"),h1=await p.js(()=>{window.h1=document.querySelector("#page h1");return h1.textContent;});
    p.s.shop.asks=[p.s.shop.ask({})];p.s.shop.rev++;p.s.shop.tag++;await p.js(()=>{kick();});await p.shows("#page","정해 주실 것이 하나 있어요");
    assert.ok(Math.abs(await top("틀린 곳")-was)<2,"보던 줄이 밀리지 않음");assert.notEqual(await p.text("#page h1"),h1);same(await p.js(()=>window.h1===document.querySelector("#page h1")),true);
    await p.js(()=>{$("page").scrollTop=0;});p.s.shop.asks=[];p.s.shop.rev++;p.s.shop.tag++;await p.js(()=>{kick();});await until("질문이 빠짐",()=>p.js(()=>!document.querySelector(".p-asks")));same(await p.js(()=>$("page").scrollTop),0);
    // A finger on it: it waits.
    await p.js(()=>{$("page").dispatchEvent(Object.assign(new Event("touchstart",{bubbles:true}),{touches:[1]}));});
    p.s.shop.asks=[p.s.shop.ask({})];p.s.shop.rev++;p.s.shop.tag++;await p.js(()=>{kick();});await wait(300);same(await p.js(()=>!!document.querySelector(".p-asks")),false);
    await p.js(()=>{$("page").dispatchEvent(Object.assign(new Event("touchend",{bubbles:true}),{touches:[]}));});await until("손을 떼면",()=>p.js(()=>!!document.querySelector(".p-asks")));
    await p.end();
    // An error, and trying again; a pause, and going on.
    const e=await on(fx,"error");await e.shows("#page","head가 오류로 멈췄어요");await e.press("#page button","로그인했으면 다시 시도");await until("다시",()=>e.s.shop.posts.some(x=>x.path==="request/553/retry"));await e.end();
    const h=await on(fx,"halt");await h.press("#page button","이어서 진행");await until("이어서",()=>h.s.shop.posts.some(x=>x.path==="continue"));await until("문장",async()=>!/멈춰/.test(await h.text("#page h1")));await h.end();
    // The first words, into the box and not sent.
    const f=await on(fx,"first");await f.press("#page button","작업 폴더에");await reach(f,"#/g/g1/a/1");same([await f.value("#msg"),f.s.shop.posts.length],["작업 폴더에 무엇이 있는지 알려 줘",0]);await f.end();
    return "일곱이 함께여도 카드와 줄이 다섯까지, 새것이 와도 보던 줄이 그대로, 다시 시도·이어서 진행·첫 말";
  },
  // 8.9.3 and 7.
  async questions(fx){
    const p=await on(fx,"many"),posts=()=>p.s.shop.posts;
    await p.press(".p-pill","지금처럼");await p.shows(".p-asks","회원 할인은 그대로");await wait(300);same(posts(),[],"고르기만");
    p.s.shop.set(7,{says:"다른 말"});await p.js(()=>{kick();});await wait(250);same(await p.js(()=>document.querySelector(".p-pill[aria-pressed=true]").textContent),"지금처럼 가입 먼저");
    // Into the question, with the words, and back.
    await p.press(".p-from");await reach(p,"#/g/g1/q/554");await p.shows("#topbar","1/3");same(await p.js(()=>document.querySelector("[aria-checked=true]").textContent.slice(0,5)),"지금처럼 ");
    await p.press("#askText");await p.type("전화로도");await p.js(()=>{document.activeElement.blur();kick();});await wait(250);same(await p.value("#askText"),"전화로도");
    await p.press("#backGo");await home(p);await p.shows(".p-asks","쓴 글도 함께 보내요: 전화로도");
    // Two presses in all: this one is the second.
    await p.press(".p-asks .p-big","보내기");await p.shows("#toast","답을 보냈어요");same([posts().length,posts()[0].path,posts()[0].body.choice,posts()[0].body.text],[1,"question/554/answer","지금처럼 가입 먼저","전화로도"]);
    await p.shows(".p-asks","옛 도움말");await p.press(".p-asks .p-big","답하기");await reach(p,"#/g/g1/q/565");same(await p.js(()=>document.activeElement.id),"askText");
    // Nothing to send yet; then the next, of another graph, in its place; then back to where it was opened.
    same(await p.js(()=>[document.querySelector("#bottom .p-big").textContent,document.querySelector("#bottom .p-big").disabled]),["답을 적어 주세요",true]);
    await p.type("옮겨 주세요");await p.press("#bottom .p-big","보내기");await reach(p,"#/g/g2/q/31");await p.shows("#page","할인은 며칠");
    await p.press("#bottom button","알아서 해 주세요");await reach(p,"#/g/g1");same(posts()[2],{graph:"g2",path:"question/31/answer",body:{delegate:true,client_id:posts()[2].body.client_id}});
    // The one that goes on by itself.
    await p.press("#page .p-item","백업을 하나 더");await p.shows("#page","답이 없으면 “만들기”로 해요");
    // Closed elsewhere: the words stay, and go to the chat.
    await p.press("#askText");await p.type("하나만 더");p.s.shop.asks=[];await p.js(()=>document.activeElement.blur());await p.press("#bottom .p-big","보내기");await p.shows("#bottom","질문이 이미 닫혔어요");same(await p.value("#askText"),"하나만 더");
    await p.press("#bottom button","대화로 보내기");await reach(p,"#/g/g1/a/12");same(await p.value("#msg"),"하나만 더");await p.end();
    // With the keys.
    const k=await on(fx,"base","#/g/g1/q/554");await k.js(()=>document.querySelector(".p-option").focus());await k.type("\uE015 ");await wait(100);same(await k.js(()=>document.querySelector("[aria-checked=true]").textContent.slice(0,5)),"지금처럼 ");
    await k.type("\uE00C");await wait(100);same(await k.js(()=>!!document.querySelector("[aria-checked=true]")),false);await k.type("\uE00C");await reach(k,"#/g/g1");await k.end();
    return "두 번 눌러 답함, 고르기만으로는 안 보냄, 셋이 차례로 옴, 고른 것과 쓴 글이 남음, 닫히면 대화로";
  },
  // 8.9.4.
  async news(fx){
    const p=await on(fx,"fresh");same(await p.js(()=>document.querySelectorAll("#page .p-news").length),1);same(await p.text(".p-count"),"1");
    await p.press("#page .p-list .p-item");await wait(500);
    // At its first line, though the answer is long.
    const first=await p.js(()=>{const e=[...document.querySelectorAll("#log .msg.answer")].find(e=>e.textContent.includes("배송 조회 화면을")),b=$("log").getBoundingClientRect();return Math.round(e.getBoundingClientRect().top-b.top);});assert.ok(first>=0&&first<40,String(first));
    await wait(1300);await p.press("#backGo");await home(p);same(await p.js(()=>document.querySelectorAll("#page .p-news").length),0);await p.reload();await home(p);await p.shows("#page","지금은 모두 쉬고");same(await p.js(()=>document.querySelectorAll("#page .p-news").length),0);
    // One that ends while it is looked at elsewhere is told, and leads there.
    await go(p,"#/g/g1/a/12");p.s.shop.replies.unshift({...p.s.shop.replies[0],id:570,node:20,name:"docs",created_ms:Date.now()-60000,finished_ms:Date.now(),title:"새 일",first:"다 적었어요."});p.s.shop.rev++;p.s.shop.tag++;await p.js(()=>{kick();});
    await p.shows("#toast","docs가 답했어요");await p.press("#toast button");await reach(p,"#/g/g1/a/20?r=570");await p.end();
    // A phone connected just now: what was there is not new.
    const s=await new Stage("fresh").start(),q=await fx.page(390,844);await q.open(s.url);await q.js(d=>{localStorage.setItem("wovi.device",d);},(await import("./stage.mjs")).KEPT);await q.reload();await q.shows("#page","지난 답");same(await q.js(()=>document.querySelectorAll("#page .p-news,.p-count").length),0);await q.close();await s.stop();
    return "답은 첫 줄부터 열리고 1초 보이면 읽은 것, 새로고침해도 남고, 처음 연결한 휴대폰에는 없음. 끝나면 알림";
  },
  // 8.9.5.
  async closed(fx){
    const p=await on(fx,"base"),opened=()=>p.s.shop.posts.filter(x=>x.path==="open").length;
    await p.press(".p-where");await p.press("#sheet .p-line","새 이름 짓기");await reach(p,"#/g/g3");await p.shows("#page","열면 남은 작업이 이어져요");await p.shows("#page","부르기 쉬운 이름");
    same(await p.js(()=>[document.querySelectorAll("#page .p-item button,button.p-item").length,!!$("talkGo"),!!document.querySelector("#talkGo")]),[0,false,false]);
    await p.press("[data-to=map]");await p.shows("#page","아직 열지 않은 그래프예요");await p.reload();await p.shows("#page","아직 열지 않은 그래프예요");await go(p,"#/g/g3/a/1");await p.shows("#page","아직 열지 않은 그래프예요");same(opened(),0);
    await go(p,"#/g/g3");await p.press("#page .p-big","열기");await until("열림",()=>opened()===1);await until("홈",async()=>!/열지 않은/.test(await p.text("#page")||"열지 않은"));await p.end();
    const n=await on(fx,"none");await n.shows("#page","아직 그래프가 없어요");same(await n.js(()=>!!document.querySelector("#talkGo")),false);await n.end();
    const m=await on(fx,"empty");await m.shows("#page","에이전트가 없어요");same(await m.js(()=>!!document.querySelector("#talkGo")),false);await m.end();
    return "열지 않은 그래프는 [열기]로만 열림. 그래프나 에이전트가 없으면 말하기가 없음";
  },
  // 8.9.8.
  async cut(fx){
    const p=await on(fx,"many");p.s.down=true;await p.js(()=>{conn.since=Date.now()-60000;kick();});await p.shows("#connBand","PC에 연결할 수 없어요");
    same(await p.js(()=>[document.querySelector(".p-pill").disabled,document.querySelector("#talkGo").disabled]),[true,false]);await p.shot("390-끊긴-홈");same(await looks(p),[]);
    await p.press("#talkGo");await reach(p,"#/g/g1/a/1");await p.type("연결되면 보낼 글");same(await p.js(()=>[$("msg").value,$("send").disabled]),["연결되면 보낼 글",true]);await p.js(()=>document.activeElement.blur());await p.press("#backGo");await p.shows("#page","정해 주실 것이 3개");
    p.s.down=false;await p.press("#connBand button","다시 시도");await until("이어짐",()=>p.js(()=>!$("connBand").classList.contains("on")));await p.press("#talkGo");same(await p.value("#msg"),"연결되면 보낼 글");await p.press("#send");await until("보냄",()=>p.s.shop.posts.some(x=>x.path==="node/1/message"&&(x.body.content||x.body.text)==="연결되면 보낼 글"));await p.end();
    return "끊긴 채 옮겨도 내용이 보이고, 바꾸는 단추만 막히고, 쓴 글이 남아 이어지면 보냄";
  },
  // 8.9.10: what there was is where 8.8 says.
  async there(fx){
    const p=await on(fx,"busy"),posts=()=>p.s.shop.posts.map(x=>x.path);
    await p.press("#moreGo");await p.press("#sheet button","주고받은 일 모두 보기");await reach(p,"#/g/g1/requests");await p.shows("#timeline","배송이 어디쯤인지");await p.press("#backGo");await reach(p,"#/g/g1");
    // What `⋯` offers goes with what is so: nothing to stop any more, and then something again.
    await p.press("#moreGo");await p.shows("#sheet","모두 중지");const were=p.s.shop.people.filter(n=>n.status==="running"||n.queued).map(n=>[n,n.status,n.queued]);
    for(const [n] of were)Object.assign(n,{status:"idle",queued:0});p.s.shop.tag++;await p.js(()=>{kick();});await until("없어짐",()=>p.js(()=>!$("sheet").textContent.includes("모두 중지")));
    for(const [n,status,queued] of were)Object.assign(n,{status,queued});p.s.shop.tag++;await p.js(()=>{kick();});await p.shows("#sheet","모두 중지");await p.type("\uE00C");await wait(250);
    // Wider, and narrow again: nothing of the one stays in the other.
    await p.size(1200,800);await until("넓은 화면",()=>p.js(()=>!["page","bottom","topbar"].some(id=>$(id).getClientRects().length)));await p.size(390,844);await home(p);
    await p.press("#page .p-kid","design-lead");await reach(p,"#/g/g1/a/7");await p.press("#stopGo");await p.shows("#sheet","design-lead의 일을 중지할까요?");await p.shows("#sheet","손님이 결제를 끝내기까지");await p.press("#sheet button","모두 보기");await p.shows("#sheet","배송 날짜는 고르지 않아도");
    await p.press("#sheet button","계속하기");await wait(300);same(posts(),[]);await p.press("#moreGo");await p.shows("#sheet","실행 환경: Claude");await p.press("#sheet button","하던 일 중지");await p.press("#sheet .p-big","중지");await until("중지",()=>posts().includes("node/7/stop"));await p.shows("#toast","중지했어요");
    await p.press("#moreGo");await p.press("#sheet button","그래프에서 보기");await reach(p,"#/g/g1/map");await p.shows(".p-picked","design-lead");await p.press(".p-picked .p-pal","design-lead");await reach(p,"#/g/g1/a/7");
    await go(p,"#/g/g1/a/20");await p.press("#queue button","내 메시지 1개가 기다려요");await p.press("#queue button","취소");await until("취소",()=>posts().includes("request/564/cancel"));
    await go(p,"#/g/g1/a/41");await p.press("#msg");await p.type("이것도 봐 주세요");await p.press("#steerBand button","지금 전하기");await until("전함",()=>posts().includes("node/41/steer"));
    await p.js(()=>document.activeElement.blur());same(await p.js(()=>!$("attach").hidden),true);await go(p,"#/g/g1");
    await p.press("#moreGo");await p.press("#sheet button","모두 중지");await p.shows("#sheet","이 그래프의 에이전트를 모두 중지할까요?");await p.press("#sheet .p-big","모두 중지");await until("모두",()=>posts().includes("stop_all"));
    p.s.shop.set(31,{archived:true});await p.js(()=>{kick();});await wait(250);await p.press(".p-whom");await p.shows("#sheet","누구에게 말할까요?");assert.ok(!(await p.text("#sheet")).includes("prices"));await p.type("\uE00C");await wait(250);
    await p.press("[data-to=map]");await p.press('.p-picked [aria-label="닫기"]');await p.press("#page .p-rest","보관한 에이전트 1명");await p.shows("#page","prices");await go(p,"#/g/g1");
    await p.press("#moreGo");await p.press("#sheet button","이 기기 연결 끊기");await p.shows("#sheet","이 기기의 연결을 끊을까요?");await p.press("#sheet .p-big","연결 끊기");await p.shows("#connect","연결 코드");await p.end();
    return "주고받은 일, 중지(맡긴 글), 그래프에서 보기, 취소, 지금 전하기, 모두 중지, 보관, 연결 끊기";
  },
};
const names=Object.keys(parts).filter(n=>!only||only.includes(n)),failed=[];
// Two at a time: each has a Firefox of its own, and pages in windows of their own are not hidden.
await Promise.all([0,1].map(async()=>{
  const fx=new Browser();fx.kind="window";await fx.start();
  try{for(;;){
    const name=names.shift();if(!name)return;
    try{const said=await parts[name](fx);assert.deepEqual(fx.errors.splice(0).filter(e=>!/NetworkError|network/i.test(e)),[]);done.push(name);console.log(`${name} ✓ ${said}`);}
    catch(e){failed.push(name);console.log(`${name} ✗ ${e.stack.split("\n").slice(0,14).join("\n")}\n${fx.errors.splice(0).join("\n")}`);}
  }}finally{await fx.stop();}
}));
console.log(failed.length?`실패 ${failed.join(", ")}`:`모두 ${done.length}개 통과`);process.exit(failed.length?1:0);
