// SPDX-License-Identifier: Apache-2.0
import { initDuckdb, createFileRegistry } from "./duckdb-shared.js";

const $ = id => document.getElementById(id);
const pageSize = 50;
function el(tag, text, cls) {
  const node = document.createElement(tag);
  if (text !== undefined) node.textContent = text;
  if (cls) node.className = cls;
  return node;
}
function state() {
  const p = new URLSearchParams(location.hash.slice(1));
  const n = Number(p.get("page"));
  return { view: p.get("view") === "frequency" ? "frequency" : "timeline",
    entity: [...new Set(p.getAll("entity"))], group: p.get("group"),
    source: p.get("source") ?? p.get("peer"), format: p.get("format"), focus: p.get("focus"),
    page: Number.isSafeInteger(n) && n > 0 && n < 1e8 ? n : 0 };
}
function href(s, updates) {
  const p = new URLSearchParams();
  for (const [k, v] of Object.entries({ ...s, ...updates })) {
    if (Array.isArray(v)) {
      for (const item of v) p.append(k, item);
    } else if (v !== null && v !== undefined && !(k === "view" && v === "timeline") &&
        !(k === "page" && v === 0)) p.set(k, v);
  }
  return "#" + p.toString();
}
function link(text, url) {
  const a = el("a", text);
  a.href = url;
  return a;
}
function timestamp(value) {
  const ns = BigInt(value);
  return new Date(Number(ns / 1000000n)).toISOString().slice(0, 19).replace("T", " ")
    + "." + (ns % 1000000000n).toString().padStart(9, "0") + " UTC";
}
function label(row) { return `${row.source} · record ${row.seq}`; }
function entityIdentity(key) {
  const colon = key.indexOf(":");
  const kind = key.slice(0, colon), value = key.slice(colon + 1);
  if (value.startsWith("[[")) {
    try {
      const path = JSON.parse(value, (_, v, token) => {
        if (typeof v !== "number" || Number.isSafeInteger(v)) return v;
        if (!token?.source) throw new RangeError("Keep the exact encoded ID");
        return token.source;
      });
      if (Array.isArray(path) && path.length && path.every(Array.isArray)) {
        return {kind, parts: path.map(parts => parts.join(", "))};
      }
    } catch { /* Keep the original text for a literal name or an undecodable path. */ }
  }
  return {kind, parts: [value]};
}
function entityLabel(key, scope, withClass = true) {
  const {kind, parts} = entityIdentity(key);
  return (withClass ? `${kind}: ` : "") + parts.join(" / ")
    + (scope ? ` · execution ${scope.slice(0, 8)}` : "");
}
function identityDetails(m, initial) {
  const fields = el("dl", undefined, "identity-fields");
  const field = (name, value) => {
    const dd = el("dd");
    dd.append(value);
    fields.append(el("dt", name), dd);
  };
  const idLabel = kind => `${kind[0].toUpperCase()}${kind.slice(1)} ID`;
  const own = entityIdentity(m.key);
  if (!m.enclosing_entity && own.parts.length > 1) field("Full identity", own.parts.join(" / "));
  else field(idLabel(own.kind), own.parts.at(-1));
  if (m.enclosing_entity) {
    const parent = entityIdentity(m.enclosing_key);
    field(idLabel(parent.kind), link(parent.parts.join(" / "), href({}, {entity: [m.enclosing_entity]})));
  }
  if (m.scope) field("Execution", m.scope);
  for (const p of initial) {
    const names = {"parent.span_id": "Parent span ID", "trace.flags": "Trace flags", "tracestate": "Tracestate"};
    const name = Object.hasOwn(names, p.name) ? names[p.name] : p.name;
    field(m.definition && m.definition !== m.address ? `${name} (at creation)` : name, p.value);
  }
  return fields;
}
function entityTimeline(s, entity) {
  return href(s, {entity: [...new Set([...s.entity, entity])], view: "timeline", group: null, page: 0, focus: null});
}
function tally(n, unit) { return `${n} ${unit}${Number(n) === 1 ? "" : "s"}`; }
function entityReference(m, text) {
  const identity = entityLabel(m.key, m.scope);
  const kind = m.key.split(":", 1)[0];
  const name = text ?? (m.caption ? `${kind}: ${m.caption}` : identity);
  // Follow the entity, across processes if necessary. Frequency drill-downs
  // instead intersect with the current selection.
  const a = link(name, href({}, {entity: [m.entity], focus: m.definition || m.address, page: Number(m.log_page)}));
  a.title = m.origin && !m.definition ? `${identity} · definition missing: ${m.origin}` : identity;
  return a;
}
function inlineReferences(mentions) {
  const refs = el("span", undefined, "entity-refs");
  for (const m of mentions) refs.append(entityReference(m));
  return refs;
}

async function main() {
  const { db, conn } = await initDuckdb();
  const extensions = new URL("extensions", import.meta.url).href.replaceAll("'", "''");
  await conn.query(`SET custom_extension_repository = '${extensions}'`);
  await conn.query("LOAD parquet");
  const registry = createFileRegistry(db);
  for (const table of ["records", "memberships", "properties"]) {
    const file = await registry.ensureFile(new URL(`${table}.parquet`, import.meta.url).href);
    if (!file) throw new Error(`Could not load ${table}.parquet`);
    await conn.query(`CREATE VIEW ${table} AS SELECT * FROM read_parquet('${file}')`);
  }
  await conn.query(`CREATE VIEW entity_locations AS SELECT m.*,
    (row_number() OVER (PARTITION BY m.entity ORDER BY r.ts_ns, r.address) - 1) // ${pageSize} AS log_page
    FROM memberships m JOIN records r ON r.address = m.address`);
  await conn.query(`CREATE VIEW entity_refs AS
    WITH refs AS (SELECT *, unnest(definition_origins) AS origin FROM entity_locations)
    SELECT m.address, m.entity, m.key, m.scope, m.direct, m.origin, d.address AS definition,
      CASE WHEN r.address IS NOT NULL AND starts_with(m.key, 'log.record:')
        THEN concat(r.source, ' · record ', r.seq) ELSE r.message END AS caption,
      coalesce(d.log_page, m.log_page) AS log_page
    FROM refs m LEFT JOIN entity_locations d ON d.entity = m.entity AND d.address = m.origin AND d.defined
    LEFT JOIN records r ON r.address = d.address`);
  async function query(sql, params = []) {
    const stmt = await conn.prepare(sql);
    try { return (await stmt.query(...params)).toArray().map(row => row.toJSON()); }
    finally { await stmt.close(); }
  }
  const [total] = await query("SELECT count(*) AS n FROM records");
  for (const [id, column, all] of [["source", "source", "All sources"], ["format", "template", "All formats"]]) {
    const select = $(id);
    select.add(new Option(all));
    for (const r of await query(`SELECT DISTINCT ${column} AS value FROM records ORDER BY value`)) {
      select.add(new Option(r.value || "(empty template)", r.value));
    }
    select.onchange = () => { location.hash = href(state(), {
      [id]: select.selectedIndex === 0 ? null : select.value, page: 0
    }); };
  }
  $("controls").disabled = false;

  function paging(s, page, pages) {
    const nav = document.createDocumentFragment();
    if (page > 0) nav.append(link("Previous", href(s, {page: page - 1})));
    if (pages > 1) nav.append(el("span", `${page + 1} / ${pages}`, "meta"));
    if (page + 1 < pages) nav.append(link("Next", href(s, {page: page + 1})));
    return nav;
  }

  async function frequency(s, from, params, counts) {
    const list = document.createDocumentFragment();
    if (!Number(counts.n)) {
      list.append(el("p", "No records match these filters."));
      return list;
    }
    list.append(el("h3", "Entity classes"),
      el("p", "Expand a class to see how many matching records define or refer to each value.", "meta"));
    const members = `FROM memberships m JOIN (SELECT address${from}) selected ON selected.address = m.address`;
    const classes = await query(`SELECT split_part(m.key, ':', 1) AS kind, count(DISTINCT m.entity) AS vals,
        count(DISTINCT m.address) AS n ${members} GROUP BY kind ORDER BY n DESC, kind`, params);
    const groups = classes.map(c => ({id: "entity:" + c.kind, title: c.kind, ...c}));
    groups.push({id: "formats", title: "Message formats", vals: counts.formats, n: counts.n});
    for (const g of groups) {
      const formats = g.id === "formats";
      if (formats) list.append(el("h3", "Statements"));
      const open = g.id === s.group;
      const toggle = link(g.title, href(s, {group: open ? null : g.id, page: 0}));
      toggle.setAttribute("aria-label", g.title);
      toggle.setAttribute("aria-expanded", String(open));
      const header = el("div", undefined, "facet");
      header.append(toggle, el("span", `${tally(g.vals, formats ? "format" : "value")} · ${tally(g.n, "record")}`, "meta"));
      list.append(header);
      if (!open) continue;

      const pages = Math.ceil(Number(g.vals) / pageSize), page = Math.min(s.page, pages - 1);
      const limit = ` LIMIT ${pageSize} OFFSET ${page * pageSize}`;
      const values = formats
        ? await query(`SELECT template, count(*) AS n${from} GROUP BY template ORDER BY n DESC, template${limit}`, params)
        : await query(`WITH ranked AS (
              SELECT m.entity, m.key, m.scope, count(DISTINCT m.address) AS n ${members}
              WHERE split_part(m.key, ':', 1) = ? GROUP BY m.entity, m.key, m.scope
              ORDER BY n DESC, m.entity${limit}
            ), captions AS (
              SELECT m.entity, arg_min(r.message, r.address) AS caption
              FROM memberships m JOIN records r ON r.address = m.address
              WHERE m.defined AND m.entity IN (SELECT entity FROM ranked) GROUP BY m.entity
            ) SELECT ranked.*, captions.caption FROM ranked LEFT JOIN captions USING (entity)
              ORDER BY n DESC, ranked.entity`, [...params, g.kind]);
      const rows = el("div", undefined, "facet-values");
      for (const v of values) {
        const row = el("div", undefined, "value-row");
        const name = formats ? v.template || "(empty template)" : entityLabel(v.key, v.scope, false);
        const target = formats ? href(s, {view: "timeline", format: v.template, group: null, page: 0, focus: null})
          : entityTimeline(s, v.entity);
        const drill = link("", target);
        drill.append(el("span", name), el("span", tally(v.n, "record"), "count"));
        if (v.caption) drill.append(el("span", v.caption, "meta"));
        row.append(drill);
        rows.append(row);
      }
      if (pages > 1) {
        const nav = el("nav", undefined, "pages");
        nav.setAttribute("aria-label", `${g.title} pages`);
        nav.append(paging(s, page, pages));
        rows.append(nav);
      }
      list.append(rows);
    }
    return list;
  }

  function propertyEvent(rows, showOwners) {
    const details = el("details", undefined, "property-event");
    details.open = true;
    details.append(el("summary", `Recorded ${rows.length === 1 ? rows[0].name : `${rows.length} properties`}`));
    let owner;
    for (const r of rows) {
      if (showOwners && owner !== r.entity) {
        details.append(el("strong", entityLabel(r.key, r.scope)));
        owner = r.entity;
      }
      const property = el("div");
      const time = ["start.time_unix_nano", "end.time_unix_nano"].includes(r.name) && /^\d{1,20}$/.test(r.value);
      property.append(el("code", r.name), ": ", time ? timestamp(r.value) : r.value);
      if (time) property.title = `${r.value} Unix nanoseconds`;
      details.append(property);
    }
    return details;
  }

  async function detail(s) {
    const panel = document.createDocumentFragment();
    if (!s.focus) {
      panel.append("Select a record to inspect it.");
      return panel;
    }
    const [row] = await query("SELECT * FROM records WHERE address = ?", [s.focus]);
    if (!row) {
      panel.append("Record not present in this recording.", el("p", s.focus, "address"));
      return panel;
    }
    const self = JSON.stringify([null, `log.record:${row.address}`]);
    const address = link(row.address, href({}, {entity:[self], focus: row.address}));
    address.className = "address";
    panel.append(el("strong", label(row)), el("span", timestamp(row.ts_ns), "meta"),
      el("p", row.message, "message"), address);
    const mentions = await query(`SELECT m.address, m.entity, m.key, m.scope, m.defined, m.roles, m.direct,
        m.enclosing_key, m.enclosing_entity,
        e.origin, e.definition, e.caption, coalesce(e.log_page, m.log_page) AS log_page
      FROM entity_locations m LEFT JOIN entity_refs e USING (address, entity)
      WHERE m.address = ? ORDER BY m.defined DESC, m.key, e.origin`, [s.focus]);
    const header = el("p", undefined, "meta");
    for (const [i, [key, text]] of [[`log.thread:${row.thread}`, `Thread ${row.thread}`],
      [`log.statement:${row.statement}`, `statement ${row.statement}`]].entries()) {
      if (i) header.append(" · ");
      const m = mentions.find(m => m.key === key && m.scope === row.guid);
      header.append(m ? link(text, href({}, {entity: [m.entity], focus: row.address, page: Number(m.log_page)})) : text);
    }
    panel.append(header, link(row.template || "(empty template)",
      href(s, {format: row.template, view: "timeline", page: 0})));
    if ((s.source !== null && row.source !== s.source) || (s.format !== null && row.template !== s.format)
        || s.entity.some(id => !mentions.some(m => m.entity === id))) {
      panel.append(el("p", "This record is outside the current list filters.", "meta"));
    }
    const direct = mentions.filter(m => m.direct && !/^(log\.source|log\.relation):/.test(m.key));
    if (direct.length) {
      const initial = await query(`SELECT p.entity, p.address, p.name, p.value FROM properties p
        WHERE p.initial AND (p.address = ? OR p.address IN
          (SELECT definition FROM entity_refs WHERE address = ? AND direct)) ORDER BY p.name`, [s.focus, s.focus]);
      panel.append(el("h3", "Entities"));
      for (const m of direct) {
        const node = el("div", undefined, "entity-entry");
        node.append(entityReference(m), " ", el("span", m.roles ? `Role: ${m.roles}` : "Definition", "meta"));
        const fields = initial.filter(p => p.entity === m.entity && p.address === (m.definition || m.address));
        if (m.caption || m.enclosing_entity || fields.length) node.append(identityDetails(m, fields));
        if (m.origin && !m.definition) node.append(el("p", `Missing definition: ${m.origin}`, "address"));
        panel.append(node);
      }
    }
    // The address names the record entity itself. A reference to a different
    // entity defined in this record belongs to that entity's virtual log.
    const backlinks = await query(`SELECT r.address, r.source, r.seq, r.message, m.roles
      FROM memberships m JOIN records r ON r.address = m.address
      WHERE m.entity = ? AND m.roles <> '' AND m.address <> ?
      ORDER BY r.ts_ns, r.address LIMIT ${pageSize+1}`, [self, row.address]);
    if (backlinks.length) {
      const refs = el("details");
      refs.append(el("summary", "Referenced by"));
      for (const r of backlinks.slice(0,pageSize)) {
        refs.append(link(label(r), href(s,{focus:r.address})), el("span", `${r.roles} · ${r.message}`, "meta"));
      }
      if (backlinks.length > pageSize) refs.append(link("All mentions", href({}, {entity:[self]})));
      panel.append(refs);
    }
    const stack = el("details", undefined, "call-stack");
    const frames = Array.from(row.stack_frames);
    stack.append(el("summary", `Call stack (${tally(frames.length, "frame")})`));
    const lines = el("ol");
    lines.start = 0;
    for (const frame of frames) lines.append(el("li", frame));
    stack.append(lines);
    panel.append(stack);
    const relations = mentions.filter(m => m.key.startsWith("log.relation:"));
    if (relations.length) {
      const schema = el("details");
      schema.append(el("summary", `Record schema (${relations.length} relations)`));
      for (const m of relations) {
        const node = el("div", undefined, "entry");
        node.append(entityReference(m, m.key.slice("log.relation:".length)));
        schema.append(node);
      }
      panel.append(schema);
    }
    return panel;
  }

  let generation = 0;
  async function draw() {
    const version = ++generation;
    const s = state();
    for (const id of ["source", "format"]) {
      const select = $(id);
      // Option 0 is "all"; a stored format may itself be the empty string.
      if (s[id] === null) select.selectedIndex = 0;
      else {
        const i = Array.from(select.options).findIndex((o, n) => n > 0 && o.value === s[id]);
        if (i < 0) select.add(new Option(s[id], s[id]));
        select.selectedIndex = i < 0 ? select.length - 1 : i;
      }
    }
    const freq = s.view === "frequency";
    for (const id of ["timeline", "frequency"]) {
      $(id).href = href(s, {view: id, group: null, page: 0});
      if (id === s.view) $(id).setAttribute("aria-current", "page");
      else $(id).removeAttribute("aria-current");
    }
    const predicates = [], params = [];
    for (const [col, val] of [["source", s.source], ["template", s.format]]) {
      if (val !== null) { predicates.push(`${col} = ?`); params.push(val); }
    }
    for (const entity of s.entity) {
      predicates.push("address IN (SELECT address FROM memberships WHERE entity = ?)");
      params.push(entity);
    }
    const from = " FROM records" + (predicates.length ? " WHERE " + predicates.join(" AND ") : "");
    try {
      const [counts] = await query("SELECT count(*) AS n, count(DISTINCT template) AS formats" + from, params);
      const pages = Math.max(1, Math.ceil(Number(counts.n) / pageSize));
      const page = Math.min(s.page, pages - 1);
      const list = document.createDocumentFragment();
      if (freq) list.append(await frequency(s, from, params, counts));
      else {
        const entries = await query(`SELECT address, ts_ns, source, seq, message${from} ORDER BY ts_ns, address LIMIT ${pageSize} OFFSET ${page * pageSize}`, params);
        if (!entries.length) list.append(el("p", "No records match these filters."));
        const events = new Map(entries.map(r => [r.address, {refs: [], properties: []}]));
        if (entries.length) {
          const addresses = [...events.keys()], slots = addresses.map(() => "?").join(",");
          for (const m of await query(`SELECT * FROM entity_refs WHERE direct AND address IN (${slots})
              ORDER BY address, key, origin`, addresses)) events.get(m.address).refs.push(m);
          if (s.entity.length) {
            for (const p of await query(`SELECT p.address, p.entity, m.key, m.scope, p.name, p.value
                FROM properties p JOIN memberships m USING (address, entity)
                WHERE p.address IN (${slots}) AND p.entity IN (${s.entity.map(() => "?").join(",")})
                ORDER BY p.address, p.entity, p.name`, [...addresses, ...s.entity])) {
              events.get(p.address).properties.push(p);
            }
          }
        }
        for (const r of entries) {
          const node = el("div", undefined, "entry");
          if (s.focus === r.address) node.dataset.selected = "";
          node.append(el("span", `${label(r)} · ${timestamp(r.ts_ns)}`, "meta"),
            link(r.message || "(empty message)", href(s, {focus: r.address})));
          const {refs, properties} = events.get(r.address);
          if (properties.length) node.append(propertyEvent(properties, s.entity.length > 1));
          node.append(inlineReferences(refs));
          list.append(node);
        }
      }
      const filters = document.createDocumentFragment();
      const chip = (name, updates) => {
        const remove = link(`${name} ×`, href(s, {...updates, page: 0}));
        remove.className = "filter-chip";
        remove.setAttribute("aria-label", `Remove filter: ${name}`);
        filters.append(remove);
      };
      if (s.source !== null) chip(`Source: ${s.source}`, {source: null});
      if (s.format !== null) chip(`Format: ${s.format || "(empty template)"}`, {format: null});
      for (const id of s.entity) {
        const [m] = await query("SELECT key, scope FROM memberships WHERE entity = ? LIMIT 1", [id]);
        const name = m ? entityLabel(m.key, m.scope) : id;
        chip(name, {entity: s.entity.filter(e => e !== id)});
      }
      if (predicates.length) {
        filters.prepend(el("strong", "Active filters:"));
        filters.append(link("Clear all", href(s, {source: null, format: null, entity: [], page: 0})));
      }
      const details = await detail(s);
      if (version !== generation) return;
      $("results").replaceChildren(list);
      $("details").replaceChildren(details);
      $("active-filters").replaceChildren(filters);
      $("paging").replaceChildren();
      if (!freq) $("paging").append(paging(s, page, pages));
      delete $("status").dataset.error;
      const records = predicates.length ? `${counts.n} of ${tally(total.n, "record")}` : tally(counts.n, "record");
      $("status").textContent = `${records} · ${tally(counts.formats, "message format")}`;
    } catch (e) {
      if (version === generation) fail(e);
    }
  }
  window.addEventListener("hashchange", draw);
  await draw();
}

function fail(error) {
  $("status").dataset.error = "";
  $("status").textContent = `Could not display the recording: ${error.message || error}`;
  $("results").replaceChildren();
  $("details").replaceChildren();
  $("active-filters").replaceChildren();
  $("paging").replaceChildren();
}

main().catch(fail);
