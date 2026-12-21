// SPDX-License-Identifier: Apache-2.0

use super::{ConcurrentSink, Encoder, Logger, Sink};
use crate::{EventArgs, RecordAddress, Statement};
use std::{
    cell::RefCell,
    io,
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
    #[cfg(feature = "recording-bench")]
    stats: profile::LockStats,
}

/// Opt-in counters for a benchmark process. Enable before starting the logger.
#[cfg(feature = "recording-bench")]
pub mod profile {
    use std::{
        io::{self, Write},
        sync::{
            Mutex, MutexGuard, TryLockError,
            atomic::{AtomicBool, Ordering},
        },
        time::{Duration, Instant},
    };

    static ENABLED: AtomicBool = AtomicBool::new(false);

    /// Request one diagnostic report on stderr at process-recorder shutdown.
    pub fn enable() {
        ENABLED.store(true, Ordering::Relaxed);
    }

    pub fn enabled() -> bool {
        ENABLED.load(Ordering::Relaxed)
    }

    #[derive(Default)]
    pub(super) struct LockStats {
        calls: u64,
        contended: u64,
        wait: Duration,
        max_wait: Duration,
        held: Duration,
    }

    pub(super) struct Sample {
        wait: Option<Duration>,
        acquired: Instant,
    }

    pub(super) fn acquire<T>(lock: &Mutex<T>) -> io::Result<(MutexGuard<'_, T>, Option<Sample>)> {
        let poisoned = || io::Error::other("process OTAP writer poisoned");
        if !enabled() {
            return Ok((lock.lock().map_err(|_| poisoned())?, None));
        }
        let (guard, wait) = match lock.try_lock() {
            Ok(guard) => (guard, None),
            Err(TryLockError::WouldBlock) => {
                let start = Instant::now();
                let guard = lock.lock().map_err(|_| poisoned())?;
                (guard, Some(start.elapsed()))
            }
            Err(TryLockError::Poisoned(_)) => return Err(poisoned()),
        };
        Ok((
            guard,
            Some(Sample {
                wait,
                acquired: Instant::now(),
            }),
        ))
    }

    impl LockStats {
        pub(super) fn record(&mut self, sample: Sample) {
            self.held += sample.acquired.elapsed();
            self.calls += 1;
            if let Some(wait) = sample.wait {
                self.contended += 1;
                self.wait += wait;
                self.max_wait = self.max_wait.max(wait);
            }
        }

        pub(super) fn report(&self) -> io::Result<()> {
            writeln!(
                io::stderr().lock(),
                "sprintr_lock calls={} contended={} wait_ns={} max_wait_ns={} held_ns={}",
                self.calls,
                self.contended,
                self.wait.as_nanos(),
                self.max_wait.as_nanos(),
                self.held.as_nanos()
            )
        }
    }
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
            #[cfg(feature = "recording-bench")]
            let (mut slot, sample) = profile::acquire(self)?;
            #[cfg(not(feature = "recording-bench"))]
            let mut slot = self
                .lock()
                .map_err(|_| io::Error::other("process OTAP writer poisoned"))?;
            let writer = slot
                .as_mut()
                .ok_or_else(|| io::Error::other("process OTAP recording is closed"))?;
            let result = stack.and_then(|stack| writer.logger.write(stmt, stack, args));
            #[cfg(feature = "recording-bench")]
            if let Some(sample) = sample {
                writer.stats.record(sample);
            }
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
        #[cfg(feature = "recording-bench")]
        if profile::enabled() {
            writer.stats.report()?;
        }
        writer.first_error.map_or(Ok(()), Err)
    }
}

struct Threaded<S: ConcurrentSink> {
    // Readers run concurrently. Taking the writer for shutdown waits for
    // in-flight admissions without leaving channel senders in thread locals.
    output: RwLock<Option<Logger<S>>>,
    first_error: OnceLock<io::Error>,
}

impl<S: ConcurrentSink> ProcessOutput for Threaded<S> {
    fn write(
        &self,
        stmt: &Statement,
        stack: io::Result<&[u64]>,
        args: EventArgs<'_>,
    ) -> io::Result<Option<RecordAddress>> {
        // OUTPUT is installed once for the lifetime of the process.
        thread_local! {
            static LOCAL: RefCell<Option<Encoder>> = const { RefCell::new(None) };
        }
        if WRITING.is_set() {
            return Err(io::Error::other("recursive process OTAP recording"));
        }
        WRITING.set(&(), || {
            let output = self
                .output
                .read()
                .map_err(|_| io::Error::other("process OTAP writer poisoned"))?;
            let logger = output
                .as_ref()
                .ok_or_else(|| io::Error::other("process OTAP recording is closed"))?;
            let result = stack.and_then(|stack| {
                LOCAL
                    .try_with(|slot| {
                        let mut local = slot.borrow_mut();
                        let encoder = local
                            .get_or_insert_with(|| Encoder::new(logger.encoder.max_record_bytes));
                        encoder.write(stmt, stack, args, |row| logger.sink.accept_shared(row))
                    })
                    .map_err(|_| io::Error::other("thread OTAP encoder unavailable"))?
            });
            if let Err(error) = &result {
                self.first_error
                    .get_or_init(|| io::Error::new(error.kind(), error.to_string()));
            }
            result.map(Some)
        })
    }

    fn finish(&self) -> io::Result<()> {
        let mut logger = self
            .output
            .write()
            .map_err(|_| io::Error::other("process OTAP writer poisoned"))?
            .take()
            .ok_or_else(|| io::Error::other("process OTAP recording is closed"))?;
        logger.flush()?;
        if let Some(error) = self.first_error.get() {
            return Err(io::Error::new(error.kind(), error.to_string()));
        }
        Ok(())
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
    pub fn start_process(self) -> io::Result<ProcessRecording> {
        self.install(|logger| {
            Box::new(Mutex::new(Some(Writer {
                logger,
                first_error: None,
                #[cfg(feature = "recording-bench")]
                stats: profile::LockStats::default(),
            })))
        })
    }

    /// Start one process stream with independent encoders on emitting threads.
    /// Publication returns a shareable reference only after sink admission.
    pub fn start_threaded(self) -> io::Result<ProcessRecording>
    where
        S: ConcurrentSink,
    {
        self.install(|logger| {
            Box::new(Threaded {
                output: RwLock::new(Some(logger)),
                first_error: OnceLock::new(),
            })
        })
    }

    fn install(
        mut self,
        wrap: impl FnOnce(Self) -> Box<dyn ProcessOutput>,
    ) -> io::Result<ProcessRecording> {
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
        let output = OUTPUT.get_or_init(|| wrap(self));
        Ok(ProcessRecording(output.as_ref()))
    }
}
