// SPDX-License-Identifier: Apache-2.0

use super::super::{Bind, Recording, Selection, invalid, text};
use serde_json::{Value, json};
use sprintr_prototype::GlobalEntityAddress;
use std::io;

const LANES: usize = 3;
const TOP: usize = 8;

pub(super) struct Population {
    pub sql: String,
    pub bind: Bind,
    pub lanes: Vec<Value>,
    pub total: u64,
    pub totals: Option<Value>,
    pub origin_ns: i64,
}

impl Selection {
    // Membership is shared by the reader, aggregates and subsequent selections.
    // A camera or lane page must never decide which groups survive HAVING.
    pub(super) fn place_groups(
        &self,
        sql: &mut String,
        scope: &str,
        bind: &mut Bind,
    ) -> io::Result<()> {
        match self.group.as_deref() {
            None => sql.push_str(&format!(
                ", membership AS (SELECT r.address,r.ts,'all' AS lane,'All records' AS label,
                    cast(NULL AS VARCHAR) AS lane_target FROM records r WHERE {scope})")),
            Some("source")=>sql.push_str(&format!(
                ", membership AS (SELECT r.address,r.ts,r.source_name AS lane,r.source_name AS label,
                     cast(NULL AS VARCHAR) AS lane_target FROM records r WHERE {scope})")),
            Some("trace") => sql.push_str(&format!(
                ", roots AS (
                    SELECT trace_id,min(name) AS name FROM chart_endpoints
                    WHERE parent IS NULL AND starts=1 GROUP BY trace_id HAVING count(*)=1
                 ), membership AS (SELECT r.address,r.ts,coalesce(r.trace_id,'missing') AS lane,
                   CASE WHEN roots.name IS NOT NULL THEN concat(roots.name,' · ',r.trace_id)
                        ELSE coalesce(r.trace_id,'No trace') END AS label,cast(NULL AS VARCHAR) AS lane_target
                 FROM records r LEFT JOIN roots ON roots.trace_id=r.trace_id WHERE {scope})")),
            Some("thread" | "span" | "statement") => {
                let (key, label, join) = match self.group.as_deref() {
                    Some("thread") => ("concat(r.guid,':',cast(r.tid AS VARCHAR))","concat('Thread ',cast(r.tid AS VARCHAR),' · ',r.guid)",""),
                    Some("span") => ("CASE WHEN r.span_id IS NULL THEN 'missing' ELSE concat(r.trace_id,'/',r.span_id) END",
                        "coalesce(c.name,r.span_id,'No span')", "LEFT JOIN chart_endpoints c ON r.trace_id=c.trace_id AND r.span_id=c.span_id"),
                    _ => ("concat(r.guid,':',cast(r.stmt AS VARCHAR))","coalesce(substr(s.template,1,256),'Unknown statement')",
                        "LEFT JOIN statements s ON r.guid=s.guid AND s.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))"),
                };
                sql.push_str(&format!(
                    ", membership AS (SELECT r.address,r.ts,{key} AS lane,{label} AS label,
                     cast(NULL AS VARCHAR) AS lane_target FROM records r {join} WHERE {scope})"));
            }
            Some("role") => {
                let role = bind.text(
                    self.by.as_deref()
                        .filter(|r| !r.is_empty())
                        .ok_or_else(|| invalid("choose a declared role"))?,
                );
                // A record can have several distinct values for one declaration.
                // Collapse repeated slots, never different typed values.
                sql.push_str(&format!(
                    ", assignments AS (
                        SELECT address,entity_id AS lane,
                          CASE WHEN NOT resolved THEN concat('Unresolved: ',target)
                               WHEN display_name IS NOT NULL THEN concat(display_name,' · ',entity_key)
                               ELSE entity_key END AS label,
                          target AS lane_target
                        FROM canvas_entities WHERE role={role} AND slot_owner IS NULL AND direct
                            AND source IN ('argument','context')
                        UNION ALL
                        SELECT address,value,CASE WHEN ty=1 THEN concat('\"',label,'\"') ELSE label END,NULL
                        FROM attribute_values WHERE name={role} AND slot_owner IS NULL AND ty<>5
                    ), membership AS (
                        SELECT r.address,r.ts,coalesce(a.lane,'missing') AS lane,coalesce(a.label,'Missing') AS label,a.lane_target
                        FROM records r LEFT JOIN (
                            SELECT address,lane,min(label) AS label,min(lane_target) AS lane_target
                            FROM assignments GROUP BY address,lane
                        ) a ON a.address=r.address WHERE {scope}
                    )"));
            }
            _ => return Err(invalid("unknown grouping")),
        }
        // A lane's zero belongs to the search scope, before predicates and expansion.
        let clock = if self.relative {
            "m.ts-o.first_ns"
        } else {
            "m.ts"
        };
        let mut condition = "true".to_owned();
        if let Some(min) = self.min_records {
            condition.push_str(&format!(" AND m.lane IN (SELECT lane FROM membership
                WHERE address IN (SELECT address FROM displayed) GROUP BY lane HAVING count(*)>={})",
                bind.number(i64::from(min))));
        }
        if let Some(member) = &self.member {
            condition.push_str(&format!(" AND m.lane={}", bind.text(member)));
        }
        sql.push_str(&format!(
            ", origins AS (SELECT lane,min(ts) AS first_ns FROM membership GROUP BY lane),
             placed AS (SELECT d.*,m.lane,m.label,m.lane_target,o.first_ns AS origin_ns,{clock} AS clock_ns
               FROM membership m JOIN origins o ON o.lane=m.lane
               JOIN displayed d ON d.address=m.address WHERE {condition})"));
        Ok(())
    }
}

impl Recording {
    pub(super) async fn canvas_lanes(&self, q: &Selection, window: &str) -> io::Result<Population> {
        let mut bind = Bind::default();
        let scope = self.selection_scope(q, &mut bind).await?;
        if q.relative && q.group.is_none() {
            return Err(invalid("lane-relative time requires a grouping"));
        }
        let origin_ns = if q.relative {
            0
        } else if bind.0.is_empty() && bind.1.is_none() {
            self.first_ns
        } else {
            let origin = self
                .rows(
                    &format!("SELECT min(ts) AS start_ns FROM records r WHERE {scope}"),
                    bind.0.clone(),
                )
                .await?;
            origin[0]["start_ns"].as_i64().unwrap_or(self.first_ns)
        };
        let (mut sql, _) = self.canvas_population(q, &scope, &mut bind).await?;
        let restricted = q.min_records.is_some() || q.member.is_some();
        if q.group.is_none() && !restricted {
            sql.push_str(", active AS (SELECT *,ts AS clock_ns,1 AS placements FROM displayed)");
            return Ok(Population {
                sql,
                bind,
                lanes: vec![],
                total: 1,
                totals: None,
                origin_ns,
            });
        }
        let totals = if restricted {
            q.place_groups(&mut sql, &scope, &mut bind)?;
            self.rows(
                &format!(
                    "{sql} SELECT count(DISTINCT address) AS n,
                count(DISTINCT address) FILTER (WHERE matched) AS matched FROM placed"
                ),
                bind.0.clone(),
            )
            .await?
            .pop()
        } else {
            let counts = self
                .rows(
                    &format!(
                        "{sql} SELECT count(*) AS n,
                count(*) FILTER (WHERE matched) AS matched FROM displayed"
                    ),
                    bind.0.clone(),
                )
                .await?
                .pop();
            q.place_groups(&mut sql, &scope, &mut bind)?;
            counts
        };
        let headings = if q.group.as_deref() == Some("source") && !restricted {
            "SELECT l.lane,l.lane AS label,cast(NULL AS VARCHAR) AS target,l.first_ns,
                coalesce(c.records,'0') AS records,coalesce(c.visible,'0') AS visible,c.has_focus
             FROM origins l
             LEFT JOIN counts c ON c.lane=l.lane"
        } else {
            "SELECT * FROM counts"
        };
        let mut args = bind.clone();
        let pin = args.text(q.pin.as_deref().unwrap_or(""));
        let search = args.text(q.lane_search.as_deref().unwrap_or(""));
        // Regroup around the selected record; explicit paging takes precedence.
        let focus = args.text(q.focus.as_deref().unwrap_or(""));
        let offset = match (q.lane_offset, &q.focus, &q.pin, &q.lane_search) {
            (None, Some(_), None, None) => format!("coalesce(anchor - (anchor % {LANES}),0)"),
            _ => q.lane_offset.unwrap_or_default().to_string(),
        };
        let mut lanes=self.rows(&format!(
            "{sql}, counts AS (
                SELECT lane,min(label) AS label,min(lane_target) AS target,min(origin_ns) AS first_ns,
                       cast(count(*) AS VARCHAR) AS records,
                       cast(count(*) FILTER (WHERE {window}) AS VARCHAR) AS visible,
                       bool_or(r.address={focus} AND {window}) AS has_focus
                FROM placed r GROUP BY lane
            ), headings AS ({headings}), ranked AS (
                SELECT *,lane={pin} AS pinned,count(*) OVER () AS total,
                    row_number() OVER (PARTITION BY lane={pin} ORDER BY first_ns,lane) AS pos
                FROM headings WHERE lane={pin} OR {search}='' OR strpos(lower(label),lower({search}))>0
            ), pages AS (
                SELECT *,min(CASE WHEN has_focus THEN cast(pos AS BIGINT)-1 END) OVER () AS anchor FROM ranked
            )
            SELECT lane,label,target,records,visible,pinned,total,pos,cast(first_ns AS VARCHAR) AS origin_ns FROM pages
            WHERE pinned OR pos>{offset} ORDER BY pinned DESC,pos LIMIT {LANES}"),args.0).await?;
        let total = lanes.first().and_then(|r| r["total"].as_u64()).unwrap_or(0);
        let mut keys = Vec::new();
        for lane in &mut lanes {
            keys.push(bind.text(text(lane, "lane")?));
            lane.as_object_mut().unwrap().remove("total");
        }
        let visible = if keys.is_empty() {
            "false".into()
        } else {
            format!("lane IN ({})", keys.join(","))
        };
        sql.push_str(&format!(
            ", shown AS (SELECT * FROM placed WHERE {visible})"
        ));
        if q.group.as_deref() != Some("role") {
            sql.push_str(", active AS (SELECT *,1 AS placements FROM shown)");
        } else {
            sql.push_str(
                ", active AS (SELECT * FROM (
                SELECT *,count(*) OVER (PARTITION BY address,clock_ns) AS placements,
                    row_number() OVER (PARTITION BY address,clock_ns ORDER BY lane) AS ordinal
                FROM shown) members WHERE ordinal=1)",
            );
        }
        Ok(Population {
            sql,
            bind,
            lanes,
            total,
            totals,
            origin_ns,
        })
    }

    pub(super) async fn canvas_positions(
        &self,
        population: &Population,
        rows: &mut [Value],
    ) -> io::Result<()> {
        if rows.is_empty() || population.lanes.is_empty() {
            return Ok(());
        }
        let mut args = population.bind.clone();
        let mut keys = Vec::new();
        for row in rows.iter_mut() {
            keys.push(args.text(text(row, "address")?));
            row["positions"] = json!([]);
        }
        // The lag is over the full lane, before the page and the time brush.
        let positions=self.rows(&format!(
            "{}, timed AS (
                SELECT address,lane,cast(clock_ns AS VARCHAR) AS coordinate,
                    cast(lag(ts) OVER (PARTITION BY lane ORDER BY ts,address) AS VARCHAR) AS previous_ns
                FROM shown
            ) SELECT address,lane,coordinate,previous_ns FROM timed WHERE address IN ({}) LIMIT {}",
            population.sql,keys.join(","),rows.len()*LANES),args.0).await?;
        for p in positions {
            // Another placement of this address may lie outside this reading page.
            if let Some(row) = rows
                .iter_mut()
                .find(|r| r["address"] == p["address"] && r["clock_ns"] == p["coordinate"])
            {
                row["positions"].as_array_mut().unwrap().push(p);
            }
        }
        if rows
            .iter()
            .any(|r| r["positions"].as_array().unwrap().is_empty())
        {
            return Err(io::Error::other(
                "missing lane placement for visible record",
            ));
        }
        Ok(())
    }

    pub(super) async fn canvas_summary(
        &self,
        q: &Selection,
        population: &Population,
        window: &str,
    ) -> io::Result<Value> {
        let mut args = population.bind.clone();
        let source = if let Some(lane) = &q.summary_lane {
            if !population.lanes.iter().any(|l| l["lane"] == *lane) {
                return Err(invalid("summary lane is not visible"));
            }
            format!("shown r WHERE lane={} AND {window}", args.text(lane))
        } else {
            format!("active r WHERE {window}")
        };
        let sql = format!(
            "{}, population AS (SELECT DISTINCT address,guid,stmt FROM {source})",
            population.sql
        );
        let mut summary = json!({});
        if let Some(name) = &q.measure {
            let mut params = args.clone();
            let attribute = params.text(name);
            // Integer tokens are exact i:<decimal> values. Sum each declared slot
            // once, even when its record has several visible placements.
            let numeric = self.rows(&format!(
                "{sql}, samples AS (
                    SELECT address,cast(substr(value,3) AS DECIMAL(38,0)) AS amount
                    FROM attribute_values WHERE name={attribute} AND ty=2 AND slot_owner IS NULL
                      AND starts_with(field,'args.') AND address IN (SELECT address FROM population)
                )
                SELECT cast(count(DISTINCT address) AS VARCHAR) AS records,
                       cast(count(*) AS VARCHAR) AS occurrences,cast(sum(amount) AS VARCHAR) AS total,
                       cast(min(amount) AS VARCHAR) AS minimum,cast(max(amount) AS VARCHAR) AS maximum
                FROM samples"),params.0).await?;
            summary["numeric"] = numeric
                .into_iter()
                .next()
                .ok_or_else(|| io::Error::other("missing numeric summary"))?;
            summary["numeric"]["name"] = json!(name);
        }
        let statements=self.rows(&format!(
            "{sql}, ranked AS (
                SELECT guid,stmt,count(*) AS n FROM population GROUP BY guid,stmt
                ORDER BY n DESC,guid,stmt LIMIT {TOP}
            )
            SELECT concat(r.guid,':',cast(r.stmt AS VARCHAR)) AS statement,
                   substr(s.template,1,256) AS label,cast(r.n AS VARCHAR) AS records
            FROM ranked r LEFT JOIN statements s ON r.guid=s.guid AND s.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))
            ORDER BY r.n DESC,r.guid,r.stmt"),args.0.clone()).await?;
        let eligible = if q.builtins.unwrap_or(false) {
            "true"
        } else {
            "split_part(entity_key,':',1) NOT IN ('span','trace','log.record','log.thread','log.statement','log.relation','log.source')"
        };
        let mut entities=self.rows(&format!(
            "{sql}, ranked AS (
                SELECT entity_id,min(entity_key) AS entity_key,min(display_name) AS display_name,
                    min(target) AS target,min(origin) AS origin,
                    count(DISTINCT CASE WHEN direct THEN address END) AS n,
                    count(DISTINCT CASE WHEN defined THEN address END) AS definitions
                FROM canvas_entities WHERE entity_id IS NOT NULL AND (direct OR defined) AND {eligible}
                    AND address IN (SELECT address FROM population) GROUP BY entity_id
            ) SELECT entity_key,display_name,target,origin,cast(n AS VARCHAR) AS records,cast(definitions AS VARCHAR) AS definitions
              FROM ranked WHERE n>0 ORDER BY n DESC,entity_id LIMIT {TOP}"),args.0).await?;
        for entity in &mut entities {
            if entity["target"].is_null() {
                let origin = text(entity, "origin")?.parse().map_err(io::Error::other)?;
                let key = text(entity, "entity_key")?.to_owned();
                entity["target"] = json!(GlobalEntityAddress { origin, key }.to_string());
            }
        }
        summary["statements"] = Value::Array(statements);
        summary["entities"] = Value::Array(entities);
        Ok(summary)
    }
}
