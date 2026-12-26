// SPDX-License-Identifier: Apache-2.0
#![cfg(feature = "otap")]

use sprintr_prototype::{
    attributes, context, entities, info,
    otap::{ConcurrentSink, LogRow, Logger, Scalar, Sink},
    span,
};
use std::{
    io,
    num::NonZeroU128,
    sync::{Mutex, mpsc},
    time::Duration,
};

entities! {
    /// An input published by its owner
    #[anonymous]
    file = "test.file";
}
attributes! {
    /// The file handed to a worker
    input: entity(file) = "test.input";
    /// Result of the operation
    outcome: result = "test.outcome";
}

#[test]
fn outcome_and_cause_link_to_their_exact_exception_definitions() {
    use sprintr_prototype::{GlobalEntityAddress, reason};
    #[derive(Default)]
    struct Rows {
        definitions: Vec<GlobalEntityAddress>,
        links: Vec<(String, GlobalEntityAddress)>,
    }
    impl Sink for &mut Rows {
        fn execution_guid(&self) -> Option<NonZeroU128> {
            Some(NonZeroU128::MIN)
        }
        fn accept(&mut self, row: LogRow<'_>) -> io::Result<()> {
            for (key, _) in row.defs.iter() {
                if key.starts_with("defs.exception:") {
                    self.definitions.push(GlobalEntityAddress {
                        origin: sprintr_prototype::GlobalRecordRef {
                            guid: NonZeroU128::MIN,
                            record: row.address,
                        },
                        key: key.trim_start_matches("defs.").into(),
                    });
                }
            }
            for (key, bytes) in row
                .context
                .iter()
                .chain(row.args.iter().filter_map(|(k, v)| {
                    if let Scalar::Kvlist(bytes) = v {
                        Some((k, bytes))
                    } else {
                        None
                    }
                }))
            {
                let link: sprintr_prototype::ContextRef = serde_cbor::from_slice(bytes).unwrap();
                self.links
                    .push((key.into(), link.external().unwrap().unwrap()));
            }
            Ok(())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut rows = Rows::default();
    let mut logger = Logger::new(&mut rows, 65536usize.try_into().unwrap());
    logger.start().unwrap();
    logger.with_default(|| {
        let failure = reason!("load failed", cause = io::Error::from_raw_os_error(2));
        let result: Result<(), _> = Err(failure.clone());
        info!("done: {}", outcome = result);
        info!("again {failure}");
        info!("unrelated");
    });
    drop(logger);
    let [leaf, outer] = rows.definitions.as_slice() else {
        panic!("expected two exceptions")
    };
    assert_eq!(
        rows.links,
        [
            ("context.exception.cause".into(), leaf.clone()),
            ("context.test.outcome.error".into(), outer.clone()),
            ("args.0".into(), outer.clone()),
        ]
    );
}

/// Scenario: a span supplies a published file to an otherwise ordinary helper.
/// Guarantees: only the helper carries the file, with the same span ID as both endpoints.
#[test]
fn fluent_role_is_a_direct_use_only_inside_the_span() {
    #[derive(Default)]
    struct Rows(Vec<(u64, Option<String>)>);
    impl Sink for &mut Rows {
        fn accept(&mut self, row: LogRow<'_>) -> io::Result<()> {
            if let Some((ids, _)) = row.span {
                let mut roles = row.context.iter();
                let target = roles.next().map(|(key, bytes)| {
                    assert_eq!(key, "context.test.input");
                    let map: serde_json::Value = serde_cbor::from_slice(bytes).unwrap();
                    map["$ref"].as_str().unwrap().to_owned()
                });
                assert!(roles.next().is_none());
                self.0.push((ids.span_id.get(), target));
            }
            Ok(())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut rows = Rows::default();
    let mut logger = Logger::new(&mut rows, 65536usize.try_into().unwrap());
    logger.start().unwrap();
    let published = logger.with_default(|| {
        let target = file
            .publish(NonZeroU128::MIN, serde_json::json!({"name":"data"}))
            .unwrap();
        let _read = span!("read").with(input, &target).enter();
        info!("reading bytes");
        target
    });
    drop(logger);
    let id = rows.0[0].0;
    assert_eq!(
        rows.0,
        [(id, None), (id, Some(published.to_string())), (id, None)]
    );
}

struct Capture {
    paused: mpsc::Sender<()>,
    resume: Mutex<mpsc::Receiver<()>>,
    rows: mpsc::Sender<(
        sprintr_prototype::RecordAddress,
        Vec<String>,
        Option<String>,
    )>,
}

impl ConcurrentSink for Capture {
    fn accept_shared(&self, row: LogRow<'_>) -> io::Result<()> {
        if row.payload_bytes() > 32_768 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let mut target = None;
        for (_, arg) in row.args.iter() {
            match arg {
                Scalar::String("pause") => {
                    self.paused.send(()).unwrap();
                    self.resume
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .map_err(io::Error::other)?;
                }
                Scalar::Kvlist(bytes) => {
                    let value: serde_json::Value = serde_cbor::from_slice(bytes).unwrap();
                    target = Some(value["$ref"].as_str().unwrap().to_owned());
                }
                _ => {}
            }
        }
        let defs = row.defs.iter().map(|(key, _)| key.to_owned()).collect();
        self.rows.send((row.address, defs, target)).unwrap();
        Ok(())
    }
}

impl Sink for Capture {
    fn accept(&mut self, row: LogRow<'_>) -> io::Result<()> {
        self.accept_shared(row)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A stalled producer cannot prevent a peer from using a published reference.
/// A rejected publication yields no handle and remains visible at shutdown.
#[test]
fn independent_producers_share_only_the_accepted_origin() {
    let (paused, waiting) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let (rows, received) = mpsc::channel();
    let sink = Capture {
        paused,
        resume: Mutex::new(resume),
        rows,
    };
    let recording = Logger::new(sink, 65536usize.try_into().unwrap())
        .start_threaded()
        .unwrap();
    let guid = NonZeroU128::MIN;
    let published = file
        .publish(guid, serde_json::json!({"name":"one"}))
        .unwrap();
    let key = format!("defs.{}", published.key);
    let stalled = std::thread::spawn(|| context!("state {:s}", "pause").origin().unwrap());
    waiting.recv_timeout(Duration::from_secs(5)).unwrap();
    let worker = std::thread::scope(|scope| {
        scope
            .spawn(|| context!("read {}", input = &published).origin().unwrap())
            .join()
            .unwrap()
    });
    release.send(()).unwrap();
    stalled.join().unwrap();
    let events: Vec<_> = received.try_iter().collect();
    let definitions: Vec<_> = events
        .iter()
        .filter(|(_, defs, _)| defs.contains(&key))
        .collect();
    assert_eq!(definitions.len(), 1);
    assert_eq!(definitions[0].0, published.origin.record);
    assert_ne!(worker.thread(), published.origin.record.thread());
    let read = events.iter().find(|row| row.0 == worker).unwrap();
    assert_eq!(read.2, Some(published.to_string()));
    let error = file
        .publish(guid, serde_json::json!({"name": "x".repeat(40_000)}))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(recording.finish().unwrap_err().kind(), error.kind());
}
