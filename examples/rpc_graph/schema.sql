CREATE DATABASE IF NOT EXISTS sprintr_rpc;

CREATE TABLE IF NOT EXISTS sprintr_rpc.records
(
    run_id UUID,
    address String,
    guid FixedString(32),
    thread UInt64,
    seq UInt64,
    peer LowCardinality(String),
    template String,
    record_json String,
    links Array(Tuple(String, String, String))
)
ENGINE = MergeTree ORDER BY (run_id, address);

-- Store incoming mentions even when the target's log has not arrived.
CREATE MATERIALIZED VIEW IF NOT EXISTS sprintr_rpc.backlinks
ENGINE = MergeTree ORDER BY (run_id, target, source, path)
AS SELECT run_id, address AS source, link.1 AS role, link.2 AS path, link.3 AS target
FROM sprintr_rpc.records ARRAY JOIN links AS link;

CREATE VIEW IF NOT EXISTS sprintr_rpc.navigation AS
SELECT e.run_id AS run_id, e.source AS source, e.role AS role, e.path AS path, e.target AS target,
       s.peer AS source_peer, s.template AS source_template,
       d.peer AS target_peer, d.template AS target_template, notEmpty(ifNull(d.address, '')) AS resolved
FROM sprintr_rpc.backlinks AS e
INNER JOIN sprintr_rpc.records AS s ON e.run_id = s.run_id AND e.source = s.address
LEFT JOIN sprintr_rpc.records AS d ON e.run_id = d.run_id AND e.target = d.address;
