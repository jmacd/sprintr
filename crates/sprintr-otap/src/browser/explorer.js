// SPDX-License-Identifier: Apache-2.0

export const dimensions=[["","None"],["source","Source"],["trace","Trace"],["span","Span"],
  ["thread","Thread"],["statement","Statement"],["role","Role or attribute"]];
const paging={after_time:null,after_address:null,after_count:null,after_value:null,after_span:null,offset:null};
const lanes={lane_search:null,lane_offset:null,pin:null,summary_lane:null};
const camera={...lanes,...paging,focus:null,focus_ns:null,from_ns:null,to_ns:null,bins:null,panel:null,field:null,after:null};
const regroup={...camera,group:null,by:null,member:null,relative:null,min_records:null};
export const relationships=center=>({...paging,view:"relationships",center});
const short=target=>target.includes("/defs/")?target.split("/defs/")[1]:`record ${target.split("/").at(-1)}`;
const number=n=>n==null?"—":BigInt(n).toLocaleString();
const label=(s,key)=>s.get(key)||"";
const stages=s=>JSON.parse(s.get("inputs")||"[]");
let vocabulary;

// Store only predicates and membership, never a viewport or a presentation.
function previous(s,filterKeys){
  const fields=[...filterKeys,"scope_guid","scope_source","scope_trace","subject","role","mode"];
  if(s.has("member")||s.has("min_records"))fields.push("group","by","member","min_records");
  const step={};
  for(const k of fields)if(s.has(k))step[k]=["slot","min_records"].includes(k)?Number(s.get(k)):s.get(k);
  return step;
}

export function queryBar(views,host,chips,s,view,{el,link,href,get,signal,filterKeys}){
  views.replaceChildren();host.replaceChildren();
  if(view!=="waterfall")views.append(el("small","View","ex-caption"));
  const tabs=[["log","Log"],["table","Table"],["relationships","Relationships"],["activity","Activity"],
    ["frequency","Frequency"],[s.has("chart")?"waterfall":"spans","Waterfall"]];
  for(const [key,title] of tabs){
    const a=link(title,s,{...paging,view:key,...key==="waterfall"&&{layout:"regions"}});
    if(key===view || (view==="spans"&&title==="Waterfall"))a.setAttribute("aria-current","page");
    views.append(a);
  }
  if(s.has("overlay")&&view==="waterfall"){
    const remove=link(`Overlay: ${short(s.get("overlay"))} ×`,s,{overlay:null});
    remove.title=s.get("overlay");remove.className="ex-overlay";views.append(remove);
  }
  const inputs=stages(s);
  if(!Array.isArray(inputs)||inputs.length>4)throw Error("Invalid input selections");
  for(const [i,step] of [...inputs.entries()].reverse()){
    const name=step.attr||step.by||step.source||step.group||step.mode||"records";
    const a=link(`Input ${i+1}: ${name} ›`,new URLSearchParams(),{...step,view:"log",inputs:i?JSON.stringify(inputs.slice(0,i)):null});
    a.title=Object.entries(step).map(([k,v])=>`${k}: ${v}`).join("\n");chips.prepend(a);
  }
  if(chips.childElementCount)chips.prepend(el("small","Selection","ex-caption"));
  if(s.has("group"))chips.append(el("small","Group by","ex-caption"),link(`${s.get("by")||s.get("group")} ×`,s,regroup));
  if(s.has("member"))chips.append(link(`Group: ${s.get("member")} ×`,s,{...camera,member:null}));
  if(s.has("min_records"))chips.append(link(`Count ≥ ${s.get("min_records")} ×`,s,{...camera,min_records:null}));
  if(s.has("metric"))chips.append(el("small","Measure","ex-caption"),link(`${s.get("metric")} ×`,s,{metric:null,order:null}));
  const editor=el("details"),summary=el("summary","Query"),form=el("form"),note=el("span",undefined,"meta");
  editor.append(summary,form);host.append(editor);
  const input=(title,key,placeholder)=>{
    const field=el("input");field.placeholder=placeholder;field.value=label(s,key);
    const wrap=el("label",title);wrap.append(field);form.append(wrap);return field;
  };
  const select=(title,key,options)=>{
    const field=el("select");
    for(const [value,name] of options)field.add(new Option(name,value));
    if(s.has(key))field.value=s.get(key);
    const wrap=el("label",title);wrap.append(field);form.append(wrap);return field;
  };
  const source=select("From","source",[["","All recordings"]]);
  if(s.has("source"))source.add(new Option(s.get("source"),s.get("source"),true,true));
  const attr=input("Where present","attr","Attribute");
  const val=input("Equals","val","s:text or i:42");
  const group=select("Group by","group",dimensions);
  const by=input("Role or attribute","by","Declared name");
  const minimum=input("Having count ≥","min_records","Any");
  minimum.type="number";minimum.min=1;minimum.max=4294967295;
  const metric=input("Measure","metric","Integer argument");
  const order=select("Table order","order",[["count","Most records"],["sum","Largest sum"],["first","First seen"],["name","Name"]]);
  const names=el("datalist");names.id="ex-names";
  for(const f of [attr,by,metric])f.setAttribute("list",names.id);
  function adjust(){
    by.parentElement.hidden=group.value!=="role";by.required=group.value==="role";
    order.options[1].disabled=!metric.value.trim();
    if(order.options[1].disabled&&order.value==="sum")order.value="count";
  }
  group.onchange=adjust;metric.oninput=adjust;adjust();
  const submit=el("button","Apply");form.append(names,submit,link("Reset",new URLSearchParams(),{view:"log"}));
  const step=previous(s,filterKeys);
  if(Object.keys(step).length){
    form.append(inputs.length<4?link("Use current result as input",new URLSearchParams(),
      {view:"log",inputs:JSON.stringify([...inputs,step])}):el("span","Four input stages in use.","meta"));
  }
  form.append(note);
  editor.ontoggle=async()=>{
    if(!editor.open||names.options.length)return;
    try{
      vocabulary??=await get("vocabulary",new URLSearchParams(),signal);
      if(signal.aborted)return;
      for(const name of vocabulary.fields)names.append(new Option(name,name));
      for(const name of vocabulary.sources)if(name!==s.get("source"))source.add(new Option(name,name));
      if(vocabulary.more)note.textContent="Showing the first 1,024 declarations.";
    }catch(e){if(!signal.aborted)note.textContent=`Could not load suggestions: ${e.message}`;}
  };
  form.onsubmit=e=>{
    e.preventDefault();
    const attribute=attr.value.trim(),dimension=group.value,name=dimension==="role"?by.value.trim():"";
    if(dimension==="role"&&!name){note.textContent="Choose a grouping attribute.";return;}
    if(val.value&&!attribute&&!s.has("slot")){note.textContent="Choose the attribute for this value.";return;}
    const groupingChanged=dimension!==label(s,"group")||name!==label(s,"by");
    const changes={...camera,source:source.value||null,attr:attribute||null,
      val:val.value?(/^(s|i|at|r):/.test(val.value)?val.value:`s:${val.value}`):null,
      min_records:minimum.value||null,metric:metric.value.trim()||null,order:order.value==="count"?null:order.value,
      ...(groupingChanged&&{group:dimension||null,by:name||null,relative:null}),
      ...(attribute&&{slot:null,slot_label:null}),...(s.get("mode")==="interacting"&&attribute&&{mode:"expand"})};
    Object.assign(changes,{facet:attribute?"value":"attribute",prefix:null});
    if(source.value!==label(s,"source"))Object.assign(changes,{chart:null,pick:null,mark:null,center:null,overlay:null});
    location.hash=href(s,changes);editor.open=false;
  };
}

function table(host,s,rows,{el,link,ts}){
  const table=el("table",undefined,"ex-table"),head=table.createTHead().insertRow(),body=table.createTBody();
  const metric=s.get("metric");
  const column=(title,caption)=>{
    const th=el("th",title);
    if(caption)th.append(el("small",caption,"ex-caption"));
    head.append(th);
  };
  column(s.get("by")||s.get("group")||"Selection",s.has("group")?"Group":"");
  column("Records","Distinct events");
  if(metric){
    column("Samples","Numeric values");
    for(const title of ["Sum","Min","Max"])column(title);
  }
  column("First seen","UTC");
  for(const r of rows){
    const row=body.insertRow(),label=row.insertCell();
    const read=link(r.label||r.lane,s,{...camera,view:"log",member:s.has("group")?r.lane:null});
    read.title=r.lane;label.append(read);
    if(r.target)label.append(el("br"),link("Relationships",s,relationships(r.target)));
    for(const v of [r.records,...(metric?[r.samples,r.total,r.minimum,r.maximum]:[])])row.insertCell().textContent=number(v);
    const first=row.insertCell();first.textContent=ts(r.start_ns).slice(11,23);
    first.title=`${ts(r.start_ns)} – ${ts(r.end_ns)}`;
  }
  host.append(table);
}

function neighborhood(host,s,data,{el,link,waterfallLink,filterKeys}){
  const root=el("div",undefined,"ex-root"),map=el("div",undefined,"ex-map"),branches=el("div",undefined,"ex-branches");
  const center=data.center,tools=el("nav",undefined,"lc-tools");
  root.append(el("span",center?"In focus":"From","meta"),
    el("strong",center?.label|| (center?short(center.target):"Selected records")));
  if(center?.label)root.append(el("small",short(center.target),"meta"));
  if(center){
    root.title=center.target;
    if(!center.resolved)root.append(el("p","Unresolved reference","lc-warning"));
    if(center.target.includes("/defs/")){
      tools.append(link(`${number(center.uses)} direct uses across all recordings`,new URLSearchParams(),
        {view:"log",subject:center.target,mode:"uses",center:center.target}),
        link("Highlight in Log",s,{view:"log",highlight:center.target,highlight_attr:null}));
      if(short(center.target).startsWith("object_store.object:")){
        tools.append(link("Byte ranges",new URLSearchParams(),{view:"activity",group:"role",by:"watertown.io.target",
          subject:center.target,role:"watertown.io.target",mode:"uses",attr:"watertown.io.bytes_read",center:center.target}));
      }
    }
    tools.append(link("All relationships",s,relationships(null)));
  }
  tools.append(link(s.has("builtins")?"Application only":"Include built-ins",s,{builtins:s.has("builtins")?null:true}));
  if(s.has("chart"))tools.append(link("Return to waterfall",s,{view:"waterfall",layout:"regions"}));
  root.append(tools);
  const inputs=stages(s), step=previous(s,filterKeys);
  if(Object.keys(step).length)inputs.push(step);
  const recordFocus=center&&!center.target.includes("/defs/");
  if(center&&!recordFocus)inputs.push({subject:center.target,mode:"uses"});
  const groups=new Map();
  for(const row of data.rows){
    const name=row.slot_owner?`${row.role} · ${row.slot_owner}`:row.role;
    if(!groups.has(name))groups.set(name,[]);
    groups.get(name).push(row);
  }
  for(const [role,items] of groups){
    const branch=el("div",undefined,"ex-branch");
    const heading=el("h3",role);
    heading.prepend(el("small","Role ","ex-caption"));
    branch.append(heading);
    for(const r of items){
      const item=el("div",undefined,"ex-item"),actions=el("nav",undefined,"lc-tools");
      const title=link(r.label||r.entity_key,s,relationships(r.target));
      title.title=r.target;
      const count=`${number(r.records)} ${center&&!recordFocus?"shared ":""}record${r.records==="1"?"":"s"}`;
      const countLink=!r.slot_owner&&inputs.length<=4&&!recordFocus?
        link(count,new URLSearchParams(),{view:"log",inputs:inputs.length?JSON.stringify(inputs):null,subject:r.target,role:r.role,mode:"uses"}):
        el("small",count);
      item.append(title,countLink);
      if(!r.resolved)item.append(el("span","Unresolved","lc-warning"));
      const example=link(r.message,s,{...camera,view:"log",focus:r.address,panel:"record"});
      example.prepend(el("small","Example record · ","ex-caption"));
      example.className="ex-example";example.title="Inspect this example record";item.append(example);
      if(!r.slot_owner)actions.append(link("Group by role",s,{...regroup,view:"table",group:"role",by:r.role}));
      if(r.trace_id&&r.span_id){
        actions.append(waterfallLink(s,r.trace_id,r.span_id,r.address),
          link("Overlay",s,{view:"waterfall",layout:"regions",chart:r.trace_id,overlay:r.target,
            pick:null,mark:null,focus:r.address,focus_ns:null,...s.get("chart")!==r.trace_id&&{wt0:null,wt1:null,wr0:null,wr1:null}}));
      }
      if(r.role==="watertown.io.target"){
        actions.append(link("Byte ranges",s,{...regroup,view:"activity",group:"role",by:r.role,
          subject:r.target,role:r.role,mode:"uses",attr:"watertown.io.bytes_read",val:null,slot:null}));
      }
      item.append(actions);branch.append(item);
    }
    branches.append(branch);
  }
  if(!data.rows.length)branches.append(el("p","No related entities in this selection."));
  map.append(root,branches);host.append(map);
}

function activity(host,s,data,{el,link,duration,ts}){
  const tools=el("nav",undefined,"lc-tools"),offset=Number(s.get("lane_offset")??((data.lanes[0]?.pos??1)-1));
  if(s.has("from_ns"))tools.append(link("Full range",s,{from_ns:null,to_ns:null}));
  if(s.has("group"))tools.append(link(data.relative?"Shared time":"Lane-relative",s,
    {relative:data.relative?null:true,from_ns:null,to_ns:null,focus_ns:null}));
  const page=data.lanes.some(l=>l.pinned)?2:3;
  if(offset)tools.append(link("Previous lanes",s,{lane_offset:Math.max(0,offset-page)}));
  if(offset+page<data.lane_count)tools.append(link("Next lanes",s,{lane_offset:offset+page}));
  if(s.has("lane_search")||s.has("pin")||offset)tools.append(link("Reset lanes",s,lanes));
  host.append(tools);
  if(!data.overview){host.append(el("p","No records in this window."));return;}
  const {from_ns,to_ns,width_ns,bins}=data.overview;
  const ranges=bins.some(b=>b["watertown.io.bytes_read"]!=null);
  tools.append(el("small",ranges?"Byte offset → 0 to object size · amber = partial read":"Width = records per interval","ex-caption"));
  const columns=data.lanes.length?data.lanes:[{lane:"all",label:"Selection",visible:data.visible}];
  const plot=el("div",undefined,"ex-plot"),axis=el("div",undefined,"ex-axis");
  const start=BigInt(from_ns),end=BigInt(to_ns),width=BigInt(width_ns);
  const extent=end-start,top=t=>`${Number((t-start)*100000n/extent)/1000}%`;
  const elapsed=t=>duration(t-BigInt(data.origin_ns));
  plot.style.setProperty("--lanes",columns.length);
  plot.append(el("span",data.relative?"Lane elapsed ↓":"Elapsed ↓","meta"),axis);
  for(let i=0n;i<10n;i++){
    const at=start+extent*i/10n;
    if(i && extent<10n)break;
    const tick=el("span",elapsed(at));tick.style.top=top(at);axis.append(tick);
  }
  const peak=Math.max(...bins.map(b=>Number(b.n)));
  for(const [index,lane] of columns.entries()){
    const title=el("div",undefined,"ex-lane"),track=el("div",undefined,"ex-track");
    track.classList.toggle("ex-alternate",index%2===1);
    title.style.gridColumn=track.style.gridColumn=String(index+2);
    title.append(lane.target?link(lane.label,s,relationships(lane.target)):el("strong",lane.label),
      el("span",`${number(lane.visible)} records`,"meta"));
    title.title=lane.label;
    for(const cell of bins.filter(b=>b.lane===lane.lane)){
      const t=BigInt(cell.start_ns),stop=t+width>end?end:t+width,one=cell.n==="1";
      const zoom=!one&&stop-t>1n&&stop-t<extent;
      const action=zoom?{from_ns:t,to_ns:stop,focus:null,focus_ns:null}:
        {view:"log",bins:null,focus:cell.address,focus_ns:data.relative?cell.clock_ns:null,panel:"record",field:null,after:null};
      const mark=link(one?"1":number(cell.n),s,action);
      mark.className="ex-band";mark.style.top=top(t);
      mark.style.width=`${Math.max(6,100*Math.sqrt(Number(cell.n)/peak))}%`;
      mark.title=`${data.relative?elapsed(t):ts(t)} · ${cell.n} record${one?"":"s"} · ${zoom?"Zoom":"Inspect"}`;
      if(cell.highlighted)mark.classList.add("ex-hit");
      if(cell["watertown.io.bytes_read"]!=null){
        const [off,len,size]=["offset","bytes_read","size"].map(k=>BigInt(cell[`watertown.io.${k}`]));
        if(size<=0n||off<0n||len<0n||off+len>size)throw Error(`Invalid byte interval at ${cell.address}`);
        mark.style.left=`${Number(off*10000n/size)/100}%`;
        mark.style.width=`${Number(len*10000n/size)/100}%`;
        mark.textContent=`${len} B`;
        mark.title=`Bytes [${off}, ${off+len}) of ${size} · ${mark.title}`;
        mark.classList.toggle("ex-partial",len!==size);
      }
      mark.setAttribute("aria-label",mark.title);track.append(mark);
    }
    plot.append(title,track);
  }
  host.append(plot);
}

export async function explore(host,pages,s,view,ui){
  const {get,signal,status,link,el}=ui;
  const query=new URLSearchParams(s);
  const path=view==="activity"?"canvas/window":view==="table"?"groups":"relationships";
  if(view==="activity"){
    query.set("activity","true");query.set("bins","40");query.delete("summary");
  }
  const data=await get(path,query,signal);
  if(signal.aborted)return;
  if(view==="activity"){
    status.textContent=`${number(data.visible)} visible · ${number(data.displayed)} records`;
    activity(host,s,data,ui);return;
  }
  status.textContent="";
  if(view==="relationships")neighborhood(host,s,data,ui);
  else if(data.rows.length)table(host,s,data.rows,ui);
  else host.append(el("p","No groups in this selection."));
  const offset=Number(s.get("offset")||0);
  if(offset)pages.append(link("First page",s,{offset:null}));
  if(data.more)pages.append(link("Next page",s,{offset:offset+data.rows.length}));
}
