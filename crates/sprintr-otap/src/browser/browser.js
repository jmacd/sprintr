// SPDX-License-Identifier: Apache-2.0
import {traceMap} from "./trace-map.js";
const $ = id => document.getElementById(id);
function el(tag, text, cls) {
  const node = document.createElement(tag);
  if (text !== undefined) node.textContent = text;
  if (cls) node.className = cls;
  return node;
}
const filterKeys = ["guid","thread","statement","trace","span","target","definition","attr","slot","val"];
const cursor = {after_time:null,after_address:null,after_count:null,after_value:null,after_span:null};
function href(s, updates) {
  const next = new URLSearchParams(s);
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
function pivot(s,key,value) {
  return {...cursor,view:null,chart:null,[key]:value,focus:null,after:null};
}
const mapState={pick:null,mark:null,x0:null,x1:null,y0:null,y1:null};
const switchView = view => ({...cursor,...mapState,view,chart:null,focus:null,after:null,prefix:null});
const clearArg = {slot:null,slot_label:null,val:null};
const slotName=(slot,label)=>label?`${label} (args.${slot})`:`args.${slot}`;
const waterfallLink = (s,trace,pick,record=null) => link("Trace waterfall",s,{...switchView("waterfall"),chart:trace,pick,mark:record,focus:record});
function timeline(s,data) {
  for (const r of data.rows) {
    const node=el("div",undefined,"entry");
    if (r.address===s.get("focus")) node.dataset.selected="";
    node.append(el("span",`${r.logger} · thread ${r.thread} · record ${r.seq} · ${ts(r.time_ns)}`,"meta"),
      recordLink(r.message,s,r.address));
    $("rows").append(node);
  }
  const last=data.rows.at(-1);
  if(data.more) $("pages").append(link("Next page",s,{after_time:last.time_ns,after_address:last.address,focus:null,after:null}));
}
const facets={attribute:"attr",process:"guid",thread:"thread",statement:"statement",callsite:"statement",trace:"trace",span:"span",definition:"definition",reference:"target"};
function frequency(s,data) {
  const facet=s.get("facet")||"process", nav=el("nav",undefined,"entity-refs");
  for (const k of Object.keys(facets)) nav.append(link(k,s,{...cursor,facet:k,prefix:null}));
  const selectedName=s.has("slot")?slotName(s.get("slot"),data.rows[0]?.arg_label||s.get("slot_label")):s.get("attr");
  $("rows").append(nav,el("h3",facet==="value"?selectedName:facet));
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
      node.append(link(`${label} · ${r.records} records`,s,{...switchView("frequency"),facet:"value",
        attr:r.positional?null:r.value,slot,slot_label:r.label||null,val:null}));
    }else if(facet==="callsite"){
      node.append(link(`${r.label} · ${r.records} records`,s,{...switchView(null),statement:r.value, ...clearArg}));
    }else if(facet==="statement"){
      const pick={...switchView("frequency"),facet:"attribute",statement:r.value};
      if(s.has("slot")&&s.get("statement")!==r.value)Object.assign(pick,clearArg);
      node.append(link(`${r.label||r.value} · ${r.records} records`,s,pick));
    }else if(facet==="value"){
      const label=r.ty===1?JSON.stringify(r.label):r.label;
      node.append(link(`${label}${r.shortened?"…":""} · ${r.records} record${r.records==="1"?"":"s"}`,s,{...switchView("spans"),val:r.value}));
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
const spanLog=r=>({...switchView(null),span:spanKey(r),focus:r.start_record||r.end_record});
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
function waterfall(s,data,map) {
  const list=$("rows"), {extent,rows}=data;
  const lo=BigInt(map.window.lo), hi=BigInt(map.window.hi);
  const width=lo==null||hi==null?0n:hi-lo;
  const pct=ns=>width>0n?Math.max(0,Math.min(100,Number(ns*100000n/width)/1000)):0;
  const hasSelection=filterKeys.some(k=>s.has(k));
  list.append(el("h3","Trace waterfall"),el("p",`${data.trace} · ${extent.spans} spans`,"address"));
  traceMap(list,map,(updates,reset=true)=>{location.hash=href(s,{...(reset?cursor:{}),after:null,...updates});});
  if(map.mark_ns!=null)list.append(el("p",`Dashed vertical line: selected record at ${ts(map.mark_ns)}.`,"meta"));
  if(data.label_roles.length){
    const control=el("label","Label rows by "), select=el("select");
    select.add(new Option("Recorded span name",""));
    for(const {role} of data.label_roles)select.add(new Option(`Context: ${role}`,role));
    select.value=s.get("label_role")||"";
    select.onchange=()=>{location.hash=href(s,{label_role:select.value||null});};
    control.append(select);list.append(control);
  }
  list.append(el("p",`Visible window starts ${ts(lo)} · ${duration(width)} wide`,"meta"));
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
    if(r.span_id===map.picked?.span_id){a.classList.add("map-selected-row");label.append(el("small"," · selected"));}
    a.append(label,track,el("span",duration(r.duration_ns),"count"));
    a.title=`${r.span_id}${r.parent?` · parent ${r.parent}`:""}${r.start_ns!=null&&lo!=null?` · starts +${duration(BigInt(r.start_ns)-lo)}`:""}`;
    list.append(a);
  }
  if(data.more){
    const last=rows.at(-1);
    $("pages").append(link("Next spans in trace",s,{after_time:last.start_ns??last.end_ns??"9223372036854775807",after_span:last.span_id}));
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
      item(name,link(String(value),s,{...switchView("spans"),...pick,val:token}));
    }else item(name,value);
  }
  panel.append(kv);
  if(s.has("after")) panel.append(link("First fields",s,{after:null}));
  if(d.more) panel.append(link("More fields",s,{after:d.fields.at(-1).key}));
  if(d.backlinks.length) {
    panel.append(el("h3","Referenced by"));
    for (const b of d.backlinks) {const p=el("p");p.append(recordLink(`${b.source} · ${b.field}`,s,b.source));panel.append(p);}
    panel.append(link(d.more_backlinks?"All mentions":"Open record timeline",s,pivot(s,"target",r.address)));
  }
}
let controller;
async function draw() {
  const restoreMapFocus=document.activeElement?.classList.contains("trace-map");
  controller?.abort();controller=new AbortController();const {signal}=controller;
  const s=new URLSearchParams(location.hash.slice(1)), view=s.get("view")||"timeline";
  for(const [id,v] of [["timeline",null],["frequency","frequency"]]){
    $(id).href=href(s,{...switchView(v),facet:s.has("attr")||s.has("slot")?"value":"attribute"});
    if(view===id) $(id).setAttribute("aria-current","page");else $(id).removeAttribute("aria-current");
  }
  $("span-pivot").href=href(s,switchView("spans"));
  if(view==="spans")$("span-pivot").setAttribute("aria-current","page");else $("span-pivot").removeAttribute("aria-current");
  $("span-pivot").hidden=!filterKeys.some(k=>s.has(k))&&view!=="spans";
  $("chips").replaceChildren();
  for(const k of filterKeys) if(s.has(k)){
    const remove={...cursor,[k]:null};
    if(k==="attr"||k==="slot"||(k==="statement"&&s.has("slot"))){
      Object.assign(remove,clearArg,{facet:"attribute",prefix:null});
    }
    const v=s.get(k);
    const label=k==="slot"?`Argument: ${slotName(v,s.get("slot_label"))}`:k==="attr"?`Attribute: ${v}`:k==="val"?`Value: ${v.startsWith("at:")?"long text":v.startsWith("s:")?JSON.stringify(v.slice(2)):v.slice(2)}`:`${k}: ${v}`;
    $("chips").append(link(`${label} ×`,s,remove));
  }
  $("rows").replaceChildren();$("pages").replaceChildren();$("details").textContent="Select a record.";$("status").textContent="Loading...";
  try{
    const render=new Map([["timeline",timeline],["frequency",frequency],["spans",spans],["waterfall",waterfall]]).get(view);
    if(!render)throw Error("Unknown view");
    const data=await get(view,s,signal);if(signal.aborted)return;
    const map=view==="waterfall"?await get("trace-map",s,signal):null;if(signal.aborted)return;
    if(s.has("after_time")||s.has("after_count")||s.has("after_span")) $("pages").append(link("First page",s,{...cursor,focus:null,after:null})," · ");
    render(s,data,map);
    if(restoreMapFocus)document.querySelector(".trace-map")?.focus({preventScroll:true});
    $("status").textContent=view==="waterfall"?`Trace contains ${data.extent.spans} spans`:`${filterKeys.some(k=>s.has(k))?`${data.matched} of `:""}${data.total} records`;
    if(s.has("focus")){
      const p=new URLSearchParams({address:s.get("focus")});if(s.has("after"))p.set("after",s.get("after"));
      try {const d=await get("record",p,signal);if(!signal.aborted)details(s,d);}
      catch(e){if(!signal.aborted)$("details").textContent=e.message;}
    }
  }catch(e){if(!signal.aborted)$("status").textContent=`Could not load recording: ${e.message}`;}
}
window.addEventListener("hashchange",draw);draw();
