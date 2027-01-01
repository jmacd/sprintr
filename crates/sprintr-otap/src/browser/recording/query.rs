// SPDX-License-Identifier: Apache-2.0

use super::{IndexMode, Input, Recording, err};
use async_trait::async_trait;
use datafusion::{
    arrow::datatypes::SchemaRef,
    catalog::Session,
    common::tree_node::TreeNodeRecursion,
    dataframe::DataFrame,
    datasource::{TableProvider, TableType},
    execution::context::SQLOptions,
    logical_expr::{Expr, LogicalPlan},
    physical_plan::ExecutionPlan,
    prelude::{ParquetReadOptions, SessionContext},
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::OnceCell;

// A lookup is shared by all references in a plan and by later shell queries.
// Never cache the caller's filters: a selected row can refer to earlier data.
#[derive(Debug)]
struct Lookup {
    plan: LogicalPlan,
    scratch: PathBuf,
    table: OnceCell<(tempfile::TempDir, Arc<dyn TableProvider>)>,
}

#[async_trait]
impl TableProvider for Lookup {
    fn schema(&self) -> SchemaRef {
        self.plan.schema().inner().clone()
    }

    fn table_type(&self) -> TableType {
        TableType::View
    }

    async fn scan(
        &self,
        state: &dyn Session,
        projection: Option<&Vec<usize>>,
        filters: &[Expr],
        limit: Option<usize>,
    ) -> datafusion::error::Result<Arc<dyn ExecutionPlan>> {
        let (_, table) = self
            .table
            .get_or_try_init(|| async {
                let ctx = SessionContext::new_with_config_rt(
                    state.config().clone(),
                    state.runtime_env().clone(),
                );
                let dir = tempfile::tempdir_in(&self.scratch)?;
                let path = dir
                    .path()
                    .to_str()
                    .ok_or_else(|| err("non-UTF8 scratch path"))?;
                DataFrame::new(ctx.state(), self.plan.clone())
                    .write_parquet(path, Default::default(), None)
                    .await?;
                let schema = self.schema();
                let table = ctx
                    .read_parquet(path, ParquetReadOptions::default().schema(&schema))
                    .await?
                    .into_view();
                Ok::<_, datafusion::error::DataFusionError>((dir, table))
            })
            .await?;
        table.scan(state, projection, filters, limit).await
    }
}

pub(crate) struct Snapshot {
    session: SessionContext,
    recording: Recording,
    checked_spans: OnceCell<()>,
}

impl Snapshot {
    pub async fn open(root: &Path, scratch: Option<&Path>, budget: usize) -> io::Result<Self> {
        let root = root
            .canonicalize()
            .map_err(|e| err(format!("{}: {e}", root.display())))?;
        let scratch = scratch
            .map_or_else(std::env::temp_dir, Path::to_path_buf)
            .canonicalize()?;
        if scratch.starts_with(&root) {
            return Err(err("keep SQL scratch space outside the input directory"));
        }
        let input = Input {
            name: "directory".into(),
            root,
        };
        let db = Recording::indexed(vec![input], Some(&scratch), budget, IndexMode::Query).await?;

        // Only expose the logical model. The views retain the physical
        // sources and decoding expressions from the reader's private catalog.
        let config = db.ctx.copied_config().with_information_schema(true);
        let session = SessionContext::new_with_config_rt(config, db.ctx.runtime_env().clone());
        for (table, select) in [
            (
                "streams",
                "SELECT guid, count(DISTINCT tid) AS threads, count(*) AS records,
                 min(ts) AS first_ns, max(ts) AS last_ns FROM records GROUP BY guid",
            ),
            (
                "threads",
                "SELECT guid, tid, count(*) AS records, min(seq) AS first_seq,
                 max(seq) AS last_seq, min(ts) AS first_ns, max(ts) AS last_ns
                 FROM records GROUP BY guid,tid",
            ),
            (
                "statements",
                "SELECT guid, cast(split_part(field,':',2) AS BIGINT) AS stmt,
                 origin,template,kind,source_file,source_line FROM statements",
            ),
            ("events", "SELECT * FROM event_facts"),
            ("fields", "SELECT * FROM field_facts"),
            (
                "measurements",
                "SELECT * FROM field_facts WHERE relation_kind='metric' AND starts_with(slot,'args.')",
            ),
            (
                "entities",
                "SELECT guid,origin,substr(field,6) AS entity_key,display_name
                 FROM definitions WHERE NOT starts_with(field,'defs.log.')",
            ),
            ("links", "SELECT * FROM link_facts"),
            (
                "exceptions",
                "SELECT e.*,d.field AS definition,sprintr_ref(c.raw) AS cause
                 FROM event_facts e LEFT JOIN definitions d
                   ON d.origin=e.address AND starts_with(d.field,'defs.exception:')
                 LEFT JOIN exception_causes c ON c.address=e.address
                 WHERE e.kind='EXCEPTION'",
            ),
            (
                "spans",
                "SELECT encode(arrow_cast(trace_id,'Binary'),'hex') AS trace_id,
                 encode(arrow_cast(span_id,'Binary'),'hex') AS span_id,
                 encode(arrow_cast(parent_span_id,'Binary'),'hex') AS parent_span_id,
                 name,starts,ends,start_time_unix_nano AS start_ns,end_time_unix_nano AS end_ns,
                 duration_ns,start_record,end_record,outcome,status_code FROM otel_spans",
            ),
        ] {
            let view = db.ctx.sql(select).await.map_err(err)?.into_view();
            session.register_table(table, view).map_err(err)?;
        }
        Ok(Self {
            session,
            recording: db,
            checked_spans: OnceCell::new(),
        })
    }

    pub async fn query(&self, sql: &str) -> io::Result<DataFrame> {
        let options = SQLOptions::new()
            .with_allow_ddl(false)
            .with_allow_dml(false)
            .with_allow_statements(false);
        let frame = self
            .session
            .sql_with_options(sql, options)
            .await
            .map_err(err)?;
        // Validate native endpoints once, only when a query uses the span projection.
        let mut spans = false;
        frame
            .logical_plan()
            .apply_with_subqueries(|node| {
                if let LogicalPlan::TableScan(scan) = node
                    && scan.table_name.table() == "spans"
                {
                    spans = true;
                    return Ok(TreeNodeRecursion::Stop);
                }
                Ok(TreeNodeRecursion::Continue)
            })
            .map_err(err)?;
        if spans {
            self.checked_spans
                .get_or_try_init(|| self.recording.validate_spans())
                .await?;
        }
        Ok(frame)
    }
}

impl Recording {
    pub(super) async fn query_relation(&self, name: &str, sql: &str) -> io::Result<()> {
        let frame = self.ctx.sql(sql).await.map_err(err)?;
        let table: Arc<dyn TableProvider> = match name {
            "records" | "statements" | "bindings" | "declarations" | "span_events"
            | "span_intervals" | "span_starts" | "attribute_values" => Arc::new(Lookup {
                plan: frame.into_unoptimized_plan(),
                scratch: self._scratch.path().to_owned(),
                table: OnceCell::new(),
            }),
            _ => frame.into_view(),
        };
        self.ctx.register_table(name, table).map_err(err)?;
        Ok(())
    }

    pub(super) async fn query_views(&self) -> io::Result<()> {
        self.ddl(
            "CREATE VIEW event_facts AS
            SELECT r.address,r.guid,r.tid,r.seq,r.ts AS time_ns,r.source_name,
                   r.trace_id,r.span_id,r.logger,r.stmt,s.kind,s.template,
                   s.source_file,s.source_line,s.origin AS statement_origin
            FROM records r LEFT JOIN statements s
              ON r.guid=s.guid AND s.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))",
        )
        .await?;
        self.ddl(
            "CREATE VIEW exception_causes AS
            SELECT r.address,a.raw FROM attrs a JOIN records r ON r.part=a.part AND r.rid=a.rid
            WHERE a.key='context.exception.cause' AND a.type=5",
        )
        .await?;
        self.ddl("CREATE VIEW field_facts AS
            SELECT v.address,v.guid,
                   v.field AS slot, v.name, v.slot_owner, v.arg_label,
                   concat(CASE v.ty WHEN 1 THEN 's:' WHEN 2 THEN 'i:' WHEN 3 THEN 'f:' ELSE 'r:' END,v.val) AS token,
                   CASE WHEN v.ty=2 THEN cast(v.val AS BIGINT) END AS int_value,
                   CASE WHEN v.ty=3 THEN cast(v.val AS DOUBLE) END AS float_value,
                   d.relation_kind,d.unit,d.instrument,d.temporality,d.declaration
            FROM attr_occurrences v LEFT JOIN declarations d
              ON v.slot_owner IS NULL AND d.guid=v.guid AND d.name=v.name").await?;
        self.ddl("CREATE VIEW link_facts AS
            SELECT r.address AS source,r.guid,x.field AS slot,
                   CASE WHEN starts_with(x.field,'context.') THEN substr(x.field,9)
                        ELSE coalesce(b.name,x.field) END AS role,
                   CASE WHEN starts_with(x.field,'args.') AND (b.name IS NULL OR b.arg_label IS NOT NULL)
                        THEN concat(r.guid,':',cast(r.stmt AS VARCHAR)) END AS slot_owner,
                   x.target,x.definition,t.address AS target_record,t.address IS NOT NULL AS resolved
            FROM records r JOIN ref_rows x ON r.part=x.part AND r.rid=x.rid
            LEFT JOIN bindings b ON b.guid=r.guid
              AND b.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR)) AND b.slot=x.field
            LEFT JOIN definitions d ON d.origin=split_part(x.target,'/defs/',1) AND d.field=x.definition
            LEFT JOIN records t ON t.address=CASE WHEN x.definition IS NULL THEN x.target ELSE d.origin END").await?;
        // The span projection only needs the returned status slot. Avoid
        // decoding every entity and metric to find the two status values.
        self.query_relation(
            "attribute_values",
            "SELECT r.address,a.key AS field,b.name,cast(NULL AS VARCHAR) AS slot_owner,
                   concat('s:',a.textval) AS value
            FROM records r JOIN attrs a ON a.part=r.part AND a.rid=r.rid
            JOIN bindings b ON b.guid=r.guid
              AND b.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR)) AND b.slot=a.key
            WHERE a.type=1 AND a.textval IN ('ok','err') AND starts_with(a.key,'args.')
              AND b.name='span.outcome' AND b.arg_label IS NULL",
        )
        .await?;
        self.ddl(include_str!("../otel_spans.sql")).await
    }
}
