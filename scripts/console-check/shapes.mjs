// The shapes of graph that docs/phone-screens-spec.md 10.5 names, all of them invented: what the
// picture of a graph is measured with, by `src/remote/console/test.mjs` and `graph.mjs`.
const NAMES="총무 기획 디자인 개발 검토 번역 자료 상담 배송 회계 사진 광고 창고 출고 반품 품질 교육 지원".split(" ");
const around=(i,n)=>[300+260*Math.cos(i*2*Math.PI/n),300+260*Math.sin(i*2*Math.PI/n)];
function shape(n,edges,groups=[],seat=i=>around(i,n)){
  const inside=new Set(groups.flatMap(g=>g.members)),ids=Array.from({length:n},(_,i)=>i+1);
  return {n,map:{rev:"m1",groups,edges,places:[...ids.filter(id=>!inside.has(id)).map(id=>[id,...seat(id-1)]),...groups.map(g=>[g.id,...seat(g.members[0]-1)])]}};
}
const upTo=(n,f)=>Array.from({length:n},(_,i)=>f(i+1));
const star=n=>shape(n,upTo(n-1,i=>[1,i+1]),[],i=>i?around(i,n-1):[300,300]);
const ring=n=>shape(n,upTo(n,i=>[i,i%n+1]));
const line=n=>shape(n,upTo(n-1,i=>[i,i+1]),[],i=>[i*200,100]);
const long=s=>({...s,long:true});
const TREE=[[300,0],[150,100],[450,100],[80,200],[220,200],[380,200],[520,200],[80,300],[220,300],[520,300]];
// name → [the shape, at 390, at 320]: what it is laid out as, and how high.
export const SHAPES={
  "01-한-명":[shape(1,[]),"one 168","one 168"],
  "02-두-명":[shape(2,[[1,2]]),"star 200","star 200"],
  "03-세-명":[shape(3,[[1,2],[1,3],[2,3]]),"star 200","star 200"],
  "04-연결-없음":[shape(6,[]),"none 0","none 0"],
  "05-고리-다섯":[ring(5),"ring 340","ring 340"],
  "06-고리-여덟":[ring(8),"ring 460","ring 460"],
  "07-한-줄-셋":[line(3),"star 200","star 200"],
  "08-한-줄-여섯":[line(6),"rows 630","rows 630"],
  "09-둘레-아홉":[star(10),"star 460","rows 414"],
  "10-둘레-열둘":[star(13),"rows 414","rows 522"],
  "11-둘레-열일곱":[star(18),"rows 630","rows 738"],
  "12-가운데가-그룹":[shape(9,[[20,4],[20,21],[20,22],[21,22]],[{id:20,name:"본부",members:[1,2,3]},{id:21,name:"개발팀",members:[5,6]},{id:22,name:"검토팀",members:[7,8,9]}]),"star 340","star 340"],
  "13-두-덩어리":[shape(8,[[1,2],[1,3],[1,4],[1,5],[6,7]]),"star 340","star 340"],
  "14-나무-세-단계":[shape(10,[[1,2],[1,3],[2,4],[2,5],[3,6],[3,7],[4,8],[5,9],[7,10]],[],i=>TREE[i]),"rows 414","rows 522"],
  "15-모두-이어짐":[shape(6,upTo(6,a=>upTo(6,b=>[a,b])).flat().filter(([a,b])=>a<b)),"star 340","star 340"],
  "16-긴-이름-여덟":[long(ring(8)),"ring 460","rows 537"],
  "17-긴-이름-아홉":[long(star(10)),"rows 429","rows 429"],
};
export const nameIn=(s,id)=>s.long?`checkout-${["planner","reviewer","developer"][(id-1)%3]}-${id}`:NAMES[(id-1)%18]+(id>18?id:"");
export const peopleOf=s=>upTo(s.n,id=>({id,name:nameIn(s,id),runtime_label:"Claude",status:"idle",archived:false,queued:0,turns:1,last:"맡은 일을 마쳤어요."}));
