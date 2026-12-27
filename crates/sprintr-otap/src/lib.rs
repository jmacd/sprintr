// SPDX-License-Identifier: Apache-2.0

//! Direct SDK output using the pinned OTAP logs record builders.

#[cfg(feature = "recording")]
pub mod recording;
pub mod schema;

pub use otel_arrow_dfe_pdata::otap::Logs;
use otel_arrow_dfe_pdata::{
    encode::record::{
        attributes::{KnownKey, KnownKeyArrayBuilder, StrKeysAttributesRecordBatchBuilder},
        logs::LogsRecordBatchBuilder,
    },
    otap::OtapBatchStore,
    proto::opentelemetry::arrow::v1::ArrowPayloadType as Payload,
};
pub use sprintr_prototype::otap::Logger;
use sprintr_prototype::otap::{LogRow, Scalar, Severity, Sink};
use std::{
    io,
    num::{NonZeroU16, NonZeroU128, NonZeroUsize},
};

use schema::KEYS;
type Attributes = StrKeysAttributesRecordBatchBuilder<u16, KnownKeyArrayBuilder<{ KEYS.len() }>>;

struct Header {
    thread: i64,
    sequence: i64,
    timestamp_ns: i64,
    statement: i64,
    severity: Option<Severity>,
    span: Option<(sprintr_prototype::OtelSpanIds, u8)>,
}

impl Header {
    fn from_row(row: &LogRow<'_>) -> io::Result<Self> {
        Ok(Self {
            thread: i64::try_from(row.address.thread()).map_err(io::Error::other)?,
            sequence: i64::try_from(row.address.sequence()).map_err(io::Error::other)?,
            timestamp_ns: row.timestamp_ns,
            statement: row.statement,
            severity: row.severity,
            span: row.span,
        })
    }
}

fn fields<'a>(row: &LogRow<'a>) -> impl Iterator<Item = (&'a str, Scalar<'a>)> + use<'a> {
    row.args
        .iter()
        .map(|(key, value)| (key as &'a str, value))
        .chain(
            row.defs
                .iter()
                .chain(row.context.iter())
                .map(|(k, v)| (k, Scalar::Kvlist(v))),
        )
}

struct Columns {
    logs: LogsRecordBatchBuilder,
    attrs: Attributes,
    rows: u16,
    payload_bytes: usize,
}

impl Columns {
    fn new() -> Self {
        Self {
            logs: LogsRecordBatchBuilder::new(),
            attrs: Attributes::new_with_known_keys(&KEYS),
            rows: 0,
            payload_bytes: 0,
        }
    }

    fn append<'a>(
        &mut self,
        row: &Header,
        scope: &str,
        scope_id: u16,
        stack_bytes: &[u8],
        count: usize,
        fields: impl Iterator<Item = (&'a str, Scalar<'a>)>,
    ) {
        let [record, statement, stack] = KnownKey::slots();
        let id = self.rows;
        self.logs.append_id(Some(id));
        self.logs.append_time_unix_nano(row.timestamp_ns);
        // The DFE builder requires this column. OTLP zero leaves it unset for collectors.
        self.logs.append_observed_time_unix_nano(0);
        // The builder's only error is a length mismatch. These fixed arrays
        // come from the SDK's nonzero u128/u64 identifiers.
        self.logs
            .append_trace_id(
                row.span
                    .map(|(ids, _)| ids.trace_id.get().to_be_bytes())
                    .as_ref(),
            )
            .expect("16-byte trace ID");
        self.logs
            .append_span_id(
                row.span
                    .map(|(ids, _)| ids.span_id.get().to_be_bytes())
                    .as_ref(),
            )
            .expect("8-byte span ID");
        self.logs
            .append_flags(row.span.map(|(_, flags)| u32::from(flags)));
        self.logs.append_dropped_attributes_count(0);
        self.logs.body.append_null();
        self.logs.resource.append_id(Some(0));
        self.logs.resource.append_dropped_attributes_count(0);
        self.logs.scope.append_id(Some(scope_id));
        self.logs.scope.append_name(Some(scope.as_bytes()));
        self.logs.scope.append_dropped_attributes_count(0);
        let severity = row.severity.map(|s| match s {
            Severity::Trace => (1, "TRACE"),
            Severity::Debug => (5, "DEBUG"),
            Severity::Info => (9, "INFO"),
            Severity::Warn => (13, "WARN"),
            Severity::Error => (17, "ERROR"),
        });
        self.logs.append_severity_number(severity.map(|s| s.0));
        self.logs
            .append_severity_text(severity.map(|s| s.1.as_bytes()));
        self.attrs.append_parent_id_n(&id, KEYS.len() + count);
        self.attrs.append_known_key(record);
        self.attrs.any_values_builder.append_int(row.sequence);
        self.attrs.append_known_key(statement);
        self.attrs.any_values_builder.append_int(row.statement);
        self.attrs.append_known_key(stack);
        self.attrs.any_values_builder.append_slice(stack_bytes);
        for (key, value) in fields {
            self.attrs.append_key(key);
            match value {
                Scalar::String(s) => self.attrs.any_values_builder.append_str(s.as_bytes()),
                Scalar::Int(i) => self.attrs.any_values_builder.append_int(i),
                Scalar::Double(n) => self.attrs.any_values_builder.append_double(n),
                Scalar::Kvlist(map) => self.attrs.any_values_builder.append_map(map),
            }
        }
        self.rows += 1;
    }

    fn seal(&mut self, guid: NonZeroU128, threads: &[i64]) -> io::Result<Logs> {
        let mut resource = StrKeysAttributesRecordBatchBuilder::<u16>::new();
        resource.append_parent_id(&0);
        resource.append_key(schema::RESOURCE.0);
        resource
            .any_values_builder
            .append_str(format!("{guid:032x}").as_bytes());
        let mut scope = StrKeysAttributesRecordBatchBuilder::<u16>::new();
        for (id, &thread) in threads.iter().enumerate() {
            scope.append_parent_id(&u16::try_from(id).map_err(io::Error::other)?);
            scope.append_key(schema::SCOPE.0);
            scope.any_values_builder.append_int(thread);
        }
        let mut batch = Logs::new();
        for (ty, rb) in [
            (Payload::Logs, self.logs.finish()),
            (Payload::LogAttrs, self.attrs.finish()),
            (Payload::ResourceAttrs, resource.finish()),
            (Payload::ScopeAttrs, scope.finish()),
        ] {
            batch
                .set(
                    ty,
                    rb.map_err(|e| io::Error::other(format!("{ty:?}: {e}")))?,
                )
                .map_err(io::Error::other)?;
        }
        // The pinned adaptive builders retain all-null prefixes across finish().
        // A span first seen in the next batch must start its ID columns at row zero.
        *self = Self::new();
        Ok(batch)
    }
}

/// One execution and named instrumentation scope. Seal before a change of
/// native thread or before either budget would be exceeded. The byte budget
/// counts variable payload (including definition keys), not allocator capacity or process RSS.
pub struct BatchSink<F> {
    guid: NonZeroU128,
    scope: String,
    max_rows: NonZeroU16,
    max_payload_bytes: NonZeroUsize,
    thread: i64,
    columns: Columns,
    sealed: Option<Logs>,
    seal_failure: Option<String>,
    publish: F,
}

impl<F: FnMut(&Logs) -> io::Result<()>> BatchSink<F> {
    /// `publish` accepts a complete batch or returns an error. On error the
    /// same sealed batch is retained for retry; no newer record is appended.
    pub fn new(
        guid: NonZeroU128,
        scope: String,
        max_rows: NonZeroU16,
        max_payload_bytes: NonZeroUsize,
        publish: F,
    ) -> io::Result<Self> {
        if scope.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "empty instrumentation scope name",
            ));
        }
        Ok(Self {
            guid,
            scope,
            max_rows,
            max_payload_bytes,
            thread: 0,
            columns: Columns::new(),
            sealed: None,
            seal_failure: None,
            publish,
        })
    }
}

impl<F: FnMut(&Logs) -> io::Result<()>> Sink for BatchSink<F> {
    fn execution_guid(&self) -> Option<NonZeroU128> {
        Some(self.guid)
    }

    fn accept(&mut self, row: LogRow<'_>) -> io::Result<()> {
        let bytes = row.payload_bytes();
        if bytes > self.max_payload_bytes.get() {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "record exceeds OTAP batch payload budget",
            ));
        }
        let header = Header::from_row(&row)?;
        if self.sealed.is_some()
            || self.seal_failure.is_some()
            || self.columns.rows == self.max_rows.get()
            || (self.columns.rows != 0 && self.thread != header.thread)
            || self.columns.payload_bytes > self.max_payload_bytes.get() - bytes
        {
            self.flush()?;
        }
        self.thread = header.thread;
        let count = row.args.iter().len() + row.defs.iter().len() + row.context.iter().len();
        self.columns
            .append(&header, &self.scope, 0, row.stack, count, fields(&row));
        self.columns.payload_bytes += bytes;
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(msg) = &self.seal_failure {
            return Err(io::Error::other(msg.clone()));
        }
        if self.sealed.is_none() && self.columns.rows != 0 {
            self.sealed = Some(
                self.columns
                    .seal(self.guid, &[self.thread])
                    .inspect_err(|e| self.seal_failure = Some(e.to_string()))?,
            );
        }
        if let Some(batch) = &self.sealed {
            (self.publish)(batch)?;
            self.sealed = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use otel_arrow_dfe_pdata::{
        otlp::{ProtoBuffer, ProtoBytesEncoder, logs::LogsProtoBytesEncoder},
        proto::opentelemetry::{common::v1::any_value::Value, logs::v1::LogsData},
    };
    use prost::Message as _;
    use sprintr_prototype::{Context, GlobalRecordRef, attributes, context, reason, span};

    attributes! {
        /// Previous record in this example
        previous: entity(sprintr_prototype::schema::log_record) = "test.previous";
        /// Thread (not a record)
        thread_role: entity(sprintr_prototype::schema::log_thread) = "test.thread";
        /// Operation published before the linked event
        operation: entity(sprintr_prototype::schema::span) = "test.operation";
    }

    fn emit(n: u64) -> Context {
        context!("accepted {n:x}")
    }

    #[test]
    fn deferred_exception_keeps_event_time_and_leaves_observation_unset() {
        let mut proto = ProtoBuffer::default();
        let budget = 65536usize.try_into().unwrap();
        let sink = BatchSink::new(
            NonZeroU128::MIN,
            "test".into(),
            16.try_into().unwrap(),
            budget,
            |logs| {
                LogsProtoBytesEncoder::new()
                    .encode(&mut logs.clone().into(), &mut proto)
                    .map_err(io::Error::other)
            },
        )
        .unwrap();
        let mut logger = Logger::new(sink, budget);
        logger.start().unwrap();
        logger.with_default(|| {
            let failure = span!("lookup").in_scope(|| reason!("missing"));
            context!("report {failure}").origin().unwrap();
        });
        logger.flush().unwrap();
        drop(logger);

        let data = LogsData::decode(proto.as_ref()).unwrap();
        let rows = &data.resource_logs[0].scope_logs[0].log_records;
        let [_, start, end, failure, report] = rows.as_slice() else {
            panic!("expected a span followed by the exception and its report");
        };
        assert!((start.time_unix_nano..=end.time_unix_nano).contains(&failure.time_unix_nano));
        assert!(report.time_unix_nano >= end.time_unix_nano);
        assert!(rows.iter().all(|row| row.observed_time_unix_nano == 0));
    }

    /// Scenario: startup, a span and its references each occupy their own batch.
    /// Guarantees: span columns start at row zero and both kinds of reference
    /// decode as single-entry maps after rollover.
    #[test]
    fn qualified_refs_are_one_entry_kvlists_not_strings() {
        let guid = 17u128.try_into().unwrap();
        let budget = 65536usize.try_into().unwrap();
        let mut last = None;
        let sink = BatchSink::new(
            guid,
            "links".into(),
            1u16.try_into().unwrap(),
            budget,
            |logs| {
                last = Some(logs.clone());
                Ok(())
            },
        )
        .unwrap();
        let mut logger = Logger::new(sink, budget);
        logger.start().unwrap();
        let (first, second, published) = logger.with_default(|| {
            let owner = span!("published operation");
            let published = owner.export(guid).unwrap();
            owner.end();
            let first = GlobalRecordRef {
                guid,
                record: emit(1).origin().unwrap(),
            };
            let second = GlobalRecordRef {
                guid,
                record: emit(2).origin().unwrap(),
            };
            assert!(context!("bad {}", thread_role = first).origin().is_none());
            assert!(
                context!("bad {}", thread_role = &published)
                    .origin()
                    .is_none()
            );
            assert!(context!("bad {}", previous = &published).origin().is_none());
            let text = first.to_string();
            let linked = context!(
                "{} {text:s} {} {}",
                previous = first,
                operation = &published,
                second
            )
            .origin()
            .unwrap();
            assert_eq!(linked.sequence(), second.record.sequence() + 1);
            (first, second, published)
        });
        logger.flush().unwrap();
        drop(logger);

        let mut proto = ProtoBuffer::default();
        LogsProtoBytesEncoder::new()
            .encode(&mut last.unwrap().into(), &mut proto)
            .unwrap();
        let data = LogsData::decode(proto.as_ref()).unwrap();
        let attrs = &data.resource_logs[0].scope_logs[0].log_records[0].attributes;
        let arg = |key| {
            attrs
                .iter()
                .find(|kv| kv.key == key)
                .unwrap()
                .value
                .as_ref()
                .unwrap()
                .value
                .as_ref()
                .unwrap()
        };
        assert!(
            !attrs
                .iter()
                .any(|kv| kv.key == format!("defs.{}", published.key))
        );
        for (key, target) in [
            ("args.0", first.to_string()),
            ("args.2", published.to_string()),
            ("args.3", second.to_string()),
        ] {
            let Value::KvlistValue(kv) = arg(key) else {
                panic!("expected OTLP Kvlist")
            };
            let [entry] = kv.values.as_slice() else {
                panic!("expected singleton map")
            };
            assert_eq!(entry.key, "$ref");
            assert_eq!(
                entry.value.as_ref().unwrap().value.as_ref(),
                Some(&Value::StringValue(target))
            );
        }
        assert_eq!(arg("args.1"), &Value::StringValue(first.to_string()));
    }

    #[test]
    fn failed_rollover_preserves_the_batch_but_does_not_publish_a_definition() {
        let budget = 65536usize.try_into().unwrap();
        let mut batches = Vec::new();
        let mut reject = true;
        let sink = BatchSink::new(
            1u128.try_into().unwrap(),
            "test.logger".into(),
            1u16.try_into().unwrap(),
            budget,
            |logs: &Logs| {
                if std::mem::take(&mut reject) {
                    return Err(io::Error::other("refused"));
                }
                batches.push(logs.clone());
                Ok(())
            },
        )
        .unwrap();
        let mut logger = Logger::new(sink, budget);
        logger.start().unwrap();
        let (first, warmed) = logger.with_default(|| {
            assert!(emit(u64::MAX).origin().is_none()); // rejected before touching any builder
            assert!(emit(101).origin().is_none()); // publishing the full startup batch failed
            (emit(102).origin().unwrap(), emit(103).origin().unwrap())
        });
        logger.flush().unwrap();
        drop(logger);
        assert_eq!(batches.len(), 3); // startup was retried, not lost or duplicated
        let mut decoder = LogsProtoBytesEncoder::new();
        for (i, logs) in batches.into_iter().enumerate() {
            for ty in Logs::allowed_payload_types() {
                assert!(logs.get(*ty).is_some());
            }
            let mut proto = ProtoBuffer::default();
            decoder.encode(&mut logs.into(), &mut proto).unwrap();
            let data = LogsData::decode(proto.as_ref()).unwrap();
            let scope = &data.resource_logs[0].scope_logs[0];
            assert_eq!(scope.scope.as_ref().unwrap().name, "test.logger");
            let [row] = scope.log_records.as_slice() else {
                panic!("one row per batch")
            };
            if i == 0 {
                continue;
            }
            let attr = |name| {
                row.attributes
                    .iter()
                    .find(|kv| kv.key == name)
                    .and_then(|kv| kv.value.as_ref()?.value.as_ref())
            };
            assert_eq!(
                attr("log.record"),
                Some(&Value::IntValue(
                    (if i == 1 { first } else { warmed }).sequence() as i64
                ))
            );
            assert!(attr("args").is_none());
            assert_eq!(attr("args.0"), Some(&Value::IntValue(101 + i as i64)));
            assert!(attr("defs").is_none());
            let Some(Value::IntValue(stmt)) = attr("log.statement") else {
                panic!("missing statement")
            };
            if i == 1 {
                assert!(matches!(
                    attr(&format!("defs.log.statement:{stmt}")),
                    Some(Value::KvlistValue(_))
                ));
            } else {
                assert!(!row.attributes.iter().any(|kv| kv.key.starts_with("defs.")));
            }
        }
    }
}
