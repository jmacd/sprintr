// SPDX-License-Identifier: Apache-2.0

//! SDK side of the opt-in OTAP logs writer. `sprintr-otap` provides the Arrow sink.

use crate::{
    CURRENT, EventArgs, EventKind, RecordAddress, Statement, StatementTemplate, Value, announce,
    buffer::{HeapBuffer, RecordBuffer},
    context::{self, ContextDefinition},
    entity::with_record,
    runtime::runtime,
    startup_result,
    stream::{Accepted, Pending},
    unstarted,
};
use serde::Serialize;
use std::{
    borrow::Cow,
    cell::RefCell,
    io::{self, Write},
    num::{NonZeroU128, NonZeroUsize},
};

/// Dynamic attribute names consist of this namespace, a dot, then the
/// complete definition key verbatim (not a JSON Pointer fragment).
pub const DEFINITION_NAMESPACE: &str = "defs";
pub const CONTEXT_NAMESPACE: &str = "context";
pub use sprintr_message::{OTAP_ARG_PREFIX, otap_arg_key};

mod process;
pub use crate::{ProcessRecording, in_recorder, is_writing};
#[cfg(feature = "recording-bench")]
pub use process::profile;

#[derive(Serialize)]
struct Reference<'a, T: ?Sized> {
    #[serde(rename = "$ref")]
    target: &'a T,
}

fn exception_address(
    guid: Option<NonZeroU128>,
    target: sprintr_message::ExceptionTarget,
) -> io::Result<crate::GlobalEntityAddress> {
    Ok(crate::GlobalEntityAddress {
        origin: crate::GlobalRecordRef {
            guid: guid.ok_or_else(|| {
                io::Error::other("exception reference requires an execution GUID")
            })?,
            record: target
                .origin
                .ok_or_else(|| io::Error::other("exception definition was not accepted"))?,
        },
        key: format!("exception:{}", target.id),
    })
}

/// One OTAP map-valued attribute per definition. Keys and CBOR values share
/// the same bounded staging buffer as the other fields of this record.
#[derive(Clone, Copy)]
pub struct DefinitionAttrs<'a> {
    bytes: &'a [u8],
    lengths: &'a [(usize, usize)],
    catalog_len: usize,
}

impl<'a> DefinitionAttrs<'a> {
    /// Leading schema, thread and statement definitions can be coalesced by
    /// key within this output. All later definitions belong to this record.
    pub fn catalog_len(self) -> usize {
        self.catalog_len
    }

    pub fn iter(self) -> impl ExactSizeIterator<Item = (&'a str, &'a [u8])> {
        let mut bytes = self.bytes;
        self.lengths.iter().map(move |&(k, v)| {
            let (key, tail) = bytes.split_at(k);
            let (value, rest) = tail.split_at(v);
            bytes = rest;
            (
                std::str::from_utf8(key).expect("staged UTF-8 attribute key"),
                value,
            )
        })
    }

    pub fn byte_len(self) -> usize {
        self.bytes.len()
    }
}

/// A positional OTAP AnyValue. Reference maps borrow the published handle
/// or the logger's CBOR staging buffer.
#[derive(Clone, Copy, Debug)]
pub enum Scalar<'a> {
    String(&'a str),
    Int(i64),
    Double(f64),
    /// One CBOR map for the OTLP AnyValue `kvlist_value` arm.
    Kvlist(&'a [u8]),
}

/// Primitive arguments need neither relation validation nor CBOR staging.
impl<'a> TryFrom<Value<'a>> for Scalar<'a> {
    type Error = io::Error;
    fn try_from(value: Value<'a>) -> io::Result<Self> {
        match value {
            Value::String(s) => Ok(Self::String(s)),
            Value::Failed(..) => Ok(Self::String("err")),
            Value::Unsigned(v) => signed(v).map(Self::Int),
            Value::Signed(v) => Ok(Self::Int(v)),
            Value::Double(v) if v.is_finite() => Ok(Self::Double(v)),
            Value::InvalidMeasurement(why) => Err(io::Error::new(io::ErrorKind::InvalidInput, why)),
            _ => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "unsupported non-scalar argument in OTAP scalar output",
            )),
        }
    }
}

/// Validated before any column is touched. Both the original arguments and
/// the staged reference maps stay borrowed across a batch rollover.
#[derive(Clone, Copy)]
pub struct ScalarArgs<'a> {
    keys: &'a [Cow<'static, str>],
    values: &'a [Value<'a>],
    maps: &'a [u8],
    map_lengths: &'a [usize],
    bytes: usize,
}

impl<'a> ScalarArgs<'a> {
    /// Stage record addresses in scratch. Published entity maps are already
    /// encoded, but still count against the same record budget.
    fn stage(
        keys: &'a [Cow<'static, str>],
        values: &'a [Value<'a>],
        record_relation: usize,
        guid: Option<NonZeroU128>,
        scratch: &'a mut HeapBuffer,
        map_lengths: &'a mut Vec<usize>,
    ) -> io::Result<(Self, &'a [u8])> {
        if keys.len() != values.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "argument count differs from statement",
            ));
        }
        map_lengths.clear();
        let start = scratch.as_slice().len();
        let mut remaining = scratch.remaining();
        let mut bytes = 0usize;
        for (key, &value) in keys.iter().zip(values) {
            let scalar = match value {
                Value::GlobalRecord(role, target) => {
                    if let Some(role) = role {
                        role.check_relation(record_relation)?;
                    }
                    let offset = scratch.as_slice().len();
                    encode(scratch, &Reference { target })?;
                    let map = &scratch.as_slice()[offset..];
                    map_lengths.push(map.len());
                    Scalar::Kvlist(map)
                }
                Value::GlobalEntity(role, target) => {
                    role.check_published(target)?;
                    Scalar::Kvlist(target.otap())
                }
                Value::Exception(role, target) => {
                    let target =
                        target.ok_or_else(|| io::Error::other("exception UID unavailable"))?;
                    if let Some(role) = role {
                        role.check_relation(
                            runtime()
                                .relation(crate::schema::exception.__meta())
                                .map_err(io::Error::other)?,
                        )?;
                    }
                    let address = exception_address(guid, *target)?;
                    let offset = scratch.as_slice().len();
                    encode(
                        scratch,
                        &Reference {
                            target: &address.to_string(),
                        },
                    )?;
                    let map = &scratch.as_slice()[offset..];
                    map_lengths.push(map.len());
                    Scalar::Kvlist(map)
                }
                other => Scalar::try_from(other)?,
            };
            let size = match scalar {
                Scalar::String(s) => s.len(),
                Scalar::Int(_) | Scalar::Double(_) => size_of::<i64>(),
                Scalar::Kvlist(map) => {
                    remaining = remaining
                        .checked_sub(map.len())
                        .ok_or(io::ErrorKind::StorageFull)?;
                    map.len()
                }
            };
            bytes = bytes.saturating_add(key.len()).saturating_add(size);
        }
        let (prefix, maps) = RecordBuffer::as_slice(&*scratch).split_at(start);
        Ok((
            Self {
                keys,
                values,
                maps,
                map_lengths,
                bytes,
            },
            prefix,
        ))
    }

    pub fn iter(self) -> impl ExactSizeIterator<Item = (&'a str, Scalar<'a>)> {
        let mut lengths = self.map_lengths.iter();
        let mut maps = self.maps;
        self.keys
            .iter()
            .map(Cow::as_ref)
            .zip(self.values.iter().map(move |&v| match v {
                Value::GlobalEntity(_, target) => Scalar::Kvlist(target.otap()),
                Value::GlobalRecord(..) | Value::Exception(..) => {
                    let (map, tail) = maps.split_at(*lengths.next().expect("staged reference"));
                    maps = tail;
                    Scalar::Kvlist(map)
                }
                _ => Scalar::try_from(v).expect("validated immutable args"),
            }))
    }
}

/// Typed role keys paired with the reference maps prepared at publication.
#[derive(Clone, Copy)]
pub struct ContextAttrs<'a>(&'a [crate::EntityContext]);

impl<'a> ContextAttrs<'a> {
    fn new(entries: &'a [crate::EntityContext]) -> io::Result<Self> {
        if entries
            .iter()
            .any(|e| !matches!(e.data().definition, ContextDefinition::External { .. }))
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "OTAP context requires an exported entity definition reference",
            ));
        }
        Ok(Self(entries))
    }

    pub fn iter(self) -> impl ExactSizeIterator<Item = (&'a str, &'a [u8])> {
        self.0.iter().map(|e| {
            let ContextDefinition::External {
                reference,
                otap_key,
            } = &e.data().definition
            else {
                unreachable!("validated external role")
            };
            (otap_key.as_str(), reference.otap())
        })
    }
}

/// One fully staged observation, borrowed only until `accept` returns.
/// Arguments are native values; the stack is a CBOR array and each def a CBOR map.
#[non_exhaustive]
pub struct LogRow<'a> {
    pub address: RecordAddress,
    pub timestamp_ns: i64,
    pub statement: i64,
    pub severity: Option<Severity>,
    /// Application span correlation, not an identifier allocated for this log.
    pub span: Option<(crate::OtelSpanIds, u8)>,
    pub args: ScalarArgs<'a>,
    pub stack: &'a [u8],
    pub defs: DefinitionAttrs<'a>,
    pub context: ContextAttrs<'a>,
}

impl LogRow<'_> {
    pub fn payload_bytes(&self) -> usize {
        let base = self
            .args
            .bytes
            .saturating_add(self.stack.len())
            .saturating_add(self.defs.byte_len());
        self.context.iter().fold(base, |n, (key, value)| {
            n.saturating_add(key.len()).saturating_add(value.len())
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Severity {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

/// Returning `Ok` accepts every field; returning `Err` accepts none.
pub trait Sink {
    /// Qualifies references to exception definitions in this recording.
    fn execution_guid(&self) -> Option<NonZeroU128> {
        None
    }
    fn accept(&mut self, row: LogRow<'_>) -> io::Result<()>;
    fn flush(&mut self) -> io::Result<()>;
}

/// A sink that can admit independent producers concurrently. Each producer
/// sends its own first-use schema and statement definitions. Flush is exclusive.
pub trait ConcurrentSink: Sink + Send + Sync {
    fn accept_shared(&self, row: LogRow<'_>) -> io::Result<()>;
}

pub(crate) struct Layout {
    template: StatementTemplate,
    key: String,
    severity: Option<Severity>,
}

impl Layout {
    fn compile(stmt: &crate::statement::Resolved) -> Result<Self, String> {
        // Today's macro emits the immutable template as JSON. Decode this static
        // metadata once per linked callsite, never an occurrence or its arguments.
        let template: StatementTemplate =
            serde_json::from_slice(&stmt.template).map_err(|e| e.to_string())?;
        let severity = match template.attrs.get("log.level").map(String::as_str) {
            Some("TRACE") => Some(Severity::Trace),
            Some("DEBUG") => Some(Severity::Debug),
            Some("INFO") => Some(Severity::Info),
            Some("WARN") => Some(Severity::Warn),
            Some("ERROR") => Some(Severity::Error),
            _ => None,
        };
        Ok(Self {
            template,
            key: format!("{}{}", crate::STATEMENT_PREFIX, stmt.id),
            severity,
        })
    }
}

/// Synchronous scoped logger for strings, unsigned integers in OTLP's signed
/// range, and qualified references to records and published entities.
/// Unsupported records are rejected whole.
#[must_use = "start the logger and flush it before dropping it"]
pub struct Logger<S: Sink> {
    sink: S,
    encoder: Encoder,
    startup: Option<io::Result<()>>,
}

struct Encoder {
    guid: Option<NonZeroU128>,
    scratch: HeapBuffer,
    max_record_bytes: NonZeroUsize,
    def_lengths: Vec<(usize, usize)>,
    map_lengths: Vec<usize>,
    accepted: Accepted,
}

impl<S: Sink> Drop for Logger<S> {
    fn drop(&mut self) {
        if let Err(e) = self.sink.flush() {
            crate::__private::report(Err(e));
        }
    }
}

impl<S: Sink> Logger<S> {
    pub fn new(sink: S, max_record_bytes: NonZeroUsize) -> Self {
        Self {
            encoder: Encoder::new(max_record_bytes, sink.execution_guid()),
            sink,
            startup: None,
        }
    }

    pub fn start(&mut self) -> io::Result<()> {
        if let Some(result) = &self.startup {
            return startup_result(result);
        }
        self.startup = Some(Ok(()));
        let result = self.with_default(announce);
        if let Err(e) = &result {
            self.startup = Some(Err(io::Error::new(e.kind(), e.to_string())));
        }
        result
    }

    pub fn with_default<R>(&mut self, f: impl FnOnce() -> R) -> R {
        let logger = RefCell::new(self);
        CURRENT.set(
            &|statement, stack, args| {
                let mut logger = logger
                    .try_borrow_mut()
                    .map_err(|_| io::Error::other("scoped logger is already in use"))?;
                if logger.startup.is_none() {
                    return unstarted(statement, args);
                }
                logger.write(statement, stack?, args).map(Some)
            },
            f,
        )
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.sink.flush()
    }

    fn write(
        &mut self,
        stmt: &Statement,
        stack: &[u64],
        args: EventArgs<'_>,
    ) -> io::Result<RecordAddress> {
        self.encoder
            .write(stmt, stack, args, |row| self.sink.accept(row))
    }
}

impl Encoder {
    fn new(max_record_bytes: NonZeroUsize, guid: Option<NonZeroU128>) -> Self {
        Self {
            guid,
            scratch: HeapBuffer::with_capacity_and_limit(
                2048.min(max_record_bytes.get()),
                max_record_bytes.get(),
            ),
            accepted: Accepted::default(),
            def_lengths: Vec::new(),
            map_lengths: Vec::new(),
            max_record_bytes,
        }
    }

    fn write(
        &mut self,
        stmt: &Statement,
        stack: &[u64],
        args: EventArgs<'_>,
        accept: impl FnOnce(LogRow<'_>) -> io::Result<()>,
    ) -> io::Result<RecordAddress> {
        context::with_current(|cx| {
            let cause = match args.kind {
                EventKind::Exception(e) => e
                    .cause
                    .map(|target| (&crate::schema::exception_cause, target)),
                _ => None,
            };
            let mut reporting = None;
            for (role, target) in args.failures().chain(cause) {
                let reference = crate::GlobalEntityRef::from(exception_address(self.guid, target)?);
                let current = reporting.get_or_insert_with(|| cx.clone());
                if current.get(role)?.is_some() {
                    return Err(io::Error::other("duplicate exception role"));
                }
                current.insert(role.context(&reference)?);
            }
            self.write_scoped(reporting.as_ref().unwrap_or(cx), stmt, stack, args, accept)
        })
    }

    fn write_scoped(
        &mut self,
        cx: &crate::Context,
        stmt: &Statement,
        stack: &[u64],
        args: EventArgs<'_>,
        accept: impl FnOnce(LogRow<'_>) -> io::Result<()>,
    ) -> io::Result<RecordAddress> {
        let roles = ContextAttrs::new(cx.entries())?;
        let span = match args.kind {
            EventKind::SpanStart(s) => Some((s.ids(), s.flags())),
            EventKind::Ordinary | EventKind::Definition(_) | EventKind::Exception(_) => {
                cx.span().map(|s| {
                    (
                        crate::OtelSpanIds {
                            trace_id: s.trace_id(),
                            span_id: s.span_id(),
                        },
                        s.propagation().flags,
                    )
                })
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "OTAP output does not yet support explicit carrier records",
                ));
            }
        };
        let keys = &stmt.arg_keys;
        let stmt = stmt.resolve()?;
        let plan = stmt
            .otap
            .get_or_init(|| Layout::compile(stmt))
            .as_ref()
            .map_err(|e| io::Error::other(e.clone()))?;
        let statement = signed(stmt.id)?;
        let timestamp_ns = signed(args.timestamp()?)?;
        with_record(|record| {
            let address = RecordAddress::new(record.thread.id, record.seq)
                .ok_or_else(|| io::Error::other("zero native thread ID"))?;
            signed(record.seq)?;
            signed(record.thread.id)?;
            let first = !self.accepted.statements.contains(&stmt.id);
            let mut pending = Pending::default();
            for entry in cx.entries() {
                pending.schema(&self.accepted, entry.data().attribute);
                pending.schema(&self.accepted, entry.data().relation);
            }
            if first {
                for &index in &stmt.definitions {
                    pending.schema(&self.accepted, index);
                }
            }
            pending.schema(&self.accepted, record.record_relation);
            pending.entity(&self.accepted, record, record.thread)?;
            if let EventKind::Definition(e) = args.kind {
                pending.schema(&self.accepted, e.relation);
            }
            if matches!(args.kind, EventKind::Exception(_))
                || args
                    .values
                    .iter()
                    .any(|v| matches!(v, Value::Exception(..)))
            {
                pending.schema(
                    &self.accepted,
                    runtime()
                        .relation(crate::schema::exception.__meta())
                        .map_err(io::Error::other)?,
                );
            }
            if let EventKind::SpanStart(s) = args.kind {
                for &index in &s.attribute_schema {
                    pending.schema(&self.accepted, index);
                }
                pending.schema(&self.accepted, s.entities.span.relation);
                pending.schema(&self.accepted, s.entities.trace.entity().relation);
            }
            self.scratch.clear();
            for &pc in stack {
                signed(pc)?;
            }
            encode(&mut self.scratch, stack)?;
            let stack_end = self.scratch.as_slice().len();
            self.def_lengths.clear();
            for &i in &pending.schema {
                let def = &runtime().definitions[i];
                stage_def(
                    &mut self.scratch,
                    &mut self.def_lengths,
                    &def.key,
                    &def.definition,
                )?;
            }
            if !pending.entities.is_empty() {
                #[derive(Serialize)]
                struct Thread<'a> {
                    #[serde(skip_serializing_if = "Option::is_none")]
                    name: Option<&'a str>,
                }
                stage_def(
                    &mut self.scratch,
                    &mut self.def_lengths,
                    &record.thread.payload.key,
                    &Thread {
                        name: std::thread::current().name(),
                    },
                )?;
            }
            if first {
                stage_def(
                    &mut self.scratch,
                    &mut self.def_lengths,
                    &plan.key,
                    &plan.template,
                )?;
            }
            let catalog_len = self.def_lengths.len();
            if let EventKind::Exception(e) = args.kind {
                // The cause is a qualified context link on this definition record.
                stage_def(
                    &mut self.scratch,
                    &mut self.def_lengths,
                    &format!("exception:{}", e.id),
                    &serde_json::Map::<String, serde_json::Value>::new(),
                )?;
            }
            if let EventKind::Definition(e) = args.kind {
                let body: serde_json::Value =
                    serde_json::from_str(e.encoded_body()).map_err(crate::json_error)?;
                stage_def(
                    &mut self.scratch,
                    &mut self.def_lengths,
                    &e.payload.key,
                    &body,
                )?;
            }
            if let EventKind::SpanStart(s) = args.kind {
                // A fresh start defines its own identity. The end uses the owner's
                // native IDs; no writer-side history of completed spans is needed.
                if !s.has_parent() {
                    stage_def(
                        &mut self.scratch,
                        &mut self.def_lengths,
                        &s.entities.trace.entity().payload.key,
                        &serde_json::Map::<String, serde_json::Value>::new(),
                    )?;
                }
                stage_def(
                    &mut self.scratch,
                    &mut self.def_lengths,
                    &s.entities.span.payload.key,
                    &s.creation_fields,
                )?;
            }
            let (args, bytes) = ScalarArgs::stage(
                keys,
                args.values,
                record.record_relation,
                self.guid,
                &mut self.scratch,
                &mut self.map_lengths,
            )?;
            let row = LogRow {
                address,
                timestamp_ns,
                statement,
                severity: plan.severity,
                span,
                context: roles,
                args,
                stack: &bytes[..stack_end],
                defs: DefinitionAttrs {
                    bytes: &bytes[stack_end..],
                    lengths: &self.def_lengths,
                    catalog_len,
                },
            };
            if row.payload_bytes() > self.max_record_bytes.get() {
                return Err(io::Error::new(
                    io::ErrorKind::StorageFull,
                    "record exceeds OTAP record payload budget",
                ));
            }
            accept(row)?;
            if first {
                self.accepted.statements.insert(stmt.id);
            }
            pending.commit(&mut self.accepted, record);
            Ok(address)
        })
    }
}

fn signed(n: u64) -> io::Result<i64> {
    i64::try_from(n).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "outside the OTLP signed integer range",
        )
    })
}

fn encode<T: Serialize + ?Sized>(buf: &mut HeapBuffer, value: &T) -> io::Result<()> {
    serde_cbor::to_writer(buf, &value).map_err(io::Error::other)
}

fn stage_def(
    buf: &mut HeapBuffer,
    lengths: &mut Vec<(usize, usize)>,
    key: &str,
    value: &impl Serialize,
) -> io::Result<()> {
    let start = buf.as_slice().len();
    buf.write_all(DEFINITION_NAMESPACE.as_bytes())?;
    buf.write_all(b".")?;
    buf.write_all(key.as_bytes())?;
    let split = buf.as_slice().len();
    encode(buf, value)?;
    lengths.push((split - start, buf.as_slice().len() - split));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charge_the_complete_reference_map_to_the_payload_budget() {
        let target = crate::GlobalRecordRef {
            guid: 1u128.try_into().unwrap(),
            record: RecordAddress::new(1, 0).unwrap(),
        };
        let values = [Value::GlobalRecord(None, &target), Value::String("x")];
        let keys = &["args.0", "args.1"].map(Cow::Borrowed);
        let map =
            serde_cbor::to_vec(&std::collections::BTreeMap::from([("$ref", target)])).unwrap();
        let mut lengths = Vec::new();
        let mut scratch = HeapBuffer::with_capacity_and_limit(0, map.len());
        let (args, _) =
            ScalarArgs::stage(keys, &values, 0, None, &mut scratch, &mut lengths).unwrap();
        assert_eq!(args.bytes, keys[0].len() + keys[1].len() + map.len() + 1);
        // The string value and the keys are borrowed, but the entire map
        // (not just the address text) must fit the remaining staging buffer.
        let mut short = HeapBuffer::with_capacity_and_limit(0, map.len() - 1);
        assert!(ScalarArgs::stage(keys, &values, 0, None, &mut short, &mut lengths).is_err());
    }

    /// Scenario: a published symbol bundle is mentioned both directly and in context.
    /// Guarantees: both borrow the same map, charged in full even beside staged fields.
    #[test]
    fn published_entity_maps_share_the_limit_with_prior_fields() {
        let target = crate::GlobalEntityRef::new(
            crate::GlobalRecordRef {
                guid: 17u128.try_into().unwrap(),
                record: RecordAddress::new(9, 3).unwrap(),
            },
            "log.symbol_bundle:~/#%".into(),
        );
        let values = [Value::GlobalEntity(
            &crate::schema::recorded_symbols,
            &target,
        )];
        let map = serde_cbor::to_vec(&Reference {
            target: &target.to_string(),
        })
        .unwrap();
        let mut lengths = Vec::new();
        let mut scratch = HeapBuffer::with_capacity_and_limit(0, map.len() + 1);
        scratch.write_all(b"ab").unwrap();
        let keys = &[Cow::Borrowed("args.0")];
        assert!(ScalarArgs::stage(keys, &values, 0, None, &mut scratch, &mut lengths).is_err());
        scratch.truncate(1);
        let (args, prefix) =
            ScalarArgs::stage(keys, &values, 0, None, &mut scratch, &mut lengths).unwrap();
        assert_eq!(prefix, b"a");
        assert_eq!(args.bytes, "args.0".len() + map.len());
        let Some(("args.0", Scalar::Kvlist(bytes))) = args.iter().next() else {
            panic!("missing published reference");
        };
        assert_eq!(bytes, map);
        assert!(std::ptr::eq(bytes, target.otap()));
        let binding = crate::schema::recorded_symbols.context(&target).unwrap();
        let roles = ContextAttrs::new(std::slice::from_ref(&binding)).unwrap();
        assert!(std::ptr::eq(bytes, roles.iter().next().unwrap().1));
    }

    /// Scenario: a statement interleaves published entities with raw record addresses.
    /// Guarantees: each map counts toward the limit and retains its position.
    #[test]
    fn borrowed_and_staged_maps_share_one_budget() {
        let origin = crate::GlobalRecordRef {
            guid: 17u128.try_into().unwrap(),
            record: RecordAddress::new(9, 3).unwrap(),
        };
        let target = crate::GlobalEntityRef::new(origin, "log.symbol_bundle:1".into());
        let entity = Value::GlobalEntity(&crate::schema::recorded_symbols, &target);
        let values = [entity, Value::GlobalRecord(None, &origin), entity];
        let record = serde_cbor::to_vec(&Reference { target: &origin }).unwrap();
        let total = target.otap().len() * 2 + record.len();
        let keys = &["args.0", "args.1", "args.2"].map(Cow::Borrowed);
        let mut lengths = Vec::new();
        let mut short = HeapBuffer::with_capacity_and_limit(0, total - 1);
        assert!(ScalarArgs::stage(keys, &values, 0, None, &mut short, &mut lengths).is_err());
        let mut scratch = HeapBuffer::with_capacity_and_limit(0, total);
        let (args, _) =
            ScalarArgs::stage(keys, &values, 0, None, &mut scratch, &mut lengths).unwrap();
        assert_eq!(
            args.bytes,
            total + keys.iter().map(|k| k.len()).sum::<usize>()
        );
        for ((_, value), expected) in args.iter().zip([target.otap(), &record, target.otap()]) {
            assert!(matches!(value, Scalar::Kvlist(bytes) if bytes == expected));
        }
    }
}
