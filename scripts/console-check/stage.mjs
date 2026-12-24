// The phones' page in front of a `Shop`: a real browser on invented answers, with no backend.
import {createHash} from "node:crypto";
import {FakePort} from "./phoneport.mjs";
import {Shop} from "./shop.mjs";
const DEVICE={id:"0123456789abcdef",token:"ab".repeat(32)};
export const KEPT=JSON.stringify(DEVICE);
export class Stage{
  constructor(state){this.shop=new Shop(state);this.port=new FakePort(this.shop);this.port.devices.set(DEVICE.id,{name:"시험",key:createHash("sha256").update(DEVICE.token).digest()});this.down=false;}
  async start(){
    // `down`: nobody answers.
    const own=this.port.server.listeners("request")[0];this.port.server.removeAllListeners("request");
    this.port.server.on("request",(q,s)=>{if(this.down)q.socket.destroy();else own(q,s);});
    await this.port.start();this.url=`http://${this.port.host}/`;return this;
  }
  stop(){return this.port.stop();}
  // A phone connected before, that has read all but `shop.unread`.
  phone(browser,width=390,height=844,user){
    const ids=g=>this.shop.replies.filter(r=>r.graph===g&&!this.shop.unread.includes(r.id)).map(r=>r.id),read=Object.fromEntries(["g1","g2","g3"].map(g=>[g,{since:0,ids:ids(g)}]));
    return browser.page(width,height,`()=>{try{if(!localStorage.getItem("wovi.device")){localStorage.setItem("wovi.device",${JSON.stringify(JSON.stringify(DEVICE))});localStorage.setItem("wovi.read",${JSON.stringify(JSON.stringify(read))});}}catch(e){}}`,user);
  }
}
