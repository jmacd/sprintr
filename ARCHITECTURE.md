## Objective

**Sprintr is a debugging project first.** The immediate goal is to help
developers and agents improve new software by comparing what a program
actually did with what its author intended. The existing blocking recorder
is useful for this work. During development we can let the caller wait
for queue space to preserve evidence. Account for that wait when drawing
conclusions about timing or concurrency.

The [debugging skill](.github/skills/sprintr-debug/SKILL.md) works from a
finished recording and the code that produced it. For example, a test
expects a command to write a file, fail and roll back. A nonzero exit and
an absent file also fit a command that failed before writing anything.
Follow the recorded operation, error and effects to distinguish those
cases. If the evidence cannot decide, identify the missing observation
and suggest where to record it.

The [Watertown case study](#watertown-diagnostic-coverage) shows how one
such investigation changed the instrumentation. The native reader supports
[SQL over recorded streams](#sql-over-recorded-streams) and
[batch investigation of finished recordings](#batch-investigation-of-finished-recordings).
The longer-term goal is to
[compile a query into a live diagnostic](#a-diagnostic-port-from-a-query)
that a person and an agent can explore in the same way.

sprintr (Structured PRINT in Rust) is a structured printing library that:

- Compiles message formatting strings using source material
- Uses structured logging, including nested structure
- Enables formatted log recovery
- Adds a new fundamental value-reference
  - refer to values in the same log stream,
  - or refer to a qualified log record in another stream
- Includes file:line and a limited number of stack frames
- Records each failure as an entity so wrapping errors and later logs can
  refer to the failure and its original stack
- Supports global and local entity identities with typed identifying properties,
  including SDK-generated local UIDs
- Supports declaring attributes with descriptions and types
- Encodes definitions for callsite, stackframe, entity, attribute once
  per log stream by default; uses references to refer to definitions
- Reference syntax uses record identifiers and body-relative JSON Pointer
  fragments
- Builds a self-describing, self-bootstrapping graph of log records
- Supports graph navigation and cross-process tracing through references
- Encodes directly into reusable or stack-backed storage, using JSON
  initially and binary formats when useful

## Performance goals

Efficient capture matters even in development. Avoid repeated encoding
and unnecessary allocations so detailed recordings remain practical.
The stronger [caller safety requirement](#caller-safety-for-live-diagnostics)
applies to future diagnostic ports that continuously maintain a query
result inside a running service.

The ordinary producer path should borrow arguments, use compile-time
format metadata, and encode directly into reusable or stack-backed
storage. The target
is zero steady-state library allocations for records that fit available
storage, excluding work performed by caller expressions and output
sinks. It must not require constructing an owned value tree per event.
Parsing formats, copying argument strings into intermediate objects,
and allocating argument collections do not belong on this path.

Entity construction pays once to encode the immutable fields. The first
accepted definition replaces those bytes with its record address and pointer;
subsequent uses emit references. Reference bookkeeping must not introduce
per-use allocations on the steady-state path.

The original direct OTLP implementation provides the performance model:
borrowed values, static metadata, direct writes, reusable storage, and
explicit handling of buffer limits. The unused tracing/OTLP runtime has
been removed; the prototype retains adapted heap/stack storage and
rollback mechanisms rather than maintaining a second logging system.
JSON and binary encoders should share these principles. The choice of
wire format is secondary to avoiding repeated work and allocations.

Performance evaluation must distinguish one-time construction and
buffer growth from repeated logging. It must measure allocation counts
and bytes, throughput, latency, contention, and retained memory. As
entities are introduced, repeated references must be measured separately
from their initial encoding. Allocation regressions should be guarded
explicitly; zero allocations alone do not establish production readiness.

Owned decoded records and graph construction belong on the reader side
and need not follow the producer's allocation budget. When a producer
buffer is bounded, overflow must be reported without emitting malformed
JSON or breaking the correspondence between formats and arguments.

### Caller safety for live diagnostics

**Long-term design requirement.** Sprintr is intended to serve as the
logging SDK for the OTel Arrow DFE itself. When a diagnostic query is
compiled into a live view such as `/requestz`, an application worker must be able to
finish a logging call even when the consumer of its observations has
stopped making progress. [Sampling](#sampling-a-live-diagnostic-query)
reduces how often we pay for detail. It does not limit the cost of the
one call that is selected.

Before activating a query, account for the combined work of **all**
diagnostics at each callsite, including span start, poll, cancellation
and close. Aim for O(1) work per observation, independent of traffic,
trace length and accumulated history. Otherwise require explicit limits
on operations, bytes inspected or copied, and state per span, worker and
process. A string predicate needs a byte budget. A grouped summary needs
a limit on keys as well as a cheap update per key. Move work that cannot
meet those limits to a reader or reject the live plan.

Compile OPL predicates against typed slots before installing the plan.
Use the active thread-local context for decisions and worker-local storage
for updates. Carry the decision with the work across handoffs. A worker
should never have to lock a shared query table, scan a trace, perform I/O
or wait for queue space. A full queue or exhausted state budget must have
a fixed-cost exit. Count and expose the resulting gaps separately from
intentional sampling, without logging recursively through the same path.

For `duration > 10s`, a worker can save a monotonic start time and compare
it at close. A reader can expose overdue live spans without asking their
workers to run. Keeping annotations from the start costs additional space;
specify a limit and show where the history was truncated.

Evaluate individual call latency, especially the tail, with a stalled
consumer, saturated buffers, high cardinality and concurrent policy changes.
Include first use and cleanup. The existing blocking Parquet recorder is
an explicit debugging mode, not the admission policy for live diagnostics.

## Details

### Message formats

Users of sprintr can log `format!`-like expressions in Rust while
retaining structured formatting. Message format placeholders may
contain expression text or attribute names, and they can be
overridden. Arguments are positional.

| Statement                              | Message format             | Note                    |
|----------------------------------------|----------------------------|-------------------------|
| `info!("hello!")`                       | "hello!"                   | no variables            |
| `info!("this {abc:s} and that {def:s}")`  | "this {abc} and that {def}" | inline variable names   |
| `info!("sum {:f} quot {:f}", x+y, x/y)`   | "sum {x+y} quot {x/y}"      | `:f` => `Into<f64>` arg  |
| `info!("hello {}", attr = a)`           | "hello {attr}"             | `attr` must be declared |
| `info!("I am {name:s}")`                | "I am {name}"              | `:s` => `AsRef<str>`     |
| `info!("see {:?}", variable)`           | "see {variable}"           | `:?` => `Debug`         |
| `info!("tabular {:04x} {:08x}", l, r)`   | "tabular {l:04x} {r:08x}"   | `:x` => hex             |

Generally, we aim to stay close to https://doc.rust-lang.org/std/fmt/
while adding more type format designations, generally following the C
printf letters, such as `:s` matching C's `%s`. The message format omits
formatting arguments that do not alter format; for example, `:?` does
not explain how to format, while `:#` does.

Note that every argument must have a known type inside the macro
expansion, so that we can statically examine all logging callsites and
build known-type data structures in advance. In the future, we expect
to explore constructing Arrow record batches directly instead of OTLP
bytes. The direct writer targets the four OTAP **logs** payload tables.
JSON Lines remains the human-readable form.

Each callsite is represented by an anonymous `log.statement` entity
containing its message format, static argument bindings, and level.
Source file and line information can be added there as well.
Its value is pre-encoded with the source code.
Log events reference the statement and supply argument values, allowing
the recorded format to be reused when recovering formatted messages.

### Compiled catalog

`schema::catalog()` enumerates two link-time collections: declarations and
macro-generated callsites (including nested `structured!` templates). It
resolves names through the same relation registry as recording, without
starting an output, assigning first-use statement IDs, or evaluating
arguments. `sprintr.catalog/1` records declared and resolved names, source
locations, ordered slots, source and recorded formats, static associations
and exception cause bindings. For example, `:?` and `:s` both record a
string but have different capture semantics. Value-dependent object shapes
and concrete generic encoder instances are runtime facts.

A statement needs no author-assigned name. `sprintr schema diff` compares
catalogs as multisets of descriptors, reports field changes for unambiguous
pairs, and keeps additions and removals separate when identity is uncertain.
The catalog is sprintr's inventory, distinct from a Weaver registry; the
report assigns no compatibility or policy verdict.

## Relations

The schema is self-describing, built on a base entity, `log.relation`.
A relation definition describes a name, whether it denotes an attribute
or an entity, its description, and its value type. Readers presume an
understanding of the base relation; the remaining concepts are described
through relation definitions in the graph.

Each process uses one shared namespace for **relation declarations**.
Dots in names such as `log.level` do not introduce separate namespaces.
The identity scope of an **entity instance** is a separate matter: two
instances of the same declared type can have the same local ID in different
containers. Definitions of the same fully identified entity may appear in
multiple records, provided their values agree.

Named definitions are immutable within a process. A conflicting
definition cannot replace an existing name, and readers reject
conflicting definitions of one name. Because a logging library must not
prevent its process from starting, the producer instead records a later,
different declaration under a distinct name and reports the collision
explicitly in the log stream; see [Startup](#startup). Agreement
means semantic equality, not identical encoded bytes: serialization
order or references to different records containing the same entity
must not alone cause a conflict. The comparison mechanism remains to
be specified; the prototype compares decoded definitions structurally.

Value types include references to entities described by a particular
relation, not only primitive values. For example, `log.level` describes
named severity entities `INFO`, `WARN`, and `ERROR`, each carrying a
description. Statement metadata `{"log.level":"INFO"}` refers to the
named entity `log.level:INFO`. The entity type is itself described by
`log.relation:log.level`; the level name is not an untyped string value.

## Attributes

The prototype declares attributes statically, as shown below, so their
metadata and the statements using them can be pre-encoded at build time.
For shared definitions, the intended schema-driven path uses OpenTelemetry
Weaver semantic definition files. In this case, the attributes specify the structured argument
type that will be encoded for the attribute, along with the attribute
name and description. A Weaver annotation supports the additional type
information which semantic conventions do not convey. When no annotation
is present, the type is presumed to be string.

```
groups:
  - id: registry.sprintr_example
    type: attribute_group
    brief: Attributes used by the sprintr example process.
    attributes:
      - ref: my_str   # default type is string
      - ref: my_int
        annotations:
          sprintr:
            type: u64
```

Generated code allows users to import attribute definitions:

```rust
use super::attribute::{my_str, my_int};

info!("blah blah {} {}", my_str = a, my_int = b);
```

Compilation will fail if the argument cannot be interpreted as
the indicated type.

## Entities

`entities!` declares a type and its identity rule. A [typed name](crates/sprintr-prototype/README.md#globally-and-locally-named-entities)
uses `.named(key)` or `.within(&parent).named(key)`. The handle retains
the key path and prepares the wire definition on first use. The explicit
`id = ...` form still accepts a descriptive payload and checks it at
construction. The proposed entity form of `structured!` would also
support custom presentation.

### Identity rule

A declaration answers two questions: **where is the ID unique**, and **who
supplies its identifying properties**? A caller-supplied ID can be global or
local to a declared container type. An *anonymous* entity has a local ID
supplied by the SDK: the declaration names the scope and the typed UID property
to generate. It uses the same construction and reference machinery. Two such
creations with identical descriptive properties still have distinct UIDs.

For example, a node called `batch` is identified within a particular pipeline
instance. A span is identified by its SpanID within a particular TraceID; its
parent span is a separate relationship. In both cases the handle retains the
typed local and enclosing identifying properties. The JSON encoder can form a
qualified key, and a direct OTAP encoder can use those values without parsing
JSON or looking up a record. This follows the distinction between identity
scope and topology in [the OTel entity proposal](https://github.com/open-telemetry/opentelemetry-specification/pull/5361)
and [the DFE entity-reporting RFC](https://github.com/open-telemetry/otel-arrow/pull/4798).

### Entity statements (proposed API)

The following illustrates the intended declaration and call syntax. The
prototype uses `#[named(...)]` or `#[anonymous]` declarations. Only the
typed name form currently omits a separate serializable payload.

```rust
attributes! {
    /// Identifier of this engine incarnation
    engine_uid: str = "engine.uid";
    /// Group name within one engine
    group_id: str = "pipeline_group.id";
    /// SDK-assigned work item ID within one group
    work_uid: u64 = "work.uid";
}

entities! {
    /// Engine incarnation
    #[identity(global, id = engine_uid)]
    engine = "engine";
    /// Pipeline group
    #[identity(within = engine, id = group_id)]
    group = "pipeline_group";
    /// Work item
    #[identity(within = group, id = generated(work_uid))]
    work_item = "work_item";
}

let instance = structured!(engine, "engine {}", engine_uid = uid);
let ingest = structured!(
    group, "group {} in {} uses {policy:s}",
    group_id = "ingest",
    entity_scope = instance,
);
let work = structured!(work_item, "work for {}", entity_scope = ingest);
info!("starting {work}");
```

In `structured!(group, ...)`, `group` is a Rust path to a typed `entities!`
declaration. A qualified path or import alias selects the same declaration
and recorded type. `entity_scope` supplies the **concrete container** of the
declared type. `group_id` supplies the **identifying property** once; `policy`
is **descriptive**. For `work_item` the SDK assigns `work_uid` at construction.
There is no second name argument or separate `Serialize`/`json!` payload in
this design. The existing value-only form, `structured!("...", ...)`, describes
how to render a value; it does not assign that value an identity.

The declaration determines identity; the message determines presentation.
Changing the wording or recording a new fact about policy does not rename the
group. A formatter should also be able to omit the engine from the displayed
text while retaining it in the handle. The syntax for supplying a binding
that consumes no placeholder is still open.

### Capture and first use

**Defer publication, not evaluation.** Construction evaluates the arguments
once and retains typed identity, formatting metadata, and encoded descriptive
values. An unused handle emits no record. The first accepted event using the
handle publishes its definition in `defs`; subsequent uses can refer to that
record. A rejected write leaves the definition pending. For nested entity
arguments, retain the dependencies and encoded chunks so that only reference
addresses and enclosing lengths need to be filled in at record assembly.

The scope supplied at construction determines identity. The creating thread
or active context is provenance: if creation under worker W must be observable,
capture that association at construction or record an explicit creation event.
A later first use under worker X is an observation by X. Its record address
locates the definition; it does not make X the creator or the identity scope.

## Arguments

Message placeholders consume the printed argument slots in order. A
semicolon introduces additional declared slots on the same event. Each
trailing slot must have a statement `refs` binding; these continue the
indices after the final placeholder with no gaps. When >= 1 argument is
present, the structured values are placed under the `args` section of
the body, as a list.
    
```
{
  ...
  "args": [
    <first_arg>,
    <second_arg>,
    ...
  ]
}
```

### Measurement arguments

A `metric` relation describes a scalar measurement. It supplies the
instrument (`counter`, `up_down_counter`, or `gauge`), numeric type, unit
and description. Counters also declare `delta` or `cumulative` temporality.
The same `$arg` references identify printed and unprinted values. The
recording retains simultaneous observations together without accumulating
state or copying measurements into context. Histograms can be derived
from these observations downstream.

For a foreign source, the optional `..readings` suffix specializes the
callsite's compiled statement at runtime. The bridge resolves the static
instrument declarations and puts the readings in relation ID order. It
caches the statement by that ordered list, sharing it across threads.
Fixed slots retain their positions. Each specialization has ordinary
statement metadata and participates in the same first-use publication
rules as a statically written statement. An empty set uses the original
statement. Neither values nor external label strings become cache keys.

### Structured arguments

Building on [open-telemetry/otel-arrow#4450](https://github.com/open-telemetry/otel-arrow/pull/4450),
a Rust struct can hold entity handles and implement `StructuredValue`.
Its implementation can supply named fields directly or use `structured!` for
formatting: positional arguments, optionally bound to declared attributes,
just as in a logging statement. A positional argument can itself be another
structured value. The reader needs both the typed fields and their formatting
instructions; producing a formatted string during capture loses the fields.
Named objects carry a `struct.name:<type>` association in the outer `refs`.
Formatted arguments are positional arrays with a `struct.encode:<type>_<hash>`
association at their path. Each output emits that named encoder definition
once per thread, committing first use after a successful write. Its `msg`
is the canonical stored format, `name` the full Rust type (including generic
arguments), and `file` and `line` locate the `structured!` invocation. Replay
compiles the definition once and reuses it. `:?` captures Rust `Debug` text.

A type that represents an entity directly delegates `encode` to its handle:
its argument slot holds only a `$ref` to the definition. A type that contains
an entity can format it with `structured!("handling {}", active_session = self.handle)`.
The encoder reference targets the positional array; `active_session`'s
attribute name targets the child slot. The `$ref` in that slot identifies the
entity and its defining record. Explicit entity identity entries in `refs`
are for literal values whose identity the argument data does not convey.

The outer record owns `refs` and `defs` for the whole traversal. `args` holds
the application data; attribute and entity associations point into it rather
than wrapping each field in metadata. An inline `$ref` stands in for a value
when expanding it would close a cycle. For example, a node whose `next` is
itself can be encoded like this (record excerpt):

```json
{
  "args": [{"name": "root", "next": {"$ref": "#/args/0"}}],
  "refs": [{"struct.name:Node": "#/args/0"}]
}
```

For this to terminate, the encoder must know a node's identity and intended
location **before** descending into its children. The recursive formatting API
must expose such edges to the encoder; it cannot detect a cycle inside opaque
user code that recurses on its own. The pointer above targets the occurrence
in this record. Publishing that location to other records waits for acceptance.

## References

The intended default handle is thread-local (`Rc`). It starts with encoded
bytes and any deferred nested references. On first use, the originating thread
emits the definition. Once the output accepts the record, all local clones see
the recorded location and the handle releases the payload. A rejected write
leaves the payload available; it creates no reference target.

Sharing is explicit. Exporting an already recorded handle produces an `Arc`
containing the origin reference. For a pending handle, the preferred design
is to emit a dedicated entity-creation statement on the originating thread
before exporting. The receiving threads then need neither the bytes nor a
mutex to decide who defines the entity. The reference must identify the
originating log, thread, record, and location within that record; a bare
sequence on the receiving thread would select the wrong record. The export
API and qualified wire spelling remain to be designed.

The current JSON prototype instead defines an entity on first use per output
and thread, and retains those locations in the writer. Explicit export remains
a design goal; nested structured arguments use the current entity addresses.

Each emitted record carries `thread` (the OS-assigned `log.thread` ID) and
`seq` (the `log.record` ID within that thread, starting at zero). The first record on
each output from that thread defines `log.thread:<id>`; a name, if available,
is descriptive data, not identity. `log.record` names the containing record
itself, so it needs no second copy in `defs`. Sequence numbers are shared
across outputs on a thread. They increase but need not be contiguous within
any one output. The writer does not disambiguate recycled OS thread IDs.
Repeated addresses are errors, not a second incarnation of the same record.

An inline entity reference will appear using the "$ref" key (like JSON
Schema). For example, when logging a reference using an entity handle,
the value will appear as a reference like `{ "$ref":
"<record_id>#/defs/my_thing:thing_name" }`, in addition to being
defined at least once. In the prototype, `<record_id>` is the decimal sequence
on the referencing record's thread. For instance, `2#/defs/session:1` selects
the `session:1` definition **in record 2**, not simply the most recent object
with that name. A fragment-only `#/defs/session:1` refers to the containing record.

The `refs` section of the body is an array of single-entry maps.
Ordinary references have the form `{ "<attribute-or-entity-name>": "<fragment>" }`. Each entry
associates a name with the location of its value in the containing
record's `args` or `defs`, including nested values. Since these values
are always reference fragments, no `$ref` wrapper is needed. For example, a
literal session object in `args[0]` can be labeled with its identity:

```json
{
  "args": [{"name": "Ada"}],
  "refs": [
    { "my_session:12345678": "#/args/0" }
  ]
}
```

References are also used to convey an association between attributes
and positional arguments. For example, when a log statement uses a
`my_attr = entity_handle` argument, two associations are in effect:

1. One reference to `my_thing:thing_name` appears as a `$ref` value in
   `args[0]`, referring to the entity value, e.g., as shown above in
   the defs section of an earlier log record.
2. One association appears in `refs`, e.g. `{ "my_attr": "#/args/0" }`,
   referring to the entity value reference
   in the same log record.

The same `refs` association labels a primitive argument, such as
`{ "account.name": "#/args/0" }` for a string. The list preserves multiple
associations using the same name; it is not a map keyed by attribute name.
Event `attrs` holds non-positional associations, including the reference to
`log.statement`. Static severity belongs to the statement's `attrs`.
Within statement templates, positional associations use explicit parameter
bindings instead: `{ "account.name": { "$arg": 0 } }`. These bindings are
instantiated for each event, not resolved against the template definition.

## Definitions

The `defs` section of the record body is a map from entity names to
their values, which may contain entity references. Definitions are
published on first accepted use. Entities are synchronized independently of log
record emission. Although each scope emits records in ascending
sequence order, readers may observe references before their definitions,
including when combining records from different scopes. Readers should
tolerate late-arriving definitions.

Definition locations are selected and final OTLP bytes are assembled
from the intermediate representations only after the logs sampler
interface's `should_sample` method returns true. A rejected log record
does not assign definition locations or mark entities as defined;
eager construction-time encoding is independent of this decision.

A reader may cache definitions on the assumption that it can retrieve an
older record by its address: the originating log or process execution, the
thread ID, and the record sequence number. On a cache miss it can fetch that
exact record and apply the reference fragment. Delivery is imperfect: the
address identifies what to fetch, but the record may never have arrived.
In that case the graph reference remains unresolved. The current JSON Lines
reader keeps definitions in memory and reports missing targets during playback.

Future recovery options include storing definitions durably for out-of-band
retrieval through a telemetry agent, or repeating a definition when its
entity is used again after a configured interval. Later references can point
to the new record; existing references still select the original one.
Repeating a definition after its handle has released the bytes would require
retrieving the payload from storage or choosing a separate retention policy.
Storage, retrieval, and repetition policies are outside the current milestone.

```
{
  ...
  "defs": {
    "my_thing:thing_name": <expression-value>
  }
}
```

An entity value that itself contains other entities will encode refs
to other defs. Entity handles are absent from the wire representation,
but their identities and dependencies are retained in the intermediate
representation until assembly. Entries in `refs` associate entity
names with locations in the definition. For example, the anonymous
entity's value `4` is encoded inline under `b` in the parent definition;
the `refs` entry identifies that existing node as `b_attr:12345678`:

```json
{
  "defs": {
    "my_thing:thing_name": { "a": 3, "b": 4 }
  },
  "refs": [
    { "b_attr:12345678": "#/defs/my_thing:thing_name/b" }
  ]
}
```

Note that the order of encoding is non-deterministic: the same data
could equivalently be encoded with `b_attr:12345678` defined as `4`,
with a ref embedded in `my_thing:thing_name`.

## JSON Structure

The logical record body contains the fields described above, including
`attrs`, `defs`, `refs` and `args`; `msg` belongs to the statement
definition. In JSON Lines, the top-level `seq`, `stmt`, and `thread` fields abbreviate
`attrs["log.record"]`, `attrs["log.statement"]`, and `attrs["log.thread"]`. They have the same
meaning as the expanded associations and must not also appear in `attrs`
under their full names. Each emitted record has both `seq` and `thread`.
The required `ts` field is the capture time in unsigned Unix nanoseconds.
It is not part of the record address. Text playback shows UTC to milliseconds.

### Direct OTAP log output

The proposed writer emits one OTel log record per sprintr record using the
[four OTAP logs payload types](tools/otel-arrow/docs/otap-spec.md#311-logs-allowed-payload-types):

| Payload | Contents |
| --- | --- |
| `LOGS` | Timestamp and severity; trace ID, span ID and flags from the active context when present. `scope.name` is the logger's instrumentation name. |
| `LOG_ATTRS` | Record sequence, statement, bound attributes, and the record's `args`, `defs` and `refs`. |
| `RESOURCE_ATTRS` | `log.guid` identifies the process execution. |
| `SCOPE_ATTRS` | `log.thread` identifies the native thread. Two loggers on the same thread share its record sequence. |

The logical record retains its ordered `args` and `refs` arrays. The target
OTAP layout gives each scalar argument and each ref its own `LOG_ATTRS` row:

| Key | Value |
| --- | --- |
| `args.0` | `checkout` in the string column |
| `args.1` | `1` in the integer column |
| `refs/0/peer` | `#/args/0` in the string column |
| `refs/1/peer` | `#/args/1` in the string column |
| `defs.log.statement:2` | Only statement 2's definition, as an AnyValue map |

The zero-based ordinal is the position in the logical array. It preserves
both `peer` associations as distinct keys regardless of physical row order.
The pointer is the ref's value; it still addresses the logical record.
A statement binding such as `{"account.name":{"$arg":0}}` names a slot
without copying its value. Each definition gets its own attribute:
`defs.` followed by the complete definition key. Only the individual
definition's object is CBOR in `LOG_ATTRS.ser`; selecting a definition by
key does not require decoding the others. The dot is Weaver's template
namespace separator. The suffix is literal, independent of JSON Pointer escaping.

The scalar writer emits `args.<slot>` keys generated at macro expansion.
The dot follows OTel attribute naming rules; the logical path to that
argument is still `#/args/<slot>`.
A string uses `LOG_ATTRS.str`, an integer uses `LOG_ATTRS.int` and a floating
point measurement uses `LOG_ATTRS.double`. A qualified
record or published entity reference uses a singleton `{"$ref": target}` map
in `LOG_ATTRS.ser`. For an entity argument, the statement's `$arg` binding
names the declared role. The target carries both the publishing record and
the escaped `/defs/` key, just as it does in `context.<role>`. A zero-argument
statement emits no argument rows. Replay orders the slots numerically.
The proposed per-record `refs` layout is not yet implemented.

A span is an ordinary entity, identified by `span.id` within its trace.
Relationships between spans are entity references. For example, a server
can refer to the client's call entity or to its exact send record (itself
a `log.record` entity). Neither case requires a new tracing ID for the log
record. Parent span ID and tracestate remain recorded properties of the
application context. Start, amendment and end remain distinct records.

The direct writer stamps lifecycle and member logs with the application's
native trace ID, span ID and effective flags. A child start uses the child's
identity, not the still-active parent's. The native reader resolves `log.kind`
once from each statement definition. Only `SPAN_START` and `SPAN_END`
participate in [duration reconstruction](crates/sprintr-otap/src/browser/span_intervals.sql);
it pairs by `(trace_id, span_id)` across threads and partitions. Incomplete,
ambiguous and reversed-clock observations retain their endpoint counts with
a NULL duration. A complete row uses its start record for the operation
name, parent and creation properties. Its end record can carry the typed
`span.outcome` and a `span.outcome.error` exception reference. Only a
returned `err` sets the derived OpenTelemetry status to ERROR. A handled
exception elsewhere in the operation has no effect on that status.

The writer consumes the same captured arguments as the JSON Lines output.
It appends typed rows without serializing and reparsing JSON or building
protobuf objects. IPC and export operate on finished batches; applications
that select only JSON Lines need no Arrow or Weaver dependency.

| When | Work |
| --- | --- |
| Macro expansion / Rust type checking | Emit a small static descriptor of the statement, slots, capture operations and declared bindings. Precompute fixed keys, structural paths and constant values. Keep a typed visitor for dynamic `{}` and nested `StructuredValue` fields. |
| Linked program / cold resolution | Resolve collisions using the same registry as `schema::catalog()`. Bind descriptors to recorded keys once. Emit the Weaver registry and matching configuration from this resolved contract, including never-executed sites, without calling application formatters. |
| Record invocation | Evaluate arguments once, capture timestamp, stack, active propagation and accepted references, and append the required typed rows. First-use statement/entity definitions belong to the selected output. |
| Batch seal | Finish and validate the Arrow arrays together. Let the builders own dictionary encoding. Apply transport-specific sorting and ID encodings outside the invocation path. Dictionary indices and physical parent IDs are never application identities. |

Use the pinned pdata [log builders](tools/otel-arrow/rust/otap-dataflow/crates/pdata/src/encode/record/logs.rs)
and [attribute builders](tools/otel-arrow/rust/otap-dataflow/crates/pdata/src/encode/record/attributes.rs)
as the first backend. `append_known_key` takes a **vocabulary slot**, not an
Arrow dictionary index; it can avoid hashing fixed attribute keys while leaving
dictionary assignment to the batch. Start with ordinary resolved string keys
for application declarations. Compare a compact plan executed by shared append
code with specialized per-callsite code before paying the latter's binary-size
cost. A fallible dynamic formatter must run only once, into reusable typed
scratch if necessary; a sizing pass that calls it again changes behavior.

**Check the emitted representation with Weaver.** Feed decoded OTel logs
to live-check against the generated registry. Verify which emitted log,
resource and scope attributes it checks. Replay separately validates
statement bindings, nested references and their targets.

**Preserve record acceptance across tables.** A statement can append to
several builders. Stage fallible work and check byte and ID budgets before
committing any rows, or provide rollback for *all* affected builders. A failed
record must not publish an origin or consume a first-use definition. Reserve
capacity for the whole record; seal and retry without recapturing, or report
one oversized record explicitly. The initial prototype should have a bounded
local sink and explicit flush. Its receipt means the sink owns the complete
record, not that a remote collector acknowledged it. Never evict an accepted
definition while retaining dependent records. `LOGS.id` is a batch-local
`u16` join key; the sprintr execution/thread/sequence address survives
batch boundaries.

**Scalar milestone.** The [direct logging example](crates/sprintr-otap/examples/scalar.rs)
records one declared callsite twice across a batch boundary. Replay reads
the indexed scalar values after decoding the actual batches to OTLP; only the
first occurrence supplies the statement definition. Weaver checks the
decoded sample against the emitter's attribute registry. A `log.record`
changed from integer to string produces a `type_mismatch`. Those checks
establish the wire mapping, not a performance result.

**Remaining evidence:**

1. Expand to child starts before/after a propagation amendment, nested/empty
   values, an unsigned integer above `i64::MAX`, and a cross-process record link.
   Compare reconstructed records, types, addresses and links against flat
   capture with identical inputs. Force multiple batches and reverse peer
   arrival order. Check process/thread attribution independently at the producer
   boundary and after the DFE, rather than combining the peers into one batch.
2. Measure in CI against JSON capture + reference conversion and against an
   equally featured OTLP-to-OTAP path. Separate producer latency/allocations
   from batch seal and export; report cold versus warm sites, stack-on versus
   stack-off, bytes per record and binary size.

### Why 2,749 events produced 4,376 Parquet files

**Resolved for the Parquet recorder, December 2026.** Two independent
decisions made thread scheduling determine the file count:

1. The [original sink](https://github.com/jmacd/sprintr/blob/61a98a64a6fab0f3dee7fe387f08438d675c6229/crates/sprintr-otap/src/lib.rs#L182-L209)
   stored one emitting thread per batch. With one shared sink, `A, B, A`
   meant three batches even when all three events would fit in one.
2. The [original writer](https://github.com/jmacd/sprintr/blob/61a98a64a6fab0f3dee7fe387f08438d675c6229/crates/sprintr-otap/src/recording.rs#L38-L80)
   opened a fresh partition and closed four files per batch. The
   [reason for isolating batches](https://github.com/jmacd/sprintr/blob/61a98a64a6fab0f3dee7fe387f08438d675c6229/README.md#L373-L389)
   was correctness: the exporter remapped attribute `parent_id` values
   but left nested `resource.id` and `scope.id` unchanged. Reusing local
   IDs could silently assign a later event to the first batch's thread.

In [Watertown's `rollup-0010` append](https://github.com/jmacd/watertown/blob/8780ae50362a09b49f00cc9d5009f64ad0ec0eab/docs/planning/0110-semantic-instrumentation/semantic-instrumentation-plan.md#what-we-know),
12 threads produced 1,094 partitions, 805 with just one record.
That is 1,094 times four files created and closed, not 4,376 simultaneous
open file descriptors.

**Keep thread identity, batch size and file rotation independent.** With
the [DFE ID fix](https://github.com/jmacd/otel-arrow/commit/d9fd366f2eb5d8d812eddb65bb710b36c1b19615),
one [consumer](crates/sprintr-otap/src/recording/pipeline.rs) selects a
scope per emitting thread and appends successive OTAP batches through
the same `WriterManager` until rotation or close. A [matched comparison](https://github.com/jmacd/watertown/blob/8780ae50362a09b49f00cc9d5009f64ad0ec0eab/docs/planning/0110-semantic-instrumentation/README.md#mixed-thread-parquet-recording)
recorded all 2,749 events in three batches and four files. The standalone
`BatchSink` still flushes on a thread switch; the Parquet recorder uses
the mixed-thread path.

When investigating file counts, separate files per recording from the
number of recordings and from repeated opens by a reader. The [regression
cases](crates/sprintr-otap/src/recording/pipeline/tests.rs) alternate
producers and check both file count and the recovered thread and sequence
of each event. A small file count alone would miss the attribution bug.

### SQL over recorded streams

[`sprintr query` and `sprintr shell`](README.md#sql-over-recordings)
give DataFusion a directory to read. The writer can push batches through
DFE; the reader pulls from closed Parquet files. There are three layers:

1. **OTAP partitions.** The [file provider](crates/sprintr-otap/src/browser/recording/files.rs)
   discovers `logs`, `log_attrs`, `resource_attrs` and `scope_attrs`.
   It assigns each `(relative directory, _part_id)` a distinct physical
   partition so independently allocated row IDs can safely repeat.
2. **Stream history.** Resource `log.guid` identifies an execution, scope
   `log.thread` identifies a producer thread, and `log.record` orders its
   records. A file may carry several threads. One thread may span files.
   Statements and relation declarations belong to the execution. A
   reference names an exact record and, for an entity, its definition key.
3. **[Logical views](crates/sprintr-otap/src/browser/recording/query.rs).**
   SQL selects events, fields, measurements, entities, links, exceptions
   and spans. A predicate on a later event leaves its earlier definitions
   available. A missing link target stays visible with `resolved=false`.
   Span endpoints pair by trace and span IDs across the snapshot.

Opening the directory checks record identity and statement consistency.
The reader shares temporary Parquet lookups within the snapshot and
builds span lookups only when needed. `.refresh` replaces the file list
and lookups together. A failed interactive refresh keeps the previous
snapshot. Files already in that snapshot must stay immutable.

The direct reader counted 2,459 streams, 2,885,519 events and 99 exception
occurrences in the merged Watertown recordings. In fixture 044 it recovered
eight successful `pond` spans and one failure. A full-directory span
aggregation exceeded a 512 MiB pool during development. The SQL default
is a starting point, not a demonstrated memory requirement for that join.

### Native Parquet browser

For finished large recordings, native DataFusion opens the four OTAP log
tables using the [upstream partition-aware join](tools/otel-arrow/rust/parquet-query-examples/examples/query_logs.rs).
`(_part_id, id)` locates physical fields; process GUID, native thread and
sequence identify the record across partitions. A reference-valued `args.N`
is an OTAP map with a literal `$ref` containing the target address. The
reader uses the pinned pdata CBOR field reader to index these targets and
statement formats. An ordinary string that looks like an address is not a
link. Missing targets stay visible.

The server streams index construction to scratch Parquet under a DataFusion
memory budget. Timeline pages seek by timestamp and address; exact frequency
pages seek by count and identity. The browser receives one page and one
record's fields, not every record matching a filter. These indexes are
derivatives of closed files; they are neither an independent source of truth
nor a cache to reuse against a changed recording.

## Paths and graph reconstruction

Reference fragments use the URI fragment representation of
[JSON Pointer (RFC 6901)](https://www.rfc-editor.org/rfc/rfc6901#section-6).
The pointer root is the logical record body: the JSON object itself in
the standalone prototype, or the sprintr record reconstructed from OTAP logs.
For example, `#/args/0`
identifies the first argument, and `#/defs/my_thing:thing_name/b`
identifies a nested field in an entity definition.

Within each path component, `~` is escaped as `~0` and `/` as `~1`.
The resulting pointer is then URI-fragment encoded, using UTF-8 and
percent-encoding where required. For example, the entity name
`file:/tmp/a` is addressed by `#/defs/file:~1tmp~1a`.

A record-relative reference has the form `<seq>#/<pointer-path>`:
the sequence selects a record on the current thread, and the pointer
selects a node within its body. A fragment-only reference
implicitly selects the containing record. Ordinary entries in `refs` use local
fragments targeting `args` or `defs`; inline `$ref` values may also
identify targets in other records. A statement's `{ "$arg": n }` binding
is a distinct template parameter, not a JSON Pointer. It associates a name
with argument `n` of each event using the template. The resulting graph
edges connect to event argument values, never to nonexistent template arguments.

For exchange between processes, the intended **graph** address of a record is
`#/<global_attr>/<global_value>/log.thread/<thread_id>/log.record/<seq>`.
The first pair must uniquely identify the process execution; a PID alone is
not enough. An RPC peer could exchange the address of a start record and
link to the corresponding end records using ordinary entities and attributes.
The RPC fixture implements the `log.guid` form as `GlobalRecordRef`: a
nonzero 128-bit execution GUID in 32 lowercase hex digits, followed by native
thread ID and record sequence in canonical decimal. This graph-root reference
names a whole record, not a JSON Pointer into the referencing record's body.
The client sends its accepted origin; the server records it as `rpc.request`
and sends its own accepted origin back. `rpc.response` links the client reply
to that server record. Both roles have type `entity(log.record)`. An isolated
reader validates the spelling; ClickHouse joins the exact addresses after
ingesting both streams, retaining incoming links even before a target arrives.
The fixture's process entity supplies `log.guid`; ordinary outputs still need
no process-wide record counter or GUID propagation.

The client also exports the active **call entity**, not just the send record.
`Span::export(execution_guid)` qualifies its accepted start record and appends
`/defs/<escaped-entity-key>`. This reference travels separately in the RPC
packet. The receiver can use it in a typed `rpc.context` binding without
claiming a local definition, a local span start, or a close right. That
reference makes the receive record part of the call entity's virtual log;
`rpc.request` separately identifies the exact send record. The log includes the client
start/send/reply/end and the server receive; the next ping shares the trace
but belongs to a different call entity. Where both streams are available,
the definition must exist at the exact claimed origin.

Log records collectively describe a directed graph. Loading resolves
reference targets into graph edges, preserving shared nodes and cycles
rather than recursively expanding referenced values. JSON Pointers
are interpreted against the encoded record structure before graph
linking changes its representation; following a pointer does not
implicitly traverse an inline `$ref`.

Cycles are natural in this graph. Serialization can choose where to
stop nesting values and encode an edge as a `$ref` instead. This breaks
recursive expansion in the serialized representation, not the cycle
in the graph; loading reconnects the edge to its target.

Targets may arrive out of order. Loaders register target nodes and
connect pending edges as records become available. An unavailable
target remains explicitly unresolved, rather than becoming a null
value. Cycles are valid graph structure, not resolution errors.

The reconstructed graph also provides a process-wide relation lookup.
Within that process's graph view, `/log.relation/<name>/desc` selects
a relation's description; `kind` and type information describe its
meaning. The name is escaped as a JSON Pointer component. This is a
lookup in the reconstructed graph, not the wire layout of a record's
`defs` map. JSON Pointer provides navigation; the loader establishes
the process context and relation lookup. The full relation schema and
its wire representation remain to be specified.

## Startup

Startup is explicit and fallible. Before `start()`, instrumentation writes a
warning and the event to stderr. After a startup attempt it records best-effort;
ordinary logging always returns `()` and never initiates or retries startup.
Logger selection is scoped to the current thread. `logger.with_default(f)`
installs a borrowed logger for synchronous calls under `f`, restoring the
previous selection on exit. Instrumentation has no logger argument.

The initial log record of each output announces the process and the
logging library, and contains the definitions of the relations and
entities it references, bootstrapping the graph from the presumed
understanding of `log.relation`. Later records reuse those definitions.
Only `log.relation` is built into the wire format. `log.statement`,
`log.level`, and the announcement's attributes are declared like any
other relation, although readers recognize the built-in meaning of
`log.statement` when formatting.

Attributes and entity relations are declared in code with readable
declarators, and each declaration's documentation is its description.
Declarations are collected at link time and resolved once, when logging
first starts. The library's own schema resolves first, then other
declarations in link order. Equal declarations share a name. A later,
different declaration of an existing name is recorded under a
content-derived name, such as `account.name_1a2b3c4d`, and statements
using it refer to that name. Each rename is announced in a `WARN` record
immediately after the startup record, so collisions are visible without
preventing the process from starting. Later definitions extend the same
process-wide namespace; repeated definitions must agree.

Common relation declarations, including their identifying properties and
scope rules, can be generated from external schemas such as Weaver. The
same typed declarations can then be used to construct runtime instances.

## Context

An entity-valued attribute can be bound for a synchronous thread-local scope.
Each event in that scope carries a non-positional association such as
`"request.session":{"$ref":"session:1"}` in its own `attrs`. Here `$ref`
selects an immutable entity by its key in the stream's definitions; it does
not encode a definition location. Named and anonymous context entities follow
the same rule. `log.level` remains a static association on the statement.
Different attribute keys coexist; the innermost binding of one key wins until
scope exit. Across a spawn, `future.instrument(span)` explicitly carries the
submitting snapshot and installs it only while polling or dropping the work.

`Context::current()` detaches a storable, transferable snapshot. Editing the
snapshot leaves the installed bag and other stored copies unchanged. Activating
a `Context` replaces the whole bag, including when the replacement is an empty
root. The one-binding scope instead overlays a role on a snapshot of the current
bag. Both restore their predecessor on unwind.

`with!` prepares a snapshot from the current context and the supplied
bindings without emitting a context creation record. `#[sprintr::with(...)]`
uses the same binding grammar around a function body. A synchronous body
enters the snapshot once. An async body captures it on first poll and uses
`Context::scope`, the same `Instrumented` wrapper as `future.instrument(context)`.
Each independently scoped future owns its snapshot, including when siblings
are interleaved on one executor task. Only the currently executing poll or
cleanup borrows the thread-local slot.

For synchronous work, `span!("read").with(input, &file).enter()` installs
a snapshot until its guard drops. `with!(input = &file).enter()` adds the
role without creating a span. The span's own endpoints keep their original
roles; adding a role to its work does not create two extra mentions of the
entity. Invalid bindings produce a diagnostic and a process recording
reports the gap at shutdown. Checked snapshot construction remains available.

Guards stay on one thread. Each `in_scope` callback or instrumented poll
starts from its borrowed snapshot, even inside a guard. The first guard
inside that callback identifies its own stack of overrides. A thread reuses
storage across entries; readers release the stack borrow before calling
formatters and sinks. Futures use `.instrument(span)` or `with!(...).scope(work)`
so yielding returns the thread to its previous context.

Each local logging scope defines a sequence of log records, emitted in
ascending sequence order. The OTel instrumentation scope carries the
defining attributes, and its associated records are grouped under that
scope. Different scopes share the process's definitions; they do not
create separate namespaces. There is no implied total order across
scopes.

Threads are entities described by the `log.thread` relation. A thread
instance records its details and is distinct from the definition of its
entity type. Callsites are anonymous `log.statement` entities; stack
frames are anonymous `log.source` entities identified by native program
counter. Frame zero is the macro invocation's module, file, line, and column,
pre-encoded in the statement's `source` beside `msg`. Each event's `log.stack`
contains only its callers, starting with frame one, up to ten PCs by default.
A limit of zero bypasses unwinding without losing the static frame. Later events
reuse the statement template but capture their own stacks. No source objects
are emitted per PC: the reader can look up module, function, file, and line
locally after recording, or relocate the PCs with a bulk module map and
matching debug artifacts from that run. Each concept is described through a relation rooted in
`log.relation`. Placement of this context in OTel resources is deferred.

#### Self-contained stack replay

Opt-in recordings publish one `log.symbol_bundle` entity before worker
events. A `log.recorded_symbols` role points to it. The bundle contains
two different kinds of data: the originating execution's architecture and
loaded-to-linked code ranges, and standalone GSYM v1 bytes generated at build
time for the supplied modules. The module's ELF build ID or Mach-O UUID
selects the right symbols; a SHA-256 digest identifies the pack contents.
The JSON projection base64-encodes each distinct pack once. Neither per-event
stack capture nor exception wrapping consults these tables.

The reader locates the recorded return PC in that map, adjusts to the call
instruction once, and looks up the linked address using the embedded bytes.
It can recover functions, source lines and inline frames without a binary,
network service or debug files on the replay host. Symbol coverage is per
module: missing packs or symbols leave the original PC visible. This version
uses one stable module map per recording; supporting unloads or address reuse
requires associating a stack with the mapping epoch at capture.

### Structured exceptions (implemented)

`exception!(LoadError::Config, "could not load {path:s}", cause = &inner)`
captures a failure and constructs the application's tuple variant. The
variant path as written names its `exception.class` on the static
`log.kind:EXCEPTION` statement; use consistently qualified paths for classes
shared between modules. An occurrence's typed fields use the statement's
ordinary positional argument bindings. Its event carries the active context,
span membership, and failure-site stack. Selecting the variant, cloning the
local error, and logging a reference each preserve that occurrence.

For example, `LoadError::Config(StructuredError)` can use `thiserror`'s
`#[error(transparent)]` to delegate `Display` and `Error::source`; the SDK
itself has no `thiserror` dependency. `cause = &inner` is a relationship, so
it consumes no message placeholder. Unlike an ordinary `info!` call, the
error must outlive the borrowed arguments: it owns its field values and
formats the message on demand. An explicit `:?` field captures Debug text
once. A later `warn!("startup failed: {problem}")` records only the reference
in that argument slot, while the warning retains its own reporting stack.

The occurrence record defines one anonymous `exception:<uid>` entity. A
leaf's object is empty; a wrapper supplies the declared `exception.cause`
entity-valued attribute:

```json
{"exception:9":{"exception.cause":{"$ref":"log.thread:42/17#/defs/exception:8"}}}
```

Here `42/17` locates the accepted *record*, and `8` identifies the *entity*
in it. The same `$ref` works as a normal log argument on any thread. If the
cause's delivery failed, `"exception:8"` identifies the unrecorded occurrence
without claiming an address. The local payload retains `Display`, `source()`
and the original raw PCs in either case. Only the reference to an accepted
record can be promoted and sent to another thread: `StructuredError` is
thread-local (`Rc`), and `.reference()` returns `Option<ExceptionRef>`. The
`Send + Sync` reference carries the UID and origin; promotion performs no I/O.

Playback validates UID/origin pairs before committing a record, including
references arriving before their defining thread's records. It distinguishes
a missing record from an unrecorded cause. Chain expansion and symbol lookup
are reader operations: each layer contributes its own message, frame zero
and stack. Exporters can derive exception message and stacktrace strings from
these fields without putting those strings on the capture path.
`crates/sprintr-prototype/examples/exception_chain.rs` demonstrates recording
and reading in separate processes: `Renderer::exception_chain` prints
`Caused by:` and preserves raw PCs when no symbol is available.

### Work plan: detachable contexts and spans

The acceptance case is a worker in span A logging
`info!("we ran into a lock {holder}")`, where `holder` refers to a context
in span B. The producer
writes one event. From A, the reader can find the holder; from B, it can find
the event that mentioned it. The argument retains its `holder` role. With no
current span, the explicit reference to B still works. The `$ref` is the link:
there is no separate link event, `add_link` call, or change of parent.

Build this in five increments. Each keeps the flat JSON Lines stream usable
by its reader.

1. **Own the bag; scope only its activation (implemented).** See
   [`context.rs`](crates/sprintr-prototype/src/context.rs). The owned, mutable,
   `Send + Sync` `Context` has an empty
   root, typed lookup, insert/replace, and remove. Own the local handles
   (using `Arc` where ownership is shared) and prepare bindings when the bag
   changes. Allow a context to be stored in a struct, accessed as current,
   installed as a whole, detached, and re-entered. Preserve the existing
   one-binding scope as a convenience. **Done when:** entering an empty root
   hides outer baggage without changing the logger or record counter; nested
   scopes restore on return and unwind. Re-entering a stored context reflects
   its edits; earlier records keep the values they observed.

2. **Give creation an address (implemented).** `context!` records a start
   using the ordinary format grammar and marks the static statement template
   with `log.kind:CONTEXT_START`. It snapshots the active bindings and returns
   a detached context. Its fresh `RecordAddress` identifies the accepted start
   by native thread and record sequence. A rejected write or pre-start stderr
   preview leaves that origin unset, even if the creator has an origin.
   Entering or copying the snapshot emits no extra start. The public macro
   returns a `Context`, not a delivery result.

3. **Implement `span!` and its lifecycle (implemented).** A start statement supplies the
   span's formatted name; its event records the arguments, attributes, start
   time, and parent. A root's `span.start:<spanID>` and
   `trace.start:<traceID>` identify the same start record. A child inherits
   the trace root and gets its own span ID and start record. Enter/exit
   selects the context; closing the span emits its own end statement exactly
   once, referring to the start. There is a single close owner: consume it
   with `end(self)`, `finish(result)` or let it drop. A `SpanRef` can outlive that owner;
   `into_owner()` explicitly transfers the close right and the span/trace
   anchors. The receiving worker supplies its own baggage and output.
   The same start publishes ordinary named `trace` and `span` entity
   definitions. Logging the typed local owner refers to its definition;
   the transferable `SpanRef` refers to its origin record. Neither entity
   retention nor a child owning work extends its parent's lifetime.
   `future.instrument(owner)` activates only during poll and inner drop.
   `instrument_result(span)` also passes a ready result to `finish`.
   `#[span_result]` introduces the return boundary for a whole function.
   General context/baggage export is separate. **Done when:**
   a span can be entered twice and closed once, child parentage survives
   replay, and consumers can compute duration from the two timestamps.

4. **Promote references and connect events across workers.** Export an
   immutable `Send + Sync` reference backed by `Arc`, leaving the mutable bag
   on its owning thread. Reuse an accepted origin; for a pending local entity
   that needs an origin, record creation on the originating thread first.
   Accept both local and exported contexts as ordinary log arguments. For
   example, `log.thread:42/span.start:17` selects **record sequence 17** on
   thread 42, not OTel span ID 17. Specify and exercise the corresponding
   record and detached-context targets in the encoder and reader together.
   **Done when:** the lock-holder case works across threads and outputs, and
   one event can reference several contexts without merging their baggage or
   copying their records. Index the event from each context by the same event
   address. A valid target from another, not-yet-loaded stream is unresolved;
   a malformed address is an error.

5. **Carry propagation state; leave transport policy separate.** The SDK keeps current
   trace flags and `tracestate` directly available alongside the span and
   trace anchors. An amendment records the change and updates the owner's
   state for subsequent children and context snapshots. `Span::export` continues
   to export just a definition address and identity. The RPC fixture sends the
   propagation values beside that reference and echoes them unchanged. All other scoped entity roles
   are local baggage. **Done when:** a child created before an amendment and
   one created after it observe the corresponding states without reading the
   log; an already exported snapshot stays unchanged. In a later transport
   milestone, extract onto an explicit base context and inject from a selected
   context. Plain W3C IDs must work without a sprintr record address. Defer
   cross-process qualification in `tracestate` and baggage selection to that
   milestone.

**Performance gate:** extend the existing allocation checks to warmed context
logging, including an explicit holder reference. Keep process-wide locks,
atomic ownership, and copying whole bags off the ordinary local event path;
measure mutation, first use, and export separately in CI. Task-local async
attachment, durable record retrieval, and OTLP encoding remain later work.

## Application

### Watertown diagnostic coverage

**Checkpoint, 2026-12-28 UTC.** Can an agent explain *why* the program
did the work? Count three things separately: the sites available in the
[compiled catalog](#compiled-catalog), the facts observed in a particular
recording, and the questions those facts settle. A complete trace can
still leave the most important decision unexplained.

Before Steward instrumentation, [Watertown integration run 52223548442](https://github.com/jmacd/watertown/actions/runs/52223548442)
gave us this baseline across 2,459 detailed command recordings. It counts
invocations, including [repeated Compose fixtures](https://github.com/jmacd/watertown/issues/261),
not independent test cases.

| Observation | What it establishes |
|---|---|
| 3,012,621 events, 76 distinct message templates | DataFusion plan, task and metadata-cache observations accounted for 88% of the events. |
| 797,877 paired spans, 631,607 ending on a different thread | Starts and ends paired across workers. All 5,410,588 context and argument references resolved. |
| 260 `pond run` outcomes agreed with their manifests | A query could distinguish success from failure for every recorded run. |
| 77 failed commands, 17 with exceptions | All 17 were `pond run`. Twelve chains ended in `opaque Rust error`. |
| 39 `maintain`, 48 `push` and 67 `pull` invocations | Every message template they used also appeared in `pond list`. The plans showed work but omitted the command's decisions. |

**Who did the first write?** In each of [tests 030-032](https://github.com/jmacd/watertown/issues/258),
both explicit ingest commands reported no changes. Did creating the
factory already ingest the file? [Steward now records](https://github.com/jmacd/watertown/pull/265)
the data result before bookkeeping and publication, with an exact reference
to the attempt that produced it. In [the new recording](https://github.com/jmacd/watertown/actions/runs/52240705377),
all three fixtures showed a committed `logfile-ingest` child write during
`mknod`, followed by two unchanged manual writes.

For example, in test 031, execution `82fa8afbed7a48bfadeea7a53b87e832`,
thread 48, follow `watertown.transaction` from record 1063 (Delta version
5) to 709 (child begin). Follow `watertown.transaction.parent` to 54
(parent begin). Match that parent and `watertown.post_commit.execution_sequence = 1`
to record 1114 (factory succeeded). The two manual attempts both proposed
sequence 6. A sequence alone would conflate them. The trace identifies
the writer; the test still needs to assert the persisted state.

**Follow-up, 2026-12-30 UTC.** [Watertown added decisions at the sites that
make them](https://github.com/jmacd/watertown/pull/266). For example, in
732 the first hourly read reused the one-minute and ten-minute levels
and rebuilt the hour. The repeat reused all three. Both reads had looked
identical when only the finest level reported its decision.

[Following the returned failure](https://github.com/jmacd/watertown/pull/268)
then exposed a different problem. Compare the same 77 failed invocations
by job, fixture, command and outcome. Start at the root `span.outcome.error`
and follow `exception.cause` to the last exception. The earlier count of
12 above starts at the **run** report; the command root had no such link yet.

| Recording | Opaque root causes | Opaque run causes | Run and root name the same exception |
|---|---:|---:|---:|
| [Command outcomes](https://github.com/jmacd/watertown/actions/runs/52410833897) | 74/77 | 8/17 | 8/17 |
| [Original causes across aborts](https://github.com/jmacd/watertown/actions/runs/52442910999) | 1/77 | 0/17 | 17/17 |
| [Merged, including the copy refusal](https://github.com/jmacd/watertown/actions/runs/52467725532) | 0/77 | 0/17 | 17/17 |

The [merged source](https://github.com/jmacd/watertown/tree/f2c0fa20a7faf9d5a15e50a961753ba584bee87a)
produced 2,885,519 events in 2,459 complete command recordings across
three jobs. An exception more specific than `opaque Rust error` can still
say only which operation failed. Four copy failures, for example, still
shared the classification `filesystem`.

**What did a passing test conceal?** In 044 the expected refusal now
says `apply_copy / overwrite_required`. In execution
`792d4f6592c04309805dab30c955cf61`, thread 117, the root end at record
150 points to that reason at 149. But the transaction outcome at 148
points to the write at 56 and says `dropped`, not `aborted`. The retry
(`0217a6be0523490489e196f6ebb18731`, thread 132, records 56 and 430)
committed under the same pond and sequence 3 with a different transaction
ID. Two defects emerged:

- [Apply left an unfinished write](https://github.com/jmacd/watertown/issues/270).
  The guard can roll back data on drop but cannot write the asynchronous
  failure record.
- [Recovery grouped attempts by sequence](https://github.com/jmacd/watertown/issues/273).
  Reading the code showed how the retry's terminal record could hide
  the first attempt. The test did not query recovery between commands.

The [same investigation patterns](.github/skills/sprintr-debug/queries.md#investigating-a-suite)
also found three differences between the work expected and the work observed:

- [Effect attribution](https://github.com/jmacd/watertown/issues/272).
  In 500, attaching the backup published the tip. All 47 successful
  explicit pushes across the three jobs found an exact acknowledgement.
- [Decision coverage](https://github.com/jmacd/watertown/issues/269).
  All 12 warm materializations verified history because lineage was
  unavailable. Appending only new rows proved incremental writes, not
  incremental reads.
- [Repeated execution](https://github.com/jmacd/watertown/issues/271).
  In the container job, 72 of 147 manual logfile ingests ran the same
  node again after commit. All 72 child writes were unchanged. A changing
  input or an intervening hook could make the second run necessary.

Track discoveries and fixes with [found-with-sprintr](https://github.com/jmacd/watertown/issues?q=is%3Aissue+label%3Afound-with-sprintr).
Keep discovery separate from repair. Give another reader the recording
and the question without the diagnosis. Compare with ordinary logs,
including false alarms and unanswered questions.
[Watertown plan 0110](https://github.com/jmacd/watertown/blob/f2c0fa20a7faf9d5a15e50a961753ba584bee87a/docs/planning/0110-semantic-instrumentation/README.md)
tracks the separate Watershop and Selfmon rollout.

### Batch investigation of finished recordings

**Development branch, 2026-12-31 UTC.** The original investigation used
custom Python, PyArrow and CBOR decoding. The [offline export](README.md#investigate-a-suite-offline)
now uses the [native reader](#native-parquet-browser) to answer the same
questions without a server. The [Watertown adapter](crates/sprintr-otap/src/browser/recording/suite/manifest.rs)
discovers manifests and verifies file membership, sizes and digests.
The inventory keeps each execution's GUID, job, fixture, profile and
relative path, plus revision and CI attempt when supplied.

The reader processes whole executions in groups under the DataFusion
query memory budget. Staging prefixes each physical partition with the
expected GUID. The reader checks it against the GUID decoded from the
resource and compares the event count with the manifest. It publishes
the directory only after every group passes. A failed command can have
a complete recording.

The [export worksheet](crates/sprintr-otap/src/browser/recording/suite.sql)
resolves references and pairs span endpoints across groups before
exposing the same [facts](.github/skills/sprintr-debug/facts.sql) as the
interactive reader. Original record addresses lead back to each input.
Use [population comparisons](.github/skills/sprintr-debug/queries.md#compare-suite-populations)
to distinguish changes in the work from changes in the jobs that ran.

On the merged Watertown recordings above, the export recovered 2,459
executions, 2,885,519 events and 789,296 paired spans. All 77 failed
commands had resolved exception chains. The two writes in 044 retained
their separate attempt IDs and outcomes. Withholding the rejected copy
from an 80-recording selection and supplying its previous inventory
identified the missing GUID and prevented publication. Without an
independent inventory a wholly absent recording cannot be detected.

### Graph navigation

The static browser consumes validated sprintr records, not an application's
list of link roles. `log.record` is an entity whose definition is the
addressed record. A `$ref` to that record and a `$ref` to a different
entity in its `defs` select different virtual logs. Roles label mentions;
whether the role describes an RPC, a build input, or a cause does not
change how the browser indexes or follows it. The RPC Parquet pipeline is
an integration fixture for this contract.

The in-log reference is a fundamental part of the design, not merely
a way to avoid repeating values. Once records are loaded into the
graph, entity identities and attribute-value associations connect
their occurrences to the records containing them. Navigation can
follow those relationships in either direction to locate every
appearance of an entity or attribute value in the loaded records.

Every entity has a *virtual log*: the set of records that directly define
or refer to it. Context bindings are references; an active span therefore
has a log without a special span view. A child start refers to its parent,
but a record inside the child does not implicitly belong to all its ancestors.
Timeline and frequency are presentations of the same selection. Multiple
mentions of the same identity in one record contribute one member, retaining
the definition flag and reference roles for inspection.

Path expressions over the graph can select matching records by
attribute or entity and traverse the relationships between them.
The `log.record` relation provides access to the records themselves.
This graph-query capability is distinct from JSON Pointer addressing
of individual wire targets; its expression language and indexing
mechanisms are not specified here.

### Tracing through log references

A guiding idea is that a trace span can be represented by two related
log events: a start and an end. The start event is addressable by a
global log reference, and the end event can refer back to it. Context
propagation carries that reference, connecting activity through the
same graph used for ordinary logging.

For an RPC, the client records its start event and sends a global
reference to that event with the request. The server records the
propagated reference in its own log. In its response, the server
returns a reference to one of its own log records, which the client
records in its log, for example in the end event.

Both sides therefore record references into the other side's log.
When loaded together, their records are part of the same global graph
and can be navigated across the RPC boundary. The exact propagation
format and mapping to OpenTelemetry tracing are left open; the design
principle is to express the relationship using ordinary log references.

### A diagnostic port from a query

**Proposed.** A diagnostic port is a continuously maintained query result.
`/requestz` is the example to design against. Show all live requests
with their annotations so far, alongside recent completed
exemplars by operation and latency bucket. Open an exemplar in the tracing
system, follow an RPC to the peer's live request, then follow a contended
lock to its holder in another trace. An agent should be able to make the
same selections, expansions and traversals without a browser.

Identity and location are separate. The application records the peer,
trace, span, record or shared entity. A reader interprets those relations
using the deployment's conventions to offer a local record, a remote
diagnostic port, a historical recording or a trace link. Keep an unresolved
reference inspectable when the destination is unavailable.

Start with a predicate such as `spans where factory = "rollup" and duration > 10s`
(illustrative syntax). Compile backwards from the desired view to the
callsites and typed slots needed to maintain it:

| When | What becomes knowable |
|---|---|
| Start | After [sampling](#sampling-a-live-diagnostic-query), a factory name present at start can exclude a span immediately. |
| Member event | A measurement predicate can use the reading on that event. Missing is different from zero. |
| Deadline | A reader can identify a still-open span older than ten seconds even if the worker is blocked. |
| Close | A returned result can decide an error predicate. Cancellation may leave the outcome unknown. Choose which completed exemplars to retain. |

Expansion changes the cost. A duration-only view needs timing state.
Showing subsequent events enables detail after the threshold. Showing
the *whole* slow span requires keeping candidate history from the start,
with explicit limits and visible gaps. A propagated context can carry a
partial join forward across a handoff. Two concurrent tasks sharing a span
do not thereby establish an order between their observations.

The worker plan evaluates cheap predicates in the active context. The
reader plan maintains deadlines, history, exemplars and navigation. Use
the same query over a complete recording as a correctness check for the
live result under the same sampling and retention policy. Before enabling
a plan, explain its [worst-case caller cost](#caller-safety-for-live-diagnostics);
in particular, revisit the blocking queue and the [shared measurement
specialization cache](#measurement-arguments) before using them on that path.
Exercise a stalled consumer and a worker that stops making progress
mid-span. The former must not stall the application; the latter should
still become visible when its deadline passes.

Trace expansion is fundamental even without aggregation. Explore OPL as
a common expression language for recorded data, DFE batches and in-process
selection. Keep general aggregation, storage placement and recording rules
separate; see the OTel Arrow proposals
[open-telemetry/otel-arrow#5087](https://github.com/open-telemetry/otel-arrow/pull/5087),
[open-telemetry/otel-arrow#5088](https://github.com/open-telemetry/otel-arrow/pull/5088)
and [open-telemetry/otel-arrow#5150](https://github.com/open-telemetry/otel-arrow/pull/5150).

### Sampling a live diagnostic query

**Proposed.** At span creation, find or create the trace ID and generate
the span ID. Sampling is the first decision after identity, before evaluating
the query or retaining observations for it. Carry that decision and the
query revision in the [execution context](#context). A trace sample follows
the trace through child spans, task handoffs and RPCs. Each worker consults
the decision when it activates the context, rather than sampling again for
each poll, annotation or span end.

For example, consider `spans where duration > 10s` with a 1% trace sample.
Only admitted work needs a start time, deadline and any history requested
by span expansion. The start initiates a [happened-before join](https://doi.org/10.1145/2815400.2815415):
later observations can use facts carried forward from that start. A predicate
on a start attribute can narrow the candidates immediately. A still-open
span qualifies once its age exceeds ten seconds. Neither crossing the
threshold nor expanding the trace draws another sample.

Sampling controls the cost of observing work. Retention controls which
observations survive. A `/requestz` view that lists **all** live requests
needs unsampled start and close tracking, even if it samples detailed
annotations or keeps only a few completed exemplars per latency bucket.
Show the sampling policy and any capture gaps with the result so readers
can distinguish a sampled population from a complete one.

## First milestone: message format and arguments

This section records the initial slice before statement deduplication.
The current wire format is described in the statement-template extension
below; the initial per-record `msg` format is no longer emitted or accepted.

Start with JSON Lines recording and plain-text playback of a message
format and its positional arguments. Each line contains only `msg`
and `args`, representing the logical record body without OTLP framing.
There are no attributes, entities (including callsites and `log.record`),
definitions, references, or schema bootstrap in this milestone. The
message format is repeated in each record.

The standalone `sprintr-prototype` crate implements this first slice
without Tokio or `tracing`. It is an API and text-format prototype, not
a production logger. For example:

```rust
use sprintr_prototype::info;

let name = "Ada";
let value = 42u32;

sprintr_prototype::start()?;
info!("hello {:s}, value {:04x}", name, value);
```

The equivalent implicit-capture form is
`info!("hello {name:s}, value {value:04x}")`.
Both return `()`. The prototype defaults to
JSON Lines on stdout; a scoped default selects a caller-owned writer.
`info!` encodes borrowed arguments directly into
reusable storage, using a statically encoded format prefix. Heap and
fixed stack buffers reuse the original implementation's storage and
rollback approach. Bounded buffers reject a whole record on overflow,
rather than truncating JSON or dropping arguments.

The application delivers each event to the SDK at the logging call.
The reader decodes an owned record from the resulting stream.

The recorded JSON line is:

```json
{"msg":"hello {name}, value {value:04x}","args":["Ada",42]}
```

Placeholder names are labels derived from the source expressions, not
attribute declarations. Placeholders consume `args` in occurrence order.
The string designation `:s` is omitted from the stored format, while
`:04x` is retained because it controls rendering. The integer stays a
JSON number rather than becoming the preformatted string `"002a"`.

Reading that line produces:

```text
hello Ada, value 002a
```

The milestone is complete when a writer records this structure and a
reader reconstructs the plain-text message from the JSON line alone,
applying the stored formatting operations to the argument values. This
small example exercises string insertion and zero-padded hexadecimal
integer formatting; full formatting-language coverage is deferred.
The prototype supports `AsRef<str>` strings and `u8`, `u16`, `u32`, and
`u64` integers, including alternate hexadecimal prefixes and escaped
braces. Unsupported formats and argument types fail at compilation;
malformed recorded input fails during playback. The obsolete `otel_*`
runtime and its examples are no longer part of the workspace.

The following extension adds self-describing attribute definitions.
Generic entity references and binary encoding remain later goals.
A web-based log browser is also a
later goal: it will preserve a conjunction of entity/attribute pairs
while pivoting between chronological and frequency-based views of the
matching records. Those features are outside this first milestone.

## Static attributes and statement-template extension

The next slice declares an attribute statically and pre-encodes a
statement template with its canonical name. Declaration emits no record:

```rust
use sprintr_prototype::{attributes, info};

attributes! {
    /// Account name
    account_name: str = "account.name";
}

let value = 42u32;
for name in ["Ada", "Grace"] {
    info!("hello {}, value {value:04x}", account_name = name);
}
```

The handle specifies the argument type, allowing a bare `{}`. Attributed
placeholders use canonical names prefixed with `@`, not Rust variable names.
Each callsite defines an anonymous `log.statement` entity whose value
contains static `attrs`, argument bindings in `refs`, `msg`, and `source`:

```json
{"attrs":{"log.level":"INFO"},"refs":[{"account.name":{"$arg":0}}],"msg":"hello {@account.name}, value {value:04x}","source":{"mod":"json_lines","file":"crates/sprintr-prototype/examples/json_lines.rs","line":25,"column":17}}
```

`log.relation:log.statement` describes anonymous object entities;
`log.relation:account.name` describes the named string attribute. A template
contains neither dynamic `args` nor nested `defs`. Its `attrs` contains a
static reference to the named `log.level:INFO` entity. The startup record
already defined `log.statement`, `log.level`, and `log.level:INFO`, so the
first event bootstraps only the remaining definitions. The next event carries
its own address but reuses the statement:

```json
{"seq":1,"stmt":2,"thread":88888,"ts":1704067200123456789,"attrs":{"log.stack":[4336737584,4336770768]},"args":["Ada",42],"defs":{"log.relation:account.name":{"kind":"attribute","type":"string","desc":"Account name"},"log.statement:2":{"attrs":{"log.level":"INFO"},"refs":[{"account.name":{"$arg":0}}],"msg":"hello {@account.name}, value {value:04x}","source":{"mod":"json_lines","file":"crates/sprintr-prototype/examples/json_lines.rs","line":25,"column":17}}}}
{"seq":2,"stmt":2,"thread":88888,"ts":1704067200124567890,"attrs":{"log.stack":[4336737584,4336770768]},"args":["Grace",42]}
```

`"stmt":2` is a typed reference to `defs["log.statement:2"]`.
The nonzero integer identity is assigned on first use and is process-local,
not a globally qualified reference; the startup announcement used `1`. Each
callsite has its own identity, even when its template is equal to another's.
After the announcement, rendering produces:

```text
2024-01-01T00:00:00.123Z hello Ada, value 002a
log.level = INFO, account.name = Ada
2024-01-01T00:00:00.124Z hello Grace, value 002a
log.level = INFO, account.name = Grace
```

Definitions are immutable and process-wide. Equal declarations may appear
in multiple modules; a different declaration of an existing name is renamed
and announced at startup rather than failing. Static attribute and statement
values are encoded during
compilation, not lazily encoded on the first event. Runtime work assigns
statement identities and tracks which definitions each output has accepted.
Stdout keeps this bookkeeping per thread, allowing equal repeated definitions
across threads. First-use bookkeeping may allocate, even with stack-backed
storage; subsequent recording must preserve the zero-allocation target and
does not lock the schema registry.

The reader compiles templates once into formatting operations and argument
bindings. It applies them to each event without copying an expanded record.
Missing or conflicting definitions, invalid bindings, and type mismatches
are errors. `info!`, `warn!`, and `error!` bake `INFO`, `WARN`, or `ERROR`
into their statement templates.
The named values carry the descriptions "Informational event", "Warning
condition", and "Error condition". Each output emits a level definition only
when first needed, and reuses it across statements. Application context
associations live on events independently of these templates.
The prototype supports string and `u64` identity attributes, global and
container-scoped named entities, anonymous runtime objects, statement `$arg`
bindings, and record-relative references to whole object definitions. General
graph linking, filtering, and graph navigation remain future work.

## Additional context

https://gist.github.com/jmacd/17a6f2885d92d7864ba76680a8ee367a
