// SPDX-License-Identifier: Apache-2.0

use super::*;
use crate::Payload;
use arrow::{
    array::{Array, AsArray, RecordBatch},
    compute::cast,
    datatypes::{DataType, Int64Type, UInt32Type},
};
use otel_arrow_dfe_pdata::otap::OtapBatchStore;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use sprintr_prototype::{RecordAddress, context};
use std::{collections::BTreeMap, fs};

const LIMIT: NonZeroUsize = NonZeroUsize::new(1 << 20).unwrap();

/// Scenario: Eight producers alternate after every statement.
/// Guarantees: Only the row budget seals batches and each batch carries all eight scopes.
#[test]
fn alternating_threads_share_batches() {
    let mut batch = Batch::new(
        NonZeroU128::MIN,
        "test".into(),
        1024.try_into().unwrap(),
        LIMIT,
    )
    .unwrap();
    let mut count = 0;
    for i in 0..8192 {
        let event = Event {
            header: Header {
                thread: 1 + i % 8,
                sequence: i / 8,
                timestamp_ns: i,
                statement: 1,
                span: None,
                severity: None,
            },
            stack_len: 1,
            bytes: 1,
            buffer: Buffer {
                binary: vec![0x80],
                ..Default::default()
            },
        };
        batch
            .append(&event, &mut |logs| {
                assert_eq!(logs.get(Payload::Logs).unwrap().num_rows(), 1024);
                assert_eq!(logs.get(Payload::ScopeAttrs).unwrap().num_rows(), 8);
                count += 1;
                Ok(())
            })
            .unwrap();
    }
    assert_eq!(count, 8);
    assert_eq!(batch.columns.rows, 0);
}

fn read_table(root: &Path, name: &str) -> (std::ffi::OsString, RecordBatch) {
    let mut partitions = fs::read_dir(root.join(name)).unwrap();
    let part = partitions.next().unwrap().unwrap();
    assert!(part.file_name().to_str().unwrap().starts_with("_part_id="));
    assert!(partitions.next().is_none());
    let mut files = fs::read_dir(part.path()).unwrap();
    let file = files.next().unwrap().unwrap();
    assert!(files.next().is_none(), "expected one {name} file");
    let mut reader = ParquetRecordBatchReaderBuilder::try_new(fs::File::open(file.path()).unwrap())
        .unwrap()
        .with_batch_size(4096)
        .build()
        .unwrap();
    let rows = reader.next().unwrap().unwrap();
    assert!(reader.next().is_none());
    (part.file_name(), rows)
}

/// Individual OTAP batches use byte-sized key indices. The Parquet reader
/// must be able to read more than 256 distinct keys in one batch.
#[test]
fn attribute_keys_outgrow_each_otap_dictionary() {
    sprintr_prototype::entities! {
        /// A separate definition key per publication
        #[anonymous]
        item = "test.item";
    }
    let root = tempfile::tempdir().unwrap();
    let guid = NonZeroU128::MIN;
    let sink = parquet_sink_with(
        root.path(),
        guid,
        "test".into(),
        100.try_into().unwrap(),
        LIMIT,
        |logs| {
            let keys = logs.get(Payload::LogAttrs).unwrap().column_by_name("key").unwrap();
            assert!(matches!(keys.data_type(), DataType::Dictionary(index, _) if **index == DataType::UInt8));
            Ok(())
        },
    )
    .unwrap();
    let mut logger = Logger::new(sink, LIMIT);
    logger.start().unwrap();
    let expected = logger.with_default(|| {
        (0..300)
            .map(|_| {
                let published = item.publish(guid, serde_json::json!({})).unwrap();
                format!("defs.{}", published.key)
            })
            .collect::<Vec<_>>()
    });
    logger.flush().unwrap();

    let (_, attrs) = read_table(root.path(), "log_attrs");
    let keys = attrs.column_by_name("key").unwrap().as_string::<i32>();
    let actual: Vec<_> = keys
        .iter()
        .flatten()
        .filter(|key| key.starts_with("defs.test.item:"))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn observer_error_reaches_the_recording_owner() {
    let root = tempfile::tempdir().unwrap();
    let sink = parquet_sink_with(
        root.path(),
        NonZeroU128::MIN,
        "test".into(),
        100.try_into().unwrap(),
        LIMIT,
        |_| Err(io::Error::other("wire write failed")),
    )
    .unwrap();
    let mut logger = Logger::new(sink, LIMIT);
    logger.start().unwrap();
    assert_eq!(logger.flush().unwrap_err().to_string(), "wire write failed");
}

/// Scenario: The worker order reverses across batches and shutdown drains a partial tail.
/// Guarantees: Four files preserve the exact emitting thread and sequence for every
/// borrowed argument, including values dropped before the recording is closed.
#[test]
fn mixed_threads_round_trip_through_one_partition() {
    let root = tempfile::tempdir().unwrap();
    let sink = parquet_sink(
        root.path(),
        NonZeroU128::MIN,
        "test".into(),
        3.try_into().unwrap(),
        LIMIT,
    )
    .unwrap();
    let mut logger = Logger::new(sink, LIMIT);
    logger.start().unwrap();
    let emit = |n| {
        let value = format!("event-{n}");
        let address = context!("input {value:s}").origin().unwrap();
        (value, address)
    };
    let first = logger.with_default(|| emit(1));
    let middle = thread::scope(|s| {
        s.spawn(|| logger.with_default(|| [emit(2), emit(3)]))
            .join()
            .unwrap()
    });
    let last = logger.with_default(|| emit(4));
    let expected = BTreeMap::from([first, middle[0].clone(), middle[1].clone(), last]);
    logger.flush().unwrap();

    let (part, logs) = read_table(root.path(), "logs");
    let (resources_part, resources) = read_table(root.path(), "resource_attrs");
    let (scopes_part, scopes) = read_table(root.path(), "scope_attrs");
    let (attrs_part, attrs) = read_table(root.path(), "log_attrs");
    assert_eq!(part, resources_part);
    assert_eq!(part, scopes_part);
    assert_eq!(part, attrs_part);
    assert_eq!(logs.num_rows(), 5);
    let ids = |batch: &RecordBatch, name| {
        batch
            .column_by_name(name)
            .unwrap()
            .as_primitive::<UInt32Type>()
            .clone()
    };
    let nested = |name| {
        logs.column_by_name(name)
            .unwrap()
            .as_struct()
            .column_by_name("id")
            .unwrap()
            .as_primitive::<UInt32Type>()
    };
    let threads = cast(scopes.column_by_name("int").unwrap(), &DataType::Int64).unwrap();
    let keys = cast(attrs.column_by_name("key").unwrap(), &DataType::Utf8).unwrap();
    let strings = cast(attrs.column_by_name("str").unwrap(), &DataType::Utf8).unwrap();
    let ints = cast(attrs.column_by_name("int").unwrap(), &DataType::Int64).unwrap();
    let mut actual = BTreeMap::new();
    for (row, log_id) in ids(&logs, "id").values().iter().enumerate() {
        let resource = nested("resource").value(row);
        assert!(ids(&resources, "parent_id").values().contains(&resource));
        let scope = nested("scope").value(row);
        let index = ids(&scopes, "parent_id")
            .values()
            .iter()
            .position(|id| *id == scope)
            .unwrap();
        let thread = threads.as_primitive::<Int64Type>().value(index) as u64;
        let attr = |key: &str| {
            ids(&attrs, "parent_id")
                .values()
                .iter()
                .enumerate()
                .find_map(|(i, id)| {
                    (id == log_id && keys.as_string::<i32>().value(i) == key).then_some(i)
                })
                .unwrap()
        };
        let value = attr("args.0");
        if strings.is_valid(value) {
            let sequence = ints.as_primitive::<Int64Type>().value(attr("log.record")) as u64;
            let address = RecordAddress::new(thread, sequence).unwrap();
            assert!(
                actual
                    .insert(strings.as_string::<i32>().value(value).to_owned(), address)
                    .is_none()
            );
        }
    }
    assert_eq!(actual, expected);
}

/// The first use of a statement waits behind startup and arrives intact.
#[test]
fn full_queue_blocks_until_a_row_is_received() {
    let (tx, rx) = flume::bounded(1);
    let (recycle, spare) = flume::bounded(1);
    let (finish, done) = flume::bounded(1);
    finish.send(Ok(())).unwrap();
    let (signal, full) = flume::bounded(1);
    let pending = Arc::new(PayloadBudget::default());
    let queue = Queue {
        guid: None,
        tx: Some(tx),
        spare,
        queued: Arc::clone(&pending),
        limit: LIMIT.get(),
        done,
        on_full: Some(signal),
        #[cfg(feature = "recording-bench")]
        stats: None,
    };
    let inbox = Inbox {
        rx,
        recycle,
        pending,
    };
    let mut logger = Logger::new(queue, LIMIT);
    logger.start().unwrap();
    let producer =
        thread::spawn(move || logger.with_default(|| context!("wait for space").origin().unwrap()));
    full.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(!producer.is_finished());
    let deadline = Some(Instant::now() + Duration::from_secs(5));
    drop(inbox.receive(deadline).unwrap());
    let event = inbox.receive(deadline).unwrap();
    let address = producer.join().unwrap();
    assert_eq!(event.header.thread as u64, address.thread());
    assert_eq!(event.header.sequence as u64, address.sequence());
    assert_eq!(inbox.pending.used.load(Ordering::Relaxed), 0);
    let key = format!("defs.log.statement:{}", event.header.statement);
    assert!(event.buffer.fields().any(|(name, _)| name == key));
}

/// A worker that exits before draining must wake byte waiters and preserve
/// its original error for the owner at flush.
#[test]
fn exporter_failure_releases_byte_waiters() {
    let (signal, full) = flume::bounded(1);
    let mut queue = Queue::spawn(64, move |_inbox| {
        full.recv_timeout(Duration::from_secs(5)).unwrap();
        Err(io::Error::other("export failed"))
    })
    .unwrap();
    queue.on_full = Some(signal);
    assert_eq!(
        queue.reserve(65).unwrap_err().kind(),
        io::ErrorKind::StorageFull
    );
    queue.reserve(64).unwrap();
    let (sent, result) = flume::bounded(1);
    let producer = thread::spawn(move || {
        sent.send(queue.reserve(1)).unwrap();
        queue.flush()
    });
    let error = result
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    assert_eq!(
        producer.join().unwrap().unwrap_err().to_string(),
        "export failed"
    );
}

/// Independent encoders repeat the catalog. A publication, even one with
/// the same entity key, is addressed by its own record and must survive.
#[test]
fn only_catalog_entries_are_coalesced() {
    let mut seen = HashSet::new();
    for n in 0..2 {
        let mut buffer = Buffer {
            text: "argstatemententitycontext".into(),
            attrs: vec![
                (0..3, Value::Int(n)),
                (3..12, Value::Map(0..0)),
                (12..18, Value::Map(0..0)),
                (18..25, Value::Map(0..0)),
            ],
            catalog: 1..2,
            ..Default::default()
        };
        buffer.coalesce_catalog(&mut seen);
        let keys: Vec<_> = buffer.fields().map(|(key, _)| key).collect();
        if n == 0 {
            assert_eq!(keys, ["arg", "statement", "entity", "context"]);
        } else {
            assert_eq!(keys, ["arg", "entity", "context"]);
        }
    }
}
