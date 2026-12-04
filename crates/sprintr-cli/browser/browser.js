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
function entityLabel(key, scope, withClass = true) {
  const colon = key.indexOf(":");
  let value = key.slice(colon + 1);
  if (value.startsWith("[[")) {
    try {
      const path = JSON.parse(value);
      if (Array.isArray(path) && path.every(Array.isArray)) {
        value = path.map(parts => parts.join(", ")).join(" / ");
      }
    } catch { /* A literal named value can also start with brackets. */ }
  }
  return (withClass ? `${key.slice(0, colon)}: ` : "") + value
    + (scope ? ` · execution ${scope.slice(0, 8)}` : "");
}
function entityTimeline(s, entity) {
  return href(s, {entity: [...new Set([...s.entity, entity])], view: "timeline", group: null, page: 0, focus: null});
}
function tally(n, unit) { return `${n} ${unit}${Number(n) === 1 ? "" : "s"}`; }
function entityReference(m) {
  const identity = entityLabel(m.key, m.scope);
  const kind = m.key.split(":", 1)[0];
  const name = m.caption ? `${kind}: ${m.caption}` : identity;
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
  for (const table of ["records", "memberships", "schemas", "properties"]) {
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
  const schemaInfo = new Map((await query("SELECT * FROM schemas")).map(r => [JSON.stringify([r.guid, r.name]), r]));
  function describeSchema(guid, name) {
    const schema = schemaInfo.get(JSON.stringify([guid, name]));
    if (!schema) return el("span", `Schema: ${name} (definition not present)`, "meta");
    const keys = schema.identity_keys ? ` · identifying properties: ${schema.identity_keys}` : "";
    return el("p", `${name} (${schema.kind}, ${schema.value_type}) · ${schema.description}${keys}`, "meta");
  }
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

  async function publishedFacts(entity, s) {
    const list = el("div", undefined, "entity-properties");
    const rows = await query(`SELECT p.name, p.value, r.address, r.source, r.seq
      FROM properties p JOIN records r USING (address) WHERE p.entity = ?
      ORDER BY r.ts_ns, r.address, p.name`, [entity]);
    let previous;
    for (const r of rows) {
      if (previous !== r.address) {
        const by = el("p", "Recorded at ", "meta");
        by.append(link(label(r), href(s, {focus:r.address})));
        list.append(by);
        previous = r.address;
      }
      const property = el("div");
      const time = ["start.time_unix_nano", "end.time_unix_nano"].includes(r.name) && /^\d{1,20}$/.test(r.value);
      property.append(el("code", r.name), ": ", time ? timestamp(r.value) : r.value);
      if (time) property.title = `${r.value} Unix nanoseconds`;
      list.append(property);
    }
    if (!rows.length) list.append(el("p", "No properties recorded for this entity.", "meta"));
    return list;
  }

  async function detail(s) {
    const panel = document.createDocumentFragment();
    if (!s.focus) {
      if (s.entity.length === 1) {
        panel.append(el("h3", "Recorded properties"), await publishedFacts(s.entity[0], s));
      } else panel.append("Select a record to see its references.");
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
      panel.append(el("h3", "Entities"));
      for (const m of direct) {
        const node = el("div", undefined, "entity-entry");
        node.append(entityReference(m), el("span", m.roles || "definition", "meta"));
        const properties = el("details");
        properties.append(el("summary", "Properties and schema"),
          el("p", entityLabel(m.key, m.scope), "address"));
        if (m.enclosing_entity) {
          properties.append("Identity scope: ", link(entityLabel(m.enclosing_key, m.scope),
            href({}, {entity: [m.enclosing_entity]})));
        }
        properties.append(describeSchema(row.guid, m.key.split(":", 1)[0]));
        properties.addEventListener("toggle", async () => {
          if (!properties.open || properties.dataset.loaded) return;
          properties.dataset.loaded = "true";
          try { properties.append(await publishedFacts(m.entity, s)); }
          catch (err) { properties.append(el("p", `Could not read properties: ${err.message || err}`)); }
        });
        if (s.entity.length === 1 && s.entity[0] === m.entity) properties.open = true;
        if (m.origin && !m.definition) properties.append(el("p", `Missing definition: ${m.origin}`, "address"));
        node.append(properties);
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
    if (row.encoding_span_id) {
      const encoding = el("details");
      encoding.append(el("summary", "OTel encoding"), el("p", "IDs of this record's transport span.", "meta"),
        el("div", `trace_id: ${row.encoding_trace_id}`, "address"), el("div", `span_id: ${row.encoding_span_id}`, "address"));
      panel.append(encoding);
    }

    const relations = mentions.filter(m => m.key.startsWith("log.relation:"));
    if (relations.length) {
      const schema = el("details");
      schema.append(el("summary", `Record schema (${relations.length} relations)`));
      for (const m of relations) {
        const node = el("div", undefined, "entry");
        node.append(entityReference(m), describeSchema(row.guid, m.key.slice("log.relation:".length)));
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
    for (const view of ["timeline", "frequency"]) {
      $(view).href = href(s, { view, group: null, page: 0 });
      if (s.view === view) $(view).setAttribute("aria-current", "page");
      else $(view).removeAttribute("aria-current");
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
      const freq = s.view === "frequency";
      const pages = Math.max(1, Math.ceil(Number(counts.n) / pageSize));
      const page = Math.min(s.page, pages - 1);
      const list = document.createDocumentFragment();
      if (freq) list.append(await frequency(s, from, params, counts));
      else {
        const entries = await query(`SELECT address, ts_ns, source, seq, message${from} ORDER BY ts_ns, address LIMIT ${pageSize} OFFSET ${page * pageSize}`, params);
        if (!entries.length) list.append(el("p", "No records match these filters."));
        const refs = new Map(entries.map(r => [r.address, []]));
        if (entries.length) {
          for (const m of await query(`SELECT * FROM entity_refs WHERE direct AND address IN (${entries.map(() => "?").join(",")})
              ORDER BY address, key, origin`, [...refs.keys()])) refs.get(m.address).push(m);
        }
        for (const r of entries) {
          const node = el("div", undefined, "entry");
          if (s.focus === r.address) node.dataset.selected = "";
          node.append(el("span", `${label(r)} · ${timestamp(r.ts_ns)}`, "meta"),
            link(r.message || "(empty message)", href(s, {focus: r.address})));
          node.append(inlineReferences(refs.get(r.address)));
          list.append(node);
        }
      }
      const filters = document.createDocumentFragment();
      for (const id of s.entity) {
        const [m] = await query("SELECT key, scope FROM memberships WHERE entity = ? LIMIT 1", [id]);
        const name = m ? entityLabel(m.key, m.scope) : id;
        const remove = link(`${name} ×`, href(s, {entity: s.entity.filter(e => e !== id), page: 0}));
        remove.setAttribute("aria-label", `Remove entity filter ${name}`);
        filters.append(remove);
      }
      const details = await detail(s);
      if (version !== generation) return;
      $("results").replaceChildren(list);
      $("details").replaceChildren(details);
      $("entity-filters").replaceChildren(filters);
      $("paging").replaceChildren();
      if (!freq) $("paging").append(paging(s, page, pages));
      delete $("status").dataset.error;
      $("status").textContent = `${counts.n} matching records · ${counts.formats} message formats`;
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
  $("paging").replaceChildren();
}

main().catch(fail);
