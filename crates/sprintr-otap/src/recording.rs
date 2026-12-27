// SPDX-License-Identifier: Apache-2.0

//! Record native OTAP logs with the embedded DFE Parquet exporter.

mod pipeline;
#[cfg(feature = "recording-bench")]
pub use pipeline::benchmark;
pub use pipeline::{parquet_sink, parquet_sink_with, start_pipeline};

use crate::Logs;
use arrow::{
    array::RecordBatch,
    compute::cast,
    datatypes::{DataType, FieldRef, Schema},
};
use otel_arrow_dfe_core_nodes::exporters::parquet_exporter::{
    idgen::{PARTITION_METADATA_KEY, PartitionSequenceIdGenerator},
    records::OtapParquetRecords,
    schema::transform_to_known_schema,
};
use otel_arrow_dfe_pdata::{
    otap::OtapArrowRecords, proto::opentelemetry::arrow::v1::ArrowPayloadType as Payload,
    schema::get_schema_metadata,
};
use std::{fs, io, path::Path, sync::Arc};

const TABLES: [Payload; 4] = [
    Payload::Logs,
    Payload::LogAttrs,
    Payload::ResourceAttrs,
    Payload::ScopeAttrs,
];

/// Prepare the four tables inside a caller-owned, empty staging directory.
pub fn create_tables(root: &Path) -> io::Result<()> {
    for ty in TABLES {
        fs::create_dir(root.join(ty.as_str_name().to_ascii_lowercase()))?;
    }
    Ok(())
}

fn prepare(
    logs: Logs,
    ids: &mut PartitionSequenceIdGenerator,
) -> io::Result<(OtapParquetRecords, String)> {
    let mut batch = OtapArrowRecords::from(logs);
    batch
        .decode_transport_optimized_ids()
        .map_err(io::Error::other)?;
    let mut batch = OtapParquetRecords::from(batch);
    ids.generate_unique_ids(&mut batch)
        .map_err(io::Error::other)?;
    transform_to_known_schema(&mut batch).map_err(io::Error::other)?;
    for ty in TABLES {
        let rb = batch
            .get(ty)
            .ok_or_else(|| io::Error::other(format!("missing {ty:?}")))?;
        batch.set(ty, storage_batch(rb)?);
    }
    let schema = batch.get(Payload::Logs).expect("checked logs").schema_ref();
    let part_id = get_schema_metadata(schema, PARTITION_METADATA_KEY)
        .filter(|s| s.len() == 36 && s.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-'))
        .ok_or_else(|| io::Error::other("missing or invalid DFE partition UUID"))?
        .to_owned();
    Ok((batch, part_id))
}

// The DFE writer embeds the first batch's Arrow schema for the whole file.
// A batch-local dictionary index can overflow when a row group spans batches.
// Keep Parquet's physical dictionary encoding independent of the OTAP types.
fn storage_field(field: &FieldRef) -> FieldRef {
    let ty = match field.data_type() {
        DataType::Dictionary(_, values) => values.as_ref().clone(),
        DataType::Struct(children) => {
            DataType::Struct(children.iter().map(storage_field).collect())
        }
        _ => return Arc::clone(field),
    };
    Arc::new(field.as_ref().clone().with_data_type(ty))
}

fn storage_batch(rb: &RecordBatch) -> io::Result<RecordBatch> {
    let schema = rb.schema_ref();
    let fields: Vec<_> = schema.fields().iter().map(storage_field).collect();
    let mut columns = rb.columns().to_vec();
    for (column, field) in columns.iter_mut().zip(&fields) {
        if column.data_type() != field.data_type() {
            *column = cast(column, field.data_type()).map_err(io::Error::other)?;
        }
    }
    RecordBatch::try_new(
        Arc::new(Schema::new_with_metadata(fields, schema.metadata().clone())),
        columns,
    )
    .map_err(io::Error::other)
}
