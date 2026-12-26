# Sprintr overview

**What if every object in your program had its own log?**

Sprintr (Structured PRINT in Rust) lets you refer to an **entity** in a log
message. An entity is a particular object, like a file, a session or the
lock protecting a database's metadata.

**[Read the Sprintr user guide](../README.md)** for a first program,
instrumentation styles, writer choices, and ways to investigate a recording.

## Two requests, one lock

In the [RPC example](../crates/sprintr-prototype/examples/rpc_lock.rs), Ada
and Grace each ask a server to increment a counter. The server names its
lock once:

```rust
let initial = 0_u64;
let service = server.named("west");
let counter_lock = lock.within(&service).named("counter");
let counter = InstrumentedMutex::new(counter_lock, initial);
```

`counter` is unique within `west`. A server called `east` can have its
own `counter`. Each handler uses the mutex as usual:

```rust
let mut value = counter
    .lock()
    .map_err(|_| reason!("counter lock poisoned"))?;
*value = value
    .checked_add(1)
    .ok_or_else(|| reason!("counter overflow at {}", count = *value))?;
info!("counter is now {}", count = *value);
```

The [mutex wrapper](../crates/sprintr-prototype/examples/rpc_lock/mutex.rs)
records who waits and who acquires the lock. Its guard adds `server.held`
to the `info!` record above. Dropping the guard releases the mutex and
ends the association. [Follow the lock across both traces](../GUIDE.md#two-clients-one-lock).

The handler enters the server span after reading the request headers.
`finish` records the result on the span's end and returns it unchanged:

```rust
let _parent = extract(&request.headers).enter();
let handler = span!("server: {:s}", request.method).enter();
handler.finish(increment(counter))
```

`span.outcome` records `ok` or `err`. On failure,
`span.outcome.error` points directly to the error from `increment`.
The server span identifies the request.
[Try `--overflow`](../GUIDE.md#follow-a-rejected-increment)
to see the second handler report the failure after releasing the lock.

## What was the other request doing?

Each client starts its own trace. `#[span_result]` covers the whole
function, including an early return through `?`:

```rust
#[span_result("client {name:s}: increment")]
fn client(address: SocketAddr, name: &str) -> io::Result<()> {
    let mut request = Request::increment(name);
    inject(&Context::current(), &mut request.headers);
    match request.send(address)? {
        Reply::Value(value) => info!("received {}", count = value),
        Reply::Rejected => warn!("server rejected the increment"),
    }
    Ok(())
}
```

The [RPC headers](../crates/sprintr-prototype/examples/rpc_lock/wire.rs)
carry that trace to the server. Follow one trace to see a single call. Follow the **lock**
to see both calls. Here are three entries from its virtual log in a run
where Ada got there first:

| Client | Server event | Role of `west`'s `counter` |
|---|---|---|
| Grace | waiting for the lock | `server.waiting_for` |
| Ada | counter is now 1 | `server.held` |
| Grace | counter is now 2 | `server.held` |

## Let the scope follow the work

**Context** lets a helper inherit a fact without adding a parameter.
For example, here's how to record a critical section by hand. `with!`
applies just to the block, including calls made inside `read_columns`.

```rust
use sprintr_prototype::prelude::*;

let _refresh = span!("refresh catalog").enter();
let metadata_lock = lock.within(&service).named("metadata");
{
    let _held = with!(held = &metadata_lock).enter();
    info!("reading column types");
    read_columns()?;
}
info!("publishing catalog");
```

For async code, attach the span to the **future** instead of keeping a
thread-local guard across `.await`:

```rust
read_columns_async()
    .instrument(span!("refresh catalog").with(held, &metadata_lock))
    .await?;
```

The future's logs carry the lock while it runs. When it yields, the next
task on that thread sees its own context.

## Where is a name unique?

```rust
entities! {
    /// An RPC server
    #[named(global)]
    server: &'static str = "server";
    /// A lock named within one server
    #[named(within = server)]
    lock: &'static str = "server.lock";
}
```

Rust checks the key and the type of the enclosing entity. The first
recorded use supplies the definition. If a name is just a label and two
objects can share it, use an [anonymous entity](../crates/sprintr-prototype/README.md#defining-and-reusing-an-anonymous-object)
to give each object its own identity.

## One argument, two jobs

A [declared attribute](../crates/sprintr-prototype/examples/tour.rs#L17-L27)
lets one argument supply both the printed value and a typed field:

```rust
error!(
    "request {:016x} gave up after {} attempts",
    request_id = 0xdead_beef_u64,
    retry_count = 3u8,
);
```

```text
request 00000000deadbeef gave up after 3 attempts
log.level = ERROR, request.id = 3735928559, retry.count = 3
```

Hexadecimal is a display choice. A filter on `request.id` matches the same
number whether a statement prints it in hex or decimal. Even the doc
comments travel with the recording.

## Keep the cause when you handle an error

Declare a result attribute and pass the `Result` itself:

```rust
attributes! {
    /// Result of loading the configuration
    outcome: result = "config.outcome";
}

let result = load_config();
info!("load finished: {}", outcome = result);
result
```

The log borrows `result`. `config.outcome` is `ok` or `err`. On failure,
`config.outcome.error` links to the exception. Use `reason!` to describe
a failure or `map_err(because!(...))` to add a layer to its cause chain.
Both keep the template and typed arguments until the first report.
[See the complete example](../crates/sprintr-prototype/README.md#reporting-a-result).

In the [pipeline example](../crates/sprintr-prototype/examples/dfe_hierarchy.rs),
`flow` refers to the pipeline entity. When a node reports a closed output,
the pipeline adds the batch ID and a link to the cause:

```rust
sent.map_err(|NodeError::OutputClosed(inner)| {
    exception!(
        PipelineError::BatchRejected,
        "{flow} rejected batch {}",
        batch_id = batch,
        cause = &inner
    )
})
```

`exception!` returns the application's Rust error variant. The caller can
match on it as usual. When it logs `warn!("dropping batch: {failure}")`,
the argument is a reference. [Expand that warning](../crates/sprintr-prototype/README.md#capturing-and-referring-to-errors)
to see both errors, each with its own arguments, source location and stack.

## What gets recorded?

Sprintr compiles the format string at the callsite and borrows the arguments.
The first use supplies the definition. Later events refer to it and carry
new values. The reader formats the message from the recording alone.

The prototype has two writers. The error example uses [legible JSON Lines](../GUIDE.md#try-it),
Sprintr's native format for replay or embedding in another log. The
[lock walkthrough](../GUIDE.md#compare-requests-using-the-same-lock) uses
[OTAP logs in Parquet](../GUIDE.md#direct-otap-logs-scalar-prototype) for
querying and browsing.

[Rust API and examples](../crates/sprintr-prototype/README.md#try-the-api) ·
[Recording and browser guide](../GUIDE.md) ·
[Design and performance goals](../ARCHITECTURE.md) ·
[Apache 2.0](../LICENSE) · [Notices](../NOTICE)
