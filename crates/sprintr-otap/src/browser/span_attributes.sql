-- Store each binding only at the start that owns it. Parent traversal is a
-- view operation, not a join that multiplies data by the number of children.
WITH starts AS (
    SELECT r.* FROM span_intervals s JOIN records r ON r.address=s.start_record
), properties AS (
    SELECT s.trace_id,s.span_id,s.guid,unnest(sprintr_span_properties(a.raw)) AS prop
    FROM starts s JOIN attrs a ON a.part=s.part AND a.rid=s.rid
    WHERE a.key=concat('defs.span:[["',s.trace_id,'"],["',s.span_id,'"]]')
), vals AS (
    SELECT trace_id,span_id,guid,get_field(prop,'name') AS name,get_field(prop,'value') AS val,
           'property' AS field FROM properties
    UNION ALL
    SELECT s.trace_id,s.span_id,s.guid,o.name,o.val,o.field FROM starts s
    JOIN attr_occurrences o ON o.address=s.address
    WHERE o.slot_owner IS NULL AND (starts_with(o.field,'args.') OR starts_with(o.field,'context.'))
), declarations AS (
    SELECT DISTINCT r.guid,substr(a.key,length('defs.log.relation:')+1) AS name,
           sprintr_json(a.raw) AS declaration
    FROM attrs a JOIN records r ON a.part=r.part AND a.rid=r.rid
    WHERE starts_with(a.key,'defs.log.relation:')
)
SELECT v.trace_id,v.span_id,v.field,v.name,v.val,d.declaration FROM vals v
JOIN declarations d ON d.guid=v.guid AND d.name=v.name
