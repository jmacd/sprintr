-- Physical IDs join only within one exporter partition. The two LEFT JOINs
-- expose missing resource/scope mappings rather than dropping the observation.
WITH props AS (
    SELECT part, parent_id,
        MAX(CASE WHEN key = 'log.address' THEN str END) AS address,
        MAX(CASE WHEN key = 'log.record' THEN COALESCE(str, CAST("int" AS VARCHAR)) END) AS seq,
        MAX(CASE WHEN key = 'log.statement' THEN COALESCE(str, CAST("int" AS VARCHAR)) END) AS statement,
        MAX(CASE WHEN key = 'sprintr.span.start' THEN str END) AS span_start,
        MAX(CASE WHEN key = 'sprintr.trace.root' THEN str END) AS trace_root,
        MAX(CASE WHEN key = 'sprintr.span.parent' THEN str END) AS parent_start,
        MAX(CASE WHEN key = 'sprintr.span.phase' THEN str END) AS span_phase,
        MAX(CASE WHEN key = 'sprintr.span.id' THEN str END) AS app_span_id,
        MAX(CASE WHEN key = 'sprintr.trace.id' THEN str END) AS app_trace_id,
        MAX(CASE WHEN key = 'rpc.context' THEN str END) AS context_ref,
        MAX(CASE WHEN key = 'rpc.context.origin' THEN str END) AS context_origin,
        MAX(CASE WHEN key = 'rpc.context.key' THEN str END) AS context_key
    FROM span_attrs GROUP BY part, parent_id
), processes AS (
    SELECT part, parent_id,
        MAX(CASE WHEN key = 'log.guid' THEN str END) AS guid,
        MAX(CASE WHEN key = 'rpc.peer' THEN str END) AS peer
    FROM resource_attrs GROUP BY part, parent_id
), threads AS (
    SELECT part, parent_id, COALESCE(str, CAST("int" AS VARCHAR)) AS thread
    FROM scope_attrs WHERE key = 'log.thread'
)
SELECT s.part, s.id, s.trace_id, s.span_id, a.address, a.seq, a.statement, r.guid, r.peer, t.thread,
       a.span_start, a.trace_root, a.parent_start, a.span_phase, a.app_span_id, a.app_trace_id,
       a.context_ref, a.context_origin, a.context_key
FROM spans s
JOIN props a ON s.part = a.part AND s.id = a.parent_id
LEFT JOIN processes r ON s.part = r.part AND get_field(s.resource, 'id') = r.parent_id
LEFT JOIN threads t ON s.part = t.part AND get_field(s.scope, 'id') = t.parent_id
