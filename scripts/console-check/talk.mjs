// The `자(PC)` criteria of docs/phone-screens-spec.md 9.7 but for the photos (photos.mjs), in this
// PC's Firefox:
//   node scripts/console-check/talk.mjs [opens,busy,…]
// As home.mjs: from the source, on a `Shop`, with no backend. Pictures go to ~/.cache/wovi-mobile-shots.
import assert from "node:assert/strict";
import {until,wait} from "./world.mjs";
import {back,go,home,looks,on,reach,run,same} from "./hand.mjs";
const HEAD="#/g/g1/a/1";
const LONG="결제를 두 단계로 줄였어요.\n\n"+Array.from({length:40},(_,i)=>`${i+1}번째 문단이에요. 주소는 지난번 것이 먼저 보이고, 배송 날짜는 고르지 않아도 돼요. 손님은 두 번만 누르면 주문이 끝나요.`).join("\n\n")+"\n\n여기가 끝이에요.";
// How far a line of the log is from its top; `null`: it isn't there.
const from=(p,words,what=".p-answer")=>p.js((words,what)=>{
  const e=[...document.querySelectorAll("#log "+what)].find(e=>e.textContent.includes(words));if(!e)return null;
  const at=what.includes("p-answer")?e.previousElementSibling:e;return Math.round(at.getBoundingClientRect().top-$("log").getBoundingClientRect().top);
},words,what);
const where=p=>p.js(()=>Math.round($("log").scrollTop)),end=p=>p.js(()=>Math.round($("log").scrollHeight-$("log").scrollTop-$("log").clientHeight));
const scroll=(p,to)=>p.js(async to=>{const b=$("log");b.scrollTop=to<0?b.scrollHeight:to;await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));},to);
const kick=async p=>{p.s.shop.tag++;await p.js(()=>{kick();});};
const near=async(what,want,by=2)=>{let last;await until(`${want} 가까이`,async()=>{last=await what();return last!==null&&Math.abs(last-want)<=by;}).catch(()=>{throw new Error(`${want}이어야 하는데 ${last}`);});};

const chart=(way,names)=>`\`\`\`mermaid\nflowchart ${way}\n${names.map((n,i)=>`  n${i}["${n}"]${i?`\n  n${i-1} --> n${i}`:""}`).join("\n")}\n\`\`\``;
const DOWN=chart("TD",["장바구니","주소와 배송","결제","창고에 넘기기","포장","송장 붙이기","보내기","도착"]),SIDE=chart("LR",["주문 받기","재고 확인","결제 확인","포장","보내기"]);
const later=shop=>{let go;shop.easel=new Promise(r=>{go=r;});return ()=>{shop.easel=null;go();};};
const pictures=p=>p.js(()=>document.querySelectorAll("#log .flow svg").length),drawn=(p,n=1)=>until(n+"개의 그림",async()=>await pictures(p)===n);
const at=p=>p.js(()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(()=>r([location.hash,Math.round($("log").scrollTop),history.state&&history.state.d||0,!!(history.state&&history.state.sheet),$("sheet").open])))));

// Its first line is further back than the log that is asked for: whose it is, the PC says.
async function longTurn(fx){
  const p=await on(fx,"deep",HEAD);await p.shows("#log .p-alone","시험을 하나씩");await p.shows("#log .p-alone",/\d+단계 넘게/);await p.shows("#log .p-alone","중지");same(await looks(p),[]);
  p.s.shop.finish(1,553,LONG);await p.js(()=>{kick();});await until("답이 됨",()=>p.js(()=>!document.querySelector("#log .p-alone")));await near(()=>from(p,"결제를 두 단계로"),12);await p.end();
}

const parts={
  // 9.7.2: from the home, by its first line; the last line is far below.
  async opens(fx){
    const p=await on(fx,"quiet"),shop=p.s.shop;
    shop.jobs=[shop.job(571,571,null,null,1,"결제 단계를 줄여 줘",30,"running")];shop.finish(1,571,LONG);await p.js(()=>{kick();});
    await p.press("#page .p-item","결제를 두 단계로");await reach(p,HEAD+"?r=571");await near(()=>from(p,"결제를 두 단계로"),12);assert.ok(await end(p)>1500,"세 화면보다 긴 답");
    same(await p.js(()=>getComputedStyle(document.querySelector("#log .p-lead")).fontSize),"20px");
    // Nothing that comes later moves it, and the way down is one press.
    await kick(p);await wait(300);await near(()=>from(p,"결제를 두 단계로"),12);
    same(await p.js(()=>$("send").getAttribute("aria-label")),"맨 아래로");await p.press("#send");await until("맨 아래",async()=>await end(p)<3);await until("보내기",()=>p.js(()=>$("send").getAttribute("aria-label")==="보내기"));
    // Folded and unfolded, what is read stays.
    await scroll(p,await where(p)-30);const was=await from(p,"결제를 두 단계로");await p.js(()=>[...document.querySelectorAll("#log .p-tail .p-fold")].at(-1).click());await p.shows("#log","비용 $0.0123");same(await from(p,"결제를 두 단계로"),was);
    // To another screen and back: where it was, not where it began.
    await scroll(p,900);await go(p,"#/g/g1/a/20");await back(p);await near(()=>where(p),900);
    // A short one with what it answers.
    await go(p,HEAD+"?r=530");await near(()=>from(p,"사진을 여러 장",".p-mine"),12);await p.end();
    return "긴 답은 머리가 위에서 12px, 짧은 답은 내 말부터, 뒤로 가면 보던 자리, 맨 아래로 한 번";
  },
  // 9.7.2: one that comes while its request is looked at, from the end and from further up.
  async comes(fx){
    const p=await on(fx,"busy",HEAD),shop=p.s.shop;await until("맨 아래",async()=>await end(p)<3);
    await p.press("#msg");await p.type("그리고 이것");
    // It is written first: from its beginning, though the end grows out of sight.
    shop.set(1,{status:"running",does:"답을 쓰는 중"});shop.jobs=shop.jobs.filter(j=>j.id===553).map(j=>({...j,state:"running"}));
    for(const n of [300,1500,2700]){shop.drafts[1]=LONG.slice(0,n).slice(-2000);await kick(p);await until("자람 "+n,()=>p.js(n=>(document.querySelector("#log .p-draft")?.textContent.length||0)>n*.8,n));}
    await near(()=>from(p,"결제를 두 단계로"),12);
    shop.finish(1,553,LONG);await p.js(()=>{kick();});await until("답이 됨",()=>p.js(()=>!document.querySelector("#log .p-draft,#log .p-nowcard")));await near(()=>from(p,"결제를 두 단계로"),12);
    same(await p.js(()=>[document.activeElement.id,$("msg").value]),["msg","그리고 이것"]);await p.end();
    await longTurn(fx);
    // Read on in it: it stays there while it grows, and at its end once it is the answer.
    const r=await on(fx,"busy",HEAD);r.s.shop.drafts[1]=LONG.slice(0,1500);r.s.shop.set(1,{status:"running",does:"답을 쓰는 중"});r.s.shop.jobs=r.s.shop.jobs.filter(j=>j.id===553).map(j=>({...j,state:"running"}));await kick(r);await r.shows("#log .p-draft","결제를 두 단계로");
    await scroll(r,await where(r)+200);const at=await where(r);r.s.shop.drafts[1]=LONG.slice(0,2700).slice(-2000);await kick(r);await wait(300);await near(()=>where(r),at);await scroll(r,-1);
    // Looked at between the end of the writing and the answer, too.
    r.s.shop.drafts[1]="";await kick(r);await until("글이 빔",()=>r.js(()=>!document.querySelector("#log .p-draft")));
    r.s.shop.finish(1,553,LONG);await r.js(()=>{kick();});await until("답이 됨",()=>r.js(()=>!document.querySelector("#log .p-draft")&&!!document.querySelector("#log .p-tail")));await wait(200);assert.ok(await end(r)<3);await r.end();
    // Looking further up: not a pixel, but the arrow has a dot, and a line above says so when it is read past.
    const q=await on(fx,"busy",HEAD);await until("맨 아래",async()=>await end(q)<3);await scroll(q,200);const was=await where(q),seen=await from(q,"배송이 어디쯤",".p-mine");
    q.s.shop.finish(1,553,LONG);await q.js(()=>{kick();});await until("답이 옴",async()=>await from(q,"결제를 두 단계로")!==null);await wait(300);
    same([await where(q),await from(q,"배송이 어디쯤",".p-mine")],[was,seen]);same(await q.js(()=>[$("send").getAttribute("aria-label"),!!$("send").querySelector(".p-news")]),["맨 아래로",true]);
    await q.end();return "보는 동안 온 답은 머리부터, 쓰는 중에도 첫 줄부터, 위를 보고 있으면 그대로이고 단추에 점, 쓰던 글과 초점이 남음";
  },
  // 9.7.3.
  async far(fx){
    const p=await on(fx,"distant","#/g/g1/a/1?r=300"),pages=()=>p.s.shop.log.filter(x=>/node\/1\/log\?.*before=/.test(x.url)).length;
    await p.shows("#log","지금 대화 보기");await p.shows("#log","환불은 사흘 안에");await p.shows("#log","환불은 며칠");same([pages(),p.s.shop.log.filter(x=>x.url.endsWith("/request/300")).length],[5,1]);same(await looks(p),[]);
    same(await p.js(()=>document.querySelectorAll("#log .p-answer").length),1);await p.press("#log button","지금 대화 보기");await p.shows("#log","배송이 어디쯤인지");await until("맨 아래",async()=>await end(p)<3);
    // Older lines join what is folded at the top: what is read stays.
    await scroll(p,0);const at=await from(p,"네, 한 상품에"),old=pages();assert.notEqual(at,null);
    await p.press("#log .older");await until("앞의 줄",()=>pages()>old);await wait(300);await near(()=>from(p,"네, 한 상품에"),at);
    await go(p,"#/g/g1/a/1?r=299");await p.shows("#log","정리된 답이라 볼 수 없어요");await p.press("#log button","지금 대화 보기");await p.shows("#log","배송이 어디쯤인지");await p.end();
    return "600줄 앞의 답은 다섯 번 뒤에 요청 하나로, 정리된 요청이면 까닭을 말함";
  },
  // 9.7.4.
  async busy(fx){
    const p=await on(fx,"busy",HEAD),rows=()=>p.js(()=>[...document.querySelectorAll("#log .p-nowcard .p-kid")].map(e=>e.textContent)),names=async()=>(await rows()).map(t=>/[a-z]+-?[a-z]*/.exec(t.replace(/^[A-Z]+/,""))[0]);
    await p.shows("#log .p-nowcard","4명의 답을 기다려요");await p.shows("#log .p-nowcard","시작한 지 13분");await p.shows("#log .p-nowcard","끝난 일 5개");same((await names()).sort(),["back-lead","design-lead","dev-lead","release"]);
    same(await looks(p),[]);await scroll(p,await where(p)-60);const was=await where(p);
    // One step at a time, and back the same way.
    await p.press("#log .p-nowcard .p-kid","dev-lead");await reach(p,"#/g/g1/a/3");await p.shows("#log .p-gave","head가 맡긴 일");same((await names()).sort(),["dev-core","dev-ui","qa-lead"]);
    await p.press("#log .p-nowcard .p-kid","qa-lead");await reach(p,"#/g/g1/a/10");await p.shows("#log .p-gave","dev-lead가 맡긴 일");same(await names(),["qa-test"]);
    await p.press("#log .p-nowcard .p-kid","qa-test");await reach(p,"#/g/g1/a/11");await p.shows("#log .p-alone","결제 시험 34개");same(await p.js(()=>!!document.querySelector("#log .p-nowcard")),false);
    await p.press("#log .p-alone button","중지");await p.shows("#sheet","중지할까요?");await p.press("#sheet button","계속하기");await wait(300);same(p.s.shop.posts,[]);
    // Who gave it: up again, that way too.
    await p.press("#log .p-peer");await reach(p,"#/g/g1/a/10");await back(p);await back(p);await back(p);await back(p);await reach(p,HEAD);await near(()=>where(p),was);await p.end();
    const q=await on(fx,"base","#/g/g1/a/7");await q.press("#log .p-gave .p-fold","맡긴 글 모두 보기");await q.shows("#log .p-gave","배송 날짜는 고르지 않아도 되게 하기");same(await looks(q),[]);await q.press("#log .p-gave .p-fold","맡긴 글 접기");await until("접힘",async()=>!/고르지 않아도/.test(await q.text("#log .p-gave")));
    await q.press("#log .p-between .p-fold");await q.shows("#log .p-steps","결제 화면을 고쳐요");same(await looks(q),[]);
    await go(q,HEAD);await q.press("#log .p-asks button,#log .p-card button","주문할 수 있게 하기");same(q.s.shop.posts,[]);await q.end();
    return "카드에 바로 맡긴 넷만, 한 단계씩 셋까지 내려가고, 뒤로 네 번이면 보던 자리, 맡긴 글이 그 자리에서 펼쳐짐";
  },
  // 9.7.6, and every state at three sizes.
  async above(fx){
    for(const [width,height] of [[390,844],[320,640],[844,390]]){
      const p=await on(fx,"base",HEAD,{width,height}),edges=()=>p.js(()=>{const a=$("above").getBoundingClientRect(),l=$("log").getBoundingClientRect();return [Math.round(l.top-a.bottom),Math.round(a.height)];});
      await p.shows("#above","새 답");const [gap,tall]=await edges();same(gap,0,`${width}`);assert.ok(tall>=44);same(await looks(p),[],`${width}`);await p.shot(`${width}-대화-새-답-줄`);
      const top=await p.js(()=>$("log").getBoundingClientRect().top);await p.press("#above button");await near(()=>from(p,"배송 조회 화면을"),12);await until("줄이 없어짐",()=>p.js(()=>$("above").hidden));
      same(Math.round(top-await p.js(()=>$("log").getBoundingClientRect().top)),tall);await p.end();
    }
    for(const [width,height] of [[320,640],[844,390]])for(const [state,hash] of [["busy",HEAD],["crowd","#/g/g1/a/7"],["busy","#/g/g1/a/20"],["busy","#/g/g1/a/12"],["fresh",HEAD+"?r=536"],["first",HEAD],["error",HEAD],["limit","#/g/g1/a/41"]]){
      const p=await on(fx,state,hash,{width,height});same(await looks(p),[],`${width} ${state} ${hash}`);await p.end();
    }
    return "못 본 답의 줄은 글을 그 높이만큼 내림(390·320·844), 여덟 모습이 두 크기에서 넘치지 않음";
  },
  // 9.2 and 9.4: said, and what the box does.
  async says(fx){
    const p=await on(fx,"quiet");await p.press("#talkGo");await reach(p,HEAD);same(await p.js(()=>[document.activeElement.id,$("msg").placeholder]),["msg","head에게 말하기"]);
    const tall=()=>p.js(()=>Math.round(document.querySelector("#composer .field, .field").getBoundingClientRect().height));same(await tall(),48);
    await p.type(Array(8).fill("한 줄").join("\uE008\uE007\uE000"));const five=await tall();assert.ok(five>48&&five<=160,`${five}`);
    await p.js(()=>{$("msg").value="선물 포장도 되게 해 줘";$("msg").oninput();});
    // Shown before the answer is there; then its time.
    let goOn=null;p.s.shop.hold=new Promise(r=>{goOn=r;});await p.tap("#send");await p.shows("#log",/선물 포장도[\s\S]*보내는 중…/);same(await p.value("#msg")===""||await p.js(()=>$("msg").classList.contains("p-gone")),true);goOn();p.s.shop.hold=0;
    await until("시각",()=>p.js(()=>{const e=[...document.querySelectorAll("#log .p-mine")].at(-1);return e.textContent.includes("선물 포장")&&/(오전|오후)/.test(e.textContent);}));await wait(500);
    same(await p.js(()=>[...document.querySelectorAll("#log .p-mine")].filter(e=>e.textContent.includes("선물 포장")).length),1);same([await p.value("#msg"),p.s.shop.posts.length],["",1]);assert.ok(await end(p)<3);
    // One that doesn't go: the words are in the box again.
    await p.press("#msg");await p.type("리본도");p.s.down=true;await p.tap("#send");await p.shows("#sendFail",/./);same(await p.value("#msg"),"리본도");same(await p.js(()=>[...document.querySelectorAll("#log .p-mine")].some(e=>e.textContent.includes("리본도"))),false);p.s.down=false;await p.end();
    // `⋯`: all of it unfolded, and folded.
    const q=await on(fx,"fresh",HEAD);await q.press("#moreGo");await q.shows("#sheet","그래프에서 보기");await q.press("#sheet button","접힌 줄 모두 펼치기");await until("펼쳐짐",()=>q.js(()=>document.querySelectorAll("#log .p-steps").length>0&&!$("sheet").open));
    await wait(300);await q.press("#moreGo");await q.press("#sheet button","펼친 줄 모두 접기");await until("접힘",()=>q.js(()=>!document.querySelector("#log .p-steps")));await wait(300);
    // Put away: read, and not spoken to.
    q.s.shop.set(20,{archived:true});await go(q,"#/g/g1/a/20");await q.shows("#putAway","보관한 에이전트예요");same(await q.js(()=>!!$("msg").getClientRects().length),false);same(await looks(q),[]);await q.end();
    return "보낸 말이 바로 서고 시각으로 바뀜, 못 보내면 칸으로 돌아옴, 다섯 줄까지, 모두 펼치기·접기, 보관한 에이전트";
  },
  // 12.4 and 12.6.6 in this chat: an answer from its first line, whose flowchart comes late.
  async draws(fx){
    const ask=(p,text)=>{const s=p.s.shop;s.jobs=[s.job(571,571,null,null,1,"주문은 어떤 순서로 처리돼?",30,"running")];s.finish(1,571,text);return p.js(()=>{kick();});};
    for(const [name,text] of [["긴 답",`순서는 이래요.\n\n${DOWN}\n\n${LONG}`],["그림이 와야 길어지는 답",`순서는 이래요.\n\n${DOWN}`]])for(const [width,height] of [[390,844],[320,640]]){
      const p=await on(fx,"quiet","#/g/g1",{width,height}),come=later(p.s.shop),top=()=>from(p,"순서는 이래요");await ask(p,text);
      await p.press("#page .p-item","순서는 이래요");await reach(p,HEAD+"?r=571");await p.shows("#log","그리는 중…");const was=await top(),far=await end(p);assert.ok(was>=0&&was<height-150,`${name} ${was}`);if(name==="긴 답")assert.ok(Math.abs(was-12)<=1,String(was));if(name!=="긴 답")assert.ok(far<60,`${name} ${far}`);
      await kick(p);await wait(200);const still=await top();assert.ok(Math.abs(still-was)<=1,`${name} ${width}: ${was} → ${still}`);
      come();await drawn(p);await wait(100);const now=await top();assert.ok(Math.abs(now-was)<=1,`${name} ${width}: 그림이 온 뒤 ${was} → ${now}`);assert.ok(await end(p)>far+100);
      await kick(p);await wait(300);const then=await top();assert.ok(Math.abs(then-was)<=1,`${name} ${width}: 그다음 ${was} → ${then}`);same(await p.js(()=>$("send").getAttribute("aria-label")),"맨 아래로");same(await looks(p),[],name);
      if(name==="긴 답")await p.shot(`${width}-대화-순서도`);await p.end();
    }
    // So long that a little of its end is out of sight: the next look doesn't go there by itself.
    const text=LONG.split("\n\n").slice(0,8).join("\n\n");let left=0;
    for(const more of [0,-30]){
      const p=await on(fx,"quiet","#/g/g1",{height:600+(more?left+more:0)});await ask(p,text);await p.press("#page .p-item","결제를 두 단계로");await reach(p,HEAD+"?r=571");await near(()=>from(p,"결제를 두 단계로"),12);
      left=await end(p);if(more){same(left,-more);await kick(p);await wait(300);await near(()=>from(p,"결제를 두 단계로"),12);}else assert.ok(left>60,`${left}`);await p.end();
    }
    // Away and back, with no box to write in on either side: where it was.
    const a=await on(fx,"quiet","#/g/g1");await ask(a,"짧은 답이에요.");for(const id of [1,20])a.s.shop.set(id,{archived:true});await go(a,HEAD+"?r=571");await a.shows("#log","짧은 답이에요.");await wait(200);
    const place=await where(a);assert.ok(place>100,`${place}`);await go(a,"#/g/g1/a/20");await a.shows("#putAway","보관한 에이전트예요");await back(a);await a.shows("#log","짧은 답이에요.");await wait(200);same(await where(a),place);await a.end();
    // Its answer and the next request at once: what is written then is followed as ever.
    const q=await on(fx,"busy",HEAD),shop=q.s.shop;await until("맨 아래",async()=>await end(q)<3);shop.finish(1,553,"짧은 답이에요.");
    const id=shop.sayTo("g1",1,"다음 것도 해 줘");shop.jobs=[shop.job(id,id,null,null,1,"다음 것도 해 줘",0,"running")];shop.set(1,{status:"running",does:"답을 쓰는 중"});await q.js(()=>{kick();});await q.shows("#log","짧은 답이에요.");await q.shows("#log","다음 것도 해 줘");
    shop.drafts[1]=LONG.slice(0,1500);await kick(q);await q.shows("#log .p-draft","결제를 두 단계로");await near(()=>from(q,"결제를 두 단계로"),12);await q.end();
    // At the end of the log, where nobody was led to an answer: it stays the end.
    const e=await on(fx,"quiet"),come=later(e.s.shop);await ask(e,`순서는 이래요.\n\n${DOWN}`);await go(e,HEAD);await e.shows("#log","그리는 중…");await scroll(e,0);await scroll(e,-1);come();await drawn(e);await wait(100);assert.ok(await end(e)<3);await e.end();
    return "첫 줄부터 열린 답은 그림이 늦게 와도 그대로(길거나, 그림이 와야 길어지거나), 끝을 보고 있으면 끝";
  },
  // 12.4 while it is written: said, drawn once its block is whole, and nothing of it starts anew.
  async writes(fx){
    const p=await on(fx,"busy",HEAD),shop=p.s.shop;shop.set(1,{status:"running",does:"답을 쓰는 중"});shop.jobs=shop.jobs.filter(j=>j.id===553).map(j=>({...j,state:"running"}));
    const write=async t=>{shop.drafts[1]=t;await kick(p);},head="주문은 이렇게 지나가요.\n\n";
    await write(head+"```mermaid\nflow");await p.shows("#log .p-draft","순서도를 쓰는 중…");same(await p.js(()=>document.querySelectorAll("#log .p-draft .code").length),0);
    await write(head+SIDE.slice(0,90));await wait(200);await p.shows("#log .p-draft","순서도를 쓰는 중…");same(await pictures(p),0);same(await looks(p),[]);assert.ok(await end(p)<3);await p.shot("390-대화-순서도-쓰는-중");
    await write(head+SIDE+"\n\n그다음은");await drawn(p);
    // Looked at while more is written: the same picture, where it was pushed to.
    await p.js(()=>{window.was=document.querySelector("#log .flow svg");document.querySelector("#log .flow-wide").scrollLeft=230;});await write(head+SIDE+"\n\n그다음은 창고예요. "+LONG.slice(0,900));await p.shows("#log .p-draft","그다음은 창고예요");await wait(200);
    same(await p.js(()=>[document.querySelector("#log .flow svg")===window.was,document.querySelector("#log .flow-wide").scrollLeft]),[true,230]);await near(()=>from(p,"주문은 이렇게"),12);
    // And the answer that comes of it has the picture at once.
    const asked=()=>shop.log.filter(x=>x.url==="/api/drawing/flow").length,n=asked();shop.finish(1,553,head+SIDE+"\n\n"+LONG);await p.js(()=>{kick();});await until("답이 됨",()=>p.js(()=>!document.querySelector("#log .p-draft")&&!!document.querySelector("#log .p-tail")));same([await pictures(p),asked()],[1,n]);await near(()=>from(p,"주문은 이렇게"),12);await p.end();
    return "쓰는 동안 순서도를 쓰는 중…, 다 쓴 그림은 바로 그려져 그대로 남고, 답이 되어도 다시 부르지 않음";
  },
  // What fills the screen and what comes from below, one after the other: one way back out of all.
  async layers(fx){
    const p=await on(fx,"quiet","#/g/g1"),s=p.s.shop;s.jobs=[s.job(571,571,null,null,1,"주문은 어떤 순서로 처리돼?",30,"running")];s.finish(1,571,`순서는 이래요.\n\n${LONG.slice(0,900)}\n\n${DOWN}\n\n${LONG}`);await p.js(()=>{kick();});
    await p.press("#page .p-item","순서는 이래요");await reach(p,HEAD+"?r=571");await p.js(()=>{document.querySelector("#log .flow-slot").scrollIntoView({block:"center"});});await drawn(p);await p.js(()=>{document.querySelector("#log .flow-foot").scrollIntoView({block:"center"});});await wait(200);
    const was=await at(p);same(was.slice(2),[1,false,false]);
    const open={flow:()=>p.press("#log .flow .more","크게 보기"),more:()=>p.press("#moreGo"),photo:()=>p.js(()=>{const c=document.createElement("canvas");c.width=90;c.height=60;viewPhoto({name:"a.jpg",data:c.toDataURL("image/jpeg")});})};
    const says={flow:"순서도 크게 보기",more:"head",photo:"보낸 사진 a.jpg"},shown=()=>p.js(()=>$("sheet").open?$("sheet").getAttribute("aria-label"):null);
    const full=()=>p.js(()=>[...$("sheet").classList].sort());
    const shut={back:()=>back(p),esc:()=>p.type("\uE00C"),press:()=>p.js(()=>{closeSheet();})};
    let n=0;const ways=Object.values(shut);
    for(const name of ["flow","more","flow","photo","flow","flow","more","photo","photo","flow"]){
      await open[name]();await until(says[name],async()=>await shown()===says[name]);same(await full(),{flow:["flow-big","p-full"],more:[],photo:["p-full"]}[name],name);
      if(name==="flow")same(await p.js(()=>{const r=document.querySelector(".flow-room"),q=r.getBoundingClientRect();return [Math.round(q.bottom)===innerHeight,r.clientWidth===innerWidth,document.querySelector(".flow-bar").getBoundingClientRect().top,$("sheet").scrollHeight===innerHeight,getComputedStyle($("sheet")).backgroundColor];}),[true,true,0,true,"rgb(38, 37, 34)"]);
      if(!n&&name==="flow")await wait(400),await p.shot("390-순서도-크게-보기");
      await ways[n++%3]();await until("닫힘",async()=>await shown()===null);await wait(150);same(await at(p),was,`${n}번째 ${name}`);same(await full(),[]);
    }
    // One right after the other, before the step back of the first was done.
    await open.flow();await p.js(()=>{closeSheet();openMore();});await wait(200);same([await shown(),(await at(p)).slice(2)],["head",[2,true,true]]);await back(p);same(await at(p),was);
    await open.more();await p.js(()=>{closeSheet();document.querySelector("#log .flow-foot").lastElementChild.click();closeSheet();});await wait(200);same(await at(p),was);
    // Forward again into one that was closed: nothing opens, and it is the same place.
    await p.js(()=>{history.forward();});await wait(300);same(await at(p),was);
    // Out of an open one to another address, and back: the chat, and its place.
    await open.flow();await go(p,"#/g/g1/a/20");same([(await at(p))[0],await shown(),await p.js(()=>S.route.agent)],["#/g/g1/a/20",null,20]);
    await back(p);await wait(150);same([await at(p),await p.js(()=>S.route.agent)],[was,1]);
    // Once more, and it is the screen before.
    await open.flow();await back(p);same(await at(p),was);await back(p);await reach(p,"#/g/g1");await home(p);await p.end();
    return "크게 보기·⋯·사진을 번갈아 열 번: 뒤로, Esc, ×마다 보던 자리, 겹쳐 눌러도 한 걸음, 한 번 더 뒤로 가면 홈";
  },
};
await run(parts);
