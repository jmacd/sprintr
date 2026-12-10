-- One stable row per span across pages and zoom levels. A member-only span
-- gets a point at its first observation, never a fabricated duration.
WITH observed AS (
    SELECT trace_id,span_id,min(ts) AS first_seen,max(ts) AS last_seen
    FROM records WHERE trace_id IS NOT NULL AND span_id IS NOT NULL GROUP BY trace_id,span_id
), ranges AS (
    SELECT c.trace_id,c.span_id,c.duration_ns IS NOT NULL AS timed,
           coalesce(c.t0,c.t1,o.first_seen) AS x0,
           CASE WHEN c.duration_ns IS NOT NULL THEN c.t1 ELSE coalesce(c.t0,c.t1,o.first_seen) END AS x1,
           o.first_seen,o.last_seen
    FROM chart_spans c JOIN observed o ON c.trace_id=o.trace_id AND c.span_id=o.span_id
)
SELECT *,cast(row_number() OVER (PARTITION BY trace_id ORDER BY x0,span_id) AS BIGINT)-1 AS lane
FROM ranges
