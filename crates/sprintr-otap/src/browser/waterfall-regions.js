// SPDX-License-Identifier: Apache-2.0
import {telescope} from "./telescope.js";
const NS="http://www.w3.org/2000/svg";
// The plot's viewBox is in CSS pixels, independent of display pixel density.
const READABLE=12;
const TONES=5;
const tone=b=>b.depth%TONES;
const clamp=(v,l,h)=>Math.max(l,Math.min(h,v));
const offset=t=>t<1000?`${Math.round(t)} ns`:t<1e6?`${+(t/1e3).toFixed(2)} µs`:`${+(t/1e6).toFixed(3)} ms`;
function svg(tag,attrs,parent,text){
  const e=document.createElementNS(NS,tag);
  for(const [key,value] of Object.entries(attrs))e.setAttribute(key,value);
  if(text!=null)e.textContent=text;
  parent.append(e);return e;
}

// Parentage comes from the recording, not from interval containment: an
// asynchronous child can outlive its parent. Missing parents start new trees.
function ancestry(spans,byId){
  const roots=[],children=new Map();
  for(const b of spans.sort((a,b)=>a.t0-b.t0||a.id.localeCompare(b.id))){
    if(!byId.has(b.parent)){roots.push(b);continue;}
    if(!children.has(b.parent))children.set(b.parent,[]);
    children.get(b.parent).push(b);
  }
  const rows=[],stack=roots.reverse();
  while(stack.length){
    const b=stack.pop();b.row=rows.length;b.depth=(byId.get(b.parent)?.depth??-1)+1;rows.push(b);
    const next=children.get(b.id)??[];
    for(let i=next.length-1;i>=0;i--)stack.push(next[i]);
  }
  if(rows.length!==spans.length)throw Error("Cycle in recorded span ancestry");
  return rows;
}

function face(b,left,right,top,height){
  if(!b.timed||b.t0===b.t1){
    const cy=top+height/2,r=Math.min(height*.32,12);
    return `M${left} ${cy-r}l${r} ${r}l${-r} ${r}l${-r} ${-r}Z`;
  }
  const r=Math.min((right-left)*.08,height*.10),bottom=top+height;
  return `M${left+r} ${top}H${right-r}Q${right} ${top} ${right} ${top+r}V${bottom-r}Q${right} ${bottom} ${right-r} ${bottom}H${left+r}Q${left} ${bottom} ${left} ${bottom-r}V${top+r}Q${left} ${top} ${left+r} ${top}Z`;
}

// Below one pixel per row, sweep interval endpoints instead of painting a
// subpixel path for every span. Each occupied pixel uses a real contributor's
// color (most spans, then lowest palette index); empty runs stay empty.
function pixelStrip(members,x,top,height,width,add){
  const edges=new Map();
  function edge(at,b,delta){
    if(!edges.has(at))edges.set(at,new Int32Array(TONES+1));
    const counts=edges.get(at);counts[tone(b)]+=delta;if(b.matched)counts[TONES]+=delta;
  }
  for(const b of members){
    const l=clamp(Math.floor(x(b.t0)),0,width-1),r=clamp(Math.ceil(x(b.t1)),l+1,width);
    edge(l,b,1);edge(r,b,-1);
  }
  const active=new Int32Array(TONES+1);
  let ink=-1,start=0;
  for(const [at,delta] of [...edges].sort((a,b)=>a[0]-b[0])){
    let best=0;
    for(let i=0;i<active.length;i++){active[i]+=delta[i];if(i<TONES&&active[i]>active[best])best=i;}
    const next=active[best]?2*best+Number(active[TONES]>0):-1;
    if(ink===next)continue;
    if(ink>=0)add(ink,`M${start} ${top}H${at}v${height}H${start}Z`);
    ink=next;start=at;
  }
}

function miniature(plot,visible,win,x,y,pitch,w){
  const groups=new Map(),bandSize=2**Math.ceil(Math.log2(48/pitch));
  const stripSize=Math.max(1,2**Math.ceil(Math.log2(1/pitch)));
  for(const b of visible){
    const key=Math.floor(b.row/bandSize)*bandSize;
    if(!groups.has(key))groups.set(key,{first:Math.max(key,win.first),last:Math.min(key+bandSize,win.last),lo:win.hi,hi:win.lo,members:[]});
    const group=groups.get(key);
    group.lo=Math.min(group.lo,Math.max(b.t0,win.lo));group.hi=Math.max(group.hi,Math.min(b.t1,win.hi));group.members.push(b);
  }
  for(const [key,r] of groups){
    const desc=`${r.members.length} spans · ${offset(r.lo)}–${offset(r.hi)} · click to zoom`;
    const g=svg("g",{"data-region":key,class:"work-region",tabindex:0,role:"button","aria-label":desc},plot);
    g.style.setProperty("--match-width",Math.min(2,pitch*.45));
    svg("title",{},g,desc);
    const paths=new Map();
    const add=(ink,d)=>{if(!paths.has(ink))paths.set(ink,[]);paths.get(ink).push(d);};
    if(stripSize===1){
      for(const b of r.members)add(2*tone(b)+Number(!!b.matched),
        face(b,x(Math.max(b.t0,win.lo)),x(Math.min(b.t1,win.hi)),y(b.row+.10),pitch*.76));
    }else{
      for(let i=0;i<r.members.length;){
        const row=Math.floor(r.members[i].row/stripSize)*stripSize;let j=i+1;
        while(j<r.members.length&&r.members[j].row<row+stripSize)j++;
        pixelStrip(r.members.slice(i,j),x,y(row),pitch*stripSize,w,add);i=j;
      }
    }
    for(const [ink,parts] of paths){
      const style=`span-face depth-${Math.floor(ink/2)}${ink%2?" region-match":""}`;
      svg("path",{class:style,d:parts.join(""),"stroke-width":stripSize===1?Math.min(1,pitch*.35):0},g);
    }
  }
  return groups;
}

function colorKey(host){
  const box=document.createElement("details"),summary=document.createElement("summary");
  const caption=document.createElement("p"),list=document.createElement("ul");
  box.className="waterfall-legend";box.open=true;box.append(summary,caption,list);host.append(box);
  let previous,wasCompressed;
  return (visible,win,compressed)=>{
    if(previous===win&&wasCompressed===compressed)return;
    previous=win;wasCompressed=compressed;
    const entries=new Map();
    for(const b of visible){
      const key=tone(b);
      if(!entries.has(key))entries.set(key,{depths:new Set(),example:b,count:0});
      const e=entries.get(key);e.depths.add(b.depth);e.count++;
      if(b.depth<e.example.depth)e.example=b;
    }
    summary.textContent=`Color by depth · ${visible.length.toLocaleString()} ${visible.length===1?"span":"spans"} in view`;
    const repeats=[...entries.values()].some(e=>e.depths.size>1);
    caption.textContent=`Time → · Parent to child ↓${repeats?" · Colors repeat every five levels.":""}${compressed?" Mixed pixels show the most common color.":""}`;
    list.replaceChildren();
    for(const [key,e] of [...entries].sort((a,b)=>a[0]-b[0])){
      const li=document.createElement("li"),depth=document.createElement("span"),name=document.createElement("span");
      li.className=`depth-${key}`;
      const swatch=svg("svg",{width:13,height:13,"aria-hidden":true},li);
      svg("rect",{x:1,y:1,width:11,height:11,rx:2,class:"span-face"},swatch);
      const depths=[...e.depths].sort((a,b)=>a-b);
      depth.textContent=`${depths.length===1?"Depth":"Depths"} ${depths.join(", ")}`;
      name.textContent=`e.g. ${e.example.name}`;
      li.title=`${depth.textContent}: ${e.count} spans. Example at depth ${e.example.depth}: ${e.example.name}`;
      li.append(depth,name);list.append(li);
    }
  };
}

function fit(text,width){
  if(text.getComputedTextLength()<=width)return true;
  const chars=Array.from(text.textContent);let lo=0,hi=chars.length;
  while(lo<hi){
    const n=Math.ceil((lo+hi)/2);text.textContent=chars.slice(0,n).join("")+"…";
    if(text.getComputedTextLength()<=width)lo=n;else hi=n-1;
  }
  if(lo<3){text.remove();return false;}
  text.textContent=chars.slice(0,lo).join("")+"…";return true;
}

function stackBox(g,stack,address,kind,x,y,width,slots,size){
  const step=size*1.3;
  const group=svg("g",{class:"span-stack","data-stack-record":address},g);
  if(!stack||stack.error||!stack.lines.length){
    const message=!stack?"Loading…":stack.error??"No frames recorded";
    const label=svg("text",{x,y,"font-size":size,class:stack?.error?"canvas-error":"stack-heading"},group,`${kind} · ${message}`);
    fit(label,width);svg("title",{},group,message);return;
  }
  const total=stack.lines.length,perColumn=slots-1;
  const columns=Math.min(Math.ceil(total/perColumn),Math.max(1,Math.floor(width/(size*18))));
  const shown=Math.min(total,perColumn*columns),pitch=width/columns;
  const heading=shown<total?`${kind} · ${shown} of ${total} frames · zoom in`:`${kind} · ${total} frame${total===1?"":"s"}`;
  fit(svg("text",{x,y,"font-size":size,class:"stack-heading"},group,heading),width);
  for(let i=0;i<shown;i++){
    const frame=stack.lines[i],line=svg("g",{},group);
    svg("title",{},line,frame.full);
    fit(svg("text",{x:x+Math.floor(i/perColumn)*pitch,y:y+(i%perColumn+1)*step,"font-size":size,class:"stack-frame"},line,frame.label),
      columns===1?width:pitch-size);
  }
}

export async function regionalWaterfall(host,data,s,{load,loadEvents,loadStack,loadAttributes,entityHref,save,open,layout,signal}){
  const origin=BigInt(data.world.lo),duration=Number(BigInt(data.world.hi)-origin),end=Math.max(1,duration);
  const all=[];let page=data;
  for(;;){
    for(const b of page.geometry.bars)all.push({id:b.span_id,parent:b.parent,name:b.name??"(unnamed span)",
      t0:Number(BigInt(b.lo)-origin),t1:Number(BigInt(b.hi)-origin),timed:b.timed,matched:b.matched,start:b.start_record,end:b.end_record});
    if(!page.geometry.more)break;
    page=await load({regional:"true",x0:"0",x1:String(BigInt(data.world.hi)-origin),
      y0:String(BigInt(page.geometry.bars.at(-1).lane)+1n),y1:data.world.end});
    if(signal.aborted)return;
  }
  const byId=new Map(all.map(b=>[b.id,b]));
  if(BigInt(byId.size)!==BigInt(data.world.end))throw Error("Incomplete span geometry for this trace");
  const rows=ancestry(all,byId),count=rows.length;
  host.replaceChildren();
  const chart=svg("svg",{class:"region-chart",tabindex:0,role:"group","aria-label":"Trace waterfall: time across, ancestry down"},host);
  const help="Hover or focus a span for its ancestor attributes. A pins the overlay; Escape dismisses it. Scroll to zoom, drag to pan. Click a span to focus, then press T for its log. Home fits the trace. G opens relationships; L opens the span list.";
  svg("desc",{},chart,help);
  const drawing=svg("g",{},chart);
  const updateKey=colorKey(host);
  const scope=telescope(host,byId,loadAttributes,entityHref,signal);
  let pointer=null;
  let win={lo:0,hi:end,first:0,last:count},picked=byId.get(data.picked?.span_id);
  let mark=data.mark_ns==null?null:Number(BigInt(data.mark_ns)-origin),drag=null,lastBlank=null,raf=0,timer=0,cells=new Map();
  let frame={left:0,top:0,w:1,h:1},stackPitch=0;
  const eventPages=new Map(),stacks=new Map(),loading=new Set();
  function fetchEvents(b,lo,hi){
    const from=Math.ceil(lo),cached=eventPages.get(b.id);
    if(cached&&cached.from<=from&&(cached.from===from||cached.until>=hi))return cached;
    // The reader serves two queries at once. On completion, redraw the *current*
    // viewport rather than queuing work for every span the pointer passed over.
    if(loading.size>=2||loading.has(b.id))return;
    loading.add(b.id);
    loadEvents(b.id,String(origin+BigInt(from)),signal).then(page=>{
      eventPages.set(b.id,{...page,from,until:page.more?Number(BigInt(page.rows.at(-1).time_ns)-origin):Infinity});
    }).catch(e=>{
      if(!signal.aborted)eventPages.set(b.id,{from,until:Infinity,error:`Could not load events: ${e.message}`});
    }).finally(()=>{loading.delete(b.id);redraw();});
  }
  function fetchStack(address){
    if(stacks.has(address))return stacks.get(address);
    if(loading.size>=2||loading.has(address))return;
    loading.add(address);
    loadStack(address,signal).then(({source,symbols})=>{
      // Compiler callsite is frame zero. Caller PCs are innermost first and
      // belong to the recorded process, not to the viewer's address space.
      const lines=[];
      if(source){
        const pos=source.line?`:${source.line}${source.column?`:${source.column}`:""}`:"";
        const file=source.file.split(/[\\/]/).at(-1)||"(unknown file)";
        lines.push({label:`#0 ${file}${pos}${source.mod?` · ${source.mod}`:""}`,full:`#0 ${source.mod} (${source.file}${pos})`});
      }
      symbols.forEach(({label,full},i)=>lines.push({label:`#${i+1} ${label}`,full:`#${i+1} ${full}`}));
      stacks.set(address,{lines});
    }).catch(e=>{
      if(!signal.aborted)stacks.set(address,{error:`Could not load stack: ${e.message}`});
    }).finally(()=>{loading.delete(address);redraw();});
  }
  function redraw(){if(!raf&&!signal.aborted)raf=requestAnimationFrame(draw);}
  function saveCamera(){
    save({wt0:String(Math.floor(win.lo)),wt1:String(Math.ceil(win.hi)),wr0:win.first.toFixed(5),wr1:win.last.toFixed(5),
      wl0:null,wl1:null,pick:picked?.id??null,mark:mark==null?null:s.get("mark"),focus:mark==null?null:s.get("focus")});
  }
  function range(a,b,max,min=1){
    const size=clamp(b-a,min,max),lo=clamp((a+b-size)/2,0,max-size);
    return [lo,lo+size];
  }
  function camera(lo,hi,first,last,minRows=Math.min(1,win.last-win.first,frame.h/Math.max(1,stackPitch))){
    [lo,hi]=range(lo,hi,end);[first,last]=range(first,last,count,minRows);
    win={lo,hi,first,last};
    redraw();clearTimeout(timer);timer=setTimeout(saveCamera,150);
  }
  function zoom(f,fx=.5,fy=.5){
    const t=win.lo+(win.hi-win.lo)*fx,r=win.first+(win.last-win.first)*fy;
    camera(t+(win.lo-t)/f,t+(win.hi-t)/f,r+(win.first-r)/f,r+(win.last-r)/f);
  }
  function reveal(b){
    const a=Math.min(b.t0,mark??b.t0),z=Math.max(b.t1,mark??b.t1),pad=Math.max(1,(z-a)*.16,end/20000);
    camera(a-pad,z+pad,b.row-.75,b.row+1.75);
  }
  function whole(){camera(0,end,0,count);}
  function openRecord(b,record){clearTimeout(timer);saveCamera();open(b,record);}

  function draw(){
    raf=0;
    const W=Math.max(1,chart.clientWidth),H=Math.max(1,chart.clientHeight),left=Math.min(16,W*.03),top=26;
    const w=Math.max(1,W-2*left),h=Math.max(1,H-top-10);
    frame={left,top,w,h};chart.setAttribute("viewBox",`0 0 ${W} ${H}`);drawing.replaceChildren();
    const sx=w/(win.hi-win.lo),pitch=h/(win.last-win.first);
    const x=t=>(t-win.lo)*sx,y=r=>(r-win.first)*pitch;
    const plot=svg("svg",{x:left,y:top,width:w,height:h,viewBox:`0 0 ${w} ${h}`,overflow:"hidden"},drawing);
    const ticks=Math.max(1,Math.min(10,Math.floor(w/120)));
    for(let i=0;i<=ticks;i++){
      const xx=i*w/ticks,t=win.lo+(win.hi-win.lo)*i/ticks;
      svg("line",{x1:xx,x2:xx,y1:0,y2:h,class:"region-grid"},plot);
      svg("text",{x:left+xx,y:17,"text-anchor":i===ticks?"end":i===0?"start":"middle",class:"region-axis"},drawing,offset(Math.min(t,duration)));
    }
    const visible=rows.slice(Math.floor(win.first),Math.ceil(win.last)).filter(b=>
      b.row+.86>win.first&&b.row+.10<win.last&&b.t1>=win.lo&&b.t0<=win.hi);
    const pickedVisible=picked&&visible.includes(picked),visiblePages=new Set(),visibleStacks=new Set();
    updateKey(visible,win,pitch<1);
    if(pitch>8){
      const links=svg("g",{opacity:clamp((pitch-8)/12,0,1)},plot);
      for(const b of visible){
        const p=byId.get(b.parent);
        if(!p||p.row+1<win.first||b.t0<win.lo||b.t0>win.hi)continue;
        const px=x(clamp(b.t0,p.t0,p.t1)),cx=x(b.t0),py=y(p.row+.86);
        svg("path",{d:`M${px} ${py}V${py+.13*pitch}H${cx}V${y(b.row+.10)}`,class:"span-branch"},links);
      }
    }
    function block(b,lo,hi){
      const xx=x(lo),right=x(hi),width=Math.max(0,right-xx),yy=y(b.row+.10),height=pitch*.76;
      const point=!b.timed||b.t0===b.t1;
      const desc=`${b.name} · ${offset(b.t0)} · ${b.timed?offset(b.t1-b.t0):"duration unavailable"}${b.parent?` · parent: ${byId.get(b.parent)?.name??b.parent}`:""}`;
      const g=svg("g",{class:`regional-span depth-${tone(b)}${b===picked?" region-picked":""}${b.matched?" region-match":""}`,
        "data-work-span":b.id,tabindex:0,role:"button","aria-label":desc},plot);
      svg("title",{},g,desc);
      svg("path",{d:face(b,xx,right,yy,height),class:"span-face"},g);
      // A stack taller than the viewport stays on the span, so normal canvas
      // panning can reach its last frame instead of re-anchoring frame zero.
      const boxTop=height>h?yy:Math.max(0,yy),boxBottom=height>h?yy+height:Math.min(h,yy+height),room=boxBottom-boxTop;
      const font=Math.min(32,height*.28),pad=Math.min(12,font*.5),available=width-2*pad;
      if(point||font<READABLE||room<font*1.3+2*pad||available<font*1.6)return;
      const tx=xx+pad,sz=Math.min(18,font*.74),lineHeight=sz*1.3;
      const timing=sz>=READABLE&&available>=sz*6&&room>=2*pad+font*1.25+lineHeight;
      const nameY=timing?boxTop+pad+font:boxTop+room*.5+font*.34;
      const name=svg("text",{x:tx,y:nameY,"font-size":font,class:"region-name"},g,b.name);
      if(!fit(name,available)||!timing)return;
      const duration=offset(b.t1-b.t0),noteY=nameY+lineHeight;
      const note=svg("text",{x:tx,y:noteY,"font-size":sz,class:"block-note"},g,
        `${duration} · start +${offset(b.t0)}${b.parent?` · parent: ${byId.get(b.parent)?.name??b.parent}`:""}`);
      fit(note,available);
      const rad=clamp(height*.035,2,7),dotY=boxBottom-pad-rad,labelTop=noteY+lineHeight;
      if(labelTop+sz*.3>=dotY-rad||available<sz*8)return;
      visiblePages.add(b.id);
      const events=fetchEvents(b,lo,hi);
      let eventRight=right-pad,eventBottom=dotY-rad;
      const marked=b===picked&&mark!=null?s.get("mark"):null,address=marked??b.start;
      const fs=Math.min(16,sz),wide=available>=fs*30;
      const stackW=wide?available*.47:available,stackX=right-pad-stackW;
      // Wide boxes put stacks beside messages. Narrow boxes keep a message
      // row above the stack; dots always stay at their real time positions.
      const stackY=wide?labelTop:labelTop+lineHeight+fs;
      const slots=1+Math.floor((eventBottom-fs*.3-stackY)/(fs*1.3));
      if(address&&stackW>=fs*14&&slots>=3){
        visibleStacks.add(address);
        const stack=fetchStack(address);
        if(stack?.lines)stackPitch=Math.max(stackPitch,(stackY-boxTop+stack.lines.length*fs*1.3+fs*.3+pad+2*rad+1)/.76);
        stackBox(g,stack,address,marked&&marked!==b.start?"Event stack":"Start stack",
          stackX,stackY,stackW,slots,fs);
        if(wide)eventRight=stackX-pad;else eventBottom=stackY-fs;
      }
      if(!events)return;
      if(events.error){
        fit(svg("text",{x:tx,y:labelTop,"font-size":sz,class:"canvas-error"},g,events.error),eventRight-tx);
        svg("title",{},note,events.error);return;
      }
      if(events.more&&events.until<=hi){
        note.textContent=`${duration} · more events in span log`;fit(note,available);
      }
      const ends=[];
      for(const r of events.rows){
        const t=Number(BigInt(r.time_ns)-origin);if(t<lo||t>hi)continue;
        const cx=x(t),eg=svg("g",{class:r.overlaid?"span-event ex-hit":"span-event","data-event":r.address,"data-owner":b.id,tabindex:0,role:"button","aria-label":r.message},plot);
        svg("title",{},eg,`${offset(t)} · ${r.message}`);
        svg("circle",{cx,cy:dotY,r:rad},eg);
        if(r.address===b.start||r.address===b.end)continue;
        const label=svg("text",{"font-size":sz,class:"event-name"},eg,r.message);
        if(!fit(label,eventRight-tx))continue;
        const len=label.getComputedTextLength(),lx=clamp(cx-len/2,tx,eventRight-len);
        let line=0;while(line<ends.length&&ends[line]+pad>lx)line++;
        const ly=labelTop+line*lineHeight;
        if(ly+sz*.3>=eventBottom){label.remove();continue;}
        label.setAttribute("x",lx);label.setAttribute("y",ly);ends[line]=lx+len;
      }
    }
    const others=pickedVisible?visible.filter(b=>b!==picked):visible;
    if(pitch<14)cells=miniature(plot,others,win,x,y,pitch,w);
    else{cells.clear();for(const b of others)block(b,Math.max(b.t0,win.lo),Math.min(b.t1,win.hi));}
    if(pickedVisible)block(picked,Math.max(picked.t0,win.lo),Math.min(picked.t1,win.hi));
    for(const [cache,shown] of [[eventPages,visiblePages],[stacks,visibleStacks]]){
      for(const id of cache.keys()){
        if(cache.size<=64)break;
        if(!shown.has(id))cache.delete(id);
      }
    }
    if(mark!=null&&mark>=win.lo&&mark<=win.hi)svg("line",{x1:x(mark),x2:x(mark),y1:0,y2:h,class:"region-record"},plot);
    if(pointer&&!drag)hoverAt(document.elementFromPoint(...pointer),...pointer);
  }
  function hoverAt(target,x,y){
    const hit=target?.closest("[data-owner],[data-work-span]")?.dataset;
    let b=byId.get(hit?.owner??hit?.workSpan);
    if(!b&&target?.closest("[data-region]")){
      const rect=chart.getBoundingClientRect(),pitch=frame.h/(win.last-win.first);
      const row=win.first+(y-rect.top-frame.top)/pitch;
      const t=win.lo+(x-rect.left-frame.left)*(win.hi-win.lo)/frame.w;
      const candidate=rows[Math.floor(row)];
      if(pitch>=1&&candidate&&t>=candidate.t0&&t<=candidate.t1)b=candidate;
    }
    scope.hover(b??null);
  }
  function hit(target){return target.closest("[data-event],[data-work-span],[data-region]")?.dataset;}
  function activate(d,clientX){
    if(!d)return;
    if(d.event){openRecord(byId.get(d.owner),d.event);return;}
    if(d.region!=null){
      const r=cells.get(Number(d.region));
      if(r){
        let {lo,hi}=r;
        if(clientX!=null){
          const t=win.lo+(win.hi-win.lo)*(clientX-chart.getBoundingClientRect().left-frame.left)/frame.w;
          const width=Math.min(hi-lo,(win.hi-win.lo)*Math.min(.5,(r.last-r.first)/(win.last-win.first)));
          lo=clamp(t-width/2,lo,hi-width);hi=lo+width;
        }
        if(hi-lo>=(win.hi-win.lo)*.99&&r.last-r.first>=(win.last-win.first)*.99)zoom(2);
        else camera(lo,hi,r.first,r.last);
      }
      return;
    }
    const b=byId.get(d.workSpan);
    if(b){if(b!==picked)mark=null;picked=b;reveal(b);}
  }
  chart.onpointerdown=e=>{
    if(e.button!==0||drag)return;
    scope.reset();pointer=null;
    chart.focus({preventScroll:true});chart.setPointerCapture(e.pointerId);
    drag={id:e.pointerId,x:e.clientX,y:e.clientY,win,hit:hit(e.target),moved:false};
  };
  chart.onpointermove=e=>{
    if(!drag&&e.pointerType!=="touch"){
      pointer=[e.clientX,e.clientY];hoverAt(e.target,...pointer);return;
    }
    if(drag?.id!==e.pointerId)return;
    const dx=e.clientX-drag.x,dy=e.clientY-drag.y;drag.moved||=Math.abs(dx)+Math.abs(dy)>4;
    if(drag.moved){
      const o=drag.win,t=-dx*(o.hi-o.lo)/frame.w,r=-dy*(o.last-o.first)/frame.h;
      camera(o.lo+t,o.hi+t,o.first+r,o.last+r);
    }
  };
  chart.onpointerup=e=>{
    if(drag?.id!==e.pointerId)return;
    const d=drag;drag=null;
    if(d.moved||d.hit){lastBlank=null;if(!d.moved)activate(d.hit,d.x);return;}
    if(lastBlank&&e.timeStamp-lastBlank.time<450&&Math.hypot(d.x-lastBlank.x,d.y-lastBlank.y)<8){lastBlank=null;whole();}
    else lastBlank={time:e.timeStamp,x:d.x,y:d.y};
  };
  chart.onpointercancel=()=>{drag=null;};
  chart.onpointerleave=()=>{pointer=null;scope.hover(null);};
  chart.onfocusin=e=>{
    if(e.target===chart)return;
    const r=e.target.getBoundingClientRect();hoverAt(e.target,r.x+r.width/2,r.y+r.height/2);
  };
  chart.onfocusout=()=>scope.hover(null);
  chart.addEventListener("wheel",e=>{
    e.preventDefault();const rect=chart.getBoundingClientRect();
    zoom(2**clamp(-e.deltaY*(e.deltaMode===1?16:e.deltaMode===2?frame.h:1)/180,-2,2),
      clamp((e.clientX-rect.left-frame.left)/frame.w,0,1),clamp((e.clientY-rect.top-frame.top)/frame.h,0,1));
  },{passive:false});
  chart.onkeydown=e=>{
    if(e.metaKey||e.ctrlKey||e.altKey)return;
    if(["Enter"," "].includes(e.key)&&hit(e.target)){e.preventDefault();activate(hit(e.target));chart.focus();return;}
    const dt=(win.hi-win.lo)/4,dr=(win.last-win.first)/4;
    const actions={Home:whole,a:()=>scope.pin(),Escape:()=>{pointer=null;scope.reset();},"+":()=>zoom(1.6),"=":()=>zoom(1.6),"-":()=>zoom(1/1.6),
      ArrowLeft:()=>camera(win.lo-dt,win.hi-dt,win.first,win.last),ArrowRight:()=>camera(win.lo+dt,win.hi+dt,win.first,win.last),
      ArrowUp:()=>camera(win.lo,win.hi,win.first-dr,win.last-dr),ArrowDown:()=>camera(win.lo,win.hi,win.first+dr,win.last+dr),
      g:()=>layout("graph"),l:()=>layout("list"),t:()=>{if(picked)openRecord(picked,mark==null?null:s.get("mark"));}};
    if(Object.hasOwn(actions,e.key)){e.preventDefault();actions[e.key]();}
  };
  const saved=["wt0","wt1","wr0","wr1"].map(k=>s.has(k)?Number(s.get(k)):NaN);
  if(saved.every(Number.isFinite)&&saved[1]>saved[0]&&saved[3]>saved[2])
    camera(...saved,clamp(saved[3]-saved[2],.00001,1));
  else if(picked&&!(saved[0]===0&&saved[1]>=end))reveal(picked);
  else if(Number.isFinite(saved[0])&&Number.isFinite(saved[1])&&saved[1]>saved[0])camera(saved[0],saved[1],0,count);
  const observer=new ResizeObserver(redraw);observer.observe(chart);
  signal.addEventListener("abort",()=>{observer.disconnect();cancelAnimationFrame(raf);clearTimeout(timer);},{once:true});
  draw();chart.focus({preventScroll:true});
}
