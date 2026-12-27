// SPDX-License-Identifier: Apache-2.0

use super::{Bind, GlobalEntityAddress, PAGE, Recording, Selection, invalid};
use serde_json::{Value, json};
use std::io;

impl Recording {
    pub(crate) async fn vocabulary(&self, q: Selection) -> io::Result<Value> {
        let mut subject_label = Value::Null;
        if let Some(target) = q.subject.filter(|s| s.contains("/defs/")) {
            let entity = target
                .parse::<GlobalEntityAddress>()
                .map_err(|_| invalid("invalid entity target"))?;
            let names = self
                .rows(
                    "SELECT display_name FROM definitions WHERE origin=$1 AND field=$2 LIMIT 1",
                    vec![
                        entity.origin.to_string().into(),
                        format!("defs.{}", entity.key).into(),
                    ],
                )
                .await?;
            if let Some(row) = names.first() {
                subject_label = row["display_name"].clone();
            }
        }
        let fields = self
            .rows(
                "SELECT DISTINCT name FROM declarations ORDER BY name LIMIT 1025",
                vec![],
            )
            .await?;
        Ok(json!({
            "subject_label":subject_label,
            "sources":self.inputs.iter().map(|input|&input.name).collect::<Vec<_>>(),
            "fields":fields.iter().take(1024).map(|r|&r["name"]).collect::<Vec<_>>(),
            "more":fields.len()>1024
        }))
    }

    pub(crate) async fn groups(&self, mut q: Selection) -> io::Result<Value> {
        q.scope_inputs();
        let mut b = Bind::default();
        let scope = self.selection_scope(&q, &mut b).await?;
        let (mut sql, _) = self.canvas_population(&q, &scope, &mut b).await?;
        q.place_groups(&mut sql, &scope, &mut b)?;
        // Aggregate each address before joining it to a group. Two argument
        // slots are two samples, but two roles never double the record count.
        let (join, projection) = if let Some(name) = &q.metric {
            let ty = self.measurement_type(name).await?;
            sql.push_str(&format!(
                ", samples AS (SELECT address,cast(substr(value,3) AS {ty}) AS amount
                   FROM attribute_values WHERE name={} AND ty IN (2,3) AND slot_owner IS NULL
                     AND starts_with(field,'args.')),
                 measured AS (SELECT address,count(*) AS n,sum(amount) AS amount,
                     min(amount) AS smallest,max(amount) AS largest FROM samples GROUP BY address)",
                b.text(name)
            ));
            (
                "LEFT JOIN measured v ON v.address=p.address",
                ",sum(v.n) AS samples,sum(v.amount) AS amount,min(v.smallest) AS smallest,max(v.largest) AS largest",
            )
        } else {
            ("", "")
        };
        let order = match q.order.as_deref() {
            None | Some("count") => "n DESC",
            Some("sum") if q.metric.is_some() => "amount DESC NULLS LAST",
            Some("first") => "first_ns",
            Some("name") => "label",
            _ => return Err(invalid("choose count, first, name or a projected sum")),
        };
        let numbers = if q.metric.is_some() {
            ",cast(coalesce(samples,0) AS VARCHAR) AS samples,cast(amount AS VARCHAR) AS total,
              cast(smallest AS VARCHAR) AS minimum,cast(largest AS VARCHAR) AS maximum"
        } else {
            ""
        };
        let mut rows = self
            .rows(
                &format!(
                    "{sql}, grouped AS (
                SELECT p.lane,min(p.label) AS label,min(p.lane_target) AS target,count(*) AS n,
                    min(p.ts) AS first_ns,max(p.ts) AS last_ns {projection}
                FROM placed p {join} GROUP BY p.lane)
             SELECT lane,label,target,cast(n AS VARCHAR) AS records,
                cast(first_ns AS VARCHAR) AS start_ns,cast(last_ns AS VARCHAR) AS end_ns {numbers}
             FROM grouped ORDER BY {order},lane LIMIT {} OFFSET {}",
                    PAGE + 1,
                    q.offset.unwrap_or(0)
                ),
                b.0,
            )
            .await?;
        let more = rows.len() > PAGE;
        rows.truncate(PAGE);
        Ok(json!({"rows":rows,"more":more}))
    }

    pub(crate) async fn relationships(&self, q: Selection) -> io::Result<Value> {
        let mut b = Bind::default();
        let filter = self.displayed_filter(&q, &mut b).await?;
        let mut center = Value::Null;
        let mut around = String::new();
        let mut exclude = String::new();
        if let Some(target) = &q.center {
            let (key, resolved) = self.canvas_subject(target).await?;
            let id = b.text(&key);
            let label = self
                .rows(
                    "SELECT min(display_name) AS label,cast(count(DISTINCT address) FILTER (WHERE direct) AS VARCHAR) AS uses
                     FROM canvas_entities WHERE entity_id=$1",
                    vec![key.into()],
                )
                .await?;
            center = json!({"target":target,"resolved":resolved,"label":label[0]["label"],"uses":label[0]["uses"]});
            around = if target.contains("/defs/") {
                format!(
                    "AND r.address IN (SELECT address FROM canvas_entities WHERE direct AND entity_id={id})"
                )
            } else {
                format!("AND r.address={}", b.text(target))
            };
            exclude = format!("AND e.entity_id<>{id}");
        }
        let internal = if q.builtins.unwrap_or(false) {
            ""
        } else {
            "AND split_part(e.entity_key,':',1) NOT IN ('span','trace','log.record','log.thread','log.statement','log.relation','log.source')"
        };
        // A connection is evidence from the same record, not an inferred
        // causal edge. Keep an example address for each distinct role.
        let mut rows = self.rows(&format!(
            "WITH neighbors AS (
                SELECT e.entity_id,e.role,e.slot_owner,min(e.entity_key) AS entity_key,
                    min(e.display_name) AS label,min(e.target) AS target,bool_and(e.resolved) AS resolved,
                    count(DISTINCT e.address) AS n,min(e.address) AS example
                FROM records r JOIN canvas_entities e ON e.address=r.address
                WHERE ({filter}) {around} AND e.direct AND e.target IS NOT NULL {exclude} {internal}
                GROUP BY e.entity_id,e.role,e.slot_owner
                ORDER BY n DESC,e.role,e.entity_id,e.slot_owner LIMIT {} OFFSET {})
             SELECT n.entity_key,n.label,n.target,n.resolved,n.role,n.slot_owner,cast(n.n AS VARCHAR) AS records,
                r.part,r.rid,r.address,r.trace_id,r.span_id,cast(r.stmt AS VARCHAR) AS stmt,
                substr(s.template,1,4096) AS template,length(s.template)>4096 AS template_shortened
             FROM neighbors n JOIN records r ON r.address=n.example
             LEFT JOIN statements s ON r.guid=s.guid AND s.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))
             ORDER BY n.n DESC,n.role,n.entity_id,n.slot_owner",PAGE+1,q.offset.unwrap_or(0)),b.0).await?;
        let more = rows.len() > PAGE;
        rows.truncate(PAGE);
        self.add_messages(&mut rows).await?;
        Ok(json!({"rows":rows,"more":more,"center":center}))
    }
}
