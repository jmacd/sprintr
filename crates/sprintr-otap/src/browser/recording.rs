// SPDX-License-Identifier: Apache-2.0

use datafusion::{
    arrow::{
        array::{Array, BinaryArray, StringArray, StringBuilder},
        datatypes::DataType,
    },
    common::{DataFusionError, ScalarValue},
    execution::{memory_pool::FairSpillPool, runtime_env::RuntimeEnvBuilder},
    logical_expr::{ColumnarValue, Volatility, create_udf},
    prelude::{ParquetReadOptions, SessionConfig, SessionContext},
};
use otel_arrow_dfe_pdata::otlp::attributes::cbor::{
    SerializedAttributeScalarValue, SerializedValuePathElement, read_cbor_scalar,
};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
};

mod files;
pub(super) mod query;
pub(super) mod suite;

#[derive(Clone, Copy, PartialEq)]
enum IndexMode {
    Interactive,
    Suite,
    Query,
}

#[derive(Clone, Debug)]
pub(super) struct Input {
    pub name: String,
    pub root: PathBuf,
}

impl FromStr for Input {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (name, path) = value.split_once('=').ok_or("expected NAME=DIRECTORY")?;
        if name.trim().is_empty() || name.chars().any(char::is_control) || path.is_empty() {
            return Err("expected a nonempty source name and directory".into());
        }
        Ok(Self {
            name: name.to_owned(),
            root: path.into(),
        })
    }
}

pub struct Recording {
    ctx: SessionContext,
    pub(super) inputs: Vec<Input>,
    pub(super) symbols: super::symbols::SymbolCache,
    _scratch: tempfile::TempDir,
    pub total: i64,
    pub first_ns: i64,
}

pub(super) struct SelectionTable {
    pub name: String,
    ctx: SessionContext,
    _dir: tempfile::TempDir,
}

impl Drop for SelectionTable {
    fn drop(&mut self) {
        if let Err(error) = self.ctx.deregister_table(&self.name) {
            eprintln!("could not remove selection {}: {error}", self.name);
        }
    }
}

fn err(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

fn private_dir(parent: &Path) -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(parent)
}

impl Recording {
    pub async fn open(root: &Path, scratch: Option<&Path>, budget: usize) -> io::Result<Self> {
        Self::open_inputs(
            vec![Input {
                name: "Recording".into(),
                root: root.to_owned(),
            }],
            scratch,
            budget,
        )
        .await
    }

    pub(super) async fn open_inputs(
        mut inputs: Vec<Input>,
        scratch: Option<&Path>,
        budget: usize,
    ) -> io::Result<Self> {
        if inputs.is_empty() {
            return Err(err("expected at least one recording"));
        }
        let mut names = BTreeSet::new();
        for input in &mut inputs {
            if !names.insert(input.name.clone()) {
                return Err(err(format!("duplicate recording name {:?}", input.name)));
            }
            input.root = input
                .root
                .canonicalize()
                .map_err(|e| err(format!("{}: {e}", input.root.display())))?;
        }
        let mut db = Self::indexed(inputs, scratch, budget, IndexMode::Interactive).await?;
        let stats = db
            .rows(
                "SELECT count(*) AS n,coalesce(min(ts),0) AS first_ns FROM records",
                vec![],
            )
            .await?
            .pop()
            .ok_or_else(|| err("missing recording statistics"))?;
        db.total = stats["n"]
            .as_i64()
            .ok_or_else(|| err("missing recording count"))?;
        db.first_ns = stats["first_ns"]
            .as_i64()
            .ok_or_else(|| err("missing recording origin"))?;
        Ok(db)
    }

    async fn indexed(
        inputs: Vec<Input>,
        scratch: Option<&Path>,
        budget: usize,
        mode: IndexMode,
    ) -> io::Result<Self> {
        let tmp = private_dir(scratch.unwrap_or(&std::env::temp_dir()))?;
        let env = RuntimeEnvBuilder::new()
            .with_memory_pool(Arc::new(FairSpillPool::new(budget)))
            .with_temp_file_path(tmp.path())
            .build_arc()
            .map_err(err)?;
        let mut config = SessionConfig::new()
            .with_target_partitions(if budget <= 32 << 20 { 1 } else { 2 })
            .with_batch_size(1024);
        if mode == IndexMode::Query {
            // Planning a lookup runs its own query. Build one at a time so
            // independent sides of a join don't compete for the same pool.
            config.options_mut().execution.planning_concurrency = 1;
            // A directory-wide join can exceed the pool even with small individual files.
            config.options_mut().optimizer.prefer_hash_join = false;
            // Sorting sparse selections must not pin source pages of unselected strings.
            config
                .options_mut()
                .execution
                .parquet
                .schema_force_view_types = false;
        }
        // The default 10 MiB reservation *per sorter* crowds out the input
        // buffers of a small query pool before the first run can spill.
        config.options_mut().execution.sort_spill_reservation_bytes = (budget / 32).clamp(
            128 << 10,
            if mode == IndexMode::Query {
                512 << 10
            } else {
                8 << 20
            },
        );
        config.options_mut().execution.parquet.max_row_group_size = 8192;
        config
            .options_mut()
            .execution
            .parquet
            .allow_single_file_parallelism = false;
        let ctx = SessionContext::new_with_config_rt(config, env);
        super::span_query::register(&ctx);
        super::pivots::register(&ctx);
        ctx.register_udf(create_udf(
            "sprintr_entity_field",
            vec![DataType::Utf8],
            DataType::Utf8,
            Volatility::Immutable,
            Arc::new(|args| {
                let arrays = ColumnarValue::values_to_arrays(args)?;
                let input = arrays[0]
                    .as_any()
                    .downcast_ref::<StringArray>()
                    .ok_or_else(|| {
                        DataFusionError::Execution("expected a qualified entity reference".into())
                    })?;
                let mut out = StringBuilder::new();
                for value in input {
                    let value = value.ok_or_else(|| {
                        DataFusionError::Execution("missing qualified $ref".into())
                    })?;
                    if value.contains("/defs/") {
                        let entity = value
                            .parse::<sprintr_prototype::GlobalEntityAddress>()
                            .map_err(|e| DataFusionError::Execution(e.to_string()))?;
                        out.append_value(format!("defs.{}", entity.key));
                    } else {
                        value
                            .parse::<sprintr_prototype::GlobalRecordRef>()
                            .map_err(|e| DataFusionError::Execution(e.to_string()))?;
                        out.append_null();
                    }
                }
                Ok(ColumnarValue::Array(Arc::new(out.finish())))
            }),
        ));
        for (name, fields) in [
            ("sprintr_ref", &["$ref"][..]),
            ("sprintr_entity_type", &["type", "entity"]),
            ("sprintr_display_name", &["display.name"]),
            ("sprintr_format", &["msg"]),
            ("sprintr_kind", &["attrs", "log.kind"]),
            ("sprintr_target", &["source", "target"]),
            ("sprintr_level", &["attrs", "log.level"]),
            ("sprintr_source_file", &["source", "file"]),
            ("sprintr_source_line", &["source", "line"]),
            ("sprintr_parent", &["parent.span_id"]),
            ("sprintr_tracestate", &["tracestate"]),
            ("sprintr_relation_kind", &["kind"]),
            ("sprintr_instrument", &["instrument"]),
            ("sprintr_temporality", &["temporality"]),
            ("sprintr_unit", &["unit"]),
        ] {
            let path: Vec<_> = fields
                .iter()
                .map(|&field| SerializedValuePathElement::Key(field.into()))
                .collect();
            ctx.register_udf(create_udf(
                name,
                vec![DataType::Binary],
                DataType::Utf8,
                Volatility::Immutable,
                Arc::new(move |args| {
                    let arrays = ColumnarValue::values_to_arrays(args)?;
                    let input = arrays[0]
                        .as_any()
                        .downcast_ref::<BinaryArray>()
                        .ok_or_else(|| DataFusionError::Execution("expected binary CBOR".into()))?;
                    let mut out = StringBuilder::with_capacity(input.len(), 0);
                    for bytes in input {
                        match bytes
                            .map(|b| read_cbor_scalar(b, &path))
                            .transpose()
                            .map_err(|e| DataFusionError::Execution(e.to_string()))?
                            .flatten()
                        {
                            Some(SerializedAttributeScalarValue::Text(s)) => out.append_value(s),
                            Some(SerializedAttributeScalarValue::Integer(n))
                                if name == "sprintr_source_line" =>
                            {
                                out.append_value(n.to_string())
                            }
                            None => out.append_null(),
                            Some(_) if name == "sprintr_display_name" => out.append_null(),
                            _ => {
                                return Err(DataFusionError::Execution(
                                    "expected text in sprintr CBOR field".into(),
                                ));
                            }
                        }
                    }
                    Ok(ColumnarValue::Array(Arc::new(out.finish())))
                }),
            ));
        }
        ctx.register_udf(create_udf(
            "sprintr_json",
            vec![DataType::Binary],
            DataType::Utf8,
            Volatility::Immutable,
            Arc::new(|args| {
                let arrays = ColumnarValue::values_to_arrays(args)?;
                let input = arrays[0]
                    .as_any()
                    .downcast_ref::<BinaryArray>()
                    .ok_or_else(|| DataFusionError::Execution("expected binary CBOR".into()))?;
                let mut out = StringBuilder::with_capacity(input.len(), 0);
                for bytes in input {
                    if let Some(bytes) = bytes {
                        if bytes.len() > 65536 {
                            out.append_value(format!(
                                "[{} CBOR bytes; preview omitted]",
                                bytes.len()
                            ));
                        } else {
                            let v: Value = serde_cbor::from_slice(bytes)
                                .map_err(|e| DataFusionError::Execution(e.to_string()))?;
                            out.append_value(v.to_string());
                        }
                    } else {
                        out.append_null();
                    }
                }
                Ok(ColumnarValue::Array(Arc::new(out.finish())))
            }),
        ));
        let db = Self {
            ctx,
            inputs,
            symbols: Default::default(),
            _scratch: tmp,
            total: 0,
            first_ns: 0,
        };
        db.index(mode).await?;
        Ok(db)
    }

    async fn ddl(&self, sql: &str) -> io::Result<()> {
        self.ctx
            .sql(sql)
            .await
            .map_err(err)?
            .collect()
            .await
            .map_err(err)?;
        Ok(())
    }

    async fn materialize(&self, name: &str, select: &str) -> io::Result<()> {
        let path = self._scratch.path().join(format!("{name}.parquet"));
        let path = path.to_str().ok_or_else(|| err("non-UTF8 scratch path"))?;
        self.ddl(&format!(
            "COPY ({select}) TO '{}' STORED AS PARQUET",
            path.replace('\'', "''")
        ))
        .await
        .map_err(|e| err(format!("indexing {name}: {e}")))?;
        self.ctx
            .register_parquet(name, path, ParquetReadOptions::default())
            .await
            .map_err(err)
    }

    // Keep only addresses between stages. Inlining the preceding selection at
    // every membership join makes DataFusion expand a deeply nested plan.
    pub(super) async fn selection_table(
        &self,
        sql: &str,
        params: Vec<ScalarValue>,
    ) -> io::Result<SelectionTable> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!("selection_{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let dir = tempfile::tempdir_in(self._scratch.path())?;
        let path = dir
            .path()
            .to_str()
            .ok_or_else(|| err("non-UTF8 selection path"))?;
        let frame = self
            .ctx
            .sql(sql)
            .await
            .map_err(err)?
            .with_param_values(params)
            .map_err(err)?;
        let schema = frame.schema().as_arrow().clone();
        frame
            .write_parquet(path, Default::default(), None)
            .await
            .map_err(err)?;
        self.ctx
            .register_parquet(&name, path, ParquetReadOptions::default().schema(&schema))
            .await
            .map_err(err)?;
        Ok(SelectionTable {
            name,
            ctx: self.ctx.clone(),
            _dir: dir,
        })
    }

    // Namespace the physical partition before any join, including resource and
    // scope attribution. Normalize optional Arrow columns separately per root.
    async fn register_inputs(&self, mode: IndexMode) -> io::Result<()> {
        if mode == IndexMode::Query {
            files::register(&self.ctx, &self.inputs[0].root).await?;
        }
        for table in files::TABLES {
            let mut selects = Vec::new();
            for (i, input) in self.inputs.iter().enumerate() {
                let raw = format!("input_{i}_{table}");
                if mode != IndexMode::Query {
                    let path = input.root.join(table);
                    let opts = ParquetReadOptions::default()
                        .table_partition_cols(vec![("_part_id".into(), DataType::Utf8)]);
                    self.ctx
                        .register_parquet(
                            &raw,
                            path.to_str()
                                .ok_or_else(|| err("non-UTF8 recording path"))?,
                            opts,
                        )
                        .await
                        .map_err(|e| err(format!("{}: {e}", path.display())))?;
                }
                let source = self.ctx.table(&raw).await.map_err(err)?;
                let optional = |name, ty| {
                    if source.schema().has_column_with_unqualified_name(name) {
                        format!("arrow_cast(\"{name}\",'{ty}')")
                    } else {
                        format!("arrow_cast(NULL,'{ty}')")
                    }
                };
                let source_name = if mode == IndexMode::Query {
                    "_source_name".to_owned()
                } else if mode == IndexMode::Suite {
                    // The verified staging tree prefixes each physical part with the manifest GUID.
                    "substr(_part_id,1,32)".to_owned()
                } else {
                    format!("'{}'", input.name.replace('\'', "''"))
                };
                let columns=match table{
                    "logs"=>format!(
                        "{source_name} AS source_name,cast(id AS BIGINT) AS rid,cast(time_unix_nano AS BIGINT) AS ts,
                         cast(get_field(resource,'id') AS BIGINT) AS resource_id,
                         cast(get_field(scope,'id') AS BIGINT) AS scope_id,
                         cast(get_field(scope,'name') AS VARCHAR) AS logger,
                         encode({},'hex') AS trace_id,encode({},'hex') AS span_id,{} AS flags",
                        optional("trace_id","Binary"),optional("span_id","Binary"),optional("flags","Int64")),
                    // OTAP may omit an all-zero numeric column. Only rows carrying
                    // the corresponding AnyValue tag denote a measured zero.
                    "log_attrs"=>format!(
                        "cast(parent_id AS BIGINT) AS rid,cast(key AS VARCHAR) AS key,cast(type AS BIGINT) AS type,
                         {} AS textval,CASE WHEN type=2 THEN coalesce({},0) END AS intval,
                         CASE WHEN type=3 THEN coalesce({},cast(0 AS DOUBLE)) END AS doubleval,{} AS raw",
                        optional("str","Utf8"),optional("int","Int64"),optional("double","Float64"),optional("ser","Binary")),
                    "resource_attrs"=>"cast(parent_id AS BIGINT) AS parent_id,cast(key AS VARCHAR) AS key,cast(str AS VARCHAR) AS guid".into(),
                    "scope_attrs"=>"cast(parent_id AS BIGINT) AS parent_id,cast(key AS VARCHAR) AS key,cast(\"int\" AS BIGINT) AS tid".into(),
                    _=>unreachable!(),
                };
                selects.push(format!("SELECT CASE WHEN _part_id IS NOT NULL THEN concat('{i}:',_part_id) END AS part,
                    {columns} FROM {raw}"));
            }
            let view = if table == "log_attrs" { "attrs" } else { table };
            self.ddl(&format!(
                "CREATE VIEW {view} AS {}",
                selects.join(" UNION ALL ")
            ))
            .await
            .map_err(|e| err(format!("incompatible {table} inputs: {e}")))?;
        }
        Ok(())
    }

    async fn index(&self, mode: IndexMode) -> io::Result<()> {
        self.register_inputs(mode).await?;
        let relation = async |name: &str, sql: &str| match mode {
            IndexMode::Query => self.query_relation(name, sql).await,
            _ => self.materialize(name, sql).await,
        };
        for (table, key, dim) in [
            ("resource_attrs", "log.guid", "resource"),
            ("scope_attrs", "log.thread", "scope"),
        ] {
            let bad = self
                .rows(
                    &format!(
                        "SELECT part FROM (
                SELECT part, parent_id AS id FROM {table} WHERE key='{key}'
                EXCEPT SELECT part, {dim}_id AS id FROM logs) orphan LIMIT 1"
                    ),
                    vec![],
                )
                .await?;
            if !bad.is_empty() {
                return Err(err(format!(
                    "unreferenced {key} in partition {}; cannot trust {dim} attribution (check DFE nested ID remapping)",
                    bad[0]["part"]
                )));
            }
        }
        relation("records", "WITH meta AS (
              SELECT part,rid,MAX(CASE WHEN key='log.record' THEN intval END) AS seq,
                MAX(CASE WHEN key='log.statement' THEN intval END) AS stmt,count(*) AS n
              FROM attrs WHERE key IN ('log.record','log.statement') GROUP BY part,rid
            ), joined AS (
              SELECT l.part,l.rid,l.ts,l.source_name,r.guid,t.tid,l.logger,a.seq,a.stmt,a.n,
                l.trace_id,l.span_id,l.flags
              FROM logs l LEFT JOIN meta a ON (l.part,l.rid)=(a.part,a.rid)
              LEFT JOIN resource_attrs r ON r.part=l.part AND r.parent_id=l.resource_id AND r.key='log.guid'
              LEFT JOIN scope_attrs t ON t.part=l.part AND t.parent_id=l.scope_id AND t.key='log.thread')
            SELECT *,concat('#/log.guid/',guid,'/log.thread/',cast(tid AS VARCHAR),'/log.record/',cast(seq AS VARCHAR)) AS address FROM joined ORDER BY ts,address").await?;
        if !self.rows("SELECT part,rid FROM records WHERE part IS NULL OR rid IS NULL OR ts IS NULL OR guid IS NULL
            OR length(guid)<>32 OR translate(guid,'0123456789abcdef','')<>'' OR guid='00000000000000000000000000000000'
            OR ts<0 OR tid IS NULL OR tid<=0 OR seq IS NULL OR seq<0 OR stmt IS NULL OR stmt<=0 OR n<>2 LIMIT 1",vec![]).await?.is_empty() {
            return Err(err("incomplete or ambiguous sprintr record metadata in Parquet"));
        }
        if !self
            .rows(
                "SELECT address FROM records GROUP BY address HAVING count(*)>1 LIMIT 1",
                vec![],
            )
            .await?
            .is_empty()
        {
            return Err(err(
                "duplicate logical record address in Parquet; refusing ambiguous links",
            ));
        }
        relation("definitions", "SELECT r.guid,a.key AS field,r.address AS origin,
            CASE WHEN NOT starts_with(a.key,'defs.log.') THEN substr(sprintr_display_name(a.raw),1,128) END AS display_name,
            CASE WHEN starts_with(a.key,'defs.log.statement:') THEN sprintr_format(a.raw) END AS template,
            CASE WHEN starts_with(a.key,'defs.log.statement:') THEN sprintr_kind(a.raw) END AS kind,
            CASE WHEN starts_with(a.key,'defs.log.statement:') THEN sprintr_target(a.raw) END AS target,
            CASE WHEN starts_with(a.key,'defs.log.statement:') THEN sprintr_source_file(a.raw) END AS source_file,
            CASE WHEN starts_with(a.key,'defs.log.statement:') THEN sprintr_source_line(a.raw) END AS source_line,
            CASE WHEN starts_with(a.key,'defs.log.statement:') AND sprintr_target(a.raw) IS NOT NULL
              THEN concat(sprintr_level(a.raw),' ',sprintr_target(a.raw),' (',sprintr_source_file(a.raw),':',sprintr_source_line(a.raw),')') END AS callsite
            FROM attrs a JOIN records r ON a.part=r.part AND a.rid=r.rid WHERE starts_with(a.key,'defs.')").await?;
        relation("statements", "SELECT guid,field,min(origin) AS origin,min(template) AS template,min(kind) AS kind,min(target) AS target,min(callsite) AS callsite,
            min(source_file) AS source_file,min(source_line) AS source_line
            FROM definitions WHERE starts_with(field,'defs.log.statement:') GROUP BY guid,field ORDER BY guid,field").await?;
        if !self.rows("SELECT guid,field FROM definitions WHERE starts_with(field,'defs.log.statement:') GROUP BY guid,field
            HAVING count(template)<>count(*) OR min(template)<>max(template) OR count(DISTINCT coalesce(kind,''))>1 LIMIT 1",vec![]).await?.is_empty() {
            return Err(err("invalid or conflicting format for a statement definition"));
        }
        if mode == IndexMode::Interactive
            && self.inputs.len() > 1
            && let Some(bad) = self
                .rows(
                    "SELECT key FROM attrs WHERE starts_with(key,'defs.log.relation:')
                 GROUP BY key HAVING count(DISTINCT sprintr_relation_shape(raw))>1 LIMIT 1",
                    vec![],
                )
                .await?
                .first()
        {
            return Err(err(format!(
                "incompatible recording schemas for {}",
                bad["key"]
            )));
        }
        if (mode != IndexMode::Interactive || self.inputs.len() > 1)
            && let Some(bad) = self.rows(
                "SELECT r.guid,a.key FROM attrs a JOIN records r ON r.part=a.part AND r.rid=a.rid
                 WHERE starts_with(a.key,'defs.log.statement:') OR starts_with(a.key,'defs.log.relation:')
                 GROUP BY r.guid,a.key HAVING count(DISTINCT a.raw)>1 LIMIT 1",vec![]).await?.first()
        {
            return Err(err(format!("conflicting definition {} for execution {}",bad["key"],bad["guid"])));
        }
        // Release sparse source batches before joining and sorting their links.
        // A small live payload can otherwise retain buffers from hundreds of files.
        relation(
            "ref_rows",
            "SELECT *,sprintr_entity_field(target) AS definition FROM (
                SELECT part,rid,key AS field,sprintr_ref(raw) AS target FROM attrs WHERE
                (starts_with(key,'args.') OR starts_with(key,'context.')) AND type=5
            ) targets",
        )
        .await?;
        if mode != IndexMode::Query {
            self.materialize(
                "refs",
                "SELECT r.address AS source,x.field,x.target,x.definition,d.display_name,
                CASE WHEN x.definition IS NULL THEN x.target ELSE d.origin END AS target_record
              FROM ref_rows x JOIN records r ON x.part=r.part AND x.rid=r.rid
              LEFT JOIN definitions d
                ON d.origin=split_part(x.target,'/defs/',1) AND d.field=x.definition
              ORDER BY x.target,r.address",
            )
            .await?;
            self.ctx.deregister_table("ref_rows").map_err(err)?;
            std::fs::remove_file(self._scratch.path().join("ref_rows.parquet"))?;
        }
        relation("span_events", "SELECT r.part,r.rid,r.ts,r.address,r.trace_id,r.span_id,r.flags,s.kind,s.template FROM records r JOIN statements s
            ON r.guid=s.guid AND s.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))
            WHERE s.kind IN ('SPAN_START','SPAN_END')").await?;
        if mode != IndexMode::Query {
            self.validate_spans().await?;
        }
        relation("span_intervals", include_str!("span_intervals.sql")).await?;
        if mode == IndexMode::Query {
            relation("span_starts", include_str!("span_starts.sql")).await?;
        } else {
            self.ddl(concat!(
                "CREATE VIEW span_starts AS ",
                include_str!("span_starts.sql")
            ))
            .await?;
        }
        relation(
            "bindings",
            r#"SELECT DISTINCT guid,field,get_field(b,'name') AS name,
            get_field(b,'slot') AS slot,get_field(b,'literal') AS literal,get_field(b,'arg_label') AS arg_label FROM (
                SELECT r.guid,a.key AS field,unnest(sprintr_bindings(a.raw)) AS b
                FROM attrs a JOIN records r ON a.part=r.part AND a.rid=r.rid
                WHERE starts_with(a.key,'defs.log.statement:')) t"#,
        )
        .await?;
        relation("attr_occurrences", include_str!("attribute_values.sql")).await?;
        let extra = if mode == IndexMode::Query {
            ",sprintr_relation_kind(a.raw) AS relation_kind,sprintr_unit(a.raw) AS unit,
             sprintr_instrument(a.raw) AS instrument,sprintr_temporality(a.raw) AS temporality"
        } else {
            ""
        };
        relation("declarations", &format!(
            "SELECT DISTINCT r.guid,substr(a.key,length('defs.log.relation:')+1) AS name,
                    sprintr_json(a.raw) AS declaration,sprintr_entity_type(a.raw) AS entity_type{extra}
             FROM attrs a JOIN records r ON a.part=r.part AND a.rid=r.rid
             WHERE starts_with(a.key,'defs.log.relation:')")).await?;
        if mode == IndexMode::Query {
            return self.query_views().await;
        }
        self.index_browser(mode).await
    }

    async fn validate_spans(&self) -> io::Result<()> {
        if !self.rows("SELECT address FROM span_events WHERE trace_id IS NULL OR length(trace_id)<>32 OR trace_id=repeat('0',32)
               OR span_id IS NULL OR length(span_id)<>16 OR span_id=repeat('0',16) LIMIT 1", vec![]).await?.is_empty() {
            return Err(err("span lifecycle record has missing or invalid native IDs"));
        }
        if !self
            .rows(
                r#"SELECT s.address FROM span_events s LEFT ANTI JOIN attrs d
              ON d.part=s.part AND d.rid=s.rid AND starts_with(d.key,'defs.span:')
              AND d.key=concat('defs.span:[["',s.trace_id,'"],["',s.span_id,'"]]')
              WHERE s.kind='SPAN_START' LIMIT 1"#,
                vec![],
            )
            .await?
            .is_empty()
        {
            return Err(err(
                "native span start IDs do not match its recorded entity definition",
            ));
        }
        Ok(())
    }

    async fn index_browser(&self, mode: IndexMode) -> io::Result<()> {
        // A bare exception, like a bare record, can occupy an unbound slot.
        if let Some(bad) = self.rows(
            "SELECT x.source,x.field FROM refs x JOIN records r ON r.address=x.source
             LEFT JOIN bindings b ON b.guid=r.guid AND b.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))
                 AND b.slot=x.field AND b.arg_label IS NULL
             LEFT JOIN declarations d ON d.guid=r.guid AND d.name=b.name
             WHERE starts_with(x.field,'args.') AND (
                 (x.definition IS NOT NULL AND NOT (b.name IS NULL AND starts_with(x.definition,'defs.exception:'))
                     AND (d.entity_type IS NULL OR d.entity_type='log.record'
                     OR d.entity_type<>split_part(substr(x.definition,6),':',1)))
                 OR (x.definition IS NULL AND d.name IS NOT NULL AND
                     (d.entity_type IS NULL OR d.entity_type<>'log.record')))
             LIMIT 1",vec![]).await?.first() {
            return Err(err(format!("reference at {} {} does not match its declared role",
                bad["source"],bad["field"])));
        }
        if mode == IndexMode::Suite {
            // Keep exact long values for comparisons across independently indexed groups.
            self.materialize("attribute_values", "SELECT address,name,slot_owner,arg_label,field,ty,
                concat(CASE ty WHEN 1 THEN 's:' WHEN 2 THEN 'i:' WHEN 3 THEN 'f:' ELSE 'r:' END,val) AS value,
                substr(val,1,128) AS label,length(val)>128 AS shortened FROM attr_occurrences").await?;
        } else {
            self.materialize("span_attributes", include_str!("span_attributes.sql"))
                .await?;
            // Assign equal long values a single exact token in a spillable sort.
            // Interactive aggregates need only the short token, never the bulk text.
            self.materialize("attribute_values", "SELECT address,name,slot_owner,arg_label,field,ty,
            concat(CASE ty WHEN 1 THEN 's:' WHEN 2 THEN 'i:' WHEN 3 THEN 'f:' ELSE 'r:' END,val) AS value,
            substr(val,1,128) AS label,length(val)>128 AS shortened
            FROM attr_occurrences WHERE length(val)<=256
            UNION ALL
            SELECT address,name,slot_owner,arg_label,field,ty,concat('at:',min(occurrence) OVER (PARTITION BY slot_owner,name,ty,val)) AS value,
            substr(val,1,128) AS label,true AS shortened FROM attr_occurrences WHERE length(val)>256").await?;
        }
        self.ctx.deregister_table("attr_occurrences").map_err(err)?;
        std::fs::remove_file(self._scratch.path().join("attr_occurrences.parquet"))?;
        self.ddl(include_str!("otel_spans.sql")).await?;
        // Keep only small display columns. Field values and CBOR payloads stay
        // in the source files; waterfall queries never transfer a whole recording.
        self.materialize("chart_endpoints", "SELECT encode(arrow_cast(s.trace_id,'Binary'),'hex') AS trace_id,
                encode(arrow_cast(s.span_id,'Binary'),'hex') AS span_id,
                encode(arrow_cast(s.parent_span_id,'Binary'),'hex') AS parent,
                substr(s.name,1,512) AS name,s.start_time_unix_nano AS t0,s.end_time_unix_nano AS t1,
                s.duration_ns,s.start_record,s.end_record,s.starts,s.ends FROM otel_spans s").await?;
        if mode == IndexMode::Suite {
            return Ok(());
        }
        self.materialize(
            "global_types",
            "WITH declarations AS (
                SELECT DISTINCT r.guid,concat(substr(a.key,length('defs.log.relation:')+1),':',encode(a.raw,'hex')) AS declaration
                FROM attrs a JOIN records r ON r.part=a.part AND r.rid=a.rid
                WHERE starts_with(a.key,'defs.log.relation:')
            ), schemas AS (
                SELECT guid,array_agg(arrow_cast(declaration,'Utf8')) AS entries FROM declarations GROUP BY guid
            )
            SELECT guid,unnest(sprintr_global_types(entries)) AS name FROM schemas",
        ).await?;
        self.ddl(include_str!("canvas_entities.sql")).await?;
        self.ddl("CREATE VIEW chart_spans AS SELECT * FROM chart_endpoints UNION ALL
            SELECT DISTINCT r.trace_id,r.span_id,NULL,NULL,NULL,NULL,NULL,NULL,NULL,0 AS starts,0 AS ends
            FROM records r LEFT ANTI JOIN span_intervals i ON i.trace_id=r.trace_id AND i.span_id=r.span_id
            WHERE r.trace_id IS NOT NULL AND r.span_id IS NOT NULL").await?;
        self.materialize("chart_positions", include_str!("chart_positions.sql"))
            .await?;
        // A start record can define more than one entity. Only its actual span
        // definition can supply that span's name as the label for a role.
        self.ddl(
            r#"CREATE VIEW named_refs AS SELECT x.*,t.name AS target_name FROM refs x
            LEFT JOIN chart_endpoints t ON t.start_record=x.target_record AND
            (x.definition IS NULL OR x.definition=concat('defs.span:[["',t.trace_id,'"],["',t.span_id,'"]]'))"#,
        )
        .await?;
        self.materialize(
            "chart_labels",
            "SELECT s.trace_id,s.span_id,substr(x.field,9) AS role,x.target_name AS label
            FROM chart_endpoints s JOIN named_refs x ON x.source=s.start_record
            WHERE starts_with(x.field,'context.') AND x.target_name IS NOT NULL",
        )
        .await?;
        self.materialize("graph_stack_ids","SELECT guid,raw,first_seen,cast(row_number() OVER (PARTITION BY guid ORDER BY encode(raw,'hex') ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS BIGINT) AS id
            FROM (SELECT r.guid,a.raw,min(r.ts) AS first_seen FROM attrs a JOIN records r ON a.part=r.part AND a.rid=r.rid
                WHERE a.key='log.stack' GROUP BY r.guid,a.raw)").await?;
        self.materialize("graph_events","SELECT r.part,r.rid,r.trace_id,r.span_id,r.address,r.ts,r.guid,r.tid,r.seq,r.stmt,s.id AS stack_id
            FROM records r LEFT JOIN attrs a ON a.part=r.part AND a.rid=r.rid AND a.key='log.stack'
            LEFT JOIN graph_stack_ids s ON s.guid=r.guid AND s.raw=a.raw WHERE r.trace_id IS NOT NULL").await?;
        Ok(())
    }

    pub async fn export_spans(&self, out: &Path) -> io::Result<()> {
        if out.try_exists()? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                out.display().to_string(),
            ));
        }
        let parent = out
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let stage = tempfile::tempdir_in(parent)?;
        let path = stage.path().join("spans.parquet");
        let dest = path
            .to_str()
            .ok_or_else(|| err("non-UTF8 output path"))?
            .replace('\'', "''");
        self.ddl(&format!(
            "COPY (SELECT * FROM otel_spans) TO '{dest}' STORED AS PARQUET"
        ))
        .await
        .map_err(|e| err(format!("exporting derived spans: {e}")))?;
        // Publish the closed file without clobbering a concurrent export.
        std::fs::hard_link(path, out)
    }

    /// Callers supply fixed SQL with bound values and an explicit page limit.
    pub async fn rows(&self, sql: &str, params: Vec<ScalarValue>) -> io::Result<Vec<Value>> {
        let df = self
            .ctx
            .sql(sql)
            .await
            .map_err(err)?
            .with_param_values(params)
            .map_err(err)?;
        let batches = df.collect().await.map_err(err)?;
        let mut writer = arrow_json::ArrayWriter::new(Vec::new());
        for b in &batches {
            writer.write(b).map_err(err)?;
        }
        writer.finish().map_err(err)?;
        serde_json::from_slice(&writer.into_inner()).map_err(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[cfg(feature = "recording")]
    use sprintr_otap::{
        Logger,
        recording::{create_tables, parquet_sink},
    };

    #[cfg(feature = "recording")]
    #[tokio::test]
    async fn span_status_comes_only_from_the_returned_result() {
        use sprintr_prototype::{Reason, info, reason, span};

        let dir = tempfile::tempdir().unwrap();
        create_tables(dir.path()).unwrap();
        let budget = 65536usize.try_into().unwrap();
        let sink = parquet_sink(
            dir.path(),
            17u128.try_into().unwrap(),
            "returns".into(),
            2u16.try_into().unwrap(),
            budget,
        )
        .unwrap();
        let mut logger = Logger::new(sink, budget);
        logger.start().unwrap();
        logger.with_default(|| {
            let success = span!("success").enter();
            let handled = reason!("retried");
            info!("retrying {handled}");
            success.finish(Ok::<_, Reason>(())).unwrap();
            let failure = span!("failure").enter();
            failure.finish(Err::<(), _>(reason!("failed"))).unwrap_err();
            drop(span!("unspecified"));
        });
        logger.flush().unwrap();
        drop(logger);
        let db = Recording::open(dir.path(), None, 128 << 20).await.unwrap();
        let rows = db
            .rows(
                "SELECT s.name, s.outcome, s.status_code, x.target_record AS cause
            FROM otel_spans s LEFT JOIN refs x ON x.source=s.end_record
            AND x.field='context.span.outcome.error' ORDER BY s.name",
                vec![],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["outcome"], "err");
        assert_eq!(rows[0]["status_code"], 2);
        assert!(rows[0]["cause"].is_string());
        assert_eq!(rows[1]["outcome"], "ok");
        assert_eq!(rows[1]["status_code"], 0);
        assert!(rows[1]["cause"].is_null());
        assert!(rows[2]["outcome"].is_null());
        assert_eq!(rows[2]["status_code"], 0);
    }

    #[cfg(feature = "recording")]
    #[tokio::test]
    async fn published_provider_has_one_definition_and_exact_cross_thread_links() {
        use sprintr_prototype::{attributes, entities, info, span};
        entities! {
            /// Table in the native publication fixture
            #[anonymous]
            fixture_table = "test.table";
        }
        attributes! {
            /// Actual table used by the operation
            uses: entity(fixture_table) = "test.uses_table";
            /// Number of rows read
            row_count: u64 = "test.rows";
        }
        let dir = tempfile::tempdir().unwrap();
        create_tables(dir.path()).unwrap();
        let guid = 17u128.try_into().unwrap();
        let budget = 65536usize.try_into().unwrap();
        let sink = parquet_sink(
            dir.path(),
            guid,
            "table".into(),
            1u16.try_into().unwrap(),
            budget,
        )
        .unwrap();
        let mut logger = Logger::new(sink, budget);
        logger.start().unwrap();
        let (target, role) = logger.with_default(|| {
            let target = fixture_table
                .publish(guid, json!({"columns":["temp"]}))
                .unwrap();
            let role = uses.context(&target).unwrap();
            role.in_scope(|| info!("registered source"));
            (target, role)
        });
        std::thread::spawn(move || {
            logger.with_default(|| {
                span!("scan").in_scope(|| {
                    role.in_scope(|| info!("read {} rows", row_count = 17_u64));
                    info!("read {} rows", row_count = 99_u64);
                });
            });
            logger.flush().unwrap();
        })
        .join()
        .unwrap();
        let db = Recording::open(dir.path(), None, 128 << 20).await.unwrap();
        let rows=db.rows("SELECT d.origin,sprintr_json(a.raw) AS body FROM definitions d
            JOIN records r ON r.address=d.origin JOIN attrs a ON a.part=r.part AND a.rid=r.rid AND a.key=d.field WHERE d.field=$1",
            vec![format!("defs.{}",target.key).into()]).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["body"], r#"{"columns":["temp"]}"#);
        let origins=db.rows("SELECT DISTINCT r.tid,x.target_record FROM refs x JOIN records r ON r.address=x.source
            WHERE field='context.test.uses_table' AND target=$1",vec![target.to_string().into()]).await.unwrap();
        assert_eq!(origins.len(), 2);
        assert!(
            origins
                .iter()
                .all(|r| r["target_record"] == target.origin.to_string())
        );
        let trace = db
            .rows("SELECT trace_id FROM chart_endpoints", vec![])
            .await
            .unwrap();
        let data = db
            .entity_graph(
                serde_json::from_value(json!({
                    "chart":trace[0]["trace_id"],"layer":"measurements","target":target.to_string()
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(data["rows"].as_array().unwrap().len(), 1);
        assert_eq!(data["rows"][0]["field"], "test.rows");
        assert_eq!(data["rows"][0]["number"], "17");
    }

    #[cfg(feature = "recording")]
    #[tokio::test]
    async fn interleaved_tasks_link_only_to_their_own_published_definition() {
        use sprintr_prototype::{GlobalEntityRef, Instrument, attributes, info, span};
        use std::{
            future::poll_fn,
            task::{Context, Poll, Waker},
        };

        attributes! {
            /// Work that submitted this task
            requester: entity(sprintr_prototype::schema::span) = "test.requested_by";
            /// Argument tokens recorded on the requester
            test_args: [String] = "test.command_args";
        }
        let dir = tempfile::tempdir().unwrap();
        create_tables(dir.path()).unwrap();
        let guid = 17u128.try_into().unwrap();
        let sink = parquet_sink(
            dir.path(),
            guid,
            "worker".into(),
            2u16.try_into().unwrap(),
            (1usize << 20).try_into().unwrap(),
        )
        .unwrap();
        let mut logger = Logger::new(sink, (64usize << 10).try_into().unwrap());
        logger.start().unwrap();
        let make = |n: u32| {
            let request = span!(
                attributes = [test_args.bind(&["lookup".into(), format!("input {n}")])],
                "lookup {n:x}"
            );
            let reference = request.export(guid).unwrap();
            let task = request.in_scope(|| {
                requester
                    .context(&reference)
                    .unwrap()
                    .in_scope(|| span!("work"))
            });
            let id = format!("{:016x}", task.reference().unwrap().span_id());
            let future = poll_fn(|_| {
                info!("polled");
                Poll::<()>::Pending
            })
            .instrument(task);
            (reference, id, Box::pin(future))
        };
        let ((a, id_a, mut first), (b, id_b, mut second)) =
            logger.with_default(|| (make(1), make(2)));
        let wrong = GlobalEntityRef::new(a.origin, b.key.clone());
        let missing = wrong.to_string();
        std::thread::spawn(move || {
            logger.with_default(|| {
                let mut cx = Context::from_waker(Waker::noop());
                assert!(first.as_mut().poll(&mut cx).is_pending());
                assert!(second.as_mut().poll(&mut cx).is_pending());
                drop(first);
                info!("outside both tasks");
                drop(second);
                requester
                    .context(&wrong)
                    .unwrap()
                    .in_scope(|| info!("unresolved definition"));
            });
            logger.flush().unwrap();
        })
        .join()
        .unwrap();

        let db = Recording::open(dir.path(), None, 128 << 20).await.unwrap();
        let links = db
            .rows(
                "SELECT r.span_id,x.target,x.target_record,count(*) AS n FROM refs x JOIN records r
                 ON r.address=x.source GROUP BY r.span_id,x.target,x.target_record",
                vec![],
            )
            .await
            .unwrap();
        assert_eq!(links.len(), 3);
        for (n, (reference, id)) in [(a, id_a), (b, id_b)].into_iter().enumerate() {
            let row = links
                .iter()
                .find(|r| r["target"] == reference.to_string())
                .unwrap();
            assert_eq!(row["target_record"], reference.origin.to_string());
            assert_eq!(row["span_id"], id);
            assert_eq!(row["n"], 3); // Start on submitter, poll and cancellation on worker.
            let trace = db
                .rows(
                    "SELECT trace_id FROM chart_endpoints WHERE start_record=$1",
                    vec![reference.origin.to_string().into()],
                )
                .await
                .unwrap();
            let chart = &trace[0]["trace_id"];
            let facts =
                |layer: &str| serde_json::from_value(json!({"chart":chart,"layer":layer})).unwrap();
            let definitions = db.entity_graph(facts("definitions")).await.unwrap();
            let published = definitions["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| {
                    r["field"] == format!("defs.{}", reference.key)
                        && r["address"] == reference.origin.to_string()
                })
                .unwrap();
            let events = db.entity_graph(facts("events")).await.unwrap();
            let origin = events["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["address"] == reference.origin.to_string())
                .unwrap();
            assert_eq!(published["time_ns"], origin["time_ns"]);
            let stacks = db.entity_graph(facts("stacks")).await.unwrap();
            for event in events["rows"].as_array().unwrap() {
                let stack = stacks["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["guid"] == event["guid"] && r["stack"] == event["stack"])
                    .unwrap();
                assert!(
                    stack["time_ns"].as_str().unwrap().parse::<i64>().unwrap()
                        <= event["time_ns"].as_str().unwrap().parse::<i64>().unwrap()
                );
            }
            let waterfall = db
                .waterfall(
                    serde_json::from_value(json!({"chart":chart,"label_role":"test.requested_by"}))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(waterfall["extent"]["spans"], "2");
            let bars = waterfall["rows"].as_array().unwrap();
            assert_eq!(bars.len(), 2);
            let worker = bars.iter().find(|r| r["span_id"] == id).unwrap();
            assert_eq!(worker["name"], "work");
            let parent = worker["parent"].as_str().unwrap();
            let scoped = db
                .entity_graph(
                    serde_json::from_value(json!({
                        "chart":chart,"layer":"span-attributes","spans":format!("{parent},{id}")
                    }))
                    .unwrap(),
                )
                .await
                .unwrap();
            let args: Vec<_> = scoped["rows"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["name"] == "test.command_args")
                .collect();
            assert_eq!(args.len(), 1);
            assert_eq!(args[0]["span_id"], parent);
            assert_eq!(args[0]["type"], "[string]");
            assert_eq!(
                args[0]["value"],
                json!(["lookup", format!("input {}", n + 1)]).to_string()
            );
            assert_eq!(worker["context_label"], format!("lookup {}", n + 1));
            let start = &worker["start_record"];
            let capture = db
                .record_stack(
                    serde_json::from_value(json!({"chart":chart,"address":start})).unwrap(),
                )
                .await
                .unwrap();
            let event = events["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["address"] == *start)
                .unwrap();
            let callers = stacks["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["guid"] == event["guid"] && r["stack"] == event["stack"])
                .unwrap();
            assert_eq!(capture["span_id"], id);
            assert_eq!(capture["frames"], callers["frames"]);
            assert_eq!(capture["source"]["file"], file!());
            assert!(capture["source"]["line"].as_u64().unwrap() > 0);
            assert!(
                bars.iter()
                    .find(|r| r["start_record"] == reference.origin.to_string())
                    .unwrap()["context_label"]
                    .is_null()
            );
        }
        let unresolved = links.iter().find(|r| r["target"] == missing).unwrap();
        assert!(unresolved["target_record"].is_null());
        assert_eq!(unresolved["n"], 1);
    }

    #[tokio::test]
    async fn dense_trace_preserves_crossing_spans_and_off_page_selection() {
        let db = Recording {
            ctx: SessionContext::new(),
            inputs: vec![],
            symbols: Default::default(),
            _scratch: tempfile::tempdir().unwrap(),
            total: 0,
            first_ns: 0,
        };
        let trace = "abababababababababababababababab";
        let span = "0000000000001025";
        db.ddl(&format!(
            "CREATE VIEW chart_positions AS SELECT '{trace}' AS trace_id,
            lpad(cast(value AS VARCHAR),16,'0') AS span_id,value AS x0,cast(2000 AS BIGINT) AS x1,
            value AS lane,true AS timed,value AS first_seen,cast(2000 AS BIGINT) AS last_seen
            FROM range(1026)"
        ))
        .await
        .unwrap();
        db.ddl("CREATE VIEW chart_spans AS SELECT trace_id,span_id,'work' AS name,
            CASE WHEN lane>1 THEN '0000000000000001' END AS parent,
            cast(NULL AS VARCHAR) AS start_record,cast(NULL AS VARCHAR) AS end_record FROM chart_positions").await.unwrap();
        let map = |params| db.trace_map(serde_json::from_value(params).unwrap());
        let full = map(json!({"chart":trace,"pick":span})).await.unwrap();
        assert_eq!(full["picked"]["lane"], "1025");
        let bands = full["geometry"]["density"].as_array().unwrap();
        assert_eq!(bands.len(), 48);
        let page = map(json!({"chart":trace,"regional":true})).await.unwrap();
        assert_eq!(page["geometry"]["more"], true);
        assert_eq!(page["geometry"]["bars"].as_array().unwrap().len(), 1024);
        let tail = map(json!({"chart":trace,"regional":true,"x0":0,"x1":2000,"y0":1024,"y1":1026}))
            .await
            .unwrap();
        assert_eq!(tail["geometry"]["more"], false);
        assert_eq!(tail["geometry"]["bars"][1]["span_id"], span);
        assert_eq!(tail["geometry"]["bars"][1]["parent"], "0000000000000001");
        // Every span runs across the final column, including the selected one.
        assert_eq!(
            bands.iter().map(|b| b[127].as_i64().unwrap()).sum::<i64>(),
            1026
        );
        let zoom = map(json!({"chart":trace,"pick":span,"x0":1500,"x1":1700,"y0":1020,"y1":1026}))
            .await
            .unwrap();
        let bars = zoom["geometry"]["bars"].as_array().unwrap();
        assert_eq!(bars.len(), 6);
        assert_eq!(bars[5]["span_id"], span);
        assert_eq!(bars[0]["name"], "work");
        assert_eq!(bars[0]["matched"], false);
        db.ddl(&format!("CREATE VIEW records AS SELECT '{trace}' AS trace_id,'{span}' AS span_id,'worker' AS guid")).await.unwrap();
        let selected =
            map(json!({"chart":trace,"guid":"worker","x0":1500,"x1":1700,"y0":1020,"y1":1026}))
                .await
                .unwrap();
        let selected = selected["geometry"]["bars"].as_array().unwrap();
        assert_eq!(selected.len(), 6);
        assert_eq!(selected.iter().filter(|b| b["matched"] == true).count(), 1);
        assert_eq!(selected[5]["matched"], true);
        assert!(map(json!({"chart":trace,"x1":1700})).await.is_err());
    }

    #[tokio::test]
    async fn positional_frequency_requires_the_owning_statement() {
        let db = Recording {
            ctx: SessionContext::new(),
            inputs: vec![],
            symbols: Default::default(),
            _scratch: tempfile::tempdir().unwrap(),
            total: 3,
            first_ns: 0,
        };
        db.ddl(
            "CREATE VIEW records AS SELECT * FROM (VALUES
            ('a','exec1',1),('b','exec1',2),('c','exec2',1)) t(address,guid,stmt)",
        )
        .await
        .unwrap();
        db.ddl(
            "CREATE VIEW attribute_values AS SELECT * FROM (VALUES
            ('a','args.0','exec1:1','shard',2,'i:7','7',false),
            ('b','args.0','exec1:2','attempt',2,'i:7','7',false),
            ('c','args.0','exec2:1','count',2,'i:7','7',false),
            ('a','peer.name',NULL,NULL,1,'s:srv','srv',false),
            ('b','peer.name',NULL,NULL,1,'s:srv','srv',false)
            ) t(address,name,slot_owner,arg_label,ty,value,label,shortened)",
        )
        .await
        .unwrap();
        let freq = |q| db.frequency(serde_json::from_value(q).unwrap());
        let global = freq(json!({"facet":"attribute"})).await.unwrap();
        assert_eq!(global["rows"].as_array().unwrap().len(), 1);
        assert_eq!(global["rows"][0]["value"], "peer.name");
        assert_eq!(global["rows"][0]["records"], "2");
        assert!(freq(json!({"facet":"value","slot":0})).await.is_err());
        let scoped = freq(json!({"facet":"value","statement":"exec1:1","slot":0}))
            .await
            .unwrap();
        assert_eq!(scoped["rows"][0]["records"], "1");
        assert_eq!(scoped["rows"][0]["arg_label"], "shard");
    }
}
