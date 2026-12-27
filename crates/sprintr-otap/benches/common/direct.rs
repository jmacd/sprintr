// SPDX-License-Identifier: Apache-2.0

//! Replay one untimed batch at the Arrow boundary, including the original
//! timestamps, IDs, stacks and CBOR maps. Only the two per-event tables are timed.

use super::{Case, Payload, SCOPE, batch_sink, emit_batch, prepare};
use arrow::record_batch::RecordBatch;
use otel_arrow_dfe_pdata::{
    encode::record::{
        attributes::{KnownKey, KnownKeyArrayBuilder, StrKeysAttributesRecordBatchBuilder},
        logs::LogsRecordBatchBuilder,
    },
    otap::OtapBatchStore,
};
use sprintr_otap::Logs;
use sprintr_prototype::{
    OtelSpanIds,
    otap::{LogRow, Scalar, Severity, Sink},
};
use std::{cell::Cell, io};

enum Value {
    Text(String),
    Integer(i64),
    Double(f64),
    Map(Vec<u8>),
}

pub(super) struct Row {
    sequence: i64,
    statement: i64,
    timestamp: i64,
    span: Option<(OtelSpanIds, u8)>,
    info: bool,
    stack: Vec<u8>,
    attrs: Vec<(String, Value)>,
}

struct Capture<'a, S> {
    sink: S,
    rows: &'a mut Vec<Row>,
}

impl<S: Sink> Sink for Capture<'_, S> {
    fn accept(&mut self, row: LogRow<'_>) -> io::Result<()> {
        let args = row.args.iter().map(|(key, value)| {
            let value = match value {
                Scalar::String(s) => Value::Text(s.into()),
                Scalar::Int(i) => Value::Integer(i),
                Scalar::Double(n) => Value::Double(n),
                Scalar::Kvlist(map) => Value::Map(map.into()),
            };
            (key.into(), value)
        });
        let maps = row
            .defs
            .iter()
            .chain(row.context.iter())
            .map(|(k, v)| (k.into(), Value::Map(v.into())));
        self.rows.push(Row {
            sequence: row.address.sequence().try_into().unwrap(),
            statement: row.statement,
            timestamp: row.timestamp_ns,
            span: row.span,
            info: match row.severity {
                Some(Severity::Info) => true,
                None => false,
                other => panic!("unexpected severity {other:?}"),
            },
            stack: row.stack.into(),
            attrs: args.chain(maps).collect(),
        });
        self.sink.accept(row)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.sink.flush()
    }
}

pub(super) fn fixture(case: Case, builders: &mut Builders) -> Vec<Row> {
    let mut rows = Vec::new();
    let output = Cell::new(None);
    let sink = Capture {
        sink: batch_sink(&output),
        rows: &mut rows,
    };
    let (mut logger, input) = prepare(sink, case);
    let startup = output.take().unwrap();
    logger.with_default(|| emit_batch(case, &input));
    logger.flush().unwrap();
    drop(logger);

    // Compare both batches, including columns present only at startup.
    let calls = rows.split_off(startup.get(Payload::Logs).unwrap().num_rows());
    assert_eq!(calls.len(), case.rows());
    builders.verify(&rows, &startup);
    builders.verify(&calls, &output.take().unwrap());
    calls
}

pub(super) struct Builders {
    logs: LogsRecordBatchBuilder,
    attrs: StrKeysAttributesRecordBatchBuilder<u16, KnownKeyArrayBuilder<3>>,
}

impl Builders {
    fn verify(&mut self, rows: &[Row], expected: &Logs) {
        self.append(rows);
        let (logs, attrs) = self.finish();
        assert_eq!(&logs, expected.get(Payload::Logs).unwrap());
        assert_eq!(&attrs, expected.get(Payload::LogAttrs).unwrap());
    }

    pub(super) fn new() -> Self {
        Self {
            logs: LogsRecordBatchBuilder::new(),
            attrs: StrKeysAttributesRecordBatchBuilder::new_with_known_keys(&[
                "log.record",
                "log.statement",
                "log.stack",
            ]),
        }
    }

    pub(super) fn append(&mut self, rows: &[Row]) {
        let [record, statement, stack] = KnownKey::slots();
        for (id, row) in rows.iter().enumerate() {
            let id = u16::try_from(id).unwrap();
            let logs = &mut self.logs;
            logs.append_id(Some(id));
            logs.append_time_unix_nano(row.timestamp);
            logs.append_observed_time_unix_nano(0);
            logs.append_trace_id(
                row.span
                    .map(|(s, _)| s.trace_id.get().to_be_bytes())
                    .as_ref(),
            )
            .unwrap();
            logs.append_span_id(
                row.span
                    .map(|(s, _)| s.span_id.get().to_be_bytes())
                    .as_ref(),
            )
            .unwrap();
            logs.append_flags(row.span.map(|(_, flags)| u32::from(flags)));
            logs.append_severity_number(row.info.then_some(9));
            logs.append_severity_text(row.info.then_some(b"INFO"));
            logs.append_dropped_attributes_count(0);
            logs.body.append_null();
            logs.resource.append_id(Some(0));
            logs.resource.append_dropped_attributes_count(0);
            logs.scope.append_id(Some(0));
            logs.scope.append_name(Some(SCOPE.as_bytes()));
            logs.scope.append_dropped_attributes_count(0);

            let attrs = &mut self.attrs;
            attrs.append_parent_id_n(&id, 3 + row.attrs.len());
            attrs.append_known_key(record);
            attrs.any_values_builder.append_int(row.sequence);
            attrs.append_known_key(statement);
            attrs.any_values_builder.append_int(row.statement);
            attrs.append_known_key(stack);
            attrs.any_values_builder.append_slice(&row.stack);
            for (key, value) in &row.attrs {
                attrs.append_key(key);
                match value {
                    Value::Text(s) => attrs.any_values_builder.append_str(s.as_bytes()),
                    Value::Integer(i) => attrs.any_values_builder.append_int(*i),
                    Value::Double(n) => attrs.any_values_builder.append_double(*n),
                    Value::Map(bytes) => attrs.any_values_builder.append_map(bytes),
                }
            }
        }
    }

    pub(super) fn finish(&mut self) -> (RecordBatch, RecordBatch) {
        let batch = (self.logs.finish().unwrap(), self.attrs.finish().unwrap());
        *self = Self::new();
        batch
    }
}
