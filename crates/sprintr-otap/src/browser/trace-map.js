// SPDX-License-Identifier: Apache-2.0
const NS="http://www.w3.org/2000/svg";
const clamp=(v,lo,hi)=>Math.max(lo,Math.min(v,hi));
const read=w=>Object.fromEntries(Object.entries(w).map(([k,v])=>[k,BigInt(v)]));
function svg(tag,attrs,parent){
  const e=document.createElementNS(NS,tag);
  for(const [k,v] of Object.entries(attrs))e.setAttribute(k,v);
  parent.append(e);return e;
}
function html(tag,cls,parent,text){
  const e=document.createElement(tag);e.className=cls;
  if(text!=null)e.textContent=text;
  parent.append(e);return e;
}

// Native scroll offsets are the camera. The SVG is always the entire trace;
// scrolling and pointer movement never replace it or navigate to another page.
export function traceMap(host,data,{initial,roles,role,load,save,select,open,signal}){
  const world=read(data.world),n=Number(world.end),dt=Number(world.hi-world.lo);
  const picked=data.picked,mark=data.mark_ns;
  const box=html("div","trace-workspace",host),tools=html("div","map-tools",box);
  function button(text,run){
    const b=html("button","",tools,text);b.type="button";b.onclick=run;return b;
  }
  const btnFocus=button("Zoom to selected span",focusSpan);
  btnFocus.disabled=!picked;
  button("Whole trace",()=>frame(0,0,1,1));
  button("−",()=>zoom(1/1.5)).setAttribute("aria-label","Zoom out");
  button("+",()=>zoom(1.5)).setAttribute("aria-label","Zoom in");
  const full=button("Full screen",async()=>{
    try {if(document.fullscreenElement===box)await document.exitFullscreen();else await box.requestFullscreen();}
    catch(e){status.textContent=`Full screen unavailable: ${e.message}`;}
  });
  if(!document.fullscreenEnabled)full.hidden=true;
  document.addEventListener("fullscreenchange",()=>{full.textContent=document.fullscreenElement===box?"Exit full screen":"Full screen";},{signal});
  const label=html("label","map-role",tools,"Label rows by ");
  const choice=html("select","",label);
  choice.add(new Option("Recorded span name",""));
  for(const {role:name} of roles)choice.add(new Option(name,name));
  choice.value=role||"";choice.onchange=()=>select({label_role:choice.value||null});
  if(!roles.length)label.hidden=true;
  if(picked)button("Span timeline",()=>open(picked));

  const ruler=html("div","trace-ruler",box);
  const viewport=html("div","trace-scroll",box);
  viewport.tabIndex=0;viewport.setAttribute("role","region");
  viewport.setAttribute("aria-label","Trace canvas. Scroll or drag to pan, Ctrl-scroll to zoom, plus and minus to zoom, Home to fit.");
  const graph=svg("svg",{class:"trace-map","aria-label":"Spans in start-time order"},viewport);
  const coarse=svg("g",{class:"canvas-density"},graph),ink=svg("g",{class:"canvas-spans"},graph);
  const overlay=svg("g",{class:"canvas-overlay"},graph);
  const status=html("p","meta canvas-status",box);
  const locator=svg("svg",{class:"trace-locator",viewBox:"0 0 1000 32",preserveAspectRatio:"none",role:"img",
    "aria-label":"Viewport and selected span within the whole trace"},box);
  const locBox=svg("rect",{class:"map-box"},locator);
  const badge=html("p","map-selection",box);
  badge.textContent=picked?`Selected: ${picked.name||picked.span_id} · row ${BigInt(picked.lane)+1n} of ${n}`:"Click a span to select it.";
  if(mark!=null)badge.append(" · dashed line: selected record");
  html("span","meta",badge,"Scroll in either direction or drag to pan. Pinch or Ctrl-scroll to zoom at the pointer.");

  const timeX=t=>dt===0?0:Number(BigInt(t)-world.lo)/dt;
  const pickX=picked?timeX(mark??picked.lo):0;
  if(picked)svg("rect",{x:Math.min(996,1000*timeX(picked.lo)),y:Math.min(29,32*Number(picked.lane)/n),
    width:Math.max(4,1000*(timeX(picked.hi)-timeX(picked.lo))),height:3,class:"map-picked"},locator);

  // Cap the browser's physical scroll surface below engine layout limits. The
  // logical coordinates, including dense server tiles, remain in trace units.
  const MAX_PX=8000000;
  let w=1,h=1,raf=0,timer=0,pending=null,generation=0,paintedScale="";
  const fullTile={win:world,geometry:data.geometry};
  let tile=fullTile;
  const vw=()=>Math.max(1,viewport.clientWidth),vh=()=>Math.max(1,viewport.clientHeight);
  function resize(wantedW,wantedH){
    w=Math.round(clamp(wantedW,vw(),MAX_PX));h=Math.round(clamp(wantedH,vh(),MAX_PX));
    graph.setAttribute("width",w);graph.setAttribute("height",h);
  }
  function frame(cx,cy,fx,fy){
    resize(vw()/Math.max(fx,1/MAX_PX),vh()/Math.max(fy,1/MAX_PX));
    viewport.scrollTo(cx*w-vw()/2,cy*h-vh()/2);schedule();
  }
  function focusSpan(){
    if(!picked)return;
    const a=Math.min(timeX(picked.lo),pickX),b=Math.max(timeX(picked.hi),pickX);
    frame((a+b)/2,(Number(picked.lane)+.5)/n,Math.min(1,Math.max(b-a,.0001)*1.5),Math.min(1,vh()/(n*23)));
  }
  function zoom(factor,x=vw()/2,y=vh()/2){
    const ax=(viewport.scrollLeft+x)/w,ay=(viewport.scrollTop+y)/h;
    resize(w*factor,h*factor);viewport.scrollTo(ax*w-x,ay*h-y);schedule();
  }
  function rect(e,x,y,width,height){
    for(const [k,v] of Object.entries({x,y,width,height}))e.setAttribute(k,v);
  }
  function density(group,t){
    group.replaceChildren();
    const grid=t.geometry.density;if(!grid)return;
    const value=Math.max(1,...grid.map(r=>Math.max(...r))),paths=Array(8).fill("");
    grid.forEach((row,j)=>row.forEach((count,i)=>{
      if(count)paths[Math.min(7,Math.floor(8*Math.log1p(count)/Math.log1p(value)))]+=`M${i},${j}h1v1h-1z`;
    }));
    const left=timeX(t.win.lo)*w,top=Number(t.win.first)*h/n;
    const g=svg("g",{transform:`translate(${left} ${top}) scale(${Math.max(1,(timeX(t.win.hi)-timeX(t.win.lo))*w)/grid[0].length} ${Number(t.win.end-t.win.first)*h/n/grid.length})`},group);
    paths.forEach((d,i)=>{if(d)svg("path",{d,opacity:(i+1)/8},g);});
  }
  function camera(pad=0){
    const bounds=(pos,visible,total)=>[clamp((pos-pad*visible)/total,0,1),clamp((pos+(1+pad)*visible)/total,0,1)];
    const [a,b]=bounds(viewport.scrollLeft,vw(),w),[c,d]=bounds(viewport.scrollTop,vh(),h);
    return {lo:world.lo+BigInt(Math.floor(a*dt)),hi:b===1?world.hi:world.lo+BigInt(Math.floor(b*dt)),first:BigInt(Math.floor(c*n)),end:BigInt(Math.max(1,Math.ceil(d*n)))};
  }
  const params=r=>({x0:String(r.lo-world.lo),x1:String(r.hi-world.lo),y0:String(r.first),y1:String(r.end)});
  function render(){
    raf=0;
    const left=viewport.scrollLeft,top=viewport.scrollTop,c=camera(),pitch=h/n;
    const scale=`${w}:${h}`;
    if(paintedScale!==scale){density(coarse,fullTile);paintedScale=scale;}
    ink.replaceChildren();
    // Hide the coarse background inside a refined tile (including empty areas).
    if(tile!==fullTile){
      svg("rect",{x:timeX(tile.win.lo)*w,y:Number(tile.win.first)*pitch,
        width:Math.max(1,(timeX(tile.win.hi)-timeX(tile.win.lo))*w),height:Number(tile.win.end-tile.win.first)*pitch,class:"canvas-paper"},ink);
      if(tile.geometry.density)density(svg("g",{},ink),tile);
    }
    for(const bar of tile.geometry.bars||[]){
      const lane=BigInt(bar.lane);
      if(lane<c.first||lane>=c.end||BigInt(bar.hi)<c.lo||BigInt(bar.lo)>c.hi)continue;
      const a=timeX(bar.lo)*w,b=timeX(bar.hi)*w,y=(Number(lane)+.5)*pitch;
      const g=svg("g",{"data-span":bar.span_id,class:bar.matched?"canvas-hit":""},ink);
      svg("title",{},g).textContent=[bar.context_label,bar.name||bar.span_id,`row ${lane+1n}`].filter(Boolean).join(" · ");
      const height=clamp(.65*pitch,1,16);
      if(bar.timed)svg("rect",{x:a,y:y-height/2,width:Math.max(2,b-a),height,rx:Math.min(2,height/3)},g);
      else svg("circle",{cx:a,cy:y,r:2},g);
      if(pitch>=13){
        const x=clamp(Math.max(a,left)+4,left+3,left+vw()-12);
        svg("text",{x,y:y+4},g).textContent=bar.context_label?`${bar.context_label} · ${bar.name||bar.span_id}`:bar.name||bar.span_id;
      }
    }
    overlay.replaceChildren();
    if(picked){
      const y=(Number(picked.lane)+.5)*pitch,x=timeX(picked.lo)*w;
      svg("line",{x1:left,x2:left+vw(),y1:y,y2:y,class:"map-guide"},overlay);
      svg("rect",{x:Math.min(x,w-3),y:y-2,width:Math.max(3,(timeX(picked.hi)-timeX(picked.lo))*w),height:4,class:"map-picked"},overlay);
    }
    if(mark!=null){const x=timeX(mark)*w;svg("line",{x1:x,x2:x,y1:top,y2:top+vh(),class:"map-marker"},overlay);}
    rect(locBox,1000*left/w,32*top/h,1000*vw()/w,32*vh()/h);
    const offset=t=>`${(Number(t-world.lo)/1e6).toLocaleString(undefined,{maximumFractionDigits:3})} ms`;
    ruler.textContent=`${offset(c.lo)} – ${offset(c.hi)} from trace start`;
    status.textContent=`Rows ${c.first+1n}–${c.end} of ${n} · ${tile.geometry.density?"density view":"individual spans"}`;
  }
  function schedule(){
    if(signal.aborted)return;
    if(!raf)raf=requestAnimationFrame(render);
    clearTimeout(timer);timer=setTimeout(settled,150);
  }
  async function settled(){
    if(!box.isConnected||signal.aborted)return;
    const c=camera(),prior=tile.win;
    save(params(c));
    if(!fullTile.geometry.density)return;
    const region=camera(.4);
    const contained=c.lo>=prior.lo&&c.hi<=prior.hi&&c.first>=prior.first&&c.end<=prior.end;
    const smallEnough=(prior.hi-prior.lo)<=4n*(region.hi-region.lo+1n)&&(prior.end-prior.first)<=4n*(region.end-region.first);
    if(contained&&(tile.geometry.bars||smallEnough))return;
    const id=++generation;pending?.abort();pending=new AbortController();
    try{
      const fresh=await load(params(region),pending.signal);
      if(!signal.aborted&&id===generation){tile={win:read(fresh.window),geometry:fresh.geometry};render();}
    }catch(e){if(!signal.aborted&&id===generation&&e.name!=="AbortError")status.textContent=`Could not load span detail: ${e.message}`;}
  }
  function local(e){const r=viewport.getBoundingClientRect();return [e.clientX-r.left,e.clientY-r.top];}
  viewport.addEventListener("wheel",e=>{
    if(!e.ctrlKey&&!e.metaKey)return; // ordinary wheel and trackpad use native two-axis scrolling
    e.preventDefault();zoom(2**clamp(-e.deltaY*(e.deltaMode===1?16:e.deltaMode===2?vh():1)/220,-2,2),...local(e));
  },{passive:false});
  let drag=null;
  graph.onpointerdown=e=>{
    if(e.button!==0||drag)return;
    viewport.focus({preventScroll:true});graph.setPointerCapture(e.pointerId);
    drag={id:e.pointerId,x:e.clientX,y:e.clientY,left:viewport.scrollLeft,top:viewport.scrollTop,span:e.target.closest("[data-span]")?.dataset.span,moved:false};
    graph.classList.add("grabbing");
  };
  graph.onpointermove=e=>{
    if(!drag||drag.id!==e.pointerId)return;
    const dx=e.clientX-drag.x,dy=e.clientY-drag.y;drag.moved||=Math.abs(dx)+Math.abs(dy)>4;
    if(drag.moved)viewport.scrollTo(drag.left-dx,drag.top-dy);
  };
  const release=()=>{drag=null;graph.classList.remove("grabbing");};
  graph.onpointercancel=release;
  graph.onpointerup=e=>{
    if(!drag||e.pointerId!==drag.id)return;
    const {span,moved}=drag;release();
    if(!moved&&span){const bar=tile.geometry.bars?.find(b=>b.span_id===span);select({...params(camera()),pick:span,mark:null,focus:bar?.start_record||bar?.end_record||null});}
    else if(!moved&&tile.geometry.density)zoom(2,...local(e));
  };
  viewport.onkeydown=e=>{
    const actions={"+":()=>zoom(1.5),"=":()=>zoom(1.5),"-":()=>zoom(1/1.5),Home:()=>frame(0,0,1,1),
      ArrowLeft:()=>viewport.scrollBy(-vw()/4,0),ArrowRight:()=>viewport.scrollBy(vw()/4,0),
      ArrowUp:()=>viewport.scrollBy(0,-vh()/4),ArrowDown:()=>viewport.scrollBy(0,vh()/4)};
    if(Object.hasOwn(actions,e.key)){e.preventDefault();actions[e.key]();}
  };
  locator.onclick=e=>{
    const r=locator.getBoundingClientRect();
    viewport.scrollTo(w*clamp((e.clientX-r.left)/r.width,0,1)-vw()/2,h*clamp((e.clientY-r.top)/r.height,0,1)-vh()/2);
  };
  const restored=initial&&read(initial);
  if(restored){
    frame((timeX(restored.lo)+timeX(restored.hi))/2,Number(restored.first+restored.end)/(2*n),
      dt?Number(restored.hi-restored.lo)/dt:1,Number(restored.end-restored.first)/n);
  }else{
    frame(picked?pickX:.25,picked?(Number(picked.lane)+.5)/n:0,.5,Math.min(1,vh()/(n*23)));
  }
  viewport.onscroll=schedule;
  let lastW=vw(),lastH=vh();
  const observer=new ResizeObserver(()=>{
    const a=vw(),b=vh();if(a===lastW&&b===lastH)return;
    const cx=(viewport.scrollLeft+lastW/2)/w,cy=(viewport.scrollTop+lastH/2)/h;
    const fx=lastW/w,fy=lastH/h;lastW=a;lastH=b;frame(cx,cy,fx,fy);
  });
  observer.observe(viewport);
  signal.addEventListener("abort",()=>{observer.disconnect();cancelAnimationFrame(raf);clearTimeout(timer);pending?.abort();},{once:true});
  render();
}
