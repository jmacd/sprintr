-- Read-time projection, not a second telemetry signal. Incomplete and
-- ambiguous pairs remain visible through starts/ends and NULL duration_ns.
CREATE VIEW otel_spans AS
WITH names AS (
  SELECT e.address,
         array_agg(arrow_cast(CASE a.type WHEN 1 THEN a.textval
                   WHEN 2 THEN cast(a.intval AS VARCHAR)
                   WHEN 3 THEN cast(a.doubleval AS VARCHAR)
                   WHEN 5 THEN sprintr_ref(a.raw) END,'Utf8')
                   ORDER BY cast(substr(a.key, 6) AS BIGINT)) AS args
  FROM span_events e JOIN attrs a ON a.part = e.part AND a.rid = e.rid
  WHERE e.kind = 'SPAN_START' AND starts_with(a.key, 'args.')
  GROUP BY e.address
), outcomes AS (
  SELECT address, substr(min(value), 3) AS outcome
  FROM attribute_values
  WHERE name = 'span.outcome' AND slot_owner IS NULL AND starts_with(field, 'args.')
    AND value IN ('s:ok', 's:err')
  GROUP BY address HAVING count(*) = 1
)
SELECT decode(i.trace_id, 'hex') AS trace_id, decode(i.span_id, 'hex') AS span_id,
       decode(sprintr_parent(d.raw), 'hex') AS parent_span_id,
       sprintr_span_name(s.template, n.args) AS name,
       i.start_time_unix_nano, i.end_time_unix_nano, i.duration_ns,
       CASE WHEN i.starts=1 THEN coalesce(s.flags,0) END AS flags,
       sprintr_tracestate(d.raw) AS trace_state,
       i.start_record, i.end_record, i.starts, i.ends,
       o.outcome,
       -- OTel instrumentation leaves status unset (0) on success.
       CASE WHEN o.outcome = 'err' THEN 2 ELSE 0 END AS status_code
FROM span_intervals i
LEFT JOIN span_events s ON s.address = i.start_record
LEFT JOIN attrs d ON d.part = s.part AND d.rid = s.rid
     AND d.key = concat('defs.span:[["', i.trace_id, '"],["', i.span_id, '"]]')
LEFT JOIN names n ON n.address = i.start_record
LEFT JOIN outcomes o ON o.address = i.end_record
