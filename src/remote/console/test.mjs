// The console's script under `node`: `cargo test console_script_tests` runs it where there is
// one. `node test.mjs` runs it by hand, `node test.mjs photo` only what has "photo" in its name.
// The page itself is looked at with a browser (docs/mobile-spec.md 8); here a page of plain
// objects stands in for it.
import assert from "node:assert/strict";
import {createHash,createHmac,webcrypto} from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import {Shop} from "../../../scripts/console-check/shop.mjs";
import {SHAPES,nameIn,peopleOf} from "../../../scripts/console-check/shapes.mjs";

const here=path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/,"$1"));
const read=(n,port=false)=>fs.readFileSync(path.join(here,n),"utf8").replaceAll("__UNLIMITED__","4294967295").replaceAll("__BUILD__",port?"":"b1").replaceAll("__PHONE_PORT__",String(port));
// The files of the script, in the order the page has them (`CONSOLE_SCRIPT`).
const FILES=[...fs.readFileSync(path.join(here,"../server.rs"),"utf8").matchAll(/include_str!\("console\/(\w+\.js)"\)/g)].map(m=>m[1]);
// Values made in the script's own world compare by what they hold.
const same=(got,want,why)=>assert.deepEqual(got===undefined?undefined:JSON.parse(JSON.stringify(got)),want,...(why?[why]:[]));
const tests=[];
const test=(name,run)=>tests.push([name,run]);

const lib=vm.createContext({TextEncoder,Intl});
vm.runInContext(read("lib.js")+read("work.js")+read("places.js"),lib);

test("a screen's address leads back to it, and up",()=>{
  for(const [hash,want] of [
    ["",{screen:"graphs",graph:null,agent:null}],
    ["#/questions",{screen:"questions",graph:null,agent:null}],
    ["#/g/g1",{screen:"home",graph:"g1",agent:null}],
    ["#/g/g1/map",{screen:"map",graph:"g1",agent:null}],
    ["#/g/g1/requests",{screen:"requests",graph:"g1",agent:null}],
    ["#/g/a%2Fb/q/31",{screen:"ask",graph:"a/b",agent:null,ask:31}],
    ["#/g/g1/q/x",{screen:"home",graph:"g1",agent:null}],
    ["#/g/g1/a/7?r=536",{screen:"chat",graph:"g1",agent:7,at:536}],
    ["#/g/g1/a/7?r=x",{screen:"chat",graph:"g1",agent:7}],
    ["#/g/g1/r/536",{screen:"flow",graph:"g1",agent:null,flow:536}],
    ["#/g/g1/r/x",{screen:"home",graph:"g1",agent:null}],
    ["#/g/a%2Fb/a/7",{screen:"chat",graph:"a/b",agent:7}],
    ["#/g/g1/a/x",{screen:"home",graph:"g1",agent:null}],
    ["#/g/%E0%A4%A",{screen:"graphs",graph:null,agent:null}],
    ["#/what",{screen:"graphs",graph:null,agent:null}],
  ]){
    const r=lib.parseRoute(hash);
    same(r,want,hash);
    same(lib.parseRoute(lib.routeHash(r)),want,hash);
  }
  const chat=lib.parseRoute("#/g/g1/a/7"),up=lib.parentRoute(chat);
  assert.equal(lib.routeHash(up),"#/g/g1");
  assert.equal(lib.routeHash(lib.parentRoute(up)),"#/");
});

test("a graph's line says what there is, and only that",()=>{
  assert.equal(lib.graphLine({running:3,questions:1,errors:1}),"실행 중 3 · 질문 1 · 오류 1");
  assert.equal(lib.graphLine({running:0,questions:0,errors:0}),"쉬는 중");
  assert.equal(lib.graphLine({paused:true,running:1}),"멈춤 · 실행 중 1");
  assert.equal(lib.graphLine({retrying:3,limited:2}),"재시도 1 · 한도 2");
  assert.equal(lib.graphLine({retrying:1,limited:2}),"한도 2");
  assert.equal(lib.graphLine(undefined),"아직 열지 않음");
});

test("the chat has one band: paused, then the limit, then the error",()=>{
  const at=new Date(2026,0,2,15,40).getTime();
  const band=(paused,n,retry,now=at-60000)=>lib.chatBand(paused,n,retry,now);
  assert.equal(band(true,{limited:true,status:"error"},4).button,"이어서 진행");
  assert.equal(band(false,{limited:true,retry_at_ms:at,status:"error"},4).text,"사용 한도를 다 썼어요. 15:40에 다시 시작해요");
  assert.equal(band(false,{limited:true,retry_at_ms:at},4,at-864e5).text,"사용 한도를 다 썼어요. 1월 2일 15:40에 다시 시작해요");
  for(const n of [{limited:true,retry_at_ms:null,status:"waiting"},{limited:true,retry_at_ms:at-60000}])assert.equal(band(false,n,4).text,"사용 한도가 풀리면 다시 시작해요");
  same(band(false,{status:"error",failure_kind:"network",retry_at_ms:at},4),{kind:"retrying",text:"연결 오류가 났어요. 곧 다시 시도해요"});
  const error=(failure_kind,retry)=>band(false,{status:"error",failure_kind},retry);
  assert.match(error("auth").text,/PC의 Wovi에서 로그인/);
  assert.match(error("not-installed").text,/PC의 Wovi에서 설치/);
  same(error("other",31),{kind:"error",text:"오류로 멈췄어요",button:"다시 시도",request:31});
  assert.equal(error("other",null).button,null);
  assert.equal(band(false,{status:"running"},4),null);
});

// ── an answer's marks (`md.js`, mobile spec 11.5, criteria 1 and 2 of its third unit) ──
const md=vm.createContext({URL});
vm.runInContext(read("lib.js")+read("md.js"),md);
// A run in short: `글`, `<bold 글>`, `<글 → https://…>`, `<code 글 → https://…>`.
const run=r=>r.as||r.url?`<${[r.as,r.text].filter(Boolean).join(" ")}${r.url?` → ${r.url}`:""}>`:r.text;
const runs=rs=>rs.map(run).join("");
// The blocks of `text` in short, as in the app's own tests.
const shapes=text=>md.mdBlocks(text).map(b=>({
  heading:()=>`#${b.level} ${runs(b.text)}`,text:()=>`p ${runs(b.text)}`,quote:()=>`> ${runs(b.text)}`,
  item:()=>`${b.indent} ${b.marker} ${runs(b.text)}`,rule:()=>"rule",plain:()=>"plain",
  code:()=>`code ${b.lang} ${JSON.stringify(b.code)}${b.closed?"":" open"}${b.item?" in item":""}`,
  table:()=>["table",b.head,...b.rows].map(r=>typeof r==="string"?r:r.map(runs).join("|")).join(" / "),
}[b.type]()));
const reads=table=>{for(const [text,...want] of table)same(shapes(text),want,JSON.stringify(text));};

test("an answer's blocks are the app's (`markdown.rs`)",()=>reads([
  ["### 요약\n일반 **굵은** 문장과 `inline_code` 포함.\n\n- 첫 번째 항목\n  - 중첩 항목\n- [x] 완료된 작업\n1. 순서 목록\n\n> 인용문 테스트\n\n```rust\nfn hello() {\n    println!(\"hi\");\n}\n```\n---\n",
    "#3 요약","p 일반 <bold 굵은> 문장과 <code inline_code> 포함.","0 • 첫 번째 항목","1 ◦ 중첩 항목","0 ☑ 완료된 작업","0 1. 순서 목록","> 인용문 테스트",'code rust "fn hello() {\\n    println!(\\"hi\\");\\n}"',"rule"],
  ["| 항목 | 상태 |\n| --- | --- |\n| UI | 완료 |\n\n```ts\nconst x = 1;\n","table / 항목|상태 / UI|완료",'code ts "const x = 1;" open'],
  ["| A | B | C |\n| --- | --- | --- |\n| 1 |\n| 1 | 2 | 3 | 4 |\n","table / A|B|C / 1|| / 1|2|3"],
  ["a | b\n:-|-:\n1 | 2\n끝","table / a|b / 1|2","p 끝"],
  ["# 하나 #\n####### 일곱\n#없음\n######","#1 하나","p ####### 일곱\n#없음","#6 "],
  ["* 하나\n+ 둘\n        - 깊은 것\n12) 셋\n12345. 문단","0 • 하나","0 • 둘","3 ◦ 깊은 것","0 12. 셋","p 12345. 문단"],
  ["* * *\n___\n-*-\n--","rule","rule","p -*-\n--"],
  ["> 하나\n>둘\n  > 셋\n뒤","> 하나\n둘\n셋","p 뒤"],
  ["앞\n둘째 줄  \r\n\r\n뒤","p 앞\n둘째 줄","p 뒤"],
  ["<b>굵게</b>\n<!-- 말 -->","p <b>굵게</b>\n<!-- 말 -->"],
]));

test("code blocks open and close as in the app (`fence.rs`)",()=>{
  reads([
    ["   ```rust\n   a\n     b\n   ```\n뒤",'code rust "a\\n  b"',"p 뒤"],
    ["- 하나\n    ```rust\n    a\n      b\n    ```\n- 둘","0 • 하나",'code rust "a\\n  b"',"0 • 둘"],
    ["1. 하나\n\n\t```\n\ta\n\t\tb\n\t```\n2. 둘","0 1. 하나",'code  "a\\n\\tb"',"0 2. 둘"],
    ["            ```\n            a\n            ```",'code  "a"'],
    ["             ```\n             a\n             ```","p              ```\n             a\n             ```"],
    ["             ```\na\n```\nb","p              ```\na",'code  "b" open'],
    ["앞 글\n      ~~~\n      a\n      ~~~\n뒤 글","p 앞 글",'code  "a"',"p 뒤 글"],
    ["  ```\r\n  a\r\n  ```\r\n뒤",'code  "a"',"p 뒤"],
    ["1. ```rust\n   a\n     b\n   ```\n2. ~~~\n   c\n   ~~~","0 1. ",'code rust "a\\n  b" in item',"0 2. ",'code  "c" in item'],
    ["- [ ] ```py\n  def f():\n      return 1\n  ```","0 ☐ ",'code py "def f():\\n    return 1" in item'],
    ["    ```py\ndef f():\n    return 1\n```",'code py "def f():\\n    return 1"'],
    ["- ```a``` 뒤\n- 둘","0 • <code a> 뒤","0 • 둘"],
    ["````text\n```chart\n{}\n```\n````\n뒤",'code text "```chart\\n{}\\n```"',"p 뒤"],
    ["> ```chart\n> {}\n> ```\n뒤","> ```chart\n{}\n```","p 뒤"],
  ]);
  for(const [item,shown] of [["- ","0 • "],["* ","0 • "],["  - ","1 ◦ "],["- [ ] ","0 ☐ "],["- [x] ","0 ☑ "],["1. ","0 1. "],["1) ","0 1. "],["-   ","0 • "],["1. [ ] ","0 1. [ ]"]])
    same(shapes(`${item}\`\`\`chart\n{}\n\`\`\`\n- 다음`),[shown,'code chart "{}" in item',"0 • 다음"],item);
  const opens=line=>md.mdBlocks(line+"\n\n글")[0].type==="code"||md.mdBlocks(line+"\n\n글").some(b=>b.type==="code");
  for(const [indent,yes] of [["",1],["            ",1],["             ",0],["\t\t\t",1],["\t\t\t ",0],[" \t",1],["  \t   \t",0],["        \t",1],["         \t",0]])
    for(const mark of ["```","~~~","- ```","1. ~~~","- [ ] ```"])assert.equal(opens(indent+mark),!!yes,JSON.stringify(indent+mark));
  for(const [line,lang] of [["```  Chart  title=1 ","Chart"],["~~~~ mermaid","mermaid"],["~~~ a`b","a`b"],["~~~a~~~","a~~~"]])assert.equal(md.mdBlocks(line)[0].lang,lang);
  for(const line of ["``","~~","```a```","``` a ` b","글 ```","-```","1.```","12345. ```","- - ```","- 1. ```","- [y] ```","- [ ]```","-\t```"])assert.equal(opens(line),false,line);
  for(const [last,yes] of [["```",1],["`````",1],["```  ",1],["                    ```",1],["``",0],["~~~",0],["```rust",0],["``` .",0],["- ```",0]])
    assert.equal(md.mdBlocks("```\na\n"+last+"\n뒤")[0].closed,!!yes,last);
  for(const [text,want] of [["    ```\n  a\n\n \n     \n    b\n    ```",["a","","","   ","  b"]],["  ```\n\ta\n \tb\n  \tc\n  ```",["  a","   b","\tc"]],["      ```\n\t\ta\n\t  b\n      ```",["  a","b"]]])
    same(md.mdBlocks(text)[0].code.split("\n"),want,text);
});

test("marks inside a line are the app's",()=>reads([
  ["정상 __강조__ 와 (__굵게__) 그리고 한**글**강조","p 정상 <bold 강조> 와 (<bold 굵게>) 그리고 한<bold 글>강조"],
  ["도구 mcp__graph__send_message 와 foo__bar__baz 호출","p 도구 mcp__graph__send_message 와 foo__bar__baz 호출"],
  ["앞 __foo__bar 뒤 **열림 ~~열림 *열림 `열림","p 앞 __foo__bar 뒤 **열림 ~~열림 *열림 `열림"],
  ["한글 *기울임* ~~취소~~ 2 * 3 * 4","p 한글 <italic 기울임> <strike 취소> 2 * 3 * 4"],
  ["``a`b`` ` c ` \\*별\\* **`코드`**","p <code a`b> <code  c > *별* <bold code 코드>"],
  ["앞 https://a.com/b. 뒤","p 앞 <https://a.com/b → https://a.com/b>. 뒤"],
  ["https://a.com/a\\_b","p <https://a.com/a_b → https://a.com/a_b>"],
  ["[글](<https://a.com> \"제목\") [글](https://a.com \"닫는 ) 제목\")","p <글 → https://a.com/> <글 → https://a.com/>"],
  ["<https://a.com/한국어>","p <https://a.com/한국어 → https://a.com/%ED%95%9C%EA%B5%AD%EC%96%B4>"],
  ["**[글](https://a.com)** *[글](https://a.com)* ~~https://a.com~~","p <bold 글 → https://a.com/> <italic 글 → https://a.com/> <strike https://a.com → https://a.com/>"],
  ["`curl https://a.com/x`","p <code curl ><code https://a.com/x → https://a.com/x>"],
  ["| 앞 https://a.com/b |\n| --- |","table / 앞 <https://a.com/b → https://a.com/b>"],
  ["수정: [editor.rs](file:///C:/p/src/editor.rs#L10-L20) 및 file:///C:/p/text_input.rs","p 수정: <file editor.rs> 및 <file text_input.rs>"],
  ["[C:/U/src/theme.rs](file:///C:/U/src/theme.rs#L42)","p <file theme.rs:L42>"],
  ["보기: [보고서 \\[1\\].pdf](<file:///tmp/%EB%B3%B4%20%5B1%5D.pdf>) 끝","p 보기: <file 보고서 [1].pdf> 끝"],
  ["[1798022771422-0-메모.txt](<file:///h/x-attachments/2026-12/1798022771422-0-%EB%A9%94.txt>)","p <file 메모.txt>"],
  ["[1798022771422-0-메모.txt](<file:///h/x/1798022771422-0-%EB%A9%94.txt>)","p <file 1798022771422-0-메모.txt>"],
  // The web's pictures are links, the PC's are names: neither is asked for.
  ["![그림 [1]](https://a.com/x.png)","p <그림: 그림 [1] → https://a.com/x.png>"],
  ["앞 ![](https://a.com/y.png) ![a](file:///tmp/a%20b.png)","p 앞 <그림 → https://a.com/y.png> <picture a>"],
  ["![](/tmp/a%20b.png)","p <picture a b.png>"],
]));

test("addresses are found as in the app (`links.rs`)",()=>{
  for(const [text,want] of [
    ["https://a.com/b.","https://a.com/b"],["(https://a.com/b)","https://a.com/b"],["https://en.wikipedia.org/wiki/Rust_(language)","https://en.wikipedia.org/wiki/Rust_(language)"],
    ["https://a.com/b를 보세요","https://a.com/b"],["https://a.com에서","https://a.com/"],["https://github.com/o/r/pull/12입니다.","https://github.com/o/r/pull/12"],
    ["https://a.com/wiki/도로","https://a.com/wiki/%EB%8F%84%EB%A1%9C"],["https://a.com/를","https://a.com/"],["https://a.com/a_b__c__d","https://a.com/a_b__c__d"],
    ["https://github.com/o/r/pull/12(머지됨)","https://github.com/o/r/pull/12"],["https://a.com/b/에서는","https://a.com/b/"],["https://a.com/{id}",null],["https://a.com/${id}",null],["https://a.com/<id>",null],
    ["https://a.com<br>","https://a.com/"],["https://www.gіthub.com",null],["https://a.com/café/menu",null],["http://서버:3000/",null],["https://한글.kr",null],["https://a.com.한국",null],
    ["https://a.com/very-lo…",null],["https://a.com/very-lo...",null],["https://",null],["\"https://a.com/b\"","https://a.com/b"],["HTTPS://A.com/B","https://a.com/B"],
    ["xhttps://a.com",null],["3https://a.com",null],["주소는https://a.com","https://a.com/"],["https://a.com/b.,;:!?'*","https://a.com/b"],["https://a.com/b...)",null],
    ["https://a.com/compare/a...b","https://a.com/compare/a...b"],["https://a.com/b]","https://a.com/b"],["https://a.com/b[","https://a.com/b"],
  ])same(md.mdBlocks(text).flatMap(b=>b.text).filter(r=>r.url).map(r=>r.url),want?[want]:[],text);
  const note=(label,url)=>md.mdHostNote(label,new URL(url));
  for(const [label,url,yes] of [["github.com","https://evil.com/",1],["github.com:443","https://evil.com/",1],["→ github.com","https://evil.com/",1],["gіthub.com","https://evil.com/",1],["git\u200bhub.com","https://evil.com/",1],["github。com","https://evil.com/",1],["github.com.","https://evil.com/",1],
    ["github.com","https://docs.github.com/",0],["README.md","https://github.com/",0],["여기","https://evil.com/",0],["WWW.GITHUB.COM","https://github.com/",0],["docs.github.com","https://github.com/",1],["github.com → evil.com","https://github.com/",1],["https://","https://evil.com/",1],["example.me","https://evil.com/",0]])
    assert.equal(note(label,url),yes?`(${new URL(url).hostname})`:null,label);
  reads([
    ["[https://github.com](https://evil.com)","p <https://github.com → https://evil.com/><note  (evil.com)>"],
    ["[git\u200bhub.com](https://evil.com)","p <github.com → https://evil.com/><note  (evil.com)>"],
    ["<https://gіthub.com/x>","p <https://gіthub.com/x → https://xn--gthub-n2e.com/x><note  (xn--gthub-n2e.com)>"],
    // Only the PC itself could open these.
    ["http://localhost:3000/a 와 [앱](http://127.0.0.1:1)","p http://localhost:3000/a<note  (PC에서만 열려요)> 와 앱 (http://127.0.0.1:1)<note  (PC에서만 열려요)>"],
    ["`http://localhost:3000` `curl http://localhost:3000`","p <code http://localhost:3000><note  (PC에서만 열려요)> <code curl http://localhost:3000>"],
  ]);
  for(const at of ["http://localhost:3000","https://app.localhost","http://127.2.3.4","http://0.0.0.0","http://[::1]:3000","http://0x7f000001","http://localhost.:3000/","http://[::ffff:127.2.3.4]/"])assert.equal(md.mdIsLocal(at),true,at);
  for(const at of ["https://localhost.evil.com","http://128.0.0.1","http://[::2]","https://example.com","http://[::ffff:128.0.0.1]/"])assert.equal(md.mdIsLocal(at),false,at);
  const many=md.mdBlocks("[글](https://a.com/) ".repeat(501))[0].text.filter(r=>r.url);
  assert.equal(many.length,500);
});

test("what isn't a safe address of the web never leads anywhere",()=>{
  const long="https://a.com/"+"a".repeat(2048);
  const bad=["javascript:alert(1)","JavaScript:alert(1)","data:text/html,<script>1</script>","vbscript:x","mailto:a@b.com","//a.com","/api/ping","#/questions","blob:x","https:a.com","https://","https://a@b.com","https://user:pass@a.com","https://@a.com","https://github.com@evil.com",
    "https://a.com\\b","https://a.com/a b","https://a.com/\tb","https://a.com/\u0085b","https://a.com/\u200b","https://a.com/\u202egnp.exe","https://a\u00ad.com","https://a.com/\u2066x","https://[broken/",long];
  for(const to of bad){
    assert.equal(md.mdAddress(to),null,to);
    for(const text of [`[글](${to})`,`[글](<${to}>)`,`![글](${to})`,`<${to}>`,to,`**[글](${to})**`,`\`${to}\``]){
      // At most the start of it, where that is an address of its own and all that is seen.
      for(const r of md.mdBlocks(text).flatMap(b=>b.text).filter(r=>r.url))assert.ok(to.startsWith(r.text)&&new URL(r.text).href===r.url,`${text} → ${r.text} ${r.url}`);
    }
  }
  same(shapes("[글](javascript:alert(1)) [글](https://github.com@evil.com)"),["p 글 (javascript:alert(1)) 글 (https://github.com@evil.com)"]);
});

test("any text is read in time that goes with its length",()=>{
  const bits=["*","**a ","__a","**","_",".__a","~~","[","[a](","[](","[a]","![","!","(","`","`a``b","`` ` ","|","||\n","a|b\n-|-\n","|-","<","<http://","https://","https://a.com/a ","https://a.com/가","- ","  - ","> ","#","# a\n","\t"," ","\n","\\","```\n","~~~a\n","1. ","\u200b","가 ","file:///a "];
  const texts=bits.flatMap(b=>["","]`**__~~)>\n|-|","]()","]( )"].map(end=>b.repeat(Math.ceil(100000/b.length))+end));
  texts.push(Array.from({length:100},(_,i)=>">".repeat(i+1)+" 글").join("\n"),Array.from({length:100},(_,i)=>"  ".repeat(i)+"- 글").join("\n"),"|".repeat(400)+"\n"+"-|".repeat(400)+"\n"+"|\n".repeat(90000),Array.from({length:440},(_,i)=>"`".repeat(440-i)).join(" "));
  for(const text of texts){
    // Again when it took long: a busy computer is slow once, a slow text every time.
    // Its own time, not that of others who are given the processor.
    let blocks,ms=Infinity;
    for(let i=0;i<5&&ms>=500;i++){const from=process.cpuUsage();blocks=md.mdBlocks(text);const {user,system}=process.cpuUsage(from);ms=Math.min(ms,(user+system)/1000);}
    assert.ok(ms<500,`${ms} ms: ${text.slice(0,20)}`);
    assert.ok(blocks.length<=2000&&blocks.reduce((n,b)=>n+(b.type==="table"?(b.rows.length+1)*b.head.length:1),0)<=20000,text.slice(0,20));
  }
  same([shapes("가".repeat(200001)),shapes("a\n\n".repeat(2001)),shapes("a\n\n".repeat(2000)).length],[["plain"],["plain"],2000]);
  // The tables of charts count too: what has no room is a card.
  const wide="```chart\n"+JSON.stringify({type:"bar",title:"t",x:Array(20).fill("a"),series:Array(254).fill({name:"a",values:Array(20).fill(1)})})+"\n```\n";
  same(md.mdBlocks(wide.repeat(6)).map(b=>[b.type,!!b.chart]),[1,1,1,0,0,0].map(c=>["code",!!c]));
  // A few odd lines don't cost the rest its marks.
  same(shapes("[".repeat(3000)+"\n\n**굵게** [글](https://a.com)").slice(1),["p <bold 굵게> <글 → https://a.com/>"]);
});

test("a chart is read as one, or not at all",()=>{
  const chart=more=>JSON.stringify({type:"bar",title:"시간",unit:"초",x:["가","나"],series:[{name:"앞",values:[1234.5,null]}],...more});
  same(md.mdChart(chart()),{title:"시간",unit:"초",x:["가","나"],series:[{name:"앞",values:[1234.5,null]}]});
  assert.ok(md.mdChart(chart({unit:undefined,type:"line"})));
  for(const more of [{type:"pie"},{type:undefined},{title:""},{title:3},{unit:null},{x:[]},{x:["가"]},{x:["가",1]},{x:"가나"},{series:[]},{series:{}},{series:[null]},{series:[{name:"앞"}]},{series:[{name:"앞",values:[1,"2"]}]},{series:[{values:[1,2]}]}])
    assert.equal(md.mdChart(chart(more)),null,JSON.stringify(more));
  for(const code of ["","{","null","[]","3",'{"type":"bar"',chart({title:"가".repeat(17000)}),chart().replace("1234.5","1e999")])assert.equal(md.mdChart(code),null,code.slice(0,20));
  same([0,-0,1234567.25,-1000,999,0.5,1e21,null].map(v=>md.mdNumber(v)),["0","0","1,234,567.25","-1,000","999","0.5","1e+21","–"]);
  same(md.mdBare("## 제목\n**굵게** `코드` mcp__a__b"),"제목\n굵게 코드 mcp__a__b");
});

// Every element in `e`, itself first.
const everyOne=e=>[e,...e.childNodes.flatMap(everyOne)];
const shown=async(text,more="",how)=>{const p=await openPage({hash:"#/",answer:backend().answer,...how});p.world.text=text;return [vm.runInContext(`mdElement(text${more})`,p.world),p];};
test("an answer goes on the page as text, and its links open apart",async()=>{
  const [e]=await shown('<script>alert(1)</script> <img src=x onerror=1> [a](javascript:x) [b](data:x) [c](https://a@b)\n\n<iframe>\n\n# 제목\n- [ ] 할 일\n> **인용** [글](https://a.com "t")\n\n| a | b |\n|--|--|\n| <b>x</b> | 2 |');
  const all=everyOne(e);
  same([...new Set(all.map(x=>x.tag))].sort(),["#text","a","b","div","span","table","tbody","td","th","thead","tr"]);
  assert.match(e.textContent,/^<script>alert\(1\)<\/script> <img src=x onerror=1> a \(javascript:x\) b \(data:x\) c \(https:\/\/a@b\)<iframe>제목☐할 일/);
  same(all.filter(x=>x.tag==="a").map(a=>[a.textContent,a.href,a.target,a.rel]),[["글","https://a.com/","_blank","noopener noreferrer"]]);
});

test("long code and tables open to all of it, and code is copied without its frame",async()=>{
  const lines=n=>Array.from({length:n},(_,i)=>`줄 ${i}`),code=lines(30).join("\n");
  const [e,p]=await shown(`\`\`\`rust\n${code}\n\`\`\`\n\n|n|\n|-|\n${lines(25).join("|\n")}|\n\n\`\`\`\n${lines(20).join("\n")}\n\`\`\``);
  const pre=()=>everyOne(e).filter(x=>x.tag==="pre").map(x=>x.textContent.split("\n").length),rows=()=>everyOne(e).filter(x=>x.tag==="td").length;
  same([pre(),rows()],[[12,20],12]);
  const more=e.buttons().filter(b=>b.textContent==="전체 보기 ▾");
  assert.equal(more.length,2);more.forEach(b=>b.onclick());
  same([pre(),rows(),more[0].textContent,more[0].attrs["aria-expanded"]],[[30,20],25,"접기 ▴","true"]);
  const copy=e.find("복사");let got=null;
  p.world.navigator.clipboard={writeText:async t=>{got=t;}};
  await copy.onclick();assert.equal(got,code);assert.equal(copy.textContent,"복사했어요");
  p.world.navigator.clipboard={writeText:async()=>{throw new Error("no");}};
  for(let i=0;i<2;i++){
    const other=e.buttons().filter(b=>b.textContent==="복사")[0];await other.onclick();
    assert.equal(p.get("toast").textContent,"복사하지 못했어요. 글을 길게 눌러 골라 주세요");assert.equal(other.textContent,"복사");
    p.get("toast").textContent="";delete p.world.navigator.clipboard;
  }
});

test("a chart is a table, and what isn't drawn is a line that opens (criterion 4)",async()=>{
  const chart='{"type":"line","title":"시간","unit":"초","x":["가","나"],"series":[{"name":"앞","values":[1200,null]},{"name":"뒤","values":[3,4]}]}';
  // On the wide page: a phone has the flowchart as a picture.
  const text=["```Chart",chart,"```","```chart",'{"type":"pie",',"}","```","```mermaid","flowchart TD","a-->b","```","- ```mermaid","  a","  ```"].join("\n");
  const [e]=await shown(text,"",{phone:false}),rows=()=>everyOne(e).filter(x=>x.tag==="tr").map(r=>r.childNodes.map(c=>c.textContent));
  same(rows(),[["","앞","뒤"],["가","1,200","3"],["나","–","4"]]);
  assert.match(e.textContent,/^시간단위: 초/);
  assert.match(e.textContent,/차트 · 2줄원문 보기.*순서도 · 2줄원문 보기그림은 PC의 Wovi에서 볼 수 있어요•mermaid복사a$/);
  const source=e.buttons().filter(b=>b.textContent==="원문 보기");
  assert.equal(source.length,3);source.forEach(b=>b.onclick());
  same(everyOne(e).filter(x=>x.tag==="pre").map(x=>x.textContent),[chart,'{"type":"pie",\n}',"flowchart TD\na-->b","a"]);
  source[2].onclick();assert.equal(everyOne(e).filter(x=>x.tag==="pre").length,3);
});

test("what was opened in a text stays open when it is shown anew",async()=>{
  const p=await openPage({hash:"#/",phone:false,answer:backend().answer});p.world.text="```mermaid\na\n```\n\n```\n"+"줄\n".repeat(30)+"```";
  const make=()=>vm.runInContext("mdElement(text,view)",p.world),state=e=>e.buttons().map(b=>b.textContent);
  vm.runInContext("var turns=0,view={open:new Set(),key:'7',around:f=>{turns++;f();}}",p.world);
  const e=make();e.buttons().filter(b=>b.className==="more").forEach(b=>b.onclick());
  same(state(e),["원문 접기","복사","복사","접기 ▴"]);
  same(state(make()),state(e));assert.equal(p.world.turns,2);
  vm.runInContext("view={...view,key:'8'}",p.world);same(state(make()),["원문 보기","복사","전체 보기 ▾"]);
});

// ── a flowchart on the phone (`drawing.js`, docs/phone-screens-spec.md 12) ──
const FLOW="flowchart TD\n a[\"<b>하나</b>\"] -->|\"예\"| b{\"javascript:둘\"}\n b --- a";
const PICTURE={width:300,height:200,nodes:[{x:4,y:4,w:100,h:36,lines:["<b>하나</b>"],shape:"round"},{x:4,y:120,w:120,h:60,lines:["javascript:둘","\u202e셋"],shape:"diamond"}],
  edges:[{points:[[54,40],[54,120]],text:{x:48,y:70,w:13,h:16,lines:["예"]}},{points:[[64,120],[64,40]],kind:"plain"}]};
const fence=code=>"```mermaid\n"+code+"\n```";
// A page with `text` shown in a card that is `width` wide inside; `flow(body)` answers for the pictures.
async function drawn(text,flow,{width=334,...how}={}){
  const s=backend(),p=await openPage({hash:"#/",...how,answer:(m,path,body)=>path==="/api/drawing/flow"?flow(body):s.answer(m,path,body)});
  p.make=(more={})=>{
    p.world.text=text;p.world.more=more;
    const e=vm.runInContext("mdElement(text,{open:new Set(),key:'1',around:f=>f(),...more})",p.world);
    for(const box of everyOne(e))if(box.className==="flow-slot")box.clientWidth=width+24;
    return e;
  };
  p.e=p.make();
  p.asked=()=>p.calls.filter(c=>c.path==="/api/drawing/flow");
  // `api` waits for a thread of its own on the phones' port.
  p.due=async ms=>{for(const t of p.timers.filter(t=>t[0]&&t[1]===ms)){const f=t[0];t[0]=null;f();}await p.settle();};
  return p;
}
const svgOf=e=>everyOne(e).find(x=>x.tag==="svg");

test("a flowchart is drawn from the places it gets, and its words are only words",async()=>{
  const p=await drawn("앞\n\n"+fence(FLOW)+"\n\n뒤",()=>({body:PICTURE}));
  // Nothing is asked for before it is near.
  assert.equal(p.asked().length,0);assert.match(p.e.textContent,/순서도 · 3줄원문 보기/);assert.ok(!/그리는 중|PC의/.test(p.e.textContent));
  await p.near();
  same(p.asked().map(c=>[c.method,c.body]),[["POST",{code:FLOW,width:334}]]);
  const svg=svgOf(p.e),all=everyOne(svg);
  same([...new Set(all.map(x=>x.tag))].sort(),["path","rect","svg","text"]);
  same(all.filter(x=>x.tag==="text").map(x=>x.textContent),["예","<b>하나</b>","javascript:둘","\u202e셋"]);
  // No word is in an attribute, but in the picture's name.
  for(const x of all)for(const [k,v] of Object.entries(x.attrs||{}))if(k!=="aria-label")assert.ok(!/하나|둘|셋|예/.test(v),`${k}=${v}`);
  assert.equal(svg.attrs["aria-label"],"순서도. <b>하나</b>에서 javascript:둘 \u202e셋으로: 예. javascript:둘 \u202e셋에서 <b>하나</b>로.");
  same([svg.attrs.viewBox,svg.style.maxWidth,svg.style.minWidth,svg.attrs.role],["0 0 300 200","300px","240px","img"]);
  same(p.e.buttons().map(b=>b.textContent),["원문 보기","크게 보기"]);
  p.e.find("원문 보기").onclick();assert.equal(everyOne(p.e).find(x=>x.tag==="pre").textContent,FLOW);
  // Two lines, one of them without an arrow.
  assert.equal(all.filter(x=>x.attrs.d==="M-7 -4.5L0 0L-7 4.5").length,1);
  // Shown anew it is there at once, and not asked for again.
  assert.ok(svgOf(p.make()));await p.near();assert.equal(p.asked().length,1);
});

test("why there is no picture is said, with the source",async()=>{
  const no=(status,code,error="글")=>({status,body:{error,code}});
  const say=async(flow,how)=>{const p=await drawn(fence(FLOW),flow,how);await p.near();return p;};
  // It can't be drawn: remembered as well.
  let p=await say(()=>no(422,"not_drawn","3번째 줄: 까닭"));
  assert.match(p.e.textContent,/^순서도 · 3줄원문 보기3번째 줄: 까닭$/);
  p.make();await p.near();assert.equal(p.asked().length,1);
  p.e.find("원문 보기").onclick();assert.equal(everyOne(p.e).find(x=>x.tag==="pre").textContent,FLOW);
  // An older backend: nothing to try again.
  for(const old of [no(404,"missing"),no(403,"not_allowed")]){
    p=await say(()=>old);assert.equal(p.asked().length,1);
    same(p.e.buttons().map(b=>b.textContent),["원문 보기"]);assert.ok(!p.e.textContent.includes("받지 못했어요"));
  }
  // Cut off, broken, or nonsense: once more by hand.
  let left=1;
  for(const bad of [()=>{throw new Error("cut");},()=>no(500,"failed"),()=>({body:{...PICTURE,width:"300"}}),()=>({body:{...PICTURE,nodes:[{...PICTURE.nodes[0],x:null}]}}),()=>({body:{...PICTURE,edges:[{points:[[1,2]]}]}}),()=>({body:{}})]){
    left=1;p=await say(()=>left-->0?bad():{body:PICTURE});
    assert.match(p.e.textContent,/그림을 받지 못했어요다시 시도$/);assert.equal(svgOf(p.e),undefined);
    p.e.find("다시 시도").onclick();await p.settle();assert.ok(svgOf(p.e));
  }
  // Busy: once more by itself after a second, then as cut off.
  left=1;p=await say(()=>left-->0?no(503,"busy"):{body:PICTURE});
  assert.equal(p.asked().length,1);await p.due(1000);assert.equal(p.asked().length,2);assert.ok(svgOf(p.e));
  p=await say(()=>no(503,"busy"));await p.due(1000);await p.due(1000);
  assert.equal(p.asked().length,2);assert.match(p.e.textContent,/그림을 받지 못했어요다시 시도$/);
  // What the backend would refuse for its length isn't sent.
  const long=await drawn(fence("flowchart TD\n%% "+"가".repeat(6000)),()=>({body:PICTURE}));await long.near();
  assert.equal(long.asked().length,0);assert.match(long.e.textContent,/그림 원문은 16,384바이트까지예요$/);
});

test("two are asked for at a time, one text once, and thirty are remembered",async()=>{
  const wait=[],texts=n=>Array.from({length:n},(_,i)=>fence(`flowchart TD\na${i}`)).join("\n\n");
  let p=await drawn(texts(5)+"\n\n"+fence("flowchart TD\na0"),()=>new Promise(done=>wait.push(()=>done({body:PICTURE}))));
  await p.near();assert.equal(p.asked().length,2);
  // Slow: only now is that said.
  assert.ok(!p.e.textContent.includes("그리는 중"));
  for(let i=0;i<5;i++){while(wait.length)wait.shift()();await p.settle();}
  assert.equal(p.asked().length,5);assert.equal(everyOne(p.e).filter(x=>x.tag==="svg").length,6);
  p=await drawn(texts(31),()=>({body:PICTURE}));await p.near();for(let i=0;i<20;i++)await p.settle();
  assert.equal(p.asked().length,31);
  // The first is forgotten, the last isn't.
  p.world.text=fence("flowchart TD\na30");assert.ok(svgOf(vm.runInContext("mdElement(text)",p.world)));
  p.world.text=fence("flowchart TD\na0");assert.ok(!svgOf(vm.runInContext("mdElement(text)",p.world)));
  // With the connection all of it goes.
  vm.runInContext("dropFlows()",p.world);
  p.world.text=fence("flowchart TD\na30");assert.ok(!svgOf(vm.runInContext("mdElement(text)",p.world)));
});

test("an answer being written has no picture yet, and other diagrams stay code",async()=>{
  const p=await drawn("```mermaid\nflowchart TD\na",()=>({body:PICTURE}));
  assert.match(p.e.textContent,/^순서도 · 2줄원문 보기/);
  assert.equal(p.make({writing:true}).textContent,"순서도를 쓰는 중…");
  await p.near();assert.equal(p.asked().length,0);
  const other=code=>vm.runInContext("flowIsOther(text)",Object.assign(p.world,{text:code}));
  for(const code of ["sequenceDiagram\nA->>B: x","\n%% 말\npie title x","%%{init: {}}%%\nclassDiagram","stateDiagram-v2\nGraph --> x"])assert.equal(other(code),true,code);
  for(const code of ["","%% 말","flowchart TD\na","graph LR;a-->b","  Flowchart TB\na","---\ntitle: x\n---\nflowchart TD\na","%%{init: {\n}}%%\ngraph TD\na"])assert.equal(other(code),false,code);
  p.world.text=fence("sequenceDiagram\nA->>B: x");assert.match(vm.runInContext("mdElement(text)",p.world).textContent,/^mermaid복사sequence/);
});

test("the picture's name has twenty lines at most",async()=>{
  const node=i=>({x:4,y:i*50,w:60,h:36,lines:[`일 ${i}`]});
  const many={width:100,height:2000,nodes:Array.from({length:33},(_,i)=>node(i)),edges:Array.from({length:32},(_,i)=>({points:[[30,i*50+36],[30,i*50+50]]}))};
  const p=await drawn(fence(FLOW),()=>({body:many}));await p.near();
  const name=svgOf(p.e).attrs["aria-label"];
  assert.ok(name.startsWith("순서도. 일 0에서 일 1로. 일 1에서 일 2로. ")&&name.endsWith("일 19에서 일 20으로. 외 12개."),name);
  same(["서울","창고","확인","A","10","7"].map(w=>vm.runInContext(`flowToward(${JSON.stringify(w)})`,p.world)),["로","로","으로","로","으로","로"]);
});

const line=(seq,kind,text,more)=>({seq,kind,text,time:"10:00:00",...more});
test("steps are one block, a tool and its result one step",()=>{
  const entries=[
    line(1,"UserIn","해 주세요",{req_id:1}),
    line(2,"Thinking","음"),
    line(3,"Tool","$ ls",{call_id:"a",note:"파일 보기"}),line(4,"ToolResult","x",{call_id:"a"}),
    line(5,"Tool","$ cargo test",{call_id:"b"}),line(6,"ToolResult","",{call_id:"b"}),
    line(7,"Assistant","다 됐어요"),
    line(8,"SendOut","→ qa: web (req 5): 봐 주세요: 지금",{peer:"qa: web",req_id:5}),
    line(9,"System","턴 끝"),
  ];
  const blocks=lib.logBlocks(entries,true);
  same(blocks.map(b=>b.type),["user","steps","answer","peer","steps"]);
  assert.equal(blocks[1].count,3);
  assert.equal(blocks[1].live,undefined);
  assert.equal(blocks[3].head,"→ qa: web");
  assert.equal(blocks[3].text,"봐 주세요: 지금");
  assert.equal(blocks[4].live,true);
  assert.equal(lib.logBlocks(entries,false)[4].live,undefined);
  assert.equal(lib.logBlocks(entries.slice(0,5),true)[1].line,"$ cargo test");
  // A page that starts between a tool and its result.
  same(lib.logBlocks(entries.slice(3,4),false).map(b=>[b.count,b.line]),[[0,"x"]]);
});

test("folded lines go under theirs, or show by themselves when it isn't here",()=>{
  const entries=[
    line(1,"Assistant","결과"),
    line(2,"ReplyOut","→ user (req 4): 결과",{req_id:4,peer:"user",folded_into:1,fold_kind:"delivered"}),
    line(3,"ReplyOut","→ lead (req 5): 답",{req_id:5,peer:"lead"}),
    line(4,"Assistant","마무리",{folded_into:3,fold_kind:"closing"}),
    line(5,"Assistant","답",{folded_into:3,fold_kind:"same"}),
  ];
  const blocks=lib.logBlocks(entries,false);
  same(blocks.map(b=>[b.entry.seq,(b.folds||[]).map(f=>f.seq)]),[[1,[2]],[3,[4]]]);
  same(lib.logBlocks(entries.slice(3),false).map(b=>b.entry.seq),[4,5]);
});

test("how a turn ended goes with its answer, and no other line is missing (criterion 4)",()=>{
  let seq=0;const e=(kind,text,turn,more)=>line(++seq,kind,text,{...(turn!=null?{turn_id:turn}:{}),...more});
  const brief=(entries,running)=>lib.logBlocks(entries,running).map(b=>[b.type,b.entry?b.text:b.steps.map(s=>s.text).join("+"),...(b.ended!=null?[b.ended]:[])]);
  const end=(turn,cost="비용 $0.01")=>e("System",`턴 종료 · ${cost}`,turn);
  // The user wrote on before the turn was over: that waits for a turn of its own.
  same(brief([e("UserIn","하나",1),e("Tool","ls",1),e("Assistant","중간",1),e("Tool","cat",1),e("Assistant","답",1),e("UserIn","둘"),end(1,"Opus 5.6 · 비용 $0.0123"),e("Assistant","답 둘",2),end(2)]),
    [["user","하나"],["steps","ls"],["answer","중간"],["steps","cat"],["answer","답","Opus 5.6 · 비용 $0.0123"],["user","둘"],["answer","답 둘","비용 $0.01"]]);
  // No answer: with the steps. Those of the next turn join them, and are counted alone.
  const steps=[e("RequestIn","← lead (req 1): 해 줘",3,{peer:"lead"}),e("Tool","ls",3),end(3),e("System","알림 · qa: 끝",4)];
  same(brief(steps),[["peer","해 줘"],["steps","ls+알림 · qa: 끝","비용 $0.01"]]);
  assert.equal(lib.logBlocks(steps).at(-1).count,2);
  // Nothing of its turn is here: the first line of a page, and a turn that said nothing.
  same(brief([end(4),e("UserIn","셋",5),end(5)]),[["user","셋"]]);
  same(brief([e("Assistant","앞의 답",6),e("UserIn","넷",7),end(7)]),[["answer","앞의 답"],["user","넷"]]);
  // A turn that runs has no such line yet; one that was stopped says so.
  same(brief([e("Tool","ls",8),e("System","■ 중지됨",8),e("Error","턴 종료 · 오류",8),e("System","알림 · lead: 턴 종료 · 아님",8)],true),[["steps","ls+■ 중지됨"],["error","턴 종료 · 오류"],["steps","알림 · lead: 턴 종료 · 아님"]]);
  // Logs from before turns had numbers.
  same(brief([e("UserIn","가"),e("Assistant","답 가"),end(),e("UserIn","나"),end(),e("Tool","ls"),end()]),[["user","가"],["answer","답 가","비용 $0.01"],["user","나"],["steps","ls","비용 $0.01"]]);
  // Words that joined the work don't begin a turn.
  same(brief([e("Assistant","답 가"),e("UserIn","덧",null,{joined:true}),end()]),[["answer","답 가","비용 $0.01"],["user","덧"]]);
});

test("an edited waiting message shows once, a joined one apart",()=>{
  const entries=[line(1,"UserIn","옛",{req_id:3}),line(2,"UserIn","새",{req_id:3}),line(3,"UserIn","덧",{req_id:3,joined:true})];
  same(lib.logBlocks(entries,false).map(b=>b.text),["새","덧"]);
});

test("a log answer replaces what it covers, and a turn that is over is read again",()=>{
  const old=[line(1,"UserIn","a"),line(2,"Assistant","b"),line(3,"Assistant","c")];
  const merged=(j,since)=>lib.mergeLog(old,j,since).map(e=>e.seq+e.text);
  same(merged({entries:[line(2,"Assistant","B")]},2),["1a","2B"]);
  same(merged({entries:[line(4,"Assistant","d")]},4),["1a","2b","3c","4d"]);
  same(merged({reset:true,entries:[line(9,"Assistant","z")]},4),["9z"]);
  same(merged({entries:[line(0,"Assistant","y")]},null),["0y","1a","2b","3c"]);
  const at=(log,node)=>lib.logSince({loaded:true,entries:[{seq:1}],...log},node);
  assert.equal(at({foldFrom:null,next:5},{log_next_seq:5,running_from:null}),null);
  assert.equal(at({foldFrom:null,next:5},{log_next_seq:8,running_from:null}),5);
  assert.equal(at({foldFrom:3,next:5},{log_next_seq:5,running_from:null}),3);
  assert.equal(at({foldFrom:3,next:5},{log_next_seq:9,running_from:7}),3);
  // Of a long turn only the lines that are here.
  assert.equal(at({foldFrom:3,next:500,entries:[{seq:400}]},{log_next_seq:500,running_from:null}),400);
  assert.equal(at({foldFrom:3,next:5},{log_next_seq:6,running_from:3}),5);
});

test("a text answers the questions its band showed, or is a new request",()=>{
  const q=[{id:31,text:"첫 화면에 무엇을?\n둘째 줄"},{id:32,text:"둘"}];
  same(lib.messageFor("네",q,false),{content:"네",answer_to:[31,32]});
  same(lib.messageFor("네",q,true),{content:"네",new_request:true});
  same(lib.messageFor("네",[],false),{content:"네",new_request:true});
  assert.equal(lib.questionBand([],false,false),null);
  assert.equal(lib.questionBand(q.slice(0,1),false,false).text,"질문에 답해요: 첫 화면에 무엇을?");
  assert.equal(lib.questionBand(q,false,false).text,"질문 2개에 한 번에 답해요");
  assert.equal(lib.questionBand(q,true,false).button,"질문에 답하기");
  assert.match(lib.questionBand([],false,true).text,/이미 닫혔어요/);
});

test("a text sent again keeps its id while the backend remembers it",()=>{
  let n=0;const id=()=>"id"+(++n),body={content:"a",new_request:true};
  const first=lib.sendPlan(null,body,1000,7,id).tried;
  same(first,{client_id:"id1",body,first_ms:1000,started_ms:7,how:"message"});
  assert.equal(lib.sendPlan(first,{content:"a",answer_to:[1]},2000,7,id).tried,first);
  same(lib.sendPlan(first,body,1000+10*60*1000,7,id),{unsure:true});
  same(lib.sendPlan(first,body,2000,8,id),{unsure:true});
  for(const [kind,want] of [["none",true],["offline",true],["gone",true],["stopping",true],["refused",false],["auth",false]])assert.equal(lib.maybeDone({kind}),want,kind);
});

test("what is wrong with the connection is said after 15 seconds",()=>{
  same([[502,false],[504,true],[503,false],[503,true],[500,true],[409,true]].map(a=>lib.answerFailure(...a)),["gone","gone","gone","stopping",null,null]);
  same([1,2,3,4,5,6,50].map(lib.retryDelay),[1000,2000,4000,8000,15000,15000,15000]);
  const c=(kind,message)=>({since:100000,kind,message,okAt:99000});
  assert.equal(lib.connBand({since:null},0),null);
  same(lib.connBand(c("none"),114999),{thin:true,text:"다시 연결하는 중…"});
  assert.equal(lib.connBand(c("none"),115000).text,"PC에 연결할 수 없어요");
  assert.equal(lib.connBand(c("gone"),99000+3*60000).text,"PC에는 닿았는데 Wovi 백엔드가 꺼져 있어요. PC에서 Wovi를 열어 주세요");
  assert.equal(lib.connBand(c("gone"),99000+3*60000).old,"3분 전 내용이에요");
  assert.equal(lib.connBand(c("gone"),99000+59000).old,null);
  assert.equal(lib.connBand(c("offline"),115000).text,"휴대폰이 인터넷에 연결되어 있지 않아요");
  assert.equal(lib.connBand(c("stopping","종료하는 중"),115000).text,"종료하는 중");
});

test("a newer page of requests keeps the older cards it reaches",()=>{
  const p=(ids,older)=>({requests:ids.map(id=>({id})),older});
  const merged=(have,page)=>{const m=lib.mergeRequests(have,page);return [m.requests.map(r=>r.id),m.older];};
  same(merged(p([9,8,7,6,5],false),p([10,9,8],true)),[[10,9,8,7,6,5],false]);
  same(merged(p([9,8,7],true),p([30,29],true)),[[30,29],true]);
  same(merged(p([9,8,7],true),p([10,9],false)),[[10,9],false]);
  same(merged(p([],false),p([3],true)),[[3],true]);
});

test("a code is read however it is typed, as the backend reads it",()=>{
  for(const typed of ["K7QM-3XWD","k7qm3xwd"," k7 qm\u20143x-wd\n","K7QM\u00a03XWD"])assert.equal(lib.readCode(typed),"K7QM3XWD",typed);
  assert.equal(lib.readCode("oOiI-lL00"),"00111100");
  for(const typed of ["",null,"K7QM3XW","K7QM3XWDD","K7QM3XWU","K7QM3XW한","K7QM3XW!"])assert.equal(lib.readCode(typed),null,typed);
  same(["#pair=K7QM3XWD","#/pair=k7qm-3xwd","#pair=K7QM%2D3XWD","#pair=","#pair=%E0%A4%A"].map(lib.pairOf),[{code:"K7QM3XWD"},{code:"K7QM3XWD"},{code:"K7QM3XWD"},{code:null},{code:null}]);
  same(["","#/","#/g/pair=K7QM3XWD","#/questions"].map(lib.pairOf),[null,null,null,null]);
});

test("a device is named by its kind and its browser",()=>{
  const apple="AppleWebKit/605.1.15 (KHTML, like Gecko)",blink="AppleWebKit/537.36 (KHTML, like Gecko)";
  for(const [ua,touch,want] of [
    [`Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) ${apple} Version/18.1 Mobile/15E148 Safari/604.1`,5,"iPhone · Safari"],
    [`Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) ${apple} CriOS/130.0 Mobile/15E148 Safari/604.1`,5,"iPhone · Chrome"],
    [`Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) ${apple} Version/18.1 Safari/605.1.15`,5,"iPad · Safari"],
    [`Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) ${apple} Version/18.1 Safari/605.1.15`,0,"Mac · Safari"],
    [`Mozilla/5.0 (Linux; Android 10; K) ${blink} Chrome/130.0.0.0 Mobile Safari/537.36`,5,"Android · Chrome"],
    [`Mozilla/5.0 (Linux; Android 14; SM-S911B) ${blink} SamsungBrowser/25.0 Chrome/121.0.0.0 Mobile Safari/537.36`,5,"SM-S911B · 삼성 인터넷"],
    [`Mozilla/5.0 (Linux; Android 14; Pixel 8 Build/AP2A) ${blink} Chrome/130.0.0.0 Mobile Safari/537.36 EdgA/130.0`,5,"Pixel 8 · Edge"],
    ["Mozilla/5.0 (Android 14; Mobile; rv:132.0) Gecko/132.0 Firefox/132.0",5,"Android · Firefox"],
    ["Mozilla/5.0 (X11; Linux x86_64; rv:152.0) Gecko/20100101 Firefox/152.0",0,"Linux · Firefox"],
    ["",0,"휴대폰"],[undefined,undefined,"휴대폰"],
  ])assert.equal(lib.deviceName(ua,touch),want,ua);
  same([lib.nameToSend("  내 폰 "),lib.nameToSend(" "),[...lib.nameToSend("📱".repeat(50))].length],["내 폰","휴대폰",40]);
});

test("when the server has to show who it is (criterion 13)",()=>{
  const at=(wall,steady=wall)=>({wall,steady});
  assert.equal(lib.needsHello(null,at(1000)),true);
  same([0,5000,14999,15000,60000].map(ms=>lib.needsHello(at(1000),at(1000+ms))),[false,false,false,true,true]);
  // One clock stood still while the phone slept, the other was set back.
  assert.equal(lib.needsHello(at(1000),at(61000,1000)),true);
  assert.equal(lib.needsHello(at(1000),at(900,2000)),true);
  assert.equal(lib.needsHello(at(1000),at(NaN,2000)),true);
});

// As the backend does it: `hmac_hex` in src/phone, with the token's SHA-256 as the key.
const proofOf=(token,nonce)=>createHmac("sha256",createHash("sha256").update(token).digest()).update("wovi-hello:"+nonce).digest("hex");
test("the page works out the same proof as the backend (criterion 13)",async()=>{
  const token="0123456789abcdef".repeat(4);
  for(const nonce of ["abcdefghijklmnop","f".repeat(64),"-_".repeat(20)])assert.equal(await lib.helloProof(webcrypto.subtle,token,nonce),proofOf(token,nonce));
});

test("what is said on the phones' port when the PC can't be reached (2.10)",()=>{
  const text=(kind,message,phone=true)=>lib.connBand({since:100000,kind,message,okAt:null},115000,phone).text;
  assert.equal(text("none"),"PC에 연결할 수 없어요. PC가 켜져 있는지, 휴대폰의 Tailscale이 켜져 있는지 확인해 주세요");
  assert.equal(text("none","",false),"PC에 연결할 수 없어요");
  assert.equal(text("other"),"이 주소에서 다른 프로그램이 답하고 있어요. PC의 Wovi에서 휴대폰 연결을 확인해 주세요");
  assert.equal(text("stopped","멈췄어요"),"멈췄어요");
  assert.equal(text("stopping","준비하는 중"),"준비하는 중");
  same([[403,true,"stopped"],[403,true,"not_allowed"],[403,false,null],[503,true,"preparing"],[503,true,"busy"],[503,false,null]].map(a=>lib.answerFailure(...a)),["stopped",null,null,"stopping","stopping","gone"]);
  same([{unsent:true},{code:"stopped"},{code:"preparing"},{code:"busy"},{code:"graph_closed"},{}].map(e=>lib.neverDone(e)),[true,true,true,true,false,false]);
  assert.equal(lib.maybeDone({kind:"other"}),true);
});

// ── the whole script on a page of plain objects ──
class FakeElement{
  constructor(tag){this.tag=tag;this.childNodes=[];this.dataset={};this.style=Object.defineProperties({},{setProperty:{value(k,v){this[k]=String(v);}},removeProperty:{value(k){delete this[k];}}});this.attrs={};this.className="";this.value="";this.hidden=false;this.parent=null;this.own=null;this.clientWidth=0;this.scrollTop=this.scrollHeight=this.clientHeight=this.offsetHeight=0;
    const names=()=>this.className.split(" ").filter(Boolean);
    this.classList={contains:c=>names().includes(c),add:c=>this.classList.toggle(c,true),remove:c=>this.classList.toggle(c,false),toggle:(c,on=!names().includes(c))=>{this.className=names().filter(x=>x!==c).concat(on?[c]:[]).join(" ");}};}
  get children(){return this.childNodes;}
  get firstChild(){return this.childNodes[0]||null;}
  get lastChild(){return this.childNodes[this.childNodes.length-1]||null;}
  get nextSibling(){return this.parent.childNodes[this.parent.childNodes.indexOf(this)+1]||null;}
  get previousSibling(){return this.parent.childNodes[this.parent.childNodes.indexOf(this)-1]||null;}
  get textContent(){return this.own??this.childNodes.map(c=>c.textContent).join("");}
  set textContent(t){this.childNodes=[];this.own=String(t);}
  insertBefore(e,at){if(this.own!==null&&this.tag!=="#text"){const own=this.own;this.own=null;this.append(own);}e.remove();const i=at?this.childNodes.indexOf(at):this.childNodes.length;this.childNodes.splice(i,0,e);e.parent=this;}
  append(...all){for(const e of all)this.insertBefore(typeof e==="string"?Object.assign(new FakeElement("#text"),{own:e}):e,null);}
  prepend(e){this.insertBefore(e,this.firstChild);}
  replaceChildren(...all){this.childNodes=[];this.own=null;this.append(...all);}
  remove(){if(this.parent){this.parent.childNodes=this.parent.childNodes.filter(c=>c!==this);this.parent=null;}}
  replaceWith(e){this.parent.insertBefore(e,this);this.remove();}
  get isConnected(){return true;}
  getBoundingClientRect(){return this.rect||{left:0,top:0,right:0,bottom:0,width:0,height:0};}
  closest(){return null;} scrollTo(at){this.scrollTop=at.top;}
  contains(){return false;}
  querySelector(){return null;}
  querySelectorAll(){return [];}
  click(){} setAttribute(k,v){if(k==="class")this.className=v;else this.attrs={...this.attrs,[k]:v};} removeAttribute(k){if(k==="class")this.className="";else delete this.attrs[k];} addEventListener(){} focus(){} blur(){}
  // Every button in it, in the order Tab goes.
  buttons(){return this.childNodes.flatMap(c=>c.tag==="button"?[c]:c.buttons());}
  showModal(){this.open=true;}
  close(v){this.open=false;this.returnValue=v;if(this.onclose)this.onclose();}
  find(text){return this.childNodes.map(c=>c.tag==="button"&&c.textContent===text?c:c.find(text)).find(Boolean)||null;}
}
// What a backend says that has nothing more to say.
const PLAIN={graphs:{index:{graphs:[{id:"g1",name:"그래프"},{id:"g2",name:"또 하나"}]},status:{g1:{},g2:{}},started_ms:5,inbox_rev:1},inbox:{questions:[],replies:[]},map:{rev:"m",groups:[],edges:[],places:[]}};
// A page at `hash` whose backend is `answer(method, path, body)`: {status, body} or a throw.
// `port`: the page of the phones' port; `local`: its `localStorage`, shared by a browser's tabs;
// `more`: what else its world has.
async function openPage({hash,answer,phone=true,session=new Map(),local=new Map(),clock={now:1e12},port=false,more={}}){
  const near=[],ids=new Map(),calls=[],timers=[],went=[],heard={};
  const listen=(what,f)=>{(heard[what]=heard[what]||[]).push(f);};
  const get=id=>{if(!ids.has(id))ids.set(id,new FakeElement("div"));return ids.get(id);};
  const storage=m=>({get length(){return m.size;},key:i=>[...m.keys()][i]??null,getItem:k=>m.has(k)?m.get(k):null,setItem:(k,v)=>m.set(k,v),removeItem:k=>m.delete(k)});
  if(!port)session.set("wovi.token",'"t"');
  class FakeDate extends Date{constructor(...a){a.length?super(...a):super(clock.now);}static now(){return clock.now;}}
  // The browser's own: a stack of addresses, each with its state; a step back comes a moment later.
  const at=h=>h.slice(h.includes("#")?h.indexOf("#"):h.length);
  const past={all:[{state:null,hash:null}],now:0,get state(){return this.all[this.now].state;},
    replaceState(s,_,h){this.all[this.now].state=s;went.push(h);if(h!=null)world.location.hash=at(h);},
    pushState(s,_,h){this.all[this.now].hash=world.location.hash;this.all.splice(++this.now,99,{state:s,hash:null});if(h)world.location.hash=at(h);},
    back(){Promise.resolve().then(()=>{if(!this.now)return;this.all[this.now].hash=world.location.hash;world.location.hash=this.all[--this.now].hash;for(const f of heard.popstate||[])f({});});}};
  const world={
    console,URL,Intl,innerHeight:844,AbortController,Map,Set,JSON,Date:FakeDate,performance:{now:()=>clock.now},TextEncoder,
    crypto:{randomUUID:()=>webcrypto.randomUUID(),getRandomValues:a=>webcrypto.getRandomValues(a),subtle:webcrypto.subtle},
    location:{href:"http://x/"+hash,pathname:"/",search:"",hash:hash.slice(Math.max(hash.indexOf("#"),0))},history:past,
    sessionStorage:storage(session),localStorage:storage(local),navigator:{onLine:true,userAgent:"Mozilla/5.0 (X11; Linux x86_64; rv:152.0) Gecko/20100101 Firefox/152.0",maxTouchPoints:0},innerWidth:390,
    setTimeout:(f,ms)=>{timers.push([f,ms]);return timers.length;},clearTimeout:t=>{if(timers[t-1])timers[t-1][0]=null;},
    matchMedia:q=>({matches:q.includes("max-width")?phone:false,addEventListener(){}}),
    document:{hidden:false,activeElement:null,scrollingElement:new FakeElement("html"),body:get("body"),documentElement:new FakeElement("html"),getElementById:get,createElement:t=>new FakeElement(t),createElementNS:(_,t)=>new FakeElement(t),querySelector:()=>null,querySelectorAll:()=>[],addEventListener:listen},
    addEventListener:listen,
    // What is watched is near as soon as `near()` says so.
    requestAnimationFrame:f=>{near.push(f);},getComputedStyle:()=>({overflowY:"auto",paddingLeft:"16px",paddingRight:"16px"}),
    IntersectionObserver:class{constructor(f){this.f=f;}observe(target){near.push(()=>this.f([{target,isIntersecting:true}],this));}unobserve(){}},
    fetch:async(url,o)=>{const body=typeof o.body==="string"?JSON.parse(o.body):o.body;calls.push({method:o.method,path:url,body,auth:o.headers.Authorization||null});let a;try{a=await answer(o.method,url,body,o.headers.Authorization);}catch(e){if(!/^unexpected/.test(e.message)||!PLAIN[url.replace(/^.*\//,"")])throw e;a={body:PLAIN[url.replace(/^.*\//,"")]};}return {status:a.status||200,ok:(a.status||200)<300,text:async()=>typeof a.body==="string"?a.body:JSON.stringify(a.body)};},
  };
  Object.assign(world,more);world.window=world;
  vm.createContext(world);
  vm.runInContext(FILES.map(n=>read(n,port)).join(""),world);
  // `subtle` answers from another thread.
  const settle=async()=>{for(let k=0;k<(port?12:1);k++){for(let i=0;i<60;i++)await null;await new Promise(r=>port?setTimeout(r,1):setImmediate(r));}};
  await settle();
  return {get,calls,timers,settle,world,async near(){while(near.length)near.shift()();await settle();},session,local,clock,went,
    async hear(what,event={}){for(const f of heard[what]||[])f(event);await settle();},
    async hide(yes){world.document.hidden=yes;await this.hear("visibilitychange");},
    posts:()=>calls.filter(c=>c.method==="POST"),
    async press(id){await get(id).onclick();await settle();},
    async write(t){get("msg").value=t;get("msg").oninput();await settle();},
    // The next look is due.
    async look(){vm.runInContext("kick()",world);await settle();}};
}
const QUESTION={id:31,text:"첫 화면에 무엇을?"};
function backend(state={}){
  const s=Object.assign({questions:[],started:5,status:"waiting",message:()=>({body:{ok:true,request_id:9}})},state);
  return Object.assign(s,{answer(method,path,body){
    if(path.includes("/brief"))return {body:{open:true,tag:"t"+Math.random(),build:s.build||"b1",started_ms:s.started,name:s.called||"그래프",paused:false,total_turns:1,max_total_turns:9,questions:0,inbox_rev:1,nodes:[{id:7,name:"dev",runtime_label:"Claude",status:s.status,archived:false,queued:0,turns:1}],node:{id:7,log_next_seq:2,running_from:null,usage:{},draft:"",waiting:[],questions:s.questions,retry_request:null}}};
    if(path.includes("/log?"))return {body:{entries:[line(1,"UserIn","안녕")],next_seq:2,older:false,reset:false,dropped_entries:0}};
    if(path.endsWith("/message"))return s.message(body);
    if(path==="/api/ping")return {body:{started_ms:s.started}};
    throw new Error("unexpected "+path);
  }});
}

test("the band decides what a text goes as (criterion 10)",async()=>{
  const b=backend({questions:[QUESTION]});
  const p=await openPage({hash:"#/g/g1/a/7",answer:b.answer});
  assert.match(p.get("askBand").textContent,/질문에 답해요: 첫 화면에 무엇을\?/);
  await p.write("장바구니");await p.press("send");
  same(p.posts().map(c=>[c.path,c.body.answer_to,c.body.new_request]),[["/api/g/g1/node/7/message",[31],null]].map(([a,x])=>[a,x,undefined]).map(a=>JSON.parse(JSON.stringify(a))));
  assert.equal(p.get("msg").value,"");
  // `새 요청으로 보내기`, then with no question at all.
  p.get("askBand").find("새 요청으로 보내기").onclick();
  await p.write("다른 일");await p.press("send");
  b.questions=[];await p.look();
  assert.equal(p.get("askBand").textContent,"");
  await p.write("또");await p.press("send");
  same(p.posts().slice(1).map(c=>[c.body.new_request,"answer_to" in c.body]),[[true,false],[true,false]]);
});

test("a question closed meanwhile leaves the text, and asks (criterion 10)",async()=>{
  const b=backend({questions:[QUESTION],message:body=>body.answer_to?{status:409,body:{error:"질문이 이미 닫혔어요 (#31): 이미 답했어요"}}:{body:{ok:true,request_id:9}}});
  const p=await openPage({hash:"#/g/g1/a/7",answer:b.answer});
  await p.write("장바구니");b.questions=[];await p.press("send");
  assert.equal(p.get("msg").value,"장바구니");
  assert.match(p.get("askBand").textContent,/질문이 이미 닫혔어요\. 새 요청으로 보낼까요\?/);
  await p.get("askBand").find("새 요청으로 보내기").onclick();await p.settle();
  const [first,second]=p.posts();
  assert.equal(second.body.new_request,true);
  assert.notEqual(first.body.client_id,second.body.client_id);
  assert.equal(p.get("msg").value,"");
});

test("a lost answer is asked for again with the same id, also by a new page",async()=>{
  const b=backend({message:()=>{throw new TypeError("network");}});
  const p=await openPage({hash:"#/g/g1/a/7",answer:b.answer});
  await p.write("해 주세요");await p.press("send");
  assert.equal(p.get("msg").value,"해 주세요");
  assert.match(p.get("sendFail").textContent,/^보내지 못했어요\. 다시 보내 주세요/);
  await p.press("send");
  // The page is thrown away and opened again: the text and its id are there.
  p.world.document.hidden=true;
  b.message=()=>({body:{ok:true,request_id:9}});
  const again=await openPage({hash:"#/g/g1/a/7",answer:b.answer,session:p.session,clock:p.clock});
  assert.equal(again.get("msg").value,"해 주세요");
  await again.press("send");
  const sent=[...p.posts(),...again.posts()].map(c=>c.body.client_id);
  assert.equal(sent.length,3);
  assert.equal(new Set(sent).size,1);
  assert.equal(again.get("msg").value,"");
});

test("after a restart, or ten minutes, a lost text is not sent without asking",async()=>{
  for(const [later,look] of [[b=>{b.started=6;},true],[b=>{b.started=6;},false],[(b,p)=>{p.clock.now+=10*60*1000;},true]]){
    const b=backend({message:()=>{throw new TypeError("network");}});
    const p=await openPage({hash:"#/g/g1/a/7",answer:b.answer});
    await p.write("해 주세요");await p.press("send");
    b.message=()=>({body:{ok:true,request_id:9}});later(b,p);
    // With or without a look since: the page asks before it sends again.
    if(look)await p.look();
    await p.press("send");
    assert.equal(p.posts().length,1);
    assert.match(p.get("sendFail").textContent,/이미 갔을 수 있어요\. 대화를 확인해 주세요/);
    await p.get("sendFail").find("그래도 보내기").onclick();await p.settle();
    assert.equal(p.posts().length,2);
    assert.notEqual(p.posts()[0].body.client_id,p.posts()[1].body.client_id);
  }
});

test("a refused text is a new one the next time",async()=>{
  const b=backend({message:()=>({status:409,body:{error:"보관된 에이전트예요"}})});
  const p=await openPage({hash:"#/g/g1/a/7",answer:b.answer});
  await p.write("해 주세요");await p.press("send");
  assert.match(p.get("sendFail").textContent,/보관된 에이전트예요/);
  b.started=6;await p.look();await p.press("send");
  assert.equal(p.posts().length,2);
});

test("a graph that isn't open is only shown, on every way in",async()=>{
  const answer=(method,path)=>{
    if(path.includes("/brief"))return {body:{open:false,name:"쉬는 그래프",auto_resume:true}};
    throw new Error("unexpected "+method+" "+path);
  };
  for(const hash of ["#/g/g1","#/g/g1/a/7"]){
    const p=await openPage({hash,answer});await p.look();
    same(p.posts(),[]);
    assert.match(p.get("page").textContent,/아직 열지 않은 그래프예요열면 남은 작업이 이어져요/);
    assert.ok(p.get("page").find("열기"));
    assert.ok(p.calls.every(c=>c.path.includes("/brief")||["/api/graphs","/api/inbox"].includes(c.path)));
  }
});

// Two agents that failed, in two graphs that count their requests alike.
function twoAgents(){
  const s={seen:[],hold:null,waiting:{"g1/7":[{id:12,text:"일곱의 말"}],"g1/8":[],"g2/7":[{id:12,text:"다른 그래프의 말"}]},requests:[],whole:null};
  s.answer=async(method,path)=>{
    if(path==="/api/graphs")return {body:{index:{graphs:[{id:"g1",name:"g1"},{id:"g2",name:"g2"}],active_graph:"g1"},status:{g1:{},g2:{}},started_ms:5,inbox_rev:1}};
    const [,graph]=path.match(/^\/api\/g\/([^/]+)/)||[],id=Number((path.match(/node=(\d+)/)||[])[1]);
    if(path.includes("/brief")){
      if(s.hold===id)await new Promise(()=>{});
      const agent=n=>({id:n,name:"a"+n,runtime_label:"Claude",status:"error",failure_kind:"other"});
      return {body:{open:true,tag:"t"+Math.random(),build:"b1",started_ms:5,name:graph,paused:false,total_turns:1,max_total_turns:9,questions:0,inbox_rev:1,nodes:[agent(7),agent(8)],
        ...(id?{node:{id,log_next_seq:0,running_from:null,usage:{has_usage:true,input_tokens:id,output_tokens:0},draft:null,waiting:s.waiting[`${graph}/${id}`],questions:[],retry_request:id+4}}:{})}};
    }
    if(path.includes("/log?"))return {body:{entries:[],next_seq:0,older:false,reset:false,dropped_entries:0}};
    if(path.includes("/requests?"))return {body:{requests:s.requests,older:false}};
    if(/\/request\/\d+$/.test(path))return {body:s.whole};
    return {body:{ok:true}};
  };
  return s;
}
const goTo=async(p,hash)=>{p.world.location.hash=hash;vm.runInContext("enter(parseRoute(location.hash))",p.world);await p.settle();};

test("nothing of the agent looked at before stays under the next one (review 511)",async()=>{
  for(const phone of [true,false]){
    const b=twoAgents(),p=await openPage({hash:"#/g/g1/a/7",answer:b.answer,phone});
    assert.ok(p.get("chatBand").find("다시 시도"));
    assert.match(p.get("queue").textContent,/내 메시지 1개/);
    // The other agent's answer is slow.
    b.hold=8;await goTo(p,"#/g/g1/a/8");
    assert.equal(p.get("chatBand").find("다시 시도"),null);
    assert.equal(p.get("queue").textContent,"");
    assert.doesNotMatch(p.get("nodeBar").textContent,/토큰/);
  }
});

test("a cancelled message hides none of another graph's (review 511)",async()=>{
  const b=twoAgents(),p=await openPage({hash:"#/g/g1/a/7",answer:b.answer});
  p.get("queue").childNodes[0].onclick();
  await p.get("queue").find("취소").onclick();await p.settle();
  assert.equal(p.posts()[0].path,"/api/g/g1/request/12/cancel");
  assert.equal(p.get("queue").textContent,"");
  await goTo(p,"#/g/g2/a/7");
  assert.match(p.get("queue").textContent,/내 메시지 1개/);
});

test("a card opened in full shows what came to it since (review 511)",async()=>{
  const b=twoAgents();
  const card={id:4,from_name:"user",to:7,to_name:"a7",status:"Open",created_at:"10:00:00",created_ms:1,content:"긴 요청",content_cut:true,added:["첫째"],added_from:[null]};
  b.requests=[card];b.whole={content:"긴 요청 전부",reply:null,added:["첫째"]};
  const p=await openPage({hash:"#/g/g1/requests",answer:b.answer});
  await p.get("timeline").find("전체 보기 ▾").onclick();await p.settle();
  assert.match(p.get("timeline").textContent,/긴 요청 전부/);
  assert.equal(p.get("timeline").find("전체 보기 ▾"),null);
  await p.look();
  assert.match(p.get("timeline").textContent,/긴 요청 전부/,"nothing came: it stays open");
  b.requests=[{...card,status:"Answered",added:["첫째","둘째"],added_from:[null,null],reply:"긴 답",reply_cut:true}];await p.look();
  assert.match(p.get("timeline").textContent,/둘째/);
  b.whole={content:"긴 요청 전부",reply:"긴 답 전부",added:["첫째","둘째"]};
  await p.get("timeline").find("전체 보기 ▾").onclick();await p.settle();
  assert.match(p.get("timeline").textContent,/긴 요청 전부.*둘째.*긴 답 전부/s);
});

test("older cards that are open are read again",()=>{
  const cards=(n,open)=>Array.from({length:n},(_,i)=>({id:n-i,status:open.includes(i)?"Open":"Answered"}));
  same([[],cards(90,[]),cards(90,[3]),cards(90,[3,40]),cards(400,[350])].map(c=>lib.requestsToRead(c)),[30,30,30,46,200]);
});

test("a text sent is gone from the box also when its chat was left meanwhile (review 511)",async()=>{
  let arrive;const b=twoAgents(),slow=new Promise(r=>{arrive=r;});
  const p=await openPage({hash:"#/g/g1/a/7",answer:async(m,path)=>{if(path.endsWith("/message"))await slow;return b.answer(m,path);}});
  await p.write("해 주세요");const sent=p.get("send").onclick();await p.settle();
  await goTo(p,"#/g/g1/a/8");await goTo(p,"#/g/g1/a/7");
  assert.equal(p.get("msg").value,"해 주세요");
  arrive();await sent;await p.settle();
  assert.equal(p.get("msg").value,"");
  assert.equal(p.session.has("wovi.draft.g1/7"),false);
  // Left for good: the next time the box is empty too.
  assert.equal(p.posts().length,1);
});

test("steps unfolded aren't new lines; a line that came is",async()=>{
  const lines=[line(1,"UserIn","안녕"),line(2,"Tool","ls"),line(3,"Tool","cat"),line(4,"Assistant","답")];
  const b=backend({status:"idle"}),answer=b.answer;
  const p=await openPage({hash:"#/g/g1/a/7",phone:false,answer:(m,path,body)=>path.includes("/log?")?{body:{entries:lines,next_seq:lines.length+1,older:false,reset:false,dropped_entries:0}}:path.includes("/brief")?{body:{...answer(m,path,body).body,node:{id:7,log_next_seq:lines.length+1,running_from:null,usage:{},draft:"",waiting:[],questions:[]}}}:answer(m,path,body)});
  const box=p.get("log");
  // Read further up.
  vm.runInContext("log.follow=false",p.world);
  box.scrollHeight=1000;box.childNodes.find(c=>c.className.includes("steps")).childNodes[0].onclick();
  assert.equal(box.childNodes.find(c=>c.className.includes("steps")).childNodes.length,3);
  assert.equal(p.get("newLines").hidden,true);
  lines.push(line(5,"Assistant","또"));await p.look();
  assert.equal(p.get("newLines").hidden,false);
});

test("a line drawn anew leaves the others where they are: a selection in them stays",async()=>{
  const b=talking({7:[line(1,"Tool","ls"),line(2,"Assistant","앞"),line(3,"Tool","cat"),line(4,"Assistant","뒤"),line(5,"UserIn","네")]});
  const p=await openPage({hash:"#/g/g1/a/7",phone:false,answer:b.answer}),box=p.get("log"),was=[...box.childNodes],moved=[];
  const put=box.insertBefore;box.insertBefore=function(e,at){moved.push(e);return put.call(this,e,at);};
  was[2].childNodes[0].onclick();
  same([box.childNodes.length,moved.length,moved[0]===box.childNodes[2],[0,1,3,4].every(i=>box.childNodes[i]===was[i]),box.childNodes.includes(was[2])],[5,1,true,true,false]);
});

// Agents that talk: `logs` are their lines, by number.
function talking(logs,names={7:"lead",8:"qa",9:"둘",10:"둘"}){
  const s={logs,asked:[]};
  s.answer=async(method,path)=>{
    const id=Number((path.match(/node[=/](\d+)/)||[])[1]);s.asked.push(path);
    if(path.includes("/brief"))return {body:{open:true,tag:"t"+Math.random(),build:"b1",started_ms:5,name:"그래프",paused:false,total_turns:1,max_total_turns:9,questions:0,inbox_rev:1,nodes:Object.entries(names).map(([n,name])=>({id:Number(n),name,runtime_label:"Claude",status:"idle"})),
      ...(id?{node:{id,log_next_seq:(logs[id]||[]).length+1,running_from:null,usage:{},draft:"",waiting:[],questions:[]}}:{})}};
    if(path.includes("/log?"))return {body:{entries:logs[id]||[],next_seq:(logs[id]||[]).length+1,older:false,reset:false,dropped_entries:0}};
    throw new Error("unexpected "+path);
  };
  return s;
}
test("an answer has its marks, its text to copy, and how its turn ended (criterion 4)",async()=>{
  const text="# 다 했어요\n**세 곳**을 고쳤어요\n```rust\nfn a(){}\n```";
  const b=talking({7:[line(1,"UserIn","**이대로** [글](https://a.com/x) http://localhost:1",{turn_id:1}),line(2,"Tool","ls",{turn_id:1,note:"파일 보기"}),line(3,"ReplyOut",`→ qa (req 5): ${text}`,{turn_id:1,peer:"qa",req_id:5}),line(4,"System","턴 종료 · Opus 5.6 · 비용 $0.0123",{turn_id:1}),line(5,"System","■ 중지됨",{turn_id:2})]});
  const p=await openPage({hash:"#/g/g1/a/7",phone:false,answer:b.answer}),box=p.get("log"),rows=()=>box.childNodes.map(c=>c.textContent);
  same(rows(),["**이대로** [글](https://a.com/x) http://localhost:1전체 보기 ▾10:00","10:00파일 보기▸","→ qa에게 답장 · 10:00복사다 했어요세 곳을 고쳤어요rust복사fn a(){}","10:00■ 중지됨▸"]);
  same(everyOne(box.childNodes[0]).filter(x=>x.tag==="a").map(a=>[a.textContent,a.href,a.rel]),[["https://a.com/x","https://a.com/x","noopener noreferrer"]]);
  let got=[];p.world.navigator.clipboard={writeText:async t=>{got.push(t);}};
  const answer=()=>box.childNodes[2],copies=answer().buttons().filter(x=>x.textContent==="복사");
  for(const c of copies)await c.onclick();
  same(got,[text,"fn a(){}"]);
  const when=()=>answer().buttons()[0];
  assert.equal(when().attrs["aria-expanded"],"false");when().onclick();
  assert.match(answer().textContent,/^→ qa에게 답장 · 10:00복사(했어요)?Opus 5\.6 · 비용 \$0\.0123다 했어요/);
  assert.equal(when().attrs["aria-expanded"],"true");when().onclick();
  assert.doesNotMatch(answer().textContent,/비용/);
  // A lone step opens to all of it, and new lines leave what is open.
  box.childNodes[1].buttons()[0].onclick();
  assert.match(rows()[1],/^10:00파일 보기▾10:00:00 도구파일 보기\nls/);
  const kept=box.childNodes[2];
  b.logs[7].push(line(6,"Assistant","또",{turn_id:3}));await p.look();
  assert.equal(box.childNodes[2],kept);assert.match(rows()[1],/▾/);assert.equal(rows().length,5);
});

test("another agent's words lead to its chat, and back to the place",async()=>{
  const long="## 봐 주세요\n**꼭** `a.rs`\n- 하나";
  const b=talking({7:[line(1,"SendOut",`→ qa (req 5): ${long}`,{peer:"qa",req_id:5}),line(2,"RequestIn","← 둘 (req 6): 이름이 겹쳐요",{peer:"둘",req_id:6}),line(3,"ReplyIn","← 없음 (req 7): 지운 에이전트",{peer:"없음",req_id:7})],8:[line(1,"Assistant","qa의 말")]});
  const p=await openPage({hash:"#/g/g1",phone:false,answer:b.answer});await goTo(p,"#/g/g1/a/7");
  const box=p.get("log"),at=i=>box.childNodes[i];
  // Folded without marks, opened with them.
  assert.equal(at(0).textContent,"→ qa · 10:00봐 주세요\n꼭 a.rs\n- 하나전체 보기 ▾");
  at(0).find("전체 보기 ▾").onclick();await p.settle();
  same(everyOne(at(0)).filter(x=>["b","code"].includes(x.tag)).map(x=>x.textContent),["꼭","a.rs"]);
  same([0,1,2].map(i=>at(i).childNodes[0].tag),["button","div","div"],"only the one of that name");
  vm.runInContext("log.follow=false;log.reading={key:'e1',below:0,above:.5};",p.world);
  const was=vm.runInContext("log",p.world);
  at(0).childNodes[0].onclick();await p.settle();
  assert.equal(p.world.location.hash,"#/g/g1/a/8");assert.equal(box.textContent,"10:00복사qa의 말");
  // The browser's own way back.
  p.world.location.hash="#/g/g1/a/7";await p.hear("popstate");
  assert.equal(vm.runInContext("log",p.world),was);
  assert.match(at(0).textContent,/접기 ▴/);assert.equal(was.follow,false);
  // Any other way it opens at its end.
  at(0).childNodes[0].onclick();await p.settle();await goTo(p,"#/g/g1/a/7");
  assert.notEqual(vm.runInContext("log",p.world),was);
  assert.equal(vm.runInContext("leftChats.size",p.world),0);
});

// ── the phones' port (mobile spec 4) ──
const DEVICE={id:"0123456789abcdef",token:"ab".repeat(32)};
const connected=(d=DEVICE)=>new Map([["wovi.device",JSON.stringify(d)]]);
// The backend behind the phones' port; `devices` it knows, `codes` that work. `other`: another
// program has the port and answers everything alike.
function phonePort(state={}){
  const s=Object.assign(backend(state),{devices:{[DEVICE.id]:DEVICE.token},codes:{K7QM3XWD:{id:"fedcba9876543210",token:"cd".repeat(32)}},other:null,fail:null,open:{g1:{}},inbox:[],called:"상점"},state),chat=s.answer;
  s.answer=async(method,path,body,auth)=>{
    if(s.other)return s.other(method,path);
    if(s.fail){const f=s.fail(method,path);if(f)return f;}
    if(path==="/api/pair"){const d=s.codes[body.code];if(!d)return {status:403,body:{error:"코드가 맞지 않거나 시간이 지났어요. PC에서 새 코드를 만들어 주세요",code:"code"}};delete s.codes[body.code];s.devices[d.id]=d.token;return {body:{device:d.id,name:body.name,token:d.token}};}
    const gone={status:401,body:{error:"끊겼어요",code:"disconnected"}};
    if(path==="/api/phone/hello")return s.devices[body.device]?{body:{proof:proofOf(s.devices[body.device],body.nonce)}}:gone;
    const id=Object.keys(s.devices).find(id=>"Bearer "+s.devices[id]===auth);
    if(!id)return gone;
    if(path==="/api/phone/me"){delete s.devices[id];return {body:{ok:true}};}
    if(path==="/api/ping")return {body:{ok:true,started_ms:s.started,build_id:s.build||"p1",app_version:"0.9.0",access:"phone"}};
    if(path==="/api/graphs")return {body:{index:{graphs:[{id:"g1",name:"상점"},{id:"g2",name:"쉬는 그래프"}]},status:s.open,started_ms:s.started,inbox_rev:1}};
    if(path==="/api/inbox")return {body:{questions:s.inbox,replies:s.replies||[]}};
    if(path.endsWith("/open")){s.open[path.split("/")[3]]={};return {body:{ok:true}};}
    if(path.endsWith("/answer"))return s.open[path.split("/")[3]]?{body:{ok:true}}:{status:409,body:{error:"아직 열지 않은 그래프예요",code:"graph_closed"}};
    return chat(method,path,body);
  };
  return s;
}
const openPhone=(b,more={})=>openPage({hash:"",port:true,local:connected(),answer:b.answer,...more});
const paths=(p,from=0)=>p.calls.slice(from).map(c=>c.path.replace(/\?.*/,""));
const sentToken=(p,from=0)=>p.calls.slice(from).some(c=>c.auth);
const covered=p=>!p.get("connect").hidden;
const LOST="이 기기의 연결이 끊겼어요. PC의 Wovi에서 새 코드를 만들어 다시 연결해 주세요";
// Everything the page holds of the graphs, in its boxes and in what it keeps.
const holds=(p,text)=>["title","topbar","page","bottom","sheet","agents","log","questions","timeline","nodeBar","chatBand","askBand","queue","msg"].some(id=>(p.get(id).textContent+p.get(id).value).includes(text))||[...p.session.values(),...p.local.values()].some(v=>v.includes(text));

test("a code in the address is gone at once, and nothing goes out before the press (criterion 8)",async()=>{
  const b=phonePort(),p=await openPhone(b,{hash:"#pair=k7qm-3xwd",local:new Map()});
  assert.ok(!p.went[0].includes("pair"),"before anything else");
  assert.equal(p.world.location.hash,"#/");
  assert.equal(covered(p),true);
  assert.equal(p.get("connectText").textContent,"이 휴대폰을 PC의 Wovi에 연결할까요?");
  assert.equal(p.get("pairCodeRow").hidden,true);
  assert.equal(p.get("deviceName").value,"Linux · Firefox");
  await p.look();await p.hide(true);await p.hide(false);await p.hear("online");
  same(p.calls,[]);
  p.get("deviceName").value="  내 폰 ";await p.press("pairGo");
  same([p.calls[0].path,p.calls[0].body,p.calls[0].auth],["/api/pair",{code:"K7QM3XWD",name:"내 폰"},null]);
  assert.equal(covered(p),false);
  assert.match(p.get("topbar").textContent,/^상점/);
  same(JSON.parse(p.local.get("wovi.device")),{id:"fedcba9876543210",token:"cd".repeat(32)});
  // The server showed who it is before it got the new token.
  same(paths(p).slice(0,3),["/api/pair","/api/phone/hello","/api/graphs"]);
  same([p.calls[1].auth,p.calls[2].auth],[null,"Bearer "+"cd".repeat(32)]);
});

test("without a code one is asked for, and a wrong one says so (criterion 8)",async()=>{
  const b=phonePort(),p=await openPhone(b,{local:new Map(),session:new Map([["wovi.draft.g1/7",'{"text":"옛 글"}']])});
  assert.equal(p.session.size,0,"what an earlier connection left");
  assert.equal(p.get("pairCodeRow").hidden,false);
  p.get("pairCode").value="K7QM";await p.press("pairGo");
  same(p.calls,[]);
  assert.match(p.get("pairFail").textContent,/여덟 글자/);
  p.get("pairCode").value="00000000";p.get("deviceName").value="";await p.press("pairGo");
  assert.equal(p.calls[0].body.name,"휴대폰");
  assert.equal(p.get("pairFail").textContent,"코드가 맞지 않거나 시간이 지났어요. PC에서 새 코드를 만들어 주세요");
  assert.equal(p.local.has("wovi.device"),false);
  b.fail=()=>{throw new TypeError("network");};await p.press("pairGo");
  assert.match(p.get("pairFail").textContent,/^PC에 연결할 수 없어요\. PC가 켜져/);
  b.fail=null;p.get("pairCode").value="k7qm 3xwd";await p.press("pairGo");
  assert.equal(covered(p),false);
});

test("a code from the address that fails is written by hand the next time",async()=>{
  const b=phonePort({codes:{}}),p=await openPhone(b,{hash:"#pair=K7QM3XWD",local:new Map()});
  await p.press("pairGo");
  assert.equal(p.get("pairCodeRow").hidden,false);
  assert.match(p.get("pairFail").textContent,/^코드가 맞지 않거나/);
});

test("another code, in a tab that is connected: asks first, and a new connection keeps the text",async()=>{
  const b=phonePort(),p=await openPhone(b,{hash:"#/g/g1/a/7"});
  await p.write("쓰던 글");
  const before=p.calls.length;
  // Only what is behind `#` changes: the page isn't loaded again.
  p.world.location.hash="#pair=K7QM3XWD";await p.hear("popstate");
  assert.equal(p.world.location.hash,"#/g/g1/a/7");
  assert.equal(covered(p),true);
  await p.look();await p.hide(true);await p.hide(false);
  assert.equal(p.calls.length,before,"nothing before the press");
  // Kept as it is.
  await p.press("pairKeep");
  assert.equal(covered(p),false);
  assert.ok(p.calls.length>before);
  p.world.location.hash="#pair=K7QM3XWD";await p.hear("popstate");
  const from=p.calls.length;await p.press("pairGo");
  assert.equal(JSON.parse(p.local.get("wovi.device")).token,"cd".repeat(32));
  assert.equal(p.get("msg").value,"쓰던 글");
  assert.ok(p.calls.slice(from).every(c=>c.auth!=="Bearer "+DEVICE.token),"the old token isn't used any more");
  // Opened anew with a code while connected: the same.
  const q=await openPhone(phonePort(),{hash:"#pair=K7QM3XWD"});
  same(q.calls,[]);assert.equal(q.get("pairKeep").hidden,false);
  assert.ok(!q.world.location.hash.includes("K7QM3XWD"));
  // While the page was in the middle of a look: what comes after it isn't asked for.
  let go;const slow=new Promise(r=>{go=r;}),c=phonePort({fail:(m,path)=>path==="/api/graphs"?slow:null}),t=await openPhone(c);
  t.world.location.hash="#pair=K7QM3XWD";await t.hear("popstate");
  const asked=t.calls.length;assert.equal(t.calls.at(-1).path,"/api/graphs");
  c.fail=null;go(await c.answer("GET","/api/graphs",undefined,"Bearer "+DEVICE.token));await t.settle();
  assert.equal(t.calls.length,asked);
});

test("the server shows who it is before it gets the token (criterion 13)",async()=>{
  const b=phonePort(),p=await openPhone(b,{hash:"#/g/g1/a/7"});
  same([paths(p)[0],p.calls[0].auth,p.calls[0].body.device],["/api/phone/hello",null,DEVICE.id]);
  assert.match(p.calls[0].body.nonce,/^[0-9a-f]{64}$/);
  const hellos=()=>paths(p).filter(x=>x==="/api/phone/hello").length;
  // Not again within fifteen seconds of an answer, and then once, for all that ask at a time.
  p.clock.now+=14000;await p.look();assert.equal(hellos(),1);
  p.clock.now+=15000;const from=p.calls.length;
  vm.runInContext('Promise.all(["/api/ping","/api/graphs","/api/inbox"].map(x=>api("GET",x)))',p.world);await p.settle();
  assert.equal(hellos(),2);same(paths(p,from)[0],"/api/phone/hello");
  const nonces=p.calls.filter(c=>c.path==="/api/phone/hello").map(c=>c.body.nonce);
  assert.notEqual(nonces[0],nonces[1]);
});

const FAKES={
  "a page for everything":()=>({body:"<h1>it works</h1>"}),
  "json for everything":()=>({body:{ok:true}}),
  "a wrong proof":()=>({body:{proof:"0".repeat(64),ok:true}}),
  "not found":()=>({status:404,body:{error:"not found"}}),
  "no login":()=>({status:401,body:"login"}),
  "a login of json":()=>({status:401,body:{error:"login"}}),
};
test("another program on the port never gets the token (criterion 13)",async()=>{
  for(const [name,other] of Object.entries(FAKES)){
    const cases={
      "after a request that failed":async(p,b)=>{b.fail=()=>{throw new TypeError("network");};await p.look();b.fail=null;b.other=other;const from=p.calls.length;await p.look();return from;},
      "shown again":async(p,b)=>{await p.hide(true);b.other=other;const from=p.calls.length;await p.hide(false);return from;},
      "a text sent 15 s after the last answer":async(p,b)=>{await p.write("비밀 이야기");b.other=other;p.clock.now+=15000;const from=p.calls.length;await p.press("send");return from;},
      "disconnecting":async(p,b)=>{b.other=other;p.clock.now+=15000;const from=p.calls.length;const over=vm.runInContext("disconnect()",p.world);p.get("sheet").find("연결 끊기").onclick();await over;await p.settle();return from;},
    };
    for(const [when,run] of Object.entries(cases)){
      const b=phonePort(),p=await openPhone(b,{hash:"#/g/g1/a/7"});
      const from=await run(p,b),why=`${name}, ${when}`;
      assert.ok(p.calls.length>from,why);
      assert.equal(sentToken(p,from),false,why);
      assert.ok(p.calls.slice(from).every(c=>c.path==="/api/phone/hello"),why);
      assert.ok(!JSON.stringify(p.calls.slice(from)).includes(DEVICE.token),why);
      if(when==="disconnecting"){assert.equal(p.local.has("wovi.device"),false,why);continue;}
      assert.ok(p.local.has("wovi.device"),why);
      if(when.startsWith("a text"))assert.equal(p.get("msg").value,"비밀 이야기",why);
      // Said once it has lasted; and once the backend is back, `다시 시도` goes on.
      if(name.includes("login")&&other().body.error){assert.equal(covered(p),true,why);assert.equal(p.get("helloAgain").hidden,false);}
      else{
        p.clock.now+=16000;await p.look();
        assert.match(p.get("connBand").textContent,/^이 주소에서 다른 프로그램이 답하고 있어요/,why);
        b.other=null;p.get("connBand").find("다시 시도").onclick();await p.settle();
        assert.equal(p.get("connBand").textContent,"",why);
      }
    }
  }
});

test("a check begun before the page was hidden isn't used (criterion 13)",async()=>{
  const b=phonePort(),p=await openPhone(b);
  await p.hide(true);
  let answer;const first=new Promise(r=>{answer=r;});
  let held=0;const real=b.answer;
  b.fail=(m,path)=>path==="/api/phone/hello"&&!held++?first:null;
  await p.hide(false);
  const asked=p.calls.at(-1);assert.equal(asked.path,"/api/phone/hello");
  // Hidden and shown, the server another one by now; then the old answer, a good one, comes.
  await p.hide(true);await p.hide(false);
  b.other=FAKES["json for everything"];const from=p.calls.length;
  answer({body:{proof:proofOf(DEVICE.token,asked.body.nonce)}});await p.settle();
  assert.ok(p.calls.length>from);assert.equal(sentToken(p,from),false);
});

test("a 401 erases the token, the texts and what was shown (criterion 8)",async()=>{
  const b=phonePort({questions:[QUESTION]}),p=await openPhone(b,{hash:"#/g/g1/a/7"});
  await p.write("쓰던 글");assert.ok(holds(p,"쓰던 글")&&holds(p,"안녕"));
  // Disconnected on the PC between a check and the next request.
  delete b.devices[DEVICE.id];await p.look();
  assert.equal(covered(p),true);
  assert.equal(p.get("connectText").textContent,LOST);
  for(const text of ["쓰던 글","안녕","첫 화면","dev","g1",DEVICE.token])assert.equal(holds(p,text),false,text);
  same([p.local.size,p.session.size,p.world.location.hash,p.get("helloAgain").hidden],[0,0,"#/",true]);
  const from=p.calls.length;await p.look();await p.hide(true);await p.hide(false);
  assert.equal(p.calls.length,from);
});

test("a 401 of a server not yet known only covers what is there (criterion 13)",async()=>{
  const b=phonePort(),p=await openPhone(b,{hash:"#/g/g1/a/7"});
  await p.write("쓰던 글");
  delete b.devices[DEVICE.id];p.clock.now+=15000;await p.press("send");
  assert.equal(covered(p),true);
  assert.equal(p.get("connectText").textContent,LOST);
  same([p.get("helloAgain").hidden,p.get("msg").value,p.local.has("wovi.device")],[false,"쓰던 글",true]);
  assert.ok(p.world.document.body.className.includes("connecting"));
  assert.equal(p.get("conn").className,"dot off");
  // What is written there stays when the page comes back from the PC's code.
  p.get("pairCode").value="K7";await p.hide(true);await p.hide(false);
  assert.equal(p.get("pairCode").value,"K7");
  b.devices[DEVICE.id]=DEVICE.token;await p.press("helloAgain");await p.settle();
  assert.equal(covered(p),false);assert.equal(p.get("msg").value,"쓰던 글");
  // Or connected anew: the text stays too.
  delete b.devices[DEVICE.id];p.clock.now+=15000;await p.look();
  p.get("pairCode").value="K7QM3XWD";await p.press("pairGo");
  assert.equal(covered(p),false);assert.equal(p.get("msg").value,"쓰던 글");
  assert.equal(JSON.parse(p.local.get("wovi.device")).id,"fedcba9876543210");
});

test("a late 401 of the token before erases nothing of the new one",async()=>{
  const b=phonePort(),p=await openPhone(b,{hash:"#/g/g1/a/7"});
  await p.write("쓰던 글");
  for(const how of ["this tab","another tab"]){
    let late;const slow=new Promise(r=>{late=r;});let one=true;
    b.fail=(m,path)=>path.includes("/brief")&&one?(one=false,slow):null;
    p.look();await p.settle();
    const next={id:how,token:how==="this tab"?"ef".repeat(32):"12".repeat(32)};b.devices[next.id]=next.token;
    if(how==="this tab"){b.codes={K7QM3XWD:next};p.world.location.hash="#pair=K7QM3XWD";await p.hear("popstate");await p.press("pairGo");}
    else p.local.set("wovi.device",JSON.stringify(next));
    late({status:401,body:{error:"끊겼어요",code:"disconnected"}});await p.settle();
    assert.equal(JSON.parse(p.local.get("wovi.device")).token,next.token,how);
    assert.equal(covered(p),false,how);assert.equal(p.get("msg").value,"쓰던 글",how);
    const from=p.calls.length;await p.look();
    assert.ok(p.calls.slice(from).some(c=>c.auth==="Bearer "+next.token),how);
  }
});

test("the home screen is offered in `⋯` only, where the browser can (mobile spec 11.6)",async()=>{
  const line=p=>{vm.runInContext("openMore()",p.world);return p.get("sheet").find("홈 화면에 추가");};
  const b=phonePort(),p=await openPhone(b);
  assert.equal(line(p),null);
  let asked=0,kept=0;const offer={preventDefault(){kept++;},prompt(){asked++;}};
  await p.hear("beforeinstallprompt",offer);
  same([kept,asked,p.get("toast").textContent],[1,0,""],"nothing by itself");
  line(p).onclick();await p.settle();
  same([asked,p.get("sheet").open,line(p)],[1,false,null],"once, as the browser has it");
  await p.hear("beforeinstallprompt",offer);await p.hear("appinstalled");
  assert.equal(line(p),null);
  // The wide console isn't at an address of its own.
  const w=await openPage({hash:"#/g/g1",answer:backend().answer});await w.hear("beforeinstallprompt",offer);
  assert.equal(line(w),null);
});

test("a question and what it is about have their marks",async()=>{
  const b=phonePort({inbox:[{graph:"g1",graph_name:"상점",node:7,id:3,name:"dev",created_ms:1,blocking:true,path:{},ask:{question:"**어느** 쪽?\n- 하나",context:"`a.rs` [글](https://a.com)",options:[]}}]});
  const p=await openPhone(b,{hash:"#/g/g1/q/3"}),all=everyOne(p.get("page"));
  same(["b","code","a"].map(tag=>all.filter(x=>x.tag===tag).map(x=>x.textContent)),[["어느"],["a.rs"],["글"]]);
  assert.match(p.get("page").textContent,/^어느 쪽\?•하나a\.rs 글/);
  assert.match((await openPhone(b)).get("page").textContent,/어느 쪽\?/);
  const w=await openPhone(b,{phone:false});vm.runInContext('S.tab="ask"',w.world);await w.look();
  assert.match(w.get("questions").textContent,/에이전트의 질문어느 쪽\?•하나a\.rs 글/);
});

test("another tab disconnects, or connects",async()=>{
  const b=phonePort(),p=await openPhone(b,{hash:"#/g/g1/a/7"});
  await p.write("쓰던 글");
  p.local.delete("wovi.device");await p.hear("storage",{key:"wovi.device"});
  assert.equal(p.get("connectText").textContent,LOST);
  assert.equal(holds(p,"쓰던 글"),false);
  p.local.set("wovi.device",JSON.stringify(DEVICE));await p.hear("storage",{key:"wovi.device"});
  assert.equal(covered(p),false);assert.match(p.get("topbar").textContent,/^상점/);
  // Asleep, it heard nothing: it looks for itself.
  p.local.clear();const from=p.calls.length;await p.look();
  assert.equal(covered(p),true);assert.equal(p.calls.length,from);
});

test("an answer that comes after everything was erased brings nothing back",async()=>{
  let late;const slow=new Promise(r=>{late=r;});
  const b=phonePort({message:()=>slow}),p=await openPhone(b,{hash:"#/g/g1/a/7"});
  await p.write("쓰던 글");const sent=p.get("send").onclick();await p.settle();
  p.local.clear();await p.hear("storage",{key:null});
  late({body:{ok:true,request_id:9}});await sent;await p.settle();
  assert.equal(holds(p,"쓰던 글"),false);same([p.local.size,p.session.size],[0,0]);
});

test("disconnecting from the phone",async()=>{
  const leave=async(p,yes=true)=>{
    vm.runInContext("openMore()",p.world);await p.settle();p.get("sheet").find("이 기기 연결 끊기").onclick();
    assert.match(p.get("sheet").textContent,/^이 기기의 연결을 끊을까요\?다시 쓰려면/);
    p.get("sheet").find(yes?"연결 끊기":"취소").onclick();await p.settle();};
  const b=phonePort(),p=await openPhone(b);
  await leave(p,false);assert.ok(b.devices[DEVICE.id]&&p.local.has("wovi.device"));
  await leave(p);
  same([b.devices,p.local.size,covered(p)],[{},0,true]);
  assert.equal(p.get("connectText").textContent,"이 기기의 연결을 끊었어요");
  for(const fail of [()=>{throw new TypeError("network");},()=>({status:502,body:"bad gateway"}),()=>({status:403,body:{error:"멈췄어요",code:"stopped"}}),(m,path)=>path==="/api/phone/me"?{status:500,body:{error:"저장하지 못했어요"}}:null]){
    const b=phonePort(),p=await openPhone(b);b.fail=fail;await leave(p);
    same([p.local.size,p.get("connectText").textContent],[0,"PC의 기기 목록에는 남아 있어요. PC에서도 끊어 주세요"]);
  }
  // Only `hello` says it is disconnected, and that may be another program.
  {
    const b=phonePort(),p=await openPhone(b);
    vm.runInContext("openMore()",p.world);await p.settle();p.get("sheet").find("이 기기 연결 끊기").onclick();
    b.fail=(m,path)=>path==="/api/phone/hello"?{status:401,body:{error:"몰라요",code:"disconnected"}}:null;p.clock.now+=15000;
    p.get("sheet").find("연결 끊기").onclick();await p.settle();
    same([p.local.size,p.get("connectText").textContent],[0,"PC의 기기 목록에는 남아 있어요. PC에서도 끊어 주세요"]);
  }
  // The wide console's page has no such thing.
  const w=await openPage({hash:"#/g/g1",answer:backend().answer});vm.runInContext("openMore()",w.world);
  assert.equal(w.get("sheet").find("이 기기 연결 끊기"),null);
});

test("stopped, or getting ready: said as it is, and the token stays",async()=>{
  for(const [status,code,error] of [[403,"stopped","PC에서 휴대폰 연결을 멈췄어요. PC의 Wovi를 확인해 주세요"],[503,"preparing","PC의 Wovi가 준비하는 중이에요"]]){
    const b=phonePort(),p=await openPhone(b,{hash:"#/g/g1/a/7"});
    // Turned away at the request itself: it wasn't done, so the text is a new one.
    await p.write("해 주세요");b.fail=(m,path)=>path.endsWith("/message")?{status,body:{error,code}}:null;await p.press("send");
    assert.equal(JSON.parse(p.local.get("wovi.draft.g1/7")).tried,undefined);
    b.fail=()=>({status,body:{error,code}});await p.look();p.clock.now+=15000;await p.look();
    assert.ok(p.get("connBand").textContent.startsWith(error));
    same([covered(p),p.local.has("wovi.device"),p.get("msg").value,p.get("send").disabled],[false,true,"해 주세요",true]);
  }
});

test("a text that may have gone keeps its id through a check that fails",async()=>{
  const b=phonePort(),p=await openPhone(b,{hash:"#/g/g1/a/7"});
  await p.write("해 주세요");b.fail=(m,path)=>{if(path.endsWith("/message"))throw new TypeError("network");return null;};await p.press("send");
  const id=p.posts().find(c=>c.path.endsWith("/message")).body.client_id;
  assert.equal(JSON.parse(p.local.get("wovi.draft.g1/7")).tried.client_id,id);
  b.fail=(m,path)=>({status:503,body:{error:"준비",code:"preparing"}});vm.runInContext("answered()",p.world);await p.press("send");
  assert.equal(JSON.parse(p.local.get("wovi.draft.g1/7")).tried.client_id,id);
  b.fail=null;await p.look();await p.press("send");
  same(p.posts().filter(c=>c.path.endsWith("/message")).map(c=>c.body.client_id),[id,id]);
});

const ask=(graph,id)=>({graph,graph_name:"그래프 "+graph,id,node:7,name:"qa",created_ms:1e12,blocking:true,path:{},ask:{question:"무엇을?",options:[]}});
test("a question of a graph that isn't open is opened first, and what was written stays (criterion 8)",async()=>{
  const b=phonePort({inbox:[ask("g1",1),ask("g2",2)]}),p=await openPhone(b);
  assert.match(p.get("page").textContent,/^정해 주실 것이 2개 있어요/);
  const there=text=>[!!p.get("page").find(text),!!p.get("bottom").find(text)];
  same([there("답하기"),there("열기")],[[true,false],[false,false]]);
  await goTo(p,"#/g/g2/q/2");
  same([there("열기"),there("보내기")],[[false,true],[false,false]]);
  const box=()=>everyOne(p.get("page")).find(c=>c.tag==="textarea"),shown=box();shown.value="장바구니";shown.oninput();
  const open=async()=>{await p.get("bottom").find("열기").onclick();await p.settle();};
  await open();same(there("보내기"),[false,true]);assert.equal(box(),shown);
  // Closed again on the PC before the answer: the same look comes back.
  b.open={g1:{}};await p.get("bottom").find("보내기").onclick();await p.settle();
  same(there("열기"),[false,true]);assert.equal(shown.value,"장바구니");
  await open();await p.get("bottom").find("보내기").onclick();await p.settle();
  same(p.posts().filter(c=>c.path.endsWith("/answer")).map(c=>[c.path,c.body.text]),Array(2).fill(["/api/g/g2/question/2/answer","장바구니"]));
  assert.match(p.get("toast").textContent,/답을 보냈어요장바구니/);
  // On to the next that somebody waits for.
  assert.equal(p.world.location.hash,"#/g/g1/q/1");
});

test("the wide page of the phones' port has nothing of what a phone may not do (2.8)",async()=>{
  const p=await openPhone(phonePort(),{phone:false});
  assert.ok(p.world.document.body.className.includes("limited"));
  // The first graph that is open: the phone isn't told which one the PC looks at.
  assert.equal(p.world.location.hash,"#/g/g1");
  vm.runInContext("openAgent('g1',7)",p.world);await p.settle();
  for(const [text,there] of [["■ 중지",true],["세션 초기화",false],["보관",false]])assert.equal(!!p.get("nodeBar").find(text),there,text);
  assert.equal(p.get("more").hidden,false);
  const b=phonePort(),none=b.answer;b.answer=async(...a)=>a[1]==="/api/graphs"?{body:{index:{graphs:[]},status:{},started_ms:5,inbox_rev:1}}:none(...a);
  const q=await openPhone(b,{phone:false});
  assert.equal(q.get("setupModal").classList.contains("on"),false);
  assert.match(q.get("agents").textContent,/PC의 Wovi에서 만들어 주세요/);
});

test("the phones' page knows a newer version by the first build it was told",async()=>{
  const b=phonePort({build:"p1"}),p=await openPhone(b);
  assert.equal(p.get("newBand").textContent,"");
  b.started=6;await p.look();assert.equal(p.get("newBand").textContent,"");
  b.started=7;b.build="p2";await p.look();
  assert.match(p.get("newBand").textContent,/새 버전이 있어요새로고침/);
});

// ── attachments and `지금 전하기` (mobile spec 11.3, 11.4) ──
const MB=1024*1024;
test("attachments show by their names, wherever the text was cut",()=>{
  const at=".ai-graph-attachments/2026-12/1700000000000-0-",link=(n,name,mark="")=>`${mark}[1700000000000-${n}-${name}](<file:///home/me/.ai-graph-attachments/2026-12/1700000000000-${n}-${encodeURIComponent(name)}>)`;
  const all=`이거 봐 줘\n\n${link(0,"사진.jpg","!")}\n${link(12,"보고서 (최종).pdf")}`;
  same(lib.attachmentParts(all),["이거 봐 줘\n\n",{file:"사진.jpg",image:true},"\n",{file:"보고서 (최종).pdf",image:false}]);
  same(lib.attachmentParts("[1700000000000-0-a\\[1\\]\\\\.txt](<file:///C:/Users/u/ai-graph-attachments/2026-12/x>)"),[{file:"a[1]\\.txt",image:false}]);
  // The user's own words: a link elsewhere, one that isn't a file, a name of digits.
  for(const text of ["[a](<file:///etc/passwd>)","[a](<https://x.y/a>)","![a](<https://x.y/a.png>)","[a](file:///x)","a [b] c","[a](<file:///x-attachments/2026-13/a>)","[a](<file:///x-attachments/2026-12/../../a>)"])same(lib.attachmentParts(text,true),[text],text);
  same(lib.attachmentParts("![내 그림](<file:///home/me/a.png>)"),[{file:"내 그림",image:true}]);
  // Cut anywhere in the last one.
  const from=all.lastIndexOf("\n")+1;
  for(let n=from+1;n<all.length;n++){
    const parts=JSON.parse(JSON.stringify(lib.attachmentParts(all.slice(0,n),true)));
    same(parts.slice(-1),[{file:"첨부",image:false}],all.slice(from,n));
    assert.equal(parts.length,4);
  }
  same(lib.attachmentParts(all.slice(0,from+20)+"…",true).slice(-1),[{file:"첨부",image:false}]);
  same(lib.attachmentParts("목록\n[ ] 할 일",true),["목록\n[ ] 할 일"]);
  // Without the empty line before them, as they are shown.
  same(["글\n\n","글\n\n\n","\n\n","글\n","글",""].map(lib.oneBreak),["글\n","글\n","\n","글\n","글",""]);
  // Nothing in it takes long.
  const began=Date.now();
  for(const text of ["[".repeat(1e5),"\\".repeat(1e5),"[a](<".repeat(2e4),"![".repeat(5e4),"\\[".repeat(5e4)])lib.attachmentParts(text,true);
  assert.ok(Date.now()-began<1000);
});

test("what may be attached, and how a photo gets smaller",()=>{
  const have=n=>Array.from({length:n},()=>({size:MB}));
  assert.equal(lib.fileRefusal(have(9),{name:"a"},true),null);
  assert.equal(lib.fileRefusal(have(10),{name:"a"},true),"한 번에 10개까지 첨부할 수 있어요");
  assert.equal(lib.fileRefusal([],{name:"a.mp4",size:20*MB}),null);
  assert.equal(lib.fileRefusal([],{name:"a.mp4",size:20*MB+1}),"a.mp4은(는) 20MB보다 커서 첨부할 수 없어요");
  assert.equal(lib.fileRefusal([{size:20*MB},{size:20*MB}],{name:"a",size:10*MB+1}),"첨부한 파일이 모두 50MB를 넘어요");
  same([[4000,3000,MB],[2560,100,3*MB],[1000,5000,MB],[2000,1000,3*MB+1]].map(a=>lib.smallerSize(...a)),[{width:2560,height:1920},null,{width:512,height:2560},{width:2000,height:1000}]);
  same([0,1023,1024,640*1024,MB-1,MB,1.25*MB].map(lib.fileSize),["0 B","1023 B","1 KB","640 KB","1023 KB","1.0 MB","1.3 MB"]);
  const f=(state,offset,more)=>({state,offset,size:100,...more});
  same([f("wait",0),f("up",42),f("done",100),f("failed",5,{file:{}}),f("failed",100,{file:{},gone:true}),f("failed",0,{gone:true})].map(x=>lib.fileState(x,true)),["기다리는 중","올리는 중 42%","100 B","올리지 못했어요","PC에 없어요","다시 붙여 주세요"]);
  same(["보고서.pdf","a.tar.gz","표.xlsx","그림.jpeg","a.한글확장자","README",".env","a."].map(lib.fileKind),["PDF","GZ","XLSX","JPEG","한글확장","FILE","FILE","FILE"]);
  same([f("wait",0),f("up",42),f("done",100)].map(x=>lib.fileState(x,false)),["연결되면 이어서 올려요","연결되면 이어서 올려요","100 B"]);
  assert.equal(lib.uploadPercent([f("done",100),f("up",40)]),70);
  assert.equal(lib.uploadPercent([f("done",100),{state:"wait",offset:0,size:0}]),99);
  same([{status:404},{kind:"none"},{kind:"stopping",status:503},{status:408,kind:"refused"},{status:500,kind:"refused"},{status:409,kind:"refused"},{status:413,kind:"refused"}].map(lib.uploadFailure),["again","later","later","later","later","no","no"]);
});

test("the band of `지금 전하기` says when the words are read",()=>{
  const node={steer:"ready",working_on:3};
  same(lib.steerBand(node,true,false),{text:"일하는 중이라 끝난 뒤에 읽어요",button:"지금 전하기"});
  assert.equal(lib.steerBand({...node,working_for:"head"},true,false).text,"head의 일을 하는 중이라 끝난 뒤에 읽어요");
  same(lib.steerBand({steer:"standin"},true,false),{text:"대신 실행 중이라 끝난 뒤에 읽어요"});
  for(const [n,any,asking] of [[node,false,false],[node,true,true],[{working_on:3},true,false],[null,true,false]])assert.equal(lib.steerBand(n,any,asking),null);
  // While something goes, or waits for its files, there is no button.
  same([{how:"steer",waits:true},{how:"steer",waits:false},{how:"message",waits:true}].map(g=>lib.steerBand(node,true,false,g)),[{text:"첨부가 다 올라가면 바로 전해요"},{text:"전하는 중이에요"},{text:"일하는 중이라 끝난 뒤에 읽어요"}]);
  let n=0;const id=()=>"id"+(++n),first=lib.sendPlan(null,{text:"a"},1000,7,id,"steer").tried;
  assert.equal(lib.sendPlan(first,{},2000,7,id,"steer").tried,first);
  same(lib.sendPlan(first,{},2000,7,id),{unsure:true});
  const {how,...old}=lib.sendPlan(null,{},1000,7,id).tried;
  same([how,lib.sendPlan(old,{},2000,7,id).tried],["message",old]);
});

// A backend that takes uploads: `s.up` by number, `s.piece` may answer in its place.
function uploading(state={}){
  const s=phonePort({up:new Map(),sent:[],...state}),chat=s.answer;let n=0;
  s.answer=async(method,path,body,auth)=>{
    const [,id]=/^\/api\/uploads\/(\w+)/.exec(path)||[];
    if(path.startsWith("/api/uploads")||/\/(message|steer)$/.test(path)){
      if(s.other||s.fail&&s.fail(method,path))return chat(method,path,body,auth);
      const no=s.piece&&await s.piece(method,path,body);if(no)return no;
    }
    if(path==="/api/uploads"){for(const [id,u] of s.up)if(u.client===body.client_id)return {body:{upload:id,offset:u.bytes.length,size:u.size}};const id="u"+(++n);s.up.set(id,{client:body.client_id,name:body.name,size:body.size,bytes:[]});return {body:{upload:id,offset:0,size:body.size}};}
    if(id){
      const u=s.up.get(id);if(!u)return {status:404,body:{error:"찾을 수 없어요",code:"missing"}};
      if(method==="DELETE"){s.up.delete(id);return {body:{ok:true}};}
      if(Number(/at=(\d+)/.exec(path)[1])===u.bytes.length)for(const x of body)u.bytes.push(x);
      return {body:{offset:u.bytes.length}};
    }
    if(/\/(message|steer)$/.test(path)){
      const gone=(body.attachments||[]).filter(id=>!s.up.has(id));
      if(gone.length)return {status:409,body:{error:"첨부한 파일이 PC에 없어요. 다시 붙여 주세요",code:"upload_gone",uploads:gone}};
      for(const id of body.attachments||[])s.up.delete(id);
      s.sent.push({path,...body});if(s.after)return s.after(body);
      return path.endsWith("/steer")?{body:s.steered||{joined:3}}:{body:{ok:true,request_id:9}};
    }
    return chat(method,path,body,auth);
  };
  return s;
}
const file=(name,size=3,type="")=>({name,size,type,slice:(a,b)=>({arrayBuffer:async()=>new Uint8Array(Math.min(b,size)-Math.min(a,size)).fill(7).buffer})});
const attach=async(p,...files)=>{p.world.picked=files;vm.runInContext("addFiles(draftKey(),draft,picked,false)",p.world);await still(p);};
// Until nothing more is asked: a file in many pieces takes many turns.
const still=async p=>{for(let n=-1;n!==p.calls.length;){n=p.calls.length;await p.settle();await p.settle();}};
const chipsOf=p=>p.get("chips").childNodes.map(c=>c.childNodes.filter(x=>!x.hidden).map(x=>x.textContent).join("|"));
const inChat={hash:"#/g/g1/a/7"};
const wait=async(p,ms=1)=>{for(const t of p.timers.splice(0))if(t[0]&&t[1]>=ms)t[0]();await still(p);};

test("a file goes up in pieces as soon as it is chosen, and its message by its number (나.5)",async()=>{
  const b=uploading(),p=await openPhone(b,inChat);
  assert.equal(p.get("attach").hidden,false);
  await attach(p,file("보고서.pdf",600*1024),file("a.txt"));
  same(chipsOf(p),["PDF|보고서.pdf|×|600 KB","TXT|a.txt|×|3 B"]);
  same(p.calls.filter(c=>c.method==="PUT").map(c=>[c.path,c.body.length]),[["/api/uploads/u1?at=0",262144],["/api/uploads/u1?at=262144",262144],["/api/uploads/u1?at=524288",90112],["/api/uploads/u2?at=0",3]]);
  // Without a word.
  assert.equal(p.get("send").disabled,false);
  await p.press("send");
  same(b.sent.map(m=>[m.content,m.attachments,m.new_request]),[["",["u1","u2"],true]]);
  same([chipsOf(p),p.local.has("wovi.draft.g1/7"),p.get("send").disabled,p.get("chips").hidden],[[],false,true,true]);
});

test("a file taken out goes from the PC, too, and makes another message",async()=>{
  const b=uploading({after:()=>{throw new Error("lost");}}),p=await openPhone(b,inChat);
  await attach(p,file("a.txt"),file("b.txt"));
  await p.write("글");await p.press("send");
  const first=b.sent[0];b.up.set("u2",{bytes:[1,2,3],size:3});b.after=null;
  await p.get("chips").childNodes[0].find("×").onclick();await p.settle();
  same([chipsOf(p),p.calls.at(-1).method],[["TXT|b.txt|×|3 B"],"DELETE"]);
  await p.press("send");
  assert.notEqual(b.sent[1].client_id,first.client_id);
  same(b.sent[1].attachments,["u2"]);
});

test("what is too large or too many is left out, and said",async()=>{
  const b=uploading(),p=await openPhone(b,inChat);
  await attach(p,file("큰.mp4",20*MB+1),...Array.from({length:10},(_,i)=>file(`${i}`,0)));
  assert.equal(chipsOf(p).length,9);
  assert.equal(p.get("sendFail").textContent,"한 번에 10개까지 첨부할 수 있어요. 큰.mp4은(는) 20MB보다 커서 첨부할 수 없어요");
});

test("pressed too early, it goes by itself when all is there, unless one looks away (나.9)",async()=>{
  for(const away of ["stays","another screen","dark","pressed again"]){
    let go=null;const b=uploading({piece:async(m)=>{if(m==="PUT")await new Promise(r=>go=r);return null;}}),p=await openPhone(b,inChat);
    await p.write("봐 줘");await attach(p,file("a.txt",100));
    same(chipsOf(p),["TXT|a.txt|×|올리는 중 0%"]);
    await p.press("send");
    same([p.get("send").attrs["aria-label"],p.get("send").disabled,p.get("msg").readOnly,p.get("attach").disabled],["올리는 중 0%",false,true,true]);
    if(away==="another screen"){await goTo(p,"#/g/g1");await goTo(p,"#/g/g1/a/7");}
    if(away==="dark"){await p.hide(true);await p.hide(false);}
    if(away==="pressed again")await p.press("send");
    if(away!=="stays")same([p.get("send").attrs["aria-label"],p.get("msg").readOnly,p.get("msg").value],["보내기",false,"봐 줘"],away);
    go();await p.settle();
    assert.equal(b.sent.length,away==="stays"?1:0,away);
    if(away!=="stays"){same(chipsOf(p),["TXT|a.txt|×|100 B"],away);await p.press("send");same(b.sent.map(m=>[m.content,m.attachments]),[["봐 줘",["u1"]]],away);}
  }
});

test("a piece that fails is tried again from where it was, in smaller ones (11.3)",async()=>{
  let fails=3;const b=uploading({piece:m=>{if(m==="PUT"&&fails-->0)throw new Error("lost");return null;}}),p=await openPhone(b,inChat);
  await attach(p,file("a.bin",300*1024));
  for(let i=0;i<3;i++)await wait(p,1000);
  const sizes=p.calls.filter(c=>c.method==="PUT").map(c=>c.body.length/1024);
  same(sizes,[256,128,64,32,64,128,76]);
  same(chipsOf(p),["BIN|a.bin|×|300 KB"]);
  // Five in a row, while the PC does answer: it gives up, until it is told to go on.
  fails=99;await attach(p,file("b.bin"));
  for(let i=0;i<4;i++)await wait(p,1000);
  same(chipsOf(p)[1],"BIN|b.bin|×|올리지 못했어요|다시");
  await p.press("send");
  assert.equal(p.get("sendFail").textContent,"올리지 못한 첨부가 있어요. 다시 올리거나 빼 주세요");
  assert.equal(b.sent.length,0);
  fails=0;await p.get("chips").childNodes[1].find("다시").onclick();await p.settle();
  same(chipsOf(p)[1],"BIN|b.bin|×|3 B");
  assert.equal(b.up.size,2);
});

test("while the PC can't be reached a file waits, and goes on after (나.9)",async()=>{
  let gone=false;const b=uploading({piece:m=>{if(gone)throw new Error("lost");return null;}}),answer=b.answer;
  b.answer=async(...a)=>{if(gone)throw new Error("lost");return answer(...a);};
  const p=await openPhone(b,inChat);
  gone=true;await p.look();await attach(p,file("a.txt"));
  same(chipsOf(p),["TXT|a.txt|×|연결되면 이어서 올려요"]);
  gone=false;await p.look();
  same(chipsOf(p),["TXT|a.txt|×|3 B"]);
  // The PC was started again: it knows the half of it no more.
  let pieces=0;b.piece=(m)=>{if(m==="PUT"&&++pieces===2)b.up.clear();return null;};
  await attach(p,file("b.bin",600*1024));
  same(chipsOf(p)[1],"BIN|b.bin|×|600 KB");
  assert.equal([...b.up.values()].at(-1).bytes.length,600*1024);
  // And again: that is enough.
  b.piece=m=>{if(m==="PUT")b.up.clear();return null;};
  await attach(p,file("c.bin",100));
  same(chipsOf(p)[2],"BIN|c.bin|×|올리지 못했어요|다시");
});

test("why the PC won't have a file is said",async()=>{
  const b=uploading({piece:m=>m==="POST"?{status:409,body:{error:"보내지 않은 첨부가 많아요",code:"upload_full"}}:null}),p=await openPhone(b,inChat);
  await attach(p,file("a.txt"));
  same([chipsOf(p),p.get("sendFail").textContent],[["TXT|a.txt|×|올리지 못했어요|다시"],"보내지 않은 첨부가 많아요"]);
  b.piece=null;p.world.picked=[{...file("b.txt"),slice:()=>({arrayBuffer:async()=>{throw new Error("gone");}})}];
  vm.runInContext("addFiles(draftKey(),draft,picked,false)",p.world);await p.settle();
  assert.equal(p.get("sendFail").textContent,"b.txt을(를) 읽지 못했어요");
});

test("only the answer was lost, or the message was: told apart after the text changed (나.9)",async()=>{
  for(const arrived of [true,false]){
    const b=uploading(),p=await openPhone(b,inChat);
    await attach(p,file("a.txt"));await p.write("첫 글");
    b.piece=arrived?null:(m,path)=>{if(path.endsWith("/message"))throw new Error("lost");return null;};
    b.after=()=>{throw new Error("lost");};
    await p.press("send");assert.match(p.get("sendFail").textContent,/^보내지 못했어요/);
    b.piece=b.after=null;await p.write("고친 글");await p.press("send");
    if(arrived){
      assert.equal(p.get("sendFail").textContent,"이미 갔을 수 있어요. 대화를 확인해 주세요");
      assert.equal(p.get("sendFail").find("그래도 보내기"),null);
      same(chipsOf(p),["TXT|a.txt|×|PC에 없어요|다시"]);
      assert.equal(b.sent.length,1);
    }else same(b.sent.map(m=>[m.content,m.attachments]),[["고친 글",["u1"]]]);
  }
});

test("a page closed before the answer came still knows that the message may be there",async()=>{
  const b=uploading(),p=await openPhone(b,inChat);
  await attach(p,file("a.txt"));await p.write("글");
  // It arrived, and the page went before the answer.
  b.after=()=>new Promise(()=>{});await p.press("send");b.after=null;assert.equal(b.sent.length,1);
  const clock={now:p.clock.now+11*6e4},back=await openPhone(b,{...inChat,local:p.local,clock});
  await back.press("send");
  assert.equal(back.get("sendFail").textContent,"이미 갔을 수 있어요. 대화를 확인해 주세요그래도 보내기");
  await back.get("sendFail").find("그래도 보내기").onclick();await back.settle();
  same([back.get("sendFail").textContent,chipsOf(back)],["이미 갔을 수 있어요. 대화를 확인해 주세요",["TXT|a.txt|×|다시 붙여 주세요"]]);
  assert.equal(b.sent.length,1);
});

test("the text and what is all there come back with a new page (나.9)",async()=>{
  let stuck=false;const b=uploading({piece:async m=>{if(m==="PUT"&&stuck)await new Promise(()=>{});return null;}}),p=await openPhone(b,inChat);
  await p.write("쓰던 글");await attach(p,file("a.txt"));stuck=true;await attach(p,file("b.txt"));stuck=false;
  const clock={now:p.clock.now},again=await openPhone(b,{...inChat,local:p.local,clock});
  same([again.get("msg").value,chipsOf(again),again.get("sendFail").textContent],["쓰던 글",["TXT|a.txt|×|3 B"],"올리다 만 첨부 1개가 빠졌어요. 다시 붙여 주세요"]);
  // Said once.
  const third=await openPhone(b,{...inChat,local:p.local,clock});
  assert.equal(third.get("sendFail").textContent,"");
  // Gone on the PC since: without the file it can only be attached again.
  b.up.clear();await third.press("send");
  same([chipsOf(third),third.get("sendFail").textContent],[["TXT|a.txt|×|다시 붙여 주세요"],"첨부한 파일이 PC에 없어요. 다시 붙여 주세요"]);
  await third.get("chips").childNodes[0].find("×").onclick();await third.press("send");
  same(b.sent.map(m=>[m.content,"attachments" in m]),[["쓰던 글",false]]);
  // Thrown away while the camera was open.
  await third.write("사진과 함께");vm.runInContext("openInput('fromCamera')",third.world);
  const back=await openPhone(b,{...inChat,local:p.local,clock});
  same([back.get("msg").value,back.get("sendFail").textContent],["사진과 함께","사진을 받지 못했어요. 다시 찍어 주세요"]);
  // And with others on their way.
  stuck=true;await attach(back,file("c.txt"));vm.runInContext("openInput('fromCamera')",back.world);
  const both=await openPhone(b,{...inChat,local:p.local,clock});stuck=false;
  same([chipsOf(both),both.get("sendFail").textContent],[[],"사진을 받지 못했고, 올리다 만 첨부 1개도 빠졌어요. 다시 붙여 주세요"]);
  // A week later it is forgotten.
  clock.now+=7*864e5;const late=await openPhone(b,{...inChat,local:p.local,clock});
  same([late.get("msg").value,[...p.local.keys()].filter(k=>k.includes("draft"))],["",[]]);
});

test("disconnected, the files and texts are gone, and nothing goes on (criterion 8)",async()=>{
  let go=null;const b=uploading({piece:async m=>{if(m==="PUT")await new Promise(r=>go=r);return null;}}),p=await openPhone(b,inChat);
  await p.write("쓰던 글");await attach(p,file("a.txt",600*1024));await p.press("send");
  delete b.devices[DEVICE.id];await p.look();
  same([p.local.size,chipsOf(p)],[0,[]]);
  const from=p.calls.length;go();await p.settle();await wait(p);
  same([p.calls.length,p.local.size,b.sent.length],[from,0,0]);
});

test("`지금 전하기` goes into the request that was seen, once (11.4)",async()=>{
  const b=uploading({status:"running"}),chat=b.answer;let node={steer:"ready",working_on:3};
  b.answer=async(...a)=>{const r=await chat(...a);if(a[1].includes("/brief")&&r.body.node)Object.assign(r.body.node,{waiting:[{id:5,text:"표로 해 줘"}]},node);return r;};
  const p=await openPhone(b,inChat);
  assert.equal(p.get("steerBand").textContent,"");
  await p.write("표부터 고쳐");
  assert.equal(p.get("steerBand").textContent,"일하는 중이라 끝난 뒤에 읽어요지금 전하기");
  b.after=()=>{throw new Error("lost");};
  await p.get("steerBand").find("지금 전하기").onclick();await p.settle();
  // The other button asks first; the same one is the same call.
  await p.press("send");
  assert.equal(p.get("sendFail").textContent,"이미 갔을 수 있어요. 대화를 확인해 주세요그래도 보내기");
  b.after=null;node={steer:"ready",working_on:8};await p.look();
  await p.get("steerBand").find("지금 전하기").onclick();await p.settle();
  same(b.sent.map(m=>[m.path,m.text,m.working_on]),[["/api/g/g1/node/7/steer","표부터 고쳐",3],["/api/g/g1/node/7/steer","표부터 고쳐",3]]);
  assert.equal(b.sent[0].client_id,b.sent[1].client_id);
  same([p.get("toast").textContent,p.get("msg").value,p.get("steerBand").textContent],["하던 단계를 멈추고 전했어요","",""]);
  // Of a waiting message.
  p.get("queue").childNodes[0].onclick();
  const row=p.get("queue").childNodes[1];
  same(row.childNodes.map(x=>x.textContent),["표로 해 줘","지금 전하기","취소"]);
  b.steered={queued:5};row.childNodes[1].onclick({currentTarget:row.childNodes[1]});await p.settle();
  same([b.sent[2].request,b.sent[2].working_on,"text" in b.sent[2],p.get("toast").textContent],[5,8,false,"작업이 막 끝나서 새 요청 #5으로 보냈어요"]);
  // Refused: the text stays, and it says why.
  await p.write("또");b.after=()=>({status:409,body:{error:"작업을 멈추는 중이에요",code:"conflict"}});
  await p.get("steerBand").find("지금 전하기").onclick();await p.settle();
  same([p.get("msg").value,p.get("sendFail").textContent],["또","작업을 멈추는 중이에요"]);
  node={steer:"standin",working_on:8};await p.look();
  same([p.get("steerBand").textContent,p.get("queue").childNodes[1].childNodes.length],["대신 실행 중이라 끝난 뒤에 읽어요",2]);
  node={steering:true,working_on:8};await p.look();
  assert.equal(p.get("steering").hidden,false);
});

test("while `지금 전하기` waits for a file, or goes, the band says so (11.4)",async()=>{
  let up=null,sent=null;
  const b=uploading({status:"running",piece:async(m,path)=>{if(m==="PUT")await new Promise(r=>up=r);else if(path.endsWith("/steer"))await new Promise(r=>sent=r);return null;}}),chat=b.answer;
  b.answer=async(...a)=>{const r=await chat(...a);if(a[1].includes("/brief")&&r.body.node)Object.assign(r.body.node,{steer:"ready",working_on:3});return r;};
  const p=await openPhone(b,inChat),band=()=>p.get("steerBand").textContent;
  await p.write("표부터");await attach(p,file("a.txt"));
  await p.press("send");assert.equal(band(),"일하는 중이라 끝난 뒤에 읽어요");
  await p.press("send");assert.equal(band(),"일하는 중이라 끝난 뒤에 읽어요지금 전하기");
  await p.get("steerBand").find("지금 전하기").onclick();await p.settle();
  same([band(),p.get("send").attrs["aria-label"]],["첨부가 다 올라가면 바로 전해요","올리는 중 0%"]);
  up();await p.settle();await p.settle();
  same([band(),p.get("send").attrs["aria-label"]],["전하는 중이에요","보내는 중…"]);
  sent();await p.settle();await p.settle();
  same([band(),b.sent.map(m=>[m.working_on,m.attachments])],["",[[3,["u1"]]]]);
});

test("the console of the other port has no attachments, and keeps texts for the tab",async()=>{
  const p=await openPage({hash:"#/g/g1/a/7",answer:backend().answer});
  await p.write("글");
  same([p.get("attach").hidden,p.session.has("wovi.draft.g1/7"),p.local.has("wovi.draft.g1/7")],[true,true,false]);
});

test("the master token is never kept for longer than the tab, nor read on the phones' port",async()=>{
  const w=await openPage({hash:"#/g/g1/a/7",answer:backend().answer});
  w.get("tokIn").value="m".repeat(64);w.get("tokOk").onclick();await w.settle();
  assert.ok(w.session.get("wovi.token").includes("mmm"));
  assert.ok([...w.local.values()].every(v=>!v.includes("mmm")));
  const p=await openPhone(phonePort(),{local:new Map(),session:new Map([["wovi.token",'"master"']]),hash:"?token=master"});
  same(p.calls,[]);assert.equal(p.get("tokModal").classList.contains("on"),false);assert.equal(covered(p),true);
});

// ── the graph and the list (mobile spec 11.2, 11.5; criteria of 11.9 가) ──
// The shape of a graph of 20 agents that is in use: `[id, name, x, y, group]`.
const TWENTY=JSON.parse(read("twenty.json"));
// What the backend makes of it (`map_parts`).
function mapOf({agents,groups,edges},rev="r1"){
  const at=ids=>["2","3"].map(k=>Math.min(...agents.filter(a=>ids.includes(a[0])).map(a=>a[k])));
  return {rev,groups:groups.map(([id,name,members])=>({id,name,members})),edges,
    places:[...agents.filter(a=>a[4]==null).map(([id,,x,y])=>[id,x,y]),...groups.map(([id,,members])=>[id,...at(members)])]};
}
const turned=(list,k)=>list.map((x,i)=>[(i*7919+k*104729)%10007,x]).sort((a,b)=>a[0]-b[0]).map(x=>x[1]);
// Whatever the graph: everybody is there once, nothing is over another or off the edge, a word of its
// state fits under each, and it is the same however it is told.
function laidOut(map,here,width,nameOf,why,height,letters=1){
  const names=(u,folded)=>lib.placeName(u,nameOf,folded),p=lib.mapPlaces(map,here,width,names,height,letters);
  const who=[...p.spots.flatMap(s=>[s.id,...s.folded]),...p.apart].flatMap(id=>p.units.get(id).members).sort((a,b)=>a-b);
  same(who,[...here].sort((a,b)=>a-b),why+": everybody once");same([...who].filter(id=>!p.at.has(id)),[],why);
  const boxes=p.spots.map(s=>{const f=s.mid?60:42,text=letters*lib.nameWidth(names(p.units.get(s.id),s.folded.length)),w=Math.max(f,Math.min(text,s.room));return [s.x-w/2,s.y-f/2,s.x+w/2,s.y+f/2+7+15*letters*(text>s.room?2:1)];});
  boxes.forEach((x,i)=>{
    assert.ok(x[0]>=0&&x[2]<=width&&x[1]>=0&&x[3]<=p.height,`${why}: ${p.spots[i].id} sticks out`);
    boxes.forEach((y,j)=>assert.ok(j<=i||x[0]>=y[2]||y[0]>=x[2]||x[1]>=y[3]||y[1]>=x[3],`${why}: ${p.spots[i].id} and ${p.spots[j].id}`));
  });
  const seats=p=>[p.kind,p.height,p.spots.map(s=>[s.id,Math.round(s.x),Math.round(s.y),s.folded]).sort((a,b)=>a[0]-b[0]),p.apart,p.links];
  for(let k=1;k<3;k++)same(seats(lib.mapPlaces({rev:map.rev,groups:turned(map.groups,k),edges:turned(map.edges,k),places:turned(map.places,k)},turned(here,k),width,names,height,letters)),JSON.parse(JSON.stringify(seats(p))),why+": told in another order");
  return p;
}

test("a graph of any shape has its places, as wide as the phone (10.6.1, 10.6.2)",()=>{
  for(const [name,[shape,...want]] of Object.entries(SHAPES)){
    const here=peopleOf(shape).map(n=>n.id);
    [390,320].forEach((width,i)=>{const p=laidOut(shape.map,here,width,id=>nameIn(shape,id),name+" "+width);assert.equal(`${p.kind} ${p.height}`,want[i],name+" "+width);});
    // Words twice as large, as the phone may be set to.
    for(const width of [390,320])laidOut(shape.map,here,width,id=>nameIn(shape,id),`${name} ${width} 200%`,undefined,2);
    for(const width of [360,430,520])laidOut(shape.map,here,width,id=>nameIn(shape,id),name+" "+width);
  }
  const all=TWENTY.agents.map(a=>a[0]),names=new Map(TWENTY.agents.map(a=>[a[0],a[1]]));
  for(const width of [320,390,520])laidOut(mapOf(TWENTY),all,width,id=>names.get(id),"twenty "+width);
  // Any graph: 40 places and 200 lines, some to nowhere, to themselves, or twice, and a group of nobody.
  let slowest=0;
  for(let seed=1;seed<=60;seed++){
    let x=seed*48271;const any=n=>(x=x*48271%2147483647)%n,n=seed===60?40:2+any(seed%2?14:39),count=seed===60?200:any(200);
    const map={rev:"r",groups:[{id:99,name:"빈 곳",members:[]}],edges:Array.from({length:count},()=>[1+any(n+2),1+any(n+2)]),places:Array.from({length:n},(_,i)=>[i+1,any(1500),any(900)])};
    const here=map.places.map(p=>p[0]);let best=Infinity;
    for(let i=0;i<3;i++){const t=performance.now();lib.mapPlaces(map,here,390,u=>"담당 "+u.id);best=Math.min(best,performance.now()-t);}
    slowest=Math.max(slowest,best);laidOut(map,here,390,id=>"담당 "+id,"any "+seed);
  }
  assert.ok(slowest<200,`${slowest} ms`);
});

test("the shop: its middle, who is folded, and one that is archived (10.1, 10.2)",()=>{
  const shop=new Shop("base"),names=new Map(shop.people.map(n=>[n.id,n.name])),here=shop.people.map(n=>n.id),put=(ids,width=390,height)=>laidOut(shop.map,ids,width,id=>names.get(id),"shop",height);
  const p=put(here);
  same([p.kind,p.height,p.spots[0].id,p.spots[0].mid],["star",400,1,true]);
  // From the top and round as the clock goes, after the middle.
  same(p.spots.slice(1).map(s=>s.id),[2,6,40,28,12,20,9]);
  same(p.spots.find(s=>s.id===28).folded,[29,30,31]);assert.equal(lib.placeName(p.units.get(28),id=>names.get(id),3),"researcher 4명");
  same([p.at.get(30),p.at.get(5),p.at.get(12)],[28,2,12]);
  // Two aren't folded, and lying on its side seven fit in what there is to see.
  same(put(here.filter(id=>id!==31)).spots.find(s=>s.id===28).folded,[]);
  assert.ok(put(here,414,286).height<=292);
  // A group nobody is left in goes, and of one the rest stay.
  const less=put(here.filter(id=>![7,8,3].includes(id)));
  assert.ok(!less.spots.some(s=>s.id===6)&&less.links.every(l=>!l.includes(6)));same(less.units.get(2).members,[4,5]);
  const none=lib.mapPlaces(shop.map,[],390,()=>"");same([none.kind,none.height,none.spots,none.apart,none.links],["none",0,[],[],[]]);
});

test("work lights a line, and somebody at it has something run along (4, 10.4)",()=>{
  const shop=new Shop("busy"),names=new Map(shop.people.map(n=>[n.id,n.name])),p=lib.mapPlaces(shop.map,shop.people.map(n=>n.id),390,u=>u.name||names.get(u.id));
  const lit=b=>lib.mapLinks(p,b).map(l=>`${l.a}>${l.b}${l.runs?" runs":""}`).sort();
  const job=(id,from,to,state,x)=>({id,root:1,from,to,state,ms:1,...x});
  // head → dev-lead → qa-lead: both lines, and it runs on the second.
  same(lit({jobs:[job(1,undefined,1,"waiting"),job(2,1,3,"waiting"),job(3,3,10,"running")]}),["1>2","2>9 runs"]);
  // Within a group, into what is folded, over, or where no line is: none.
  same(lit({jobs:[job(2,3,4,"running"),job(3,28,30,"running"),job(4,1,7,"done",{end:2}),job(5,12,20,"running")]}),[]);
  same(lit({jobs:[job(2,1,7,"queued"),job(3,1,8,"running"),job(4,7,1,"running")]}),["1>6 runs","6>1 runs"]);
  // `live` only where not all of them came, and nothing runs on it.
  same(lit({jobs:[],live:[[1,2]]}),[]);same(lit({jobs:[job(1,1,2,"running")],more_jobs:3,live:[[1,2],[1,6],[77,1]]}),["1>2","1>6"].map((x,i)=>i?x:x+" runs"));
  // The ways bend over what is between, and the arrow is on them.
  const three=SHAPES["03-세-명"][0],q=lib.mapPlaces(three.map,[1,2,3],390,()=>"이름");
  same(lib.linkWay(q,2,3)[1],[195,-36]);same(lib.linkWay(q,1,2)[1],null);
  same(lib.wayPoint([[0,0],null,[100,0]],.55),{x:55,y:0,turn:0});same(lib.wayPoint([[0,0],[50,100],[100,0]],.5),{x:50,y:50,turn:0});
  assert.equal(lib.wayPath([[0,0.04],[1.26,2],[3,4]]),"M0 0Q1.3 2 3 4");
});

test("with larger words a place still says how many it is (10.1)",()=>{
  same([["researcher 4명",1],["researcher 4명",2],["dev 3명",1.3],["release",2],["긴 이름 여러 말 12명",2]].map(([n,l])=>lib.nameParts(n,l)),[null,["researcher","4명"],null,null,["긴 이름 여러 말","12명"]]);
});

test("the course of an answer in time (11)",()=>{
  const MIN=60000,job=(id,from,to,ms,end,state="done")=>({id,from,to,ms:ms*MIN,...(end==null?{}:{end:end*MIN}),state}),bar=(c,id)=>c.bars.find(b=>b.id===id);
  const shop=new Shop("quiet"),jobs=shop.flows[536].jobs,c=lib.courseBars(jobs,shop.now,358);
  same(c.agents,[1,7,8,3,4,5,41,43,10,11,20,12]);same([c.left,c.height,c.days,c.bars.length],[120,12*42+24,false,12]);
  assert.equal(lib.courseWords(jobs[0],"head",c.agents.length-1),"head와 11명이 3시간 9분 동안 했어요");
  assert.equal(lib.courseWords({ms:0},"dev-1",2),"dev-1과 2명이 하고 있어요");assert.equal(lib.courseWords({ms:0,end:MIN},"head",0),"head가 1분 동안 했어요");
  same([bar(c,545).look,bar(c,546).look],["bad","done"]);
  for(const width of [288,358,600]){const c=lib.courseBars(jobs,shop.now,width);assert.equal(c.left,width<300?104:120);for(const b of c.bars)assert.ok(b.x>=c.left&&b.x+b.w<=width-4+1e-6&&b.w>=7);}
  // Begun together, over at once also at the very end, still going, stopped; from its own row there is no line.
  const d=lib.courseBars([job(1,undefined,1,0,100),job(2,1,2,10,10),job(3,1,3,10,60),job(4,3,3,50,55,"stopped"),job(5,1,2,100,100),job(6,3,1,20,30)],200*MIN,304);
  same([2,3,4,5,6].map(id=>{const b=bar(d,id);return [Math.round(b.x),Math.round(b.w),b.row,b.from,b.look];}),[[138,7,1,0,"done"],[138,90,2,0,"done"],[210,9,2,null,"off"],[293,7,1,0,"done"],[156,18,0,2,"done"]]);
  const open=lib.courseBars([job(1,undefined,1,0,null,"waiting"),job(2,1,2,10,null,"running"),job(3,1,2,10,null,"queued")],100*MIN,304);
  same([open.whole,bar(open,2).look,Math.round(bar(open,2).x+bar(open,2).w)],[[120,180],"live",300]);
  same([bar(open,3).look,Math.round(bar(open,3).x+bar(open,3).w)],["idle",300]);
  // The names have more room with larger words, up to 45 % of it.
  same([[358,1.2],[358,2],[288,2]].map(([w,l])=>lib.courseBars(jobs,shop.now,w,l).left),[144,161,130]);
  // Longer than a day: the marks have their dates.
  const long=lib.courseBars([job(1,undefined,1,0,3000),job(2,1,2,1,2)],0,358);same([long.days,long.height],[true,2*42+40]);same(long.marks.map(m=>m.ms/MIN),[0,1500,3000]);
  assert.ok(lib.courseBars([job(1,undefined,1,5,5)],0,358).whole[1]>=7);
  // A finger means the nearest one of its row.
  same([[140,60],[200,60],[290,60],[140,100],[260,100],[270,100],[200,20],[130,300]].map(([x,y])=>lib.barAt(d,x,y)),[2,null,5,3,3,null,6,null]);
});

test("one line about an agent, and what was seen of it",()=>{
  for(const [n,line] of [[{asks:"바꿀까요?"},"질문: 바꿀까요?"],[{now:"시험을 돌려요"},"시험을 돌려요"],[{does:"명령 실행 중",now:"Bash",last:"통과"},"명령 실행 중"],
    [{says:"시험부터 봅니다",does:"명령 실행 중"},"시험부터 봅니다"],[{asks:"바꿀까요?",says:"x",does:"y"},"질문: 바꿀까요?"],[{last:"통과"},"통과"],[{},null]])assert.equal(lib.agentLine(n),line);
  for(const bad of [null,"","x","1","{}","[]",'{"g1":1}','{"g1":{"since":"x"}}'])same(lib.readMarks(bad),{},bad);
  const marks=lib.readMarks('{"g1":{"since":100,"ids":[7,"x"]},"g2":{"since":5}}');same(marks,{g1:{since:100,ids:[7]},g2:{since:5,ids:[]}});
  const r=(graph,id,finished_ms,kind="reply")=>({graph,id,finished_ms,kind});
  same([r("g1",7,200),r("g1",8,100),r("g1",8,101),r("g1",9,101,"default"),r("g2",7,6),r("g3",1,900)].map(r=>lib.isUnread(marks,r)),[false,false,true,false,true,false]);
  // Its answer is the last it said before the request was closed.
  const said=[[1,"Assistant",10],[2,"Tool",20],[3,"Assistant",30],[4,"UserIn",50],[5,"Assistant",60]].map(([seq,kind,ms])=>({seq,kind,ms:ms*1000}));
  same([[9000,31000],[40000,90000],[70000,90000]].map(([created_ms,finished_ms])=>lib.answerLine(said,{created_ms,finished_ms})),[3,5,null]);
});

// The graph of 20 in `brief` and `map`; `nodes`: what is so of some agent now.
function twenty(){
  const s={map:mapOf(TWENTY),replies:[],questions:[],inbox:1,nodes:{},live:undefined,paused:false,fail:null,asked:0,archived:[]};
  s.answer=async(method,path)=>{
    if(path==="/api/graphs")return {body:{index:{graphs:[{id:"g1",name:"g1"},{id:"g2",name:"g2"}],active_graph:"g1"},status:{g1:{},g2:{}},started_ms:5,inbox_rev:s.inbox}};
    if(path==="/api/inbox")return {body:{questions:s.questions,replies:s.replies}};
    const id=Number((path.match(/node=(\d+)/)||[])[1]);
    if(path.includes("/brief"))return {body:{open:true,tag:"t"+Math.random(),build:"b1",started_ms:5,name:"그래프",paused:s.paused,total_turns:1,max_total_turns:9,questions:0,inbox_rev:s.inbox,map:s.map.rev,live:s.live,jobs:s.jobs,talk:s.talk,
      nodes:TWENTY.agents.map(([id,name])=>({id,name,runtime_label:"Claude",status:"idle",...(s.archived.includes(id)?{archived:true}:{}),...s.nodes[id]})),
      ...(id?{node:{id,log_next_seq:0,running_from:null,usage:{},draft:null,waiting:[],questions:[],retry_request:null}}:{})}};
    if(path.endsWith("/map")){s.asked++;if(s.fail)return s.fail();return {body:s.map};}
    if(path.includes("/log?"))return {body:{entries:s.said||[],next_seq:(s.said||[]).length,older:false,reset:false,dropped_entries:0}};
    if(path.includes("/requests?"))return {body:{requests:[],older:false}};
    return {body:{ok:true}};
  };
  return s;
}
const spotsOf=p=>everyOne(p.get("page")).filter(e=>e.attrs["data-at"]!=null);
const inMap=(p,name)=>spotsOf(p).find(e=>e.attrs["aria-label"].startsWith(name+","));
const press=async(p,e)=>{e.onclick({target:e,currentTarget:e});await p.settle();};
const openMap=b=>openPage({hash:"#/g/g1/map",answer:b.answer});
const waysOf=p=>everyOne(p.get("page")).filter(e=>/^p-ln/.test(e.className)).map(e=>e.className);

test("the graph is asked for once, and a state moves nothing (10, 10.6.2)",async()=>{
  const b=twenty(),p=await openMap(b);await p.look();
  assert.equal(b.asked,1);
  assert.equal(spotsOf(p)[0].attrs["aria-label"],"head, 쉬는 중");assert.ok(inMap(p,"dev 3명"));
  const head=inMap(p,"head"),dev=inMap(p,"dev 3명"),places=()=>JSON.stringify(spotsOf(p).map(e=>({...e.style}))),was=places();
  b.nodes={1:{status:"running",does:"답 쓰는 중"},4:{status:"waiting",waiting_for_user:true,asks:"바꿀까요?"},7:{status:"error"},12:{status:"waiting",limited:true},23:{status:"waiting",retry_at_ms:9e15}};
  b.jobs=[{id:1,root:1,to:1,ms:1,state:"running",title:"첫 일"},{id:2,root:1,up:1,from:1,to:4,ms:2,state:"waiting"}];
  for(let i=0;i<4;i++)await p.look();
  assert.equal(b.asked,1);assert.equal(places(),was);assert.equal(inMap(p,"head"),head);assert.equal(inMap(p,"dev 3명"),dev);
  // The name stays; who is shown and what is said follow.
  same([head,dev,inMap(p,"design 2명"),inMap(p,"release"),inMap(p,"claude-2")].map(e=>[e.attrs["aria-label"],e.childNodes[1].textContent]),
    [["head, 일하는 중","head"],["dev 3명, 질문이 있어요","dev 3명"],["design 2명, 오류","design 2명오류"],["release, 한도 대기","release한도"],["claude-2, 곧 다시 시도","claude-2재시도"]]);
  assert.match(dev.textContent,/^DC질문/);
  assert.equal(waysOf(p).filter(c=>c.includes("p-hot")).length,1);assert.equal(everyOne(p.get("page")).filter(e=>e.className==="p-bead").length,0,"nobody is at it");
  b.jobs[1].state="running";await p.look();assert.ok(everyOne(p.get("page")).some(e=>e.className==="p-bead"));
  // Somebody archived goes, without another `map`; and another `rev` is asked for once.
  b.archived=[12];await p.look();
  assert.equal(inMap(p,"release"),undefined);assert.equal(b.asked,1);assert.match(p.get("page").textContent,/보관한 에이전트 1명/);
  const lines=waysOf(p).length;b.map={...b.map,rev:"r2",edges:b.map.edges.filter(e=>e.join()!=="1,23")};await p.look();await p.look();
  assert.equal(b.asked,2);assert.equal(waysOf(p).length,lines-1);
});

test("choosing in the graph, and its cards (10.4)",async()=>{
  const p=await openShop("busy","#/g/g1/map"),text=()=>p.page(),pressed=()=>spotsOf(p).filter(x=>x.attrs["aria-pressed"]==="true").map(x=>x.attrs["aria-label"]);
  // Every row that is at work, as nothing leads further from here.
  for(const who of ["design-lead","back-lead","dev-core","dev-ui","qa-test","release","back-review"])assert.match(text(),new RegExp(who+" · "));
  assert.doesNotMatch(text(),/더 일해요/);assert.match(text(),/쉬는 에이전트 \d+명/);
  await press(p,inMap(p,"qa 2명"));
  same(pressed(),["qa 2명, 일하는 중"]);
  assert.match(text(),/qa 2명QLqa-lead.*qa-test.*일을 받는 곳  head · dev · design · back$/);
  const dim=spotsOf(p).filter(e=>/p-dim/.test(e.className)).map(e=>e.attrs["aria-label"].split(",")[0]);same(dim.sort(),["docs","release","researcher 4명"]);
  assert.equal(everyOne(p.get("page")).filter(e=>/^p-bead/.test(e.className)).length,0);
  // It stays while work comes and goes, and when the graph changed around it.
  p.shop.rest();p.shop.tag++;await p.look();same(pressed(),["qa 2명, 쉬는 중"]);
  p.shop.people.push({id:60,name:"새 사람",runtime_label:"Claude",status:"idle",archived:false,queued:2,turns:0});p.shop.map={...p.shop.map,rev:"m2",edges:[...p.shop.map.edges,[1,60]],places:[...p.shop.map.places,[60,0,0]]};p.shop.tag++;
  await p.look();same(pressed(),["qa 2명, 쉬는 중"]);
  await p.hear("keydown",{key:"Escape"});same(pressed(),[]);
  // The folded are its rows, and not once more where its work goes.
  await press(p,inMap(p,"researcher 4명"));assert.match(text(),/researcher 4명RSresearcher.*market.*reviews.*prices.*일을 맡기는 곳  head$/);
  await press(p,inMap(p,"researcher 4명"));same(pressed(),[]);
  await press(p,inMap(p,"새 사람"));assert.match(text(),/새 사람..?새 사람아직 한 일이 없어요대기열 2/);
  // To the chat, and from it back to who it is of.
  await p.push("아직 한 일이 없어요");assert.equal(p.hash(),"#/g/g1/a/60");
  await goTo(p,"#/g/g1/a/30");vm.runInContext("openMore()",p.world);await p.settle();await p.push("그래프에서 보기","sheet");
  assert.equal(p.hash(),"#/g/g1/map");same(pressed(),["researcher 4명, 쉬는 중"]);
  // Whoever is gone is let go.
  for(const n of p.shop.people)if([28,29,30,31].includes(n.id))n.archived=true;p.shop.tag++;await p.look();same(pressed(),[]);
  await p.push("보관한 에이전트 4명");assert.match(text(),/보관한 에이전트 4명RSresearcher/);
});

test("those at rest keep the order they were unfolded in (10.4)",async()=>{
  const p=await openShop("quiet","#/g/g1/map"),names=()=>everyOne(p.get("page")).filter(e=>/^p-pal/.test(e.className)).map(e=>e.childNodes[1].childNodes[0].textContent);
  assert.match(p.page(),/배송 조회 화면을 가게에 올렸어요/);same(names(),[]);
  await p.push("쉬는 에이전트 17명");
  const was=names();same(was.slice(0,3),["head","release","qa-lead"]);assert.equal(was.length,17);
  p.shop.set(31,{line_ms:p.shop.now});await p.look();same(names(),was);
  p.shop.set(1,{status:"running"});await p.look();same(names(),was.slice(1));
  await p.push("쉬는 에이전트 16명");await p.push("쉬는 에이전트 16명");assert.equal(names()[0],"prices");
});

test("the graph while it can't be had, and with nobody joined (10.4)",async()=>{
  const b=twenty();b.fail=()=>({status:500,body:{error:"x"}});b.nodes={1:{status:"running"}};b.jobs=[{id:1,root:1,to:1,ms:1,state:"running",title:"첫 일"}];
  const p=await openMap(b),text=()=>p.get("page").textContent;await p.look();
  // What is being done is known all the same.
  assert.match(text(),/^그래프그래프를 받지 못했어요다시 시도.*첫 일/);
  assert.equal(p.get("connBand").textContent,"","the backend answers");
  b.fail=null;await press(p,everyOne(p.get("page")).find(e=>e.textContent==="다시 시도"&&e.onclick));await p.settle();
  assert.ok(inMap(p,"head"));
  // With a picture there, it stays.
  b.fail=()=>{throw new TypeError("network");};b.map={...b.map,rev:"r2"};await p.look();
  assert.ok(inMap(p,"head"));
  b.paused=true;await p.look();assert.match(p.get("mapBand").textContent,/그래프가 멈춰 있어요이어서 진행/);
  b.fail=null;b.map={...b.map,rev:"r3",edges:[]};await p.look();await press(p,inMap(p,"head"));
  assert.match(text(),/이어진 곳이 없어요$/);assert.doesNotMatch(text(),/따로 있는 에이전트/);
  b.archived=TWENTY.agents.map(a=>a[0]);await p.look();
  // There is no other place where the archived ones are.
  assert.match(text(),/^에이전트가 없어요.*보관한 에이전트 20명/);await press(p,everyOne(p.get("page")).find(e=>e.onclick&&e.textContent.startsWith("보관한 에이전트")));assert.match(text(),/보관한 에이전트 20명.*release/);
  await goTo(p,"#/g/g1");assert.equal(p.get("mapBand").textContent,"");
  // As wide as a computer there is no map, and nothing is left of it.
  await goTo(p,"#/g/g1/map");assert.match(p.get("mapBand").textContent,/이어서 진행/);
  vm.runInContext("S.phone=false;render()",p.world);assert.equal(p.get("mapBand").textContent,"");assert.ok(!p.get("mapBand").classList.contains("on"));
});

test("the course of an answer on its screen (11)",async()=>{
  const p=await openShop("quiet","#/g/g1/r/536"),text=()=>p.page(),flows=()=>p.shop.log.filter(x=>/flow$/.test(x.url)).length,on=()=>everyOne(p.get("page")).filter(e=>e.attrs["aria-expanded"]==="true").map(e=>e.childNodes[1].childNodes[0].textContent);
  assert.match(p.get("topbar").textContent,/“배송이 어디쯤인지 볼 수 있게 해 줘”.*에 부탁했어요/);
  assert.match(text(),/^head와 11명이 3시간 9분 동안 했어요/);assert.match(text(),/맡긴 일 12개DS배송 조회 화면의 규칙 정하기head → design-lead/);
  // The same count as the answer's own (`agents`).
  assert.equal(new Set(p.shop.flows[536].jobs.map(j=>j.to)).size-1,11);
  assert.match(text(),/시험 모두 돌리기qa-lead → qa-test · 오류로 끝남17분/);
  const bars=()=>everyOne(p.get("page")).filter(e=>/^p-bar/.test(e.className)),off=()=>everyOne(p.get("page")).filter(e=>e.tag==="g"&&/p-off/.test(e.className)).length;
  assert.equal(bars().length,12);assert.equal(off(),0);
  await p.push("시험 모두 돌리기");same(on(),["시험 모두 돌리기"]);assert.equal(off(),11);
  // Looked for again only when something changed, and what was chosen stays.
  const n=flows();await p.look();assert.equal(flows(),n);p.shop.set(3,{last:"x"});await p.look();assert.equal(flows(),n+1);same(on(),["시험 모두 돌리기"]);
  // A press in the picture means the bar next to it.
  const svg=everyOne(p.get("page")).find(e=>e.tag==="svg"&&e.onclick),b=vm.runInContext("courseBars(course.data.jobs,pcNow(),358)",p.world).bars.find(b=>b.id===546);
  svg.onclick({currentTarget:svg,clientX:b.x+b.w/2,clientY:b.row*42+20});await p.settle();same(on(),["시험 다시 돌리기"]);
  await p.push("대화 보기");assert.equal(p.hash(),"#/g/g1/a/11");
  // Still being done, by one who is gone, and stopped.
  const now=p.shop.now;p.shop.flows[600]={id:600,jobs:[{id:600,root:600,to:1,ms:now-6e5,title:"다시 해 줘",state:"waiting"},{id:601,root:600,up:600,from:1,to:77,ms:now-5e5,end:now-4e5,state:"stopped"},{id:602,root:600,up:600,from:1,to:7,ms:now-3e5,title:"그리기",state:"running"}]};
  await goTo(p,"#/g/g1/r/600");assert.match(text(),/^head와 2명이 하고 있어요/);assert.match(text(),/맡긴 일head → 지운 에이전트 · 중지됨1분/);
  assert.match(text(),/그리기head → design-lead5분/);p.shop.flows[600].jobs.push({id:603,root:600,up:600,from:1,to:3,ms:now-2e5,title:"고치기",state:"waiting"},{id:604,root:600,up:600,from:1,to:10,ms:now-1e5,title:"보기",state:"queued"});p.shop.set(3,{last:"y"});await p.look();
  assert.match(text(),/head → dev-lead · 기다리는 중3분/);assert.match(text(),/head → qa-lead · 시작 전/);
  await p.push("지운 에이전트 · 중지됨");assert.doesNotMatch(text(),/대화 보기/);
  // Nothing given to anybody, and tidied away.
  p.shop.flows[610]={id:610,jobs:[{id:610,root:610,to:1,ms:now-6e5,end:now,title:"혼자",state:"done"}]};
  await goTo(p,"#/g/g1/r/610");assert.equal(text(),"맡긴 일 없이 혼자 했어요");
  await goTo(p,"#/g/g1/r/9");assert.equal(text(),"정리된 일이라 볼 수 없어요");
});

test("a very long course says what it leaves out (11)",async()=>{
  const p=await openShop("long","#/g/g1/r/700");
  assert.match(p.page(),/^head와 19명이 2일 동안 했어요/);assert.match(p.page(),/맡긴 일 211개/);assert.match(p.page(),/나머지 12개는 보이지 않아요$/);
  // So many lines would hide the bars: only that of the one chosen.
  const drops=()=>everyOne(p.get("page")).filter(e=>/^p-drop/.test(e.className)).length;assert.equal(drops(),0);
  vm.runInContext("pickStep(course.data.jobs.find(j=>j.from===1).id)",p.world);assert.equal(drops(),1);
  // From an address of its own, up is the answer.
  vm.runInContext("back()",p.world);await p.settle();assert.equal(p.hash(),"#/g/g1/a/1?r=700");
});

test("a new answer has its mark until its chat was seen (criterion 6)",async()=>{
  const b=twenty(),local=new Map(),clock={now:1e12};
  const reply=(id,node,name,at)=>({graph:"g1",graph_name:"그래프",id,node,name,kind:"reply",created_ms:1e12-60000,finished_ms:1e12+at,title:"물은 말 "+id,first:"답 "+id});
  const marks=p=>everyOne(p.get("page")).filter(e=>e.tag==="button"&&everyOne(e).some(x=>x.attrs["aria-label"]==="새 답")).map(e=>e.textContent);
  b.replies=[reply(5,1,"head",-5)];
  const p=await openPage({hash:"#/g/g1",answer:b.answer,local,clock});
  same(marks(p),[]);assert.match(p.get("page").textContent,/^지금은 모두 쉬고 있어요마지막 일은 방금에 끝났어요지난 답H답 5/);
  clock.now+=60000;b.replies=[reply(7,4,"dev-core",40000),reply(6,1,"head",30000),...b.replies];b.inbox++;await p.look();
  same(marks(p),["DC답 7dev-core · 방금 · “물은 말 7”","H답 6head · 방금 · “물은 말 6”"]);
  assert.match(p.get("page").textContent,/^다 됐어요새 답이 2개 있어요/);
  // Another graph in between changes nothing, and its own head tells of them.
  await goTo(p,"#/g/g2");same(marks(p),[]);
  assert.match(p.get("topbar").buttons()[0].attrs["aria-label"],/다른 그래프에 새 답 2개$/);
  await goTo(p,"#/g/g1");assert.equal(marks(p).length,2);
  // It is read once its first line was in sight for a second, though it was done a moment after.
  b.said=[{...line(0,"Assistant","답 6"),ms:1e12+29000}];
  const glance=async ms=>{clock.now+=ms;for(const t of p.timers.filter(t=>t[1]===300))if(t[0]){const f=t[0];t[0]=null;f();}await p.settle();};
  p.get("log").rect={top:-900,bottom:-100,height:800};
  await goTo(p,"#/g/g1/a/1");await glance(5000);await goTo(p,"#/g/g1");assert.equal(marks(p).length,2);
  p.get("log").rect={top:0,bottom:800,height:800};
  await goTo(p,"#/g/g1/a/1?r=6");await glance(600);await goTo(p,"#/g/g1");assert.equal(marks(p).length,2);
  await goTo(p,"#/g/g1/a/1?r=6");await glance(600);await glance(600);await goTo(p,"#/g/g1");
  same(marks(p).map(m=>m.slice(0,5)),["DC답 7"]);
  // It leaves nothing behind of answers that are no longer told of.
  assert.deepEqual(JSON.parse(local.get("wovi.read")).g1.ids,[6]);
  // Another page of this phone knows it too; one that is new here starts anew.
  assert.equal(marks(await openPage({hash:"#/g/g1",answer:b.answer,local,clock})).length,1);
  same(marks(await openPage({hash:"#/g/g1",answer:b.answer,clock})),[]);
});

// ── the parts of the phone's screens (phone screens spec 3, 4) ──
const letters=agents=>[...lib.faceLetters(agents).values()];
const named=names=>names.map((name,i)=>({id:i+1,name}));
test("each agent has letters of its own, the same whoever comes after (3.7.1)",()=>{
  const twenty=["head","dev-lead","dev-core","dev-ui","design-lead","design-spec","qa-lead","qa-test","release","claude-2","moderator","idea-claude","idea-codex","idea-gemini","critic","finance-crew","scout","b-lead","b-dev","b-review"];
  assert.equal(letters(named(twenty)).join(" "),"H DL DC DU DS DE QL QT R C2 M IC IO IG C FC S BL BD BR");
  same(letters(named(["agent-10","디자인 검토","디자인","가","가","123","🙂","🙂","","é"])),["A10","디검","디","가","가2","1","🙂","🙂2","?","É"]);
  const many=Array.from({length:60},(_,i)=>["agent","dev-lead","디자인","테스트 담당","7","🚀","x"][i%7]+(i%4===3?`-${i}`:""));
  const all=named(many),was=lib.faceLetters(all);
  assert.equal(new Set([...was.values()].map(x=>x.toUpperCase())).size,60);
  // Another, with a larger number: nobody's change. In what order they come doesn't matter.
  const more=lib.faceLetters([{id:99,name:"dev-lead"},...all].reverse());
  for(const [id,at] of was)assert.equal(more.get(id),at,String(id));
  // A colour is of a number only: its group's, or its own.
  const groups=[{id:3,members:[2,7]}];
  same([2,7,5].map(id=>lib.faceHue(lib.unitOf(id,groups))),[330,330,262]);
});

test("times are said as people say them (3.6)",()=>{
  const at=new Date(2026,11,24,22,24).getTime(),MIN=60000;
  same([-5,0,.9,1,59,60,200,1439,1440,7200].map(m=>lib.pastWords(at-m*MIN,at)),["방금","방금","방금","1분 전","59분 전","1시간 전","3시간 전","23시간 전","1일 전","5일 전"]);
  assert.equal(lib.answeredWords(at-26*60*MIN,at),"12월 23일");
  same([0,38e3,59999,60e3,12*MIN+9e3,60*MIN,188*MIN,49*60*MIN].map(ms=>lib.tookWords(ms)),["1초","38초","59초","1분","12분","1시간","3시간 8분","2일"]);
  same([[at,at],[at-24*60*MIN,at],[new Date(2026,11,24,0,5).getTime(),at],[new Date(2026,11,24,12,0).getTime(),at]].map(a=>lib.timeWords(...a)),["오후 10:24","12월 23일 오후 10:24","오전 12:05","오후 12:00"]);
  same(["head","dev-lead","qa","claude-2","디자인","검토자","web","node-1"].map(n=>lib.subject(n)),["head가","dev-lead가","qa가","claude-2가","디자인이","검토자가","web가","node-1이"]);
});

// `jobs` in short: [id, to, state, {up, root, from, ms, end, …}].
const NOW=1e12;
function work(nodes,jobs,more={}){
  const by=new Map(jobs.map(([id,,,o={}])=>[id,o]));
  const root=id=>{const o=by.get(id);return o&&o.up!=null?root(o.up):id;};
  return {nodes:nodes.map(([id,name,status="idle",o])=>({id,name,status,...o})),jobs:jobs.map(([id,to,state,o={}])=>({id,to,state,title:"일 "+id,ms:NOW-600000+id,root:root(id),...o})),...more};
}
const seenWork=w=>({cards:w.cards.map(c=>[c.id,c.sub,c.rows.map(r=>[r.to,r.from??0,r.end?"끝":r.doing??""].join(" ").trim()),c.more]),other:w.other&&[w.other.rows.map(r=>r.to),w.other.more],rest:w.rest});
test("whoever is at the work is shown, however many hands it went through (4)",()=>{
  const see=b=>seenWork(lib.workNow(b,NOW)),kids=(b,agent,under)=>lib.givenWork(b,agent,NOW,under).map(r=>[r.to,r.state,r.doing??""]);
  const people=[[1,"head","waiting"],[7,"design-lead","running",{says:"보고 있어요"}],[23,"claude-2","running",{does:"명령 실행 중",now:"Bash"}],[3,"dev-lead","waiting"],[10,"qa-lead","running"],[4,"dev-core","running"]];
  // ① two given at once, and one that was just done.
  const one=work(people,[[1,1,"waiting",{done:2}],[2,7,"running",{up:1,from:1}],[3,23,"running",{up:1,from:1}],[4,10,"done",{up:1,from:1,end:NOW-5000}]]);
  same(see(one),{cards:[[1,"2명의 답을 기다려요",["7 0 보고 있어요","23 0 명령 실행 중","10 0 끝"],0]],other:null,rest:0});
  same(kids(one,1),[[7,"running","보고 있어요"],[23,"running","명령 실행 중"]]);
  // ② head → dev-lead → qa-lead: the last is at it, and it says who asked.
  const deep=work(people,[[1,1,"waiting"],[2,3,"waiting",{up:1,from:1}],[3,10,"running",{up:2,from:3,title:"파일 첨부 검토"}]]);
  same(see(deep).cards,[[1,"1명의 답을 기다려요",["10 3"],0]]);
  same(kids(deep,1),[[3,"waiting","qa-lead가 하는 중 · 파일 첨부 검토"]]);
  same(kids(deep,3,2),[[10,"running",""]]);same(kids(deep,3,9),[]);
  const both=work(people,[[1,1,"waiting"],[2,3,"waiting",{up:1,from:1}],[3,10,"running",{up:2,from:3}],[4,4,"running",{up:2,from:3}],[5,23,"queued",{up:1,from:1}]]);
  same(kids(both,1),[[3,"waiting","qa-lead 외 1명이 하는 중"],[23,"queued","앞의 일이 끝나면 시작해요"]]);
  // ③ seven at once: the three that began first, never what is over.
  const seven=work([[1,"head","waiting"],...[2,3,4,5,6,7,8].map(id=>[id,"a"+id,"running"])],[[1,1,"waiting"],...[2,3,4,5,6,7,8].map(id=>[id,id,"running",{up:1,from:1,ms:NOW-id*1000}]),[9,2,"done",{up:1,from:1,end:NOW}]]);
  same(see(seven).cards.map(c=>[c[2].map(r=>+r.split(" ")[0]),c[3]]),[[[8,7,6],4]]);
  // ④ inside a group, and ⑤ a question to another agent: work like any other.
  const group=work(people,[[1,3,"waiting"],[2,4,"running",{up:1,from:3}],[3,10,"running",{up:2,from:4,title:"어느 쪽이 나을까요?"}]]);
  same(see(group).cards,[[1,"1명의 답을 기다려요",["4 0","10 4"],0]]);
  // ⑥ three of the user's, the newest not begun: two cards, the second of one line.
  const three=work(people,[[1,1,"waiting"],[2,7,"running",{up:1,from:1}],[3,23,"running",{up:1,from:1}],[4,3,"running"],[5,1,"queued"]]);
  same(see(three),{cards:[[4,"일하는 중",[],0],[1,"2명의 답을 기다려요",["7 0 보고 있어요","23 0 명령 실행 중"],0]],other:null,rest:1});
  const two=work(people,[[1,1,"waiting"],[2,7,"running",{up:1,from:1}],[3,23,"running",{up:1,from:1}],[5,1,"queued"]]);
  same(see(two).cards,[[1,"2명의 답을 기다려요",["7 0 보고 있어요","23 0 명령 실행 중"],0],[5,"앞의 일이 끝나면 시작해요",[],0]]);
  const full=work(people,[[1,1,"waiting"],[2,7,"running",{up:1,from:1}],[3,23,"running",{up:1,from:1}],[4,3,"waiting"],[5,10,"running",{up:4,from:3}],[6,4,"running",{up:4,from:3}]]);
  same(see(full).cards.map(c=>[c[0],c[2].length,c[3]]),[[4,2,0],[1,1,1]]);
  // One a limit or an error holds up is told of after those at work.
  const stuck=work([[1,"head","waiting"],[2,"a","waiting",{limited:true}],[3,"b","error"],[4,"c","running"],[5,"d","waiting"]],[[1,1,"waiting"],[2,2,"waiting",{up:1,from:1}],[3,3,"waiting",{up:1,from:1}],[4,4,"running",{up:1,from:1}],[5,5,"waiting",{up:1,from:1}]]);
  same(see(stuck).cards[0][2].map(r=>+r.split(" ")[0]),[4,2,3]);
  // ⑦ nobody's request of the user's over it.
  const loose=work(people,[[8,3,"waiting",{from:7}],[9,10,"running",{up:8,from:3}],[10,4,"running",{from:1}]]);
  same(see(loose),{cards:[],other:[[10,4],0],rest:0});
  // ⑧ not all of it came: those at work are counted by the agents.
  const missing=work([...people,[30,"x","running"],[31,"y","running"]],[[1,1,"waiting"],[2,7,"running",{up:1,from:1}]],{more_jobs:9});
  same(see(missing).cards[0][3],5);
  same(see(work(people,[])),{cards:[],other:null,rest:0});same(lib.workNow({nodes:[]},NOW),{cards:[],other:null,rest:0});
});

test("what a request of the user's waits for (4)",()=>{
  const sub=(n,job={},more=[])=>lib.workNow(work([[1,"head","waiting",n],[2,"qa","running"]],[[1,1,"waiting",job],...more]),NOW).cards[0].sub;
  assert.equal(sub({}),"곧 이어서 해요");
  assert.equal(sub({waiting_for_user:true},{},[[2,2,"running",{up:1,from:1}]]),"답을 기다리고 있어요");
  assert.equal(sub({limited:true}),"한도를 다 썼어요. 풀리면 이어서 해요");
  const at=new Date(2026,11,24,23,50).getTime();
  assert.equal(lib.heldWords({limited:true,retry_at_ms:at},at-60000),"한도를 다 썼어요. 오후 11:50에 이어서 해요");
  same([{status:"error"},{status:"error",retry_at_ms:NOW},{status:"running"},null].map(n=>[lib.faceState(n),lib.heldWords(n,NOW)]),[["error","오류로 멈췄어요"],["held","곧 다시 시도해요"],["run",null],[null,null]]);
});

test("every picture that is asked for is there",()=>{
  const names=["parts.js","map.js","flow.js","home.js","chat.js","talk.js","app.js","net.js","lists.js","attach.js"].flatMap(f=>[...read(f).matchAll(/\bicon\("(\w+)"/g)].map(m=>m[1]));
  const have=new Set([...read("parts.js").split("const ICON={")[1].split("};")[0].matchAll(/(\w+):"M/g)].map(m=>m[1]));
  assert.ok(names.length>5);same(names.filter(n=>!have.has(n)),[]);
});

test("a screen drawn again changes only what differs (3.5)",async()=>{
  const p=await openPage({hash:"#/",answer:backend().answer}),box=p.world.box=new FakeElement("div");
  const draw=code=>{vm.runInContext(`show(box,${code})`,p.world);return box.childNodes;};
  const [one,two]=draw(`[h("button",{key:1,class:"a",on:()=>1},"하나"),h("p",{key:2,title:"x"},"둘 ",h("b",null,"셋"))]`);
  const bold=two.childNodes[1];
  const again=draw(`[h("p",{key:2,class:"n"},"둘 ",h("b",null,"넷")),h("i",{key:3},"새것"),h("button",{key:1,class:"a on",on:()=>2},"하나")]`);
  same(again.map(e=>e.textContent),["둘 넷","새것","하나"]);
  assert.equal(again[0],two);assert.equal(again[2],one);assert.equal(two.childNodes[1],bold);
  same([one.className,one.onclick(),two.attrs,two.className],["a on",2,{},"n"]);
  // Another kind of thing in its place is made anew, and words become parts and back.
  assert.notEqual(draw(`h("div",{key:1},"하나")`)[0],one);
  draw(`h("div",{key:1},h("b",null,"둘"),"셋")`);assert.equal(box.textContent,"둘셋");
  draw(`h("div",{key:1},"넷")`);assert.equal(box.textContent,"넷");
  draw(`[null,false,""]`);assert.equal(box.childNodes.length,0);
  // `whole`: made by hand, and again only when its word for it changes.
  p.world.made=0;const whole=k=>draw(`h("div",{key:"w",whole:${k}},()=>{made++;return h("b",null,"m")})`)[0].childNodes[0];
  const kept=whole(1);assert.equal(whole(1),kept);assert.notEqual(whole(2),kept);
});

test("the time is the PC's, and stands still while it can't be reached (3.6)",async()=>{
  const clock={now:NOW},p=await openPage({hash:"#/",answer:backend().answer,clock}),pc=()=>vm.runInContext("pcNow()",p.world)-NOW;
  vm.runInContext("conn.since=null;conn.okAt=Date.now()",p.world);
  assert.equal(pc(),0);
  p.world.when=new Date(NOW-90000).toUTCString();vm.runInContext("noteClock(when);noteClock(null);noteClock('x')",p.world);
  assert.equal(pc(),-90000);
  // A header has whole seconds: that is no other clock.
  p.world.when=new Date(NOW-91000).toUTCString();vm.runInContext("noteClock(when)",p.world);assert.equal(pc(),-90000);
  p.world.box=new FakeElement("div");vm.runInContext("show(box,h('span',{live:()=>tookWords(pcNow())}))",p.world);
  const said=()=>p.world.box.textContent,was=said();
  clock.now+=2*864e5;vm.runInContext("tick()",p.world);assert.notEqual(said(),was);
  vm.runInContext("conn.since=Date.now()",p.world);const stood=pc();clock.now+=60000;assert.equal(pc(),stood);
});

test("one sentence says how the graph is, and one name has its particle (8.9.1)",()=>{
  const at=new Date(2026,11,24,22,24).getTime(),MIN=60000,free={id:1,name:"head",status:"idle"},busy=(id,name)=>({id,name,status:"running"}),bad=(id,name)=>({id,name,status:"error"}),held=(id,name,more)=>({id,name,status:"waiting",limited:true,...more});
  const says=(nodes,o={},b={})=>[...lib.headline({nodes,...b},{news:0,asks:0,last:null,now:at,links:false,...o})],open={jobs:[{id:1,to:1,state:"queued"}]};
  // The one above goes before those under it.
  same(says([busy(3,"docs"),bad(4,"qa")],{asks:1,news:1},{paused:true}),["정해 주실 것이 하나 있어요","docs가 일하고 있어요 · 새 답이 하나 있어요"]);
  same(says([free],{asks:3}),["정해 주실 것이 3개 있어요",""]);
  same(says([free,bad(4,"qa")],{news:2},{paused:true}),["그래프가 멈춰 있어요","새 답이 2개 있어요"]);
  same(says([bad(1,"head"),busy(3,"docs"),busy(4,"qa")],{news:1}),["head가 오류로 멈췄어요","두 명이 일하고 있어요 · 새 답이 하나 있어요"]);
  same(says([bad(1,"head"),bad(4,"qa")]),["2명이 오류로 멈췄어요",""]);
  same(says([free],{news:1}),["다 됐어요","새 답이 하나 있어요"]);
  same(says([busy(3,"docs")],{news:1}),["새 답이 왔어요","docs가 일하고 있어요"]);
  same(says([free],{news:2},open),["새 답이 2개 왔어요",""]);
  same(says([busy(3,"docs"),busy(4,"qa")]),["두 명이 일하고 있어요",""]);
  same(says([busy(3,"docs"),held(5,"back-lead")]),["docs가 일하고 있어요","back-lead는 한도가 풀리면 이어서 해요"]);
  same(says([held(5,"back-lead",{retry_at_ms:at+86*MIN})]),["한도가 풀리면 이어서 해요","오후 11:50쯤"]);
  same(says([held(5,"back-lead")]),["한도가 풀리면 이어서 해요",""]);
  same(says([free],{},open),["곧 이어서 해요",""]);
  same(says([free],{last:at-15*MIN}),["지금은 모두 쉬고 있어요","마지막 일은 15분 전에 끝났어요"]);
  same(says([free]),["무엇을 맡겨 볼까요?","할 일을 적으면 바로 시작해요"]);
  same(says([free],{links:true}),["무엇을 맡겨 볼까요?","할 일을 적으면 이어진 에이전트와 나눠서 해요"]);
  // Nobody archived counts.
  same(says([{...bad(4,"qa"),archived:true}]),["무엇을 맡겨 볼까요?","할 일을 적으면 바로 시작해요"]);
  same(["head","design-lead","김","개발팀","agent-1"].map(n=>[lib.subject(n),lib.topic(n)]),[["head가","head는"],["design-lead가","design-lead는"],["김이","김은"],["개발팀이","개발팀은"],["agent-1이","agent-1은"]]);
});

test("whom the middle of the floor speaks to (8.9.2)",()=>{
  const all=(...ids)=>ids.map(id=>({id,name:"a"+id,status:"idle"})),map=(edges,groups=[])=>({edges,groups});
  assert.equal(lib.talkTo({nodes:all(1,2,3),talk:3},map([[1,2],[1,3]])),3,"spoken to last");
  assert.equal(lib.talkTo({nodes:all(1,2,3),talk:9},map([[2,1],[2,3]])),2,"gone: the middle");
  assert.equal(lib.talkTo({nodes:[...all(1,2),{id:3,name:"x",status:"idle",archived:true}],talk:3},map([[1,2]])),1,"archived");
  assert.equal(lib.talkTo({nodes:all(1,2,3)},map([[3,1],[1,2]])),3,"a line begins with it");
  assert.equal(lib.talkTo({nodes:all(1,2,3)},map([])),1,"joined to nothing");
  assert.equal(lib.talkTo({nodes:all(1,2,3,4)},map([[4,1],[4,2],[4,3]])),4,"not one of the ends");
  assert.equal(lib.talkTo({nodes:all(4,2)},null),2);assert.equal(lib.talkTo({nodes:[]},map([])),null);
  // A group is spoken to through its head.
  assert.equal(lib.talkTo({nodes:all(1,2,3,4,5)},map([[9,1],[9,2]],[{id:9,members:[5,3,4]}])),5);
});

// The invented shop, asked as the page asks: `mark` keeps which answers were read.
async function openShop(state,hash="#/g/g1",local=new Map([["wovi.read",JSON.stringify({g1:{since:0,ids:[536,530]},g2:{since:0,ids:[31]},g3:{since:0,ids:[12]}})]])){
  const shop=new Shop(state),p=await openPage({hash,local,clock:{now:shop.now},answer:async(method,path,body)=>{
    try{return {body:await shop.call(method,path,body)};}catch(e){const no=/ (\d{3}) (\{.*)$/s.exec(e.message);if(!no)throw e;return {status:Number(no[1]),body:JSON.parse(no[2])};}}});
  p.shop=shop;p.page=()=>p.get("page").textContent;p.hash=()=>p.world.location.hash;
  p.push=async(text,where="page")=>{const e=everyOne(p.get(where)).find(e=>e.onclick&&!e.disabled&&e.textContent.includes(text));assert.ok(e,text+" in "+p.get(where).textContent);await e.onclick({target:e,currentTarget:e,preventDefault(){}});await p.settle();await p.settle();};
  await p.look();return p;
}
test("a question is answered from the home, or on its own page, and the next one comes (8.4, 8.6)",async()=>{
  const p=await openShop("many"),sent=()=>p.shop.posts;
  assert.match(p.page(),/정해 주실 것이 3개 있어요/);
  await p.push("지금처럼 가입 먼저");same(sent(),[]);
  p.shop.set(7,{says:"딴 말"});await p.look();
  await p.push("보내기");same(sent().map(x=>[x.graph,x.path,x.body.choice]),[["g1","question/554/answer","지금처럼 가입 먼저"]]);
  assert.match(p.get("toast").textContent,/답을 보냈어요지금처럼 가입 먼저/);
  assert.match(p.page(),/정해 주실 것이 2개 있어요/);assert.doesNotMatch(p.page(),/회원이 아닌 손님도/);
  await goTo(p,"#/g/g2/q/31");await p.push("이주일");await p.push("보내기","bottom");
  same([sent()[1].graph,sent()[1].body.choice,p.hash()],["g2","이주일","#/g/g1/q/565"]);
  // Refused, or lost: said where it was sent from, and what was chosen stays.
  await goTo(p,"#/g/g1/q/566");await p.push("만들지 않기");p.shop.call=async()=>{throw new TypeError("network");};
  await p.push("보내기","bottom");assert.match(p.get("bottom").textContent,/보내지 못했어요. 다시 보내 주세요/);
  assert.ok(everyOne(p.get("page")).some(e=>e.attrs["aria-checked"]==="true"&&e.textContent.includes("만들지 않기")));
});

test("words for a question that was closed meanwhile go to the chat (8.6)",async()=>{
  const p=await openShop("base","#/g/g1/q/554"),text=()=>everyOne(p.get("page")).find(e=>e.tag==="textarea");
  text().value="전화로도 받아요";text().oninput({target:text()});await p.settle();
  p.shop.asks=[];await p.push("보내기","bottom");
  assert.match(p.get("bottom").textContent,/질문이 이미 닫혔어요대화로 보내기/);assert.equal(text().value,"전화로도 받아요");
  await p.push("대화로 보내기","bottom");same([p.hash(),p.get("msg").value],["#/g/g1/a/1","전화로도 받아요"]);
  same(p.shop.posts.filter(x=>!/answer$/.test(x.path)),[]);
});

test("a graph that is gone is left at once, and not gone back to (review 580)",async()=>{
  for(const [phone,local] of [[false,[]],[true,[]],[false,[["wovi.last",'{"graph":"g1","agent":7}']]]]){
    // No more than some answers: a page that goes round and round would never be done.
    let left=200;
    const answer=(method,path)=>{
      if(left--<=0)return new Promise(()=>{});
      if(path==="/api/graphs")return {body:{index:{graphs:[{id:"g2",name:"g2"}],active_graph:"g2"},status:{g2:{}},started_ms:5,inbox_rev:1}};
      if(path.startsWith("/api/g/g1/"))return {status:404,body:{error:"없는 그래프예요"}};
      if(path.includes("/brief"))return {body:{open:true,tag:"t",build:"b1",started_ms:5,name:"g2",paused:false,total_turns:1,max_total_turns:9,questions:0,inbox_rev:1,nodes:[],jobs:[]}};
      return {body:{questions:[],replies:[],groups:[],edges:[],places:[],rev:"m"}};
    };
    const p=await openPage({hash:local.length?"#/":"#/g/g1/a/7",answer,phone,local:new Map(local)});
    for(let i=0;i<4;i++)await p.look();
    assert.ok(p.calls.length<40,`${p.calls.length}`);assert.match(p.world.location.hash,/^#\/g\/g2/);
  }
});

test("an answer of an agent that is no more is no news, and who has a queue is told (review 580)",async()=>{
  const p=await openShop("fresh","#/g/g1",new Map([["wovi.read",JSON.stringify({g1:{since:0,ids:[530,521]},g2:{since:0,ids:[31]},g3:{since:0,ids:[12]}})]]));
  assert.match(p.page(),/다 됐어요/);
  p.shop.people=p.shop.people.filter(n=>n.id!==1);p.shop.talk=20;p.shop.replies.find(r=>r.id===536).name="#1";p.shop.tag++;p.shop.rev++;await p.look();
  assert.doesNotMatch(p.page(),/다 됐어요|새 답/);assert.match(p.page(),/지운 에이전트/);
  await goTo(p,"#/g/g2");assert.equal(everyOne(p.get("topbar")).some(e=>/p-count/.test(e.className)),false);
  const q=await openShop("busy");q.shop.set(20,{queued:2});await q.look();vm.runInContext("openWho()",q.world);
  assert.match(q.get("sheet").textContent,/docs[^A-Z]*대기열 2/);
});

test("an answer that may have arrived isn't sent again as words (review 580)",async()=>{
  const p=await openShop("base","#/g/g1/q/554"),call=p.shop.call.bind(p.shop),text=()=>everyOne(p.get("page")).find(e=>e.tag==="textarea");
  text().value="전화로도 받아요";text().oninput({target:text()});
  p.shop.call=async(m,u,b)=>{const a=await call(m,u,b);if(m==="POST")throw new TypeError("network");return a;};
  await p.push("보내기","bottom");p.shop.call=call;await p.look();
  assert.match(p.get("bottom").textContent,/답이 이미 전해졌을 수 있어요대화 보기/);
  // Something else was written since: those words did not go.
  text().value="아니면 문자로";text().oninput({target:text()});await p.settle();assert.match(p.get("bottom").textContent,/이미 닫혔어요대화로 보내기/);
  await p.push("대화로 보내기","bottom");same([p.hash(),p.get("msg").value],["#/g/g1/a/1","아니면 문자로"]);
});

test("a finger that lets go of what was taken off the page is off (review 580)",async()=>{
  const p=await openShop("busy","#/g/g1/a/7"),line=p.world.document.createElement("div"),told={};
  line.addEventListener=(kind,f)=>{told[kind]=f;};
  await p.hear("touchstart",{type:"touchstart",target:line,touches:[1]});assert.equal(vm.runInContext("finger.on",p.world),true);
  told.touchend({type:"touchend",target:line,touches:[]});assert.equal(vm.runInContext("finger.on",p.world),false);
});

test("what stops something asks first, in a sheet (8.8)",async()=>{
  const p=await openShop("busy","#/g/g1/a/7"),paths=()=>p.shop.posts.map(x=>x.path);
  vm.runInContext("stopAgent(nodeOf(7))",p.world);await p.settle();
  assert.match(p.get("sheet").textContent,/design-lead의 일을 중지할까요\?/);same(paths(),[]);
  await p.push("계속하기","sheet");same(paths(),[]);
  vm.runInContext("stopAgent(nodeOf(7))",p.world);await p.settle();await p.push("중지","sheet");same(paths(),["node/7/stop"]);
});

test("an answer read is no news, also for a page opened later (8.3)",async()=>{
  const old=new Shop("fresh").replies.filter(r=>r.graph==="g1"&&r.id!==536).map(r=>r.id),read={g1:{since:0,ids:old},g2:{since:0,ids:[31]},g3:{since:0,ids:[12]}},local=new Map([["wovi.read",JSON.stringify(read)]]),p=await openShop("fresh","#/g/g1",local);
  assert.match(p.page(),/^다 됐어요새 답이 하나 있어요/);
  // One that never saw this graph has none.
  const q=await openShop("fresh","#/g/g1",new Map());assert.match(q.page(),/^지금은 모두 쉬고 있어요/);
  local.set("wovi.read",JSON.stringify({...read,g1:{since:0,ids:[...old,536]}}));await p.look();assert.match(p.page(),/^지금은 모두 쉬고 있어요/,"read in another tab");
});

// A browser's `IndexedDB`, as much of it as the photos use: `kept` is its one store, by key.
// `kept.stuck`: a promise that whatever is asked of it waits for.
function photoStore(kept=new Map()){
  const later=f=>{Promise.resolve(kept.stuck).then(f);},key=k=>JSON.stringify([...k]);
  return {kept,open(){
    const ask={result:{createObjectStore(){},close(){},transaction(){
      const t={open:0};
      const doing=f=>{const q={};t.open++;later(()=>{q.result=f();if(q.onsuccess)q.onsuccess();if(!--t.open)t.oncomplete();});return q;};
      t.objectStore=()=>({getAll:()=>doing(()=>[...kept.values()]),put:p=>doing(()=>{kept.set(key(["device","graph","agent","request","at"].map(k=>p[k])),{...p});}),delete:k=>doing(()=>{kept.delete(key(k));}),clear:()=>doing(()=>{kept.clear();})});
      return t;
    }}};
    later(()=>ask.onsuccess());return ask;
  }};
}
const JPEG="data:image/jpeg;base64,/9j/AAAA";
// A phone that can make small pictures, with a store of its own. `drawn`: what went over the canvas.
async function photoPhone(b,store=photoStore(),more={}){
  const drawn=[],p=await openPhone(b,{...inChat,...more,more:{...(store?{indexedDB:store}:{}),createImageBitmap:async f=>{if(f.name.includes("broken"))throw new Error("broken");return {width:960,height:640,close(){}};}}});
  const make=p.world.document.createElement;
  p.world.document.createElement=t=>{const e=make(t);if(t==="canvas")Object.assign(e,{getContext:()=>({fillRect(...a){drawn.push([this.fillStyle,...a]);},drawImage(_,...a){drawn.push(a);}}),toDataURL:()=>p.made||JPEG,toBlob:f=>f(null)});return e;};
  return Object.assign(p,{drawn,kept:()=>[...store.kept.values()].map(x=>[x.request,x.at,x.name])});
}
const sentLine=(req_id,names,more={})=>({seq:3,kind:"UserIn",req_id,text:"보세요\n\n"+names.map((n,i)=>`${/\.(jpg|png)$/.test(n)?"!":""}[1766600000000-${i}-${n}](<file:///home/me/.ai-graph-attachments/2025-12/1766600000000-${i}-${encodeURIComponent(n)}>)`).join("\n"),...more});
const photosIn=(p,line,agent=7)=>{p.world.asked=line;const box=vm.runInContext(`photosOf("g1",${agent},asked)`,p.world);return box&&{names:[...box.names],count:box.childNodes.length};};

test("a photo sent is kept for the request it became, and for no other (9.5)",async()=>{
  const b=uploading({status:"running",node:{steer:"ready",working_on:3}}),chat=b.answer;
  b.answer=async(...a)=>{const r=await chat(...a);if(r.body&&r.body.node)Object.assign(r.body.node,{steer:"ready",working_on:3});return r;};
  const p=await photoPhone(b),send=async(name,after,how)=>{b.after=after;await attach(p,file(name,3,"image/jpeg"));await p.write("보세요");if(how)await vm.runInContext(`send("${how}")`,p.world);else await p.press("send");await still(p);};
  await send("a.jpg",()=>({body:{ok:true,request_id:40,queued:false,answered:[]}}));same(p.kept(),[[40,0,"a.jpg"]]);
  // Into the request that is being worked on: that one's number is not of this message.
  await send("b.jpg",()=>({body:{joined:3}}),"steer");same(p.kept(),[[40,0,"a.jpg"]]);
  // The answer of a question has the question's number.
  await send("c.jpg",()=>({body:{ok:true,request_id:31,queued:false,answered:[31]}}));same(p.kept(),[[40,0,"a.jpg"]]);
  // Too late for the work, so it became a request.
  await send("d.jpg",()=>({body:{queued:41}}),"steer");same(p.kept(),[[40,0,"a.jpg"],[41,0,"d.jpg"]]);
  assert.equal(b.sent.length,4);
  // White, and then the photo, no longer than 480.
  same(p.drawn.slice(-2),[["#fff",0,0,480,320],[0,0,480,320]]);
});

test("photos stand over their own message only, and only if all of it agrees (9.5)",async()=>{
  const b=uploading(),p=await photoPhone(b);
  b.after=()=>({body:{ok:true,request_id:40,answered:[]}});
  // The PC writes the pictures first; one that this browser can't draw stays a name.
  await attach(p,file("표.csv"),file("a.jpg"),file("broken.png"),file("b:1.jpg"));await p.press("send");await still(p);
  same(p.kept(),[[40,0,"a.jpg"],[40,2,"b_1.jpg"]]);
  const names=["a.jpg","broken.png","b_1.jpg","표.csv"];
  same(photosIn(p,sentLine(40,names)),{names:["a.jpg","b_1.jpg"],count:2});
  for(const [why,line,agent] of [["another order",sentLine(40,["b_1.jpg","broken.png","a.jpg","표.csv"])],["another name",sentLine(40,["a.jpg","broken.png","c.jpg","표.csv"])],["words added to it",sentLine(40,names,{joined:true})],["another request",sentLine(41,names)],["another agent",sentLine(40,names),8],["no attachment",sentLine(40,[])],["not said by the user",{...sentLine(40,names),kind:"PeerOut"}]])assert.equal(photosIn(p,line,agent),null,why);
  // Two of one name, and only one is seen: the other has to be told.
  b.after=()=>({body:{ok:true,request_id:42,answered:[]}});
  const real=p.world.createImageBitmap;let n=0;await attach(p,file("image.jpg"),file("image.jpg"));p.world.createImageBitmap=async f=>{if(n++)throw new Error("broken");return real(f);};
  await p.press("send");await still(p);same(photosIn(p,sentLine(42,["image.jpg","image.jpg"])),{names:[],count:1});
  // Another page reads them, a moment later. What isn't what this page makes is no picture.
  const store=photoStore(new Map(p.world.indexedDB.kept)),q=await photoPhone(b,store,{local:p.local});
  for(const [k,x] of store.kept)if(x.request===42)store.kept.set(k,{...x,data:"data:image/svg+xml;base64,AAAA"});
  assert.equal(photosIn(q,sentLine(40,names)),null);await q.settle();same(photosIn(q,sentLine(40,names)),{names:["a.jpg","b_1.jpg"],count:2});
  assert.equal(photosIn(q,sentLine(42,["image.jpg","image.jpg"])),null);
  const box=vm.runInContext("photosOf('g1',7,asked)",Object.assign(q.world,{asked:sentLine(40,names)}));same([box.childNodes[0].childNodes[0].attrs.src,box===vm.runInContext("photosOf('g1',7,asked)",q.world)],[JPEG,true]);
});

test("which photos have to go: 200, 10 MB, 30 days, another device's (9.5)",async()=>{
  const {world}=await openPhone(phonePort()),DAY=864e5,now=1e12,all=(n,more={})=>Array.from({length:n},(_,i)=>({device:"d",request:i,at:0,ms:now-i,data:JPEG,...more})),gone=some=>vm.runInContext("staleThumbs",world)(some,"d",now).map(p=>p.request);
  same([gone(all(200)),gone(all(201)),gone(all(203).reverse())],[[],[200],[200,201,202]]);
  const mb=JPEG.slice(0,23)+"A".repeat(1024*1024-23);
  same([gone(all(10,{data:mb})),gone(all(12,{data:mb}))],[[],[10,11]]);
  same(gone([{ms:now-30*DAY+1},{ms:now-30*DAY},{ms:now,device:"e"},{ms:now,data:"data:image/png;base64,AAAA"},{}].map((x,i)=>({device:"d",request:i,at:0,ms:now,data:JPEG,...x}))).sort(),[1,2,3]);
});

test("photos are gone with the device they were sent from, and are never in the way (9.5)",async()=>{
  const send=async(p,b,id)=>{b.after=()=>({body:{ok:true,request_id:id,answered:[]}});await attach(p,file("a.jpg",3,"image/jpeg"));await p.press("send");await still(p);};
  const b=uploading(),store=photoStore(),p=await photoPhone(b,store);
  await send(p,b,40);assert.equal(store.kept.size,1);
  // The same phone, opened again; 30 days later; and as another device.
  await photoPhone(b,store,{local:p.local});assert.equal(store.kept.size,1);
  const copy=photoStore(new Map(store.kept));await photoPhone(b,copy,{local:p.local,clock:{now:1e12+30*864e5}});assert.equal(copy.kept.size,0);
  const other=photoStore(new Map(store.kept));await photoPhone(b,other,{local:new Map([["wovi.device",JSON.stringify({id:"fedcba9876543210",token:"cd".repeat(32)})]])});assert.equal(other.kept.size,0);
  const none=photoStore(new Map(store.kept));await photoPhone(b,none,{local:new Map()});assert.equal(none.kept.size,0);
  // Refused by the PC.
  assert.ok(photosIn(p,sentLine(40,["a.jpg"])));delete b.devices[DEVICE.id];await p.look();await still(p);
  same([store.kept.size,photosIn(p,sentLine(40,["a.jpg"]))],[0,null]);
  // Disconnected in another tab, while the photo was being put away: it is taken back.
  const c=uploading(),slow=photoStore(),q=await photoPhone(c,slow);let go;slow.kept.stuck=new Promise(r=>{go=r;});
  await send(q,c,40);q.local.clear();delete slow.kept.stuck;const put=slow.kept.set;let puts=0;slow.kept.set=function(...a){puts++;return put.apply(this,a);};go();await still(q);same([puts,slow.kept.size],[1,0]);
  // No store, one that throws, and one that refuses: sent all the same, and nothing said.
  for(const bad of [null,{open(){throw new Error("no");}},{open(){const ask={};Promise.resolve().then(()=>ask.onerror());return ask;}}]){
    const d=uploading(),r=await photoPhone(d,bad);await send(r,d,40);
    same([d.sent.length,chipsOf(r),r.get("sendFail").textContent,r.get("toast").textContent,photosIn(r,sentLine(40,["a.jpg"]))],[1,[],"","",null]);
  }
});

// ── the chat by its requests (phone screens spec 9.1, 9.7) ──
// A log in short: [kind, turn, turn_req, req_id, more]; its groups as `번호 [parts]`.
const talk=(rows,o={})=>{
  const entries=rows.map(([kind,turn_id,turn_req,req_id,more={}],i)=>({seq:i+1,kind,text:kind+(i+1),ms:NOW+i,...(turn_id!=null?{turn_id}:{}),...(turn_req!=null?{turn_req}:{}),...(req_id!=null?{req_id}:{}),...more}));
  const groups=lib.talkGroups(entries,{open:new Set(o.open||[]),alone:o.alone??null,running:!!o.running,now:o.now??null,waits:!!o.waits});
  return groups.map(g=>`${g.request}${g.open?" open":""}: ${g.parts.map(p=>p.type==="between"?`(${p.lines.map(e=>e.seq).join(" ")})`:`${p.type}${p.entry.seq}`+(p.ended?` [${p.ended}]`:"")+(p.notes&&p.notes.length?` +${p.notes.map(e=>e.seq)}`:"")+(p.folds&&p.folds.length?` /${p.folds.map(e=>e.seq)}`:"")).join(" ")}`);
};
const END={text:"턴 종료 · Opus 5.6"},SENT=(into,to="user")=>({text:`→ ${to} (req 1): 답`,peer:to,folded_into:into,fold_kind:"delivered"});
test("a chat goes by its requests: the words, what was done meanwhile, the answer (9.7.1)",()=>{
  // Nothing in between, and several.
  same(talk([["UserIn",1,1,1],["Assistant",1],["System",1,1,null,END],["ReplyOut",1,1,1,SENT(2)]]),["1: user1 answer2 [Opus 5.6]"]);
  same(talk([["UserIn",1,1,1],["Assistant",1],["Tool",1],["ToolResult",1],["Assistant",1],["Tool",1],["Assistant",1],["System",1,1,null,END],["ReplyOut",1,1,1,SENT(7)]]),["1: user1 (2 3 4 5 6) answer7 [Opus 5.6]"]);
  // An error stands between, and is told once though the request ends with the same words.
  same(talk([["UserIn",1,1,1],["Assistant",1],["Error",1,null,null,{text:"연결이 끊겼어요"}],["Tool",2,1],["Assistant",2],["ReplyOut",2,1,1,SENT(5)]]),["1: user1 (2) error3 (4) answer5"]);
  same(talk([["UserIn",1,1,1],["Tool",1],["Error",1,null,null,{text:"너무 길어요"}],["Error",1,1,1,{text:"→ user (req 1): [system_error] 너무 길어요",peer:"user"}]]),["1: user1 (2) error3"]);
  // Two requests at a time: the turn that reads an answer is the request's, whatever number its lines have. The one that is open comes last.
  const two=[["UserIn",1,1,1],["SendOut",1,null,7,{peer:"qa"}],["Assistant",1],["System",1,1,null,END],["UserIn",2,2,2],["Assistant",2],["ReplyOut",2,2,2,SENT(6)],["ReplyIn",3,1,7,{peer:"qa"}],["Tool",3]];
  same(talk(two,{open:[1]}),["2: user5 answer6","1 open: user1 (2 4 8 9) words3"]);
  same(talk([...two,["Assistant",3],["ReplyOut",3,1,1,SENT(10)]]),["2: user5 answer6","1: user1 (2 3 4 8 9) answer10"]);
  same(talk(two.slice(0,5),{open:[1,2]}),["1 open: user1 (2 4) words3","2 open: user5"],"in the order they were asked");
  // Words added while it worked, and the answer of a question, are the user's too.
  same(talk([["UserIn",1,1,1],["Tool",1],["UserIn",2,1,null,{joined:true}],["Assistant",2],["ReplyOut",2,1,1,SENT(4)]]),["1: user1 (2) user3 answer4"]);
  const asked=lib.talkGroups([[1,"UserIn","해 줘",{req_id:1}],[2,"SendOut","→ 사용자 (req 5): 바꿀까요?",{peer:"사용자",req_id:5}],[3,"ReplyIn","← 사용자 답장 (req 5): 네",{peer:"사용자",req_id:5}]].map(([seq,kind,text,x])=>({seq,kind,text,turn_id:1,turn_req:1,...x})),{open:new Set([1])})[0].parts.at(-1);
  same([asked.type,asked.text,asked.asked],["user","네","바꿀까요?"]);
  // Over without an answer: stopped before it said anything, or at work after it did.
  same(talk([["UserIn",1,1,1],["Tool",1],["System",1,1,null,{text:"■ 중지됨"}]]),["1: user1 (2) stop3"]);
  same(talk([["UserIn",1,1,1],["Assistant",1],["Tool",1]]),["1: user1 (2 3)"]);
  same(talk([["UserIn",1,1,1]]),["1: user1"]);
  // Said again after the answer was sent: under it (`folded_into`); the same words, not at all.
  same(talk([["RequestIn",1,1,1,{peer:"lead"}],["ReplyOut",1,1,1,{peer:"lead"}],["Assistant",1,null,null,{folded_into:2,fold_kind:"closing"}]]),["1: given1 answer2 /3"]);
  same(talk([["RequestIn",1,1,1,{peer:"lead"}],["ReplyOut",1,1,1,{peer:"lead"}],["Assistant",1,null,null,{folded_into:2,fold_kind:"same"}]]),["1: given1 answer2"]);
  // Work given after all was answered comes back in a turn of its own.
  same(talk([["UserIn",1,1,1],["Assistant",1],["ReplyOut",1,1,1,SENT(2)],["ReplyIn",2,1,7,{peer:"qa"}],["Assistant",2]]),["1: user1 answer2","null: (4) answer5"]);
  // Its beginning isn't here, and a log from before turns had their requests.
  same(talk([["Tool",1],["Assistant",1],["System",1,1,null,END],["ReplyOut",1,1,1,SENT(2)]]),["1: (1) answer2 [Opus 5.6]"]);
  same(talk([["UserIn"],["Tool"],["Assistant"],["UserIn"],["Assistant"]]),["null: user1 (2) answer3","null: user4 answer5"]);
  same(talk([["UserIn"],["Tool"],["Assistant"]],{running:true}),["null open: user1 (2) words3"]);
  // The turn that runs, when the line that says whose it is isn't here either: the PC says. The one before is not that one's.
  const mid=[["Assistant",3],["Tool",4],["Assistant",4]];
  same(talk(mid,{open:[1]}),["null: (1 2) answer3"]);
  same(talk(mid,{open:[1],now:{from:2,request:1}}),["null: answer1","1 open: (2) words3"]);
  // It waits, and nobody said for what: for the last that wasn't answered.
  const held=[["UserIn",1,1,1],["Assistant",1],["ReplyOut",1,1,1,SENT(2)],["RequestIn",2,2,2,{peer:"lead"}],["Assistant",2]];
  same(talk(held),["1: user1 answer2","2: given4 answer5"]);same(talk(held,{waits:true}),["1: user1 answer2","2 open: given4 words5"]);
  same(talk([["UserIn",1,1,1],["Tool",1],["System",1,1,null,{text:"■ 중지됨"}]],{waits:true})[0],"1: user1 (2) stop3","not for one that was stopped");
  // By itself at it, its last words are told beside its face.
  same(talk([["UserIn",1,1,1],["Tool",1],["Assistant",1]],{open:[1],alone:1}),["1 open: user1 (2 3)"]);
  // A waiting message that was changed, and what the app noted beside an answer.
  same(talk([["UserIn",null,null,1],["UserIn",1,1,1],["System",1],["Assistant",1]]),["1: user2 answer4 +3"]);
});

test("the words of a chat: what was done meanwhile, the first sentence, the days (9.1)",()=>{
  const words=kinds=>lib.betweenWords(lib.talkGroups([{seq:0,kind:"UserIn",text:"x",turn_id:1},...kinds.map((kind,i)=>({seq:i+1,kind,text:"x",turn_id:1}))],{open:new Set(),running:false})[0].parts.at(-1));
  same([["Assistant","Tool","ToolResult","Tool"],["Tool"],["Assistant","SendOut"],["SendOut","ReplyIn"],["Thinking","System"]].map(words),["그 사이에 한 말 1개 · 작업 2단계","작업 1단계","그 사이에 한 말 1개","주고받은 말 2개","생각 1번"]);
  same(["다 됐어요.","다 됐어요","1.8.0을 내보냈어요!","됐어요. 이제 봐 주세요.","두 줄\n이에요","가".repeat(60),"가".repeat(61),""," "].map(t=>lib.oneSentence(t)),[true,true,true,false,false,true,false,false,false]);
  const now=new Date(2026,11,25,9,0).getTime();
  same([now,now-864e5,now-2*864e5].map(ms=>lib.daySaid(ms,now)),["오늘","어제","12월 23일"]);
  same(["head","qa-lead","김"].map(n=>lib.withWords(n)),["head와","qa-lead와","김과"]);
  same([lib.shortTitle("\n## 화면 고치기\n본문"),lib.shortTitle("- 하나"),lib.shortTitle("")],["화면 고치기","하나","맡긴 일"]);
});

test("a chat on the phone: its groups, what goes on, and only what differs is made anew (9.1, 9.2)",async()=>{
  const p=await openShop("busy","#/g/g1/a/1"),box=p.get("log"),said=()=>box.childNodes.map(e=>e.textContent),has=t=>said().find(x=>x.includes(t));
  assert.match(said()[0],/^(오늘|어제|\d+월 \d+일)$/);
  assert.ok(has("head와 7명이 3시간 9분 동안 했어요"));assert.ok(has("그 사이에 한 말 2개 · 작업 12단계"));
  // Only what it gave itself; who is at it further down is told in its row.
  const card=has("4명의 답을 기다려요");assert.match(card,/^4명의 답을 기다려요시작한 지 13분DSdesign-lead · 12분/);assert.match(card,/dev-lead · 9분결제 화면 구현하기[^가-힣]*qa-test 외 2명이 하는 중/);assert.doesNotMatch(card,/dev-core ·/);assert.match(card,/끝난 일 5개$/);
  const was=[...box.childNodes];p.shop.set(7,{says:"새로 한 말"});await p.look();
  assert.ok(box.childNodes.every((e,i)=>e===was[i]));assert.ok(has("새로 한 말"));
  await p.push("그 사이에 한 말 2개","log");assert.ok(has("규칙이 나와서 화면을 만들기 시작해요"));assert.equal(box.childNodes.filter((e,i)=>e!==was[i]).length,1);
  // One step further down, and back by the browser.
  await p.push("결제 화면을 두 단계로","log");assert.equal(p.hash(),"#/g/g1/a/7");
  assert.ok(has("head가 맡긴 일"));assert.match(has("12분 · 6단계"),/^DS새로 한 말12분 · 6단계 · 파일 고치는 중중지$/);
  p.world.history.back();await p.settle();await p.settle();
  assert.equal(p.hash(),"#/g/g1/a/1");assert.ok(has("규칙이 나와서 화면을 만들기 시작해요"),"as it was left");
  // All of it at once, from the sheet of its name.
  await p.push("head","topbar");await p.push("접힌 줄 모두 펼치기","sheet");await p.settle();assert.ok(has("지금 결제 화면부터 볼게요."));
});

test("a long turn, the days, the beads and what is being written (review 592)",async()=>{
  const p=await openShop("deep","#/g/g1/a/1"),box=p.get("log"),said=()=>box.childNodes.map(e=>e.textContent),has=(t,q=p)=>q.get("log").childNodes.map(e=>e.textContent).find(x=>x.includes(t));
  // More of it than the log here: who is at it, with the way to stop it, and no number that is too small.
  assert.match(has("40분"),/40분 · 50단계 넘게 · 명령 실행 중중지$/);
  p.shop.finish(1,553,"다 했어요.");await p.look();assert.ok(!said().some(t=>/중지$/.test(t)));assert.match(said().at(-1),/^다 했어요\./);
  // Folded or not, the threads keep their beads.
  const q=await openShop("busy","#/g/g1/a/1"),beads=()=>everyOne(q.get("log")).filter(e=>/p-bead/.test(e.className)).length,n=beads();assert.ok(n>0);
  for(let i=0;i<4;i++){await q.push("그 사이에 한 말","log");assert.equal(beads(),n);}
  // Asked days ago and still open: under what was answered today, with its day beside the time.
  const line=q.shop.logOf("g1",1).find(e=>e.req_id===553&&e.kind==="UserIn");line.ms-=3*864e5;const d=await openPageAgain(q);
  assert.equal(d.filter(t=>/^(오늘|어제|\d+월 \d+일)$/.test(t)).length,new Set(d.filter(t=>/^(오늘|어제|\d+월 \d+일)$/.test(t))).size);
  assert.ok(d.some(t=>/장바구니에서 결제까지.*\d+월 \d+일 (오전|오후)/.test(t)));
  // A new and short draft isn't the end of the one before; a long one goes on from its beginning.
  const whole=t=>vm.runInContext(`wholeDraft(${JSON.stringify(t)})`,p.world),long=Array.from({length:900},(_,i)=>i+"번 ").join("");
  whole("먼저 화면을 볼게요. 네, 알겠어요");assert.equal(whole("네"),"네");whole(null);
  whole(long.slice(0,2500));assert.equal(whole(long.slice(1000,3000)),long.slice(0,3000));
});
async function openPageAgain(q){vm.runInContext("log=emptyLog();leftChats.clear();kick()",q.world);await q.settle();await q.look();return q.get("log").childNodes.map(e=>e.textContent);}
test("a flowchart in what is being written, and what of it stays as it is (12.4)",async()=>{
  const p=await openShop("busy","#/g/g1/a/1"),draft=()=>p.get("log").childNodes.find(e=>/p-draft/.test(e.className)),body=()=>draft().firstChild.childNodes;
  p.shop.set(1,{status:"running"});p.shop.jobs=p.shop.jobs.filter(j=>j.id===553).map(j=>({...j,state:"running"}));
  const write=async t=>{p.shop.drafts[1]=t;p.shop.tag++;await p.look();return body().map(e=>e.textContent);};
  // Of which kind it is isn't known yet, nor is it whole.
  for(const t of ["```mermaid\nseq","```mermaid\nflowchart TD\n a"])same(await write("먼저요.\n\n"+t),["먼저요.","순서도를 쓰는 중…"]);
  assert.match((await write("먼저요.\n\n```mermaid\nsequenceDiagram\n A"))[1],/^mermaid복사sequenceDiagram/);
  const whole="먼저요.\n\n```mermaid\nflowchart TD\n a\n```\n\n";assert.match((await write(whole+"그다음"))[1],/^순서도 · 2줄/);
  // More of it: only the last is another.
  const was=[...body()],box=draft();await write(whole+"그다음은 표\n\n| 가 | 나 |\n|---|---|\n| 1 | 2 |");
  same(body().map((e,i)=>e===was[i]),[true,true,false,false]);assert.equal(draft(),box);assert.equal(body()[3].textContent,"표를 그리는 중…");
  // Another text altogether.
  same(await write("다시 쓸게요."),["다시 쓸게요."]);
});

test("one sheet after the other: the history is where it was, however fast (3.4)",async()=>{
  const p=await openShop("busy","#/g/g1"),run=s=>vm.runInContext(s,p.world),at=()=>[p.hash(),run("history.now"),run("sheet.render!==null"),run("sheet.stepping")];
  await run("openAgent('g1',1)");await p.settle();const was=at();run("var over=[],put=n=>openSheet(n,()=>[],()=>over.push(n))");
  const rest=async()=>{await p.settle();await p.settle();};
  run("put('a')");same(at(),[was[0],was[1]+1,true,false]);p.world.history.back();await rest();same(at(),was);
  run("put('b');closeSheet()");await rest();same(at(),was);
  // Before the step back is done: it has a step of its own, and closed at once none is left.
  run("put('c');closeSheet();put('d')");await rest();same(at(),[was[0],was[1]+1,true,false]);run("closeSheet()");await rest();same(at(),was);
  run("put('e');closeSheet();put('f');closeSheet()");await rest();same(at(),was);same(run("over"),["a","b","c","d","e","f"]);
  // The address of another place while one is open, and back from there over its step.
  run("put('g');location.hash='#/g/g1/a/7';history.pushState(null,'')");await p.hear("popstate");same([run("S.route.agent"),run("sheet.render")],[7,null]);
  p.world.history.back();await rest();await rest();same([at(),run("S.route.agent")],[was,1]);
  p.world.history.back();await rest();same([p.hash(),run("S.route.agent")],["#/g/g1",null]);
});

test("what was just sent stands there at once, and the box is as before if it doesn't go (9.2)",async()=>{
  const p=await openShop("quiet","#/g/g1/a/1"),last=()=>p.get("log").childNodes.at(-1).textContent;
  let go=null;const call=p.shop.call.bind(p.shop);p.shop.call=async(m,path,b)=>{if(m==="POST")await new Promise(r=>go=r);return call(m,path,b);};
  await p.write("배송비도 보여 줘");p.get("send").onclick();await p.settle();
  assert.match(last(),/^배송비도 보여 줘(전체 보기 ▾)?보내는 중…$/);assert.equal(p.get("msg").classList.contains("p-gone"),true);assert.equal(p.get("msg").value,"배송비도 보여 줘");
  go();await p.settle();await p.settle();assert.match(last(),/^배송비도 보여 줘(전체 보기 ▾)?오(전|후) \d+:\d\d$/);
  same([p.get("msg").value,p.get("msg").classList.contains("p-gone"),p.get("log").childNodes.filter(e=>e.textContent.startsWith("배송비도")).length],["",false,1]);
  p.shop.call=async()=>{throw new TypeError("network");};
  await p.write("이것도");await p.press("send");
  same([p.get("msg").value,p.get("msg").classList.contains("p-gone"),p.get("log").childNodes.some(e=>e.textContent.startsWith("이것도"))],["이것도",false,false]);
  assert.match(p.get("sendFail").textContent,/보내지 못했어요/);
});

test("an answer that isn't in the log is shown by itself, or why not (9.3)",async()=>{
  const p=await openShop("distant","#/g/g1/a/1?r=300"),said=()=>p.get("log").textContent;
  assert.match(said(),/환불은 며칠 걸려\?.*환불은 사흘 안에 돼요\..*지금 대화 보기$/);
  same(p.shop.log.filter(c=>/before=/.test(c.url)).length,5);
  await p.push("지금 대화 보기","log");assert.match(said(),/^이전 내용 보기/);
  const q=await openShop("distant","#/g/g1/a/1?r=299");assert.equal(q.get("log").textContent,"정리된 답이라 볼 수 없어요지금 대화 보기");
  // One put away has no box to write in.
  const r=await openShop("quiet","#/g/g1/a/20");same([r.get("composer").hidden,r.get("putAway").hidden],[false,true]);
  r.shop.set(20,{archived:true});await r.look();same([r.get("composer").hidden,r.get("putAway").hidden],[true,false]);
});

test("the phone's style is for the phone's sizes only, and no two files name the same (3.7.5)",()=>{
  const css=read("phone.css").replace(/\/\*[^]*?\*\//g,"").trim(),query="@media (max-width:760px),(max-height:500px){";
  assert.ok(css.startsWith(query));
  let depth=0,ends=[];[...css].forEach((c,i)=>{if(c==="{")depth++;else if(c==="}"&&--depth===0)ends.push(i);});
  same(ends,[css.length-1]);
  const names=FILES.flatMap(f=>[...read(f).matchAll(/^(?:async )?(?:function|const|let|class) (\w+)/gm)].map(m=>m[1]));
  same(names.filter((n,i)=>names.indexOf(n)!==i),[]);
});

let failed=0;
for(const [name,run] of tests){
  if(process.argv[2]&&!name.includes(process.argv[2]))continue;
  try{await run();console.log("ok   "+name);}
  catch(e){failed++;console.log("FAIL "+name+"\n"+(e.stack||e));}
}
process.exit(failed?1:0);
