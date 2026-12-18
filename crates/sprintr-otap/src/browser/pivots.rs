// SPDX-License-Identifier: Apache-2.0

use datafusion::{
    arrow::{
        array::{
            Array, BinaryArray, ListArray, ListBuilder, StringArray, StringBuilder, StructBuilder,
        },
        datatypes::{DataType, Field, Fields},
    },
    common::DataFusionError,
    logical_expr::{ColumnarValue, Volatility, create_udf},
    prelude::SessionContext,
};
use sprintr_prototype::{
    RelationDefinition, StatementTemplate,
    format::{self, Part},
    otap::otap_arg_key,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Read names from the statement, not from example data or from the position
/// alone: args.0 may have a different role at every callsite.
pub fn register(ctx: &SessionContext) {
    ctx.register_udf(create_udf(
        "sprintr_relation_shape",
        vec![DataType::Binary],
        DataType::Utf8,
        Volatility::Immutable,
        Arc::new(|args| {
            let arrays = ColumnarValue::values_to_arrays(args)?;
            let input = arrays[0]
                .as_any()
                .downcast_ref::<BinaryArray>()
                .ok_or_else(|| DataFusionError::Execution("expected a CBOR relation".into()))?;
            let mut out = StringBuilder::new();
            for bytes in input {
                let bytes = bytes.ok_or_else(|| {
                    DataFusionError::Execution("missing relation declaration".into())
                })?;
                let mut def: RelationDefinition = serde_cbor::from_slice(bytes)
                    .map_err(|e| DataFusionError::Execution(e.to_string()))?;
                // Descriptions may differ without changing a role's type or identity layout.
                def.desc.clear();
                out.append_value(
                    serde_json::to_string(&def)
                        .map_err(|e| DataFusionError::Execution(e.to_string()))?,
                );
            }
            Ok(ColumnarValue::Array(Arc::new(out.finish())))
        }),
    ));
    let strings = DataType::new_list(DataType::Utf8, true);
    ctx.register_udf(create_udf(
        "sprintr_global_types",
        vec![strings.clone()],
        strings,
        Volatility::Immutable,
        Arc::new(|args| {
            let arrays = ColumnarValue::values_to_arrays(args)?;
            let schemas = arrays[0]
                .as_any()
                .downcast_ref::<ListArray>()
                .ok_or_else(|| DataFusionError::Execution("expected relation schemas".into()))?;
            let mut out = ListBuilder::new(StringBuilder::new());
            for schema in schemas.iter() {
                let schema = schema
                    .ok_or_else(|| DataFusionError::Execution("missing relation schema".into()))?;
                let entries = schema
                    .as_any()
                    .downcast_ref::<StringArray>()
                    .ok_or_else(|| {
                        DataFusionError::Execution("expected relation declarations".into())
                    })?;
                let mut relations = BTreeMap::new();
                for entry in entries {
                    let entry = entry.ok_or_else(|| {
                        DataFusionError::Execution("missing relation declaration".into())
                    })?;
                    // Relation names cannot contain ':'. The rest is the complete CBOR declaration.
                    let (name, raw) = entry.split_once(':').ok_or_else(|| {
                        DataFusionError::Execution("missing relation name".into())
                    })?;
                    let bytes =
                        hex::decode(raw).map_err(|e| DataFusionError::Execution(e.to_string()))?;
                    let def: RelationDefinition = serde_cbor::from_slice(&bytes)
                        .map_err(|e| DataFusionError::Execution(e.to_string()))?;
                    def.validate(name)
                        .map_err(|e| DataFusionError::Execution(e.to_string()))?;
                    if relations.get(name).is_some_and(|old| old != &def) {
                        return Err(DataFusionError::Execution(format!(
                            "conflicting declarations for {name}"
                        )));
                    }
                    relations.insert(name.to_owned(), def);
                }
                for name in relations.keys() {
                    if RelationDefinition::global_identity(name, &relations)
                        .map_err(|e| DataFusionError::Execution(e.to_string()))?
                    {
                        out.values().append_value(name);
                    }
                }
                out.append(true);
            }
            Ok(ColumnarValue::Array(Arc::new(out.finish())))
        }),
    ));
    let properties = Fields::from(vec![
        Field::new("name", DataType::Utf8, false),
        Field::new("value", DataType::Utf8, false),
    ]);
    ctx.register_udf(create_udf(
        "sprintr_span_properties",
        vec![DataType::Binary],
        DataType::new_list(DataType::Struct(properties.clone()), true),
        Volatility::Immutable,
        Arc::new(move |args| {
            #[derive(serde::Deserialize)]
            struct SpanDefinition {
                #[serde(default)]
                attributes: BTreeMap<String, serde_json::Value>,
            }
            let arrays = ColumnarValue::values_to_arrays(args)?;
            let input = arrays[0]
                .as_any()
                .downcast_ref::<BinaryArray>()
                .ok_or_else(|| {
                    DataFusionError::Execution("expected a CBOR span definition".into())
                })?;
            let mut out =
                ListBuilder::new(StructBuilder::from_fields(properties.clone(), input.len()));
            for bytes in input {
                if let Some(bytes) = bytes {
                    let span: SpanDefinition = serde_cbor::from_slice(bytes).map_err(|e| {
                        DataFusionError::Execution(format!("invalid span definition: {e}"))
                    })?;
                    for (name, value) in span.attributes {
                        let b = out.values();
                        b.field_builder::<StringBuilder>(0)
                            .expect("name")
                            .append_value(name);
                        let value = match value {
                            serde_json::Value::String(s) => s,
                            other => other.to_string(),
                        };
                        b.field_builder::<StringBuilder>(1)
                            .expect("value")
                            .append_value(value);
                        b.append(true);
                    }
                }
                out.append(bytes.is_some());
            }
            Ok(ColumnarValue::Array(Arc::new(out.finish())))
        }),
    ));
    let fields = Fields::from(vec![
        Field::new("name", DataType::Utf8, false),
        Field::new("slot", DataType::Utf8, true),
        Field::new("literal", DataType::Utf8, true),
        Field::new("arg_label", DataType::Utf8, true),
    ]);
    ctx.register_udf(create_udf(
        "sprintr_bindings",
        vec![DataType::Binary],
        DataType::new_list(DataType::Struct(fields.clone()), true),
        Volatility::Immutable,
        Arc::new(move |args| {
            let arrays = ColumnarValue::values_to_arrays(args)?;
            let input = arrays[0]
                .as_any()
                .downcast_ref::<BinaryArray>()
                .ok_or_else(|| DataFusionError::Execution("expected a CBOR statement".into()))?;
            let mut out = ListBuilder::new(StructBuilder::from_fields(fields.clone(), input.len()));
            for bytes in input {
                if let Some(bytes) = bytes {
                    let t: StatementTemplate = serde_cbor::from_slice(bytes).map_err(|e| {
                        DataFusionError::Execution(format!("invalid statement: {e}"))
                    })?;
                    let b = out.values();
                    let mut append =
                        |name: &str,
                         slot: Option<&str>,
                         literal: Option<&str>,
                         arg_label: Option<&str>| {
                            b.field_builder::<StringBuilder>(0)
                                .expect("name")
                                .append_value(name);
                            b.field_builder::<StringBuilder>(1)
                                .expect("slot")
                                .append_option(slot);
                            b.field_builder::<StringBuilder>(2)
                                .expect("literal")
                                .append_option(literal);
                            b.field_builder::<StringBuilder>(3)
                                .expect("arg_label")
                                .append_option(arg_label);
                            b.append(true);
                        };
                    for (name, literal) in t.attrs {
                        append(&name, None, Some(&literal), None);
                    }
                    let mut bound = BTreeSet::new();
                    for (name, binding) in t.refs.into_iter().flatten() {
                        bound.insert(binding.argument);
                        append(&name, Some(&otap_arg_key(binding.argument)), None, None);
                    }
                    let parts = format::parse(&t.msg)
                        .map_err(|e| DataFusionError::Execution(e.to_string()))?;
                    for (i, f) in parts
                        .into_iter()
                        .filter_map(|p| match p {
                            Part::Field(f) => Some(f),
                            _ => None,
                        })
                        .enumerate()
                    {
                        if !bound.contains(&i) {
                            let slot = otap_arg_key(i);
                            append(&slot, Some(&slot), None, Some(&f.name));
                        }
                    }
                }
                out.append(bytes.is_some());
            }
            Ok(ColumnarValue::Array(Arc::new(out.finish())))
        }),
    ));
}
