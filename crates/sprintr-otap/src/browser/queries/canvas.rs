// SPDX-License-Identifier: Apache-2.0

use super::{Bind, GlobalRecordRef, PAGE, Recording, Selection, invalid};
use serde::Deserialize;
use serde_json::{Value, json};
use sprintr_prototype::GlobalEntityRef;
use std::io;

#[cfg(all(test, feature = "recording"))]
mod tests;
mod window;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Occurrences {
    address: GlobalRecordRef,
    #[serde(default)]
    offset: u32,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Highlight,
    Uses,
    Virtual,
    Expand,
    Interacting,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CanvasQuery {
    target: String,
    mode: Mode,
    role: Option<String>,
    statement: Option<String>,
    attr: Option<String>,
    slot: Option<usize>,
    val: Option<String>,
    scope_guid: Option<String>,
    scope_trace: Option<String>,
    from_ns: Option<i64>,
    to_ns: Option<i64>,
    after_time: Option<i64>,
    after_address: Option<GlobalRecordRef>,
}

impl CanvasQuery {
    fn scope(&self, b: &mut Bind) -> io::Result<String> {
        if self.from_ns.zip(self.to_ns).is_some_and(|(a, b)| a >= b) {
            return Err(invalid("expected a nonempty half-open search scope"));
        }
        let mut clauses = vec!["true".to_owned()];
        if let Some(guid) = &self.scope_guid {
            if !crate::trace_map::hex_id(guid, 32) {
                return Err(invalid("expected an execution GUID"));
            }
            clauses.push(format!("r.guid={}", b.text(guid)));
        }
        if let Some(trace) = &self.scope_trace {
            clauses.push(format!(
                "r.trace_id={}",
                b.text(crate::trace_map::trace_id(trace)?)
            ));
        }
        if let Some(t) = self.from_ns {
            clauses.push(format!("r.ts>={}", b.number(t)));
        }
        if let Some(t) = self.to_ns {
            clauses.push(format!("r.ts<{}", b.number(t)));
        }
        Ok(clauses.join(" AND "))
    }
}

impl Recording {
    pub(crate) async fn canvas_occurrences(&self, q: Occurrences) -> io::Result<Value> {
        let address = q.address.to_string();
        let mut rows = self.rows(&format!(
            "SELECT * FROM (
                SELECT source,field,role,slot_owner,arg_label,entity_key,scope,origin,target,
                       resolved,direct,defined,NULL AS ty,NULL AS value,NULL AS label,NULL AS shortened
                FROM canvas_entities WHERE address=$1
                UNION ALL
                SELECT CASE WHEN field IS NULL THEN 'static' ELSE 'argument' END,field,name,slot_owner,
                       arg_label,NULL,NULL,NULL,NULL,NULL,false,false,ty,value,label,shortened
                FROM attribute_values WHERE address=$1 AND ty<>5
                  AND (field IS NULL OR starts_with(field,'args.'))
            ) occurrences ORDER BY source,field,role LIMIT {} OFFSET {}",
            PAGE + 1, q.offset
        ), vec![address.clone().into()]).await?;
        let more = rows.len() > PAGE;
        rows.truncate(PAGE);
        if rows.is_empty() && q.offset == 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "record not present",
            ));
        }
        for row in &mut rows {
            if row["resolved"] != true || !row["target"].is_null() {
                continue;
            }
            // A native span's definition belongs to its start, not this event.
            let origin = super::text(row, "origin")?
                .parse::<GlobalRecordRef>()
                .map_err(|e| super::malformed(&e.to_string()))?;
            row["target"] = if row["field"] == "log.record" {
                json!(origin)
            } else {
                let entity = GlobalEntityRef {
                    origin,
                    key: super::text(row, "entity_key")?.to_owned(),
                };
                json!(entity.to_string())
            };
        }
        Ok(json!({"address":address,"rows":rows,"more":more}))
    }

    // Resolve the exact publication before comparing logical identities.
    // A dangling reference can only select other uses of that exact target.
    async fn canvas_subject(&self, target: &str, b: &mut Bind) -> io::Result<(String, bool)> {
        let (origin, field) = if target.contains("/defs/") {
            let entity = target
                .parse::<GlobalEntityRef>()
                .map_err(|_| invalid("invalid entity target"))?;
            (entity.origin, format!("defs.{}", entity.key))
        } else {
            let record = target
                .parse::<GlobalRecordRef>()
                .map_err(|_| invalid("invalid record target"))?;
            (record, "log.record".to_owned())
        };
        let publication = self.rows(
            "SELECT scope,entity_key FROM canvas_entities WHERE defined AND address=$1 AND field=$2 LIMIT 1",
            vec![origin.to_string().into(),field.into()],
        ).await?;
        let Some(row) = publication.first() else {
            return Ok((format!("NOT resolved AND target={}", b.text(target)), false));
        };
        let scope = match row["scope"].as_str() {
            Some(guid) => format!("scope={}", b.text(guid)),
            None => "scope IS NULL".to_owned(),
        };
        let key = b.text(super::text(row, "entity_key")?);
        Ok((format!("resolved AND entity_key={key} AND {scope}"), true))
    }

    pub(crate) async fn canvas_records(&self, q: CanvasQuery) -> io::Result<Value> {
        if q.role.is_some() && !matches!(q.mode, Mode::Uses | Mode::Expand) {
            return Err(invalid("role requires uses or expand"));
        }
        if q.after_time.is_some() != q.after_address.is_some() {
            return Err(invalid("incomplete canvas cursor"));
        }
        let mut b = Bind::default();
        let scope = q.scope(&mut b)?;
        let scope_params = b.0.len();
        let predicates = Selection {
            statement: q.statement,
            attr: q.attr,
            slot: q.slot,
            val: q.val,
            ..Selection::default()
        };
        let filter = predicates.filter(&mut b)?;
        let (join, eligible) = if b.0.len() == scope_params {
            ("".to_owned(), "true")
        } else {
            if q.mode == Mode::Interacting {
                return Err(invalid(
                    "interacting starts a fresh any-role search; use expand to retain predicates",
                ));
            }
            (
                format!(
                    "LEFT JOIN (SELECT r.address FROM records r WHERE {filter}) p ON p.address=r.address"
                ),
                "p.address IS NOT NULL",
            )
        };
        let (subject, resolved) = self.canvas_subject(&q.target, &mut b).await?;
        let role = match q.role {
            Some(role) => format!("slot_owner IS NULL AND role={}", b.text(&role)),
            None => "true".into(),
        };
        let seed = match q.mode {
            Mode::Highlight => "true",
            Mode::Virtual => "h.address IS NOT NULL",
            Mode::Uses | Mode::Expand | Mode::Interacting => "coalesce(h.qualifies,false)",
        };
        let display = match q.mode {
            Mode::Expand | Mode::Interacting => {
                "SELECT * FROM marked WHERE matched OR trace_id IN (
                    SELECT DISTINCT trace_id FROM marked WHERE matched AND trace_id IS NOT NULL
                )"
            }
            _ => "SELECT * FROM marked WHERE matched",
        };
        let sql = format!(
            "WITH hits AS (
                SELECT address,bool_or(defined) AS defined,count(*) FILTER (WHERE direct) AS uses,
                       bool_or(direct AND ({role})) AS qualifies
                FROM canvas_entities WHERE (defined OR direct) AND ({subject}) GROUP BY address
            ), marked AS (
                SELECT r.address,r.ts,r.trace_id,r.span_id,coalesce(h.defined,false) AS defined,
                       coalesce(h.uses,0) AS uses,({eligible}) AND ({seed}) AS matched
                FROM records r LEFT JOIN hits h ON h.address=r.address {join} WHERE {scope}
            ), displayed AS ({display})"
        );
        let totals = self
            .rows(
                &format!(
                    "{sql} SELECT cast(count(*) AS VARCHAR) AS displayed,
                cast(count(*) FILTER (WHERE matched) AS VARCHAR) AS matched FROM displayed"
                ),
                b.0.clone(),
            )
            .await?;
        let seek = if let Some((time, address)) = q.after_time.zip(q.after_address) {
            let t = b.number(time);
            format!(
                "WHERE ts>{t} OR (ts={t} AND address>{})",
                b.text(&address.to_string())
            )
        } else {
            String::new()
        };
        let mut rows = self.rows(&format!("{sql} SELECT address,cast(ts AS VARCHAR) AS time_ns,
            trace_id,span_id,matched,defined,uses FROM displayed {seek} ORDER BY ts,address LIMIT {}",PAGE+1),b.0).await?;
        let more = rows.len() > PAGE;
        rows.truncate(PAGE);
        Ok(
            json!({"rows":rows,"more":more,"matched":totals[0]["matched"],
            "displayed":totals[0]["displayed"],"resolved":resolved}),
        )
    }
}
