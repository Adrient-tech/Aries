const {api,g,El,advance}=require('./run.js');
const a=require('assert');
const near=(x,y,e=1e-6)=>a(Math.abs(x-y)<e,x+' vs '+y);
// easing
near(api.parseEasing('ease').fn(0.5),0.8024033,1e-5);
near(api.parseEasing('steps(4)').fn(0.3),0.25);
near(api.parseEasing('steps(2,jump-both)').fn(0.1),1/3);
near(api.parseEasing('linear(0, 0.25 75%, 1)').fn(0.75),0.25);
a(api.parseEasing('cubic-bezier(2,0,1,1)')===null);
// values
const S=(p,x,y,t)=>api.serializeValue(api.interpolateValues(api.parseValue(p,x),api.parseValue(p,y),t),p);
a.strictEqual(S('opacity','0','1',0.25),'0.25');
a.strictEqual(S('width','10px','50%',0.5),'calc(5px + 25%)');
a.strictEqual(S('color','red','blue',0.5),'rgb(128, 0, 128)');
a.strictEqual(S('transform','translateX(0px)','translateX(100px)',0.5),'translate(50px, 0)');
a.strictEqual(S('transform','rotate(0deg)','rotate(90deg)',0.5),'rotate(45deg)');
console.log(S('transform','translateX(10px) rotate(10deg)','scale(2)',0.5));
a.strictEqual(S('display','none','block',0.4),'none');
a.strictEqual(S('margin','1px 2px','3px 4px',0.5),'2px 3px');
const m=[2,1,-1,3,5,6]; const d=api.decompose2d(m); const r=api.recompose2d(d); r.forEach((v,i)=>near(v,m[i]));
const m2=[2,1,1,-3,5,6]; const d2=api.decompose2d(m2); api.recompose2d(d2).forEach((v,i)=>near(v,m2[i]));
// timing
let t=api.normalizeTiming({duration:1000,delay:100,fill:'both',iterations:2,direction:'alternate'});
let c=api.computeTiming(t,50,false,0); a.strictEqual(c.phase,'before'); near(c.progress,0);
c=api.computeTiming(t,100+1500,false,0); a.strictEqual(c.phase,'active'); near(c.progress,0.5);near(c.currentIteration,1);
c=api.computeTiming(t,5000,false,0); a.strictEqual(c.phase,'after'); near(c.progress,0);
// keyframes
const kf=api.computeKeyframeOffsets(api.processKeyframes([{opacity:0},{opacity:0.5,offset:0.2},{opacity:1}]));
a.deepStrictEqual(kf.map(k=>k.computedOffset),[0,0.2,1]);
const pf=api.buildPropertyFrames(kf).get('opacity');
a.strictEqual(api.serializeValue(api.sampleProperty(pf,'opacity',0.6,0,'replace','replace',()=>null),'opacity'),'0.75');
const pi=api.computeKeyframeOffsets(api.processKeyframes({opacity:[0,1,0]}));
a.deepStrictEqual(pi.map(k=>k.computedOffset),[0,0.5,1]);
a.throws(()=>api.computeKeyframeOffsets(api.processKeyframes([{offset:0.8},{offset:0.2}])),TypeError);
// composite add with implicit
const pf2=api.buildPropertyFrames(api.computeKeyframeOffsets(api.processKeyframes([{width:'10px',composite:'add'},{width:'20px',composite:'add'}]))).get('width');
a.strictEqual(api.serializeValue(api.sampleProperty(pf2,'width',0.5,0,'replace','replace',()=>api.parseValue('width','100px')),'width'),'115px');
// iteration composite accumulate
const pf3=api.buildPropertyFrames(api.computeKeyframeOffsets(api.processKeyframes([{width:'0px'},{width:'10px'}]))).get('width');
a.strictEqual(api.serializeValue(api.sampleProperty(pf3,'width',0.5,2,'replace','accumulate',()=>null),'width'),'25px');
console.log('pure ok');
