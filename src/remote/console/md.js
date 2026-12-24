// An answer with its marks: `mdBlocks` reads the text into plain data, `mdElement` shows that. The
// marks mean what they do in the app (`editor/markdown.rs`, `drawing/fence.rs`, `editor/links.rs`).
// What an agent writes is anybody's text: none of it becomes HTML, and `mdLink` alone makes links.
//
// `text`, `blocks`: more of these and it shows without any marks; `pieces`: runs of text and table
// cells together. `work`: letters looked over for the ends of marks; past it they are letters too.
const MD={text:200000,blocks:2000,pieces:20000,work:2000000,links:500,url:2048,indent:3,code:20,rows:20,shown:12,chart:16384};

// ── the lines ──
// The spaces of the app, which JavaScript's own `trim` has a little otherwise.
function mdSpace(c){return c===" "||c>="\t"&&c<="\r"||c>"\x7f"&&/[\x85\xa0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]/.test(c);}
function mdTrimStart(s){let i=0;while(i<s.length&&mdSpace(s[i]))i++;return s.slice(i);}
function mdTrimEnd(s,of=mdSpace){let i=s.length;while(i>0&&of(s[i-1]))i--;return s.slice(0,i);}
function mdTrim(s){return mdTrimEnd(mdTrimStart(s));}
function mdLines(text){
  const lines=text.replace(/\r\n/g,"\n").split("\n"),last=lines.pop();
  const out=lines.map(l=>l.endsWith("\r")?l.slice(0,-1):l);
  if(last)out.push(last);
  return out;
}
// A tab is four columns wherever it stands.
function mdColumns(s){let n=0;for(const c of s)n+=c==="\t"?4:1;return n;}
function mdIndent(line){return mdColumns(line.slice(0,line.length-mdTrimStart(line).length));}
function mdUnindent(line,columns){
  let left=columns,at=0;
  for(const c of line){
    if(!left||!mdSpace(c))return line.slice(at);
    const w=c==="\t"?4:1;at+=c.length;
    if(w>left)return " ".repeat(w-left)+line.slice(at);
    left-=w;
  }
  return "";
}

// ── code blocks ──
// The text of the list item `line` starts, after its marker and task mark; `null`: none.
function mdItemText(line){
  const m=/^(?:[-*+]|\d{1,4}[.)]) /.exec(line);if(!m)return null;
  const text=mdTrimStart(line.slice(m[0].length));
  return /^\[[ xX]\] /.test(text)?mdTrimStart(text.slice(4)):text;
}
function mdOpens(line){
  const text=mdTrimStart(line);
  if(!/^(?:[-*+`~]|\d)/.test(text)||mdIndent(line)>12)return null;
  const inItem=mdItemText(text),fence=inItem===null?text:inItem,mark=fence[0];
  if(mark!=="`"&&mark!=="~")return null;
  let len=0;while(fence[len]===mark)len++;
  const info=fence.slice(len);
  // With a backtick after them, the marks are inline code: ```a```.
  if(len<3||mark==="`"&&info.includes("`"))return null;
  const before=line.slice(0,line.length-fence.length);
  let lang=mdTrimStart(info);for(let i=0;i<lang.length;i++)if(mdSpace(lang[i])){lang=lang.slice(0,i);break;}
  return {item:inItem===null?null:before,column:mdColumns(before),mark,len,lang};
}
// The block that line `at` opens; one that is never closed goes on to the last line.
function mdFence(lines,at){
  const open=mdOpens(lines[at]);if(!open)return null;
  const closes=line=>{const t=mdTrim(line);if(t.length<open.len)return false;for(const c of t)if(c!==open.mark)return false;return true;};
  let end=at+1;while(end<lines.length&&!closes(lines[end]))end++;
  const code=lines.slice(at+1,end);
  let shared=open.column;for(const l of code)if(mdTrimStart(l))shared=Math.min(shared,mdIndent(l));
  return {lang:open.lang,item:open.item,code:code.map(l=>mdUnindent(l,shared)),closed:end<lines.length,next:Math.min(end+1,lines.length)};
}

// ── the other blocks ──
function mdRule(t){
  let mark=null,n=0;
  for(const c of t){if(c===" ")continue;if(c!=="-"&&c!=="*"&&c!=="_"||mark&&c!==mark)return false;mark=c;n++;}
  return n>=3;
}
function mdHeading(t){
  const m=/^(#{1,6})(?: |$)/.exec(t);
  return m&&{level:m[1].length,title:mdTrim(mdTrimEnd(mdTrim(t.slice(m[1].length)),c=>c==="#"))};
}
function mdDepth(line){let n=0;for(const c of line){if(c===" ")n++;else if(c==="\t")n+=2;else break;}return Math.min(n>>1,MD.indent);}
function mdItem(line){
  const text=mdTrimStart(line),indent=()=>mdDepth(line);
  if(/^[-*+] /.test(text)){
    const task=/^\[([ xX])\] /.exec(text.slice(2,6));
    if(task)return {indent:indent(),marker:task[1]===" "?"☐":"☑",body:text.slice(6)};
    return {indent:indent(),marker:indent()?"◦":"•",body:text.slice(2)};
  }
  const m=/^(\d{1,4})[.)] /.exec(text);
  return m&&{indent:indent(),marker:m[1]+".",body:text.slice(m[0].length)};
}
function mdCells(line){let t=mdTrim(line);if(t[0]==="|")t=t.slice(1);if(t.endsWith("|"))t=t.slice(0,-1);return t.split("|").map(mdTrim);}
function mdTableLine(line){return line!==undefined&&line.includes("-")&&line.includes("|")&&mdCells(line).every(c=>c.includes("-")&&/^[-: ]+$/.test(c));}
// A picture that is all of its line: `{alt, target}`.
function mdImage(line){
  const t=mdTrim(line);if(!t.startsWith("![")||t.includes("\r"))return null;
  let i=2,deep=1;
  for(;i<t.length;i++){
    if(t[i]==="\\"&&"\\[]".includes(t[i+1]||" "))i++;
    else if(t[i]==="[")deep++;
    else if(t[i]==="]"&&!--deep)break;
  }
  if(i>=t.length||t[i+1]!=="(")return null;
  const alt=t.slice(2,i),to=mdTrimStart(t.slice(i+2));
  if(to[0]==="<"){const end=to.indexOf(">");return end>1&&mdTrim(to.slice(end+1))===")"?{alt,target:to.slice(0,end+1)}:null;}
  let open=0;
  for(let k=0;k<to.length;k++){
    if(to[k]==="(")open++;
    else if(to[k]===")"&&open--===0){const target=mdTrim(to.slice(0,k));return target&&!mdTrim(to.slice(k+1))?{alt,target}:null;}
  }
  return null;
}
function mdStarts(lines,i){
  const line=lines[i],t=mdTrim(line);
  return !t||!!mdOpens(line)||mdRule(t)||!!mdHeading(t)||t[0]===">"||!!mdItem(line)||!!mdImage(t)||t.includes("|")&&mdTableLine(lines[i+1]);
}
// The text as blocks: {type: heading, text, code, item, quote, rule or table}, their texts as runs
// (`mdRuns`). One `plain` block with the text as it came when there is too much of it.
function mdBlocks(text){
  const plain=[{type:"plain",text}];
  if(text.length>MD.text)return plain;
  const lines=mdLines(text),blocks=[],budget={links:MD.links,work:MD.work,pieces:0};
  const runs=s=>mdRuns(s,"",budget);
  for(let i=0;i<lines.length;){
    if(blocks.length>MD.blocks||budget.pieces>MD.pieces)return plain;
    const line=lines[i],t=mdTrim(line);
    if(!t){i++;continue;}
    const fence=mdFence(lines,i);
    if(fence){
      const item=fence.item!==null&&mdItem(fence.item);
      if(item)blocks.push({type:"item",indent:item.indent,marker:item.marker,text:runs(mdTrim(item.body))});
      const b={type:"code",lang:fence.lang,code:fence.code.join("\n"),closed:fence.closed,item:fence.item!==null};
      // A chart's table counts as any other; without room for it, the chart is a card.
      const chart=!b.item&&b.lang.toLowerCase()==="chart"&&mdChart(b.code),cells=chart?(chart.x.length+1)*(chart.series.length+1):0;
      if(chart&&budget.pieces+cells<=MD.pieces){budget.pieces+=cells;b.chart=chart;}
      blocks.push(b);
      i=fence.next;continue;
    }
    const image=mdImage(t);
    if(image){blocks.push({type:"text",text:mdPicture(image.alt,image.target,"",budget)});i++;continue;}
    if(mdRule(t)){blocks.push({type:"rule"});i++;continue;}
    const heading=mdHeading(t);
    if(heading){blocks.push({type:"heading",level:heading.level,text:runs(heading.title)});i++;continue;}
    if(t.includes("|")&&mdTableLine(lines[i+1])){
      const names=mdCells(t),rows=[];
      budget.pieces+=names.length;
      for(i+=2;i<lines.length;i++){
        const row=mdTrim(lines[i]);
        if(!row.includes("|")||mdOpens(lines[i]))break;
        // As many as the head has, whatever is written.
        budget.pieces+=names.length;if(budget.pieces>MD.pieces)return plain;
        const cells=mdCells(row);rows.push(names.map((_,k)=>runs(cells[k]||"")));
      }
      if(budget.pieces>MD.pieces)return plain;
      blocks.push({type:"table",head:names.map(runs),rows});continue;
    }
    if(t[0]===">"){
      const said=[];
      for(;i<lines.length;i++){const q=mdTrimStart(lines[i]);if(q[0]!==">")break;said.push(q.slice(q[1]===" "?2:1));}
      blocks.push({type:"quote",text:runs(said.join("\n"))});continue;
    }
    const item=mdItem(line);
    if(item){blocks.push({type:"item",indent:item.indent,marker:item.marker,text:runs(item.body)});i++;continue;}
    const said=[mdTrimEnd(line)];
    for(i++;i<lines.length&&!mdStarts(lines,i);i++)said.push(mdTrimEnd(lines[i]));
    blocks.push({type:"text",text:runs(said.join("\n"))});
  }
  return blocks.length>MD.blocks||budget.pieces>MD.pieces?plain:blocks;
}

// ── inside a line ──
function mdWord(c){return c!==undefined&&/[\p{Alphabetic}\p{N}_]/u.test(c);}
function mdUnescape(s){return s.replace(/\\([\\[\]])/g,"$1");}
// `s` as runs of text: {text, as, url}. `as`: bold, italic, strike, code, bold code, file or
// picture (of the PC: its name, nothing to press), note, or none; `url`: a link's. `base`: the marks around `s`; in them only
// links are read, as in the app.
function mdRuns(s,base,budget){
  const out=[],n=s.length;
  const put=(text,as=base,url)=>{
    if(!text)return;
    const last=out[out.length-1];
    if(last&&!url&&!last.url&&last.as===as){last.text+=text;return;}
    budget.pieces++;out.push(url?{text,as,url}:{text,as});
  };
  const all=runs=>{for(const r of runs)put(r.text,r.as,r.url);};
  // Where `mark` comes next, looked for once: -1 when there is none.
  const seen=new Map();
  const next=(mark,from)=>{
    const was=seen.get(mark);
    if(was&&from>=was.from&&(was.at<0||was.at>=from))return was.at;
    const at=s.indexOf(mark,from);seen.set(mark,{from,at});return at;
  };
  // On this line only.
  const closing=(mark,from)=>{const at=next(mark,from),end=next("\n",from);return at<0||end>=0&&end<at?-1:at;};
  const bare=mdAddresses(s,budget);let b=0;
  // No `]` before here: nothing to look for.
  const links={none:0};
  const code=(text,as)=>{
    let at=0;
    for(const l of mdAddresses(text,budget)){
      put(text.slice(at,l.from),as);
      // A command stays as it is; an address by itself says where it opens.
      const local=mdIsLocal(l.url);
      if(local)put(l.text,as);else mdPutLink(put,l.text,l.url,as,budget,true);
      if(local&&l.text===text.trim())put(" "+MD_LOCAL,"note");
      at=l.to;
    }
    put(text.slice(at),as);
  };
  let i=0;
  while(i<n){
    while(b<bare.length&&bare[b].from<i)b++;
    // On to the next letter that can begin something.
    let to=i;while(to<n&&!(to===(b<bare.length?bare[b].from:-1))&&!"\\`[<fF*_~!".includes(s[to]))to++;
    if(to>i){put(s.slice(i,to));i=to;continue;}
    const c=s[i];
    if(!base&&c==="\\"&&i+1<n&&"\\`*_[]()~#".includes(s[i+1])){put(s[i+1]);i+=2;continue;}
    if(!base&&c==="`"){
      const found=mdCode(s,i,next,budget);
      put(s.slice(i,found.open));
      if(!found.end){i=found.open;continue;}
      const raw=s.slice(found.open+found.ticks,found.end);
      code(found.ticks>1&&raw.length>1&&raw[0]===" "&&raw.endsWith(" ")?raw.slice(1,-1):raw,"code");
      i=found.end+found.ticks;continue;
    }
    if(c==="["||c==="!"&&s[i+1]==="["){
      const from=c==="!"?i+1:i,l=mdBrackets(s,from,links,next,budget);
      if(l){all(c==="!"?mdPicture(l.label,l.to,base,budget):mdNamed(mdUnescape(l.label),l.to,base,budget));i=l.end;continue;}
    }
    if(c==="<"&&/^<https?:\/\//i.test(s.slice(i,i+9))){
      const end=next(">",i);
      if(end>0){
        const to=s.slice(i+1,end);
        if(mdAddress(to))mdPutLink(put,to,to,base,budget);else put(s.slice(i,end+1));
        i=end+1;continue;
      }
    }
    if(b<bare.length&&bare[b].from===i){mdPutLink(put,bare[b].text,bare[b].url,base,budget,true);i=bare[b].to;continue;}
    if(s.startsWith("file:///",i)||s.startsWith("FILE:///",i)){
      let end=i;while(end<n&&!mdSpace(s[end])&&!")]>\"',;".includes(s[end]))end++;
      if(end>i+8){put(mdFileName("",s.slice(i,end)),"file");i=end;continue;}
    }
    if(!base&&(s.startsWith("**",i)||s.startsWith("__",i))&&n-i>4){
      const end=c==="*"?closing("**",i+2):mdUnderscores(s,i,next,budget);
      const inner=end>i+2?s.slice(i+2,end):" ";
      if(inner[0]!==" "&&!inner.endsWith(" ")){
        const only=/^`([^`]+)`$/.exec(inner);
        if(only)code(only[1],"bold code");else all(mdRuns(inner,"bold",budget));
        i=end+2;continue;
      }
    }
    if(!base&&s.startsWith("~~",i)&&n-i>4){
      const end=closing("~~",i+2);
      if(end>i+2){all(mdRuns(s.slice(i+2,end),"strike",budget));i=end+2;continue;}
    }
    if(!base&&c==="*"&&s[i+1]!=="*"&&n-i>2){
      const end=closing("*",i+1),inner=end>i+1?s.slice(i+1,end):" ";
      if(inner[0]!==" "&&!inner.endsWith(" ")){all(mdRuns(inner,"italic",budget));i=end+1;continue;}
    }
    put(c);i++;
  }
  return out;
}
// The inline code that opens in the backticks at `i`: with all of them, else with as many of the
// last ones as the line has together further on. `open`: where it opens, or what follows them.
function mdCode(s,i,next,budget){
  let after=i;while(s[after]==="`")after++;
  const line=next("\n",after),stop=line<0?s.length:line,most=after-i;
  let best=0,first=-1;
  for(let at=s.indexOf("`",after);at>=0&&at<stop&&budget.work>0;at=s.indexOf("`",at)){
    const from=at;while(s[at]==="`")at++;
    if(at-from>best){best=Math.min(at-from,most);first=from;}
    if(best===most)break;
  }
  if(first<0){budget.work-=stop-after;return {open:after};}
  budget.work-=best<most?stop-after:0;
  return {open:after-best,ticks:best,end:first};
}
// Where the `__` at `i` ends: not inside a word, on either side.
function mdUnderscores(s,i,next,budget){
  if(budget.work<=0||mdWord([...s.slice(Math.max(i-2,0),i)].pop()))return -1;
  const line=next("\n",i),stop=line<0?s.length:line;
  for(let at=s.indexOf("__",i+2);at>=0&&at+2<=stop;at=s.indexOf("__",at+2)){
    if(at>i+2&&!mdWord([...s.slice(at+2,at+4)][0]))return at;
    if((budget.work-=20)<0)break;
  }
  return -1;
}
// `[label](to)` at `i`: {label, to, end}. `known.none`: up to there no `]` was found.
function mdBrackets(s,i,known,next,budget){
  if(i<known.none||budget.work<=0)return null;
  const line=next("\n",i),stop=line<0?s.length:line;
  let at=i+1;
  while(at<stop&&s[at]!=="]")at+=s[at]==="\\"&&"\\[]".includes(s[at+1]||" ")?2:1;
  if(at>=stop){known.none=stop;return null;}
  if(s[at+1]!=="("){budget.work-=at-i;return null;}
  const label=s.slice(i+1,at),from=at+2;
  let deep=0,angle=s[from]==="<",title=false,escaped=false;
  for(at=from;at<stop;at++){
    const c=s[at];
    if(title){if(c==='"'&&!escaped)title=false;escaped=c==="\\"&&!escaped;}
    else if(angle)angle=c!==">";
    else if(c==='"'&&!deep&&at>from&&mdSpace(s[at-1]))title=true;
    else if(c==="(")deep++;
    else if(c===")"&&deep--===0){
      const to=mdTrim(s.slice(from,at));
      if(to)return {label,to,end:at+1};
      break;
    }
  }
  budget.work-=at-i;
  return null;
}
// Where a link leads, without its brackets and its title.
function mdTarget(to){
  if(to[0]==="<"){
    const end=to.indexOf(">"),rest=mdTrim(to.slice(end+1));
    return end>0&&(!rest||rest[0]==='"'&&rest.endsWith('"'))?to.slice(1,end):to;
  }
  if(!to.endsWith('"'))return to;
  for(let i=0;i<to.length;i++)if(mdSpace(to[i])&&mdTrimStart(to.slice(i,i+99))[0]==='"'&&mdTrim(to.slice(i)).length>1)return mdTrimEnd(to.slice(0,i));
  return to;
}
// The runs of `[label](to)`; only the web is a link, a file is its name.
function mdNamed(label,to,base,budget){
  const url=mdTarget(to),out=[],put=(text,as=base,url)=>{if(text)out.push(url?{text,as,url}:{text,as});};
  if(/^file:\/\//i.test(url)){put(mdFileName(label,url),"file");return out;}
  const name=mdShown(mdTrim(label))||url;
  if(mdAddress(url))mdPutLink(put,name,url,base,budget);
  else put(name===url?name:`${name} (${url})`);
  return out;
}
// A picture is never asked for (spec 11.5): it is a link by its name.
function mdPicture(alt,target,base,budget){
  const url=mdTarget(target),name=mdShown(mdTrim(mdUnescape(alt)));
  if(mdAddress(url))return mdNamed(name?`그림: ${name}`:"그림",target,base,budget);
  // A file of the PC, by its address or its path.
  const file=/^file:\/\//i.test(url)||!/^[a-z][a-z\d+.-]+:/i.test(url);
  return [file?{text:mdFileName(name,url),as:"picture"}:{text:`그림: ${name?`${name} (${url})`:url}`,as:base}];
}
// `editor.rs:L10-L20` for a file's address: the label, unless that is a path as well.
function mdFileName(label,url){
  const text=mdTrim(label),many=(s,c)=>s.split(c).length-1;
  const path=/^file:\/\//.test(text)||/:[\\/]/.test(text)||text[0]==="/"||many(text,"/")>2||many(text,"\\")>1;
  const own=s=>isCopy(url)?s.replace(/^\d{13}-\d+-(?=.)/,""):s;
  if(text&&!path)return own(mdShown(text));
  const at=url.replace(/^file:\/\/\/?/i,""),hash=at.indexOf("#"),part=hash>0?at.slice(hash+1):"";
  const whole=mdTrimEnd(hash<0?at:at.slice(0,hash),c=>c==="/"||c==="\\");
  let name=whole.slice(Math.max(whole.lastIndexOf("/"),whole.lastIndexOf("\\"))+1)||whole;
  try{name=decodeURIComponent(name);}catch(e){}
  return mdShown(own(name||url)+(part?":"+part:""));
}

// ── addresses ──
const MD_LOCAL="(PC에서만 열려요)";
// Without what isn't seen or turns the writing round.
function mdShown(s){return s.replace(/[\0-\x1f\x7f-\x9f\u061c\u200b\u200e\u200f\u2028-\u202e\u2060\u2066-\u2069\ufeff]/g,"");}
// An address that may be opened, as the browser reads it; `null`: it stays text.
function mdAddress(raw){
  if(raw.length>MD.url||/[\s\\\p{Cc}\p{Cf}]/u.test(raw))return null;
  const web=/^https?:\/\//i.exec(raw);
  if(!web||/^[^/?#]*@/.test(raw.slice(web[0].length)))return null;
  let u;try{u=new URL(raw);}catch(e){return null;}
  return (u.protocol==="https:"||u.protocol==="http:")&&u.hostname&&!u.username&&!u.password?u:null;
}
function mdIsLocal(url){
  const u=mdAddress(url);if(!u)return false;
  const host=mdTrimEnd(u.hostname,c=>c===".");
  return host==="localhost"||host.endsWith(".localhost")||/^127\.[\d.]+$/.test(host)||host==="0.0.0.0"||host==="[::1]"||/^\[::ffff:(7f[\da-f]{2}:[\da-f]+|0:0)\]$/.test(host);
}
// `(evil.com)` when the words of a link name another place than it leads to.
function mdHostNote(label,u){
  const short=h=>h.startsWith("www.")?h.slice(4):h;
  const real=mdTrimEnd(short(u.hostname),c=>c===".");
  for(const word of mdShown(label).replace(/[\u3002\uff0e]/g,".").split(/[^A-Za-z0-9\-._/:@%]+/)){
    const low=word.toLowerCase(),web=/^https?:\/\//.exec(low);
    const host=mdTrimEnd(low.slice(web?web[0].length:0).split("/",1)[0].split("@").pop().split(":",1)[0],c=>c===".");
    const dot=host.lastIndexOf("."),known=dot>0&&/^(com|net|org|io|dev|ai|app|co|kr|jp|gov|edu)$/.test(host.slice(dot+1));
    if(!web&&!low.startsWith("www.")&&!known)continue;
    let said="";try{said=short(new URL("https://"+host).hostname);}catch(e){}
    if(!said||real!==said&&!real.endsWith("."+said))return `(${u.hostname})`;
  }
  return null;
}
// A link and what has to be said beside it; `url` has passed `mdAddress`. `bare`: the text is the
// address as it was found, which says by itself where it leads.
function mdPutLink(put,text,url,as,budget,bare){
  if(mdIsLocal(url)){put(mdAddress(text)?text:`${text} (${url})`,as);put(" "+MD_LOCAL,"note");return;}
  if(budget.links<=0){put(text,as);return;}
  budget.links--;
  const u=mdAddress(url),note=bare?null:mdHostNote(text,u);
  put(text,as,u.href);
  if(note)put(" "+note,"note");
}
const MD_AFTER=new Set("을 를 이 가 은 는 에 의 로 와 과 도 만 으로 에서 에게 부터 까지 이나 나 라고 이라고 입니다 이에요 예요 이다 처럼 보다 에서는 에서도 에는 에도 으로는 로는 까지는 이고 이며 인데 이라는 라는".split(" "));
// The addresses written in `s` as they are: {from, to, text, url}.
function mdAddresses(s,budget){
  const found=[],web=/https?:\/\//gi;
  for(let m;found.length<MD.links&&budget.work>0&&(m=web.exec(s));){
    const at=m.index,l=/[a-z\d]/i.test(s[at-1]||" ")?null:mdAddressAt(s,at,at+m[0].length,budget);
    if(l)found.push(l);
    web.lastIndex=l?l.to:at+1;
  }
  return found;
}
function mdAddressAt(s,from,start,budget){
  const edge=c=>"/=?#&-_".includes(c),most=from+MD.url+4;
  let end=start,path=false,last="/",stop=s.length;
  while(end<s.length){
    if(end>most){budget.work-=end-from;return null;}
    const c=s[end];
    if(/[\w\-.~:/?#[\]@!$&'()*+,;=%]/.test(c)){path=path||"/?#".includes(c);last=c;end++;continue;}
    if(c==="\\"&&s[end+1]==="_"){last="_";end+=2;continue;}
    if(c<="\x7f"||!path||!edge(last)){stop=end;break;}
    const word=/^[\p{Alphabetic}\p{N}]+/u.exec(s.slice(end,most+2));
    if(!word||MD_AFTER.has(word[0])){stop=end;break;}
    end+=word[0].length;last="가";
  }
  budget.work-=end-from;
  if(end>most)return null;
  const after=stop<s.length?String.fromCodePoint(s.codePointAt(stop)):"";
  const hangul=/^[\u1100-\u11ff\u3130-\u318f\ua960-\ua97f\uac00-\ud7ff]$/.test(after);
  if(after&&("…{}".includes(after)||/\p{Cf}/u.test(after)||after==="<"&&edge(last)||after>"\x7f"&&/[\p{Alphabetic}\p{N}]/u.test(after)&&!hangul))return null;
  const cut=!path&&hangul;
  if(cut&&s[end-1]===".")return null;
  const n={"(":0,")":0,"[":0,"]":0};
  for(let k=from;k<end;k++)if(s[k] in n)n[s[k]]++;
  for(;end>start;end--){
    const c=s[end-1];
    if(c==="."&&end-3>=from&&s.startsWith("...",end-3))return null;
    if(c===")"&&n[")"]<=n["("]||c==="]"&&n["]"]<=n["["])break;
    if(!".,;:!?'*()[]".includes(c))break;
    if(c in n)n[c]--;
  }
  if(end<=start)return null;
  const text=s.slice(from,end).replaceAll("\\_","_"),u=mdAddress(text);
  if(!u||cut&&!u.hostname.includes(".")&&u.hostname!=="localhost")return null;
  return {from,to:end,text,url:text};
}

// ── drawings, as the phone has them ──
// What a `chart` block says (drawing spec 2): {title, unit, x, series}; `null`: it isn't one.
function mdChart(code){
  if(code.length>MD.chart)return null;
  let c=null;try{c=JSON.parse(code);}catch(e){return null;}
  const text=s=>typeof s==="string"&&s.trim()!=="",list=(a,ok)=>Array.isArray(a)&&a.length>0&&a.every(ok);
  if(!c||!["bar","hbar","line"].includes(c.type)||!text(c.title)||c.unit!==undefined&&!text(c.unit)||!list(c.x,text))return null;
  const good=s=>s&&text(s.name)&&list(s.values,v=>v===null||Number.isFinite(v))&&s.values.length===c.x.length;
  return list(c.series,good)?{title:c.title,unit:c.unit||null,x:c.x,series:c.series.map(s=>({name:s.name,values:s.values}))}:null;
}
function mdNumber(v){
  if(v===null)return "–";
  const [whole,...rest]=String(v===0?0:v).split(".");
  return [/e/.test(whole)?whole:whole.replace(/\B(?=(\d{3})+$)/g,","),...rest].join(".");
}
// The start of a text without its marks, for where only that is shown.
function mdBare(text){return text.replace(/^[ \t]{0,12}#{1,6} +/gm,"").replace(/\*\*|`+/g,"");}

// ── on the page ──
// `view`: {open, key, around}: which parts are open, under which name, and what is done around a
// change of one. `writing`: more of the text is coming. The caller keeps `open`, so that a text
// shown anew has the same parts open.
function mdElement(text,view={open:new Set(),key:"",around:f=>f()}){
  const root=el("div","md");
  mdBlocks(text).forEach((b,i)=>root.append(mdBlock(b,{...view,key:`${view.key}/${i}`})));
  return root;
}
function mdBlock(b,view){
  if(b.type==="plain")return el("div","txt",b.text);
  if(b.type==="rule")return el("hr");
  if(b.type==="code"){
    if(b.chart)return mdChartTable(b.chart,b,view);
    const lang=b.item?"":b.lang.toLowerCase();
    // On a phone's screens a flowchart is a picture (`drawing.js`).
    // Which kind it will be is known once its first line is written.
    if(lang==="mermaid"&&S.phone)return flowIsOther(b.code)&&(b.closed||!view.writing||b.code.includes("\n"))?mdCodeBox(b,view):flowBlock(b,view);
    return lang==="chart"||lang==="mermaid"?mdCard(b,lang,view):mdCodeBox(b,view);
  }
  if(b.type==="table")return mdTable(b.head,b.rows,view);
  if(b.type==="item"){
    const row=el("div",`li i${b.indent}`),said=el("div","txt");
    mdPut(said,b.text);row.append(el("span",/^\d/.test(b.marker)?"mk":"mk pt",b.marker),said);return row;
  }
  const box=el("div",b.type==="heading"?`h h${Math.min(b.level,3)}`:b.type==="quote"?"txt quoted":"txt");
  if(b.type==="heading"){box.setAttribute("role","heading");box.setAttribute("aria-level",String(b.level));}
  mdPut(box,b.text);return box;
}
const MD_TAG={bold:"b",italic:"i",strike:"s",code:"code","bold code":"code",file:"span",picture:"span",note:"span"};
const MD_ICON={file:"▤ ",picture:"▣ "};
function mdPut(box,runs){
  for(const r of runs){
    const said=r.url?mdLink(r.text,r.url):r.text;
    if(!r.as){box.append(said);continue;}
    const e=el(MD_TAG[r.as],{file:"file",picture:"file",note:"note","bold code":"strong"}[r.as]);
    if(MD_ICON[r.as])e.append(MD_ICON[r.as]);
    e.append(said);box.append(e);
  }
}
// The user's own words as they are, in pieces to put on the page: only their addresses are links.
function mdWords(text){
  const out=[];let at=0;
  if(text.length<=MD.text)for(const l of mdAddresses(text,{work:MD.work})){
    if(mdIsLocal(l.url))continue;
    out.push(text.slice(at,l.from),mdLink(l.text,l.url));at=l.to;
  }
  out.push(text.slice(at));return out.filter(p=>p!=="");
}
// The only place that makes something to press lead out of the page.
function mdLink(text,url){
  const u=mdAddress(url);if(!u)return text;
  const a=el("a",null,text);a.href=u.href;a.target="_blank";a.rel="noopener noreferrer";return a;
}
// A button that opens and closes a part: `show(open)` shows it so.
function mdToggle(view,part,words,show){
  const key=`${view.key}/${part}`;
  const set=()=>{const open=view.open.has(key);b.textContent=words[open?1:0];b.setAttribute("aria-expanded",String(open));show(open);};
  const b=button("more",null,()=>view.around(()=>{if(!view.open.delete(key))view.open.add(key);set();}));
  set();return b;
}
function mdCodeBox(b,view){
  const box=el("div","code"),head=el("div","top"),code=el("pre"),lines=b.code.split("\n");
  head.append(el("span","lang",b.lang),copyButton(b.code));box.append(head,code);
  if(lines.length<=MD.code)code.textContent=b.code;
  else box.append(mdToggle(view,"all",["전체 보기 ▾","접기 ▴"],open=>{code.textContent=open?b.code:lines.slice(0,MD.shown).join("\n");}));
  return box;
}
function mdTable(head,rows,view){
  const box=el("div","tbl"),wide=el("div","wide"),table=el("table"),top=el("thead"),body=el("tbody");
  const row=(tag,cells)=>{const tr=el("tr");for(const c of cells){const e=el(tag);mdPut(e,c);tr.append(e);}return tr;};
  top.append(row("th",head));table.append(top,body);wide.append(table);box.append(wide);
  const show=n=>body.replaceChildren(...rows.slice(0,n).map(r=>row("td",r)));
  if(rows.length<=MD.rows)show(rows.length);
  else box.append(mdToggle(view,"all",["전체 보기 ▾","접기 ▴"],open=>show(open?rows.length:MD.shown)));
  return box;
}
function mdChartTable(c,b,view){
  const box=el("div","chart"),plain=s=>[{text:mdShown(s),as:""}],source=el("div");
  box.append(el("div","h h3",mdShown(c.title)));
  if(c.unit)box.append(el("div","unit",`단위: ${mdShown(c.unit)}`));
  box.append(mdTable([[],...c.series.map(s=>plain(s.name))],c.x.map((x,i)=>[plain(x),...c.series.map(s=>plain(mdNumber(s.values[i])))]),{...view,key:view.key+"/table"}));
  box.append(mdToggle(view,"source",["원문 보기","원문 접기"],open=>source.replaceChildren(...(open?[mdCodeBox(b,{...view,key:view.key+"/code"})]:[]))),source);
  return box;
}
// A drawing that isn't drawn here, in one line that opens to what is written. `why`: that, below.
function mdCard(b,lang,view,why){
  const box=el("div","card"),row=el("div","top"),source=el("div"),n=b.code?b.code.split("\n").length:0;
  row.append(el("span","lang",`${lang==="chart"?"차트":"순서도"} · ${n}줄`),mdToggle(view,"source",["원문 보기","원문 접기"],open=>source.replaceChildren(...(open?[mdCodeBox(b,{...view,key:view.key+"/code"})]:[]))));
  box.append(row,source);
  if(lang==="mermaid")box.append(el("div","unit",why??"그림은 PC의 Wovi에서 볼 수 있어요"));
  return box;
}
// Copies `text` as it is, marks and all.
function copyButton(text,name="복사"){
  let back=null;
  const b=button("copy",name,async()=>{
    try{await navigator.clipboard.writeText(text);}
    catch(e){toast("복사하지 못했어요. 글을 길게 눌러 골라 주세요");return;}
    b.textContent="복사했어요";clearTimeout(back);back=setTimeout(()=>{b.textContent=name;},2000);
  });
  return b;
}
