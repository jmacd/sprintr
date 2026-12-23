// SPDX-License-Identifier: Apache-2.0

use super::*;
use sprintr_prototype::{Logger, Message, Renderer};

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
    let local = lock.new(BTreeMap::from([("name", "client only")]))?;
    let mut bytes = Vec::new();
    client.in_scope(|| {
        let _held = with!(held = &local).enter();
        inject(&Context::current(), &mut bytes)
    })?;
    let headers = read_headers(&mut bytes.as_slice())?;
    let server = thread::spawn(move || {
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
    for bytes in [logger.into_inner(), server] {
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
