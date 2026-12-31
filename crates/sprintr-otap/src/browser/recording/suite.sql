-- SPDX-License-Identifier: Apache-2.0
-- Run in the exported directory. Only the worksheet below depends on the
-- physical layout; use inventory, events, fields, measurements, links, spans.
CREATE TEMP VIEW inventory AS
SELECT * FROM read_json('inventory.jsonl', format='newline_delimited', columns={
  job:'VARCHAR', path:'VARCHAR', fixture:'VARCHAR', revision:'VARCHAR', attempt:'UINTEGER',
  manifest_blake3:'VARCHAR', format:'VARCHAR', complete:'BOOLEAN', execution_guid:'VARCHAR',
  events:'UBIGINT', instance:'VARCHAR', command:'VARCHAR', command_outcome:'VARCHAR',
  factory:'VARCHAR', argv:'VARCHAR[]', pond_version:'VARCHAR', started_at:'VARCHAR',
  finished_at:'VARCHAR', elapsed_ms:'UBIGINT', writer:'VARCHAR', stack_depth:'UBIGINT'
});
CREATE TEMP VIEW "records.parquet" AS SELECT * FROM 'records-*.parquet';
CREATE TEMP VIEW "statements.parquet" AS SELECT * FROM 'statements-*.parquet';
CREATE TEMP VIEW "declarations.parquet" AS SELECT * FROM 'declarations-*.parquet';
CREATE TEMP VIEW "attribute_values.parquet" AS SELECT * FROM 'attribute_values-*.parquet';

-- Resolve entity targets across groups, checking the definition as well as the record.
CREATE TEMP VIEW "refs.parquet" AS
SELECT x.source, x.field, x.target, x.definition,
       CASE WHEN x.definition IS NULL THEN x.target ELSE d.origin END AS target_record
FROM 'refs-*.parquet' x LEFT JOIN 'definitions-*.parquet' d
  ON d.origin = split_part(x.target, '/defs/', 1) AND d.field = x.definition;

-- One endpoint can be in a different group. Pair by native IDs across the
-- whole selection and keep ambiguous or missing endpoints visible.
CREATE TEMP VIEW "chart_endpoints.parquet" AS
WITH combined AS (
  SELECT trace_id, span_id, sum(starts) AS ns, sum(ends) AS ne,
         min(parent) AS parent, min(name) AS name, min(t0) AS t0, min(t1) AS t1,
         min(start_record) AS start_record, min(end_record) AS end_record
  FROM 'chart_endpoints-*.parquet' GROUP BY trace_id, span_id
)
SELECT trace_id, span_id, ns AS starts, ne AS ends,
       CASE WHEN ns=1 THEN parent END AS parent, CASE WHEN ns=1 THEN name END AS name,
       CASE WHEN ns=1 THEN t0 END AS t0, CASE WHEN ne=1 THEN t1 END AS t1,
       CASE WHEN ns=1 AND ne=1 AND t1>=t0 THEN t1-t0 END AS duration_ns,
       CASE WHEN ns=1 THEN start_record END AS start_record,
       CASE WHEN ne=1 THEN end_record END AS end_record
FROM combined;
