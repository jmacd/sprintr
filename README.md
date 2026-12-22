# sprintr

**What if you could follow an argument in a log message the way you follow
a symbol in your editor?**

Sprintr (Structured PRINT in Rust) lets you write a sentence much like
`println!` and keep its arguments as values you can query and links you
can follow.

```rust
info!("waiting for {}", contested = &shared);
```

You read `waiting for metadata`. **Who holds the lock, and what are they doing?**

In the [lock example](crates/sprintr-otap/examples/recording.rs#L159-L198),
click `metadata` to compare the two requests that used that particular lock.
Request A was running a query while B waited. A third request used a
different lock also called `metadata`. It stays out of the comparison.

```rust
info!("acquired {} after {}", held = &shared, released = link);
```

`shared` identifies the lock. `contested` and `held` describe its role in
each event. `link` points to the exact record where A released it, however
many messages came in between.

## One argument, two jobs

An argument can be both part of the sentence and a field shared across
statements. Declare the field once:

```rust
attributes! {
    /// Request identifier
    request_id: u64 = "request.id";
    /// Retry attempt
    retry_count: u64 = "retry.count";
}

error!(
    "request {:016x} gave up after {} attempts",
    request_id = 0xdead_beef_u64,
    retry_count = 3u8,
);
```

Here's how the [example](crates/sprintr-prototype/examples/tour.rs) replays:

```text
request 00000000deadbeef gave up after 3 attempts
log.level = ERROR, request.id = 3735928559, retry.count = 3
```

Hexadecimal is a display choice. A filter on `request.id` matches the same
number whether a statement prints it in hex or decimal. Even the doc
comments travel with the recording.

## Keep the cause when you handle an error

In the [pipeline example](crates/sprintr-prototype/examples/dfe_hierarchy.rs),
a node reports a closed output. The pipeline knows which batch was lost:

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
