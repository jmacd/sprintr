// SPDX-License-Identifier: Apache-2.0

//! Publish sealed native OTAP batches in the layout read by `sprintr-serve`.

mod pipeline;
#[cfg(feature = "recording-bench")]
pub use pipeline::benchmark;
pub use pipeline::{pipeline_logger, start_pipeline};

use crate::Logs;
use arrow::{
    array::RecordBatch,
    compute::cast,
    datatypes::{DataType, Schema},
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
use parquet::arrow::{ArrowWriter, arrow_writer::ArrowWriterOptions};
use std::{fs, io, path::Path};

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

/// Write one independent partition, closing every Parquet footer before returning.
/// Publish the staging directory only after all writes and the final flush succeed.
pub fn write_partition(root: &Path, logs: &Logs) -> io::Result<()> {
    let (batch, part_id) = prepare(logs.clone(), &mut PartitionSequenceIdGenerator::new())?;
    let partition = format!("{PARTITION_METADATA_KEY}={part_id}");
    for ty in TABLES {
        let rb = batch
            .get(ty)
            .ok_or_else(|| io::Error::other(format!("missing {ty:?}")))?;
        let dir = root
            .join(ty.as_str_name().to_ascii_lowercase())
            .join(&partition);
        fs::create_dir(&dir)?;
        let file = fs::File::create_new(dir.join("part.parquet"))?;
        // Dictionary types can vary across files. The Hive directory carries the partition ID.
        let options = ArrowWriterOptions::new().with_skip_arrow_metadata(true);
        let mut writer = ArrowWriter::try_new_with_options(file, rb.schema(), options)
            .map_err(io::Error::other)?;
        writer.write(rb).map_err(io::Error::other)?;
        writer.close().map_err(io::Error::other)?;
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
    let logs = batch
        .get(Payload::Logs)
        .ok_or_else(|| io::Error::other("missing logs"))?;
    let part_id = get_schema_metadata(logs.schema_ref(), PARTITION_METADATA_KEY)
        .filter(|s| s.len() == 36 && s.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-'))
        .ok_or_else(|| io::Error::other("missing or invalid DFE partition UUID"))?
        .to_owned();
    // parquet-rs 59 can encode dictionary<fixed binary> values with spurious length prefixes.
    batch.set(Payload::Logs, plain_ids(logs)?);
    Ok((batch, part_id))
}

fn plain_ids(rb: &RecordBatch) -> io::Result<RecordBatch> {
    let schema = rb.schema();
    let mut fields = schema.fields().to_vec();
    let mut columns = rb.columns().to_vec();
    for (name, width) in [("trace_id", 16), ("span_id", 8)] {
        let i = schema.index_of(name).map_err(io::Error::other)?;
        let ty = DataType::FixedSizeBinary(width);
        if columns[i].data_type() != &ty {
            columns[i] = cast(&columns[i], &ty).map_err(io::Error::other)?;
            fields[i] = std::sync::Arc::new(fields[i].as_ref().clone().with_data_type(ty));
        }
    }
    RecordBatch::try_new(
        std::sync::Arc::new(Schema::new_with_metadata(fields, schema.metadata().clone())),
        columns,
    )
    .map_err(io::Error::other)
}
