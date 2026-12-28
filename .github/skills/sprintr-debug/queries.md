# Reading Sprintr facts without a GUI

Use the native reader for the OTAP joins and CBOR decoding. The HTTP
queries below work without DuckDB. For ad hoc joins use the optional
[DuckDB worksheet](#duckdb-worksheet). These are local observations, not
commands to run against the service being investigated.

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
