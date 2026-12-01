WITH attrs AS (
    SELECT part, parent_id,
        MAX(CASE WHEN key = 'target' THEN str END) AS target,
        MAX(CASE WHEN key = 'path' THEN str END) AS path,
        MAX(CASE WHEN key = 'role' THEN str END) AS role
    FROM span_link_attrs GROUP BY part, parent_id
), addresses AS (
    SELECT part, parent_id, str AS address FROM span_attrs WHERE key = 'log.address'
), targets AS (
    SELECT s.trace_id, s.span_id, a.address FROM spans s
    JOIN addresses a ON s.part = a.part AND s.id = a.parent_id
)
SELECT src.address AS source, a.path, a.role, a.target, dst.address AS resolved_target
FROM span_links l
JOIN addresses src ON l.part = src.part AND l.parent_id = src.parent_id
JOIN attrs a ON l.part = a.part AND l.id = a.parent_id
LEFT JOIN targets dst ON l.trace_id = dst.trace_id AND l.span_id = dst.span_id AND a.target = dst.address
