-- Read-time projection, not a second telemetry signal. Incomplete and
-- ambiguous pairs remain visible through starts/ends and NULL duration_ns.
CREATE VIEW otel_spans AS
WITH outcomes AS (
  SELECT address, substr(min(value), 3) AS outcome
  FROM attribute_values
  WHERE name = 'span.outcome' AND slot_owner IS NULL AND starts_with(field, 'args.')
    AND value IN ('s:ok', 's:err')
  GROUP BY address HAVING count(*) = 1
)
SELECT decode(i.trace_id, 'hex') AS trace_id, decode(i.span_id, 'hex') AS span_id,
       decode(s.parent, 'hex') AS parent_span_id,
       s.name,
       i.start_time_unix_nano, i.end_time_unix_nano, i.duration_ns,
       CASE WHEN i.starts=1 THEN coalesce(s.flags,0) END AS flags,
       s.trace_state,
       i.start_record, i.end_record, i.starts, i.ends,
       o.outcome,
       -- OTel instrumentation leaves status unset (0) on success.
       CASE WHEN o.outcome = 'err' THEN 2 ELSE 0 END AS status_code
FROM span_intervals i
LEFT JOIN span_starts s ON s.address = i.start_record
LEFT JOIN outcomes o ON o.address = i.end_record
