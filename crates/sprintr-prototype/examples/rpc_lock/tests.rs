// SPDX-License-Identifier: Apache-2.0

use super::*;
use sprintr_prototype::{Argument, Logger, Message, Renderer, TracePropagation};
use std::{collections::BTreeMap, thread};
use wire::Headers;

/// The overflow happens under the lock but is reported after releasing it.
#[test]
fn only_the_failed_handler_links_to_the_overflow() -> io::Result<()> {
    let identity = lock.within(&server.named("west")).named("counter");
    let counter = InstrumentedMutex::new(identity, u64::MAX - 1);
    let mut logger = Logger::new(Vec::new());
    logger.start()?;
    let failure = logger.with_default(|| {
        assert_eq!(
            handle(Request::increment("Ada"), &counter).unwrap(),
            u64::MAX
        );
        let error = handle(Request::increment("Grace"), &counter).unwrap_err();
        assert_eq!(*counter.try_lock().unwrap(), u64::MAX);
        error.reference().unwrap()
    });

    let mut reader = Renderer::default();
    let mut outcomes = Vec::new();
    let mut handler = None;
    let mut exceptions = Vec::new();
    for event in serde_json::Deserializer::from_slice(&logger.into_inner()).into_iter::<Message>() {
        let event = event?;
        let body = reader.render_body(&event).unwrap();
        if body == "server: increment Grace" {
            handler = event.address().unwrap();
        }
        if event.defs.keys().any(|key| key.starts_with("exception:")) {
            exceptions.push(event.address().unwrap().unwrap());
            assert_eq!(body, format!("counter overflow at {}", u64::MAX));
            assert_eq!(
                event.span_links().unwrap().unwrap().current.address,
                handler.unwrap()
            );
            assert_eq!(
                event.context["server.held"].entity,
                r#"server.lock:[["west"],["counter"]]"#
            );
        }
        let statement = reader.statement(event.attrs["log.statement"]).unwrap();
        if statement.attrs.get("log.kind").map(String::as_str) == Some("SPAN_END") {
            let [Argument::String(status)] = event.args.as_slice() else {
                panic!("expected a result on the end record");
            };
            assert!(!event.context.contains_key("server.held"));
            let link = event
                .context
                .get("span.outcome.error")
                .map(|r| r.entity.clone());
            outcomes.push((status.to_owned(), link));
        }
    }
    assert_eq!(
        outcomes,
        [
            ("ok".into(), None),
            ("err".into(), Some(failure.to_string()))
        ]
    );
    assert_eq!(exceptions, [failure.origin()]);
    Ok(())
}

/// Scenario: only the request headers travel from a client to a fresh worker.
/// Guarantees: replay resolves the exact parent and trace, including flags
/// and tracestate; a client-side lock role never enters the server.
#[test]
fn headers_continue_the_client_root() -> io::Result<()> {
    let mut logger = Logger::new(Vec::new());
    logger.start()?;
    let state = TracePropagation {
        flags: 1,
        tracestate: Some("demo=first,other=second".parse().unwrap()),
    };
    let mut client = logger.with_default(|| span!("client"));
    logger.with_default(|| client.set_propagation(state.clone()));
    let local = InstrumentedMutex::new(lock.within(&server.named("client")).named("local"), ());
    let mut headers = Headers::new();
    logger.with_default(|| {
        client.in_scope(|| {
            let _held = local.lock().unwrap();
            inject(&Context::current(), &mut headers);
        })
    });
    let worker = thread::spawn(move || {
        assert!(!Context::has_current_span());
        let mut logger = Logger::new(Vec::new());
        logger.start().unwrap();
        logger.with_default(|| {
            let _parent = extract(&headers).enter();
            let child = span!("server");
            assert_eq!(child.context().propagation(), &state);
            assert!(child.context().get(&held).unwrap().is_none());
        });
        assert!(!Context::has_current_span());
        logger.into_inner()
    })
    .join()
    .unwrap();
    logger.with_default(|| client.end());

    let mut reader = Renderer::default();
    let mut starts = Vec::new();
    for bytes in [logger.into_inner(), worker] {
        for event in serde_json::Deserializer::from_slice(&bytes).into_iter::<Message>() {
            let event = event?;
            reader.render(&event).unwrap();
            if let Some(links) = event.span_links().unwrap()
                && Some(links.current.address) == event.address().unwrap()
            {
                starts.push(links);
            }
        }
    }
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[0].parent, None);
    assert_eq!(starts[1].root, starts[0].root);
    assert_eq!(starts[1].parent, Some(starts[0].current));
    assert_ne!(starts[1].current.id, starts[0].current.id);
    Ok(())
}

/// Scenario: two servers each have a lock called "counter".
/// Guarantees: each guard carries its own identity, restoring the caller on drop.
#[test]
fn guard_scopes_follow_the_actual_mutex() -> io::Result<()> {
    let first = InstrumentedMutex::new(lock.within(&server.named("west")).named("counter"), 0);
    let second = InstrumentedMutex::new(lock.within(&server.named("east")).named("counter"), 0);
    let mut logger = Logger::new(Vec::new());
    logger.start()?;
    logger.with_default(|| {
        let mut value = first.lock().unwrap();
        *value += 1;
        info!("first");
        assert!(matches!(
            first.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        ));
        {
            let other = second.try_lock().unwrap();
            assert_eq!(*other, 0);
            info!("second");
        }
        info!("first again");
        drop(value);
        info!("outside");
        assert_eq!(*first.lock().unwrap(), 1);
    });
    let mut reader = Renderer::default();
    let mut roles = BTreeMap::new();
    for event in serde_json::Deserializer::from_slice(&logger.into_inner()).into_iter::<Message>() {
        let event = event?;
        let text = reader.render_body(&event).unwrap();
        roles.insert(text, event.context.get("server.held").cloned());
    }
    assert_eq!(
        roles["first"].as_ref().unwrap().entity,
        r#"server.lock:[["west"],["counter"]]"#
    );
    assert_eq!(
        roles["second"].as_ref().unwrap().entity,
        r#"server.lock:[["east"],["counter"]]"#
    );
    assert_eq!(roles["first"], roles["first again"]);
    assert!(roles["outside"].is_none());
    Ok(())
}

/// Scenario: another thread panics in the critical section.
/// Guarantees: the poisoned guard still protects the data and carries the role.
#[test]
fn recover_a_poisoned_guard() {
    let counter = InstrumentedMutex::new(lock.within(&server.named("west")).named("counter"), 0);
    thread::scope(|scope| {
        let panic = scope.spawn(|| {
            let mut logger = Logger::new(io::sink());
            logger.start().unwrap();
            logger.with_default(|| {
                let mut value = counter.lock().unwrap();
                *value = 42;
                panic!("leave the mutex poisoned");
            });
        });
        assert!(panic.join().is_err());
    });
    assert!(counter.is_poisoned());
    let mut logger = Logger::new(io::sink());
    logger.start().unwrap();
    logger.with_default(|| {
        let Err(error) = counter.lock() else {
            panic!("missing poison error")
        };
        let value = error.into_inner();
        assert_eq!(*value, 42);
        assert!(Context::current().get(&held).unwrap().is_some());
        drop(value);
        assert!(Context::current().get(&held).unwrap().is_none());
    });
}

/// Scenario: tracing is absent or the transport lost the local start address.
/// Guarantees: the handler runs without inventing a parent for the request.
#[test]
fn missing_or_invalid_headers_leave_the_handler_unparented() {
    let mut headers = Headers::new();
    assert!(extract(&headers).unwrap().span().is_none());
    headers.insert("traceparent".into(), format!("00-{:032x}-{:016x}-01", 1, 2));
    assert!(extract(&headers).is_err());
    headers.insert("sprintr-start".into(), "log.thread:3/span.start:0".into());
    headers.insert("traceparent".into(), format!("00-{:032x}-{:016x}-01", 0, 2));
    assert!(extract(&headers).is_err());
    let _parent = extract(&headers).enter();
    assert!(!Context::has_current_span());
}
