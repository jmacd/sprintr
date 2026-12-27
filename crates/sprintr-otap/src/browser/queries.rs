// SPDX-License-Identifier: Apache-2.0

pub(super) mod canvas;

use super::recording::Recording;
use datafusion::common::ScalarValue;
use serde::Deserialize;
use serde_json::{Value, json};
use sprintr_prototype::{
    GlobalRecordRef,
    format::{self, Part, Spec},
};
use std::{collections::BTreeMap, fmt::Write as _, io};

const PAGE: usize = 32;
const INLINE_TEXT_CHARS: i64 = 512;

#[derive(Clone, Default, Deserialize)]
pub struct Selection {
    inputs: Option<String>,
    member: Option<String>,
    min_records: Option<u32>,
    metric: Option<String>,
    order: Option<String>,
    center: Option<String>,
    overlay: Option<String>,
    event_span: Option<String>,
    offset: Option<u32>,
    activity: Option<bool>,
    focus: Option<String>,
    focus_ns: Option<u64>,
    #[serde(default)]
    relative: bool,
    from_ns: Option<u64>,
    to_ns: Option<u64>,
    bins: Option<usize>,
    #[serde(default)]
    mode: canvas::Mode,
    subject: Option<String>,
    scope_guid: Option<String>,
    scope_trace: Option<String>,
    scope_source: Option<String>,
    role: Option<String>,
    highlight: Option<String>,
    highlight_attr: Option<String>,
    group: Option<String>,
    by: Option<String>,
    lane_offset: Option<u32>,
    lane_search: Option<String>,
    pin: Option<String>,
    summary: Option<bool>,
    summary_lane: Option<String>,
    measure: Option<String>,
    builtins: Option<bool>,
    guid: Option<String>,
    source: Option<String>,
    thread: Option<String>,
    statement: Option<String>,
    span: Option<String>,
    trace: Option<String>,
    target: Option<String>,
    definition: Option<String>,
    attr: Option<String>,
    slot: Option<usize>,
    val: Option<String>,
    pub(super) chart: Option<String>,
    pub(super) pick: Option<String>,
    pub(super) mark: Option<String>,
    #[serde(default)]
    pub(super) canvas: bool,
    #[serde(default)]
    pub(super) regional: bool,
    x0: Option<i64>,
    x1: Option<i64>,
    y0: Option<i64>,
    y1: Option<i64>,
    label_role: Option<String>,
    after_span: Option<String>,
    prefix: Option<String>,
    after_time: Option<i64>,
    after_address: Option<String>,
    facet: Option<String>,
    after_count: Option<i64>,
    after_value: Option<String>,
}

#[derive(Deserialize)]
pub struct Details {
    address: String,
    #[serde(default)]
    after: String,
}

fn invalid(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, s)
}
fn malformed(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}

#[derive(Clone, Default)]
struct Bind(
    Vec<ScalarValue>,
    Option<std::sync::Arc<super::recording::SelectionTable>>,
);
impl Bind {
    fn text(&mut self, s: &str) -> String {
        self.0.push(ScalarValue::Utf8(Some(s.to_owned())));
        format!("${}", self.0.len())
    }
    fn number(&mut self, n: i64) -> String {
        self.0.push(n.into());
        format!("${}", self.0.len())
    }
}

impl Selection {
    pub(super) fn viewport(&self) -> super::trace_map::Viewport {
        super::trace_map::Viewport {
            x0: self.x0,
            x1: self.x1,
            y0: self.y0,
            y1: self.y1,
        }
    }

    fn record_filter(&self, b: &mut Bind) -> String {
        let mut clauses = vec!["true".to_owned()];
        for (expr, v) in [
            ("r.source_name", &self.source),
            ("r.guid", &self.guid),
            ("r.trace_id", &self.trace),
            ("concat(r.trace_id, '/', r.span_id)", &self.span),
            ("concat(r.guid,':',cast(r.tid AS VARCHAR))", &self.thread),
            (
                "concat(r.guid,':',cast(r.stmt AS VARCHAR))",
                &self.statement,
            ),
        ] {
            if let Some(v) = v {
                clauses.push(format!("{expr} = {}", b.text(v)));
            }
        }
        if let Some(v) = &self.target {
            let v = b.text(v);
            clauses.push(format!(
                "(r.address={v} OR r.address IN (SELECT source FROM refs WHERE target={v})
                 OR r.address IN (SELECT target_record FROM refs WHERE target={v}))"
            ));
        }
        if let Some(v) = &self.definition {
            let v = b.text(v);
            clauses.push(format!(
                "r.address IN (SELECT origin FROM definitions WHERE concat(guid,':',field)={v})"
            ));
        }
        clauses.join(" AND ")
    }

    fn attribute_filter(&self, b: &mut Bind) -> io::Result<Option<String>> {
        Ok(match (&self.attr, self.slot) {
            (Some(_), Some(_)) => {
                return Err(invalid(
                    "choose an attribute or a statement argument, not both",
                ));
            }
            (Some(name), None) => Some(format!("slot_owner IS NULL AND name={}", b.text(name))),
            (None, Some(i)) => {
                let stmt = self
                    .statement
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid("choose a statement before an argument slot"))?;
                Some(format!(
                    "slot_owner={} AND name={}",
                    b.text(stmt),
                    b.text(&sprintr_prototype::otap::otap_arg_key(i))
                ))
            }
            (None, None) => None,
        })
    }

    fn filter(&self, b: &mut Bind) -> io::Result<String> {
        let mut clauses = vec![self.record_filter(b)];
        if let Some(attribute) = self.attribute_filter(b)? {
            let pred = match self.val.as_deref() {
                None => String::new(),
                Some(v) => {
                    if !matches!(
                        v.split_once(':').map(|x| x.0),
                        Some("s" | "i" | "f" | "r" | "at")
                    ) {
                        return Err(invalid("expected a typed attribute value"));
                    }
                    format!(" AND value={}", b.text(v))
                }
            };
            clauses.push(format!(
                "r.address IN (SELECT address FROM attribute_values WHERE {attribute}{pred})"
            ));
        } else if self.val.is_some() {
            return Err(invalid("attribute value requires a name"));
        }
        Ok(clauses.join(" AND "))
    }
}

fn text<'a>(r: &'a Value, k: &str) -> io::Result<&'a str> {
    r[k].as_str()
        .ok_or_else(|| malformed("missing text column"))
}
fn integer(r: &Value, k: &str) -> io::Result<i64> {
    r[k].as_i64()
        .ok_or_else(|| malformed("missing integer column"))
}

fn rank_cursor(q: &Selection, b: &mut Bind) -> io::Result<String> {
    match (q.after_count, q.after_value.as_deref()) {
        (Some(c), Some(v)) => {
            let c = b.number(c);
            let v = b.text(v);
            Ok(format!("WHERE n<{c} OR (n={c} AND ranked.value>{v})"))
        }
        (None, None) => Ok(String::new()),
        _ => Err(invalid("incomplete frequency cursor")),
    }
}

// Keep timestamps/counts exact in JavaScript, and only expose page-sized results.
const SPAN_FIELDS:&str="c.trace_id,c.span_id,c.name,c.parent,c.start_record,c.end_record,
    cast(c.t0 AS VARCHAR) AS start_ns,cast(c.t1 AS VARCHAR) AS end_ns,cast(c.duration_ns AS VARCHAR) AS duration_ns,
    c.starts,c.ends,cast(coalesce(m.n,0) AS VARCHAR) AS matching_records";

impl Recording {
    async fn matched(&self, q: &Selection) -> io::Result<String> {
        let mut b = Bind::default();
        let filter = self.displayed_filter(q, &mut b).await?;
        if b.0.is_empty() && !q.uses_population() {
            return Ok(self.total.to_string());
        }
        let rows = self
            .rows(
                &format!("SELECT count(*) AS n FROM records r WHERE {filter}"),
                b.0,
            )
            .await?;
        Ok(integer(&rows[0], "n")?.to_string())
    }

    pub async fn timeline(&self, q: Selection) -> io::Result<Value> {
        let mut b = Bind::default();
        // Keep all events inside the span, marking just the intersection of
        // the overlay and selection. The span is a viewport, not a predicate.
        let (mut filter, join, hit) = if let Some(span) = &q.event_span {
            let span = b.text(span);
            let selected = self.waterfall_filter(&q, &mut b).await?;
            (
                format!("concat(r.trace_id,'/',r.span_id)={span}"),
                format!(
                    "LEFT JOIN (SELECT r.address FROM records r WHERE {selected}) h ON h.address=r.address"
                ),
                "h.address IS NOT NULL",
            )
        } else {
            (
                self.displayed_filter(&q, &mut b).await?,
                String::new(),
                "false",
            )
        };
        match (&q.after_time, &q.after_address) {
            (Some(t), Some(a)) => {
                let t = b.number(*t);
                let a = b.text(a);
                filter.push_str(&format!(" AND (r.ts>{t} OR (r.ts={t} AND r.address>{a}))"));
            }
            (None, None) => (),
            _ => return Err(invalid("incomplete timeline cursor")),
        }
        let mut rows=self.rows(&format!("SELECT r.part,r.rid,r.address,r.guid,cast(r.ts AS VARCHAR) AS time_ns,
            cast(r.tid AS VARCHAR) AS thread,cast(r.seq AS VARCHAR) AS seq,cast(r.stmt AS VARCHAR) AS stmt,r.logger,r.source_name,
            substr(s.template,1,4096) AS template,length(s.template)>4096 AS template_shortened,s.origin AS statement_origin,{hit} AS overlaid
            FROM records r LEFT JOIN statements s ON r.guid=s.guid AND s.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))
            {join} WHERE {filter} ORDER BY r.ts,r.address LIMIT {}", PAGE+1), b.0).await?;
        let more = rows.len() > PAGE;
        rows.truncate(PAGE);
        self.add_messages(&mut rows).await?;
        if q.event_span.is_some() {
            return Ok(json!({"rows":rows,"more":more}));
        }
        Ok(
            json!({"rows":rows,"more":more,"matched":self.matched(&q).await?,"total":self.total.to_string()}),
        )
    }

    pub(super) async fn add_messages(&self, rows: &mut [Value]) -> io::Result<()> {
        self.format_messages(rows, false).await
    }

    async fn format_messages(&self, rows: &mut [Value], structured: bool) -> io::Result<()> {
        self.format_direct(rows, structured).await?;
        // Resolve just the visible failures. The diagnostic owns the arguments;
        // its slots must not become links or measurements on the end record.
        let mut bind = Bind::default();
        let sources = rows
            .iter()
            .filter(|r| {
                r["template"] == sprintr_prototype::RESULT_END_TEMPLATE
                    && r["message"] == "span ended: err"
            })
            .map(|r| Ok(bind.text(text(r, "address")?)))
            .collect::<io::Result<Vec<_>>>()?;
        if sources.is_empty() {
            return Ok(());
        }
        let mut causes = self.rows(&format!(
            "SELECT DISTINCT x.source,r.part,r.rid,cast(r.stmt AS VARCHAR) AS stmt,
                substr(s.template,1,4096) AS template,length(s.template)>4096 AS template_shortened
             FROM refs x JOIN span_events e ON e.address=x.source AND e.kind='SPAN_END'
             JOIN records r ON r.address=x.target_record
             JOIN statements s ON r.guid=s.guid AND s.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))
             WHERE x.field='context.span.outcome.error' AND s.kind='EXCEPTION' AND x.source IN ({})",
            sources.join(",")
        ),bind.0).await?;
        self.format_direct(&mut causes, false).await?;
        for cause in causes {
            for row in rows.iter_mut().filter(|r| r["address"] == cause["source"]) {
                row["message"] = cause["message"].clone();
                if structured {
                    row["runs"] = json!([]);
                }
            }
        }
        Ok(())
    }

    async fn format_direct(&self, rows: &mut [Value], structured: bool) -> io::Result<()> {
        if !rows.is_empty() {
            let mut bind = Bind::default();
            let mut tests = Vec::new();
            for r in rows.iter() {
                let p = bind.text(text(r, "part")?);
                let id = bind.number(integer(r, "rid")?);
                tests.push(format!("(part={p} AND rid={id})"));
            }
            let args = self
                .rows(
                    &format!(
                        "SELECT part,rid,key,type,length(textval) AS chars,
                CASE WHEN length(textval)<={INLINE_TEXT_CHARS} THEN textval END AS txt,
                coalesce(cast(intval AS VARCHAR),cast(doubleval AS VARCHAR)) AS num,CASE WHEN type=5 THEN sprintr_ref(raw) END AS target
                FROM attrs WHERE ({}) AND starts_with(key,'args.')
                AND try_cast(substr(key,6) AS BIGINT) BETWEEN 0 AND 31 LIMIT {}",
                        tests.join(" OR "),
                        PAGE * 32 + 1
                    ),
                    bind.0,
                )
                .await?;
            if args.len() > PAGE * 32 {
                return Err(malformed("duplicate argument slots"));
            }
            let mut values = BTreeMap::<(String, i64), BTreeMap<usize, Value>>::new();
            for a in args {
                let slot = text(&a, "key")?[5..]
                    .parse()
                    .map_err(|_| malformed("invalid argument slot"))?;
                let id = (text(&a, "part")?.to_owned(), integer(&a, "rid")?);
                if values.entry(id).or_default().insert(slot, a).is_some() {
                    return Err(malformed("duplicate argument slot"));
                }
            }
            let empty = BTreeMap::new();
            for r in rows {
                let args = values
                    .get(&(text(r, "part")?.to_owned(), integer(r, "rid")?))
                    .unwrap_or(&empty);
                let mut runs = Vec::new();
                r["message"] = match r["template"].as_str() {
                    Some(fmt) if r["template_shortened"] == true => {
                        Value::String(format!("{}…", fmt.chars().take(512).collect::<String>()))
                    }
                    Some(fmt) => Value::String(render(fmt, args, structured.then_some(&mut runs))?),
                    None => json!(format!("[statement {} not present]", text(r, "stmt")?)),
                };
                if structured {
                    r["runs"] = Value::Array(runs);
                }
            }
        }
        Ok(())
    }

    pub async fn frequency(&self, q: Selection) -> io::Result<Value> {
        let mut b = Bind::default();
        let facet = q.facet.as_deref().unwrap_or("process");
        // The value scan already enforces name equality. Do not join the
        // potentially very wide value side to records just to rediscover it.
        let filter = if facet == "value" && q.val.is_none() && !q.uses_population() {
            q.record_filter(&mut b)
        } else {
            self.displayed_filter(&q, &mut b).await?
        };
        let (expr, join) = match facet {
            "process" => ("r.guid", ""),
            "attribute" => (
                "concat(CASE WHEN v.slot_owner IS NULL THEN 'name:' ELSE 'slot:' END,v.name)",
                "JOIN attribute_values v ON v.address=r.address",
            ),
            "value" => {
                let scope = if b.0.is_empty() && !q.uses_population() {
                    String::new()
                } else {
                    format!(" AND v.address IN (SELECT r.address FROM records r WHERE {filter})")
                };
                let attribute = q
                    .attribute_filter(&mut b)?
                    .ok_or_else(|| invalid("select an attribute or argument first"))?;
                let search = q
                    .prefix
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| format!(" AND starts_with(v.label,{})", b.text(s)))
                    .unwrap_or_default();
                let seek = rank_cursor(&q, &mut b)?;
                let mut rows=self.rows(&format!("WITH ranked AS (
                    SELECT v.value,v.ty,min(v.label) AS label,min(v.arg_label) AS arg_label,bool_or(v.shortened) AS shortened,count(DISTINCT v.address) AS n
                    FROM attribute_values v WHERE {attribute}{scope}{search} GROUP BY v.value,v.ty)
                    SELECT value,ty,label,arg_label,shortened,cast(n AS VARCHAR) AS records
                    FROM ranked {seek} ORDER BY n DESC,value LIMIT {}",PAGE+1),b.0).await?;
                let more = rows.len() > PAGE;
                rows.truncate(PAGE);
                return Ok(
                    json!({"rows":rows,"more":more,"matched":self.matched(&q).await?,"total":self.total.to_string()}),
                );
            }
            "trace" => ("r.trace_id", ""),
            "span" => ("concat(r.trace_id, '/', r.span_id)", ""),
            "thread" => ("concat(r.guid,':',cast(r.tid AS VARCHAR))", ""),
            "statement" | "callsite" => (
                "concat(r.guid,':',cast(r.stmt AS VARCHAR))",
                "LEFT JOIN statements s ON s.guid=r.guid AND s.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))",
            ),
            "definition" => (
                "concat(r.guid,':',d.field)",
                "JOIN definitions d ON r.address=d.origin",
            ),
            "reference" => (
                "x.target",
                "JOIN (SELECT source,target FROM refs UNION ALL SELECT DISTINCT target_record AS source,target FROM refs) x ON r.address=x.source",
            ),
            _ => return Err(invalid("unknown frequency class")),
        };
        let seek = rank_cursor(&q, &mut b)?;
        let eligible = match facet {
            "callsite" => " AND s.target IS NOT NULL".to_owned(),
            "span" | "trace" => " AND r.trace_id IS NOT NULL AND r.span_id IS NOT NULL".to_owned(),
            "attribute" => match q.statement.as_deref() {
                Some(stmt) => format!(
                    " AND (v.slot_owner IS NULL OR v.slot_owner={})",
                    b.text(stmt)
                ),
                None => " AND v.slot_owner IS NULL".to_owned(),
            },
            _ => String::new(),
        };
        let (extra, columns) = match facet {
            "attribute" => (
                ",min(v.name) AS name,min(v.arg_label) AS label",
                "ranked.name AS value,ranked.value AS cursor,starts_with(ranked.value,'slot:') AS positional,label",
            ),
            "statement" | "callsite" => (
                ",min(coalesce(s.callsite,substr(s.template,1,256))) AS label",
                "value,label",
            ),
            _ => ("", "value"),
        };
        let mut rows=self.rows(&format!("WITH ranked AS (SELECT {expr} AS value{extra},count(DISTINCT r.address) AS n
            FROM records r {join} WHERE {filter}{eligible} GROUP BY {expr}) SELECT {columns},cast(n AS VARCHAR) AS records
            FROM ranked {seek} ORDER BY n DESC,ranked.value LIMIT {}",PAGE+1),b.0).await?;
        let more = rows.len() > PAGE;
        rows.truncate(PAGE);
        Ok(
            json!({"rows":rows,"more":more,"matched":self.matched(&q).await?,"total":self.total.to_string()}),
        )
    }

    pub async fn spans(&self, q: Selection) -> io::Result<Value> {
        let mut b = Bind::default();
        let filter = self.displayed_filter(&q, &mut b).await?;
        let seek = q
            .after_span
            .as_deref()
            .map(|s| format!("WHERE concat(c.trace_id,'/',c.span_id)>{}", b.text(s)))
            .unwrap_or_default();
        let mut rows=self.rows(&format!("WITH matches AS (
            SELECT r.trace_id,r.span_id,count(*) AS n FROM records r WHERE {filter}
            AND r.trace_id IS NOT NULL AND r.span_id IS NOT NULL GROUP BY r.trace_id,r.span_id)
            SELECT {SPAN_FIELDS} FROM chart_spans c JOIN matches m ON c.trace_id=m.trace_id AND c.span_id=m.span_id
            {seek} ORDER BY c.trace_id,c.span_id LIMIT {}",PAGE+1),b.0).await?;
        let more = rows.len() > PAGE;
        rows.truncate(PAGE);
        Ok(
            json!({"rows":rows,"more":more,"matched":self.matched(&q).await?,"total":self.total.to_string()}),
        )
    }

    pub(super) async fn map_bars(
        &self,
        trace: &str,
        q: &Selection,
        window: super::trace_map::Window,
        limit: usize,
    ) -> io::Result<Vec<Value>> {
        let mut b = Bind::default();
        let id = b.text(trace);
        let filter = self.waterfall_filter(q, &mut b).await?;
        let (matches, hit) = if b.0.len() > 1 || q.uses_population() {
            (
                format!(
                    "LEFT JOIN (SELECT DISTINCT r.span_id FROM records r WHERE r.trace_id={id} AND {filter}) m ON m.span_id=p.span_id"
                ),
                "m.span_id IS NOT NULL",
            )
        } else {
            (String::new(), "false")
        };
        let (labels, label) = if let Some(role) = &q.label_role {
            let role = b.text(role);
            (
                format!(
                    "LEFT JOIN chart_labels l ON l.trace_id=p.trace_id AND l.span_id=p.span_id AND l.role={role}"
                ),
                "l.label",
            )
        } else {
            (String::new(), "cast(NULL AS VARCHAR)")
        };
        self.rows(&format!("SELECT span_id,lo,hi,lane,timed,name,parent,start_record,end_record,context_label,matched FROM (
            SELECT p.lane AS ordinal,p.span_id,cast(p.x0 AS VARCHAR) AS lo,cast(p.x1 AS VARCHAR) AS hi,
            cast(p.lane AS VARCHAR) AS lane,p.timed,c.name,c.parent,c.start_record,c.end_record,{label} AS context_label,{hit} AS matched
            FROM (SELECT * FROM chart_positions p WHERE p.trace_id={id} AND {} ORDER BY lane LIMIT {limit}) p
            JOIN chart_spans c ON c.trace_id=p.trace_id AND c.span_id=p.span_id
            {matches} {labels}) bars ORDER BY ordinal",window.predicate()),b.0).await
    }

    pub async fn waterfall(&self, q: Selection) -> io::Result<Value> {
        let trace = super::trace_map::trace_id(q.chart.as_deref().unwrap_or(""))?;
        let world = self.map_extent(trace).await?;
        let window = q.viewport().resolve(world)?;
        let (positions, visible) = match window {
            Some(w) => (
                "JOIN chart_positions p ON c.trace_id=p.trace_id AND c.span_id=p.span_id",
                format!("AND {}", w.predicate()),
            ),
            None => ("", "".into()),
        };
        let mut b = Bind::default();
        let id = b.text(trace);
        let filter = self.waterfall_filter(&q, &mut b).await?;
        let seek = match (q.after_time, q.after_span.as_deref()) {
            (Some(t), Some(s)) => {
                let t = b.number(t);
                let s = b.text(s);
                format!(
                    "AND (coalesce(c.t0,c.t1,9223372036854775807)>{t} OR (coalesce(c.t0,c.t1,9223372036854775807)={t} AND c.span_id>{s}))"
                )
            }
            (None, None) => String::new(),
            _ => return Err(invalid("incomplete waterfall cursor")),
        };
        const CHART_PAGE: usize = 128;
        let roles = self.chart_roles(trace).await?;
        let (label, labels_join) = if let Some(role) = q.label_role.as_deref() {
            let role = b.text(role);
            (
                "l.label",
                format!(
                    "LEFT JOIN chart_labels l ON l.trace_id=c.trace_id AND l.span_id=c.span_id AND l.role={role}"
                ),
            )
        } else {
            ("cast(NULL AS VARCHAR)", String::new())
        };
        let mut rows=self.rows(&format!("WITH matches AS (
            SELECT r.span_id,count(*) AS n FROM records r WHERE r.trace_id={id} AND {filter} GROUP BY r.span_id)
            SELECT {SPAN_FIELDS},{label} AS context_label FROM chart_spans c {positions} LEFT JOIN matches m ON c.span_id=m.span_id {labels_join}
            WHERE c.trace_id={id} {visible} {seek} ORDER BY coalesce(c.t0,c.t1,9223372036854775807),c.span_id
            LIMIT {}",CHART_PAGE+1),b.0).await?;
        let more = rows.len() > CHART_PAGE;
        rows.truncate(CHART_PAGE);
        Ok(
            json!({"rows":rows,"more":more,"extent":world.extent(),"trace":trace,"label_roles":roles,"window":window.unwrap_or(world).json()}),
        )
    }

    pub async fn detail(&self, q: Details) -> io::Result<Value> {
        let addr = q
            .address
            .parse::<GlobalRecordRef>()
            .map_err(|_| invalid("expected a qualified record address"))?
            .to_string();
        let mut rows=self.rows("SELECT r.address,r.part,r.rid,r.guid,cast(r.ts AS VARCHAR) AS time_ns,r.logger,r.source_name,
            cast(r.tid AS VARCHAR) AS thread,cast(r.seq AS VARCHAR) AS seq,cast(r.stmt AS VARCHAR) AS stmt,
            r.trace_id,r.span_id,s.kind,i.start_record,i.end_record,cast(i.duration_ns AS VARCHAR) AS duration_ns,
            s.origin AS statement_origin,s.callsite,substr(s.template,1,4096) AS template,length(s.template)>4096 AS template_shortened
            FROM records r LEFT JOIN statements s ON r.guid=s.guid AND s.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))
            LEFT JOIN span_intervals i ON i.trace_id=r.trace_id AND i.span_id=r.span_id
            WHERE r.address=$1 LIMIT 1",vec![addr.clone().into()]).await?;
        self.add_messages(&mut rows).await?;
        let r = rows.first().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "record not present in this recording",
            )
        })?;
        let mut fields=self.rows(&format!("SELECT key,type,b.name AS binding,b.arg_label,substr(textval,1,16384) AS txt,length(textval)>16384 AS shortened,
            CASE WHEN length(textval)>{INLINE_TEXT_CHARS} THEN length(textval) END AS long_chars,
            coalesce(cast(intval AS VARCHAR),cast(doubleval AS VARCHAR)) AS num, sprintr_json(raw) AS object,
            x.target,x.target_record,coalesce(x.target_name,x.display_name) AS target_name
            FROM attrs LEFT JOIN (SELECT slot,min(name) AS name,min(arg_label) AS arg_label FROM bindings
              WHERE guid=$4 AND field=$5 AND slot IS NOT NULL GROUP BY slot) b ON key=b.slot
            LEFT JOIN named_refs x ON x.source=$6 AND x.field=key
            WHERE part=$1 AND rid=$2 AND key>$3 ORDER BY key LIMIT {}",PAGE+1),
            vec![text(r,"part")?.to_owned().into(),integer(r,"rid")?.into(),q.after.into(),
                text(r,"guid")?.to_owned().into(),format!("defs.log.statement:{}",text(r,"stmt")?).into(),addr.clone().into()]).await?;
        let more = fields.len() > PAGE;
        fields.truncate(PAGE);
        for f in &mut fields {
            if !matches!(f["type"].as_i64(), Some(1 | 2 | 3 | 5))
                || text(f, "key")?.starts_with("defs.")
            {
                continue;
            }
            if let Some(slot) =
                text(f, "key")?.strip_prefix(sprintr_prototype::otap::OTAP_ARG_PREFIX)
            {
                if f["binding"].is_null() || !f["arg_label"].is_null() {
                    f["pivot_slot"] = json!(slot);
                    f["label"] = f["arg_label"].clone();
                } else {
                    f["pivot_name"] = f["binding"].clone();
                    f["label"] = f["binding"].clone();
                }
            } else {
                let key = text(f, "key")?;
                f["pivot_name"] = json!(key.strip_prefix("context.").unwrap_or(key));
            }
        }
        let sources = self
            .rows(
                "SELECT source,field FROM refs WHERE target=$1 ORDER BY source,field LIMIT 17",
                vec![addr.into()],
            )
            .await?;
        Ok(
            json!({"record":r,"fields":fields,"more":more,"backlinks":sources.iter().take(16).collect::<Vec<_>>(),"more_backlinks":sources.len()>16}),
        )
    }
}

fn render(
    template: &str,
    args: &BTreeMap<usize, Value>,
    mut runs: Option<&mut Vec<Value>>,
) -> io::Result<String> {
    let mut out = String::new();
    let mut i = 0;
    for part in format::parse(template).map_err(|e| malformed(&e.to_string()))? {
        let start = out.len();
        let mut run = Value::Null;
        match part {
            Part::Literal(s) => out.push_str(&s),
            Part::Field(field) => {
                if i >= 32 {
                    out.push_str("...");
                    if let Some(runs) = runs {
                        runs.push(json!({"text":"...","shortened":true}));
                    }
                    break;
                }
                let a = args
                    .get(&i)
                    .ok_or_else(|| malformed("missing recorded argument"))?;
                if runs.is_some() {
                    run = json!({"slot":i,"name":field.name,"format":field.format,
                        "type":a["type"],"chars":a["chars"],"target":a["target"],
                        "value":if a["type"]==2 || a["type"]==3 { &a["num"] } else { &a["txt"] }});
                }
                i += 1;
                match (field.spec, integer(a, "type")?) {
                    (Spec::String, 1) => {
                        let chars = integer(a, "chars")?;
                        if chars > INLINE_TEXT_CHARS {
                            write!(out, "[{chars} characters]").expect("String");
                        } else {
                            out.push_str(text(a, "txt")?);
                        }
                    }
                    (Spec::String, 2 | 3) => out.push_str(text(a, "num")?),
                    (Spec::String, 5) => out.push_str(text(a, "target")?),
                    (
                        Spec::Hex {
                            alternate,
                            zero_pad,
                            width,
                        },
                        2,
                    ) => {
                        let n: u64 = text(a, "num")?
                            .parse()
                            .map_err(|_| malformed("invalid unsigned argument"))?;
                        match (alternate, zero_pad) {
                            (true, true) => write!(out, "{n:#0width$x}"),
                            (true, false) => write!(out, "{n:#width$x}"),
                            (false, true) => write!(out, "{n:0width$x}"),
                            (false, false) => write!(out, "{n:width$x}"),
                        }
                        .expect("String")
                    }
                    _ => return Err(malformed("unsupported format or argument type")),
                }
            }
        }
        let shortened = out.len() > 1024;
        if shortened {
            let cut = out.floor_char_boundary(1024);
            out.truncate(cut);
            out.push_str("...");
        }
        if let Some(runs) = runs.as_deref_mut() {
            run["text"] = json!(&out[start..]);
            if shortened {
                run["shortened"] = json!(true);
            }
            runs.push(run);
        }
        if shortened {
            break;
        }
    }
    Ok(out)
}
