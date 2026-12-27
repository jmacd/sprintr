// SPDX-License-Identifier: Apache-2.0

//! One event per admission, one mixed-thread builder and one Parquet exporter.

use super::{PARTITION_METADATA_KEY, PartitionSequenceIdGenerator, prepare};
use crate::{Columns, Header, Logs, fields};
use event_listener::Listener;
use object_store::local::LocalFileSystem;
use otel_arrow_dfe_core_nodes::exporters::parquet_exporter::{
    config::WriterOptions,
    partition::{PartitionAttribute, PartitionAttributeValue},
    writer::{WriteBatch, WriterManager},
};
use sprintr_prototype::otap::{
    ConcurrentSink, LogRow, Logger, ProcessRecording, Scalar, Sink, in_recorder,
};
#[cfg(feature = "recording-bench")]
use std::sync::atomic::AtomicU64;
use std::{
    collections::HashSet,
    io,
    num::{NonZeroU16, NonZeroU128, NonZeroUsize},
    ops::Range,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const QUEUE_ROWS: usize = 4096;
const MAX_AGE: Duration = Duration::from_millis(200);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

#[cfg(test)]
mod tests;

/// Start a threaded process recorder writing to a caller-owned staging directory.
/// Publish the directory only after `ProcessRecording::finish` succeeds.
/// Producers wait for room in the 4096-row queue and its one-batch byte budget.
/// A single event larger than that budget fails immediately.
pub fn start_pipeline(
    root: &Path,
    guid: NonZeroU128,
    scope: String,
    max_rows: NonZeroU16,
    max_payload_bytes: NonZeroUsize,
    max_record_bytes: NonZeroUsize,
) -> io::Result<ProcessRecording> {
    let sink = parquet_sink(root, guid, scope, max_rows, max_payload_bytes)?;
    Logger::new(sink, max_record_bytes).start_threaded()
}

/// Use the same DFE pipeline with a scoped `Logger`. The first `flush`
/// drains the worker and closes the recording; subsequent writes fail.
pub fn parquet_sink(
    root: &Path,
    guid: NonZeroU128,
    scope: String,
    max_rows: NonZeroU16,
    max_payload_bytes: NonZeroUsize,
) -> io::Result<impl ConcurrentSink + 'static> {
    parquet_sink_with(root, guid, scope, max_rows, max_payload_bytes, |_| Ok(()))
}

/// Observe each sealed OTAP batch on the worker before export transforms.
/// An observer error stops the pipeline and is returned at flush.
pub fn parquet_sink_with(
    root: &Path,
    guid: NonZeroU128,
    scope: String,
    max_rows: NonZeroU16,
    max_payload_bytes: NonZeroUsize,
    mut observe: impl FnMut(&Logs) -> io::Result<()> + Send + 'static,
) -> io::Result<impl ConcurrentSink + 'static> {
    let store = LocalFileSystem::new_with_prefix(root).map_err(io::Error::other)?;
    let batch = Batch::new(guid, scope, max_rows, max_payload_bytes)?;
    let mut queue = Queue::spawn(batch.max_bytes, move |inbox| {
        let mut exporter = Exporter::new(store)?;
        batch.consume(inbox, |logs| {
            observe(&logs)?;
            exporter.write(logs)
        })?;
        exporter.finish()
    })?;
    queue.guid = Some(guid);
    Ok(queue)
}

// Offsets into reusable storage keep borrowed arguments out of the channel.
enum Value {
    Text(Range<usize>),
    Int(i64),
    Double(f64),
    Map(Range<usize>),
}

#[derive(Default)]
struct Buffer {
    text: String,
    binary: Vec<u8>,
    attrs: Vec<(Range<usize>, Value)>,
    catalog: Range<usize>,
}

impl Buffer {
    fn capture(&mut self, row: &LogRow<'_>) {
        self.text.clear();
        self.binary.clear();
        self.attrs.clear();
        self.binary.extend_from_slice(row.stack);
        let first = row.args.iter().len();
        self.catalog = first..first + row.defs.catalog_len();
        for (key, value) in fields(row) {
            let start = self.text.len();
            self.text.push_str(key);
            let name = start..self.text.len();
            let stored = match value {
                Scalar::String(s) => {
                    let start = self.text.len();
                    self.text.push_str(s);
                    Value::Text(start..self.text.len())
                }
                Scalar::Int(n) => Value::Int(n),
                Scalar::Double(n) => Value::Double(n),
                Scalar::Kvlist(bytes) => {
                    let start = self.binary.len();
                    self.binary.extend_from_slice(bytes);
                    Value::Map(start..self.binary.len())
                }
            };
            self.attrs.push((name, stored));
        }
    }

    fn fields(&self) -> impl Iterator<Item = (&str, Scalar<'_>)> {
        self.attrs.iter().map(|(name, value)| {
            let scalar = match value {
                Value::Text(range) => Scalar::String(&self.text[range.clone()]),
                Value::Int(n) => Scalar::Int(*n),
                Value::Double(n) => Scalar::Double(*n),
                Value::Map(range) => Scalar::Kvlist(&self.binary[range.clone()]),
            };
            (&self.text[name.clone()], scalar)
        })
    }

    fn coalesce_catalog(&mut self, seen: &mut HashSet<String>) {
        if self.catalog.is_empty() {
            return;
        }
        // Consumer order, rather than a race on the producing threads,
        // determines which accepted record carries each catalog entry.
        let mut index = 0;
        self.attrs.retain(|(name, _)| {
            let catalog = self.catalog.contains(&index);
            index += 1;
            if !catalog {
                return true;
            }
            let key = &self.text[name.clone()];
            !seen.contains(key) && seen.insert(key.to_owned())
        });
    }
}

struct Event {
    header: Header,
    bytes: usize,
    stack_len: usize,
    buffer: Buffer,
}

#[derive(Default)]
struct PayloadBudget {
    used: AtomicUsize,
    closed: AtomicBool,
    available: event_listener::Event,
}

impl PayloadBudget {
    fn release(&self, bytes: usize) {
        self.used.fetch_sub(bytes, Ordering::Release);
        // Waiters can require different amounts of space.
        self.available.notify(usize::MAX);
    }
}

struct Inbox {
    rx: flume::Receiver<Event>,
    recycle: flume::Sender<Buffer>,
    pending: Arc<PayloadBudget>,
}

impl Drop for Inbox {
    fn drop(&mut self) {
        // flume wakes blocked sends on disconnect. Wake byte waiters too,
        // including when the exporter fails or unwinds before its first read.
        self.pending.closed.store(true, Ordering::Release);
        self.pending.available.notify(usize::MAX);
    }
}

impl Inbox {
    fn receive(&self, deadline: Option<Instant>) -> Result<Event, flume::RecvTimeoutError> {
        let event = match deadline {
            // Even a continuously ready queue must respect the batch deadline.
            Some(end) if Instant::now() >= end => return Err(flume::RecvTimeoutError::Timeout),
            Some(end) => self.rx.recv_deadline(end)?,
            None => self
                .rx
                .recv()
                .map_err(|_| flume::RecvTimeoutError::Disconnected)?,
        };
        self.pending.release(event.bytes);
        Ok(event)
    }

    fn recycle(&self, event: Event) {
        // Recycling is optional. Don't keep oversized scratch for the next small event.
        if event.bytes <= 4096 {
            drop(self.recycle.try_send(event.buffer));
        }
    }
}

#[cfg(feature = "recording-bench")]
#[derive(Default)]
struct QueueStats {
    attempts: AtomicUsize,
    rejected: AtomicUsize,
    reused: AtomicUsize,
    payload: AtomicUsize,
    peak_pending: AtomicUsize,
    accept_ns: AtomicU64,
    send_ns: AtomicU64,
}

#[cfg(feature = "recording-bench")]
impl QueueStats {
    fn report(&self, drain: Duration) -> io::Result<()> {
        use std::io::Write;
        writeln!(
            io::stderr().lock(),
            "sprintr_queue attempts={} rejected={} reused={} payload_bytes={} peak_pending_bytes={} accept_ns={} send_ns={} drain_ns={}",
            self.attempts.load(Ordering::Relaxed),
            self.rejected.load(Ordering::Relaxed),
            self.reused.load(Ordering::Relaxed),
            self.payload.load(Ordering::Relaxed),
            self.peak_pending.load(Ordering::Relaxed),
            self.accept_ns.load(Ordering::Relaxed),
            self.send_ns.load(Ordering::Relaxed),
            drain.as_nanos()
        )
    }
}

// A recording's first explicit flush is terminal.
struct Queue {
    guid: Option<NonZeroU128>,
    tx: Option<flume::Sender<Event>>,
    spare: flume::Receiver<Buffer>,
    queued: Arc<PayloadBudget>,
    limit: usize,
    done: flume::Receiver<io::Result<()>>,
    #[cfg(feature = "recording-bench")]
    stats: Option<QueueStats>,
    #[cfg(any(test, feature = "recording-bench"))]
    on_full: Option<flume::Sender<usize>>,
}

impl Queue {
    fn spawn(
        limit: usize,
        consume: impl FnOnce(Inbox) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Self> {
        let (tx, rx) = flume::bounded(QUEUE_ROWS);
        let (recycle, spare) = flume::bounded(256);
        let queued = Arc::new(PayloadBudget::default());
        let pending = Arc::clone(&queued);
        let (finish, done) = flume::bounded(1);
        thread::Builder::new()
            .name("sprintr-parquet".into())
            .spawn(move || {
                let result = in_recorder(|| {
                    consume(Inbox {
                        rx,
                        recycle,
                        pending,
                    })
                });
                if let Err(error) = finish.send(result) {
                    eprintln!("sprintr: recorder finished after shutdown: {:?}", error.0);
                }
            })?;
        Ok(Self {
            guid: None,
            tx: Some(tx),
            spare,
            queued,
            limit,
            done,
            #[cfg(feature = "recording-bench")]
            stats: sprintr_prototype::otap::profile::enabled().then(Default::default),
            #[cfg(any(test, feature = "recording-bench"))]
            on_full: None,
        })
    }

    #[cfg(any(test, feature = "recording-bench"))]
    fn signal_full(&self, bytes: usize) {
        if let Some(signal) = &self.on_full {
            // Full or disconnected means the one-shot probe has already fired.
            let _ = signal.try_send(bytes);
        }
    }

    fn reserve(&self, bytes: usize) -> io::Result<usize> {
        if bytes > self.limit {
            return Err(io::ErrorKind::StorageFull.into());
        }
        let mut listener: Option<event_listener::EventListener> = None;
        loop {
            if self.queued.closed.load(Ordering::Acquire) {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            if let Ok(previous) =
                self.queued
                    .used
                    .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                        (used <= self.limit - bytes).then(|| used + bytes)
                    })
            {
                return Ok(previous);
            }
            // Subscribe before rechecking capacity and closure to avoid a lost wakeup.
            if let Some(wait) = listener.take() {
                #[cfg(any(test, feature = "recording-bench"))]
                self.signal_full(bytes);
                wait.wait();
            } else {
                listener = Some(self.queued.available.listen());
            }
        }
    }

    fn enqueue(&self, row: LogRow<'_>) -> io::Result<()> {
        let tx = self.tx.as_ref().ok_or(io::ErrorKind::BrokenPipe)?;
        let header = Header::from_row(&row)?;
        let bytes = row.payload_bytes();
        let _previous = self.reserve(bytes)?;
        let mut buffer = match self.spare.try_recv() {
            Ok(buffer) => {
                #[cfg(feature = "recording-bench")]
                if let Some(stats) = &self.stats {
                    stats.reused.fetch_add(1, Ordering::Relaxed);
                }
                buffer
            }
            Err(flume::TryRecvError::Empty) => Buffer::default(),
            Err(flume::TryRecvError::Disconnected) => {
                self.queued.release(bytes);
                return Err(io::ErrorKind::BrokenPipe.into());
            }
        };
        buffer.capture(&row);
        let event = Event {
            header,
            bytes,
            stack_len: row.stack.len(),
            buffer,
        };
        #[cfg(feature = "recording-bench")]
        let start = self.stats.as_ref().map(|_| Instant::now());
        #[cfg(any(test, feature = "recording-bench"))]
        if self.on_full.is_some() && tx.is_full() {
            self.signal_full(bytes);
        }
        let sent = tx.send(event);
        #[cfg(feature = "recording-bench")]
        if let (Some(stats), Some(start)) = (&self.stats, start) {
            stats
                .send_ns
                .fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
            if sent.is_ok() {
                stats.payload.fetch_add(bytes, Ordering::Relaxed);
                stats
                    .peak_pending
                    .fetch_max(_previous + bytes, Ordering::Relaxed);
            }
        }
        sent.map_err(|_| {
            self.queued.release(bytes);
            io::ErrorKind::BrokenPipe.into()
        })
    }
}

impl ConcurrentSink for Queue {
    fn accept_shared(&self, row: LogRow<'_>) -> io::Result<()> {
        #[cfg(feature = "recording-bench")]
        let start = self.stats.as_ref().map(|_| Instant::now());
        let result = self.enqueue(row);
        #[cfg(feature = "recording-bench")]
        if let (Some(stats), Some(start)) = (&self.stats, start) {
            stats
                .accept_ns
                .fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
            stats.attempts.fetch_add(1, Ordering::Relaxed);
            if result.is_err() {
                stats.rejected.fetch_add(1, Ordering::Relaxed);
            }
        }
        result
    }
}

impl Sink for Queue {
    fn execution_guid(&self) -> Option<NonZeroU128> {
        self.guid
    }

    fn accept(&mut self, row: LogRow<'_>) -> io::Result<()> {
        self.accept_shared(row)
    }

    fn flush(&mut self) -> io::Result<()> {
        #[cfg(feature = "recording-bench")]
        let start = self.stats.as_ref().map(|_| Instant::now());
        if self.tx.take().is_none() {
            return Ok(());
        }
        self.done
            .recv_timeout(DRAIN_TIMEOUT)
            .map_err(|err| match err {
                flume::RecvTimeoutError::Timeout => {
                    io::Error::new(io::ErrorKind::TimedOut, "Parquet drain timed out")
                }
                flume::RecvTimeoutError::Disconnected => {
                    io::Error::other("Parquet worker terminated without a result")
                }
            })??;
        #[cfg(feature = "recording-bench")]
        if let (Some(stats), Some(start)) = (&self.stats, start) {
            stats.report(start.elapsed())?;
        }
        Ok(())
    }
}

struct Batch {
    guid: NonZeroU128,
    scope: String,
    max_rows: u16,
    max_bytes: usize,
    threads: Vec<i64>,
    columns: Columns,
}

impl Batch {
    fn new(
        guid: NonZeroU128,
        scope: String,
        rows: NonZeroU16,
        bytes: NonZeroUsize,
    ) -> io::Result<Self> {
        if scope.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "empty instrumentation scope name",
            ));
        }
        Ok(Self {
            guid,
            scope,
            max_rows: rows.get(),
            max_bytes: bytes.get(),
            threads: Vec::new(),
            columns: Columns::new(),
        })
    }

    fn seal(&mut self) -> io::Result<Logs> {
        let logs = self.columns.seal(self.guid, &self.threads)?;
        self.threads.clear();
        Ok(logs)
    }

    fn append(
        &mut self,
        event: &Event,
        write: &mut impl FnMut(Logs) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.columns.payload_bytes > self.max_bytes - event.bytes {
            write(self.seal()?)?;
        }
        let Event {
            header,
            bytes,
            stack_len,
            buffer,
        } = event;
        let id = self
            .threads
            .iter()
            .position(|t| *t == header.thread)
            .unwrap_or_else(|| {
                self.threads.push(header.thread);
                self.threads.len() - 1
            });
        self.columns.append(
            header,
            &self.scope,
            u16::try_from(id).map_err(io::Error::other)?,
            &buffer.binary[..*stack_len],
            buffer.attrs.len(),
            buffer.fields(),
        );
        self.columns.payload_bytes += bytes;
        if self.columns.rows == self.max_rows || self.columns.payload_bytes == self.max_bytes {
            write(self.seal()?)?;
        }
        Ok(())
    }

    fn consume(
        mut self,
        inbox: Inbox,
        mut write: impl FnMut(Logs) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut deadline = None;
        let mut catalog = HashSet::new();
        loop {
            let mut event = match inbox.receive(deadline) {
                Ok(event) => event,
                Err(flume::RecvTimeoutError::Timeout) => {
                    write(self.seal()?)?;
                    deadline = None;
                    continue;
                }
                Err(flume::RecvTimeoutError::Disconnected) => break,
            };
            event.buffer.coalesce_catalog(&mut catalog);
            self.append(&event, &mut write)?;
            inbox.recycle(event);
            deadline = match self.columns.rows {
                0 => None,
                1 => Some(Instant::now() + MAX_AGE),
                _ => deadline,
            };
        }
        if self.columns.rows != 0 {
            write(self.seal()?)?;
        }
        Ok(())
    }
}

/// Discard sinks for measuring one process recording. Like the pipeline,
/// the queue drains and closes on its first flush.
#[cfg(feature = "recording-bench")]
pub mod benchmark {
    use super::*;
    use std::hint::black_box;

    /// Copy the same event fields as the pipeline, reusing one producer buffer.
    pub fn copy_sink() -> impl Sink + Send {
        Buffer::default()
    }

    impl Sink for Buffer {
        fn accept(&mut self, row: LogRow<'_>) -> io::Result<()> {
            let header = Header::from_row(&row)?;
            let bytes = row.payload_bytes();
            self.capture(&row);
            black_box((header, bytes, &*self));
            Ok(())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Include queue admission, worker handoff, buffer recycling and drain.
    pub fn queue_sink(max_bytes: NonZeroUsize) -> io::Result<impl ConcurrentSink> {
        Queue::spawn(max_bytes.get(), |inbox| drain(inbox).map(|_| ()))
    }

    pub struct Pressure {
        pub stalled_rows: usize,
        pub stalled_bytes: usize,
        pub waiting_bytes: usize,
        pub drained: usize,
    }

    /// Optionally hold the consumer until a producer encounters a capacity limit.
    pub fn pressure_sink(
        max_bytes: NonZeroUsize,
        stall: bool,
    ) -> io::Result<(impl ConcurrentSink, flume::Receiver<Pressure>)> {
        let (signal, full) = flume::bounded(1);
        let (send, count) = flume::bounded(1);
        let mut sink = Queue::spawn(max_bytes.get(), move |inbox| {
            let (stalled_rows, stalled_bytes, waiting_bytes) = if stall {
                let waiting = full.recv_timeout(DRAIN_TIMEOUT).map_err(io::Error::other)?;
                (
                    inbox.rx.len(),
                    inbox.pending.used.load(Ordering::Acquire),
                    waiting,
                )
            } else {
                (0, 0, 0)
            };
            send.send(Pressure {
                stalled_rows,
                stalled_bytes,
                waiting_bytes,
                drained: drain(inbox)?,
            })
            .map_err(io::Error::other)
        })?;
        sink.on_full = stall.then_some(signal);
        Ok((sink, count))
    }

    fn drain(inbox: Inbox) -> io::Result<usize> {
        let mut count = 0;
        loop {
            match inbox.receive(None) {
                Ok(event) => {
                    black_box(&event);
                    inbox.recycle(event);
                    count += 1;
                }
                Err(flume::RecvTimeoutError::Disconnected) => break,
                Err(flume::RecvTimeoutError::Timeout) => unreachable!("no deadline"),
            }
        }
        if inbox.pending.used.load(Ordering::Relaxed) != 0 {
            return Err(io::Error::other("queued bytes remain after drain"));
        }
        Ok(count)
    }
}

struct Exporter {
    runtime: tokio::runtime::Runtime,
    ids: PartitionSequenceIdGenerator,
    writer: WriterManager,
    batch_id: i64,
}

impl Exporter {
    fn new(store: LocalFileSystem) -> io::Result<Self> {
        Ok(Self {
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
            ids: PartitionSequenceIdGenerator::new(),
            writer: WriterManager::new(Arc::new(store), WriterOptions::default()),
            batch_id: 0,
        })
    }

    fn write(&mut self, logs: Logs) -> io::Result<()> {
        let (batch, id) = prepare(logs, &mut self.ids)?;
        let partition = [PartitionAttribute {
            key: PARTITION_METADATA_KEY.into(),
            value: PartitionAttributeValue::String(id),
        }];
        let write = WriteBatch::new(self.batch_id, &batch, Some(&partition));
        self.runtime
            .block_on(self.writer.write(&[write]))
            .map_err(io::Error::other)?;
        self.batch_id += 1;
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        self.runtime
            .block_on(self.writer.flush_all())
            .map_err(io::Error::other)?;
        Ok(())
    }
}
