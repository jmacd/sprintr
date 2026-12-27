// SPDX-License-Identifier: Apache-2.0

mod common;

use sprintr_prototype::{
    Argument, Context, Instrument, Logger, Operation, Reason, Renderer, attributes, entities, info,
    operation, reason, span, span_result,
};

attributes! {
    /// Partition processed by this operation
    partition: u64 = "work.partition";
}

#[test]
fn custom_ends_consume_the_owner_and_keep_measurements_off_the_diagnostic() {
    use sprintr_prototype::{instruments, span_end};
    instruments! {
        /// Output rows for this partition
        rows: counter<u64> = "work.rows", unit = "{row}";
    }
    let mut logger = common::started_logger();
    logger.with_default(|| {
        let owner = span!("read"; partition = 3u64).into_owner();
        span_end!(owner, "returned {} rows", rows = 8; partition = 3u64);
        let guard = span!("write").enter();
        let failure = reason!("failed on {}", partition = 4u64; rows = 3);
        let result = span_end!(guard, result = Err::<(), _>(failure.clone()); rows = 0);
        assert_eq!(result.unwrap_err().reference(), failure.reference());
        assert!(!Context::has_current_span());
        let read = span!("second read");
        let result = span_end!(read, result = Ok::<_, Reason>(42); rows = 9);
        assert_eq!(result.unwrap(), 42);
    });
    let events = common::lines(&logger.into_inner());
    let mut reader = Renderer::default();
    let bodies: Vec<_> = events
        .iter()
        .map(|e| reader.render_body(e).unwrap())
        .collect();
    assert_eq!(
        bodies[1..],
        [
            "read",
            "returned 8 rows",
            "write",
            "failed on 4",
            "failed on 4",
            "second read",
            "span ended: ok",
        ]
    );
    assert_eq!(
        events[5].args,
        [Argument::String("err".into()), Argument::Unsigned(0)]
    );
    assert_eq!(
        events[5].span_links().unwrap(),
        events[4].span_links().unwrap()
    );
    assert!(events[5].context.contains_key("span.outcome.error"));
}

#[test]
fn children_and_transferred_owners_use_snapshots_not_a_live_registry() {
    use sprintr_prototype::{Definition, TracePropagation};
    let updated = TracePropagation {
        flags: 0x81,
        tracestate: Some("vendor=abc,ot=th:0".parse().unwrap()),
    };
    let mut logger = common::started_logger();
    logger.with_default(|| {
        let mut parent = span!("parent");
        let previous = parent.context().clone();
        let first = parent.in_scope(|| span!("first"));
        parent.set_propagation(updated.clone());
        let second = parent.in_scope(|| span!("second"));
        assert_eq!(previous.propagation(), &TracePropagation::default());
        assert_eq!(first.context().propagation(), previous.propagation());
        assert_eq!(second.context().propagation(), &updated);
        assert_eq!(first.parent_span_id(), parent.span_id());
        assert_eq!(second.parent_span_id(), parent.span_id());
        let transfer = second.into_owner();
        transfer.in_scope(|| assert_eq!(Context::current().propagation(), &updated));
        parent.set_propagation(TracePropagation::default());
        transfer.in_scope(|| assert_eq!(Context::current().propagation(), &updated));
    });
    let lines = common::lines(&logger.into_inner());
    let mut reader = Renderer::default();
    let mut created = Vec::new();
    for event in &lines {
        reader.render(event).unwrap();
        for (k, def) in &event.defs {
            if k.starts_with("span:")
                && let Definition::Entity(v) = def
            {
                created.push(v);
            }
        }
    }
    assert_eq!(created.len(), 3);
    assert!(!created[0].contains_key("parent.span_id"));
    assert!(!created[1].contains_key("tracestate"));
    assert_eq!(created[1]["parent.span_id"], created[2]["parent.span_id"]);
    assert_eq!(created[2]["trace.flags"], "81");
    assert_eq!(created[2]["tracestate"], "vendor=abc,ot=th:0");
}

/// Scenario: a root is re-entered, a child ends explicitly, and its reference
/// is logged after both owners have gone. Guarantees: one end per start;
/// entering, exiting and retaining a reference do not change parentage.
#[test]
fn owner_lifetime_is_separate_from_activation_and_references() {
    let mut logger = common::started_logger();
    logger.with_default(|| {
        let root = span!("process {}", partition = 3u32);
        assert!(Context::current().span().is_none());
        root.in_scope(|| info!("first entry"));
        let child = root.in_scope(|| span!("read batch"));
        let holder = child.reference().unwrap();
        let snapshot = child.context().clone();
        child.in_scope(|| info!("reading"));
        child.end();
        root.in_scope(|| info!("second entry"));
        drop(root);
        assert_eq!(snapshot.span().unwrap().start(), holder.start());
        info!("completed {holder}");
    });

    let bytes = logger.into_inner();
    let events = common::records(&bytes);
    assert_eq!(events.len(), 8);
    let root = events[0].span_links().unwrap().unwrap();
    let child = events[2].span_links().unwrap().unwrap();
    assert_eq!(root.current.address, events[0].address().unwrap().unwrap());
    assert_eq!(root.root.address, root.current.address);
    assert!(root.parent.is_none());
    assert_eq!(child.parent, Some(root.current));
    assert_eq!(child.root, root.root);
    for (i, start) in [(1, root), (3, child), (4, child), (5, root), (6, root)] {
        let membership = events[i].span_links().unwrap().unwrap();
        assert_eq!(
            (membership.current, membership.root, membership.parent),
            (start.current, start.root, None)
        );
    }
    let mut reader = Renderer::default();
    let lines = common::lines(&bytes);
    let texts: Vec<_> = lines.iter().map(|e| reader.render(e).unwrap()).collect();
    assert!(texts[1].contains("process 3\nlog.kind = SPAN_START, work.partition = 3"));
    assert_eq!(reader.span_start(child.current.address), Some(child));
    assert_eq!(
        reader
            .statement(events[4].attrs["log.statement"])
            .unwrap()
            .attrs["log.kind"],
        "SPAN_END"
    );
    assert_eq!(
        events[6].attrs["log.statement"],
        events[4].attrs["log.statement"]
    );
    assert!(events[7].span_links().unwrap().is_none());
    assert_eq!(
        events[7].args,
        [Argument::Reference {
            target: child.current.address.span_start_ref().to_string()
        }]
    );
}

/// Scenario: a different worker receives the single close right and a reference.
/// Guarantees: the destination's baggage and output stay local; the same span
/// starts on the source thread and ends exactly once on the destination thread.
#[test]
fn transfer_owner_uses_destination_baggage() {
    entities! {
        /// Execution site
        #[named(global)]
        site = "site" {
            /// Source
            A,
            /// Destination
            B,
        }
    }
    attributes! {
        /// Where the worker is running
        worker: entity(site) = "worker.site";
    }
    let mut source = common::started_logger();
    let owner = source.with_default(|| {
        worker
            .context(&site::A)
            .unwrap()
            .in_scope(|| span!("handoff").into_owner())
    });
    let observer = owner.reference().unwrap();
    let destination = std::thread::spawn(move || {
        let mut out = common::started_logger();
        out.with_default(|| {
            worker.context(&site::B).unwrap().in_scope(|| {
                owner.in_scope(|| info!("processing"));
                assert_eq!(owner.finish(Ok::<_, Reason>(42)).unwrap(), 42);
                info!("finished {observer}");
            })
        });
        out.into_inner()
    })
    .join()
    .unwrap();

    let source = source.into_inner();
    let starts = common::records(&source);
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0].context["worker.site"].entity, "site:A");
    let start = starts[0].span_links().unwrap().unwrap();
    let dest = common::records(&destination);
    assert_eq!(dest.len(), 3);
    assert!(
        dest.iter()
            .all(|e| e.context["worker.site"].entity == "site:B")
    );
    assert_ne!(dest[1].attrs["log.thread"], start.current.address.thread());
    assert_eq!(dest[0].span_links().unwrap(), Some(start));
    assert_eq!(dest[1].span_links().unwrap(), Some(start));
    assert_eq!(common::template(&dest[1]).attrs["log.kind"], "SPAN_END");
    assert_eq!(dest[1].args, [Argument::String("ok".into())]);
    assert!(dest[2].span_links().unwrap().is_none());

    // Independent outputs can arrive in the opposite order.
    let mut reader = Renderer::default();
    for e in common::lines(&destination) {
        reader.render(&e).unwrap();
    }
    assert!(reader.span_start(start.current.address).is_none());
    for e in common::lines(&source) {
        reader.render(&e).unwrap();
    }
    assert_eq!(reader.span_start(start.current.address), Some(start));
}

/// Scenario: the output rejects a child's start. Guarantees: execution still
/// runs, no parent address is handed out as the child's, and no end is emitted.
#[test]
fn rejected_start_has_no_close_right() {
    let mut logger = Logger::new(common::FailNth::new(3));
    logger.start().unwrap();
    logger.with_default(|| {
        let parent = span!("parent");
        parent.in_scope(|| {
            let rejected = span!("rejected");
            assert!(rejected.reference().is_none());
            rejected.in_scope(|| info!("still running"));
            let failure = rejected
                .finish(Err::<(), _>(reason!("unreported")))
                .unwrap_err();
            assert!(failure.reference().is_none());
        });
    });
    let entries = logger.into_inner();
    assert_eq!(entries.writes, 5);
    let events = common::records(&entries.output);
    assert_eq!(events.len(), 3);
    assert!(events[1].span_links().unwrap().is_none());
    assert_eq!(
        events[2].span_links().unwrap(),
        events[0].span_links().unwrap()
    );
    assert!(common::replayed(&entries.output).contains("span ended\nlog.kind = SPAN_END"));
}

#[test]
fn function_results_close_on_question_mark_return_and_fallthrough() {
    struct Value(u64);

    #[span_result("load {}", partition = number)]
    fn load(number: u64) -> Result<Value, Reason> {
        let index = number
            .checked_sub(1)
            .ok_or_else(|| reason!("zero partition"))?;
        if index == 0 {
            return Ok(Value(42));
        }
        Ok(Value(index))
    }

    let mut logger = common::started_logger();
    let failure = logger.with_default(|| {
        let Err(error) = load(0) else {
            panic!("expected failure")
        };
        assert_eq!(load(1).unwrap().0, 42);
        assert_eq!(load(2).unwrap().0, 1);
        assert!(!Context::has_current_span());
        error.reference().unwrap()
    });
    let lines = common::lines(&logger.into_inner());
    let mut reader = Renderer::default();
    for event in &lines {
        reader.render(event).unwrap();
    }
    let events = &lines[1..];
    // Three start/end pairs and one original failure, no reporting event.
    assert_eq!(events.len(), 7);
    assert_eq!(events[1].address().unwrap(), Some(failure.origin()));
    assert_eq!(
        events[2].context["span.outcome.error"].entity,
        failure.to_string()
    );
    for (start, end, outcome) in [(0, 2, "err"), (3, 4, "ok"), (5, 6, "ok")] {
        let first = &events[start];
        let last = &events[end];
        assert_eq!(first.span_links().unwrap(), last.span_links().unwrap());
        assert_eq!(
            reader.statement(last.attrs["log.statement"]).unwrap().attrs["log.kind"],
            "SPAN_END"
        );
        assert_eq!(last.args, [Argument::String(outcome.into())]);
    }
}

#[test]
fn result_futures_report_ready_after_cleanup_and_leave_cancellation_unspecified() {
    use std::task::{Context as TaskContext, Poll, Waker};

    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            info!("cleanup");
        }
    }

    #[span_result("read {name:s}")]
    async fn read(name: &str) -> Result<(), Reason> {
        let _cleanup = Cleanup;
        std::future::ready(Err(reason!("unavailable"))).await?;
        Ok(())
    }

    let mut logger = common::started_logger();
    logger.with_default(|| {
        let mut cx = TaskContext::from_waker(Waker::noop());
        let mut failed = std::pin::pin!(read("input"));
        let Poll::Ready(Err(error)) = failed.as_mut().poll(&mut cx) else {
            panic!("expected failure");
        };
        assert!(error.reference().is_some());
        assert!(!Context::has_current_span());

        for poll in [false, true] {
            let cleanup = Cleanup;
            let mut work = std::pin::pin!(
                async move {
                    let _cleanup = cleanup;
                    std::future::pending::<Result<(), Reason>>().await
                }
                .instrument_result(span!("cancel"))
            );
            if poll {
                assert!(work.as_mut().poll(&mut cx).is_pending());
                assert!(!Context::has_current_span());
            }
        }
    });
    let mut reader = Renderer::default();
    let lines = common::lines(&logger.into_inner());
    let bodies: Vec<_> = lines
        .iter()
        .map(|event| reader.render_body(event).unwrap())
        .collect();
    let events = &lines[1..];
    assert_eq!(
        bodies[1..],
        [
            "read input",
            "cleanup",
            "unavailable",
            "unavailable",
            "cancel",
            "cleanup",
            "span ended",
            "cancel",
            "cleanup",
            "span ended",
        ]
    );
    for group in [&events[..4], &events[4..7], &events[7..]] {
        let start = group[0].span_links().unwrap().unwrap().current;
        assert!(
            group
                .iter()
                .all(|e| e.span_links().unwrap().unwrap().current == start)
        );
    }
}

/// Scenario: one future finishes and another is cancelled between polls.
/// Guarantees: each poll and inner destructor sees its span, the caller's span
/// is restored across Pending, and both paths emit exactly one end after cleanup.
#[test]
fn async_scope_and_close_are_separate() {
    use std::{
        future::Future,
        pin::Pin,
        task::{Context as TaskContext, Poll, Waker},
    };
    struct Probe(bool);
    impl Future for Probe {
        type Output = ();
        fn poll(mut self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<()> {
            info!("poll");
            if std::mem::replace(&mut self.0, true) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }
    }
    impl Drop for Probe {
        fn drop(&mut self) {
            info!("cleanup");
        }
    }
    let mut logger = common::started_logger();
    logger.with_default(|| {
        let parent = span!("parent");
        let mut cx = TaskContext::from_waker(Waker::noop());
        parent.in_scope(|| {
            for cancel in [false, true] {
                let child = span!("child");
                assert_eq!(child.parent_span_id(), parent.span_id());
                assert_eq!(
                    child.trace().unwrap().trace_id(),
                    parent.trace().unwrap().trace_id()
                );
                let kept = child.reference().unwrap();
                let mut work = Box::pin(Probe(false).instrument(child));
                assert!(work.as_mut().poll(&mut cx).is_pending());
                assert_eq!(
                    Context::current().span().unwrap().span_id(),
                    parent.span_id().unwrap()
                );
                if !cancel {
                    assert!(work.as_mut().poll(&mut cx).is_ready());
                }
                drop(work);
                info!("retained {kept}");
            }
        });
    });
    let mut renderer = Renderer::default();
    let lines = common::lines(&logger.into_inner());
    let mut events = Vec::new();
    for r in &lines {
        let text = renderer.render_body(r).unwrap();
        if let Some(links) = r.span_links().unwrap() {
            events.push((text, links.current));
        }
    }
    let root = events[0].1;
    let a = events[1].1;
    let b = events[7].1;
    let names: Vec<_> = events
        .iter()
        .map(|(name, _)| name.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "parent", "child", "poll", "poll", "cleanup", "span", "retained", "child", "poll",
            "cleanup", "span", "retained", "span"
        ]
    );
    assert_ne!(a, b);
    assert!(events[1..6].iter().all(|(_, link)| *link == a));
    assert!(events[7..11].iter().all(|(_, link)| *link == b));
    assert!([6, 11, 12].iter().all(|&i| events[i].1 == root));
}

/// Scenario: a queued query lends its operation to a cancelled attempt and a retry.
/// Guarantees: cleanup and retry share one span, and only the query closes it.
#[test]
fn stored_operation_outlives_borrowing_futures() {
    use std::task::{Context as TaskContext, Waker};

    struct Query {
        operation: Operation,
    }
    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            info!("cancelled");
        }
    }

    let mut logger = common::started_logger();
    logger.with_default(|| {
        let query = Query {
            operation: operation!(attributes = [partition.bind(3)], "query"),
        };
        info!("scheduling {}", query.operation);
        let mut cx = TaskContext::from_waker(Waker::noop());
        let mut attempt = Box::pin(
            async {
                let _cleanup = Cleanup;
                std::future::pending::<()>().await;
            }
            .instrument(&query.operation),
        );
        assert!(attempt.as_mut().poll(&mut cx).is_pending());
        assert!(Context::current().span().is_none());
        drop(attempt);
        let mut retry = Box::pin(async { info!("retry") }.instrument(&query.operation));
        assert!(retry.as_mut().poll(&mut cx).is_ready());
        drop(retry);
        assert!(Context::current().span().is_none());
        query.operation.in_scope(|| info!("finalizing"));
        query.operation.end();
    });

    let events = common::records(&logger.into_inner());
    assert_eq!(events.len(), 6);
    let start = events[0].span_links().unwrap().unwrap().current;
    assert!(events[1].span_links().unwrap().is_none());
    assert!(matches!(events[1].args[0], Argument::Reference { .. }));
    for event in &events[2..] {
        assert_eq!(event.span_links().unwrap().unwrap().current, start);
    }
    assert_eq!(common::template(&events[5]).attrs["log.kind"], "SPAN_END");
}

/// Scenario: an opt-in logger writes a child start and an observation with
/// caller-supplied carrier IDs. Guarantees: each carrier stays in the trace,
/// only the selected observation gets the supplied IDs, and no transport
/// entity appears in the application schema.
#[test]
fn carrier_metadata_is_record_local() {
    use sprintr_prototype::{OtelEncoding, context, observation_ids};
    let mut logger = Logger::new(Vec::new());
    logger.enable_otel_encoding();
    logger.start().unwrap();
    let (parent, child, supplied) = logger.with_default(|| {
        let parent = span!("parent");
        let child = parent.in_scope(|| span!("child"));
        let supplied =
            OtelEncoding::new(observation_ids(Some(child.trace().unwrap().trace_id())).unwrap());
        child.in_scope(|| context!(otel = &supplied, "receipt"));
        let refs = (
            parent.reference().unwrap(),
            child.reference().unwrap(),
            supplied,
        );
        child.end();
        parent.end();
        refs
    });
    let events = common::records(&logger.into_inner());
    let carriers: Vec<_> = events
        .iter()
        .map(|e| e.otel.as_ref().unwrap().observation)
        .collect();
    assert_eq!(carriers.len(), 5);
    assert_eq!(carriers[0].span_id, parent.span_id());
    assert_eq!(carriers[1].span_id, child.span_id());
    assert_eq!(carriers[2], supplied.observation);
    assert!(carriers.iter().all(|ids| ids.trace_id == parent.trace_id()));
    assert_eq!(
        carriers
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        5
    );
    assert!(events[2].context.is_empty());
}

/// Scenario: a child scope, a parent link, and an ordinary argument all mention
/// span entities. Guarantees: each virtual log contains precisely its direct
/// mentions, including after close, with one membership per record.
#[test]
fn entity_logs_include_definitions_context_and_ordinary_arguments() {
    let mut logger = common::started_logger();
    logger.with_default(|| {
        let parent = span!("parent");
        let child = parent.in_scope(|| span!("child"));
        let handle = child.entity().unwrap().clone();
        child.in_scope(|| info!("inside"));
        drop(child);
        drop(parent);
        info!("outside {handle} and {handle}");
    });
    let events = common::lines(&logger.into_inner());
    let key = |n: usize| {
        events[n]
            .defs
            .keys()
            .find(|k| k.starts_with("span:"))
            .unwrap()
            .clone()
    };
    let parent = key(1);
    let child = key(2);
    let guid = std::num::NonZeroU128::new(1).unwrap();
    let mut reader = Renderer::default();
    let mut seen = Vec::new();
    for event in &events {
        reader.render(event).unwrap();
        seen.push(reader.entity_memberships(guid, event).unwrap());
    }
    let log = |key: &str| {
        seen.iter()
            .enumerate()
            .flat_map(|(i, ms)| ms.iter().filter(move |m| m.key == key).map(move |_| i))
            .collect::<Vec<_>>()
    };
    assert_eq!(log(&parent), [1, 2, 5]); // child start names the parent, but the child's members do not
    assert_eq!(log(&child), [2, 3, 4, 6]);
    let mention = seen[6].iter().find(|m| m.key == child).unwrap();
    assert!(mention.scope.is_none() && !mention.defined);
    assert!(mention.roles.contains("args/0") && mention.roles.contains("args/1"));
    let active = seen[3].iter().find(|m| m.key == child).unwrap();
    let inherited = seen[3]
        .iter()
        .find(|m| m.key.starts_with("trace:"))
        .unwrap();
    assert!(active.direct && !inherited.direct);
    assert_eq!(active.enclosing_key.as_ref(), Some(&inherited.key));
    assert!(
        seen[3]
            .iter()
            .filter(|m| m.key.starts_with("log.relation:") || m.key.starts_with("log.source:"))
            .all(|m| !m.direct)
    );
    let thread = seen[6]
        .iter()
        .find(|m| m.key.starts_with("log.thread:"))
        .unwrap();
    assert_eq!(
        thread.scope.as_deref(),
        Some("00000000000000000000000000000001")
    );
}

/// Scenario: the peer receives just a global reference to the client's call
/// context. Guarantees: the server can render and index it without loading
/// the client stream, publishing a second span definition, or owning a span.
#[test]
fn peer_context_is_the_same_entity_at_its_client_origin() {
    use std::num::NonZeroU128;
    attributes! {
        /// Shared call
        call_context: entity(sprintr_prototype::schema::span) = "rpc.context";
    }
    let client = NonZeroU128::new(1).unwrap();
    let server = NonZeroU128::new(2).unwrap();
    let mut sender = common::started_logger();
    let reference = sender.with_default(|| span!("client call").export(client).unwrap());
    let wire = reference.to_string();
    let received: sprintr_prototype::GlobalEntityRef = wire.parse().unwrap();
    assert_eq!(received, reference);
    assert!(
        wire.replace("%5B", "%5b")
            .parse::<sprintr_prototype::GlobalEntityRef>()
            .is_err()
    );
    let mut receiver = common::started_logger();
    receiver.with_default(|| {
        call_context
            .context(&received)
            .unwrap()
            .in_scope(|| info!("server work"))
    });
    let dest = common::lines(&receiver.into_inner());
    let mut reader = Renderer::default();
    for r in &dest {
        reader.render(r).unwrap();
    }
    let observed = dest.last().unwrap();
    assert_eq!(
        observed.context["rpc.context"].external().unwrap().as_ref(),
        Some(&*reference)
    );
    assert!(!observed.defs.contains_key(&reference.key));
    let uses = reader.entity_memberships(server, observed).unwrap();
    let mention = uses.iter().find(|m| m.key == reference.key).unwrap();
    assert!(!mention.defined && mention.scope.is_none() && mention.roles.contains("rpc.context"));
    assert!(
        mention.direct
            && mention
                .enclosing_key
                .as_ref()
                .is_some_and(|k| k.starts_with("trace:"))
    );
    assert_eq!(
        mention.definition_origins.iter().collect::<Vec<_>>(),
        [&reference.origin.to_string()]
    );
    let origin = common::records(&sender.into_inner()).remove(0);
    assert_eq!(origin.address().unwrap(), Some(reference.origin.record));
    assert!(origin.defs.contains_key(&reference.key));
}

/// Scenario: application code logs the typed trace and span and exports a
/// close owner. Guarantees: ordinary references reuse the eager definitions
/// and the instrumented transferable future remains Send.
#[test]
fn eager_entity_handles_are_loggable() {
    fn send<T: Send>(value: T) -> T {
        value
    }
    let mut logger = common::started_logger();
    logger.with_default(|| {
        let root = span!("root");
        let trace = root.trace().unwrap();
        assert_eq!(
            root.entity().unwrap().identity().within().unwrap().values(),
            trace.entity().identity().values()
        );
        info!("operation {root} in {trace}");
        drop(send(
            std::future::pending::<()>().instrument(root.into_owner()),
        ));
    });
    let events = common::records(&logger.into_inner());
    assert_eq!(events.len(), 3);
    for (i, prefix) in ["span:", "trace:"].iter().enumerate() {
        let key = events[0]
            .defs
            .keys()
            .find(|key| key.starts_with(prefix))
            .unwrap();
        assert!(!events[1].defs.contains_key(key));
        let Argument::Reference { target } = &events[1].args[i] else {
            panic!("expected an entity reference")
        };
        assert_eq!(
            target,
            &format!(
                "{}{}",
                events[0].attrs["log.record"],
                sprintr_message::definition_fragment(key)
            )
        );
    }
}
