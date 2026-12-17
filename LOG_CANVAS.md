# sprintr Log Canvas: design and implementation plan

**Status:** The native browser now uses [one Log view](#one-log-view) for chronological and grouped reading. Source paths are relative to the sprintr repository root.

**Goal:** Read a log chronologically, notice a relationship expressed by a sentence or its context, then compare the activities connected by that relationship without losing the explanation for it.

**First demonstration:** A reader selects a lock mentioned by a waiting request and brings two complete requests side by side. The reader can see what the holder did while the other request waited. No lock-specific renderer, guessed handoff, or permanent web of edges is needed.

### One Log view

**Log** and **Frequency** are the two primary presentations of the same selection. One chronological lane is the default Log layout. Grouping changes that layout in place. Switching to Frequency counts the full displayed population before lane and time paging; switching back restores the reading position. For a traced record, **Inspect** opens the horizontal waterfall or entity graph. **Matching spans** is a contextual action beside the filters. Existing Timeline and Canvas bookmarks open Log.

**Starting in sprintr alone:** Use the [native recording examples](README.md#browse-a-recording-larger-than-the-query-memory-budget) for paging and volume, the [span example](README.md#measure-span-duration-from-logs) for intervals, and the [two-request example](#d-explain-contention-across-traces) below for relationships. The Watertown recordings are external case studies. The design and first prototype should work without a Watertown checkout.

## 1. Selection semantics

### The unit of navigation

A record has one address and may have many associations. The same record may define an entity, mention it twice in a sentence, and carry it in context. Preserve every occurrence and its role, but count the record once in that entity's virtual log.

| Concept | Identity or rule |
| --- | --- |
| Record | Execution GUID, thread and record sequence. Physical Parquet row IDs are internal join keys only. |
| Statement | Execution-qualified statement identity. Identical wording is not proof of the same callsite. |
| Attribute | Resolved declaration and compatible type. An undeclared placeholder belongs to its statement and slot. |
| Occurrence | Record, source (argument, context, static association, native correlation or definition), slot/path, role and typed value or reference. Preserve repeated roles. |
| Entity | Declared identity including enclosing scope. Qualify local IDs by the originating execution. Keep the exact definition address separately. |
| Trace and span | Native trace ID and `(trace ID, span ID)` respectively. A thread is not a request. |

Use [Graph navigation](ARCHITECTURE.md#graph-navigation) and [`Renderer::entity_memberships`](crates/sprintr-message/src/membership.rs) as the semantic reference. Reuse the identity rules rather than defining equivalence in JavaScript. A reference to a record and a reference to an entity defined there must remain different targets. An unresolved reference retains its exact target and an explicit unresolved state. Never substitute a definition with the right display name.

**Explicit and contextual roles have equal query power.** An argument appears in the sentence; a propagated role is present on the event even when omitted from the sentence. Both are direct evidence. A property displayed by walking an ancestor chain is explanatory information, not evidence that the child itself mentioned the property. Keep schema dependencies and enclosing identities available for inspection without counting them as direct application mentions.

### Four actions that must stay distinct

| Action on entity E | What remains on the canvas | What changes |
| --- | --- | --- |
| Highlight | Current records and lanes | Emphasize E's occurrences; no change to counts, camera or filters. |
| Filter by role = E | Records carrying E in that role | Reduce the population. The same entity in a different role alone does not match. |
| Open virtual log | Direct mentions of E in any role, plus its definition records | Deduplicate by record address. Show which roles matched and which records define E. |
| Show interacting traces | All records of traces containing qualifying mentions of E, inside the chosen search scope | Group by trace, highlight the original mentions and retain surrounding work. |

For **Show interacting traces**, find traces by direct use, not merely by publication of a definition. A third trace that only registered the lock should not appear as a participant. A direct mention without a trace remains accessible under **No trace**; it must not bring in every unrelated untraced record.

### Query model

Keep a durable distinction between **search scope**, **matches**, **displayed records** and **visible records**:

```text
B = records from the chosen sources within any explicit scope restrictions
M = distinct records in B satisfying the user's match predicates
T = distinct non-null trace IDs of M
D = M                                              (matches only)
  | {r in B : r.trace in T} union untraced(M)      (expand to traces)
V = distinct records in D placed in a visible lane and time window
```

For **Show interacting traces**, propose a fresh seed query **Traces mentioning [L] in any role**. Show which existing predicates this replaces before applying it. In contrast, **Expand current matches** keeps the predicates, for example **Traces containing [contested_lock = L]**. The latter finds waiters and can miss the holder. Expansion deliberately relaxes the seed predicates for surrounding records, never the source restrictions. An action launched from a single trace must offer **Search loaded traces** explicitly, rather than accidentally restricting discovery to the current trace. A time brush can be a match predicate or an explicit scope limit; label the distinction. Panning changes V only.

Within a predicate, multiple selected values are alternatives. Separate predicates intersect by record address. A role and its requested value must match the same occurrence. Keep exact typed comparisons (`1` differs from `"1"`), and keep formatted text search separate from structural filters. Grouping alone never removes records.

**Decision checkpoint:** Given a selected sentence, a reviewer should be able to predict what will disappear, what will be highlighted and what the panel will count before pressing a control.

## 2. Spatial design

```text
 [Log]   Frequency      Group by: None  Source  Trace   Shared lens
 Predecessor [E23] -> E29 -> Successor [E34]        +2431.670ms elapsed
 ID    Message                                         Since previous
 E28   Finish request with status [200]                      +0.022ms  |
       INFO   request = A                               request.rs:88  |
 E29   Acquire the [metadata] lock after release [E23]        +0.023ms  *
       INFO   request = B   held_lock = L                locks.rs:57  |
 E30   Look up the schema for [2.parquet]                    +0.023ms  |
       INFO   request = B                             metadata.rs:20  |
```

**Start with one log lane, including records outside spans.** Each event takes at least two lines. Content and wrapping determine its height. A long pause takes the same vertical space as a short one. Right-align **Since previous** inside the lane; a narrow time gutter marks distinct instants. Show elapsed time from the origin once for the selection and absolute time on inspection.

The first line is the formatted sentence. Use the normal text color for template literals, a contrasting color and heavier weight for argument values, and underlined links for record references. Brackets in the sketch stand for styling. The second line carries level, context associations and the source location. Hover or focus an association for its role, owner and value details, or the source for the full location and template. Inspection leaves the selection and row layout intact.

**Chronology and recorded relationships answer different questions.** E29 follows E28 by 0.023 ms. The acquisition explicitly names E23 as the release, and E34 refers back to the acquisition. Step up or down to read adjacent records; follow the labeled references and backlinks to investigate predecessors and successors. Only a role with the appropriate application semantics establishes a causal relationship.

Compute the increment from the previous distinct record in the same displayed lane, ordered by `(timestamp_ns, qualified address)`, before clipping, binning or paging. Subtract integer timestamps before formatting. Show a dash at the beginning of the lane and zero for ties. Moving the viewport or expanding a bin preserves the first visible row's increment.

**Lane membership.** Offer trace, span, thread, statement, declared attribute and entity role. A record appears once per distinct matching value; multiple roles or repeated arguments with the same value in that dimension produce one placement. Two different values may place the same record in two lanes; selecting either selects both. Show **Missing** separately from empty strings, zero and unresolved references. Label the missing-trace lane **No trace**.

Order lanes by first occurrence, then stable identity. Keep lane order, widths and origins stable when panning, zooming or highlighting. Filters hide records without silently resetting elapsed time. Offer an explicit refit. Pin and reorder lanes for comparisons. Page high-cardinality dimensions horizontally with searchable lane headers and a visible total, not thousands of squeezed columns. Keep the selected record under the pointer or in view when regrouping, or show **Outside current selection** with a route back.

**Time alignment.** In reading mode, timestamps order the rows and supply their labels. Across lanes, align equal instants by reserving the height needed for the largest group of simultaneous records. Only a separate time overview uses proportional spacing.

| Mode | Origin | Scale and meaning |
| --- | --- | --- |
| Shared elapsed (default) | One common origin, initially earliest event in scope | Shared row anchors and scroll position. A horizontal guide identifies the same recorded time. |
| Lane-relative | First event of each lane in the source scope, before match filters | Shared row anchors and scroll position. A horizontal guide identifies equal elapsed time, not simultaneity. |
| Independent (study later) | Per lane | Separate rulers, scales and scroll positions, with an obvious unlocked indicator and relink action. No cross-lane time guide. |

Keep shared or lane-relative origins fixed until an explicit rebase. A future **Align on this statement** could use a selected occurrence as zero, with negative time above it. Require an explicit choice for repeated or missing anchors. Relative clocks remove leading gaps; they do not remove idle periods inside a lane. Shared wall clocks across machines may be skewed. Neither ruler nor display order proves causality.

**Intervals.** Reconstruct spans from the complete recording, not the currently filtered endpoints. Draw only intersections relevant to a visible lane; distinguish an enclosing span from a record that matched. Clip long spans at the viewport with continuation marks. An unmatched, ambiguous or inverted endpoint has no inferred duration. An equal start and end is a valid point. Follow recorded parents, not containment or worker identity. For a grouping that changes during a span, use an enclosing-context guide at the associated events, not a continuous claim that the span held that value.

### Read dense runs in place

Use the **shared reading lens**. Expand a group into consecutive message-and-detail rows. Give simultaneous records separate rows at one time mark. Keep the same padding across all records and use the printed increments and span durations for quantitative comparisons.

At overview scale preserve the footprints of real events and spans, including empty gaps. A dense mark is a set, never a representative event. Include matching counts for highlighted entities even when only one occurrence is present. Use readable text at 12 CSS pixels or more, with a stable text size while zoom reveals more rows. When timestamps coincide, zoom cannot separate them: offer a keyboard-navigable list ordered by `(timestamp, qualified address)`. The tie-breaker is for display, not execution order.

**Worked zoom sketch.** In the captured append log, pixel 711 of an 800-pixel fit contains 55 events. Here is the same burst at three resolutions. Times are elapsed from the first record, rounded to microseconds. Brackets indicate interactive arguments; the count labels at fit appear on focus.

```text
Fit                 Inspect: 250 us bins       Read: individual events
                    +2431.000 ms   13          +2431.052  physical plan root: [SortPreservingMergeExec] at [0]
                    +2431.250       8          +2431.068  [SortExec] at [0.0], child of [record ...]
row 711  |#| 55 ->  +2431.500      11      ->  +2431.083  [ProjectionExec] at [0.0.0], child of [record ...]
                    +2431.750       9          +2431.094  [ProjectionExec] at [0.0.0.0], child of [record ...]
                    +2432.000       9          ...
                    +2432.250       5
```

All six bins sum to 55. The reader can expand the first 13 or read all 55 in place. A selected record stays highlighted as the view moves from text back to an aggregate. The aggregate carries its selected-member count, not its caption.

### Gate 2: shared reading lens

Open [the interactive sketch](examples/native_browser/density.html) from a local checkout. It uses the six counts and first four timestamps above. The messages, associations, sources, remaining positions and tie are illustrative.

1. **Lock handoff** selects E29. Inspect `metadata` (a string argument), `E23` (a record argument), `held_lock = L` (a context entity) and `locks.rs:57` (the statement). Compare Up (E28) with Left (E23). From E29, Right follows the backlink to E34. Back returns to the acquisition.
2. **Tied records** selects E06. Down reaches E07 at the same instant, with `+0.000ms`.
3. **Inspect bins** opens six 250 us groups; **Fit** groups the burst into one mark. Expand either level in place. **Read** restores the full log at the selected record.

**Decision:** Use content-sized rows for reading and following relationships in place. Keep timing in the labels and the narrow gutter.

**Decision checkpoint:** Can the reader recover every event in a burst, compare the two lanes at the same instant and return to the original window without losing the selection?

## 3. Interactive sentences

Render a sentence from the recorded template, formatting operations and ordered argument slots. Never parse the final prose to recover structure.

```text
read [81] bytes from [pond/.../2.parquet] at [4] of [364]
      |               |                      |      |
      bytes_read      object (string)        offset size

Recorded context:  target = [object:184]  provider = [provider:258]
                   request = [range GET]  operation = [Recompute hot window]
```

The file path is a declared string; the target is an entity reference. Offer the same filter/group gestures, but keep their identities and menus honest. Short captions retain full typed values and exact targets. Hover or keyboard focus shows the declaration, type, description, role, source and owner. Preserve escaped literals, repeated fields, format specifiers, long-value expansion and unresolved markers.

| Target | Primary action | Further actions |
| --- | --- | --- |
| Row or time tick | Inspect record and current span | Open span log, waterfall, graph or stack; anchor time |
| Literal text | Inspect the statement template and source | Highlight or filter this exact statement |
| Argument or context attribute | Inspect role and typed value | Filter on value; group by declaration or statement-local slot |
| Entity reference | Highlight occurrences across lanes | Pin, open definition, virtual log, interacting traces |
| Span guide | Inspect span and parent chain | Show its own records or explicitly expand its subtree |

The application supplies the semantics. In `waiting for [L]` the waiter may be implicit in the active request span. Do not require the message to repeat it. Draw a directional connector only for a recorded, resolvable reference, on demand. Label it with the declared role. A common entity can justify highlighting; inferring a release-to-acquire handoff requires additional evidence.

**OTAP arguments.** The scalar writer supports strings, unsigned integers, qualified records and published entities supplied through declared roles. A path string and a reference to a storage object remain distinct. The reader distinguishes record and definition targets by the reference itself. Arbitrary local handles and nested structured arguments remain outside the native writer's scope.

## 4. Four investigations to design against

### A. Read one execution

Open **Log** without a filter. Start in a readable window at the first record; **Fit** shows the full log. Select `pond cat`, examine its command arguments in the panel, then step through chronological records. On a storage return, inspect a numeric argument, the originating statement, the contextual object and the submitting operation. Return to the same row after opening its stack.

**Success:** The startup record remains reachable even though it has no trace. Reading a child explains its ancestors without assigning it their properties. A selected event retains its address across zoom, grouping and Back.

### B. Compare cold and append

Load both closed recordings with visible source names. Group by source, then by trace, and choose lane-relative elapsed time. Identify where the operations diverge. Highlight the rollup decision, compare the requested file versions, and inspect the nearest active operation in each lane. Switch to shared time to see when the processes actually ran.

```text
   Cold                 Append
   +0   pond cat        +0   pond cat
    :   ...              :   ...
        roll up source       roll up source
        [decision]           [decision]
```

**Success:** Distinct executions stay distinct even if anonymous IDs, statement numbers or displayed names agree. Compare compatible declarations or explicitly chosen statements, not local numeric IDs. Source lanes compare named recordings; trace lanes follow native trace IDs across the selected inputs.

### C. Explain repeated reads

Group the append recording by `watertown.io.target`. Keep **Missing** visible. Pin `2.parquet`, inspect the most frequent associated statements, then filter to the byte-return statement. Select the final partial read: the batch requested `[4,45)` and `[45,85)` and the store returned `[4,85)`, 81 bytes once. Clear that filter, retain the highlight, and compare the corresponding metadata-cache observations **by path** within the same execution.

```text
                 1.parquet              2.parquet              Missing
 Role uses       551                    799                    1,753
 Request IDs      15                     21
 Byte returns      6                      8
 Logical bytes  1,300                  2,023
```

**Success:** `2.parquet` has 799 role uses, 800 records including its definition, and eight byte returns. The old graph's 801 connections also include a schema edge. None of those counts should be presented as interchangeable. HEAD and batch wrappers contribute no returned bytes. The 13 cache observations for that path include four puts reporting stale previous metadata. They carry a matching path but no object role. A path comparison is a deliberate change in query, never an inferred entity edge.

### D. Explain contention across traces

Create a small deterministic fixture with independent request traces A and B, one shared lock L, a same-caption but different lock, and a registration outside both requests. Record the waiter's identity through span context. Include work inside A that does not directly mention L.

```text
  time      A                                B
  +2 ms     acquired [L]
  +3 ms     + holding                           .
  +8 ms     | + query                        + waiting for [L]
 +20 ms     | | read metadata                |
 +40 ms     | + done                         |
 +42 ms     released [L]                     |
 +43 ms                                      acquired [L]
 +48 ms                                      released [L]
```

Select L from B. **Highlight** retains the whole view. **Open virtual log** shows definitions and mentions, excluding the unrelated query. **Show interacting traces** brings back the query and puts A beside B. Inspect the overlap on the shared ruler. In a second variant, add an explicit reference from the acquisition to a release record; only that variant can display the recorded link. Include a missing-target case.

Use this small membership example as the query specification. The names below identify records, not span boundaries. Only the five lock observations carry a role for L; do not propagate L into the query in this fixture.

```text
P0 defines L                 C0 mentions another lock with the same caption
A1 acquired L               B1 waiting for L
A2 read metadata            B2 acquired L
A3 released L               B3 released L
```

| Starting from B1 | Records returned in this eight-record example |
| --- | --- |
| Highlight L | All eight stay visible; five uses and one publication marked differently |
| Filter `contested_lock = L` | B1 |
| Expand that filter to complete traces | B1, B2, B3 |
| Virtual log of L | P0, A1, A3, B1, B2, B3 |
| Show interacting traces for L | A1, A2, A3, B1, B2, B3 |

The actual fixture will also have span lifecycle records. Count those by the same rules. In a variant that propagates L to A2, A2 joins the virtual log too. If B1 both carries and prints L, the inspector must show both occurrences and count one member.

**Success:** The two lanes explain the wait without embedding lock semantics in the viewer. Neither the unrelated lock nor registration-only work becomes a participant. A role carried in context and a declared positional role lead to the same entity.

## 5. Left panel and navigation

Use the existing left-attached, light, translucent panel language and main pager font. Preserve the `key = value` table with one row per attribute. Keep the panel out of pointer handling until pinned; **A** pins, **Esc** dismisses. The pinned panel can reserve room so the first lane stays readable. The toolbar and an **Add view** control make important actions discoverable without shortcuts.

```text
 [Scope: Visible]                 [+ Add view]
 Records  800       Placements  812     Lanes  3
 Top entities                       [Records]
   Metadata lock L                       37
   Session cache                         21
 Selected: L                        [Pinned]
   Role             = contested_lock
   Source           = argument 0
   Active request   = B
 [Highlight] [Virtual log] [Interacting traces]
```

The sketch is illustrative. Each panel card labels its population and measure. Start with **Visible records**, **Top entities**, **Top statements** and **Selected record / ancestors**. Offer recording, selection, visible window, one lane or pinned entity as explicit scopes. Later cards can show associated roles, distinct requests, numeric distributions and object byte ranges over time.

Default top-K ranks application entities by distinct directly associated record addresses. Expose definitions separately; let the reader include built-in entities such as spans. Count the whole visible population, not the fetched detail page, the number of pixels, or the sum of lane counts. Show placements separately when records belong to several lanes. Break ties by stable identity. Highlight and hover must not change the ranking population. Pinning a subject keeps it visible even when it falls out of the top K.

Persist source selection, predicates, expansion, grouping, alignment, lane keys, time windows, selected addresses and panel configuration in shareable state. Preserve logical coordinates rather than desktop pixel positions. Push history for intentional pivots, replace for camera movement, and restore the previous view on Back. Never silently choose another event if the saved target is unavailable.

## 6. Query and rendering architecture

Keep DataFusion and the existing temporary Parquet indexes. Use one query model for the canvas, population counts and summaries. Do not load the complete graph or all stacks on open.

| Existing code | Reuse | Required change |
| --- | --- | --- |
| `crates/sprintr-message/src/membership.rs` | Scope, role, definition and direct-mention rules | Verify parity on the subset supported by native OTAP. |
| `crates/sprintr-otap/src/browser/recording.rs` | `records`, `definitions`, `refs`, `bindings`, `attribute_values`, span indexes | Preserve occurrence source and slot through indexing; keep identity and exact origin separately. |
| `pivots.rs`, `attribute_values.sql`, `queries.rs` in that directory | Statement bindings, typed values, distinct counts, keyset cursors | Share a parameterized selection between endpoints; retain all roles instead of a single display label. |
| `queries.rs` message rendering | Existing parser, format operations and bounded field previews | Produce ordered literal/argument runs with typed handles alongside the plain message. |
| `span_intervals.sql`, `span_attributes.sql`, `telescope.js` | Endpoint validity, recorded parents and owner-local attributes | Traverse only the selected ancestry; do not propagate every ancestor into every event row. |
| `trace_map.rs`, `waterfall-regions.js` | Viewport queries, compact interval rendering and pointer anchoring | Query recording-wide event lanes, not a full single-trace span layout. |

### Requests and limits

1. **Selection and lanes:** return distinct record count, time extent, available dimensions and a page of lane keys, labels, origins and counts. Resolve typed identities server-side. A selector can search all lane values without first fetching them.
2. **Window:** page the reading view by record order and fit complete rows to the available height. For the overview, send visible lane keys, half-open time intervals, display height and selected highlights. Return time bins and clipped span guides. Use a common grid in shared mode. Identify a bin by its query and interval; never invent an event address for it.
3. **Read detail:** page records by `(timestamp_ns, address)`. Include the preceding timestamp per lane for the first row's increment, even at a window or page boundary. Batch formatted runs, fetch definitions once per identity/origin, and request stacks or extended values on demand. Keep integer nanoseconds exact across the wire.
4. **Summaries:** use the same distinct-address selection and window as the marks, before pagination or binning. Return counts and scope with the result. Cap K per request and page the rest.

Tie all responses to the same source and selection revision. Cancel obsolete requests and discard late responses. During a drag, reuse nearby geometry, then refresh detail and summaries after settling. Keep the existing reader's concurrency and spill limits. Surface partial, missing and failed data distinctly. Bound rendered work by **visible lanes times display height plus a bounded detail page**; a dense window must not allocate one SVG element per underlying record or association.

For multiple roots, namespace every physical `(_part_id, id)` join by input, including resource and scope lookups. Preserve global record addresses unchanged. Reject ambiguous duplicate addresses; do not manufacture a different execution to hide a conflict. Check schema compatibility and symbol provenance per execution. Neither source label nor a file path creates cross-execution identity.

### Measured baseline

Observations from Watertown's `rollup-0009` cold and append recordings, not fixed performance targets. These local Parquet recordings are not included in sprintr.

| Measure | Cold | Append |
| --- | ---: | ---: |
| Records / spans | 2,550 / 472 | 3,103 / 576 |
| Traces / untraced records | 1 / 1 | 1 / 1 |
| Elapsed across the log | 2.214 s | 2.735 s |
| Storage objects / distinct request references | 1 / 21 | 2 / 36 |
| Whole + partial returns | 5 + 3 | 8 + 6 |
| Logical bytes | 2,030 | 3,323 |
| TinyFS path cache observations / stale replacements | 13 / 4 | 22 / 6 |

At 800 time pixels, 661 append rows contain more than one event, with up to 55 in one pixel. Grouping by operator context yields 318 distinct values. These two facts motivate vertical detail on demand and horizontal lane paging independently. The two recordings cannot demonstrate interacting traces; use the lock fixture for that.

## 7. Delivery and review gates

Each increment should be independently reviewable. The first implementation is a narrow experiment, not the whole roadmap.

| Order | Deliverable | Gate before proceeding |
| --- | --- | --- |
| 1 | Specify occurrence, membership and expansion queries against the real recording and a hand-worked two-trace fixture. | Reconcile 799/800/8, repeated roles, same-caption identities, untraced records and the distinction between direct and ancestor context. |
| 2 | Sketch the same burst at fit, intermediate and reading scales. Compare the time rail with the reading lens. | Pick a density treatment that preserves alignment, reveals ties and keeps the selected time stable. |
| 3 | Prototype one chronological log lane with bounded window queries, structured sentences, inspector and Back. | Complete A without a deep link or loading the graph. Existing views and exports remain usable. |
| 4 | Add grouping by trace and declared role, filtering, highlight, trace expansion and visible top-K. | Complete C and D using recorded context; verify counts against exact underlying records, including off-page members. |
| 5 | Add qualified positional entity arguments through the SDK, native indexing and rendering. | Repeat D using an explicit lock argument and an implicit waiter. Verify identical identity and navigation, correct declaration checking and older recording compatibility. |
| 6 | Add named multi-recording inputs and lane-relative rulers. | Complete B, including colliding physical partitions, independent local identities, sparse lanes and stable origins after filtering. |
| 7 | Evaluate independent scales, statement anchors, optional summaries and whether to retire any older view. | Adopt each only when a concrete investigation is better than with the simpler controls. |

**First prototype stops after 3.** Before writing it, review the lock walkthrough and the density sketches. Use the existing native browser fixtures for CI coverage: exact references, repeated role occurrences, malformed or missing targets, incomplete intervals, tied timestamps, empty windows, paging boundaries and equality of exact versus aggregated counts. Check small and spill-limited recordings. Review keyboard access, rapid zoom, resize and saved-state recovery using a strictly headless browser. Leave execution of tests and benchmarks to CI.

### Gate 1: native query contract

The [reader](crates/sprintr-otap/src/browser/queries/canvas.rs) exposes two GET requests on the existing `sprintr-serve` loopback address. URL-encode addresses, including the leading `#`.

* `/api/canvas/occurrences?address=...` lists one record's [associations](crates/sprintr-otap/src/browser/canvas_entities.sql) and scalar values. `source`, `field`, `role` and `slot_owner` preserve where each came from. `entity_key` and optional execution `scope` identify the entity; `origin` locates the publication. A missing reference keeps its exact `target` with `resolved=false`. Advance `offset` by the number of rows received while `more` is true.
* `/api/canvas/records?target=...&mode=...` accepts a qualified record or definition target. `matched` and `displayed` count distinct addresses before paging. Each row reports whether it matched, whether it defined the subject, and how many direct occurrences it carries (`uses`). For the next page, pass the last row's `time_ns` and `address` as `after_time` and `after_address`.

| Mode | Seed | Display |
| --- | --- | --- |
| `highlight` | Current predicates | All seed records, with publication and use marks |
| `uses` | Direct mentions, optionally restricted to `role` | Seed records |
| `virtual` | Direct mentions or definitions | Seed records |
| `expand` | Same as `uses`, retaining `role` and other predicates | Participating traces plus untraced seed records |
| `interacting` | Fresh direct mentions in any role | Participating traces plus untraced seed records |

`scope_guid`, `scope_trace` and the half-open absolute nanosecond range `[from_ns,to_ns)` restrict discovery and display together. Other predicates use Timeline's execution-qualified `statement`, `attr` or statement-local `slot`, and optional typed `val`. `interacting` requires clearing these predicates explicitly. A definition outside the search scope can still resolve a target inside it.

For the append case, take `target` from a `watertown.io.target` occurrence for `2.parquet`. Compare `mode=uses&role=watertown.io.target` (799), `mode=virtual` (800) and `mode=uses&role=watertown.io.target&attr=watertown.io.bytes_read` (8). The [native fixtures](crates/sprintr-otap/src/browser/queries/canvas/tests.rs) reproduce those populations with tied timestamps and exercise the two-request walkthrough with real span endpoints. The original Watertown recording remains an external review input.

### Gate 3: one-lane native prototype

Open a [native recording](README.md#browse-a-recording-larger-than-the-query-memory-budget) in **Log**. Start with the untraced startup event. Step to a sample, inspect the colored argument, follow its request reference, and use Back. On a span recording, **Inspect** shows the active operation and its recorded parents, with attributes grouped by owner. Open **Stack** and return to the selected event. **Fit** shows the selection across time; drill into a nonempty bin by count or **Zoom**.

`/api/canvas/window` accepts the existing Timeline predicates, optional qualified `focus` and half-open `[from_ns,to_ns)` range. Reading returns up to 32 records around the selected address, including ordered formatting runs, associations and backlinks. `previous_ns` supplies the first delta even when the previous event lies outside the requested range. `previous` and `next` address the adjacent off-page records. `bins=1..128` requests an integer-nanosecond overview instead; counts precede paging. `/api/canvas/scope` follows up to 32 recorded parent links for one trace and span. Stacks and extended field previews load on demand.

### Gate 4: comparing traces and roles

Use the [native browser walkthrough](README.md#browse-a-recording-larger-than-the-query-memory-budget) with `recording --locks`. The demo records the lock in context, the active request as a span and the release as an explicit record argument. From the waiter's `recording.contested` association compare the role filter (1 record), expansion of that filter (5), virtual log (6), and interacting traces (5 seed records, 12 displayed including span endpoints).

The window query shares Gate 1 selection semantics. `subject` names the exact seed target, `mode` and `role` choose the matching rule, and `highlight` independently marks an entity without changing the population. `scope_guid` and `scope_trace` apply to discovery and surrounding work together. The camera's `from_ns` and `to_ns` restrict visibility after expansion.

`group=trace` and `group=role&by=NAME` return up to three lanes ordered by first occurrence and identity. `lane_search`, `lane_offset` and `pin` control the horizontal page. `Missing` and `No trace` are explicit lanes. The server computes each placement's previous timestamp across the complete lane before paging. `summary=true` ranks up to eight statements and eight directly used application entities by distinct records in the visible lanes and time range. Use `summary_lane` for one visible lane and `builtins=true` to include native spans and record references. Definition counts are separate.

### Gate 5: published entities in sentences

The `--locks` example prints the lock in `waiting for {}` with `contested = &shared`. Request B is implicit in the active span. The same event carries `recording.contested` in context. Select either occurrence to inspect the same definition, filter by role, open the virtual log or find interacting traces. Highlight marks both occurrences; the counts from Gate 4 stay the same.

On the next acquisition, `acquired {} after {}` has two different reference targets. The lock argument opens the entity actions. The release argument navigates directly to the predecessor record. The reader also accepts earlier context-only observations and unbound qualified record arguments.

### Gate 6: named recordings and lane-relative time

Use `sprintr-serve --input cold=DIR_A --input append=DIR_B`. The original `sprintr-serve DIR` still opens one recording. Input labels identify sources, while physical partitions are qualified by input before joining logs, attributes, resources and scopes. Execution GUIDs continue to qualify local identities, statement numbers and module maps. Duplicate logical addresses and incompatible declarations are errors.

`group=source` includes sources with zero matches. `scope_source` restricts the inputs before matching. `relative=true` uses the first timestamp in each source, trace or role lane in that scope as zero. `time_ns` retains the absolute timestamp. `clock_ns` orders the displayed rows and defines the units of the half-open window and overview bins: absolute nanoseconds in shared mode and elapsed nanoseconds in relative mode. Switching clocks refits the window around the selected address.

One record can occur at different elapsed offsets in different role lanes. The `focus_ns` coordinate distinguishes those placements during paging. The visible record count and rankings count the address once. `highlight_attr` marks occurrences of the same declared attribute across executions even when its values differ.

### Gate 7: evaluation and optional measures

The four investigations give one concrete reason to add a control: in [C](#c-explain-repeated-reads), the frequency of a return statement tells us how often it ran, while the sum of `bytes_read` tells us how much it returned.

| Choice | Decision | Reason |
| --- | --- | --- |
| Independent lane scales | Defer | The shared clock lets the reader compare A's work with B's wait in [D](#d-explain-contention-across-traces). Lane-relative time already removes the gap between the two executions in [B](#b-compare-cold-and-append). |
| Statement anchors | Defer | Highlighting the rollup decision preserves the work leading up to it. Revisit alignment if differing startup work hides the comparison. An anchor would need an explicit occurrence per lane, including a choice for missing or repeated statements. |
| Optional summaries | Add **Measure** for declared integer arguments | The reader can total returned bytes in one lane or across visible records, including off-page observations, without leaving the investigation. |
| Retiring older views | Merge Timeline and Canvas into **Log** | One lane already provides the chronological reading order. Frequency ranks individual values, the waterfall compares span durations, and the entity graph plots object byte ranges. |

**Walkthrough.** Group by `watertown.io.target`, select a byte count in the `2.parquet` lane, and choose **Measure watertown.io.bytes_read in this lane**. The expected result for the append case is 8 values on 8 records totaling 2,023 bytes. The 799 direct uses and 800 virtual-log members answer different questions. A metadata-only record contributes no sample. The native fixture reproduces the counts and total with illustrative values.

`summary=true&measure=NAME` adds `summary.numeric` to the window response. It uses the same distinct addresses as Top, including `summary_lane` and the current time window. Each declared numeric slot contributes once. Two slots on one record count as two values on one record; additional placements of that record add nothing. Counts, sum, minimum and maximum travel as exact decimal strings. An empty sample set has zero counts and no numeric result.
