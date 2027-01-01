-- Decode reference slots alongside scalars. Reading a field's recorded
-- target does not require joining all the records it could point to.
WITH slots AS (
  SELECT a.part, a.rid, a.key, cast(a.type AS BIGINT) AS ty,
         CASE a.type WHEN 1 THEN a.textval WHEN 2 THEN cast(a.intval AS VARCHAR)
              WHEN 3 THEN cast(a.doubleval AS VARCHAR) WHEN 5 THEN sprintr_ref(a.raw) END AS val
  FROM attrs a WHERE a.type IN (1, 2, 3)
     OR (a.type=5 AND (starts_with(a.key,'args.') OR starts_with(a.key,'context.')))
)
SELECT r.address, r.guid,
       CASE WHEN a.ty=5 AND starts_with(a.key,'context.') THEN substr(a.key,9)
            ELSE coalesce(b.name,a.key) END AS name, a.ty, a.val,
       concat(r.address,'|',a.key) AS occurrence,
       CASE WHEN starts_with(a.key,'args.') AND (b.name IS NULL OR b.arg_label IS NOT NULL)
            THEN concat(r.guid,':',cast(r.stmt AS VARCHAR)) END AS slot_owner, b.arg_label,a.key AS field
FROM records r JOIN slots a ON r.part=a.part AND r.rid=a.rid
LEFT JOIN bindings b ON b.guid=r.guid AND b.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))
                    AND b.slot=a.key
UNION ALL
SELECT r.address, r.guid, b.name, cast(1 AS BIGINT), b.literal, concat(r.address,'|@',b.name), NULL, NULL,NULL
FROM bindings b JOIN records r ON b.guid=r.guid AND b.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))
WHERE b.slot IS NULL
