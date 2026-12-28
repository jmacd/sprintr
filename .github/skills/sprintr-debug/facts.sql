-- SPDX-License-Identifier: Apache-2.0
-- Run in one live sprintr-serve scratch index directory, not in the raw
-- capture. These temporary DuckDB views reuse the native reader's joins.
CREATE TEMP VIEW events AS
SELECT r.address, r.source_name, r.guid, r.tid, r.seq, r.ts AS time_ns,
       r.trace_id, r.span_id, r.logger, r.stmt, s.kind, s.template,
       s.source_file, s.source_line, s.origin AS statement_origin
FROM 'records.parquet' r
LEFT JOIN 'statements.parquet' s
  ON s.guid = r.guid AND s.field = concat('defs.log.statement:', r.stmt);

-- Only declared slots have a shared meaning across callsites. Preserve
-- repeated fields and the reader's exact tokens, including long-value IDs.
CREATE TEMP VIEW fields AS
SELECT v.address, v.field AS slot, v.name, v.slot_owner, v.arg_label,
       v.value AS token, v.label, v.shortened,
       CASE WHEN v.ty = 2 THEN substr(v.value, 3)::BIGINT END AS int_value,
       CASE WHEN v.ty = 3 THEN substr(v.value, 3)::DOUBLE END AS float_value,
       json_extract_string(d.declaration, '$.kind') AS relation_kind,
       json_extract_string(d.declaration, '$.type') AS value_type,
       json_extract_string(d.declaration, '$.desc') AS description,
       json_extract_string(d.declaration, '$.instrument') AS instrument,
       json_extract_string(d.declaration, '$.temporality') AS temporality,
       json_extract_string(d.declaration, '$.unit') AS unit
FROM 'attribute_values.parquet' v
JOIN 'records.parquet' r USING (address)
LEFT JOIN 'declarations.parquet' d
  ON v.slot_owner IS NULL AND d.guid = r.guid AND d.name = v.name;

CREATE TEMP VIEW measurements AS
SELECT * FROM fields WHERE relation_kind = 'metric' AND starts_with(slot, 'args.');

-- A record reference is resolved only if the addressed record was loaded.
-- For an entity the reader additionally checks the exact definition key.
CREATE TEMP VIEW links AS
SELECT x.source, x.field AS slot, v.name AS role, v.slot_owner,
       x.target, x.definition, t.address AS target_record,
       t.address IS NOT NULL AS resolved
FROM 'refs.parquet' x
LEFT JOIN 'attribute_values.parquet' v
  ON v.address = x.source AND v.field = x.field AND v.ty = 5
LEFT JOIN 'records.parquet' t ON t.address = x.target_record;

-- One row per observed endpoint pair, including incomplete pairs.
CREATE TEMP VIEW spans AS
SELECT trace_id, span_id, parent AS parent_span_id, name, starts, ends,
       t0 AS start_ns, t1 AS end_ns, duration_ns, start_record, end_record
FROM 'chart_endpoints.parquet';
