// SPDX-License-Identifier: Apache-2.0

use crate::{EventArgs, HeapBuffer, Logger, RecordAddress, Statement, StreamState};
use std::{
    cell::RefCell,
    io::{self, Write},
    num::NonZeroUsize,
    sync::{Mutex, OnceLock, RwLock},
};

pub(crate) trait ProcessOutput: Send + Sync {
    fn write(
        &self,
        stmt: &Statement,
        stack: io::Result<&[u64]>,
        args: EventArgs<'_>,
    ) -> io::Result<Option<RecordAddress>>;
    fn finish(&self) -> io::Result<()>;
}

static OUTPUT: OnceLock<Box<dyn ProcessOutput>> = OnceLock::new();
static CONTEXT_ERROR: OnceLock<io::Error> = OnceLock::new();
scoped_tls_hkt::scoped_thread_local!(static WRITING: ());

/// External log adapters must not feed the recorder's own diagnostics back into it.
pub fn is_writing() -> bool {
    WRITING.is_set()
}

/// Prevent diagnostics on a recording worker from feeding its own input.
pub fn in_recorder<R>(work: impl FnOnce() -> R) -> R {
    WRITING.set(&(), work)
}

pub(crate) fn process_output() -> Option<&'static dyn ProcessOutput> {
    OUTPUT.get().map(Box::as_ref)
}

pub(crate) fn context_error(error: io::Error) {
    let _ = writeln!(
        io::stderr().lock(),
        "sprintr: could not attach context: {error}"
    );
    if !crate::CURRENT.is_set() && process_output().is_some() {
        CONTEXT_ERROR.get_or_init(|| error);
    }
}

/// One process-wide stream. Finish after all instrumented work has stopped.
#[must_use = "finish the recording to observe delivery errors"]
pub struct ProcessRecording(&'static dyn ProcessOutput);

impl ProcessRecording {
    /// Close the stream, returning a sink failure or the first rejected record.
    pub fn finish(self) -> io::Result<()> {
        self.0.finish()?;
        if let Some(error) = CONTEXT_ERROR.get() {
            return Err(io::Error::new(error.kind(), error.to_string()));
        }
        Ok(())
    }
}

pub(crate) fn install(
    start: impl FnOnce() -> io::Result<Box<dyn ProcessOutput>>,
) -> io::Result<ProcessRecording> {
    static START: Mutex<()> = Mutex::new(());
    let _start = START
        .lock()
        .map_err(|_| io::Error::other("process recorder startup poisoned"))?;
    if OUTPUT.get().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "process recorder already installed",
        ));
    }
    let output = start()?;
    Ok(ProcessRecording(OUTPUT.get_or_init(|| output).as_ref()))
}

pub(crate) trait ThreadOutput: Send + Sync {
    fn write_local(
        &self,
        stmt: &Statement,
        stack: &[u64],
        args: EventArgs<'_>,
    ) -> io::Result<RecordAddress>;
    fn flush(&mut self) -> io::Result<()>;
}

struct Threaded<S> {
    // Shutdown waits for in-flight admissions. Thread locals never own a sender or file.
    output: RwLock<Option<S>>,
    first_error: OnceLock<io::Error>,
}

pub(crate) fn threaded(output: impl ThreadOutput + 'static) -> Box<dyn ProcessOutput> {
    Box::new(Threaded {
        output: RwLock::new(Some(output)),
        first_error: OnceLock::new(),
    })
}

impl<S: ThreadOutput> ProcessOutput for Threaded<S> {
    fn write(
        &self,
        stmt: &Statement,
        stack: io::Result<&[u64]>,
        args: EventArgs<'_>,
    ) -> io::Result<Option<RecordAddress>> {
        if is_writing() {
            return Err(io::Error::other("recursive process recording"));
        }
        in_recorder(|| {
            let guard = self
                .output
                .read()
                .map_err(|_| io::Error::other("process recorder poisoned"))?;
            let output = guard
                .as_ref()
                .ok_or_else(|| io::Error::other("process recording is closed"))?;
            let result = stack.and_then(|stack| output.write_local(stmt, stack, args));
            if let Err(error) = &result {
                self.first_error
                    .get_or_init(|| io::Error::new(error.kind(), error.to_string()));
            }
            result.map(Some)
        })
    }

    fn finish(&self) -> io::Result<()> {
        let mut output = self
            .output
            .write()
            .map_err(|_| io::Error::other("process recorder poisoned"))?
            .take()
            .ok_or_else(|| io::Error::other("process recording is closed"))?;
        output.flush()?;
        if let Some(error) = self.first_error.get() {
            return Err(io::Error::new(error.kind(), error.to_string()));
        }
        Ok(())
    }
}

thread_local! {
    static LEGIBLE: RefCell<Option<(HeapBuffer, StreamState)>> = const { RefCell::new(None) };
}

struct Legible<W> {
    writer: Mutex<W>,
    limit: NonZeroUsize,
}

fn buffer(limit: NonZeroUsize) -> HeapBuffer {
    HeapBuffer::with_capacity_and_limit(2048.min(limit.get()), limit.get())
}

/// Record Sprintr's native JSON Lines from all threads. Each thread encodes
/// independently. The destination receives one complete object per line.
pub fn start_legible(
    writer: impl Write + Send + 'static,
    max_record_bytes: NonZeroUsize,
) -> io::Result<ProcessRecording> {
    install(|| {
        let mut logger = Logger::with_buffer(writer, buffer(max_record_bytes));
        logger.start()?;
        LEGIBLE
            .try_with(|slot| {
                *slot.borrow_mut() = Some((logger.buffer, logger.state));
            })
            .map_err(|_| io::Error::other("thread JSON encoder unavailable"))?;
        Ok(threaded(Legible {
            writer: Mutex::new(logger.writer),
            limit: max_record_bytes,
        }))
    })
}

// StreamState calls write_all once per fully encoded line. Hold the file
// lock across short writes, never across argument formatting or encoding.
impl<W: Write> Write for &Legible<W> {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        self.writer
            .lock()
            .map_err(|_| io::Error::other("JSON writer poisoned"))?
            .write_all(line)?;
        Ok(line.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer
            .lock()
            .map_err(|_| io::Error::other("JSON writer poisoned"))?
            .flush()
    }
}

impl<W: Write + Send> ThreadOutput for Legible<W> {
    fn write_local(
        &self,
        stmt: &Statement,
        stack: &[u64],
        args: EventArgs<'_>,
    ) -> io::Result<RecordAddress> {
        LEGIBLE
            .try_with(|slot| {
                let mut local = slot.borrow_mut();
                let (scratch, state) =
                    local.get_or_insert_with(|| (buffer(self.limit), StreamState::default()));
                state.write_compiled(&mut &*self, scratch, stmt.resolve()?, stack, args)
            })
            .map_err(|_| io::Error::other("thread JSON encoder unavailable"))?
    }

    fn flush(&mut self) -> io::Result<()> {
        Write::flush(&mut &*self)
    }
}
