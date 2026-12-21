// SPDX-License-Identifier: Apache-2.0

use super::{Logger, Sink};
use crate::{EventArgs, RecordAddress, Statement};
use std::{
    io,
    sync::{Mutex, OnceLock},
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
scoped_tls_hkt::scoped_thread_local!(static WRITING: ());

/// External log adapters must not feed the process writer's own sink diagnostics
/// back into the same writer. Other threads and ordinary application events are unaffected.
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

struct Writer<S: Sink> {
    logger: Logger<S>,
    first_error: Option<io::Error>,
}

impl<S: Sink + Send> ProcessOutput for Mutex<Option<Writer<S>>> {
    fn write(
        &self,
        stmt: &Statement,
        stack: io::Result<&[u64]>,
        args: EventArgs<'_>,
    ) -> io::Result<Option<RecordAddress>> {
        if WRITING.is_set() {
            return Err(io::Error::other("recursive process OTAP recording"));
        }
        WRITING.set(&(), || {
            let mut slot = self
                .lock()
                .map_err(|_| io::Error::other("process OTAP writer poisoned"))?;
            let writer = slot
                .as_mut()
                .ok_or_else(|| io::Error::other("process OTAP recording is closed"))?;
            let result = stack.and_then(|stack| writer.logger.write(stmt, stack, args));
            if let Err(e) = &result {
                writer
                    .first_error
                    .get_or_insert_with(|| io::Error::new(e.kind(), e.to_string()));
            }
            result.map(Some)
        })
    }

    fn finish(&self) -> io::Result<()> {
        let mut writer = self
            .lock()
            .map_err(|_| io::Error::other("process OTAP writer poisoned"))?
            .take()
            .ok_or_else(|| io::Error::other("process OTAP recording is closed"))?;
        writer.logger.flush()?;
        writer.first_error.map_or(Ok(()), Err)
    }
}

/// One process-wide OTAP stream. Finish after all instrumented work has stopped.
#[must_use = "finish the recording to observe delivery errors"]
pub struct ProcessRecording(&'static dyn ProcessOutput);

impl ProcessRecording {
    /// Close the stream, returning a sink failure or the first rejected record.
    pub fn finish(self) -> io::Result<()> {
        self.0.finish()
    }
}

impl<S: Sink + Send + 'static> Logger<S> {
    /// Start a process-wide output, including executor worker threads. A scoped
    /// logger still takes precedence. Only event encoding is serialized.
    pub fn start_process(mut self) -> io::Result<ProcessRecording> {
        static START: Mutex<()> = Mutex::new(());
        let _start = START
            .lock()
            .map_err(|_| io::Error::other("process OTAP startup poisoned"))?;
        if OUTPUT.get().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "process OTAP output already installed",
            ));
        }
        self.start()?;
        let output = OUTPUT.get_or_init(|| {
            Box::new(Mutex::new(Some(Writer {
                logger: self,
                first_error: None,
            })))
        });
        Ok(ProcessRecording(output.as_ref()))
    }
}
