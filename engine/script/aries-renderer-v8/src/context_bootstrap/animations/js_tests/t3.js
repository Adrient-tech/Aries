const h=require('./run.js'); const {g,El,advance,api}=h; const a=require('assert');
// scroller element
const sc=new El(); sc.scrollTop=250; sc.clientHeight=500; sc.scrollHeight=1500; sc.scrollLeft=0; sc.clientWidth=300; sc.scrollWidth=300;
g.getComputedStyle=(e)=>({getPropertyValue:()=>'',writingMode:'horizontal-tb',overflowY:'auto',overflowX:'visible'});
const st=new g.ScrollTimeline({source:sc});
a.strictEqual(st.currentTime,25); // 250/1000 -> 25%
const target=new El(); const tgt=new El();
const an=new g.Animation(new g.KeyframeEffect(tgt,{opacity:[0,1]},{fill:'both'}),st); an.play(); advance(16);
a.strictEqual(an.playState,'running'); a.ok(Math.abs(an.currentTime-25)<1e-9||(an.currentTime.value===25),'ct '+JSON.stringify(an.currentTime));
console.log('opacity',tgt.style.getPropertyValue('opacity'));
sc.scrollTop=1000; g.__l.scroll.forEach(f=>f()); advance(16); console.log('opacity',tgt.style.getPropertyValue('opacity'));
// ranges
const g1={S:1000,T:200,V:500,a:0,b:0,offset:0};
a.deepStrictEqual(api.viewRange(g1,'cover'),[500,1200]);
a.deepStrictEqual(api.viewRange(g1,'contain'),[700,1000]);
a.deepStrictEqual(api.viewRange(g1,'entry'),[500,700]);
a.deepStrictEqual(api.viewRange(g1,'exit'),[1000,1200]);
a.deepStrictEqual(api.parseRangeValue('entry 50%',false),{name:'entry',pct:0.5,px:0});
a.deepStrictEqual(api.parseRangeValue('cover',true),{name:'cover',pct:1,px:0});
// view timeline
const subj=new El(); subj.getBoundingClientRect=()=>({top:700-0,left:0,width:100,height:200});
sc.getBoundingClientRect=()=>({top:0,left:0,width:300,height:500}); sc.clientTop=0; sc.clientLeft=0;
subj.parentElement=sc; sc.parentElement=null;
sc.scrollTop=0;
const vt=new g.ViewTimeline({subject:subj});
const gm=vt.startOffset; console.log('view start/end',JSON.stringify(gm),JSON.stringify(vt.endOffset), JSON.stringify(vt.currentTime));
console.log('scroll ok');
