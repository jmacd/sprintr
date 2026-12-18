// SPDX-License-Identifier: Apache-2.0
import {traceMap} from "./trace-map.js";
import {entityCanvas} from "./entity-graph.js";
import {regionalWaterfall} from "./waterfall-regions.js";
import {logCanvas} from "./log-canvas.js";
import {queryBar,explore,relationships} from "./explorer.js";
const $ = id => document.getElementById(id);
function el(tag, text, cls) {
  const node = document.createElement(tag);
  if (text !== undefined) node.textContent = text;
  if (cls) node.className = cls;
  return node;
}
const filterKeys = ["source","guid","thread","statement","trace","span","target","definition","attr","slot","val"];
const cursor = {after_time:null,after_address:null,after_count:null,after_value:null,after_span:null};
function href(s, updates) {
  const next = new URLSearchParams(s);
  if("group" in updates || "by" in updates)next.delete("member");
  if(!("offset" in updates))next.delete("offset");
  for (const [k,v] of Object.entries(updates)) {
    if (v == null) next.delete(k); else next.set(k,v);
  }
  return "#" + next;
}
function link(text, s, updates) {
  const a = el("a", text); a.href = href(s, updates); return a;
}
async function get(path,s,signal) {
  const response = await fetch(`/api/${path}?${s}`,{signal});
  if (!response.ok) throw Error(await response.text());
  return response.json();
}
function ts(ns) {
  const n=BigInt(ns);
  return new Date(Number(n/1000000n)).toISOString().slice(0,19).replace("T"," ") + "." + (n%1000000000n).toString().padStart(9,"0") + " UTC";
}
const recordLink = (name,s,address) => link(name,s,{focus:address,after:null});
const mapState={pick:null,mark:null,x0:null,x1:null,y0:null,y1:null,layout:null,gz:null,gx:null,gy:null,entity:null,wt0:null,wt1:null,wl0:null,wl1:null,wr0:null,wr1:null,overlay:null};
// Contextual views keep the log's selection, lane layout and reading position.
const presentation = view => ({...cursor,...mapState,view,chart:null,after:null,prefix:null,facet:null,label_role:null});
const pivot = (s,key,value,view="log") => ({...presentation(view),[key]:value,focus:null,focus_ns:null,
  panel:null,field:null,lane_offset:null,summary_lane:null,bins:null,
  mode:s.get("mode")==="interacting"?"expand":s.get("mode")});
const clearArg = {slot:null,slot_label:null,val:null};
const slotName=(slot,label)=>label?`${label} (args.${slot})`:`args.${slot}`;
const waterfallLink = (s,trace,pick,record=null,layout=null) => layout==="graph"
  ?link("Relationships",s,{...relationships(record),chart:trace,pick,mark:record})
  :link("Trace waterfall",s,{...presentation("waterfall"),chart:trace,pick,mark:record,focus:record,focus_ns:null,layout});
const facets={attribute:"attr",process:"guid",thread:"thread",statement:"statement",callsite:"statement",trace:"trace",span:"span",definition:"definition",reference:"target"};
function frequency(s,data) {
  const facet=s.get("facet")||"process", label=el("label","Frequency by "), select=el("select");
  for (const k of Object.keys(facets)){
    select.append(new Option(k,k));
  }
  const selectedName=s.has("slot")?slotName(s.get("slot"),data.rows[0]?.arg_label||s.get("slot_label")):s.get("attr");
  if(selectedName)select.append(new Option(`value of ${selectedName}`,"value"));
  select.value=facet;
  select.onchange=()=>{location.hash=href(s,{...cursor,facet:select.value,prefix:null});};
  label.append(select);
  label.className="lc-frequency";
  $("rows").append(label);
  if(facet==="value"){
    const form=el("form"), label=el("label","Value starts with"), input=el("input"), submit=el("button","Find");
    input.type="search";input.value=s.get("prefix")||"";input.maxLength=128;
    label.append(input);form.append(label,submit);
    form.onsubmit=e=>{e.preventDefault();location.hash=href(s,{...cursor,prefix:input.value||null});};
    $("rows").append(form);
  }
  for (const r of data.rows) {
    const node=el("div",undefined,"entry");
    if(facet==="attribute"){
      const slot=r.positional?r.value.slice("args.".length):null;
      const label=r.positional?slotName(slot,r.label):r.value;
      node.append(link(`${label} · ${r.records} records`,s,{...pivot(s,"attr",r.positional?null:r.value,"frequency"),
        facet:"value",slot,slot_label:r.label||null,val:null}));
    }else if(facet==="callsite"){
      node.append(link(`${r.label} · ${r.records} records`,s,{...pivot(s,"statement",r.value),...clearArg}));
    }else if(facet==="statement"){
      const pick={...pivot(s,"statement",r.value,"frequency"),facet:"attribute"};
      if(s.has("slot")&&s.get("statement")!==r.value)Object.assign(pick,clearArg);
      node.append(link(`${r.label||r.value} · ${r.records} records`,s,pick));
    }else if(facet==="value"){
      const label=r.ty===1?JSON.stringify(r.label):r.label;
      node.append(link(`${label}${r.shortened?"…":""} · ${r.records} record${r.records==="1"?"":"s"}`,s,pivot(s,"val",r.value)));
    }else node.append(link(`${r.value} · ${r.records} records`,s,pivot(s,facets[facet],r.value)));
    $("rows").append(node);
  }
  const last=data.rows.at(-1);
  if(data.more) $("pages").append(link("Next page",s,{after_count:last.records,after_value:last.cursor??last.value}));
}
function duration(ns) {
  if(ns==null)return "Duration unknown";
  const n=BigInt(ns);
  if(n<1000n)return `${n} ns`;
  if(n<1000000n)return `${Number(n)/1000} µs`;
  return `${(Number(n)/1e6).toLocaleString(undefined,{maximumFractionDigits:3})} ms`;
}
const spanKey=r=>`${r.trace_id}/${r.span_id}`;
const spanLog=r=>({view:"log",span:spanKey(r),focus:r.start_record||r.end_record});
function spans(s,data) {
  $("rows").append(el("h3","Matching spans"));
  if(!data.rows.length)$("rows").append(el("p","No matching records have a span context."));
  for(const r of data.rows){
    const node=el("div",undefined,"entry");
    node.append(link(r.name??r.span_id,new URLSearchParams(),spanLog(r)),
      el("span",`${duration(r.duration_ns)} · ${r.matching_records} matching record${r.matching_records==="1"?"":"s"}`,"meta"),
      waterfallLink(s,r.trace_id,r.span_id));
    $("rows").append(node);
  }
  if(data.more) $("pages").append(link("Next page",s,{after_span:spanKey(data.rows.at(-1))}));
}
async function waterfall(s,data,signal) {
  const list=$("rows"), query=new URLSearchParams(s);
  const current=()=>new URLSearchParams(location.hash.slice(1));
  // An old shared entity/camera URL still addresses that graph.
  const graph=s.get("layout")==="graph"||(!s.has("layout")&&s.has("entity"));
  if(!graph&&(!s.has("layout")||s.get("layout")==="regions")){
    await regionalWaterfall($("canvas-root"),data,s,{signal,
      load:camera=>{
        const p=new URLSearchParams(query);p.delete("canvas");
        for(const [k,v] of Object.entries(camera))p.set(k,v);
        return get("trace-map",p,signal);
      },
      // The empty address sorts before every record exactly at the viewport start.
      loadEvents:(id,from,abort)=>{
        const p=new URLSearchParams(s.has("overlay")?s:undefined);
        p.set(s.has("overlay")?"event_span":"span",`${s.get("chart")}/${id}`);
        p.set("after_time",from);p.set("after_address","");
        return get("timeline",p,abort);
      },
      loadStack:(address,abort)=>get("record-stack",new URLSearchParams({chart:s.get("chart"),address}),abort),
      loadAttributes:(ids,abort)=>get("entity-graph",new URLSearchParams({chart:s.get("chart"),layer:"span-attributes",spans:ids.join(",")}),abort),
      entityHref:target=>href(current(),relationships(target)),
      save:camera=>{if(!signal.aborted)history.replaceState(history.state,"",href(current(),camera));},
      layout:name=>{location.hash=href(current(),name==="graph"?relationships(s.get("overlay")||s.get("center")):{layout:name,...cursor});},
      open:(b,record)=>{location.hash=href(new URLSearchParams(),{...spanLog({span_id:b.id,trace_id:s.get("chart"),start_record:b.start,end_record:b.end}),focus:record||b.start||b.end});}
    });
    return;
  }
  if(graph){
    const graphQuery=(extra)=>new URLSearchParams({chart:s.get("chart"),...extra});
    const views=el("nav",undefined,"graph-views");
    views.append(link("Waterfall",s,{layout:"regions",...cursor}),link("Span lanes",s,{layout:"spans",...cursor}),link("Span list",s,{layout:"list",...cursor}));
    list.append(views);
    await entityCanvas(list,data,s,{
      signal,
      load:(layer,after,after_field)=>get("entity-graph",graphQuery({layer,...after&&{after},...after_field&&{after_field}}),signal),
      geometry:camera=>{
        const p=new URLSearchParams(query);p.delete("canvas");
        for(const [k,v] of Object.entries(camera))p.set(k,v);
        return get("trace-map",p,signal);
      },
      messages:addresses=>get("entity-graph",graphQuery({layer:"messages",addresses:JSON.stringify(addresses)}),signal),
      detail:(address,abort)=>get("record",new URLSearchParams({address}),abort),
      measurements:(target,after,after_field,abort)=>get("entity-graph",graphQuery({layer:"measurements",target,after,after_field}),abort),
      waterfallHref:(pick,mark)=>href(new URLSearchParams(),{view:"waterfall",chart:s.get("chart"),pick,mark,focus:mark}),
      save:camera=>{if(!signal.aborted)history.replaceState(history.state,"",href(current(),camera));},
      related:target=>{location.hash=href(new URLSearchParams(),{view:"log",trace:s.get("chart"),target});},
      open:address=>{location.hash=href(new URLSearchParams(),{view:"log",focus:address,panel:"record"});}
    });
    return;
  }
  if(s.get("layout")!=="list"){
    const save=camera=>{
      const params=current();
      if(params.get("view")!=="waterfall"||params.get("chart")!==s.get("chart"))return;
      if(Object.entries(camera).every(([k,v])=>params.get(k)===v))return;
      // Camera motion must not remount the canvas or push history entries.
      history.replaceState(history.state,"",href(params,{...cursor,...camera}));
    };
    traceMap(list,data,{
      initial:data.initial,roles:data.label_roles,role:s.get("label_role"),signal,save,
      load:(camera,abort)=>{
        const p=new URLSearchParams(query);
        for(const [k,v] of Object.entries(camera))p.set(k,v);
        return get("trace-map",p,abort);
      },
      select:updates=>{location.hash=href(current(),{...cursor,...updates});},
      open:r=>{location.hash=href(new URLSearchParams(),spanLog({...r,trace_id:s.get("chart")}));}
    });
    const showList=link("List spans in this window",s,{layout:"list",...cursor});
    showList.onclick=e=>{e.preventDefault();location.hash=href(current(),{layout:"list",...cursor});};
    list.append(showList);return;
  }
  const {extent,rows}=data;
  list.append(link("Waterfall",s,{layout:"regions",...cursor})," · ",link("Relationships",s,relationships(s.get("overlay")))," · ",link("Span lanes",s,{layout:"spans",...cursor}));
  const lo=BigInt(data.window.lo), hi=BigInt(data.window.hi);
  const width=lo==null||hi==null?0n:hi-lo;
  const pct=ns=>width>0n?Math.max(0,Math.min(100,Number(ns*100000n/width)/1000)):0;
  const hasSelection=["subject","inputs","overlay","min_records","member",...filterKeys].some(k=>s.has(k));
  list.append(el("p",`${data.trace} · ${extent.spans} spans`,"address"));
  const byId=new Map(rows.map(r=>[r.span_id,r]));
  for(const r of rows){
    let parent=r.parent,depth=0;
    const seen=new Set([r.span_id]);
    while(parent&&!seen.has(parent)&&depth<10){seen.add(parent);depth++;parent=byId.get(parent)?.parent;}
    const hit=BigInt(r.matching_records)>0n;
    const a=link("",new URLSearchParams(),spanLog(r));a.className="waterfall-row";
    const name=r.name??r.span_id;
    const label=el("span",r.context_label??name,"waterfall-label");
    if(r.context_label)label.append(el("small",` · ${name}`));
    label.style.paddingInlineStart=`${depth*.75}rem`;
    const track=el("span",undefined,"waterfall-track");
    if(r.duration_ns!=null&&lo!=null){
      const bar=el("span",undefined,"waterfall-bar");
      bar.style.left=`${pct(BigInt(r.start_ns)-lo)}%`;
      bar.style.width=`${pct(BigInt(r.end_ns)-lo)-pct(BigInt(r.start_ns)-lo)}%`;
      track.append(bar);
    }
    if(hasSelection&&hit){a.classList.add("waterfall-match");label.append(el("small"," · match"));}
    if(r.span_id===s.get("pick")){a.classList.add("map-selected-row");label.append(el("small"," · selected"));}
    a.append(label,track,el("span",duration(r.duration_ns),"count"));
    a.title=`${r.span_id}${r.parent?` · parent ${r.parent}`:""}${r.start_ns!=null&&lo!=null?` · starts +${duration(BigInt(r.start_ns)-lo)}`:""}`;
    list.append(a);
  }
  if(data.more){
    const last=rows.at(-1);
    $("pages").append(link("Next spans in window",s,{after_time:last.start_ns??last.end_ns??"9223372036854775807",after_span:last.span_id}));
  }
}
function fieldValue(s,f) {
  if(f.target_record) return recordLink(f.target_name||f.target,s,f.target_record);
  if(f.target) return `${f.target} (definition not in this recording)`;
  if(f.long_chars) {
    const box=el("details"), size=`${f.long_chars.toLocaleString()} characters`;
    box.append(el("summary",f.shortened?`Show preview (${size} total)`:`Show text (${size})`),
      el("span",f.txt+(f.shortened?"…":"")));
    return box;
  }
  return f.txt??f.num??f.object??"(empty)";
}
function details(s,d) {
  const r=d.record, panel=$("details"), kv=el("dl",undefined,"identity-fields");
  panel.replaceChildren(el("strong",`${r.logger} · record ${r.seq}`),el("p",ts(r.time_ns),"meta"),
    el("p",r.message,"message"),el("p",r.address,"address"));
  const item=(k,value)=>{const dd=el("dd");dd.append(value);kv.append(el("dt",k),dd);};
  if(r.source_name!=="Recording")item("Source",link(r.source_name,s,pivot(s,"source",r.source_name)));
  item("log.guid",link(r.guid,s,pivot(s,"guid",r.guid)));
  item("log.thread",link(r.thread,s,pivot(s,"thread",`${r.guid}:${r.thread}`)));
  item("Statement definition",r.statement_origin?recordLink(r.template||"(empty format)",s,r.statement_origin):"Not present");
  if(r.callsite)item("External callsite",r.callsite);
  if(r.span_id){
    item("Trace ID",link(r.trace_id,s,pivot(s,"trace",r.trace_id)));
    item("Waterfall",waterfallLink(s,r.trace_id,r.span_id,r.address));
    item("Span ID",link(r.span_id,s,pivot(s,"span",`${r.trace_id}/${r.span_id}`)));
    if(r.start_record) item("Span start",recordLink(r.start_record,s,r.start_record));
    if(r.end_record) item("Span end",recordLink(r.end_record,s,r.end_record));
    item("Duration",r.duration_ns==null?"No unique, time-ordered pair":`${BigInt(r.duration_ns).toLocaleString()} ns`);
  }
  for(const f of d.fields){
    const name=f.key.startsWith("context.")?f.pivot_name:f.pivot_slot!=null?slotName(f.pivot_slot,f.label):f.label?`${f.key} · ${f.label}`:f.key;
    const value=fieldValue(s,f);
    if((f.pivot_name||f.pivot_slot!=null) && !f.long_chars && (f.txt?.length??0)<=256 && !f.target){
      const token=f.type===2?`i:${f.num}`:`s:${f.txt}`;
      const pick=f.pivot_slot!=null?{statement:`${r.guid}:${r.stmt}`,slot:f.pivot_slot,slot_label:f.label||null,attr:null}
        :{slot:null,slot_label:null,attr:f.pivot_name};
      item(name,link(String(value),s,{...pivot(s,"val",token),...pick}));
    }else item(name,value);
  }
  panel.append(kv);
  if(s.has("after")) panel.append(link("First fields",s,{after:null}));
  if(d.more) panel.append(link("More fields",s,{after:d.fields.at(-1).key}));
  if(d.backlinks.length) {
    panel.append(el("h3","Referenced by"));
    for (const b of d.backlinks) {const p=el("p");p.append(recordLink(`${b.source} · ${b.field}`,s,b.source));panel.append(p);}
    panel.append(link(d.more_backlinks?"All mentions":"Open record log",s,pivot(s,"target",r.address)));
  }
}
let controller;
const logActions=$("log-actions");
document.addEventListener("click",e=>{
  if(logActions.open&&!logActions.contains(e.target))logActions.open=false;
});
logActions.addEventListener("focusout",e=>{
  if(e.relatedTarget&&!logActions.contains(e.relatedTarget))logActions.open=false;
});
document.addEventListener("keydown",e=>{
  if(e.key==="Escape"&&logActions.open){
    logActions.open=false;
    logActions.querySelector("summary").focus();
  }
});
async function legacyPage(s,signal){
  // Older Timeline bookmarks point just before the first record on the page.
  if(!s.has("focus")){
    const data=await get("timeline",s,signal);
    if(signal.aborted)return;
    if(!data.rows.length)throw Error("Saved log page is no longer available.");
    s.set("focus",data.rows[0].address);
  }
  s.delete("after_time");s.delete("after_address");
  history.replaceState(history.state,"",href(s,{}));
}
async function draw() {
  const restoreMapFocus=document.activeElement?.classList.contains("trace-scroll");
  controller?.abort();controller=new AbortController();const {signal}=controller;
  const s=new URLSearchParams(location.hash.slice(1)), requested=s.get("view");
  if(requested==="waterfall"&&s.get("layout")==="graph"&&!s.has("entity")&&!s.has("gz")){
    history.replaceState(history.state,"",href(s,{...relationships(s.get("mark")),layout:null}));
    return draw();
  }
  const view=!requested||requested==="timeline"||requested==="canvas"?"log":requested;
  if(view==="log"){
    s.set("view","log");
    if((!requested || requested==="timeline") && s.has("focus") && !s.has("panel"))s.set("panel","record");
  }
  document.body.classList.toggle("waterfall-view",view==="waterfall");
  document.body.classList.toggle("log-view",view==="log");
  const graph=s.get("layout")==="graph"||(!s.has("layout")&&s.has("entity"));
  document.body.classList.toggle("entity-view",view==="waterfall"&&graph);
  document.body.classList.toggle("region-view",view==="waterfall"&&!graph&&(!s.has("layout")||s.get("layout")==="regions"));
  const canvasRoot=$("canvas-root");
  canvasRoot.hidden=!document.body.classList.contains("region-view");
  canvasRoot.textContent=canvasRoot.hidden?"":"Loading trace…";
  document.body.classList.toggle("has-record",s.has("focus"));
  $("log").hidden=view!=="waterfall";
  $("log").href=href(s,{view:"log"});
  logActions.open=false;
  logActions.hidden=true;
  logActions.querySelector("nav").replaceChildren();
  $("chips").replaceChildren();
  if(s.has("subject")){
    const subject=s.get("subject"), action=s.get("mode")==="virtual"?"Virtual log":
      s.get("mode")==="interacting"?"Traces using":s.get("role")||"Direct uses";
    const chip=link(`${action}: ${subject.split("/defs/").at(-1)} ×`,s,
      {...cursor,mode:null,role:null,subject:null,lane_offset:null,summary_lane:null});
    chip.title=subject;
    $("chips").append(chip);
  }
  if(s.get("mode")==="expand")$("chips").append(link("Expanded to traces ×",s,
    {...cursor,mode:s.has("subject")?"uses":null,lane_offset:null,summary_lane:null}));
  for(const k of filterKeys) if(s.has(k)){
    const remove={...cursor,[k]:null,lane_offset:null,summary_lane:null};
    if(k==="source"||k==="guid")Object.assign(remove,{focus_ns:null,from_ns:null,to_ns:null});
    if(k==="attr"||k==="slot"||(k==="statement"&&s.has("slot"))){
      Object.assign(remove,clearArg,{facet:"attribute",prefix:null});
    }
    const v=s.get(k);
    const label=k==="slot"?`Argument: ${slotName(v,s.get("slot_label"))}`:k==="attr"?`Attribute: ${v}`:k==="val"?`Value: ${v.startsWith("at:")?"long text":v.startsWith("s:")?JSON.stringify(v.slice(2)):v.slice(2)}`:`${k}: ${v}`;
    $("chips").append(link(`${label} ×`,s,remove));
  }
  $("rows").replaceChildren();$("pages").replaceChildren();$("details").textContent="Select a record.";$("status").textContent="Loading...";
  $("status").removeAttribute("title");
  try{
    const ui={signal,get,el,link,href,ts,duration,presentation,filterKeys,waterfallLink,status:$("status")};
    queryBar($("views"),$("query"),$("chips"),s,view,ui);
    if(["table","activity","relationships"].includes(view)){
      await explore($("rows"),$("pages"),s,view,ui);
      return;
    }
    if(view==="log"){
      if(s.has("after_time")||s.has("after_address")){
        await legacyPage(s,signal);
        if(signal.aborted)return;
      }
      await logCanvas($("rows"),s,{signal,get,el,href,link,ts,duration,presentation,waterfallLink,filterKeys,
        logActions,status:$("status"),chips:$("chips")});
      return;
    }
    const render=new Map([["frequency",frequency],["spans",spans],["waterfall",waterfall]]).get(view);
    if(!render)throw Error("Unknown view");
    const canvas=view==="waterfall"&&s.get("layout")!=="list";
    const query=new URLSearchParams(s);
    if(canvas)query.set("canvas","true");
    if(document.body.classList.contains("region-view"))query.set("regional","true");
    const data=await get(canvas?"trace-map":view,query,signal);if(signal.aborted)return;
    if(s.has("after_time")||s.has("after_count")||s.has("after_span")) $("pages").append(link("First page",s,cursor)," · ");
    await render(s,data,signal);if(signal.aborted)return;
    if(restoreMapFocus)document.querySelector(".trace-scroll")?.focus({preventScroll:true});
    $("status").textContent=view==="waterfall"?`Trace contains ${canvas?data.world.end:data.extent.spans} spans`:
      data.matched===data.total?`${data.total} records`:`${data.matched} of ${data.total} records`;
    if(view==="waterfall"&&s.has("focus")&&!document.body.classList.contains("entity-view")&&!document.body.classList.contains("region-view")){
      const p=new URLSearchParams({address:s.get("focus")});if(s.has("after"))p.set("after",s.get("after"));
      try {const d=await get("record",p,signal);if(!signal.aborted)details(s,d);}
      catch(e){if(!signal.aborted)$("details").textContent=e.message;}
    }
  }catch(e){if(!signal.aborted)(canvasRoot.hidden?$("status"):canvasRoot).textContent=`Could not load recording: ${e.message}`;}
}
window.addEventListener("hashchange",draw);draw();
