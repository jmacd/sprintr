# sprintr

**What if every object in your program had its own log?**

Sprintr (Structured PRINT in Rust) lets you refer to an **entity** directly
in a `println!`-style message. An entity is a particular object you want
to follow through the program, like a lock, a file or a user session.

```rust
info!("waiting for {}", contested = &shared);
```

You read `waiting for metadata`. Select `metadata` to see **that lock's
virtual log**. The reader gathers its definition and every record that
refers to it, across requests and threads. A second lock called `metadata`
has a different identity and its own log.

## One entity, different roles

In the [lock example](crates/sprintr-otap/examples/recording.rs#L159-L198),
`lock` says **what** the object is. The roles `held` and `contested` say
**how** a request is using it.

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

`#[anonymous]` asks Sprintr to assign the lock an ID. Publish it once in
the recording identified by `guid`. Request A carries the reference in
context. Request B uses it in the sentence:

```rust
let shared = lock.publish(guid, serde_json::json!({"display.name": "metadata"}))?;

let a = operation!("request A");
let holder = held.context(&shared)?;
a.in_scope(|| holder.in_scope(|| info!("A acquired the lock")));

let b = operation!("request B");
b.in_scope(|| info!("waiting for {}", contested = &shared));
```

Filter by `contested` to find the waiter. [Compare traces using this entity](GUIDE.md#compare-requests-using-the-same-lock)
to see **what A did while B waited**: A ran a query. That query never
mentions the lock. The entity connects the requests; their traces show
the work around it. B's acquisition links back to A's exact release record.

If your objects already have IDs, [declare where they're unique](crates/sprintr-prototype/README.md#globally-and-locally-named-entities).
For example, two pipelines can each have a node named `batch`.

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
