// SPDX-License-Identifier: Apache-2.0

//! One event per admission, one mixed-thread builder and one Parquet exporter.

use super::{PARTITION_METADATA_KEY, PartitionSequenceIdGenerator, prepare};
use crate::{Columns, Header, Logs, fields};
use object_store::local::LocalFileSystem;
use otel_arrow_dfe_core_nodes::exporters::parquet_exporter::{
    config::WriterOptions,
    partition::{PartitionAttribute, PartitionAttributeValue},
    writer::{WriteBatch, WriterManager},
};
use sprintr_prototype::otap::{LogRow, Logger, ProcessRecording, Scalar, Sink, in_recorder};
use std::{
    io,
    num::{NonZeroU16, NonZeroU128, NonZeroUsize},
    ops::Range,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const QUEUE_ROWS: usize = 4096;
const MAX_AGE: Duration = Duration::from_millis(200);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

#[cfg(test)]
mod tests;

/// Start a process recorder writing to a caller-owned staging directory.
/// Publish the directory only after `ProcessRecording::finish` succeeds.
/// The event queue allows up to 4096 rows and one batch's variable payload.
pub fn start_pipeline(
    root: &Path,
    guid: NonZeroU128,
    scope: String,
    max_rows: NonZeroU16,
    max_payload_bytes: NonZeroUsize,
    max_record_bytes: NonZeroUsize,
) -> io::Result<ProcessRecording> {
    let store = LocalFileSystem::new_with_prefix(root).map_err(io::Error::other)?;
    let batch = Batch::new(guid, scope, max_rows, max_payload_bytes)?;
    let sink = Queue::start(batch, store)?;
    Logger::new(sink, max_record_bytes).start_process()
}

// Offsets into reusable storage keep borrowed arguments out of the channel.
enum Value {
    Text(Range<usize>),
    Int(i64),
    Map(Range<usize>),
}

#[derive(Default)]
struct Buffer {
    text: String,
    binary: Vec<u8>,
    attrs: Vec<(Range<usize>, Value)>,
}

impl Buffer {
    fn capture(&mut self, row: &LogRow<'_>) {
        self.text.clear();
        self.binary.clear();
        self.attrs.clear();
        self.binary.extend_from_slice(row.stack);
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
                Value::Map(range) => Scalar::Kvlist(&self.binary[range.clone()]),
            };
            (&self.text[name.clone()], scalar)
        })
    }
}

struct Event {
    header: Header,
    bytes: usize,
    stack_len: usize,
    buffer: Buffer,
}

// Private to the process logger: its one explicit flush is terminal.
struct Queue {
    tx: Option<flume::Sender<Event>>,
    spare: flume::Receiver<Buffer>,
    queued: Arc<AtomicUsize>,
    limit: usize,
    done: flume::Receiver<io::Result<()>>,
}

impl Queue {
    fn start(batch: Batch, store: LocalFileSystem) -> io::Result<Self> {
        let limit = batch.max_bytes;
        let (tx, rx) = flume::bounded(QUEUE_ROWS);
        let (recycle, spare) = flume::bounded(256);
        let queued = Arc::new(AtomicUsize::new(0));
        let pending = Arc::clone(&queued);
        let (finish, done) = flume::bounded(1);
        thread::Builder::new()
            .name("sprintr-parquet".into())
            .spawn(move || {
                let result = in_recorder(|| {
                    let mut exporter = Exporter::new(store)?;
                    batch.consume(rx, recycle, pending, |logs| exporter.write(logs))?;
                    exporter.finish()
                });
                if let Err(error) = finish.send(result) {
                    eprintln!("sprintr: recorder finished after shutdown: {:?}", error.0);
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            spare,
            queued,
            limit,
            done,
        })
    }
}

impl Sink for Queue {
    fn accept(&mut self, row: LogRow<'_>) -> io::Result<()> {
        let tx = self.tx.as_ref().ok_or(io::ErrorKind::BrokenPipe)?;
        let header = Header::from_row(&row)?;
        let bytes = row.payload_bytes();
        if bytes > self.limit {
            return Err(io::ErrorKind::StorageFull.into());
        }
        // There is only one sender under the process logger's lock. The
        // receiver can only decrease this count between the load and add.
        if self.queued.load(Ordering::Relaxed) > self.limit - bytes || tx.is_full() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let mut buffer = match self.spare.try_recv() {
            Ok(buffer) => buffer,
            Err(flume::TryRecvError::Empty) => Buffer::default(),
            Err(flume::TryRecvError::Disconnected) => return Err(io::ErrorKind::BrokenPipe.into()),
        };
        buffer.capture(&row);
        let event = Event {
            header,
            bytes,
            stack_len: row.stack.len(),
            buffer,
        };
        self.queued.fetch_add(bytes, Ordering::Relaxed);
        tx.try_send(event).map_err(|err| {
            self.queued.fetch_sub(bytes, Ordering::Relaxed);
            match err {
                flume::TrySendError::Full(_) => io::ErrorKind::WouldBlock.into(),
                flume::TrySendError::Disconnected(_) => io::ErrorKind::BrokenPipe.into(),
            }
        })
    }

    fn flush(&mut self) -> io::Result<()> {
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
            })?
    }
}

struct Batch {
    guid: String,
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
            guid: format!("{guid:032x}"),
            scope,
            max_rows: rows.get(),
            max_bytes: bytes.get(),
            threads: Vec::new(),
            columns: Columns::new(),
        })
    }

    fn seal(&mut self) -> io::Result<Logs> {
        let logs = self.columns.seal(&self.guid, &self.threads)?;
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
        rx: flume::Receiver<Event>,
        recycle: flume::Sender<Buffer>,
        pending: Arc<AtomicUsize>,
        mut write: impl FnMut(Logs) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut deadline = Instant::now();
        loop {
            let event = if self.columns.rows == 0 {
                let Ok(event) = rx.recv() else { break };
                event
            } else {
                if Instant::now() >= deadline {
                    write(self.seal()?)?;
                    continue;
                }
                match rx.recv_deadline(deadline) {
                    Ok(event) => event,
                    Err(flume::RecvTimeoutError::Timeout) => {
                        write(self.seal()?)?;
                        continue;
                    }
                    Err(flume::RecvTimeoutError::Disconnected) => break,
                }
            };
            pending.fetch_sub(event.bytes, Ordering::Relaxed);
            self.append(&event, &mut write)?;
            if self.columns.rows == 1 {
                deadline = Instant::now() + MAX_AGE;
            }
            // Recycling is optional. Don't keep oversized scratch for the next small event.
            if event.bytes <= 4096 {
                drop(recycle.try_send(event.buffer));
            }
        }
        if self.columns.rows != 0 {
            write(self.seal()?)?;
        }
        Ok(())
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
