// SPDX-License-Identifier: Apache-2.0

//! Downstream inspection of the OTLP decoder's output. No SDK internals.

use otel_arrow_dfe_pdata::proto::opentelemetry::{
    common::v1::{AnyValue, KeyValue, any_value},
    logs::v1::LogsData,
};
use prost::Message as _;
use serde_json::{Map, Value, json};
use sprintr_prototype::Renderer;
use std::io;

fn object(entries: Vec<KeyValue>) -> io::Result<Map<String, Value>> {
    let mut result = Map::new();
    for kv in entries {
        if result
            .insert(kv.key, value(kv.value.unwrap_or_default())?)
            .is_some()
        {
            return Err(io::Error::other("duplicate OTLP attribute"));
        }
    }
    Ok(result)
}

fn value(v: AnyValue) -> io::Result<Value> {
    use any_value::Value::*;
    Ok(match v.value {
        None => Value::Null,
        Some(StringValue(v)) => v.into(),
        Some(IntValue(v)) => v.into(),
        Some(DoubleValue(v)) if v.is_finite() => v.into(),
        Some(BoolValue(v)) => v.into(),
        Some(ArrayValue(a)) => {
            Value::Array(a.values.into_iter().map(value).collect::<io::Result<_>>()?)
        }
        Some(KvlistValue(k)) => Value::Object(object(k.values)?),
        _ => {
            return Err(io::Error::other(
                "unexpected OTLP value in scalar recording",
            ));
        }
    })
}

fn attributes(map: &Map<String, Value>) -> Vec<Value> {
    map.iter()
        .map(|(name, value)| json!({ "name": name, "value": value }))
        .collect()
}

fn take_args(attrs: &mut Map<String, Value>) -> io::Result<Value> {
    let mut slots = Vec::new();
    attrs.retain(|key, value| {
        let Some(slot) = key.strip_prefix(sprintr_prototype::otap::OTAP_ARG_PREFIX) else {
            return true;
        };
        let i = slot.parse::<usize>().ok().filter(|i| i.to_string() == slot);
        slots.push((i, value.take()));
        false
    });
    if let Some(old) = attrs.remove("args") {
        if slots.is_empty() && old.is_array() {
            return Ok(old);
        }
        return Err(io::Error::other("invalid or mixed argument layouts"));
    }
    // Arrow attributes are unordered. Never allocate using an untrusted ordinal.
    slots.sort_unstable_by_key(|(i, _)| *i);
    slots
        .into_iter()
        .enumerate()
        .map(|(expected, (i, v))| {
            if i == Some(expected) {
                Ok(v)
            } else {
                Err(io::Error::other("invalid or missing args.<slot>"))
            }
        })
        .collect::<io::Result<Vec<_>>>()
        .map(Value::Array)
}

pub(super) fn inspect(
    bytes: &[u8],
    reader: &mut Renderer,
    samples: &mut Vec<Value>,
) -> io::Result<()> {
    for rs in LogsData::decode(bytes)
        .map_err(io::Error::other)?
        .resource_logs
    {
        let resource = object(
            rs.resource
                .ok_or_else(|| io::Error::other("missing resource"))?
                .attributes,
        )?;
        samples.push(json!({"resource":{"attributes":attributes(&resource)}}));
        for sl in rs.scope_logs {
            let scope = sl.scope.ok_or_else(|| io::Error::other("missing scope"))?;
            let attrs = object(scope.attributes)?;
            samples.push(json!({"instrumentation_scope":{"name":scope.name,"attributes":attributes(&attrs)}}));
            for record in sl.log_records {
                let mut a = object(record.attributes)?;
                samples.push(json!({"log":{"event_name":record.event_name,"severity_number":record.severity_number,
                    "severity_text":record.severity_text,"attributes":attributes(&a)}}));
                let mut msg = json!({"seq":a.remove("log.record"),"stmt":a.remove("log.statement"),
                    "thread":attrs.get("log.thread"),"ts":record.time_unix_nano, "args":take_args(&mut a)?});
                let mut defs = Map::new();
                let mut attrs = Map::new();
                for (key, value) in a {
                    if let Some(def) = key.strip_prefix("defs.") {
                        defs.insert(def.to_owned(), value);
                    } else if let Some(role) = key.strip_prefix("context.") {
                        attrs.insert(role.to_owned(), value);
                    } else {
                        attrs.insert(key, value);
                    }
                }
                if !defs.is_empty() {
                    msg["defs"] = defs.into();
                }
                msg["attrs"] = attrs.into();
                let text = reader
                    .render_body(&serde_json::from_value(msg)?)
                    .map_err(io::Error::other)?;
                println!("{text}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_uses_numeric_slots_and_rejects_gaps_and_aliases() {
        let mut attrs: Map<_, _> = (0..12)
            .rev()
            .map(|i| (format!("args.{i}"), json!(i)))
            .collect();
        assert_eq!(
            take_args(&mut attrs).unwrap(),
            json!((0..12).collect::<Vec<_>>())
        );
        assert_eq!(take_args(&mut attrs).unwrap(), json!([]));
        for key in [
            "args.1",
            "args.00",
            "args.+0",
            "args.",
            "args.99999999999999999999",
        ] {
            assert!(take_args(&mut Map::from_iter([(key.into(), json!(0))])).is_err());
        }
    }
}
