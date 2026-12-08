// SPDX-License-Identifier: Apache-2.0

use datafusion::{
    arrow::{
        array::{Array, ListArray, StringArray, StringBuilder},
        datatypes::DataType,
    },
    common::DataFusionError,
    logical_expr::{ColumnarValue, Volatility, create_udf},
    prelude::SessionContext,
};
use sprintr_prototype::format::{self, Part, Spec};
use std::{fmt::Write as _, sync::Arc};

/// Render from the start's statement and positional arguments, never the end
/// message or a shortened UI preview. NULL template denotes a missing start.
pub fn register(ctx: &SessionContext) {
    ctx.register_udf(create_udf(
        "sprintr_span_name",
        vec![DataType::Utf8, DataType::new_list(DataType::Utf8, true)],
        DataType::Utf8,
        Volatility::Immutable,
        Arc::new(|args| {
            let arrays = ColumnarValue::values_to_arrays(args)?;
            let formats = arrays[0]
                .as_any()
                .downcast_ref::<StringArray>()
                .ok_or_else(|| DataFusionError::Execution("expected span format string".into()))?;
            let lists = arrays[1]
                .as_any()
                .downcast_ref::<ListArray>()
                .ok_or_else(|| DataFusionError::Execution("expected span argument list".into()))?;
            let mut out = StringBuilder::with_capacity(formats.len(), 0);
            let mut text = String::new();
            for (i, fmt) in formats.iter().enumerate() {
                let Some(fmt) = fmt else {
                    out.append_null();
                    continue;
                };
                let list = lists.is_valid(i).then(|| lists.value(i));
                let strings = list
                    .as_ref()
                    .and_then(|a| a.as_any().downcast_ref::<StringArray>());
                let mut values = strings.into_iter().flat_map(|a| a.iter());
                text.clear();
                for part in
                    format::parse(fmt).map_err(|e| DataFusionError::Execution(e.to_string()))?
                {
                    match part {
                        Part::Literal(s) => text.push_str(&s),
                        Part::Field(field) => {
                            let v = values.next().flatten().ok_or_else(|| {
                                DataFusionError::Execution(
                                    "missing or unsupported span name argument".into(),
                                )
                            })?;
                            match field.spec {
                                Spec::String => text.push_str(v),
                                Spec::Hex {
                                    alternate,
                                    zero_pad,
                                    width,
                                } => {
                                    let n: u64 = v.parse().map_err(|_| {
                                        DataFusionError::Execution(
                                            "invalid hex span argument".into(),
                                        )
                                    })?;
                                    match (alternate, zero_pad) {
                                        (true, true) => write!(text, "{n:#0width$x}"),
                                        (true, false) => write!(text, "{n:#width$x}"),
                                        (false, true) => write!(text, "{n:0width$x}"),
                                        (false, false) => write!(text, "{n:width$x}"),
                                    }
                                    .expect("String")
                                }
                            }
                        }
                    }
                }
                if values.next().is_some() {
                    return Err(DataFusionError::Execution(
                        "extra span name arguments".into(),
                    ));
                }
                out.append_value(&text);
            }
            Ok(ColumnarValue::Array(Arc::new(out.finish())))
        }),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use datafusion::arrow::array::Int64Array;

    #[tokio::test]
    async fn pair_by_both_ids_and_do_not_invent_durations() {
        let ctx = SessionContext::new();
        ctx.sql("CREATE VIEW span_events AS SELECT * FROM (VALUES
            ('a','1','SPAN_END',16,'end'),('b','1','SPAN_START',50,'start'),
            ('a','1','SPAN_START',10,'start'),('b','1','SPAN_END',50,'end'),
            ('c','1','SPAN_START',30,'open'),('d','1','SPAN_END',40,'orphan'),
            ('e','1','SPAN_START',20,'late'),('e','1','SPAN_END',10,'early'),
            ('f','1','SPAN_START',1,'start'),('f','1','SPAN_END',2,'end'),('f','1','SPAN_END',3,'end2')
            ) AS e(trace_id,span_id,kind,ts,address)").await.unwrap().collect().await.unwrap();
        let sql = format!(
            "SELECT cast(duration_ns as BIGINT) AS ns FROM ({}) p ORDER BY trace_id",
            include_str!("span_intervals.sql")
        );
        let rows = ctx.sql(&sql).await.unwrap().collect().await.unwrap();
        let durations: Vec<_> = rows
            .iter()
            .flat_map(|b| {
                b.column(0)
                    .as_any()
                    .downcast_ref::<Int64Array>()
                    .unwrap()
                    .iter()
            })
            .collect();
        assert_eq!(durations, [Some(6), Some(0), None, None, None, None]);
    }
}
