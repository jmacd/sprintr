// SPDX-License-Identifier: Apache-2.0

mod common;

use sprintr_prototype::{context, info, start_legible};
use std::{
    io::{self, Write},
    sync::{Arc, Barrier, Mutex},
    thread,
};

#[derive(Clone, Default)]
struct ShortWrites(Arc<Mutex<Vec<u8>>>);

impl Write for ShortWrites {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = bytes.len().min(17);
        self.0.lock().unwrap().extend_from_slice(&bytes[..n]);
        thread::yield_now();
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Independent workers write replayable lines even when the destination
/// accepts only part of a line at a time. Rejected records stay unpublished.
#[test]
fn legible_process_output() {
    let writer = ShortWrites::default();
    let recording = start_legible(writer.clone(), 65536usize.try_into().unwrap()).unwrap();
    let ready = Barrier::new(2);
    thread::scope(|scope| {
        for worker in ["left", "right"] {
            let ready = &ready;
            scope.spawn(move || {
                ready.wait();
                for n in 0..8_u64 {
                    info!("worker {worker:s} item {n:x}");
                }
            });
        }
    });
    let mut scoped = common::started_logger();
    scoped.with_default(|| info!("private"));
    assert!(
        context!("oversized {:s}", "x".repeat(65536).as_str())
            .origin()
            .is_none()
    );
    assert!(recording.finish().is_err());
    let bytes = writer.0.lock().unwrap();
    assert_eq!(common::records(&bytes).len(), 16);
    let text = common::replayed(&bytes);
    assert_eq!(text.matches("worker left item").count(), 8);
    assert_eq!(text.matches("worker right item").count(), 8);
    for line in std::str::from_utf8(&bytes).unwrap().lines() {
        let envelope: serde_json::Value =
            serde_json::from_str(&format!(r#"{{"sprintr":{line}}}"#)).unwrap();
        let event = &envelope["sprintr"];
        assert!(event["thread"].is_u64() && event.get("otel").is_none());
    }
}
