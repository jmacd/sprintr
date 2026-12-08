-- Input contains only the two lifecycle statement kinds; members and
-- amendments never stand in for endpoints. Addresses are provenance, not join keys.
WITH endpoints AS (
  SELECT trace_id, span_id,
         count(*) FILTER (WHERE kind = 'SPAN_START') AS starts,
         count(*) FILTER (WHERE kind = 'SPAN_END') AS ends,
         min(ts) FILTER (WHERE kind = 'SPAN_START') AS t0,
         min(ts) FILTER (WHERE kind = 'SPAN_END') AS t1,
         min(address) FILTER (WHERE kind = 'SPAN_START') AS a0,
         min(address) FILTER (WHERE kind = 'SPAN_END') AS a1
  FROM span_events
  GROUP BY trace_id, span_id
)
SELECT trace_id, span_id, starts, ends,
       CASE WHEN starts = 1 THEN t0 END AS start_time_unix_nano,
       CASE WHEN ends = 1 THEN t1 END AS end_time_unix_nano,
       CASE WHEN starts = 1 THEN a0 END AS start_record,
       CASE WHEN ends = 1 THEN a1 END AS end_record,
       CASE WHEN starts = 1 AND ends = 1 AND t1 >= t0 THEN t1 - t0 END AS duration_ns
FROM endpoints
ORDER BY trace_id, span_id
