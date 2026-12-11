// SPDX-License-Identifier: Apache-2.0
// Pack overlapping intervals in separate horizontal tracks. Point observations
// occupy their instant but never acquire a fabricated duration.
export function packSpans(bars){
  const ends=[];
  bars.sort((a,b)=>a.t0-b.t0||a.id.localeCompare(b.id));
  for(const b of bars){
    // A min-heap of track ends avoids scanning every concurrent span.
    if(ends.length&&ends[0].t1<b.t0){
      b.track=ends[0].track;
      let i=0;
      while(2*i+1<ends.length){
        let j=2*i+1;
        if(j+1<ends.length&&ends[j+1].t1<ends[j].t1)j++;
        if(ends[j].t1>=b.t1)break;
        ends[i]=ends[j];i=j;
      }
      ends[i]=b;
    }else{
      let i=ends.length;b.track=i;ends.push(b);
      while(i>0){
        const j=Math.floor((i-1)/2);if(ends[j].t1<=b.t1)break;
        ends[i]=ends[j];i=j;
      }
      ends[i]=b;
    }
  }
  return bars;
}

// Count each span once per cell it intersects. A long-running parent must
// remain visible after its start, even in an otherwise empty part of the trace.
export function regions(spans,win,width,height){
  const cols=Math.max(1,Math.floor(width/220)),rows=Math.max(1,Math.floor(height/110));
  const pitch=width/(win.right-win.left),timeScale=height/Math.max(1,win.hi-win.lo);
  const cells=new Map(),solos=[],summaries=[];
  for(const s of spans){
    if(s.t0>win.hi)break;
    if(s.track+.5<win.left||s.track+.5>=win.right||s.t1<win.lo)continue;
    const col=clamp(Math.floor((s.track+.5-win.left)*pitch*cols/width),0,cols-1);
    const first=Math.min(rows-1,Math.floor((Math.max(win.lo,s.t0)-win.lo)*timeScale*rows/height));
    const last=Math.max(first,Math.min(rows-1,Math.ceil((Math.min(win.hi,s.t1)-win.lo)*timeScale*rows/height)-1));
    for(let row=first;row<=last;row++){
      const key=row*cols+col;
      if(!cells.has(key))cells.set(key,[]);
      cells.get(key).push(s);
    }
  }
  const tails=new Map();
  for(const [key,members] of cells){
    const roomW=width/cols,roomH=height/rows;
    const row=Math.floor(key/cols),col=key%cols;
    const lo=win.lo+(win.hi-win.lo)*row/rows,hi=win.lo+(win.hi-win.lo)*(row+1)/rows;
    const left=win.left+(win.right-win.left)*col/cols,right=win.left+(win.right-win.left)*(col+1)/cols;
    // Keep distinct, readable spans as bars even when several share a cell.
    const crowded=members.length>2&&(members.length*16*100>roomW*roomH*.45||pitch<65||
      members.filter(s=>(Math.min(hi,s.t1)-Math.max(lo,s.t0))*timeScale<12).length>=members.length/2);
    if(!crowded){
      for(const span of members){
        const a=Math.max(span.t0,lo),b=Math.min(span.t1,hi),tail=tails.get(span.id);
        if(tail&&tail.hi===a)tail.hi=b;
        else{const piece={span,lo:a,hi:b};solos.push(piece);tails.set(span.id,piece);}
      }
      continue;
    }
    let hits=0,points=0;
    const names=new Map();
    for(const s of members){
      names.set(s.name,(names.get(s.name)||0)+1);if(s.matched)hits++;
      if(!s.timed)points++;
    }
    // Mean number of active spans in each time slice. Integrate overlaps,
    // rather than counting a nanosecond-long span as active for a whole bin.
    const profile=Array(20).fill(0),step=(hi-lo)/profile.length;
    if(step>0)for(const s of members){
      if(!s.timed||s.t1<=s.t0)continue;
      const a=Math.max(0,Math.floor((s.t0-lo)/step)),b=Math.min(profile.length,Math.ceil((s.t1-lo)/step));
      for(let i=a;i<b;i++)profile[i]+=Math.max(0,Math.min(s.t1,lo+(i+1)*step)-Math.max(s.t0,lo+i*step))/step;
    }
    summaries.push({key,col,row,width:roomW,height:roomH,
      count:members.length,lo,hi,left,right,hits,points,profile,
      names:[...names].sort((a,b)=>b[1]-a[1]||a[0].localeCompare(b[0]))});
  }
  return {solos,summaries};
}

const NS="http://www.w3.org/2000/svg";
const clamp=(v,l,h)=>Math.max(l,Math.min(h,v));
function svg(tag,attrs,parent,text){
  const e=document.createElementNS(NS,tag);
  for(const [key,value] of Object.entries(attrs))e.setAttribute(key,value);
  if(text!=null)e.textContent=text;
  parent.append(e);return e;
}
function html(tag,parent,text){
  const e=document.createElement(tag);if(text!=null)e.textContent=text;parent.append(e);return e;
}
const offset=t=>`${(t/1e6).toLocaleString(undefined,{maximumFractionDigits:4})} ms`;
const rankText=([name,count])=>`${count} × ${name}`;

export async function regionalWaterfall(host,data,s,{load,save,open,signal}){
  const origin=BigInt(data.world.lo),duration=Number(BigInt(data.world.hi)-origin);
  const end=Math.max(1,duration),all=[];
  const box=html("div",host);box.className="trace-workspace regional-workspace";
  const tools=html("div",box);tools.className="map-tools";
  const status=html("p",box,`Reading ${data.world.end} span intervals…`);status.className="meta";
  let page=data;
  for(;;){
    for(const b of page.geometry.bars)all.push({id:b.span_id,name:b.name??"(unnamed span)",
        t0:Number(BigInt(b.lo)-origin),t1:Number(BigInt(b.hi)-origin),timed:b.timed,matched:b.matched,
        start:b.start_record,end:b.end_record});
    if(!page.geometry.more)break;
    page=await load({regional:"true",x0:"0",x1:String(BigInt(data.world.hi)-origin),
      y0:String(BigInt(page.geometry.bars.at(-1).lane)+1n),y1:data.world.end});
    if(signal.aborted)return;
  }
  if(BigInt(all.length)!==BigInt(data.world.end))throw Error("Incomplete span geometry for this trace");
  const spans=packSpans(all),byId=new Map(spans.map(b=>[b.id,b]));
  const tracks=spans.reduce((m,b)=>Math.max(m,b.track+1),1);
  let picked=byId.get(data.picked?.span_id),mark=data.mark_ns==null?null:Number(BigInt(data.mark_ns)-origin);
  const selectedAt=()=>mark??(picked?(picked.t0+picked.t1)/2:null);
  const btn=(name,action)=>{const b=html("button",tools,name);b.type="button";b.onclick=action;return b;};
  btn("Whole trace",()=>setCamera(0,end,0,tracks));btn("Zoom out",()=>zoom(1/1.6));btn("Zoom in",()=>zoom(1.6));
  const focus=btn("Zoom to selected span",()=>reveal(picked));focus.disabled=!picked;
  const inspect=btn("Span timeline",()=>open(picked,mark==null?null:s.get("mark")));inspect.disabled=!picked;
  const fullscreen=btn("Full screen",async()=>{try{if(document.fullscreenElement===box)await document.exitFullscreen();else await box.requestFullscreen();}catch(e){status.textContent=e.message;}});
  fullscreen.hidden=!document.fullscreenEnabled;
  document.addEventListener("fullscreenchange",()=>{fullscreen.textContent=document.fullscreenElement===box?"Exit full screen":"Full screen";},{signal});
  const chart=svg("svg",{class:"region-chart",tabindex:0,role:"group","aria-label":"Time runs downward. Activate a region for more detail. Scroll to zoom, drag to pan."},box);
  const caption=html("p",box);caption.className="meta";
  caption.textContent="Time ↓ · Click a shaded area to zoom. Its profile shows average active spans over time, not CPU usage. Scroll to zoom; drag to pan.";
  const legend=html("p",box);legend.className="region-readout";legend.setAttribute("aria-live","polite");
  let win={lo:0,hi:end,left:0,right:tracks},raf=0,timer=0,drag=null,items=new Map(),originW=1,originH=1;
  function bounded(a,b,max,min){
    const width=clamp(b-a,Math.min(min,max),max),lo=clamp((a+b-width)/2,0,max-width);
    return [lo,lo+width];
  }
  function setCamera(a,b,c,d){
    [a,b]=bounded(a,b,end,1);[c,d]=bounded(c,d,tracks,1);
    win={lo:a,hi:b,left:c,right:d};schedule();
  }
  function zoom(f,x=.5,y=.5){
    const t=win.lo+(win.hi-win.lo)*y,l=win.left+(win.right-win.left)*x;
    setCamera(t+(win.lo-t)/f,t+(win.hi-t)/f,l+(win.left-l)/f,l+(win.right-l)/f);
  }
  function reveal(b){
    if(!b)return;
    const t=selectedAt(),a=Math.min(b.t0,t??b.t0),z=Math.max(b.t1,t??b.t1);
    const pad=Math.max(1,(z-a)*.15,end/20000);
    setCamera(a-pad,z+pad,b.track-1,b.track+2);
  }
  function schedule(){
    if(signal.aborted)return;
    if(!raf)raf=requestAnimationFrame(draw);
    clearTimeout(timer);timer=setTimeout(()=>save({wt0:String(Math.floor(win.lo)),wt1:String(Math.ceil(win.hi)),
      wl0:win.left.toFixed(5),wl1:win.right.toFixed(5),pick:picked?.id??null,mark:mark==null?null:s.get("mark"),focus:mark==null?null:s.get("focus")}),150);
  }
  function describe(r){
    return `${r.count} spans · ${r.names.slice(0,3).map(rankText).join("; ")}${r.names.length>3?`; ${r.names.length-3} more names`:""} · ${offset(r.lo)}–${offset(r.hi)}${r.hits?` · ${r.hits} matching`:""}${r.points?` · ${r.points} without measured duration`:""}`;
  }
  function enter(r){
    // Drill into the same time and tracks; a crossing parent is still present.
    if(r.hi-r.lo>=(win.hi-win.lo)*.99&&r.right-r.left>=(win.right-win.left)*.99)zoom(2);
    else setCamera(r.lo,r.hi,r.left,r.right);
  }
  function draw(){
    raf=0;const W=Math.max(1,chart.clientWidth),H=Math.max(1,chart.clientHeight),gutter=Math.min(78,W*.16);
    const pw=Math.max(1,W-gutter),ph=Math.max(1,H-10);originW=pw;originH=ph;
    const pitch=pw/(win.right-win.left),sy=ph/(win.hi-win.lo);
    const x=l=>gutter+(l-win.left)*pitch,y=t=>5+(t-win.lo)*sy;
    const lod=regions(spans,win,pw,ph);
    chart.replaceChildren();items=new Map();chart.setAttribute("viewBox",`0 0 ${W} ${H}`);
    for(let i=0;i<6;i++){
      const t=win.lo+(win.hi-win.lo)*i/5,yy=y(t);
      svg("line",{x1:gutter,x2:W,y1:yy,y2:yy,class:"region-grid"},chart);
      svg("text",{x:2,y:clamp(yy,12,H-2),class:"region-axis"},chart,offset(t));
    }
    // Bars AND their glyphs live in one SVG coordinate system. The camera
    // transforms the group; fonts aren't reset to screen-sized pixels on zoom.
    const worldHeight=end/Math.max(1,spans.length*8),ys=sy*worldHeight,xs=pitch/155;
    const layer=svg("g",{class:"waterfall-vectors",transform:`translate(${x(0)} ${y(0)}) scale(${xs} ${ys})`},chart);
    const spanBar=(b,highlight=false,lo=b.t0,hi=b.t1,parent=layer)=>{
      const g=svg("g",{"data-work-span":b.id,class:`regional-span${highlight?" region-picked":""}${b.matched?" region-match":""}`,role:"button",tabindex:0,
        "aria-label":`${b.name}, ${offset(b.t0)} to ${offset(b.t1)}`},parent);
      const tx=(b.track+.5)*155-3.5,ty=lo/worldHeight,h=Math.max(1/ys,(hi-lo)/worldHeight);
      svg("title",{},g,`${b.name} · track ${b.track+1} · ${offset(b.t0)}–${offset(b.t1)}`);
      if(b.timed)svg("rect",{x:tx,y:ty,width:7,height:h},g);else svg("circle",{cx:tx+3,cy:ty,r:3},g);
      if(12*Math.min(xs,ys)>=7||highlight){
        // Uniform glyph scaling keeps text proportions intact on non-square cameras.
        const k=Math.min(xs,ys);
        const text=svg("g",{transform:`translate(${tx+10} ${Math.max(ty,win.lo/worldHeight)}) scale(${k/xs} ${k/ys})`},g);
        svg("text",{x:0,y:12,class:"region-name"},text,b.name);
      }
    };
    for(const {span,lo,hi} of lod.solos)if(span!==picked)spanBar(span,false,lo,hi);
    for(const r of lod.summaries){
      const xx=gutter+r.col*r.width+2,yy=5+r.row*r.height+2,ww=Math.max(1,r.width-4),hh=Math.max(1,r.height-4);
      const g=svg("g",{"data-region":r.key,role:"button",tabindex:0,class:"work-region","aria-label":describe(r)},chart);
      items.set(String(r.key),r);svg("title",{},g,describe(r));
      svg("rect",{x:xx,y:yy,width:ww,height:hh,rx:4,class:"region-bg"},g);
      const peak=Math.max(1,...r.profile),height=hh-6,base=xx+3,maxW=ww*.34;
      let path=`M${base} ${yy+3}`;
      r.profile.forEach((v,i)=>{path+=`H${base+v/peak*maxW}V${yy+3+(i+1)*height/r.profile.length}`;});
      const area=svg("path",{d:path+`H${base}Z`,class:"region-area"},g);
      svg("title",{},area,`Local maximum: ${Math.max(...r.profile).toFixed(2)} active spans on average per slice`);
      const tx=xx+maxW+8,ty=yy+15;
      svg("text",{x:tx,y:ty,class:"region-count"},g,`${r.count} spans`);
      if(r.hits)svg("circle",{cx:xx+ww-7,cy:yy+8,r:3,class:"region-hit"},g);
      // Summary labels belong to the region, not to an arbitrary member.
      r.names.slice(0,Math.min(3,Math.max(0,Math.floor((hh-24)/16)))).forEach((v,i)=>{
        const max=Math.max(3,Math.floor((xx+ww-tx)/6.7)),str=rankText(v);
        svg("text",{x:tx,y:ty+16*(i+1),class:"region-key"},g,str.length>max?str.slice(0,max-1)+"…":str);
      });
    }
    if(picked&&picked.track+.5>=win.left&&picked.track+.5<win.right&&picked.t1>=win.lo&&picked.t0<=win.hi){
      const top=svg("g",{transform:layer.getAttribute("transform")},chart);
      spanBar(picked,true,picked.t0,picked.t1,top);
    }
    if(mark!=null&&mark>=win.lo&&mark<=win.hi)svg("line",{x1:gutter,x2:W,y1:y(mark),y2:y(mark),class:"region-record"},chart);
    status.textContent=`${spans.length.toLocaleString()} spans in trace · ${lod.summaries.length} summarized regions · ${new Set(lod.solos.map(p=>p.span.id)).size} individually drawn spans`;
    legend.textContent=picked?`Selected: ${picked.name} · track ${picked.track+1}.`:"Hover or focus a region to read its contents.";
  }
  function itemAt(target){const g=target.closest("[data-region],[data-work-span]");return g?.hasAttribute("data-region")?items.get(g.dataset.region):byId.get(g?.dataset.workSpan);}
  function activate(item){
    if(item?.profile){enter(item);return;}
    if(item){if(item!==picked)mark=null;picked=item;focus.disabled=false;inspect.disabled=false;reveal(item);}
  }
  function position(e){const r=chart.getBoundingClientRect();return [clamp((e.clientX-r.left-(r.width-originW))/originW,0,1),clamp((e.clientY-r.top-5)/originH,0,1)];}
  chart.onpointerdown=e=>{
    if(e.button!==0||drag)return;chart.focus({preventScroll:true});chart.setPointerCapture(e.pointerId);
    drag={id:e.pointerId,x:e.clientX,y:e.clientY,win:{...win},hit:itemAt(e.target),moved:false};
  };
  chart.onpointermove=e=>{
    if(!drag){const hit=itemAt(e.target);if(hit?.profile)legend.textContent=describe(hit);return;}
    if(e.pointerId!==drag.id)return;
    const dx=e.clientX-drag.x,dy=e.clientY-drag.y;drag.moved||=Math.abs(dx)+Math.abs(dy)>4;
    if(drag.moved){
      const o=drag.win,t=-dy*(o.hi-o.lo)/originH,l=-dx*(o.right-o.left)/originW;
      setCamera(o.lo+t,o.hi+t,o.left+l,o.right+l);
    }
  };
  chart.onpointerup=e=>{if(e.pointerId===drag?.id){const d=drag;drag=null;if(!d.moved)activate(d.hit);}};
  chart.onpointercancel=()=>{drag=null;};
  chart.onfocusin=e=>{const hit=itemAt(e.target);if(hit?.profile)legend.textContent=describe(hit);};
  chart.addEventListener("wheel",e=>{e.preventDefault();zoom(2**clamp(-e.deltaY*(e.deltaMode===1?16:e.deltaMode===2?originH:1)/180,-2,2),...position(e));},{passive:false});
  chart.onkeydown=e=>{
    if(["Enter"," "].includes(e.key)&&itemAt(e.target)){e.preventDefault();activate(itemAt(e.target));chart.focus();return;}
    const dt=(win.hi-win.lo)/4,dl=(win.right-win.left)/4;
    const actions={Home:()=>setCamera(0,end,0,tracks),"+":()=>zoom(1.6),"=":()=>zoom(1.6),"-":()=>zoom(1/1.6),
      ArrowUp:()=>setCamera(win.lo-dt,win.hi-dt,win.left,win.right),ArrowDown:()=>setCamera(win.lo+dt,win.hi+dt,win.left,win.right),
      ArrowLeft:()=>setCamera(win.lo,win.hi,win.left-dl,win.right-dl),ArrowRight:()=>setCamera(win.lo,win.hi,win.left+dl,win.right+dl)};
    if(Object.hasOwn(actions,e.key)){e.preventDefault();actions[e.key]();}
  };
  const restored=["wt0","wt1","wl0","wl1"].map(k=>s.has(k)?Number(s.get(k)):NaN);
  if(restored.every(Number.isFinite)&&restored[0]<=restored[1]&&restored[2]<restored[3])setCamera(...restored);
  const observer=new ResizeObserver(schedule);observer.observe(chart);
  signal.addEventListener("abort",()=>{observer.disconnect();cancelAnimationFrame(raf);clearTimeout(timer);},{once:true});
  draw();
}
