// SPDX-License-Identifier: Apache-2.0

//! Experimental OTLP trace carrier for the two-peer fixture, not a tracing SDK.

use super::{
    NativeIds, close_marker, invalid, observation_ids, peer_ids, read_log, record_arguments,
};
use opentelemetry_proto::tonic::{
    collector::trace::v1::ExportTraceServiceRequest,
    common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value::Value as Scalar},
    resource::v1::Resource,
    trace::v1::{
        ResourceSpans, ScopeSpans, Span,
        span::{Event, Link},
    },
};
use prost::Message as _;
use serde_json::Value;
use sprintr_prototype::{GlobalRecordRef, IdentityValue, Message, Renderer, STATEMENT};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
};

fn kv(key: &str, value: Scalar) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue { value: Some(value) }),
        ..Default::default()
    }
}
fn text(key: &str, s: impl Into<String>) -> KeyValue {
    kv(key, Scalar::StringValue(s.into()))
}
// OTLP AnyValue has signed int64, not uint64. Keep the full unsigned range;
// SQL can cast either the integer column or the decimal escape.
fn uint(key: &str, n: u64) -> KeyValue {
    i64::try_from(n).map_or_else(
        |_| text(key, n.to_string()),
        |i| kv(key, Scalar::IntValue(i)),
    )
}

fn native(event: &Message, reader: &Renderer, role: &str) -> io::Result<NativeIds> {
    let key = &event
        .context
        .get(role)
        .ok_or_else(|| {
            invalid(format!(
                "missing {role}; capture new RPC recordings with native IDs"
            ))
        })?
        .entity;
    let ids = reader.identity_components(key).map_err(invalid)?;
    let [component] = ids.as_slice() else {
        return Err(invalid("unexpected OTel identity scope"));
    };
    let [IdentityValue::String(trace), IdentityValue::String(span)] = component.values.as_slice()
    else {
        return Err(invalid("expected a trace/span ID pair"));
    };
    Ok(NativeIds {
        trace_id: trace.clone(),
        span_id: span.clone(),
    })
}

fn child(path: &str, token: &str) -> String {
    let mut path = format!("{path}/");
    sprintr_message::push_pointer_token(&mut path, token);
    path
}

// Emit the container marker too: an empty array and an empty object differ.
fn flatten(span: &mut Span, name: &str, path: &str, node: &Value) -> io::Result<()> {
    let (kind, value) = match node {
        Value::Array(_) => ("array", None),
        Value::Object(_) => ("object", None),
        Value::Null => ("null", None),
        Value::String(s) => ("string", Some(text("value", s))),
        Value::Bool(b) => ("bool", Some(kv("value", Scalar::BoolValue(*b)))),
        Value::Number(n) if n.is_u64() => ("u64", Some(uint("value", n.as_u64().unwrap()))),
        Value::Number(n) if n.is_i64() => (
            "i64",
            Some(kv("value", Scalar::IntValue(n.as_i64().unwrap()))),
        ),
        Value::Number(n) => (
            "f64",
            Some(kv(
                "value",
                Scalar::DoubleValue(n.as_f64().ok_or_else(|| invalid("invalid numeric value"))?),
            )),
        ),
    };
    let mut attributes = vec![text("path", path), text("type", kind)];
    attributes.extend(value);
    span.events.push(Event {
        time_unix_nano: span.start_time_unix_nano,
        name: name.into(),
        attributes,
        ..Default::default()
    });
    match node {
        Value::Object(obj) => {
            for (k, v) in obj {
                flatten(span, name, &child(path, k), v)?;
            }
        }
        Value::Array(arr) => {
            for (i, v) in arr.iter().enumerate() {
                flatten(span, name, &child(path, &i.to_string()), v)?;
            }
        }
        _ => (),
    }
    Ok(())
}

fn project(address: GlobalRecordRef, event: &Message, reader: &Renderer) -> io::Result<Span> {
    let stmt = reader
        .statement(event.attrs[STATEMENT])
        .expect("accepted statement");
    let active = event.span_links().map_err(invalid)?;
    let phase = stmt.attrs.get("log.kind").map(String::as_str);
    let ids = match (phase, active) {
        (Some("SPAN_START"), Some(links)) => NativeIds {
            trace_id: format!("{:032x}", links.root.id),
            span_id: format!("{:016x}", links.current.id),
        },
        (Some("SPAN_END"), Some(links)) => {
            let key = &event
                .context
                .get(close_marker.name())
                .ok_or_else(|| invalid("missing end carrier"))?
                .entity;
            let identity = reader.identity_components(key).map_err(invalid)?;
            let [IdentityValue::String(id)] = identity[0].values.as_slice() else {
                return Err(invalid("invalid end carrier"));
            };
            NativeIds {
                trace_id: format!("{:032x}", links.root.id),
                span_id: id.clone(),
            }
        }
        _ => native(event, reader, observation_ids.name())?,
    };
    let (trace_id, span_id) = ids.bytes()?;
    let mut span = Span {
        trace_id,
        span_id,
        name: "sprintr.record".into(),
        kind: 1,
        start_time_unix_nano: event.timestamp,
        end_time_unix_nano: event.timestamp,
        attributes: vec![
            text("sprintr.profile", "rpc/1"),
            text("log.address", address.to_string()),
            uint("log.record", address.record.sequence()),
            uint("log.statement", event.attrs[STATEMENT]),
        ],
        ..Default::default()
    };
    if let Some(links) = active {
        if ids.trace_id != format!("{:032x}", links.root.id) {
            return Err(invalid("observation and active span disagree on trace"));
        }
        let addr = |record| {
            GlobalRecordRef {
                guid: address.guid,
                record,
            }
            .to_string()
        };
        let parent = if phase == Some("SPAN_START") {
            links.parent.map(|p| p.id)
        } else {
            Some(links.current.id)
        };
        if let Some(parent) = parent {
            span.parent_span_id = parent.get().to_be_bytes().to_vec();
        }
        span.attributes.extend([
            text("sprintr.span.start", addr(links.current.address)),
            text("sprintr.trace.root", addr(links.root.address)),
            text("sprintr.span.id", format!("{:016x}", links.current.id)),
            text("sprintr.trace.id", format!("{:032x}", links.root.id)),
            text(
                "sprintr.span.phase",
                match phase {
                    Some("SPAN_START") => "start",
                    Some("SPAN_END") => "end",
                    _ => "member",
                },
            ),
        ]);
        if let Some(p) = links.parent {
            span.attributes
                .push(text("sprintr.span.parent", addr(p.address)));
        }
    }
    span.attributes
        .extend(stmt.attrs.iter().map(|(k, v)| text(k, v)));
    span.attributes
        .extend(event.context.iter().map(|(k, v)| text(k, &v.entity)));
    if let Some(binding) = event.context.get(super::rpc_context.name()) {
        let shared = binding
            .external()
            .map_err(invalid)?
            .ok_or_else(|| invalid("RPC context must identify its origin"))?;
        let (trace, parent) = NativeIds::from_span(&shared)?.bytes()?;
        if span.trace_id != trace
            || (!span.parent_span_id.is_empty() && span.parent_span_id != parent)
        {
            return Err(invalid(
                "shared RPC context conflicts with observation parent",
            ));
        }
        span.parent_span_id = parent;
        span.attributes.extend([
            text("rpc.context.origin", shared.origin.to_string()),
            text("rpc.context.key", shared.key),
        ]);
    }
    let links = record_arguments(event, stmt, reader)?;
    if links.len() != usize::from(event.context.contains_key(peer_ids.name())) {
        return Err(invalid(
            "fixture requires one peer ID pair per linked record",
        ));
    }
    for (role, path, target) in links {
        let (trace_id, span_id) = native(event, reader, peer_ids.name())?.bytes()?;
        span.links.push(Link {
            trace_id,
            span_id,
            attributes: vec![
                text("role", role),
                text("path", path),
                text("target", target.to_string()),
            ],
            ..Default::default()
        });
    }
    for (i, arg) in event.args.iter().enumerate() {
        flatten(
            &mut span,
            "arg",
            &format!("#/args/{i}"),
            &serde_json::to_value(arg)?,
        )?;
    }
    for (key, def) in &event.defs {
        flatten(
            &mut span,
            "def",
            &sprintr_message::definition_fragment(key),
            &serde_json::to_value(def)?,
        )?;
    }
    for (i, r) in event.refs.iter().enumerate() {
        flatten(
            &mut span,
            "ref",
            &format!("#/refs/{i}"),
            &serde_json::to_value(r)?,
        )?;
    }
    for (i, pc) in event.stack.iter().enumerate() {
        span.events.push(Event {
            time_unix_nano: event.timestamp,
            name: "frame".into(),
            attributes: vec![uint("index", i as u64), uint("pc", *pc)],
            ..Default::default()
        });
    }
    Ok(span)
}

fn resource_spans(path: &str) -> io::Result<ResourceSpans> {
    let mut resource = None;
    let mut threads = BTreeMap::new();
    let mut seen = BTreeSet::new();
    read_log(path, |address, peer, event, reader, _| {
        resource.get_or_insert_with(|| Resource {
            attributes: vec![
                text("log.guid", format!("{:032x}", address.guid)),
                text("rpc.peer", peer),
            ],
            ..Default::default()
        });
        let thread = address.record.thread();
        let scope = threads.entry(thread).or_insert_with(|| {
            let mut attributes = vec![uint("log.thread", thread)];
            if let Some(sprintr_prototype::Definition::Entity(def)) =
                event.defs.get(&format!("log.thread:{thread}"))
                && let Some(name) = def.get("name").and_then(Value::as_str)
            {
                attributes.push(text("thread.name", name));
            }
            ScopeSpans {
                scope: Some(InstrumentationScope {
                    name: "sprintr".into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                    attributes,
                    ..Default::default()
                }),
                ..Default::default()
            }
        });
        let span = project(address, event, reader)?;
        if !seen.insert((span.trace_id.clone(), span.span_id.clone())) {
            return Err(invalid("duplicate native observation identity"));
        }
        scope.spans.push(span);
        Ok(())
    })?;
    Ok(ResourceSpans {
        resource,
        scope_spans: threads.into_values().collect(),
        ..Default::default()
    })
}

pub(super) fn export(paths: &[String]) -> io::Result<()> {
    let request = ExportTraceServiceRequest {
        resource_spans: paths
            .iter()
            .map(|p| resource_spans(p))
            .collect::<io::Result<_>>()?,
    };
    let mut out = io::stdout().lock();
    out.write_all(&request.encode_to_vec())?;
    out.flush()
}
