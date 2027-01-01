-- Render the name at the start, independently of where the end was stored.
WITH names AS (
  SELECT e.part, e.rid,
         array_agg(arrow_cast(CASE a.type WHEN 1 THEN a.textval
                   WHEN 2 THEN cast(a.intval AS VARCHAR)
                   WHEN 3 THEN cast(a.doubleval AS VARCHAR)
                   WHEN 5 THEN sprintr_ref(a.raw) END,'Utf8')
                   ORDER BY cast(substr(a.key, 6) AS BIGINT)) AS args
  FROM span_events e JOIN attrs a ON a.part = e.part AND a.rid = e.rid
  WHERE e.kind = 'SPAN_START' AND starts_with(a.key, 'args.')
  GROUP BY e.part, e.rid
)
SELECT s.address, s.flags, sprintr_span_name(s.template, n.args) AS name,
       sprintr_parent(d.raw) AS parent, sprintr_tracestate(d.raw) AS trace_state
FROM span_events s
LEFT JOIN attrs d ON d.part = s.part AND d.rid = s.rid
     AND starts_with(d.key, 'defs.span:')
     AND d.key = concat('defs.span:[["', s.trace_id, '"],["', s.span_id, '"]]')
LEFT JOIN names n ON n.part = s.part AND n.rid = s.rid
WHERE s.kind = 'SPAN_START'
