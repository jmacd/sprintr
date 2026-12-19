// SPDX-License-Identifier: Apache-2.0

//! Generate a finished local OTAP logs Parquet recording. From the repo root:
//! `cargo run --manifest-path crates/sprintr-otap/Cargo.toml --features recording --example recording -- target/demo 100000 512 4096`
//! (`[--otap] [--target RECORD] NEW_DIRECTORY [SAMPLES [PAYLOAD_BYTES [BATCH_ROWS]]]`).
//! Use `[--otap] --spans NEW_DIRECTORY [SPANS [BATCH_ROWS]]` for lifecycle records.
//! Use `[--otap] --locks NEW_DIRECTORY` for the Log Canvas contention walkthrough.
//! `--otap` also saves self-contained, length-delimited `BatchArrowRecords`
//! files in `wire/`. E.g., `--otap target/wire-demo 3 64 16` fits the anchor
//! and all three links in one DFE input batch. No receiver is started.
//!
//! The pinned DFE exporter offsets top-level `id` and `parent_id`, but not
//! nested `resource.id` and `scope.id` on subsequent batches. Use its actual
//! ID and schema transforms with a **new partition per batch**. This is not a
//! claim that the multi-batch receiver/exporter pipeline preserves those IDs.
//! Example dependencies: the pinned `otel-arrow-dfe-core-nodes` (`parquet`
//! feature only) and `parquet` 59.3 (`arrow` feature).

use otel_arrow_dfe_pdata::encode::producer::Producer;
use prost::Message as _;
use sprintr_otap::{
    BatchSink, Logger,
    recording::{create_tables, write_partition},
};
use sprintr_prototype::{
    GlobalRecordRef, attributes, context, info,
    otap::{LogRow, Sink},
};
use std::{
    cell::Cell,
    env, fs, io,
    num::{NonZeroU16, NonZeroU128},
    path::{Path, PathBuf},
    str::FromStr,
};

attributes! {
    /// Accepted record that initiated this stream of samples
    requested_by: entity(sprintr_prototype::schema::log_record) = "recording.requested_by";
}

const BATCH_BYTES: usize = 8 << 20;
const METADATA_ALLOWANCE: usize = 64 << 10;

struct Options {
    wire: bool,
    spans: bool,
    locks: bool,
    target: Option<GlobalRecordRef>,
    dest: PathBuf,
    samples: u64,
    payload_bytes: usize,
    batch_rows: NonZeroU16,
}

fn options() -> io::Result<Options> {
    const USAGE: &str = "usage: recording [--otap] [--target RECORD] NEW_DIRECTORY [SAMPLES [PAYLOAD_BYTES [BATCH_ROWS]]] | [--otap] --spans NEW_DIRECTORY [SPANS [BATCH_ROWS]] | [--otap] --locks NEW_DIRECTORY";
    fn number<T: FromStr>(args: &mut env::ArgsOs, default: T) -> io::Result<T> {
        match args.next() {
            None => Ok(default),
            Some(s) => s.to_str().and_then(|s| s.parse().ok()).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid {s:?}; {USAGE}"),
                )
            }),
        }
    }
    let mut args = env::args_os();
    args.next();
    let first = args.next();
    let wire = first.as_deref() == Some("--otap".as_ref());
    let mut dest = if wire { args.next() } else { first };
    let spans = dest.as_deref() == Some("--spans".as_ref());
    let locks = dest.as_deref() == Some("--locks".as_ref());
    if spans || locks {
        dest = args.next();
    }
    let target = if !spans && !locks && dest.as_deref() == Some("--target".as_ref()) {
        let address = args.next().ok_or_else(|| io::Error::other(USAGE))?;
        dest = args.next();
        Some(
            address
                .to_str()
                .ok_or_else(|| io::Error::other(USAGE))?
                .parse()
                .map_err(io::Error::other)?,
        )
    } else {
        None
    };
    let dest = dest
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, USAGE))?
        .into();
    if locks {
        if args.next().is_some() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE));
        }
        return Ok(Options {
            wire,
            spans,
            locks,
            target,
            dest,
            samples: 2,
            payload_bytes: 0,
            batch_rows: NonZeroU16::new(64).unwrap(),
        });
    }
    let samples = number(&mut args, 100_000)?;
    let payload_bytes = if spans { 0 } else { number(&mut args, 512)? };
    let batch_rows = number(&mut args, NonZeroU16::new(4096).unwrap())?;
    if args.next().is_some() || !(1..=i64::MAX as u64).contains(&samples) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE));
    }
    if payload_bytes > BATCH_BYTES - METADATA_ALLOWANCE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "payload plus 64 KiB of metadata allowance must fit an 8 MiB batch",
        ));
    }
    Ok(Options {
        wire,
        spans,
        locks,
        target,
        dest,
        samples,
        payload_bytes,
        batch_rows,
    })
}

// info! intentionally returns (). Observe acceptance, not merely an attempt;
// abort rather than publishing a recording with silently missing samples.
struct CountAccepted<'a, S>(&'a Cell<u64>, S);
impl<S: Sink> Sink for CountAccepted<'_, S> {
    fn accept(&mut self, row: LogRow<'_>) -> io::Result<()> {
        self.1.accept(row)?;
        self.0.set(self.0.get() + 1);
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.1.flush()
    }
}

// Vary the printable bytes, instead of letting the dictionary turn a
// million identical payloads into a fixture that fits in a few KiB.
fn fill_payload(payload: &mut [u8], state: &mut u64) {
    for chunk in payload.chunks_mut(8) {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        for (out, byte) in chunk.iter_mut().zip(state.to_le_bytes()) {
            *out = b'!' + (byte & 63);
        }
    }
}

fn lock_workload(guid: NonZeroU128) -> io::Result<()> {
    use sprintr_prototype::{entities, operation, span};
    entities! {
        /// A process-local lock
        #[anonymous]
        lock = "recording.lock";
    }
    attributes! {
        /// Lock acquired or released by the request
        held: entity(lock) = "recording.held";
        /// Lock the request is waiting for
        contested: entity(lock) = "recording.contested";
        /// The observed release preceding acquisition
        released: entity(sprintr_prototype::schema::log_record) = "recording.released";
    }
    let publish = || lock.publish(guid, serde_json::json!({"display.name":"metadata"}));
    let shared = span!("registration").in_scope(publish)?;
    let other = publish()?;
    let unrelated = held.context(&other)?;
    span!("unrelated request").in_scope(|| unrelated.in_scope(|| info!("acquired another lock")));
    let holder = held.context(&shared)?;
    let waiter = contested.context(&shared)?;
    let a = operation!("request A");
    a.in_scope(|| holder.in_scope(|| info!("A acquired the lock")));
    let b = operation!("request B");
    b.in_scope(|| waiter.in_scope(|| info!("waiting for {}", contested = &shared)));
    a.in_scope(|| span!("query").in_scope(|| info!("A read metadata")));
    let release = a.in_scope(|| holder.in_scope(|| context!("A released the lock")));
    a.end();
    let record = release
        .origin()
        .ok_or_else(|| io::Error::other("release was not accepted"))?;
    let link = GlobalRecordRef { guid, record };
    b.in_scope(|| {
        info!("acquired {} after {}", held = &shared, released = link);
        holder.in_scope(|| info!("B released the lock"));
    });
    b.end();
    println!("Shared lock: {shared}");
    Ok(())
}

// For each group, keep only the current root and its (overlapping) children.
// FIFO closes deliberately do not match a stack of most-recent starts.
fn span_workload(count: u64) -> io::Result<()> {
    use sprintr_prototype::{Context, TracePropagation, span};
    let mut base = Context::current();
    base.set_propagation(TracePropagation {
        flags: 1,
        tracestate: Some("ot=th:0".parse().map_err(io::Error::other)?),
    });
    base.in_scope(|| {
        let mut next = 0;
        while next < count {
            let root = span!("process batch");
            if root.reference().is_none() {
                return Err(io::Error::other("root start was rejected"));
            }
            next += 1;
            let end = (next + 31).min(count);
            let children = root.in_scope(|| -> io::Result<Vec<_>> {
                (next..end)
                    .map(|shard| {
                        let child = span!("read shard {shard:x}");
                        if child.reference().is_none() {
                            return Err(io::Error::other("child start was rejected"));
                        }
                        Ok(child)
                    })
                    .collect()
            })?;
            for child in children {
                child.end();
            }
            root.end();
            next = end;
        }
        Ok(())
    })
}

fn generate(root: &Path, opts: &Options, guid: NonZeroU128) -> io::Result<(u64, u64)> {
    create_tables(root)?;
    let wire_dir = root.join("wire");
    if opts.wire {
        fs::create_dir(&wire_dir)?;
    }
    let mut parts = 0;
    let accepted = Cell::new(0);
    let sink = BatchSink::new(
        guid,
        "example.recording".into(),
        opts.batch_rows,
        BATCH_BYTES.try_into().unwrap(),
        |logs| {
            write_partition(root, logs)?;
            if opts.wire {
                // Reset IPC/dictionary state at each file so a fresh receiver
                // can consume any one file without reading its predecessors.
                let bar = Producer::new()
                    .produce_bar(&mut logs.clone().into())
                    .map_err(io::Error::other)?;
                fs::write(
                    wire_dir.join(format!("batch-{parts:016}.otap")),
                    bar.encode_length_delimited_to_vec(),
                )?;
            }
            parts += 1;
            Ok(())
        },
    )?;
    let mut logger = Logger::new(
        CountAccepted(&accepted, sink),
        (opts.payload_bytes + METADATA_ALLOWANCE)
            .try_into()
            .unwrap(),
    );
    logger.start()?;
    if opts.locks {
        let before = accepted.get();
        logger.with_default(|| lock_workload(guid))?;
        // Five span pairs, two publications and seven observations.
        if accepted.get() - before != 19 {
            return Err(io::Error::other("incomplete contention recording"));
        }
        logger.flush()?;
        drop(logger);
        return Ok((accepted.get(), parts));
    }
    if opts.spans {
        let before = accepted.get();
        logger.with_default(|| span_workload(opts.samples))?;
        if accepted.get() - before != opts.samples * 2 {
            return Err(io::Error::other(
                "expected exactly one accepted start and end per span",
            ));
        }
        logger.flush()?;
        drop(logger);
        return Ok((accepted.get(), parts));
    }
    let record = logger
        .with_default(|| context!("recording requested"))
        .origin()
        .ok_or_else(|| io::Error::other("anchor record was not accepted"))?;
    let anchor = GlobalRecordRef { guid, record };
    let target = opts.target.unwrap_or(anchor);
    println!("Anchor: {anchor}");
    if !opts.wire {
        logger.flush()?; // Even small browser demos contain a cross-partition link.
    }

    let mut payload = vec![0; opts.payload_bytes];
    let mut state = 1;
    logger.with_default(|| -> io::Result<()> {
        for n in 0..opts.samples {
            fill_payload(&mut payload, &mut state);
            let text = std::str::from_utf8(&payload).expect("ASCII payload");
            let before = accepted.get();
            info!("sample {n:x} for {}: {text:s}", requested_by = target);
            if accepted.get() == before {
                return Err(io::Error::other(format!("sample {n} was not accepted")));
            }
        }
        Ok(())
    })?;
    logger.flush()?;
    drop(logger);
    Ok((accepted.get(), parts))
}

fn main() -> io::Result<()> {
    let opts = options()?;
    if opts.dest.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            opts.dest.display().to_string(),
        ));
    }
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    let guid = NonZeroU128::new(u128::from_be_bytes(bytes))
        .ok_or_else(|| io::Error::other("zero GUID"))?;
    // The four tables are one recording: only expose it when every Parquet
    // footer is closed. A hard interruption may leave this sibling directory.
    let staging = opts
        .dest
        .with_file_name(format!(".sprintr-{guid:032x}.partial"));
    fs::create_dir(&staging)?;
    let result = generate(&staging, &opts, guid).and_then(|stats| {
        fs::rename(&staging, &opts.dest)?;
        Ok(stats)
    });
    match result {
        Ok((rows, parts)) => println!(
            "{rows} records ({0} {2}), {parts} partitions, guid {guid:032x}: {1}",
            opts.samples,
            opts.dest.display(),
            if opts.spans {
                "spans"
            } else if opts.locks {
                "requests"
            } else {
                "samples"
            }
        ),
        Err(e) => {
            if let Err(cleanup) = fs::remove_dir_all(&staging) {
                eprintln!("could not clean up {}: {cleanup}", staging.display());
            }
            return Err(e);
        }
    }
    Ok(())
}
