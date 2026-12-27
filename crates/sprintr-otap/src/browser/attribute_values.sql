-- A value can be selected by a short, exact occurrence address even when
-- the underlying string is too long to put in a page or URL.
WITH slots AS (
  SELECT a.part, a.rid, a.key, cast(a.type AS BIGINT) AS ty,
         CASE a.type WHEN 1 THEN a.textval WHEN 2 THEN cast(a.intval AS VARCHAR)
              WHEN 3 THEN cast(a.doubleval AS VARCHAR) END AS val
  FROM attrs a WHERE a.type IN (1, 2, 3)
)
SELECT r.address, coalesce(b.name,a.key) AS name, a.ty, a.val,
       concat(r.address,'|',a.key) AS occurrence,
       CASE WHEN starts_with(a.key,'args.') AND (b.name IS NULL OR b.arg_label IS NOT NULL)
            THEN concat(r.guid,':',cast(r.stmt AS VARCHAR)) END AS slot_owner, b.arg_label,a.key AS field
FROM slots a JOIN records r ON r.part=a.part AND r.rid=a.rid
LEFT JOIN bindings b ON b.guid=r.guid AND b.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))
                    AND b.slot=a.key
UNION ALL
SELECT r.address, b.name, cast(1 AS BIGINT), b.literal, concat(r.address,'|@',b.name), NULL, NULL,NULL
FROM bindings b JOIN records r ON b.guid=r.guid AND b.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))
WHERE b.slot IS NULL
UNION ALL
SELECT r.address, CASE WHEN starts_with(x.field,'context.') THEN substr(x.field,9) ELSE coalesce(b.name,x.field) END,
       cast(5 AS BIGINT), x.target, concat(r.address,'|',x.field),
       CASE WHEN starts_with(x.field,'args.') AND (b.name IS NULL OR b.arg_label IS NOT NULL)
            THEN concat(r.guid,':',cast(r.stmt AS VARCHAR)) END, b.arg_label,x.field
FROM refs x JOIN records r ON r.address=x.source
LEFT JOIN bindings b ON b.guid=r.guid AND b.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))
                    AND b.slot=x.field
