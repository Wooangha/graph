// The photos this phone sent (phone screens spec 9.5). The phones' port gives out no file of the
// PC, so what stands over a message is a small picture this page made itself of what it sent, and
// kept in this browser: `IndexedDB` "wovi", its store "thumbs". Whatever goes wrong here, the
// attachment is a name as before, and nothing is said.
//
// One is {device, graph, agent, request, at, name, ms, data}. `at`: which of the message's
// attachments it is, `data`: a `data:` address.
const THUMB_SIDE=480,THUMBS_MOST=200,THUMBS_BYTES=10*MB,THUMBS_MS=30*864e5;
const THUMB_KEY=["device","graph","agent","request","at"];
// What the PC writes as a picture, by its name (`is_image_path`).
const PICTURE_NAME=/\.(png|jpe?g|webp|gif|bmp)$/i;
// What was read of the store: `by` message, its photos in their order. `asked`: the messages that
// were looked for, as most were sent from elsewhere. `due`: it is being read.
function noThumbs(){return {by:new Map(),asked:new Set(),due:false};}
let thumbs=noThumbs();
function messageKey(graph,agent,request){return JSON.stringify([graph,agent,request]);}
// Only what this page makes ever becomes a picture, also when it comes out of the store.
function isThumb(data){return typeof data==="string"&&/^data:image\/jpeg;base64,[A-Za-z0-9+/]+={0,2}$/.test(data);}

// ── the store ──
let thumbTurn=Promise.resolve();
// `work(store, say)` in a transaction of its own, one after the other; what it said once all of it
// is written.
function inThumbs(work){
  const mine=thumbTurn.then(()=>new Promise((ok,no)=>{
    const ask=window.indexedDB.open("wovi",1);
    ask.onupgradeneeded=()=>ask.result.createObjectStore("thumbs",{keyPath:THUMB_KEY});
    ask.onerror=()=>no(ask.error);
    ask.onsuccess=()=>{
      const db=ask.result;let said;
      try{
        const t=db.transaction("thumbs","readwrite");
        t.oncomplete=()=>{db.close();ok(said);};
        t.onabort=()=>{db.close();no(t.error);};
        work(t.objectStore("thumbs"),v=>{said=v;});
      }catch(e){db.close();no(e);}
    };
  }));
  thumbTurn=mine.catch(()=>{});
  return mine;
}
function allThumbs(store,then){const ask=store.getAll();ask.onsuccess=()=>then(ask.result);}
function dropThumbs(store,some){for(const p of some)store.delete(THUMB_KEY.map(k=>p[k]));}
// Those that have to go: of another device, too old, and the oldest of too many or too much.
function staleThumbs(all,of,now){
  let count=0,bytes=0;
  return all.slice().sort((a,b)=>b.ms-a.ms||a.at-b.at).filter(p=>{
    if(p.device!==of||!(now-p.ms<THUMBS_MS)||!isThumb(p.data))return true;
    count++;bytes+=p.data.length;
    return count>THUMBS_MOST||bytes>THUMBS_BYTES;
  });
}
// When the page is opened, and when this is another device from now on. What counts is the device
// that is kept: another tab may know better than this one.
function tidyPhotos(){
  thumbs=noThumbs();
  if(PHONE_PORT)inThumbs(store=>allThumbs(store,all=>{const d=readDevice();dropThumbs(store,staleThumbs(all,d&&d.id,Date.now()));})).catch(()=>{});
}
// The store is emptied, not deleted: that would wait for the other tabs.
function forgetPhotos(){
  thumbs=noThumbs();
  if(PHONE_PORT)inThumbs(store=>{store.clear();}).catch(()=>{});
}

// ── a message went ──
// The request that this message became. None when its words joined one, or answered a question:
// the number is of something else then, whose photos stay.
function requestMade(how,done){
  if(how==="steer")return done.queued??null;
  return done.answered&&done.answered.length?null:done.request_id??null;
}
// A name as the PC keeps it (`sanitize_name`), but for what hardly any has: then it isn't the
// same as in the message, and stays a name.
function keptName(name){return name.replace(/[\u0000-\u001f\u007f-\u009f/\\:*?"<>|]/g,"_").replace(/^[\s.]+|[\s.]+$/g,"");}
async function keepPhotos(graph,agent,request,files){
  const of=device&&device.id,was=life,ms=Date.now();
  if(!PHONE_PORT||!of||!Number.isInteger(request))return;
  // Disconnected meanwhile, or connected anew, here or in another tab.
  const same=()=>{const d=readDevice();return was===life&&!!d&&d.id===of;};
  // The PC writes the pictures first, and then the other files.
  const sent=files.map(f=>({name:keptName(f.name),file:f.file})).filter(f=>PICTURE_NAME.test(f.name)),made=[];
  for(const [at,{name,file}] of sent.entries()){
    const data=file?await smallPicture(file):null;
    if(!same())return;
    if(data)made.push({device:of,graph,agent,request,at,name,ms,data});
  }
  if(!made.length)return;
  try{
    const left=await inThumbs((store,say)=>{
      for(const p of made)store.put(p);
      allThumbs(store,all=>{const gone=new Set(staleThumbs(all,of,Date.now()));dropThumbs(store,gone);say(all.filter(p=>!gone.has(p)));});
    });
    if(!same()){await inThumbs(store=>dropThumbs(store,made));return;}
    takeThumbs(left);render();
  }catch(e){}
}
async function smallPicture(file){
  let picture=null;
  try{
    picture=await createImageBitmap(file,{imageOrientation:"from-image"});
    const by=Math.min(1,THUMB_SIDE/Math.max(picture.width,picture.height)),c=el("canvas"),g=c.getContext("2d");
    c.width=Math.max(1,Math.round(picture.width*by));c.height=Math.max(1,Math.round(picture.height*by));
    // What is seen through would be black in a JPEG.
    g.fillStyle="#fff";g.fillRect(0,0,c.width,c.height);
    g.imageSmoothingQuality="high";g.drawImage(picture,0,0,c.width,c.height);
    const data=c.toDataURL("image/jpeg",.7);
    return isThumb(data)?data:null;
  }catch(e){return null;}
  finally{if(picture)picture.close();}
}

// ── over a message ──
function takeThumbs(all){
  const by=new Map();
  for(const p of all){
    if(!device||p.device!==device.id||!isThumb(p.data))continue;
    const key=messageKey(p.graph,p.agent,p.request);
    if(!by.has(key))by.set(key,[]);
    by.get(key).push(p);
  }
  for(const some of by.values())some.sort((a,b)=>a.at-b.at);
  thumbs.by=by;
}
async function readThumbs(){
  if(thumbs.due)return;
  const mine=thumbs;mine.due=true;
  try{
    const all=await inThumbs((store,say)=>allThumbs(store,say));
    if(mine===thumbs&&all.length){takeThumbs(all);render();}
  }catch(e){}
  mine.due=false;
}
// The photos of the log's line `e` for the chat, or `null`: an element, with `names`, those of its
// attachments that needn't be told as they are seen, and `look`, which is another once other
// photos show. They may come a moment later: then the page is rendered again.
function photosOf(graph,agent,e){
  if(!PHONE_PORT||!S.phone||!device||e.kind!=="UserIn"||e.joined||e.req_id==null)return null;
  const there=attachmentParts(e.text,e.cut).filter(p=>typeof p!=="string");
  if(!there.some(p=>p.image))return null;
  const key=messageKey(graph,agent,e.req_id),some=thumbs.by.get(key);
  if(!some){if(!thumbs.asked.has(key)){thumbs.asked.add(key);readThumbs();}return null;}
  // A phone may call every photo the same: one that isn't in its place, and none is sure.
  if(!some.every(p=>there[p.at]&&there[p.at].image&&there[p.at].file===p.name))return null;
  if(!some.box){
    const box=h("div",{class:"p-photos"+(some.length>1?" p-many":"")},some.map(p=>h("button",{class:"p-photo p-press","aria-label":`보낸 사진 ${p.name}, 크게 보기`,css:{"--shape":thumbShape(p.data)},on:()=>viewPhoto(p)},thumbPicture(p))));
    const at=new Set(some.map(p=>p.at));
    box.names=new Set(some.map(p=>p.name).filter(name=>there.every((f,i)=>f.file!==name||at.has(i))));
    box.look=some.map(p=>`${p.at}:${p.ms}`).join();
    some.box=box;
  }
  return some.box;
}
function thumbPicture(p){return isThumb(p.data)&&h("img",{src:p.data,alt:"",draggable:"false"});}
// Width by height, out of the JPEG's own head: so its room is there before the picture is.
function thumbShape(data){
  try{
    const b=atob(data.slice(23,23+16384)),two=i=>b.charCodeAt(i)*256+b.charCodeAt(i+1);
    for(let i=2;i+8<b.length;i+=2+two(i+2)){const mark=b.charCodeAt(i+1);if(mark>=0xc0&&mark<=0xc3)return two(i+7)/two(i+5)||1;}
  }catch(e){}
  return 1;
}
// All over the screen, a step of the history like every sheet.
function viewPhoto(p){
  openSheet(`보낸 사진 ${p.name}`,()=>h("button",{class:"p-view",key:"view","aria-label":"닫기",on:closeSheet},thumbPicture(p)),()=>$("sheet").classList.remove("p-full"));
  $("sheet").classList.add("p-full");
}
