const fs=require('fs'),path=require('path');
const dir=process.argv[2]||require('path').join(__dirname,'..','js');
const src=fs.readdirSync(dir).filter(f=>f.endsWith('.js')).sort().map(f=>fs.readFileSync(path.join(dir,f),'utf8')).join('\n');
let nowT=0; const rafq=[];
class Style{constructor(){this.m=new Map()} get length(){return this.m.size} item(i){return [...this.m.keys()][i]} getPropertyValue(p){return this.m.get(p)||''} getPropertyPriority(){return ''} setProperty(p,v){this.m.set(p,String(v))} removeProperty(p){this.m.delete(p)} set cssText(v){this.m.clear()}}
class El extends EventTarget{constructor(){super();this.style=new Style();this.isConnected=true;this.parentElement=null} contains(x){return x===this} getBoundingClientRect(){return {top:0,left:0,width:10,height:10}} get ownerDocument(){return doc} getRootNode(){return doc}}
const doc=Object.assign(new EventTarget(),{createElement:()=>new El(),styleSheets:[],documentElement:new El()});
doc.scrollingElement=doc.documentElement;
class Doc{} class AnimEv extends Event{constructor(t,i={}){super(t);this.currentTime=i.currentTime;this.timelineTime=i.timelineTime}}
const g={EventTarget,DOMException,Event,Element:El,Document:Doc,document:doc,AnimationPlaybackEvent:AnimEv,performance:{now:()=>nowT},
 getComputedStyle:()=>({getPropertyValue:()=>'',writingMode:'horizontal-tb'}),addEventListener(t,f){(g.__l[t]=g.__l[t]||[]).push(f)},__l:{},requestAnimationFrame(cb){rafq.push(cb);return rafq.length}};
g.globalThis=g;
const f=eval(src);
const full=f({exposeInternals:true,now:()=>nowT,raf:cb=>rafq.push(cb),cssSnapshots:()=>[]},g);
const api=full.internals;module.exports={api,g,El,doc,advance(ms){nowT+=ms;const q=rafq.splice(0);q.forEach(cb=>cb(nowT));},setNow(v){nowT=v}};
