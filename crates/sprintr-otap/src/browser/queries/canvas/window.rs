// SPDX-License-Identifier: Apache-2.0

use super::super::{Bind, GlobalRecordRef, PAGE, Recording, Selection, integer, invalid, text};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io};

const END: u64 = i64::MAX as u64 + 1;

impl Recording {
    pub(crate) async fn canvas_window(&self, mut q: Selection) -> io::Result<Value> {
        q.scope_inputs();
        let (lo, end) = match (q.from_ns, q.to_ns) {
            (None, None) => (0, END),
            (Some(lo), Some(end)) if lo < end && end <= END => (lo, end),
            _ => return Err(invalid("expected a half-open canvas window")),
        };
        if q.bins.is_some_and(|n| !(1..=128).contains(&n)) {
            return Err(invalid("expected 1 to 128 bins"));
        }
        let focus = q
            .focus
            .as_deref()
            .map(str::parse::<GlobalRecordRef>)
            .transpose()
            .map_err(|_| invalid("invalid selected record"))?;
        let window = format!("r.clock_ns BETWEEN {lo} AND {}", end - 1);
        let population = self.canvas_lanes(&q, &window).await?;
        let sql = &population.sql;
        let mut bind = population.bind.clone();
        let mut stats = bind.clone();
        let address = stats.text(q.focus.as_deref().unwrap_or(""));
        let at_clock = match q.focus_ns {
            Some(ns) if focus.is_some() && ns < END => format!(" AND r.clock_ns={ns}"),
            Some(_) => return Err(invalid("invalid selected time or missing record address")),
            None => String::new(),
        };
        // A multi-valued role can put the same address at two different elapsed times.
        let count_records = if q.relative && q.group.as_deref() == Some("role") {
            "count(DISTINCT r.address)"
        } else {
            "count(*)"
        };
        let counts = self
            .rows(
                &format!(
                    "{sql} SELECT {count_records} AS n,min(r.clock_ns) AS first_ns,max(r.clock_ns) AS last_ns,
             {count_records} FILTER (WHERE matched) AS matched,
             {count_records} FILTER (WHERE {window}) AS visible,
             coalesce(sum(placements) FILTER (WHERE {window}),0) AS placements,
             min(r.clock_ns) FILTER (WHERE r.address={address} AND {window}{at_clock}) AS selected_ns
             FROM active r"
                ),
                stats.0.clone(),
            )
            .await?;
        let count = &counts[0];
        let totals = population.totals.as_ref().unwrap_or(count);
        let selected = count["selected_ns"].as_u64();
        let mut data = json!({
            "total":self.total.to_string(),"matched":integer(totals,"matched")?.to_string(),
            "displayed":integer(totals,"n")?.to_string(),"placements":integer(count,"placements")?.to_string(),
            "lanes":population.lanes,"lane_count":population.total,
            "visible":integer(count,"visible")?.to_string(),"origin_ns":population.origin_ns.to_string(),
            "sources":self.inputs.iter().map(|input|&input.name).collect::<Vec<_>>(),"relative":q.relative,
            "outside":focus.is_some() && selected.is_none(),"rows":[]
        });
        if count["visible"] == 0 {
            return Ok(data);
        }
        if q.summary.unwrap_or(false) {
            data["summary"] = self.canvas_summary(&q, &population, &window).await?;
        }
        if let Some(n) = q.bins {
            let start = q.from_ns.unwrap_or(if q.relative {
                0
            } else {
                integer(count, "first_ns")? as u64
            });
            let stop = q.to_ns.unwrap_or(integer(count, "last_ns")? as u64 + 1);
            let width = (stop - start).div_ceil(n as u64);
            // Integer remainder keeps a boundary exact even at Unix-epoch nanoseconds.
            let bucket = if width == END {
                "cast(0 AS BIGINT)".to_owned()
            } else {
                format!("r.clock_ns - ((r.clock_ns - {start}) % {width})")
            };
            if q.activity.unwrap_or(false) {
                let source = if population.lanes.is_empty() {
                    "(SELECT *, 'all' AS lane FROM active)"
                } else {
                    "shown"
                };
                let mut cells = self
                    .rows(
                        &format!(
                            "{sql} SELECT r.lane,cast({bucket} AS VARCHAR) AS start_ns,
                       cast(count(*) AS VARCHAR) AS n,min(r.address) AS address,
                       cast(min(r.clock_ns) AS VARCHAR) AS clock_ns,
                       bool_or(uses>0 OR defined) AS highlighted
                     FROM {source} r WHERE {window} GROUP BY r.lane,{bucket}
                     ORDER BY min(r.clock_ns),r.lane"
                        ),
                        population.bind.0.clone(),
                    )
                    .await?;
                if q.by.as_deref() == Some("watertown.io.target")
                    && q.group.as_deref() == Some("role")
                {
                    self.activity_ranges(&mut cells).await?;
                }
                data["overview"] = json!({"from_ns":start.to_string(),"to_ns":stop.to_string(),
                    "width_ns":width.to_string(),"bins":cells});
                return Ok(data);
            }
            let bins = self
                .rows(
                    &format!(
                "{sql} SELECT cast({bucket} AS VARCHAR) AS start_ns,cast({count_records} AS VARCHAR) AS n,
                 {count_records} FILTER (WHERE r.address={address}) AS selected,
                 cast({count_records} FILTER (WHERE uses>0 OR defined) AS VARCHAR) AS highlighted,
                 cast({count_records} FILTER (WHERE matched) AS VARCHAR) AS matched
                 FROM active r WHERE {window} GROUP BY {bucket} LIMIT {n}"),
                    stats.0,
                )
                .await?;
            data["overview"] = json!({"from_ns":start.to_string(),"to_ns":stop.to_string(),
                "width_ns":width.to_string(),"bins":bins});
            return Ok(data);
        }

        // Seek on both sides of a saved address. One extra earlier record supplies
        // the first delta even when the previous event lies outside the time window.
        let pivot = selected.unwrap_or(lo);
        let at = bind.text(if selected.is_some() {
            q.focus.as_deref().unwrap()
        } else {
            ""
        });
        let page = |seek: String, order: &str, limit: usize| {
            format!(
            "{sql} SELECT r.part,r.rid,r.address,r.guid,r.source_name,cast(r.ts AS VARCHAR) AS time_ns,
             cast(r.sort_ns AS VARCHAR) AS clock_ns,r.sort_ns>={lo} AS inside,
             r.matched,r.defined,r.uses,r.marked_fields,
             cast(r.tid AS VARCHAR) AS thread,cast(r.seq AS VARCHAR) AS seq,cast(r.stmt AS VARCHAR) AS stmt,
             r.logger,r.trace_id,r.span_id,s.kind,s.callsite,s.source_file,s.source_line,s.origin AS statement_origin,
             substr(s.template,1,4096) AS template,length(s.template)>4096 AS template_shortened,
             c.name AS span_name,c.parent,c.start_record,c.end_record,cast(c.duration_ns AS VARCHAR) AS duration_ns
             FROM (SELECT *,r.clock_ns AS sort_ns FROM active r WHERE {seek}
                   ORDER BY r.clock_ns {order},r.address {order} LIMIT {limit}) r
             LEFT JOIN statements s ON r.guid=s.guid AND s.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))
             LEFT JOIN chart_endpoints c ON r.trace_id=c.trace_id AND r.span_id=c.span_id
             ORDER BY r.sort_ns {order},r.address {order}")
        };
        let mut rows = if selected.is_none() && lo == 0 {
            Vec::new()
        } else {
            self.rows(
                &page(
                    format!("r.clock_ns<{pivot} OR (r.clock_ns={pivot} AND r.address<{at})"),
                    "DESC",
                    PAGE / 2 + 1,
                ),
                bind.0.clone(),
            )
            .await?
        };
        let within = rows.iter().take_while(|r| r["inside"] == true).count();
        if within > PAGE / 2 {
            data["previous"] = rows[PAGE / 2]["address"].clone();
            data["previous_clock_ns"] = rows[PAGE / 2]["clock_ns"].clone();
        }
        let keep = within.min(PAGE / 2);
        if let Some(earlier) = rows.get(keep) {
            data["previous_ns"] = earlier["time_ns"].clone();
        }
        rows.truncate(keep);
        rows.reverse();
        rows.extend(
            self.rows(
                &page(
                    format!("{window} AND (r.clock_ns>{pivot} OR (r.clock_ns={pivot} AND r.address>={at}))"),
                    "ASC",
                    PAGE - keep + 1,
                ),
                bind.0,
            )
            .await?,
        );
        if rows.len() > PAGE {
            data["next"] = rows[PAGE]["address"].clone();
            data["next_clock_ns"] = rows[PAGE]["clock_ns"].clone();
            rows.truncate(PAGE);
        }
        self.format_messages(&mut rows, true).await?;
        self.canvas_fields(&mut rows).await?;
        self.canvas_positions(&population, &mut rows).await?;
        data["rows"] = Value::Array(rows);
        Ok(data)
    }

    async fn activity_ranges(&self, cells: &mut [Value]) -> io::Result<()> {
        let mut bind = Bind::default();
        let mut addresses = Vec::new();
        for cell in cells.iter().filter(|cell| cell["n"] == "1") {
            addresses.push(bind.text(text(cell, "address")?));
        }
        if addresses.is_empty() {
            return Ok(());
        }
        let values = self
            .rows(
                &format!(
                    "SELECT address,name,min(label) AS amount,count(*) AS n FROM attribute_values
             WHERE address IN ({}) AND slot_owner IS NULL AND ty=2
               AND name IN ('watertown.io.offset','watertown.io.bytes_read','watertown.io.size')
             GROUP BY address,name",
                    addresses.join(",")
                ),
                bind.0,
            )
            .await?;
        for value in values {
            if value["n"] != 1 {
                return Err(super::super::malformed("ambiguous object measurement"));
            }
            for cell in cells
                .iter_mut()
                .filter(|cell| cell["n"] == "1" && cell["address"] == value["address"])
            {
                cell[text(&value, "name")?] = value["amount"].clone();
            }
        }
        Ok(())
    }

    async fn canvas_fields(&self, rows: &mut [Value]) -> io::Result<()> {
        let mut bind = Bind::default();
        let mut page = BTreeMap::new();
        let mut slots = Vec::new();
        for row in rows {
            let address = text(row, "address")?.to_owned();
            slots.push(bind.text(&address));
            let object = row.as_object_mut().expect("record row");
            for key in ["part", "rid", "inside"] {
                object.remove(key);
            }
            row["fields"] = json!([]);
            row["backlinks"] = json!([]);
            page.entry(address).or_insert_with(Vec::new).push(row);
        }
        if page.is_empty() {
            return Ok(());
        }
        let slots = slots.join(",");
        let fields = self.rows(&format!(
            "SELECT * FROM (
                SELECT v.address,v.field,v.name,v.label,v.shortened,v.value,v.slot_owner,x.target,
                    substr(x.definition,6) AS entity_key,coalesce(x.target_name,x.display_name) AS target_name,t.address AS origin,
                    CASE WHEN length(d.declaration)<=4096 THEN d.declaration END AS declaration,
                    row_number() OVER (PARTITION BY v.address ORDER BY v.field NULLS LAST,v.name) AS pos
                FROM attribute_values v JOIN records r ON r.address=v.address
                LEFT JOIN declarations d ON d.guid=r.guid AND d.name=v.name AND v.slot_owner IS NULL
                LEFT JOIN named_refs x ON x.source=v.address AND x.field=v.field
                LEFT JOIN records t ON t.address=x.target_record
                WHERE v.address IN ({slots}) AND (v.field IS NULL OR starts_with(v.field,'context.')
                    OR starts_with(v.field,'args.'))
            ) f WHERE pos<=65 ORDER BY address,pos"),bind.0.clone()).await?;
        for mut field in fields {
            let records = page
                .get_mut(text(&field, "address")?)
                .expect("requested address");
            if let Some(raw) = field["declaration"].as_str() {
                field["declaration"] = serde_json::from_str(raw).map_err(io::Error::other)?;
            }
            for row in records {
                if field["pos"] == 65 {
                    row["more_fields"] = json!(true);
                } else {
                    row["fields"].as_array_mut().unwrap().push(field.clone());
                }
            }
        }
        let incoming = self.rows(&format!(
            "SELECT * FROM (
                SELECT x.target,x.source,x.field,v.name,
                    row_number() OVER (PARTITION BY x.target ORDER BY x.source,x.field,v.name) AS pos
                FROM refs x LEFT JOIN attribute_values v ON v.address=x.source AND v.field=x.field
                WHERE x.target IN ({slots})
            ) links WHERE pos<=17 ORDER BY target,pos"), bind.0).await?;
        for edge in incoming {
            let records = page
                .get_mut(text(&edge, "target")?)
                .expect("requested address");
            for row in records {
                if edge["pos"] == 17 {
                    row["more_backlinks"] = json!(true);
                } else {
                    row["backlinks"].as_array_mut().unwrap().push(edge.clone());
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn canvas_scope(&self, q: Selection) -> io::Result<Value> {
        let trace = crate::trace_map::trace_id(q.chart.as_deref().unwrap_or(""))?;
        let mut id = q.pick.ok_or_else(|| invalid("missing span ID"))?;
        if !crate::trace_map::hex_id(&id, 16) {
            return Err(invalid("invalid span ID"));
        }
        let mut chain = Vec::<Value>::new();
        let mut note = None;
        loop {
            if chain.iter().any(|r| r["span_id"] == id) {
                note = Some("Cycle in recorded parents");
                break;
            }
            if chain.len() == 32 {
                note = Some("Showing the nearest 32 spans");
                break;
            }
            let Some(span) = self
                .rows(
                    "SELECT span_id,name,parent,start_record FROM chart_endpoints
                 WHERE trace_id=$1 AND span_id=$2 AND start_record IS NOT NULL LIMIT 1",
                    vec![trace.into(), id.into()],
                )
                .await?
                .pop()
            else {
                note = Some("Span start missing or ambiguous");
                break;
            };
            let parent = span["parent"].as_str().map(str::to_owned);
            chain.push(span);
            let Some(parent) = parent else { break };
            id = parent;
        }
        chain.reverse();
        Ok(json!({"chain":chain,"note":note}))
    }
}
