// SPDX-License-Identifier: Apache-2.0
// The cache holds only local bindings. Even a parent outside the viewport is
// reached through the recorded parent ID, never by time or worker thread.
export function telescope(host,byId,load,entityHref,signal){
  const box=document.createElement("div"),cache=new Map();
  const starts=new Map();
  for(const span of byId.values())if(span.start)starts.set(span.start,span.name);
  box.className="span-telescope";box.setAttribute("role","tooltip");box.hidden=true;host.append(box);
  let active=null,pinned=false,timer=0,request;
  function line(parent,tag,text){
    const node=document.createElement(tag);node.textContent=text;parent.append(node);return node;
  }
  function reset(){
    clearTimeout(timer);request?.abort();request=null;active=null;pinned=false;
    box.classList.remove("pinned");box.hidden=true;box.replaceChildren();
  }
  box.onkeydown=e=>{
    if(e.key==="Escape"){e.preventDefault();reset();host.querySelector(".region-chart")?.focus({preventScroll:true});}
  };
  function render(chain){
    box.replaceChildren();const heading=line(box,"div","");
    line(heading,"strong",`Scope of ${active.name}`);
    line(heading,"small",pinned?"Pinned · Esc to dismiss":"A to pin and scroll · Esc to dismiss");
    const inheritedRoles=new Map();
    const table=document.createElement("table");
    table.setAttribute("aria-label","Attributes by ancestor span");
    const columns=line(table,"colgroup","");
    for(let i=0;i<3;i++)line(columns,"col","");
    for(const span of chain){
      let group;
      for(const row of cache.get(span.id)??[]){
        // A propagated role can be recorded unchanged at every child start.
        if(row.field.startsWith("context.")){
          if(inheritedRoles.get(row.name)===row.value&&!row.shortened)continue;
          inheritedRoles.set(row.name,row.value);
        }
        if(!group){
          group=table.createTBody();
          const label=line(group.insertRow(),"th",`${span.depth} · ${span.name}${span===active?" (here)":""}`);
          label.scope="rowgroup";label.colSpan=3;
        }
        const entry=group.insertRow(),key=line(entry,"th",row.name);
        const type=typeof row.type==="string"?row.type:`entity<${row.type.entity}>`;
        key.scope="row";key.title=`${row.name}: ${type}`;
        key.setAttribute("aria-label",key.title);
        line(entry,"td","=").setAttribute("aria-hidden","true");
        const owner=row.type?.entity==="span"?starts.get(row.value.split("/defs/")[0]):null;
        const value=row.value+(row.shortened?"…":"");
        const cell=line(entry,"td","");cell.title=value;
        if(row.type?.entity&&!row.shortened){
          const label=owner??(value.includes("/defs/")?decodeURIComponent(value.split("/defs/")[1]).replaceAll("~1","/").replaceAll("~0","~"):value);
          const link=line(cell,"a",label);link.href=entityHref(value);link.tabIndex=pinned?0:-1;
        }else cell.textContent=value;
      }
    }
    if(table.tBodies.length)box.append(table);
    else line(box,"p","No declared attributes on the recorded span chain.");
    if(chain[0].parent&&!byId.has(chain[0].parent))line(box,"p","Earlier parent not in this recording.");
    box.hidden=false;
  }
  async function show(span){
    const chain=[];for(let b=span;b;b=byId.get(b.parent))chain.push(b);chain.reverse();
    const missing=chain.filter(b=>!cache.has(b.id));
    const abort=new AbortController();request=abort;
    try{
      for(let i=0;i<missing.length;i+=32){
        const ids=missing.slice(i,i+32).map(b=>b.id),result=await load(ids,abort.signal);
        if(abort.signal.aborted)return;
        const batch=new Map(ids.map(id=>[id,[]]));
        for(const row of result.rows)batch.get(row.span_id).push(row);
        for(const [id,rows] of batch)cache.set(id,rows);
      }
      if(cache.size>256){
        const keep=new Set(chain.map(b=>b.id));
        for(const id of cache.keys()){if(cache.size<=256)break;if(!keep.has(id))cache.delete(id);}
      }
      render(chain);
    }catch(e){
      if(!abort.signal.aborted){box.textContent=`Could not load span attributes: ${e.message}`;box.hidden=false;}
    }
  }
  signal.addEventListener("abort",reset,{once:true});
  return {
    hover(b){
      if(pinned||b===active)return;
      reset();
      if(b){active=b;timer=setTimeout(()=>show(b),140);}
    },
    pin(){
      if(active&&!box.hidden){
        pinned=!pinned;box.classList.toggle("pinned",pinned);
        for(const a of box.querySelectorAll("a"))a.tabIndex=pinned?0:-1;
        const hint=box.querySelector("div > small");
        if(hint)hint.textContent=pinned?"Pinned · Esc to dismiss":"A to pin and scroll · Esc to dismiss";
      }
    },
    reset,
  };
}
