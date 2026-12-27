// SPDX-License-Identifier: Apache-2.0
//! Keyset-paged facts for the vertical trace canvas. Schema and stack payloads
//! travel once per identity, never once per occurrence.

use super::{recording::Recording, trace_map::trace_id};
use datafusion::common::ScalarValue;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;

const PAGE: usize = 1024;
#[derive(Deserialize)]
pub(super) struct GraphQuery {
    chart: String,
    layer: String,
    after: Option<String>,
    after_field: Option<String>,
    addresses: Option<String>,
    spans: Option<String>,
    target: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct StackQuery {
    chart: Option<String>,
    address: sprintr_prototype::GlobalRecordRef,
}

impl Recording {
    fn caller_frames(
        &self,
        guid: &Value,
        encoded: &Value,
    ) -> io::Result<(Vec<String>, Vec<super::symbols::Frame>)> {
        let guid = guid
            .as_str()
            .ok_or_else(|| io::Error::other("missing stack execution GUID"))?;
        Ok(super::symbols::caller_pcs(encoded)?
            .into_iter()
            .map(|pc| (format!("{pc:#x}"), self.symbols.describe(guid, pc)))
            .unzip())
    }
    pub(super) async fn record_stack(&self, q: StackQuery) -> io::Result<Value> {
        let mut params = vec![q.address.to_string().into()];
        let (stack, events, filter) = if let Some(chart) = q.chart.as_deref() {
            params.push(trace_id(chart)?.into());
            (
                "e.stack_id",
                "graph_events e LEFT JOIN graph_stack_ids k ON k.guid=e.guid AND k.id=e.stack_id",
                "AND e.trace_id=$2",
            )
        } else {
            // Untraced startup records have no row in the trace graph.
            (
                "NULL",
                "records e LEFT JOIN attrs k ON k.part=e.part AND k.rid=e.rid AND k.key='log.stack'",
                "",
            )
        };
        let rows = self.rows(&format!("SELECT e.address,e.span_id,e.guid,cast({stack} AS VARCHAR) AS stack,
            encode(k.raw,'hex') AS callers,encode(a.raw,'hex') AS statement FROM {events}
            LEFT JOIN statements s ON s.guid=e.guid AND s.field=concat('defs.log.statement:',cast(e.stmt AS VARCHAR))
            LEFT JOIN records o ON o.address=s.origin
            LEFT JOIN attrs a ON a.part=o.part AND a.rid=o.rid AND a.key=s.field
            WHERE e.address=$1 {filter} LIMIT 2"),params).await?;
        let row = match rows.as_slice() {
            [row] => row,
            [] => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "record not present in selection",
                ));
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "ambiguous stack capture for record",
                ));
            }
        };
        #[derive(Deserialize)]
        struct Callsite {
            source: Option<sprintr_prototype::StatementSource>,
        }
        let source = if let Some(raw) = row["statement"].as_str() {
            let bytes = hex::decode(raw).map_err(io::Error::other)?;
            serde_cbor::from_slice::<Callsite>(&bytes)
                .map_err(io::Error::other)?
                .source
        } else {
            None
        };
        let (frames, symbols) = if row["callers"].is_null() && row["stack"].is_null() {
            (Vec::new(), Vec::new())
        } else {
            self.caller_frames(&row["guid"], &row["callers"])?
        };
        Ok(
            json!({"address":row["address"],"span_id":row["span_id"],"guid":row["guid"],
            "stack":row["stack"],"source":source,"frames":frames,"symbols":symbols}),
        )
    }

    pub(super) async fn entity_graph(&self, q: GraphQuery) -> io::Result<Value> {
        let trace = trace_id(&q.chart)?;
        if q.layer == "span-attributes" {
            let ids: Vec<_> = q.spans.as_deref().unwrap_or("").split(',').collect();
            if ids.len() > 32 || ids.iter().any(|id| !super::trace_map::hex_id(id, 16)) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected 1 to 32 span IDs",
                ));
            }
            let mut args = vec![ScalarValue::from(trace)];
            args.extend(ids.into_iter().map(ScalarValue::from));
            let slots = (2..=args.len())
                .map(|i| format!("${i}"))
                .collect::<Vec<_>>()
                .join(",");
            let rows=self.rows(&format!("SELECT span_id,name,field,declaration,substr(val,1,4096) AS value,
                length(val)>4096 AS shortened FROM span_attributes WHERE trace_id=$1 AND span_id IN ({slots})
                ORDER BY span_id,name,field"),args).await?;
            let mut bindings = Vec::new();
            for mut row in rows {
                let schema: sprintr_prototype::RelationDefinition = serde_json::from_str(
                    row["declaration"]
                        .as_str()
                        .ok_or_else(|| io::Error::other("missing attribute declaration"))?,
                )
                .map_err(io::Error::other)?;
                if schema.kind == sprintr_prototype::RelationKind::Attribute {
                    row.as_object_mut()
                        .expect("query row")
                        .remove("declaration");
                    row["type"] = json!(schema.value_type);
                    bindings.push(row);
                }
            }
            return Ok(json!({"rows":bindings}));
        }
        if q.layer == "messages" {
            let addresses: Vec<String> =
                serde_json::from_str(q.addresses.as_deref().unwrap_or("[]"))
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            if addresses.is_empty() || addresses.len() > 32 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected 1 to 32 event addresses",
                ));
            }
            let mut args = vec![ScalarValue::from(trace)];
            for addr in addresses {
                args.push(
                    addr.parse::<sprintr_prototype::GlobalRecordRef>()
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?
                        .to_string()
                        .into(),
                );
            }
            let slots = (2..=args.len())
                .map(|i| format!("${i}"))
                .collect::<Vec<_>>()
                .join(",");
            let mut rows=self.rows(&format!("SELECT r.part,r.rid,r.address,cast(r.stmt AS VARCHAR) AS stmt,
                substr(s.template,1,4096) AS template,length(s.template)>4096 AS template_shortened FROM graph_events r
                LEFT JOIN statements s ON r.guid=s.guid AND s.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))
                WHERE r.trace_id=$1 AND r.address IN ({slots})"),args).await?;
            self.add_messages(&mut rows).await?;
            return Ok(json!({"rows":rows,"more":false}));
        }
        let after = q.after.as_deref().unwrap_or("");
        let second = q.after_field.as_deref().unwrap_or("");
        let (sql,fields)=match q.layer.as_str(){
            "events"=>("SELECT address,cast(ts AS VARCHAR) AS time_ns,span_id,guid,cast(tid AS VARCHAR) AS thread,
                cast(stmt AS VARCHAR) AS stmt,cast(stack_id AS VARCHAR) AS stack FROM graph_events
                WHERE trace_id=$1 AND address>$2 ORDER BY address",false),
            "measurements"=>("SELECT a.address,a.name AS field,min(a.label) AS number,count(*) AS occurrences
                FROM attribute_values a JOIN graph_events e ON e.address=a.address
                WHERE e.trace_id=$1 AND a.ty IN (2,3) AND a.slot_owner IS NULL
                AND a.address IN (SELECT source FROM refs WHERE target=$4 AND target_record IS NOT NULL)
                AND (a.address>$2 OR (a.address=$2 AND a.name>$3))
                GROUP BY a.address,a.name ORDER BY a.address,a.name",true),
            "links"=>("SELECT x.source AS address,x.field,x.target,x.target_record,r.guid,cast(t.ts AS VARCHAR) AS target_time,
                coalesce(b.name,x.field) AS role FROM refs x JOIN graph_events r ON x.source=r.address
                LEFT JOIN records t ON t.address=x.target_record
                LEFT JOIN bindings b ON b.guid=r.guid AND b.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))
                    AND b.slot=x.field AND b.arg_label IS NULL
                WHERE r.trace_id=$1 AND (x.source>$2 OR (x.source=$2 AND x.field>$3))
                ORDER BY x.source,x.field",true),
            "definitions"=>("SELECT d.origin AS address,d.field,d.guid,cast(r.ts AS VARCHAR) AS time_ns,sprintr_json(a.raw) AS body
                FROM definitions d JOIN records r ON d.origin=r.address JOIN attrs a ON a.part=r.part AND a.rid=r.rid AND a.key=d.field
                WHERE (d.guid IN (SELECT DISTINCT guid FROM graph_events WHERE trace_id=$1)
                  OR d.origin IN (SELECT x.target_record FROM refs x JOIN graph_events e ON x.source=e.address WHERE e.trace_id=$1))
                AND (d.origin>$2 OR (d.origin=$2 AND d.field>$3)) ORDER BY d.origin,d.field",true),
            "stacks"=>("SELECT concat(s.guid,':',cast(s.id AS VARCHAR)) AS address,s.guid,cast(s.id AS VARCHAR) AS stack,cast(s.first_seen AS VARCHAR) AS time_ns,encode(s.raw,'hex') AS cbor
                FROM graph_stack_ids s JOIN (SELECT DISTINCT guid,stack_id FROM graph_events WHERE trace_id=$1) e
                ON e.guid=s.guid AND e.stack_id=s.id WHERE concat(s.guid,':',cast(s.id AS VARCHAR))>$2 ORDER BY address",false),
            _=>return Err(io::Error::new(io::ErrorKind::InvalidInput,"unknown graph layer")),
        };
        let mut args = vec![trace.into(), after.into()];
        if fields {
            args.push(second.into());
        }
        if q.layer == "measurements" {
            let target = q
                .target
                .as_deref()
                .unwrap_or("")
                .parse::<sprintr_prototype::GlobalEntityAddress>()
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            args.push(target.to_string().into());
        }
        let mut rows = self
            .rows(&format!("{sql} LIMIT {}", PAGE + 1), args)
            .await?;
        let more = rows.len() > PAGE;
        rows.truncate(PAGE);
        if q.layer == "stacks" {
            for row in &mut rows {
                let (frames, symbols) = self.caller_frames(&row["guid"], &row["cbor"])?;
                row["frames"] = json!(frames);
                row["symbols"] = json!(symbols);
                row.as_object_mut().expect("query row").remove("cbor");
            }
        }
        Ok(json!({"rows":rows,"more":more}))
    }
}
