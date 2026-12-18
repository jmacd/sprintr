-- One row per association, before reducing to distinct record addresses.
-- The key includes all enclosing IDs. Only the outermost scope determines
-- whether two executions can share it.
CREATE VIEW canvas_entities AS
WITH facts AS (
    SELECT x.source AS address,
           CASE WHEN starts_with(x.field,'context.') THEN 'context' ELSE 'argument' END AS source,
           x.field, v.name AS role, v.slot_owner, v.arg_label,
           CASE WHEN x.definition IS NULL THEN concat('log.record:',x.target)
                ELSE substr(x.definition,6) END AS entity_key,
           split_part(x.target,'/defs/',1) AS origin, x.target,
           CASE WHEN x.definition IS NULL THEN t.address IS NOT NULL
                ELSE x.target_record IS NOT NULL END AS resolved,
           true AS direct, false AS defined, x.display_name
    FROM refs x JOIN attribute_values v ON v.address=x.source AND v.field=x.field AND v.ty=5
    LEFT JOIN records t ON x.definition IS NULL AND t.address=x.target

    UNION ALL
    SELECT origin AS address,'definition',field,NULL,NULL,NULL,substr(field,6),origin,NULL,true,false,true,display_name
    FROM definitions

    UNION ALL
    SELECT address,'definition','log.record',NULL,NULL,NULL,concat('log.record:',address),
           address AS origin,NULL,true,false,true,NULL
    FROM records

    UNION ALL
    SELECT r.address,'native','span_id','span.start',NULL,NULL,
           concat('span:[["',r.trace_id,'"],["',r.span_id,'"]]'),i.start_record,NULL,
           i.start_record IS NOT NULL,true,false,NULL
    FROM records r LEFT JOIN span_intervals i ON i.trace_id=r.trace_id AND i.span_id=r.span_id
    WHERE r.trace_id IS NOT NULL AND r.span_id IS NOT NULL

    UNION ALL
    SELECT address,'native','trace_id','trace.start',NULL,NULL,
           concat('trace:[["',trace_id,'"]]'),NULL,NULL,NULL,false,false,NULL
    FROM records WHERE trace_id IS NOT NULL

    UNION ALL
    SELECT start_record,'native','parent.span_id','span.parent',NULL,NULL,
           concat('span:[["',trace_id,'"],["',parent,'"]]'),NULL,NULL,NULL,false,false,NULL
    FROM chart_endpoints WHERE parent IS NOT NULL AND start_record IS NOT NULL
), scoped AS (
    SELECT f.*, CASE WHEN g.name IS NULL AND split_part(f.entity_key,':',1) NOT IN ('log.record','span','trace')
                     THEN split_part(f.origin,'/',3) END AS scope
    FROM facts f LEFT JOIN global_types g
        ON g.guid=split_part(f.origin,'/',3) AND g.name=split_part(f.entity_key,':',1)
)
SELECT *, CASE WHEN resolved THEN concat('e:',coalesce(scope,''),':',entity_key)
               WHEN target IS NOT NULL THEN concat('u:',target) END AS entity_id
FROM scoped
