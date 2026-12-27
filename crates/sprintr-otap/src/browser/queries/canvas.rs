// SPDX-License-Identifier: Apache-2.0

use super::{Bind, GlobalRecordRef, PAGE, Recording, Selection, invalid};
use serde::Deserialize;
use serde_json::{Value, json};
use sprintr_prototype::GlobalEntityAddress;
use std::io;

mod explorer;
mod lanes;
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

#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    #[default]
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
    scope_source: Option<String>,
    from_ns: Option<i64>,
    to_ns: Option<i64>,
    after_time: Option<i64>,
    after_address: Option<GlobalRecordRef>,
}

impl Selection {
    pub(super) fn uses_population(&self) -> bool {
        self.inputs.is_some()
            || self.min_records.is_some()
            || self.member.is_some()
            || self.subject.is_some()
            || self.mode != Mode::Highlight
            || self.role.is_some()
            || self.scope_source.is_some()
            || self.scope_guid.is_some()
            || self.scope_trace.is_some()
    }

    pub(super) fn scope_inputs(&mut self) {
        if self.scope_source.is_none() {
            self.scope_source = self.source.take();
        }
        if self.scope_guid.is_none() {
            self.scope_guid = self.guid.take();
        }
    }

    fn canvas_scope_filter(&self, b: &mut Bind) -> io::Result<String> {
        let mut clauses = vec!["true".to_owned()];
        if let Some(source) = &self.scope_source {
            clauses.push(format!("r.source_name={}", b.text(source)));
        }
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
        Ok(clauses.join(" AND "))
    }
}

impl Recording {
    // Keep integer sums exact even when other measurements in the recording
    // use floating-point values.
    async fn measurement_type(&self, name: &str) -> io::Result<&'static str> {
        let rows = self
            .rows(
                "SELECT declaration FROM declarations WHERE name=$1 LIMIT 1",
                vec![name.to_owned().into()],
            )
            .await?;
        if let Some(row) = rows.first() {
            let declaration: sprintr_prototype::RelationDefinition =
                serde_json::from_str(super::text(row, "declaration")?)?;
            if declaration.value_type == sprintr_prototype::RelationType::F64 {
                return Ok("DOUBLE");
            }
        }
        Ok("DECIMAL(38,0)")
    }

    async fn selection_scope(&self, q: &Selection, b: &mut Bind) -> io::Result<String> {
        let mut scope = q.canvas_scope_filter(b)?;
        if let Some(inputs) = &q.inputs {
            let stages: Vec<Selection> =
                serde_json::from_str(inputs).map_err(|_| invalid("invalid input selections"))?;
            if stages.len() > 4 || stages.iter().any(|s| s.inputs.is_some()) {
                return Err(invalid("expected up to four previous selections"));
            }
            let mut prior = "true".to_owned();
            for mut stage in stages {
                stage.scope_inputs();
                let mut args = Bind::default();
                let search = format!("{} AND {prior}", stage.canvas_scope_filter(&mut args)?);
                let addresses = self
                    .population_addresses(&stage, &search, &mut args)
                    .await?;
                let table = self.selection_table(&addresses, args.0).await?;
                prior = format!("r.address IN (SELECT address FROM {})", table.name);
                b.1 = Some(std::sync::Arc::new(table));
            }
            scope.push_str(&format!(" AND {prior}"));
        }
        Ok(scope)
    }

    async fn population_addresses(
        &self,
        q: &Selection,
        scope: &str,
        b: &mut Bind,
    ) -> io::Result<String> {
        let (mut sql, _) = self.canvas_population(q, scope, b).await?;
        let table = if q.min_records.is_some() || q.member.is_some() {
            q.place_groups(&mut sql, scope, b)?;
            "placed"
        } else {
            "displayed"
        };
        Ok(format!("{sql} SELECT address FROM {table}"))
    }

    pub(super) async fn waterfall_filter(&self, q: &Selection, b: &mut Bind) -> io::Result<String> {
        let mut filter = self.displayed_filter(q, b).await?;
        if let Some(target) = &q.overlay {
            let (id, _) = self.canvas_subject(target).await?;
            filter.push_str(&format!(
                " AND r.address IN (SELECT address FROM canvas_entities WHERE direct AND entity_id={})",
                b.text(&id)
            ));
        }
        Ok(filter)
    }

    // Frequency and span pivots cover the entire displayed log, independent of
    // the camera, horizontal lane page, highlighting and inspector state.
    pub(super) async fn displayed_filter(&self, q: &Selection, b: &mut Bind) -> io::Result<String> {
        if !q.uses_population() {
            return q.filter(b);
        }
        let mut selection = q.clone();
        selection.scope_inputs();
        selection.highlight = None;
        selection.highlight_attr = None;
        let scope = self.selection_scope(&selection, b).await?;
        let addresses = self.population_addresses(&selection, &scope, b).await?;
        Ok(format!("r.address IN ({addresses})"))
    }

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
                let entity = GlobalEntityAddress {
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
    async fn canvas_subject(&self, target: &str) -> io::Result<(String, bool)> {
        let (origin, field) = if target.contains("/defs/") {
            let entity = target
                .parse::<GlobalEntityAddress>()
                .map_err(|_| invalid("invalid entity target"))?;
            (entity.origin, format!("defs.{}", entity.key))
        } else {
            let record = target
                .parse::<GlobalRecordRef>()
                .map_err(|_| invalid("invalid record target"))?;
            (record, "log.record".to_owned())
        };
        let publication = self.rows(
            "SELECT entity_id FROM canvas_entities WHERE defined AND address=$1 AND field=$2 LIMIT 1",
            vec![origin.to_string().into(),field.into()],
        ).await?;
        let Some(row) = publication.first() else {
            return Ok((format!("u:{target}"), false));
        };
        Ok((super::text(row, "entity_id")?.to_owned(), true))
    }

    async fn canvas_population(
        &self,
        q: &Selection,
        scope: &str,
        b: &mut Bind,
    ) -> io::Result<(String, bool)> {
        if q.role.is_some() && (q.subject.is_none() || !matches!(q.mode, Mode::Uses | Mode::Expand))
        {
            return Err(invalid("role requires an entity and uses or expand"));
        }
        if q.subject.is_none() && !matches!(q.mode, Mode::Highlight | Mode::Expand) {
            return Err(invalid("choose an entity for this action"));
        }
        let scope_params = b.0.len();
        let filter = q.filter(b)?;
        if q.subject.is_none()
            && q.highlight.is_none()
            && q.highlight_attr.is_none()
            && q.mode == Mode::Highlight
        {
            return Ok((format!(
                "WITH displayed AS (SELECT r.*,true AS matched,false AS defined,0 AS uses,NULL AS marked_fields
                 FROM records r WHERE {scope} AND {filter})"
            ),true));
        }
        let subject = match &q.subject {
            Some(target) => Some(self.canvas_subject(target).await?),
            None => None,
        };
        let highlight = match (&q.highlight, &q.highlight_attr) {
            (Some(_), Some(_)) => {
                return Err(invalid("choose an entity or a declaration to highlight"));
            }
            (Some(target), None) => Some(self.canvas_subject(target).await?),
            (None, Some(_)) => None,
            (None, None) => subject.clone(),
        };
        let resolved = subject.as_ref().is_none_or(|s| s.1);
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
        let role = match &q.role {
            Some(role) => format!("slot_owner IS NULL AND role={}", b.text(role)),
            None => "true".into(),
        };
        let (seed_join, seed_match) = match (&subject, q.mode) {
            (None, _) | (_, Mode::Highlight) => (String::new(), "true"),
            (Some(_), Mode::Virtual) if subject == highlight => {
                (String::new(), "h.address IS NOT NULL")
            }
            (Some(_), _) if subject == highlight => (String::new(), "coalesce(h.qualifies,false)"),
            (Some((key, _)), mode) => {
                let evidence = if mode == Mode::Virtual {
                    "(defined OR direct)".to_owned()
                } else {
                    format!("direct AND ({role})")
                };
                (
                    format!(
                        "LEFT JOIN (SELECT DISTINCT address FROM canvas_entities WHERE entity_id={} AND {evidence}) s ON s.address=r.address",
                        b.text(key)
                    ),
                    "s.address IS NOT NULL",
                )
            }
        };
        let (marks,columns) = match (highlight,&q.highlight_attr) {
            (_,Some(name)) => (format!(
                "LEFT JOIN (SELECT address,count(*) AS uses,
                    array_agg(coalesce(field,concat('@',name)) ORDER BY field) AS marked_fields
                 FROM attribute_values WHERE slot_owner IS NULL AND name={} GROUP BY address) h
                 ON h.address=r.address",b.text(name)),
                "false AS defined,coalesce(h.uses,0) AS uses,h.marked_fields"),
            (None,None) => (String::new(),"false AS defined,0 AS uses,NULL AS marked_fields"),
            (Some((key,_)),None) => (format!(
                "LEFT JOIN (SELECT address,bool_or(defined) AS defined,count(*) FILTER (WHERE direct) AS uses,
                   bool_or(direct AND ({role})) AS qualifies,array_agg(field ORDER BY field) AS marked_fields FROM canvas_entities
                   WHERE (defined OR direct) AND entity_id={} GROUP BY address) h ON h.address=r.address",b.text(&key)),
                "coalesce(h.defined,false) AS defined,coalesce(h.uses,0) AS uses,h.marked_fields")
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
            "WITH marked AS (
                SELECT r.*, {columns},({eligible}) AND ({seed_match}) AS matched
                FROM records r {join} {seed_join} {marks} WHERE {scope}
            ), displayed AS ({display})"
        );
        Ok((sql, resolved))
    }

    pub(crate) async fn canvas_records(&self, q: CanvasQuery) -> io::Result<Value> {
        if q.after_time.is_some() != q.after_address.is_some() {
            return Err(invalid("incomplete canvas cursor"));
        }
        if q.from_ns.zip(q.to_ns).is_some_and(|(a, b)| a >= b) {
            return Err(invalid("expected a nonempty half-open search scope"));
        }
        let mut b = Bind::default();
        let predicates = Selection {
            scope_guid: q.scope_guid,
            scope_trace: q.scope_trace,
            scope_source: q.scope_source,
            statement: q.statement,
            attr: q.attr,
            slot: q.slot,
            val: q.val,
            subject: Some(q.target),
            mode: q.mode,
            role: q.role,
            ..Selection::default()
        };
        let mut scope = predicates.canvas_scope_filter(&mut b)?;
        if let Some(t) = q.from_ns {
            scope.push_str(&format!(" AND r.ts>={}", b.number(t)));
        }
        if let Some(t) = q.to_ns {
            scope.push_str(&format!(" AND r.ts<{}", b.number(t)));
        }
        let (sql, resolved) = self.canvas_population(&predicates, &scope, &mut b).await?;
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
