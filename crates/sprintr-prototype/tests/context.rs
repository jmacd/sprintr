// SPDX-License-Identifier: Apache-2.0

mod common;

use serde_json::json;
use sprintr_prototype as sprintr;
use sprintr_prototype::prelude::*;
use sprintr_prototype::{
    Context, ContextEntity, EntityContext, Logger, Renderer, attributes, context, entities, info,
    span,
};

entities! {
    /// Application session
    #[anonymous]
    session = "session";
    /// Deployment environment
    #[named(global)]
    environment = "environment" {
        /// Production
        PROD,
    }
}
attributes! {
    /// Current session
    active: entity(session) = "request.session";
    /// Parent session
    parent: entity(session) = "request.parent";
    /// Current environment
    env: entity(environment) = "deployment.env";
    /// Job number in a creation statement
    job_id: u64 = "job.id";
}

fn emit() {
    info!("ready");
}

/// Scenario: a synchronous request returns early from inside an entered span.
/// Guarantees: nested scopes restore the parent, helpers inherit the role, and
/// the application error and each span's single end survive the early exit.
#[test]
fn lexical_guards_follow_rust_control_flow() {
    let mut logger = common::started_logger();
    let published = logger.with_default(|| {
        let login = session
            .publish(std::num::NonZeroU128::MIN, json!({"user":"Ada"}))
            .unwrap();
        let serve = || -> Result<(), &'static str> {
            let _request = span!("request").with(active, &login).enter();
            assert!(Context::has_current_span());
            emit();
            {
                let _role = with!(env = &environment::PROD).enter();
                let _child = span!("child").enter();
                emit();
            }
            emit();
            Err("application error")?;
            unreachable!()
        };
        assert_eq!(serve(), Err("application error"));
        assert!(!Context::has_current_span());
        emit();
        login
    });
    let events = common::records(&logger.into_inner());
    let [
        _,
        request,
        before,
        child,
        inside,
        child_end,
        after,
        end,
        outside,
    ] = events.as_slice()
    else {
        panic!("unexpected events: {events:?}");
    };
    assert!(request.context.is_empty() && end.context.is_empty());
    let request = request.span_links().unwrap().unwrap().current;
    let child = child.span_links().unwrap().unwrap();
    assert_eq!(child.parent, Some(request));
    for event in [before, inside, after] {
        assert_eq!(
            event.context["request.session"].entity,
            published.to_string()
        );
    }
    assert_eq!(before.context, after.context);
    assert!(!after.context.contains_key("deployment.env"));
    assert_eq!(inside.context["deployment.env"].entity, "environment:PROD");
    for event in [inside, child_end] {
        assert_eq!(event.span_links().unwrap().unwrap().current, child.current);
    }
    for event in [before, after, end] {
        assert_eq!(event.span_links().unwrap().unwrap().current, request);
    }
    assert!(outside.context.is_empty() && outside.span_links().unwrap().is_none());
}

/// Scenario: a callback overrides a guard and nested guards leave out of order.
/// Guarantees: callbacks isolate guards; unwinding restores the live caller only.
#[test]
fn guards_restore_only_live_scopes() {
    let login = session.new(json!({})).unwrap();
    let outer = with!(active = &login).enter();
    let override_scope = Context::root().enter();
    drop(outer);
    drop(override_scope);
    assert!(Context::current().get(&active).unwrap().is_none());
    let _request = with!(active = &login).enter();
    let unwind = std::panic::catch_unwind(|| {
        Context::root().in_scope(|| {
            assert!(Context::current().get(&active).unwrap().is_none());
            let _local = with!(env = &environment::PROD).enter();
            assert!(Context::current().get(&env).unwrap().is_some());
            panic!("leave nested scopes");
        });
    });
    assert!(unwind.is_err());
    assert!(Context::current().get(&active).unwrap().is_some());
    assert!(Context::current().get(&env).unwrap().is_none());
}

/// Scenario: an instrumented request yields, a sibling runs, then the first is cancelled.
/// Guarantees: bindings follow polls and cleanup, never the idle worker.
#[test]
fn fluent_async_roles_are_poll_local() {
    use std::task::{Context as TaskContext, Waker};
    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            info!("cancelled");
        }
    }
    let mut logger = common::started_logger();
    logger.with_default(|| {
        let caller = session.new(json!({"user":"caller"})).unwrap();
        let worker = session.new(json!({"user":"worker"})).unwrap();
        let _caller = with!(active = &caller).enter();
        let work = async {
            let _cleanup = Cleanup;
            emit();
            std::future::pending::<()>().await;
        };
        let mut task = Box::pin(work.instrument(span!("worker").with(active, &worker)));
        fn needs_send(_: &impl Send) {}
        needs_send(&task);
        let mut cx = TaskContext::from_waker(Waker::noop());
        assert!(task.as_mut().poll(&mut cx).is_pending());
        emit();
        let mut sibling = std::pin::pin!(with!(env = &environment::PROD).scope(async { emit() }));
        assert!(sibling.as_mut().poll(&mut cx).is_ready());
        drop(task);
        emit();
    });
    let events = common::records(&logger.into_inner());
    let [start, worker, caller, sibling, cleanup, end, after] = events.as_slice() else {
        panic!("unexpected events: {events:?}");
    };
    assert_ne!(
        worker.context["request.session"],
        caller.context["request.session"]
    );
    assert_eq!(worker.context, cleanup.context);
    assert_eq!(start.context, end.context);
    assert_eq!(start.context, caller.context);
    assert_eq!(caller.context, after.context);
    assert_eq!(
        sibling.context["request.session"],
        caller.context["request.session"]
    );
    assert_eq!(sibling.context["deployment.env"].entity, "environment:PROD");
    assert!(caller.span_links().unwrap().is_none() && sibling.span_links().unwrap().is_none());
    for event in [worker, cleanup, end] {
        assert_eq!(start.span_links().unwrap(), event.span_links().unwrap());
    }
}

/// Scenario: a request captures inherited associations and rebinds its session.
/// Guarantees: both syntaxes isolate changes, emit no setup event and report
/// invalid associations before running the function body.
#[test]
fn prepared_and_declared_associations_share_a_snapshot() {
    #[sprintr::with(binding, active = login)]
    fn serve<'a>(
        binding: &EntityContext,
        login: impl Into<ContextEntity<'a>>,
    ) -> std::io::Result<u32> {
        emit();
        Ok(42)
    }

    let a = session.new(json!({"name":"A"})).unwrap();
    let b = session.new(json!({"name":"B"})).unwrap();
    let outer = active.context(&a).unwrap();
    let ancestor = parent.context(&a).unwrap();
    let snapshot = with!(outer, env = &environment::PROD).unwrap();
    let mut logger = common::started_logger();
    logger.with_default(|| {
        snapshot.in_scope(|| {
            assert_eq!(serve(&ancestor, &b).unwrap(), 42);
            emit();
            assert!(with!(active = &b, env = &a).is_err());
            assert!(serve(&ancestor, &environment::PROD).is_err());
        });
        with!(outer, ancestor).in_scope(emit);
        emit();
    });
    let events = common::records(&logger.into_inner());
    assert_eq!(events.len(), 4);
    let key = &events[1].context["request.session"].entity;
    assert_eq!(&events[0].context["request.parent"].entity, key);
    assert_ne!(&events[0].context["request.session"].entity, key);
    assert_eq!(
        events[0].context["deployment.env"],
        events[1].context["deployment.env"]
    );
    assert!(!events[1].context.contains_key("request.parent"));
    assert_eq!(events[2].context.len(), 2);
    assert!(events[3].context.is_empty());
}

/// Scenario: sibling futures are polled in turn; the first completes while
/// the second is suspended, then the second is cancelled.
/// Guarantees: polls and cleanup see only their own session and the caller's
/// context is restored between polls, without an executor.
#[test]
fn interleaved_scopes_are_future_local() {
    use std::task::{Context as TaskContext, Poll, Waker};

    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            emit();
        }
    }
    async fn work() {
        let _cleanup = Cleanup;
        let mut first = true;
        std::future::poll_fn(|_| {
            emit();
            if std::mem::take(&mut first) {
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        })
        .await;
    }
    #[sprintr::with(binding)]
    async fn request(binding: &EntityContext) {
        work().await;
    }

    let alice = active
        .context(&session.new(json!({"name":"Alice"})).unwrap())
        .unwrap();
    let bob = active
        .context(&session.new(json!({"name":"Bob"})).unwrap())
        .unwrap();
    let mut logger = common::started_logger();
    logger.with_default(|| {
        let mut cx = TaskContext::from_waker(Waker::noop());
        let mut a = Box::pin(request(&alice));
        let mut b = Box::pin(with!(bob).scope(work()));
        assert!(a.as_mut().poll(&mut cx).is_pending());
        emit();
        assert!(b.as_mut().poll(&mut cx).is_pending());
        assert!(a.as_mut().poll(&mut cx).is_ready());
        emit();
        drop(b);
        emit();
    });
    let events = common::records(&logger.into_inner());
    assert_eq!(events.len(), 8);
    assert_ne!(
        events[0].context["request.session"],
        events[2].context["request.session"]
    );
    assert_eq!(events[0].context, events[3].context);
    assert_eq!(events[0].context, events[4].context);
    assert_eq!(events[2].context, events[6].context);
    assert!([1, 5, 7].iter().all(|&i| events[i].context.is_empty()));
}

#[test]
fn snapshot_replaces_worker_roles_during_poll_and_cancellation() {
    use sprintr_prototype::Instrument;
    use std::task::{Context as TaskContext, Waker};

    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            emit();
        }
    }
    let mut logger = common::started_logger();
    logger.with_default(|| {
        let input = session.new(json!({"name": "input"})).unwrap();
        let snapshot = active.context(&input).unwrap().in_scope(Context::current);
        let work = async {
            let _cleanup = Cleanup;
            emit();
            std::future::pending::<()>().await;
        };
        env.context(&environment::PROD).unwrap().in_scope(|| {
            let mut future = Box::pin(work.instrument(snapshot));
            let mut cx = TaskContext::from_waker(Waker::noop());
            assert!(future.as_mut().poll(&mut cx).is_pending());
            emit();
            drop(future);
            emit();
        });
    });
    let events = common::records(&logger.into_inner());
    assert_eq!(events.len(), 4);
    assert_eq!(events[0].context, events[2].context);
    assert_eq!(events[1].context, events[3].context);
    assert!(events[0].context.contains_key("request.session"));
    assert!(!events[0].context.contains_key("deployment.env"));
    assert!(events[1].context.contains_key("deployment.env"));
    assert!(!events[1].context.contains_key("request.session"));
}

/// Scenario: one creation callsite is used both in a role scope and in an
/// already-addressed context. Guarantees: each result inherits the bindings
/// but gets its own origin; activation only changes the current bag.
#[test]
fn context_origins_are_accepted_start_records() {
    fn create(id: u32) -> Context {
        context!("new job {:04x}", job_id = id)
    }

    let mut logger = common::started_logger();
    let role = env.context(&environment::PROD).unwrap();
    let (outer, child) = logger.with_default(|| role.in_scope(|| {
        let outer = create(42);
        assert!(Context::current().origin().is_none());
        let child = outer.in_scope(|| {
            let child = create(43);
            assert_eq!(Context::current().origin(), outer.origin());
            child
        });
        for ctx in [&outer, &child] {
            ctx.in_scope(|| {
                assert_eq!(Context::current().origin(), ctx.origin());
                assert!(matches!(Context::current().get(&env).unwrap(), Some(ContextEntity::Named(n)) if std::ptr::eq(n, &environment::PROD)));
            });
        }
        (outer, child)
    }));

    let bytes = logger.into_inner();
    let events = common::records(&bytes);
    assert_eq!(events.len(), 2);
    let mut reader = Renderer::default();
    let mut text = String::new();
    for event in common::lines(&bytes) {
        text = reader.render(&event).unwrap();
    }
    assert!(text.contains("new job 002b"));
    let statement = events[0].attrs["log.statement"];
    assert_eq!(events[1].attrs["log.statement"], statement);
    let template = reader.statement(statement).unwrap();
    assert_eq!(template.attrs["log.kind"], "CONTEXT_START");
    assert_eq!(template.refs[0]["job.id"].argument, 0);
    assert!(events[0].defs.contains_key("log.kind:CONTEXT_START"));
    assert!(events[1].defs.is_empty());
    for (ctx, event) in [(&outer, &events[0]), (&child, &events[1])] {
        let origin = ctx.origin().unwrap();
        assert_eq!(Some(origin), event.address().unwrap());
        assert_eq!(origin.thread(), event.attrs["log.thread"]);
        assert_eq!(origin.sequence(), event.attrs["log.record"]);
        assert_eq!(event.context["deployment.env"].entity, "environment:PROD");
    }
    assert_ne!(outer.origin(), child.origin());
}

/// Scenario: startup and a parent start succeed, then the sink rejects the
/// child's first record. Guarantees: no synthetic or inherited origin on
/// failure, and the next accepted start publishes its definitions normally.
#[test]
fn rejected_context_start_keeps_bindings_but_not_parent_origin() {
    fn child() -> Context {
        context!("child")
    }
    let mut logger = Logger::new(common::FailNth::new(3));
    logger.start().unwrap();
    let (outer, accepted) = logger.with_default(|| {
        let outer = env
            .context(&environment::PROD)
            .unwrap()
            .in_scope(|| context!("parent"));
        let accepted = outer.in_scope(|| {
            let rejected = child();
            assert!(rejected.origin().is_none());
            assert!(rejected.get(&env).unwrap().is_some());
            child()
        });
        (outer, accepted)
    });
    let sink = logger.into_inner();
    let events = common::records(&sink.output);
    assert_eq!(events.len(), 2);
    assert_eq!(
        outer.origin().unwrap(),
        events[0].address().unwrap().unwrap()
    );
    assert_eq!(
        accepted.origin().unwrap(),
        events[1].address().unwrap().unwrap()
    );
    assert_eq!(common::template(&events[1]).msg, "child");
    assert!(common::replayed(&sink.output).contains("child\nlog.kind = CONTEXT_START"));
}

/// Scenario: a work item outlives its creating scope and its original handle.
/// Guarantees: edits to the detached bag are isolated; full replacement and
/// unwind restore context without replacing the logger or resetting its sequence.
#[test]
fn stored_context_owns_an_independently_editable_snapshot() {
    struct Work {
        context: Context,
    }
    let mut logger = common::started_logger();
    let work = logger.with_default(|| {
        let a = session.new(json!({"name":"A"})).unwrap();
        active.context(&a).unwrap().in_scope(|| {
            env.context(&environment::PROD).unwrap().in_scope(|| {
                emit();
                let mut detached = Context::current();
                assert!(matches!(detached.get(&env).unwrap(), Some(ContextEntity::Named(n)) if std::ptr::eq(n, &environment::PROD)));
                let b = session.new(json!({"name":"B"})).unwrap();
                detached.insert(active.context(&b).unwrap());
                assert!(detached.remove(&env).unwrap());
                assert!(!detached.remove(&parent).unwrap());
                emit(); // still A and PROD
                Work { context: detached }
            })
        })
    });
    logger.with_default(|| {
        emit(); // no scope
        work.context.in_scope(|| {
            assert!(matches!(
                Context::current().get(&active).unwrap(),
                Some(ContextEntity::Handle(_))
            ));
            emit(); // B, after b and its creator's scope have gone away
            let unwound = std::panic::catch_unwind(|| {
                Context::root().in_scope(|| {
                    emit();
                    panic!("leave the empty root");
                })
            });
            assert!(unwound.is_err());
            emit(); // B restored
        });
        emit(); // no scope
    });
    let bytes = logger.into_inner();
    let events = common::records(&bytes);
    assert_eq!(events.len(), 7);
    let a = &events[0].context["request.session"].entity;
    let b = &events[3].context["request.session"].entity;
    assert_ne!(a, b);
    assert_eq!(events[0].context.len(), 2);
    assert_eq!(events[0].context, events[1].context);
    assert_eq!(events[3].context.len(), 1);
    assert_eq!(events[3].context, events[5].context);
    assert!(events[3].defs.contains_key(b));
    for i in [2, 4, 6] {
        assert!(events[i].context.is_empty());
    }
    assert!(
        events
            .windows(2)
            .all(|pair| pair[0].attrs["log.record"] + 1 == pair[1].attrs["log.record"])
    );
    assert_eq!(common::replayed(&bytes).matches("ready\n").count(), 7);
}

/// Scenario: one callsite runs in nested scopes and across logger and thread boundaries.
/// Guarantees: context lives on the event, composes by role, and is restored on unwind.
#[test]
fn scoped_associations_follow_the_thread_not_the_logger_or_statement() {
    let a = session.new(json!({"name":"A"})).unwrap();
    let b = session.new(json!({"name":"B"})).unwrap();
    let outer = active.context(&a).unwrap();
    let inner = active.context(&b).unwrap();
    let ancestor = parent.context(&a).unwrap();
    let production = env.context(&environment::PROD).unwrap();
    assert!(active.context(&environment::PROD).is_err());
    assert!(env.context(&a).is_err());

    let mut logger = common::started_logger();
    let mut other = common::started_logger();
    let child = logger.with_default(|| {
        emit();
        let child = outer.in_scope(|| {
            production.in_scope(emit);
            let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                inner.in_scope(|| {
                    ancestor.in_scope(|| {
                        emit();
                        panic!("leave the scopes");
                    })
                });
            }));
            assert!(unwind.is_err());
            emit();
            other.with_default(emit);
            std::thread::spawn(|| {
                let mut logger = common::started_logger();
                logger.with_default(emit);
                logger.into_inner()
            })
            .join()
            .unwrap()
        });
        emit();
        child
    });
    let bytes = logger.into_inner();
    let events = common::records(&bytes);
    assert_eq!(events.len(), 5);
    assert!(events[0].context.is_empty() && events[4].context.is_empty());
    let a_key = &events[1].context["request.session"].entity;
    let b_key = &events[2].context["request.session"].entity;
    assert_ne!(a_key, b_key);
    assert!(events[1].defs.contains_key(a_key) && events[2].defs.contains_key(b_key));
    assert_eq!(&events[2].context["request.parent"].entity, a_key);
    assert!(!events[2].context.contains_key("deployment.env"));
    assert_eq!(events[3].context.len(), 1);
    assert_eq!(&events[3].context["request.session"].entity, a_key);
    assert!(events[3].defs.is_empty());
    assert!(events.iter().all(
        |e| e.attrs["log.statement"] == events[0].attrs["log.statement"]
            && e.args.is_empty()
            && e.refs.is_empty()
    ));
    assert_eq!(
        serde_json::to_value(&common::template(&events[0]).attrs).unwrap(),
        json!({"log.level":"INFO"})
    );
    let wire = serde_json::to_value(&events[1]).unwrap();
    assert_eq!(wire["attrs"]["request.session"], json!({"$ref":a_key}));
    assert_eq!(
        wire["attrs"]["deployment.env"],
        json!({"$ref":"environment:PROD"})
    );
    assert_eq!(
        wire["defs"]["environment:PROD"],
        json!({"desc":"Production"})
    );
    assert!(common::replayed(&bytes).contains(&format!(
        "log.level = INFO, deployment.env = environment:PROD, request.session = {a_key}"
    )));
    assert!(
        common::records(&other.into_inner())[0]
            .defs
            .contains_key(a_key)
    );
    assert!(common::records(&child)[0].context.is_empty());
}

/// Scenario: a context-only first use is rejected by the output.
/// Guarantees: the next event introduces all required definitions and replay can resolve them.
#[test]
fn failed_first_use_does_not_consume_context_definitions() {
    let login = session.new(json!({"account":"Ada"})).unwrap();
    let binding = active.context(&login).unwrap();
    let mut logger = Logger::new(common::FailNth::new(2));
    logger.start().unwrap();
    binding.in_scope(|| {
        logger.with_default(|| {
            emit();
            emit();
            emit();
        })
    });
    let bytes = logger.into_inner().output;
    let events = common::records(&bytes);
    assert_eq!(events.len(), 2);
    let key = &events[0].context["request.session"].entity;
    assert!(events[0].defs.contains_key(key));
    assert!(events[0].defs.contains_key("log.relation:request.session"));
    assert!(events[1].defs.is_empty());
    assert_eq!(
        common::replayed(&bytes)
            .matches(&format!("request.session = {key}"))
            .count(),
        2
    );
}
