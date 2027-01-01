# Sprintr user guide

Start with a sentence you would like to read in a log:

```rust
info!("counter is now {}", count = *value);
```

That one argument gives you the number in the sentence and a numeric field
you can query. If two clients share this counter, you might also want to
know **which request changed it**, **who was waiting**, and **why an
increment failed**. You can add those facts without changing the sentence.

This guide follows that example from writing the first message through
reading a recording. Sprintr (Structured PRINT in Rust) is an experimental
Rust SDK. The examples use the current `sprintr-prototype` crate.

| I want to... | Start here |
|---|---|
| Read a real recording | [Two clients, one counter](#two-clients-one-counter) |
| Query a directory of OTAP Parquet | [SQL over recordings](#sql-over-recordings) |
| Investigate a bug or verify a test with an agent | [Sprintr debugging skill](.github/skills/sprintr-debug/SKILL.md) · [Headless queries and DuckDB](.github/skills/sprintr-debug/queries.md) |
| Instrument my Rust program | [First program](#first-program) · [Messages and fields](#messages-and-fields) |
| Follow an object through several requests | [Entities and names](#entities-and-names) · [Roles and context](#roles-and-context) |
| Time a function, block, or future | [Spans and operations](#spans-and-operations) |
| Follow a failure back to its origin | [Results and errors](#results-and-errors) |
| Connect threads, tasks, and processes | [Passing work to another owner](#passing-work-to-another-owner) |
| Choose where and how to record | [Writers and limits](#writers-and-limits) · [Cargo features](#cargo-features) |
| Investigate, compare, or export | [Reading tools](#reading-tools) · [Stacks and symbols](#stacks-and-symbols) · [Schema changes](#schema-changes) |
| Diagnose missing or surprising data | [Troubleshooting](#troubleshooting) · [Example index](#example-index) |

## Two clients, one counter

Run these commands from the Sprintr repository root. The repository pins
Rust 1.96.1. The first exercise needs only Cargo and the default workspace.

```sh
work=$(mktemp -d)
cargo run --locked -q -p sprintr-prototype --example rpc_lock > "$work/calls.jsonl"
cargo run --locked -q -p sprintr-cli -- replay "$work/calls.jsonl"
```

Ada and Grace each send one request over a loopback TCP connection. Two
server threads contend for the same mutex. Either can win. Here are some
of the observations you can put together if Ada wins, with timestamps
and addresses omitted:

| Request | Observation | What to follow |
|---|---|---|
| Ada | `client Ada: increment` | The root of Ada's trace |
| Ada | `server: increment Ada` | The child span on a server thread |
| Grace | `waiting for ...` | `server.waiting_for` identifies the lock |
| Ada | `counter is now 1` | `server.held` identifies that same lock |
| Grace | `counter is now 2` | The lock has changed hands |

Follow **one trace** to see a request cross threads. Follow **one entity**
to see two requests interact. An entity's *virtual log* is the set of
records that define or mention it. You can read that log even though the
application wrote a single stream.

Now give the counter room for just one more increment:

```sh
cargo run --locked -q -p sprintr-prototype --example rpc_lock -- --overflow > "$work/overflow.jsonl"
cargo run --locked -q -p sprintr-cli -- replay "$work/overflow.jsonl"
```

Find the server's `SPAN_END` with `span.outcome = err`. The reader shows
`counter overflow at 18446744073709551615` by following `span.outcome.error`
to the original exception. The failure carries the
`server.held` role. The end record does not: the handler has released
the mutex. The client logs a warning and ends with `ok` because it
successfully received and handled the rejection.

Here is one possible failed call in isolation. The right column shows
the two references to follow, with their addresses abbreviated:

```text
client  SPAN_START  client Grace: increment
server  SPAN_START  server: increment Grace
server  ...         waiting for the counter, then acquiring it
server  EXCEPTION   counter overflow at 18446744073709551615   server.held -> counter
server  SPAN_END    err                                       span.outcome.error -> exception
client  WARN        server rejected the increment
client  SPAN_END    ok
```

The lock tells you where the failure happened. The reference on the end
record tells you which failure the server returned. The two span outcomes
tell you how far it propagated.

Read the [whole program](crates/sprintr-prototype/examples/rpc_lock.rs),
the [mutex guard](crates/sprintr-prototype/examples/rpc_lock/mutex.rs),
or the [request and response protocol](crates/sprintr-prototype/examples/rpc_lock/wire.rs).

## First program

For a separate Cargo project, point the dependency at your checkout.
Keep the package name as shown so the function attribute can find the SDK.

```toml
[dependencies]
sprintr-prototype = { path = "../sprintr/crates/sprintr-prototype" }
```

Here is a complete `src/main.rs`:

```rust
use sprintr_prototype::{Reason, attributes, info, reason, span_result};

attributes! {
    /// Value of the server counter
    count: u64 = "counter.value";
}

#[span_result("increment for {name:s}")]
fn increment(name: &str, value: u64) -> Result<u64, Reason> {
    let next = value
        .checked_add(1)
        .ok_or_else(|| reason!("counter overflow at {}", count = value))?;
    info!("counter is now {}", count = next);
    Ok(next)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    sprintr_prototype::start()?;
    let value = increment("Ada", 0)?;
    increment("Grace", value)?;
    Ok(())
}
```

`start()` selects JSON Lines on stdout. Keep other program output on
stderr or [choose a separate writer](#writers-and-limits). Install the
reader once from the Sprintr checkout with
`cargo install --locked --path crates/sprintr-cli`. Then, from your project:

```sh
cargo run -q > calls.jsonl
sprintr replay calls.jsonl
```

For each call you'll see a span start, a message with `counter.value`,
and a span end with `span.outcome = ok`. Change the initial `0` to
`u64::MAX - 1` to exercise `?` on the second call. This little program
propagates the error out of `main`, so the process exits unsuccessfully.
The recording is still readable.

The remaining Rust snippets focus on individual choices. They assume
the application has started its writer, except where they show setup.

### How a line becomes a record

The compiler turns each format string into a **statement** with a source
location, fixed properties, and argument slots. Executing that statement
produces an **event**. The writer supplies definitions on first use and
refers to them again on later events. The reader formats the sentence.

In JSON Lines, `stmt` selects the statement, `args` holds the values,
`attrs` carries context and caller addresses, and `defs` introduces
definitions. `refs` can describe span membership or identify parts of a
structured argument. `ts` is Unix time in nanoseconds. `thread` and `seq`
locate the record within its execution. A `$ref` points to something
else in the recording, such as the particular exception that ended a span.

**Replay from the beginning.** Even the startup record supplies definitions.
Filter the rendered output or use a browser to select records. Cutting a
JSON Lines file down to its last ten lines can remove the definitions
needed to read all ten.

## Messages and fields

`info!`, `warn!`, and `error!` use the same printf-style grammar. Choose
the level for the observation. A warning, a failed operation, and the
creation of an error are three different things.

| Write | Meaning |
|---|---|
| `info!("ready")` | A fixed statement, no arguments |
| `info!("hello {name:s}")` | Capture a local string by name |
| `info!("hello {:s}", request.name)` | Take a positional expression |
| `info!("batch {id:04x}")` | Store an unsigned integer; print `42` as `002a` |
| `info!("batch {id:#04x}")` | Include the prefix: `0x2a` |
| `info!("count {}", count = n)` | Use the declared field's type; decimal for `u64` |
| `info!("count {:x}", count = n)` | Same numeric field, hexadecimal presentation |
| `info!("opened {session}")` | A handle, reference, or value with a structured encoder |
| `info!("state {state:?}")` | Capture Debug text now, in JSON Lines |
| `info!("{{{name:s}}}")` | Literal braces around the value |

Use `:s` for `AsRef<str>` and `:x` for `u8`, `u16`, `u32`, or `u64`.
Hex accepts `#`, zero padding, and a fixed width up to 4096. A bare
`{}` is for a declared attribute, a reference, or a structured value.
For ordinary decimal numbers, declare a `u64` field. Signed integers and
floats use [instruments](#measurements-on-an-event). Indexed slots and
named overrides are outside the current grammar.
For an unlabelled expression containing `:` or braces, use a local first.
Each placeholder evaluates its argument once per occurrence.

### When to declare an attribute

Use a local capture for something meaningful at one statement. Declare a
field when you want to filter or measure the same fact across statements.
In `count = next`, `count` is a static declaration, `next` is the Rust
expression, and `counter.value` is the name a reader sees.

```rust
use sprintr_prototype::{attributes, span};

attributes! {
    /// Input partition number
    partition: u64 = "input.partition";
    /// Columns requested by the caller, in order
    columns: [String] = "input.columns";
}

let selected = vec![String::from("temperature")];
let _read = span!(
    attributes = [columns.bind(&selected)],
    "read partition {}", partition = 7u32
).enter();
```

`partition` is in the span name. `columns` is stored once on the span
definition. The child spans can be traced back to it. Use `.bind()` for
`str`, `u64`, and `[String]` start properties. `[u64]` describes array
metadata such as `log.stack`. `entity(...)` declares a [role](#roles-and-context);
`result` declares an [outcome](#results-and-errors).

Doc comments are required and become recorded descriptions. Canonical
names are process-wide; dots are part of the name. Equal declarations
share a name. If declarations conflict, startup warns and gives the later
one a content-derived suffix. Use the recorded name when querying.

### Measurements on an event

Use `instruments!` to declare a number with a unit and a measurement
kind. Put the values you want in the sentence before `;`. After `;`,
list any additional declared fields. Both sides accept attributes and
measurements, and every expression is evaluated once per slot.

```rust
use sprintr_prototype::{attributes, info, instruments, span, span_end};

attributes! {
    /// Output partition
    partition: u64 = "scan.partition";
}
instruments! {
    /// Rows delivered by this batch
    output_rows: counter<u64> = "scan.rows", unit = "{row}";
    /// Bytes read since this scan started
    bytes_read: counter<u64> = "scan.bytes", unit = "By", temporality = cumulative;
    /// Change in the number of queued batches
    queued: up_down_counter<i64> = "scan.queued", unit = "{batch}";
    /// Current fraction of buffer capacity in use
    occupancy: gauge<f64> = "scan.occupancy", unit = "1";
}

let scan = span!("scan partition {}", partition = 3u64);
scan.in_scope(|| {
    info!("delivered {} rows", output_rows = 4;
        queued = -1, occupancy = 0.25, partition = 3u64);
});
span_end!(scan, "scan complete"; bytes_read = 1885, output_rows = 0);
```

The last line records **one** span end with a timestamp, stack, context
and two measurements. A zero is an observation. An absent field means
the statement supplied no value. Measurements belong to that event only;
`with!` cannot make them part of the context.

| Instrument | Value type | Delta (default) | `temporality = cumulative` |
|---|---|---|---|
| `counter` | `u64` or `f64` | Nonnegative increment | Running total |
| `up_down_counter` | `i64` or `f64` | Signed change | Net change since the start |
| `gauge` | `u64`, `i64` or `f64` | Current reading, no temporality | Not applicable |

Use `temporality = delta` to make the default explicit. The caller supplies
the value, whether measured inline or sampled from another source. Sprintr
records the raw numbers together. Readers can build histograms from them
or compute differences between cumulative readings of the same series.
Use finite floats and nonnegative counter values. A unit is required;
use `"1"` for a dimensionless quantity.

The catalog and recording describe each instrument as a `kind: "metric"`
relation with its numeric type, instrument, unit, description and, for
counters, temporality. The reader uses the statement's argument bindings
to find the values even when the sentence contains no placeholders.

### Importing a variable set of measurements

When another library exposes counters at runtime, map the ones you
recognize to declared instruments. Use `.read(value)` to pair each reading
with its instrument, then append the iterator as the last field after `;`:

```rust
let readings = counters.iter().filter_map(|(name, value)| match name.as_str() {
    "output_rows" => Some(output_rows.read(*value)),
    "bytes_scanned" => Some(bytes_read.read(*value)),
    _ => None,
});
span_end!(scan, "partition closed"; partition = 3u64, ..readings);
```

The same `..readings` suffix works with `info!`, `warn!`, `error!` and
`context!`. Each callsite caches one statement per distinct set of
instruments. A different input order or value reuses the statement. An
empty iterator emits just the fixed fields. Combine repeated readings of
the same instrument before passing them to the bridge; duplicates in the
iterator reject the event.

The compiled catalog marks these sites with `imports_measurements` and
lists their fixed arguments. Each recording supplies the exact argument
bindings for the sets actually observed. Prefer ordinary fields when
the set is already known at the callsite.

### When a value has several parts

For a value such as a point, keep the fields and their presentation
together. Implement `StructuredValue` once and pass the value directly:

```rust
use sprintr_prototype::{StructuredValue, ValueWriter, info, structured};

struct Point { x: u64, y: u64 }

impl StructuredValue for Point {
    fn encode(&self, out: &mut dyn ValueWriter) -> std::io::Result<()> {
        let Self { x, y } = self;
        structured!("({x}, {y})").encode(out)
    }
}

let point = Point { x: 3, y: 4 };
info!("position {point}");
```

Replay prints `position (3, 4)`. The record carries numbers and a reference
to the encoder definition. Inside `structured!`, bare strings and unsigned
integers work too. `ValueWriter` also offers `object`, `array`, and `entity`.
Pass children through the writer so it can track references and cycles.
Nesting beyond 32 structured values rejects the record. See the
[structured argument examples](crates/sprintr-prototype/README.md#structured-arguments).

## Entities and names

A point is usually a value. A mutex is an object you want to recognize
again. Two mutexes can have identical contents and different histories.
Choose how a reader will tell them apart.

```rust
use sprintr_prototype::entities;

entities! {
    /// An RPC server
    #[named(global)]
    server: &'static str = "server";
    /// A lock named within one server
    #[named(within = server)]
    lock: &'static str = "server.lock";
}

let west = server.named("west");
let counter = lock.within(&west).named("counter");
```

The identity is `server.lock:[["west"],["counter"]]`. The same key
under `east` names a different lock. The parent comes from `within`,
independently of whichever span happens to be current.

| Need | Declaration and construction |
|---|---|
| One key, with no separate payload | Typed `#[named(global)]` or `#[named(within = ...)]` as above. `.named(key)` returns a `NamedHandle` directly. |
| A stable key plus a description | `#[named(global, id = user_id)]` with a declared ID attribute. Use `.named(key, object)?`. Scoped names accept `within` and `id` together. |
| A compound key | `id = (region, station)` with ordered attributes. Pass a pair, or an array of `IdentityValue` for longer mixed keys. |
| A fresh identity on every creation | `#[anonymous] session = "session";` then `session.new(object)?`. Clone the handle to keep the same identity. |
| A fixed vocabulary | `#[named(global)]` with a block of documented values such as `environment::STAGING`. The SDK declares log levels this way. |

Typed keys include `u64`, `String`, and `&'static str`. A newtype can
implement `EntityKey`. Rust checks the key and parent types. `handle()?`
on a typed name prepares its underlying `EntityHandle` explicitly.
The payload forms take a serializable object and check the identity at
construction. Treat descriptions as immutable; record changes as events.
For a name unique within one span, declare `within = sprintr_prototype::schema::span_start`
with an explicit ID attribute and pass a `&SpanRef` to `.within()`.
`EntityHandle::identity()` exposes the key values, declaration and enclosing
identity for readers that need to inspect the components.

Use an identity shared across executions only if the name really denotes
the same thing. A process-local lock that gets recreated on restart may
need a server **incarnation** in its key. See [all naming forms](crates/sprintr-prototype/README.md#globally-and-locally-named-entities).

## Roles and context

An entity answers *which lock?* A role answers *what is this request doing
with it?* Continue the `server` and `lock` declarations above:

```rust
use sprintr_prototype::{attributes, info, prelude::*};

attributes! {
    /// Lock this handler is waiting for
    waiting_for: entity(lock) = "server.waiting_for";
    /// Lock this handler holds
    held: entity(lock) = "server.held";
}

info!("waiting for {}", waiting_for = &counter);
```

The role on that argument applies to one record. Once you actually have
the lock, use a scope for everything that runs under it:

```rust
{
    let _held = with!(held = &counter).enter();
    info!("reading the counter");
    // Helpers called here inherit server.held too.
}
info!("reply ready");
```

The [RPC mutex](crates/sprintr-prototype/examples/rpc_lock/mutex.rs)
stores the context guard alongside the real mutex guard. It records a
wait only when `try_lock` reports contention. This keeps the observations
accurate for every caller.

| Scope style | Use it when... |
|---|---|
| `let _held = with!(held = &counter).enter();` | The rest of this block shares a role. Keep the guard in a variable; `let _ = ...` drops it immediately. |
| `let binding = held.context(&counter)?;` | You want to check preparation once, then reuse `binding.enter()` or `binding.in_scope(f)`. |
| `with!(binding)` | You want a detached snapshot with prepared roles. `with!(held = &counter)?` also prepares a binding. Later entries replace earlier ones for the same role. |
| `#[sprintr_prototype::with(binding)]` | A whole function or method shares a prepared role. `#[sprintr_prototype::with(held = lock_ref)]` prepares one from a parameter and uses `?` for setup errors. |
| `Context::current()` | Save the entire current context for later. `get`, `insert`, and `remove` inspect or edit one snapshot. |
| `Context::root().in_scope(f)` | Run with an empty context. A snapshot replaces the whole context; a single binding overlays one role. |
| `context!("queued job {id:x}")` | Record the creation of a snapshot. `origin()` gives that event's address if accepted. Enter the snapshot separately. |

Import `prelude::*` for `with!`, `EnterContext`, and `Instrument`.
Fluent `.enter()` and `.scope()` on a failed binding report the problem
and retain the inherited context. Use `with!(...)?` when the caller should
handle setup failure. A snapshot carries context, not the selected writer.

## Spans and operations

`span!` immediately records a start, picks up its parent, and returns the
one owner responsible for closing it. Entering makes it current. A span
can be entered more than once. Its duration includes the gaps.

### Synchronous code

Use an ordinary guard for a block. Drop closes the span even on an early
return. If you have the result in hand, pass it to the guard:

```rust
let _parent = extract(&request.headers).enter();
let handler = span!("server: {:s}", request.method).enter();
handler.finish(increment(counter))
```

Use `span_end!` for a custom closing sentence or to add fields to a
result-aware close. It consumes the span, entered guard or transferred
owner exactly once. The result form returns the original `Result`:

```rust
span_end!(handler, result = increment(counter); queued = -1)
```

On failure the reader shows the linked diagnostic's message when available.
Its arguments and measurements stay on the original exception. The end
record retains its own fields and `span.outcome`.

`finish` records the outcome and gives you back the same `Result`.
Pass the **whole result**. Writing `increment(counter)?` before `finish`
would return early on failure and leave the outcome unspecified.

Use `#[span_result]` when the whole function is the operation. It has the
same format grammar as `span!`, including declared arguments. It sees the
result of `?`, `return`, and the final expression. The [RPC client](crates/sprintr-prototype/examples/rpc_lock.rs)
uses this style; the server uses a guard because it first restores the
client's context.

### Asynchronous code

Give the future the context it needs. Each poll and the inner future's
cleanup run in that context. Yielding restores the executor thread's
previous context. **Keep synchronous guards out of `.await`.**

```rust
use sprintr_prototype::{Instrument, span};

read_input().instrument_result(span!("read input")).await
```

| Form | Who closes the span? |
|---|---|
| `work.instrument_result(span).await` | The future. A ready `Result` supplies the outcome. |
| `#[span_result("read {path:s}")]` on `async fn` | The generated future, starting on first poll. |
| `work.instrument(span).await` | The future, for any output type. No result inspection. |
| `work.instrument(&span).await` | The caller keeps ownership for another attempt or later `finish`. |
| `work.instrument(binding).await` | A role overlays the worker's context. No span is created. |
| `snapshot.scope(work).await` or `work.instrument(snapshot).await` | A saved context travels with the future. The original owner still closes its span. |

Build the snapshot before spawning a task. Give concurrent branches their
own snapshots if they need different roles. `span!("read").with(held, &counter)`
adds a role to the work and its children. Use `.with_binding(binding)`
to reuse a prepared role. Both endpoints keep the roles present at span
creation. Enter a role **before** creating the span to include the endpoints.

### Longer lifetimes

`operation!` is another spelling of `span!`. Store an `Operation` on an
object and use `operation.in_scope(f)` or borrow it for individual futures.
Call `end()` for an explicit close without a result. A plain drop, unwinding,
or cancellation also closes without a result. A rejected start has no
matching end. [See an operation stored on a query](crates/sprintr-prototype/README.md#storing-an-operation-on-an-object).

## Results and errors

**Describe the failure where it happens. Report it where it matters.**

```rust
use sprintr_prototype::{Reason, attributes, because, reason, span_result};

attributes! {
    /// File selected by the caller
    path: str = "config.path";
}

#[span_result("load configuration")]
fn load(name: &str) -> Result<String, Reason> {
    if name.is_empty() {
        return Err(reason!("missing configuration name"));
    }
    std::fs::read_to_string(name)
        .map_err(because!("cannot read {}", path = name))
}
```

`reason!` captures the time, template, fields, source location, stack, and
current context. Creating, displaying, or discarding the diagnostic writes
no event. `because!` builds one only on `Err` and keeps the original error
as its cause. Use it to add a fact, such as the path above. If the span
already says everything you would add, propagate the error directly.

The first report of a `Reason` publishes its cause chain. Each exception
keeps its capture time and receives its record address at publication.
Further reports of the same diagnostic or its clones refer to that occurrence. The
exception describes **what went wrong**. `SPAN_END` describes **which
operation failed**. The successful payload stays in the program.

| Situation | Recording |
|---|---|
| Return `Ok(value)` through a result-aware span | `span.outcome = ok` on the end record |
| Return `Err(error)` | `span.outcome = err` and `span.outcome.error` pointing to the accepted exception |
| Recover and return `Ok` | The enclosing operation succeeds. A failed child keeps its own outcome. |
| Close without observing a result | The end record has no outcome. |

For an intermediate result, declare an attribute and pass the result
itself. This example records an individual attempt inside a retry loop.
The log borrows the result, so the caller can still decide whether to retry:

```rust
use sprintr_prototype::{attributes, info};

attributes! {
    /// Outcome of a single read attempt
    attempt: result = "config.attempt";
}

let result = std::fs::read_to_string(name);
info!("attempt: {}", attempt = result);
```

The companion field is `config.attempt.error`. Call `attempt.restrict_to_status()`
before recording to suppress error traversal for that declaration for the
rest of the process. `sprintr_prototype::schema::span_outcome.restrict_to_status()`
does the same for result-aware span ends. Other fields, explicit error
reports, and independent logs still need their own privacy policy.

### Choosing an error representation

- **`Reason`** is `Send + Sync` and works with `?` in an `anyhow::Result`
  function. `warn!("dropping request: {failure}")` reports a `Reason`
  by reference. `reason!("...", cause = error)` takes an owned cause.
- **`exception!`** records immediately and returns an application error
  variant containing a local `StructuredError`. Match on the variant as
  usual. A trailing `cause = &inner` links an earlier occurrence and uses
  no placeholder. [See the enum example](crates/sprintr-prototype/README.md#capturing-and-referring-to-errors).
- **`ExceptionRef`** is the transferable address of an accepted occurrence.
  `reference()` returns `None` before publication or if delivery failed.
- **Foreign errors** expose a source chain. Sprintr records I/O kind and
  available OS code for `std::io::Error`. Other unknown layers appear as
  `opaque Rust error`. A rendered string cannot recover the original
  arguments. Wrap a foreign error once to share identity across reports.
  Traversal diagnoses cycles and stops after 32 consecutive foreign layers.

## Passing work to another owner

Decide whether the receiver needs *context*, *identity*, or the right to
*end* an operation.

| Give the receiver | What it can do |
|---|---|
| `Context::current()` | Enter the same span and roles without extending the span's lifetime. |
| `span.reference()` | Keep a `SpanRef` to an accepted start. Inspect its IDs, parent, trace root, and propagation state. |
| `span.into_owner()` | Move the single close right to a worker. `SpanOwner` uses the destination's baggage and output. It supports `in_scope`, `end`, and `finish`. |
| `span.export(guid)` | Share a qualified reference to the span entity through an `entity(sprintr_prototype::schema::span)` role. |
| `session.publish(guid, object)?` | Publish an anonymous object once and give workers a `GlobalEntityRef` to that exact definition. |
| `GlobalRecordRef { guid, record }` | Point to the event itself, for example the particular request that scheduled a task. |

Use a nonzero execution GUID consistently for one recording. A record
address identifies an observation; adding the definition key identifies
one of the objects defined there. A worker can mention a published entity
in an argument or carry it in context. Parse an incoming address as
`GlobalEntityRef` for logging, or `GlobalEntityAddress` for inspection.

### RPC propagation

The loopback example sends `traceparent`, optional `tracestate`, and the
client root's start address in `sprintr-start`. The [wire helper](crates/sprintr-prototype/examples/rpc_lock/wire.rs)
uses `Context::root().with_recorded_root(...)` because both peers write
**one recording** and the sender is the root. The server inherits the
trace, not the client's lock roles or its close right.

`Context::set_propagation` edits a detached snapshot. `Span::set_propagation`
records an amendment for later children and transfers. Earlier snapshots
retain their values. Trace flags travel with the context; they do not
switch recording on or off.

For separate processes, use [the two-peer example](GUIDE.md#an-rpc-exchange-as-otap-parquet).
It sends qualified record addresses and native trace/span IDs. Its JSON
writer uses `Logger::enable_otel_encoding()` before startup. `observation_ids`,
`OtelEncoding`, and `context!(otel = &encoding, "...")` let a sender select
the observation IDs and encode links to peers. This optional carrier
is separate from an application span's lifetime.

## Writers and limits

| Choose | When to use it | Completion |
|---|---|---|
| `start()` | JSON Lines to stdout; simplest for a CLI | Keep stdout exclusively for records. |
| `Logger::new(writer)` | Capture one synchronous scope to any `Write`, including `Vec<u8>` | `start()?`, `with_default(...)`, `flush()?`, then `into_inner()` |
| `start_legible(writer, max_record_bytes)` | One JSON Lines recording across worker threads. Pass a `Write + Send + 'static` destination and a `NonZeroUsize` byte limit. | Join workers, then call `finish()?` on the returned `ProcessRecording`. |
| `otap::Logger::new(sink, max_record_bytes)` | Send typed OpenTelemetry Arrow Protocol (OTAP) log rows to a sink | Use a scoped logger, `start_process()`, or `start_threaded()` for a `ConcurrentSink`. |
| `sprintr_otap::recording::start_pipeline(...)` | Write partitioned Parquet from a multithreaded application | Close the recording successfully before publishing the directory. |

Start the writer before instrumented work. A scoped logger takes precedence
on its thread and restores the previous one on exit. It does not follow a
future between threads. Select one process recorder for the process lifetime.
Keep the writer available until **after** the last span closes.

```rust
use sprintr_prototype::{Logger, info, replay};

let mut log = Logger::new(Vec::new());
log.start()?;
log.with_default(|| info!("ready"));
log.flush()?;
replay(log.into_inner().as_slice(), std::io::stdout())?;
```

`Logger::new` starts with a reusable 2 KiB heap buffer. Use `with_buffer`
with `HeapBuffer::with_capacity_and_limit(initial, limit)`, `StackBuffer::<N>::new()`,
or your own `RecordBuffer`. Budget for first-use definitions, escaping,
and the newline. An encoding overflow rejects the whole record; a failing
I/O operation can still leave a partial line. [Buffer examples and allocation behavior](crates/sprintr-prototype/README.md#producer-allocation-profile).

### JSON Lines or OTAP?

| Capability | JSON Lines | Direct OTAP logs |
|---|---|---|
| Strings and unsigned numbers | Full `u64` | Through `i64::MAX` |
| Signed and floating-point measurements | `i64`, finite `f64` | Native integer and double |
| Local handles, nested `StructuredValue`, `:?` arguments | Yes | Use scalar fields and qualified references instead. |
| Published entities, record links, spans, outcomes, exceptions | Yes | Yes, with supported fields and an execution GUID for exception links. |
| Typical reader | `sprintr replay` or `sprintr browse` | `sprintr query`, `sprintr shell` or `sprintr-serve` over closed Parquet |

For example, the `rpc_lock --overflow` demo uses local handles and the
full `u64` range. Use JSON Lines for it. The native browser's `--locks`
fixture demonstrates contention using published entities.

### Cargo features

The default SDK needs neither an executor nor the Arrow workspace.

| Package | Feature | Enables |
|---|---|---|
| `sprintr-prototype` | `log-bridge` | `log_bridge::LogBridge::record` for an existing Rust `log` logger |
| `sprintr-prototype` | `otap` | OTAP encoder, `Sink`, `ConcurrentSink`, and `LogRow` |
| `sprintr-otap` | `recording` | Embedded DFE Parquet export, threaded pipeline, and `recording` example |
| `sprintr-otap` | `browser` | `sprintr-serve` for SQL, browsing and export |
| `sprintr-otap` | `send` | The `send` example for a loopback Arrow Logs receiver |
| Both | `recording-bench` | Producer profiling and [measurement tools](GUIDE.md#direct-otap-producer-baseline) |

**Existing `log` users.** Filter in your logger before calling the bridge.
It preserves the callsite, level (including DEBUG and TRACE), and current
context, and captures the already formatted message. It installs no global
logger. Use `is_writing()` to avoid feeding recorder diagnostics back into
the recorder and `in_recorder` around recorder-owned work.

**OTAP writers.** Initialize `tools/otel-arrow` before using the separate
`crates/sprintr-otap` workspace. `BatchSink::new` takes the execution GUID,
scope name, row and payload budgets, and a callback. Accept or reject a
sealed batch as a unit. `flush()` retries a rejected batch. A custom sink
supplies `execution_guid()` to qualify exception links. `start_process()`
serializes encoding across workers. `start_threaded()` lets workers encode
independently and submit rows to a shared sink.

For Parquet, create an empty staging directory and call `create_tables`.
Use `start_pipeline` with the directory, GUID, scope, batch row limit,
batch byte limit, and record byte limit. For a scoped `Logger`, pass the
first five arguments to `parquet_sink` and the record byte limit to
`Logger::new`. Both use the embedded DFE Parquet writer. The queue holds
up to 4,096 events and one batch's payload budget. A full queue stalls
producers, including executor threads. An oversized event fails immediately.
Stop all producers and check `finish()` (scoped logger: `flush()`) before
publishing. See [the recording recipes](GUIDE.md#direct-otap-logs-scalar-prototype).

## Reading tools

To investigate a finished recording with an agent, use the
[Sprintr debugging skill](.github/skills/sprintr-debug/SKILL.md). For example,
from a Sprintr checkout in Copilot CLI:

```text
/sprintr-debug Compare this test's assertions with its recordings. Did the
intended operation run before the failure? Show the evidence and the next
observation that would distinguish the remaining explanations.
```

Supply the test source and recording paths. The [query recipes](.github/skills/sprintr-debug/queries.md)
also work without an agent.

### JSON Lines

| Command | Options |
|---|---|
| `sprintr replay [FILE]` | Omit `FILE` or use `-` for stdin. Choose `--symbols` or `--module-map FILE` for callers. |
| `sprintr browse -o NEW_DIR FILE...` | Publish a static site from one or more complete streams. `--output` is the long form of `-o`. |
| `sprintr schema diff BASE HEAD` | Markdown by default. Use `--format json` for tools. |

The static site requires Python 3, `pyarrow`, and [prepared browser assets](GUIDE.md#browse-a-recording).
`--assets DIR` overrides `target/browser-vendor/dist`. Use repeatable
`--execution GUID=FILE` for an explicit owner (32 lowercase hexadecimal
digits, nonzero). `--pond DIR` optionally verifies the Watertown
`/graph/records` view; `--pond-bin PATH` selects its executable.
The site contains the complete inputs, including records hidden by filters.

**Writing a reader.** `replay` streams formatted text. For individual
records, deserialize `Message` values with `serde_json` and feed them in
order to one `Renderer` per stream. Call **one** of `render` or `render_body`
per record. Inspect `statement`, `statement_source`, `span_start`,
`identity_components`, `entity_memberships`, and `exception_chain` as
needed. `Message::address()` and `span_links()` expose the record and
its span anchors. The [tour](crates/sprintr-prototype/examples/tour.rs)
shows both streaming and record-by-record playback.

### OTAP Parquet

Try the lock example in a new directory:

```sh
git submodule update --init -- tools/otel-arrow
manifest=crates/sprintr-otap/Cargo.toml
cargo build --locked --manifest-path "$manifest" --features browser,recording \
    --bin sprintr-serve --example recording
bin=${CARGO_TARGET_DIR:-crates/sprintr-otap/target}/debug
"$bin/examples/recording" --locks target/locks-0001
"$bin/sprintr-serve" target/locks-0001
```

Open the printed loopback URL. Select `metadata` on a waiting record
and choose **Compare traces using this entity**. Switch **Expand** between
**Matches only** and **Participating traces**. The first shows the lock's
direct uses. The second brings in the work each request did around them.

| `sprintr-serve` option | Use |
|---|---|
| `DIRECTORY` | One closed recording containing `logs`, `log_attrs`, `resource_attrs`, and `scope_attrs`. |
| `--input NAME=DIRECTORY` | Repeat instead of the positional directory to compare recordings. |
| `--memory-mib N` | DataFusion query pool, default 512 MiB for SQL and 128 MiB otherwise. Allow additional process memory. |
| `--scratch DIR` | Existing directory for temporary indexes and query spill. |
| `--port N` | Loopback port. Default `0` selects an available port. |
| `--symbols FILE` | Repeat for matching local executables or debug objects. |
| `--export-spans NEW_FILE` | Write a Parquet file and exit instead of serving. Use separately from `--symbols`. |
| `--suite JOB=DIRECTORY` | Discover closed Watertown recordings recursively. Repeat for each job in one run. |
| `--export-facts NEW_DIRECTORY` | With `--suite`, validate the recordings and publish queryable facts without starting HTTP. |
| `--revision SHA --attempt N` | Optional provenance of the recorded program and CI attempt. |
| `--expect INVENTORY.jsonl` | Require the same jobs, execution GUIDs and manifest digests as an earlier export of these inputs. |

### SQL over recordings

Point `sprintr` at a recording or a tree of recordings. DataFusion reads
the original OTAP Parquet files. You can start with the lock example
[above](#otap-parquet), without starting the HTTP server:

```sh
cargo build --locked -p sprintr-cli
export PATH="${CARGO_TARGET_DIR:-$PWD/target}/debug:${CARGO_TARGET_DIR:-$PWD/crates/sprintr-otap/target}/debug:$PATH"
sprintr query target/locks-0001 'SELECT * FROM streams'
sprintr query --json target/locks-0001 'SELECT * FROM exceptions LIMIT 10'
sprintr shell target/locks-0001
```

`sprintr` looks for the matching `sprintr-serve` beside its executable,
then on `PATH`. You can also use `sprintr-serve DIRECTORY --query 'SQL'`
or `sprintr-serve DIRECTORY --shell` directly. Both commands accept
`--json` for one JSON object per row.

Use `.tables` to list views. Enter one query at a time, ending with `;`.
Leave the shell with `.quit`.

```sql
SELECT guid, tid, records, first_seq, last_seq FROM threads;
SELECT kind, template, count(*) AS n FROM events
GROUP BY kind, template ORDER BY n DESC LIMIT 10;
SELECT role, count(*) AS uses, count(target_record) AS resolved
FROM links GROUP BY role ORDER BY uses DESC;
```

`streams` groups records by the resource's `log.guid`. `threads` separates
each `log.thread` within that execution. `events.source_name` is the relative
directory, `.` for the root. A filter on one directory can still find a
statement or referenced record in another. See the [SQL recipes](.github/skills/sprintr-debug/queries.md#query-the-parquet-directory)
for spans, fields, measurements and failures.

SQL is read-only. Keep existing files immutable. The shell keeps a fixed
file list until `.refresh` discovers newly closed files and rebuilds the
snapshot. Use `--scratch DIR` outside the input tree for private temporary
lookups and spill. `--memory-mib` controls the DataFusion pool; large joins
can need more than the default. For a Watertown inventory with checks
against the producer's manifests, use the suite export below.

### Investigate a suite offline

Use the `sprintr-serve` binary built [above](#otap-parquet). Give each
extracted artifact its own job name. For example, from a directory
containing three unpacked jobs:

```sh
"$reader" --suite container=integration --suite compose=compose --suite browser=browser \
    --revision "$producer_sha" --attempt 1 --export-facts run-0001
cd run-0001
duckdb -bail -init facts.sql
```

Set `reader` to the binary's absolute path and `producer_sha` to the
revision that produced the recordings. Omit provenance you don't know.
The Rust export needs neither DuckDB nor a browser. The included DuckDB
worksheet opens the finished dataset:

```sql
SELECT job, count(*) AS invocations, count(DISTINCT fixture) AS fixtures,
       sum(events) AS events, count(*) FILTER (WHERE command_outcome = 'error') AS failures
FROM inventory GROUP BY job;
```

The reader checks each `watertown.sprintr.v1` manifest and its sibling
`capture/`: file membership, sizes, BLAKE3 digests, execution identity,
event count and statement coverage. A failed command is valid evidence.
An incomplete, duplicated or inconsistent recording stops publication.
If a whole invocation disappears, detection needs a prior inventory:
repeat the export to a new destination with `--expect run-0001/inventory.jsonl`.
For a different run use the [population comparison](.github/skills/sprintr-debug/queries.md#compare-suite-populations)
instead; executions will have new identities.

Keep inputs immutable and the output and scratch directories outside them. Treat
the export as private: the inventory includes the recorded arguments
and the Parquet files include full field values. `--memory-mib` controls
the DataFusion pool for each group, not total process memory or a later
DuckDB session. Allow scratch space for a group of verified inputs and
its indexes. Use `inventory.job` and `inventory.path` to find the original
`capture/` under the corresponding job root for closer inspection.

### Which view answers my question?

- **Log:** What happened next? Select a record for fields, definitions,
  stack, and backlinks. **Referenced by** on a record finds references to
  that observation. An entity defined there has its own set of references.
- **Frequency and Table:** Which calls dominate? Filter with **Where**,
  group by a role or trace, and **Measure** a numeric field. `i:42` selects
  the number, `s:42` the string. Counts are distinct records; numeric
  summaries count each matching argument slot once.
- **Activity:** When was the work concentrated? Compare lanes in shared
  time or align them to their own beginnings. Pivot from selected records
  to ask another question about the same set.
- **Trace waterfall:** Where did one request spend its time? Follow parent
  and child spans, zoom to reveal events, and inspect the scope inherited
  from ancestors. A child may outlive its parent.
- **Relationships:** Which objects appear together? Follow a role to
  another entity or overlay its uses on a trace. Co-occurrence alone
  does not establish cause.

See [the interactive walkthrough](GUIDE.md#explore-one-selection-in-several-views)
for filters, grouping, measures, and navigation. For SQL, [export the spans](GUIDE.md#measure-span-duration-from-logs).
The reader pairs endpoints by trace ID **and** span ID. A missing, duplicate,
or reversed pair gives a NULL duration. Zero is a valid measured duration.
The exported `outcome` is `ok`, `err`, or NULL. OpenTelemetry `status_code`
is ERROR (2) for a returned `err` and UNSET (0) otherwise.

## Stacks and symbols

Frame zero comes from the statement's source. `set_stack_limit(0)?`
disables caller capture while keeping that source. On macOS and glibc
Linux, the default is 10 native caller addresses and the maximum is 64.
Other targets default to zero and reject positive limits.

| Available evidence | How to use it |
|---|---|
| Same running process | `symbols::LocalSymbols::current_process()` resolves PCs locally. |
| Module map from this run | Save `symbols::ModuleMap::current_process()` while the images are loaded. `sprintr replay --module-map modules.json FILE` prints relocated addresses. |
| Self-contained JSON Lines | After startup, before workers, use `symbols::record_symbols` with matching GSYM packs. Use `sprintr replay --symbols FILE` or `RecordedSymbols` in a reader. |
| Native Parquet plus debug files | Place `modules-<guid>.json` with the recording and use `sprintr-serve --symbols FILE` for each matching image. |

Keep the exact build and the originating run's map. Address randomization
can change addresses even when the binary is identical.
[Build symbol packs](crates/sprintr-prototype/README.md#replay-using-only-the-recording).

## Schema changes

`sprintr_prototype::schema::catalog()?` describes the linked declarations
and callsites, including ones that have never executed. You can serialize
it without starting a writer. Export the same target and features at two
revisions. Save the first catalog as `base.json`, then export and compare
the second:

```sh
cargo run --locked -q -p sprintr-prototype --example dfe_hierarchy -- \
    --print-telemetry-schema > head.json
sprintr schema diff base.json head.json --format markdown
```

Differences are informational. Invalid input and I/O failures are errors.
Use the [catalog comparison](GUIDE.md#compare-the-compiled-telemetry-schema)
to review changes to field names, types, templates, and identity rules.

## Troubleshooting

| Symptom | Check |
|---|---|
| A message and a startup warning appear on stderr | Call `start()` on the intended output before the first observation. |
| Replay reports an unknown relation or statement | Include startup, preserve stream order, and keep independent streams separate. Replay reports the failing line. |
| A helper has lost its role | Keep the guard alive. For another task, capture the context before spawning and instrument the future. |
| A span ended but has no outcome | Check for early `?` before `finish`, ordinary `instrument`, explicit `end`, or cancellation. |
| The same error appears as separate occurrences | Keep the original `Reason` or an accepted `ExceptionRef`. Reobserving an opaque foreign error cannot establish shared identity. |
| A reference has no visible target | Check the execution GUID, input files, and acceptance of the defining record. An external target can be absent from the current selection. |
| A call succeeded but recording failed | Ordinary log calls return `()`. Check stderr, fallible setup, explicit flush, and process `finish()`. An accepted record and a durably stored recording are different guarantees. |

## Example index

| Example | What to study |
|---|---|
| [json_lines](crates/sprintr-prototype/examples/json_lines.rs) | `record [MODULE_MAP]` or `replay [MODULE_MAP\|--symbols]` |
| [tour](crates/sprintr-prototype/examples/tour.rs) | Each raw record alongside its rendering, levels, buffers, and local stack lookup |
| [rpc_lock](crates/sprintr-prototype/examples/rpc_lock.rs) | Two threads contending across two traces; `--overflow` exercises a rejected increment |
| [exception_chain](crates/sprintr-prototype/examples/exception_chain.rs) | `record` and `replay` in separate processes, expanding a typed error chain |
| [dfe_hierarchy](crates/sprintr-prototype/examples/dfe_hierarchy.rs) | Nested identities, `--fail-metrics`, `--symbols PACK`, and `--print-telemetry-schema` |
| [rpc_links](crates/sprintr-prototype/examples/rpc_links.rs) | `server`, `client`, `rows`, and `spans` for a two-process exchange |
| [scalar](crates/sprintr-otap/examples/scalar.rs) | Arrow batches, OTLP round trip, and [Weaver validation](GUIDE.md#direct-otap-logs-scalar-prototype) |
| [recording](crates/sprintr-otap/examples/recording.rs) | Generate samples with `DIR [SAMPLES [PAYLOAD_BYTES [BATCH_ROWS]]]`, `--spans DIR [SPANS [BATCH_ROWS]]`, or `--locks DIR`. `--target RECORD` links samples to a record. Put `--otap` first to also save wire batches. |
| [send](crates/sprintr-otap/examples/send.rs) | `send LOG.otap [PORT]` sends batches to a local receiver, default port 14327. |

For full recipes, see [Recordings and tools](GUIDE.md). For API details,
see the [Rust SDK reference](crates/sprintr-prototype/README.md). For the
wire model, design decisions, and proposals, see [Architecture](ARCHITECTURE.md).

[Sprintr overview](docs/overview.md) · [Apache 2.0](LICENSE) · [Notices](NOTICE)
