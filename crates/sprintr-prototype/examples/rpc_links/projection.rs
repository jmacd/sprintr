// SPDX-License-Identifier: Apache-2.0

//! Experimental OTLP trace carrier for the two-peer fixture, not a tracing SDK.

use super::{invalid, read_log, record_arguments};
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
use sprintr_prototype::{
    GlobalRecordRef, IdentityValue, Message, OtelEncoding, OtelSpanIds, Renderer, STATEMENT,
};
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

// Read-only compatibility with rpc/1. New writers declare none of these roles.
fn legacy_encoding(event: &Message, reader: &Renderer) -> io::Result<OtelEncoding> {
    let role_values = |role: &str| -> io::Result<Vec<IdentityValue>> {
        let binding = event
            .context
            .get(role)
            .ok_or_else(|| invalid(format!("missing OTel encoding and legacy {role}")))?;
        let mut components = reader
            .identity_components(&binding.entity)
            .map_err(invalid)?;
        if components.len() != 1 {
            return Err(invalid("unexpected legacy identity scope"));
        }
        Ok(components.pop().unwrap().values)
    };
    let role_ids = |role: &str| -> io::Result<OtelSpanIds> {
        let values = role_values(role)?;
        let [IdentityValue::String(trace), IdentityValue::String(span)] = values.as_slice() else {
            return Err(invalid("invalid legacy ID pair"));
        };
        serde_json::from_value(serde_json::json!({"trace_id":trace,"span_id":span}))
            .map_err(invalid)
    };
    let stmt = reader
        .statement(event.attrs[STATEMENT])
        .expect("accepted statement");
    let observation = match (
        stmt.attrs.get("log.kind").map(String::as_str),
        event.span_links().map_err(invalid)?,
    ) {
        (Some("SPAN_START"), Some(links)) => OtelSpanIds {
            trace_id: links.root.id,
            span_id: links.current.id,
        },
        (Some("SPAN_END"), Some(links)) => {
            let values = role_values("rpc.close_marker")?;
            let [IdentityValue::String(end)] = values.as_slice() else {
                return Err(invalid("invalid legacy end marker"));
            };
            serde_json::from_value(
                serde_json::json!({"trace_id":format!("{:032x}",links.root.id),"span_id":end}),
            )
            .map_err(invalid)?
        }
        _ => role_ids("rpc.observation_ids")?,
    };
    let mut encoding = OtelEncoding::new(observation);
    let links = record_arguments(event, stmt, reader)?;
    if links.len() != usize::from(event.context.contains_key("rpc.peer_ids")) {
        return Err(invalid("legacy peer ID count mismatch"));
    }
    if let Some((_, _, target)) = links.first() {
        encoding.links.insert(*target, role_ids("rpc.peer_ids")?);
    }
    Ok(encoding)
}

fn project(address: GlobalRecordRef, event: &Message, reader: &Renderer) -> io::Result<Span> {
    let stmt = reader
        .statement(event.attrs[STATEMENT])
        .expect("accepted statement");
    let active = event.span_links().map_err(invalid)?;
    let phase = stmt.attrs.get("log.kind").map(String::as_str);
    let legacy;
    let (encoding, profile) = match &event.otel {
        Some(encoding) => (encoding, "rpc/2"),
        None => {
            legacy = legacy_encoding(event, reader)?;
            (&legacy, "rpc/1")
        }
    };
    let ids = encoding.observation;
    let mut span = Span {
        trace_id: ids.trace_id.get().to_be_bytes().to_vec(),
        span_id: ids.span_id.get().to_be_bytes().to_vec(),
        name: "sprintr.record".into(),
        kind: 1,
        start_time_unix_nano: event.timestamp,
        end_time_unix_nano: event.timestamp,
        attributes: vec![
            text("sprintr.profile", profile),
            text("log.address", address.to_string()),
            uint("log.record", address.record.sequence()),
            uint("log.statement", event.attrs[STATEMENT]),
        ],
        ..Default::default()
    };
    if let Some(state) = &encoding.propagation {
        span.flags = u32::from(state.flags);
        if let Some(header) = &state.tracestate {
            span.trace_state = header.as_str().to_owned();
        }
    }
    if let Some(links) = active {
        if ids.trace_id != links.root.id
            || (phase == Some("SPAN_START") && ids.span_id != links.current.id)
        {
            return Err(invalid("observation and logical span identities disagree"));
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
        let shared_ids = OtelSpanIds::from_span(&shared).map_err(invalid)?;
        let parent = shared_ids.span_id.get().to_be_bytes();
        if ids.trace_id != shared_ids.trace_id
            || (!span.parent_span_id.is_empty() && span.parent_span_id != parent)
        {
            return Err(invalid(
                "shared RPC context conflicts with observation parent",
            ));
        }
        span.parent_span_id = parent.to_vec();
        span.attributes.extend([
            text("rpc.context.origin", shared.origin.to_string()),
            text("rpc.context.key", shared.key),
        ]);
    }
    let links = record_arguments(event, stmt, reader)?;
    if links
        .iter()
        .map(|(_, _, target)| target)
        .collect::<BTreeSet<_>>()
        .len()
        != encoding.links.len()
    {
        return Err(invalid(
            "fixture requires one peer ID pair per linked record",
        ));
    }
    for (role, path, target) in links {
        let peer = encoding
            .links
            .get(&target)
            .ok_or_else(|| invalid(format!("missing encoding for record link {target}")))?;
        span.links.push(Link {
            trace_id: peer.trace_id.get().to_be_bytes().to_vec(),
            span_id: peer.span_id.get().to_be_bytes().to_vec(),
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
