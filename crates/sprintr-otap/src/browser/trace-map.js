// SPDX-License-Identifier: Apache-2.0
const W=1000,H=260,NS="http://www.w3.org/2000/svg";
const clamp=(n,lo,hi)=>n<lo?lo:n>hi?hi:n;
const size=n=>n>0n?n:1n;
const ratio=(n,d)=>Number(n*1000000n/size(d))/1000000;
const fraction=(n,f)=>n*BigInt(Math.round(f*1000000))/1000000n;
function svg(tag,attributes,parent){
  const node=document.createElementNS(NS,tag);
  for(const [key,value] of Object.entries(attributes))node.setAttribute(key,value);
  parent.append(node);return node;
}

export function traceMap(host,data,navigate){
  const read=v=>Object.fromEntries(Object.entries(v).map(([k,n])=>[k,BigInt(n)]));
  const world=read(data.world),win=read(data.window),pick=data.picked;
  const dx=win.hi-win.lo,dy=win.end-win.first;
  const x=t=>clamp(ratio(BigInt(t)-win.lo,dx)*W,0,W);
  const y=r=>ratio(BigInt(r)-win.first,dy)*H;
  const fit=(lo,w,min,max)=>{
    const width=clamp(w,1n,size(max-min));
    if(max===min)return [min,max];
    const start=clamp(lo,min,max-width);return [start,start+width];
  };
  const move=(left,width,top,height)=>{
    const [lo,hi]=fit(left,width,world.lo,world.hi);
    const [first,end]=fit(top,height,world.first,world.end);
    const full=lo===world.lo&&hi===world.hi&&first===world.first&&end===world.end;
    navigate({x0:full?null:String(lo-world.lo),x1:full?null:String(hi-world.lo),
      y0:full?null:String(first),y1:full?null:String(end)});
  };
  const zoom=(factor,fx=.5,fy=.5)=>{
    const width=size(fraction(dx,factor)),height=size(fraction(dy,factor));
    move(win.lo+fraction(dx-width,fx),width,win.first+fraction(dy-height,fy),height);
  };
  const pan=(fx,fy)=>move(win.lo+fraction(dx,fx),dx,win.first+fraction(dy,fy),dy);
  const zoomPick=()=>{
    const point=data.mark_ns==null?BigInt(pick.lo):BigInt(data.mark_ns);
    const a=clamp(BigInt(pick.lo),world.lo,point),b=clamp(BigInt(pick.hi),point,world.hi),lane=BigInt(pick.lane);
    const margin=size((b-a)/5n);
    move(a-margin,b-a+2n*margin,lane-12n,25n);
  };
  const tools=document.createElement("div");tools.className="map-tools";
  const button=(label,fn)=>{
    const b=document.createElement("button");b.type="button";b.textContent=label;b.onclick=fn;tools.append(b);
  };
  button("Whole trace",()=>move(world.lo,world.hi-world.lo,0n,world.end));
  button("Zoom in",()=>zoom(.5));button("Zoom out",()=>zoom(2));
  if(pick)button("Zoom to selected span",zoomPick);
  for(const [label,fx,fy] of [["Earlier",-.5,0],["Later",.5,0],["Up",0,-.5],["Down",0,.5]])button(label,()=>pan(fx,fy));
  host.append(tools);
  if(win.lo!==world.lo||win.hi!==world.hi||win.first!==0n||win.end!==world.end){
    const mini=svg("svg",{viewBox:`0 0 ${W} 36`,preserveAspectRatio:"none",class:"trace-locator",role:"img",
      "aria-label":"Current window and selection within the whole trace"},host);
    const wx=t=>W*ratio(BigInt(t)-world.lo,world.hi-world.lo),wy=r=>36*ratio(BigInt(r),world.end);
    svg("title",{},mini).textContent="Whole trace: outlined window, selected span in amber";
    svg("rect",{x:wx(win.lo),y:wy(win.first),width:Math.max(1,wx(win.hi)-wx(win.lo)),height:Math.max(1,wy(win.end)-wy(win.first)),class:"map-box"},mini);
    if(pick)svg("rect",{x:Math.min(W-2,wx(pick.lo)),y:Math.min(33,wy(pick.lane)),width:Math.max(2,wx(pick.hi)-wx(pick.lo)),height:3,class:"map-picked"},mini);
  }
  const note=document.createElement("p");note.className="meta";
  note.textContent=`Time runs left to right; rows ${win.first+1n}–${win.end} of ${world.end} are ordered by start. `+
    (data.geometry.bars?"One bar per span; a dot means no measured duration. ":"Density view: darker cells contain more spans. ")+
    "Drag a box or Ctrl-scroll to zoom; Shift-drag to pan. Click a bar to select it.";
  host.append(note);
  const graph=svg("svg",{viewBox:`0 0 ${W} ${H}`,preserveAspectRatio:"none",class:"trace-map",role:"group",
    tabindex:0,"aria-label":"Trace map. Plus or minus to zoom, arrow keys to pan, Home for whole trace."},host);
  svg("title",{},graph).textContent="Trace map: time by span start order";
  const lineHeight=clamp(H/Number(dy)*.7,.9,12);
  for(const bar of data.geometry.bars||[]){
    const yy=y(bar.lane)+H/Number(dy)/2,xx=x(bar.lo);
    const shape=bar.timed?svg("rect",{x:Math.min(xx,W-1),y:yy-lineHeight/2,width:Math.max(1,x(bar.hi)-xx),height:lineHeight},graph):
      svg("circle",{cx:xx,cy:yy,r:2},graph);
    shape.setAttribute("data-span",bar.span_id);
    svg("title",{},shape).textContent=`Span ${bar.span_id}, row ${BigInt(bar.lane)+1n}`;
  }
  if(data.geometry.density){
    const cells=data.geometry.density,max=Math.max(1,...cells.map(row=>Math.max(...row)));
    // Combine cells of similar density into at most eight vector paths.
    const paths=Array(8).fill(""),h=H/cells.length,w=W/cells[0].length;
    cells.forEach((row,j)=>row.forEach((n,i)=>{
      if(n)paths[Math.min(7,Math.floor(8*Math.log1p(n)/Math.log1p(max)))]+=`M${i*w},${j*h}h${w}v${h}h-${w}z`;
    }));
    paths.forEach((d,i)=>{if(d)svg("path",{d,opacity:(i+1)/8},graph);});
  }
  if(pick){
    const lane=BigInt(pick.lane),a=BigInt(pick.lo),b=BigInt(pick.hi);
    const visible=lane>=win.first&&lane<win.end&&b>=win.lo&&a<=win.hi;
    const selected=document.createElement("p");selected.className="map-selection";
    selected.textContent=`Selected: ${pick.name||pick.span_id} · row ${lane+1n}${visible?"":" · outside this window"}`;
    host.append(selected);
    if(visible){
      const yy=y(lane)+H/Number(dy)/2,xx=x(a),right=x(b);
      svg("line",{x1:0,x2:W,y1:yy,y2:yy,class:"map-guide"},graph);
      svg("rect",{x:clamp(xx-1,0,W-3),y:clamp(yy-2.5,0,H-5),width:Math.max(3,right-xx),height:5,class:"map-picked"},graph);
    }
  }
  if(data.mark_ns!=null&&BigInt(data.mark_ns)>=win.lo&&BigInt(data.mark_ns)<=win.hi){
    const xx=x(data.mark_ns);svg("line",{x1:xx,x2:xx,y1:0,y2:H,class:"map-marker"},graph);
  }
  let drag;
  const pos=e=>{const r=graph.getBoundingClientRect();return [clamp((e.clientX-r.left)/r.width,0,1),clamp((e.clientY-r.top)/r.height,0,1)];};
  let wheel=0,timer;
  graph.addEventListener("wheel",e=>{
    if(!e.ctrlKey&&!e.metaKey)return;
    e.preventDefault();
    const [fx,fy]=pos(e);wheel+=e.deltaY*(e.deltaMode===1?16:e.deltaMode===2?H:1);
    clearTimeout(timer);
    timer=setTimeout(()=>{if(graph.isConnected)zoom(2**clamp(wheel/180,-3,3),fx,fy);wheel=0;},100);
  },{passive:false});
  graph.onpointerdown=e=>{
    if(e.button!==0||drag)return;
    const [a,b]=pos(e);drag={a,b,pan:e.shiftKey,id:e.pointerId,span:e.target.closest("[data-span]")?.getAttribute("data-span")};
    graph.setPointerCapture(e.pointerId);
  };
  graph.onpointermove=e=>{
    if(!drag||drag.id!==e.pointerId)return;
    const [a,b]=pos(e);
    if(!drag.box)drag.box=svg("rect",{class:"map-box"},graph);
    for(const [k,v] of Object.entries({x:W*Math.min(a,drag.a),y:H*Math.min(b,drag.b),
      width:W*Math.abs(a-drag.a),height:H*Math.abs(b-drag.b)}))drag.box.setAttribute(k,v);
  };
  graph.onpointercancel=()=>{drag?.box?.remove();drag=null;};
  graph.onpointerup=e=>{
    if(!drag||drag.id!==e.pointerId)return;
    const d=drag;drag=null;d.box?.remove();const [a,b]=pos(e);
    if(Math.abs(a-d.a)*W<4&&Math.abs(b-d.b)*H<4){
      if(d.span){
        navigate({pick:d.span,mark:null,focus:null},false);
      }else if(data.geometry.density)zoom(.5,a,b);
    }else if(d.pan){pan(d.a-a,d.b-b);}
    else {
      // A horizontal-only or vertical-only drag zooms just that axis.
      const tx=Math.abs(a-d.a)*W>=4,ty=Math.abs(b-d.b)*H>=4;
      move(tx?win.lo+fraction(dx,Math.min(a,d.a)):win.lo,tx?size(fraction(dx,Math.abs(a-d.a))):dx,
        ty?win.first+fraction(dy,Math.min(b,d.b)):win.first,ty?size(fraction(dy,Math.abs(b-d.b))):dy);
    }
  };
  graph.onkeydown=e=>{
    const action={"+":()=>zoom(.5),"=":()=>zoom(.5),"-":()=>zoom(2),ArrowLeft:()=>pan(-.5,0),
      ArrowRight:()=>pan(.5,0),ArrowUp:()=>pan(0,-.5),ArrowDown:()=>pan(0,.5),Home:()=>move(world.lo,world.hi-world.lo,0n,world.end)}[e.key];
    if(typeof action==="function"){e.preventDefault();action();}
  };
}
