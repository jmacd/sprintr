// SPDX-License-Identifier: Apache-2.0

//! A read-only snapshot of physical OTAP partitions. A directory groups
//! files for physical joins; only the resource identifies the execution.

use super::err;
use async_trait::async_trait;
use datafusion::{
    arrow::datatypes::{DataType, Field, SchemaRef},
    catalog::Session,
    common::{Result, ScalarValue},
    datasource::{
        TableProvider, TableType,
        file_format::{FileFormat, parquet::ParquetFormat},
        listing::PartitionedFile,
        physical_plan::{FileGroup, FileScanConfigBuilder, ParquetSource},
        source::DataSourceExec,
        table_schema::TableSchema,
    },
    execution::object_store::ObjectStoreUrl,
    logical_expr::Expr,
    object_store::{ObjectMeta, path::Path as ObjectPath},
    physical_plan::ExecutionPlan,
    prelude::SessionContext,
};
use std::{collections::BTreeMap, io, path::Path, sync::Arc};
use walkdir::WalkDir;

pub(super) const TABLES: [&str; 4] = ["logs", "log_attrs", "resource_attrs", "scope_attrs"];

#[derive(Debug)]
struct Files {
    schema: TableSchema,
    files: Vec<PartitionedFile>,
}

#[async_trait]
impl TableProvider for Files {
    fn schema(&self) -> SchemaRef {
        self.schema.table_schema().clone()
    }

    fn table_type(&self) -> TableType {
        TableType::Base
    }

    async fn scan(
        &self,
        state: &dyn Session,
        projection: Option<&Vec<usize>>,
        _filters: &[Expr],
        limit: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let source = ParquetSource::new(self.schema.clone());
        let size = self
            .files
            .len()
            .div_ceil(state.config().target_partitions());
        let config =
            FileScanConfigBuilder::new(ObjectStoreUrl::local_filesystem(), Arc::new(source))
                .with_file_groups(
                    self.files
                        .chunks(size)
                        .map(|files| FileGroup::new(files.to_vec()))
                        .collect(),
                )
                .with_projection_indices(projection.cloned())?
                .with_limit(limit)
                .build();
        Ok(DataSourceExec::from_data_source(config))
    }
}

pub(super) async fn register(ctx: &SessionContext, root: &Path) -> io::Result<()> {
    let mut parts: BTreeMap<_, [Vec<ObjectMeta>; 4]> = BTreeMap::new();
    if !root.is_dir() {
        return Err(err(format!(
            "expected a recording directory: {}",
            root.display()
        )));
    }
    if root.file_name().is_some_and(|n| n == "capture")
        && root.join("../INCOMPLETE").try_exists()?
    {
        return Err(err(format!("incomplete recording: {}", root.display())));
    }
    for item in WalkDir::new(root) {
        let item = item.map_err(err)?;
        if item.file_name() == "INCOMPLETE" || item.file_type().is_symlink() {
            return Err(err(format!(
                "incomplete recording or symlink: {}",
                item.path().display()
            )));
        }
        if !item.file_type().is_file() || item.path().extension().is_none_or(|s| s != "parquet") {
            continue;
        }
        let path = item.path();
        let Some(part) = path.parent() else { continue };
        let Some(table) = part.parent() else { continue };
        let Some(index) = TABLES.iter().position(|t| table.ends_with(t)) else {
            continue;
        };
        let Some(name) = part
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix("_part_id="))
            .filter(|s| !s.is_empty())
        else {
            return Err(err(format!("missing _part_id for {}", path.display())));
        };
        let dir = table.parent().ok_or_else(|| err("missing OTAP root"))?;
        let source = dir
            .strip_prefix(root)
            .map_err(err)?
            .to_str()
            .ok_or_else(|| err("non-UTF8 source path"))?;
        let source = if source.is_empty() { "." } else { source };
        let meta = item.metadata().map_err(err)?;
        parts
            .entry((source.to_owned(), name.to_owned()))
            .or_default()[index]
            .push(ObjectMeta {
                location: ObjectPath::from_absolute_path(path).map_err(err)?,
                last_modified: meta.modified()?.into(),
                size: meta.len(),
                e_tag: None,
                version: None,
            });
    }
    if parts.is_empty() {
        return Err(err(format!(
            "no partitioned OTAP Parquet recordings in {}",
            root.display()
        )));
    }
    let state = ctx.state();
    let store = ctx
        .runtime_env()
        .object_store(ObjectStoreUrl::local_filesystem())
        .map_err(err)?;
    for (index, table) in TABLES.into_iter().enumerate() {
        let mut objects = Vec::new();
        let mut values = Vec::new();
        for (number, ((source, part), tables)) in parts.iter_mut().enumerate() {
            if tables[index].is_empty() {
                return Err(err(format!("{source}/_part_id={part}: missing {table}")));
            }
            for object in tables[index].drain(..) {
                objects.push(object);
                values.push(vec![
                    ScalarValue::from(number.to_string()),
                    ScalarValue::from(source.as_str()),
                ]);
            }
        }
        let schema = ParquetFormat::default()
            .with_skip_metadata(true)
            .with_force_view_types(false)
            .infer_schema(&state, &store, &objects)
            .await
            .map_err(err)?;
        let schema = TableSchema::builder(schema)
            .with_table_partition_cols(vec![
                Arc::new(Field::new("_part_id", DataType::Utf8, false)),
                Arc::new(Field::new("_source_name", DataType::Utf8, false)),
            ])
            .build();
        let files = objects
            .into_iter()
            .zip(values)
            .map(|(obj, values)| PartitionedFile::new_from_meta(obj).with_partition_values(values))
            .collect();
        ctx.register_table(
            format!("input_0_{table}"),
            Arc::new(Files { schema, files }),
        )
        .map_err(err)?;
    }
    Ok(())
}
