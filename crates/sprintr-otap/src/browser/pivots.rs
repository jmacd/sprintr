// SPDX-License-Identifier: Apache-2.0

use datafusion::{
    arrow::{
        array::{Array, BinaryArray, ListBuilder, StringBuilder, StructBuilder},
        datatypes::{DataType, Field, Fields},
    },
    common::DataFusionError,
    logical_expr::{ColumnarValue, Volatility, create_udf},
    prelude::SessionContext,
};
use sprintr_prototype::{
    StatementTemplate,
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
