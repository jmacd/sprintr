// SPDX-License-Identifier: Apache-2.0
const NS="http://www.w3.org/2000/svg";
const clamp=(n,lo,hi)=>Math.max(lo,Math.min(hi,n));
const typeOf=key=>key.split(":",1)[0];
const defId=(guid,key)=>`${guid}:${key}`;
const spanKey=(trace,span)=>`span:${JSON.stringify([[trace],[span]])}`;
const stackId=(guid,stack)=>defId(guid,`log.stack:${stack}`);
const titleOf=n=>n.label||n.key||n.id;

function decodeTarget(ref){
  const i=ref.indexOf("/defs/");
  if(i<0)return ref;
  const guid=ref.slice(0,i).split("/")[2];
  return defId(guid,decodeURIComponent(ref.slice(i+6)).replaceAll("~1","/").replaceAll("~0","~"));
}

// Events are log.record entities. Definitions are keyed by execution and
// recorded key, not by their first publication address or their display text.
export function graphModel(trace,bars,facts){
  const nodes=new Map(),edges=new Map(),defs=new Map(),expanded=new Set();
  function node(id,type,ts,extra={}){
    if(!nodes.has(id))nodes.set(id,{id,type,ts,adj:[],...extra});
    return nodes.get(id);
  }
  function edge(a,b,role){
    if(!a||!b)return;
    const key=JSON.stringify([a.id,role,b.id]);if(edges.has(key))return;
    const e={a,b,role};edges.set(key,e);a.adj.push(e);if(a!==b)b.adj.push(e);
  }
  for(const d of facts.definitions){
    const key=d.field.slice(5),id=defId(d.guid,key);
    const ts=BigInt(d.time_ns),prior=defs.get(id);
    if(!prior||ts<prior.ts||(ts===prior.ts&&d.address<prior.origin)){
      const body=d.body.startsWith("[")?{preview:d.body}:JSON.parse(d.body);
      defs.set(id,{key,guid:d.guid,origin:d.address,body,ts,when:"First definition"});
    }
  }
  function definition(guid,key,ts){
    const id=defId(guid,key),d=defs.get(id),type=typeOf(key);
    const display=d?.body?.["display.name"];
    const n=node(id,type,d?.ts??null,{...d,guid,key,label:typeof display==="string"?display:d?.body?.msg||key,missing:!d});
    if(!d||expanded.has(id))return n;
    expanded.add(id);
    const schema=(r,role)=>edge(n,definition(guid,`log.relation:${r}`,ts),role);
    if(type!=="log.relation")schema(type,"type");
    const body=d.body;
    if(type==="log.statement"){
      for(const binding of body.refs||[])for(const [r,v] of Object.entries(binding))schema(r,`argument ${v.$arg}`);
      for(const [r,v] of Object.entries(body.attrs||{})){
        schema(r,"attribute");edge(n,definition(guid,`${r}:${v}`,ts),r);
      }
    }else if(type==="log.relation"){
      if(body.type?.entity)schema(body.type.entity,"target type");
      for(const k of body.id_keys||[])schema(k,"identity key");
      if(body.scope_entity_type)schema(body.scope_entity_type,"identity scope");
    }
    return n;
  }
  const events=facts.events.map(r=>{
    const ts=BigInt(r.time_ns),bar=bars.get(r.span_id);
    const e=node(r.address,"log.record",ts,{r,guid:r.guid,when:"Event",label:`record ${r.address.split("/").at(-1)}`});
    const stmt=definition(r.guid,`log.statement:${r.stmt}`,ts);
    e.label=stmt.body?.msg||e.label;
    edge(e,stmt,"statement");edge(e,definition(r.guid,`log.thread:${r.thread}`,ts),"thread");
    const tr=definition(r.guid,`trace:${JSON.stringify([[trace]])}`,ts);edge(e,tr,"trace");
    if(r.span_id){
      const span=definition(r.guid,spanKey(trace,r.span_id),ts);
      span.span=r.span_id;span.label=bar?.name||span.label;
      edge(e,span,"span");edge(span,tr,"trace");
      const parent=span.body?.["parent.span_id"];
      if(parent)edge(span,definition(r.guid,spanKey(trace,parent),ts),"parent");
    }
    if(r.stack!=null){
      e.stack=stackId(r.guid,r.stack);
      edge(e,node(e.stack,"log.stack",ts,{guid:r.guid,key:`log.stack:${r.stack}`,label:`Stack ${r.stack}`}),"captured stack");
      edge(nodes.get(e.stack),definition(r.guid,"log.relation:log.stack",ts),"type");
    }
    return e;
  }).sort((a,b)=>a.ts<b.ts?-1:a.ts>b.ts?1:a.id.localeCompare(b.id));
  for(const d of facts.definitions){
    const e=nodes.get(d.address);
    if(e?.r)edge(e,definition(d.guid,d.field.slice(5),e.ts),"defines");
  }
  for(const s of facts.stacks){
    const stack=nodes.get(stackId(s.guid,s.stack));if(!stack)continue;
    stack.ts=BigInt(s.time_ns);stack.when="First captured";stack.frames=s.symbols;stack.label=`Stack ${s.stack} · ${s.frames.length} frames`;
    s.frames.forEach((pc,i)=>{
      const key=`log.source:${pc}`;
      const {label,full}=s.symbols[i];
      const frame=node(defId(s.guid,key),"log.source",stack.ts,{guid:s.guid,key,label,frame:full,when:"First seen in these stacks"});
      if(stack.ts<frame.ts)frame.ts=stack.ts;
      edge(stack,frame,`frame ${i+1}`);
    });
  }
  for(const l of facts.links){
    const e=nodes.get(l.address);if(!e)continue;
    const id=decodeTarget(l.target),i=id.indexOf(":");
    const to=l.target.includes("/defs/")?(l.target_record?definition(id.slice(0,i),id.slice(i+1),e.ts):
      node(l.target,typeOf(id.slice(i+1)),null,{key:l.target,label:`Unresolved: ${id.slice(i+1)}`,missing:true})):
      node(id,"log.record",l.target_time!=null?BigInt(l.target_time):null,{key:id,origin:l.target_time!=null?id:null,
        label:`record ${id.split("/").at(-1)}`,external:true,when:"Event"});
    const role=l.field.startsWith("context.")?l.field.slice(8):l.role;
    edge(e,to,role);
    if(l.target_record&&l.target.includes("/defs/")){
      // One logical identity can have several definition origins. Only offer
      // an exact-reference pivot when it identifies all uses in this trace.
      if(to.reference===undefined)to.reference=l.target;
      else if(to.reference!==l.target)to.reference=null;
    }
    if(l.field.startsWith("context."))edge(e,definition(e.guid,`log.relation:${role}`,e.ts),"context schema");
  }
  // A referenced definition may have been published before this trace. Its
  // actual origin record is navigable, but is not a member event of the trace.
  for(const n of [...nodes.values()]){
    if(n.origin&&n.key&&n.type!=="log.record"&&defs.has(n.id)){
      const e=node(n.origin,"log.record",n.ts,{guid:n.guid,key:n.origin,origin:n.origin,
        label:`definition record ${n.origin.split("/").at(-1)}`,when:"Event",external:true});
      edge(e,n,"defines");
    }
  }
  return {nodes,edges,events};
}

function svg(tag,attrs,parent,text){
  const e=document.createElementNS(NS,tag);
  for(const [k,v] of Object.entries(attrs))e.setAttribute(k,v);
  if(text!=null)e.textContent=text;parent.append(e);return e;
}
function html(tag,cls,parent,text){
  const e=document.createElement(tag);e.className=cls;if(text!=null)e.textContent=text;parent.append(e);return e;
}

// Join measurements by record address, never by message text, path or timing.
async function objectReads(host,n,bars,root,measurements,waterfallHref,signal){
  const note=html("p","meta",host,"Reading byte intervals…"),values=new Map();
  const keys=["watertown.io.offset","watertown.io.bytes_read","watertown.io.size"];
  let after="",field="",page;
  do{
    page=await measurements(n.reference,after,field,signal);
    if(signal.aborted)return;
    for(const r of page.rows){
      after=r.address;field=r.field;
      if(!keys.includes(field))continue;
      if(r.occurrences!==1)throw Error(`Ambiguous ${field} on ${after}`);
      if(!values.has(after))values.set(after,new Map());
      values.get(after).set(field,BigInt(r.number));
    }
  }while(page.more);
  const reads=[];
  for(const {a,b,role} of n.adj){
    if(b!==n||role!=="watertown.io.target"||!a.r?.span_id)continue;
    const v=values.get(a.id);
    if(!v?.has(keys[1]))continue;
    const [start,len,size]=keys.map(k=>v.get(k));
    if(start==null||size==null||start<0n||len<0n||start+len>size)throw Error(`Invalid byte interval on ${a.id}`);
    if(len>0n)reads.push({a,start,len,size});
  }
  if(!reads.length){note.textContent="No returned bytes in this trace.";return;}
  reads.sort((x,y)=>x.a.ts<y.a.ts?-1:x.a.ts>y.a.ts?1:x.a.id.localeCompare(y.a.id));
  const last=new Map();
  let lo=reads[0].a.ts,hi=reads.at(-1).a.ts,extent=0n,total=0n;
  for(const r of reads){
    const id=r.a.r.span_id,bar=bars.get(id);
    // Stream chunks end at delivery. Only the first starts at request time.
    const from=last.get(id)??(bar?.timed?BigInt(bar.lo):r.a.ts);
    r.from=from<r.a.ts?from:r.a.ts;last.set(id,r.a.ts);
    if(r.from<lo)lo=r.from;
    if(r.size>extent)extent=r.size;
    total+=r.len;
  }
  note.textContent=`${last.size} ${last.size===1?"request":"requests"} · ${total.toLocaleString()} logical bytes returned`;
  const whole=reads.filter(r=>r.len===r.size).length;
  html("p","meta",host,`Time → · Byte offset ↓ · ${whole} whole (teal), ${reads.length-whole} partial (amber)`);
  const chart=svg("svg",{class:"object-reads",viewBox:"0 0 320 194",role:"group","aria-label":"Returned byte ranges over time"},host);
  const ms=t=>`${+(Number(t-root)/1e6).toFixed(3)} ms`;
  const x=t=>54+254*Number(t-lo)/(Number(hi-lo)||1),y=b=>12+148*Number(b)/Number(extent);
  svg("rect",{x:54,y:12,width:254,height:148,class:"read-area"},chart);
  for(const b of [0n,extent]){
    const label=b<1000000n?b.toString():Number(b).toExponential(1);
    svg("title",{},svg("text",{x:49,y:y(b)+4,"text-anchor":"end"},chart,label),`${b} bytes`);
  }
  svg("text",{x:54,y:181},chart,ms(lo));
  svg("text",{x:308,y:181,"text-anchor":"end"},chart,ms(hi));
  const list=html("details","read-links",host);
  html("summary","",list,"Byte intervals · open in waterfall");
  for(const {a,from,start,len,size} of reads){
    const href=waterfallHref(a.r.span_id,a.id);
    const desc=`${ms(a.ts)} · [${start}, ${start+len}) of ${size} bytes`;
    const link=svg("a",{href,"aria-label":desc},chart);
    svg("title",{},link,desc);
    svg("rect",{x:x(from),y:y(start),width:Math.max(2,x(a.ts)-x(from)),height:Math.max(1,y(start+len)-y(start)),
      class:len===size?"read-whole":"read-part"},link);
    html("a","",list,desc).href=href;
  }
}

export async function entityCanvas(host,data,s,{load,geometry,detail,messages,measurements,waterfallHref,save,open,related,signal}){
  const panel=html("div","trace-workspace graph-workspace",host),tools=html("div","map-tools",panel);
  const status=html("p","meta",panel,"Reading the selected trace…");
  const stage=html("div","graph-stage",panel),viewport=html("div","trace-scroll",stage);
  viewport.tabIndex=0;viewport.setAttribute("role","region");
  viewport.setAttribute("aria-label","Trace entity graph. Scroll to zoom, drag to pan. Click a point for detail; Home fits the trace.");
  const scene=svg("svg",{class:"trace-map entity-map",role:"group","aria-label":"Vertical event waterfall and shared entity columns"},viewport);
  const facts={};
  for(const layer of ["events","links","definitions","stacks"]){
    const rows=[];let page,after,after_field;
    do{
      page=await load(layer,after,after_field);if(signal.aborted)return;
      rows.push(...page.rows);const last=page.rows.at(-1);after=last?.address;after_field=last?.field;
      status.textContent=`Reading ${layer}: ${rows.length.toLocaleString()}`;
    }while(page.more);
    facts[layer]=rows;
  }
  const bars=new Map();
  async function collect(tile){
    if(tile.geometry.bars){for(const b of tile.geometry.bars)bars.set(b.span_id,b);return;}
    // At most one span per stable start-order lane. Split dense input in
    // disjoint ranges; never mistake an occupancy cell for a span or event.
    const w=tile.window,mid=(BigInt(w.first)+BigInt(w.end))/2n;
    for(const [first,end] of [[w.first,String(mid)],[String(mid),w.end]]){
      if(signal.aborted)return;
      await collect(await geometry({x0:"0",x1:String(BigInt(data.world.hi)-BigInt(data.world.lo)),y0:first,y1:end}));
    }
  }
  await collect(data);if(signal.aborted)return;
  const {events,nodes,edges}=graphModel(s.get("chart"),bars,facts);
  const laneEnds=[];
  const spans=[...bars.values()].sort((a,b)=>Number(a.lane)-Number(b.lane));
  for(const b of spans){
    const start=BigInt(b.lo),end=BigInt(b.hi);
    let lane=laneEnds.findIndex(t=>t<start);if(lane<0)lane=laneEnds.length;
    laneEnds[lane]=end;b.track=lane;
  }
  const tracks=Math.max(1,laneEnds.length);
  const ranks=["log.statement","log.stack","log.source","log.thread","span","trace","log.relation","log.level","log.kind","log.record"];
  const columns=new Map();
  for(const n of nodes.values()){
    if(n.r)continue;
    if(!columns.has(n.type))columns.set(n.type,[]);
    columns.get(n.type).push(n);
  }
  const types=[...columns.keys()].sort((a,b)=>(ranks.includes(a)?ranks.indexOf(a):99)-(ranks.includes(b)?ranks.indexOf(b):99)||a.localeCompare(b));
  const traceNode=[...nodes.values()].filter(n=>n.key===`trace:${JSON.stringify([[s.get("chart")]])}`&&n.origin&&n.ts!=null)
    .sort((a,b)=>a.ts<b.ts?-1:a.ts>b.ts?1:0)[0];
  const starts=!!traceNode&&spans.some(b=>b.start_record===traceNode.origin);
  const root=starts?traceNode.ts:BigInt(data.world.lo),end=BigInt(data.world.hi);
  const known=[...nodes.values()].filter(n=>n.ts!=null);
  const begin=known.reduce((t,n)=>n.ts<t?n.ts:t,root);
  const last=known.reduce((t,n)=>n.ts>t?n.ts:t,end);
  const beforeRoot=known.filter(n=>n.ts<root).length;
  const pre=begin<root?Math.max(500,Math.min(2800,beforeRoot*30)):0;
  const post=last>end?550:0;
  const preTop=70,traceH=Math.max(900,events.length*10),rootY=preTop+pre,traceEndY=rootY+traceH;
  const unknownY=traceEndY+post+120;
  const baseH=known.length<nodes.size?unknownY+100:traceEndY+post+70;
  const timeY=t=>t==null?unknownY:t<root?preTop+pre*Number(t-begin)/Number(root-begin):
    t>end?traceEndY+post*Number(t-end)/Number(last-end):
    rootY+traceH*Number(t-root)/(Number(end-root)||1);
  const water=480,groups=[];
  const spanX=b=>42+(b.track+.5)*(water-85)/tracks;
  for(const e of events){e.x=bars.has(e.r.span_id)?spanX(bars.get(e.r.span_id)):28;e.y=timeY(e.ts);}
  let baseW=water;
  types.forEach(type=>{
    const list=columns.get(type);
    list.sort((a,b)=>timeY(a.ts)-timeY(b.ts)||a.id.localeCompare(b.id));
    const slots=[],start=baseW;
    for(const n of list){
      n.y=timeY(n.ts);
      let j=slots.findIndex(y=>y<=n.y);if(j<0)j=slots.length;
      n.x=start+16+j*224;
      slots[j]=n.y+(n.frames?Math.max(24,(n.frames.length+2)*12):20);
    }
    baseW+=Math.max(1,slots.length)*224+32;groups.push({type,start,end:baseW});
  });
  const target=s.get("entity");
  let selected=nodes.get(target)||(target&&nodes.get(decodeTarget(target)))||nodes.get(s.get("mark"))||nodes.get(s.get("focus"));
  if(!selected&&data.picked)selected=nodes.get(data.picked.start_record||data.picked.end_record);
  const DETAIL=1.6;
  let scale=1,w=0,h=0,raf=0,timer=0,drag,lookup,details=null,initial=true,loadingText=false;
  let cx=1,cy=1;
  const captions=new Map();
  const edgesLayer=svg("g",{class:"graph-edges"},scene),ink=svg("g",{},scene),headers=svg("g",{class:"graph-headings"},scene);
  const inspector=html("div","graph-inspector",stage);
  inspector.setAttribute("role","region");inspector.setAttribute("aria-label","Selection details");
  html("h3","",inspector,"Selection details");
  const badge=html("p","map-selection",inspector),meta=html("p","meta",inspector);
  const shortcuts=html("div","graph-actions",inspector),reads=html("div","",inspector),properties=html("div","graph-properties",inspector);
  const nav=html("div","graph-nav",inspector);
  const btn=(name,fn)=>{const b=html("button","",tools,name);b.type="button";b.onclick=fn;return b;};
  btn("Whole trace",fit);btn("Zoom out",()=>stepZoom(-1));btn("Zoom in",()=>stepZoom(1));
  const find=btn("Zoom to detail",focusDetail);
  const zoomLabel=html("label","graph-zoom",tools,"Zoom"),slider=html("input","",zoomLabel);
  slider.type="range";slider.min="0";slider.max="100";slider.step="any";slider.value="0";
  slider.setAttribute("aria-label","Graph zoom from overview to detail");
  slider.oninput=()=>zoomAtSelection(minScale()*(maxScale()/minScale())**(Number(slider.value)/100));
  const full=btn("Full screen",async()=>{try{if(document.fullscreenElement===panel)await document.exitFullscreen();else await panel.requestFullscreen();}catch(e){status.textContent=e.message;}});
  if(!document.fullscreenEnabled)full.hidden=true;
  const eventsLink=html("button","",inspector,"Open full record");eventsLink.type="button";
  eventsLink.onclick=()=>{if(selected?.r)open(selected.id);else if(selected?.origin)open(selected.origin);};
  const appTypes=types.filter(t=>!ranks.includes(t)&&columns.get(t).some(n=>n.body));
  let entities;
  if(appTypes.length){
    const field=html("label","graph-entities",tools,"Application entities");
    entities=html("select","",field);entities.add(new Option("Choose an entity…",""));
    for(const t of appTypes){
      const group=html("optgroup","",entities);group.label=t;
      const instances=columns.get(t).filter(n=>n.body),labels=new Set(),duplicates=new Set();
      for(const n of instances){
        if(labels.has(titleOf(n)))duplicates.add(titleOf(n));
        labels.add(titleOf(n));
      }
      for(const n of instances){
        const name=duplicates.has(titleOf(n))?`${n.key} · ${titleOf(n)}`:titleOf(n);
        group.append(new Option(name,n.id));
      }
    }
    entities.onchange=()=>pick(nodes.get(entities.value));
  }
  html("span","meta",tools,"Scroll to zoom · drag to pan · click for detail");
  const vw=()=>Math.max(1,viewport.clientWidth),vh=()=>Math.max(1,viewport.clientHeight);
  const minScale=()=>Math.min(vw()/baseW,vh()/baseH);
  const maxScale=()=>Math.max(1,Math.min(24,8000000/baseH,8000000/baseW));
  function resize(z){
    scale=clamp(z,minScale(),maxScale());
    cx=Math.max(scale,vw()/baseW);cy=Math.max(scale,vh()/baseH);
    w=baseW*cx;h=baseH*cy;scene.setAttribute("width",Math.max(w,vw()));scene.setAttribute("height",Math.max(h,vh()));
  }
  function fit(){resize(minScale());viewport.scrollTo(0,0);schedule();}
  function center(n,z){if(!n)return;resize(z);viewport.scrollTo(n.x*cx-vw()*.32,n.y*cy-vh()/2);schedule();}
  function zoom(f,x=vw()/2,y=vh()/2){const a=(viewport.scrollLeft+x)/cx,b=(viewport.scrollTop+y)/cy;resize(scale*f);viewport.scrollTo(a*cx-x,b*cy-y);schedule();}
  function zoomAtSelection(z){
    const x=selected?selected.x*cx-viewport.scrollLeft:-1,y=selected?selected.y*cy-viewport.scrollTop:-1;
    if(x>=0&&x<=vw()&&y>=0&&y<=vh())zoom(z/scale,x,y);
    else zoom(z/scale);
  }
  function stepZoom(direction){
    const levels=[minScale(),.72,DETAIL,3.2,6.4,12.8,maxScale()].filter(z=>z>=minScale()&&z<=maxScale());
    const next=direction>0?levels.find(z=>z>scale*1.001):levels.findLast(z=>z<scale*.999);
    zoomAtSelection(next??(direction>0?maxScale():minScale()));
  }
  function focusDetail(){
    if(selected)center(selected,Math.max(DETAIL,scale));
    else zoom(Math.max(DETAIL,scale)/scale);
  }
  function remember(){if(!initial)save({gz:scale.toFixed(7),gx:String(Math.round(viewport.scrollLeft)),gy:String(Math.round(viewport.scrollTop)),entity:selected?.id||null});}
  function schedule(){if(signal.aborted)return;if(!raf)raf=requestAnimationFrame(draw);clearTimeout(timer);timer=setTimeout(remember,150);}
  function pick(n,move=true){
    if(!n)return;selected=n;
    if(move)focusDetail();else schedule();
    selection();
  }
  const compact=n=>n.r?`record ${n.r.address.split("/").at(-1)} · ${n.label}`:titleOf(n);
  function selection(){
    lookup?.abort();lookup=new AbortController();details=null;
    eventsLink.disabled=!(selected?.r||selected?.origin);
    nav.replaceChildren();shortcuts.replaceChildren();reads.replaceChildren();properties.replaceChildren();meta.textContent="";inspector.scrollTop=0;
    find.textContent=selected?"Zoom to selection":"Zoom to detail";
    if(!selected){badge.textContent="Click a point to zoom in and inspect it.";return;}
    const n=selected, time=n.ts==null?"Time not recorded":`${n.when||"Recorded"}: ${Number(n.ts-root)/1e6} ms relative to ${starts?"the trace root":"the first trace event"}`;
    if(entities)entities.value=appTypes.includes(n.type)?n.id:"";
    badge.textContent=compact(n);
    meta.textContent=`${n.type} · ${time} · ${n.adj.length} connections`;
    const shortcut=(text,target)=>{
      const b=html("button","",shortcuts,text);b.type="button";b.title=compact(target);b.onclick=()=>pick(target);
    };
    if(n.reference){
      const b=html("button","",shortcuts,"Related records");b.type="button";b.onclick=()=>{remember();related(n.reference);};
      if(n.type==="object_store.object"){
        const abort=AbortSignal.any([signal,lookup.signal]);
        objectReads(reads,n,bars,root,measurements,waterfallHref,abort).catch(e=>{
          if(!abort.aborted)reads.textContent=`Could not load byte ranges: ${e.message}`;
        });
      }
    }
    for(const [role,title] of [["captured stack","Show stack"],["statement","Statement"],["type","Type schema"],["watertown.requested_by","Requester"],["watertown.io.request","I/O request"]]){
      const target=n.adj.find(e=>e.a===n&&e.role===role)?.b;
      if(target)shortcut(title,target);
    }
    for(const e of n.adj)if(e.a===n&&appTypes.includes(e.b.type))shortcut(e.role,e.b);
    if(n.frames){
      html("strong","",properties,`Captured frames (${n.frames.length})`);
      const list=html("ol","",properties);
      n.frames.forEach(f=>html("li","",list,f.full));
    }else if(n.frame){
      html("p","message",properties,n.frame);
    }else if(n.body){
      const fields=html("dl","",properties);
      for(const [k,v] of Object.entries(n.body)){
        html("dt","",fields,k);
        const dd=html("dd","",fields);
        if(k==="columns"&&Array.isArray(v)&&v.length&&v.every(c=>c&&typeof c.name==="string"&&typeof c.type==="string"&&typeof c.nullable==="boolean"&&Object.keys(c).length===3)){
          const table=html("table","graph-columns",dd),head=table.createTHead().insertRow();
          for(const label of ["Column","Type","Nullable"])html("th","",head,label).scope="col";
          const body=table.createTBody();
          for(const c of v){const row=body.insertRow();for(const val of [c.name,c.type,c.nullable?"yes":"no"])html("td","",row,val);}
        }else dd.textContent=typeof v==="string"?v:JSON.stringify(v);
      }
    }
    const field=html("label","",nav,"Connections"),options=html("select","",field);
    options.setAttribute("aria-label","Connected events and entities");options.add(new Option("Follow a connection…",""));
    // Every neighbor is reachable, including off-screen and overlapping nodes.
    for(const e of n.adj){const other=e.a===n?e.b:e.a;options.add(new Option(`${e.a===n?"→":"←"} ${e.role} · ${compact(other)}`,other.id));}
    options.onchange=()=>pick(nodes.get(options.value));
    if(n.r){
      const req=lookup;detail(n.id,req.signal).then(d=>{
        if(!req.signal.aborted&&!signal.aborted){
          details=d.record;badge.textContent=d.record.message;
          const fields=html("dl","",properties);
          for(const f of d.fields.filter(f=>f.key.startsWith("args.")||f.key.startsWith("context."))){
            html("dt","",fields,f.binding||f.pivot_name||f.key);
            html("dd","",fields,f.target_name??f.target??f.txt??f.num??f.object??"(empty)");
          }
          schedule();
        }
      }).catch(e=>{if(!req.signal.aborted&&!signal.aborted)status.textContent=`Could not load event: ${e.message}`;});
    }
  }
  function draw(){
    raf=0;ink.replaceChildren();edgesLayer.replaceChildren();headers.replaceChildren();
    const left=viewport.scrollLeft,top=viewport.scrollTop,right=left+vw(),bottom=top+vh();
    const near=scale>=.72, close=scale>=DETAIL, now=scale/minScale();
    slider.value=100*Math.log(scale/minScale())/Math.log(maxScale()/minScale());
    slider.setAttribute("aria-valuetext",close?"Detailed":near?"Labels visible":"Overview");
    const on=(x,y,pad=40)=>x>=left-pad&&x<=right+pad&&y>=top-pad&&y<=bottom+pad;
    const peers=new Set(selected?.adj.map(e=>e.a===selected?e.b.id:e.a.id));
    const label=(g,x,y,text,cls)=>svg("text",{x,y,class:cls||""},g,text);
    const hit=(n)=>({class:`entity-node ${n===selected?"chosen":peers.has(n.id)?"related":""}`, "data-node":n.id,"data-type":n.type,"data-time":n.ts==null?"":String(n.ts)});
    function boundary(y,title,cls){
      y*=cy;if(y<top||y>bottom)return;
      svg("line",{x1:left,x2:right,y1:y,y2:y,class:`graph-boundary ${cls}`},edgesLayer);
      label(headers,left+3,y-3,title,"boundary-title");
    }
    boundary(rootY,starts?"Trace root · 0 ms":"First trace event · 0 ms","trace-root");
    if(pre)boundary(preTop,"Before trace · earlier definitions (separate scale)","pre-trace");
    if(post)boundary(traceEndY,"After trace (separate scale)","post-trace");
    if(known.length<nodes.size)boundary(unknownY,"Time not recorded","unknown-time");
    function wire(e){
      const x=e.a.x*cx,y=e.a.y*cy,xx=e.b.x*cx,yy=e.b.y*cy,m=(x+xx)/2;
      if(Math.max(x,xx)<left||Math.min(x,xx)>right||Math.max(y,yy)<top||Math.min(y,yy)>bottom)return;
      svg("path",{d:`M${x} ${y} C${m} ${y},${m} ${yy},${xx} ${yy}`,class:"graph-edge"},edgesLayer);
    }
    for(const e of selected?.adj||[])wire(e);
    for(const b of spans){
      const x=spanX(b)*cx,a=timeY(BigInt(b.lo))*cy,z=timeY(BigInt(b.hi))*cy;
      if(x<left-10||x>right+10||z<top||a>bottom)continue;
      svg("line",{x1:x,x2:x,y1:a,y2:Math.max(a+1,z),class:b.matched?"duration matched":"duration","data-bar":b.span_id},ink);
    }
    const needed=[];
    const paintNode=n=>{
      const x=n.x*cx,y=n.y*cy,stack=n.type==="log.stack";
      if(!on(x,y,near?260:5))return;
      const g=svg("g",hit(n),ink);
      svg("title",{},g,compact(n));
      if(stack){
        svg("path",{d:`M${x-4} ${y+3}h8m-8 -3h8m-8 -3h8`,class:"stack-glyph"},g);
      }else svg(n.r?"circle":"rect",n.r?{cx:x,cy:y,r:near?4:1.6}:{x:x-2,y:y-2,width:near?9:4,height:near?7:4,rx:1},g);
      if(near){
        const content=n===selected&&details?.message?details.message:(captions.get(n.id)||compact(n));
        if(close&&n.r&&!captions.has(n.id)&&needed.length<32)needed.push(n.id);
        label(g,x+11,y+4,content.length>52?content.slice(0,51)+"…":content);
        if(close&&stack&&n.frames){
          const x0=x+12,step=14;
          const paper=svg("rect",{x:x0-2,y:y+7,height:step*n.frames.length+5,class:"frame-paper"},g);
          let width=167;
          n.frames.forEach((f,i)=>{
            const text=label(g,x0,y+20+i*step,`${i+1}. ${f.label}`,"frame-line");
            width=Math.max(width,text.getComputedTextLength()+6);svg("title",{},text,f.full);
          });
          paper.setAttribute("width",width);
        }else if(close&&!n.r&&n.body&&n===selected){
          Object.entries(n.body).forEach(([k,v],i)=>label(g,x+12,y+20+i*14,`${k}: ${typeof v==="string"?v:JSON.stringify(v)}`,"schema-line"));
        }
      }
    };
    for(const n of nodes.values())if(n!==selected)paintNode(n);
    if(selected)paintNode(selected);
    const mark=selected?.ts!=null?selected:(data.mark_ns!=null?{y:timeY(BigInt(data.mark_ns))}:null);
    if(mark){const y=mark.y*cy;if(y>=top&&y<=bottom&&left<water*cx)svg("line",{x1:left,x2:Math.min(right,water*cx),y1:y,y2:y,class:"graph-time-mark"},edgesLayer);}
    const sticky=top+14;
    if(left<water*cx)label(headers,left+4,sticky,"TIME ↓","column-title");
    const rootPx=rootY*cy,endPx=traceEndY*cy;
    if(left<42*cx&&endPx>rootPx&&end>root){
      const step=2**Math.ceil(Math.log2(65*Number(end-root)/(endPx-rootPx)));
      const first=Math.max(0,Math.ceil((top+24-rootPx)/(endPx-rootPx)*Number(end-root)/step));
      for(let i=first;i*step<=Number(end-root);i++){
        const yy=rootPx+i*step/Number(end-root)*(endPx-rootPx);
        if(yy>bottom)break;
        if(yy<sticky+12||i===0)continue;
        label(headers,left+3,yy,`+${(i*step/1e6).toLocaleString(undefined,{maximumFractionDigits:4})} ms`,"time-tick");
      }
    }
    let prev=-Infinity;
    groups.forEach(({type,start,end})=>{const x=start*cx;
      if(end*cx>=left&&x<right){
        svg("line",{x1:x,x2:x,y1:top,y2:bottom,class:"column-rule"},headers);
        const tx=Math.max(left+4,x+2);
        if(near||tx>prev+75){
          const heading=label(headers,tx,sticky,type,"column-title");
          heading.dataset.cluster=type;prev=tx;
        }
      }});
    status.textContent=`${events.length.toLocaleString()} trace events · ${spans.length.toLocaleString()} spans · ${nodes.size.toLocaleString()} nodes · ${edges.size.toLocaleString()} connections · ${beforeRoot} nodes before trace start · ${now.toFixed(1)}× overview`;
    if(needed.length&&!loadingText){
      loadingText=true;messages(needed).then(d=>{
        if(signal.aborted)return;
        if(d.rows.length!==needed.length)throw Error("missing event caption");
        for(const r of d.rows)captions.set(r.address,r.message);
        schedule();
      }).catch(e=>{if(!signal.aborted)status.textContent=`Could not load messages: ${e.message}`;}).finally(()=>{loadingText=false;});
    }
  }
  function local(e){const r=viewport.getBoundingClientRect();return [e.clientX-r.left,e.clientY-r.top];}
  viewport.addEventListener("wheel",e=>{
    if(e.shiftKey||!e.deltaY||Math.abs(e.deltaX)>Math.abs(e.deltaY))return;
    e.preventDefault();zoom(2**clamp(-e.deltaY*(e.deltaMode===1?16:e.deltaMode===2?vh():1)/160,-2,2),...local(e));
  },{passive:false});
  const eventOf=target=>{
    const id=target.closest("[data-node]")?.dataset.node;
    if(id)return nodes.get(id);
    const bar=bars.get(target.closest("[data-bar]")?.dataset.bar);
    return bar&&nodes.get(bar.start_record||bar.end_record);
  };
  scene.onpointerdown=e=>{
    if(e.button!==0||drag)return;viewport.focus({preventScroll:true});scene.setPointerCapture(e.pointerId);
    drag={id:e.pointerId,x:e.clientX,y:e.clientY,l:viewport.scrollLeft,t:viewport.scrollTop,node:eventOf(e.target),moved:false};scene.classList.add("grabbing");
  };
  scene.onpointermove=e=>{if(!drag||drag.id!==e.pointerId)return;const x=e.clientX-drag.x,y=e.clientY-drag.y;drag.moved||=Math.abs(x)+Math.abs(y)>4;if(drag.moved)viewport.scrollTo(drag.l-x,drag.t-y);};
  const release=()=>{drag=null;scene.classList.remove("grabbing");};
  scene.onpointercancel=release;
  scene.onpointerup=e=>{
    if(drag?.id!==e.pointerId)return;const d=drag;release();
    if(!d.moved&&d.node)pick(d.node,scale<DETAIL);
  };
  viewport.onkeydown=e=>{const f={Home:fit,"+":()=>stepZoom(1),"=":()=>stepZoom(1),"-":()=>stepZoom(-1),
    ArrowUp:()=>viewport.scrollBy(0,-vh()/4),ArrowDown:()=>viewport.scrollBy(0,vh()/4),
    ArrowLeft:()=>viewport.scrollBy(-vw()/4,0),ArrowRight:()=>viewport.scrollBy(vw()/4,0)};
    if(Object.hasOwn(f,e.key)){e.preventDefault();f[e.key]();}};
  viewport.onscroll=schedule;
  const z=Number(s.get("gz")),sx=Number(s.get("gx")),sy=Number(s.get("gy"));
  if(z>0&&[z,sx,sy].every(Number.isFinite)){resize(z);viewport.scrollTo(sx,sy);}
  else if(selected)focusDetail();else fit();
  const observer=new ResizeObserver(()=>{if(!scene.isConnected)return;if(scale<=minScale()*1.02)fit();else{resize(scale);schedule();}});
  observer.observe(viewport);
  signal.addEventListener("abort",()=>{observer.disconnect();cancelAnimationFrame(raf);clearTimeout(timer);lookup?.abort();},{once:true});
  initial=false;selection();draw();
}
