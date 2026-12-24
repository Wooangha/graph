// Attachments (mobile spec 4.8, 11.3), on the phones' port only: chosen, made smaller, sent up in
// pieces, and shown as chips over the composer. Uploads go on while another screen is looked at.
//
// A file is {key, name, size, image, state, offset, id, file, thumb, why, maybe, gone}. `state`:
// `prepare` (being made smaller), `wait`, `up`, `done`, `failed`. `id`: its number on the PC.
// `file`: gone once the page was opened anew. `maybe`: a message with it got no answer,
// or the page was closed before one came.
// `gone`: it was all there, and the PC has it no more.
const PHOTO=/^image\/(jpe?g|hei[cf])$/i,PHOTO_NAME=/\.(jpe?g|hei[cf])$/i;
// What is written, by `draftKey`, as long as files that only this page has belong to it.
const written=new Map();
let fileCount=0;
function filesOf(d){return d.files||(d.files=[]);}
function unfinished(d){return filesOf(d).some(f=>f.state!=="done"&&f.state!=="failed");}
function hasFailed(d){return filesOf(d).some(f=>f.state==="failed");}

// ── kept over a page that is closed ──
// Only what is all on the PC can go on: of the rest it is said how many there were.
function savedDraft(d){
  const files=filesOf(d),done=files.filter(f=>f.state==="done");
  if(!d.text&&!d.tried&&!files.length&&!d.camera)return null;
  const v={text:d.text};
  for(const k of ["asNew","closed","tried","camera"])if(d[k])v[k]=d[k];
  if(done.length)v.files=done.map(f=>({id:f.id,name:f.name,size:f.size,image:f.image,...(f.maybe?{maybe:true}:{})}));
  if(files.length>done.length)v.lost=files.length-done.length;
  return v;
}
function keepDraft(key,d){
  if(filesOf(d).some(f=>f.file))written.set(key,d);else written.delete(key);
  drafts.set(key,savedDraft(d));
}
// What is written there, and with a page opened anew what became of its files (`said`).
function draftAt(key){
  const here=written.get(key);if(here)return here;
  const v=drafts.get(key)||{text:""};
  const d={text:String(v.text||""),asNew:v.asNew,closed:v.closed,tried:v.tried,files:[]};
  if(Array.isArray(v.files))d.files=v.files.map(f=>({key:"f"+(++fileCount),name:f.name,size:f.size,image:f.image,id:f.id,maybe:f.maybe||!!v.tried,offset:f.size,state:"done"}));
  d.said=lostWords(!!v.camera,v.lost);
  return d;
}

// ── choosing ──
// Whose files the picker brings: another chat may be open by then.
let picking=null;
function openInput(input){
  picking={key:draftKey(),mine:draft,life};
  // Android may throw the page away while the camera is open.
  if(input==="fromCamera"){draft.camera=true;keepDraft(picking.key,draft);}
  $(input).click();
}
function pickOver(){
  const p=picking;if(!p||p.life!==life||!p.mine.camera)return;
  p.mine.camera=false;keepDraft(p.key,p.mine);
}
function openPicker(){
  const d=$("sheet");d.replaceChildren();
  for(const [text,input] of [["사진 찍기","fromCamera"],["사진 고르기","fromPhotos"],["파일 고르기","fromFiles"]])
    d.append(button(null,text,()=>{d.close();openInput(input);}));
  d.append(el("p",null,"사진은 줄여서 보내요. 원본은 '파일 고르기'로 보내요"),button(null,"닫기",()=>d.close()));
  d.showModal();
}
for(const id of ["fromCamera","fromPhotos","fromFiles"]){
  const input=$(id),photo=id!=="fromFiles";
  input.addEventListener("change",()=>{
    const files=[...input.files],p=picking;
    // The same file again has to be a change, too.
    input.value="";pickOver();
    if(p&&p.life===life)addFiles(p.key,p.mine,files,photo);
  });
  input.addEventListener("cancel",pickOver);
}
// Says `text` over the composer, if that is what is written for the agent shown.
function sayFor(mine,text){if(mine===draft&&text)fail({text});}
// Other files are another message.
function changed(key,mine){mine.tried=null;mine.closed=false;keepDraft(key,mine);moved(mine);}
async function addFiles(key,mine,picked,photo){
  if(!picked.length||mine===draft&&fileLock())return;
  const was=life,said=new Set(),added=[];
  if(mine===draft)fail(null);
  for(const file of picked){
    const no=fileRefusal(filesOf(mine),{name:file.name},true);
    if(no){said.add(no);break;}
    const f={key:"f"+(++fileCount),name:file.name||"첨부",size:file.size,image:file.type.startsWith("image/"),state:"prepare",offset:0,id:null,file};
    mine.files.push(f);added.push(f);
  }
  changed(key,mine);
  for(const f of added){
    if(photo)f.file=await smaller(f.file);
    if(was!==life)return;
    if(!mine.files.includes(f))continue;
    f.name=f.file.name||f.name;f.size=f.file.size;
    const no=fileRefusal(mine.files.filter(x=>x!==f&&x.state!=="prepare"),f);
    if(no){said.add(no);mine.files=mine.files.filter(x=>x!==f);if(waiting&&waiting.mine===mine)stopWaiting();}
    else{f.state="wait";f.made=newId();if(f.image)await drawThumb(f);}
    if(was!==life)return;
    keepDraft(key,mine);moved(mine);pump();
  }
  sayFor(mine,[...said].join(". "));
}
// A photo that is large gets smaller, and loses where it was taken. Whatever goes wrong: as it is.
async function smaller(file){
  if(!PHOTO.test(file.type)&&!PHOTO_NAME.test(file.name))return file;
  let picture=null;
  try{
    picture=await createImageBitmap(file,{imageOrientation:"from-image"});
    const size=smallerSize(picture.width,picture.height,file.size);
    if(!size)return file;
    const c=el("canvas");c.width=size.width;c.height=size.height;
    c.getContext("2d").drawImage(picture,0,0,size.width,size.height);
    const made=await new Promise(r=>c.toBlob(r,"image/jpeg",.85));
    if(!made||made.type!=="image/jpeg"||made.size>=file.size)return file;
    return new File([made],file.name.replace(/\.[^.]*$/,"")+".jpg",{type:"image/jpeg"});
  }catch(e){return file;}
  finally{if(picture)picture.close();}
}
// On a canvas: the page's policy has no `blob:` pictures.
async function drawThumb(f){
  try{
    const picture=await createImageBitmap(f.file,{imageOrientation:"from-image"}),side=Math.min(picture.width,picture.height);
    const c=el("canvas","thumb");c.width=c.height=72;
    c.getContext("2d").drawImage(picture,(picture.width-side)/2,(picture.height-side)/2,side,side,0,0,72,72);
    picture.close();f.thumb=c;
  }catch(e){}
}
function dropFile(key,mine,f){
  mine.files=filesOf(mine).filter(x=>x!==f);
  if(f.id)api("DELETE",`/api/uploads/${f.id}`).catch(()=>{});
  f.id=null;fail(null);changed(key,mine);
}
function uploadAgain(key,mine,f){
  // Its number is no good any more if the PC said so.
  Object.assign(f,{state:"wait",tries:0,why:null,restarted:false,maybe:false,gone:false});
  if(!f.id){f.offset=0;f.made=newId();}
  fail(null);changed(key,mine);pump();
}

// ── sending up ──
// One file and one piece at a time, for all that is written anywhere.
let pumping=false,piece=PIECE,wake=null;
function nextFile(){
  const all=[draft,...[...written.values()].filter(d=>d!==draft)];
  for(const mine of all){const f=filesOf(mine).find(f=>f.state==="up")||filesOf(mine).find(f=>f.state==="wait");if(f)return {mine,f};}
  return null;
}
async function pump(){
  if(!PHONE_PORT||pumping)return;
  pumping=true;const was=life;
  try{
    while(was===life&&online()&&!document.hidden){
      const next=nextFile();if(!next)break;
      next.f.state="up";moved(next.mine);
      await sendPiece(next.mine,next.f);
      if(was===life)moved(next.mine);
    }
  }finally{pumping=false;}
  // Everything was erased meanwhile, and new files came since.
  if(was!==life&&nextFile())pump();
}
// The PC answers again: what failed while it didn't isn't counted.
function resumeUploads(){for(const d of [draft,...written.values()])for(const f of filesOf(d))f.tries=0;if(wake)wake();pump();}
async function sendPiece(mine,f){
  const began=now().steady,was=life;
  try{
    if(!f.id){
      const made=await api("POST","/api/uploads",{client_id:f.made,name:f.name,size:f.size});
      if(!mine.files.includes(f)){api("DELETE",`/api/uploads/${made.upload}`).catch(()=>{});return;}
      f.id=made.upload;f.offset=made.offset;
    }else{
      let bytes;
      try{bytes=new Uint8Array(await f.file.slice(f.offset,f.offset+piece).arrayBuffer());}
      catch(e){giveUp(mine,f,`${f.name}을(를) 읽지 못했어요`);return;}
      const j=await api("PUT",`/api/uploads/${f.id}?at=${f.offset}`,bytes);
      if(!mine.files.includes(f))return;
      f.offset=j.offset;
      if(now().steady-began<2000)piece=Math.min(piece*2,PIECE);
    }
    f.tries=0;
    if(f.offset>=f.size){f.state="done";f.restarted=false;keepAll();}
  }catch(e){
    if(was!==life||!mine.files.includes(f)||e.kind==="auth")return;
    const what=uploadFailure(e);
    if(what==="again"&&!f.restarted){Object.assign(f,{id:null,offset:0,made:newId(),restarted:true});return;}
    if(what!=="later"){giveUp(mine,f,what==="again"?null:e.message);return;}
    if(e.kind==="none"||e.status===408)piece=Math.max(piece/2,LEAST_PIECE);
    // Whether it is the connection, and not this file, the next look tells.
    kick();
    f.tries=(f.tries||0)+1;
    if(f.tries>=5&&online()){giveUp(mine,f,e.kind==="refused"?e.message:null);return;}
    await new Promise(r=>{wake=r;setTimeout(r,retryDelay(f.tries));});wake=null;
  }
}
function keepAll(){for(const [key,d] of written)keepDraft(key,d);}
function giveUp(mine,f,why){
  f.state="failed";f.why=why;keepAll();
  if(waiting&&waiting.mine===mine)stopWaiting();
  sayFor(mine,why);
}
// Something about the files of `mine` changed.
function moved(mine){
  if(mine!==draft)return;
  renderComposer();
  if(waiting&&!unfinished(mine))sendWaiting();
}

// ── a message that waits for its files ──
// {mine, how, onto, anyway}: `보내기` or `지금 전하기` was pressed, and it goes by itself when all is
// there, if nobody looked away meanwhile.
let waiting=null;
function stopWaiting(){if(!waiting)return;waiting=null;renderComposer();}
function sendWaiting(){
  const w=waiting;if(!w||w.mine!==draft||!canSend()||sending)return;
  waiting=null;send(w.how,w.anyway,w.onto);
}
document.addEventListener("visibilitychange",()=>{if(document.hidden)stopWaiting();else pickOver();});
// While a message goes, or waits to, its files stay as they are.
function fileLock(){return !!(sending||waiting);}

// ── the chips ──
const chips=new Map();
function renderChips(){
  const box=$("chips"),files=filesOf(draft),lock=fileLock(),key=draftKey(),mine=draft;
  $("attach").hidden=!PHONE_PORT;$("attach").disabled=lock;
  if(box.hidden!==!files.length){noteScroll();box.hidden=!files.length;keepEnd();}
  for(const [k,c] of chips)if(!files.some(f=>f.key===k)){c.box.remove();chips.delete(k);}
  for(const f of files){
    let c=chips.get(f.key);
    if(!c){
      c={box:el("div","chip"),icon:el("span","icon"),name:el("span","name"),state:el("span","state")};
      c.drop=button("x","×",()=>dropFile(key,mine,f));
      c.again=button("again","다시",()=>uploadAgain(key,mine,f));
      c.box.append(c.icon,c.name,c.drop,c.state,c.again);
      noteScroll();chips.set(f.key,c);box.append(c.box);keepEnd();
    }
    const look=JSON.stringify([f.name,!!f.thumb,fileState(f,online()),lock]);
    if(c.look===look)continue;
    c.look=look;c.name.textContent=f.name;c.state.textContent=fileState(f,online());
    if(f.thumb)c.icon.replaceChildren(f.thumb);else c.icon.textContent=fileKind(f.name);
    c.drop.setAttribute("aria-label",`${f.name} 빼기`);c.again.setAttribute("aria-label",`${f.name} 다시 올리기`);
    c.box.classList.toggle("failed",f.state==="failed");
    c.again.hidden=!(f.state==="failed"&&f.file);c.drop.disabled=c.again.disabled=lock;
  }
}
$("attach").onclick=openPicker;
