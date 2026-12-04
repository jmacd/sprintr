# sprintr

**Structured PRINT in Rust**: an experiment in structured, formatted output with self-describing schemas
and in-log references. **Production-quality producer performance is a core
requirement of the experiment**, not an optimization postponed until later.
See [ARCHITECTURE.md](ARCHITECTURE.md) for the design and planned entity model.

The current milestone is a standalone JSON Lines logger and plain-text reader.
It pre-encodes statement templates and statically declared string attributes.
`info!`, `warn!`, and `error!` attach named levels to those static templates.
Call `start()` explicitly at application startup. Ordinary logging returns `()`;
before startup, it prints a warning and the event to stderr.
Logging calls deliver each event to the SDK as it is created. Events carry
a statement reference and typed arguments; first-use definitions
bootstrap the reader. Playback executes the stored formatting. It is not production-ready.
There is no Tokio, tracing, or OpenTelemetry SDK dependency.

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

## An RPC exchange as OTAP Parquet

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
one fresh DFE run. **Known limitation at the pinned DFE revision:** all four
native links resolve, but the second batch's spans retain the first batch's
nested resource/scope IDs while the corresponding attribute parent IDs are
renumbered. The verifier rejects this incorrect attribution. Use the combined
request above for the working demonstration; do not treat split-batch resource
or thread attribution as reliable until the exporter remaps both sides.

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
class totals count the union of their values' logs. Selecting a value
narrows the current filters. Remove an entity filter to broaden the selection.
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

Record details show directly included entities. Expand a span's **Properties
and schema** for its enclosing trace and recorded properties, grouped by the
record that supplied them. A start records the name, effective parent, IDs
and time; an end contributes its own timestamp. Ordinary mentions remain on
the timeline. Selecting one entity from Frequency also displays its property
history, without computing a mutable entity state. **OTel encoding** separately
shows the selected record's transport IDs when recorded. A trace explicitly logged as an
argument is itself direct. **Record schema** holds the supporting relation
definitions. **Call stack** shows the statement's source first, followed by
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

Additional attribute types, graph navigation, and binary
encoding are future work. The old tracing/OTLP runtime, adapters, and examples have been
removed rather than maintained as a second implementation.

## Performance

`info!` uses compile-time-encoded statement templates and a stack array of borrowed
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
