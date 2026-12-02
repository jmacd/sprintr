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
    entity: p.get("entity"), peer: p.get("peer"), format: p.get("format"), focus: p.get("focus"),
    page: Number.isSafeInteger(n) && n > 0 && n < 1e8 ? n : 0 };
}
function href(s, updates) {
  const p = new URLSearchParams();
  for (const [k, v] of Object.entries({ ...s, ...updates })) {
    if (v !== null && v !== undefined && !(k === "view" && v === "timeline") &&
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
function label(row) { return `${row.peer} · record ${row.seq}`; }

async function main() {
  const { db, conn } = await initDuckdb();
  const extensions = new URL("extensions", import.meta.url).href.replaceAll("'", "''");
  await conn.query(`SET custom_extension_repository = '${extensions}'`);
  await conn.query("LOAD parquet");
  const registry = createFileRegistry(db);
  for (const table of ["records", "edges", "memberships"]) {
    const file = await registry.ensureFile(new URL(`${table}.parquet`, import.meta.url).href);
    if (!file) throw new Error(`Could not load ${table}.parquet`);
    await conn.query(`CREATE VIEW ${table} AS SELECT * FROM read_parquet('${file}')`);
  }
  async function query(sql, params = []) {
    const stmt = await conn.prepare(sql);
    try { return (await stmt.query(...params)).toArray().map(row => row.toJSON()); }
    finally { await stmt.close(); }
  }
  for (const [id, column, all] of [["peer", "peer", "All peers"], ["format", "template", "All formats"]]) {
    const select = $(id);
    select.add(new Option(all));
    for (const r of await query(`SELECT DISTINCT ${column} AS value FROM records ORDER BY value`)) {
      select.add(new Option(r.value || "(empty template)", r.value));
    }
    select.onchange = () => { location.hash = href(state(), {
      [id]: select.selectedIndex === 0 ? null : select.value, page: 0
    }); };
  }
  const entities = await query(`SELECT m.entity, m.key, m.scope, count(*) AS n,
      arg_min(r.message, r.address) FILTER (WHERE m.defined) AS definition_message
    FROM memberships m JOIN records r ON r.address = m.address
    GROUP BY m.entity, m.key, m.scope ORDER BY m.key, m.scope`);
  const picker = $("entity");
  picker.add(new Option("All entities", ""));
  const captions = new Map(), groups = new Map();
  for (const r of entities) {
    const kind = r.key.split(":", 1)[0];
    if (!groups.has(kind)) {
      const group = el("optgroup");
      group.label = kind;
      picker.append(group);
      groups.set(kind, group);
    }
    const name = r.key + (r.scope ? ` · execution ${r.scope.slice(0, 8)}` : "");
    captions.set(r.entity, name);
    const caption = r.definition_message ? r.definition_message.slice(0, 55) + " · " : "";
    groups.get(kind).append(new Option(`${caption}${name} (${r.n})`, r.entity));
  }
  picker.onchange = () => { location.hash = href(state(), {entity: picker.value || null, page: 0, focus: null}); };
  $("controls").disabled = false;

  async function detail(s) {
    const panel = document.createDocumentFragment();
    if (!s.focus) {
      panel.append("Select a record to see its references.");
      return panel;
    }
    const [row] = await query("SELECT * FROM records WHERE address = ?", [s.focus]);
    if (!row) {
      panel.append("Record not present in this recording.", el("p", s.focus, "address"));
      return panel;
    }
    panel.append(el("strong", label(row)), el("span", timestamp(row.ts_ns), "meta"),
      el("p", row.message, "message"), el("code", row.address, "address"));
    panel.append(el("p", `Thread ${row.thread} · statement ${row.statement}`, "meta"),
      link(`Filter by format: ${row.template || "(empty template)"}`,
        href(s, { format: row.template, view: "timeline", page: 0 })));
    const mentions = await query(`SELECT entity, key, defined, roles FROM memberships WHERE address = ?
      ORDER BY defined DESC, key`, [s.focus]);
    if ((s.peer !== null && row.peer !== s.peer) || (s.format !== null && row.template !== s.format)
        || (s.entity !== null && !mentions.some(m => m.entity === s.entity))) {
      panel.append(el("p", "This record is outside the current list filters.", "meta"));
    }
    for (const outgoing of [true, false]) {
      const direction = outgoing ? "Outgoing" : "Incoming";
      const endpoint = outgoing ? "e.resolved_target" : "e.source";
      const where = outgoing ? "e.source" : "e.target";
      const rows = await query(`SELECT e.role, e.path, e.target, e.resolved_target,
          r.address, r.peer, r.seq, r.message
        FROM edges e LEFT JOIN records r ON r.address = ${endpoint}
        WHERE ${where} = ? ORDER BY e.role, e.path, e.source, e.target`, [s.focus]);
      panel.append(el("h3", `${direction} (${rows.length})`));
      if (!rows.length) panel.append(el("span", "None", "meta"));
      for (const r of rows) {
        const node = el("div", undefined, "entry");
        node.append(el("span", `${r.role} · ${r.path}`, "meta"));
        if (r.address) {
          node.append(link(label(r), href(s, { focus: r.address })), el("span", r.message, "meta"));
        }
        if (r.resolved_target === null) node.append(el("span", `Unresolved target: ${r.target}`, "address"));
        panel.append(node);
      }
    }
    panel.append(el("h3", "Entity logs"), el("span", "Select an entity to see every record that defines or refers to it.", "meta"));
    const technical = el("details");
    technical.append(el("summary", "Schema and stack frames"));
    for (const m of mentions) {
      const node = el("div", undefined, "entry");
      node.append(link(captions.get(m.entity), href(s, {entity: m.entity, page: 0, focus: null})),
        el("span", [m.defined ? "definition" : "", m.roles].filter(Boolean).join(" · "), "meta"));
      (/^(log\.relation|log\.source):/.test(m.key) ? technical : panel).append(node);
    }
    if (technical.childElementCount > 1) panel.append(technical);
    return panel;
  }

  let generation = 0;
  async function draw() {
    const version = ++generation;
    const s = state();
    for (const id of ["entity", "peer", "format"]) {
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
      $(view).href = href(s, { view, page: 0 });
      if (s.view === view) $(view).setAttribute("aria-current", "page");
      else $(view).removeAttribute("aria-current");
    }
    const predicates = [], params = [];
    for (const [col, val] of [["peer", s.peer], ["template", s.format]]) {
      if (val !== null) { predicates.push(`${col} = ?`); params.push(val); }
    }
    if (s.entity !== null) {
      predicates.push("address IN (SELECT address FROM memberships WHERE entity = ?)");
      params.push(s.entity);
    }
    const from = " FROM records" + (predicates.length ? " WHERE " + predicates.join(" AND ") : "");
    try {
      const [counts] = await query("SELECT count(*) AS n, count(DISTINCT template) AS formats" + from, params);
      const freq = s.view === "frequency";
      const total = Number(freq ? counts.formats : counts.n);
      const pages = Math.max(1, Math.ceil(total / pageSize));
      const page = Math.min(s.page, pages - 1);
      const sql = freq
        ? "SELECT template, count(*) AS n" + from + " GROUP BY template ORDER BY n DESC, template"
        : "SELECT *" + from + " ORDER BY ts_ns, address";
      const entries = await query(`${sql} LIMIT ${pageSize} OFFSET ${page * pageSize}`, params);
      const details = await detail(s);
      if (version !== generation) return;
      const list = $("results");
      list.replaceChildren();
      if (!entries.length) list.append(el("p", "No records match these filters."));
      for (const r of entries) {
        const node = el("div", undefined, "entry");
        if (freq) {
          node.append(el("span", `${r.n} record${Number(r.n) === 1 ? "" : "s"}`, "count"),
            link(r.template || "(empty template)", href(s, { view: "timeline", format: r.template, page: 0 })));
        } else {
          if (s.focus === r.address) node.dataset.selected = "";
          node.append(el("span", `${label(r)} · ${timestamp(r.ts_ns)}`, "meta"),
            link(r.message || "(empty message)", href(s, { focus: r.address })));
        }
        list.append(node);
      }
      $("details").replaceChildren(details);
      $("paging").replaceChildren();
      if (page > 0) $("paging").append(link("Previous", href(s, { page: page - 1 })));
      if (pages > 1) $("paging").append(el("span", `${page + 1} / ${pages}`, "meta"));
      if (page + 1 < pages) $("paging").append(link("Next", href(s, { page: page + 1 })));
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
