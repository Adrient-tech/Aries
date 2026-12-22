const h=require('./run.js'); const {g,El,advance}=h; const a=require('assert');
(async()=>{
const el=new El(); el.style.setProperty('opacity','1');
const events=[];
const anim=el.animate([{opacity:0},{opacity:1}],{duration:1000,fill:'forwards',easing:'linear'});
a.ok(anim instanceof g.Animation); a.strictEqual(anim.playState,'running'); a.strictEqual(anim.pending,true);
let readyDone=false; anim.ready.then(()=>readyDone=true);
anim.addEventListener('finish',e=>events.push('finish'));
anim.onfinish=()=>events.push('onfinish');
advance(16); await Promise.resolve(); await Promise.resolve();
a.ok(readyDone,'ready resolved'); a.strictEqual(anim.pending,false);
advance(484); // t=500 since start at 16? start=16
a.ok(Math.abs(anim.currentTime-484)<1e-6, 'ct '+anim.currentTime);
a.ok(Math.abs(parseFloat(el.style.getPropertyValue('opacity'))-0.484)<1e-3, el.style.getPropertyValue('opacity'));
anim.pause(); a.strictEqual(anim.playState,'paused'); advance(16); a.strictEqual(anim.playState,'paused'); const held=anim.currentTime;
advance(100); a.strictEqual(anim.currentTime,held);
a.strictEqual(el.getAnimations().length,1); a.strictEqual(g.Document.prototype.getAnimations.call(g.document).length,1);
anim.play(); advance(16); advance(2000); await Promise.resolve(); await Promise.resolve();
a.strictEqual(anim.playState,'finished');
await anim.finished; advance(16);
a.deepStrictEqual(events,['finish','onfinish']);
a.strictEqual(el.style.getPropertyValue('opacity'),'1');
// reverse
anim.reverse(); a.strictEqual(anim.playbackRate,-1); advance(16); a.strictEqual(anim.playbackRate,-1); a.strictEqual(anim.playState,'running');
advance(300); a.ok(anim.currentTime<1000);
// cancel
const cancelled=[]; anim.oncancel=()=>cancelled.push(1);
const fin=anim.finished; anim.cancel(); advance(16);
a.strictEqual(anim.playState,'idle'); a.strictEqual(cancelled.length,1);
await fin.then(()=>a.fail('should reject'),e=>a.strictEqual(e.name,'AbortError'));
a.strictEqual(el.style.getPropertyValue('opacity'),'1'); // restored
a.strictEqual(el.getAnimations().length,0);
// finish() sync
const a2=el.animate({width:['0px','100px']},500); a2.finish(); a.strictEqual(a2.playState,'finished'); a.strictEqual(a2.currentTime,500);
// getKeyframes
const eff=new g.KeyframeEffect(el,{opacity:[0,1]},{duration:100,iterations:3});
const gk=eff.getKeyframes(); a.strictEqual(gk.length,2); a.strictEqual(gk[1].computedOffset,1);
a.strictEqual(eff.getComputedTiming().endTime,300);
eff.updateTiming({delay:10}); a.strictEqual(eff.getComputedTiming().endTime,310);
// composite add
const el2=new El(); el2.style.setProperty('width','100px');
g.getComputedStyle=()=>({getPropertyValue:p=>p==='width'?'100px':'',writingMode:'horizontal-tb'});
const e3=new g.KeyframeEffect(el2,[{width:'10px'},{width:'20px'}],{duration:1000,composite:'add',fill:'both'});
const an3=new g.Animation(e3); an3.play(); advance(16); advance(500);
console.log('width',el2.style.getPropertyValue('width'));
// scroll timeline inactive
const st=new g.ScrollTimeline({source:el}); a.strictEqual(st.currentTime,null);
// errors
a.throws(()=>el.animate([{opacity:0}],{duration:-1}),TypeError);
a.throws(()=>new g.AnimationEffect(),TypeError);
console.log('anim ok');
})().catch(e=>{console.error(e);process.exit(1)});
