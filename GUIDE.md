# Sprintr guide

For a tour of instrumentation styles and recording options, start with
the [Sprintr user guide](README.md). This page collects the detailed
recording and browser recipes. Run the commands below from the repository root.

- **JSON Lines:** [Follow two RPCs through one lock](#two-clients-one-lock), [install the CLI and replay](#read-a-recording), or [publish a static browser](#browse-a-recording).
- **Parquet:** [Write OTAP logs](#direct-otap-logs-scalar-prototype), [build the native browser](#browse-a-recording-larger-than-the-query-memory-budget), [compare requests waiting on a lock](#compare-requests-using-the-same-lock), or [measure spans](#measure-span-duration-from-logs).
- **Across processes:** [Trace an RPC exchange](#an-rpc-exchange-as-otap-parquet) or [explore the ClickHouse experiment](#earlier-clickhouse-navigation-experiment).
- **Development:** [Compare schemas](#compare-the-compiled-telemetry-schema), [measure producer cost](#performance), or [run the checks](#development).

## Recording basics

**Legible** is Sprintr's native JSON Lines form. Each line is a JSON
object that can be embedded directly in another log format. Preserve the
stream order so readers can resolve earlier definitions. It uses Sprintr's
own schema, independently of OpenTelemetry.
It pre-encodes statement templates and statically declared string attributes.
`info!`, `warn!`, and `error!` attach named levels to those static templates.
Call `start()` explicitly at application startup. Ordinary logging returns `()`;
before startup, it prints a warning and the event to stderr.
Logging calls deliver each event to the SDK as it is created. Events carry
a statement reference and typed arguments; first-use definitions
bootstrap the reader. Playback executes the stored formatting. It is not production-ready.
There is no Tokio, tracing, or OpenTelemetry SDK dependency.

## Two clients, one lock

The [whole example](crates/sprintr-prototype/examples/rpc_lock.rs) runs
two clients and two server handlers on separate threads in one process.
The calls use TCP. Only the request line and headers cross the socket.

```sh
cargo run --locked -q -p sprintr-prototype --example rpc_lock > calls.jsonl
cargo run --locked -q -p sprintr-prototype --example json_lines -- replay < calls.jsonl
```

Read `client` and `handle` together. `#[span_result]` starts a root span
for each client and records its return value's status even when `?` exits early.
The [transport](crates/sprintr-prototype/examples/rpc_lock/wire.rs) handles TCP and the headers.
`inject` writes the W3C `traceparent` value (version, trace ID, client
span ID, flags) and optional `tracestate`. The example adds `sprintr-start`,
the address of the client's start record. This shortcut works because
the caller is the root and both sides write **one recording**. Thread
and sequence numbers are local to that execution. For separate processes
see the [qualified RPC references](#an-rpc-exchange-as-otap-parquet).

`extract` restores the parent on a fresh context. The next `span!` creates
a child with its own span ID. In the JSON, follow `span.parent` on the
server start back to the matching client start. Their `trace.start`
references agree. The two clients have different trace IDs.

`main` gives the [instrumented mutex](crates/sprintr-prototype/examples/rpc_lock/mutex.rs)
the name `counter` within server `west`. Both handlers refer to
`server.lock:[["west"],["counter"]]`. A `counter` on `east` has a different
identity. Repeating the name on `west` refers to the same logical lock.
`lock()` first tries `try_lock()` and reports a wait only on `WouldBlock`.
The demo adds a two-party barrier so the winner holds the lock until the
other handler tries it. Either client can win.

The guard implements `Deref` and `DerefMut`, so `increment` can check
and update `*value`. The guard also carries the `server.held` role. Both
the lock and the role end before the server writes its reply.

Find `waiting for` in replay, then follow `server.held` on the two
`counter is now` records. The values change from 1 to 2, while the lock
identity stays the same. Keep `calls.jsonl` for the references that a
plain-text rendering leaves out.

### Follow a rejected increment

```sh
cargo run --locked -q -p sprintr-prototype --example rpc_lock -- --overflow > overflow.jsonl
cargo run --locked -q -p sprintr-prototype --example json_lines -- replay < overflow.jsonl
```

The counter starts at `u64::MAX - 1`. The first handler reaches the maximum
and its `SPAN_END` says `span ended: ok`. The second leaves the value
unchanged and ends with `span.outcome = err`. Either client can be second.

Follow `span.outcome.error` on that end record directly to `counter
overflow at ...`. Its server span names the request. The overflow carries
`counter.value` and `server.held` from inside the critical section.
`handler.finish(increment(counter))` closes the span after the lock guard
drops, so the end record has no `server.held`.

The client receives the rejection and logs a warning in the same trace.
It handled the reply successfully, so its own `SPAN_END` carries `ok`.
An I/O error propagated by `request.send(address)?` would end the client
span with `err` instead.

## Read a recording

Install the `sprintr` command from the repository root:

```sh
cargo install --locked --path crates/sprintr-cli
```

Pipe your application's JSON Lines to `sprintr replay`, or pass a saved recording:

```sh
./your-app | sprintr replay
sprintr replay run.jsonl
sprintr replay --symbols run.jsonl
```

`--symbols` prints stacks using symbol packs embedded in the recording.
For recordings with a separate module map, use `--module-map modules.json`
to display linked addresses instead. Start at the beginning of the recording
so the reader sees any definitions that later events reuse.

### Browse a recording

```sh
# Prepare the offline browser runtime once from the pinned Watertown submodule.
git submodule update --init -- tools/watertown
sh crates/sprintr-cli/browser/assets.sh
sprintr browse -o site app.jsonl worker.jsonl
python3 -m http.server 8000 --bind 127.0.0.1 --directory site
```

`sprintr browse` reads the same self-describing JSON Lines as replay. Supply
one complete, addressed stream per file. The publisher requires Python 3 and
`pyarrow` and writes a new directory; use `--assets DIR` if the prepared
DuckDB-WASM runtime isn't under `target/browser-vendor/dist`. Neither a pond
nor the binaries that produced the logs are required. The static files
contain the whole recording, including data hidden by the current filters.

Select a record and expand **Call stack**. Frame 0 is the logging callsite;
when the recording includes a matching symbol pack, the browser also shows
the callers' function names and source lines. To capture the RPC example
with symbols on macOS (with `llvm-gsymutil` from LLVM on `PATH`):

```sh
CARGO_PROFILE_DEV_DEBUG=2 cargo build --locked -p sprintr-prototype --example rpc_links
exe=target/debug/examples/rpc_links
work=target/rpc-symbols-0001
mkdir "$work"
dsymutil --flat "$exe" -o "$work/rpc.dwarf"
llvm-gsymutil --convert="$work/rpc.dwarf" -o "$work/rpc.gsym"
python3 examples/rpc_graph/run.py --record-only --symbols "$work/rpc.gsym" "$work/logs"
sprintr browse -o "$work/site" "$work/logs/server.jsonl" "$work/logs/client.jsonl"
```

On Linux, convert the executable directly: `llvm-gsymutil --convert="$exe"
-o "$work/rpc.gsym"`. Both peers use the same executable pack and record
their own load addresses. Serve `"$work/site"` as above.

Entity references are links according to their **target**, regardless of the
role chosen by the author. Following a link opens the entity's virtual log,
focused on its definition when available. A record is itself a `log.record`
entity: its address opens its own virtual log. **Referenced by** lists actual
mentions of that record; references to a *different entity defined there*
belong to that entity's log. Unresolved external targets remain visible.
**Frequency** counts distinct records in these same virtual logs.

The browser namespaces local IDs by execution. It recognizes the global
`log.guid` identity property of a bound `log.process`; if the owner is
ambiguous, specify `--execution GUID=FILE` instead of that positional file.
Streams with no execution GUID get a separate content-based file namespace
for local navigation, never an invented cross-process address. Source names
in the UI default to the input filenames without their extensions.

## Compare the compiled telemetry schema

Applications can serialize `sprintr_prototype::schema::catalog()?` before
starting the logger. The DFE example exposes this as an export-and-exit flag:

```sh
cargo run -q -p sprintr-prototype --example dfe_hierarchy -- --print-telemetry-schema > head.json
sprintr schema diff base.json head.json > telemetry-diff.md
sprintr schema diff base.json head.json --format json
```

Generate both catalogs from the same binary target and feature set. The JSON
catalog includes resolved relation names, declaration origins, entity identity
rules, static named values, statement and `structured!` templates, and ordered
argument bindings and capture types. A dynamic `{}` slot stays dynamic; the
exporter never calls user formatters or samples runtime entity payloads.

The report compares fields rather than lines of JSON. Moving an unchanged
statement is silent; repeated statements retain their multiplicity. For an
edit in the same file and module, unique wording or a unique nonempty sequence
of argument bindings can identify the pair. Ambiguous changes appear as
removals and additions. Differences are informational (exit status zero);
invalid input and I/O failures are errors.

## Try it

```sh
cargo run --quiet -p sprintr-prototype --example json_lines -- record
```

After the startup announcement:

```json
{"seq":1,"stmt":2,"thread":88888,"ts":1704067200123456789,"attrs":{"log.stack":[4336737584,4336770768]},"args":["Ada",42],"defs":{"log.relation:account.name":{"kind":"attribute","type":"string","desc":"Account name"},"log.statement:2":{"attrs":{"log.level":"INFO"},"refs":[{"account.name":{"$arg":0}}],"msg":"hello {@account.name}, value {value:04x}","source":{"mod":"json_lines","file":"crates/sprintr-prototype/examples/json_lines.rs","line":25,"column":17}}}}
{"seq":2,"stmt":2,"thread":88888,"ts":1704067200124567890,"attrs":{"log.stack":[4336737584,4336770768]},"args":["Grace",42]}
```

```sh
cargo run --quiet -p sprintr-prototype --example json_lines -- record \
  | sprintr replay
```

```text
2024-01-01T00:00:00.122Z process 50316 started logging with sprintr 0.1.0
log.level = INFO, process.pid = 50316, telemetry.sdk.name = sprintr, telemetry.sdk.version = 0.1.0
2024-01-01T00:00:00.123Z hello Ada, value 002a
log.level = INFO, account.name = Ada
2024-01-01T00:00:00.124Z hello Grace, value 002a
log.level = INFO, account.name = Grace
```

See the [prototype API and format subset](crates/sprintr-prototype/README.md)
for [nested structured arguments](crates/sprintr-prototype/README.md#structured-arguments),
anonymous and [scoped named entities](crates/sprintr-prototype/README.md#globally-and-locally-named-entities),
[scoped entity context](crates/sprintr-prototype/README.md#scoped-entity-context),
implicit captures, positional expressions,
caller-owned writers, and [deferred call-stack symbolization](crates/sprintr-prototype/README.md#call-stacks-and-symbols).
The [DFE hierarchy example](crates/sprintr-prototype/examples/dfe_hierarchy.rs)
shows two batches traced through an engine, group, pipeline, and node.
`crates/sprintr-prototype/examples/exception_chain.rs` shows a Rust error
enum wrapping a structured cause, a warning that refers to it, and
`Caused by:` playback in a separate process.

## Direct OTAP logs (scalar prototype)

The optional `sprintr-prototype/log-bridge` feature provides `LogBridge::record`
for applications that already own the Rust `log` facade. Filter before calling
it. A statement definition stores the original level, target, module, file and
line once per observed callsite; occurrences store the formatted message and
the active sprintr context. DEBUG and TRACE retain their native OTAP severity.
In the native viewer, **record count → Frequency → callsite** groups these records by source
and opens the individual occurrences. No global logger is installed by the SDK.

The existing logging macros can write directly into the four OTAP **logs**
tables. The writer accepts strings, unsigned integers (through `i64::MAX`),
signed and floating-point [measurements](README.md#measurements-on-an-event),
qualified record addresses and declared references to published entities.
It captures the native call stack and publishes statement and schema
definitions on first accepted use. `span!` starts and ends are log records;
ordinary records inside a span carry its native trace/span IDs and flags.
Pass a `GlobalEntityRef` to a declared entity role in a sentence, e.g.
`info!("waiting for {}", contested = &shared)`, or use
`contested.context(&shared)?` to carry it in context. Both `args.<slot>` and
`context.<role>` store a `$ref` map with the exact definition address.
The native browser resolves both its record address and entity key. An
exception record defines `defs.exception:<uid>` and links to its source
through `context.exception.cause`. A failed `result` field adds a qualified
`context.<field>.error` link on the reporting event. Custom sinks supply
`Sink::execution_guid()` to qualify these links. Unrecorded local handles
and general structured arguments still report errors on this output.

```sh
git submodule update --init -- tools/otel-arrow
work=target/otap-scalar-demo-0001   # must be new
cargo run --locked --manifest-path crates/sprintr-otap/Cargo.toml --example scalar -- "$work"
weaver registry live-check --v2 -r "$work/registry" --project-config "$work/matchers.toml" \
    --input-source "$work/samples.json" --input-format json --format json -o "$work/report"
```

The example writes a length-delimited OTAP `BatchArrowRecords` stream and
decodes the two batches back to OTLP and sprintr messages. Each scalar
argument is a separate `LOG_ATTRS` row: the macro supplies `args.0`, `args.1`,
etc., and the value goes directly into `str` or `int`. For example, in DataFusion:

```sql
CREATE EXTERNAL TABLE log_attrs STORED AS ARROW
LOCATION 'target/otap-scalar-demo-0001/log_attrs-0000.arrow';
SELECT key, "str", "int" FROM log_attrs
WHERE parent_id = 1 AND key IN ('args.0', 'args.1') ORDER BY key;
```

For the first application record this returns `checkout` and `1`; `parent_id`
is local to that batch. The second occurrence reuses the same statement in
the next batch. Weaver samples come from decoded data; the linked catalog
supplies the slot keys for the registry. Each
`defs.<definition-key>` attribute holds just that definition's object. A
reader can select `defs.log.statement:2` before decoding its CBOR value.

`sprintr-otap` is a separate Cargo workspace so the default SDK build does not
need Arrow, DataFusion or a submodule checkout. `BatchSink` takes an execution
GUID, scope name, record-count and payload-byte budgets, and a callback that
accepts or rejects a sealed batch as a unit. Call `flush()` to observe delivery
errors; after a callback rejection the same batch is available for retry.

An application with worker threads can call `Logger::start_process()` instead
of installing a scoped logger on each worker. The threads share one OTAP
output and its first-use definitions. Instrument spawned futures with
`future.instrument(span)` to carry their span identity and entity bindings; selecting
an output does not select a parent span. After joining the workers, call the
returned handle's `finish()` to flush and report rejected records.

For local Parquet output, enable `recording` and call `recording::create_tables`
on an empty staging directory. For a scoped logger, pass `recording::parquet_sink`
to `Logger::new`. Its first `flush()` drains the worker and closes the files.
Publish the directory only if that call succeeds. `recording::parquet_sink_with`
also calls an observer on each sealed OTAP batch before export. An observer
error stops the worker and is returned by `flush()`.

For a single process recording across threads, call `recording::start_pipeline`
with the staging directory, execution GUID, scope name, batch row and byte
limits and per-record byte limit. Each thread encodes independently and copies
each accepted event into reusable owned storage before the logging call
returns. Admission uses a bounded `flume` channel (4,096 events and one
batch's payload budget). For debugging, the emitting thread waits when
either limit is reached. This can slow the application, including an async
worker. An event larger than the entire payload budget fails immediately.
If the consumer exits, blocked producers wake and the recording reports
the failure at `finish()`.

One consumer builds native OTAP batches with a scope per emitting thread.
It seals on row or byte limits, after 200 ms, or at shutdown. Both recording
paths use the DFE Parquet exporter's `WriterManager` in process. It appends
batches to the four tables in one partition until file rotation or close.
Sprintr expands batch-local Arrow dictionaries to their value types for
storage, so the first batch's index width places no limit on later batches.
Parquet still chooses its own dictionary encoding. Stop producers and wait
for `finish()` before publishing. A write failure or 30-second drain timeout
leaves the recording unpublished by the caller.

### Browse a recording larger than the query memory budget

`sprintr-serve` opens **closed, partitioned Parquet** on the local machine.
It builds temporary on-disk indexes for records, definitions, statements
and incoming references once on open. The browser requests pages; it never
downloads Parquet or needs DFE to stay running. The original static
JSON Lines browser remains available.

```sh
manifest=crates/sprintr-otap/Cargo.toml
cargo build --locked --manifest-path "$manifest" --features browser,recording,send \
    --bin sprintr-serve --example recording --example send
bin=crates/sprintr-otap/target/debug   # or $CARGO_TARGET_DIR/debug
"$bin/examples/recording" target/large-logs-0001 9000 6144 512
"$bin/sprintr-serve" target/large-logs-0001 --memory-mib 32
```

Open the printed loopback URL. **Log** starts with one chronological lane,
including untraced startup records. The first line colors arguments and links record
references. The second shows recorded associations and the callsite.
Hover or focus a value for details. The right-hand increment measures time
since the previous displayed record in that lane; text determines row height.

Choose what you want to explore:

- **A row** opens record details. Follow `recording.requested_by` to the
  original request and **Referenced by** back to a sample. **Stack** shows the
  callers. A traced record also offers **Trace waterfall** and **Relationships**.
- **A value** opens actions for that value, such as filtering or comparing
  traces. **Record details** returns to the whole event.
- **The record count** beside `sprintr` opens actions for the current log.
  **Frequency** ranks distinct records across the selection. **Time overview**
  groups them into time bins. Choose **Log** or **Back to records**
  to resume reading.

Use **Up/Down** to step through records, **Left/Right** to follow the first
record reference or backlink, **A** for record details and **Esc** to close.
Browser Back restores the previous selection.

#### Explore one selection in several views

The shelves above the records show the current query. Select a shelf to
edit it, or select a value in a log sentence to see which shelves it can
change. **Display** switches views while keeping the selection.

**From** chooses the recording. **Where** selects matching records; leave
**Equals** blank for presence, or use `i:42` for an integer, `f:1.5` for a
float and `s:42` for text.
**Expand** adds the surrounding traces to the matches. **Group by** arranges
the result, **Measure** selects a numeric argument and **Having** keeps
groups with at least the specified record count. In **Table**, **Order by** sorts groups
by record count, sum, first appearance or name. Each group counts distinct
records. Each matching argument slot contributes once to its sum, minimum
and maximum. A dash means there were no numeric samples.

For example, in a Watertown rollup recording choose:

| Query | Value |
|---|---|
| Where → Attribute present | `watertown.io.bytes_read` |
| Group by | Role or attribute → `watertown.io.target` |
| Measure | `watertown.io.bytes_read` |

Switch between **Table**, **Log** and **Activity**. Click a table row's
name to read that group's records. **From → Pivot from these records**
starts another selection from those record addresses, independent of the
visible page, time window or focus. For example, regroup one object's reads
by thread. Each **Input** link reopens an earlier selection. Up to four
input stages travel in the URL; the server writes their addresses to
temporary Parquet in the recording browser's scratch directory.

In **Activity**, time runs down the page. Columns are groups. Wider marks
represent more records in that time interval. Click a dense mark to zoom
in or a single record to inspect it in **Log**. For individual Watertown
reads grouped by target, the horizontal axis instead shows byte offset
from zero to that object's size. Amber marks show partial reads.

**Relationships** groups direct references by their recorded roles.
Click a name to focus on that entity. Neighbors share a record with it;
the example sentence opens that exact record. A shared record alone says
nothing about causality. **All direct uses** starts a fresh search across
the loaded recordings. **Overlay** outlines spans and marks events in the
example's waterfall where the current selection uses the named neighbor.
Remove the overlay to return to the original selection.

#### Compare requests using the same lock

Use the [native browser binaries](#browse-a-recording-larger-than-the-query-memory-budget)
and a new output directory:

```sh
"$bin/examples/recording" --locks target/lock-demo-0001
"$bin/sprintr-serve" --input 'Lock contention=target/lock-demo-0001'
```

In **Log**, select `metadata` in “waiting for metadata” or in the
`recording.contested` context below it. The active span identifies request B.
Both occurrences open the same actions and count as one record.
Choose **Compare traces using this entity**. The shelves now read
**Where → Uses metadata**, **Expand → Participating traces**, and
**Group by → Trace**. Switch **Expand** to **Matches only** to see the five
direct uses. Switch back to see all twelve records in A and B, including
the query that ran while B waited. Follow the release reference on B's acquisition
to see the exact predecessor. The registration trace and an unrelated
same-caption lock stay outside this comparison.

For comparison, **Highlight uses** keeps the whole log. **Filter by
recording.contested** selects just the waiter. **Expand → Participating
traces** brings back request B.
**Show all mentions and definitions** gives the five uses and the publication.

Choose **Group by → Trace**, or choose **Role or attribute**, enter
a declared name such as `recording.held` and select **Apply**. Each lane's
count offers **Pin** and **Summarize lane**. The log's **Summarize visible
records** ranks statements and directly used entities across all visible
lanes and the full time range in view, including records beyond the reading
page. Choose a statement to filter to that callsite. A record in two lanes
counts as one visible record and two placements.

Select a declared numeric argument and choose **Measure** to see its sum,
minimum and maximum. For example, measure `watertown.io.bytes_read`
in an object's lane to total the bytes returned. The panel shows both the
number of values and the number of records carrying them. Each argument
slot contributes once, even if its record appears in multiple lanes. These
summaries operate on raw values; summing cumulative readings does not
give the total change. Select
**All visible lanes** to compare with the total across lanes.

To compare closed recordings, supply a name for each directory instead of
the single positional directory:

```sh
"$bin/sprintr-serve" --input cold=target/cold-0001 --input append=target/append-0001
```

Choose **Group by → Source**, then open the record count for
**Lane-relative**. Each lane starts at its first record in scope,
before filtering. Choose a declared argument, then **Highlight this attribute** to compare different
values. Switch to **Group by → Trace** to align each trace at its own first record,
or **Shared time** to compare recorded timestamps. The source selector
limits the search, including any expansion to surrounding trace records.
The reader rejects duplicate logical record addresses, incompatible
declarations and conflicting module maps for the same execution.

The generator takes a **new directory**, sample count, payload bytes per
sample and maximum rows per batch. Each sample's `text` argument contains
varying printable filler so repeated values don't compress the demo down to
a few KiB. Long strings show a character count in the log; select the row
then **Load fields and definitions** for a preview.
The generator writes and releases each sealed batch.
`--target '#/log.guid/…/log.thread/…/log.record/…'` makes the samples
refer to an existing record, including one from another execution.
`--memory-mib` bounds DataFusion's query pool, **not total process RSS**.
`--scratch DIR` selects the disk for temporary indexes and query spill.
Allow space for both; indexes are recreated on open and removed on graceful
shutdown. Messages and field previews are bounded; the Parquet files
retain complete values. This native view handles the direct writer's
scalar arguments and qualified record and entity references.

**DFE wire path.** The generator writes Parquet through the same embedded
exporter as a process recording. `--otap` also saves each original OTAP
batch, with its own dictionaries, in `wire/`. To exercise a native OTAP
receiver, generate a small single-batch stream with
`"$bin/examples/recording" --otap target/wire-demo-0001 2 64 16`.
Build `df_engine` with `--no-default-features --features otap,parquet,crypto-ring`.
Run it in a new directory containing `parquet/`, using
[`examples/native_browser/dfe.yaml`](examples/native_browser/dfe.yaml).
Send `wire/batch-0000000000000000.otap` from the generated directory with
`"$bin/examples/send" FILE`. Stop DFE gracefully, then point `sprintr-serve`
at its `parquet/`. A receiver acknowledgement is not proof of persistence.

`tools/otel-arrow` temporarily pins [the Parquet ID fix on the fork](https://github.com/jmacd/otel-arrow/commit/d9fd366f2eb5d8d812eddb65bb710b36c1b19615).
When appending multiple batches to one partition, the exporter must remap
nested resource and scope IDs along with the attribute parent IDs. The
reader rejects orphaned attributes rather than guessing process or thread
identity.

### Measure span duration from logs

```sh
# Use the `bin` directory from the build above. Both output paths must be new.
"$bin/examples/recording" --spans target/span-demo-0001 10001 509
"$bin/sprintr-serve" target/span-demo-0001 --memory-mib 64 \
    --export-spans target/derived-spans-0001.parquet
datafusion-cli -c "SELECT count(*) AS observed, count(duration_ns) AS complete,
    approx_percentile_cont(duration_ns, 0.95)/1e6 AS p95_ms
    FROM 'target/derived-spans-0001.parquet'"
```

The count includes roots and children. The generator keeps at most 32 spans
open, starts overlapping siblings, and emits one start and one end per span
plus the logger's startup record. The example uses real wall-clock timestamps,
including any time spent writing batches; it is a simulation, not an SDK benchmark.

DataFusion reads `SPAN_START` and `SPAN_END` from the **statement definition**.
The [pairing query](crates/sprintr-otap/src/browser/span_intervals.sql)
groups by the two native `LOGS` correlation fields across all partitions and
threads. `duration_ns` is end minus start for exactly one of each; it is NULL
for an absent endpoint, duplicate endpoint or end earlier than start. Zero is
a valid duration. The [derived view](crates/sprintr-otap/src/browser/otel_spans.sql)
adds the formatted operation name, parent span ID, flags and tracestate at
creation, both record addresses, and endpoint counts. `outcome` comes
from `span.outcome` on the unique end record (`ok`, `err`, or NULL).
The OpenTelemetry `status_code` is 2 (ERROR) for `err` and 0 (UNSET)
otherwise. A recovered error inside the span leaves its status alone.
This is queryable
Parquet, not an OTLP Trace Service request. To browse the original logs
instead, omit `--export-spans`: use **record count → Frequency → span** or
click a span ID in **Record context** to open its log. Each endpoint links to the other.

To find spans by a recorded value, choose **record count → Frequency → attribute**,
then choose a name and a value. **Matching spans** under the filtered record
count lists each correlated span once,
even when several of its records match. Declared attributes are shared across
statements, independent of slot. For an unbound argument, choose **Frequency
→ statement**, then its placeholder, e.g. **shard (args.0)** in `read shard
{shard:x}`. Following an unbound value from record details also selects that
statement. Removing the statement filter clears its argument filter.
String `"1"` and integer `1` are separate values.

**Trace waterfall** fills the window with one SVG. Time runs left to right:
each filled block starts and ends at its recorded times. Read down the canvas
from parent to children; each sibling subtree appears in start order. A child
can extend beyond its parent. A span with no measured duration is a point.

Scroll to zoom at the pointer, drag to pan, or click a block to focus it.
As each block gains room, it shows its name, then duration, start offset and
parent, then event messages at their recorded times. This works without a
selection, even in a large trace. Zoom closer to see **Start stack** inside
the box, even if the span started to the left of the visible time window.
Frame `#0` is the recorded statement source; subsequent lines are callers,
innermost first. For recordings with an execution-specific
`modules-<32-digit-log-guid>.json` (`symbols::ModuleMap`), provide the exact
local executable or debug object with `sprintr-serve RECORDING --symbols FILE`.
Repeat the flag for additional images. The reader matches each artifact's
Mach-O UUID or ELF build ID, relocates return PCs using that execution's map,
and shows demangled functions and available source lines. Hover a frame for
its full name, inline chain and original PC. Without coverage it shows the
recorded image and linked address, or the raw PC if no map is available.
Zoom in to reveal more frames in order, down each column. The heading shows
how many fit until the whole stack is visible. Opening the waterfall from a log
record shows that record's **Event stack** in its span instead.
Span lettering below 12 CSS pixels is omitted. Click an event dot for its exact
record, or press **T** for the selected span's log. **Home** or a
double-click on empty space fits the trace. The arrow keys pan; **+** and
**-** zoom. Press **G** for **Relationships** or **L** for the span list.

Hover or keyboard-focus a span to see its **scope** in the translucent panel
anchored to the left edge of the canvas. The
overlay walks recorded parent IDs from the root to that span, including
off-screen parents. Each group names the span that supplied its `key = value`
rows. Pin the panel and hover a key for its declared type or a value for its
unclipped preview. Rebinding a name stays visible
under its own span; an unchanged propagated entity role is shown once.
Press **A** to pin the overlay for scrolling. Click an entity-valued binding
to focus on its target in **Relationships**; **Esc** dismisses the overlay.

The overview is a miniature of the same waterfall: long horizontal marks are
long spans, and blank space is time with no recorded span on those rows.
The translucent **Color by depth** key lists the depths in view and an example
span name for each color. The five colors repeat by ancestry depth. Collapse
the key to see beneath it. Click a band of miniature spans to drill in.
When several rows fit in one pixel, the overview paints occupied pixels with
the most common contributing color; zooming separates the individual spans.

#### Earlier entity graph bookmarks

Saved **Entity graph** links with an entity or camera still open the earlier
canvas. Time runs down the
left waterfall; on the right each entity appears once, grouped by its recorded type.
Event markers and definitions recorded at the same time share a vertical
coordinate. Simultaneous definitions spread horizontally within their type.
Use **Application entities** to find recorded instances by type without
hunting for a dot. An entity's **Related records** opens its definition and
uses in the selected trace when they share one exact definition reference.

For `object_store.object` selections, the inspector plots returned byte
intervals over time. It reads declared integer `watertown.io.offset`,
`watertown.io.bytes_read` and `watertown.io.size` arguments on the same
record as the `watertown.io.target` reference. Follow a rectangle or the
interval list to the exact event in the waterfall. The vertical axis starts
at byte zero and increases downward; teal covers a whole object, amber a
partial range. Each streamed chunk ends at its delivery event.

The line at zero marks the recorded root start, or the first trace event if
the root definition is missing. Earlier definitions appear above it in a
separately scaled time band. Definition time is the earliest publication in
this recording, not necessarily creation time. A stack uses its first capture;
unresolved targets without a timestamp occupy an explicitly undated band.

Opening from a log centers that event at detail scale. **Selection details**
shows its message, arguments and context; **Show stack** goes straight to
all captured caller PCs in order. **Statement** opens the source definition.
Click a node in the overview to zoom straight to its details. At detail
scale, clicking inspects a node without moving the canvas. **Follow a
connection** navigates either direction and reveals
the target at detail scale. Drag to pan. Scroll or pinch to zoom at the
pointer, or use the zoom slider. **Whole trace** returns to the overview;
**Zoom to selection** finds the selected node again. A saved URL restores
its selected identity and camera.

**Span lanes** and **Span list** retain the earlier bounded waterfall views,
with filters and alternate role labels. The entity canvas pages the trace's
graph facts into the browser; it retains the graph for local navigation.
Use span lanes to explore a recording too large to hold that graph in browser
memory.

## An RPC exchange as OTAP Parquet

This section documents the existing RPC fixture's trace export. The
[direct writer design](ARCHITECTURE.md#direct-otap-log-output) uses OTAP logs.

The two `ping` calls use identical application data. What distinguishes them
is their accepted `(process GUID, thread, sequence)` addresses. Each RPC
packet carries that address **and** the actual native trace/span IDs of the
sending observation. The responding observation inherits the trace and has
its own span ID. These transport facts live under the optional `otel` field;
they introduce no `native_span` or end-marker entities. Plain sprintr logs
require neither this metadata nor an OTel exporter. The fixture projector
also reads older `rpc/1` recordings that carried native IDs in context roles.

From the repository root, build the DFE and Watertown from their pinned
submodules and record the two peers. The fixture accepts only a new output
directory; it does not use a ClickHouse server.

```sh
sh examples/rpc_graph/otap/build.sh
root=$PWD
work=$root/target/rpc-otap-0001
python3 examples/rpc_graph/run.py --record-only "$work"
target/debug/examples/rpc_links spans "$work/server.jsonl" "$work/client.jsonl" > "$work/trace.pb"
mkdir "$work/parquet"
(cd "$work" && "$root/target/dfe/debug/df_engine" --num-cores 1 \
    --config "$root/examples/rpc_graph/otap/dfe.yaml")
```

In another terminal at the repository root, send the binary OTLP request:

```sh
work=$PWD/target/rpc-otap-0001
curl --fail-with-body --header 'Content-Type: application/x-protobuf' \
    --data-binary @"$work/trace.pb" http://127.0.0.1:14318/v1/traces
```

Gracefully stop the DFE after the export succeeds so all Parquet writers
close. Install two read-time views in a **new local pond** and compare the
result with the original recordings:

```sh
python3 examples/rpc_graph/otap/pond_fixture.py --pond-bin "$PWD/target/watertown/debug/pond" \
    "$work/parquet" "$work/query" "$work/server.jsonl" "$work/client.jsonl"
target/watertown/debug/pond --pond "$work/query/pond" cat /graph/edges --format=table
```

`/graph/records` assembles observations using the Parquet partition and
physical parent IDs; `/graph/edges` resolves the native span pair **and**
the graph address. Filter `source` for outgoing links or `target` for
backlinks. The fixture imports the original payload files as separate
FileTables, retaining `_part_id` from each file's directory. It does not
decode CBOR or prejoin rows outside DataFusion.

To exercise separate OTLP batches rather than one combined request, export
`spans server.jsonl` and `spans client.jsonl` individually and POST each to
one fresh DFE run. Check the second batch's resource and scope attribution
as well as its native links. Older exporters could preserve all four links
while assigning the second batch to the first batch's process or thread.

### Open the static record browser

Use the ordinary browser on the two recordings. Optionally compare its
record directory against the combined-batch Watertown `/graph/records` view.
Graph navigation uses the general reader's typed references, not the
fixture's `/graph/edges` query. The current static publisher and browser
are sized for recordings that fit in memory.

```sh
# One-time build of local browser assets (requires npm and curl).
sh crates/sprintr-cli/browser/assets.sh
# Requires Python with pyarrow, and the binaries built above.
sprintr browse --pond "$work/query/pond" --pond-bin "$PWD/target/watertown/debug/pond" \
    -o "$work/site" "$work/server.jsonl" "$work/client.jsonl"
python3 -m http.server 8000 --bind 127.0.0.1 --directory "$work/site"
```

Visit `http://127.0.0.1:8000/` and open **Frequency**. Expand `span` to see
each span value and the number of matching records that define or refer to it.
Click the row for **echo call 1** to open its timeline: client start, send,
server receive, client reply, and end. The root span's timeline includes child starts because
they name it as their parent. Processes, threads, and ordinary application
entities work the same way. Counts are distinct records, not mentions;
class totals count the union of their values' logs. **Timeline** and
**Frequency** share the same selection. The **Filters** section shows the
record count and any active source, format, or entity constraints. Remove one filter or
choose **Clear all** to see the whole recording without leaving the view.
Select **sending ping** to follow the RPC backlink to the server.
The new fixture uses Tokio for real async socket I/O, with one client
session and two instrumented child futures. Server records share the
propagated RPC trace but do not claim a local application span.

Select server record 1: its `log.record` argument, bound to `rpc.request`,
leads to the client send; **Referenced by** lists the client reply. The selected
address, filters, and view live in the URL, so Back and deep links work.
**Frequency → Message formats** also ranks formats by matching record count.
Clicking a record link inspects it while keeping the current list filters.
Entity references appear as links on the record. Click **span: echo call 1**
on the server receive: it opens the span's virtual log, focused on the
client record that defined it. The attribute `rpc.context` describes the
span's role in this record; it is not a new kind of entity. The same navigation
applies to other entity types. If the definition is missing, the link uses
the entity's recorded identity and opens its known mentions. Back restores
the previous selection.

On an entity timeline, records that supply properties for a selected entity
are marked **Recorded**, with that event's values shown inline by default.
For example, the span start supplies its name, IDs, parent, context
and start time; the end supplies its end time. The send, receive and reply
appear between them as ordinary mentions. The browser does not compare
against earlier values or compute a current state.

Select an event to see **Record details** on the right, including its direct
entity references. A span shows its **Span ID**, linked **Trace ID**, and
creation properties inline. In the demo, `echo call 1` inherits flags `00`
and no tracestate. After the session's amendment, `echo call 2` inherits
flags `01` and `ot=th:0` under the same parent. The server echoes those
values; the demo propagates a sampling threshold without making a sampling decision.
These identify the application span. A record's optional OTel transport IDs
remain in the recording. A trace explicitly logged as an
argument is itself direct. **Record schema** lists the supporting relations
by name; each name links to its virtual log. **Call stack** shows the statement's source first, followed by
caller frames in capture order. Embedded symbols supply names and lines;
unresolved callers retain their recorded hex addresses.

Only the published directory is needed at serving time. It includes the
DuckDB-WASM worker and its matching signed Parquet extension; browser
queries stay on the page's origin. Anyone who can access the site can
download the whole recording, regardless of which filters are selected.

## Earlier ClickHouse navigation experiment

`examples/rpc_graph/run.py` starts a loopback TCP server on an ephemeral port,
runs a separate client through two identical ping/echo exchanges, and saves
one JSON Lines log per process. Each packet carries the sender's accepted
record address, not just a shared request ID. The fixture derives each row's
execution identity from the `rpc.process` entity in the log itself.

```sh
cargo build --locked -p sprintr-prototype --example rpc_links
python3 examples/rpc_graph/run.py --host YOUR_SSH_HOST target/rpc-graph-0001
```

Use a **new output directory** on each run. The remote host needs a running
ClickHouse server and a `clickhouse-client` config at
`~/.config/sprintr/clickhouse-client.xml` with access to the `sprintr_rpc`
database. The harness uses SSH; no public database port is required.
`examples/rpc_graph/schema.sql` creates the records table, target-ordered
backlinks, and a navigation view. The runner imports the server log first,
checks the missing targets, then imports the client log and checks the exact
forward and inverse paths. Its run ID and records remain available for SQL:

```sql
SELECT source_peer, source_template, role, path, target_peer, target_template, resolved
FROM sprintr_rpc.navigation WHERE run_id = '<printed run ID>';
```

Filter `source` by the printed focus address to follow its outgoing link;
filter `target` by the same address to see who referred to it. This fixture
indexes the two typed RPC roles, not arbitrary fields of all sprintr events.

## Workspace

| Crate | Purpose |
|-------|---------|
| `sprintr-cli` | Installable `sprintr` command for reading recordings |
| `sprintr-message` | Message representation, shared format grammar, and rendering |
| `sprintr-prototype-macros` | Compile-time format parsing and typed argument capture |
| `sprintr-prototype` | Public macros, direct JSON recording, reusable buffers, and playback |

The [separate `sprintr-otap` workspace](crates/sprintr-otap/Cargo.toml)
contains the Arrow writer, Parquet recorder and native browser.

## Performance

The JSON writer's `info!` uses compile-time-encoded statement templates and a stack array of borrowed
arguments. It writes directly into reusable heap or fixed stack storage,
without constructing an owned message or reparsing the format on the producer
path. Successful steady-state recording makes zero library heap allocations
once storage and definition bookkeeping are initialized. Repeated events emit
only `seq`, `stmt`, `thread`, `ts`, the event stack in `attrs`, and `args`, without re-encoding templates or taking
the schema registry lock. First use may allocate even with stack-backed storage.
Caller expressions, output sinks, initialization/growth, and
error reporting are outside that allocation budget.

The anonymous entity API captures a snapshot once, then emits references on
repeated use. JSON versus binary encoding is secondary to
preserving direct encoding, reuse, and low per-event overhead. Allocation
counts, throughput, latency, contention, and retained memory all matter.
The current allocation assertions do not establish production readiness.

### Direct OTAP producer baseline

In GitHub Actions, select **OTAP producer baseline** and **Run workflow**
to collect the benchmarks. Pushes run the correctness checks only.

On a performance host with `tools/otel-arrow` initialized, run the two
optimized binaries separately so the allocation counter stays out of timing:

```sh
manifest=crates/sprintr-otap/Cargo.toml
cargo bench --locked --manifest-path "$manifest" --bench producer
cargo bench --locked --manifest-path "$manifest" --bench producer_allocations
```

Each CSV compares three stages of the same workload on one thread:

| Stage | What one measurement includes |
| --- | --- |
| `arrow` | Hand-written DFE builder appends replaying already staged values. The fixture checks both `LOGS` and `LOG_ATTRS` against `BatchSink`, including timestamps, IDs, stacks and reference maps. |
| `sdk` | Capture and staging through a scoped OTAP logger into a counting sink. |
| `sdk+arrow` | The same statements through `BatchSink`, including Arrow buffer growth. |

Each batch has 256 calls. A call emits fixed text, changing scalars, a
record reference, a published entity reference, or a statement in a
prepared context. The `Span` case creates, enters and closes a fresh span
per call (start, member and end: 768 rows). Startup, publication of the
shared file, binding, callsite warmup and batch sealing are outside the
measurement. Extra batches and missing rows fail the run.

Timing reports percentiles of **101 batch means** in ns/call, not individual
event latencies. Allocation counts and bytes are totals for one batch.
Compare `sdk` with stack capture off and at the platform default. The
`arrow` replay includes appending the captured stack but skips unwinding,
clock reads, ID generation and CBOR encoding. Treat it as an append-only
baseline. The process-wide writer, contention and Parquet output need
separate measurements.

For application comparisons, the `recording-bench` feature adds discard
sinks under `sprintr_otap::recording::benchmark`. `copy_sink()` copies each
staged event into one reusable buffer on the producer. `queue_sink(limit)`
uses the pipeline's actual bounded channel with a draining worker that
recycles buffers without building Arrow batches. Finish the process logger
before stopping the clock. Compare each sink with and without caller stacks
to separate that optional cost from the cost of transferring events.

For a focused local check of queue pressure, use the development profile:

```sh
cargo bench --locked --manifest-path crates/sprintr-otap/Cargo.toml \
  --profile dev --features recording-bench --bench pressure -j 2
```

One or four producers offer 65,536 events with stacks disabled. The
consumer either runs throughout or starts draining when a producer
encounters a full queue.
The two stalls exercise the 4,096-row limit and a 64 KiB payload limit
separately. Each case must admit all 65,536 events, drain those plus the
startup announcement, return the reservation count to zero and finish
successfully. Use release builds for timing comparisons.

## Schema tooling

The `tools/weaver` submodule is retained for future schema work. It is not a
workspace member or a build dependency of this milestone. The old `sprintr-build`
helper and its example targeted the removed runtime and have been removed.

## Development

```sh
cargo test --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
```

Tests cover recording/playback, compile-time API errors, malformed input,
I/O failures, buffer rollback, and producer allocation budgets. Rust source
is ASCII-only. Document tests with `Scenario:` and `Guarantees:` comments.

## Provenance and license

The heap/stack storage and rollback implementation is adapted from the original
OpenTelemetry Arrow extraction. Its Apache-2.0 notices are retained; see
`LICENSE` and `NOTICE`. The obsolete Tokio-derived macro implementation has
been removed.
