# Reading Sprintr facts without a GUI

Use the native reader for the OTAP joins and CBOR decoding. These are
local observations, not commands to run against the service being investigated.

## Query the Parquet directory

Use [the CLI and matching reader](../../../README.md#sql-over-recordings).
Set `capture` to one closed recording or a directory containing several.

```sh
sprintr query --json "$capture" 'SELECT count(*) AS executions, sum(records) AS events FROM streams'
sprintr shell "$capture"
```

In the shell use `.tables` and `DESCRIBE events;`. Keep one statement per
prompt, with the final semicolon outside quotes and comments. `.refresh`
discovers new files. These queries read the original recordings, including
earlier definitions outside the selected events:

```sql
SELECT source_name, guid, count(*) AS events,
       count(*) FILTER (WHERE statement_origin IS NULL) AS missing_statements
FROM events GROUP BY source_name, guid ORDER BY events DESC LIMIT 20;

SELECT name, unit, instrument, temporality, count(*) AS readings
FROM measurements GROUP BY name, unit, instrument, temporality
ORDER BY readings DESC LIMIT 20;

SELECT s.name, s.end_record, l.target, l.resolved, x.template, x.cause
FROM spans s LEFT JOIN links l
  ON l.source=s.end_record AND l.role='span.outcome.error'
LEFT JOIN exceptions x ON x.address=l.target_record
WHERE s.outcome='err' LIMIT 20;
```

Join `fields.address` to an event for argument slots and exact typed tokens.
Use `statements` by `(guid, stmt)` and `entities` by `(origin, entity_key)`.
`source_name` is a relative path; `guid` is the execution. Compare coverage
to the producer's inventory independently. For verified manifest digests
and comparisons across runs, see [suite investigations](#investigating-a-suite).

## Open a recording

Choose a trusted `sprintr-serve` compatible with the producer. For build
instructions see [OTAP Parquet](../../../README.md#otap-parquet). An older
reader may reject `kind: "metric"` even on a complete capture. Check the
reader revision before diagnosing corruption. Do not modify the input.

Set `capture` to an absolute directory containing `logs`, `log_attrs`,
`resource_attrs` and `scope_attrs`. Use `reader=sprintr-serve` if installed,
or `reader=${CARGO_TARGET_DIR:-crates/sprintr-otap/target}/debug/sprintr-serve`
from the Sprintr root after a debug build. In a separate terminal or
managed process, keep the reader running during the analysis:

```sh
scratch=$(mktemp -d)
printf 'Scratch: %s\n' "$scratch"
"$reader" "$capture" --scratch "$scratch"
```

Use the printed loopback URL, without its final slash, as `base` below.
For comparison use `--input before=/path/a --input after=/path/b` instead
of the positional directory. Use distinct recordings, not multiple copies
of the same addresses. Keep the scratch directory private. Stop the reader
with Ctrl-C after use; it removes its own temporary index.

## Start small

```sh
api() {
  endpoint=$1
  shift
  curl -fsSG "$base/api/$endpoint" "$@"
}
api vocabulary | jq '{sources,fields,more}'
api frequency --data-urlencode facet=statement |
  jq '{matched,total,more,rows:.rows[:10]}'
api timeline --data-urlencode attr=log.kind --data-urlencode val=s:EXCEPTION |
  jq '{matched,more,rows:[.rows[]|{address,time_ns,trace_id,span_id,message}]}'
```

Check command failures and HTTP errors; an error is not an empty selection.
Use `--data-urlencode` for every address, including the leading `#`.
Set `address` from an actual row, then follow its source and outgoing edges:

```sh
api record --data-urlencode "address=$address" |
  jq '{record,more,fields:[.fields[]|{key,binding,txt,num,target,target_record,shortened}]}'
api canvas/occurrences --data-urlencode "address=$address" |
  jq '{more,rows:[.rows[]|{source,field,role,value,target,resolved,direct,defined}]}'
printf '%s/#view=log&panel=record&focus=%s\n' "$base" "$(jq -rn --arg a "$address" '$a|@uri')"
```

Save the address alongside the link. The port is temporary. The record's
`statement_origin` points to the first-use record containing
`defs.log.statement:<stmt>`; the `object` on that field is JSON text.
The rendered sentence may omit fields or display a linked error's message.
Inspect the original exception, not a second copy inferred from that text.

| Intent | GET endpoint and parameters |
|---|---|
| Select an execution, thread, statement, trace or span | `timeline` with `guid=GUID`, `thread=GUID:TID`, `statement=GUID:ID`, `trace=TRACE` or `span=TRACE/SPAN` |
| Select a typed value | `timeline` with `attr=NAME` and optional `val=i:0`, `f:0.25` or `s:err`. For a local slot use `statement=GUID:ID&slot=N`. |
| Expand matching records to participating traces | `canvas/window` with the predicate, `mode=expand`, and optionally `scope_source=NAME`. Compare `matched` with `displayed`. |
| Follow one entity | `canvas/records` with `target=QUALIFIED_REFERENCE` and `mode=uses`, `virtual` (includes definitions), or `interacting` (traces of direct users). `role=NAME` can narrow `uses`. |
| Compare groups | `groups` with `group=statement`, `trace`, `span`, `source` or `role&by=NAME`; `metric=NAME` summarizes raw numeric slots. |
| See spans containing matches | `spans` with the same predicate; `matching_records` counts matching events in each span. |

Page while `more` is true, preserving filters. For `timeline` and
`canvas/records` send the last `time_ns` and `address` as `after_time` and
`after_address`. For `frequency` use `after_count=records` and
`after_value=cursor` (or `value` when no cursor). For `spans` use
`after_span=TRACE/SPAN`. For `record` use `after` with the last field key.
For `groups` and `canvas/occurrences` advance `offset` by the returned row
count. `canvas/window` is a viewport, not an exhaustive scan. `vocabulary`
is capped; consult declarations if `more` is true.

## DuckDB worksheet

For this reader revision, a **dedicated** `--scratch` directory contains
one temporary index after the reader reports ready. These filenames are
internal, not a stable export format. Use only your own reader's index
while it runs. If the layout differs, use the API above. In a second shell
from the Sprintr root, set `scratch` to the path printed earlier:

```sh
skill="$PWD/.github/skills/sprintr-debug"
records=$(find "$scratch" -mindepth 2 -maxdepth 2 -name records.parquet -type f)
test -f "$records" && cd "$(dirname "$records")" &&
  duckdb -bail -init "$skill/facts.sql"
```

Use the in-memory database. `DESCRIBE events;` shows the columns. Keep
queries small and output limited. Preserve IDs and nanoseconds exactly.

```sql
-- Confirm coverage first. Compare to the manifest(s), not the page length.
SELECT source_name, guid, count(*) AS events, count(DISTINCT address) AS addresses,
       count(*) FILTER (WHERE statement_origin IS NULL) AS missing_statements,
       count(*) FILTER (WHERE trace_id IS NULL) AS untraced
FROM events GROUP BY ALL ORDER BY events DESC LIMIT 20;

-- Find the statements producing the most records. IDs are execution-local.
SELECT guid, stmt, kind, template, source_file, source_line, count(*) AS n
FROM events GROUP BY ALL ORDER BY n DESC LIMIT 15;

-- Follow one hop from returned failures to their evidence. Repeat for causes.
SELECT e.address, e.template, l.role, l.target, l.resolved,
       cause.address AS origin, cause.template AS cause_template
FROM events e JOIN links l ON l.source = e.address
LEFT JOIN events cause ON cause.address = l.target_record
WHERE l.role = 'exception.cause' OR ends_with(l.role, '.error')
ORDER BY e.time_ns, e.address LIMIT 20;

-- Expand a seed set, not the first page of matches. A trace ID shared by
-- many exceptions must not multiply events. Retain untraced matches only.
WITH seeds AS (SELECT address, trace_id FROM events WHERE kind = 'EXCEPTION')
SELECT e.address, e.time_ns, e.trace_id, e.span_id, e.kind, e.template,
       s.address IS NOT NULL AS matched
FROM events e LEFT JOIN seeds s ON e.address = s.address
WHERE s.address IS NOT NULL
   OR e.trace_id IN (SELECT trace_id FROM seeds WHERE trace_id IS NOT NULL)
ORDER BY e.time_ns, e.address LIMIT 30;

-- Distinguish a missing endpoint from a reversed interval or a valid zero.
SELECT starts, ends, count(*) AS groups, count(duration_ns) AS timed
FROM spans GROUP BY ALL ORDER BY starts, ends;
SELECT name, duration_ns / 1e6 AS ms, trace_id, span_id, start_record, end_record
FROM spans WHERE duration_ns IS NOT NULL ORDER BY duration_ns DESC LIMIT 10;

-- Discover what was measured, how, and in which units.
SELECT name, description, instrument, temporality, unit, value_type,
       count(*) AS readings, count(DISTINCT address) AS records
FROM measurements GROUP BY ALL ORDER BY readings DESC LIMIT 30;
```

Example for a Watertown recording with wide DataFusion events: find
completed partitions that scanned bytes but produced zero rows. Require
both readings **on the same event**. This is a lead, not proof of waste:
compare filters, pruning, partitions, and the result the caller requested.

```sql
SELECT e.address, e.trace_id, e.span_id, m.int_value AS bytes_scanned
FROM events e JOIN measurements m USING (address)
WHERE e.kind = 'SPAN_END' AND m.name = 'datafusion.bytes_scanned'
  AND m.unit = 'By' AND m.int_value > 0
  AND EXISTS (SELECT 1 FROM measurements z WHERE z.address = e.address
              AND z.name = 'datafusion.output_rows' AND z.int_value = 0)
  AND EXISTS (SELECT 1 FROM fields f WHERE f.address = e.address
              AND f.name = 'datafusion.stream.outcome' AND f.token = 's:complete')
ORDER BY bytes_scanned DESC LIMIT 20;
```

For older recordings inspect the actual declarations. Separate
`datafusion.metric.name` and `datafusion.metric.value` events require a
different query. Missing `metric` declarations do not mean zero work.

For a durable **span-only** table, run the reader from its original working
directory with `"$reader" "$capture" --export-spans "$new_file"`.
It writes a new file and exits. This export includes `outcome`
and `status_code`. Its IDs are binary; use `lower(hex(trace_id))` and
`lower(hex(span_id))` to match the reader's text IDs.

## Investigating a suite

For a [suite export](../../../README.md#investigate-a-suite-offline), run
`duckdb -bail -init facts.sql` in the new directory. The export exposes
`inventory` plus the same `events`, `fields`, `measurements`, `links` and
`spans` views as the [interactive reader's worksheet](#duckdb-worksheet).
`events.source_name` is the manifest GUID. Join `events.guid` to
`inventory.execution_guid` for job, fixture, invocation and source path.
The export keeps full typed tokens, including long values; `label` can
still be shortened. Resolve links across all groups before filtering.

### Compare suite populations

In the later export, compare with a sibling `before` export. Count each
invocation once. Keep the job in the key so a duplicate Compose pass or
a missing browser job stays visible. Compare the same capture profiles.

```sql
WITH previous AS (
  SELECT job, fixture, command, command_outcome, writer, stack_depth, count(*) AS n
  FROM read_json_auto('../before/inventory.jsonl', format='newline_delimited')
  GROUP BY ALL
), current_run AS (
  SELECT job, fixture, command, command_outcome, writer, stack_depth, count(*) AS n
  FROM inventory GROUP BY ALL
)
SELECT job, fixture, command, command_outcome, writer, stack_depth,
       coalesce(previous.n, 0) AS before_n, coalesce(current_run.n, 0) AS after_n
FROM previous FULL JOIN current_run
  USING (job, fixture, command, command_outcome, writer, stack_depth)
WHERE previous.n IS DISTINCT FROM current_run.n ORDER BY ALL;
```

Matching counts are a starting point. Check inputs, order and side effects
before pairing commands. To check the root outcome against the manifest,
start with the inventory so an absent span stays visible:

```sql
WITH roots AS (
  SELECT e.guid, e.address AS root_at, s.end_record, f.token
  FROM events e LEFT JOIN spans s ON s.start_record = e.address
  LEFT JOIN fields f ON f.address = s.end_record AND f.name = 'span.outcome'
  WHERE e.kind = 'SPAN_START' AND e.template = 'pond'
)
SELECT i.job, i.fixture, i.execution_guid, i.command_outcome,
       count(r.root_at) AS roots, min(r.end_record) AS example_end
FROM inventory i LEFT JOIN roots r ON i.execution_guid = r.guid
GROUP BY ALL
HAVING count(r.root_at) <> 1 OR count(r.token) <> 1
    OR min(r.token) <> CASE i.command_outcome WHEN 'success' THEN 's:ok' ELSE 's:err' END;
```

### Follow returned failures

After checking outcomes, keep only the relevant links for the recursive
walk. A missing target, cycle or depth limit leaves an unanswered question,
not a terminal cause. Compare the full `target` (including the definition)
when asking whether two reports refer to the same exception.

```sql
CREATE TEMP TABLE failures AS
SELECT source, role, target, target_record, resolved FROM links
WHERE role IN ('span.outcome.error', 'watertown.run.outcome.error', 'exception.cause');

WITH RECURSIVE chain(guid, role, origin, depth) AS (
  SELECT e.guid, f.role, f.target_record, 1
  FROM failures f JOIN events e ON f.source = e.address
  LEFT JOIN spans s ON e.address = s.end_record
  WHERE f.role = 'watertown.run.outcome.error'
     OR (f.role = 'span.outcome.error' AND s.name = 'pond')
  UNION ALL
  SELECT c.guid, c.role, f.target_record, c.depth + 1
  FROM chain c JOIN failures f ON c.origin = f.source
  WHERE f.role = 'exception.cause' AND c.depth < 32
)
SELECT c.role, count(*) AS reports,
       count(*) FILTER (WHERE e.template = 'opaque Rust error') AS opaque,
       count(*) FILTER (WHERE e.address IS NULL OR more.source IS NOT NULL) AS unresolved
FROM chain c LEFT JOIN events e ON e.address = c.origin
LEFT JOIN failures more ON c.origin = more.source AND more.role = 'exception.cause'
WHERE more.source IS NULL OR c.depth = 32
GROUP BY c.role;
```

Reconcile the report counts with the failed commands in `inventory`.
An absent `.error` link contributes no row to this walk. For an individual
diagnosis, select `c.guid`, `c.origin`, `e.template` and the fields at that
address before grouping.

### Select the examples

These examples use the [Watertown case study](../../../ARCHITECTURE.md#watertown-diagnostic-coverage).
For each case, find the invocations in the manifests, then pass their
`capture/` directories to the reader. For example, use
`--input refusal=/path/to/a/capture --input retry=/path/to/b/capture`.
The names below are labels you supply. The examples use the container
job from [run 52467725532](https://github.com/jmacd/watertown/actions/runs/52467725532),
attempt 1. For a later run, select by fixture and invocation; the GUIDs
and record numbers will change. Check the coverage query above against
each manifest before interpreting a missing row.

Alternatively, in the suite export substitute execution GUIDs for these
labels in the `source_name` predicates. Locate them with the query below.
For repeated joins, materialize the few roles and fields you need once
instead of expanding the full views on every join.

```sql
SELECT fixture, command, command_outcome, started_at, execution_guid, path
FROM inventory WHERE job = 'container'
  AND left(fixture, 3) IN ('044', '051', '500', '730')
ORDER BY fixture, started_at;
```

### Attempt identity

In [044](https://github.com/jmacd/watertown/issues/270), name the rejected
copy `refusal` and the overwrite `retry`. Start at the proposed writes
and join outcomes by the address they reference. A left join keeps a
begin with no observed outcome. Keep multiple outcomes visible too.

```sql
CREATE TEMP TABLE write_results AS
SELECT l.target_record AS begin_at, l.source AS outcome_at, f.token AS outcome
FROM links l JOIN fields f ON f.address = l.source
WHERE l.role = 'watertown.transaction'
  AND f.name = 'watertown.transaction.outcome';

CREATE TEMP TABLE write_fields AS
SELECT address, name, token, int_value FROM fields
WHERE name IN ('watertown.pond.id', 'watertown.transaction.sequence',
               'watertown.transaction.id', 'watertown.post_commit.execution_sequence',
               'watertown.file.path');

SELECT e.source_name, pond.token AS pond, seqno.int_value AS proposed,
       id.token AS attempt, e.address AS begin_at, r.outcome, r.outcome_at
FROM events e
JOIN write_fields pond ON pond.address = e.address AND pond.name = 'watertown.pond.id'
JOIN write_fields seqno ON seqno.address = e.address AND seqno.name = 'watertown.transaction.sequence'
JOIN write_fields id ON id.address = e.address AND id.name = 'watertown.transaction.id'
LEFT JOIN write_results r ON r.begin_at = e.address
WHERE e.source_name IN ('refusal', 'retry') AND starts_with(e.template, 'write ')
ORDER BY pond.token, proposed, e.time_ns;
```

Compare the two IDs at sequence 3. `s:dropped` is an observed guard drop,
distinct from a missing outcome or an explicit abort. Check how the
application matches its own persisted records before inferring recovery
behavior from the trace.

### Effect attribution

In [500](https://github.com/jmacd/watertown/issues/272), name the backup
attachment `attach` and the explicit push `push`. Select the same remote
in both invocations. Inspect the tip, publication and acknowledgement on
their original records, and count object effects separately.

```sql
SELECT e.source_name, e.address, f.name, f.token
FROM events e JOIN fields f USING (address)
WHERE e.source_name IN ('attach', 'push')
  AND f.name IN ('watertown.push.tip', 'watertown.push.decision',
                 'watertown.push.publication', 'watertown.push.acknowledgement',
                 'watertown.push.acknowledged_tip')
ORDER BY e.time_ns, e.address, f.name;

SELECT e.source_name, f.token, count(DISTINCT e.address) AS effects
FROM events e JOIN fields f USING (address)
WHERE e.source_name IN ('attach', 'push') AND f.name = 'watertown.push.effect'
GROUP BY ALL;
```

The attachment created 18 objects. The explicit push found `s:exact`
for that same tip. Confirm the early return in the source. A populated
bucket after both commands cannot identify the writer.

### Decision coverage

In [730](https://github.com/jmacd/watertown/issues/269), select the first
three materializations of `/metrics/cpu.series` as `bootstrap`, `idle`
and `append`. Pair the decision with its reason and the result with its
row count. These are two different events.

```sql
CREATE TEMP TABLE materialization AS
SELECT address, name, token FROM fields
WHERE starts_with(name, 'watertown.materialize.');

SELECT e.source_name, e.address, choice.name, choice.token AS decision_or_outcome,
       detail.token AS reason_or_rows
FROM events e JOIN materialization choice USING (address)
LEFT JOIN materialization detail ON detail.address = e.address AND detail.name =
  CASE choice.name
    WHEN 'watertown.materialize.decision' THEN 'watertown.materialize.reason'
    WHEN 'watertown.materialize.outcome' THEN 'watertown.materialize.rows_written'
  END
WHERE e.source_name IN ('bootstrap', 'idle', 'append')
  AND choice.name IN ('watertown.materialize.decision', 'watertown.materialize.outcome')
ORDER BY e.time_ns, e.address;
```

Both warm reads chose `s:verify_history` for `s:missing_lineage`, even
though the idle tick wrote zero rows and the append wrote one. A target
watermark tail scan and verification of the source history can coexist.

### Redundant execution

In [051](https://github.com/jmacd/watertown/issues/271), use `ingest` for
the `pond run /system/run/10-well` invocation with execution GUID
`d64059e84c874c71b03cda84d6eb070b`. Create `write_results` and `write_fields`
as in [Attempt identity](#attempt-identity). Match the child begin to the factory result
by **both** parent address and execution ordinal. The result names the
configured path; the child's own outcome links to the child begin.

```sql
CREATE TEMP TABLE handoffs AS
SELECT source, role, target_record FROM links
WHERE role IN ('watertown.transaction', 'watertown.transaction.parent');

SELECT child.target_record AS parent_at, child.source AS child_at,
       factory.source AS factory_at, path.token AS node, r.outcome, r.outcome_at
FROM handoffs child JOIN events e ON e.address = child.source
JOIN write_fields n ON n.address = child.source AND n.name = 'watertown.post_commit.execution_sequence'
JOIN handoffs factory ON factory.target_record = child.target_record
  AND factory.role = 'watertown.transaction'
JOIN write_fields k ON k.address = factory.source AND k.name = n.name AND k.int_value = n.int_value
JOIN write_fields path ON path.address = factory.source AND path.name = 'watertown.file.path'
LEFT JOIN write_results r ON r.begin_at = child.source
WHERE e.source_name = 'ingest' AND child.role = 'watertown.transaction.parent';

SELECT e.address, f.name, f.token
FROM events e JOIN fields f USING (address)
WHERE e.source_name = 'ingest'
  AND f.name IN ('watertown.ingest.source', 'watertown.ingest.decision',
                 'watertown.ingest.start_offset', 'watertown.ingest.end_offset',
                 'watertown.ingest.observed_bytes')
ORDER BY e.time_ns, e.address, f.name;
```

Compare the path with the explicit target in the manifest, not just the
factory type. The parent appended `[3618, 7236)` at `69:479`. The child
saw size and offset 7236 at `69:1187` and reported `s:unchanged` at
`69:1189`. Check for different
arguments, new input or intervening hooks before treating a repeat as
avoidable.

## OTAP logs schema and interpretation

- Each `logs` row is one event. Within **one input and `_part_id`**, join
  `logs.id` to `log_attrs.parent_id`, `logs.resource.id` to
  `resource_attrs.parent_id` (`log.guid`) and `logs.scope.id` to
  `scope_attrs.parent_id` (`log.thread`). Physical IDs can repeat in
  another input or partition. The portable address is
  `#/log.guid/GUID/log.thread/TID/log.record/SEQ`.
- `log.record` is a thread-local sequence. `time_unix_nano` is occurrence
  time. A deferred exception can be published on another thread after its
  span ends. Use the native reader's integer nanoseconds; a SQL timestamp
  conversion can lose precision.
- Resolve `log.statement` by GUID and statement ID. Its CBOR definition
  supplies the template, source, static attributes such as `log.kind`,
  and `refs` mapping names to `{"$arg":N}`. Join `args.N` by slot, never
  by physical order. `defs.log.relation:NAME` supplies type and meaning.
  `slot_owner` identifies an unbound positional slot; keep its statement.
- `log_attrs.type` selects `str` (1), `int` (2), `double` (3), a CBOR
  map in `ser` (5) or a list such as the stack (6). Numeric zero can be
  implicit **only when the typed row exists**. Long values can have an
  `at:` token and a shortened label; compare tokens, not previews.
- An argument or `context.ROLE` can carry a `$ref`. A reference to a record
  and one to a `/defs/KEY` at that record are different. Keep the escaped
  target intact and respect declared identity scope. Direct roles, parent
  context, definitions and mere co-occurrence answer different questions.
- `SPAN_START` and `SPAN_END` are log statement kinds. Pair across threads
  and partitions by both native IDs. Require one start, one end and a
  nonnegative interval. Check `events` too: a trace member can have neither
  endpoint. Children can overlap or outlive parents. Sum of elapsed child
  times is not wall time. A missing `span.outcome` is unspecified, not `ok`.
- Measure each slot once before joining to roles. Count records separately.
  Sum deltas only over disjoint contributions with compatible units. For
  cumulative readings, establish series identity, baseline, reset and
  coverage before differencing. A gauge is a reading at an instant.

See [the reader's physical joins](../../../crates/sprintr-otap/src/browser/recording.rs),
[slot mapping](../../../crates/sprintr-otap/src/browser/attribute_values.sql)
and [span pairing](../../../crates/sprintr-otap/src/browser/span_intervals.sql).
