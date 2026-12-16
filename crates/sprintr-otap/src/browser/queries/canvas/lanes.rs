// SPDX-License-Identifier: Apache-2.0

use super::super::{Bind, Recording, Selection, invalid, text};
use serde_json::{Value, json};
use sprintr_prototype::GlobalEntityRef;
use std::io;

const LANES: usize = 3;
const TOP: usize = 8;

pub(super) struct Population {
    pub sql: String,
    pub bind: Bind,
    pub lanes: Vec<Value>,
    pub total: u64,
    pub totals: Option<Value>,
}

impl Recording {
    pub(super) async fn canvas_lanes(&self, q: &Selection, window: &str) -> io::Result<Population> {
        let mut bind = Bind::default();
        let scope = q.canvas_scope_filter(&mut bind)?;
        let (mut sql, _) = self.canvas_population(q, &scope, &mut bind).await?;
        let totals = if q.group.is_some() {
            self.rows(&format!("{sql} SELECT count(*) AS n,count(*) FILTER (WHERE matched) AS matched FROM displayed"),bind.0.clone()).await?.pop()
        } else {
            None
        };
        match q.group.as_deref() {
            None => {
                sql.push_str(", active AS (SELECT *,1 AS placements FROM displayed)");
                return Ok(Population {
                    sql,
                    bind,
                    lanes: vec![],
                    total: 1,
                    totals,
                });
            }
            Some("trace") => sql.push_str(
                ", roots AS (
                    SELECT trace_id,min(name) AS name FROM chart_endpoints
                    WHERE parent IS NULL AND starts=1 GROUP BY trace_id HAVING count(*)=1
                 ), placed AS (SELECT d.*,coalesce(d.trace_id,'missing') AS lane,
                   CASE WHEN roots.name IS NOT NULL THEN concat(roots.name,' · ',d.trace_id)
                        ELSE coalesce(d.trace_id,'No trace') END AS label,cast(NULL AS VARCHAR) AS lane_target
                 FROM displayed d LEFT JOIN roots ON roots.trace_id=d.trace_id)",
            ),
            Some("role") => {
                let role = bind.text(
                    q.by.as_deref()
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
                    ), placed AS (
                        SELECT d.*,coalesce(a.lane,'missing') AS lane,coalesce(a.label,'Missing') AS label,a.lane_target
                        FROM displayed d LEFT JOIN (
                            SELECT address,lane,min(label) AS label,min(lane_target) AS lane_target
                            FROM assignments GROUP BY address,lane
                        ) a ON a.address=d.address
                    )"));
            }
            _ => return Err(invalid("expected trace or role grouping")),
        }
        let mut args = bind.clone();
        let pin = args.text(q.pin.as_deref().unwrap_or(""));
        let search = args.text(q.lane_search.as_deref().unwrap_or(""));
        let offset = q.lane_offset.unwrap_or_default();
        let mut lanes=self.rows(&format!(
            "{sql}, counts AS (
                SELECT lane,min(label) AS label,min(lane_target) AS target,min(ts) AS first_ns,
                       cast(count(*) AS VARCHAR) AS records,
                       cast(count(*) FILTER (WHERE {window}) AS VARCHAR) AS visible
                FROM placed r GROUP BY lane
            ), ranked AS (
                SELECT *,lane={pin} AS pinned,count(*) OVER () AS total,
                    row_number() OVER (PARTITION BY lane={pin} ORDER BY first_ns,lane) AS pos
                FROM counts WHERE lane={pin} OR {search}='' OR strpos(lower(label),lower({search}))>0
            )
            SELECT lane,label,target,records,visible,pinned,total FROM ranked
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
        if q.group.as_deref() == Some("trace") {
            sql.push_str(", active AS (SELECT *,1 AS placements FROM shown)");
        } else {
            sql.push_str(
                ", active AS (SELECT * FROM (
                SELECT *,count(*) OVER (PARTITION BY address) AS placements,
                    row_number() OVER (PARTITION BY address ORDER BY lane) AS ordinal
                FROM shown) members WHERE ordinal=1)",
            );
        }
        Ok(Population {
            sql,
            bind,
            lanes,
            total,
            totals,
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
                SELECT address,lane,cast(lag(ts) OVER (PARTITION BY lane ORDER BY ts,address) AS VARCHAR) AS previous_ns
                FROM shown
            ) SELECT address,lane,previous_ns FROM timed WHERE address IN ({}) LIMIT {}",
            population.sql,keys.join(","),rows.len()*LANES),args.0).await?;
        for p in positions {
            let row = rows
                .iter_mut()
                .find(|r| r["address"] == p["address"])
                .expect("requested address");
            row["positions"].as_array_mut().unwrap().push(p);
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
            "{}, population AS (SELECT address,guid,stmt FROM {source})",
            population.sql
        );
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
                entity["target"] = json!(GlobalEntityRef { origin, key }.to_string());
            }
        }
        Ok(json!({"statements":statements,"entities":entities}))
    }
}
