// SPDX-License-Identifier: Apache-2.0
#![cfg(feature = "otap")]

use sprintr_prototype::{
    info,
    otap::{LogRow, Logger, Sink},
    span,
};
use std::{
    io,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<(u64, u64)>>>);

impl Sink for Capture {
    fn accept(&mut self, row: LogRow<'_>) -> io::Result<()> {
        if let Some((ids, _)) = row.span {
            self.0
                .lock()
                .unwrap()
                .push((row.address.thread(), ids.span_id.get()));
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn worker_uses_the_process_stream_and_rejection_reaches_finish() {
    let sink = Capture::default();
    let recording = Logger::new(sink.clone(), 65536usize.try_into().unwrap())
        .start_process()
        .unwrap();
    let owner = span!("dispatch").into_owner();
    let id = owner.reference().unwrap().span_id().get();
    let worker = std::thread::spawn(move || {
        owner.in_scope(|| info!("processing"));
        gettid::gettid()
    })
    .join()
    .unwrap();
    let rows = sink.0.lock().unwrap().clone();
    assert_eq!(
        rows,
        vec![(gettid::gettid(), id), (worker, id), (worker, id)]
    );
    info!("oversized {:s}", "x".repeat(131072).as_str());
    assert_eq!(
        recording.finish().unwrap_err().kind(),
        io::ErrorKind::StorageFull
    );
}
