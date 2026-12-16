// SPDX-License-Identifier: Apache-2.0

// Keep one bounded reading window while stepping between its records.
let page;
function milliseconds(ns){
  if(ns<0n)return `−${milliseconds(-ns).slice(1)}`;
  const fraction=(ns%1000000n).toString().padStart(6,"0").replace(/0{1,3}$/,"");
  return `+${ns/1000000n}.${fraction}ms`;
}
function shortAddress(address){
  const parts=address.split("/");
  return `${parts[4]}:${parts[6]}`;
}
function caption(field){
  return field.target_name || field.entity_key || shortAddress(field.target);
}
function typeName(type){
  return type?.entity?`entity<${type.entity}>`:type;
}

export async function logCanvas(host,s,{signal,get,el,href,link,ts,duration,switchView,waterfallLink,filterKeys,status}){
  const top=s.get("panel")==="top", mode=s.get("mode"), grouped=s.has("group");
  const expanded=mode==="expand" || mode==="interacting";
  const query=new URLSearchParams(s);
  query.delete("panel");
  query.delete("field");
  if(query.has("guid")){
    query.set("scope_guid",query.get("guid"));
    query.delete("guid");
  }
  if(top)query.set("summary","true");
  const key=new URLSearchParams(query);
  key.delete("focus");
  const camera=new URLSearchParams(key);
  for(const k of ["highlight","summary","summary_lane","builtins"])camera.delete(k);
  const focus=s.get("focus");
  const sameWindow=page && page.camera===camera.toString() && focus && page.data.rows.some(r=>r.address===focus);
  const reuse=sameWindow && page.key===key.toString();
  if(sameWindow){
    if(page.anchor)query.set("focus",page.anchor);
    else query.delete("focus");
  }
  const data=reuse?page.data:await get("canvas/window",query,signal);
  if(signal.aborted)return;
  const selected=focus?data.rows.find(r=>r.address===focus):data.rows[0];
  if(!focus && selected)s.set("focus",selected.address);
  const time=t=>milliseconds(BigInt(t)-BigInt(data.origin_ns));
  const tools=el("nav",undefined,"lc-tools"), body=el("div",undefined,"lc-body");
  const list=el("div",undefined,"lc-list"), tip=el("div",undefined,"lc-tip");
  tip.hidden=true;tip.setAttribute("role","tooltip");
  const all={bins:null,from_ns:null,to_ns:null};
  const choose=address=>({...all,focus:address,panel:null,field:null});
  const step=address=>({focus:address,field:null});
  const resetLanes={lane_offset:null,lane_search:null,pin:null,summary_lane:null};
  const group=(group,by=null)=>({...resetLanes,group,by});
  const clearSeed={mode:null,role:null,subject:null};
  const predicateChange={lane_offset:null,summary_lane:null,mode:mode==="interacting"?"expand":mode};
  const fresh={...clearSeed,...group(null),...all,panel:null,field:null,slot_label:null};
  const predicates=filterKeys.filter(k=>k!=="guid");
  for(const k of predicates)fresh[k]=null;
  const statementFilter=statement=>({...predicateChange,statement,
    ...s.has("slot")&&{slot:null,slot_label:null,val:null}});
  const fieldKey=f=>f.field??`@${f.name}`;
  const explore=(r,f)=>({focus:r.address,panel:"record",field:fieldKey(f)});
  const stats=lane=>({panel:"top",summary_lane:lane,field:null});
  const describe=target=>target.includes("/defs/")?target.split("/defs/")[1]:shortAddress(target);
  const banner=el("div",undefined,"lc-tools lc-selection");
  if(s.has("subject")){
    const subject=describe(s.get("subject"));
    const action=mode==="virtual"?"Virtual log":mode==="interacting"?"Interacting traces":s.get("role")||"Direct uses";
    banner.append(link(`${action}: ${subject} ×`,s,{...clearSeed,lane_offset:null,summary_lane:null}));
  }
  if(s.has("highlight"))banner.append(link(`Highlight: ${describe(s.get("highlight"))} ×`,s,{highlight:null}));
  if(expanded){
    banner.append(link("Matches only",s,{...group(null),mode:s.has("subject")?"uses":null}));
  }else if(mode!=="virtual" && (s.has("subject")||filterKeys.some(k=>s.has(k)))){
    banner.append(link("Expand current matches to traces",s,{...group("trace"),mode:"expand"}));
  }
  if(banner.childNodes.length)host.append(banner);
  const read=link("Read",s,{bins:null}),fit=link("Fit",s,{...all,bins:32,panel:null});
  (s.has("bins")?fit:read).setAttribute("aria-current","page");
  tools.append(read,fit,link("First record",s,choose(null)));
  const grouping=el("form",undefined,"lc-group"), role=el("input"), names=el("datalist");
  names.id="lc-roles";
  const roles=new Set(data.rows.flatMap(r=>r.fields.filter(f=>!f.slot_owner).map(f=>f.name)));
  for(const name of [...roles].sort())names.append(new Option(name,name));
  role.setAttribute("list",names.id);role.placeholder="Declared role";role.value=s.get("by")||"";
  role.setAttribute("aria-label","Declared role or attribute");role.required=true;
  grouping.append(role,names,el("button","Group"));
  grouping.onsubmit=e=>{e.preventDefault();location.hash=href(s,group("role",role.value));};
  tools.append(link("One lane",s,group(null)),link("By trace",s,group("trace")),grouping,link("Top",s,stats(null)));
  if(s.has("from_ns"))tools.append(link("Full range",s,all));
  const previous=()=>link("Earlier",s,step(data.previous));
  const next=()=>link("Later",s,step(data.next));
  if(data.previous)tools.append(previous());
  if(data.next)tools.append(next());
  status.textContent=`${data.matched} matched · ${data.displayed} displayed · ${data.total} loaded`;
  tools.append(el("span",`${data.visible} visible · ${data.placements} placements`,"meta"));
  host.append(tools,tip);
  if(grouped){
    const nav=el("nav",undefined,"lc-tools"), search=el("form",undefined,"lc-group"), input=el("input");
    input.type="search";input.placeholder="Search lanes";input.value=s.get("lane_search")||"";
    input.setAttribute("aria-label","Search lanes");
    search.append(input,el("button","Find"));
    search.onsubmit=e=>{e.preventDefault();location.hash=href(s,{lane_search:input.value||null,lane_offset:null,summary_lane:null});};
    const offset=Number(s.get("lane_offset")||0), size=data.lanes.some(l=>l.pinned)?2:3;
    nav.append(el("strong",`${s.get("by")||"Trace"} · ${data.lane_count} lanes`),search);
    if(offset)nav.append(link("Previous lanes",s,{lane_offset:Math.max(0,offset-size),summary_lane:null}));
    if(offset+data.lanes.length<data.lane_count)nav.append(link("Next lanes",s,{lane_offset:offset+size,summary_lane:null}));
    if(offset || s.has("lane_search") || s.has("pin"))nav.append(link("Reset lanes",s,resetLanes));
    host.append(nav);
  }
  if(focus && (s.has("bins")?data.outside:!selected)){
    const outside=el("div","Selected record is outside this window or unavailable. ","lc-warning");
    outside.append(link("Locate in recording",new URLSearchParams(),{view:"canvas",focus})," · ",
      link("Clear selection",s,{focus:null,panel:null}));
    host.append(outside);
  }
  if(data.visible==="0"){
    host.append(el("p","No records in this window."));
    return;
  }
  function entityActions(host,target,role){
    host.append(link("Highlight",s,{highlight:target}));
    if(role)host.append(link(`Filter by ${role}`,s,{...predicateChange,mode:"uses",subject:target,role}));
    host.append(link("Virtual log",s,{...fresh,mode:"virtual",subject:target,highlight:null}));
    const confirm=el("details"), replaced=predicates.filter(k=>s.has(k)).map(k=>`${k} = ${s.get(k)}`);
    if(s.has("subject"))replaced.push(`${s.get("role")||mode} = ${describe(s.get("subject"))}`);
    confirm.append(el("summary","Show interacting traces"),
      el("p",`Find direct uses of ${describe(target)} in any role and show their complete traces.`));
    if(replaced.length)confirm.append(el("p",`Replaces: ${replaced.join(", ")}.`));
    confirm.append(link("Search loaded traces",s,{...fresh,group:"trace",mode:"interacting",subject:target,highlight:null}));
    host.append(confirm);
  }
  function summaryPanel(){
    const panel=el("aside",undefined,"lc-inspector"), lane=data.lanes.find(l=>l.lane===s.get("summary_lane"));
    const nav=el("nav",undefined,"lc-tools");
    nav.append(link("Visible records",s,stats(null)),link("Close",s,{panel:null,summary_lane:null}));
    panel.append(nav,el("strong",`${lane?.label??"All visible lanes"} · ${lane?.visible??data.visible} records`),
      el("h3","Top statements"));
    for(const item of data.summary.statements){
      const a=link(`${item.records} · ${item.label||item.statement}`,s,statementFilter(item.statement));
      a.title=item.statement;
      panel.append(a,el("br"));
    }
    panel.append(el("h3","Top entities"),link(s.has("builtins")?"Application only":"Include built-ins",s,
      {builtins:s.has("builtins")?null:true}));
    for(const item of data.summary.entities){
      const entry=el("details");
      entry.append(el("summary",`${item.records} uses · ${item.display_name?`${item.display_name} · `:""}${item.entity_key}`),
        el("p",`${item.definitions} definition records · ${item.target}`,"meta"));
      entityActions(entry,item.target);
      panel.append(entry);
    }
    if(!data.summary.entities.length)panel.append(el("p","No direct entity uses in this population."));
    return panel;
  }
  if(top)body.append(summaryPanel());
  if(data.overview){
    const {from_ns,to_ns,width_ns,bins}=data.overview;
    const byStart=new Map(bins.map(b=>[b.start_ns,b]));
    const peak=bins.reduce((n,b)=>BigInt(b.n)>n?BigInt(b.n):n,1n);
    for(let start=BigInt(from_ns);start<BigInt(to_ns);start+=BigInt(width_ns)){
      const stop=start+BigInt(width_ns)<BigInt(to_ns)?start+BigInt(width_ns):BigInt(to_ns);
      const bin=byStart.get(String(start)), row=el("div",undefined,"lc-bin");
      row.append(el("span",time(start),"count"));
      row.title=`${ts(start)} to ${ts(stop)} (exclusive)`;
      if(bin){
        const range={from_ns:start,to_ns:stop,panel:null};
        const count=link(`${bin.n} record${bin.n==="1"?"":"s"}${bin.selected?" · 1 selected":""}`+
          `${bin.highlighted!=="0"?` · ${bin.highlighted} highlighted`:""}${expanded?` · ${bin.matched} matched`:""}`,s,{...range,bins:null});
        count.className="lc-density";
        count.style.setProperty("--width",`${Number(1000n*BigInt(bin.n)/peak)/10}%`);
        row.classList.toggle("lc-selected",!!bin.selected);
        row.append(count);
        if(stop-start>1n && bin.n!=="1")row.append(link("Zoom",s,range));
      }else row.append(el("span","0","meta"));
      list.append(row);
    }
    body.append(list);host.append(body);
    return;
  }
  if(!reuse)page={key:key.toString(),camera:camera.toString(),anchor:query.get("focus"),data,
    top:sameWindow?page.top:0,left:sameWindow?page.left:0};
  signal.addEventListener("abort",()=>{page.top=list.scrollTop;page.left=list.scrollLeft;},{once:true});
  const related=new Set();
  const outgoing=selected?.fields.filter(f=>f.target && !f.entity_key && f.origin)??[];
  const incoming=selected?.backlinks??[];
  if(selected){
    const links=el("nav",undefined,"lc-links");
    const neighbors=(label,fields,key)=>{
      if(!fields.length)return;
      const group=el("span",label);
      for(const f of fields){
        const address=f[key];
        related.add(address);
        const ref=link(`${f.name??f.field} · ${shortAddress(address)}`,s,choose(address));
        ref.title=address;
        group.append(" ",ref);
      }
      links.append(group);
    };
    neighbors("References",outgoing,"origin");
    links.append(el("strong",shortAddress(selected.address)));
    neighbors("Referenced by",incoming,"source");
    if(selected.more_backlinks){
      links.append(link("All mentions",new URLSearchParams(),{target:selected.address}));
    }
    links.append(el("span",`${time(selected.time_ns)} elapsed`,"meta"));
    tools.insertBefore(link("Inspect",s,{panel:"record"}),tools.lastChild);
    tools.insertBefore(link("Stack",s,{panel:"stack"}),tools.lastChild);
    host.append(links);
  }
  const head=el("div",undefined,"lc-head meta");
  const legend=el("span","Message · ");
  legend.append(el("b","argument","lc-arg")," · ",el("b","reference","lc-ref"));
  if(grouped){
    list.classList.add("lc-grouped");
    list.style.setProperty("--lanes",data.lanes.length);
    for(const lane of data.lanes){
      const header=el("div",undefined,"lc-lane");
      const title=el("strong",lane.label);
      title.title=lane.target||lane.lane;
      header.append(title,el("span",`${lane.visible} in range · ${lane.records} records`),
        link(lane.pinned?"Unpin":"Pin",s,{pin:lane.pinned?null:lane.lane,lane_offset:null,summary_lane:null}),
        link("Top",s,stats(lane.lane)));
      if(lane.target)header.append(link("Highlight",s,{highlight:lane.target}));
      head.append(header);
    }
  }else head.append(el("span","Thread : ID"),legend,el("span","Since previous"));
  list.append(head);

  function hide(){tip.hidden=true;}
  function inspect(node,detail,active){
    const target=node.querySelector("a")??node;
    node.dataset.detail="";
    target.setAttribute("aria-description",detail);
    target.tabIndex=active?0:-1;
    node.onmouseenter=target.onfocus=()=>{
      const box=node.getBoundingClientRect();
      tip.textContent=detail;
      tip.hidden=false;
      tip.style.left=`${Math.max(8,Math.min(box.left,innerWidth-tip.offsetWidth-8))}px`;
      tip.style.top=`${box.top>tip.offsetHeight+12?box.top-tip.offsetHeight-6:box.bottom+6}px`;
    };
    node.onmouseleave=target.onblur=hide;
    return node;
  }
  list.onscroll=hide;
  window.addEventListener("scroll",hide,{signal});
  window.addEventListener("resize",hide,{signal});
  function fieldDetail(f){
    return [f.name,f.field??"statement",typeName(f.declaration?.type),f.declaration?.desc,
      f.target??f.label,f.target&&!f.origin?"Unresolved reference":null].filter(Boolean).join("\n");
  }
  function reference(r,f){
    if(!f?.target)return el("span","[reference unavailable]","lc-warning");
    if(!f.origin && !f.entity_key)return el("span",`[unresolved: ${f.target}]`,"lc-warning");
    const a=link(f.origin?caption(f):`Unresolved: ${f.target}`,s,f.entity_key?explore(r,f):choose(f.origin));
    a.className="lc-ref";
    return a;
  }
  function sentence(r,active){
    const line=el("div",undefined,"lc-message");
    if(!r.runs.length)line.textContent=r.message;
    for(const run of r.runs){
      if(run.slot==null){line.append(run.text);continue;}
      const field=r.fields.find(f=>f.field===`args.${run.slot}`);
      const value=run.target?reference(r,field):link(run.text,s,field?explore(r,field):{focus:r.address,panel:"record"});
      if(!run.target)value.className="lc-arg";
      if(r.marked_fields?.includes(field?.field))value.classList.add("lc-mark");
      const type=run.type===2?"u64":run.type===1?"string":typeName(field?.declaration?.type)??(field?.entity_key?"entity":"record");
      const detail=[run.name||field?.name||`args.${run.slot}`,`${type} · argument ${run.slot}${run.format?` · :${run.format}`:""}`,
        field?.declaration?.desc,run.type===1 && run.value!=null?JSON.stringify(run.value):run.value??run.target??`${run.chars} characters · Inspect for preview`,
        run.shortened?"Shortened for display":null].filter(Boolean).join("\n");
      line.append(inspect(value,detail,active));
    }
    return line;
  }
  function secondary(r,active){
    const line=el("div",undefined,"lc-meta");
    for(const f of r.fields){
      if(f.field?.startsWith("args."))continue;
      const item=el("span",f.name==="log.level"?"":`${f.name} = `);
      if(f.target){
        item.append(reference(r,f));
        if(r.marked_fields?.includes(f.field))item.classList.add("lc-mark");
        inspect(item,fieldDetail(f),active);
      }else{
        item.append(f.label+(f.shortened?"…":""));
        inspect(item,fieldDetail(f),active);
      }
      line.append(item);
    }
    if(r.defined)line.append(el("strong","Defines highlighted entity","lc-mark"));
    if(expanded && r.matched)line.append(el("strong","Seed match","lc-mark"));
    if(r.more_fields)line.append(link("More fields",s,{focus:r.address,panel:"record"}));
    if(r.span_id){
      const span=link(r.span_name||r.span_id,s,{focus:r.address,panel:"record"});
      line.append(inspect(span,`Active span · ${r.trace_id}/${r.span_id}\n${duration(r.duration_ns)}`,active));
    }else line.append(el("span","No trace"));
    const source=link(r.source_file?`${r.source_file.split("/").at(-1)}:${r.source_line}`:"Statement unavailable",
      s,{focus:r.address,panel:"record"});
    source.className="lc-source";
    line.append(inspect(source,`${r.source_file??r.logger}:${r.source_line??"?"}\n${r.template??"Missing statement"}\n${r.guid}:${r.stmt}`,active));
    return line;
  }

  let prev=data.previous_ns, instant, activeRow, columns;
  for(const [index,r] of data.rows.entries()){
    if(!instant || prev!==r.time_ns){
      instant=el("div",undefined,"lc-instant");list.append(instant);
      columns=new Map();
      for(const lane of data.lanes){
        const col=el("div",undefined,"lc-column");
        instant.append(col);columns.set(lane.lane,col);
      }
    }
    for(const position of r.positions??[{previous_ns:prev}]){
      const active=r===selected, row=el("div",undefined,"lc-row");
      row.classList.toggle("lc-selected",active);
      row.classList.toggle("lc-related",related.has(r.address));
      row.classList.toggle("lc-highlight",r.uses>0 || r.defined);
      row.dataset.index=index;
      const id=link(`${r.thread}:${r.seq}`,s,step(r.address));
      id.tabIndex=active || (!selected && index===0)?0:-1;
      id.className="lc-id";
      id.title=r.address;
      if(active){activeRow??=row;id.setAttribute("aria-current","true");}
      const delta=el("span",position.previous_ns==null?"—":milliseconds(BigInt(r.time_ns)-BigInt(position.previous_ns)),"lc-delta");
      delta.title=ts(r.time_ns);
      row.append(id,sentence(r,active),delta,secondary(r,active));
      row.onclick=e=>{if(!e.target.closest("a,[data-detail]"))location.hash=id.hash;};
      (grouped?columns.get(position.lane):instant).append(row);
    }
    prev=r.time_ns;
  }
  if(data.next)list.append(next());
  const panel=el("aside",undefined,"lc-inspector");
  if(!top && s.has("panel") && selected)body.append(panel);
  body.append(list);host.append(body);
  list.scrollLeft=page.left;
  if(activeRow){
    const instant=activeRow.closest(".lc-instant");
    list.scrollTop=page.top;
    const column=activeRow.closest(".lc-column");
    if(column && (column.offsetLeft<list.scrollLeft || column.offsetLeft+column.offsetWidth>list.scrollLeft+list.clientWidth))
      list.scrollLeft=column.offsetLeft;
    if(instant.offsetTop<list.scrollTop+head.offsetHeight || instant.offsetTop+instant.offsetHeight>list.scrollTop+list.clientHeight)
      list.scrollTop=activeRow.offsetTop+instant.offsetTop-list.clientHeight/2;
    activeRow.querySelector(".lc-id").focus({preventScroll:true});
  }
  host.addEventListener("keydown",e=>{
    if(signal.aborted || e.ctrlKey || e.metaKey || e.altKey || e.target.matches("input,select,textarea"))return;
    if(e.key==="Escape" && !tip.hidden){hide();return;}
    const index=Number(e.target.closest(".lc-row")?.dataset.index);
    const up=data.rows[index-1]?.address??data.previous, down=data.rows[index+1]?.address??data.next;
    const move={ArrowUp:up&&step(up),ArrowDown:down&&step(down),
      ArrowLeft:outgoing.length&&choose(outgoing[0].origin),ArrowRight:incoming.length&&choose(incoming[0].source),
      a:{panel:s.has("panel")?null:"record"},Escape:{panel:null}}[e.key];
    if(!move || (e.key.startsWith("Arrow")&&!Number.isInteger(index)))return;
    e.preventDefault();location.hash=href(s,move);
  },{signal});
  if(top || !selected || !s.has("panel"))return;
  const r=selected;
  const actions=el("nav",undefined,"lc-tools");
  actions.append(link("Record",s,{panel:"record"}),link("Stack",s,{panel:"stack"}),
    link("Timeline",s,{...switchView(null),focus:r.address}),link("Close",s,{panel:null}));
  if(r.span_id)actions.append(waterfallLink(s,r.trace_id,r.span_id,r.address));
  panel.append(actions,el("strong",ts(r.time_ns)),el("p",r.address,"address"),el("p",r.message,"message"));
  const load=(path,params)=>get(path,new URLSearchParams(params),signal);
  function table(items){
    const dl=el("dl");
    for(const [k,v] of items){
      const dd=el("dd");dd.append(v);dl.append(el("dt",k),dd);
    }
    return dl;
  }
  try{
    if(s.get("panel")==="stack"){
      const capture=await load("record-stack",{address:r.address});
      if(signal.aborted)return;
      const source=capture.source, frames=el("ol");
      frames.start=0;
      frames.append(el("li",source?`${source.mod} (${source.file}:${source.line}:${source.column})`:"Source unavailable"));
      for(const frame of capture.symbols)frames.append(el("li",frame.full));
      panel.append(frames);
      if(!capture.frames.length)panel.append(el("p","No caller frames recorded."));
      return;
    }
    panel.append(el("h3","Statement"),el("p",r.template??"Missing statement","message"),
      el("p",`${r.source_file??r.logger}:${r.source_line??"?"} · ${r.guid}:${r.stmt}`,"address"));
    const statement=`${r.guid}:${r.stmt}`;
    panel.append(link("Filter this statement",s,statementFilter(statement)));
    if(r.statement_origin)panel.append(" · ",link("Statement definition",s,{...choose(r.statement_origin),panel:"record"}));
    const field=r.fields.find(f=>fieldKey(f)===s.get("field"));
    if(field){
      const menu=el("div",undefined,"lc-actions");
      menu.append(el("strong",field.name),el("span",field.target?caption(field):field.label));
      if(field.target){
        entityActions(menu,field.target,field.slot_owner?null:field.name);
        if(field.origin)menu.append(link("Open definition",s,{...choose(field.origin),panel:"record"}));
      }else{
        const filter=field.slot_owner?{statement,slot:field.field.slice(5),attr:null}:
          {attr:field.name,slot:null,slot_label:null};
        menu.append(link("Filter this value",s,{...predicateChange,...filter,val:field.value}));
      }
      if(!field.slot_owner)menu.append(link(`Group by ${field.name}`,s,group("role",field.name)));
      panel.append(menu);
    }
    panel.append(el("h3","On this record"),table(r.fields.map(f=>[f.name,
      link(f.target?caption(f):f.label+(f.shortened?"…":""),s,explore(r,f))])));
    const fields=el("div"), more=el("button","Load fields and definitions");
    fields.append(more);panel.append(fields);
    let after="";
    more.onclick=async()=>{
      more.disabled=true;
      try{
        const detail=await load("record",{address:r.address,after});
        if(signal.aborted)return;
        fields.insertBefore(table(detail.fields.filter(f=>f.key!=="log.stack").map(f=>
          [f.key,(f.txt??f.num??f.object??"(empty)")+(f.shortened?"…":"")])),more);
        if(detail.more){after=detail.fields.at(-1).key;more.textContent="More fields";}
        else more.remove();
      }catch(e){if(!signal.aborted)fields.append(el("p",e.message,"lc-warning"));}
      finally{more.disabled=false;}
    };
    if(!r.span_id)return;
    panel.append(el("h3","Span and ancestors"));
    const scope=await load("canvas/scope",{chart:r.trace_id,pick:r.span_id});
    if(signal.aborted)return;
    if(scope.note)panel.append(el("p",scope.note,"lc-warning"));
    if(!scope.chain.length)return;
    const attrs=await load("entity-graph",{layer:"span-attributes",chart:r.trace_id,
      spans:scope.chain.map(b=>b.span_id).join(",")});
    if(signal.aborted)return;
    for(const span of scope.chain){
      const title=el("h4");
      title.append(link(span.name||span.span_id,s,{...choose(span.start_record),panel:"record"}),
        span.span_id===r.span_id?" (here)":"");
      panel.append(title,table(attrs.rows.filter(a=>a.span_id===span.span_id).map(a=>[a.name,a.value+(a.shortened?"…":"")])));
    }
  }catch(e){if(!signal.aborted)panel.append(el("p",`Could not inspect record: ${e.message}`,"lc-warning"));}
}
