// What the checks of the phone's screens in Firefox have in common: a phone in front of a `Shop`,
// its fingers, and what must be so of every screen. `run` does the parts named on the command line.
import assert from "node:assert/strict";
import {Browser,until,wait} from "./world.mjs";
import {Stage} from "./stage.mjs";
export const same=(a,b,...why)=>assert.deepEqual(JSON.parse(JSON.stringify(a??null)),b,...why);
// Until nothing is on its way in any more.
export const still=p=>until("멈춤",()=>p.js(()=>!document.getAnimations().some(a=>a.playState==="running"&&a.effect.getTiming().iterations!==Infinity)));
// A phone on a stage of its own, at `hash`.
export async function on(fx,state,hash="#/",{width=390,height=844,user,stage}={}){
  const s=stage||await new Stage(state).start(),p=await s.phone(fx,width,height,user);
  await p.open(s.url+hash);await until("그려짐",()=>p.js(()=>!!document.querySelector("#topbar .p-top")&&!connect.on&&(!!document.querySelector("#page .p-hello,#page .p-ask")||!$("work").hidden||!!document.querySelector(".p-graph,.p-course1"))));
  await p.js(()=>document.fonts.ready.then(()=>new Promise(r=>setTimeout(r,320))));
  await still(p);
  // Not while a sheet or a page is still coming in: what is pressed moves.
  const press=p.press.bind(p),tap=p.tap,js=p.js.bind(p);p.press=async(...a)=>{await still(p);return tap.call({js,press},...a);};
  p.at=()=>p.js(()=>location.hash);p.s=s;
  p.end=async()=>{await p.close();if(!stage)await s.stop();};
  return p;
}
export const reach=(p,hash)=>until("주소 "+hash,async()=>await p.at()===hash).catch(async e=>{throw new Error(`${e.message} ${await p.at()} ${(await p.text("#app")||"").slice(0,500)}`);});
export const go=async(p,hash)=>{await p.js(h=>{location.hash=h;},hash);await wait(350);await still(p);};
export const back=async p=>{await p.js(()=>{history.back();});await wait(350);};
export const home=p=>p.shows("#page h1",/./);
// What is wrong with what shows: too wide, too small for a finger, or words over words.
export const looks=p=>p.js(()=>{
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

export async function run(parts){
  const only=process.argv[2]?process.argv[2].split(","):null,done=[],names=Object.keys(parts).filter(n=>!only||only.includes(n)),failed=[];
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
}
