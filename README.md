# sprintr

**What if every object in your program had its own log?**

Sprintr (Structured PRINT in Rust) lets you refer to an **entity** in a log
message. An entity is a particular object, like a file, a session or the
lock protecting a database's metadata.

In the [RPC example](crates/sprintr-prototype/examples/rpc_lock.rs), two
clients call `increment`. Each call starts a separate trace. Both server
handlers use the same counter:

```rust
let counter = InstrumentedMutex::new("counter", 0_u64);

let mut value = counter.lock().unwrap();
*value += 1;
info!("counter is now {}", count = *value);
```

The [mutex wrapper](crates/sprintr-prototype/examples/rpc_lock/mutex.rs)
records who waits and who acquires the lock. Its guard adds `server.held`
to the `info!` record above. Dropping the guard releases the mutex and
ends the association. [Follow the lock across both traces](GUIDE.md#two-clients-one-lock).

## Who holds the lock my query is waiting for?

Suppose two requests share a lock. `metadata_lock` is the recorder's
reference to it. Here's how the query planner reports a wait:

```rust
let _plan = span!("plan query").enter();
info!("waiting for {}", contested = &metadata_lock);
```

`span!` starts a timed operation. `.enter()` makes it current until
`_plan` drops. The message tells us which lock; the span tells us
which operation.

The other request already holds the lock. It puts that fact in **context**
so every log call in the operation inherits it, even inside `read_metadata`.

```rust
let _refresh = span!("refresh catalog").with(held, &metadata_lock).enter();
read_metadata();

fn read_metadata() {
    info!("reading column types");
    info!("rebuilding the index");
}
```

`held` and `contested` are two **roles** for the same entity. Select
`metadata` in the browser to see that lock's **virtual log**:

| Span | Message | Link to the lock |
|---|---|---|
| `refresh catalog` | reading column types | `held` in context |
| `plan query` | waiting for metadata | `contested` in the sentence |
| `refresh catalog` | rebuilding the index | `held` in context |

Now you can see what the holder was doing while the planner waited.
A different lock also called `metadata` has its own log.

## Let the scope follow the work

If the lock is held for only part of a function, put `with!` in that block.
The association ends on the way out, including an early return with `?`.

```rust
use sprintr_prototype::prelude::*;

let _refresh = span!("refresh catalog").enter();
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

## Where does `metadata_lock` come from?

When the application creates the lock, `lock.publish` writes its definition
to the current recording and returns a reference. Share that reference
with both requests. Publishing twice would describe two distinct locks.

<details>
<summary>Declare the lock and its roles, then publish one instance</summary>

`#[anonymous]` means Sprintr assigns each lock its own ID.

```rust
entities! {
    /// A process-local lock
    #[anonymous]
    lock = "recording.lock";
}
attributes! {
    /// Lock acquired or released by the request
    held: entity(lock) = "recording.held";
    /// Lock the request is waiting for
    contested: entity(lock) = "recording.contested";
}
```

`execution_id` identifies this run of the program. A Rust struct describes
the lock. `display.name` supplies the browser label.

```rust
#[derive(serde::Serialize)]
struct LockDescription<'a> {
    #[serde(rename = "display.name")]
    name: &'a str,
}

let metadata_lock = lock.publish(execution_id, LockDescription { name: "metadata" })?;
```

If your objects already have IDs, [declare where they're unique](crates/sprintr-prototype/README.md#globally-and-locally-named-entities).
For example, two pipelines can each have a node named `batch`.

</details>

## One argument, two jobs

A [declared attribute](crates/sprintr-prototype/examples/tour.rs#L17-L27)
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

In the [pipeline example](crates/sprintr-prototype/examples/dfe_hierarchy.rs),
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
the argument is a reference. [Expand that warning](crates/sprintr-prototype/README.md#capturing-and-referring-to-errors)
to see both errors, each with its own arguments, source location and stack.

## What gets recorded?

Sprintr compiles the format string at the callsite and borrows the arguments.
The first use supplies the definition. Later events refer to it and carry
new values. The reader formats the message from the recording alone.

The prototype has two writers. The error example uses [legible JSON Lines](GUIDE.md#try-it),
Sprintr's native format for replay or embedding in another log. The
[lock walkthrough](GUIDE.md#compare-requests-using-the-same-lock) uses
[OTAP logs in Parquet](GUIDE.md#direct-otap-logs-scalar-prototype) for
querying and browsing.

[Rust API and examples](crates/sprintr-prototype/README.md#try-the-api) ·
[Recording and browser guide](GUIDE.md) ·
[Design and performance goals](ARCHITECTURE.md) ·
[Apache 2.0](LICENSE) · [Notices](NOTICE)
